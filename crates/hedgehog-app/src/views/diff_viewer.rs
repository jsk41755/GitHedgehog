use crate::state::{DiffViewMode, GitHedgehogApp};
use crate::theme::format_relative_time_localized;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hedgehog_core::{DiffHunk, DiffLine, DiffLineKind, FileDiff};
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct DiffRowIndex {
    pub starts: Arc<[usize]>,
    pub count: usize,
    pub widest: usize,
    pub width_cols: usize,
}

fn display_width_cols(text: &str) -> usize {
    let text = text.strip_suffix('\r').unwrap_or(text);
    let bounded = if text.len() > MAX_PREVIEW_BYTES {
        &text[..text.floor_char_boundary(MAX_PREVIEW_BYTES)]
    } else {
        text
    };
    bounded
        .chars()
        .map(|c| match c {
            '\t' => 4,
            c if c.is_ascii() => 1,
            _ => 2,
        })
        .sum()
}

/// Precomputes hunk start offsets and widest display row once per loaded diff
/// (never per paint frame) using display-column width rather than UTF-8 byte length.
pub fn index_diff_hunks(hunks: &[DiffHunk]) -> DiffRowIndex {
    let mut starts = Vec::with_capacity(hunks.len());
    let (mut count, mut widest, mut width_cols) = (0usize, 0usize, 0usize);
    for hunk in hunks {
        starts.push(count);
        for text in std::iter::once(&hunk.header).chain(hunk.lines.iter().map(|l| &l.content)) {
            let cols = display_width_cols(text);
            if cols > width_cols {
                width_cols = cols;
                widest = count;
            }
            count += 1;
        }
    }
    DiffRowIndex {
        starts: starts.into(),
        count,
        widest,
        width_cols,
    }
}

