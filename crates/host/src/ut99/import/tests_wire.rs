//! The UT99 tab's side of the contract (`tests/wire`, run by
//! `npm run test:wire`): what the backend sends the tab is made here from
//! the real types, and what the tab sends back is read here as the commands
//! read it. With `NCP_WIRE_WRITE=1` the generated fixtures are written
//! instead of compared.

use std::fs;
use std::path::PathBuf;

use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use serde::Deserialize;
use serde_json::Value;

use super::apply::{choose, Pick, Unticked};
use super::plan::{Entry, GroupView, PackCopy, Preview, Question, Row};
use super::policy::Group;
use crate::ut99::switch::PreviousBuild;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/wire")
        .join(name)
}

/// `value` is the committed fixture `name`, compared as JSON (a checkout
/// may change its line ends).
fn generated(name: &str, value: &Value) {
    let path = fixture(name);
    if std::env::var_os("NCP_WIRE_WRITE").is_some() {
        let text = serde_json::to_string_pretty(value).expect("JSON") + "\n";
        fs::write(&path, text).expect("write the fixture");
        return;
    }
    let committed: Value =
        serde_json::from_str(&fs::read_to_string(&path).expect("read the fixture"))
            .expect("the fixture is JSON");
    assert_eq!(
        &committed,
        value,
        "{} is not what the backend sends; run this test with NCP_WIRE_WRITE=1 to write it",
        path.display()
    );
}

fn entry(section: &str, key: &str, now: &str, yours: &str) -> Entry {
    entry_in("User.ini", section, key, now, yours)
}

fn entry_in(file: &str, section: &str, key: &str, now: &str, yours: &str) -> Entry {
    Entry {
        file: file.into(),
        section: section.into(),
        key: key.into(),
        now: Some(now.into()),
        old: Some(yours.into()),
        yours: yours.into(),
    }
}

const IGPLUS_ROW: &str = "unit:igplus_crosshair";
const CROSSHAIR_ROW: &str = "unit:crosshairs";
const OPACITY_ROW: &str = "Botpack.ChallengeHUD/Opacity";

/// A list with the InstaGibPlus crosshair question (its key is not its
/// text; No writes PG's crosshair pick and count over this install's 3 and
/// 12), the crosshair list and pick that goes with it (with a pack of its
/// own), and a row without a question.
fn preview() -> Preview {
    let row = |id: &str, label: &str, entries: Vec<Entry>, question: Option<Question>| Row {
        id: id.into(),
        group: Group::CrosshairHud,
        label: label.into(),
        unit: question.is_some() || id == CROSSHAIR_ROW,
        entries,
        ticked: true,
        note: None,
        packs: Vec::new(),
        left_out: Vec::new(),
        lines: Vec::new(),
        question,
    };
    let crosshair = row(
        IGPLUS_ROW,
        "InstaGibPlus crosshair",
        vec![entry_in(
            "InstaGibPlus.ini",
            "ClientSettings",
            "CrosshairLayers[1]",
            "(bUse=False)",
            "(bUse=True)",
        )],
        Some(Question {
            text: "Use the crosshair from your other UT99?".into(),
            no_label: Some("No, use PG's crosshair".into()),
            no: vec![
                entry_in(
                    "InstaGibPlus.ini",
                    "ClientSettings",
                    "bUseCrosshairFactory",
                    "True",
                    "False",
                ),
                entry("Engine.HUD", "Crosshair", "3", "9"),
                entry("Botpack.ChallengeHUD", "CrosshairCount", "12", "20"),
            ],
            no_line:
                "The InstaGibPlus crosshair is switched off, so the game shows PG's crosshair."
                    .into(),
            with: vec![CROSSHAIR_ROW.into()],
            key: "crosshair-question-key-1".into(),
        }),
    );
    let mut crosshairs = row(
        CROSSHAIR_ROW,
        "Your crosshair list and pick",
        vec![
            entry("Engine.HUD", "Crosshair", "3", "1"),
            entry("Botpack.ChallengeHUD", "CrosshairCount", "12", "15"),
            entry(
                "Botpack.ChallengeHUD",
                "CrossHairs[1]",
                "CrossDot.CrossDot0",
                "MyXhair.Ring",
            ),
        ],
        None,
    );
    crosshairs.packs = vec![PackCopy {
        folder: "Textures".into(),
        name: "MyXhair.utx".into(),
        bytes: 2048,
    }];
    let opacity = row(
        OPACITY_ROW,
        "HUD opacity",
        vec![entry("Botpack.ChallengeHUD", "Opacity", "16", "12")],
        None,
    );
    Preview {
        source: "C:\\UnrealTournament".into(),
        found: vec!["User.ini".into(), "InstaGibPlus.ini".into()],
        unread: Vec::new(),
        digest: "c0ffee".into(),
        groups: vec![GroupView {
            group: Group::CrosshairHud,
            label: "Crosshair and HUD",
            rows: vec![crosshair, crosshairs, opacity],
            notes: Vec::new(),
        }],
        kept: Vec::new(),
        demos: false,
    }
}

