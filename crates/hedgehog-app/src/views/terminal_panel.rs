use crate::state::GitHedgehogApp;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::*;

/// Embedded Cross-Platform Multi-Session Terminal Panel (Worktree-aware, bounded RAM scrollback).
pub fn render_terminal_panel(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let Some(repo) = app.active_repo() else {
        return div().into_any_element();
    };

    let tabs: Vec<(usize, String, bool)> = repo
        .terminals
        .iter()
        .enumerate()
        .map(|(i, t)| (i, t.title.clone(), i == repo.active_terminal_idx))
        .collect();

    let lines = repo
        .terminals
        .get(repo.active_terminal_idx)
        .map(|t| {
            let all = t.lines();
            let start = all.len().saturating_sub(180);
            all[start..].to_vec()
        })
        .unwrap_or_default();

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
                                .child(">_ TERMINAL"),
                        )
                        .children(tabs.into_iter().map(|(i, title, active)| {
                            let btn = Button::new(("term-tab", i)).xsmall().label(title);
                            let btn = if active { btn.secondary() } else { btn.ghost() };
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(r) = this.active_repo_mut() {
                                    r.active_terminal_idx = i;
                                }
                                cx.notify();
                            }))
                        }))
                        .child(
                            Button::new("term-new")
                                .ghost()
                                .xsmall()
                                .label("+ Shell")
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
                                .label("Clear")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(r) = this.active_repo_mut()
                                        && let Some(t) = r.terminals.get(r.active_terminal_idx)
                                    {
                                        t.clear();
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("term-hide")
                                .ghost()
                                .xsmall()
                                .label("×")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_terminal = false;
                                    cx.notify();
                                })),
                        ),
                ),
        )
        // Output Area
        .child(
            div()
                .id("terminal-output-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .p_2()
                        .gap(px(1.))
                        .children(lines.into_iter().map(|line| {
                            div()
                                .w_full()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0xD6E2F5))
                                .child(if line.is_empty() { " ".to_string() } else { line })
                        })),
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
                        .label("Run")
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
