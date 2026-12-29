use crate::assets::HEDGEHOG_LOGO_PNG;
use crate::state::{DestructiveAction, GitHedgehogApp, ModalKind};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::{DiffLineKind, RefKind};
use std::sync::Arc;

/// Renders modal overlays: Unified GitHub OAuth2 Login Gate, Clone Private Repo,
/// Merge Branch Picker, Create Branch/Tag/Stash/PR/Worktree/CloudPatch/Workspace, Drop Non-Git Folder, Command Palette.
pub fn render_modal_overlay(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> Option<AnyElement> {
    if app.modal == ModalKind::None {
        return None;
    }

    let body: AnyElement = match app.modal.clone() {
        ModalKind::None => return None,
        ModalKind::Push {
            root,
            branch,
            remote,
            track,
            force_with_lease,
            remote_oids,
        } => {
            let repo = app.active_repo().filter(|r| r.engine.repo_path == root)?;
            let l = app.language;
            let p = app.palette;
            let current_target = app.modal_primary_input.read(cx).value().trim().to_string();
            let pinned_remote_oid = remote
                .as_ref()
                .and_then(|rem| remote_oids.get(&(rem.clone(), current_target.clone())));
            v_flex()
                .w(px(470.))
                .p_5()
                .gap_3()
                .rounded_xl()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .child(format!("Push   {} / {branch}", repo.summary.name)),
                )
                .child(div().text_sm().child(l.t("Choose a remote", "원격 저장소 선택")))
                .child(
                    div()
                        .id("push-remote-list")
                        .max_h(px(170.))
                        .overflow_y_scroll()
                        .child(
                            v_flex()
                                .gap_1()
                                .children(repo.remotes.iter().enumerate().map(|(i, r)| {
                                    let name = r.name.clone();
                                    let btn = Button::new(("push-remote", i)).small().label(name.clone());
                                    let btn = if remote.as_ref() == Some(&name) {
                                        btn.primary()
                                    } else {
                                        btn.secondary()
                                    };
                                    btn.on_click(cx.listener(move |this, _, _, cx| {
                                        if let ModalKind::Push { remote, .. } = &mut this.modal {
                                            *remote = Some(name.clone());
                                        }
                                        cx.notify();
                                    }))
                                })),
                        ),
                )
                .child(div().text_sm().child(l.t("Destination branch", "대상 브랜치")))
                .child(Input::new(&app.modal_primary_input).small())
                .when(
                    repo.refs.iter().any(|r| r.is_current && r.upstream.is_none()),
                    |el| {
                        el.child(
                            Button::new("push-track")
                                .small()
                                .ghost()
                                .label(format!(
                                    "{} {}",
                                    if track { "☑" } else { "☐" },
                                    l.t("Set upstream on success", "성공 시 업스트림 설정")
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let ModalKind::Push { track, .. } = &mut this.modal {
                                        *track = !*track;
                                    }
                                    cx.notify();
                                })),
                        )
                    },
                )
                .child(
                    Button::new("push-force-lease")
                        .small()
                        .ghost()
                        .label(format!(
                            "{} {}",
                            if force_with_lease { "☑" } else { "☐" },
                            l.t(
                                "Force push safely (--force-with-lease)",
                                "안전 강제 푸시 (--force-with-lease)"
                            )
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let ModalKind::Push {
                                force_with_lease, ..
                            } = &mut this.modal
                            {
                                *force_with_lease = !*force_with_lease;
                            }
                            cx.notify();
                        })),
                )
                .when(force_with_lease, |el| {
                    let lease_summary = match pinned_remote_oid {
                        Some(oid) => {
                            let short = &oid[..oid.len().min(7)];
                            match l {
                                crate::i18n::AppLanguage::En => format!(
                                    "Pinned lease: refs/heads/{current_target} @ {short} — fails if remote moved."
                                ),
                                crate::i18n::AppLanguage::Ko => format!(
                                    "고정 리스: refs/heads/{current_target} @ {short} — 원격이 변경되면 실패합니다."
                                ),
                            }
                        }
                        None => match l {
                            crate::i18n::AppLanguage::En => format!(
                                "Pinned lease: refs/heads/{current_target} must not exist on remote yet."
                            ),
                            crate::i18n::AppLanguage::Ko => format!(
                                "고정 리스: 원격에 refs/heads/{current_target} 브랜치가 아직 없을 때만 성공합니다."
                            ),
                        },
                    };
                    el.child(div().text_xs().text_color(p.accent_amber).child(lease_summary))
                })
                .child(div().text_xs().text_color(p.text_muted).child(l.t(
                    "Tags are not pushed automatically (--no-follow-tags). Push tags separately from the Tags list.",
                    "태그는 자동으로 푸시되지 않습니다(--no-follow-tags). 태그 푸시는 사이드바의 태그 목록에서 별도로 실행하세요.",
                )))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-push")
                                .small()
                                .secondary()
                                .label(l.t("Cancel", "취소"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modal = ModalKind::None;
                                    cx.notify();
                                })),
                        )
                        .child({
                            let btn = Button::new("confirm-push")
                                .small()
                                .label(if force_with_lease {
                                    l.t("Force Push", "강제 푸시")
                                } else {
                                    "Push"
                                })
                                .disabled(remote.is_none());
                            let btn = if force_with_lease {
                                btn.warning()
                            } else {
                                btn.primary()
                            };
                            btn.on_click(cx.listener(|this, _, _, cx| this.push_current(cx)))
                        }),
                )
                .into_any_element()
        }
        ModalKind::PushTag {
            root,
            tag_name,
            tag_oid,
            tags,
            remote,
            ..
        } => {
            let repo = app.active_repo().filter(|r| r.engine.repo_path == root)?;
            let l = app.language;
            let p = app.palette;
            let selected_visible = app.is_selected_push_tag_visible();
            let filtered_indices = app.push_tag_filtered_indices.clone();
            let filtered_count = filtered_indices.as_ref().map_or(tags.len(), |v| v.len());
            let tag_scroll = app.push_tag_scroll_handle.clone();
            let view = cx.entity().clone();
            v_flex()
                .w(px(470.))
                .p_5()
                .gap_3()
                .rounded_xl()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .child(format!(
                            "{}   {}",
                            l.t("Push Tag", "태그 푸시"),
                            repo.summary.name
                        )),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(div().text_sm().child(l.t("Choose a tag", "태그 선택")))
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(format!("{filtered_count} / {}", tags.len())),
                        ),
                )
                .when(!tags.is_empty(), |col| {
                    col.child(Input::new(&app.modal_primary_input).small())
                })
                .child(if tags.is_empty() {
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(l.t(
                            "No local tags exist in this repository yet.",
                            "이 저장소에 로컬 태그가 아직 없습니다.",
                        ))
                        .into_any_element()
                } else if filtered_count == 0 {
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(l.t("No matching tags.", "일치하는 태그가 없습니다."))
                        .into_any_element()
                } else {
                    let list_h = (filtered_count.min(6) as f32 * 30.0).max(32.0);
                    div()
                        .w_full()
                        .h(px(list_h))
                        .rounded_md()
                        .border_1()
                        .border_color(p.border_subtle)
                        .bg(p.bg_base)
                        .p_1()
                        .child(
                            uniform_list("push-tag-list", filtered_count, move |range, _, cx| {
                                let app_ref = view.read(cx);
                                let ModalKind::PushTag {
                                    tags: ref modal_tags,
                                    selected_idx: cur_idx,
                                    tag_full_ref: ref cur_full,
                                    ..
                                } = app_ref.modal
                                else {
                                    return Vec::new();
                                };
                                let p = app_ref.palette;
                                range
                                    .filter_map(|row_i| {
                                        let orig_idx = match &filtered_indices {
                                            Some(indices) => *indices.get(row_i)?,
                                            None => row_i,
                                        };
                                        let entry = modal_tags.get(orig_idx)?;
                                        let full_c = entry.full_ref.clone();
                                        let name_c = entry.name.clone();
                                        let oid_c = entry.oid.clone();
                                        let is_selected = cur_idx == Some(orig_idx)
                                            && cur_full.as_deref() == Some(entry.full_ref.as_str());
                                        let v = view.clone();
                                        Some(
                                            h_flex()
                                                .id(("push-tag-item", orig_idx))
                                                .w_full()
                                                .h(px(28.))
                                                .px_2p5()
                                                .rounded_sm()
                                                .items_center()
                                                .justify_between()
                                                .cursor_pointer()
                                                .bg(if is_selected {
                                                    p.accent_blue
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .hover(|s| {
                                                    s.bg(if is_selected {
                                                        p.accent_blue
                                                    } else {
                                                        p.bg_hover
                                                    })
                                                })
                                                .on_click(move |_, _, cx| {
                                                    v.update(cx, |this, cx| {
                                                        if let ModalKind::PushTag {
                                                            selected_idx,
                                                            tag_full_ref,
                                                            tag_name,
                                                            tag_oid,
                                                            ..
                                                        } = &mut this.modal
                                                        {
                                                            *selected_idx = Some(orig_idx);
                                                            *tag_full_ref = Some(full_c.clone());
                                                            *tag_name = Some(name_c.clone());
                                                            *tag_oid = Some(oid_c.clone());
                                                        }
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_xs()
                                                        .font_weight(if is_selected {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::NORMAL
                                                        })
                                                        .text_color(if is_selected {
                                                            rgb(0xFFFFFF).into()
                                                        } else {
                                                            p.text_primary
                                                        })
                                                        .child(entry.name.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .pl_2()
                                                        .text_xs()
                                                        .text_color(if is_selected {
                                                            rgba(0xFFFFFFCC).into()
                                                        } else {
                                                            p.text_muted
                                                        })
                                                        .child(entry.short_oid.clone()),
                                                ),
                                        )
                                    })
                                    .collect()
                            })
                            .track_scroll(&tag_scroll)
                            .size_full(),
                        )
                        .into_any_element()
                })
                .when(!selected_visible && tag_name.is_some(), |col| {
                    col.child(div().text_xs().text_color(p.accent_amber).child(l.t(
                        "The previously selected tag is hidden by the search filter. Click a matching tag above to select it.",
                        "이전에 선택한 태그가 검색 필터에 의해 숨겨졌습니다. 위 목록에서 푸시할 태그를 선택하세요.",
                    )))
                })
                .child(div().text_sm().child(l.t("Choose a remote", "원격 저장소 선택")))
                .child(
                    div()
                        .id("push-tag-remote-list")
                        .max_h(px(130.))
                        .overflow_y_scroll()
                        .child(
                            v_flex()
                                .gap_1()
                                .children(repo.remotes.iter().enumerate().map(|(i, r)| {
                                    let name = r.name.clone();
                                    let btn = Button::new(("push-tag-remote", i))
                                        .small()
                                        .label(name.clone());
                                    let btn = if remote.as_ref() == Some(&name) {
                                        btn.primary()
                                    } else {
                                        btn.secondary()
                                    };
                                    btn.on_click(cx.listener(move |this, _, _, cx| {
                                        if let ModalKind::PushTag { remote, .. } = &mut this.modal {
                                            *remote = Some(name.clone());
                                        }
                                        cx.notify();
                                    }))
                                })),
                        ),
                )
                .child(div().text_xs().text_color(p.accent_amber).child(l.t(
                    "Only the selected tag at its pinned object OID will be pushed. Publishing release tags may trigger CI/release workflows.",
                    "선택한 태그가 고정된 대상 OID와 일치할 때만 푸시됩니다. 릴리즈 태그를 푸시하면 CI/배포 워크플로가 실행될 수 있습니다.",
                )))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-push-tag")
                                .small()
                                .secondary()
                                .label(l.t("Cancel", "취소"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modal = ModalKind::None;
                                    this.clear_push_tag_filter_cache();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("confirm-push-tag")
                                .primary()
                                .small()
                                .label(l.t("Push Tag", "태그 푸시"))
                                .disabled(!selected_visible || tag_oid.is_none() || remote.is_none())
                                .on_click(cx.listener(|this, _, _, cx| this.push_tag_confirm(cx))),
                        ),
                )
                .into_any_element()
        }
        ModalKind::Confirm { root, action } => {
            let p = app.palette;
            let l = app.language;
            let (title, target, warning) = match action {
                DestructiveAction::Discard {path, untracked: true} => (
                    l.t("Move file to recovery folder?", "파일을 복구 폴더로 이동할까요?"), path,
                    l.t("Use Undo to restore it. Files remain in the Git directory under hedgehog-trash until restored or removed.",
                        "실행 취소로 복원할 수 있습니다. 복원하거나 직접 삭제하기 전까지 Git 디렉터리의 hedgehog-trash에 보관됩니다.")),
                DestructiveAction::Discard {path, untracked: false} => (
                    l.t("Discard unstaged changes?", "스테이징하지 않은 변경을 버릴까요?"), path,
                    l.t("The file will be restored from the index. Some changes cannot be recovered.",
                        "파일이 인덱스 상태로 돌아갑니다. 일부 변경은 복구할 수 없습니다.")),
                DestructiveAction::Hunk {path, index, ..} => (
                    l.t("Discard this hunk?", "이 변경 구간을 버릴까요?"), format!("{path} #{}", index+1),
                    l.t("This will remove the selected changes from disk.", "선택한 변경 구간을 디스크에서 제거합니다.")),
                DestructiveAction::RemoveRemote(remote) => (
                    l.t("Remove this remote?", "이 원격 저장소 연결을 삭제할까요?"), remote.name,
                    l.t("This removes local remote-tracking refs and related configuration. The server repository stays intact.",
                        "로컬의 원격 추적 브랜치와 연결 설정이 삭제됩니다. 서버의 저장소는 유지됩니다.")),
                DestructiveAction::HardReset {oid, ..} => (
                    l.t("Hard reset to this commit?", "이 커밋으로 하드 리셋할까요?"), oid,
                    l.t("Staged and unstaged changes will be lost. This cannot be undone.",
                        "스테이징한 변경과 작업 중인 변경이 사라집니다. 실행 취소할 수 없습니다.")),
                DestructiveAction::MixedReset {oid, ..} => (
                    l.t("Mixed reset to this commit?", "이 커밋으로 Mixed 리셋할까요?"), oid,
                    l.t("All currently staged hunks will be unstaged. Working directory files remain untouched.",
                        "현재 스테이징된 모든 변경 구간이 언스테이징됩니다. 작업 디렉터리 파일 내용은 유지됩니다.")),
                DestructiveAction::DeleteBranch { name, force: true } => (
                    l.t("Force delete unmerged branch?", "병합되지 않은 브랜치를 강제 삭제할까요?"),
                    name,
                    l.t(
                        "WARNING: This branch has commits not fully merged into HEAD. Force deleting (-D) removes the branch ref (Undo can restore it during this session).",
                        "경고: 이 브랜치에는 아직 HEAD에 병합되지 않은 커밋이 있습니다. 강제 삭제(-D)를 진행해도 현재 세션 내에서는 실행 취소로 복원할 수 있습니다.",
                    ),
                ),
                DestructiveAction::DeleteBranch { name, force: false } => (
                    l.t("Delete this branch?", "이 브랜치를 삭제할까요?"),
                    name,
                    l.t(
                        "Deletes the local branch reference if it is fully merged.",
                        "병합이 완료된 로컬 브랜치 참조를 삭제합니다.",
                    ),
                ),
                DestructiveAction::DeleteTag {name} => (
                    l.t("Delete this tag?", "이 태그를 삭제할까요?"), name,
                    l.t("This permanently deletes the local tag (including tag annotations) and cannot be undone.",
                        "로컬 태그와 주석 메시지가 영구적으로 삭제되며 실행 취소할 수 없습니다.")),
                DestructiveAction::DropStash {index, message, ..} => (
                    l.t("Drop this stash?", "이 스태시를 삭제할까요?"),
                    format!("stash@{{{index}}}: {message}"),
                    l.t("Stashed changes will be permanently discarded and cannot be undone.",
                        "스태시에 보관된 변경 사항이 영구 삭제되며 실행 취소할 수 없습니다.")),
                DestructiveAction::RemoveWorktree {path, force: false} => (
                    l.t("Remove this worktree?", "이 작업 트리를 삭제할까요?"),
                    path.display().to_string(),
                    l.t("Safely removes the worktree only if it has no uncommitted, untracked, or ignored local files.",
                        "커밋되지 않은 변경 사항, 추적되지 않는 파일, 또는 무시된(.gitignore) 로컬 파일이 없을 때만 안전하게 삭제합니다.")),
                DestructiveAction::RemoveWorktree {path, force: true} => (
                    l.t("Force remove dirty worktree?", "로컬 파일이 있는 작업 트리를 강제 삭제할까요?"),
                    path.display().to_string(),
                    l.t("WARNING: This worktree contains uncommitted, untracked, or ignored local files. Force removing (--force) will permanently delete them and cannot be undone.",
                        "경고: 이 작업 트리에 커밋되지 않은 변경, 추적되지 않는 파일, 또는 무시된(.gitignore) 로컬 파일이 있습니다. 강제 삭제(--force) 시 모든 파일이 영구 삭제되며 복구할 수 없습니다.")),
                DestructiveAction::CloseTabWithUnsavedEdits { name, count } => (
                    l.t("Close tab with unsaved edits?", "저장되지 않은 편집 내용이 있는 탭을 닫을까요?"),
                    match l {
                        crate::i18n::AppLanguage::En => format!("{name} ({count} unsaved file(s))"),
                        crate::i18n::AppLanguage::Ko => {
                            format!("{name} (미저장 파일 {count}개)")
                        }
                    },
                    l.t(
                        "Unsaved editor changes in this tab will be discarded if you close it.",
                        "탭을 닫으면 이 저장소에서 저장하지 않은 편집 내용이 모두 사라집니다.",
                    ),
                ),
                DestructiveAction::InitGitFlow => (
                    l.t("Initialize Git Flow?", "Git Flow를 초기화할까요?"),
                    l.t("Creates 'develop' branch & sets gitflow.* config", "'develop' 브랜치를 생성하고 gitflow.* 설정을 기록합니다").into(),
                    l.t("This sets local gitflow branch prefixes and checks out the 'develop' branch if it does not exist yet.",
                        "로컬 저장소에 gitflow 브랜치 접두사를 설정하고 'develop' 브랜치가 없으면 생성 후 체크아웃합니다.")),
            };
            v_flex()
                .w(px(510.))
                .p_5()
                .gap_3()
                .rounded_xl()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(title),
                )
                .child(div().text_sm().child(root.display().to_string()))
                .child(div().text_sm().text_color(p.accent_red).child(target))
                .child(div().text_sm().child(warning))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-action")
                                .secondary()
                                .small()
                                .label(l.t("Cancel", "취소"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modal = ModalKind::None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("confirm-action")
                                .danger()
                                .small()
                                .label(l.t("Proceed", "진행"))
                                .on_click(cx.listener(|this, _, window, cx| this.confirm_action(window, cx))),
                        ),
                )
                .into_any_element()
        }
        ModalKind::ConfirmCloudDelete {
            is_workspace,
            id,
            title,
        } => {
            let p = app.palette;
            let l = app.language;
            let heading = if is_workspace {
                l.t("Delete this workspace?", "이 워크스페이스를 삭제할까요?")
            } else {
                l.t("Delete this patch?", "이 패치를 삭제할까요?")
            };
            let warn = if is_workspace {
                l.t(
                    "Removes this workspace group from your saved list. Your local Git repositories on disk are NOT affected.",
                    "저장된 목록에서 이 워크스페이스 그룹만 삭제됩니다. 디스크의 로컬 Git 저장소는 삭제되지 않습니다.",
                )
            } else {
                l.t(
                    "Permanently removes this saved patch. This cannot be undone.",
                    "저장된 패치를 영구적으로 삭제하며 되돌릴 수 없습니다.",
                )
            };
            v_flex()
                .w(px(460.))
                .p_5()
                .gap_3()
                .rounded_xl()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(heading),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.accent_red)
                        .child(title),
                )
                .child(div().text_xs().text_color(p.text_muted).child(warn))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-cloud-del")
                                .secondary()
                                .small()
                                .label(l.t("Cancel", "취소"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modal = ModalKind::None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("confirm-cloud-del")
                                .danger()
                                .small()
                                .label(l.t("Delete", "삭제"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.confirm_cloud_delete(is_workspace, id.clone(), cx);
                                })),
                        ),
                )
                .into_any_element()
        }
        ModalKind::Reword { index } => render_simple_input_modal(
            app.language.t("Edit Commit Subject", "커밋 제목 변경"),
            app.language.t(
                "New subject (existing body is kept)",
                "새 제목 (본문은 유지됩니다)",
            ),
            app.language.t("Apply", "적용"),
            app,
            cx,
            move |this, value, _, cx| {
                this.apply_reword(index, &value, cx);
            },
        )
        .into_any_element(),
        ModalKind::LoginGate => render_login_gate(app, cx).into_any_element(),
        ModalKind::CloneRepo => render_clone_modal(app, cx).into_any_element(),
        ModalKind::MergeBranchPicker => render_merge_picker_modal(app, cx).into_any_element(),
        ModalKind::CreateBranch { from_ref } => render_simple_input_modal(
            app.language
                .t("Create & Checkout Branch", "새 브랜치 생성 및 체크아웃"),
            app.language.t(
                "Branch name (e.g. feature/oauth-login)",
                "브랜치 이름 (예: feature/oauth-login)",
            ),
            app.language.t("Create Branch", "브랜치 생성"),
            app,
            cx,
            move |this, primary, _, cx| this.create_branch(&primary, from_ref.as_deref(), cx),
        )
        .into_any_element(),
        ModalKind::EditIdentity { root } => render_two_input_modal(
            app.language
                .t("Commit identity for this repository", "현재 저장소의 커밋 작성자"),
            app.language.t("Name", "이름"),
            app.language
                .t("Email recorded in new commits", "새 커밋에 기록할 이메일"),
            app.language.t("Save locally", "이 저장소에 저장"),
            app,
            cx,
            move |this, name, email, cx| {
                this.update_repo_config(
                    &root,
                    this.language
                        .t("Commit identity updated", "커밋 작성자를 변경했습니다"),
                    move |engine| engine.configure_identity(&name, &email),
                    cx,
                )
            },
        )
        .into_any_element(),
        ModalKind::AddRemote { root } => render_two_input_modal(
            app.language.t("Add Remote", "원격 저장소 추가"),
            app.language.t("Remote name", "원격 저장소 이름"),
            app.language.t(
                "URL or local path without credentials",
                "인증 정보가 없는 URL 또는 로컬 경로",
            ),
            app.language.t("Add", "추가"),
            app,
            cx,
            move |this, name, url, cx| {
                this.update_repo_config(
                    &root,
                    this.language.t("Remote added", "원격 저장소를 추가했습니다"),
                    move |engine| engine.add_remote(name.trim(), url.trim()),
                    cx,
                )
            },
        )
        .into_any_element(),
        ModalKind::EditRemoteUrl { root, name } => render_simple_input_modal(
            app.language.t("Edit Remote URL", "원격 저장소 URL 변경"),
            app.language.t(
                "New URL or local path without embedded credentials",
                "인증 정보가 포함되지 않은 새 원격 URL 또는 로컬 경로",
            ),
            app.language.t("Update URL", "URL 저장"),
            app,
            cx,
            move |this, url, _, cx| {
                let remote_name = name.clone();
                this.update_repo_config(
                    &root,
                    this.language
                        .t("Remote URL updated", "원격 저장소 URL을 변경했습니다"),
                    move |engine| engine.set_remote_url(&remote_name, url.trim()),
                    cx,
                );
            },
        )
        .into_any_element(),
        ModalKind::RenameBranch { root, old_name } => render_simple_input_modal(
            app.language.t("Rename Branch", "브랜치 이름 변경"),
            app.language
                .t("Enter the new branch name", "새 브랜치 이름을 입력하세요"),
            app.language.t("Rename", "이름 변경"),
            app,
            cx,
            move |this, new_name, _, cx| {
                this.rename_branch(&root, &old_name, &new_name, cx);
            },
        )
        .into_any_element(),
        ModalKind::LfsTrack { root } => render_simple_input_modal(
            app.language
                .t("Track Pattern with Git LFS", "Git LFS 파일 패턴 추적"),
            app.language.t(
                "File glob pattern to track in .gitattributes (e.g. *.psd, assets/**/*.png)",
                ".gitattributes에 추가할 파일 패턴 (예: *.psd, assets/**/*.png)",
            ),
            app.language.t("Track Pattern", "패턴 추적 추가"),
            app,
            cx,
            move |this, pat, _, cx| {
                this.lfs_track(&root, &pat, cx);
            },
        )
        .into_any_element(),
        ModalKind::ConfigureSigning { enabled, format, .. } => {
            render_signing_modal(enabled, format, app, cx).into_any_element()
        }
        ModalKind::EditConflictHunk { hunk_id } => {
            render_custom_conflict_modal(hunk_id, app, cx).into_any_element()
        }
        ModalKind::StashPreview => render_stash_preview_modal(app, cx).into_any_element(),
        ModalKind::EditWorkspace { id } => render_edit_workspace_modal(id, app, cx).into_any_element(),
        ModalKind::CreateTag { target_oid } => render_two_input_modal(
            app.language.t("Create Git Tag", "Git 태그 생성"),
            app.language.t("Tag name (e.g. v1.0.0)", "태그 이름 (예: v1.0.0)"),
            app.language
                .t("Annotation message (optional)", "주석 메시지 (선택 사항)"),
            app.language.t("Create Tag", "태그 생성"),
            app,
            cx,
            move |this, name, msg, cx| {
                let m = if msg.trim().is_empty() { None } else { Some(msg) };
                this.create_tag(&name, &target_oid, m.as_deref(), cx);
            },
        )
        .into_any_element(),
        ModalKind::CreateStash => render_simple_input_modal(
            app.language
                .t("Stash Working Changes", "작업 중인 변경 사항 스태시"),
            app.language
                .t("Stash message (optional)", "스태시 메시지 (선택 사항)"),
            app.language
                .t("Stash All (+ Untracked)", "전체 스태시 (추적 안 된 파일 포함)"),
            app,
            cx,
            |this, msg, _, cx| {
                let m = if msg.trim().is_empty() { None } else { Some(msg) };
                this.stash_push(m.as_deref(), cx);
            },
        )
        .into_any_element(),
        ModalKind::CreatePullRequest => render_two_input_modal(
            app.language
                .t("Create GitHub Pull Request", "GitHub Pull Request 생성"),
            app.language.t("Pull Request Title", "Pull Request 제목"),
            app.language
                .t("Base branch (default: main)", "대상 브랜치 (기본값: main)"),
            app.language.t("Create Pull Request", "Pull Request 생성"),
            app,
            cx,
            |this, title, base, cx| this.create_github_pr(title, base, cx),
        )
        .into_any_element(),
        ModalKind::GitFlowMenu => render_gitflow_modal(app, cx).into_any_element(),
        ModalKind::AddWorktree => render_simple_input_modal(
            app.language.t("Add New Git Worktree", "새 Git 작업 트리 추가"),
            app.language
                .t("New branch name for worktree", "작업 트리용 새 브랜치 이름"),
            app.language.t("Pick Folder & Create", "폴더 선택 후 생성"),
            app,
            cx,
            |this, branch, window, cx| this.add_worktree(&branch, window, cx),
        )
        .into_any_element(),
        ModalKind::AddWorktreePath { origin_root, branch } => render_simple_input_modal(
            app.language
                .t("Enter Worktree Parent Folder", "작업 트리 상위 폴더 경로 입력"),
            app.language.t(
                "Destination parent directory path",
                "작업 트리를 만들 상위 폴더 경로",
            ),
            app.language.t("Create Worktree", "작업 트리 생성"),
            app,
            cx,
            move |this, folder, _, cx| {
                this.create_worktree_from_input(origin_root.clone(), branch.clone(), &folder, cx)
            },
        )
        .into_any_element(),
        ModalKind::OpenRepoPath => render_simple_input_modal(
            app.language.t("Open Repository by Path", "경로로 저장소 열기"),
            app.language.t("Repository folder path", "저장소 폴더 경로"),
            app.language.t("Open Repository", "저장소 열기"),
            app,
            cx,
            |this, path, window, cx| this.open_repo_from_input(&path, window, cx),
        )
        .into_any_element(),
        ModalKind::InitRepoPath => render_simple_input_modal(
            app.language
                .t("Initialize Repository by Path", "경로로 새 저장소 초기화"),
            app.language
                .t("Folder path to initialize", "Git 저장소로 초기화할 폴더 경로"),
            app.language.t("Initialize", "초기화"),
            app,
            cx,
            |this, path, window, cx| this.init_repo_from_input(&path, window, cx),
        )
        .into_any_element(),
        ModalKind::CloneDestinationPath { url } => render_simple_input_modal(
            app.language
                .t("Choose Clone Parent Folder", "클론할 상위 폴더 경로 입력"),
            app.language.t(
                "Parent folder where the repository will be cloned",
                "저장소를 클론할 상위 폴더 경로",
            ),
            app.language.t("Clone Here", "여기에 클론"),
            app,
            cx,
            move |this, folder, window, cx| {
                this.clone_repository_from_input(url.clone(), &folder, window, cx)
            },
        )
        .into_any_element(),
        ModalKind::CreateCloudPatch => render_two_input_modal(
            if app.auth_session.as_ref().is_some_and(|s| s.is_offline_local) {
                app.language.t("Save Patch on This Device", "이 기기에 패치 저장")
            } else {
                app.language
                    .t("Save Private Patch to Account", "계정에 비공개 패치 저장")
            },
            app.language.t(
                "Title for all tracked changes",
                "추적 중인 파일의 전체 변경 사항 제목",
            ),
            app.language.t("Description", "설명"),
            app.language.t("Save Patch", "패치 저장"),
            app,
            cx,
            |this, title, desc, cx| this.publish_cloud_patch(title, desc, cx),
        )
        .into_any_element(),
        ModalKind::CreateWorkspace => render_two_input_modal(
            app.language
                .t("Create Multi-Repo Workspace", "멀티 저장소 워크스페이스 생성"),
            app.language.t(
                "Workspace name (e.g. Core Services)",
                "워크스페이스 이름 (예: Core Services)",
            ),
            app.language.t("Description", "설명"),
            app.language.t("Create Workspace", "워크스페이스 생성"),
            app,
            cx,
            |this, name, desc, cx| this.create_workspace(name, desc, cx),
        )
        .into_any_element(),
        ModalKind::CommandPalette => render_command_palette(app, cx).into_any_element(),
        ModalKind::DropNonGitFolder(folder) => {
            let p = app.palette;
            let l = app.language;
            let folder_display = folder.display().to_string();
            let folder_name = folder
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| folder_display.clone());
            let folder_init = folder.clone();
            v_flex()
                .w(px(500.))
                .p_5()
                .gap_3()
                .rounded_xl()
                .bg(p.bg_panel)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(match l {
                            crate::i18n::AppLanguage::En => {
                                format!("'{folder_name}' is not a Git repository yet")
                            }
                            crate::i18n::AppLanguage::Ko => {
                                format!("'{folder_name}' 폴더는 아직 Git 저장소가 아닙니다")
                            }
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(match l {
                            crate::i18n::AppLanguage::En => format!(
                                "Path: {folder_display}\n\nFolders extracted from a GitHub ZIP download do not include a .git history directory.\n• Initialize this folder as a new Git repository (git init -b main) to open it immediately, or\n• Use Clone Repository if you need the full Git commit history and remote tracking."
                            ),
                            crate::i18n::AppLanguage::Ko => format!(
                                "폴더 경로: {folder_display}\n\nGitHub에서 ZIP으로 다운로드해 압축을 푼 폴더에는 .git 기록 폴더가 포함되어 있지 않습니다.\n• 이 폴더를 새 Git 저장소(git init -b main)로 초기화하여 바로 열거나,\n• 기존 커밋 히스토리와 원격 저장소 연결이 필요하면 '저장소 클론'을 사용해 보세요."
                            ),
                        }),
                )
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("drop-init-cancel")
                                .ghost()
                                .small()
                                .label(l.t("Cancel", "취소"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modal = ModalKind::None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("drop-open-clone")
                                .secondary()
                                .small()
                                .label(l.t("Clone Instead...", "저장소 클론..."))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_clone_modal(window, cx);
                                })),
                        )
                        .child(
                            Button::new("drop-init-ok")
                                .primary()
                                .small()
                                .label(l.t("Initialize Git Repo & Open", "Git 저장소 초기화 후 열기"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.init_and_open_path(folder_init.clone(), window, cx);
                                })),
                        ),
                )
                .into_any_element()
        }
    };

    Some(
        div()
            .id("modal-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x0A122299))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                if this.modal != ModalKind::LoginGate && !this.is_signing_in {
                    this.modal = ModalKind::None;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("modal-card-wrapper")
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(body),
            )
            .into_any_element(),
    )
}

