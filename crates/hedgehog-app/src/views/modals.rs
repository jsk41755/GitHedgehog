use crate::assets::HEDGEHOG_LOGO_PNG;
use crate::state::{GitHedgehogApp, MainTab, ModalKind};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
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
            "Publish Cloud Patch",
            "Patch title (e.g. Fix auth callback)",
            "Short description for teammates",
            "Publish Cloud Patch",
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
                                "Path: {folder_display}\nInitialize a new Git repository (git init -b main) and open it now?"
                            ),
                            crate::i18n::AppLanguage::Ko => format!(
                                "폴더 경로: {folder_display}\n이 폴더를 새 Git 저장소(git init -b main)로 초기화하고 바로 열까요?"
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
    let is_signing_in = app.is_busy;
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
                            if !this.is_busy {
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
    let gh_repos = app.github_repos.clone();
    let gh_connected = app.github_token.is_some();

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
                        .child("Clone Repository (Public & GitHub Private)"),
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
        .child(Input::new(&app.modal_primary_input).small())
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    Button::new("clone-gh-auth")
                        .secondary()
                        .xsmall()
                        .label(if gh_connected {
                            "GitHub Connected ✓ (Private Repos Ready)"
                        } else {
                            "Sign in with GitHub for Private Repos"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sign_in_with_github(cx);
                        })),
                )
                .child(
                    Button::new("clone-submit")
                        .primary()
                        .small()
                        .label("Choose Folder & Clone")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let url = this.modal_primary_input.read(cx).value().to_string();
                            this.clone_repository(url, cx);
                        })),
                ),
        )
        .when(!gh_repos.is_empty(), |el| {
            el.child(
                v_flex()
                    .mt_2()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.text_muted)
                            .child(format!("YOUR GITHUB REPOSITORIES ({})", gh_repos.len())),
                    )
                    .child(
                        div()
                            .id("clone-gh-repos-scroll")
                            .w_full()
                            .h(px(220.))
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .children(gh_repos.into_iter().enumerate().map(|(i, repo)| {
                                        let clone_url = repo.clone_url.clone();
                                        h_flex()
                                            .id(("gh-repo-pick", i))
                                            .w_full()
                                            .flex_shrink_0()
                                            .h(px(30.))
                                            .px_2()
                                            .rounded_md()
                                            .bg(p.bg_surface)
                                            .hover(|s| s.bg(p.bg_hover))
                                            .items_center()
                                            .justify_between()
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.modal_primary_input.update(cx, |s, cx| {
                                                    s.set_value(clone_url.clone(), window, cx)
                                                });
                                            }))
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        div()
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
                                        "push" => this.push_current(false, cx),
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
                                        "terminal" => this.show_terminal = !this.show_terminal,
                                        "open" => this.open_repo_dialog(cx),
                                        "clone" => {
                                            this.modal_primary_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            this.modal = ModalKind::CloneRepo;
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
