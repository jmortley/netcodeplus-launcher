//! The game type the game's Practice Session window opens on.
//!
//! That window selects the game type saved as `GameType` in
//! `[UTMenu.UTMenuBotmatchCW]` of `UnrealTournament.ini`; when the saved one
//! is not in its list it takes the first, and the aim trainer's game type
//! sorts first (`UTMenu/Classes/UTMenuStartMatchCW.uc`, patch 469f RC7,
//! lines 104-119). The game then saves the aim trainer's game type, with one
//! of its maps. So after the aim trainer, or on an install that never saved
//! a game type, a player's Practice Session opens on the aim trainer and its
//! menu.
//!
//! [`reset`] puts PG's choice back (Deathmatch on `DM-Deck16][`), right
//! before a normal Play, never before the aim trainer's own start: when the
//! saved game type is the aim trainer's, or when none is saved and the aim
//! trainer is in the install. Any other saved game type is the player's
//! choice and stays.

use super::boundary::Closed;
use super::check;
use super::ini::IniDoc;
use super::preset::SettingsFile;
use super::tune::{self, Edit, TuneError, When};

/// The Practice Session window's settings section.
pub const SECTION: &str = "UTMenu.UTMenuBotmatchCW";

/// The aim trainer's game class.
pub const TRAINER_GAME: &str = "AimTrainer.ATGame";

/// The aim trainer's file in `System` whose presence means it is installed.
pub const TRAINER_INT: &str = "AimTrainer.int";

/// PG's game type for the window, as the preset sets it.
pub const GAME_TYPE: &str = "Botpack.DeathMatchPlus";

/// PG's map for the window, as the preset sets it.
pub const MAP: &str = "DM-Deck16][.unr";

/// The edits that put PG's choice back in `doc` (the game's
/// `UnrealTournament.ini`), or `None` when the saved game type stays.
/// `trainer` says whether the aim trainer is in the install.
#[must_use]
pub fn edits(doc: &IniDoc, trainer: bool) -> Option<[Edit<'static>; 2]> {
    let reset = match doc.get(SECTION, "GameType") {
        Some(saved) => check::as_read(saved).eq_ignore_ascii_case(TRAINER_GAME),
        None => trainer,
    };
    reset.then(|| {
        [("GameType", GAME_TYPE), ("Map", MAP)].map(|(key, value)| Edit {
            file: SettingsFile::UnrealTournament,
            section: SECTION,
            when: When::AddSection,
            key,
            value: value.to_string(),
        })
    })
}

/// Put PG's choice back in the `UnrealTournament.ini` of the game in use
/// when [`edits`] says so; every other line stays as it is. Read and written
/// inside the boundary (`inside`), through [`tune::apply`]. Returns the game
/// type that was
/// saved (`Some(None)` when none was), or `None` when nothing changed. A
/// game without the file is left alone.
///
/// # Errors
///
/// As [`tune::apply`].
pub fn reset(inside: &Closed<'_>) -> Result<Option<Option<String>>, TuneError> {
    let system = inside.game().join("System");
    let path = system.join(SettingsFile::UnrealTournament.name());
    let doc = match IniDoc::load(&path) {
        Ok(doc) => doc,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(TuneError::Io {
                action: "read",
                path,
                source,
            })
        }
    };
    let Some(edits) = edits(&doc, system.join(TRAINER_INT).is_file()) else {
        return Ok(None);
    };
    let saved = doc
        .get(SECTION, "GameType")
        .map(|v| v.trim_ascii().to_string());
    tune::apply(inside, &edits)?;
    Ok(Some(saved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ut99::boundary::testing::{guarded_system, System};

    /// [`reset`] inside a test guard of the game whose `System` is `system`.
    fn reset_in(system: &std::path::Path) -> Result<Option<Option<String>>, TuneError> {
        guarded_system(system, reset)
    }
    use std::fs;

    fn system(game: &str, trainer: bool) -> System {
        let dir = System::new();
        fs::write(dir.path().join("UnrealTournament.ini"), game).unwrap();
        if trainer {
            fs::write(dir.path().join(TRAINER_INT), "[Public]\r\n").unwrap();
        }
        dir
    }

    fn game_ini(dir: &System) -> String {
        fs::read_to_string(dir.path().join("UnrealTournament.ini")).unwrap()
    }

    const BEFORE: &str = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n";

    #[test]
    fn the_aim_trainer_saved_as_game_type_is_put_back() {
        for saved in [
            "AimTrainer.ATGame",
            "aimtrainer.atgame",
            " AIMTRAINER.ATGAME ",
        ] {
            let game = format!(
                "{BEFORE}[UTMenu.UTMenuBotmatchCW]\r\nMap=DM-Agony.unr\r\nGameType={saved}\r\nOther=1\r\n\r\n[X]\r\nY=2\r\n"
            );
            let dir = system(&game, true);
            assert_eq!(
                reset_in(dir.path()).unwrap(),
                Some(Some(saved.trim().to_string()))
            );
            assert_eq!(
                game_ini(&dir),
                format!(
                    "{BEFORE}[UTMenu.UTMenuBotmatchCW]\r\nMap=DM-Deck16][.unr\r\nGameType=Botpack.DeathMatchPlus\r\nOther=1\r\n\r\n[X]\r\nY=2\r\n"
                )
            );
        }
    }

    #[test]
    fn another_saved_game_type_is_the_player_s_and_stays() {
        let game = format!(
            "{BEFORE}[UTMenu.UTMenuBotmatchCW]\r\nMap=CTF-Face.unr\r\nGameType=Botpack.CTFGame\r\n"
        );
        let dir = system(&game, true);
        let before = fs::read(dir.path().join("UnrealTournament.ini")).unwrap();
        assert_eq!(reset_in(dir.path()).unwrap(), None);
        assert_eq!(
            fs::read(dir.path().join("UnrealTournament.ini")).unwrap(),
            before
        );
    }

    #[test]
    fn nothing_saved_gets_pg_s_choice_only_with_the_aim_trainer_installed() {
        for (game, added) in [
            (BEFORE.to_string(), "[UTMenu.UTMenuBotmatchCW]\r\nGameType=Botpack.DeathMatchPlus\r\nMap=DM-Deck16][.unr\r\n"),
            (
                format!("{BEFORE}[UTMenu.UTMenuBotmatchCW]\r\nMap=DM-Agony.unr\r\n"),
                "",
            ),
        ] {
            let dir = system(&game, true);
            assert_eq!(reset_in(dir.path()).unwrap(), Some(None));
            let after = game_ini(&dir);
            assert!(after.contains("GameType=Botpack.DeathMatchPlus\r\n"), "{after}");
            assert!(after.contains("Map=DM-Deck16][.unr\r\n"), "{after}");
            assert!(!after.contains("DM-Agony"), "{after}");
            if !added.is_empty() {
                assert!(after.ends_with(added), "{after}");
            }
            // Without the aim trainer: left alone.
            let dir = system(&game, false);
            assert_eq!(reset_in(dir.path()).unwrap(), None);
            assert_eq!(game_ini(&dir), game);
        }
    }

    #[test]
    fn a_game_without_the_file_is_left_alone() {
        let dir = System::new();
        fs::write(dir.path().join(TRAINER_INT), "").unwrap();
        assert_eq!(reset_in(dir.path()).unwrap(), None);
        assert!(!dir.path().join("UnrealTournament.ini").exists());
    }
}
