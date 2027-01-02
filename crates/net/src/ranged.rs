//! One stored object, from any byte on, through an address that is a secret.
//!
//! A presigned storage link lets anybody who has it download the object, so it
//! is a credential in the form of a URL. The downloads in [`crate::download`]
//! are for public addresses: they name them in errors and log lines, and follow
//! redirects. Here the address goes into the one request and nowhere else. No
//! error says more than that there was no answer, because the text of a
//! network error usually repeats the address.
//!
//! This only fetches. [`ranged_start`] decides whether an answer may be used
//! and from which byte; the caller enforces the length and checks the digest.

use std::time::Duration;

use reqwest::header::{CONTENT_ENCODING, CONTENT_RANGE, RANGE, RETRY_AFTER};
use reqwest::Url;

use crate::error::{NetError, Result};

/// No complete answer: not connected, timed out, or cut off. The cause is left
/// out on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangedLost;

/// What an answer says about itself, before any of its body is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangedHead {
    /// The exact HTTP status.
    pub status: u16,
    /// `Content-Range` as it was sent; empty when it was unreadable or sent
    /// more than once.
    pub content_range: Option<String>,
    /// The length of the body that follows, when the server gave it.
    pub content_length: Option<u64>,
    /// The body is not the object's own bytes (`Content-Encoding`).
    pub encoded: bool,
    /// `Retry-After`, when the server gave it in seconds.
    pub retry_after: Option<Duration>,
}

/// Why an answer may not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangedRefusal {
    /// Any other status than the ones for a download.
    Status(u16),
    /// `416`: the server has no byte at that position.
    Unsatisfiable,
    /// A download, but not the bytes that were asked for.
    Malformed,
}

/// From which byte of the object the body starts, after a request for byte
/// `from` on of an object of `total` bytes. That is `from`, or `0` when the
/// server sent the whole object instead.
///
/// # Errors
///
/// [`RangedRefusal`] for everything else. Nothing of the body may be kept then.
pub fn ranged_start(
    head: &RangedHead,
    from: u64,
    total: u64,
) -> std::result::Result<u64, RangedRefusal> {
    let start = match head.status {
        200 => 0,
        206 => {
            // The one spelling there is for "the rest of it".
            let rest = total
                .checked_sub(1)
                .map(|last| format!("bytes {from}-{last}/{total}"));
            if from == 0 || from >= total || head.content_range != rest {
                return Err(RangedRefusal::Malformed);
            }
            from
        }
        416 => return Err(RangedRefusal::Unsatisfiable),
        status => return Err(RangedRefusal::Status(status)),
    };
    let expected = total.checked_sub(start);
    if head.encoded || (head.content_length.is_some() && head.content_length != expected) {
        return Err(RangedRefusal::Malformed);
    }
    Ok(start)
}

/// An HTTPS-only client for [`ranged_start`]'s requests. It follows no
/// redirect and sends the address, a `Range` when there is one, and nothing
/// that says who is asking: no cookie, no referrer, no launcher header. TLS is
/// the configuration every other launcher connection uses.
#[derive(Debug, Clone)]
pub struct RangedClient {
    inner: reqwest::Client,
}

/// The body of an answer, read as it arrives.
pub struct RangedBody(reqwest::Response);

impl RangedClient {
    /// Build the client. `idle` is the longest wait for the answer to begin and
    /// for each further piece of it; a download has no other time limit.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Http`] if reqwest fails to construct.
    pub fn new(connect_timeout: Duration, idle: Duration) -> Result<Self> {
        Self::build(connect_timeout, idle, true)
    }

    fn build(connect_timeout: Duration, idle: Duration, https_only: bool) -> Result<Self> {
        let inner = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .read_timeout(idle)
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .use_preconfigured_tls(crate::tls::client_config())
            .https_only(https_only)
            .build()
            .map_err(NetError::Http)?;
        Ok(Self { inner })
    }

    /// Ask for the object behind `link`, from byte `from` on. Whatever the
    /// server answers comes back, redirects and errors included.
    ///
    /// # Errors
    ///
    /// [`RangedLost`] when there was no answer, or `link` is not an address
    /// that can be sent exactly as it is.
    pub async fn get(
        &self,
        link: &str,
        from: u64,
    ) -> std::result::Result<(RangedHead, RangedBody), RangedLost> {
        // The signature covers the exact address: one that would be rewritten
        // on the way is not the one that was signed.
        let url = Url::parse(link)
            .ok()
            .filter(|url| url.as_str() == link)
            .ok_or(RangedLost)?;
        let mut request = self.inner.get(url);
        if from > 0 {
            request = request.header(RANGE, format!("bytes={from}-"));
        }
        let response = request.send().await.map_err(|_| RangedLost)?;
        let headers = response.headers();
        let mut ranges = headers.get_all(CONTENT_RANGE).iter();
        let content_range = ranges.next().map(|range| match ranges.next() {
            None => range.to_str().unwrap_or_default().to_string(),
            Some(_) => String::new(),
        });
        let head = RangedHead {
            status: response.status().as_u16(),
            content_range,
            content_length: response.content_length(),
            encoded: headers
                .get_all(CONTENT_ENCODING)
                .iter()
                .any(|value| value.as_bytes() != b"identity"),
            retry_after: headers
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse().ok())
                .map(Duration::from_secs),
        };
        Ok((head, RangedBody(response)))
    }
}

