use crate::state::{DiffViewMode, GitHedgehogApp};
use crate::theme::format_relative_time;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::{DiffHunk, DiffLineKind, FileDiff};

/// Interactive Diff Viewer (Inline & Split + Hunk/Line Stage/Discard + Built-in File Editor + Git Blame)
/// embedded directly inside the File Status workspace.
pub fn render_working_diff_pane(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let Some(repo) = app.active_repo() else {
        return div().into_any_element();
    };
    let Some(diff) = repo.active_file_diff.clone() else {
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(p.bg_base)
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child("Select a staged or unstaged file on the left"),
            )
            .child(div().text_xs().text_color(p.text_muted).child(
                "Inspect Inline/Split diffs, stage individual Hunks or Lines, edit files, or view Git Blame.",
            ))
            .into_any_element();
    };

    let mode = repo.diff_mode;
    let staged = repo.active_diff_staged;
    let untracked = repo.active_diff_untracked;
    let blame = repo.active_blame.clone();

    v_flex()
        .size_full()
        .bg(p.bg_base)
        // Top Header Bar
        .child(
            h_flex()
                .h(px(34.))
                .px_3()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(p.bg_surface)
                .border_b_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .px_1p5()
                                .rounded_sm()
                                .bg(if staged { p.accent_green } else { p.accent_amber })
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(if staged { "STAGED" } else { "UNSTAGED" }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(diff.path.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.accent_green)
                                .child(format!("+{}", diff.additions)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.accent_red)
                                .child(format!("-{}", diff.deletions)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(mode_btn(
                            "dm-inline",
                            "Inline",
                            mode == DiffViewMode::Inline,
                            DiffViewMode::Inline,
                            cx,
                        ))
                        .child(mode_btn(
                            "dm-split",
                            "Split",
                            mode == DiffViewMode::Split,
                            DiffViewMode::Split,
                            cx,
                        ))
                        .child(mode_btn(
                            "dm-editor",
                            "Edit File",
                            mode == DiffViewMode::Editor,
                            DiffViewMode::Editor,
                            cx,
                        ))
                        .child(mode_btn(
                            "dm-blame",
                            "Blame",
                            mode == DiffViewMode::Blame,
                            DiffViewMode::Blame,
                            cx,
                        )),
                ),
        )
        .child(div().flex_1().min_h_0().child(match mode {
            DiffViewMode::Inline => {
                render_inline_diff_interactive(&diff, staged, untracked, p, cx).into_any_element()
            }
            DiffViewMode::Split => render_split_diff_readonly(&diff, p).into_any_element(),
            DiffViewMode::Editor => render_file_editor(app, cx).into_any_element(),
            DiffViewMode::Blame => render_blame_view(&blame, p).into_any_element(),
        }))
        .into_any_element()
}

fn mode_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    target: DiffViewMode,
    cx: &mut Context<GitHedgehogApp>,
) -> impl IntoElement {
    let btn = Button::new(id).xsmall().label(label);
    let btn = if active { btn.primary() } else { btn.ghost() };
    btn.on_click(cx.listener(move |this, _, _, cx| {
        if let Some(r) = this.active_repo_mut() {
            r.diff_mode = target;
        }
        cx.notify();
    }))
}

fn render_inline_diff_interactive(
    diff: &FileDiff,
    staged: bool,
    untracked: bool,
    p: crate::theme::HedgehogPalette,
    cx: &mut Context<GitHedgehogApp>,
) -> impl IntoElement {
    if diff.is_binary {
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(p.text_muted)
            .child("Binary file changed — text diff unavailable.")
            .into_any_element();
    }

    let hunk_els: Vec<AnyElement> = diff
        .hunks
        .iter()
        .map(|hunk| render_hunk_block(hunk, staged, untracked, p, cx))
        .collect();

    v_flex()
        .id("inline-diff-scroll")
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .gap_3()
        .children(hunk_els)
        .into_any_element()
}