#[test]
fn the_list_the_tab_reads_is_what_the_backend_sends() {
    generated(
        "import-preview.json",
        &serde_json::to_value(preview()).expect("JSON"),
    );
}

/// One case of `import-picks.json`: the rows the tab sends for its ticks
/// and answers, and its question rows left unticked (`ticked`, `answers`,
/// `clicks`: read by the tab's test only).
#[derive(Deserialize)]
struct PickCase {
    name: String,
    picks: Vec<Pick>,
    unticked: Vec<Unticked>,
}

/// What Import writes for each case of `import-picks.json`, by its name:
/// the rows the tab shows as written and the "After import" values it
/// shows are worked out from this (`import-choices.json`).
#[test]
fn the_rows_the_tab_sends_are_taken_by_import() {
    let text = fs::read_to_string(fixture("import-picks.json")).expect("read the fixture");
    let cases: Vec<PickCase> = serde_json::from_str(&text).expect("the tab's rows");
    let p = preview();
    let crosshair = &p.groups[0].rows[0];
    let crosshairs = &p.groups[0].rows[1];
    let question = crosshair.question.as_ref().expect("a question");
    assert_eq!(cases.len(), 6);
    let mut choices = serde_json::Map::new();
    for case in &cases {
        // The question row goes back ticked or unticked, with its key.
        let sent = case.picks.iter().any(|p| p.id == IGPLUS_ROW);
        let held: Vec<&Unticked> = case.unticked.iter().collect();
        if sent {
            assert!(held.is_empty(), "{}", case.name);
        } else {
            assert_eq!(
                held,
                [&Unticked {
                    id: IGPLUS_ROW.into(),
                    question: question.key.clone(),
                }],
                "{}",
                case.name
            );
        }
        let choice = choose(&p, &case.picks, &case.unticked)
            .unwrap_or_else(|e| panic!("{}: refused: {e:?}", case.name));
        let ids: Vec<&str> = choice.rows.iter().map(|c| c.row.id.as_str()).collect();
        let written = |id: &str| {
            choice
                .rows
                .iter()
                .find(|c| c.row.id == id)
                .map(|c| c.entries)
        };
        let held = "Your crosshair list and pick wasn't imported either, because it goes with the crosshair question.";
        match case.name.as_str() {
            "yes" => {
                assert_eq!(written(IGPLUS_ROW), Some(crosshair.entries.as_slice()));
                assert_eq!(written(CROSSHAIR_ROW), Some(crosshairs.entries.as_slice()));
                assert_eq!(choice.view().rows[1].packs, crosshairs.packs);
            }
            "no" => {
                assert_eq!(ids, [IGPLUS_ROW, OPACITY_ROW]);
                assert_eq!(written(IGPLUS_ROW), Some(question.no.as_slice()));
            }
            "unanswered" | "question unticked" => {
                assert_eq!(ids, [OPACITY_ROW], "{}", case.name);
                assert!(choice.unanswered, "{}", case.name);
                assert!(choice.lines.iter().any(|l| l == held), "{}", case.name);
            }
            "group unticked" => assert!(ids.is_empty()),
            "no question" => {
                assert_eq!(ids, [OPACITY_ROW]);
                assert!(case.picks.iter().all(|p| p.answer.is_none()));
            }
            other => panic!("unknown case {other}"),
        }
        choices.insert(
            case.name.clone(),
            serde_json::to_value(choice.view()).expect("JSON"),
        );
    }
    generated("import-choices.json", &Value::Object(choices));
}

#[test]
fn the_previous_build_the_tab_sends_back_is_what_the_backend_sends() {
    generated(
        "previous-build.json",
        &serde_json::to_value(PreviousBuild {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsX86,
            sha256: Sha256Digest::from_bytes([0xab; 32]),
            set_aside_at: Some(1_766_000_000),
            note: Some("set aside 2026-12-18 by Repair".into()),
            tree: Some("volume 2a7f, file 00c4".into()),
        })
        .expect("JSON"),
    );
}