/// Interactive Diff Viewer (Inline & Split + Hunk/Line Stage/Discard + Built-in File Editor + Git Blame)
/// embedded directly inside the File Status workspace.
pub fn render_working_diff_pane(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let Some(repo) = app.active_repo() else {
        return div().into_any_element();
    };
    if repo.loading_file {
        return div()
            .p_3()
            .text_color(p.text_muted)
            .child(l.t("Loading changes...", "변경 사항을 불러오는 중..."))
            .into_any_element();
    }
    let Some(diff) = repo.active_file_diff.as_ref() else {
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(p.bg_base)
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child(l.t(
                        "Select a staged or unstaged file on the left",
                        "왼쪽에서 스테이징된 파일 또는 변경된 파일을 선택하세요",
                    )),
            )
            .child(div().text_xs().text_color(p.text_muted).child(l.t(
                "Inspect Inline/Split diffs, stage individual Hunks or Lines, edit files, or view Git Blame.",
                "인라인/분할 Diff를 확인하고, 구간(Hunk)이나 줄 단위로 스테이징하거나, 파일을 편집하고 Blame을 조회할 수 있습니다.",
            )))
            .into_any_element();
    };

    let mode = repo.diff_mode;
    let staged = repo.active_diff_staged;
    let mono_font = cx.global::<Theme>().mono_font_family.clone();

    v_flex()
        .size_full()
        .bg(p.bg_base)
        // Top Header Bar
        .child(
            h_flex()
                .flex_shrink_0()
                .w_full()
                .h(px(34.))
                .px_3()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(p.bg_surface)
                .border_b_1()
                .border_color(p.border)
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
                                .bg(if staged { p.accent_green } else { p.accent_amber })
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(if staged {
                                    l.t("STAGED", "스테이징됨")
                                } else {
                                    l.t("UNSTAGED", "미스테이징")
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(diff.path.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(p.accent_green)
                                .child(format!("+{}", diff.additions)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(p.accent_red)
                                .child(format!("-{}", diff.deletions)),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .child(mode_btn(
                            "dm-inline",
                            l.t("Inline", "인라인"),
                            mode == DiffViewMode::Inline,
                            DiffViewMode::Inline,
                            cx,
                        ))
                        .child(mode_btn(
                            "dm-split",
                            l.t("Split", "분할"),
                            mode == DiffViewMode::Split,
                            DiffViewMode::Split,
                            cx,
                        ))
                        .child(mode_btn(
                            "dm-editor",
                            l.t("Edit File", "파일 편집"),
                            mode == DiffViewMode::Editor,
                            DiffViewMode::Editor,
                            cx,
                        ))
                        .child(mode_btn(
                            "dm-blame",
                            l.t("Blame", "기여 기록"),
                            mode == DiffViewMode::Blame,
                            DiffViewMode::Blame,
                            cx,
                        )),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(match mode {
                    DiffViewMode::Inline | DiffViewMode::Split => render_diff_rows(
                        diff,
                        &repo.active_diff_index,
                        &repo.working_diff_scroll_handle,
                        true,
                        mode == DiffViewMode::Split,
                        p,
                        &mono_font,
                        cx,
                    ),
                    DiffViewMode::Editor => render_file_editor(app, cx).into_any_element(),
                    DiffViewMode::Blame if repo.loading_blame => div()
                        .p_3()
                        .text_color(p.text_muted)
                        .child(app.language.t("Loading blame...", "기여 기록을 불러오는 중..."))
                        .into_any_element(),
                    DiffViewMode::Blame => {
                        render_blame_view(&repo.active_blame, repo.active_blame_widest, p, l, &mono_font, cx)
                            .into_any_element()
                    }
                }),
        )
        .into_any_element()
}

fn mode_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    target: DiffViewMode,
    cx: &mut Context<GitHedgehogApp>,
) -> impl IntoElement {
    let btn = Button::new(id).xsmall().label(label);
    let btn = if active { btn.primary() } else { btn.ghost() };
    btn.on_click(cx.listener(move |this, _, window, cx| {
        this.set_diff_mode(target, window, cx);
    }))
}

const MAX_PREVIEW_BYTES: usize = 8192;

fn preview_text(text: &str) -> String {
    let text = text.strip_suffix('\r').unwrap_or(text);
    if text.len() > MAX_PREVIEW_BYTES {
        format!("{} …", &text[..text.floor_char_boundary(MAX_PREVIEW_BYTES)])
    } else {
        text.to_owned()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_diff_rows(
    diff: &FileDiff,
    index: &DiffRowIndex,
    scroll_handle: &UniformListScrollHandle,
    working: bool,
    split: bool,
    p: crate::theme::HedgehogPalette,
    mono_font: &SharedString,
    cx: &mut Context<GitHedgehogApp>,
) -> AnyElement {
    if diff.is_binary {
        let l = cx.entity().read(cx).language;
        return div()
            .p_3()
            .text_xs()
            .text_color(p.text_muted)
            .child(l.t("Binary file changed.", "바이너리 파일이 변경되었습니다."))
            .into_any_element();
    }
    let starts = Arc::clone(&index.starts);
    let count = index.count;
    let widest = index.widest;
    let side_min_w = (index.width_cols as f32 * 8.0 + 68.).max(460.);
    let view = cx.entity().clone();
    let mono_font = mono_font.clone();
    let id = match (working, split) {
        (true, true) => "working-split",
        (true, false) => "working-inline",
        (false, true) => "history-split",
        (false, false) => "history-inline",
    };
    uniform_list(id, count, move |range, _, cx| {
        let app = view.read(cx);
        let l = app.language;
        let Some(repo) = app.active_repo() else {
            return Vec::new();
        };
        let Some(diff) = (if working {
            repo.active_file_diff.as_ref()
        } else {
            repo.commit_preview.files.get(repo.selected_commit_file_idx)
        }) else {
            return Vec::new();
        };
        let readonly = !working || split || repo.active_diff_untracked;
        range
            .filter_map(|row| {
                let hunk_idx = starts.partition_point(|start| *start <= row).checked_sub(1)?;
                let hunk = diff.hunks.get(hunk_idx)?;
                let offset = row - starts[hunk_idx];
                if offset == 0 {
                    return Some(render_header(
                        hunk,
                        repo.active_diff_staged,
                        readonly,
                        p,
                        l,
                        &mono_font,
                        &view,
                    ));
                }
                let line_idx = offset - 1;
                let row_index = row;
                let line = hunk.lines.get(line_idx)?;
                if split {
                    return Some(render_split_line(line, p, &mono_font, side_min_w));
                }
                let untracked = readonly;
                let staged = repo.active_diff_staged;
                let mono_font = &mono_font;
                let (bg, sign, sign_col) = match line.kind {
                    DiffLineKind::Added => (p.diff_add_bg, "+", p.accent_green),
                    DiffLineKind::Removed => (p.diff_del_bg, "-", p.accent_red),
                    DiffLineKind::Context => (p.bg_base, " ", p.text_muted),
                };
                let actionable = !untracked && line.kind != DiffLineKind::Context;

                Some(
                    h_flex()
                        .flex_shrink_0()
                        .h(px(24.))
                        .px_2()
                        .items_center()
                        .bg(bg)
                        .font_family(mono_font.clone())
                        .text_xs()
                        .child(
                            div()
                                .w(px(38.))
                                .flex_shrink_0()
                                .text_right()
                                .pr_2()
                                .text_color(p.text_muted)
                                .child(line.old_line.map(|n| n.to_string()).unwrap_or_default()),
                        )
                        .child(
                            div()
                                .w(px(38.))
                                .flex_shrink_0()
                                .text_right()
                                .pr_2()
                                .text_color(p.text_muted)
                                .child(line.new_line.map(|n| n.to_string()).unwrap_or_default()),
                        )
                        .when(!untracked, |row| {
                            row.child(div().w(px(58.)).flex_shrink_0().flex().items_center().when(
                                actionable,
                                |slot| {
                                    slot.child(
                                        Button::new(("line-act", row_index))
                                            .ghost()
                                            .xsmall()
                                            .label(if staged {
                                                l.t("− Line", "− 줄")
                                            } else {
                                                l.t("+ Line", "+ 줄")
                                            })
                                            .on_click({
                                                let app = view.clone();
                                                move |_, _, cx| {
                                                    app.update(cx, |this, cx| {
                                                        this.stage_or_unstage_line(hunk_idx, line_idx, cx)
                                                    })
                                                }
                                            }),
                                    )
                                },
                            ))
                        })
                        .child(
                            div()
                                .w(px(14.))
                                .flex_shrink_0()
                                .font_weight(FontWeight::BOLD)
                                .text_color(sign_col)
                                .child(sign),
                        )
                        .child(
                            div()
                                .whitespace_nowrap()
                                .pr_2()
                                .text_color(p.text_primary)
                                .child(preview_text(&line.content)),
                        )
                        .when(line.no_newline, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .ml_1()
                                    .px_1p5()
                                    .rounded(px(3.))
                                    .bg(p.bg_elevated)
                                    .border_1()
                                    .border_color(p.border)
                                    .text_color(p.accent_amber)
                                    .child(l.t("↵ No EOF newline", "↵ 끝 개행 없음")),
                            )
                        })
                        .into_any_element(),
                )
            })
            .collect()
    })
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .with_width_from_item(Some(widest))
    .track_scroll(scroll_handle)
    .size_full()
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_header(
    hunk: &DiffHunk,
    staged: bool,
    untracked: bool,
    p: crate::theme::HedgehogPalette,
    l: crate::i18n::AppLanguage,
    mono_font: &SharedString,
    view: &Entity<GitHedgehogApp>,
) -> AnyElement {
    let hunk_idx = hunk.index;
    h_flex()
        .flex_shrink_0()
        .h(px(24.))
        .px_3()
        .gap_3()
        .items_center()
        .bg(p.bg_surface)
        .border_b_1()
        .border_color(p.border)
        .when(!untracked, |el| {
            el.child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .child(
                        Button::new(("hunk-stage", hunk_idx))
                            .secondary()
                            .xsmall()
                            .label(if staged {
                                l.t("Unstage Hunk", "구간 해제")
                            } else {
                                l.t("Stage Hunk", "구간 스테이징")
                            })
                            .on_click({
                                let app = view.clone();
                                move |_, _, cx| {
                                    app.update(cx, |this, cx| this.stage_or_unstage_hunk(hunk_idx, cx))
                                }
                            }),
                    )
                    .when(!staged, |row| {
                        row.child(
                            Button::new(("hunk-disc", hunk_idx))
                                .danger()
                                .xsmall()
                                .label(l.t("Discard Hunk", "구간 버리기"))
                                .on_click({
                                    let app = view.clone();
                                    move |_, _, cx| app.update(cx, |this, cx| this.discard_hunk(hunk_idx, cx))
                                }),
                        )
                    }),
            )
        })
        .child(
            div()
                .whitespace_nowrap()
                .pr_4()
                .font_family(mono_font.clone())
                .text_xs()
                .text_color(p.accent_blue)
                .child(preview_text(&hunk.header)),
        )
        .into_any_element()
}

fn render_split_line(
    line: &DiffLine,
    p: crate::theme::HedgehogPalette,
    mono_font: &SharedString,
    side_min_w: f32,
) -> AnyElement {
    let (left_num, left_txt, left_bg, right_num, right_txt, right_bg) = match line.kind {
        DiffLineKind::Context => (
            line.old_line.map(|n| n.to_string()).unwrap_or_default(),
            preview_text(&line.content),
            p.bg_base,
            line.new_line.map(|n| n.to_string()).unwrap_or_default(),
            preview_text(&line.content),
            p.bg_base,
        ),
        DiffLineKind::Removed => (
            line.old_line.map(|n| n.to_string()).unwrap_or_default(),
            preview_text(&line.content),
            p.diff_del_bg,
            String::new(),
            String::new(),
            p.bg_surface,
        ),
        DiffLineKind::Added => (
            String::new(),
            String::new(),
            p.bg_surface,
            line.new_line.map(|n| n.to_string()).unwrap_or_default(),
            preview_text(&line.content),
            p.diff_add_bg,
        ),
    };

    h_flex()
        .flex_shrink_0()
        .h(px(24.))
        .font_family(mono_font.clone())
        .text_xs()
        .child(
            h_flex()
                .flex_1()
                .min_w(px(side_min_w))
                .h_full()
                .px_2()
                .items_center()
                .bg(left_bg)
                .border_r_1()
                .border_color(p.border_subtle)
                .child(
                    div()
                        .w(px(36.))
                        .flex_shrink_0()
                        .text_right()
                        .pr_2()
                        .text_color(p.text_muted)
                        .child(left_num),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .pr_4()
                        .text_color(p.text_primary)
                        .child(left_txt),
                ),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w(px(side_min_w))
                .h_full()
                .px_2()
                .items_center()
                .bg(right_bg)
                .child(
                    div()
                        .w(px(36.))
                        .flex_shrink_0()
                        .text_right()
                        .pr_2()
                        .text_color(p.text_muted)
                        .child(right_num),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .pr_4()
                        .text_color(p.text_primary)
                        .child(right_txt),
                ),
        )
        .into_any_element()
}

fn render_file_editor(app: &GitHedgehogApp, cx: &mut Context<GitHedgehogApp>) -> impl IntoElement {
    let p = app.palette;
    let l = app.language;
    let Some(input) = app.active_repo().and_then(|r| r.editor_input()) else {
        return div().into_any_element();
    };
    v_flex()
        .size_full()
        .p_3()
        .gap_2()
        .child(
            h_flex()
                .flex_shrink_0()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(l.t(
                            "Built-in Code Editor — edit directly and save to disk",
                            "내장 코드 편집기 — 직접 수정하고 디스크에 저장하세요",
                        )),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1p5()
                        .child(
                            Button::new("reload-editor-btn")
                                .secondary()
                                .xsmall()
                                .label(l.t("Reload from Disk", "디스크에서 다시 불러오기"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reload_editor_file_from_disk(window, cx);
                                })),
                        )
                        .child(
                            Button::new("save-editor-btn")
                                .primary()
                                .xsmall()
                                .label(l.t("Save File", "파일 저장"))
                                .on_click(cx.listener(|this, _, _, cx| this.save_editor_file(cx))),
                        ),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(180.))
                .w_full()
                .child(Textarea::new(input).size_full()),
        )
        .into_any_element()
}

