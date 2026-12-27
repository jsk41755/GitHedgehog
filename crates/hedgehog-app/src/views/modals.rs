use crate::assets::HEDGEHOG_LOGO_PNG;
use crate::state::{DestructiveAction, GitHedgehogApp, MainTab, ModalKind};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::RefKind;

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
        } => {
            let repo = app.active_repo().filter(|r| r.engine.repo_path == root)?;
            let l = app.language;
            let p = app.palette;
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
                        .child(
                            Button::new("confirm-push")
                                .small()
                                .primary()
                                .label("Push")
                                .disabled(remote.is_none())
                                .on_click(cx.listener(|this, _, _, cx| this.push_current(cx))),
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
                DestructiveAction::DeleteTag {name} => (
                    l.t("Delete this tag?", "이 태그를 삭제할까요?"), name,
                    l.t("This permanently deletes the local tag (including tag annotations) and cannot be undone.",
                        "로컬 태그와 주석 메시지가 영구적으로 삭제되며 실행 취소할 수 없습니다.")),
                DestructiveAction::DropStash {index, message} => (
                    l.t("Drop this stash?", "이 스태시를 삭제할까요?"),
                    format!("stash@{{{index}}}: {message}"),
                    l.t("Stashed changes will be permanently discarded and cannot be undone.",
                        "스태시에 보관된 변경 사항이 영구 삭제되며 실행 취소할 수 없습니다.")),
                DestructiveAction::RemoveWorktree {path, force: false} => (
                    l.t("Remove this worktree?", "이 작업 트리를 삭제할까요?"),
                    path.display().to_string(),
                    l.t("Safely removes the worktree only if it has no uncommitted or untracked changes.",
                        "커밋되지 않은 변경 사항이나 추적되지 않는 파일이 없을 때만 안전하게 삭제합니다.")),
                DestructiveAction::RemoveWorktree {path, force: true} => (
                    l.t("Force remove dirty worktree?", "변경 사항이 있는 작업 트리를 강제 삭제할까요?"),
                    path.display().to_string(),
                    l.t("WARNING: This worktree contains uncommitted or untracked files. Force removing (--force) will permanently delete them and cannot be undone.",
                        "경고: 이 작업 트리에 커밋되지 않은 변경 또는 추적되지 않는 파일이 있습니다. 강제 삭제(--force) 시 모든 파일이 영구 삭제되며 복구할 수 없습니다.")),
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
                                .on_click(cx.listener(|this, _, _, cx| this.confirm_action(cx))),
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
                if !value.trim().is_empty()
                    && let Some(item) = this
                        .active_repo_mut()
                        .and_then(|repo| repo.rebase_items.get_mut(index))
                {
                    item.new_message = Some(value.trim().to_owned());
                    this.modal = ModalKind::None;
                }
                cx.notify();
            },
        )
        .into_any_element(),
        ModalKind::LoginGate => render_login_gate(app, cx).into_any_element(),
        ModalKind::CloneRepo => render_clone_modal(app, cx).into_any_element(),
        ModalKind::MergeBranchPicker => render_merge_picker_modal(app, cx).into_any_element(),
        ModalKind::CreateBranch { from_ref } => render_simple_input_modal(
            "Create & Checkout Branch",
            "Branch name (e.g. feature/oauth-login)",
            "Create Branch",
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
        ModalKind::CreateTag { target_oid } => render_two_input_modal(
            "Create Git Tag",
            "Tag name (e.g. v1.0.0)",
            "Annotation message (optional)",
            "Create Tag",
            app,
            cx,
            move |this, name, msg, cx| {
                let m = if msg.trim().is_empty() { None } else { Some(msg) };
                this.create_tag(&name, &target_oid, m.as_deref(), cx);
            },
        )
        .into_any_element(),
        ModalKind::CreateStash => render_simple_input_modal(
            "Stash Working Changes",
            "Stash message (optional)",
            "Stash All (+ Untracked)",
            app,
            cx,
            |this, msg, _, cx| {
                let m = if msg.trim().is_empty() { None } else { Some(msg) };
                this.stash_push(m.as_deref(), cx);
            },
        )
        .into_any_element(),
        ModalKind::CreatePullRequest => render_two_input_modal(
            "Create GitHub Pull Request",
            "Pull Request Title",
            "Base branch (default: main)",
            "Create Pull Request",
            app,
            cx,
            |this, title, base, cx| this.create_github_pr(title, base, cx),
        )
        .into_any_element(),
        ModalKind::GitFlowMenu => render_gitflow_modal(app, cx).into_any_element(),
        ModalKind::AddWorktree => render_simple_input_modal(
            "Add New Git Worktree",
            "New branch name for worktree",
            "Pick Folder & Create",
            app,
            cx,
            |this, branch, _, cx| this.add_worktree(&branch, cx),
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
            "Create Multi-Repo Workspace",
            "Workspace name (e.g. Core Services)",
            "Description",
            "Create Workspace",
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
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.init_and_open_path(folder_init.clone(), cx);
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
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(body)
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
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_language(crate::i18n::AppLanguage::En, cx);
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
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_language(crate::i18n::AppLanguage::Ko, cx);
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
                    "Sign in once with GitHub to unlock Private Repositories, PRs & Issues,\nMulti-Repo Workspaces, and Cloud Patches.",
                    "GitHub 계정으로 로그인하면 Private 레포지토리 접근, PR/이슈 관리,\nWorkspaces 및 Cloud Patches 동기화가 한 번에 활성화됩니다.",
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
    let branches: Vec<String> = app
        .active_repo()
        .map(|r| {
            r.refs
                .iter()
                .filter(|rf| {
                    matches!(rf.kind, RefKind::LocalBranch | RefKind::RemoteBranch) && !rf.is_current
                })
                .map(|rf| rf.name.clone())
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
                        .child("Merge Branch into Current HEAD"),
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
            el.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("No other branches available to merge."),
            )
        })
        .child(
            div()
                .id("merge-picker-scroll")
                .w_full()
                .max_h(px(260.))
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .children(branches.into_iter().enumerate().map(|(i, br)| {
                            let br_click = br.clone();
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
                                    this.merge_branch(&br_click, cx);
                                }))
                                .child(div().text_xs().text_color(p.text_primary).child(br))
                                .child(div().text_xs().text_color(p.accent_blue).child("Merge →"))
                        })),
                ),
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
                } else {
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
                })
                .child(
                    Button::new("clone-submit")
                        .primary()
                        .small()
                        .label(l.t("Choose Folder & Clone", "폴더 선택 후 클론"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let url = this.modal_primary_input.read(cx).value().to_string();
                            this.clone_repository(url, cx);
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
                    .child(Input::new(&app.clone_search_input).xsmall())
                    .child(
                        div()
                            .id("clone-gh-repos-scroll")
                            .w_full()
                            .h(px(210.))
                            .overflow_y_scroll()
                            .child(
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
                                    .children(filtered_repos.into_iter().enumerate().map(|(i, repo)| {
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
                                    })),
                            ),
                    ),
            )
        })
}

