use crate::state::{GitHedgehogApp, WorkspaceView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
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
    let items = repo.rebase_items.clone();
    let len = items.len();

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
                                .label("← History")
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
                                    "Interactive Rebase onto {}",
                                    &onto[..7.min(onto.len())]
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            Button::new("rb-continue")
                                .secondary()
                                .xsmall()
                                .label("Continue")
                                .on_click(cx.listener(|this, _, _, cx| this.rebase_control("continue", cx))),
                        )
                        .child(
                            Button::new("rb-skip")
                                .ghost()
                                .xsmall()
                                .label("Skip")
                                .on_click(cx.listener(|this, _, _, cx| this.rebase_control("skip", cx))),
                        )
                        .child(
                            Button::new("rb-abort")
                                .danger()
                                .xsmall()
                                .label("Abort")
                                .on_click(cx.listener(|this, _, _, cx| this.rebase_control("abort", cx))),
                        )
                        .child(
                            Button::new("rb-start")
                                .primary()
                                .xsmall()
                                .label("Start Rebase")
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
                                .child("Click any action pill to cycle (pick → reword → squash → fixup → edit → drop), or reorder commits with ↑ / ↓."),
                        )
                        .children(items.into_iter().enumerate().map(|(idx, item)| {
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
                                        .disabled(idx == 0)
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
                                        .disabled(idx + 1 >= len)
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
                                    if let Some(r) = this.active_repo_mut()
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
                                .child(item.short_oid),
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
                                .child(item.subject),
                        )
                })),
                ),
        )
        .into_any_element()
}