impl RangedBody {
    /// Append the next piece to `buffer`. `false` at the end. Dropping the
    /// future loses nothing: the piece arrives with the next call.
    ///
    /// # Errors
    ///
    /// [`RangedLost`] when the connection stalled or broke. What arrived before
    /// stays in `buffer`.
    pub async fn next(&mut self, buffer: &mut Vec<u8>) -> std::result::Result<bool, RangedLost> {
        match self.0.chunk().await {
            Ok(Some(piece)) => {
                buffer.extend_from_slice(&piece);
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(_) => Err(RangedLost),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strict::{StrictClient, StrictMethod};
    use std::fmt::Write as _;
    use std::sync::{Mutex, OnceLock};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const GIB: u64 = 1 << 30;
    /// Stands for the signature in a link.
    const SIGNATURE: &str = "a-signature-nobody-may-read";

    fn head(status: u16, range: Option<&str>, length: Option<u64>) -> RangedHead {
        RangedHead {
            status,
            content_range: range.map(str::to_string),
            content_length: length,
            encoded: false,
            retry_after: None,
        }
    }

    #[test]
    fn only_the_bytes_asked_for_are_accepted() {
        let bad = Err(RangedRefusal::Malformed);
        for (what, answer, from, total, read) in [
            ("all of it", head(200, None, Some(10)), 0, 10, Ok(0)),
            ("no length", head(200, None, None), 0, 10, Ok(0)),
            ("another length", head(200, None, Some(9)), 0, 10, bad),
            (
                "the rest",
                head(206, Some("bytes 4-9/10"), Some(6)),
                4,
                10,
                Ok(4),
            ),
            (
                "rest, no length",
                head(206, Some("bytes 4-9/10"), None),
                4,
                10,
                Ok(4),
            ),
            ("Range ignored", head(200, None, Some(10)), 4, 10, Ok(0)),
            ("ignored, short", head(200, None, Some(6)), 4, 10, bad),
            ("no range", head(206, None, Some(6)), 4, 10, bad),
            (
                "not asked",
                head(206, Some("bytes 0-9/10"), Some(10)),
                0,
                10,
                bad,
            ),
            (
                "earlier",
                head(206, Some("bytes 3-9/10"), Some(7)),
                4,
                10,
                bad,
            ),
            (
                "later",
                head(206, Some("bytes 5-9/10"), Some(5)),
                4,
                10,
                bad,
            ),
            (
                "part of it",
                head(206, Some("bytes 4-8/10"), Some(5)),
                4,
                10,
                bad,
            ),
            (
                "another total",
                head(206, Some("bytes 4-9/11"), Some(6)),
                4,
                10,
                bad,
            ),
            (
                "unknown total",
                head(206, Some("bytes 4-9/*"), Some(6)),
                4,
                10,
                bad,
            ),
            (
                "another unit",
                head(206, Some("items 4-9/10"), Some(6)),
                4,
                10,
                bad,
            ),
            ("empty", head(206, Some(""), Some(6)), 4, 10, bad),
            (
                "lies about length",
                head(206, Some("bytes 4-9/10"), Some(7)),
                4,
                10,
                bad,
            ),
            ("empty object", head(200, None, Some(0)), 0, 0, Ok(0)),
            (
                "range of nothing",
                head(206, Some("bytes 0-0/0"), Some(0)),
                0,
                0,
                bad,
            ),
        ] {
            assert_eq!(ranged_start(&answer, from, total), read, "{what}");
        }
        let encoded = RangedHead {
            encoded: true,
            ..head(200, None, Some(10))
        };
        assert_eq!(ranged_start(&encoded, 0, 10), bad);
        assert_eq!(
            ranged_start(&head(416, Some("bytes */4"), None), 4, 10),
            Err(RangedRefusal::Unsatisfiable)
        );
        for status in [201, 204, 301, 302, 307, 400, 401, 403, 404, 429, 500, 503] {
            assert_eq!(
                ranged_start(&head(status, None, None), 0, 10),
                Err(RangedRefusal::Status(status))
            );
        }
    }

    #[test]
    fn a_position_past_four_gigabytes_is_exact() {
        let (from, total) = (5 * GIB + 1, 7 * GIB);
        let range = format!("bytes {from}-{}/{total}", total - 1);
        let answer = head(206, Some(&range), Some(total - from));
        assert_eq!(ranged_start(&answer, from, total), Ok(from));
        // The same position with its upper half lost.
        let wrapped = head(206, Some("bytes 1-1073741823/1073741824"), None);
        assert!(ranged_start(&wrapped, from, total).is_err());
    }

    /// The local test server speaks plain HTTP, so only the tests can build a
    /// client that allows it.
    fn local(idle: Duration) -> RangedClient {
        RangedClient::build(Duration::from_secs(5), idle, false).expect("the client builds")
    }

    fn link(server: &str) -> String {
        format!("{server}/objects/ab/abcd?X-Amz-Credential=a%2Fb&X-Amz-Signature={SIGNATURE}")
    }

    async fn serve(answer: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/objects/ab/abcd"))
            .respond_with(answer)
            .mount(&server)
            .await;
        server
    }

    async fn read(body: &mut RangedBody) -> (Vec<u8>, std::result::Result<bool, RangedLost>) {
        let mut all = Vec::new();
        loop {
            match body.next(&mut all).await {
                Ok(true) => {}
                end => return (all, end),
            }
        }
    }

    #[tokio::test]
    async fn the_request_is_the_exact_link_and_says_nothing_else() {
        let from = 5 * GIB;
        let total = from + 4;
        let range = format!("bytes {from}-{}/{total}", total - 1);
        let answer = ResponseTemplate::new(206)
            .insert_header("content-range", range.as_str())
            .set_body_bytes(*b"tail");
        let server = serve(answer).await;
        let sent = link(&server.uri());
        let (head, mut body) = local(Duration::from_secs(5))
            .get(&sent, from)
            .await
            .expect("an answer");
        assert_eq!(ranged_start(&head, from, total), Ok(from));
        assert_eq!(read(&mut body).await, (b"tail".to_vec(), Ok(false)));

        let asked = server.received_requests().await.expect("recorded");
        assert_eq!(asked.len(), 1);
        let expected = sent.split_once('?').map(|(_, query)| query);
        assert_eq!(asked[0].url.query(), expected);
        let mut names: Vec<_> = asked[0].headers.keys().map(|name| name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["accept", "host", "range"]);
        assert_eq!(asked[0].headers["range"], format!("bytes={from}-").as_str());
    }

    #[tokio::test]
    async fn a_whole_object_is_asked_for_without_a_range() {
        let server = serve(ResponseTemplate::new(200).set_body_bytes(*b"whole")).await;
        let (head, mut body) = local(Duration::from_secs(5))
            .get(&link(&server.uri()), 0)
            .await
            .expect("an answer");
        assert_eq!(ranged_start(&head, 0, 5), Ok(0));
        assert_eq!(read(&mut body).await, (b"whole".to_vec(), Ok(false)));
        let asked = server.received_requests().await.expect("recorded");
        assert!(!asked[0].headers.contains_key("range"));
    }

    #[tokio::test]
    async fn a_redirect_is_returned_and_never_followed() {
        for status in [301, 302, 303, 307, 308] {
            let elsewhere = serve(ResponseTemplate::new(200)).await;
            let target = format!("{}/objects/ab/abcd", elsewhere.uri());
            let answer = ResponseTemplate::new(status).insert_header("location", target.as_str());
            let server = serve(answer).await;
            let (head, _) = local(Duration::from_secs(5))
                .get(&link(&server.uri()), 0)
                .await
                .expect("an answer");
            assert_eq!(head.status, status);
            let asked = elsewhere.received_requests().await.expect("recorded");
            assert!(asked.is_empty(), "{status} was followed");
        }
    }

    #[tokio::test]
    async fn an_encoding_is_reported_and_nothing_is_unpacked() {
        for (sent, encoded) in [("gzip", true), ("identity", false)] {
            let answer = ResponseTemplate::new(200)
                .insert_header("content-encoding", sent)
                .set_body_bytes(*b"\x1f\x8bnot really");
            let server = serve(answer).await;
            let (head, mut body) = local(Duration::from_secs(5))
                .get(&link(&server.uri()), 0)
                .await
                .expect("an answer");
            assert_eq!(head.encoded, encoded);
            assert_eq!(read(&mut body).await.0, b"\x1f\x8bnot really");
        }
    }

    #[tokio::test]
    async fn plain_http_and_an_address_that_would_change_are_not_sent() {
        let server = serve(ResponseTemplate::new(200)).await;
        let strict = RangedClient::new(Duration::from_secs(5), Duration::from_secs(5))
            .expect("the client builds");
        assert_eq!(
            strict.get(&link(&server.uri()), 0).await.err(),
            Some(RangedLost)
        );
        let client = local(Duration::from_secs(5));
        for changes in [
            format!("{}/objects/../objects/ab/abcd?x=1", server.uri()),
            format!("{}/objects/ab/abcd?x=a b", server.uri()),
            format!(" {}/objects/ab/abcd?x=1", server.uri()),
        ] {
            assert_eq!(client.get(&changes, 0).await.err(), Some(RangedLost));
        }
        let asked = server.received_requests().await.expect("recorded");
        assert!(asked.is_empty());
    }

    /// A server that sends `sent`, then waits `hold` before it hangs up.
    async fn cut_off(sent: &'static [u8], hold: Duration) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let at = listener.local_addr().expect("an address");
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("a connection");
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).await;
            let _ = socket.write_all(sent).await;
            tokio::time::sleep(hold).await;
        });
        link(&format!("http://{at}"))
    }

