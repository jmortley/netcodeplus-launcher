//! Small control requests where the exact answer matters.
//!
//! The helpers in [`crate::fetch`] turn every `2xx` into a body and follow
//! redirects, which suits files and simple APIs. A sign-in needs more care:
//! `200`, `202` and `204` mean different things, a redirect must never carry a
//! credential to another address, and nothing may go out over plain HTTP. This
//! client is separate so those rules cannot change the other callers.

use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{HeaderValue, CONTENT_LENGTH, RETRY_AFTER};

use crate::client::default_user_agent;
use crate::error::{NetError, Result};

/// The two methods a control request needs. A POST never has a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrictMethod {
    /// `GET`.
    Get,
    /// `POST`, always with an empty body.
    Post,
}

/// An answer, whatever its status. The body may hold a credential, so `Debug`
/// prints only its length.
#[derive(Clone, PartialEq, Eq)]
pub struct StrictResponse {
    /// The exact HTTP status.
    pub status: u16,
    /// `Retry-After`, when the server gave it in seconds.
    pub retry_after: Option<Duration>,
    /// The body. Empty for a non-`2xx` answer that was larger than the limit:
    /// an error page is never worth failing over when the status says enough.
    pub body: Vec<u8>,
}

impl std::fmt::Debug for StrictResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StrictResponse")
            .field("status", &self.status)
            .field("retry_after", &self.retry_after)
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

/// An HTTPS-only client that never follows a redirect. TLS is the
/// configuration every other launcher connection uses.
#[derive(Debug, Clone)]
pub struct StrictClient {
    inner: reqwest::Client,
}

impl StrictClient {
    /// Build the client.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Http`] if reqwest fails to construct.
    pub fn new(connect_timeout: Duration, request_timeout: Duration) -> Result<Self> {
        Self::build(connect_timeout, request_timeout, true)
    }

