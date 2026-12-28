use crate::i18n::AppLanguage;
use crate::state::{DiffViewMode, GitHedgehogApp, ModalKind, WorkspaceView};
use crate::theme::{format_relative_time_localized, lane_color};
use crate::views::diff_viewer::render_diff_rows;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::{CommitNode, EdgeKind, GitRef, RefKind, ResetMode};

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

    let max_lanes = repo.cached_max_lanes;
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
                                        .child(app.language.t("All Branches History", "전체 브랜치 히스토리")),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .rounded_full()
                                        .bg(p.bg_elevated)
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(if repo.loading_history {
                                            app.language.t("Searching...", "검색 중...").to_string()
                                        } else {
                                            match app.language {
                                                AppLanguage::En => format!("{commits_len} commits"),
                                                AppLanguage::Ko => format!("{commits_len}개 커밋"),
                                            }
                                        }),
                                )
                                .when(repo.summary.state != hedgehog_core::RepoState::Clean, |el| {
                                    let l = app.language;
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
                                    .child(
                                        Button::new("hist-op-continue")
                                            .primary()
                                            .xsmall()
                                            .disabled(has_conflicts)
                                            .label(l.t("Continue", "계속"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.continue_repo_operation(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("hist-op-abort")
                                            .danger()
                                            .xsmall()
                                            .label(l.t("Abort", "중단"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.abort_repo_operation(cx);
                                            })),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(240.))
                                        .child(Input::new(&app.search_input).xsmall().cleanable(true)),
                                )
                                .child(
                                    Button::new("hist-refresh")
                                        .ghost()
                                        .xsmall()
                                        .label("↻")
                                        .tooltip(app.language.t("Refresh history", "히스토리 새로고침"))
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
                                .child(app.language.t("Graph", "그래프")),
                        )
                        .child(div().flex_1().min_w_0().child(app.language.t("Description", "설명")))
                        .child(
                            div()
                                .w(px(COL_COMMIT_W))
                                .flex_shrink_0()
                                .child(app.language.t("Commit", "커밋")),
                        )
                        .child(
                            div()
                                .w(px(COL_AUTHOR_W))
                                .flex_shrink_0()
                                .child(app.language.t("Author", "작성자")),
                        )
                        .child(
                            div()
                                .w(px(COL_DATE_W))
                                .flex_shrink_0()
                                .child(app.language.t("Date", "날짜")),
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
                                            .child(if has_conflicts {
                                                app.language.t("CONFLICTS", "충돌")
                                            } else {
                                                app.language.t("Uncommitted", "미커밋")
                                            }),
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
                                            .child(match app.language {
                                                AppLanguage::En => format!(
                                                    "Uncommitted changes ({} staged, {} unstaged) — Click to open File Status",
                                                    repo.status.staged.len(),
                                                    repo.status.unstaged.len(),
                                                ),
                                                AppLanguage::Ko => format!(
                                                    "커밋되지 않은 변경 사항 (스테이징 {}, 미스테이징 {}) — 클릭하여 파일 상태 열기",
                                                    repo.status.staged.len(),
                                                    repo.status.unstaged.len(),
                                                ),
                                            }),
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
                                    .child(app.language.t("Working Tree", "작업 트리")),
                            )
                            .child(
                                div()
                                    .w(px(COL_DATE_W))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(app.language.t("Now", "방금")),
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
                                let lang = app_ref.language;
                                let Some(repo) = app_ref.active_repo() else {
                                    return Vec::new();
                                };
                                let selected_idx = repo.selected_commit_idx;

                                range
                                    .filter_map(|idx| {
                                        let (commit, row) = repo.commits.get(idx)?;
                                        let commit = std::sync::Arc::clone(commit);
                                        let row = row.clone();
                                        let is_selected = selected_idx == Some(idx);
                                        let is_head = head_oid.as_deref() == Some(commit.oid.as_str());
                                        let is_signed = repo.is_commit_signed(&commit);
                                        Some(render_commit_row(
                                            idx,
                                            commit,
                                            row,
                                            is_selected,
                                            is_head,
                                            is_signed,
                                            graph_col_width,
                                            p,
                                            lang,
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
                                    .label(match app.language {
                                        AppLanguage::En => format!(
                                            "Load {} more commits...",
                                            crate::state::COMMIT_PAGE_SIZE
                                        ),
                                        AppLanguage::Ko => format!(
                                            "커밋 {}개 더 불러오기...",
                                            crate::state::COMMIT_PAGE_SIZE
                                        ),
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.load_more_commits(cx))),
                            ),
                    )
                }),
        )
        // === BOTTOM HALF: SPLIT COMMIT DETAILS & LIVE DIFF ===
        .child(render_bottom_commit_split(app, cx))
        .into_any_element()
}

#[derive(Clone)]
struct CompactRefBadge {
    label: String,
    kind: RefKind,
    is_current: bool,
    has_remote: bool,
}

#[derive(Clone, Default)]
struct CommitRefTooltipData {
    locals: Vec<String>,
    remotes: Vec<String>,
    tags: Vec<String>,
}

impl CommitRefTooltipData {
    fn is_empty(&self) -> bool {
        self.locals.is_empty() && self.remotes.is_empty() && self.tags.is_empty()
    }

    #[cfg(test)]
    fn summary_text(&self, lang: AppLanguage) -> String {
        let mut lines = Vec::new();
        if !self.locals.is_empty() {
            lines.push(format!(
                "{}: {}",
                lang.t("Branches", "브랜치"),
                self.locals.join(", ")
            ));
        }
        if !self.remotes.is_empty() {
            lines.push(format!(
                "{}: {}",
                lang.t("Remote Branches", "원격 브랜치"),
                self.remotes.join(", ")
            ));
        }
        if !self.tags.is_empty() {
            lines.push(format!("{}: {}", lang.t("Tags", "태그"), self.tags.join(", ")));
        }
        lines.join("\n")
    }
}

/// Condenses a commit's Git refs to save horizontal space in the Description column:
/// - Synced local + `origin/<branch>` collapse into a single badge with both branch & cloud icons.
/// - Remote-only `origin/<branch>` drops the `origin/` text prefix and displays a cloud icon instead.
/// - Symbolic remote HEAD pointers (bare `origin` / `*/HEAD`) are excluded.
/// - Returns `(primary_badge, extra_ref_count, structured_tooltip_data)`.
fn summarize_commit_refs(refs: &[GitRef]) -> (Option<CompactRefBadge>, usize, Option<CommitRefTooltipData>) {
    if refs.is_empty() {
        return (None, 0, None);
    }

    let mut locals: Vec<&GitRef> = Vec::new();
    let mut remotes: Vec<&GitRef> = Vec::new();
    let mut tags: Vec<&GitRef> = Vec::new();

    for r in refs {
        match r.kind {
            RefKind::LocalBranch => locals.push(r),
            RefKind::RemoteBranch => {
                // Guard against symbolic remote HEAD refs (bare `"origin"` or `"origin/HEAD"`)
                if r.name.ends_with("/HEAD") || !r.name.contains('/') {
                    continue;
                }
                remotes.push(r);
            }
            RefKind::Tag => tags.push(r),
            _ => {}
        }
    }

    // Prioritize current HEAD local branch first
    locals.sort_by_key(|r| if r.is_current { 0 } else { 1 });

    let tooltip_data = CommitRefTooltipData {
        locals: locals
            .iter()
            .map(|r| {
                if r.is_current {
                    format!("{} (HEAD)", r.name)
                } else {
                    r.name.clone()
                }
            })
            .collect(),
        remotes: remotes.iter().map(|r| r.name.clone()).collect(),
        tags: tags.iter().map(|r| r.name.clone()).collect(),
    };
    let tooltip = if tooltip_data.is_empty() {
        None
    } else {
        Some(tooltip_data)
    };

    let mut badges: Vec<CompactRefBadge> = Vec::new();
    let mut matched_remotes: Vec<usize> = Vec::new();

    for local in &locals {
        let mut synced_remote = false;
        for (ri, rem) in remotes.iter().enumerate() {
            if let Some((_, short_rem)) = rem.name.split_once('/')
                && short_rem == local.name
            {
                synced_remote = true;
                matched_remotes.push(ri);
            }
        }
        badges.push(CompactRefBadge {
            label: local.name.clone(),
            kind: RefKind::LocalBranch,
            is_current: local.is_current,
            has_remote: synced_remote,
        });
    }

    for (ri, rem) in remotes.iter().enumerate() {
        if matched_remotes.contains(&ri) {
            continue;
        }
        let short_label = rem.name.strip_prefix("origin/").unwrap_or(&rem.name).to_string();
        badges.push(CompactRefBadge {
            label: short_label,
            kind: RefKind::RemoteBranch,
            is_current: false,
            has_remote: true,
        });
    }

    for tag in &tags {
        badges.push(CompactRefBadge {
            label: tag.name.clone(),
            kind: RefKind::Tag,
            is_current: false,
            has_remote: false,
        });
    }

    if badges.is_empty() {
        return (None, 0, tooltip);
    }

    let extra_count = badges.len().saturating_sub(1);
    let primary = badges.into_iter().next();
    (primary, extra_count, tooltip)
}

fn render_ref_tooltip_view(
    data: CommitRefTooltipData,
    lang: AppLanguage,
    is_dark: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let (bg, border, label_fg, value_fg, br_col, rem_col, tag_col) = if is_dark {
        (
            rgb(0x223656),
            rgb(0x6488C4),
            rgb(0xCBD5E1),
            rgb(0xFFFFFF),
            rgb(0x34D399),
            rgb(0x60A5FA),
            rgb(0xFBBF24),
        )
    } else {
        (
            rgb(0x13223D),
            rgb(0x3B5B8C),
            rgb(0xCBD5E1),
            rgb(0xFFFFFF),
            rgb(0x34D399),
            rgb(0x60A5FA),
            rgb(0xFBBF24),
        )
    };

    Tooltip::element(move |_, _| {
        v_flex()
            .gap_1()
            .py_0p5()
            .when(!data.locals.is_empty(), |col| {
                col.child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            svg()
                                .path(gpui_kit::assets::IconName::GitBranch.path())
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(br_col),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(label_fg)
                                .child(format!("{}:", lang.t("Branches", "브랜치"))),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(value_fg)
                                .child(data.locals.join(", ")),
                        ),
                )
            })
            .when(!data.remotes.is_empty(), |col| {
                col.child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            svg()
                                .path(gpui_kit::assets::IconName::Cloud.path())
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(rem_col),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(label_fg)
                                .child(format!("{}:", lang.t("Remote Branches", "원격 브랜치"))),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(value_fg)
                                .child(data.remotes.join(", ")),
                        ),
                )
            })
            .when(!data.tags.is_empty(), |col| {
                col.child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            svg()
                                .path(gpui_kit::assets::IconName::Tag.path())
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(tag_col),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(label_fg)
                                .child(format!("{}:", lang.t("Tags", "태그"))),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(value_fg)
                                .child(data.tags.join(", ")),
                        ),
                )
            })
    })
    .bg(bg)
    .text_color(value_fg)
    .border_1()
    .border_color(border)
    .rounded_lg()
    .px_3()
    .py_1p5()
    .shadow_lg()
    .build(window, cx)
}

