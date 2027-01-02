//! Host-system I/O for the NetcodePlus launcher.
//!
//! This is the first crate in the workspace that touches the
//! filesystem. It owns narrow concerns:
//!
//! - [`state`]: read and write the persistent launcher state file
//!   (`installed.json`-style), with atomic write semantics.
//! - [`install`]: detect a local UT4 install and validate that a
//!   candidate root looks plausible.
//! - [`convergence_install`]: install and restore the optional, signed
//!   Convergence DLL package with transaction backups.
//!
//! Network I/O lives elsewhere (HTTPS fetch, pak download —
//! later phases); UI lives in the Tauri shell. This crate is purely
//! a thin, well-tested boundary between the on-disk world and the
//! pure-logic crates [`ncp_manifest`](https://docs.rs/ncp-manifest)
//! and [`ncp_planner`](https://docs.rs/ncp-planner).

pub mod compat;
pub mod config;
pub mod convergence_install;
pub mod disk;
pub mod dotnet;
pub mod editor;
pub mod editor_plugin;
pub mod elevate;
mod error;
pub mod extract;
mod fs_util;
pub mod install;
pub mod launch;
// Linux (Wine/Lutris) support — pure path/argv helpers. Compiled on every
// platform: the tests run on the Windows dev box + CI, and the Tauri commands
// `list_wine_runners` / `resolve_linux_launch` name `WineRunner` / `WineLaunch`
// in their (un-gated) signatures, so the types must resolve on Windows too.
pub mod linux;
pub mod lock_holders;
pub mod openal_install;
pub mod pak_install;
pub mod plugin_install;
pub mod repair;
#[cfg(feature = "season")]
pub mod season;
#[cfg(feature = "ut99")]
pub mod sens;
pub mod servers_seen;
pub mod shadow;
pub mod shortcut;
pub mod state;
pub mod stray;
pub mod swap;
#[cfg(feature = "ut2004")]
pub mod ut2004;
#[cfg(feature = "ut99")]
pub mod ut99;
#[cfg(feature = "season")]
pub mod vault;
mod zip_safety;

pub use crate::dotnet::windowsdesktop_runtime_present;
pub use crate::editor::{
    check_editor_install, editor_openssl_env, launch_editor_install, read_engine_stamp,
    read_modules_stamp, resolve_build_tree, EditorError, EditorInstall, SyncSource, SyncedPlugin,
};
pub use crate::editor_plugin::{
    build_tree_plugins, content_hash as editor_plugin_content_hash,
    install_zip as install_editor_plugin_zip, is_stock_plugin, plan_editor_plugin,
    plugin_dir as editor_plugin_dir, sideload_from_build as sideload_editor_plugin_from_build,
    zip_content_hash as editor_plugin_zip_content_hash, EditorPluginAction, EditorPluginDecision,
};
pub use crate::elevate::{
    dir_writable, run_elevated, shell_launch, shell_launch_args, ElevateError,
};
pub use crate::error::{Result, StateError};
pub use crate::extract::{
    extract_zip, find_editor_exe, find_installer_exe, total_uncompressed_size, ExtractError,
};
pub use crate::install::{
    check_install, default_download_dir, default_mod_paks_dir, detect, detect_installs,
    netcodeplus_dir, netcodeplus_status, play_install_from_shortcut, plugins_dir,
    ulticross_installed, DetectSource, DetectedInstall, LaunchProfile, NetcodePlusStatus,
    UtInstall,
};
pub use crate::launch::{
    affinity_presets, launch, logical_cpus, parse_mask_hex, priority_from_label, with_dx12,
    with_window_mode, AffinityPreset, LaunchOptions, LinuxLaunchSettings, Priority, DX12_ARG,
    WINDOWED_ARG,
};
pub use crate::lock_holders::{programs_holding_files_under, LockHolder};
pub use crate::openal_install::{
    install_openal_binaries, install_openal_binaries_verified, install_openal_config,
    install_openal_zip, openal_binaries_file_count, OpenalConfigSummary, OpenalInstallError,
    OpenalInstallSummary,
};
pub use crate::pak_install::{
    install_pak, pak_file_stamp, pak_on_disk_digest, remove_pak, rename_pak,
};
pub use crate::plugin_install::{
    install_plugin_zip, install_plugin_zip_verified, install_ut4ac_zip, install_ut4ac_zip_verified,
    plugin_content_hash, plugin_matches_zip, plugin_supports_env_auth, plugin_zip_content_hash,
    remove_ut4ac, ut4ac_dir, PluginInstallError, AUTH_ENV_VAR,
};
pub use crate::repair::{clear_cache_dir, ems_dir, webcache_dir};
pub use crate::shadow::{
    known_other_roots, remove_ut4ac_shadow, sanitize_child_path, scan_ut4ac_shadows,
    ut4ac_canonical_binaries_dir, ShadowFinding, ShadowLocation, ShadowRemoveError, ShadowVerdict,
    UT4AC_MODULE_DLLS,
};
pub use crate::shortcut::{
    create_desktop_shortcut, create_desktop_shortcut_with, detect_outdated_launcher,
    is_stale_pending, repoint_launcher_shortcut_if_present, schedule_delete_on_reboot,
    ShortcutError, ShortcutRepoint, LAUNCHER_SHORTCUT_NAME,
};
pub use crate::state::{
    AnticheatConsent, LauncherState, OnboardingState, PakStamp, DEFAULT_CHANNEL,
};
pub use crate::stray::{remove_stray, scan_strays, StrayKind, StrayPlugin, StrayRemoveError};
pub use crate::swap::{apply_binary_swap, swap_paths, SwapError};
#[cfg(feature = "ut99")]
pub use crate::ut99::{BuildOptions, InstalledBuild, Ut99State};

/// (Linux) Apply the default WebKitGTK DMABUF-renderer preference *before* the
/// webview process forks. WebKitGTK >= 2.42's DMABUF renderer white-screens on some
/// Linux GPU/driver stacks (AMD/Mesa, Wayland) with `EGL_BAD_PARAMETER`, so the safe
/// default is to disable it by setting `WEBKIT_DISABLE_DMABUF_RENDERER=1`.
///
/// Precedence: an explicit `WEBKIT_DISABLE_DMABUF_RENDERER` already in the
/// environment always wins (a CLI override); else the saved [`LauncherState`]
/// `linux_gpu_accel` opt-in (`Some(true)` leaves the GPU path on); else default to
/// disabling it. The state file is located the app-handle-free way (like Tauri's
/// `app_config_dir`: `<config>/<app_identifier>/state.json`), since no `AppHandle`
/// exists this early in startup. Edition 2021 → `set_var` is safe (a bump to
/// edition 2024 would require an `unsafe {}` block here).
#[cfg(target_os = "linux")]
pub fn apply_webview_dmabuf_default(app_identifier: &str) {
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_some() {
        return; // explicit env override always wins
    }
    let gpu_accel = dirs::config_dir()
        .map(|d| d.join(app_identifier).join("state.json"))
        .and_then(|p| crate::state::read(&p).ok().flatten())
        .and_then(|s| s.linux_gpu_accel)
        .unwrap_or(false);
    if !gpu_accel {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
}

/// Non-Linux stub: there is no WebKitGTK webview to configure.
#[cfg(not(target_os = "linux"))]
pub fn apply_webview_dmabuf_default(_app_identifier: &str) {}
