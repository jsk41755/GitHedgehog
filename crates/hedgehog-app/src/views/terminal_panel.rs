use crate::state::GitHedgehogApp;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Embedded Cross-Platform Multi-Session Terminal Panel (Worktree-aware, virtualized 2,000-line scrollback).
pub fn render_terminal_panel(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let Some(repo) = app.active_repo() else {
        return div().into_any_element();
    };

    let tabs: Vec<(usize, String, bool, bool, bool)> = repo
        .terminals
        .iter()
        .enumerate()
        .map(|(i, t)| {
            (
                i,
                t.title.clone(),
                i == repo.active_terminal_idx,
                t.is_starting(),
                t.has_exited(),
            )
        })
        .collect();

    let active_tab = repo.terminals.get(repo.active_terminal_idx);
    let active_term = active_tab.and_then(|t| t.session.clone());
    let active_starting = active_tab.is_some_and(|t| t.is_starting());
    let active_exited = active_tab.is_some_and(|t| t.has_exited());
    let active_title = active_tab
        .map(|t| t.title.clone())
        .unwrap_or_else(|| "main".to_string());
    let active_cwd_display = active_tab
        .map(|t| t.cwd.display().to_string())
        .unwrap_or_else(|| repo.engine.repo_path.display().to_string());
    let active_pending_count = active_tab.map(|t| t.pending_commands.len()).unwrap_or(0);
    let active_term_weak = active_term.as_ref().map(Arc::downgrade);
    let last_size_atomic = Arc::clone(&repo.last_terminal_size);
    let resize_rt = Arc::clone(&app.runtime);
    let (lines, widest_line) = active_term
        .as_ref()
        .map(|t| t.lines_arc_with_widest())
        .unwrap_or_else(|| {
            if active_starting {
                let mut msg = vec![format!(
                    "{} ({active_cwd_display})...",
                    l.t("Starting shell in", "셸 시작 중")
                )];
                if active_pending_count > 0 {
                    msg.push(match l {
                        crate::i18n::AppLanguage::En => {
                            format!("Queued {active_pending_count} command(s) for this worktree...")
                        }
                        crate::i18n::AppLanguage::Ko => {
                            format!("이 작업 트리에 명령 {active_pending_count}개 실행 대기 중...")
                        }
                    });
                }
                let w = (!msg.is_empty()).then_some(0);
                (Arc::new(msg), w)
            } else {
                (Arc::new(Vec::new()), None)
            }
        });
    let line_count = lines.len();
    let scroll_handle = repo.terminal_scroll_handle.clone();
    let mono_font = cx.global::<Theme>().mono_font_family.clone();
    let repo_cwd = repo.engine.repo_path.clone();

    v_flex()
        .h(px(230.))
        .w_full()
        .bg(rgb(0x0A0E17))
        .border_t_1()
        .border_color(p.border)
        // Terminal Tab Bar
        .child(
            h_flex()
                .h(px(32.))
                .px_2()
                .gap_1p5()
                .items_center()
                .justify_between()
                .bg(p.bg_panel)
                .border_b_1()
                .border_color(p.border_subtle)
                .child(
                    h_flex()
                        .id("terminal-tabs-scroll")
                        .flex_1()
                        .min_w_0()
                        .overflow_x_scroll()
                        .gap_1()
                        .items_center()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.accent_amber)
                                .mr_1()
                                .child(l.t(">_ TERMINAL", ">_ 터미널")),
                        )
                        .children(tabs.into_iter().map(|(i, title, active, starting, exited)| {
                            let label = if starting {
                                format!("{title} [{}]", l.t("starting...", "시작 중..."))
                            } else if exited {
                                format!("{title} [{}]", l.t("exited", "종료됨"))
                            } else {
                                title
                            };
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .rounded_md()
                                .bg(if active {
                                    p.bg_elevated
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .child({
                                    let btn = Button::new(("term-tab", i)).xsmall().label(label);
                                    let btn = if active { btn.secondary() } else { btn.ghost() };
                                    btn.on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(r) = this.active_repo_mut() {
                                            r.active_terminal_idx = i;
                                            r.last_terminal_version = 0;
                                            r.last_terminal_size.store(0, Ordering::Relaxed);
                                        }
                                        cx.notify();
                                    }))
                                })
                                .child(
                                    Button::new(("term-tab-close", i))
                                        .ghost()
                                        .xsmall()
                                        .label("×")
                                        .tooltip(l.t("Close shell session", "셸 세션 종료"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.close_terminal_session(i, cx);
                                        })),
                                )
                        }))
                        .child(
                            div().flex_shrink_0().child(
                                Button::new("term-new")
                                    .ghost()
                                    .xsmall()
                                    .label(l.t("+ Shell", "+ 셸 추가"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let num =
                                            this.active_repo().map(|r| r.terminals.len() + 1).unwrap_or(1);
                                        this.spawn_terminal_session(
                                            format!("shell-{num}"),
                                            repo_cwd.clone(),
                                            cx,
                                        );
                                    })),
                            ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .child(quick_cmd_btn("qc-st", "git status", cx))
                        .child(quick_cmd_btn("qc-br", "git branch -vv", cx))
                        .child(quick_cmd_btn("qc-lg", "git log --oneline -15", cx))
                        .child(
                            Button::new("term-ctrl-c")
                                .warning()
                                .xsmall()
                                .label("Ctrl+C")
                                .tooltip(l.t(
                                    "Send SIGINT (Ctrl+C) to interrupt running command",
                                    "실행 중인 명령 중단 (SIGINT / Ctrl+C 전송)",
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.interrupt_active_terminal(cx);
                                })),
                        )
                        .when(active_exited, |row| {
                            row.child(
                                Button::new("term-restart")
                                    .primary()
                                    .xsmall()
                                    .label(l.t("Restart", "재시작"))
                                    .tooltip(l.t("Restart exited shell session", "종료된 셸 세션 재시작"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.restart_active_terminal(cx);
                                    })),
                            )
                        })
                        .child(
                            Button::new("term-clear")
                                .ghost()
                                .xsmall()
                                .label(l.t("Clear", "지우기"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(r) = this.active_repo_mut()
                                        && let Some(t) = r
                                            .terminals
                                            .get(r.active_terminal_idx)
                                            .and_then(|tab| tab.session.as_ref())
                                    {
                                        t.clear();
                                        r.last_terminal_version = t.output_version();
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("term-hide")
                                .ghost()
                                .xsmall()
                                .label("×")
                                .tooltip(l.t("Hide terminal panel", "터미널 패널 숨기기"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_terminal = false;
                                    cx.notify();
                                })),
                        ),
                ),
        )
        // Virtualized 2,000-line Output Area with automatic PTY resize tracking
        .child(
            div()
                .id("terminal-output-scroll")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_2()
                .py_1()
                .child(
                    canvas(
                        move |bounds, _, _| {
                            if let Some(ref weak) = active_term_weak
                                && let Some(term) = weak.upgrade()
                            {
                                let w = f32::from(bounds.size.width);
                                let h = f32::from(bounds.size.height);
                                if w > 80.0 && h > 34.0 {
                                    let cols = ((w - 16.0) / 7.2).floor().clamp(40.0, 320.0) as u16;
                                    let rows = ((h - 8.0) / 17.0).floor().clamp(8.0, 100.0) as u16;
                                    let prev = last_size_atomic.load(Ordering::Relaxed);
                                    let prev_rows = (prev >> 16) as u16;
                                    let prev_cols = (prev & 0xFFFF) as u16;
                                    if cols.abs_diff(prev_cols) >= 2 || rows.abs_diff(prev_rows) >= 1 {
                                        let packed = ((rows as u32) << 16) | (cols as u32);
                                        last_size_atomic.store(packed, Ordering::Relaxed);
                                        // Offload PTY ioctl / ConPTY ResizePseudoConsole off GPUI prepaint thread.
                                        let term_resize = Arc::clone(&term);
                                        resize_rt.spawn_blocking(move || term_resize.resize(rows, cols));
                                    }
                                }
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(
                    uniform_list("terminal-output-list", line_count, move |range, _, _| {
                        let lines = Arc::clone(&lines);
                        let font = mono_font.clone();
                        range
                            .map(|idx| {
                                let text = lines
                                    .get(idx)
                                    .filter(|s| !s.is_empty())
                                    .cloned()
                                    .unwrap_or_else(|| " ".to_string());
                                div()
                                    .h(px(17.))
                                    .pr_4()
                                    .font_family(font.clone())
                                    .text_xs()
                                    .text_color(rgb(0xD6E2F5))
                                    .whitespace_nowrap()
                                    .child(text)
                            })
                            .collect()
                    })
                    .track_scroll(&scroll_handle)
                    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                    .with_width_from_item(widest_line)
                    .size_full(),
                ),
        )
        // Command Input Row
        .child(
            h_flex()
                .h(px(34.))
                .px_2()
                .gap_2()
                .items_center()
                .bg(p.bg_surface)
                .border_t_1()
                .border_color(p.border_subtle)
                .child(
                    div()
                        .id("term-active-cwd-badge")
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(p.bg_elevated)
                        .border_1()
                        .border_color(p.border_subtle)
                        .text_xs()
                        .text_color(p.text_secondary)
                        .max_w(px(160.))
                        .truncate()
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(active_cwd_display.clone())
                                .build(window, cx)
                        })
                        .child(active_title),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.accent_green)
                        .child("$"),
                )
                .child(div().flex_1().child(Input::new(&app.terminal_input).xsmall()))
                .child(
                    Button::new("term-run-btn")
                        .primary()
                        .xsmall()
                        .label(l.t("Run", "실행"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let cmd = this.terminal_input.read(cx).value().to_string();
                            if !cmd.trim().is_empty() {
                                this.send_terminal_command(&cmd, cx);
                                this.terminal_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                            }
                        })),
                ),
        )
        .into_any_element()
}

fn quick_cmd_btn(id: &'static str, cmd: &'static str, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    Button::new(id)
        .ghost()
        .xsmall()
        .label(cmd)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.send_terminal_command(cmd, cx);
        }))
}
