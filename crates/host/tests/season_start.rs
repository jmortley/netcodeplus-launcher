//! What arrives in the game's process, by being that process.
//!
//! This program is its own test double: it copies itself to where a made-up
//! installation has the game, lets the launcher's code get it ready and start
//! it, and the copy writes down the arguments it was given. So this has no test
//! harness, which would read those arguments as its own.

use std::path::Path;
use std::{env, fs};

use ncp_host::season::play::{prepare, start, PlayerName, Renderer};
use ncp_manifest::season::{SeasonPackage, Target};
use serde_json::json;
use sha2::{Digest as _, Sha256};

const TELLS: &str = "SEASON_TEST_TELLS";

fn main() {
    if let Some(path) = env::var_os(TELLS) {
        let words: Vec<String> = env::args().skip(1).collect();
        let name = env::var("UT_S6_PLAYER_NAME").unwrap_or_default();
        let told = json!({ "words": words, "name": name });
        fs::write(path, told.to_string()).expect("written");
        return;
    }
    let Some(target) = ncp_host::season::platform::host() else {
        println!("no game for this system: nothing to test");
        return;
    };
    for renderer in [Renderer::Dx11, Renderer::Dx12] {
        the_game_gets_one_renderer(target, renderer);
    }
    println!("test the_game_gets_one_renderer ... ok");
}

fn the_game_gets_one_renderer(target: Target, renderer: Renderer) {
    let desk = tempfile::tempdir().expect("a folder");
    let (game, profile) = (desk.path().join("game"), desk.path().join("profiles/329"));
    let told = desk.path().join("told.json");
    let put = |path: &str| {
        let at = game.join(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        if path == target.program() {
            fs::copy(env::current_exe().unwrap(), &at).unwrap();
        } else {
            fs::write(&at, path).unwrap();
            make_program(&at);
        }
        let bytes = fs::read(&at).unwrap();
        json!({
            "path": path,
            "content_sha256": format!("{:x}", Sha256::digest(&bytes)),
            "unpacked_bytes": bytes.len(),
        })
    };
    let mut names: Vec<&str> = target.paks().into_iter().collect();
    names.extend(target.programs());
    if !names.contains(&target.program()) {
        names.push(target.program());
    }
    let files: Vec<_> = names.into_iter().map(put).collect();
    let package: SeasonPackage = serde_json::from_value(json!({
        "archive_format": target.format(),
        "sha256": "0".repeat(64),
        "size_bytes": 1,
        "unpacked_size_bytes": 1,
        "files": files,
    }))
    .expect("a package");

    env::set_var(TELLS, &told);
    let plan = prepare(&game, &package, target, renderer, &profile).expect("ready");
    start(&plan, PlayerName::parse("quiet_fox.7").as_ref()).expect("started");
    env::remove_var(TELLS);

    let told: serde_json::Value = serde_json::from_slice(&fs::read(&told).unwrap()).unwrap();
    assert_eq!(told["name"], "quiet_fox.7");
    let words: Vec<&str> = told["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|word| word.as_str().unwrap())
        .collect();
    let expected = match (target, renderer) {
        (Target::Linux, _) => "-vulkan",
        (Target::Windows, Renderer::Dx11) => "-d3d11",
        (Target::Windows, Renderer::Dx12) => "-d3d12",
    };
    // Whatever else the engine takes for the choice of a renderer.
    let others = [
        "-d3d10", "-d3d11", "-d3d12", "-dx10", "-dx11", "-dx12", "-sm4", "-sm5", "-vulkan",
        "-opengl", "-opengl3", "-opengl4",
    ];
    let found: Vec<&str> = words
        .iter()
        .copied()
        .filter(|word| others.contains(&word.to_ascii_lowercase().as_str()))
        .collect();
    assert_eq!(found, [expected]);
    let user_dir = format!("-UserDir={}", profile.display());
    assert!(words.contains(&user_dir.as_str()));
    let given: Vec<&str> = plan
        .arguments()
        .iter()
        .map(|word| word.to_str().unwrap())
        .collect();
    assert_eq!(words, given);
}

fn make_program(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}
