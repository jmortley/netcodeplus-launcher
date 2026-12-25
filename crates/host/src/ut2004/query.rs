//! Asking a UT2004 server what it is running and who is on it: the Unreal
//! Engine 2 query, over UDP on the port after the game port.

use std::io;
use std::net::{ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use serde::Serialize;

/// How long a server may take to answer.
const TIMEOUT: Duration = Duration::from_millis(1500);
/// How long to wait for more of the player list, which can come in parts.
const LIST_TIMEOUT: Duration = Duration::from_millis(500);
/// Most players read from one server. No UT2004 server holds this many, so
/// one that tells of more is not believed past it.
const MAX_ROSTER: usize = 128;

/// One player on a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Player {
    /// The name, without its colour codes.
    pub name: String,
    /// The score.
    pub score: i32,
    /// The team; `None` when the server doesn't tell one.
    pub team: Option<Team>,
}

/// A team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Team {
    /// Red.
    Red,
    /// Blue.
    Blue,
}

/// Who is on a server, and the score.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Roster {
    /// The players told of.
    pub list: Vec<Player>,
    /// The red team's score, on servers that tell it.
    pub red: Option<i32>,
    /// The blue team's score.
    pub blue: Option<i32>,
}

/// What a server says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Info {
    /// The server's own name, without its colour codes.
    pub name: String,
    /// The map running.
    pub map: String,
    /// The game type.
    pub game_type: String,
    /// Players on it.
    pub players: u32,
    /// Room for players.
    pub max_players: u32,
    /// How long the answer took.
    pub ping_ms: u32,
    /// Who they are. Empty when nobody is on it, or it didn't tell.
    pub roster: Roster,
}

/// Ask the server at `address` (`host:port`, the game port).
///
/// # Errors
///
/// No answer in time, any network error, or an answer that is not one.
pub fn info(address: &str) -> io::Result<Info> {
    let invalid = || io::Error::other("not a server address");
    let (host, port) = address.rsplit_once(':').ok_or_else(invalid)?;
    let port: u16 = port.parse().map_err(|_| invalid())?;
    let query_port = port.checked_add(1).ok_or_else(invalid)?;
    let server = (host, query_port)
        .to_socket_addrs()?
        .find(|a| a.is_ipv4())
        .ok_or_else(invalid)?;
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    // Connected, so only this server's packets are received.
    socket.connect(server)?;
    let started = Instant::now();
    socket.send(&[0x80, 0, 0, 0, 0])?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    let mut buf = [0; 4096];
    let len = socket.recv(&mut buf)?;
    let ping = started.elapsed().as_millis();
    let mut info = parse(&buf[..len]).ok_or_else(|| io::Error::other("unreadable answer"))?;
    info.ping_ms = u32::try_from(ping).unwrap_or(u32::MAX);
    if info.players > 0 {
        // Without the list the rest is still worth showing.
        let _ = ask_roster(&socket, info.players, &mut info.roster);
    }
    Ok(info)
}

/// Ask who is on the server, until all `players` are told of.
fn ask_roster(socket: &UdpSocket, players: u32, roster: &mut Roster) -> io::Result<()> {
    socket.send(&[0x80, 0, 0, 0, 2])?;
    socket.set_read_timeout(Some(LIST_TIMEOUT))?;
    let started = Instant::now();
    let mut buf = [0; 4096];
    let wanted = usize::try_from(players).map_or(MAX_ROSTER, |n| n.min(MAX_ROSTER));
    while roster.list.len() < wanted && started.elapsed() < TIMEOUT {
        let len = socket.recv(&mut buf)?;
        read_roster(&buf[..len], roster);
    }
    Ok(())
}

