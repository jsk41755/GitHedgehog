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

fn main() {
    // Package verification should not register a URL scheme or initialize the window system.
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--version") {
        println!("git-hedgehog {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    // If launched via `githedgehog://...` deep link while GitHedgehog is already open,
    // immediately restore/focus the existing window and exit cleanly without duplicating.
    if deeplink::handle_deeplink_handoff() {
        return;
    }
    deeplink::register_url_scheme();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    gpui_kit::application()
        .with_assets(HedgehogAssets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            crate::theme::apply_tooltip_theme_colors(false, cx);

            let bounds = Bounds::centered(None, size(px(1420.0), px(880.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(1024.0), px(660.0))),
                ..TitleBar::window_options()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                window.set_window_title("GitHedgehog");
                cx.new(|cx| GitHedgehogApp::new(window, cx))
            })
            .detach_and_log_err(cx);

            cx.activate(true);
        });
}
