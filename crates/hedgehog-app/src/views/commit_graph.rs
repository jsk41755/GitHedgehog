use crate::state::{DiffViewMode, GitHedgehogApp, ModalKind, WorkspaceView};
use crate::theme::{format_relative_time, lane_color};
use crate::views::diff_viewer::{render_inline_diff_readonly, render_split_diff_readonly};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::{CommitNode, EdgeKind, RefKind, ResetMode};

const ROW_HEIGHT: f32 = 30.0;
const LANE_SPACING: f32 = 15.0;
const GRAPH_LEFT_PAD: f32 = 14.0;
const COL_COMMIT_W: f32 = 82.0;
const COL_AUTHOR_W: f32 = 148.0;
const COL_DATE_W: f32 = 88.0;

/// Repository History View:
/// - Top Half (~56%): Tabular Commit Graph (`Graph` | `Description` | `Commit` | `Author` | `Date`)
/// - Bottom Half (~44%): 2-Column Split — Left Commit Details + Changed Files, Right Live Diff Preview!
pub fn render_history_view(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let Some(repo) = app.active_repo() else {
        return render_empty_repo_welcome(app, cx).into_any_element();
    };

    let total_changes = repo.status.total_changes();
    let has_conflicts = repo.status.has_conflicts();
    let commits_len = repo.commits.len();
    let commit_limit = repo.commit_limit;
    let head_oid = repo.summary.head_oid.clone();
    let scroll_handle = repo.scroll_handle.clone();

    let max_lanes = repo
        .commits
        .iter()
        .take(200)
        .map(|c| c.max_lanes)
        .max()
        .unwrap_or(2)
        .clamp(2, 10);
    let graph_col_width = (max_lanes as f32 * LANE_SPACING + 22.0).max(60.0);

    let view = cx.entity().clone();
    let mono_font = cx.global::<Theme>().mono_font_family.clone();
    let mono_font_rows = mono_font.clone();

    v_flex()
        .size_full()
        .bg(p.bg_base)
        // === TOP HALF: COMMIT GRAPH TABLE ===
        .child(
            v_flex()
                .flex_1()
                .min_h(px(220.))
                .w_full()
                .overflow_hidden()
                // Filter / Search Bar
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .w_full()
                        .h(px(34.))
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
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.text_primary)
                                        .child("All Branches History"),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .rounded_full()
                                        .bg(p.bg_elevated)
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format!("{commits_len} commits")),
                                )
                                .when(repo.summary.state != hedgehog_core::RepoState::Clean, |el| {
                                    el.child(
                                        div()
                                            .px_2()
                                            .py(px(1.))
                                            .rounded_sm()
                                            .bg(p.accent_red)
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .child(repo.summary.state.label()),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(div().w(px(240.)).child(Input::new(&app.search_input).xsmall()))
                                .child(
                                    Button::new("hist-refresh")
                                        .ghost()
                                        .xsmall()
                                        .label("↻")
                                        .tooltip("Refresh history")
                                        .on_click(cx.listener(|this, _, _, cx| this.refresh_active_repo(cx))),
                                ),
                        ),
                )
                // Table Column Headers
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .w_full()
                        .h(px(26.))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .bg(p.bg_surface)
                        .border_b_1()
                        .border_color(p.border)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child(
                            div()
                                .w(px(graph_col_width))
                                .flex_shrink_0()
                                .child("Graph"),
                        )
                        .child(div().flex_1().min_w_0().child("Description"))
                        .child(div().w(px(COL_COMMIT_W)).flex_shrink_0().child("Commit"))
                        .child(div().w(px(COL_AUTHOR_W)).flex_shrink_0().child("Author"))
                        .child(
                            div()
                                .w(px(COL_DATE_W))
                                .flex_shrink_0()
                                .text_right()
                                .child("Date"),
                        ),
                )
                // Uncommitted changes row (click jumps straight to File Status!)
                .when(total_changes > 0, |el| {
                    el.child(
                        h_flex()
                            .id("history-uncommitted-row")
                            .flex_shrink_0()
                            .w_full()
                            .h(px(ROW_HEIGHT))
                            .px_2()
                            .gap_2()
                            .items_center()
                            .bg(p.bg_surface)
                            .hover(|s| s.bg(p.bg_hover))
                            .border_b_1()
                            .border_color(p.border_subtle)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(r) = this.active_repo_mut() {
                                    r.workspace_view = WorkspaceView::FileStatus;
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(graph_col_width))
                                    .flex_shrink_0()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .pl(px(GRAPH_LEFT_PAD - 5.))
                                    .child(
                                        div()
                                            .size(px(10.))
                                            .rounded_full()
                                            .border_2()
                                            .border_color(if has_conflicts { p.accent_red } else { p.accent_coral })
                                            .bg(p.bg_base),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .items_center()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .rounded_sm()
                                            .bg(if has_conflicts { p.accent_red } else { p.accent_coral })
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .child(if has_conflicts { "CONFLICTS" } else { "Uncommitted" }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(format!(
                                                "Uncommitted changes ({} staged, {} unstaged) — Click to open File Status",
                                                repo.status.staged.len(),
                                                repo.status.unstaged.len(),
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(COL_COMMIT_W))
                                    .flex_shrink_0()
                                    .font_family(mono_font.clone())
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child("—"),
                            )
                            .child(
                                div()
                                    .w(px(COL_AUTHOR_W))
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child("Working Tree"),
                            )
                            .child(
                                div()
                                    .w(px(COL_DATE_W))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child("Now"),
                            ),
                    )
                })
                // Virtualized GPU Commit Graph Rows
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(
                            uniform_list("history-commit-graph", commits_len, move |range, _window, cx| {
                                let app_ref = view.read(cx);
                                let p = app_ref.palette;
                                let Some(repo) = app_ref.active_repo() else {
                                    return Vec::new();
                                };
                                let selected_idx = repo.selected_commit_idx;

                                range
                                    .filter_map(|idx| {
                                        let commit = repo.commits.get(idx)?.clone();
                                        let is_selected = selected_idx == Some(idx);
                                        let is_head = head_oid.as_deref() == Some(commit.oid.as_str());
                                        Some(render_commit_row(
                                            idx,
                                            commit,
                                            is_selected,
                                            is_head,
                                            graph_col_width,
                                            p,
                                            mono_font_rows.clone(),
                                            view.clone(),
                                        ))
                                    })
                                    .collect()
                            })
                            .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::FitList)
                            .track_scroll(&scroll_handle)
                            .size_full(),
                        ),
                )
                .when(commits_len >= commit_limit, |el| {
                    el.child(
                        h_flex()
                            .flex_shrink_0()
                            .w_full()
                            .h(px(28.))
                            .justify_center()
                            .items_center()
                            .bg(p.bg_surface)
                            .border_t_1()
                            .border_color(p.border_subtle)
                            .child(
                                Button::new("history-load-more")
                                    .ghost()
                                    .xsmall()
                                    .label(format!("Load {} more commits...", crate::state::COMMIT_PAGE_SIZE))
                                    .on_click(cx.listener(|this, _, _, cx| this.load_more_commits(cx))),
                            ),
                    )
                }),
        )
        // === BOTTOM HALF: SPLIT COMMIT DETAILS & LIVE DIFF ===
        .child(render_bottom_commit_split(app, cx))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_commit_row(
    idx: usize,
    commit: CommitNode,
    is_selected: bool,
    is_head: bool,
    graph_col_width: f32,
    p: crate::theme::HedgehogPalette,
    mono_font: SharedString,
    view: Entity<GitHedgehogApp>,
) -> impl IntoElement {
    let row_bg = if is_selected {
        p.bg_selected
    } else if idx % 2 == 1 {
        if p.is_dark {
            rgba(0xFFFFFF04).into()
        } else {
            rgb(0xFAFBFC).into()
        }
    } else {
        p.bg_base
    };

    let lane = commit.lane;
    let color_idx = commit.color_idx;
    let is_merge = commit.parents.len() > 1;
    let incoming = commit.incoming_edges.clone();
    let outgoing = commit.outgoing_edges.clone();
    let bg_base = p.bg_base;
    let head_col = p.accent_blue;

    let refs = commit.refs.clone();
    let full_oid = commit.oid.clone();
    let subject = commit.subject.clone();
    let author = commit.author_name.clone();
    let short_oid = commit.short_oid.clone();
    let rel_time = format_relative_time(commit.timestamp);
    let is_signed = commit.is_signed;

    let view_click = view.clone();
    let view_ctx = view;
    let ctx_oid = full_oid;
    let ctx_short = short_oid.clone();
    let ctx_subject = subject.clone();

    h_flex()
        .id(("commit-row", idx))
        .w_full()
        .h(px(ROW_HEIGHT))
        .px_2()
        .gap_2()
        .items_center()
        .bg(row_bg)
        .hover(|s| s.bg(p.bg_hover))
        .border_b_1()
        .border_color(p.border_subtle)
        .cursor_pointer()
        .on_click(move |_, _window, cx| {
            view_click.update(cx, |app, cx| {
                app.commit_context_menu = None;
                app.select_commit(idx, cx);
            });
        })
        .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _window, cx| {
            view_ctx.update(cx, |app, cx| {
                app.select_commit(idx, cx);
                app.commit_context_menu = Some(crate::state::CommitContextMenu {
                    commit_oid: ctx_oid.clone(),
                    short_oid: ctx_short.clone(),
                    subject: ctx_subject.clone(),
                    position: event.position,
                });
                cx.notify();
            });
        })
        // GPU Vector Graph Cell
        .child(
            canvas(
                move |_, _, _| {},
                move |bounds, _, window, _cx| {
                    let top = bounds.top();
                    let bottom = bounds.bottom();
                    let mid_y = top + bounds.size.height * 0.5;
                    let left = bounds.left();
                    let lane_x = |l: usize| left + px(GRAPH_LEFT_PAD + l as f32 * LANE_SPACING);

                    for edge in &incoming {
                        let x1 = lane_x(edge.from_lane);
                        let x2 = lane_x(edge.to_lane);
                        let col = lane_color(edge.color_idx);
                        let mut pb = PathBuilder::stroke(px(2.0));
                        pb.move_to(point(x1, top));
                        if edge.from_lane == edge.to_lane || edge.kind == EdgeKind::Straight {
                            pb.line_to(point(x2, mid_y));
                        } else {
                            pb.cubic_bezier_to(
                                point(x2, mid_y),
                                point(x1, top + px(ROW_HEIGHT * 0.35)),
                                point(x2, mid_y - px(ROW_HEIGHT * 0.15)),
                            );
                        }
                        if let Ok(path) = pb.build() {
                            window.paint_path(path, col);
                        }
                    }

                    for edge in &outgoing {
                        let x1 = lane_x(edge.from_lane);
                        let x2 = lane_x(edge.to_lane);
                        let col = lane_color(edge.color_idx);
                        let mut pb = PathBuilder::stroke(px(2.0));
                        pb.move_to(point(x1, mid_y));
                        if edge.from_lane == edge.to_lane {
                            pb.line_to(point(x2, bottom));
                        } else {
                            pb.cubic_bezier_to(
                                point(x2, bottom),
                                point(x1, mid_y + px(ROW_HEIGHT * 0.18)),
                                point(x2, bottom - px(ROW_HEIGHT * 0.30)),
                            );
                        }
                        if let Ok(path) = pb.build() {
                            window.paint_path(path, col);
                        }
                    }

                    let cx_pos = lane_x(lane);
                    let node_col = lane_color(color_idx);
                    let radius = if is_head { px(5.6) } else { px(4.4) };

                    window.paint_quad(
                        fill(
                            Bounds::centered_at(point(cx_pos, mid_y), size(radius * 2.4, radius * 2.4)),
                            bg_base,
                        )
                        .corner_radii(radius * 1.3),
                    );
                    window.paint_quad(
                        fill(
                            Bounds::centered_at(point(cx_pos, mid_y), size(radius * 2.0, radius * 2.0)),
                            if is_head { head_col } else { node_col },
                        )
                        .corner_radii(radius),
                    );
                    if is_merge || is_head {
                        let inner = px(2.0);
                        window.paint_quad(
                            fill(
                                Bounds::centered_at(point(cx_pos, mid_y), size(inner * 2.0, inner * 2.0)),
                                bg_base,
                            )
                            .corner_radii(inner),
                        );
                    }
                },
            )
            .w(px(graph_col_width))
            .h_full()
            .flex_shrink_0(),
        )
        // Branch/Tag Badges + Commit Description
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .overflow_hidden()
                .children(refs.into_iter().take(4).map(|r| {
                    let (bg, fg) = match r.kind {
                        RefKind::LocalBranch if r.is_current => (p.accent_blue, rgb(0xFFFFFF).into()),
                        RefKind::LocalBranch => (p.accent_green, rgb(0xFFFFFF).into()),
                        RefKind::RemoteBranch => (p.bg_elevated, p.accent_blue),
                        RefKind::Tag => (p.accent_amber, rgb(0x172B4D).into()),
                        _ => (p.bg_elevated, p.text_secondary),
                    };
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(3.))
                        .bg(bg)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(r.name)
                }))
                .when(is_signed, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .px_1()
                            .rounded(px(3.))
                            .bg(p.diff_add_bg)
                            .text_xs()
                            .text_color(p.accent_green)
                            .child("✓GPG"),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .truncate()
                        .text_xs()
                        .font_weight(if is_head {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(p.text_primary)
                        .child(subject),
                ),
        )
        // Commit Short SHA
        .child(
            div()
                .w(px(COL_COMMIT_W))
                .flex_shrink_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .font_family(mono_font)
                .text_xs()
                .text_color(p.accent_blue)
                .child(short_oid),
        )
        // Author
        .child(
            div()
                .w(px(COL_AUTHOR_W))
                .flex_shrink_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .truncate()
                .text_xs()
                .text_color(p.text_secondary)
                .child(author),
        )
        // Date
        .child(
            div()
                .w(px(COL_DATE_W))
                .flex_shrink_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_right()
                .text_xs()
                .text_color(p.text_muted)
                .child(rel_time),
        )
}

