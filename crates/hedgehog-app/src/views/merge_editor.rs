use crate::state::{GitHedgehogApp, WorkspaceView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use hedgehog_core::{ConflictChoice, ConflictSegment};

/// 3-Way Merge Conflict Editor:
/// Side-by-side Current (HEAD) vs Incoming panels with per-hunk toggle buttons
/// and live bottom Output preview + Save & Mark Resolved (`git add`).
pub fn render_merge_editor(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let Some(repo) = app.active_repo() else {
        return div().into_any_element();
    };
    let Some(cf) = repo.active_conflict.clone() else {
        return div().into_any_element();
    };

    let unresolved = cf.unresolved_count();
    let total = cf.total_conflicts();
    let output_preview = cf.render_output();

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
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("merge-back")
                                .secondary()
                                .xsmall()
                                .label("← File Status")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(r) = this.active_repo_mut() {
                                        r.workspace_view = WorkspaceView::FileStatus;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child(format!("3-Way Merge Editor: {}", cf.path)),
                        )
                        .child(
                            div()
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
                                .child(format!("{} / {} resolved", total - unresolved, total)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            Button::new("merge-all-ours")
                                .secondary()
                                .xsmall()
                                .label("All Current")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.resolve_all_conflicts(ConflictChoice::Current, cx);
                                })),
                        )
                        .child(
                            Button::new("merge-all-theirs")
                                .secondary()
                                .xsmall()
                                .label("All Incoming")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.resolve_all_conflicts(ConflictChoice::Incoming, cx);
                                })),
                        )
                        .child(
                            Button::new("merge-save-resolved")
                                .primary()
                                .xsmall()
                                .disabled(unresolved > 0)
                                .label("Save & Mark Resolved")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_and_mark_resolved(cx);
                                })),
                        ),
                ),
        )
        // Upper 2-Column Current vs Incoming Conflict Hunks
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
                                    .child(format!("… {} unchanged context line(s) …", lines.len()))
                                    .into_any_element(),
                                ConflictSegment::Conflict(hunk) => {
                                    let hid = hunk.id;
                                    let choice = hunk.choice;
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
                                                        .child(format!("Conflict #{}", hid + 1)),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_1()
                                                        .child(choice_btn(
                                                            ("c-ours", hid),
                                                            "☑ Current",
                                                            choice == ConflictChoice::Current,
                                                            hid,
                                                            ConflictChoice::Current,
                                                            cx,
                                                        ))
                                                        .child(choice_btn(
                                                            ("c-theirs", hid),
                                                            "☑ Incoming",
                                                            choice == ConflictChoice::Incoming,
                                                            hid,
                                                            ConflictChoice::Incoming,
                                                            cx,
                                                        ))
                                                        .child(choice_btn(
                                                            ("c-both", hid),
                                                            "☑ Both",
                                                            choice == ConflictChoice::BothCurrentFirst,
                                                            hid,
                                                            ConflictChoice::BothCurrentFirst,
                                                            cx,
                                                        )),
                                                ),
                                        )
                                        // Side-by-side Current vs Incoming code panes
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .p_2()
                                                        .bg(p.conflict_ours_bg)
                                                        .border_r_1()
                                                        .border_color(p.border)
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .font_weight(FontWeight::BOLD)
                                                                .text_color(p.accent_teal)
                                                                .mb_1()
                                                                .child(format!(
                                                                    "CURRENT ({})",
                                                                    hunk.current_label
                                                                )),
                                                        )
                                                        .children(hunk.current_lines.iter().map(|l| {
                                                            div()
                                                                .text_xs()
                                                                .text_color(p.text_primary)
                                                                .child(l.clone())
                                                        })),
                                                )
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .p_2()
                                                        .bg(p.conflict_theirs_bg)
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .font_weight(FontWeight::BOLD)
                                                                .text_color(p.accent_amber)
                                                                .mb_1()
                                                                .child(format!(
                                                                    "INCOMING ({})",
                                                                    hunk.incoming_label
                                                                )),
                                                        )
                                                        .children(hunk.incoming_lines.iter().map(|l| {
                                                            div()
                                                                .text_xs()
                                                                .text_color(p.text_primary)
                                                                .child(l.clone())
                                                        })),
                                                ),
                                        )
                                        .into_any_element()
                                }
                            }
                        })),
                ),
        )
        // Lower 3rd Pane: Live Output Preview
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
                                .child("OUTPUT PREVIEW (LIVE MERGE RESULT)"),
                        ),
                )
                .child(
                    div()
                        .id("merge-output-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .child(
                            v_flex()
                                .w_full()
                                .p_2()
                                .children(output_preview.lines().enumerate().map(|(i, l)| {
                                    h_flex()
                                        .w_full()
                                        .flex_shrink_0()
                                        .gap_2()
                                        .text_xs()
                                        .child(
                                            div()
                                                .w(px(32.))
                                                .flex_shrink_0()
                                                .text_right()
                                                .text_color(p.text_muted)
                                                .child((i + 1).to_string()),
                                        )
                                        .child(div().text_color(p.text_primary).child(l.to_string()))
                                })),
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
    let b = Button::new(id).xsmall().label(label);
    let b = if selected { b.primary() } else { b.ghost() };
    b.on_click(cx.listener(move |this, _, _, cx| {
        this.set_conflict_choice(hunk_id, choice, cx);
    }))
}