    pub(crate) fn build(
        connect_timeout: Duration,
        request_timeout: Duration,
        https_only: bool,
    ) -> Result<Self> {
        let inner = reqwest::Client::builder()
            .user_agent(default_user_agent())
            .connect_timeout(connect_timeout)
            .timeout(request_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .use_preconfigured_tls(crate::tls::client_config())
            .https_only(https_only)
            .build()
            .map_err(NetError::Http)?;
        Ok(Self { inner })
    }

    /// Send one request and return the answer as it came, redirects and errors
    /// included. Header values are treated as secrets.
    ///
    /// # Errors
    ///
    /// - [`NetError::Http`] when there was no complete answer, or the address
    ///   is not HTTPS.
    /// - [`NetError::ResponseTooLarge`] when a `2xx` body passes `max_bytes`.
    pub async fn send(
        &self,
        method: StrictMethod,
        url: &str,
        headers: &[(&'static str, &str)],
        max_bytes: u64,
    ) -> Result<StrictResponse> {
        let mut request = match method {
            StrictMethod::Get => self.inner.get(url),
            StrictMethod::Post => self.inner.post(url).header(CONTENT_LENGTH, "0"),
        };
        for (name, value) in headers {
            request = match HeaderValue::from_str(value) {
                Ok(mut value) => {
                    value.set_sensitive(true);
                    request.header(*name, value)
                }
                // Not a legal header value: reqwest reports it from `send`.
                Err(_) => request.header(*name, *value),
            };
        }
        let response = request.send().await?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok())
            .map(Duration::from_secs);

        let mut body: Vec<u8> = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if body.len() as u64 + chunk.len() as u64 > max_bytes {
                if status.is_success() {
                    return Err(NetError::ResponseTooLarge {
                        url: url.to_string(),
                        max: max_bytes,
                    });
                }
                body.clear();
                break;
            }
            body.extend_from_slice(&chunk);
        }
        Ok(StrictResponse {
            status: status.as_u16(),
            retry_after,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{StrictClient, StrictMethod, StrictResponse};
    use crate::NetError;
    use std::time::Duration;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const SECRET: &str = "a-value-that-must-not-be-printed";

    /// The local test server speaks plain HTTP, so only the tests can build a
    /// client that allows it.
    fn local() -> StrictClient {
        StrictClient::build(Duration::from_secs(5), Duration::from_secs(5), false)
            .expect("the client builds")
    }

    async fn serve(verb: &str, at: &str, answer: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(answer)
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn every_status_comes_back_as_it_was_sent() {
        for status in [200, 202, 204, 401, 403, 404, 429, 500, 503] {
            let server = serve("POST", "/x", ResponseTemplate::new(status)).await;
            let answer = local()
                .send(StrictMethod::Post, &format!("{}/x", server.uri()), &[], 64)
                .await
                .expect("an answer");
            assert_eq!(answer.status, status);
        }
    }

    #[tokio::test]
    async fn a_redirect_is_returned_and_its_target_never_asked() {
        for status in [301, 302, 303, 307, 308] {
            let elsewhere = serve("GET", "/taken", ResponseTemplate::new(200)).await;
            let target = format!("{}/taken", elsewhere.uri());
            let server = serve(
                "GET",
                "/x",
                ResponseTemplate::new(status).insert_header("location", target.as_str()),
            )
            .await;
            let answer = local()
                .send(
                    StrictMethod::Get,
                    &format!("{}/x", server.uri()),
                    &[("x-secret", SECRET)],
                    64,
                )
                .await
                .expect("an answer");
            assert_eq!(answer.status, status);
            let asked = elsewhere.received_requests().await.expect("recorded");
            assert!(asked.is_empty(), "{status} was followed");
        }
    }

    #[tokio::test]
    async fn plain_http_is_refused_before_anything_is_sent() {
        let server = serve("GET", "/x", ResponseTemplate::new(200)).await;
        let client = StrictClient::new(Duration::from_secs(5), Duration::from_secs(5))
            .expect("the client builds");
        let refused = client
            .send(
                StrictMethod::Get,
                &format!("{}/x", server.uri()),
                &[("x-secret", SECRET)],
                64,
            )
            .await
            .expect_err("plain HTTP must be refused");
        assert!(matches!(refused, NetError::Http(_)), "{refused:?}");
        assert!(!format!("{refused:?} {refused}").contains(SECRET));
        let asked = server.received_requests().await.expect("recorded");
        assert!(asked.is_empty());
    }

    #[tokio::test]
    async fn a_post_carries_its_header_and_an_empty_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x"))
            .and(header("x-secret", SECRET))
            .and(header("content-length", "0"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let answer = local()
            .send(
                StrictMethod::Post,
                &format!("{}/x", server.uri()),
                &[("x-secret", SECRET)],
                64,
            )
            .await
            .expect("an answer");
        assert_eq!(answer.status, 204);
        let asked = server.received_requests().await.expect("recorded");
        assert_eq!(asked.len(), 1);
        assert!(asked[0].body.is_empty());
        assert!(asked[0].url.query().is_none());
    }

    #[tokio::test]
    async fn an_oversized_answer_is_refused_but_an_error_page_keeps_its_status() {
        let page = "x".repeat(5000);
        let server = serve(
            "GET",
            "/x",
            ResponseTemplate::new(200).set_body_string(&page),
        )
        .await;
        let url = format!("{}/x", server.uri());
        let refused = local().send(StrictMethod::Get, &url, &[], 1000).await;
        assert!(
            matches!(refused, Err(NetError::ResponseTooLarge { .. })),
            "{refused:?}"
        );

        let server = serve(
            "GET",
            "/x",
            ResponseTemplate::new(404).set_body_string(&page),
        )
        .await;
        let url = format!("{}/x", server.uri());
        let answer = local()
            .send(StrictMethod::Get, &url, &[], 1000)
            .await
            .expect("the status is enough");
        assert_eq!((answer.status, answer.body.len()), (404, 0));
    }

    #[tokio::test]
    async fn a_slow_answer_times_out() {
        let slow = ResponseTemplate::new(200).set_delay(Duration::from_secs(5));
        let server = serve("GET", "/x", slow).await;
        let client = StrictClient::build(Duration::from_secs(1), Duration::from_millis(200), false)
            .expect("the client builds");
        let late = client
            .send(StrictMethod::Get, &format!("{}/x", server.uri()), &[], 64)
            .await;
        assert!(matches!(late, Err(NetError::Http(_))), "{late:?}");
    }

    #[tokio::test]
    async fn retry_after_is_read_in_seconds_only() {
        for (sent, read) in [
            ("7", Some(Duration::from_secs(7))),
            ("Wed, 21 Oct 2026 07:28:00 GMT", None),
            ("-1", None),
        ] {
            let answer = ResponseTemplate::new(429).insert_header("retry-after", sent);
            let server = serve("GET", "/x", answer).await;
            let answer = local()
                .send(StrictMethod::Get, &format!("{}/x", server.uri()), &[], 64)
                .await
                .expect("an answer");
            assert_eq!(answer.retry_after, read, "{sent}");
        }
    }

    #[test]
    fn debug_output_leaves_the_body_out() {
        let answer = StrictResponse {
            status: 200,
            retry_after: None,
            body: SECRET.as_bytes().to_vec(),
        };
        assert!(!format!("{answer:?}").contains(SECRET));
    }
}
