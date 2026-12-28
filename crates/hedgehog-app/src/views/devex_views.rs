use crate::state::{GitHedgehogApp, ModalKind};
use crate::theme::format_relative_time_localized;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;

/// Multi-Repo Workspaces View (Local on-device store or optional self-hosted sync).
pub fn render_workspaces_view(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let session = app.auth_session.as_ref();
    let local = session.is_some_and(|s| s.is_offline_local);
    let workspaces: Vec<_> = app
        .workspaces
        .iter()
        .enumerate()
        .filter(|(_, ws)| session.is_some_and(|s| ws.user_id == s.user_id))
        .collect();

    div()
        .id("workspaces-scroll")
        .size_full()
        .bg(p.bg_base)
        .overflow_y_scroll()
        .child(
            v_flex()
                .w_full()
                .p_6()
                .gap_4()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xl()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child(l.t("Multi-Repo Workspaces", "멀티 저장소 워크스페이스")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(if local {
                                    l.t("Workspaces are saved on this device only.", "워크스페이스는 이 기기에만 저장됩니다.")
                                } else {
                                    l.t(
                                        "Sync workspace names and repository paths to your account.",
                                        "워크스페이스 이름과 저장소 경로를 내 계정에 동기화합니다.",
                                    )
                                }),
                        ),
                )
                .child(
                    Button::new("ws-create-btn")
                        .primary()
                        .small()
                        .label(l.t("+ Create Workspace from Open Tabs", "+ 열린 탭으로 워크스페이스 생성"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_input_modal(ModalKind::CreateWorkspace, "", "", window, cx);
                        })),
                ),
        )
        .when(workspaces.is_empty(), |el| {
            el.child(
                v_flex()
                    .p_6()
                    .rounded_lg()
                    .bg(p.bg_panel)
                    .border_1()
                    .border_color(p.border)
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(l.t("No Workspaces yet", "생성된 워크스페이스가 없습니다")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(l.t(
                                "Open repositories and click '+ Create Workspace' to group them.",
                                "저장소를 연 뒤 '+ 열린 탭으로 워크스페이스 생성' 버튼을 눌러 그룹을 만들어 보세요.",
                            )),
                    ),
            )
        })
        .children(workspaces.into_iter().map(|(idx, ws)| {
            let paths = ws.repo_paths.clone();
            let ws_id = ws.id.clone();
            let ws_name_edit = ws.name.clone();
            let ws_desc_edit = ws.description.clone();
            v_flex()
                .id(("ws-card", idx))
                .p_4()
                .rounded_lg()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            v_flex()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.accent_blue)
                                        .child(ws.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format!(
                                            "{} · {} {} · {}",
                                            ws.description,
                                            paths.len(),
                                            l.t("repo(s)", "개 저장소"),
                                            format_relative_time_localized(ws.updated_at, l)
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_2()
                                .child(
                                    Button::new(("ws-fetch", idx))
                                        .secondary()
                                        .xsmall()
                                        .label(l.t("Batch Fetch All", "일괄 Fetch"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.batch_fetch_workspace(idx, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("ws-open-all", idx))
                                        .primary()
                                        .xsmall()
                                        .label(l.t("Open All Repos", "모든 저장소 열기"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            for p_str in &paths {
                                                this.open_repo_path(PathBuf::from(p_str), window, cx);
                                            }
                                        })),
                                )
                                .child(
                                    Button::new(("ws-edit", idx))
                                        .secondary()
                                        .xsmall()
                                        .label(l.t("Edit", "편집"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_input_modal(
                                                ModalKind::EditWorkspace { id: ws_id.clone() },
                                                &ws_name_edit,
                                                &ws_desc_edit,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new(("ws-del", idx))
                                        .danger()
                                        .xsmall()
                                        .label(l.t("Delete", "삭제"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.confirm_delete_workspace(idx, cx);
                                        })),
                                ),
                        ),
                )
                .children(ws.repo_paths.iter().cloned().map(|rp| {
                    let rp_open = rp.clone();
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_2()
                        .rounded_sm()
                        .bg(p.bg_surface)
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .child(rp),
                        )
                        .child(
                            div().flex_shrink_0().child(
                                Button::new(SharedString::from(format!("open-ws-repo-{idx}-{rp_open}")))
                                    .ghost()
                                    .xsmall()
                                    .label(l.t("Open", "열기"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_repo_path(PathBuf::from(&rp_open), window, cx);
                                    })),
                            ),
                        )
                }))
        })),
        )
}