fn render_login_gate(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let is_signing_in = app.is_signing_in;
    let error_msg = app.toast.as_ref().and_then(|t| {
        if t.kind == crate::state::ToastKind::Error {
            Some(t.text.clone())
        } else {
            None
        }
    });

    v_flex()
        .w(px(440.))
        .p_6()
        .gap_4()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .items_center()
        .child(
            h_flex()
                .w_full()
                .justify_end()
                .gap_1()
                .child(
                    div()
                        .id("login-lang-en")
                        .px_2()
                        .py(px(3.))
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if l == crate::i18n::AppLanguage::En {
                            p.accent_blue
                        } else {
                            p.bg_surface
                        })
                        .border_1()
                        .border_color(if l == crate::i18n::AppLanguage::En {
                            p.accent_blue
                        } else {
                            p.border
                        })
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if l == crate::i18n::AppLanguage::En {
                            rgb(0xFFFFFF).into()
                        } else {
                            p.text_secondary
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.set_language(crate::i18n::AppLanguage::En, window, cx);
                        }))
                        .child("English"),
                )
                .child(
                    div()
                        .id("login-lang-ko")
                        .px_2()
                        .py(px(3.))
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if l == crate::i18n::AppLanguage::Ko {
                            p.accent_blue
                        } else {
                            p.bg_surface
                        })
                        .border_1()
                        .border_color(if l == crate::i18n::AppLanguage::Ko {
                            p.accent_blue
                        } else {
                            p.border
                        })
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if l == crate::i18n::AppLanguage::Ko {
                            rgb(0xFFFFFF).into()
                        } else {
                            p.text_secondary
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.set_language(crate::i18n::AppLanguage::Ko, window, cx);
                        }))
                        .child("한국어"),
                ),
        )
        .child(img(HEDGEHOG_LOGO_PNG).size(px(76.)).rounded(px(16.)))
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_primary)
                .child(l.t("Sign in to GitHedgehog", "GitHedgehog 로그인")),
        )
        .child(
            div()
                .text_xs()
                .text_center()
                .text_color(p.text_muted)
                .child(l.t(
                    "Sign in once with GitHub to unlock Private Repositories, PRs & Issues,\nMulti-Repo Workspaces, and Saved Patches.",
                    "GitHub 계정으로 로그인하면 Private 레포지토리 접근, PR/이슈 관리,\n워크스페이스 및 저장된 패치 동기화가 한 번에 활성화됩니다.",
                )),
        )
        .when(is_signing_in, |col| {
            col.child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(p.bg_selected)
                    .text_xs()
                    .text_center()
                    .text_color(p.accent_blue)
                    .child(l.t(
                        "Waiting for GitHub sign-in in your browser...",
                        "브라우저에서 GitHub 로그인 완료를 기다리는 중입니다...",
                    )),
            )
        })
        .when_some(error_msg, |col, err| {
            col.child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(p.diff_del_bg)
                    .border_1()
                    .border_color(p.accent_red)
                    .text_xs()
                    .text_color(p.accent_red)
                    .child(err),
            )
        })
        .child(
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    Button::new("login-github-only")
                        .primary()
                        .label(if is_signing_in {
                            l.t("Waiting for Browser...", "브라우저 로그인 대기 중...")
                        } else {
                            l.t("Continue with GitHub", "GitHub로 계속하기")
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            if !this.is_signing_in {
                                this.sign_in_with_github(cx);
                            }
                        })),
                )
                .when(app.backend_config.allow_offline_local, |col| {
                    col.child(
                        Button::new("login-offline")
                            .secondary()
                            .label(l.t("Continue in Local / Offline Mode", "로컬 / 오프라인 모드로 시작"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.enter_offline_local_mode(cx);
                            })),
                    )
                }),
        )
}

