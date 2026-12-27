use crate::assets::HEDGEHOG_LOGO_PNG;
use crate::state::{GitHedgehogApp, MainTab, ModalKind, ToastKind, WorkspaceView};
use crate::views::{
    commit_graph::render_history_view,
    devex_views::{
        render_cloud_patches_view, render_launchpad_view, render_settings_view, render_workspaces_view,
    },
    left_sidebar::render_left_sidebar,
    merge_editor::render_merge_editor,
    modals::render_modal_overlay,
    rebase_view::render_rebase_view,
    right_panel::render_file_status_view,
    terminal_panel::render_terminal_panel,
};
use gpui_kit::component::TitleBar;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::{PullMode, ResetMode};

impl Render for GitHedgehogApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;

        let accent_blue = p.accent_blue;
        let drop_tint = p.bg_selected;

        v_flex()
            .id("git-hedgehog-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_global_key_down(ev, window, cx);
            }))
            .relative()
            .size_full()
            .bg(p.bg_base)
            .text_color(p.text_primary)
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_2().border_color(accent_blue).bg(drop_tint)
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                if this.show_startup_splash || this.is_signing_in || this.modal == ModalKind::LoginGate {
                    return;
                }
                this.handle_dropped_paths(paths.paths(), cx);
            }))
            // 1. Pure Non-Interactive Window TitleBar (Window Drag + OS Min/Max/Close ONLY!)
            //    NO interactive menu buttons inside TitleBar -> eliminates Windows HTCAPTION left+right click bug!
            .child(self.render_window_titlebar())
            .when(self.show_startup_splash, |root| {
                root.child(self.render_startup_splash())
            })
            .when(!self.show_startup_splash, |root| {
                root
                    // 2. Top Repository Tab Bar & Main Menu Strip (100% HTCLIENT space -> instant single left-click!)
                    .child(self.render_top_tab_and_nav_bar(cx))
                    // 3. Big-Icon Git Action Toolbar (when viewing an open Repository tab)
                    .when(
                        self.active_main_tab == MainTab::Repository && self.active_repo().is_some(),
                        |el| el.child(self.render_action_toolbar(cx)),
                    )
                    // 4. Main Content Area
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(match self.active_main_tab {
                                MainTab::Repository => {
                                    self.render_repository_workspace(cx).into_any_element()
                                }
                                MainTab::Workspaces => render_workspaces_view(self, cx).into_any_element(),
                                MainTab::Launchpad => render_launchpad_view(self, cx).into_any_element(),
                                MainTab::CloudPatches => {
                                    render_cloud_patches_view(self, cx).into_any_element()
                                }
                                MainTab::Settings => render_settings_view(self, cx).into_any_element(),
                            }),
                    )
                    // 5. Bottom Status Bar
                    .child(self.render_status_bar(cx))
                    // 6. Commit Right-Click Context Menu Layer
                    .children(self.render_commit_context_menu(window, cx))
                    // 7. Animated Project Loading Overlay Layer
                    .children(self.render_loading_overlay())
                    // 8. Modal Layer
                    .children(render_modal_overlay(self, cx))
                    // 9. Blocking GitHub OAuth Sign-In Overlay (prevents interactions during callback/exchange)
                    .children(self.render_auth_loading_overlay(cx))
            })
    }
}

