#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_shell;
mod assets;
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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

actions!(hedgehog, [QuitApp]);

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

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

/// Thread-safe writer forwarding tracing output to both stderr and a bounded on-device log file
/// so release GUI builds (`windows_subsystem = "windows"`, Finder/Dock, `.desktop`) always keep
/// diagnostic logs when startup or GPU initialization fails.
#[derive(Clone)]
struct TeeLogWriter {
    file: Option<Arc<Mutex<std::fs::File>>>,
}

struct TeeLogGuard<'a> {
    file: Option<&'a Arc<Mutex<std::fs::File>>>,
}

impl std::io::Write for TeeLogGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(buf);
        if let Some(file) = self.file
            && let Ok(mut f) = file.lock()
        {
            let _ = f.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stderr().flush();
        if let Some(file) = self.file
            && let Ok(mut f) = file.lock()
        {
            let _ = f.flush();
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for TeeLogWriter {
    type Writer = TeeLogGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        TeeLogGuard {
            file: self.file.as_ref(),
        }
    }
}

fn open_bounded_log_file() -> Option<(PathBuf, Arc<Mutex<std::fs::File>>)> {
    let dir = hedgehog_auth::LocalStore::default_data_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let log_path = dir.join("git-hedgehog.log");
    if let Ok(meta) = std::fs::metadata(&log_path)
        && meta.len() >= MAX_LOG_BYTES
    {
        let prev = dir.join("git-hedgehog.log.prev");
        let _ = std::fs::rename(&log_path, &prev);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok()?;
    Some((log_path, Arc::new(Mutex::new(file))))
}

fn install_panic_hook(log_file: Option<Arc<Mutex<std::fs::File>>>) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let ts = chrono::Utc::now().to_rfc3339();
        let line = format!("[{ts}] PANIC: {info}\n");
        if let Some(ref f) = log_file
            && let Ok(mut guard) = f.lock()
        {
            let _ = guard.write_all(line.as_bytes());
            let _ = guard.flush();
        }
        default_hook(info);
    }));
}

#[cfg(any(target_os = "linux", test))]
fn linux_has_display_env_vars(wayland: Option<&std::ffi::OsStr>, x11: Option<&std::ffi::OsStr>) -> bool {
    wayland.is_some_and(|v| !v.is_empty()) || x11.is_some_and(|v| !v.is_empty())
}

#[cfg(target_os = "linux")]
fn linux_has_display_env() -> bool {
    linux_has_display_env_vars(
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        std::env::var_os("DISPLAY").as_deref(),
    )
}