/// Read one part of the player list into `roster`: per player an id, the
/// name, ping, score and a number whose top bits are the team. Entries with
/// id 0 aren't players; two of them carry the team scores.
fn read_roster(reply: &[u8], roster: &mut Roster) {
    let mut r = Reader(reply);
    if r.take(4).is_none() || r.take(1) != Some(&[2]) {
        return;
    }
    let mut entry = || Some((r.u32()?, r.string()?, r.u32()?, r.u32()?, r.u32()?));
    while let Some((id, name, _ping, score, flags)) = entry() {
        let score = score.cast_signed();
        match (id, name.as_str()) {
            (0, "Red Team Score") => roster.red = Some(score),
            (0, "Blue Team Score") => roster.blue = Some(score),
            (0, _) => {}
            // Full: the team scores, which come last, are still read.
            _ if roster.list.len() >= MAX_ROSTER => {}
            _ => roster.list.push(Player {
                name,
                score,
                team: match flags >> 29 {
                    1 => Some(Team::Red),
                    2 => Some(Team::Blue),
                    _ => None,
                },
            }),
        }
    }
}

/// Read a reply to the info query: the 4-byte protocol number and the query
/// type, then the server id, address, both ports, and the fields of [`Info`].
fn parse(reply: &[u8]) -> Option<Info> {
    let mut r = Reader(reply);
    r.take(4)?;
    if r.take(1)? != [0] {
        return None;
    }
    r.u32()?; // server id
    r.string()?; // address, usually empty
    r.u32()?; // game port
    r.u32()?; // query port
    Some(Info {
        name: r.string()?,
        map: r.string()?,
        game_type: r.string()?,
        players: r.u32()?,
        max_players: r.u32()?,
        ping_ms: 0,
        roster: Roster::default(),
    })
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    /// The engine's "compact index": six bits in the first byte, below a
    /// more-follows bit and a sign bit, then seven bits a byte.
    fn compact(&mut self) -> Option<(bool, usize)> {
        let first = self.take(1)?[0];
        let mut value = usize::from(first & 0x3f);
        let mut more = first & 0x40 != 0;
        let mut shift = 6;
        while more {
            // No string here is long enough for a fourth byte.
            if shift > 13 {
                return None;
            }
            let next = self.take(1)?[0];
            value |= usize::from(next & 0x7f) << shift;
            more = next & 0x80 != 0;
            shift += 7;
        }
        Some((first & 0x80 != 0, value))
    }

    /// A string with its length first, the closing zero counted. A negative
    /// length is in UTF-16 units.
    fn string(&mut self) -> Option<String> {
        let (wide, len) = self.compact()?;
        let chars: Vec<char> = if !wide {
            self.take(len)?.iter().map(|&b| char::from(b)).collect()
        } else {
            let units: Vec<u16> = self
                .take(len * 2)?
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        };
        Some(plain(chars.into_iter()))
    }
}