fn render_merge_picker_modal(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let branches: Vec<(String, String)> = app
        .active_repo()
        .map(|r| {
            r.refs
                .iter()
                .filter(|rf| {
                    matches!(rf.kind, RefKind::LocalBranch | RefKind::RemoteBranch) && !rf.is_current
                })
                .map(|rf| (rf.canonical_name().to_string(), rf.full_name.clone()))
                .collect()
        })
        .unwrap_or_default();

    v_flex()
        .w(px(440.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(l.t("Merge Branch into Current HEAD", "현재 HEAD로 브랜치 병합")),
                )
                .child(
                    Button::new("mp-close")
                        .ghost()
                        .xsmall()
                        .label("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                ),
        )
        .when(branches.is_empty(), |el| {
            el.child(div().text_xs().text_color(p.text_muted).child(l.t(
                "No other branches available to merge.",
                "병합할 수 있는 다른 브랜치가 없습니다.",
            )))
        })
        .child(
            div()
                .id("merge-picker-scroll")
                .w_full()
                .max_h(px(260.))
                .overflow_y_scroll()
                .child({
                    let total_branches = branches.len();
                    v_flex()
                        .w_full()
                        .gap_1()
                        .children(branches.into_iter().take(150).enumerate().map(
                            |(i, (display, full_ref))| {
                                let ref_click = full_ref;
                                h_flex()
                                    .id(("mp-br", i))
                                    .w_full()
                                    .flex_shrink_0()
                                    .h(px(30.))
                                    .px_3()
                                    .rounded_md()
                                    .bg(p.bg_surface)
                                    .hover(|s| s.bg(p.bg_selected))
                                    .items_center()
                                    .justify_between()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.merge_branch(&ref_click, cx);
                                    }))
                                    .child(div().text_xs().text_color(p.text_primary).child(display))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.accent_blue)
                                            .child(l.t("Merge →", "병합 →")),
                                    )
                            },
                        ))
                        .when(total_branches > 150, |col| {
                            col.child(
                                div()
                                    .py_1()
                                    .text_center()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(match l {
                                        crate::i18n::AppLanguage::En => {
                                            format!("Showing first 150 of {total_branches} branches")
                                        }
                                        crate::i18n::AppLanguage::Ko => {
                                            format!("전체 {total_branches}개 중 상위 150개 브랜치 표시")
                                        }
                                    }),
                            )
                        })
                }),
        )
}