    #[tokio::test]
    async fn what_arrived_before_a_break_or_a_stall_is_kept() {
        const PART: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\nthe first part";
        for (what, hold) in [("break", 0), ("stall", 30)] {
            let link = cut_off(PART, Duration::from_secs(hold)).await;
            let (head, mut body) = local(Duration::from_millis(300))
                .get(&link, 0)
                .await
                .expect("an answer");
            assert_eq!(head.content_length, Some(100));
            let (got, end) = read(&mut body).await;
            assert_eq!(got, b"the first part", "{what}");
            assert_eq!(end, Err(RangedLost), "{what}");
        }
        // No answer at all.
        let link = cut_off(b"", Duration::from_secs(30)).await;
        let lost = local(Duration::from_millis(300)).get(&link, 0).await;
        assert_eq!(lost.err(), Some(RangedLost));
    }

    // ---- What ends up in a log ---------------------------------------------

    /// Everything any crate in this process logs, at every level.
    static LOGGED: OnceLock<Mutex<String>> = OnceLock::new();

    fn note(line: std::fmt::Arguments<'_>) {
        let logged = LOGGED.get_or_init(Mutex::default);
        let mut logged = logged.lock().expect("the log");
        let _ = writeln!(logged, "{line}");
    }

    struct Listener;

