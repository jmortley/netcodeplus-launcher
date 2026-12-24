//! The command-line argument that joins a server.

use ncp_manifest::ut2004::is_server_address;

/// The game's URL argument for `address`, to play or to spectate; `None` when
/// the address could be read as anything more than one. The option is always
/// there: without it the game does what it did last (`SpectatorOnly` in
/// `User.ini`), so a player who had spectated would join as a spectator.
/// A server with a password asks for it in the game.
#[must_use]
pub fn argument(address: &str, spectate: bool) -> Option<String> {
    if !is_server_address(address) {
        return None;
    }
    Some(format!("{address}?SpectatorOnly={}", u8::from(spectate)))
}

#[cfg(test)]
mod tests {
    use super::argument;

    #[test]
    fn builds_the_games_url() {
        assert_eq!(
            argument("1.2.3.4:7777", false).as_deref(),
            Some("1.2.3.4:7777?SpectatorOnly=0")
        );
        assert_eq!(
            argument("1.2.3.4:7777", true).as_deref(),
            Some("1.2.3.4:7777?SpectatorOnly=1")
        );
    }

    #[test]
    fn refuses_anything_that_adds_options() {
        assert_eq!(argument("1.2.3.4:7777?Game=x.y", false), None);
        assert_eq!(argument("-exec=x", false), None);
    }
}
