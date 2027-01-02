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
/// - Bottom Full-Width Bar: Commit Message + Amend / GPG Sign / Save Patch / Commit button
pub fn render_file_status_view(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let Some(repo) = app.active_repo() else {
        return div().size_full().bg(p.bg_base).into_any_element();
    };

    let conflicted = repo.status.conflicted.len();
    let repo_state = repo.summary.state;
    let staged = repo.status.staged.len();
    let unstaged = repo.status.unstaged.len();
    let orphaned_drafts = repo.orphaned_dirty_draft_paths(cx);
    let orphaned_conflict_drafts = repo.orphaned_dirty_conflict_paths();
    let amend = repo.amend_commit;
    let sign = repo.sign_commit;
    let can_commit = staged > 0 || amend;
    let l = app.language;
    let view = cx.entity().clone();
    let conflicts_view = view.clone();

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
                        // Conflicted files / active in-progress state banner (Merge / Cherry-Pick / Revert / Rebase)
                        .when(
                            conflicted > 0 || repo_state != hedgehog_core::RepoState::Clean,
                            |col| {
                                col.child(
                                    v_flex()
                                        .p_2()
                                        .bg(p.diff_del_bg)
                                        .border_b_1()
                                        .border_color(p.accent_red)
                                        .gap_1()
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_xs()
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(p.accent_red)
                                                        .child(if conflicted > 0 {
                                                            format!(
                                                                "{} ({conflicted})",
                                                                l.t("CONFLICTS", "충돌 파일")
                                                            )
                                                        } else {
                                                            repo_state.label().to_string()
                                                        }),
                                                )
                                                .when(
                                                    repo_state != hedgehog_core::RepoState::Clean,
                                                    |row| {
                                                        row.child(
                                                            h_flex()
                                                                .flex_shrink_0()
                                                                .gap_1()
                                                                .child(
                                                                    Button::new("fs-op-continue")
                                                                        .primary()
                                                                        .xsmall()
                                                                        .disabled(conflicted > 0)
                                                                        .label(l.t("Continue", "계속"))
                                                                        .on_click(cx.listener(
                                                                            |this, _, _, cx| {
                                                                                this.continue_repo_operation(cx);
                                                                            },
                                                                        )),
                                                                )
                                                                .child(
                                                                    Button::new("fs-op-abort")
                                                                        .danger()
                                                                        .xsmall()
                                                                        .label(l.t("Abort", "중단"))
                                                                        .on_click(cx.listener(
                                                                            |this, _, _, cx| {
                                                                                this.abort_repo_operation(cx);
                                                                            },
                                                                        )),
                                                                ),
                                                        )
                                                    },
                                                ),
                                        )
                                        .when(conflicted > 0, |box_el| {
                                            box_el.child(
                                                uniform_list("fs-conflict-list", conflicted, move |range, _, cx| {
                                                    let Some(repo) = conflicts_view.read(cx).active_repo() else {
                                                        return Vec::new();
                                                    };
                                                    range
                                                        .filter_map(|i| {
                                                            let f = repo.status.conflicted.get(i)?;
                                                            let path = f.path.clone();
                                                            let view = conflicts_view.clone();
                                                            Some(
                                                                h_flex()
                                                                    .id(("fs-conflict", i))
                                                                    .h(px(24.))
                                                                    .px_1p5()
                                                                    .gap_1()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .child(
                                                                        div()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .truncate()
                                                                            .text_xs()
                                                                            .text_color(p.text_primary)
                                                                            .child(f.path.clone()),
                                                                    )
                                                                    .child(
                                                                        div().flex_shrink_0().child(
                                                                            Button::new(("fs-res", i))
                                                                                .danger()
                                                                                .xsmall()
                                                                                .label(l.t(
                                                                                    "3-Way Merge",
                                                                                    "3-Way 병합",
                                                                                ))
                                                                                .on_click(move |_, _, cx| {
                                                                                    view.update(cx, |this, cx| {
                                                                                        this.open_merge_conflict(
                                                                                            &path, cx,
                                                                                        );
                                                                                    })
                                                                                }),
                                                                        ),
                                                                    ),
                                                            )
                                                        })
                                                        .collect()
                                                })
                                                .w_full()
                                                .h(px(24. * conflicted.min(3) as f32)),
                                            )
                                        }),
                                )
                            },
                        )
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
                                                .child(format!(
                                                    "{} ({staged})",
                                                    l.t("Staged files", "스테이징된 파일")
                                                )),
                                        )
                                        .when(staged > 0, |r| {
                                            r.child(
                                                Button::new("fs-unstage-all")
                                                    .ghost()
                                                    .xsmall()
                                                    .label(l.t("Unstage all", "모두 해제"))
                                                    .on_click(
                                                        cx.listener(|this, _, _, cx| this.unstage_all(cx)),
                                                    ),
                                            )
                                        }),
                                )
                                .child(file_list(staged, true, &view)),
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
                                                .child(format!(
                                                    "{} ({unstaged})",
                                                    l.t("Unstaged files", "스테이징되지 않은 파일")
                                                )),
                                        )
                                        .when(unstaged > 0, |r| {
                                            r.child(
                                                Button::new("fs-stage-all")
                                                    .secondary()
                                                    .xsmall()
                                                    .label(l.t("Stage all", "모두 스테이징"))
                                                    .on_click(
                                                        cx.listener(|this, _, _, cx| this.stage_all(cx)),
                                                    ),
                                            )
                                        }),
                                )
                                .child(file_list(unstaged, false, &view)),
                        )
                        // ORPHANED UNSAVED DRAFTS (keeps dirty code/conflict drafts reachable after status clear)
                        .when(!orphaned_drafts.is_empty() || !orphaned_conflict_drafts.is_empty(), |col| {
                            let view_drafts = view.clone();
                            let view_conflicts = view.clone();
                            let total_orphaned =
                                orphaned_drafts.len() + orphaned_conflict_drafts.len();
                            col.child(
                                v_flex()
                                    .flex_shrink_0()
                                    .border_t_1()
                                    .border_color(p.border)
                                    .bg(p.bg_surface)
                                    .child(
                                        h_flex()
                                            .h(px(26.))
                                            .px_2p5()
                                            .items_center()
                                            .border_b_1()
                                            .border_color(p.border_subtle)
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(p.accent_amber)
                                                    .child(format!(
                                                        "{} ({})",
                                                        l.t("Unsaved drafts", "미저장 초안"),
                                                        total_orphaned
                                                    )),
                                            ),
                                    )
                                    .children(orphaned_drafts.into_iter().enumerate().map(|(i, path)| {
                                        let v = view_drafts.clone();
                                        let p_open = path.clone();
                                        h_flex()
                                            .id(("fs-draft", i))
                                            .w_full()
                                            .h(px(25.))
                                            .px_2()
                                            .gap_1p5()
                                            .items_center()
                                            .hover(|s| s.bg(p.bg_hover))
                                            .cursor_pointer()
                                            .on_click(move |_, _, cx| {
                                                v.update(cx, |this, cx| {
                                                    this.open_editor_draft_path(p_open.clone(), cx);
                                                });
                                            })
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(p.accent_amber)
                                                    .child("●"),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_xs()
                                                    .text_color(p.text_primary)
                                                    .child(path),
                                            )
                                    }))
                                    .children(orphaned_conflict_drafts.into_iter().enumerate().map(
                                        |(i, path)| {
                                            let v = view_conflicts.clone();
                                            let p_open = path.clone();
                                            h_flex()
                                                .id(("fs-conflict-draft", i))
                                                .w_full()
                                                .h(px(25.))
                                                .px_2()
                                                .gap_1p5()
                                                .items_center()
                                                .hover(|s| s.bg(p.bg_hover))
                                                .cursor_pointer()
                                                .on_click(move |_, _, cx| {
                                                    v.update(cx, |this, cx| {
                                                        this.open_merge_conflict(&p_open, cx);
                                                    });
                                                })
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(p.accent_red)
                                                        .child("●"),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_xs()
                                                        .text_color(p.text_primary)
                                                        .child(path),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_xs()
                                                        .text_color(p.text_muted)
                                                        .child("3-Way"),
                                                )
                                        },
                                    )),
                            )
                        }),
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
                                .label(if amend {
                                    l.t("☑ Amend", "☑ 커밋 수정")
                                } else {
                                    l.t("☐ Amend", "☐ 커밋 수정")
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_amend_commit(window, cx);
                                })),
                        )
                        .child(
                            Button::new("fs-sign")
                                .ghost()
                                .xsmall()
                                .label(if sign {
                                    l.t("🔒 GPG Sign", "🔒 GPG 서명")
                                } else {
                                    l.t("GPG Sign", "GPG 서명")
                                })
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
                                .label(l.t("Save Patch", "패치 저장"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_input_modal(
                                        ModalKind::CreateCloudPatch,
                                        "",
                                        "",
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("fs-commit-submit")
                                .primary()
                                .small()
                                .disabled(!can_commit)
                                .label(if amend {
                                    l.t("Amend Commit", "커밋 수정 적용")
                                } else {
                                    l.t("Commit", "커밋")
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_changes(window, cx);
                                })),
                        ),
                )
                .child(Textarea::new(&app.commit_body_input).h(px(48.))),
        )
        .into_any_element()
}