fn render_clone_modal(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let total_repos = app.github_repos.len();
    let gh_connected = app.github_token.is_some();

    let primary_val = app.modal_primary_input.read(cx).value().trim().to_string();
    let search_val = app.clone_search_input.read(cx).value().trim().to_string();
    // Filter using the dedicated repository search box, or fall back to the URL field if the user
    // typed a plain search keyword (not a full URL) there.
    let active_filter = if !search_val.is_empty() {
        search_val.to_lowercase()
    } else if !primary_val.is_empty() && !primary_val.contains("://") && !primary_val.starts_with("git@") {
        primary_val.to_lowercase()
    } else {
        String::new()
    };

    let filtered_repos: Vec<_> = app
        .github_repos
        .iter()
        .filter(|repo| {
            if active_filter.is_empty() {
                return true;
            }
            let visibility = if repo.private { "private" } else { "public" };
            repo.full_name.to_lowercase().contains(&active_filter)
                || repo.name.to_lowercase().contains(&active_filter)
                || repo.clone_url.to_lowercase().contains(&active_filter)
                || repo
                    .description
                    .as_deref()
                    .is_some_and(|d| d.to_lowercase().contains(&active_filter))
                || visibility.contains(&active_filter)
        })
        .cloned()
        .collect();

    let repo_header_label = if active_filter.is_empty() {
        match l {
            crate::i18n::AppLanguage::En => format!("YOUR GITHUB REPOSITORIES ({total_repos})"),
            crate::i18n::AppLanguage::Ko => format!("내 GitHub 저장소 ({total_repos})"),
        }
    } else {
        match l {
            crate::i18n::AppLanguage::En => {
                format!(
                    "YOUR GITHUB REPOSITORIES ({} / {total_repos})",
                    filtered_repos.len()
                )
            }
            crate::i18n::AppLanguage::Ko => {
                format!("내 GitHub 저장소 ({} / {total_repos})", filtered_repos.len())
            }
        }
    };

    v_flex()
        .w(px(560.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(l.t(
                            "Clone Repository (Public & GitHub Private)",
                            "저장소 클론 (공개 및 GitHub 비공개)",
                        )),
                )
                .child(
                    Button::new("clone-close")
                        .ghost()
                        .xsmall()
                        .label("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child(l.t("Repository URL (HTTPS or SSH)", "저장소 URL (HTTPS 또는 SSH)")),
                )
                .child(Input::new(&app.modal_primary_input).small()),
        )
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(if gh_connected {
                    Button::new("clone-gh-auth")
                        .secondary()
                        .xsmall()
                        .disabled(true)
                        .label(l.t(
                            "GitHub Connected ✓ (Private Repos Ready)",
                            "GitHub 연결됨 ✓ (Private 저장소 사용 가능)",
                        ))
                        .into_any_element()
                } else if app.backend_config.is_backend_configured() {
                    Button::new("clone-gh-auth")
                        .secondary()
                        .xsmall()
                        .label(l.t(
                            "Sign in with GitHub for Private Repos",
                            "Private 저장소 접근을 위해 GitHub 로그인",
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sign_in_with_github(cx);
                        }))
                        .into_any_element()
                } else {
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(l.t(
                            "Private repos use SSH keys or Git Credential Manager",
                            "비공개 저장소는 SSH 키 또는 Git 자격 증명 관리자를 사용합니다",
                        ))
                        .into_any_element()
                })
                .child(
                    Button::new("clone-submit")
                        .primary()
                        .small()
                        .label(l.t("Choose Folder & Clone", "폴더 선택 후 클론"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let url = this.modal_primary_input.read(cx).value().to_string();
                            this.clone_repository(url, window, cx);
                        })),
                ),
        )
        .when(gh_connected || total_repos > 0, |el| {
            let empty_msg = if total_repos == 0 {
                l.t(
                    "Loading GitHub repositories...",
                    "GitHub 저장소 목록을 불러오는 중입니다...",
                )
                .to_string()
            } else {
                match l {
                    crate::i18n::AppLanguage::En => {
                        format!("No repositories match '{active_filter}'.")
                    }
                    crate::i18n::AppLanguage::Ko => {
                        format!("'{active_filter}'와 일치하는 저장소가 없습니다.")
                    }
                }
            };
            let selected_url = primary_val.clone();

            el.child(
                v_flex()
                    .mt_1()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(p.text_muted)
                                    .child(repo_header_label),
                            )
                            .child(
                                Button::new("clone-gh-refresh")
                                    .ghost()
                                    .xsmall()
                                    .label("↻")
                                    .tooltip(l.t("Refresh GitHub repositories", "GitHub 저장소 새로고침"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_github_repos(cx);
                                    })),
                            ),
                    )
                    .child(Input::new(&app.clone_search_input).xsmall().cleanable(true))
                    .child(
                        div()
                            .id("clone-gh-repos-scroll")
                            .w_full()
                            .h(px(210.))
                            .overflow_y_scroll()
                            .child({
                                let filtered_total = filtered_repos.len();
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .when(filtered_repos.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .w_full()
                                                .py_6()
                                                .text_center()
                                                .text_xs()
                                                .text_color(p.text_muted)
                                                .child(empty_msg),
                                        )
                                    })
                                    .children(filtered_repos.into_iter().take(150).enumerate().map(
                                        |(i, repo)| {
                                            let clone_url = repo.clone_url.clone();
                                            let is_selected = selected_url == clone_url;
                                            h_flex()
                                                .id(("gh-repo-pick", i))
                                                .w_full()
                                                .flex_shrink_0()
                                                .h(px(30.))
                                                .px_2()
                                                .rounded_md()
                                                .bg(if is_selected { p.bg_selected } else { p.bg_surface })
                                                .border_1()
                                                .border_color(if is_selected {
                                                    p.accent_blue
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .hover(|s| s.bg(p.bg_hover))
                                                .items_center()
                                                .justify_between()
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.modal_primary_input.update(cx, |s, cx| {
                                                        s.set_value(clone_url.clone(), window, cx)
                                                    });
                                                    cx.notify();
                                                }))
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
                                                                .text_xs()
                                                                .text_color(if repo.private {
                                                                    p.accent_coral
                                                                } else {
                                                                    p.accent_blue
                                                                })
                                                                .child(if repo.private {
                                                                    "🔒 PRIVATE"
                                                                } else {
                                                                    "PUBLIC"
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
                                                                .text_color(p.text_primary)
                                                                .child(repo.full_name),
                                                        ),
                                                )
                                        },
                                    ))
                                    .when(filtered_total > 150, |col| {
                                        col.child(
                                            div()
                                                .py_1()
                                                .text_center()
                                                .text_xs()
                                                .text_color(p.text_muted)
                                                .child(match l {
                                                    crate::i18n::AppLanguage::En => format!(
                                                        "Showing first 150 of {filtered_total} — type to filter"
                                                    ),
                                                    crate::i18n::AppLanguage::Ko => format!(
                                                        "전체 {filtered_total}개 중 상위 150개 표시 — 검색어로 좁혀 보세요"
                                                    ),
                                                }),
                                        )
                                    })
                            }),
                    ),
            )
        })
}

