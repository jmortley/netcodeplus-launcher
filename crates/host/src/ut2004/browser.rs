//! Reading the public server list 333networks publishes for UT2004.
//!
//! Anyone can announce a server there, and its counts can be old or made up.
//! So only the addresses of servers said to have players are taken from it,
//! and each of those is then asked itself.

use std::net::Ipv4Addr;

use serde::Deserialize;

#[derive(Deserialize)]
struct Entry {
    ip: Ipv4Addr,
    hostport: u16,
    numplayers: u32,
    #[serde(default)]
    f_blacklist: u32,
}

/// The addresses (`ip:port`, the game port) of the servers the list says have
/// players, the busiest first, at most `most`. The list is
/// `[[server, …], {totals}]`; an entry that can't be read is left out.
///
/// # Errors
///
/// The text is not such a list.
pub fn busy(json: &str, most: usize) -> Result<Vec<String>, serde_json::Error> {
    let (entries, _totals): (Vec<serde_json::Value>, serde_json::Value) =
        serde_json::from_str(json)?;
    let mut busy: Vec<Entry> = entries
        .into_iter()
        .filter_map(|e| serde_json::from_value::<Entry>(e).ok())
        .filter(|e| e.numplayers > 0 && e.f_blacklist == 0)
        // The query goes to the port after the game port.
        .filter(|e| (1..u16::MAX).contains(&e.hostport) && is_public(e.ip))
        .collect();
    busy.sort_by_key(|e| std::cmp::Reverse(e.numplayers));
    let mut addresses: Vec<String> = Vec::new();
    for e in busy {
        let address = format!("{}:{}", e.ip, e.hostport);
        if addresses.len() < most && !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    Ok(addresses)
}

/// Whether the address is on the internet: a list must not make the launcher
/// talk to the player's own network.
fn is_public(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_usable_servers_with_players() {
        let json = r#"[[
            {"ip":"8.8.4.4","hostport":7777,"numplayers":2},
            {"ip":"74.91.119.155","hostport":7777,"numplayers":8,"f_blacklist":0,"new":"x"},
            {"ip":"8.8.4.4","hostport":7777,"numplayers":1},
            {"ip":"8.8.8.8","hostport":7777,"numplayers":0},
            {"ip":"192.168.0.1","hostport":7777,"numplayers":5},
            {"ip":"127.0.0.1","hostport":7777,"numplayers":5},
            {"ip":"100.64.0.1","hostport":7777,"numplayers":5},
            {"ip":"239.1.1.1","hostport":7777,"numplayers":5},
            {"ip":"8.8.8.8","hostport":0,"numplayers":5},
            {"ip":"8.8.8.8","hostport":65535,"numplayers":5},
            {"ip":"8.8.8.8","hostport":7777,"numplayers":5,"f_blacklist":1},
            {"ip":"evil.example","hostport":7777,"numplayers":5}
        ],{"players":8,"total":12}]"#;
        assert_eq!(
            busy(json, 10).unwrap(),
            ["74.91.119.155:7777", "8.8.4.4:7777"]
        );
        assert_eq!(busy(json, 1).unwrap(), ["74.91.119.155:7777"]);
        assert!(busy("<html>", 10).is_err());
        assert!(busy("{}", 10).is_err());
    }
}