fn render_hunk_block(
    hunk: &DiffHunk,
    staged: bool,
    untracked: bool,
    p: crate::theme::HedgehogPalette,
    cx: &mut Context<GitHedgehogApp>,
) -> AnyElement {
    let hunk_idx = hunk.index;
    v_flex()
        .rounded_md()
        .border_1()
        .border_color(p.border)
        .overflow_hidden()
        .child(
            h_flex()
                .h(px(28.))
                .px_3()
                .items_center()
                .justify_between()
                .bg(p.bg_surface)
                .border_b_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_xs()
                        .text_color(p.accent_blue)
                        .child(hunk.header.clone()),
                )
                .when(!untracked, |el| {
                    el.child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("hunk-stage", hunk_idx))
                                    .secondary()
                                    .xsmall()
                                    .label(if staged { "Unstage Hunk" } else { "Stage Hunk" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.stage_or_unstage_hunk(hunk_idx, cx);
                                    })),
                            )
                            .when(!staged, |row| {
                                row.child(
                                    Button::new(("hunk-disc", hunk_idx))
                                        .danger()
                                        .xsmall()
                                        .label("Discard Hunk")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.discard_hunk(hunk_idx, cx);
                                        })),
                                )
                            }),
                    )
                }),
        )
        .children(hunk.lines.iter().enumerate().map(|(line_idx, line)| {
            let (bg, sign, sign_col) = match line.kind {
                DiffLineKind::Added => (p.diff_add_bg, "+", p.accent_green),
                DiffLineKind::Removed => (p.diff_del_bg, "-", p.accent_red),
                DiffLineKind::Context => (p.bg_base, " ", p.text_muted),
            };
            let actionable = !untracked && line.kind != DiffLineKind::Context;

            h_flex()
                .h(px(21.))
                .px_2()
                .items_center()
                .bg(bg)
                .text_xs()
                .child(
                    div()
                        .w(px(36.))
                        .text_right()
                        .pr_2()
                        .text_color(p.text_muted)
                        .child(line.old_line.map(|n| n.to_string()).unwrap_or_default()),
                )
                .child(
                    div()
                        .w(px(36.))
                        .text_right()
                        .pr_2()
                        .text_color(p.text_muted)
                        .child(line.new_line.map(|n| n.to_string()).unwrap_or_default()),
                )
                .child(
                    div()
                        .w(px(14.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(sign_col)
                        .child(sign),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.text_primary)
                        .child(line.content.clone()),
                )
                .when(actionable, |row| {
                    row.child(
                        Button::new(("line-act", hunk_idx * 100_000 + line_idx))
                            .ghost()
                            .xsmall()
                            .label(if staged { "− Line" } else { "+ Line" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.stage_or_unstage_line(hunk_idx, line_idx, cx);
                            })),
                    )
                })
        }))
        .into_any_element()
}