fn render_gitflow_modal(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let gf = app
        .active_repo()
        .map(|r| r.summary.gitflow_config.clone())
        .unwrap_or_default();
    let current_branch = app
        .active_repo()
        .and_then(|r| r.summary.head_branch.clone())
        .unwrap_or_default();
    let active_flow_hint = if !gf.feature_prefix.is_empty()
        && let Some(rest) = current_branch.strip_prefix(&gf.feature_prefix)
    {
        Some(("feature", gf.feature_prefix.clone(), rest.to_string()))
    } else if !gf.release_prefix.is_empty()
        && let Some(rest) = current_branch.strip_prefix(&gf.release_prefix)
    {
        Some(("release", gf.release_prefix.clone(), rest.to_string()))
    } else if !gf.hotfix_prefix.is_empty()
        && let Some(rest) = current_branch.strip_prefix(&gf.hotfix_prefix)
    {
        Some(("hotfix", gf.hotfix_prefix.clone(), rest.to_string()))
    } else {
        None
    };

    v_flex()
        .w(px(500.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(l.t(
                            "Git Flow — Start & Finish Branch",
                            "Git Flow — 브랜치 시작 및 완료",
                        )),
                )
                .child(
                    Button::new("gf-close")
                        .ghost()
                        .xsmall()
                        .label("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                ),
        )
        .when_some(active_flow_hint, |col, (kind, prefix, name)| {
            let name_finish = name.clone();
            col.child(
                h_flex()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(p.bg_selected)
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(p.text_primary)
                            .child(format!(
                                "{}: {prefix}{name}",
                                l.t("Active Git Flow branch", "현재 Git Flow 브랜치")
                            )),
                    )
                    .child(
                        Button::new("gf-finish-current")
                            .primary()
                            .xsmall()
                            .label(l.t("Finish Active Branch", "현재 브랜치 완료"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.gitflow_finish(kind, &name_finish, cx);
                            })),
                    ),
            )
        })
        .child(div().text_xs().text_color(p.text_muted).child(l.t(
            "Enter feature name or release/hotfix version (e.g. login-ui or 1.2.0):",
            "feature 이름 또는 release/hotfix 버전을 입력하세요 (예: login-ui 또는 1.2.0):",
        )))
        .child(Input::new(&app.modal_primary_input).small())
        .child(
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_muted)
                                .child(l.t("Start", "시작")),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    Button::new("gf-feat")
                                        .primary()
                                        .xsmall()
                                        .label(l.t("Start Feature", "Feature 시작"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let v = this.modal_primary_input.read(cx).value().to_string();
                                            this.gitflow_start("feature", &v, cx);
                                        })),
                                )
                                .child(
                                    Button::new("gf-rel")
                                        .secondary()
                                        .xsmall()
                                        .label(l.t("Start Release", "Release 시작"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let v = this.modal_primary_input.read(cx).value().to_string();
                                            this.gitflow_start("release", &v, cx);
                                        })),
                                )
                                .child(
                                    Button::new("gf-hot")
                                        .warning()
                                        .xsmall()
                                        .label(l.t("Start Hotfix", "Hotfix 시작"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let v = this.modal_primary_input.read(cx).value().to_string();
                                            this.gitflow_start("hotfix", &v, cx);
                                        })),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_muted)
                                .child(l.t("Finish", "완료")),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    Button::new("gf-fin-feat")
                                        .secondary()
                                        .xsmall()
                                        .label(l.t("Finish Feature", "Feature 완료"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let v = this.modal_primary_input.read(cx).value().to_string();
                                            this.gitflow_finish("feature", &v, cx);
                                        })),
                                )
                                .child(
                                    Button::new("gf-fin-rel")
                                        .secondary()
                                        .xsmall()
                                        .label(l.t("Finish Release", "Release 완료"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let v = this.modal_primary_input.read(cx).value().to_string();
                                            this.gitflow_finish("release", &v, cx);
                                        })),
                                )
                                .child(
                                    Button::new("gf-fin-hot")
                                        .danger()
                                        .xsmall()
                                        .label(l.t("Finish Hotfix", "Hotfix 완료"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let v = this.modal_primary_input.read(cx).value().to_string();
                                            this.gitflow_finish("hotfix", &v, cx);
                                        })),
                                ),
                        ),
                ),
        )
        .child(
            h_flex().justify_end().child(
                Button::new("gf-cancel")
                    .ghost()
                    .xsmall()
                    .label(l.t("Cancel", "취소"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.modal = ModalKind::None;
                        cx.notify();
                    })),
            ),
        )
}