impl GitHedgehogApp {
    /// Clean caption-only TitleBar. Keeping interactive buttons outside TitleBar guarantees
    /// Windows `WM_NCHITTEST` (`HTCAPTION`) never intercepts single left-clicks on navigation menus.
    fn render_window_titlebar(&self) -> impl IntoElement {
        let p = self.palette;
        let repo_subtitle = self.active_repo().map(|r| {
            let br = r.summary.head_branch.as_deref().unwrap_or("detached");
            format!("—  {}  ({})", r.summary.name, br)
        });

        TitleBar::new().child(
            h_flex()
                .flex_1()
                .h_full()
                .items_center()
                .gap_2()
                .child(img(HEDGEHOG_LOGO_PNG).size(px(20.)).rounded(px(4.)))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child("GitHedgehog"),
                )
                .when_some(repo_subtitle, |row, subtitle| {
                    row.child(div().text_xs().text_color(p.text_muted).child(subtitle))
                }),
        )
    }

    /// Repository Tab Strip + Top Menu Navigation (in pure client area for instant 1-click).
    fn render_top_tab_and_nav_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let l = self.language;
        let user_label = match &self.auth_session {
            Some(s) if !s.is_offline_local => format!("@{}", s.github_username),
            Some(_) => l.t("Local Mode", "로컬 모드").into(),
            None => l.t("Sign in with GitHub", "GitHub 로그인").into(),
        };

        h_flex()
            .h(px(36.))
            .w_full()
            .px_2()
            .gap_2()
            .items_center()
            .justify_between()
            .bg(p.bg_sidebar)
            .border_b_1()
            .border_color(p.border)
            // Left: Horizontally scrollable Repository Tabs + pinned `+` New Tab button
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_end()
                    .gap_1()
                    .child(
                        h_flex()
                            .id("repo-tabs-scroll")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .items_end()
                            .gap_1()
                            .overflow_x_scroll()
                            .children(self.open_repos.iter().enumerate().map(|(i, repo)| {
                                let is_active = self.active_main_tab == MainTab::Repository
                                    && !self.show_new_tab
                                    && i == self.active_repo_idx;
                                let name = repo.summary.name.clone();
                                let dirty = repo.status.total_changes();
                                h_flex()
                                    .id(("repo-tab", i))
                                    .flex_shrink_0()
                                    .h(px(30.))
                                    .px_3()
                                    .gap_1p5()
                                    .rounded_t_md()
                                    .items_center()
                                    .bg(if is_active { p.bg_toolbar } else { p.bg_elevated })
                                    .border_t_2()
                                    .border_x_1()
                                    .border_color(if is_active { p.accent_blue } else { p.border })
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.select_repo_tab(i, window, cx);
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(if is_active {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_active {
                                                p.text_primary
                                            } else {
                                                p.text_secondary
                                            })
                                            .child(name),
                                    )
                                    .when(dirty > 0, |el| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .rounded_full()
                                                .bg(p.accent_blue)
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(0xFFFFFF))
                                                .child(dirty.to_string()),
                                        )
                                    })
                                    .child(
                                        Button::new(("close-repo-tab", i))
                                            .ghost()
                                            .xsmall()
                                            .label("×")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                if i < this.open_repos.len() {
                                                    this.open_repos.remove(i);
                                                    if this.open_repos.is_empty() {
                                                        this.active_repo_idx = 0;
                                                        this.show_new_tab = false;
                                                    } else if i < this.active_repo_idx {
                                                        this.active_repo_idx -= 1;
                                                    } else if this.active_repo_idx >= this.open_repos.len() {
                                                        this.active_repo_idx = this.open_repos.len() - 1;
                                                    }
                                                    this.save_open_repos();
                                                    cx.notify();
                                                }
                                            })),
                                    )
                            }))
                            // Active "New Tab" pill when adding another project via the welcome screen
                            .when(self.show_new_tab && !self.open_repos.is_empty(), |row| {
                                let is_new_active = self.active_main_tab == MainTab::Repository;
                                row.child(
                                    h_flex()
                                        .id("repo-tab-new-active")
                                        .flex_shrink_0()
                                        .h(px(30.))
                                        .px_3()
                                        .gap_1p5()
                                        .rounded_t_md()
                                        .items_center()
                                        .bg(if is_new_active {
                                            p.bg_toolbar
                                        } else {
                                            p.bg_elevated
                                        })
                                        .border_t_2()
                                        .border_x_1()
                                        .border_color(if is_new_active { p.accent_blue } else { p.border })
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.active_main_tab = MainTab::Repository;
                                            this.show_new_tab = true;
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text_primary)
                                                .child(l.t("New Tab", "새 탭")),
                                        )
                                        .child(
                                            Button::new("close-new-tab")
                                                .ghost()
                                                .xsmall()
                                                .label("×")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.show_new_tab = false;
                                                    cx.notify();
                                                })),
                                        ),
                                )
                            }),
                    )
                    // `+` New Tab button pinned beside the scrollable tab strip
                    .when(!self.show_new_tab && !self.open_repos.is_empty(), |row| {
                        row.child(
                            h_flex().flex_shrink_0().h(px(30.)).items_center().pl_1().child(
                                Button::new("tab-new-welcome")
                                    .ghost()
                                    .xsmall()
                                    .label("+")
                                    .tooltip(l.t(
                                        "New Tab — Drag & drop, open, clone, or create a repository",
                                        "새 탭 — 프로젝트 드래그 앤 드롭, 열기, 클론 또는 생성",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_new_tab = true;
                                        this.active_main_tab = MainTab::Repository;
                                        cx.notify();
                                    })),
                            ),
                        )
                    }),
            )
            // Right: Main Navigation Menu + Utility Buttons (100% single left-click!)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .child(nav_menu_item(
                        "nav-repo",
                        l.t("Repository", "저장소"),
                        self.active_main_tab == MainTab::Repository,
                        MainTab::Repository,
                        p,
                        cx,
                    ))
                    .child(nav_menu_item(
                        "nav-ws",
                        l.t("Workspaces", "워크스페이스"),
                        self.active_main_tab == MainTab::Workspaces,
                        MainTab::Workspaces,
                        p,
                        cx,
                    ))
                    .child(nav_menu_item(
                        "nav-lp",
                        l.t("Launchpad", "런치패드"),
                        self.active_main_tab == MainTab::Launchpad,
                        MainTab::Launchpad,
                        p,
                        cx,
                    ))
                    .child(nav_menu_item(
                        "nav-cp",
                        l.t("Cloud Patches", "클라우드 패치"),
                        self.active_main_tab == MainTab::CloudPatches,
                        MainTab::CloudPatches,
                        p,
                        cx,
                    ))
                    .child(nav_menu_item(
                        "nav-set",
                        l.t("Settings", "설정"),
                        self.active_main_tab == MainTab::Settings,
                        MainTab::Settings,
                        p,
                        cx,
                    ))
                    .child(div().w(px(1.)).h(px(18.)).bg(p.border).mx_1())
                    .child(
                        Button::new("tb-cmd")
                            .ghost()
                            .xsmall()
                            .label("⌘")
                            .tooltip(l.t("Command Palette (Ctrl/Cmd+K)", "명령 팔레트 (Ctrl/Cmd+K)"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_command_palette(window, cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .id("tb-theme")
                            .h(px(26.))
                            .px_2()
                            .gap_1p5()
                            .rounded_md()
                            .items_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.bg_hover))
                            .on_click(cx.listener(|this, _, window, cx| this.toggle_theme(window, cx)))
                            .child(
                                svg()
                                    .path(if p.is_dark {
                                        gpui_kit::assets::IconName::Sun.path()
                                    } else {
                                        gpui_kit::assets::IconName::Moon.path()
                                    })
                                    .size(px(13.5))
                                    .text_color(if p.is_dark {
                                        p.accent_amber
                                    } else {
                                        p.text_secondary
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_secondary)
                                    .child(if p.is_dark {
                                        l.t("Light", "라이트")
                                    } else {
                                        l.t("Dark", "다크")
                                    }),
                            ),
                    )
                    .child(
                        Button::new("tb-auth")
                            .secondary()
                            .xsmall()
                            .label(user_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.auth_session.is_none()
                                    || this.auth_session.as_ref().is_some_and(|s| s.is_offline_local)
                                {
                                    this.modal = ModalKind::LoginGate;
                                } else {
                                    this.active_main_tab = MainTab::Settings;
                                }
                                cx.notify();
                            })),
                    ),
            )
    }

    /// Big-Icon Git Action Toolbar (stacked glyph + caption buttons).
    fn render_action_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let l = self.language;
        let active_repo = self.active_repo();
        let has_repo = active_repo.is_some();
        let dirty = active_repo.map(|r| r.status.total_changes()).unwrap_or(0);
        let ahead = active_repo.map(|r| r.summary.ahead).unwrap_or(0);
        let behind = active_repo.map(|r| r.summary.behind).unwrap_or(0);
        let can_undo = active_repo.is_some_and(|r| r.undo.can_undo());
        let can_redo = active_repo.is_some_and(|r| r.undo.can_redo());
        let gitflow_init = active_repo.is_some_and(|r| r.summary.gitflow_initialized);
        let remote_url = active_repo.and_then(|r| {
            r.remotes
                .iter()
                .find(|rem| rem.name == "origin")
                .or_else(|| r.remotes.first())
                .and_then(|rem| safe_remote_web_url(&rem.fetch_url))
        });

        h_flex()
            .h(px(56.))
            .w_full()
            .px_3()
            .gap_1()
            .items_center()
            .justify_between()
            .bg(p.bg_toolbar)
            .border_b_1()
            .border_color(p.border)
            // Left & Center Git Action Groups
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    // Group 1: Commit, Pull, Push, Fetch
                    .child(st_toolbar_btn(
                        "st-commit",
                        "✓",
                        l.t("Commit", "커밋"),
                        if dirty > 0 { Some(dirty.to_string()) } else { None },
                        has_repo,
                        p.accent_green,
                        p,
                        cx.listener(|this, _, _, cx| {
                            if let Some(r) = this.active_repo_mut() {
                                r.workspace_view = WorkspaceView::FileStatus;
                            }
                            cx.notify();
                        }),
                    ))
                    .child(st_toolbar_btn(
                        "st-pull",
                        "↓",
                        "Pull",
                        if behind > 0 {
                            Some(behind.to_string())
                        } else {
                            None
                        },
                        has_repo,
                        p.accent_blue,
                        p,
                        cx.listener(|this, _, _, cx| this.pull_current(PullMode::Merge, cx)),
                    ))
                    .child(st_toolbar_btn(
                        "st-push",
                        "↑",
                        "Push",
                        if ahead > 0 { Some(ahead.to_string()) } else { None },
                        has_repo,
                        p.accent_blue,
                        p,
                        cx.listener(|this, _, window, cx| this.open_push(window, cx)),
                    ))
                    .child(st_toolbar_btn(
                        "st-fetch",
                        "↻",
                        "Fetch",
                        None,
                        has_repo,
                        p.accent_teal,
                        p,
                        cx.listener(|this, _, _, cx| this.fetch_all(cx)),
                    ))
                    .child(div().w(px(1.)).h(px(32.)).bg(p.border).mx_1p5())
                    // Group 2: Branch, Merge, Tag, Stash, Undo, Redo
                    .child(st_toolbar_btn(
                        "st-branch",
                        "⎇",
                        l.t("Branch", "브랜치"),
                        None,
                        has_repo,
                        p.accent_blue,
                        p,
                        cx.listener(|this, _, window, cx| {
                            this.modal_primary_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            this.modal = ModalKind::CreateBranch { from_ref: None };
                            this.modal_primary_input.update(cx, |s, cx| s.focus(window, cx));
                            cx.notify();
                        }),
                    ))
                    .child(st_toolbar_btn(
                        "st-merge",
                        "⑂",
                        l.t("Merge", "병합"),
                        None,
                        has_repo,
                        p.accent_purple,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.modal = ModalKind::MergeBranchPicker;
                            cx.notify();
                        }),
                    ))
                    .child(st_toolbar_btn(
                        "st-tag",
                        "🏷",
                        l.t("Tag", "태그"),
                        None,
                        has_repo,
                        p.accent_amber,
                        p,
                        cx.listener(|this, _, window, cx| {
                            let head = this
                                .active_repo()
                                .and_then(|r| r.summary.head_oid.clone())
                                .unwrap_or_else(|| "HEAD".into());
                            this.modal_primary_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            this.modal_secondary_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            this.modal = ModalKind::CreateTag { target_oid: head };
                            this.modal_primary_input.update(cx, |s, cx| s.focus(window, cx));
                            cx.notify();
                        }),
                    ))
                    .child(st_toolbar_btn(
                        "st-stash",
                        "▤",
                        l.t("Stash", "스태시"),
                        None,
                        has_repo,
                        p.accent_coral,
                        p,
                        cx.listener(|this, _, window, cx| {
                            this.modal_primary_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            this.modal = ModalKind::CreateStash;
                            this.modal_primary_input.update(cx, |s, cx| s.focus(window, cx));
                            cx.notify();
                        }),
                    ))
                    .child(div().w(px(1.)).h(px(32.)).bg(p.border).mx_1p5())
                    .child(st_toolbar_btn(
                        "st-undo",
                        "↶",
                        l.t("Undo", "실행 취소"),
                        None,
                        can_undo,
                        p.text_secondary,
                        p,
                        cx.listener(|this, _, _, cx| this.undo_last(cx)),
                    ))
                    .child(st_toolbar_btn(
                        "st-redo",
                        "↷",
                        l.t("Redo", "다시 실행"),
                        None,
                        can_redo,
                        p.text_secondary,
                        p,
                        cx.listener(|this, _, _, cx| this.redo_last(cx)),
                    )),
            )
            // Right Tools Group: Git Flow, Terminal, Remote, Settings
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(st_toolbar_btn(
                        "st-gitflow",
                        "⚡",
                        "Git Flow",
                        None,
                        has_repo,
                        p.accent_teal,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            if gitflow_init {
                                this.modal_primary_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                this.modal = ModalKind::GitFlowMenu;
                                this.modal_primary_input.update(cx, |s, cx| s.focus(window, cx));
                                cx.notify();
                            } else {
                                this.confirm_gitflow_init(cx);
                            }
                        }),
                    ))
                    .child(st_toolbar_btn(
                        "st-terminal",
                        ">_",
                        l.t("Terminal", "터미널"),
                        None,
                        has_repo,
                        p.text_primary,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.toggle_terminal(cx);
                        }),
                    ))
                    .child(st_toolbar_btn(
                        "st-remote",
                        "↗",
                        l.t("Remote", "원격 열기"),
                        None,
                        remote_url.is_some(),
                        p.accent_blue,
                        p,
                        cx.listener(move |_, _, _, _| {
                            if let Some(ref web) = remote_url {
                                let _ = open::that(web);
                            }
                        }),
                    ))
                    .child(st_toolbar_btn(
                        "st-settings",
                        "⚙",
                        l.t("Settings", "설정"),
                        None,
                        true,
                        p.text_secondary,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.active_main_tab = MainTab::Settings;
                            cx.notify();
                        }),
                    )),
            )
    }

    fn render_repository_workspace(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(repo) = self.active_repo() else {
            // New Tab / No open repositories: show full-width Welcome + Drag & Drop start canvas
            return v_flex()
                .size_full()
                .child(render_history_view(self, cx))
                .into_any_element();
        };
        let view_mode = repo.workspace_view;

        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    // Left Navigation Sidebar
                    .child(render_left_sidebar(self, cx))
                    // Primary Workspace Pane (History Split OR File Status Split OR Merge/Rebase)
                    .child(div().flex_1().min_w_0().h_full().child(match view_mode {
                        WorkspaceView::History => render_history_view(self, cx).into_any_element(),
                        WorkspaceView::FileStatus => render_file_status_view(self, cx).into_any_element(),
                        WorkspaceView::MergeConflict => render_merge_editor(self, cx).into_any_element(),
                        WorkspaceView::InteractiveRebase => render_rebase_view(self, cx).into_any_element(),
                    })),
            )
            // Optional Bottom Dockable Terminal
            .when(self.show_terminal, |el| el.child(render_terminal_panel(self, cx)))
            .into_any_element()
    }

    fn render_startup_splash(&self) -> impl IntoElement {
        let p = self.palette;

        v_flex()
            .id("startup-splash")
            .flex_1()
            .w_full()
            .items_center()
            .justify_center()
            .bg(p.bg_base)
            .gap_4()
            .child(
                div()
                    .p_3()
                    .rounded(px(28.))
                    .bg(p.bg_panel)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .child(img(HEDGEHOG_LOGO_PNG).size(px(96.)).rounded(px(22.))),
            )
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.text_primary)
                    .child("GitHedgehog"),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child(self.startup_status.clone()),
            )
            .child(self.splash_progress.clone())
    }

    fn render_loading_overlay(&self) -> Option<AnyElement> {
        let label = self.loading_repo_label.clone()?;
        let p = self.palette;
        let l = self.language;

        Some(
            div()
                .id("repo-loading-overlay")
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x0A122277))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    v_flex()
                        .w(px(340.))
                        .px_6()
                        .py_5()
                        .gap_3()
                        .items_center()
                        .rounded_xl()
                        .bg(p.bg_panel)
                        .border_1()
                        .border_color(p.border)
                        .shadow_lg()
                        .child(
                            h_flex()
                                .gap_3()
                                .items_center()
                                .child(img(HEDGEHOG_LOGO_PNG).size(px(36.)).rounded(px(9.)))
                                .child(self.overlay_spinner.clone()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .text_center()
                                .child(label),
                        )
                        .child(div().text_xs().text_color(p.text_muted).text_center().child(l.t(
                            "Loading repository graph, branches, and working tree...",
                            "커밋 그래프, 브랜치 및 파일 상태를 불러오는 중입니다...",
                        ))),
                )
                .into_any_element(),
        )
    }

    fn render_auth_loading_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.is_signing_in {
            return None;
        }
        let p = self.palette;
        let l = self.language;

        Some(
            div()
                .id("auth-loading-overlay")
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x0A1222A6))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    v_flex()
                        .w(px(380.))
                        .px_6()
                        .py_5()
                        .gap_3()
                        .items_center()
                        .rounded_xl()
                        .bg(p.bg_panel)
                        .border_1()
                        .border_color(p.border)
                        .shadow_lg()
                        .child(
                            h_flex()
                                .gap_3()
                                .items_center()
                                .child(img(HEDGEHOG_LOGO_PNG).size(px(40.)).rounded(px(10.)))
                                .child(self.auth_spinner.clone()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .text_center()
                                .child(l.t(
                                    "Completing GitHub Sign-In...",
                                    "GitHub 계정 연결 중...",
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .text_center()
                                .child(l.t(
                                    "Finish authentication in your browser. GitHedgehog will sync your account and unlock automatically.",
                                    "브라우저에서 로그인을 완료하면 계정과 저장소 정보를 동기화한 뒤 자동으로 활성화됩니다.",
                                )),
                        )
                        .child(
                            div().pt_1().child(
                                Button::new("auth-overlay-cancel")
                                    .secondary()
                                    .xsmall()
                                    .label(l.t("Cancel Sign-In", "로그인 취소"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_github_sign_in(cx);
                                    })),
                            ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let l = self.language;
        let toast_el = self.toast.as_ref().map(|t| {
            let color = match t.kind {
                ToastKind::Success => p.accent_green,
                ToastKind::Error => p.accent_red,
                ToastKind::Info => p.accent_blue,
            };
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color)
                        .child(t.text.clone()),
                )
                .child(
                    Button::new("dismiss-toast")
                        .ghost()
                        .xsmall()
                        .label("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toast = None;
                            cx.notify();
                        })),
                )
        });

        h_flex()
            .h(px(26.))
            .px_3()
            .items_center()
            .justify_between()
            .bg(p.bg_sidebar)
            .border_t_1()
            .border_color(p.border)
            .text_xs()
            .text_color(p.text_muted)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(img(HEDGEHOG_LOGO_PNG).size(px(15.)).rounded(px(3.)))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_secondary)
                                    .child("GitHedgehog"),
                            ),
                    )
                    .when(
                        self.is_busy && !self.is_signing_in && self.loading_repo_label.is_none(),
                        |row| {
                            row.child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(self.status_spinner.clone())
                                    .child(div().text_color(p.accent_blue).child(
                                        if self.busy_label.is_empty() {
                                            l.t("Working...", "작업 중...").to_string()
                                        } else {
                                            self.busy_label.clone()
                                        },
                                    )),
                            )
                        },
                    )
                    .children(toast_el),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(div().child(match &self.auth_session {
                        Some(s) if !s.is_offline_local => {
                            format!("GitHub: @{} (Private ✓)", s.github_username)
                        }
                        Some(_) => l.t("Local Mode", "로컬 모드").into(),
                        None => l.t("Signed Out", "로그아웃됨").into(),
                    }))
                    .child(div().child(format!("Rust + GPUI ({})", std::env::consts::OS))),
            )
    }

    fn render_commit_context_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.commit_context_menu.clone()?;
        let p = self.palette;
        let l = self.language;

        let menu_w = px(258.0);
        let menu_h = px(398.0);
        let vp = window.viewport_size();
        let left = menu.position.x.min((vp.width - menu_w - px(12.)).max(px(12.)));
        let top = menu.position.y.min((vp.height - menu_h - px(12.)).max(px(12.)));

        let oid_co = menu.commit_oid.clone();
        let oid_br = menu.commit_oid.clone();
        let oid_tag = menu.commit_oid.clone();
        let oid_cp = menu.commit_oid.clone();
        let oid_rev = menu.commit_oid.clone();
        let oid_reb = menu.commit_oid.clone();
        let oid_soft = menu.commit_oid.clone();
        let oid_mixed = menu.commit_oid.clone();
        let oid_hard = menu.commit_oid.clone();
        let oid_copy_full = menu.commit_oid.clone();
        let short_copy = menu.short_oid.clone();
        let full_msg_copy = if menu.body.trim().is_empty() {
            menu.subject.clone()
        } else {
            format!("{}\n\n{}", menu.subject, menu.body.trim())
        };

        let panel = v_flex()
            .id("commit-context-menu")
            .occlude()
            .absolute()
            .left(left)
            .top(top)
            .w(menu_w)
            .py_1p5()
            .rounded_lg()
            .bg(p.bg_panel)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            // Header: commit short SHA + subject preview
            .child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(p.border_subtle)
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(p.bg_selected)
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.accent_blue)
                            .child(menu.short_oid),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_muted)
                            .child(menu.subject),
                    ),
            )
            // Group 1: Branch & Tag
            .child(commit_menu_item(
                "ctx-checkout",
                l.t("Checkout this commit", "이 커밋 체크아웃"),
                false,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    this.checkout_ref(&oid_co, cx);
                }),
            ))
            .child(commit_menu_item(
                "ctx-create-branch",
                l.t("Create branch here...", "여기서 새 브랜치 생성..."),
                false,
                p,
                cx.listener(move |this, _, window, cx| {
                    this.commit_context_menu = None;
                    this.modal_primary_input
                        .update(cx, |s, cx| s.set_value("", window, cx));
                    this.modal = ModalKind::CreateBranch {
                        from_ref: Some(oid_br.clone()),
                    };
                    cx.notify();
                }),
            ))
            .child(commit_menu_item(
                "ctx-create-tag",
                l.t("Create tag here...", "여기서 새 태그 생성..."),
                false,
                p,
                cx.listener(move |this, _, window, cx| {
                    this.commit_context_menu = None;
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
            .child(div().h(px(1.)).mx_2().my_1().bg(p.border_subtle))
            // Group 2: Cherry-pick, Revert, Interactive Rebase
            .child(commit_menu_item(
                "ctx-cherry-pick",
                l.t("Cherry-pick commit", "체리픽 (Cherry-pick)"),
                false,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    this.cherry_pick_commit(&oid_cp, cx);
                }),
            ))
            .child(commit_menu_item(
                "ctx-revert",
                l.t("Revert commit", "커밋 되돌리기 (Revert)"),
                false,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    this.revert_commit(&oid_rev, cx);
                }),
            ))
            .child(commit_menu_item(
                "ctx-rebase-i",
                l.t("Interactive rebase from here...", "여기서 인터랙티브 리베이스..."),
                false,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    this.open_interactive_rebase(&oid_reb, cx);
                }),
            ))
            .child(div().h(px(1.)).mx_2().my_1().bg(p.border_subtle))
            // Group 3: Reset Current Branch
            .child(commit_menu_item(
                "ctx-reset-soft",
                l.t("Reset branch to here (Soft)", "현재 브랜치 리셋 (Soft)"),
                false,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    this.reset_to_commit(&oid_soft, ResetMode::Soft, cx);
                }),
            ))
            .child(commit_menu_item(
                "ctx-reset-mixed",
                l.t("Reset branch to here (Mixed)", "현재 브랜치 리셋 (Mixed)"),
                false,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    this.reset_to_commit(&oid_mixed, ResetMode::Mixed, cx);
                }),
            ))
            .child(commit_menu_item(
                "ctx-reset-hard",
                l.t("Reset branch to here (Hard)", "현재 브랜치 리셋 (Hard)"),
                true,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    this.reset_to_commit(&oid_hard, ResetMode::Hard, cx);
                }),
            ))
            .child(div().h(px(1.)).mx_2().my_1().bg(p.border_subtle))
            // Group 4: Copy utilities
            .child(commit_menu_item(
                "ctx-copy-full-sha",
                l.t("Copy full commit SHA", "전체 커밋 SHA 복사"),
                false,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    cx.write_to_clipboard(ClipboardItem::new_string(oid_copy_full.clone()));
                    this.notify_toast(
                        ToastKind::Info,
                        this.language
                            .t("Copied full commit SHA", "전체 커밋 SHA를 복사했습니다"),
                        cx,
                    );
                }),
            ))
            .child(commit_menu_item(
                "ctx-copy-short-sha",
                l.t("Copy short SHA", "짧은 SHA 복사"),
                false,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    cx.write_to_clipboard(ClipboardItem::new_string(short_copy.clone()));
                    this.notify_toast(
                        ToastKind::Info,
                        this.language
                            .t("Copied short SHA", "짧은 커밋 SHA를 복사했습니다"),
                        cx,
                    );
                }),
            ))
            .child(commit_menu_item(
                "ctx-copy-msg",
                l.t("Copy commit message", "커밋 메시지 복사"),
                false,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.commit_context_menu = None;
                    cx.write_to_clipboard(ClipboardItem::new_string(full_msg_copy.clone()));
                    this.notify_toast(
                        ToastKind::Info,
                        this.language
                            .t("Copied commit message", "커밋 메시지를 복사했습니다"),
                        cx,
                    );
                }),
            ));

        Some(
            div()
                .id("commit-menu-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.commit_context_menu = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.commit_context_menu = None;
                        cx.notify();
                    }),
                )
                .child(panel)
                .into_any_element(),
        )
    }
}

