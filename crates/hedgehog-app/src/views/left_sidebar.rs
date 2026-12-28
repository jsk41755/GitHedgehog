use crate::state::{GitHedgehogApp, ModalKind, SidebarRow, SidebarSectionKind, WorkspaceView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::Arc;

const SIDEBAR_ROW_H: f32 = 26.0;

/// Repository Left Navigation Sidebar:
/// - Pinned WORKSPACE switcher (`File Status`, `History`, `Search`)
/// - Reference-based virtualized Tree (`uniform_list` over cached `Arc<[SidebarRow]>` indices):
///   zero per-frame cloning of branches/tags/remotes and O(visible rows) rendering.
pub fn render_left_sidebar(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let Some(repo) = app.active_repo() else {
        return v_flex()
            .w(px(238.))
            .h_full()
            .bg(p.bg_sidebar)
            .border_r_1()
            .border_color(p.border)
            .p_3()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.text_muted)
                    .child(l.t("WORKSPACE", "작업 공간")),
            )
            .child(div().text_xs().text_color(p.text_muted).child(l.t(
                "Open or clone a repository to inspect File Status, History, Branches, and Remotes.",
                "저장소를 열거나 클론하면 파일 상태, 히스토리, 브랜치 및 원격 저장소를 확인할 수 있습니다.",
            )))
            .into_any_element();
    };

    let view_mode = repo.workspace_view;
    let dirty = repo.status.total_changes();
    let has_conflicts = repo.status.has_conflicts();
    let is_rebasing = repo.summary.state == hedgehog_core::RepoState::Rebasing;
    let rows = Arc::clone(&repo.sidebar_rows);
    let row_count = rows.len();
    let scroll_handle = repo.sidebar_scroll_handle.clone();
    let view = cx.entity().clone();

    v_flex()
        .id("workspace-sidebar")
        .w(px(238.))
        .flex_shrink_0()
        .h_full()
        .bg(p.bg_sidebar)
        .border_r_1()
        .border_color(p.border)
        // === PINNED WORKSPACE NAVIGATION BLOCK ===
        .child(
            v_flex()
                .flex_shrink_0()
                .w_full()
                .pt_2()
                .px_2()
                .gap_0p5()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_muted)
                        .child(l.t("WORKSPACE", "작업 공간")),
                )
                .child(workspace_nav_row(
                    "ws-file-status",
                    "▤",
                    l.t("File Status", "파일 상태"),
                    if dirty > 0 { Some(dirty.to_string()) } else { None },
                    has_conflicts,
                    view_mode == WorkspaceView::FileStatus || view_mode == WorkspaceView::MergeConflict,
                    p,
                    cx.listener(|this, _, _, cx| {
                        if let Some(r) = this.active_repo_mut() {
                            r.workspace_view = WorkspaceView::FileStatus;
                        }
                        cx.notify();
                    }),
                ))
                .child(workspace_nav_row(
                    "ws-history",
                    "⑂",
                    l.t("History", "히스토리"),
                    None,
                    false,
                    view_mode == WorkspaceView::History,
                    p,
                    cx.listener(|this, _, _, cx| {
                        if let Some(r) = this.active_repo_mut() {
                            r.workspace_view = WorkspaceView::History;
                        }
                        cx.notify();
                    }),
                ))
                .when(is_rebasing, |el| {
                    el.child(workspace_nav_row(
                        "ws-rebase",
                        "↻",
                        l.t("Resume Rebase", "리베이스 계속하기"),
                        None,
                        true,
                        view_mode == WorkspaceView::InteractiveRebase,
                        p,
                        cx.listener(|this, _, _, cx| {
                            if let Some(r) = this.active_repo_mut() {
                                r.workspace_view = WorkspaceView::InteractiveRebase;
                            }
                            cx.notify();
                        }),
                    ))
                })
                .child(workspace_nav_row(
                    "ws-search",
                    "⌕",
                    l.t("Search", "검색"),
                    None,
                    false,
                    false,
                    p,
                    cx.listener(|this, _, window, cx| {
                        if let Some(r) = this.active_repo_mut() {
                            r.workspace_view = WorkspaceView::History;
                        }
                        this.search_input.update(cx, |s, cx| s.focus(window, cx));
                        cx.notify();
                    }),
                ))
                .child(div().h(px(1.)).w_full().bg(p.border_subtle).my_1p5()),
        )
        // === VIRTUALIZED REFERENCE-BASED TREE LIST ===
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_2()
                .pb_2()
                .overflow_hidden()
                .child(
                    uniform_list("sidebar-tree-list", row_count, move |range, _, cx| {
                        let app_ref = view.read(cx);
                        let p = app_ref.palette;
                        let l = app_ref.language;
                        let sec = &app_ref.sidebar_sections;
                        let Some(repo) = app_ref.active_repo() else {
                            return Vec::new();
                        };
                        let selected_oid = repo.selected_commit().map(|c| c.oid.as_str());
                        let counts = repo.sidebar_counts;
                        let pr_disabled_reason = if !app_ref.backend_config.is_backend_configured() {
                            Some(l.t(
                                "Unavailable in local-only mode (requires GitHub sign-in)",
                                "로컬 전용 모드에서는 사용할 수 없습니다 (GitHub 로그인 필요)",
                            ))
                        } else if app_ref.github_token.is_none() {
                            Some(l.t(
                                "Sign in with GitHub to use Pull Requests",
                                "Pull Request 기능을 사용하려면 GitHub에 로그인하세요",
                            ))
                        } else if repo.github_owner_repo().is_none() {
                            Some(l.t(
                                "No GitHub remote configured for this repository",
                                "이 저장소에 GitHub 원격 저장소가 연결되어 있지 않습니다",
                            ))
                        } else {
                            None
                        };

                        range
                            .filter_map(|row_idx| {
                                let row = *rows.get(row_idx)?;
                                Some(render_sidebar_row(
                                    row_idx,
                                    row,
                                    repo,
                                    sec,
                                    counts,
                                    selected_oid,
                                    pr_disabled_reason,
                                    p,
                                    l,
                                    &view,
                                ))
                            })
                            .collect()
                    })
                    .track_scroll(&scroll_handle)
                    .size_full(),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_sidebar_row(
    row_idx: usize,
    row: SidebarRow,
    repo: &crate::state::OpenRepoTab,
    sec: &crate::state::SidebarSections,
    counts: crate::state::SidebarCounts,
    selected_oid: Option<&str>,
    pr_disabled_reason: Option<&'static str>,
    p: crate::theme::HedgehogPalette,
    l: crate::i18n::AppLanguage,
    view: &Entity<GitHedgehogApp>,
) -> AnyElement {
    match row {
        SidebarRow::SectionHeader(kind) => {
            let (id, title, count, expanded) = match kind {
                SidebarSectionKind::Branches => (
                    "sec-branches",
                    l.t("BRANCHES", "브랜치"),
                    counts.local_branches,
                    sec.branches,
                ),
                SidebarSectionKind::Tags => ("sec-tags", l.t("TAGS", "태그"), counts.tags, sec.tags),
                SidebarSectionKind::Remotes => (
                    "sec-remotes",
                    l.t("REMOTES", "원격 저장소"),
                    counts.remote_branches,
                    sec.remotes,
                ),
                SidebarSectionKind::Stashes => (
                    "sec-stashes",
                    l.t("STASHES", "스태시"),
                    counts.stashes,
                    sec.stashes,
                ),
                SidebarSectionKind::Worktrees => (
                    "sec-wt",
                    l.t("WORKTREES", "작업 트리"),
                    counts.worktrees,
                    sec.worktrees,
                ),
                SidebarSectionKind::Submodules => (
                    "sec-sub",
                    l.t("SUBMODULES", "서브모듈"),
                    counts.submodules,
                    sec.submodules,
                ),
                SidebarSectionKind::PullRequests => (
                    "sec-prs",
                    l.t("PULL REQUESTS", "Pull Request"),
                    counts.pull_requests,
                    sec.pull_requests,
                ),
                SidebarSectionKind::LfsHooks => (
                    "sec-lfs",
                    l.t("GIT LFS & HOOKS", "Git LFS 및 훅"),
                    counts.lfs_hooks,
                    sec.lfs_hooks,
                ),
            };
            let v = view.clone();
            tree_header(id, title, count, expanded, p, move |_, _, cx| {
                v.update(cx, |this, cx| this.toggle_sidebar_section(kind, cx));
            })
            .into_any_element()
        }
        SidebarRow::LocalBranch(ref_idx) => {
            let Some(b) = repo.refs.get(ref_idx) else {
                return div().h(px(SIDEBAR_ROW_H)).into_any_element();
            };
            let is_cur = b.is_current;
            let is_focused = selected_oid == Some(b.oid.as_str());
            let name = b.canonical_name().to_string();
            let name_focus = name.clone();
            let oid_focus = b.oid.clone();
            let name_co = name.clone();
            let name_merge = b.full_name.clone();
            let name_ren = name.clone();
            let root_ren = repo.engine.repo_path.clone();
            let name_del = name.clone();
            let v_row = view.clone();
            let v_ren = view.clone();
            let v_co = view.clone();
            let v_m = view.clone();
            let v_d = view.clone();

            h_flex()
                .id(("st-branch", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_1()
                .rounded_md()
                .items_center()
                .justify_between()
                .bg(if is_cur || is_focused {
                    p.bg_selected
                } else {
                    gpui_kit::transparent_black()
                })
                .hover(|s| s.bg(p.bg_hover))
                .cursor_pointer()
                .on_click(move |ev: &ClickEvent, window, cx| {
                    v_row.update(cx, |this, cx| {
                        if ev.click_count() >= 2 && !is_cur {
                            this.checkout_ref(&name, cx);
                        } else {
                            this.focus_commit_by_oid(&oid_focus, &name_focus, window, cx);
                        }
                    });
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(if is_cur { p.accent_blue } else { p.text_muted })
                                .child(if is_cur { "●" } else { "○" }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(if is_cur {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_cur { p.text_primary } else { p.text_secondary })
                                .child(b.name.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_0p5()
                        .items_center()
                        .when(b.ahead > 0 || b.behind > 0, |r| {
                            r.child(
                                div()
                                    .text_xs()
                                    .text_color(p.accent_blue)
                                    .child(format!("↑{}↓{}", b.ahead, b.behind)),
                            )
                        })
                        .child(
                            Button::new(("br-ren", row_idx))
                                .ghost()
                                .xsmall()
                                .label("✎")
                                .tooltip(l.t("Rename branch", "브랜치 이름 변경"))
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    v_ren.update(cx, |this, cx| {
                                        this.open_input_modal(
                                            ModalKind::RenameBranch {
                                                root: root_ren.clone(),
                                                old_name: name_ren.clone(),
                                            },
                                            &name_ren,
                                            "",
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .when(!is_cur, |r| {
                            r.child(
                                Button::new(("br-co", row_idx))
                                    .ghost()
                                    .xsmall()
                                    .label("↱")
                                    .tooltip(l.t("Checkout branch", "브랜치 체크아웃"))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        v_co.update(cx, |this, cx| this.checkout_ref(&name_co, cx));
                                    }),
                            )
                            .child(
                                Button::new(("br-m", row_idx))
                                    .ghost()
                                    .xsmall()
                                    .label("⑂")
                                    .tooltip(l.t("Merge into HEAD", "HEAD로 병합"))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        v_m.update(cx, |this, cx| this.merge_branch(&name_merge, cx));
                                    }),
                            )
                            .child(
                                Button::new(("br-d", row_idx))
                                    .ghost()
                                    .xsmall()
                                    .label("×")
                                    .tooltip(l.t("Delete branch", "브랜치 삭제"))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        v_d.update(cx, |this, cx| this.delete_branch(&name_del, false, cx));
                                    }),
                            )
                        }),
                )
                .into_any_element()
        }
        SidebarRow::Tag(ref_idx) => {
            let Some(t) = repo.refs.get(ref_idx) else {
                return div().h(px(SIDEBAR_ROW_H)).into_any_element();
            };
            let tname = t.canonical_name().to_string();
            let tname_focus = tname.clone();
            let toid = t.oid.clone();
            let tpush_ref = t.full_name.clone();
            let tdel = tname.clone();
            let is_focused = selected_oid == Some(t.oid.as_str());
            let v_row = view.clone();
            let v_push = view.clone();
            let v_del = view.clone();
            h_flex()
                .id(("st-tag", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_1()
                .rounded_md()
                .items_center()
                .justify_between()
                .bg(if is_focused {
                    p.bg_selected
                } else {
                    gpui_kit::transparent_black()
                })
                .hover(|s| s.bg(p.bg_hover))
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    v_row.update(cx, |this, cx| {
                        this.focus_commit_by_oid(&toid, &tname_focus, window, cx)
                    });
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(
                            svg()
                                .path(gpui_kit::assets::IconName::Tag.path())
                                .size(px(11.))
                                .flex_shrink_0()
                                .text_color(p.accent_amber),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(if is_focused {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_focused {
                                    p.text_primary
                                } else {
                                    p.text_secondary
                                })
                                .child(tname),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_0p5()
                        .child(
                            Button::new(("tag-p", row_idx))
                                .ghost()
                                .xsmall()
                                .label("↑")
                                .tooltip(l.t("Push tag to remote", "원격에 태그 푸시"))
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    v_push.update(cx, |this, cx| {
                                        this.open_push_tag(Some(tpush_ref.clone()), window, cx)
                                    });
                                }),
                        )
                        .child(
                            Button::new(("tag-d", row_idx))
                                .ghost()
                                .xsmall()
                                .label("×")
                                .tooltip(l.t("Delete tag", "태그 삭제"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    v_del.update(cx, |this, cx| this.confirm_delete_tag(&tdel, cx));
                                }),
                        ),
                )
                .into_any_element()
        }
        SidebarRow::AddRemoteButton => {
            let v = view.clone();
            h_flex()
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .items_center()
                .child(
                    Button::new("remote-add")
                        .ghost()
                        .xsmall()
                        .label(l.t("+ Add remote", "+ 원격 저장소 추가"))
                        .on_click(move |_, window, cx| {
                            v.update(cx, |this, cx| this.open_add_remote(window, cx));
                        }),
                )
                .into_any_element()
        }
        SidebarRow::RemoteHeader {
            remote_idx,
            fallback_branch_ref_idx,
        } => {
            let (remote_name, remote_url) = match remote_idx.and_then(|i| repo.remotes.get(i)) {
                Some(r) => (r.name.clone(), r.fetch_url.clone()),
                None => {
                    let fallback = repo
                        .refs
                        .get(fallback_branch_ref_idx)
                        .and_then(|r| r.name.split_once('/').map(|(n, _)| n.to_string()))
                        .unwrap_or_else(|| "origin".to_string());
                    (fallback, String::new())
                }
            };
            let edit_root = repo.engine.repo_path.clone();
            let edit_name = remote_name.clone();
            let edit_url = remote_url.clone();
            let remove_name = remote_name.clone();
            let v_edit = view.clone();
            let v_rem = view.clone();

            h_flex()
                .id(("st-rem-server", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_1()
                .gap_1p5()
                .items_center()
                .when(!remote_url.is_empty() && !remote_url.contains('@'), |r| {
                    let url_tip = format!("{}: {remote_url}", l.t("Remote repository", "원격 저장소"));
                    r.tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(url_tip.clone()).build(window, cx)
                    })
                })
                .child(
                    svg()
                        .path(gpui_kit::assets::IconName::Globe.path())
                        .size(px(11.))
                        .flex_shrink_0()
                        .text_color(p.text_muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child(remote_name),
                )
                .when(!remote_url.is_empty(), |r| {
                    r.child(
                        Button::new(("remote-edit", row_idx))
                            .ghost()
                            .xsmall()
                            .label("✎")
                            .tooltip(l.t("Edit remote URL", "원격 URL 수정"))
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                v_edit.update(cx, |this, cx| {
                                    this.open_input_modal(
                                        ModalKind::EditRemoteUrl {
                                            root: edit_root.clone(),
                                            name: edit_name.clone(),
                                        },
                                        &edit_url,
                                        "",
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .child(
                        Button::new(("remote-remove", row_idx))
                            .ghost()
                            .xsmall()
                            .label(l.t("Remove", "삭제"))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                v_rem.update(cx, |this, cx| this.confirm_remove_remote(&remove_name, cx));
                            }),
                    )
                })
                .into_any_element()
        }
        SidebarRow::RemoteBranch(ref_idx) => {
            let Some(b) = repo.refs.get(ref_idx) else {
                return div().h(px(SIDEBAR_ROW_H)).into_any_element();
            };
            // Always pass the canonical `refs/remotes/<remote>/<branch>` ref so a local branch
            // with the same short name (e.g. `origin/feature`) can never hijack remote checkout.
            let checkout_target = b.full_name.clone();
            let checkout_target_btn = b.full_name.clone();
            let name_focus = b.name.clone();
            let oid_focus = b.oid.clone();
            let short_branch = b
                .name
                .split_once('/')
                .map(|(_, rest)| rest.to_string())
                .unwrap_or_else(|| b.name.clone());
            let is_focused = selected_oid == Some(b.oid.as_str());
            let v_row = view.clone();
            let v_co = view.clone();

            h_flex()
                .id(("st-rem", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_5()
                .pr_1()
                .rounded_md()
                .items_center()
                .justify_between()
                .bg(if is_focused {
                    p.bg_selected
                } else {
                    gpui_kit::transparent_black()
                })
                .hover(|s| s.bg(p.bg_hover))
                .cursor_pointer()
                .on_click(move |ev: &ClickEvent, window, cx| {
                    v_row.update(cx, |this, cx| {
                        if ev.click_count() >= 2 {
                            this.checkout_ref(&checkout_target, cx);
                        } else {
                            this.focus_commit_by_oid(&oid_focus, &name_focus, window, cx);
                        }
                    });
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(
                            svg()
                                .path(gpui_kit::assets::IconName::GitBranch.path())
                                .size(px(11.))
                                .flex_shrink_0()
                                .text_color(p.accent_blue),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(if is_focused {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_focused {
                                    p.text_primary
                                } else {
                                    p.text_secondary
                                })
                                .child(short_branch),
                        ),
                )
                .child(
                    Button::new(("rem-co", row_idx))
                        .ghost()
                        .xsmall()
                        .label("↱")
                        .tooltip(l.t("Checkout remote branch", "원격 브랜치 체크아웃"))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            v_co.update(cx, |this, cx| this.checkout_ref(&checkout_target_btn, cx));
                        }),
                )
                .into_any_element()
        }
        SidebarRow::Stash(stash_idx) => {
            let Some(st) = repo.stashes.get(stash_idx) else {
                return div().h(px(SIDEBAR_ROW_H)).into_any_element();
            };
            let idx = st.index;
            let oid_preview = st.oid.clone();
            let oid_apply = st.oid.clone();
            let oid_pop = st.oid.clone();
            let oid_drop = st.oid.clone();
            let stash_msg = st.message.clone();
            let stash_msg_preview = st.message.clone();
            let stash_msg_drop = st.message.clone();
            let v_prev = view.clone();
            let v_apply = view.clone();
            let v_pop = view.clone();
            let v_drop = view.clone();

            h_flex()
                .id(("st-stash", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_1()
                .rounded_md()
                .items_center()
                .justify_between()
                .hover(|s| s.bg(p.bg_hover))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    v_prev.update(cx, |this, cx| {
                        this.open_stash_preview(idx, oid_preview.clone(), stash_msg_preview.clone(), cx);
                    });
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(stash_msg),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_0p5()
                        .child(
                            Button::new(("st-sapply", row_idx))
                                .ghost()
                                .xsmall()
                                .label(l.t("Apply", "적용"))
                                .tooltip(l.t("Apply stash (keep in list)", "스태시 적용 (목록 유지)"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    v_apply.update(cx, |this, cx| {
                                        this.stash_action(idx, &oid_apply, "apply", cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new(("st-spop", row_idx))
                                .ghost()
                                .xsmall()
                                .label("Pop")
                                .tooltip(l.t("Pop stash (apply and remove)", "스태시 Pop (적용 후 제거)"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    v_pop.update(cx, |this, cx| {
                                        this.stash_action(idx, &oid_pop, "pop", cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new(("st-sdrop", row_idx))
                                .ghost()
                                .xsmall()
                                .label("×")
                                .tooltip(l.t("Drop stash", "스태시 삭제"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    v_drop.update(cx, |this, cx| {
                                        this.confirm_stash_drop(idx, &oid_drop, &stash_msg_drop, cx);
                                    });
                                }),
                        ),
                )
                .into_any_element()
        }
        SidebarRow::AddWorktreeButton => {
            let v = view.clone();
            h_flex()
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .items_center()
                .child(
                    Button::new("st-add-wt")
                        .ghost()
                        .xsmall()
                        .label(l.t("+ Add Worktree", "+ 작업 트리 추가"))
                        .on_click(move |_, window, cx| {
                            v.update(cx, |this, cx| {
                                this.open_input_modal(ModalKind::AddWorktree, "", "", window, cx);
                            });
                        }),
                )
                .into_any_element()
        }
        SidebarRow::Worktree(wt_idx) => {
            let Some(wt) = repo.worktrees.get(wt_idx) else {
                return div().h(px(SIDEBAR_ROW_H)).into_any_element();
            };
            let label = wt.branch.clone().unwrap_or_else(|| {
                wt.path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string()
            });
            let wt_path = wt.path.clone();
            let wt_term_path = wt.path.clone();
            let wt_term_title = label.clone();
            let is_main = wt.is_main;
            let v_term = view.clone();
            let v_rm = view.clone();

            h_flex()
                .id(("st-wt", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_1()
                .gap_1()
                .rounded_md()
                .items_center()
                .justify_between()
                .hover(|s| s.bg(p.bg_hover))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(if is_main {
                            format!("★ {label}")
                        } else {
                            format!("⎇ {label}")
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_0p5()
                        .child(
                            Button::new(("st-wt-t", row_idx))
                                .ghost()
                                .xsmall()
                                .label(">_")
                                .on_click(move |_, _, cx| {
                                    v_term.update(cx, |this, cx| {
                                        this.spawn_terminal_session(
                                            wt_term_title.clone(),
                                            wt_term_path.clone(),
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .when(!is_main, |r| {
                            r.child(
                                Button::new(("st-wt-rm", row_idx))
                                    .ghost()
                                    .xsmall()
                                    .label("×")
                                    .tooltip(l.t("Remove worktree", "작업 트리 삭제"))
                                    .on_click(move |_, _, cx| {
                                        v_rm.update(cx, |this, cx| {
                                            this.confirm_remove_worktree(wt_path.clone(), cx);
                                        });
                                    }),
                            )
                        }),
                )
                .into_any_element()
        }
        SidebarRow::SubmoduleUpdateButton => {
            let v = view.clone();
            h_flex()
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .items_center()
                .child(
                    Button::new("st-sub-upd")
                        .ghost()
                        .xsmall()
                        .label(l.t("↻ Update --init", "↻ 서브모듈 업데이트"))
                        .on_click(move |_, _, cx| {
                            v.update(cx, |this, cx| this.submodule_update(cx));
                        }),
                )
                .into_any_element()
        }
        SidebarRow::Submodule(sm_idx) => {
            let Some(sm) = repo.submodules.get(sm_idx) else {
                return div().h(px(SIDEBAR_ROW_H)).into_any_element();
            };
            h_flex()
                .id(("st-sm", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(format!("📦 {}", sm.path)),
                )
                .into_any_element()
        }
        SidebarRow::PrActionsRow => {
            let v_new = view.clone();
            let v_sync = view.clone();
            let pr_disabled = pr_disabled_reason.is_some();
            let create_tip = pr_disabled_reason
                .unwrap_or_else(|| l.t("Create a GitHub Pull Request", "GitHub Pull Request 생성"));
            let sync_tip = pr_disabled_reason
                .unwrap_or_else(|| l.t("Sync GitHub Pull Requests", "GitHub Pull Request 동기화"));
            h_flex()
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_1()
                .items_center()
                .justify_between()
                .child(
                    Button::new("st-new-pr")
                        .ghost()
                        .xsmall()
                        .disabled(pr_disabled)
                        .label(l.t("+ Create PR", "+ PR 생성"))
                        .tooltip(create_tip)
                        .on_click(move |_, window, cx| {
                            v_new.update(cx, |this, cx| {
                                this.open_input_modal(ModalKind::CreatePullRequest, "", "main", window, cx);
                            });
                        }),
                )
                .child(
                    Button::new("st-sync-pr")
                        .ghost()
                        .xsmall()
                        .disabled(pr_disabled)
                        .label("↻")
                        .tooltip(sync_tip)
                        .on_click(move |_, _, cx| {
                            v_sync.update(cx, |this, cx| this.refresh_repo_github_prs(cx));
                        }),
                )
                .into_any_element()
        }
        SidebarRow::PullRequest(pr_idx) => {
            let Some(pr) = repo.repo_prs.get(pr_idx) else {
                return div().h(px(SIDEBAR_ROW_H)).into_any_element();
            };
            let pr_number = pr.number.clone();
            let branch = pr.head_branch.clone();
            let url = pr.web_url.clone();
            let v = view.clone();
            h_flex()
                .id(("st-pr", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_2()
                .rounded_md()
                .items_center()
                .hover(|s| s.bg(p.bg_hover))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    if !pr_number.is_empty() {
                        v.update(cx, |this, cx| {
                            this.checkout_pull_request_for_repo(&pr_number, branch.as_deref(), cx)
                        });
                    } else if let Some(ref br) = branch {
                        v.update(cx, |this, cx| this.checkout_ref(br, cx));
                    } else {
                        let _ = open::that(&url);
                    }
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(p.accent_green)
                        .child(format!("{} {}", pr.number, pr.title)),
                )
                .into_any_element()
        }
        SidebarRow::LfsStatusRow => {
            let lfs_installed = repo.summary.lfs_installed;
            let root_track = repo.engine.repo_path.clone();
            let v_track = view.clone();
            let v_pull = view.clone();
            h_flex()
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_1()
                .items_center()
                .justify_between()
                .child(div().text_xs().text_color(p.text_muted).child(if lfs_installed {
                    l.t("LFS: Active", "LFS: 활성")
                } else {
                    l.t("LFS: Not Installed", "LFS: 미설치")
                }))
                .when(lfs_installed, |r| {
                    r.child(
                        h_flex()
                            .gap_0p5()
                            .child(
                                Button::new("st-lfs-track")
                                    .ghost()
                                    .xsmall()
                                    .label(l.t("+ Track", "+ 추적"))
                                    .tooltip(l.t("Track file pattern with Git LFS", "Git LFS 추적 패턴 추가"))
                                    .on_click(move |_, window, cx| {
                                        v_track.update(cx, |this, cx| {
                                            this.open_input_modal(
                                                ModalKind::LfsTrack {
                                                    root: root_track.clone(),
                                                },
                                                "",
                                                "",
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .child(
                                Button::new("st-lfs-pull")
                                    .ghost()
                                    .xsmall()
                                    .label("Pull")
                                    .on_click(move |_, _, cx| {
                                        v_pull.update(cx, |this, cx| this.lfs_pull(cx));
                                    }),
                            ),
                    )
                })
                .into_any_element()
        }
        SidebarRow::LfsFile(lfs_idx) => {
            let Some(lf) = repo.lfs_files.get(lfs_idx) else {
                return div().h(px(SIDEBAR_ROW_H)).into_any_element();
            };
            h_flex()
                .id(("st-lfs-file", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_2()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(if lf.downloaded {
                            p.accent_green
                        } else {
                            p.accent_amber
                        })
                        .child(if lf.downloaded { "●" } else { "○" }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(lf.path.clone()),
                )
                .into_any_element()
        }
        SidebarRow::HooksHeaderRow => h_flex()
            .w_full()
            .h(px(SIDEBAR_ROW_H))
            .pl_3()
            .pr_2()
            .items_center()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child(format!(
                        "{}: {} / {}",
                        l.t("Hooks", "훅 (Hooks)"),
                        counts.enabled_hooks,
                        repo.hooks.len()
                    )),
            )
            .into_any_element(),
        SidebarRow::Hook(hk_idx) => {
            let Some(hk) = repo.hooks.get(hk_idx) else {
                return div().h(px(SIDEBAR_ROW_H)).into_any_element();
            };
            h_flex()
                .id(("st-hook", row_idx))
                .w_full()
                .h(px(SIDEBAR_ROW_H))
                .pl_3()
                .pr_2()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(if hk.enabled { p.accent_green } else { p.text_muted })
                        .child(if hk.enabled { "✓" } else { "○" }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(if hk.enabled { p.text_primary } else { p.text_muted })
                        .child(hk.name.clone()),
                )
                .into_any_element()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn workspace_nav_row(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    badge: Option<String>,
    urgent: bool,
    active: bool,
    p: crate::theme::HedgehogPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .h(px(30.))
        .px_2p5()
        .rounded_md()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .bg(if active {
            p.accent_blue
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| {
            if active {
                s.bg(p.accent_blue)
            } else {
                s.bg(p.bg_hover)
            }
        })
        .on_click(on_click)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(if active {
                            rgb(0xFFFFFF).into()
                        } else {
                            p.accent_blue
                        })
                        .child(icon),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(if active {
                            FontWeight::BOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if active {
                            rgb(0xFFFFFF).into()
                        } else {
                            p.text_primary
                        })
                        .child(label),
                ),
        )
        .when_some(badge, |row, b| {
            row.child(
                div()
                    .px_1p5()
                    .rounded_full()
                    .bg(if urgent {
                        p.accent_red
                    } else if active {
                        rgba(0xFFFFFF33).into()
                    } else {
                        p.accent_blue
                    })
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(b),
            )
        })
}

fn tree_header(
    id: &'static str,
    title: &'static str,
    count: usize,
    expanded: bool,
    p: crate::theme::HedgehogPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .w_full()
        .h(px(SIDEBAR_ROW_H))
        .px_2()
        .rounded_md()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .hover(|s| s.bg(p.bg_hover))
        .on_click(on_click)
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(if expanded { "▾" } else { "▸" }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_muted)
                        .child(title),
                ),
        )
        .child(
            div()
                .px_1p5()
                .rounded_full()
                .bg(p.bg_elevated)
                .text_xs()
                .text_color(p.text_muted)
                .child(count.to_string()),
        )
}
