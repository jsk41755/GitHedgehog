use crate::state::{GitHedgehogApp, ModalKind};
use crate::views::diff_viewer::render_working_diff_pane;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::{FileChange, FileChangeKind};

/// File Status Workspace:
/// - Left Column: Staged Files (top) + Unstaged Files (bottom) + Merge Conflict alert
/// - Right Column: Live Diff / Code Editor / Blame Pane (Hunk & Line staging)
/// - Bottom Full-Width Bar: Commit Message + Amend / GPG Sign / Cloud Patch / Commit button
pub fn render_file_status_view(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let Some(repo) = app.active_repo() else {
        return div().size_full().bg(p.bg_base).into_any_element();
    };

    let conflicted = repo.status.conflicted.clone();
    let staged = repo.status.staged.clone();
    let unstaged = repo.status.unstaged.clone();
    let amend = repo.amend_commit;
    let sign = repo.sign_commit;
    let can_commit = !staged.is_empty() || amend;
    let selected_path = repo.active_file_diff.as_ref().map(|d| d.path.clone());
    let selected_is_staged = repo.active_diff_staged;

    let staged_rows: Vec<AnyElement> = staged
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let active = selected_is_staged && selected_path.as_deref() == Some(f.path.as_str());
            render_file_row("st-staged", i, f.clone(), true, active, p, cx)
        })
        .collect();

    let unstaged_rows: Vec<AnyElement> = unstaged
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let active = !selected_is_staged && selected_path.as_deref() == Some(f.path.as_str());
            render_file_row("st-unstaged", i, f.clone(), false, active, p, cx)
        })
        .collect();

    v_flex()
        .size_full()
        .bg(p.bg_base)
        // Upper Split: Left File Lists | Right Live Diff & Editor
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                // LEFT COLUMN: Staged & Unstaged Files (Staged on top, Unstaged on bottom)
                .child(
                    v_flex()
                        .w(px(330.))
                        .flex_shrink_0()
                        .h_full()
                        .bg(p.bg_panel)
                        .border_r_1()
                        .border_color(p.border)
                        // Conflicted files alert banner
                        .when(!conflicted.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .p_2()
                                    .bg(p.diff_del_bg)
                                    .border_b_1()
                                    .border_color(p.accent_red)
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(p.accent_red)
                                            .child(format!("MERGE CONFLICTS ({})", conflicted.len())),
                                    )
                                    .children(conflicted.into_iter().enumerate().map(|(i, f)| {
                                        let path = f.path.clone();
                                        h_flex()
                                            .id(("fs-conflict", i))
                                            .h(px(24.))
                                            .px_1p5()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_xs()
                                                    .text_color(p.text_primary)
                                                    .child(f.path),
                                            )
                                            .child(
                                                Button::new(("fs-res", i))
                                                    .danger()
                                                    .xsmall()
                                                    .label("3-Way Merge")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.open_merge_conflict(&path, cx);
                                                    })),
                                            )
                                    })),
                            )
                        })
                        // TOP HALF: STAGED FILES
                        .child(
                            v_flex()
                                .flex_1()
                                .min_h_0()
                                .border_b_1()
                                .border_color(p.border)
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .h(px(30.))
                                        .px_2p5()
                                        .items_center()
                                        .justify_between()
                                        .bg(p.bg_surface)
                                        .border_b_1()
                                        .border_color(p.border_subtle)
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.accent_green)
                                                .child(format!("Staged files ({})", staged.len())),
                                        )
                                        .when(!staged.is_empty(), |r| {
                                            r.child(
                                                Button::new("fs-unstage-all")
                                                    .ghost()
                                                    .xsmall()
                                                    .label("Unstage all")
                                                    .on_click(
                                                        cx.listener(|this, _, _, cx| this.unstage_all(cx)),
                                                    ),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .id("fs-staged-scroll")
                                        .flex_1()
                                        .min_h_0()
                                        .w_full()
                                        .overflow_y_scroll()
                                        .child(v_flex().w_full().p_1p5().gap_0p5().children(staged_rows)),
                                ),
                        )
                        // BOTTOM HALF: UNSTAGED FILES
                        .child(
                            v_flex()
                                .flex_1()
                                .min_h_0()
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .h(px(30.))
                                        .px_2p5()
                                        .items_center()
                                        .justify_between()
                                        .bg(p.bg_surface)
                                        .border_b_1()
                                        .border_color(p.border_subtle)
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.text_secondary)
                                                .child(format!("Unstaged files ({})", unstaged.len())),
                                        )
                                        .when(!unstaged.is_empty(), |r| {
                                            r.child(
                                                Button::new("fs-stage-all")
                                                    .secondary()
                                                    .xsmall()
                                                    .label("Stage all")
                                                    .on_click(
                                                        cx.listener(|this, _, _, cx| this.stage_all(cx)),
                                                    ),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .id("fs-unstaged-scroll")
                                        .flex_1()
                                        .min_h_0()
                                        .w_full()
                                        .overflow_y_scroll()
                                        .child(v_flex().w_full().p_1p5().gap_0p5().children(unstaged_rows)),
                                ),
                        ),
                )
                // RIGHT COLUMN: LIVE DIFF / CODE EDITOR / BLAME
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(render_working_diff_pane(app, cx)),
                ),
        )
        // Bottom Full-Width Commit Bar
        .child(
            v_flex()
                .p_3()
                .gap_2()
                .bg(p.bg_panel)
                .border_t_2()
                .border_color(p.border)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&app.commit_summary_input).small()),
                        )
                        .child(
                            Button::new("fs-amend")
                                .ghost()
                                .xsmall()
                                .label(if amend { "☑ Amend" } else { "☐ Amend" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(r) = this.active_repo_mut() {
                                        r.amend_commit = !r.amend_commit;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("fs-sign")
                                .ghost()
                                .xsmall()
                                .label(if sign { "🔒 GPG Sign" } else { "GPG Sign" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(r) = this.active_repo_mut() {
                                        r.sign_commit = !r.sign_commit;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("fs-cloud-patch")
                                .secondary()
                                .xsmall()
                                .label("☁ Cloud Patch")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.modal_primary_input
                                        .update(cx, |s, cx| s.set_value("", window, cx));
                                    this.modal_secondary_input
                                        .update(cx, |s, cx| s.set_value("", window, cx));
                                    this.modal = ModalKind::CreateCloudPatch;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("fs-commit-submit")
                                .primary()
                                .small()
                                .disabled(!can_commit)
                                .label(if amend { "Amend Commit" } else { "Commit" })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_changes(window, cx);
                                })),
                        ),
                )
                .child(Textarea::new(&app.commit_body_input).h(px(48.))),
        )
        .into_any_element()
}