    impl log::Log for Listener {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }
        fn log(&self, record: &log::Record<'_>) {
            note(format_args!("{} {}", record.target(), record.args()));
        }
        fn flush(&self) {}
    }

    struct Fields;

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            note(format_args!("{field}={value:?}"));
        }
    }

    impl tracing::Subscriber for Listener {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            span.record(&mut Fields);
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
            values.record(&mut Fields);
        }
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            note(format_args!("event {}", event.metadata().target()));
            event.record(&mut Fields);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// The network libraries log too. At their most talkative, none of them
    /// may write the signed part of a link down.
    #[tokio::test]
    async fn no_library_logs_the_signed_part_of_a_link() {
        let _ = log::set_logger(&Listener);
        log::set_max_level(log::LevelFilter::Trace);
        let _ = tracing::subscriber::set_global_default(Listener);
        tracing::debug!("listening");

        let client = local(Duration::from_millis(300));
        let server = serve(ResponseTemplate::new(200).set_body_bytes(*b"whole")).await;
        let (_, mut body) = client
            .get(&link(&server.uri()), 0)
            .await
            .expect("an answer");
        assert!(read(&mut body).await.1.is_ok());
        let refused = serve(ResponseTemplate::new(403)).await;
        assert!(client.get(&link(&refused.uri()), 7).await.is_ok());
        let stalled = cut_off(b"", Duration::from_secs(5)).await;
        assert!(client.get(&stalled, 0).await.is_err());
        // Nobody listens on this port.
        assert!(client.get(&link("http://127.0.0.1:1"), 0).await.is_err());

        // The answer that brings a link, and the session it takes to get one.
        let strict = StrictClient::build(Duration::from_secs(5), Duration::from_secs(5), false);
        let strict = strict.expect("the client builds");
        let broker = serve(ResponseTemplate::new(200).set_body_string(link("https://x"))).await;
        let url = format!("{}/objects/ab/abcd", broker.uri());
        let session = [("x-session", SIGNATURE)];
        let offer = strict.send(StrictMethod::Get, &url, &session, 1024).await;
        assert!(offer
            .expect("an answer")
            .body
            .ends_with(SIGNATURE.as_bytes()));

        let logged = LOGGED.get().expect("something was logged").lock();
        let logged = logged.expect("the log");
        // The listener does hear the libraries.
        assert!(logged.contains("listening"), "{logged}");
        assert!(logged.contains("reqwest"), "{logged}");
        assert!(!logged.contains(SIGNATURE), "{logged}");
        assert!(!logged.contains("X-Amz"), "{logged}");
    }
}