fn commit_menu_item(
    id: &'static str,
    label: &'static str,
    danger: bool,
    p: crate::theme::HedgehogPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let fg = if danger { p.accent_red } else { p.text_primary };
    let hover_bg = if danger { p.diff_del_bg } else { p.bg_hover };
    h_flex()
        .id(id)
        .h(px(27.))
        .mx_1()
        .px_2p5()
        .rounded_md()
        .items_center()
        .cursor_pointer()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click)
        .child(label)
}

/// Interactive top navigation menu pill sitting in pure HTCLIENT space.
fn nav_menu_item(
    id: &'static str,
    label: &'static str,
    active: bool,
    target: MainTab,
    p: crate::theme::HedgehogPalette,
    cx: &mut Context<GitHedgehogApp>,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(26.))
        .px_2p5()
        .rounded_md()
        .flex()
        .items_center()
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
        .text_xs()
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if active {
            rgb(0xFFFFFF).into()
        } else {
            p.text_secondary
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            this.active_main_tab = target;
            cx.notify();
        }))
        .child(label)
}

/// Vertical big-icon + caption toolbar button.
#[allow(clippy::too_many_arguments)]
fn st_toolbar_btn(
    id: &'static str,
    glyph: &'static str,
    label: &'static str,
    badge: Option<String>,
    enabled: bool,
    accent: Hsla,
    p: crate::theme::HedgehogPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    v_flex()
        .id(id)
        .relative()
        .min_w(px(54.))
        .h(px(46.))
        .px_2()
        .rounded_md()
        .items_center()
        .justify_center()
        .gap(px(2.))
        .when(enabled, |el| {
            el.cursor_pointer().hover(|s| s.bg(p.bg_hover)).on_click(on_click)
        })
        .when(!enabled, |el| el.opacity(0.4))
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(accent)
                        .child(glyph),
                )
                .when_some(badge, |row, b| {
                    row.child(
                        div()
                            .px_1()
                            .rounded_full()
                            .bg(p.accent_blue)
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(b),
                    )
                }),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child(label),
        )
}

