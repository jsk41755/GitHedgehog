use crate::state::{GitHedgehogApp, WorkspaceView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::{ConflictChoice, ConflictSegment};
use std::sync::Arc;

/// 3-Way Merge Conflict Editor:
/// Side-by-side Current (HEAD), optional Base (diff3), and Incoming panels with
/// per-hunk choice buttons and a virtualized live Output preview + Save & Mark Resolved (`git add`).
pub fn render_merge_editor(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let Some(repo) = app.active_repo() else {
        return div().into_any_element();
    };
    let Some(cf) = repo.active_conflict.as_ref() else {
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(p.bg_base)
            .child(div().text_sm().text_color(p.text_muted).child(l.t(
                "No conflicted file selected.",
                "선택된 병합 충돌 파일이 없습니다.",
            )))
            .child(
                Button::new("merge-empty-back")
                    .secondary()
                    .small()
                    .label(l.t("← Back to File Status", "← 파일 상태로 돌아가기"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(r) = this.active_repo_mut() {
                            r.workspace_view = WorkspaceView::FileStatus;
                        }
                        cx.notify();
                    })),
            )
            .into_any_element();
    };

    let unresolved = cf.unresolved_count();
    let total = cf.total_conflicts();
    let saving_conflict = repo.is_saving_active_conflict();
    let output_lines: Arc<Vec<String>> = Arc::clone(&repo.conflict_output_lines);
    let output_widest = repo.conflict_output_widest;
    let output_scroll = repo.conflict_output_scroll_handle.clone();
    let output_count = output_lines.len();
    let mono_font = cx.global::<Theme>().mono_font_family.clone();
    let mono_preview = mono_font.clone();

    v_flex()
        .size_full()
        .bg(p.bg_base)
        // Top Header
        .child(
            h_flex()
                .h(px(42.))
                .px_3()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(p.bg_panel)
                .border_b_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("merge-back")
                                .secondary()
                                .xsmall()
                                .label(l.t("← File Status", "← 파일 상태"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(r) = this.active_repo_mut() {
                                        r.workspace_view = WorkspaceView::FileStatus;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child(format!(
                                    "{}: {}",
                                    l.t("3-Way Merge Editor", "3-Way 병합 편집기"),
                                    cf.path
                                )),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .py(px(2.))
                                .rounded_full()
                                .bg(if unresolved == 0 {
                                    p.accent_green
                                } else {
                                    p.accent_red
                                })
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0x0D111A))
                                .child(format!(
                                    "{} / {} {}",
                                    total - unresolved,
                                    total,
                                    l.t("resolved", "해결됨")
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1p5()
                        .child(
                            Button::new("merge-all-ours")
                                .secondary()
                                .xsmall()
                                .label(l.t("All Current", "모두 현재(HEAD)"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.resolve_all_conflicts(ConflictChoice::Current, cx);
                                })),
                        )
                        .child(
                            Button::new("merge-all-theirs")
                                .secondary()
                                .xsmall()
                                .label(l.t("All Incoming", "모두 수신(Incoming)"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.resolve_all_conflicts(ConflictChoice::Incoming, cx);
                                })),
                        )
                        .child(
                            Button::new("merge-reload-disk")
                                .secondary()
                                .xsmall()
                                .label(l.t("Reload", "다시 불러오기"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reload_active_conflict_from_disk(cx);
                                })),
                        )
                        .child(
                            Button::new("merge-save-resolved")
                                .primary()
                                .xsmall()
                                .disabled(unresolved > 0 || saving_conflict)
                                .label(if saving_conflict {
                                    l.t("Saving...", "저장 중...")
                                } else {
                                    l.t("Save & Mark Resolved", "저장 및 해결 완료")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_and_mark_resolved(cx);
                                })),
                        ),
                ),
        )
        // Upper Current / Optional Base / Incoming Conflict Hunks
        .child(
            div()
                .id("merge-hunks-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_3()
                        .children(cf.segments.iter().enumerate().map(|(seg_idx, seg)| {
                            match seg {
                                ConflictSegment::Clean(lines) => div()
                                    .w_full()
                                    .flex_shrink_0()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(p.bg_surface)
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(match l {
                                        crate::i18n::AppLanguage::En => {
                                            format!("… {} unchanged context line(s) …", lines.len())
                                        }
                                        crate::i18n::AppLanguage::Ko => {
                                            format!("… 변경 없는 컨텍스트 {}줄 …", lines.len())
                                        }
                                    })
                                    .into_any_element(),
                                ConflictSegment::Conflict(hunk) => {
                                    let hid = hunk.id;
                                    let choice = hunk.choice;
                                    let font = mono_font.clone();
                                    let font_base = mono_font.clone();
                                    let font_inc = mono_font.clone();
                                    v_flex()
                                        .id(("conflict-hunk", seg_idx))
                                        .w_full()
                                        .flex_shrink_0()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(if choice == ConflictChoice::Unresolved {
                                            p.accent_red
                                        } else {
                                            p.accent_green
                                        })
                                        .overflow_hidden()
                                        // Conflict Hunk Toolbar
                                        .child(
                                            h_flex()
                                                .h(px(32.))
                                                .px_3()
                                                .items_center()
                                                .justify_between()
                                                .bg(p.bg_elevated)
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(p.text_primary)
                                                        .child(format!(
                                                            "{} #{}",
                                                            l.t("Conflict", "충돌"),
                                                            hid + 1
                                                        )),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_1()
                                                        .child(choice_btn(
                                                            ("c-ours", hid),
                                                            l.t("Current", "현재"),
                                                            choice == ConflictChoice::Current,
                                                            hid,
                                                            ConflictChoice::Current,
                                                            cx,
                                                        ))
                                                        .child(choice_btn(
                                                            ("c-theirs", hid),
                                                            l.t("Incoming", "수신"),
                                                            choice == ConflictChoice::Incoming,
                                                            hid,
                                                            ConflictChoice::Incoming,
                                                            cx,
                                                        ))
                                                        .child(choice_btn(
                                                            ("c-both-cur", hid),
                                                            l.t("Both (Cur→Inc)", "둘 다 (현재→수신)"),
                                                            choice == ConflictChoice::BothCurrentFirst,
                                                            hid,
                                                            ConflictChoice::BothCurrentFirst,
                                                            cx,
                                                        ))
                                                        .child(choice_btn(
                                                            ("c-both-inc", hid),
                                                            l.t("Both (Inc→Cur)", "둘 다 (수신→현재)"),
                                                            choice == ConflictChoice::BothIncomingFirst,
                                                            hid,
                                                            ConflictChoice::BothIncomingFirst,
                                                            cx,
                                                        ))
                                                        .child({
                                                            let btn = Button::new(("c-custom", hid))
                                                                .xsmall()
                                                                .label(l.t("Custom", "직접 편집"));
                                                            let btn = if choice == ConflictChoice::Custom {
                                                                btn.primary()
                                                            } else {
                                                                btn.secondary()
                                                            };
                                                            btn.on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.open_custom_conflict_editor(
                                                                        hid, window, cx,
                                                                    );
                                                                },
                                                            ))
                                                        }),
                                                ),
                                        )
                                        // Side-by-side Current / Base (diff3) / Incoming code panes
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .child(
                                                    div()
                                                        .id(("c-ours-scroll", hid))
                                                        .flex_1()
                                                        .min_w_0()
                                                        .overflow_x_scroll()
                                                        .bg(p.conflict_ours_bg)
                                                        .border_r_1()
                                                        .border_color(p.border)
                                                        .child(
                                                            v_flex()
                                                                .p_2()
                                                                .child(
                                                                    div()
                                                                        .text_xs()
                                                                        .font_weight(FontWeight::BOLD)
                                                                        .text_color(p.accent_teal)
                                                                        .mb_1()
                                                                        .child(format!(
                                                                            "{} ({})",
                                                                            l.t("CURRENT", "현재"),
                                                                            hunk.current_label
                                                                        )),
                                                                )
                                                                .children(hunk.current_lines.iter().map(
                                                                    |line| {
                                                                        div()
                                                                            .font_family(font.clone())
                                                                            .text_xs()
                                                                            .whitespace_nowrap()
                                                                            .text_color(p.text_primary)
                                                                            .child(line.clone())
                                                                    },
                                                                )),
                                                        ),
                                                )
                                                .when_some(hunk.base_lines.as_ref(), |row, base| {
                                                    row.child(
                                                        div()
                                                            .id(("c-base-scroll", hid))
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_x_scroll()
                                                            .bg(p.bg_surface)
                                                            .border_r_1()
                                                            .border_color(p.border)
                                                            .child(
                                                                v_flex()
                                                                    .p_2()
                                                                    .child(
                                                                        div()
                                                                            .text_xs()
                                                                            .font_weight(FontWeight::BOLD)
                                                                            .text_color(p.text_muted)
                                                                            .mb_1()
                                                                            .child(l.t(
                                                                                "BASE (COMMON ANCESTOR)",
                                                                                "공통 조상 (BASE)",
                                                                            )),
                                                                    )
                                                                    .children(base.iter().map(|line| {
                                                                        div()
                                                                            .font_family(font_base.clone())
                                                                            .text_xs()
                                                                            .whitespace_nowrap()
                                                                            .text_color(p.text_secondary)
                                                                            .child(line.clone())
                                                                    })),
                                                            ),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .id(("c-inc-scroll", hid))
                                                        .flex_1()
                                                        .min_w_0()
                                                        .overflow_x_scroll()
                                                        .bg(p.conflict_theirs_bg)
                                                        .child(
                                                            v_flex()
                                                                .p_2()
                                                                .child(
                                                                    div()
                                                                        .text_xs()
                                                                        .font_weight(FontWeight::BOLD)
                                                                        .text_color(p.accent_amber)
                                                                        .mb_1()
                                                                        .child(format!(
                                                                            "{} ({})",
                                                                            l.t("INCOMING", "수신"),
                                                                            hunk.incoming_label
                                                                        )),
                                                                )
                                                                .children(hunk.incoming_lines.iter().map(
                                                                    |line| {
                                                                        div()
                                                                            .font_family(font_inc.clone())
                                                                            .text_xs()
                                                                            .whitespace_nowrap()
                                                                            .text_color(p.text_primary)
                                                                            .child(line.clone())
                                                                    },
                                                                )),
                                                        ),
                                                ),
                                        )
                                        .into_any_element()
                                }
                            }
                        })),
                ),
        )
        // Lower Pane: Virtualized Live Output Preview (O(visible rows) even on 100k-line files)
        .child(
            v_flex()
                .flex_shrink_0()
                .h(px(210.))
                .bg(p.bg_panel)
                .border_t_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .h(px(28.))
                        .px_3()
                        .items_center()
                        .bg(p.bg_surface)
                        .border_b_1()
                        .border_color(p.border_subtle)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.accent_green)
                                .child(l.t(
                                    "OUTPUT PREVIEW (LIVE MERGE RESULT)",
                                    "출력 미리보기 (실시간 병합 결과)",
                                )),
                        ),
                )
                .child(
                    div()
                        .id("merge-output-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .px_2()
                        .py_1()
                        .child(
                            uniform_list("merge-output-list", output_count, move |range, _, _| {
                                let lines = Arc::clone(&output_lines);
                                let font = mono_preview.clone();
                                range
                                    .map(|i| {
                                        let text = lines
                                            .get(i)
                                            .filter(|s| !s.is_empty())
                                            .map(|s| crate::views::diff_viewer::preview_text(s))
                                            .unwrap_or_else(|| " ".to_string());
                                        h_flex()
                                            .flex_shrink_0()
                                            .h(px(18.))
                                            .gap_2()
                                            .pr_4()
                                            .text_xs()
                                            .child(
                                                div()
                                                    .w(px(36.))
                                                    .flex_shrink_0()
                                                    .text_right()
                                                    .text_color(p.text_muted)
                                                    .child((i + 1).to_string()),
                                            )
                                            .child(
                                                div()
                                                    .font_family(font.clone())
                                                    .whitespace_nowrap()
                                                    .text_color(p.text_primary)
                                                    .child(text),
                                            )
                                    })
                                    .collect()
                            })
                            .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                            .with_width_from_item(output_widest)
                            .track_scroll(&output_scroll)
                            .size_full(),
                        ),
                ),
        )
        .into_any_element()
}

fn choice_btn(
    id: (&'static str, usize),
    label: &'static str,
    selected: bool,
    hunk_id: usize,
    choice: ConflictChoice,
    cx: &mut Context<GitHedgehogApp>,
) -> impl IntoElement {
    let btn = Button::new(id).xsmall().label(label);
    let btn = if selected { btn.primary() } else { btn.secondary() };
    btn.on_click(cx.listener(move |this, _, _, cx| {
        this.set_conflict_choice(hunk_id, choice, cx);
    }))
}
