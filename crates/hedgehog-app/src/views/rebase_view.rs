use crate::state::{GitHedgehogApp, WorkspaceView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::RebaseAction;

/// Visual Interactive Rebase Planner:
/// Cycle commit action (pick / reword / squash / fixup / edit / drop),
/// reorder commits up/down, and execute / continue / skip / abort cleanly.
pub fn render_rebase_view(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let Some(repo) = app.active_repo() else {
        return div().into_any_element();
    };
    let onto = repo.rebase_onto.clone();
    let planned_branch = repo.rebase_branch.clone();
    let head_changed = !repo.rebase_head_oid.is_empty()
        && (repo.summary.head_branch != repo.rebase_branch
            || repo.summary.head_oid.as_deref() != Some(repo.rebase_head_oid.as_str()));
    let items = &repo.rebase_items;
    let len = items.len();
    let l = app.language;
    let paused = repo.summary.state == hedgehog_core::RepoState::Rebasing;
    let missing_subject = items
        .iter()
        .any(|i| i.action == RebaseAction::Reword && i.new_message.is_none());
    let branch_display = planned_branch.as_deref().unwrap_or("HEAD");

    v_flex()
        .size_full()
        .bg(p.bg_base)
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
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("rb-back")
                                .secondary()
                                .xsmall()
                                .label(l.t("← History", "← 히스토리"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(r) = this.active_repo_mut() {
                                        r.workspace_view = WorkspaceView::History;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child(format!(
                                    "{} ({branch_display}) {}",
                                    l.t("Interactive Rebase", "인터랙티브 리베이스"),
                                    &onto[..7.min(onto.len())]
                                )),
                        )
                        .when(!paused && head_changed, |row| {
                            row.child(
                                div()
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_sm()
                                    .bg(p.accent_red)
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(l.t(
                                        "Branch changed — reopen plan",
                                        "브랜치 변경됨 — 다시 여세요",
                                    )),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            Button::new("rb-continue").disabled(!paused)
                                .secondary()
                                .xsmall()
                                .label(l.t("Continue", "계속"))
                                .on_click(cx.listener(|this, _, _, cx| this.rebase_control("continue", cx))),
                        )
                        .child(
                            Button::new("rb-skip").disabled(!paused)
                                .ghost()
                                .xsmall()
                                .label(l.t("Skip", "건너뛰기"))
                                .on_click(cx.listener(|this, _, _, cx| this.rebase_control("skip", cx))),
                        )
                        .child(
                            Button::new("rb-abort").disabled(!paused)
                                .danger()
                                .xsmall()
                                .label(l.t("Abort", "중단"))
                                .on_click(cx.listener(|this, _, _, cx| this.rebase_control("abort", cx))),
                        )
                        .child(
                            Button::new("rb-start")
                                .disabled(paused || head_changed || missing_subject || items.is_empty())
                                .primary()
                                .xsmall()
                                .label(l.t("Start Rebase", "리베이스 시작"))
                                .on_click(cx.listener(|this, _, _, cx| this.execute_rebase(cx))),
                        ),
                ),
        )
        .child(
            div()
                .id("rebase-list-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .p_4()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(l.t(
                                    "Click any action pill to cycle (pick → reword → squash → fixup → edit → drop), or reorder commits with ↑ / ↓.",
                                    "각 작업 뱃지를 클릭해 변경하거나(pick → reword → squash → fixup → edit → drop) ↑ / ↓ 버튼으로 커밋 순서를 바꿀 수 있습니다.",
                                )),
                        )
                        .when(missing_subject && !paused, |col| {
                            col.child(
                                div()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(p.bg_selected)
                                    .border_1()
                                    .border_color(p.accent_amber)
                                    .text_xs()
                                    .text_color(p.accent_amber)
                                    .child(l.t(
                                        "Click 'Edit subject' on every REWORD commit before starting the rebase.",
                                        "리베이스를 시작하기 전에 모든 REWORD 커밋의 '제목 변경'을 입력해 주세요.",
                                    )),
                            )
                        })
                        .children(items.iter().enumerate().map(|(idx, item)| {
                            let subject = if item.action == RebaseAction::Reword {
                                item.new_message.clone().unwrap_or_else(|| item.subject.clone())
                            } else {
                                item.subject.clone()
                            };
                            let edit_subject = subject.clone();
                            let action_bg = match item.action {
                                RebaseAction::Pick => p.accent_teal,
                                RebaseAction::Reword => p.accent_purple,
                                RebaseAction::Squash | RebaseAction::Fixup => p.accent_amber,
                                RebaseAction::Edit => p.accent_green,
                                RebaseAction::Drop => p.accent_red,
                            };

                            h_flex()
                                .id(("rebase-item", idx))
                                .w_full()
                                .flex_shrink_0()
                                .h(px(44.))
                        .px_3()
                        .gap_3()
                        .items_center()
                        .rounded_md()
                        .bg(p.bg_panel)
                        .border_1()
                        .border_color(p.border)
                        // Reorder controls
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new(("rb-up", idx))
                                        .ghost()
                                        .xsmall()
                                        .disabled(paused || idx == 0)
                                        .label("↑")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(r) = this.active_repo_mut()
                                                && idx > 0
                                            {
                                                r.rebase_items.swap(idx, idx - 1);
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new(("rb-dn", idx))
                                        .ghost()
                                        .xsmall()
                                        .disabled(paused || idx + 1 >= len)
                                        .label("↓")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(r) = this.active_repo_mut()
                                                && idx + 1 < r.rebase_items.len()
                                            {
                                                r.rebase_items.swap(idx, idx + 1);
                                            }
                                            cx.notify();
                                        })),
                                ),
                        )
                        // Action Cycle Pill
                        .child(
                            div()
                                .id(("rb-act", idx))
                                .w(px(74.))
                                .py_1()
                                .rounded_md()
                                .bg(action_bg)
                                .text_center()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0x0D111A))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !paused && let Some(r) = this.active_repo_mut()
                                        && let Some(it) = r.rebase_items.get_mut(idx)
                                    {
                                        it.action = it.action.next();
                                    }
                                    cx.notify();
                                }))
                                .child(item.action.keyword().to_uppercase()),
                        )
                        .child(
                            div()
                                .w(px(70.))
                                .text_xs()
                                .text_color(p.accent_teal)
                                .child(item.short_oid.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_sm()
                                .text_color(if item.action == RebaseAction::Drop {
                                    p.text_muted
                                } else {
                                    p.text_primary
                                })
                                .child(subject),
                        )
                        .when(item.action == RebaseAction::Reword && !paused, |row| {
                            row.child(Button::new(("reword",idx)).small().secondary().label(l.t("Edit subject","제목 변경"))
                                .on_click(cx.listener(move |this,_,window,cx| {
                                    this.open_input_modal(
                                        crate::state::ModalKind::Reword { index: idx },
                                        &edit_subject,
                                        "",
                                        window,
                                        cx,
                                    );
                                })))
                        }
                        )
                })),
                ),
        )
        .into_any_element()
}