/// GitHub Pull Requests & Issues View.
pub fn render_launchpad_view(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let filter = app.launchpad_filter;
    let items: Vec<_> = app
        .launchpad_items
        .iter()
        .filter(|it| filter.is_none_or(|f| it.provider == f))
        .cloned()
        .collect();
    let gh_connected = app.github_token.is_some();
    let backend_configured = app.backend_config.is_backend_configured();

    div()
        .id("launchpad-scroll")
        .size_full()
        .bg(p.bg_base)
        .overflow_y_scroll()
        .child(
            v_flex()
                .w_full()
                .p_6()
                .gap_4()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xl()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child(l.t("PR & Issues", "PR & 이슈")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(l.t(
                                    "Review GitHub Pull Requests, checkout PR branches, or create branches directly from Issues.",
                                    "GitHub Pull Request를 검토·체크아웃하거나 이슈에서 바로 브랜치를 생성하세요.",
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .when(!gh_connected && backend_configured, |el| {
                            el.child(
                                Button::new("lp-connect-gh")
                                    .primary()
                                    .small()
                                    .label(l.t("Sign in with GitHub", "GitHub 로그인"))
                                    .on_click(cx.listener(|this, _, _, cx| this.sign_in_with_github(cx))),
                            )
                        })
                        .when(gh_connected, |el| {
                            el.child(
                                Button::new("lp-refresh")
                                    .secondary()
                                    .small()
                                    .label(l.t("↻ Sync PRs & Issues", "↻ PR 및 이슈 동기화"))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_repo_github_prs(cx))),
                            )
                        }),
                ),
        )
        .when(items.is_empty(), |el| {
            el.child(
                v_flex()
                    .p_6()
                    .rounded_lg()
                    .bg(p.bg_panel)
                    .border_1()
                    .border_color(p.border)
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(l.t("No Pull Requests or Issues loaded", "불러온 PR이나 이슈가 없습니다")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(if backend_configured {
                                l.t(
                                    "Sign in with GitHub and open a GitHub repository (public or private) to populate PR & Issues.",
                                    "GitHub 계정으로 로그인한 뒤 공개/비공개 GitHub 저장소를 열면 자동으로 표시됩니다.",
                                )
                            } else {
                                l.t(
                                    "Running in local-only mode. Configure an optional self-hosted OAuth backend to sync GitHub PRs and Issues.",
                                    "로컬 전용 모드로 실행 중입니다. GitHub PR 및 이슈 동기화가 필요하면 선택적 자가 호스팅 OAuth 백엔드를 설정하세요.",
                                )
                            }),
                    ),
            )
        })
        .children(items.into_iter().enumerate().map(|(i, item)| {
            let web_url = item.web_url.clone();
            let head_br = item.head_branch.clone();
            let pr_number = item.number.clone();
            let suggested = item.suggested_branch_name();
            let repo_full_co = item.repo_full_name.clone();
            let repo_full_br = item.repo_full_name.clone();
            let is_pr = item.is_pr;

            h_flex()
                .id(("lp-item", i))
                .p_3()
                .rounded_md()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_sm()
                                        .bg(if is_pr { p.accent_green } else { p.accent_purple })
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .child(if is_pr { "PR" } else { "ISSUE" }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(p.accent_blue)
                                        .child(format!("{} {}", item.repo_full_name, item.number)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(item.title),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(format!(
                                    "{} · by @{} · {}",
                                    item.provider.label(),
                                    item.author,
                                    item.status
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1p5()
                        .when(is_pr && head_br.is_some(), |row| {
                            let br = head_br.clone().unwrap();
                            let pr_num = pr_number.clone();
                            row.child(
                                Button::new(("lp-co", i))
                                    .secondary()
                                    .xsmall()
                                    .label(l.t("Checkout PR", "PR 체크아웃"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.launchpad_checkout_pr_branch(
                                            &repo_full_co,
                                            &pr_num,
                                            &br,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .when(!is_pr, |row| {
                            row.child(
                                Button::new(("lp-new-br", i))
                                    .secondary()
                                    .xsmall()
                                    .label(l.t("Create Branch", "브랜치 생성"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.launchpad_create_issue_branch(
                                            &repo_full_br,
                                            &suggested,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(
                            Button::new(("lp-web", i))
                                .ghost()
                                .xsmall()
                                .label(l.t("Open Web ↗", "웹에서 열기 ↗"))
                                .on_click(move |_, _, _| {
                                    let _ = open::that(&web_url);
                                }),
                        ),
                )
        })),
        )
}

/// Patches for the current account or the separate offline store.
pub fn render_cloud_patches_view(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let session = app.auth_session.as_ref();
    let local = session.is_some_and(|s| s.is_offline_local);
    let patches: Vec<_> = app
        .cloud_patches
        .iter()
        .enumerate()
        .filter(|(_, patch)| session.is_some_and(|s| patch.author_id == s.user_id))
        .collect();
    let expanded_id = app.expanded_patch_id.clone();
    let mono_font = cx.global::<Theme>().mono_font_family.clone();

    div()
        .id("cloud-patches-scroll")
        .size_full()
        .bg(p.bg_base)
        .overflow_y_scroll()
        .child(
            v_flex()
                .w_full()
                .p_6()
                .gap_4()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xl()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.text_primary)
                                        .child(if local {
                                            l.t("Saved Patches (Local)", "저장된 패치 (로컬)")
                                        } else {
                                            l.t("Saved Patches (Synced)", "저장된 패치 (동기화됨)")
                                        }),
                                )
                                .child(div().text_xs().text_color(p.text_muted).child(if local {
                                    l.t(
                                        "Patches are saved on this device only.",
                                        "패치는 이 기기에만 저장됩니다.",
                                    )
                                } else {
                                    l.t(
                                        "Only you can access patches saved to your account.",
                                        "계정에 저장된 패치는 본인만 볼 수 있습니다.",
                                    )
                                })),
                        )
                        .child(
                            Button::new("cp-create")
                                .primary()
                                .small()
                                .label(l.t("+ Save Current Changes", "+ 현재 변경 사항 저장"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_input_modal(ModalKind::CreateCloudPatch, "", "", window, cx);
                                })),
                        ),
                )
                .when(patches.is_empty(), |el| {
                    el.child(
                        v_flex()
                            .p_6()
                            .rounded_lg()
                            .bg(p.bg_panel)
                            .border_1()
                            .border_color(p.border)
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child(l.t("No patches yet", "저장된 패치가 없습니다")),
                            )
                            .child(div().text_xs().text_color(p.text_muted).child(l.t(
                                "Save changes to tracked files as a patch without making a commit.",
                                "커밋하지 않고 추적 중인 파일의 변경 사항을 패치로 저장할 수 있습니다.",
                            ))),
                    )
                })
                .children(patches.into_iter().map(|(i, cp)| {
                    // Compute O(1) card metadata without decoding Base64 or downloading bodies eagerly.
                    let has_body = !cp.patch_content.is_empty();
                    let summary = if has_body {
                        Some(hedgehog_core::git_exec::summarize_cloud_patch(&cp.patch_content))
                    } else {
                        None
                    };
                    let meta_detail = match summary {
                        Some(s) => format!(" · {}", format_patch_byte_size(s.approx_bytes)),
                        None => String::new(),
                    };
                    let patch_id = cp.id.clone();
                    let patch_id_toggle = cp.id.clone();
                    let share_code = cp.share_code.clone();
                    let share_code_copy = cp.share_code.clone();
                    let is_expanded = expanded_id.as_deref() == Some(patch_id.as_str());
                    let active_preview = if is_expanded {
                        app.expanded_patch_preview
                            .as_ref()
                            .filter(|pv| pv.patch_id == patch_id)
                            .cloned()
                    } else {
                        None
                    };
                    let encoding_note = if summary.is_some_and(|s| s.was_raw_encoded) {
                        format!(" · {}", l.t("Lossless raw encoding", "원본 인코딩 무손실 보관"))
                    } else {
                        String::new()
                    };
                    let mono_font = mono_font.clone();

                    v_flex()
                        .id(("cp-card", i))
                        .p_4()
                        .rounded_lg()
                        .bg(p.bg_panel)
                        .border_1()
                        .border_color(p.border)
                        .gap_2()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px_2()
                                                .py(px(2.))
                                                .rounded_sm()
                                                .bg(p.accent_blue)
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(0xFFFFFF))
                                                .child(if local {
                                                    l.t("Local", "로컬")
                                                } else {
                                                    l.t("Private", "비공개")
                                                }),
                                        )
                                        .when(!share_code.is_empty(), |row| {
                                            row.child(
                                                div()
                                                    .id(("cp-code", i))
                                                    .flex_shrink_0()
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded_sm()
                                                    .bg(p.bg_surface)
                                                    .border_1()
                                                    .border_color(p.border)
                                                    .font_family(mono_font.clone())
                                                    .text_xs()
                                                    .text_color(p.text_secondary)
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                                            share_code_copy.clone(),
                                                        ));
                                                        this.notify_toast(
                                                            crate::state::ToastKind::Info,
                                                            this.language.t(
                                                                "Copied patch code",
                                                                "패치 코드를 복사했습니다",
                                                            ),
                                                            cx,
                                                        );
                                                    }))
                                                    .child(share_code),
                                            )
                                        })
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_sm()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.text_primary)
                                                .child(cp.title.clone()),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap_1p5()
                                        .child(
                                            Button::new(("cp-preview", i))
                                                .secondary()
                                                .xsmall()
                                                .label(if is_expanded {
                                                    l.t("Hide Diff", "Diff 닫기")
                                                } else {
                                                    l.t("Preview Diff", "Diff 미리보기")
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.toggle_cloud_patch_preview(
                                                        patch_id_toggle.clone(),
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new(("cp-apply", i))
                                                .primary()
                                                .xsmall()
                                                .label(l.t("Apply to Active Repo", "현재 저장소에 적용"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.apply_cloud_patch(i, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new(("cp-del", i))
                                                .danger()
                                                .xsmall()
                                                .label(l.t("Delete", "삭제"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.confirm_delete_cloud_patch(i, cx);
                                                })),
                                        ),
                                ),
                        )
                        .child(div().text_xs().text_color(p.text_muted).child(format!(
                            "{} ({}){meta_detail} · {}{encoding_note}",
                            cp.repo_name,
                            cp.base_branch,
                            format_relative_time_localized(cp.created_at, l)
                        )))
                        .when(is_expanded, |card| {
                            let preview_body: AnyElement = match active_preview {
                                Some(pv) if !pv.loading => {
                                    let lines = pv.lines;
                                    let truncated = pv.truncated;
                                    let remaining = pv.total_lines.saturating_sub(lines.len());
                                    v_flex()
                                        .gap_0p5()
                                        .children(lines.iter().cloned().map(|line| {
                                            let col = if line.starts_with('+') && !line.starts_with("+++") {
                                                p.accent_green
                                            } else if line.starts_with('-') && !line.starts_with("---") {
                                                p.accent_red
                                            } else if line.starts_with("@@") {
                                                p.accent_blue
                                            } else {
                                                p.text_secondary
                                            };
                                            div().whitespace_nowrap().text_color(col).child(line)
                                        }))
                                        .when(truncated, |col| {
                                            let note = if remaining > 0 {
                                                format!("… ({remaining} {})", l.t("more lines", "줄 더 있음"))
                                            } else {
                                                l.t(
                                                    "… (long line truncated for preview)",
                                                    "… (긴 행 일부를 생략해 표시함)",
                                                )
                                                .to_string()
                                            };
                                            col.child(div().pt_1().text_color(p.text_muted).child(note))
                                        })
                                        .into_any_element()
                                }
                                _ => div()
                                    .py_2()
                                    .text_color(p.text_muted)
                                    .child(l.t("Loading diff preview...", "Diff 미리보기 불러오는 중..."))
                                    .into_any_element(),
                            };
                            card.child(
                                div()
                                    .id(("cp-diff-box", i))
                                    .w_full()
                                    .max_h(px(260.))
                                    .p_2()
                                    .rounded_md()
                                    .bg(p.bg_base)
                                    .border_1()
                                    .border_color(p.border)
                                    .overflow_y_scroll()
                                    .overflow_x_scroll()
                                    .font_family(mono_font.clone())
                                    .text_xs()
                                    .child(preview_body),
                            )
                        })
                }))
                .when(app.cloud_patches_has_more, |el| {
                    el.child(
                        h_flex().w_full().justify_center().pt_2().child(
                            Button::new("cp-load-more")
                                .secondary()
                                .small()
                                .disabled(app.loading_more_patches)
                                .label(if app.loading_more_patches {
                                    l.t("Loading more patches...", "패치 더 불러오는 중...")
                                } else {
                                    l.t("Load More Patches", "패치 더 불러오기")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.load_more_cloud_patches(cx);
                                })),
                        ),
                    )
                }),
        )
}

/// Clean Settings View (ZERO credential/API-key text inputs).
pub fn render_settings_view(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let session = app.auth_session.clone();
    let is_github_signed_in = session.as_ref().is_some_and(|s| !s.is_offline_local);
    let gh_repo_count = app.github_repos.len();
    let gh_private_count = app.github_repos.iter().filter(|r| r.private).count();
    let repo_user = app
        .active_repo()
        .map(|r| {
            format!(
                "{} <{}> · {}: {} ({})",
                r.summary.user_name,
                r.summary.user_email,
                l.t("Commit Signing", "커밋 서명"),
                if r.summary.signing_enabled {
                    l.t("Enabled", "활성화")
                } else {
                    l.t("Disabled", "비활성화")
                },
                r.summary.signing_format
            )
        })
        .unwrap_or_else(|| {
            l.t(
                "Open a repository to view Git user & signing configuration.",
                "저장소를 열면 Git 사용자 정보 및 서명 설정을 확인할 수 있습니다.",
            )
            .into()
        });

    let is_en = l == crate::i18n::AppLanguage::En;
    let is_ko = l == crate::i18n::AppLanguage::Ko;

    div()
        .id("settings-scroll")
        .size_full()
        .bg(p.bg_base)
        .overflow_y_scroll()
        .child(
            v_flex()
                .w_full()
                .p_6()
                .gap_4()
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_primary)
                .child(l.t("Settings & Account", "설정 및 계정")),
        )
        // Card 1: Local-Only Mode or Optional Self-Hosted Sync Account
        .child(
            v_flex()
                .p_4()
                .rounded_lg()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .gap_2p5()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.text_primary)
                                        .child(if app.backend_config.is_backend_configured() {
                                            l.t("GitHub Account (Self-Hosted Sync)", "GitHub 계정 (자가 호스팅 동기화)")
                                        } else {
                                            l.t("Local-Only Mode (No Central Server)", "로컬 전용 모드 (중앙 서버 미사용)")
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(if app.backend_config.is_backend_configured() {
                                            l.t(
                                                "Single sign-in for Private Repositories, Pull Requests, Issues, Workspaces, and Saved Patches. Tokens are stored in your OS Keyring.",
                                                "한 번의 로그인으로 Private 레포지토리, PR/이슈, 워크스페이스, 저장된 패치를 모두 사용합니다. 토큰은 OS 키체인에 안전하게 보관됩니다.",
                                            )
                                        } else {
                                            l.t(
                                                "All repositories, workspaces, and saved patches remain strictly on this device. Private remotes authenticate via SSH keys or Git Credential Manager.",
                                                "모든 저장소, 워크스페이스, 저장된 패치는 이 기기에만 보관됩니다. 비공개 원격 저장소는 SSH 키 또는 Git 자격 증명 관리자로 인증합니다.",
                                            )
                                        }),
                                ),
                        )
                        .when(app.backend_config.is_backend_configured(), |row| {
                            row.child(
                                h_flex()
                                    .gap_2()
                                    .when(!is_github_signed_in, |inner| {
                                        inner.child(
                                            Button::new("set-gh-login")
                                                .primary()
                                                .xsmall()
                                                .label(l.t("Sign in with GitHub", "GitHub 로그인"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.sign_in_with_github(cx);
                                                })),
                                        )
                                    })
                                    .when(is_github_signed_in, |inner| {
                                        inner.child(
                                            Button::new("set-signout")
                                                .danger()
                                                .xsmall()
                                                .label(l.t("Sign Out", "로그아웃"))
                                                .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx))),
                                        )
                                    }),
                            )
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if is_github_signed_in { p.accent_green } else { p.text_secondary })
                        .child(match &session {
                            Some(s) if !s.is_offline_local => match l {
                                crate::i18n::AppLanguage::En => format!(
                                    "Signed in as @{} ({}) — {} repos ({} private) accessible",
                                    s.github_username, s.email, gh_repo_count, gh_private_count
                                ),
                                crate::i18n::AppLanguage::Ko => format!(
                                    "@{} ({}) 계정으로 로그인됨 — 저장소 {}개 (Private {}개) 접근 가능",
                                    s.github_username, s.email, gh_repo_count, gh_private_count
                                ),
                            },
                            Some(_) => l
                                .t(
                                    "Active Session: Local Offline Mode (zero telemetry, on-device storage)",
                                    "현재 세션: 로컬 오프라인 모드 (원격 전송 없음, 기기 내 저장)",
                                )
                                .into(),
                            None => l.t("Not signed in", "로그인되지 않음").into(),
                        }),
                ),
        )
        // Card 2: Language Switcher (English / 한국어)
        .child(
            v_flex()
                .p_4()
                .rounded_lg()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.text_primary)
                                        .child(l.t("Language", "언어 설정 (Language)")),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(l.t(
                                            "Switch display language immediately. Your preference is saved automatically.",
                                            "앱 표시 언어를 즉시 전환합니다. 선택한 언어는 자동으로 저장됩니다.",
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    div()
                                        .id("set-lang-en")
                                        .px_3()
                                        .py_1()
                                        .rounded_md()
                                        .cursor_pointer()
                                        .bg(if is_en { p.accent_blue } else { p.bg_surface })
                                        .border_1()
                                        .border_color(if is_en { p.accent_blue } else { p.border })
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_en {
                                            rgb(0xFFFFFF).into()
                                        } else {
                                            p.text_secondary
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_language(crate::i18n::AppLanguage::En, window, cx);
                                        }))
                                        .child(if is_en { "✓ English" } else { "English" }),
                                )
                                .child(
                                    div()
                                        .id("set-lang-ko")
                                        .px_3()
                                        .py_1()
                                        .rounded_md()
                                        .cursor_pointer()
                                        .bg(if is_ko { p.accent_blue } else { p.bg_surface })
                                        .border_1()
                                        .border_color(if is_ko { p.accent_blue } else { p.border })
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_ko {
                                            rgb(0xFFFFFF).into()
                                        } else {
                                            p.text_secondary
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_language(crate::i18n::AppLanguage::Ko, window, cx);
                                        }))
                                        .child(if is_ko { "✓ 한국어" } else { "한국어" }),
                                ),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(format!(
                            "{}: {}",
                            l.t("Current language", "현재 언어"),
                            l.display_name()
                        )),
                ),
        )
        // Card 3: Git Identity & Appearance
        .child(
            v_flex()
                .p_4()
                .rounded_lg()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .gap_2p5()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child(l.t("Appearance & Native Git Engine", "화면 테마 및 네이티브 Git 엔진")),
                        )
                        .child(
                            Button::new("set-toggle-theme")
                                .secondary()
                                .xsmall()
                                .icon(if p.is_dark {
                                    gpui_kit::component::IconName::Sun
                                } else {
                                    gpui_kit::component::IconName::Moon
                                })
                                .label(if p.is_dark {
                                    l.t("Switch to Crisp Light", "라이트 테마로 전환")
                                } else {
                                    l.t("Switch to Midnight Dark", "다크 테마로 전환")
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_theme(window, cx);
                                })),
                        ),
                )
                .child(div().text_xs().text_color(p.text_secondary).child(repo_user))
                .when_some(app.active_repo(), |el, repo| {
                    let root = repo.engine.repo_path.clone();
                    let root_sign = root.clone();
                    let name = repo.summary.user_name.clone();
                    let email = repo.summary.user_email.clone();
                    let sign_enabled = repo.summary.signing_enabled;
                    let sign_format = repo.summary.signing_format.clone();
                    el.child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("edit-identity")
                                    .secondary()
                                    .small()
                                    .label(l.t("Edit repository identity", "저장소 커밋 작성자 수정"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_input_modal(
                                            ModalKind::EditIdentity { root: root.clone() },
                                            &name,
                                            &email,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("edit-signing")
                                    .secondary()
                                    .small()
                                    .label(l.t("Configure Commit Signing...", "커밋 서명 설정..."))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_input_modal(
                                            ModalKind::ConfigureSigning {
                                                root: root_sign.clone(),
                                                enabled: sign_enabled,
                                                format: sign_format.clone(),
                                            },
                                            "",
                                            "",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(format!(
                            "Runtime: Pure Rust + GPUI 0.3 GPU Renderer ({} / {}) · Native Git Binary · OS Keyring",
                            std::env::consts::OS,
                            std::env::consts::ARCH
                        )),
                ),
        )
        // Card 4: App Version & About Information
        .child(
            v_flex()
                .p_4()
                .rounded_lg()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.text_primary)
                                                .child(l.t("About GitHedgehog", "앱 정보")),
                                        )
                                        .child(
                                            div()
                                                .px_2()
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(p.bg_elevated)
                                                .border_1()
                                                .border_color(p.border)
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.accent_blue)
                                                .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format!(
                                            "{}: v{} · {} ({}) · Apache-2.0",
                                            l.t("Version", "버전"),
                                            env!("CARGO_PKG_VERSION"),
                                            std::env::consts::OS,
                                            std::env::consts::ARCH
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    Button::new("set-copy-version")
                                        .secondary()
                                        .xsmall()
                                        .label(l.t("Copy Version", "버전 복사"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let info = format!(
                                                "GitHedgehog v{} ({}/{})",
                                                env!("CARGO_PKG_VERSION"),
                                                std::env::consts::OS,
                                                std::env::consts::ARCH
                                            );
                                            cx.write_to_clipboard(ClipboardItem::new_string(info));
                                            this.notify_toast(
                                                crate::state::ToastKind::Info,
                                                this.language.t(
                                                    "Copied version info to clipboard",
                                                    "버전 정보를 클립보드에 복사했습니다",
                                                ),
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("set-open-releases")
                                        .ghost()
                                        .xsmall()
                                        .label(l.t("Releases ↗", "릴리즈 페이지 ↗"))
                                        .on_click(|_, _, _| {
                                            let _ = open::that(
                                                "https://github.com/jsk41755/GitHedgehog/releases",
                                            );
                                        }),
                                ),
                        ),
                ),
        ),
        )
}

fn format_patch_byte_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
