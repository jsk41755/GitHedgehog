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

fn handle_cli_flags() -> bool {
    let Some(arg) = std::env::args_os().nth(1) else {
        return false;
    };
    let arg_str = arg.to_string_lossy();
    let output = match arg_str.as_ref() {
        "--version" | "-V" => Some(format!("git-hedgehog {}", env!("CARGO_PKG_VERSION"))),
        "--help" | "-h" => Some(format!(
            "GitHedgehog {}\n\nUsage:\n  git-hedgehog [OPTIONS] [REPO_PATH]\n\nOptions:\n  -V, --version    Print version information\n  -h, --help       Print help information",
            env!("CARGO_PKG_VERSION")
        )),
        _ => None,
    };
    let Some(text) = output else {
        return false;
    };
    #[cfg(target_os = "windows")]
    attach_parent_console_if_available();
    // Avoid panicking on broken pipes when invoked from Windows GUI subsystem shells.
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{text}");
    let _ = stdout.flush();
    true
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
    if handle_cli_flags() {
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