fn render_command_palette(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let has_repo = app.active_repo().is_some();
    let filtered = app.filtered_command_palette_entries(cx);
    let enabled_keys: Vec<&'static str> = filtered
        .iter()
        .filter(|(_, _, req)| !req || has_repo)
        .map(|(k, _, _)| *k)
        .collect();
    let selected_key = if enabled_keys.is_empty() {
        None
    } else {
        Some(enabled_keys[app.command_palette_selected_idx.min(enabled_keys.len() - 1)])
    };

    v_flex()
        .w(px(520.))
        .p_4()
        .gap_2()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.accent_blue)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.accent_blue)
                        .child(l.t("COMMAND PALETTE", "명령 팔레트")),
                )
                .child(
                    Button::new("cp-close")
                        .ghost()
                        .xsmall()
                        .label("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                ),
        )
        .child(Input::new(&app.command_palette_input).small().cleanable(true))
        .child(
            div()
                .id("cmd-palette-scroll")
                .w_full()
                .h(px(280.))
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .when(filtered.is_empty(), |col| {
                            col.child(
                                div()
                                    .py_6()
                                    .text_center()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(l.t("No matching commands.", "일치하는 명령이 없습니다.")),
                            )
                        })
                        .children(
                            filtered
                                .into_iter()
                                .enumerate()
                                .map(|(i, (cmd_key, label, req_repo))| {
                                    let enabled = !req_repo || has_repo;
                                    let is_selected = enabled && selected_key == Some(cmd_key);
                                    let key_owned = cmd_key.to_string();
                                    h_flex()
                                        .id(("cmd-row", i))
                                        .w_full()
                                        .flex_shrink_0()
                                        .h(px(30.))
                                        .px_3()
                                        .rounded_md()
                                        .items_center()
                                        .justify_between()
                                        .bg(if is_selected { p.bg_selected } else { p.bg_surface })
                                        .when(is_selected, |row| row.border_l_2().border_color(p.accent_blue))
                                        .when(enabled, |row| {
                                            row.hover(|s| s.bg(p.bg_selected)).cursor_pointer().on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.execute_command_palette_key(&key_owned, window, cx);
                                                }),
                                            )
                                        })
                                        .when(!enabled, |row| row.opacity(0.45))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(if enabled {
                                                    p.text_primary
                                                } else {
                                                    p.text_muted
                                                })
                                                .child(label),
                                        )
                                        .when(!enabled, |row| {
                                            row.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(p.text_muted)
                                                    .child(l.t("Open a repo", "저장소 필요")),
                                            )
                                        })
                                }),
                        ),
                ),
        )
}