fn file_list(count: usize, staged: bool, view: &Entity<GitHedgehogApp>) -> impl IntoElement {
    let id = if staged {
        "fs-staged-scroll"
    } else {
        "fs-unstaged-scroll"
    };
    let view = view.clone();
    uniform_list(id, count, move |range, _, cx| {
        let app = view.read(cx);
        let Some(repo) = app.active_repo() else {
            return Vec::new();
        };
        let files = if staged {
            &repo.status.staged
        } else {
            &repo.status.unstaged
        };
        range
            .filter_map(|idx| {
                let file = files.get(idx)?;
                let active = repo.active_diff_staged == staged
                    && repo
                        .active_file_diff
                        .as_ref()
                        .is_some_and(|d| d.path == file.path);
                Some(render_file_row(
                    id,
                    idx,
                    file,
                    staged,
                    active,
                    repo.is_path_dirty_draft(&file.path, cx),
                    app.palette,
                    app.language,
                    &view,
                ))
            })
            .collect()
    })
    .flex_1()
    .min_h_0()
    .w_full()
}

#[allow(clippy::too_many_arguments)]
fn render_file_row(
    prefix: &'static str,
    idx: usize,
    file: &FileChange,
    staged: bool,
    active: bool,
    has_unsaved_draft: bool,
    p: crate::theme::HedgehogPalette,
    l: crate::i18n::AppLanguage,
    view: &Entity<GitHedgehogApp>,
) -> AnyElement {
    let badge_color = match file.kind {
        FileChangeKind::Added | FileChangeKind::Untracked => p.accent_green,
        FileChangeKind::Deleted => p.accent_red,
        FileChangeKind::Renamed | FileChangeKind::Copied => p.accent_purple,
        _ => p.accent_amber,
    };
    let is_untracked = file.kind == FileChangeKind::Untracked;
    let open_view = view.clone();
    let action_view = view.clone();
    let discard_view = view.clone();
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
        .on_click(move |_, _, cx| {
            open_view.update(cx, |this, cx| {
                this.open_working_file_diff(p_open.clone(), staged, is_untracked, cx);
            })
        })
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
                        .child(file.path.clone()),
                )
                .when(has_unsaved_draft, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(p.accent_amber)
                            .child("●"),
                    )
                }),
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
                            .tooltip(l.t("Discard changes", "변경 사항 버리기"))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                discard_view.update(cx, |this, cx| {
                                    this.discard_file(&p_disc, is_untracked, cx);
                                })
                            }),
                    )
                })
                .child(
                    Button::new((if staged { "fs-unstage" } else { "fs-stage" }, idx))
                        .ghost()
                        .xsmall()
                        .label(if staged { "−" } else { "+" })
                        .tooltip(if staged {
                            l.t("Unstage file", "스테이징 해제")
                        } else {
                            l.t("Stage file", "스테이징")
                        })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            action_view.update(cx, |this, cx| {
                                if staged {
                                    this.unstage_file(&p_act, cx);
                                } else {
                                    this.stage_file(&p_act, cx);
                                }
                            })
                        }),
                ),
        )
        .into_any_element()
}