fn render_blame_view(
    blame: &[hedgehog_core::BlameLine],
    widest: Option<usize>,
    p: crate::theme::HedgehogPalette,
    l: crate::i18n::AppLanguage,
    mono_font: &SharedString,
    cx: &mut Context<GitHedgehogApp>,
) -> impl IntoElement {
    if blame.is_empty() {
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(p.text_muted)
            .child(l.t(
                "Git Blame is unavailable for untracked or empty files.",
                "추적되지 않거나 비어 있는 파일은 Git Blame을 조회할 수 없습니다.",
            ))
            .into_any_element();
    }

    let view = cx.entity().clone();
    let mono_font = mono_font.clone();
    uniform_list("blame-scroll", blame.len(), move |range, _, cx| {
        let Some(repo) = view.read(cx).active_repo() else {
            return Vec::new();
        };
        range
            .filter_map(|i| {
                let b = repo.active_blame.get(i)?;
                Some(
                    h_flex()
                        .min_w_full()
                        .flex_shrink_0()
                        .h(px(21.))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(p.border_subtle)
                        .text_xs()
                        .child(
                            div()
                                .w(px(62.))
                                .flex_shrink_0()
                                .font_family(mono_font.clone())
                                .text_color(p.accent_blue)
                                .child(b.short_oid.clone()),
                        )
                        .child(
                            div()
                                .w(px(110.))
                                .flex_shrink_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .text_color(p.accent_coral)
                                .child(b.author.clone()),
                        )
                        .child(
                            div()
                                .w(px(66.))
                                .flex_shrink_0()
                                .text_color(p.text_muted)
                                .child(format_relative_time_localized(b.timestamp, l)),
                        )
                        .child(
                            div()
                                .w(px(36.))
                                .flex_shrink_0()
                                .text_right()
                                .font_family(mono_font.clone())
                                .text_color(p.text_muted)
                                .child(b.line_no.to_string()),
                        )
                        .child(
                            div()
                                .whitespace_nowrap()
                                .pr_6()
                                .font_family(mono_font.clone())
                                .text_color(p.text_primary)
                                .child(preview_text(&b.content)),
                        ),
                )
            })
            .collect()
    })
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .with_width_from_item(widest)
    .size_full()
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{index_diff_hunks, preview_text};
    use hedgehog_core::diff::parse_unified_diff;
    #[test]
    fn indexes_hunk_headers_and_source_rows() {
        let files = parse_unified_diff(
            "diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+new\n@@ -9 +9 @@\n-text\n+this is a longer line\n",
        );
        let idx = index_diff_hunks(&files[0].hunks);
        assert_eq!(&*idx.starts, &[0, 3]);
        assert_eq!((idx.count, idx.widest), (6, 5));
        assert!(preview_text(&"한".repeat(4000)).ends_with('…'));
    }
}