fn render_simple_input_modal(
    title: &'static str,
    hint: &'static str,
    submit_label: &'static str,
    app: &GitHedgehogApp,
    cx: &mut Context<GitHedgehogApp>,
    on_submit: impl Fn(&mut GitHedgehogApp, String, &mut Window, &mut Context<GitHedgehogApp>) + 'static,
) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    v_flex()
        .w(px(440.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_primary)
                .child(title),
        )
        .child(div().text_xs().text_color(p.text_muted).child(hint))
        .child(Input::new(&app.modal_primary_input).small())
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("modal-cancel")
                        .ghost()
                        .small()
                        .label(l.t("Cancel", "취소"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("modal-ok")
                        .primary()
                        .small()
                        .label(submit_label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let val = this.modal_primary_input.read(cx).value().to_string();
                            on_submit(this, val, window, cx);
                        })),
                ),
        )
}

fn render_two_input_modal(
    title: &'static str,
    hint1: &'static str,
    hint2: &'static str,
    submit_label: &'static str,
    app: &GitHedgehogApp,
    cx: &mut Context<GitHedgehogApp>,
    on_submit: impl Fn(&mut GitHedgehogApp, String, String, &mut Context<GitHedgehogApp>) + 'static,
) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    v_flex()
        .w(px(460.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_primary)
                .child(title),
        )
        .child(div().text_xs().text_color(p.text_muted).child(hint1))
        .child(Input::new(&app.modal_primary_input).small())
        .child(div().text_xs().text_color(p.text_muted).child(hint2))
        .child(Input::new(&app.modal_secondary_input).small())
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("modal2-cancel")
                        .ghost()
                        .small()
                        .label(l.t("Cancel", "취소"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("modal2-ok")
                        .primary()
                        .small()
                        .label(submit_label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let v1 = this.modal_primary_input.read(cx).value().to_string();
                            let v2 = this.modal_secondary_input.read(cx).value().to_string();
                            on_submit(this, v1, v2, cx);
                        })),
                ),
        )
}

fn render_signing_modal(
    enabled: bool,
    format: String,
    app: &GitHedgehogApp,
    cx: &mut Context<GitHedgehogApp>,
) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let formats = ["openpgp", "ssh", "x509"];
    v_flex()
        .w(px(470.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_primary)
                .child(l.t(
                    "Commit Signing (Local Repository)",
                    "커밋 서명 설정 (현재 저장소)",
                )),
        )
        .child(
            Button::new("sign-toggle")
                .small()
                .ghost()
                .label(format!(
                    "{} {}",
                    if enabled { "☑" } else { "☐" },
                    l.t(
                        "Enable commit signing (commit.gpgsign)",
                        "커밋 서명 활성화 (commit.gpgsign)"
                    )
                ))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let ModalKind::ConfigureSigning { enabled, .. } = &mut this.modal {
                        *enabled = !*enabled;
                    }
                    cx.notify();
                })),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child(l.t("Signing Format (gpg.format)", "서명 형식 (gpg.format)")),
                )
                .child(h_flex().gap_1p5().children(formats.into_iter().map(|fmt| {
                    let selected = format.eq_ignore_ascii_case(fmt);
                    let btn = Button::new(SharedString::from(format!("sign-fmt-{fmt}")))
                        .xsmall()
                        .label(fmt);
                    let btn = if selected { btn.primary() } else { btn.secondary() };
                    btn.on_click(cx.listener(move |this, _, _, cx| {
                        if let ModalKind::ConfigureSigning { format, .. } = &mut this.modal {
                            *format = fmt.to_string();
                        }
                        cx.notify();
                    }))
                }))),
        )
        .child(
            v_flex()
                .gap_1()
                .child(div().text_xs().text_color(p.text_muted).child(l.t(
                    "Signing Key (optional — leave blank to keep existing user.signingkey)",
                    "서명 키 (선택 사항 — 비워 두면 기존 user.signingkey를 유지합니다)",
                )))
                .child(Input::new(&app.modal_primary_input).small()),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("sign-cancel")
                        .ghost()
                        .small()
                        .label(l.t("Cancel", "취소"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("sign-save")
                        .primary()
                        .small()
                        .label(l.t("Save Locally", "이 저장소에 저장"))
                        .on_click(cx.listener(|this, _, _, cx| this.save_signing_config(cx))),
                ),
        )
}

