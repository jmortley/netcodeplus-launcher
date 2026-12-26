//! Reads a UT2004 manifest the way the launcher does, before it is signed:
//! `cargo run -p ncp-manifest --features ut2004 --example ut2004_check -- manifest.json`

use std::process::ExitCode;

use ncp_manifest::ut2004::Ut2004Manifest;

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: ut2004_check <manifest.json>");
        return ExitCode::from(2);
    };
    let checked = std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|json| Ut2004Manifest::parse_built_in(&json).map_err(|e| e.to_string()));
    match checked {
        Ok(m) => {
            println!(
                "ok: {} presets, {} content files, {} servers, sequence {}, expires {}",
                m.presets.len(),
                m.content.len(),
                m.servers.len(),
                m.sequence,
                m.expires_at
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("the launcher would refuse this manifest: {e}");
            ExitCode::FAILURE
        }
    }
}