fn render_file_row(
    prefix: &'static str,
    idx: usize,
    file: FileChange,
    staged: bool,
    active: bool,
    p: crate::theme::HedgehogPalette,
    cx: &mut Context<GitHedgehogApp>,
) -> AnyElement {
    let badge_color = match file.kind {
        FileChangeKind::Added | FileChangeKind::Untracked => p.accent_green,
        FileChangeKind::Deleted => p.accent_red,
        FileChangeKind::Renamed | FileChangeKind::Copied => p.accent_purple,
        _ => p.accent_amber,
    };
    let is_untracked = file.kind == FileChangeKind::Untracked;
    let p_open = file.path.clone();
    let p_act = file.path.clone();
    let p_disc = file.path.clone();

    h_flex()
        .id((prefix, idx))
        .w_full()
        .flex_shrink_0()
        .h(px(25.))
        .px_2()
        .rounded_sm()
        .items_center()
        .justify_between()
        .bg(if active {
            p.bg_selected
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| s.bg(p.bg_hover))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_working_file_diff(p_open.clone(), staged, is_untracked, window, cx);
        }))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .w(px(16.))
                        .text_center()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(badge_color)
                        .child(file.kind.short_badge()),
                )
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(p.text_primary)
                        .child(file.path),
                ),
        )
        .child(
            h_flex()
                .gap_0p5()
                .when(!staged, |row| {
                    row.child(
                        Button::new(("fs-disc", idx))
                            .ghost()
                            .xsmall()
                            .label("↺")
                            .tooltip("Discard changes")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.discard_file(&p_disc, is_untracked, cx);
                            })),
                    )
                })
                .child(
                    Button::new((if staged { "fs-unstage" } else { "fs-stage" }, idx))
                        .ghost()
                        .xsmall()
                        .label(if staged { "−" } else { "+" })
                        .tooltip(if staged { "Unstage file" } else { "Stage file" })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if staged {
                                this.unstage_file(&p_act, cx);
                            } else {
                                this.stage_file(&p_act, cx);
                            }
                        })),
                ),
        )
        .into_any_element()
}