fn render_custom_conflict_modal(
    hunk_id: usize,
    app: &GitHedgehogApp,
    cx: &mut Context<GitHedgehogApp>,
) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    v_flex()
        .w(px(640.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(match l {
                            crate::i18n::AppLanguage::En => {
                                format!("Custom Resolution — Conflict #{}", hunk_id + 1)
                            }
                            crate::i18n::AppLanguage::Ko => {
                                format!("충돌 #{} 직접 편집", hunk_id + 1)
                            }
                        }),
                )
                .child(
                    Button::new("cc-close")
                        .ghost()
                        .xsmall()
                        .label("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                ),
        )
        .child(div().text_xs().text_color(p.text_muted).child(l.t(
            "Edit the exact text to write for this conflict block. You can leave it empty to delete both sides.",
            "이 충돌 구간에 기록할 최종 내용을 자유롭게 편집하세요. 비워 두면 양쪽 변경을 모두 삭제합니다.",
        )))
        .child(
            div()
                .w_full()
                .h(px(280.))
                .child(Textarea::new(&app.conflict_custom_input).size_full()),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("cc-cancel")
                        .ghost()
                        .small()
                        .label(l.t("Cancel", "취소"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("cc-apply")
                        .primary()
                        .small()
                        .label(l.t("Apply Custom Resolution", "직접 편집 적용"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.apply_custom_conflict_hunk(hunk_id, cx);
                        })),
                ),
        )
}

fn render_stash_preview_modal(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let mono_font = cx.global::<Theme>().mono_font_family.clone();
    let Some(preview) = app.stash_preview.clone() else {
        return div().into_any_element();
    };
    let stash_idx = preview.index;
    let stash_oid_apply = preview.oid.clone();
    let stash_oid_pop = preview.oid.clone();
    let selected_file = preview.selected_file_idx;
    let active_diff = preview.files.get(selected_file).cloned();
    let active_index = preview
        .file_indices
        .get(selected_file)
        .cloned()
        .unwrap_or_default();
    let scroll_handle = preview.scroll_handle.clone();

    v_flex()
        .w(px(780.))
        .h(px(540.))
        .p_4()
        .gap_3()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(format!("stash@{{{}}}: {}", preview.index, preview.message)),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1p5()
                        .child(
                            Button::new("sp-apply")
                                .secondary()
                                .xsmall()
                                .label(l.t("Apply", "적용"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.modal = ModalKind::None;
                                    this.stash_action(stash_idx, &stash_oid_apply, "apply", cx);
                                })),
                        )
                        .child(
                            Button::new("sp-pop")
                                .primary()
                                .xsmall()
                                .label("Pop")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.modal = ModalKind::None;
                                    this.stash_action(stash_idx, &stash_oid_pop, "pop", cx);
                                })),
                        )
                        .child(
                            Button::new("sp-close")
                                .ghost()
                                .xsmall()
                                .label("×")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modal = ModalKind::None;
                                    cx.notify();
                                })),
                        ),
                ),
        )
        .child(if preview.loading {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(app.diff_spinner.clone())
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(l.t("Loading stash diff...", "스태시 Diff를 불러오는 중...")),
                )
                .into_any_element()
        } else if let Some(err) = preview.error {
            div()
                .flex_1()
                .p_4()
                .text_xs()
                .text_color(p.accent_red)
                .child(err)
                .into_any_element()
        } else if preview.files.is_empty() {
            div()
                .flex_1()
                .p_4()
                .text_xs()
                .text_color(p.text_muted)
                .child(l.t(
                    "No diff entries in this stash.",
                    "이 스태시에 변경 파일이 없습니다.",
                ))
                .into_any_element()
        } else {
            let files_list = Arc::clone(&preview.files);
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .rounded_md()
                .border_1()
                .border_color(p.border)
                .overflow_hidden()
                .child(
                    div()
                        .id("sp-files-scroll")
                        .w(px(230.))
                        .flex_shrink_0()
                        .h_full()
                        .bg(p.bg_surface)
                        .border_r_1()
                        .border_color(p.border)
                        .overflow_y_scroll()
                        .child(
                            v_flex()
                                .p_1p5()
                                .gap_0p5()
                                .children(files_list.iter().enumerate().map(|(i, fd)| {
                                    let active = i == selected_file;
                                    h_flex()
                                        .id(("sp-file", i))
                                        .w_full()
                                        .h(px(26.))
                                        .px_2()
                                        .gap_1p5()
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
                                            if let Some(sp) = this.stash_preview.as_mut() {
                                                sp.selected_file_idx = i;
                                                sp.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
                                            }
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .text_color(p.text_primary)
                                                .child(fd.path.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(p.text_muted)
                                                .child(format!("+{} -{}", fd.additions, fd.deletions)),
                                        )
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .bg(p.bg_base)
                        .overflow_hidden()
                        .child(match active_diff {
                            Some(diff) if diff.is_binary => div()
                                .p_4()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(l.t("Binary file changed.", "바이너리 파일이 변경되었습니다."))
                                .into_any_element(),
                            Some(diff) => {
                                let starts = Arc::clone(&active_index.starts);
                                let count = active_index.count;
                                let widest = active_index.widest;
                                let diff_arc = Arc::new(diff);
                                uniform_list("sp-diff-rows", count, move |range, _, _| {
                                    let diff = Arc::clone(&diff_arc);
                                    let starts = Arc::clone(&starts);
                                    let font = mono_font.clone();
                                    range
                                        .filter_map(|row| {
                                            let hunk_idx =
                                                starts.partition_point(|s| *s <= row).checked_sub(1)?;
                                            let hunk = diff.hunks.get(hunk_idx)?;
                                            let offset = row - starts[hunk_idx];
                                            if offset == 0 {
                                                return Some(
                                                    div()
                                                        .h(px(22.))
                                                        .px_2()
                                                        .bg(p.bg_surface)
                                                        .font_family(font.clone())
                                                        .text_xs()
                                                        .text_color(p.accent_blue)
                                                        .whitespace_nowrap()
                                                        .child(hunk.header.clone())
                                                        .into_any_element(),
                                                );
                                            }
                                            let line = hunk.lines.get(offset - 1)?;
                                            let (bg, sign, sign_col) = match line.kind {
                                                DiffLineKind::Added => (p.diff_add_bg, "+", p.accent_green),
                                                DiffLineKind::Removed => (p.diff_del_bg, "-", p.accent_red),
                                                DiffLineKind::Context => (p.bg_base, " ", p.text_muted),
                                            };
                                            Some(
                                                h_flex()
                                                    .h(px(21.))
                                                    .px_2()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .bg(bg)
                                                    .font_family(font.clone())
                                                    .text_xs()
                                                    .child(
                                                        div()
                                                            .w(px(12.))
                                                            .flex_shrink_0()
                                                            .text_color(sign_col)
                                                            .child(sign),
                                                    )
                                                    .child(
                                                        div()
                                                            .whitespace_nowrap()
                                                            .text_color(p.text_primary)
                                                            .child(line.content.clone()),
                                                    )
                                                    .into_any_element(),
                                            )
                                        })
                                        .collect()
                                })
                                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                                .with_width_from_item(Some(widest))
                                .track_scroll(&scroll_handle)
                                .size_full()
                                .into_any_element()
                            }
                            None => div().into_any_element(),
                        }),
                )
                .into_any_element()
        })
        .into_any_element()
}

fn render_edit_workspace_modal(
    id: String,
    app: &GitHedgehogApp,
    cx: &mut Context<GitHedgehogApp>,
) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let id_save = id.clone();
    let id_sync = id;
    v_flex()
        .w(px(480.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(p.bg_panel)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_primary)
                .child(l.t("Edit Workspace", "워크스페이스 편집")),
        )
        .child(
            div()
                .text_xs()
                .text_color(p.text_muted)
                .child(l.t("Name", "이름")),
        )
        .child(Input::new(&app.modal_primary_input).small())
        .child(
            div()
                .text_xs()
                .text_color(p.text_muted)
                .child(l.t("Description", "설명")),
        )
        .child(Input::new(&app.modal_secondary_input).small())
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    Button::new("ws-edit-sync-tabs")
                        .secondary()
                        .xsmall()
                        .label(l.t("Save & Sync Open Tabs", "열린 탭 목록으로 동기화 저장"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let v1 = this.modal_primary_input.read(cx).value().to_string();
                            let v2 = this.modal_secondary_input.read(cx).value().to_string();
                            this.update_workspace(id_sync.clone(), v1, v2, true, cx);
                        })),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("ws-edit-cancel")
                                .ghost()
                                .small()
                                .label(l.t("Cancel", "취소"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modal = ModalKind::None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("ws-edit-save")
                                .primary()
                                .small()
                                .label(l.t("Save", "저장"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let v1 = this.modal_primary_input.read(cx).value().to_string();
                                    let v2 = this.modal_secondary_input.read(cx).value().to_string();
                                    this.update_workspace(id_save.clone(), v1, v2, false, cx);
                                })),
                        ),
                ),
        )
}
