use crate::state::GitHedgehogApp;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use std::sync::Arc;

/// Embedded Cross-Platform Multi-Session Terminal Panel (Worktree-aware, virtualized 2,000-line scrollback).
pub fn render_terminal_panel(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let Some(repo) = app.active_repo() else {
        return div().into_any_element();
    };

    let tabs: Vec<(usize, String, bool)> = repo
        .terminals
        .iter()
        .enumerate()
        .map(|(i, t)| (i, t.title.clone(), i == repo.active_terminal_idx))
        .collect();

    let lines: Arc<Vec<String>> = Arc::new(
        repo.terminals
            .get(repo.active_terminal_idx)
            .map(|t| t.lines())
            .unwrap_or_default(),
    );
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
                        .gap_1()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.accent_amber)
                                .mr_1()
                                .child(l.t(">_ TERMINAL", ">_ 터미널")),
                        )
                        .children(tabs.into_iter().map(|(i, title, active)| {
                            h_flex()
                                .items_center()
                                .rounded_md()
                                .bg(if active {
                                    p.bg_elevated
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .child({
                                    let btn = Button::new(("term-tab", i)).xsmall().label(title);
                                    let btn = if active { btn.secondary() } else { btn.ghost() };
                                    btn.on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(r) = this.active_repo_mut() {
                                            r.active_terminal_idx = i;
                                            r.last_terminal_version = 0;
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
                            Button::new("term-new")
                                .ghost()
                                .xsmall()
                                .label(l.t("+ Shell", "+ 셸 추가"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let num = this.active_repo().map(|r| r.terminals.len() + 1).unwrap_or(1);
                                    this.spawn_terminal_session(format!("shell-{num}"), repo_cwd.clone(), cx);
                                })),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(quick_cmd_btn("qc-st", "git status", cx))
                        .child(quick_cmd_btn("qc-br", "git branch -vv", cx))
                        .child(quick_cmd_btn("qc-lg", "git log --oneline -15", cx))
                        .child(
                            Button::new("term-clear")
                                .ghost()
                                .xsmall()
                                .label(l.t("Clear", "지우기"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(r) = this.active_repo_mut()
                                        && let Some(t) = r.terminals.get(r.active_terminal_idx)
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
        // Virtualized 2,000-line Output Area
        .child(
            div()
                .id("terminal-output-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .px_2()
                .py_1()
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
                                    .w_full()
                                    .h(px(17.))
                                    .font_family(font.clone())
                                    .text_xs()
                                    .text_color(rgb(0xD6E2F5))
                                    .whitespace_nowrap()
                                    .child(text)
                            })
                            .collect()
                    })
                    .track_scroll(&scroll_handle)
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