fn render_gitflow_modal(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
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
                .child("Git Flow — Start Branch"),
        )
        .child(
            div()
                .text_xs()
                .text_color(p.text_muted)
                .child("Enter feature name or release/hotfix version (e.g. login-ui or 1.2.0):"),
        )
        .child(Input::new(&app.modal_primary_input).small())
        .child(
            h_flex()
                .gap_2()
                .justify_end()
                .child(
                    Button::new("gf-feat")
                        .primary()
                        .xsmall()
                        .label("Start Feature")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let v = this.modal_primary_input.read(cx).value().to_string();
                            this.gitflow_start("feature", &v, cx);
                        })),
                )
                .child(
                    Button::new("gf-rel")
                        .secondary()
                        .xsmall()
                        .label("Start Release")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let v = this.modal_primary_input.read(cx).value().to_string();
                            this.gitflow_start("release", &v, cx);
                        })),
                )
                .child(
                    Button::new("gf-hot")
                        .danger()
                        .xsmall()
                        .label("Start Hotfix")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let v = this.modal_primary_input.read(cx).value().to_string();
                            this.gitflow_start("hotfix", &v, cx);
                        })),
                )
                .child(
                    Button::new("gf-cancel")
                        .ghost()
                        .xsmall()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::None;
                            cx.notify();
                        })),
                ),
        )
}