/// Isolated GPUI view for a VSync-driven rotating arc spinner.
/// Because `window.request_animation_frame()` notifies only `current_view()`,
/// isolating the spinner in its own `Entity` prevents 60-144 Hz full-app re-renders.
pub(crate) struct ArcSpinnerView {
    size_px: f32,
    stroke_px: f32,
    epoch: std::time::Instant,
}

impl ArcSpinnerView {
    pub fn new(size_px: f32, stroke_px: f32, epoch: std::time::Instant) -> Self {
        Self {
            size_px,
            stroke_px,
            epoch,
        }
    }
}

impl Render for ArcSpinnerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.global::<gpui_kit::component::theme::Theme>().mode.is_dark();
        let accent = if is_dark {
            crate::theme::HedgehogPalette::dark().accent_blue
        } else {
            crate::theme::HedgehogPalette::light().accent_blue
        };
        let track: Hsla = if is_dark {
            rgba(0xFFFFFF18).into()
        } else {
            rgba(0x1D6FE822).into()
        };
        let size_px = self.size_px;
        let stroke_px = self.stroke_px;
        let epoch = self.epoch;

        canvas(
            move |_, _, _| {},
            move |bounds, _, window, _cx| {
                let elapsed = epoch.elapsed().as_secs_f32();
                let angle = (elapsed * std::f32::consts::TAU / 0.85) % std::f32::consts::TAU;
                let center = bounds.center();
                let radius =
                    ((bounds.size.width.min(bounds.size.height)) * 0.5 - px(stroke_px * 0.6)).max(px(2.0));

                let ring_steps = 36usize;
                let mut ring_pb = PathBuilder::stroke(px(stroke_px));
                for i in 0..=ring_steps {
                    let theta = (i as f32 / ring_steps as f32) * std::f32::consts::TAU;
                    let pt = point(center.x + radius * theta.cos(), center.y + radius * theta.sin());
                    if i == 0 {
                        ring_pb.move_to(pt);
                    } else {
                        ring_pb.line_to(pt);
                    }
                }
                if let Ok(path) = ring_pb.build() {
                    window.paint_path(path, track);
                }

                let arc_steps = 28usize;
                let arc_sweep = std::f32::consts::PI * 1.42;
                let mut arc_pb = PathBuilder::stroke(px(stroke_px));
                for i in 0..=arc_steps {
                    let theta = angle + (i as f32 / arc_steps as f32) * arc_sweep;
                    let pt = point(center.x + radius * theta.cos(), center.y + radius * theta.sin());
                    if i == 0 {
                        arc_pb.move_to(pt);
                    } else {
                        arc_pb.line_to(pt);
                    }
                }
                if let Ok(path) = arc_pb.build() {
                    window.paint_path(path, accent);
                }

                window.request_animation_frame();
            },
        )
        .size(px(size_px))
        .flex_shrink_0()
    }
}

