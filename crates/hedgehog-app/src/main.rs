#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_shell;
mod assets;
mod deeplink;
mod i18n;
mod state;
mod theme;
mod views;

use crate::assets::HedgehogAssets;
use crate::state::GitHedgehogApp;
use gpui_kit::component::TitleBar;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;

use std::io::Write as _;

#[cfg(target_os = "windows")]
fn attach_parent_console_if_available() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    // Attach to parent console when invoked from cmd/PowerShell without failing under pipes/GUI.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn run_self_check() -> Result<(), String> {
    // 1. Embedded brand PNG & SVG assets plus Lucide UI icons.
    let assets = HedgehogAssets;
    let png = assets
        .load(assets::HEDGEHOG_LOGO_PNG)
        .map_err(|e| format!("logo png load error: {e}"))?
        .ok_or_else(|| "missing embedded app-icon.png".to_string())?;
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("embedded app-icon.png has invalid PNG header".into());
    }
    for svg_path in [
        assets::HEDGEHOG_LOGO_SVG,
        assets::HEDGEHOG_MARK_SVG,
        gpui_kit::assets::IconName::GitBranch.path().as_ref(),
        gpui_kit::assets::IconName::Cloud.path().as_ref(),
        gpui_kit::assets::IconName::Tag.path().as_ref(),
        gpui_kit::assets::IconName::Globe.path().as_ref(),
    ] {
        let bytes = assets
            .load(svg_path)
            .map_err(|e| format!("asset '{svg_path}' load error: {e}"))?
            .ok_or_else(|| format!("missing embedded asset '{svg_path}'"))?;
        if bytes.is_empty() {
            return Err(format!("embedded asset '{svg_path}' is empty"));
        }
    }

    // 2. Theme palettes and localization helpers.
    let light = theme::HedgehogPalette::light();
    let dark = theme::HedgehogPalette::dark();
    if light.is_dark || !dark.is_dark {
        return Err("palette polarity self-check failed".into());
    }
    if i18n::AppLanguage::En.t("ok", "확인") != "ok" || i18n::AppLanguage::Ko.t("ok", "확인") != "확인"
    {
        return Err("localization self-check failed".into());
    }

    // 3. Backend config and lazy HTTP client construction (must NEVER panic even without OS CA certs).
    let cfg = hedgehog_auth::AppBackendConfig::load_from_code();
    let _cloud = hedgehog_auth::CloudClient::new(cfg);
    let _gh = hedgehog_auth::GitHubClient::new();

    // 4. Async Tokio worker runtime initialization (same configuration as GUI startup).
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .map_err(|e| format!("tokio runtime init failed: {e}"))?;
    drop(rt);

    // 5. Native Git binary detection + end-to-end GitEngine smoke check against a temporary repo.
    let git_bin =
        hedgehog_core::git_exec::detect_git_binary().map_err(|e| format!("git binary check failed: {e}"))?;
    let probe_dir = std::env::temp_dir().join(format!(
        "git-hedgehog-self-check-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&probe_dir).map_err(|e| format!("failed to create self-check temp dir: {e}"))?;
    let smoke = (|| -> Result<(), String> {
        let mut init = std::process::Command::new(&git_bin);
        init.args(["init", "-q"]).current_dir(&probe_dir);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            init.creation_flags(0x0800_0000);
        }
        let status = init
            .status()
            .map_err(|e| format!("failed to run git init: {e}"))?;
        if !status.success() {
            return Err(format!("git init exited with {status}"));
        }
        let engine =
            hedgehog_core::GitEngine::open(&probe_dir).map_err(|e| format!("GitEngine::open failed: {e}"))?;
        let wt_head = engine
            .working_tree_status_with_head()
            .map_err(|e| format!("working_tree_status_with_head failed: {e}"))?;
        let cfg_snap = engine.read_repo_config();
        let _summary = engine.build_summary(&wt_head, cfg_snap);
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&probe_dir);
    smoke
}

fn handle_cli_flags() -> Option<i32> {
    let arg = std::env::args_os().nth(1)?;
    let arg_str = arg.to_string_lossy();
    match arg_str.as_ref() {
        "--version" | "-V" => {
            #[cfg(target_os = "windows")]
            attach_parent_console_if_available();
            let mut stdout = std::io::stdout().lock();
            let _ = writeln!(stdout, "git-hedgehog {}", env!("CARGO_PKG_VERSION"));
            let _ = stdout.flush();
            Some(0)
        }
        "--help" | "-h" => {
            #[cfg(target_os = "windows")]
            attach_parent_console_if_available();
            let mut stdout = std::io::stdout().lock();
            let _ = writeln!(
                stdout,
                "GitHedgehog {}\n\nUsage:\n  git-hedgehog [OPTIONS] [REPO_PATH]\n\nOptions:\n  -V, --version       Print version information\n      --self-check    Verify bundled assets, startup components, and Git integration\n  -h, --help          Print help information",
                env!("CARGO_PKG_VERSION")
            );
            let _ = stdout.flush();
            Some(0)
        }
        "--self-check" => {
            #[cfg(target_os = "windows")]
            attach_parent_console_if_available();
            match run_self_check() {
                Ok(()) => {
                    let mut stdout = std::io::stdout().lock();
                    let _ = writeln!(stdout, "git-hedgehog {} self-check ok", env!("CARGO_PKG_VERSION"));
                    let _ = stdout.flush();
                    Some(0)
                }
                Err(err) => {
                    let mut stderr = std::io::stderr().lock();
                    let _ = writeln!(stderr, "git-hedgehog self-check failed: {err}");
                    let _ = stderr.flush();
                    Some(1)
                }
            }
        }
        _ => None,
    }
}

fn cli_initial_repo_path() -> Option<std::path::PathBuf> {
    std::env::args_os().skip(1).find_map(|arg| {
        let s = arg.to_string_lossy();
        if s.starts_with('-')
            || s.get(..14)
                .is_some_and(|p| p.eq_ignore_ascii_case("githedgehog://"))
        {
            return None;
        }
        let path = std::path::PathBuf::from(arg);
        path.exists().then_some(path)
    })
}

fn main() {
    // Package verification and CLI metadata flags should not register a URL scheme or initialize GPUI.
    if let Some(code) = handle_cli_flags() {
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    // If launched via `githedgehog://...` deep link while GitHedgehog is already open,
    // immediately restore/focus the existing window and exit cleanly without duplicating.
    if deeplink::handle_deeplink_handoff() {
        return;
    }
    deeplink::register_url_scheme();
    let initial_repo_arg = cli_initial_repo_path();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    gpui_kit::application()
        .with_assets(HedgehogAssets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            crate::theme::apply_tooltip_theme_colors(false, cx);

            let bounds = Bounds::centered(None, size(px(1420.0), px(880.0)), cx);
            let options = WindowOptions {
                // Sets X11 WM_CLASS / Wayland xdg_toplevel app_id to match `StartupWMClass=git-hedgehog`.
                app_id: Some("git-hedgehog".into()),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(1024.0), px(660.0))),
                ..TitleBar::window_options()
            };

            let repo_arg = initial_repo_arg.clone();
            gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("GitHedgehog");
                cx.new(|cx| {
                    let mut app = GitHedgehogApp::new(window, cx);
                    if let Some(path) = repo_arg {
                        app.open_repo_path(path, window, cx);
                    }
                    app
                })
            })
            .detach_and_log_err(cx);

            cx.activate(true);
        });
}

#[cfg(test)]
mod tests {
    use super::run_self_check;

    #[::core::prelude::v1::test]
    fn self_check_verifies_assets_clients_runtime_and_git() {
        run_self_check().expect("headless self-check must pass");
    }
}