/// The game's text without its colours, each an escape and three more
/// characters, and without other control characters.
fn plain(mut chars: impl Iterator<Item = char>) -> String {
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            chars.by_ref().take(3).for_each(drop);
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &[u8]) -> Vec<u8> {
        let len = u8::try_from(s.len() + 1).unwrap();
        let mut v = if len < 0x40 {
            vec![len]
        } else {
            vec![len & 0x3f | 0x40, len >> 6]
        };
        v.extend_from_slice(s);
        v.push(0);
        v
    }

    #[test]
    fn reads_an_answer() {
        let mut reply = vec![0x80, 0, 0, 0, 0, 0, 0, 0, 0];
        reply.extend(text(b""));
        reply.extend(7777u32.to_le_bytes());
        reply.extend(7778u32.to_le_bytes());
        reply.extend(text(b"\x1b\xff\x01\x01UFC \x1b\x01\x01\xffTAM"));
        reply.extend(text(b"DM-Rankin-FE2"));
        reply.extend(text(b"TeamArenaMaster"));
        reply.extend(6u32.to_le_bytes());
        reply.extend(8u32.to_le_bytes());
        let info = parse(&reply).unwrap();
        assert_eq!(info.name, "UFC TAM");
        assert_eq!(info.map, "DM-Rankin-FE2");
        assert_eq!((info.players, info.max_players), (6, 8));
        // Cut short anywhere, it is refused, never a panic.
        for len in 0..reply.len() {
            assert_eq!(parse(&reply[..len]), None);
        }
    }

    #[test]
    fn reads_long_and_wide_strings() {
        let long = [b'x'; 200];
        let mut reply = text(&long);
        reply.extend([0x83, b'h', 0, b'i', 0, 0, 0]);
        reply.extend(text(b"next"));
        let mut r = Reader(&reply);
        assert_eq!(r.string().unwrap().len(), 200);
        assert_eq!(r.string().unwrap(), "hi");
        assert_eq!(r.string().unwrap(), "next");
        assert_eq!(Reader(&[0xff; 9]).string(), None);
    }

    #[test]
    fn reads_who_is_playing() {
        let entry = |id: u32, name: &[u8], score: i32, flags: u32| {
            let mut v = id.to_le_bytes().to_vec();
            v.extend(text(name));
            v.extend(40u32.to_le_bytes());
            v.extend(score.to_le_bytes());
            v.extend(flags.to_le_bytes());
            v
        };
        let mut reply = vec![0x80, 0, 0, 0, 2];
        reply.extend(entry(18, b"\x1b\x01\x01SShooter", -3, 0x2000_0000));
        reply.extend(entry(17, b"ioX", 12, 0x4000_0000));
        reply.extend(entry(16, b"Watcher", 0, 0));
        reply.extend(entry(0, b"\x1b\n\xf5\nRed Team Score", 4, 0));
        reply.extend(entry(0, b"\x1b\n\xf5\nBlue Team Score", 7, 0));
        reply.extend(entry(0, b"Red", 0, 0));
        let mut roster = Roster::default();
        read_roster(&reply, &mut roster);
        assert_eq!((roster.red, roster.blue), (Some(4), Some(7)));
        let list: Vec<_> = roster
            .list
            .iter()
            .map(|p| (p.name.as_str(), p.score, p.team))
            .collect();
        assert_eq!(
            list,
            [
                ("Shooter", -3, Some(Team::Red)),
                ("ioX", 12, Some(Team::Blue)),
                ("Watcher", 0, None)
            ]
        );
        for len in 0..reply.len() {
            read_roster(&reply[..len], &mut Roster::default());
        }
    }

    #[test]
    fn a_server_cannot_fill_the_list_without_end() {
        let entry = |id: u32, name: &[u8], score: i32| {
            let mut v = id.to_le_bytes().to_vec();
            v.extend(text(name));
            v.extend(40u32.to_le_bytes());
            v.extend(score.to_le_bytes());
            v.extend(0u32.to_le_bytes());
            v
        };
        let mut roster = Roster::default();
        // More parts than any real server sends, each full of players.
        for part in 0..20u32 {
            let mut reply = vec![0x80, 0, 0, 0, 2];
            for n in 0..20 {
                reply.extend(entry(part * 20 + n + 1, b"x", 1));
            }
            read_roster(&reply, &mut roster);
        }
        assert_eq!(roster.list.len(), MAX_ROSTER);
        // The scores at the end of a full list still count.
        let mut reply = vec![0x80, 0, 0, 0, 2];
        reply.extend(entry(999, b"late", 1));
        reply.extend(entry(0, b"Red Team Score", 3));
        read_roster(&reply, &mut roster);
        assert_eq!(roster.list.len(), MAX_ROSTER);
        assert_eq!(roster.red, Some(3));
    }

    /// Asks a real server: `cargo test -- --ignored`, with its address in
    /// `UT2004_SERVER`.
    #[test]
    #[ignore = "needs the network"]
    fn asks_a_real_server() {
        let address = std::env::var("UT2004_SERVER").unwrap();
        println!("{:?}", info(&address).unwrap());
    }
}
