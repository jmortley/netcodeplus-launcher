//! Network checks of the real TLS handshake. Ignored by default so CI and
//! offline builds never depend on outside servers. Run by hand before a
//! release:
//!
//! ```text
//! cargo test -p ncp-net --test live_tls -- --ignored --nocapture
//! ```

use ncp_net::{fetch_text, Client};

/// Cloudflare's test host reports the key exchange the connection really used.
#[tokio::test]
#[ignore = "needs the network"]
async fn negotiates_post_quantum_key_exchange() {
    let client = Client::new().unwrap();
    let trace = fetch_text(
        &client,
        "https://pq.cloudflareresearch.com/cdn-cgi/trace",
        64 * 1024,
    )
    .await
    .unwrap();
    let kex = trace.lines().find(|l| l.starts_with("kex="));
    assert_eq!(kex, Some("kex=X25519MLKEM768"), "{trace}");
}

/// Every host the launcher talks to must still complete a handshake, whether
/// or not it supports the hybrid. Any HTTP status counts: only a transport
/// failure means the connection itself broke.
#[tokio::test]
#[ignore = "needs the network"]
async fn every_launcher_host_still_connects() {
    let client = Client::new().unwrap();
    let mut failed = Vec::new();
    for host in [
        "github.com",
        "release-assets.githubusercontent.com",
        "master-ut4.timiimit.com",
        "ut4stats.com",
        "utcustomcontent.com",
        "ut4pugs.us",
        "ut4ever.org",
        "www.hkant.nl",
    ] {
        match fetch_text(&client, &format!("https://{host}/"), 4 * 1024 * 1024).await {
            Err(ncp_net::NetError::Http(e)) => {
                println!("{host}: {e:?}");
                failed.push(host);
            }
            Err(e) => println!("{host}: connected ({e})"),
            Ok(_) => println!("{host}: connected"),
        }
    }
    assert!(failed.is_empty(), "no connection to {failed:?}");
}