#[allow(clippy::too_many_arguments)]
fn render_commit_row(
    idx: usize,
    commit: std::sync::Arc<CommitNode>,
    row: hedgehog_core::CommitGraphRow,
    is_selected: bool,
    is_head: bool,
    is_signed: bool,
    graph_col_width: f32,
    p: crate::theme::HedgehogPalette,
    lang: AppLanguage,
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

    let lane = row.lane;
    let color_idx = row.color_idx;
    let is_merge = commit.parents.len() > 1;
    let incoming = row.incoming_edges;
    let outgoing = row.outgoing_edges;
    let bg_base = p.bg_base;
    let head_col = p.accent_blue;

    let (primary_ref, extra_ref_count, ref_tooltip) = summarize_commit_refs(&commit.refs);
    let is_dark = p.is_dark;
    let full_oid = commit.oid.clone();
    let subject = commit.subject.clone();
    let author = commit.author_name.clone();
    let short_oid = commit.short_oid.clone();
    let rel_time = format_relative_time_localized(commit.timestamp, lang);

    let view_click = view.clone();
    let view_ctx = view;
    let ctx_oid = full_oid;
    let ctx_short = short_oid.clone();
    let ctx_subject = subject.clone();
    let ctx_body = commit.body.clone();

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
        .when_some(ref_tooltip, |row, tip_data| {
            row.tooltip(move |window, cx| {
                render_ref_tooltip_view(tip_data.clone(), lang, is_dark, window, cx)
            })
        })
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
                    body: ctx_body.clone(),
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
            .overflow_hidden()
            .flex_shrink_0(),
        )
        // Compact Icon Branch/Tag Badges + Commit Description
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .overflow_hidden()
                .when_some(primary_ref, |row, badge| {
                    let (bg, fg) = match badge.kind {
                        RefKind::LocalBranch if badge.is_current => (p.accent_blue, rgb(0xFFFFFF).into()),
                        RefKind::LocalBranch => (p.accent_green, rgb(0xFFFFFF).into()),
                        RefKind::RemoteBranch => (p.bg_elevated, p.accent_blue),
                        RefKind::Tag => (p.accent_amber, rgb(0x172B4D).into()),
                        _ => (p.bg_elevated, p.text_secondary),
                    };
                    let icon_path = match badge.kind {
                        RefKind::LocalBranch => gpui_kit::assets::IconName::GitBranch.path(),
                        RefKind::RemoteBranch => gpui_kit::assets::IconName::Cloud.path(),
                        RefKind::Tag => gpui_kit::assets::IconName::Tag.path(),
                        _ => gpui_kit::assets::IconName::GitBranch.path(),
                    };
                    let show_synced_cloud = badge.kind == RefKind::LocalBranch && badge.has_remote;

                    row.child(
                        h_flex()
                            .flex_shrink_0()
                            .max_w(px(150.))
                            .px_1p5()
                            .py(px(1.))
                            .gap_1()
                            .items_center()
                            .rounded(px(4.))
                            .bg(bg)
                            .child(svg().path(icon_path).size(px(11.)).flex_shrink_0().text_color(fg))
                            .when(show_synced_cloud, |pill| {
                                pill.child(
                                    svg()
                                        .path(gpui_kit::assets::IconName::Cloud.path())
                                        .size(px(11.))
                                        .flex_shrink_0()
                                        .text_color(fg),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg)
                                    .child(badge.label),
                            ),
                    )
                })
                .when(extra_ref_count > 0, |row| {
                    row.child(
                        h_flex()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .gap(px(3.))
                            .items_center()
                            .rounded(px(4.))
                            .bg(p.bg_elevated)
                            .border_1()
                            .border_color(p.border)
                            .child(
                                svg()
                                    .path(gpui_kit::assets::IconName::GitBranch.path())
                                    .size(px(10.))
                                    .flex_shrink_0()
                                    .text_color(p.accent_blue),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_secondary)
                                    .child(format!("+{extra_ref_count}")),
                            ),
                    )
                })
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
    let l = app.language;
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
            .child(l.t(
                "Select a commit above to inspect details and file diffs.",
                "위에서 커밋을 선택하면 상세 정보와 파일 Diff를 확인할 수 있습니다.",
            ))
            .into_any_element();
    };

    let file_view = cx.entity().clone();
    let diffs = &repo.commit_preview.files;
    let is_loading_diff = repo.is_loading_diff;
    let sel_file_idx = repo.selected_commit_file_idx;
    let active_diff = diffs.get(sel_file_idx);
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
                                        .child(format!("{}: {}", l.t("Commit", "커밋"), commit.short_oid)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format_relative_time_localized(commit.timestamp, l)),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child(commit.subject.clone()),
                        )
                        .when(!commit.body.trim().is_empty(), |col| {
                            col.child(
                                div()
                                    .id("commit-detail-body")
                                    .max_h(px(64.))
                                    .overflow_y_scroll()
                                    .px_1p5()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(p.bg_panel)
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .child(commit.body.trim().to_string()),
                            )
                        })
                        .child(div().text_xs().text_color(p.text_muted).child(format!(
                            "{}: {} <{}>",
                            l.t("Author", "작성자"),
                            commit.author_name,
                            commit.author_email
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
                                        .label(l.t("Checkout", "체크아웃"))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| this.checkout_ref(&oid_co, cx)),
                                        ),
                                )
                                .child(
                                    Button::new("h-br")
                                        .secondary()
                                        .xsmall()
                                        .label(l.t("+ Branch", "+ 브랜치"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_input_modal(
                                                ModalKind::CreateBranch {
                                                    from_ref: Some(oid_br.clone()),
                                                },
                                                "",
                                                "",
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("h-tag")
                                        .ghost()
                                        .xsmall()
                                        .label(l.t("+ Tag", "+ 태그"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_input_modal(
                                                ModalKind::CreateTag {
                                                    target_oid: oid_tag.clone(),
                                                },
                                                "",
                                                "",
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("h-cp")
                                        .ghost()
                                        .xsmall()
                                        .label(l.t("Cherry-pick", "체리픽"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.cherry_pick_commit(&oid_cp, cx)
                                        })),
                                )
                                .child(
                                    Button::new("h-rev")
                                        .ghost()
                                        .xsmall()
                                        .label(l.t("Revert", "리버트"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.revert_commit(&oid_rev, cx)
                                        })),
                                )
                                .child(
                                    Button::new("h-rb")
                                        .warning()
                                        .xsmall()
                                        .label(l.t("Rebase -i", "리베이스 -i"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_interactive_rebase(&oid_rb, cx)
                                        })),
                                )
                                .child(
                                    Button::new("h-rs-s")
                                        .ghost()
                                        .xsmall()
                                        .label(l.t("Reset Soft", "소프트 리셋"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.reset_to_commit(&oid_rs_soft, ResetMode::Soft, cx);
                                        })),
                                )
                                .child(
                                    Button::new("h-rs-h")
                                        .danger()
                                        .xsmall()
                                        .label(l.t("Reset Hard", "하드 리셋"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.reset_to_commit(&oid_rs_hard, ResetMode::Hard, cx);
                                        })),
                                ),
                        ),
                )
                // Changed Files List
                .child(
                    uniform_list("hist-files-scroll", diffs.len(), move |range, _, cx| {
                        let Some(repo) = file_view.read(cx).active_repo() else {
                            return Vec::new();
                        };
                        range
                            .filter_map(|i| {
                                let fd = repo.commit_preview.files.get(i)?;
                                let view = file_view.clone();
                                let active = i == sel_file_idx;
                                Some(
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
                                        .on_click(move |_, _, cx| {
                                            view.update(cx, |this, cx| {
                                                if let Some(r) = this.active_repo_mut() {
                                                    r.selected_commit_file_idx = i;
                                                    r.history_diff_scroll_handle
                                                        .scroll_to_item(0, ScrollStrategy::Top);
                                                }
                                                cx.notify();
                                            })
                                        })
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .truncate()
                                                .text_xs()
                                                .text_color(p.text_primary)
                                                .child(fd.path.clone()),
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
                                        ),
                                )
                            })
                            .collect()
                    })
                    .flex_1()
                    .min_h_0()
                    .w_full(),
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
                                .child(active_diff.as_ref().map(|d| d.path.clone()).unwrap_or_else(|| {
                                    if repo.commit_preview.error.is_some() {
                                        app.language.t("Preview unavailable", "미리보기 불가").into()
                                    } else if is_loading_diff {
                                        app.language.t("Loading...", "불러오는 중...").into()
                                    } else {
                                        l.t("No changed files", "변경된 파일 없음").into()
                                    }
                                })),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1()
                                .child(
                                    Button::new("hd-inline")
                                        .xsmall()
                                        .label(l.t("Inline", "인라인"))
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
                                        .label(l.t("Split", "분할"))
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
                        .child(if is_loading_diff {
                            v_flex()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .child(app.diff_spinner.clone())
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(app.language.t("Loading diff...", "Diff를 불러오는 중...")),
                                )
                                .into_any_element()
                        } else if let Some(error) = &repo.commit_preview.error {
                            div()
                                .p_3()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(error.clone())
                                .into_any_element()
                        } else {
                            match active_diff {
                                Some(d) => {
                                    let idx_ref = repo
                                        .commit_preview
                                        .file_indices
                                        .get(sel_file_idx)
                                        .cloned()
                                        .unwrap_or_default();
                                    render_diff_rows(
                                        d,
                                        &idx_ref,
                                        &repo.history_diff_scroll_handle,
                                        false,
                                        is_split,
                                        p,
                                        l,
                                        &mono_font,
                                        cx,
                                    )
                                }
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
                            }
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
                        .on_click(cx.listener(|this, _, window, cx| this.open_repo_dialog(window, cx)))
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
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.open_repo_dialog(window, cx)),
                                ),
                        )
                        .child(
                            Button::new("welcome-clone")
                                .secondary()
                                .small()
                                .label(l.t("Clone Repository", "저장소 클론"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_clone_modal(window, cx);
                                })),
                        )
                        .child(
                            Button::new("welcome-init")
                                .secondary()
                                .small()
                                .label(l.t("Create New Repo", "새 저장소 생성"))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.init_repo_dialog(window, cx)),
                                ),
                        ),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_ref(name: &str, kind: RefKind, is_current: bool) -> GitRef {
        GitRef {
            name: name.into(),
            full_name: name.into(),
            oid: "abc1234".into(),
            ref_oid: "abc1234".into(),
            kind,
            is_current,
            upstream: None,
            push_remote: None,
            push_branch: None,
            ahead: 0,
            behind: 0,
        }
    }

    #[core::prelude::v1::test]
    fn condenses_synced_origin_and_multiple_refs_with_full_tooltip() {
        let refs = vec![
            mk_ref("main", RefKind::LocalBranch, true),
            mk_ref("origin/main", RefKind::RemoteBranch, false),
            mk_ref("origin", RefKind::RemoteBranch, false),
            mk_ref("origin/HEAD", RefKind::RemoteBranch, false),
            mk_ref("release/v0.1", RefKind::LocalBranch, false),
            mk_ref("v0.1.0", RefKind::Tag, false),
        ];

        let (primary, extra, tip) = summarize_commit_refs(&refs);
        let primary = primary.expect("primary badge expected");
        assert_eq!(primary.label, "main");
        assert!(primary.is_current);
        assert!(primary.has_remote);
        assert_eq!(extra, 2); // release/v0.1 + v0.1.0

        let tip_data = tip.expect("tooltip expected");
        assert_eq!(tip_data.remotes, vec!["origin/main".to_string()]);
        let tip_str = tip_data.summary_text(AppLanguage::En);
        assert!(tip_str.contains("main (HEAD)"));
        assert!(tip_str.contains("release/v0.1"));
        assert!(tip_str.contains("origin/main"));
        assert!(tip_str.contains("v0.1.0"));
    }
}