/// Bottom Split Panel:
/// Left = Commit Details + Quick Git Actions + Changed Files List
/// Right = Instant Live File Diff Viewer (Inline / Split)
fn render_bottom_commit_split(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let repo = app.active_repo().unwrap();
    let Some(commit) = repo.selected_commit().cloned() else {
        return h_flex()
            .h(px(270.))
            .items_center()
            .justify_center()
            .bg(p.bg_panel)
            .border_t_1()
            .border_color(p.border)
            .text_xs()
            .text_color(p.text_muted)
            .child("Select a commit above to inspect details and file diffs.")
            .into_any_element();
    };

    let diffs = repo.active_commit_diffs.clone();
    let sel_file_idx = repo.selected_commit_file_idx;
    let active_diff = diffs.get(sel_file_idx).cloned();
    let is_split = repo.diff_mode == DiffViewMode::Split;
    let mono_font = cx.global::<Theme>().mono_font_family.clone();

    let oid_co = commit.oid.clone();
    let oid_br = commit.oid.clone();
    let oid_tag = commit.oid.clone();
    let oid_cp = commit.oid.clone();
    let oid_rev = commit.oid.clone();
    let oid_rb = commit.oid.clone();
    let oid_rs_soft = commit.oid.clone();
    let oid_rs_hard = commit.oid.clone();

    h_flex()
        .flex_shrink_0()
        .h(px(300.))
        .w_full()
        .bg(p.bg_panel)
        .border_t_2()
        .border_color(p.border)
        // BOTTOM-LEFT: Commit Metadata + Actions + Changed Files
        .child(
            v_flex()
                .w(px(390.))
                .flex_shrink_0()
                .h_full()
                .border_r_1()
                .border_color(p.border)
                // Metadata header
                .child(
                    v_flex()
                        .flex_shrink_0()
                        .p_2p5()
                        .gap_1()
                        .bg(p.bg_surface)
                        .border_b_1()
                        .border_color(p.border)
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.accent_blue)
                                        .child(format!("Commit: {}", commit.short_oid)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format_relative_time(commit.timestamp)),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child(commit.subject.clone()),
                        )
                        .child(div().text_xs().text_color(p.text_muted).child(format!(
                            "Author: {} <{}>",
                            commit.author_name, commit.author_email
                        )))
                        // Quick Actions
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_1()
                                .pt_1()
                                .child(
                                    Button::new("h-co")
                                        .secondary()
                                        .xsmall()
                                        .label("Checkout")
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| this.checkout_ref(&oid_co, cx)),
                                        ),
                                )
                                .child(
                                    Button::new("h-br")
                                        .secondary()
                                        .xsmall()
                                        .label("+ Branch")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.modal_primary_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            this.modal = ModalKind::CreateBranch {
                                                from_ref: Some(oid_br.clone()),
                                            };
                                            cx.notify();
                                        })),
                                )
                                .child(Button::new("h-tag").ghost().xsmall().label("+ Tag").on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.modal_primary_input
                                            .update(cx, |s, cx| s.set_value("", window, cx));
                                        this.modal_secondary_input
                                            .update(cx, |s, cx| s.set_value("", window, cx));
                                        this.modal = ModalKind::CreateTag {
                                            target_oid: oid_tag.clone(),
                                        };
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    Button::new("h-cp")
                                        .ghost()
                                        .xsmall()
                                        .label("Cherry-pick")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.cherry_pick_commit(&oid_cp, cx)
                                        })),
                                )
                                .child(Button::new("h-rev").ghost().xsmall().label("Revert").on_click(
                                    cx.listener(move |this, _, _, cx| this.revert_commit(&oid_rev, cx)),
                                ))
                                .child(
                                    Button::new("h-rb")
                                        .warning()
                                        .xsmall()
                                        .label("Rebase -i")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_interactive_rebase(&oid_rb, cx)
                                        })),
                                )
                                .child(
                                    Button::new("h-rs-s")
                                        .ghost()
                                        .xsmall()
                                        .label("Reset Soft")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.reset_to_commit(&oid_rs_soft, ResetMode::Soft, cx);
                                        })),
                                )
                                .child(
                                    Button::new("h-rs-h")
                                        .danger()
                                        .xsmall()
                                        .label("Reset Hard")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.reset_to_commit(&oid_rs_hard, ResetMode::Hard, cx);
                                        })),
                                ),
                        ),
                )
                // Changed Files List
                .child(
                    div()
                        .id("hist-files-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .child(v_flex().w_full().p_1p5().gap_0p5().children(
                            diffs.into_iter().enumerate().map(|(i, fd)| {
                                let active = i == sel_file_idx;
                                h_flex()
                                    .id(("hist-f", i))
                                    .w_full()
                                    .flex_shrink_0()
                                    .h(px(24.))
                                    .px_2()
                                    .gap_2()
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
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(r) = this.active_repo_mut() {
                                            r.selected_commit_file_idx = i;
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .text_xs()
                                            .text_color(p.text_primary)
                                            .child(fd.path),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .gap_1()
                                            .text_xs()
                                            .child(
                                                div()
                                                    .text_color(p.accent_green)
                                                    .child(format!("+{}", fd.additions)),
                                            )
                                            .child(
                                                div()
                                                    .text_color(p.accent_red)
                                                    .child(format!("-{}", fd.deletions)),
                                            ),
                                    )
                            }),
                        )),
                ),
        )
        // BOTTOM-RIGHT: Live File Diff Preview
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(p.bg_base)
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .w_full()
                        .h(px(28.))
                        .px_3()
                        .items_center()
                        .justify_between()
                        .bg(p.bg_surface)
                        .border_b_1()
                        .border_color(p.border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(
                                    active_diff
                                        .as_ref()
                                        .map(|d| d.path.clone())
                                        .unwrap_or_else(|| "No changed files".into()),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1()
                                .child(
                                    Button::new("hd-inline")
                                        .xsmall()
                                        .label("Inline")
                                        .with_variant(if !is_split {
                                            gpui_kit::component::button::ButtonVariant::Primary
                                        } else {
                                            gpui_kit::component::button::ButtonVariant::Ghost
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(r) = this.active_repo_mut() {
                                                r.diff_mode = DiffViewMode::Inline;
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("hd-split")
                                        .xsmall()
                                        .label("Split")
                                        .with_variant(if is_split {
                                            gpui_kit::component::button::ButtonVariant::Primary
                                        } else {
                                            gpui_kit::component::button::ButtonVariant::Ghost
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(r) = this.active_repo_mut() {
                                                r.diff_mode = DiffViewMode::Split;
                                            }
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(match active_diff {
                            Some(ref d) if is_split => {
                                render_split_diff_readonly(d, p, &mono_font).into_any_element()
                            }
                            Some(ref d) => render_inline_diff_readonly(d, p, &mono_font).into_any_element(),
                            None => v_flex()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(app.language.t(
                                    "Select a changed file to preview its diff.",
                                    "변경된 파일을 선택하면 Diff를 미리볼 수 있습니다.",
                                ))
                                .into_any_element(),
                        }),
                ),
        )
        .into_any_element()
}

fn render_empty_repo_welcome(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let accent_blue = p.accent_blue;
    let drop_tint = p.bg_selected;
    let hover_bg = p.bg_hover;

    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .bg(p.bg_base)
        .p_6()
        .child(
            v_flex()
                .w(px(480.))
                .items_center()
                .gap_5()
                .child(
                    v_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            img(crate::assets::HEDGEHOG_LOGO_PNG)
                                .size(px(76.))
                                .rounded(px(17.)),
                        )
                        .child(
                            div()
                                .mt_1()
                                .text_xl()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child("GitHedgehog"),
                        )
                        .child(div().text_xs().text_color(p.text_muted).child(l.t(
                            "Open, clone, or create a Git repository to get started",
                            "로컬 저장소를 열거나 클론·생성하여 시작하세요",
                        ))),
                )
                .child(
                    h_flex()
                        .id("welcome-dropzone")
                        .w_full()
                        .px_4()
                        .py_3p5()
                        .gap_3()
                        .items_center()
                        .rounded_lg()
                        .bg(p.bg_panel)
                        .border_1()
                        .border_dashed()
                        .border_color(p.border)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg).border_color(accent_blue))
                        .drag_over::<ExternalPaths>(move |s, _, _, _| {
                            s.bg(drop_tint).border_color(accent_blue)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.open_repo_dialog(cx)))
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .size(px(36.))
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .bg(p.bg_selected)
                                .child(
                                    svg()
                                        .path(gpui_kit::assets::IconName::FolderOpen.path())
                                        .size(px(18.))
                                        .text_color(p.accent_blue),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(l.t(
                                            "Drag & drop a project folder here",
                                            "프로젝트 폴더를 여기에 드래그 앤 드롭하세요",
                                        )),
                                )
                                .child(div().text_xs().text_color(p.text_muted).child(l.t(
                                    "Git repos open immediately; regular folders support one-click git init",
                                    "Git 저장소는 즉시 열리며, 일반 폴더는 원클릭 git init을 지원합니다",
                                ))),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_center()
                        .child(
                            Button::new("welcome-open")
                                .primary()
                                .small()
                                .label(l.t("Open Local Repository", "로컬 저장소 열기"))
                                .on_click(cx.listener(|this, _, _, cx| this.open_repo_dialog(cx))),
                        )
                        .child(
                            Button::new("welcome-clone")
                                .secondary()
                                .small()
                                .label(l.t("Clone Repository", "저장소 클론"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.modal_primary_input
                                        .update(cx, |s, cx| s.set_value("", window, cx));
                                    this.modal = ModalKind::CloneRepo;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("welcome-init")
                                .secondary()
                                .small()
                                .label(l.t("Create New Repo", "새 저장소 생성"))
                                .on_click(cx.listener(|this, _, _, cx| this.init_repo_dialog(cx))),
                        ),
                ),
        )
}