fn render_command_palette(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let query = app.command_palette_input.read(cx).value().to_lowercase();

    let commands: Vec<(&str, &str)> = vec![
        ("fetch", "Git: Fetch All Remotes"),
        ("pull", "Git: Pull (Merge)"),
        ("pull-rebase", "Git: Pull (Rebase)"),
        ("push", "Git: Push Current Branch"),
        ("branch", "Git: Create & Checkout New Branch"),
        ("merge", "Git: Merge Branch into HEAD"),
        ("stash", "Git: Stash Working Changes"),
        ("undo", "Git: Undo Last Action"),
        ("redo", "Git: Redo Last Action"),
        ("terminal", "View: Toggle Embedded Terminal"),
        ("open", "Repo: Open Local Repository"),
        ("clone", "Repo: Clone Public / Private Repository"),
        ("workspaces", "Navigate: Multi-Repo Workspaces"),
        ("launchpad", "Navigate: Launchpad (PRs & Issues)"),
        ("patches", "Navigate: Cloud Patches"),
        ("settings", "Navigate: Settings & Accounts"),
        ("theme", "Appearance: Toggle Light / Dark Theme"),
    ];

    let filtered: Vec<_> = commands
        .into_iter()
        .filter(|(k, label)| query.is_empty() || k.contains(&query) || label.to_lowercase().contains(&query))
        .collect();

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
                        .child("COMMAND PALETTE"),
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
        .child(Input::new(&app.command_palette_input).small())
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
                        .children(filtered.into_iter().enumerate().map(|(i, (cmd_key, label))| {
                            let key_owned = cmd_key.to_string();
                            h_flex()
                                .id(("cmd-row", i))
                                .w_full()
                                .flex_shrink_0()
                                .h(px(30.))
                                .px_3()
                                .rounded_md()
                                .items_center()
                                .bg(p.bg_surface)
                                .hover(|s| s.bg(p.bg_selected))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.modal = ModalKind::None;
                                    match key_owned.as_str() {
                                        "fetch" => this.fetch_all(cx),
                                        "pull" => this.pull_current(hedgehog_core::PullMode::Merge, cx),
                                        "pull-rebase" => {
                                            this.pull_current(hedgehog_core::PullMode::Rebase, cx)
                                        }
                                        "push" => this.open_push(window, cx),
                                        "branch" => {
                                            this.modal_primary_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            this.modal = ModalKind::CreateBranch { from_ref: None };
                                        }
                                        "merge" => this.modal = ModalKind::MergeBranchPicker,
                                        "stash" => {
                                            this.modal_primary_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            this.modal = ModalKind::CreateStash;
                                        }
                                        "undo" => this.undo_last(cx),
                                        "redo" => this.redo_last(cx),
                                        "terminal" => this.toggle_terminal(cx),
                                        "open" => this.open_repo_dialog(cx),
                                        "clone" => {
                                            this.open_clone_modal(window, cx);
                                        }
                                        "workspaces" => this.active_main_tab = MainTab::Workspaces,
                                        "launchpad" => this.active_main_tab = MainTab::Launchpad,
                                        "patches" => this.active_main_tab = MainTab::CloudPatches,
                                        "settings" => this.active_main_tab = MainTab::Settings,
                                        "theme" => this.toggle_theme(window, cx),
                                        _ => {}
                                    }
                                    cx.notify();
                                }))
                                .child(div().text_xs().text_color(p.text_primary).child(label))
                        })),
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
                        .label("Cancel")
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
                        .label("Cancel")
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
