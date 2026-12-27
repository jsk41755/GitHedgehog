use crate::state::{GitHedgehogApp, ModalKind, WorkspaceView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::RefKind;

/// Repository Left Navigation Sidebar:
/// - Pinned WORKSPACE switcher (`File Status`, `History`, `Search`)
/// - Structured Tree sections: `BRANCHES`, `TAGS`, `REMOTES`, `STASHES`, `WORKTREES`, `SUBMODULES`, `PULL REQUESTS`, `LFS & HOOKS`.
pub fn render_left_sidebar(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let Some(repo) = app.active_repo() else {
        return v_flex()
            .w(px(236.))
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

    let view = repo.workspace_view;
    let dirty = repo.status.total_changes();
    let has_conflicts = repo.status.has_conflicts();
    let sec = app.sidebar_sections.clone();

    // Compute section counts cheaply and only clone vectors for expanded sections.
    let local_branch_count = repo
        .refs
        .iter()
        .filter(|r| r.kind == RefKind::LocalBranch)
        .count();
    let remote_branch_count = repo
        .refs
        .iter()
        .filter(|r| r.kind == RefKind::RemoteBranch)
        .count();
    let tag_count = repo.refs.iter().filter(|r| r.kind == RefKind::Tag).count();
    let stash_count = repo.stashes.len();
    let worktree_count = repo.worktrees.len();
    let submodule_count = repo.submodules.len();
    let pr_count = repo.repo_prs.len();
    let lfs_hooks_count = repo.lfs_files.len() + repo.hooks.iter().filter(|h| h.enabled).count();

    let local_branches: Vec<_> = if sec.branches {
        repo.refs
            .iter()
            .filter(|r| r.kind == RefKind::LocalBranch)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let remote_branches: Vec<_> = if sec.remotes {
        repo.refs
            .iter()
            .filter(|r| r.kind == RefKind::RemoteBranch)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let tags: Vec<_> = if sec.tags {
        repo.refs
            .iter()
            .filter(|r| r.kind == RefKind::Tag)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let stashes = if sec.stashes {
        repo.stashes.clone()
    } else {
        Vec::new()
    };
    let remotes = if sec.remotes {
        repo.remotes.clone()
    } else {
        Vec::new()
    };
    let submodules = if sec.submodules {
        repo.submodules.clone()
    } else {
        Vec::new()
    };
    let worktrees = if sec.worktrees {
        repo.worktrees.clone()
    } else {
        Vec::new()
    };
    let lfs_files = if sec.lfs_hooks {
        repo.lfs_files.clone()
    } else {
        Vec::new()
    };
    let hooks = if sec.lfs_hooks {
        repo.hooks.clone()
    } else {
        Vec::new()
    };
    let prs = if sec.pull_requests {
        repo.repo_prs.clone()
    } else {
        Vec::new()
    };
    let lfs_installed = repo.summary.lfs_installed;
    let repo_root = repo.engine.repo_path.clone();
    let repo_root_rem = repo_root.clone();
    let repo_root_lfs = repo_root.clone();
    let selected_commit_oid = repo.selected_commit().map(|c| c.oid.clone());

    div()
        .id("workspace-sidebar")
        .w(px(238.))
        .flex_shrink_0()
        .h_full()
        .bg(p.bg_sidebar)
        .border_r_1()
        .border_color(p.border)
        .overflow_y_scroll()
        .child(
            v_flex()
                .w_full()
                .py_2()
                .px_2()
                .gap_0p5()
                // === WORKSPACE NAVIGATION BLOCK ===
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
                    view == WorkspaceView::FileStatus || view == WorkspaceView::MergeConflict,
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
                    view == WorkspaceView::History,
                    p,
                    cx.listener(|this, _, _, cx| {
                        if let Some(r) = this.active_repo_mut() {
                            r.workspace_view = WorkspaceView::History;
                        }
                        cx.notify();
                    }),
                ))
                .when(repo.summary.state == hedgehog_core::RepoState::Rebasing, |el| {
                    el.child(workspace_nav_row(
                        "ws-rebase",
                        "↻",
                        l.t("Resume Rebase", "리베이스 계속하기"),
                        None,
                        true,
                        view == WorkspaceView::InteractiveRebase,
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
                .child(div().h(px(1.)).w_full().bg(p.border_subtle).my_1p5())
                // === BRANCHES ===
                .child(tree_header(
                    "sec-branches",
                    l.t("BRANCHES", "브랜치"),
                    local_branch_count,
                    sec.branches,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_sections.branches = !this.sidebar_sections.branches;
                        cx.notify();
                    }),
                ))
                .when(sec.branches, |el| {
                    let sel_oid_br = selected_commit_oid.as_deref();
                    el.children(local_branches.into_iter().enumerate().map(|(i, b)| {
                        let name = b.name.clone();
                        let name_focus = name.clone();
                        let oid = b.oid.clone();
                        let oid_focus = oid.clone();
                        let is_cur = b.is_current;
                        let is_focused = sel_oid_br == Some(b.oid.as_str());
                        let name_co = name.clone();
                        let name_merge = name.clone();
                        let name_ren = name.clone();
                        let root_ren = repo_root.clone();
                        let name_del = name.clone();
                        let oid_del = oid.clone();

                        h_flex()
                            .id(("st-branch", i))
                            .w_full()
                            .flex_shrink_0()
                            .h(px(26.))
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
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                if ev.click_count() >= 2 && !is_cur {
                                    this.checkout_ref(&name, cx);
                                } else {
                                    this.focus_commit_by_oid(&oid_focus, &name_focus, window, cx);
                                }
                            }))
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
                                            .text_color(if is_cur {
                                                p.text_primary
                                            } else {
                                                p.text_secondary
                                            })
                                            .child(b.name.clone()),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_0p5()
                                    .items_center()
                                    .when(b.ahead > 0 || b.behind > 0, |row| {
                                        row.child(
                                            div()
                                                .text_xs()
                                                .text_color(p.accent_blue)
                                                .child(format!("↑{}↓{}", b.ahead, b.behind)),
                                        )
                                    })
                                    .child(
                                        Button::new(("br-ren", i))
                                            .ghost()
                                            .xsmall()
                                            .label("✎")
                                            .tooltip(l.t("Rename branch", "브랜치 이름 변경"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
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
                                            })),
                                    )
                                    .when(!is_cur, |row| {
                                        row.child(
                                            Button::new(("br-co", i))
                                                .ghost()
                                                .xsmall()
                                                .label("↱")
                                                .tooltip(l.t("Checkout branch", "브랜치 체크아웃"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.checkout_ref(&name_co, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new(("br-m", i))
                                                .ghost()
                                                .xsmall()
                                                .label("⑂")
                                                .tooltip(l.t("Merge into HEAD", "HEAD로 병합"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.merge_branch(&name_merge, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new(("br-d", i))
                                                .ghost()
                                                .xsmall()
                                                .label("×")
                                                .tooltip(l.t("Delete branch", "브랜치 삭제"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.delete_branch(&name_del, &oid_del, false, cx);
                                                })),
                                        )
                                    }),
                            )
                    }))
                })
                // === TAGS ===
                .child(tree_header(
                    "sec-tags",
                    l.t("TAGS", "태그"),
                    tag_count,
                    sec.tags,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_sections.tags = !this.sidebar_sections.tags;
                        cx.notify();
                    }),
                ))
                .when(sec.tags, |el| {
                    let sel_oid_tag = selected_commit_oid.as_deref();
                    el.children(tags.into_iter().take(60).enumerate().map(|(i, t)| {
                        let tname = t.name.clone();
                        let tname_focus = t.name.clone();
                        let toid = t.oid.clone();
                        let tdel = t.name.clone();
                        let is_focused = sel_oid_tag == Some(t.oid.as_str());
                        h_flex()
                            .id(("st-tag", i))
                            .w_full()
                            .flex_shrink_0()
                            .h(px(24.))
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
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.focus_commit_by_oid(&toid, &tname_focus, window, cx);
                            }))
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
                                Button::new(("tag-d", i))
                                    .ghost()
                                    .xsmall()
                                    .label("×")
                                    .tooltip(l.t("Delete tag", "태그 삭제"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.confirm_delete_tag(&tdel, cx);
                                    })),
                            )
                    }))
                    .when(tag_count > 60, |col| {
                        let extra = tag_count - 60;
                        col.child(
                            div()
                                .pl_3()
                                .py_0p5()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(match l {
                                    crate::i18n::AppLanguage::En => format!("+{extra} more tags…"),
                                    crate::i18n::AppLanguage::Ko => format!("외 {extra}개 태그 더 있음…"),
                                }),
                        )
                    })
                })
                // === REMOTES ===
                .child(tree_header(
                    "sec-remotes",
                    l.t("REMOTES", "원격 저장소"),
                    remote_branch_count,
                    sec.remotes,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_sections.remotes = !this.sidebar_sections.remotes;
                        cx.notify();
                    }),
                ))
                .when(sec.remotes, |el| {
                    // Group remote-tracking branches under their remote server name (e.g. `origin`)
                    // so the remote server alias is clearly distinguished from remote branches.
                    let sel_oid_rem = selected_commit_oid.as_deref();
                    struct RemoteGroup {
                        name: String,
                        url: String,
                        branches: Vec<(usize, hedgehog_core::GitRef)>,
                    }
                    let mut grouped: Vec<RemoteGroup> = Vec::new();
                    for rem in &remotes {
                        grouped.push(RemoteGroup {
                            name: rem.name.clone(),
                            url: rem.fetch_url.clone(),
                            branches: Vec::new(),
                        });
                    }
                    for (idx, br) in remote_branches.into_iter().take(80).enumerate() {
                        let remote_name = br
                            .name
                            .split_once('/')
                            .map(|(r, _)| r.to_string())
                            .unwrap_or_else(|| "origin".to_string());
                        if let Some(group) = grouped.iter_mut().find(|g| g.name == remote_name) {
                            group.branches.push((idx, br));
                        } else {
                            grouped.push(RemoteGroup {
                                name: remote_name,
                                url: String::new(),
                                branches: vec![(idx, br)],
                            });
                        }
                    }

                    el.child(
                        Button::new("remote-add")
                            .ghost()
                            .xsmall()
                            .label(l.t("+ Add remote", "+ 원격 저장소 추가"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_add_remote(window, cx))),
                    )
                    .children(grouped.into_iter().enumerate().map(|(g_idx, group)| {
                        let RemoteGroup {
                            name: remote_name,
                            url: remote_url,
                            branches,
                        } = group;
                        let remove_name = remote_name.clone();
                        let edit_name = remote_name.clone();
                        let edit_url = remote_url.clone();
                        let edit_root = repo_root_rem.clone();
                        let branch_rows: Vec<AnyElement> = branches
                            .into_iter()
                            .map(|(i, b)| {
                                let name = b.name.clone();
                                let name_focus = b.name.clone();
                                let name_co = b.name.clone();
                                let oid_focus = b.oid.clone();
                                let short_branch = b
                                    .name
                                    .split_once('/')
                                    .map(|(_, rest)| rest.to_string())
                                    .unwrap_or_else(|| b.name.clone());
                                let is_focused = sel_oid_rem == Some(b.oid.as_str());
                                h_flex()
                                    .id(("st-rem", i))
                                    .w_full()
                                    .flex_shrink_0()
                                    .h(px(24.))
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
                                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                        if ev.click_count() >= 2 {
                                            this.checkout_ref(&name, cx);
                                        } else {
                                            this.focus_commit_by_oid(&oid_focus, &name_focus, window, cx);
                                        }
                                    }))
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
                                        Button::new(("rem-co", i))
                                            .ghost()
                                            .xsmall()
                                            .label("↱")
                                            .tooltip(l.t("Checkout remote branch", "원격 브랜치 체크아웃"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.checkout_ref(&name_co, cx);
                                            })),
                                    )
                                    .into_any_element()
                            })
                            .collect();

                        v_flex()
                            .w_full()
                            .flex_shrink_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .id(("st-rem-server", g_idx))
                                    .w_full()
                                    .h(px(22.))
                                    .pl_3()
                                    .pr_2()
                                    .gap_1p5()
                                    .items_center()
                                    .when(!remote_url.is_empty() && !remote_url.contains('@'), |row| {
                                        let url_tip = format!(
                                            "{}: {remote_url}",
                                            l.t("Remote repository", "원격 저장소")
                                        );
                                        row.tooltip(move |window, cx| {
                                            gpui_kit::component::tooltip::Tooltip::new(url_tip.clone())
                                                .build(window, cx)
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
                                    .when(!remote_url.is_empty(), |row| {
                                        row.child(
                                            Button::new(("remote-edit", g_idx))
                                                .ghost()
                                                .xsmall()
                                                .label("✎")
                                                .tooltip(l.t("Edit remote URL", "원격 URL 수정"))
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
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
                                                })),
                                        )
                                        .child(
                                            Button::new(("remote-remove", g_idx))
                                                .ghost()
                                                .xsmall()
                                                .label(l.t("Remove", "삭제"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.confirm_remove_remote(&remove_name, cx)
                                                })),
                                        )
                                    }),
                            )
                            .children(branch_rows)
                    }))
                    .when(remote_branch_count > 80, |col| {
                        let extra = remote_branch_count - 80;
                        col.child(
                            div()
                                .pl_3()
                                .py_0p5()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(match l {
                                    crate::i18n::AppLanguage::En => {
                                        format!("+{extra} more remote branches…")
                                    }
                                    crate::i18n::AppLanguage::Ko => {
                                        format!("외 {extra}개 원격 브랜치 더 있음…")
                                    }
                                }),
                        )
                    })
                })
                // === STASHES ===
                .child(tree_header(
                    "sec-stashes",
                    l.t("STASHES", "스태시"),
                    stash_count,
                    sec.stashes,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_sections.stashes = !this.sidebar_sections.stashes;
                        cx.notify();
                    }),
                ))
                .when(sec.stashes, |el| {
                    el.children(stashes.into_iter().map(|st| {
                        let idx = st.index;
                        let stash_msg = st.message.clone();
                        let stash_msg_preview = st.message.clone();
                        let stash_msg_drop = st.message.clone();
                        h_flex()
                            .id(("st-stash", idx))
                            .h(px(26.))
                            .pl_3()
                            .pr_1()
                            .rounded_md()
                            .items_center()
                            .justify_between()
                            .hover(|s| s.bg(p.bg_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_stash_preview(idx, stash_msg_preview.clone(), cx);
                            }))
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
                                    .gap_0p5()
                                    .child(
                                        Button::new(("st-sapply", idx))
                                            .ghost()
                                            .xsmall()
                                            .label(l.t("Apply", "적용"))
                                            .tooltip(
                                                l.t("Apply stash (keep in list)", "스태시 적용 (목록 유지)"),
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.stash_action(idx, "apply", cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("st-spop", idx))
                                            .ghost()
                                            .xsmall()
                                            .label("Pop")
                                            .tooltip(l.t(
                                                "Pop stash (apply and remove)",
                                                "스태시 Pop (적용 후 제거)",
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.stash_action(idx, "pop", cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("st-sdrop", idx))
                                            .ghost()
                                            .xsmall()
                                            .label("×")
                                            .tooltip(l.t("Drop stash", "스태시 삭제"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.confirm_stash_drop(idx, &stash_msg_drop, cx);
                                            })),
                                    ),
                            )
                    }))
                })
                // === WORKTREES ===
                .child(tree_header(
                    "sec-wt",
                    l.t("WORKTREES", "작업 트리"),
                    worktree_count,
                    sec.worktrees,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_sections.worktrees = !this.sidebar_sections.worktrees;
                        cx.notify();
                    }),
                ))
                .when(sec.worktrees, |el| {
                    el.child(
                        div().pl_3().pb_1().child(
                            Button::new("st-add-wt")
                                .ghost()
                                .xsmall()
                                .label(l.t("+ Add Worktree", "+ 작업 트리 추가"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_input_modal(ModalKind::AddWorktree, "", "", window, cx);
                                })),
                        ),
                    )
                    .children(worktrees.into_iter().enumerate().map(|(i, wt)| {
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
                        h_flex()
                            .id(("st-wt", i))
                            .w_full()
                            .h(px(24.))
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
                                    .child(Button::new(("st-wt-t", i)).ghost().xsmall().label(">_").on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.spawn_terminal_session(
                                                wt_term_title.clone(),
                                                wt_term_path.clone(),
                                                cx,
                                            );
                                        }),
                                    ))
                                    .when(!is_main, |row| {
                                        row.child(
                                            Button::new(("st-wt-rm", i))
                                                .ghost()
                                                .xsmall()
                                                .label("×")
                                                .tooltip(l.t("Remove worktree", "작업 트리 삭제"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.confirm_remove_worktree(wt_path.clone(), cx);
                                                })),
                                        )
                                    }),
                            )
                    }))
                })
                // === SUBMODULES ===
                .child(tree_header(
                    "sec-sub",
                    l.t("SUBMODULES", "서브모듈"),
                    submodule_count,
                    sec.submodules,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_sections.submodules = !this.sidebar_sections.submodules;
                        cx.notify();
                    }),
                ))
                .when(sec.submodules, |el| {
                    el.child(
                        div().pl_3().pb_1().child(
                            Button::new("st-sub-upd")
                                .ghost()
                                .xsmall()
                                .label(l.t("↻ Update --init", "↻ 서브모듈 업데이트"))
                                .on_click(cx.listener(|this, _, _, cx| this.submodule_update(cx))),
                        ),
                    )
                    .children(submodules.into_iter().enumerate().map(|(i, sm)| {
                        div()
                            .id(("st-sm", i))
                            .pl_3()
                            .py_0p5()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(format!("📦 {}", sm.path))
                    }))
                })
                // === PULL REQUESTS ===
                .child(tree_header(
                    "sec-prs",
                    l.t("PULL REQUESTS", "Pull Request"),
                    pr_count,
                    sec.pull_requests,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_sections.pull_requests = !this.sidebar_sections.pull_requests;
                        cx.notify();
                    }),
                ))
                .when(sec.pull_requests, |el| {
                    el.child(
                        h_flex()
                            .pl_3()
                            .pr_1()
                            .justify_between()
                            .child(
                                Button::new("st-new-pr")
                                    .ghost()
                                    .xsmall()
                                    .label(l.t("+ Create PR", "+ PR 생성"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_input_modal(
                                            ModalKind::CreatePullRequest,
                                            "",
                                            "main",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("st-sync-pr")
                                    .ghost()
                                    .xsmall()
                                    .label("↻")
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_repo_github_prs(cx))),
                            ),
                    )
                    .children(prs.into_iter().enumerate().map(|(i, pr)| {
                        let branch = pr.head_branch.clone();
                        let url = pr.web_url.clone();
                        h_flex()
                            .id(("st-pr", i))
                            .h(px(24.))
                            .pl_3()
                            .pr_2()
                            .rounded_md()
                            .items_center()
                            .hover(|s| s.bg(p.bg_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(ref br) = branch {
                                    this.checkout_ref(br, cx);
                                } else {
                                    let _ = open::that(&url);
                                }
                            }))
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(p.accent_green)
                                    .child(format!("{} {}", pr.number, pr.title)),
                            )
                    }))
                })
                // === LFS & HOOKS ===
                .child(tree_header(
                    "sec-lfs",
                    l.t("GIT LFS & HOOKS", "Git LFS 및 훅"),
                    lfs_hooks_count,
                    sec.lfs_hooks,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_sections.lfs_hooks = !this.sidebar_sections.lfs_hooks;
                        cx.notify();
                    }),
                ))
                .when(sec.lfs_hooks, |el| {
                    let enabled_hooks = hooks.iter().filter(|h| h.enabled).count();
                    let lfs_total = lfs_files.len();
                    let hooks_total = hooks.len();
                    let root_track = repo_root_lfs.clone();
                    el.child(
                        v_flex()
                            .pl_3()
                            .pr_1()
                            .gap_1()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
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
                                                        .tooltip(l.t(
                                                            "Track file pattern with Git LFS",
                                                            "Git LFS 추적 패턴 추가",
                                                        ))
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            this.open_input_modal(
                                                                ModalKind::LfsTrack {
                                                                    root: root_track.clone(),
                                                                },
                                                                "",
                                                                "",
                                                                window,
                                                                cx,
                                                            );
                                                        })),
                                                )
                                                .child(
                                                    Button::new("st-lfs-pull")
                                                        .ghost()
                                                        .xsmall()
                                                        .label("Pull")
                                                        .on_click(
                                                            cx.listener(|this, _, _, cx| this.lfs_pull(cx)),
                                                        ),
                                                ),
                                        )
                                    }),
                            )
                            .when(!lfs_files.is_empty(), |col| {
                                col.children(lfs_files.into_iter().take(30).enumerate().map(|(i, lf)| {
                                    h_flex()
                                        .id(("st-lfs-file", i))
                                        .w_full()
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
                                                .child(lf.path),
                                        )
                                }))
                                .when(lfs_total > 30, |c| {
                                    let extra = lfs_total - 30;
                                    c.child(div().text_xs().text_color(p.text_muted).child(match l {
                                        crate::i18n::AppLanguage::En => format!("+{extra} more LFS files…"),
                                        crate::i18n::AppLanguage::Ko => {
                                            format!("외 {extra}개 LFS 파일 더 있음…")
                                        }
                                    }))
                                })
                            })
                            .child(
                                div()
                                    .pt_0p5()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_muted)
                                    .child(format!(
                                        "{}: {enabled_hooks} / {hooks_total}",
                                        l.t("Hooks", "훅 (Hooks)"),
                                    )),
                            )
                            .children(hooks.into_iter().take(30).enumerate().map(|(i, hk)| {
                                h_flex()
                                    .id(("st-hook", i))
                                    .w_full()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(if hk.enabled {
                                                p.accent_green
                                            } else {
                                                p.text_muted
                                            })
                                            .child(if hk.enabled { "✓" } else { "○" }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(if hk.enabled {
                                                p.text_primary
                                            } else {
                                                p.text_muted
                                            })
                                            .child(hk.name),
                                    )
                            }))
                            .when(hooks_total > 30, |c| {
                                let extra = hooks_total - 30;
                                c.child(div().text_xs().text_color(p.text_muted).child(match l {
                                    crate::i18n::AppLanguage::En => format!("+{extra} more hooks…"),
                                    crate::i18n::AppLanguage::Ko => format!("외 {extra}개 훅 더 있음…"),
                                }))
                            }),
                    )
                }),
        )
        .into_any_element()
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
        .h(px(26.))
        .px_2()
        .mt_1()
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