/// Isolated GPUI view for the startup splash indeterminate horizontal progress bar.
pub(crate) struct SplashProgressView {
    bar_w: f32,
    thumb_w: f32,
    epoch: std::time::Instant,
}

impl SplashProgressView {
    pub fn new(bar_w: f32, thumb_w: f32, epoch: std::time::Instant) -> Self {
        Self {
            bar_w,
            thumb_w,
            epoch,
        }
    }
}

impl Render for SplashProgressView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.global::<gpui_kit::component::theme::Theme>().mode.is_dark();
        let accent = if is_dark {
            crate::theme::HedgehogPalette::dark().accent_blue
        } else {
            crate::theme::HedgehogPalette::light().accent_blue
        };
        let track: Hsla = if is_dark {
            rgba(0xFFFFFF18).into()
        } else {
            rgba(0x1D6FE822).into()
        };
        let bar_w = self.bar_w;
        let thumb_w = self.thumb_w;
        let epoch = self.epoch;

        canvas(
            move |_, _, _| {},
            move |bounds, _, window, _cx| {
                let radius = bounds.size.height * 0.5;
                window.paint_quad(fill(bounds, track).corner_radii(radius));

                let elapsed = epoch.elapsed().as_secs_f32();
                let sweep = 0.5 - 0.5 * (elapsed * 3.6).cos();
                let travel = (bounds.size.width - px(thumb_w)).max(px(0.0));
                let thumb_bounds = Bounds::new(
                    point(bounds.origin.x + travel * sweep, bounds.origin.y),
                    size(px(thumb_w).min(bounds.size.width), bounds.size.height),
                );
                window.paint_quad(fill(thumb_bounds, accent).corner_radii(radius));

                window.request_animation_frame();
            },
        )
        .w(px(bar_w))
        .h(px(4.))
        .flex_shrink_0()
    }
}