fn report_startup_error(err: &str, log_path: Option<&Path>, allow_gui_dialog: bool) {
    let log_hint = log_path
        .map(|p| format!("\n\nDiagnostic log:\n{}", p.display()))
        .unwrap_or_default();
    let msg = format!(
        "GitHedgehog could not open its application window (check GPU/graphics drivers).\n\nError: {err}{log_hint}"
    );
    tracing::error!("{msg}");
    if !allow_gui_dialog {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBoxW(
                h_wnd: *mut core::ffi::c_void,
                lp_text: *const u16,
                lp_caption: *const u16,
                u_type: u32,
            ) -> i32;
        }
        const MB_OK: u32 = 0x0000_0000;
        const MB_ICONERROR: u32 = 0x0000_0010;
        let text: Vec<u16> = std::ffi::OsStr::new(&msg).encode_wide().chain(Some(0)).collect();
        let caption: Vec<u16> = std::ffi::OsStr::new("GitHedgehog Startup Error")
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe {
            let _ = MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        // Pass message out-of-band via `argv` so quotes, backslashes, or newlines in error text
        // can never break AppleScript parsing.
        let _ = std::process::Command::new("osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "display dialog (item 1 of argv) with title \"GitHedgehog Startup Error\" buttons {\"OK\"} default button 1 with icon stop",
                "-e",
                "end run",
                "--",
                &msg,
            ])
            .status();
    }
    #[cfg(target_os = "linux")]
    {
        if !linux_has_display_env() {
            return;
        }
        // `zenity --error` exits 0 on OK, 1 on Esc/window-close, 5 on timeout; only fall back to
        // `kdialog` when `zenity` could not run or failed to display (not when user dismissed it).
        let shown = std::process::Command::new("zenity")
            .args([
                "--error",
                "--no-markup",
                "--title=GitHedgehog Startup Error",
                "--text",
                &msg,
            ])
            .status()
            .is_ok_and(|s| matches!(s.code(), Some(0 | 1 | 5)));
        if !shown {
            let _ = std::process::Command::new("kdialog")
                .args(["--title", "GitHedgehog Startup Error", "--error", &msg])
                .status();
        }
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

    // 3. Local on-device store path resolution.
    let _store = hedgehog_auth::LocalStore::new();

    // 4. Async Tokio worker runtime initialization (same configuration as GUI startup).
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .map_err(|e| format!("tokio runtime init failed: {e}"))?;
    drop(rt);

    // 5. Native Git binary detection + end-to-end GitEngine smoke check against a temporary repo.
    // Use `GitEngine::init_repo`, which scrubs external `GIT_DIR` / `GIT_WORK_TREE` variables
    // so `--self-check` can never accidentally initialize or modify a caller's repository.
    let _git_bin =
        hedgehog_core::git_exec::detect_git_binary().map_err(|e| format!("git binary check failed: {e}"))?;
    let probe_dir = std::env::temp_dir().join(format!(
        "git-hedgehog-self-check-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let smoke = (|| -> Result<(), String> {
        let engine = hedgehog_core::GitEngine::init_repo(&probe_dir, "main")
            .map_err(|e| format!("GitEngine::init_repo failed: {e}"))?;
        let wt_head = engine
            .working_tree_status_with_head()
            .map_err(|e| format!("working_tree_status_with_head failed: {e}"))?;
        let cfg_snap = engine.read_repo_config();
        let _summary = engine.build_summary(&wt_head, cfg_snap, None);
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&probe_dir);
    smoke
}

enum CliAction {
    Exit(i32),
    Launch(Option<PathBuf>),
}

fn parse_cli_args() -> CliAction {
    let mut after_double_dash = false;
    let mut repo_arg: Option<PathBuf> = None;
    for arg in std::env::args_os().skip(1) {
        if !after_double_dash {
            let s = arg.to_string_lossy();
            match s.as_ref() {
                "--" => {
                    after_double_dash = true;
                    continue;
                }
                "--version" | "-V" => {
                    #[cfg(target_os = "windows")]
                    attach_parent_console_if_available();
                    let mut stdout = std::io::stdout().lock();
                    let _ = writeln!(stdout, "git-hedgehog {}", env!("CARGO_PKG_VERSION"));
                    let _ = stdout.flush();
                    return CliAction::Exit(0);
                }
                "--help" | "-h" => {
                    #[cfg(target_os = "windows")]
                    attach_parent_console_if_available();
                    let mut stdout = std::io::stdout().lock();
                    let _ = writeln!(
                        stdout,
                        "GitHedgehog {}\n\nUsage:\n  git-hedgehog [OPTIONS] [--] [REPO_PATH]\n\nOptions:\n  -V, --version       Print version information\n      --self-check    Verify bundled assets, startup components, and Git integration\n  -h, --help          Print help information",
                        env!("CARGO_PKG_VERSION")
                    );
                    let _ = stdout.flush();
                    return CliAction::Exit(0);
                }
                "--self-check" => {
                    #[cfg(target_os = "windows")]
                    attach_parent_console_if_available();
                    return match run_self_check() {
                        Ok(()) => {
                            let mut stdout = std::io::stdout().lock();
                            let _ =
                                writeln!(stdout, "git-hedgehog {} self-check ok", env!("CARGO_PKG_VERSION"));
                            let _ = stdout.flush();
                            CliAction::Exit(0)
                        }
                        Err(err) => {
                            let mut stderr = std::io::stderr().lock();
                            let _ = writeln!(stderr, "git-hedgehog self-check failed: {err}");
                            let _ = stderr.flush();
                            CliAction::Exit(1)
                        }
                    };
                }
                // macOS LaunchServices passes `-psn_*` when launched from Finder.
                other if other.starts_with("-psn_") => continue,
                other if other.starts_with('-') => {
                    #[cfg(target_os = "windows")]
                    attach_parent_console_if_available();
                    let mut stderr = std::io::stderr().lock();
                    let _ = writeln!(
                        stderr,
                        "Unknown option '{other}'. Run `git-hedgehog --help` for usage."
                    );
                    let _ = stderr.flush();
                    return CliAction::Exit(2);
                }
                _ => {}
            }
        }
        // Ignore macOS LaunchServices process serial number flag (`-psn_0_...`).
        if cfg!(target_os = "macos") && arg.to_str().is_some_and(|s| s.starts_with("-psn_")) {
            continue;
        }
        if repo_arg.is_none() {
            let path = PathBuf::from(arg);
            // Resolve file arguments to their parent directory (matching drag-and-drop), handling
            // bare filenames like `README.md` whose `.parent()` is `Some("")` by falling back to CWD,
            // while preserving nonexistent paths so `restore_tabs` surfaces a clear error toast.
            let target = if path.is_file() {
                path.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
            } else {
                path
            };
            repo_arg = Some(target);
        }
    }
    CliAction::Launch(repo_arg)
}

fn main() {
    let initial_repo_arg = match parse_cli_args() {
        CliAction::Exit(code) => {
            if code != 0 {
                std::process::exit(code);
            }
            return;
        }
        CliAction::Launch(repo) => repo,
    };

    let (log_path, log_file) = match open_bounded_log_file() {
        Some((p, f)) => (Some(p), Some(f)),
        None => (None, None),
    };
    install_panic_hook(log_file.clone());

    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(TeeLogWriter { file: log_file })
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    #[cfg(target_os = "linux")]
    if !linux_has_display_env() {
        report_startup_error(
            "No graphical display server detected (neither WAYLAND_DISPLAY nor DISPLAY is set).",
            log_path.as_deref(),
            false,
        );
        i18n::flush_prefs();
        std::process::exit(1);
    }

    let log_path_for_err = log_path.clone();
    let exit_code = Arc::new(AtomicI32::new(0));
    let exit_code_run = Arc::clone(&exit_code);
    gpui_kit::application()
        .with_assets(HedgehogAssets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            // `gpui_platform_linux` silently falls back to `HeadlessConnection` when DISPLAY or
            // WAYLAND_DISPLAY is unreachable, where `open_window()` succeeds and the event loop
            // runs forever with no visible window. Fail fast with exit code 1 instead.
            if cfg!(target_os = "linux") && cx.compositor_name().eq_ignore_ascii_case("headless") {
                report_startup_error(
                    "Could not connect to a Wayland or X11 display server (no graphical display available).",
                    log_path_for_err.as_deref(),
                    false,
                );
                i18n::flush_prefs();
                std::process::exit(1);
            }

            gpui_kit::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            crate::theme::apply_tooltip_theme_colors(false, cx);

            // Always flush pending preference writes on app quit (especially on macOS, where
            // `[NSApp terminate:]` invokes `on_app_quit` and calls `exit(0)` without returning
            // from `.run(...)`).
            cx.on_app_quit(|_| async {
                i18n::flush_prefs();
            })
            .detach();

            type MainAppSlot = std::rc::Rc<std::cell::RefCell<Option<WeakEntity<GitHedgehogApp>>>>;
            let main_app: MainAppSlot = std::rc::Rc::new(std::cell::RefCell::new(None));

            // Route macOS Cmd+Q and Menu Bar Quit through `request_close` so unsaved
            // code-editor and 3-way merge-conflict drafts are protected instead of silently lost.
            // Use `if cfg!` so this block is always type-checked on Windows/Linux builds too.
            if cfg!(target_os = "macos") {
                cx.bind_keys([KeyBinding::new("cmd-q", QuitApp, None)]);
                cx.set_menus(vec![
                    Menu::new("GitHedgehog").items(vec![MenuItem::action("Quit GitHedgehog", QuitApp)]),
                ]);
            }
            let main_app_for_quit = std::rc::Rc::clone(&main_app);
            cx.on_action(move |_: &QuitApp, cx| {
                // Defer outside GPUI's `App::dispatch_action` active-window borrow so checking
                // unsaved drafts can never collide with an already-borrowed window handle and
                // fall back to quitting without confirmation.
                let slot = std::rc::Rc::clone(&main_app_for_quit);
                cx.defer(move |cx| {
                    let target = slot.borrow().clone();
                    if let Some(weak_app) = target
                        && let Some(app_entity) = weak_app.upgrade()
                    {
                        let can_quit = app_entity.update(cx, |app, cx| app.request_close(cx));
                        if !can_quit {
                            return;
                        }
                    }
                    cx.quit();
                });
            });

            let bounds = Bounds::centered(None, size(px(1420.0), px(880.0)), cx);
            let options = WindowOptions {
                // Sets X11 WM_CLASS / Wayland xdg_toplevel app_id to match `StartupWMClass=git-hedgehog`.
                app_id: Some("git-hedgehog".into()),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(1024.0), px(660.0))),
                ..TitleBar::window_options()
            };

            let repo_arg = initial_repo_arg.clone();
            let err_log_path = log_path_for_err.clone();
            let main_app_for_open = std::rc::Rc::clone(&main_app);
            let open_task = gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("GitHedgehog");
                let app_entity = cx.new(|cx| GitHedgehogApp::new(repo_arg, window, cx));
                *main_app_for_open.borrow_mut() = Some(app_entity.downgrade());
                let app_for_close = app_entity.clone();
                window.on_window_should_close(cx, move |window, cx| {
                    app_for_close.update(cx, |app, cx| app.request_window_close(window, cx))
                });
                app_entity
            });
            let exit_code_err = Arc::clone(&exit_code_run);
            cx.spawn(async move |cx| {
                if let Err(err) = open_task.await {
                    report_startup_error(&err.to_string(), err_log_path.as_deref(), true);
                    exit_code_err.store(1, Ordering::SeqCst);
                    i18n::flush_prefs();
                    // Quit explicitly because `QuitMode::LastWindowClosed` only fires when an
                    // opened window closes; without `quit()`, a failed startup hangs headlessly.
                    if cfg!(target_os = "macos") {
                        std::process::exit(1);
                    } else {
                        cx.update(|cx| cx.quit());
                    }
                }
            })
            .detach();

            cx.activate(true);
        });

    i18n::flush_prefs();
    let code = exit_code.load(Ordering::SeqCst);
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::{linux_has_display_env_vars, run_self_check};
    use std::ffi::OsStr;

    #[::core::prelude::v1::test]
    fn self_check_verifies_assets_clients_runtime_and_git() {
        run_self_check().expect("headless self-check must pass");
    }

    #[::core::prelude::v1::test]
    fn linux_display_env_detection_requires_non_empty_wayland_or_x11() {
        assert!(!linux_has_display_env_vars(None, None));
        assert!(!linux_has_display_env_vars(
            Some(OsStr::new("")),
            Some(OsStr::new(""))
        ));
        assert!(linux_has_display_env_vars(Some(OsStr::new("wayland-0")), None));
        assert!(linux_has_display_env_vars(None, Some(OsStr::new(":0"))));
        assert!(linux_has_display_env_vars(
            Some(OsStr::new("")),
            Some(OsStr::new(":1"))
        ));
    }
}