pub fn render_inline_diff_readonly(diff: &FileDiff, p: crate::theme::HedgehogPalette) -> impl IntoElement {
    if diff.is_binary {
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(p.text_muted)
            .child("Binary file changed.")
            .into_any_element();
    }
    v_flex()
        .id("ro-inline-diff-scroll")
        .size_full()
        .overflow_y_scroll()
        .p_2()
        .gap_2()
        .children(diff.hunks.iter().map(|hunk| {
            v_flex()
                .rounded_md()
                .border_1()
                .border_color(p.border)
                .overflow_hidden()
                .child(
                    div()
                        .px_2p5()
                        .py_1()
                        .bg(p.bg_surface)
                        .text_xs()
                        .text_color(p.accent_blue)
                        .child(hunk.header.clone()),
                )
                .children(hunk.lines.iter().map(|line| {
                    let (bg, sign, sign_col) = match line.kind {
                        DiffLineKind::Added => (p.diff_add_bg, "+", p.accent_green),
                        DiffLineKind::Removed => (p.diff_del_bg, "-", p.accent_red),
                        DiffLineKind::Context => (p.bg_base, " ", p.text_muted),
                    };
                    h_flex()
                        .h(px(20.))
                        .px_2()
                        .items_center()
                        .bg(bg)
                        .text_xs()
                        .child(
                            div()
                                .w(px(34.))
                                .text_right()
                                .pr_2()
                                .text_color(p.text_muted)
                                .child(line.old_line.map(|n| n.to_string()).unwrap_or_default()),
                        )
                        .child(
                            div()
                                .w(px(34.))
                                .text_right()
                                .pr_2()
                                .text_color(p.text_muted)
                                .child(line.new_line.map(|n| n.to_string()).unwrap_or_default()),
                        )
                        .child(
                            div()
                                .w(px(14.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(sign_col)
                                .child(sign),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_color(p.text_primary)
                                .child(line.content.clone()),
                        )
                }))
        }))
        .into_any_element()
}

pub fn render_split_diff_readonly(diff: &FileDiff, p: crate::theme::HedgehogPalette) -> impl IntoElement {
    v_flex()
        .id("split-diff-scroll")
        .size_full()
        .overflow_y_scroll()
        .p_2()
        .gap_2()
        .children(diff.hunks.iter().map(|hunk| {
            v_flex()
                .rounded_md()
                .border_1()
                .border_color(p.border)
                .overflow_hidden()
                .child(
                    div()
                        .px_2p5()
                        .py_1()
                        .bg(p.bg_surface)
                        .text_xs()
                        .text_color(p.accent_blue)
                        .child(hunk.header.clone()),
                )
                .children(hunk.lines.iter().map(|line| {
                    let (left_num, left_txt, left_bg, right_num, right_txt, right_bg) = match line.kind {
                        DiffLineKind::Context => (
                            line.old_line.map(|n| n.to_string()).unwrap_or_default(),
                            line.content.clone(),
                            p.bg_base,
                            line.new_line.map(|n| n.to_string()).unwrap_or_default(),
                            line.content.clone(),
                            p.bg_base,
                        ),
                        DiffLineKind::Removed => (
                            line.old_line.map(|n| n.to_string()).unwrap_or_default(),
                            line.content.clone(),
                            p.diff_del_bg,
                            String::new(),
                            String::new(),
                            p.bg_surface,
                        ),
                        DiffLineKind::Added => (
                            String::new(),
                            String::new(),
                            p.bg_surface,
                            line.new_line.map(|n| n.to_string()).unwrap_or_default(),
                            line.content.clone(),
                            p.diff_add_bg,
                        ),
                    };

                    h_flex()
                        .h(px(20.))
                        .text_xs()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .px_2()
                                .items_center()
                                .bg(left_bg)
                                .border_r_1()
                                .border_color(p.border_subtle)
                                .child(div().w(px(34.)).text_color(p.text_muted).child(left_num))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_color(p.text_primary)
                                        .child(left_txt),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .px_2()
                                .items_center()
                                .bg(right_bg)
                                .child(div().w(px(34.)).text_color(p.text_muted).child(right_num))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_color(p.text_primary)
                                        .child(right_txt),
                                ),
                        )
                }))
        }))
}

fn render_file_editor(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    v_flex()
        .size_full()
        .p_3()
        .gap_2()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Built-in Code Editor — edit directly and save to disk"),
                )
                .child(
                    Button::new("save-editor-btn")
                        .primary()
                        .xsmall()
                        .label("Save File")
                        .on_click(cx.listener(|this, _, _, cx| this.save_editor_file(cx))),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .child(Textarea::new(&app.editor_textarea).h(px(420.))),
        )
}

fn render_blame_view(
    blame: &[hedgehog_core::BlameLine],
    p: crate::theme::HedgehogPalette,
) -> impl IntoElement {
    if blame.is_empty() {
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(p.text_muted)
            .child("Git Blame is unavailable for untracked or empty files.")
            .into_any_element();
    }

    v_flex()
        .id("blame-scroll")
        .size_full()
        .overflow_y_scroll()
        .p_2()
        .children(blame.iter().map(|b| {
            h_flex()
                .h(px(21.))
                .px_2()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(p.border_subtle)
                .text_xs()
                .child(
                    div()
                        .w(px(62.))
                        .text_color(p.accent_blue)
                        .child(b.short_oid.clone()),
                )
                .child(
                    div()
                        .w(px(110.))
                        .truncate()
                        .text_color(p.accent_coral)
                        .child(b.author.clone()),
                )
                .child(
                    div()
                        .w(px(66.))
                        .text_color(p.text_muted)
                        .child(format_relative_time(b.timestamp)),
                )
                .child(
                    div()
                        .w(px(34.))
                        .text_right()
                        .text_color(p.text_muted)
                        .child(b.line_no.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_color(p.text_primary)
                        .child(b.content.clone()),
                )
        }))
        .into_any_element()
}