/// Converts a Git remote fetch URL into a validated `https://` or `http://` web URL
/// with any embedded credentials stripped, rejecting local paths or arbitrary OS URI schemes.
fn safe_remote_web_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let normalized = if let Some((left, path)) = trimmed.split_once(':')
        && !left.contains("://")
        && let Some((_, host)) = left.split_once('@')
        && !host.is_empty()
        && !path.is_empty()
    {
        format!("https://{host}/{}", path.trim_start_matches('/'))
    } else if let Some(rest) = trimmed.strip_prefix("ssh://") {
        let after_user = rest.split_once('@').map(|(_, r)| r).unwrap_or(rest);
        format!("https://{after_user}")
    } else {
        trimmed.to_string()
    };

    let (scheme, after_scheme) = if let Some(rest) = normalized.strip_prefix("https://") {
        ("https://", rest)
    } else {
        ("http://", normalized.strip_prefix("http://")?)
    };
    let (authority, path_and_more) = match after_scheme.find('/') {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    // Strip any embedded `user:pass@` from authority
    let host_port = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    if host_port.is_empty() || !host_port.contains('.') {
        return None;
    }
    let path_only = path_and_more.split(['?', '#']).next().unwrap_or("");
    let clean_path = path_only
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or(path_only.trim_end_matches('/'));
    Some(format!("{scheme}{host_port}{clean_path}"))
}
