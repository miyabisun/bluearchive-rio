//! The `外部編成` (External Formations) tab: imports public tactical-challenge spreadsheets
//! (`シート取り込み`) and opens Rio's merged nickname dictionary CSV inside an interactive 2D
//! table editor (`略称辞書`) with blue rows for built-in defaults and green rows for user
//! additions and overrides.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, Div, Entity, Focusable as _, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, deferred, div,
    prelude::FluentBuilder as _, px,
};

use super::{
    Field, Rio, TOAST_STAYS, UndoItem,
    deduce::compact_button,
    group, icons, scroll,
    text_input::TextInput,
    theme::{self, FS_CAPTION, FS_SM, RADIUS_SM, SP_1, SP_2, SP_3, SP_4, Theme},
    widgets::{self, text},
};
use crate::{
    sheet::{
        self, AliasEditAction, AliasRowKind, AliasTableFilter, CustomAlias, MergedAliasRow,
        SheetBiasPolicy,
    },
    watch,
};

/// Duration the undo toast stays after deleting a custom alias row (matches `DESIGN.md` 8s).
const ALIAS_UNDO_STAYS: std::time::Duration = std::time::Duration::from_secs(8);

/// Which kind of 2D table row was loaded into the top editor bar via `編集`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LoadedAliasRow {
    /// Modifying or renaming an existing user-added/overridden Green row.
    Custom(String),
    /// Inspecting a built-in Blue row (changing `略称` adds a new row; changing `生徒` overrides it).
    Default(String),
}

/// Sub-tabs of the `外部編成` top-level tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ExternalSub {
    /// Public spreadsheet URL sync, status report, unresolved nickname chips, and bias policy.
    #[default]
    Import,
    /// Interactive 2D CSV dictionary table merging default (blue) and user-added (green) rows.
    Dictionary,
}

impl ExternalSub {
    pub const ALL: [(Self, &'static str); 2] = [
        (Self::Import, "シート取り込み"),
        (Self::Dictionary, "略称辞書"),
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Dictionary => "dictionary",
        }
    }
}

impl Rio {
    /// Returns the original custom alias being edited when a Green row is loaded in the editor.
    pub(super) fn editing_custom_alias(&self) -> Option<&str> {
        match &self.loaded_alias_row {
            Some(LoadedAliasRow::Custom(orig)) => Some(orig.as_str()),
            _ => None,
        }
    }

    /// Switches the active sub-tab inside `外部編成`.
    pub(super) fn open_external_sub(&mut self, sub: ExternalSub, cx: &mut Context<Self>) {
        if self.external_sub != sub {
            self.external_sub = sub;
            self.alias_suggest_open = false;
            self.sheet_error = None;
        }
        cx.notify();
    }

    /// Renders the `外部編成` top-level tab (`シート取り込み` | `略称辞書`).
    pub(super) fn external_tab(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let subtabs = widgets::subtabs(
            theme,
            ("external", "外部編成の画面"),
            &ExternalSub::ALL,
            self.external_sub,
            cx.listener(|this, sub: &ExternalSub, _, cx| this.open_external_sub(*sub, cx)),
        );
        let body = match self.external_sub {
            ExternalSub::Import => self.external_import_tab(theme, window, cx),
            ExternalSub::Dictionary => self.external_dictionary_tab(theme, window, cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(subtabs)
            .child(body)
            .into_any_element()
    }

    /// Renders a single-line text input box with right-click paste menu support.
    fn external_input_box(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
        id: &'static str,
        asked: Field,
        input: &Entity<TextInput>,
    ) -> gpui::Stateful<Div> {
        let focused = input.focus_handle(cx).is_focused(window);
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .role(Role::TextInput)
            .aria_label(asked.name())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.asks_field(asked, event.position, window, cx);
                }),
            )
            .h(px(32.))
            .px(SP_2)
            .overflow_hidden()
            .border_1()
            .border_color(if focused { theme.accent } else { theme.border })
            .rounded(RADIUS_SM)
            .bg(theme.surface)
            .text_size(FS_SM)
            .child(input.clone())
    }

    /// Sub-tab 1 (`シート取り込み`): spreadsheet URL sync, unresolved chips, and bias policy.
    fn external_import_tab(
        &mut self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let caption = |label: &'static str| {
            div()
                .text_size(FS_CAPTION)
                .text_color(theme.muted)
                .mb(SP_1)
                .child(text(label))
        };

        let taikoi2t_tip = format!("{}\n押すとブラウザで開きます。", sheet::TAIKOI2T_URL);
        let sheet_intro = div()
            .flex()
            .flex_col()
            .gap(SP_1)
            .mb(SP_3)
            .child(widgets::quiet(
                theme,
                "公開スプレッドシートの対戦結果を取り込み、「対戦」タブの参考候補に使います。「クロコ」「バネル」「水シロコ」「防ホシノ」などの略称は「略称辞書」タブの既定データで自動変換します。",
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .text_size(FS_CAPTION)
                    .text_color(theme.muted)
                    .child(text("略称の規則と CSV 辞書の形式は "))
                    .child(
                        div()
                            .id("sheet-taikoi2t-link")
                            .debug_selector(|| "sheet-taikoi2t-link".to_owned())
                            .role(Role::Link)
                            .aria_label("d371ed/taikoi2t（GitHub リポジトリ）")
                            .tab_index(0)
                            .text_color(theme.muted)
                            .underline()
                            .cursor_pointer()
                            .tooltip(widgets::tooltip(taikoi2t_tip))
                            .on_click(|_, _, cx| cx.open_url(sheet::TAIKOI2T_URL))
                            .child(text("d371ed/taikoi2t")),
                    )
                    .child(text(" の設計を参考にしています。")),
            );

        let typed_url = self.sheet_url_input.read(cx).text().trim().to_owned();
        let sync_blocked = if self.sheet_syncing {
            Some("スプレッドシートを取得しています。")
        } else if typed_url.is_empty() {
            Some("スプレッドシートの URL を入力すると更新できます。")
        } else if sheet::export_url(&typed_url).is_err() {
            Some("URL は http:// か https:// で始まる有効なアドレスを入れます。")
        } else {
            None
        };
        let sync_label = if self.sheet_syncing {
            "更新中…"
        } else {
            "今すぐ更新"
        };
        let sync_primary = sync_blocked.is_none() && !self.update_has_primary();
        let sync_button = widgets::outlined_button(theme, "sheet-sync", sync_label, sync_primary)
            .when_some(sync_blocked, |button, why| {
                button
                    .tab_stop(false)
                    .aria_description(why)
                    .tooltip(widgets::tooltip(why))
                    .text_color(theme.muted)
                    .cursor_default()
            })
            .when(sync_blocked.is_none(), |button| {
                button.on_click(cx.listener(|this, _, _, cx| this.sync_sheet(true, cx)))
            });

        let already_default = typed_url == sheet::DEFAULT_URL
            && self.settings.sheet_url.as_deref() == Some(sheet::DEFAULT_URL)
            && self
                .sheet_report
                .as_ref()
                .is_none_or(|r| r.source_url == sheet::DEFAULT_URL);
        let default_blocked = if self.sheet_syncing {
            Some("スプレッドシートを取得しています。")
        } else if already_default {
            Some("すでに既定のスプレッドシート URL が設定されています。")
        } else {
            None
        };
        let default_button = widgets::outlined_button(theme, "sheet-default", "既定に戻す", false)
            .when_some(default_blocked, |button, why| {
                button
                    .tab_stop(false)
                    .aria_description(why)
                    .tooltip(widgets::tooltip(why))
                    .text_color(theme.muted)
                    .cursor_default()
            })
            .when(default_blocked.is_none(), |button| {
                button.on_click(cx.listener(|this, _, _, cx| this.reset_sheet_url(cx)))
            });

        let clear_blocked = (typed_url.is_empty()
            && self.settings.sheet_url.is_none()
            && self.sheet_report.is_none()
            && !self.sheet_syncing)
            .then_some("スプレッドシートの設定と参考データはすでに空です。");
        let clear_button = widgets::outlined_button(theme, "sheet-clear", "クリア", false)
            .when_some(clear_blocked, |button, why| {
                button
                    .tab_stop(false)
                    .aria_description(why)
                    .tooltip(widgets::tooltip(why))
                    .text_color(theme.muted)
                    .cursor_default()
            })
            .when(clear_blocked.is_none(), |button| {
                button.on_click(cx.listener(|this, _, _, cx| this.clear_sheet_url(cx)))
            });

        let sheet_buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(SP_2)
            .mt(SP_2)
            .mb(SP_2)
            .child(sync_button)
            .child(default_button)
            .child(clear_button);

        let sheet_status = self
            .sheet_syncing
            .then(|| widgets::quiet(theme, "スプレッドシートを取得しています…").mb(SP_2));
        let sheet_error = self
            .sheet_error
            .clone()
            .map(|error| widgets::error(theme, "sheet-error", error));

        let sheet_summary = self.sheet_report.clone().map(|report| {
            let summary = widgets::quiet(theme, crate::view::sheet_summary(&report))
                .font_features(theme::tabular());
            let unresolved =
                (!report.unresolved.is_empty()).then(|| {
                    let shown: Vec<&str> = report
                        .unresolved
                        .iter()
                        .take(30)
                        .map(String::as_str)
                        .collect();
                    let mut line = format!(
                        "未解決の表記（{}種）: {}",
                        report.unresolved.len(),
                        shown.join("、")
                    );
                    if report.unresolved.len() > 30 {
                        line.push_str(&format!(" …ほか {}種", report.unresolved.len() - 30));
                    }
                    let chips =
                        report.unresolved.iter().take(20).cloned().enumerate().map(
                            |(idx, token)| {
                                let label = format!("+ {token}");
                                compact_button(
                            theme,
                            &format!("unresolved-chip-{idx}"),
                            format!("unresolved-chip:{idx}"),
                            &label,
                            false,
                        )
                        .bg(theme.surface)
                        .tooltip(widgets::tooltip(
                            "押すと「略称辞書」タブが開き、対応する生徒を選んで追加できます。",
                        ))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_unresolved_alias(&token, window, cx);
                        }))
                            },
                        );
                    div()
                        .mt(SP_2)
                        .p(SP_2)
                        .border_1()
                        .border_color(theme.border)
                        .rounded(RADIUS_SM)
                        .bg(theme.wash_base)
                        .flex()
                        .flex_col()
                        .gap(SP_1)
                        .child(
                            div()
                                .text_size(FS_CAPTION)
                                .text_color(theme.on_surface)
                                .child(text(line)),
                        )
                        .child(
                            div()
                                .text_size(FS_CAPTION)
                                .text_color(theme.muted)
                                .child(text(
                                    "下のチップを押すと「略称辞書」タブで生徒を割り当てられます:",
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(SP_1)
                                .children(chips),
                        )
                });
            div()
                .id("sheet-report")
                .debug_selector(|| "sheet-report".to_owned())
                .mb(SP_4)
                .child(summary)
                .children(unresolved)
        });

        let bias_choices: Vec<_> = SheetBiasPolicy::ALL
            .into_iter()
            .map(|(policy, label)| {
                widgets::choice(
                    theme,
                    &format!("sheet-bias-{}", policy.to_u8()),
                    label,
                    self.settings.sheet_bias == policy,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_sheet_bias(policy, cx)))
            })
            .collect();

        let merged = sheet::merge_alias_table(&self.default_aliases, &self.custom_aliases);
        let default_count = merged
            .iter()
            .filter(|r| r.kind == AliasRowKind::Default)
            .count();
        let added_count = merged.iter().filter(|r| r.kind.is_custom()).count();
        let dict_summary =
            format!("既定（青） {default_count}件・追加（緑） {added_count}件を収録しています。");

        let url_box = self.external_input_box(
            theme,
            window,
            cx,
            "sheet-url",
            Field::SheetUrl,
            &self.sheet_url_input,
        );

        scroll("external-import", &self.external_import_scroll)
            .pb(px(56.))
            .child(group(theme, "公開スプレッドシートの取り込み", None))
            .child(sheet_intro)
            .child(caption(
                "スプレッドシートの URL（Google スプレッドシートまたは CSV）",
            ))
            .child(url_box)
            .child(sheet_buttons)
            .children(sheet_status)
            .children(sheet_error)
            .children(sheet_summary)
            .child(group(theme, "集計の扱い", None))
            .child(caption(
                "勝ち報告のみの参考データ（シートの「統計」オフ）の扱い",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(2.))
                    .mb(SP_4)
                    .children(bias_choices),
            )
            .child(group(theme, "生徒の略称辞書", None))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(SP_2)
                    .mb(SP_4)
                    .child(widgets::quiet(theme, dict_summary).font_features(theme::tabular()))
                    .child(
                        widgets::outlined_button(
                            theme,
                            "open-alias-dictionary",
                            "略称辞書を開く",
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_external_sub(ExternalSub::Dictionary, cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    /// Sub-tab 2 (`略称辞書`): in-app 2D CSV table editor showing Default (Blue) and Added (Green) rows.
    fn external_dictionary_tab(
        &mut self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let students = crate::cached_students();
        let typed_token = self.alias_token_input.read(cx).text().to_owned();
        let typed_target = self.alias_target_input.read(cx).text().to_owned();
        let loaded_row = self.loaded_alias_row.clone();
        let editing_orig = self.editing_custom_alias().map(str::to_owned);

        let edit_check = sheet::validate_alias_edit(
            &typed_token,
            &typed_target,
            editing_orig.as_deref(),
            students,
            &self.default_aliases,
            &self.custom_aliases,
        );
        let save_label = match &edit_check {
            Ok((_, action)) => action.button_label(),
            Err(_) if editing_orig.is_some() => "更新",
            Err(_) => "追加",
        };
        let add_blocked = edit_check.err();
        let save_primary = add_blocked.is_none() && !self.update_has_primary();
        let add_btn = widgets::outlined_button(theme, "alias-add", save_label, save_primary)
            .when_some(add_blocked, |btn, why| {
                btn.tab_stop(false)
                    .aria_description(why)
                    .tooltip(widgets::tooltip(why))
                    .text_color(theme.muted)
                    .cursor_default()
            })
            .when(add_blocked.is_none(), |btn| {
                btn.on_click(cx.listener(|this, _, _, cx| this.save_alias_draft(cx)))
            });

        let token_col = div()
            .w(px(128.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(FS_CAPTION)
                    .text_color(theme.muted)
                    .whitespace_nowrap()
                    .child(text("略称")),
            )
            .child(self.external_input_box(
                theme,
                window,
                cx,
                "alias-token-input",
                Field::AliasToken,
                &self.alias_token_input,
            ));
        let target_col = div()
            .flex_1()
            .min_w(px(124.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(FS_CAPTION)
                    .text_color(theme.muted)
                    .whitespace_nowrap()
                    .child(text("生徒の正式名称")),
            )
            .child(self.external_input_box(
                theme,
                window,
                cx,
                "alias-target-input",
                Field::AliasTarget,
                &self.alias_target_input,
            ));

        let add_row = div()
            .flex()
            .flex_none()
            .items_end()
            .gap(SP_2)
            .child(token_col)
            .child(
                div()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .text_size(FS_SM)
                    .text_color(theme.muted)
                    .child(text("→")),
            )
            .child(target_col)
            .child(div().h(px(32.)).flex().items_center().child(add_btn))
            .when(loaded_row.is_some(), |row| {
                row.child(
                    div().h(px(32.)).flex().items_center().child(
                        widgets::outlined_button(theme, "alias-edit-cancel", "やめる", false)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_alias_edit(cx))),
                    ),
                )
            });

        let target_check =
            sheet::validate_alias_draft("仮", &typed_target, students, &self.custom_aliases);
        let suggestions = if typed_target.trim().is_empty() {
            Vec::new()
        } else {
            sheet::suggest_alias_targets(&typed_target, students, 8)
        };

        // Fixed-height 20px status slot: keeps `toolbar` and `table_box` at a constant vertical
        // coordinate regardless of focus, typing, or loaded row state (`DESIGN.md`).
        let status_content: Option<(gpui::Hsla, String)> = match loaded_row.as_ref() {
            Some(LoadedAliasRow::Custom(orig))
                if typed_token.trim() == orig && target_check.is_ok() =>
            {
                Some((
                    theme.ok,
                    format!("編集中: 「{orig}」を変更しています（Esc または「やめる」で解除）"),
                ))
            }
            Some(LoadedAliasRow::Default(orig))
                if typed_token.trim() == orig && edit_check.is_err() && target_check.is_ok() =>
            {
                Some((
                    theme.accent,
                    format!(
                        "既定「{orig}」を参照中: 略称を変えると新規「追加」、生徒を変えると「上書き」"
                    ),
                ))
            }
            _ if !typed_target.trim().is_empty() => match (&target_check, suggestions.is_empty()) {
                (Ok(student), _) => Some((
                    theme.ok,
                    format!("対象生徒: {}", sheet::student_display_label(student)),
                )),
                (Err(_), false) => Some((
                    theme.muted,
                    "候補を押すと正式名称を入力できます:".to_owned(),
                )),
                (Err(reason), true) => Some((theme.muted, (*reason).to_owned())),
            },
            Some(LoadedAliasRow::Custom(orig)) => Some((
                theme.ok,
                format!("編集中: 「{orig}」を変更しています（Esc または「やめる」で解除）"),
            )),
            Some(LoadedAliasRow::Default(orig)) => Some((
                theme.accent,
                format!(
                    "既定「{orig}」を参照中: 略称を変えると新規「追加」、生徒を変えると「上書き」"
                ),
            )),
            None => None,
        };
        let status_slot = div()
            .flex_none()
            .h(px(20.))
            .mt(px(2.))
            .flex()
            .items_center()
            .overflow_hidden()
            .when_some(status_content, |slot, (color, message)| {
                slot.child(
                    div()
                        .truncate()
                        .text_size(FS_CAPTION)
                        .text_color(color)
                        .child(text(message)),
                )
            });

        // Floating autocomplete dropdown: rendered via `deferred` inside a 0-height relative anchor
        // so suggestion chips overlay the content below without shifting layout (`DESIGN.md`).
        let hover_wash = theme.wash_base;
        let focus_ring = theme.muted;
        let show_popup = self.alias_suggest_open
            && !suggestions.is_empty()
            && (target_check.is_err() || suggestions.len() > 1);
        let suggest_overlay = show_popup.then(|| {
            let items = suggestions.into_iter().map(|student| {
                let id = student.id;
                let label = sheet::student_display_label(student);
                let fill_name = label.clone();
                let selector = format!("alias-suggest:{id}");
                div()
                    .id(SharedString::from(format!("alias-suggest-{id}")))
                    .debug_selector(move || selector.clone())
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .tab_index(0)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(SP_1)
                    .px(SP_2)
                    .py(px(2.))
                    .border_1()
                    .border_color(theme.border)
                    .rounded(RADIUS_SM)
                    .bg(theme.surface)
                    .text_size(FS_CAPTION)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_wash))
                    .focus_visible(move |s| s.border_color(focus_ring))
                    .child(
                        div()
                            .size(px(18.))
                            .rounded(px(3.))
                            .overflow_hidden()
                            .child(icons::student(id, px(18.))),
                    )
                    .child(text(label))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_alias_target_student(&fill_name, window, cx);
                    }))
            });
            let popup = div()
                .id("alias-suggest-popup")
                .debug_selector(|| "alias-suggest-popup".to_owned())
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.alias_suggest_open = false;
                    cx.notify();
                }))
                .absolute()
                .top(px(2.))
                .left(px(0.))
                .right(px(0.))
                .p(SP_2)
                .border_1()
                .border_color(theme.border)
                .rounded(RADIUS_SM)
                .bg(theme.surface)
                .flex()
                .flex_wrap()
                .items_center()
                .gap(SP_1)
                .children(items);
            div()
                .flex_none()
                .w_full()
                .h(px(0.))
                .relative()
                .child(deferred(popup).with_priority(1))
        });

        // Filter & CSV import bar above the 2D table.
        let filter_focused = self.alias_filter_input.focus_handle(cx).is_focused(window);
        let filter_box = div()
            .id("alias-filter-input")
            .debug_selector(|| "alias-filter-input".to_owned())
            .role(Role::TextInput)
            .aria_label(Field::AliasFilter.name())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.asks_field(Field::AliasFilter, event.position, window, cx);
                }),
            )
            .flex_1()
            .min_w(px(124.))
            .h(px(30.))
            .px(SP_2)
            .overflow_hidden()
            .border_1()
            .border_color(if filter_focused {
                theme.accent
            } else {
                theme.border
            })
            .rounded(RADIUS_SM)
            .bg(theme.surface)
            .text_size(FS_SM)
            .child(self.alias_filter_input.clone());

        let filter_bar = self.alias_filter_bar(theme, cx);
        let import_btn = widgets::outlined_button(theme, "sheet-alias-browse", "CSV読込…", false)
            .tooltip(widgets::tooltip(
                "お手元の UTF-8 CSV（正式名,略称）を読み込み、追加分（緑背景）として表へ取り込みます。",
            ))
            .on_click(cx.listener(|this, _, _, cx| this.browse_sheet_alias_csv(cx)));

        let toolbar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(SP_2)
            .mt(SP_1)
            .mb(SP_2)
            .child(filter_box)
            .child(filter_bar)
            .child(import_btn);

        let sheet_error = self
            .sheet_error
            .clone()
            .map(|error| widgets::error(theme, "sheet-error", error));

        // Build filtered 2D table rows (`Rc<Vec<MergedAliasRow>>` for virtualized `uniform_list`).
        let merged = sheet::merge_alias_table(&self.default_aliases, &self.custom_aliases);
        let filter_query = self.alias_filter_input.read(cx).text().to_owned();
        let filtered: Rc<Vec<MergedAliasRow>> = Rc::new(
            sheet::filter_alias_rows(&merged, self.alias_table_filter, &filter_query, students)
                .into_iter()
                .cloned()
                .collect(),
        );
        let row_count = filtered.len();

        let table_header = div()
            .flex()
            .flex_none()
            .w_full()
            .h(px(30.))
            .items_center()
            .bg(theme.wash_base)
            .border_b_1()
            .border_color(theme.border)
            .text_size(FS_CAPTION)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted)
            .child(div().w(px(54.)).flex_none().px(SP_2).child(text("区分")))
            .child(
                div()
                    .w(px(120.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .px(SP_2)
                    .border_l_1()
                    .border_color(theme.border)
                    .child(text("略称")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(SP_2)
                    .border_l_1()
                    .border_color(theme.border)
                    .child(text("生徒（正式名称）"))
                    .child(text(format!("{row_count}件")).font_features(theme::tabular())),
            )
            .child(
                div()
                    .w(px(106.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .px(SP_2)
                    .border_l_1()
                    .border_color(theme.border)
                    .child(text("操作")),
            );

        let table_body: AnyElement = if row_count == 0 {
            div()
                .p(SP_3)
                .child(widgets::empty(
                    theme,
                    "alias-table",
                    "条件に一致する略称はありません。",
                ))
                .into_any_element()
        } else {
            let rows_rc = Rc::clone(&filtered);
            let rio_weak = cx.weak_entity();
            gpui::uniform_list("alias-table", row_count, move |range, _, cx| {
                let theme = Theme::get(cx);
                range
                    .map(|at| render_alias_table_row(&theme, at, &rows_rc[at], rio_weak.clone()))
                    .collect()
            })
            .track_scroll(&self.alias_table_scroll)
            .flex_1()
            .min_h_0()
            .into_any_element()
        };

        let table_box = div()
            .id("alias-table-box")
            .debug_selector(|| "alias-table-box".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .mb(SP_3)
            .border_1()
            .border_color(theme.border)
            .rounded(RADIUS_SM)
            .overflow_hidden()
            .child(table_header)
            .child(table_body);

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(add_row)
            .child(status_slot)
            .children(suggest_overlay)
            .child(toolbar)
            .children(sheet_error)
            .child(table_box)
            .into_any_element()
    }

    /// Constant-width segmented radio bar filtering the 2D table while doubling as its Blue/Green legend.
    fn alias_filter_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let choices = [
            (AliasTableFilter::All, "all", "すべて"),
            (AliasTableFilter::Added, "added", "追加（緑）"),
            (AliasTableFilter::Default, "default", "既定（青）"),
        ];
        let focus_border = theme.muted;
        let items = choices.into_iter().map(|(mode, key, label)| {
            let selected = self.alias_table_filter == mode;
            let selector = if selected {
                format!("alias-filter-selected:{key}")
            } else {
                format!("alias-filter:{key}")
            };
            div()
                .id(SharedString::from(format!("alias-filter-{key}")))
                .debug_selector(move || selector.clone())
                .role(Role::RadioButton)
                .aria_label(label)
                .aria_toggled(if selected {
                    gpui::Toggled::True
                } else {
                    gpui::Toggled::False
                })
                .tab_index(0)
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .px(SP_2)
                .py(px(2.))
                .rounded(RADIUS_SM)
                .border_1()
                .border_color(if selected {
                    theme.border
                } else {
                    gpui::transparent_black()
                })
                .bg(match (selected, mode) {
                    (true, AliasTableFilter::Added) => theme.alias_added_bg,
                    (true, AliasTableFilter::Default) => theme.alias_default_bg,
                    (true, AliasTableFilter::All) => theme.surface,
                    (false, _) => gpui::transparent_black(),
                })
                .text_size(FS_CAPTION)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if selected {
                    theme.on_surface
                } else {
                    theme.muted
                })
                .cursor_pointer()
                .focus_visible(move |s| s.border_color(focus_border))
                .child(
                    div()
                        .w(px(12.))
                        .flex_none()
                        .when(!selected, gpui::Styled::invisible)
                        .child("✓"),
                )
                .child(text(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.alias_table_filter = mode;
                    this.alias_table_scroll
                        .scroll_to_item(0, gpui::ScrollStrategy::Top);
                    cx.notify();
                }))
        });

        div()
            .id("alias-filter-bar")
            .role(Role::RadioGroup)
            .aria_label("略称辞書の表示切り替え")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .rounded(RADIUS_SM)
            .bg(theme.wash_base)
            .border_1()
            .border_color(theme.border)
            .children(items)
    }

    /// Opens `略称辞書`, pre-fills an unresolved spreadsheet token into `略称`, and focuses the
    /// formal student search box so the user can assign it in one step.
    pub(super) fn pick_unresolved_alias(
        &mut self,
        token: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.external_sub = ExternalSub::Dictionary;
        self.loaded_alias_row = None;
        self.alias_suggest_open = false;
        self.sheet_error = None;
        self.alias_token_input
            .update(cx, |input, cx| input.set_text(token, cx));
        self.alias_target_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.alias_target_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Fills the student formal-name field from a clicked student suggestion chip.
    pub(super) fn pick_alias_target_student(
        &mut self,
        formal_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.alias_target_input
            .update(cx, |input, cx| input.set_text(formal_name, cx));
        self.alias_suggest_open = false;
        self.alias_target_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Loads a 2D table row into the top editor bar for modifying or overriding.
    pub(super) fn begin_edit_alias_row(
        &mut self,
        row: &MergedAliasRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loaded_alias_row = Some(if row.kind.is_custom() {
            LoadedAliasRow::Custom(row.alias.clone())
        } else {
            LoadedAliasRow::Default(row.alias.clone())
        });
        self.alias_token_input
            .update(cx, |input, cx| input.set_text(&row.alias, cx));
        self.alias_target_input
            .update(cx, |input, cx| input.set_text(&row.student_label, cx));
        self.alias_suggest_open = false;
        if row.kind.is_custom() {
            self.alias_target_input.focus_handle(cx).focus(window, cx);
        } else {
            self.alias_token_input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Cancels editing/loading a table row and clears the draft inputs.
    pub(super) fn cancel_alias_edit(&mut self, cx: &mut Context<Self>) {
        self.loaded_alias_row = None;
        self.alias_token_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.alias_target_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.alias_suggest_open = false;
        cx.notify();
    }

    /// Adds, updates, or overrides a row in Rio's local `aliases.csv` and immediately re-imports
    /// the configured spreadsheet if present.
    pub(super) fn save_alias_draft(&mut self, cx: &mut Context<Self>) {
        let students = crate::cached_students();
        let alias = self.alias_token_input.read(cx).text().trim().to_owned();
        let target = self.alias_target_input.read(cx).text().trim().to_owned();
        let editing_orig = self.editing_custom_alias().map(str::to_owned);
        let Ok((student, action)) = sheet::validate_alias_edit(
            &alias,
            &target,
            editing_orig.as_deref(),
            students,
            &self.default_aliases,
            &self.custom_aliases,
        ) else {
            return;
        };

        sheet::apply_alias_edit(
            &mut self.custom_aliases,
            editing_orig.as_deref(),
            &alias,
            student,
        );
        if let Err(error) =
            sheet::save_custom_aliases(&self.core.places.aliases_csv(), &self.custom_aliases)
        {
            self.sheet_error = Some(error);
            cx.notify();
            return;
        }
        self.loaded_alias_row = None;
        self.alias_token_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.alias_target_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.alias_suggest_open = false;
        if self.alias_table_filter == AliasTableFilter::Default {
            self.alias_table_filter = AliasTableFilter::All;
        }
        self.alias_table_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);

        let verb = match action {
            AliasEditAction::Add => "追加",
            AliasEditAction::Update => "更新",
            AliasEditAction::OverrideDefault => "上書き",
        };
        let fallback = format!("略称「{alias}」を{verb}しました");
        let synced_msg = format!("略称「{alias}」を{verb}して反映しました");
        self.resync_after_alias_change(&fallback, &synced_msg, cx);
    }

    /// Deletes a custom (Green) nickname row from `aliases.csv`, offering an 8-second `元に戻す`
    /// toast and immediately re-importing the cached spreadsheet.
    pub(super) fn delete_custom_alias(&mut self, alias: &str, cx: &mut Context<Self>) {
        let Some(removed) = self
            .custom_aliases
            .iter()
            .find(|e| e.alias == alias)
            .cloned()
        else {
            return;
        };
        if !sheet::remove_custom_alias(&mut self.custom_aliases, alias) {
            return;
        }
        if let Err(error) =
            sheet::save_custom_aliases(&self.core.places.aliases_csv(), &self.custom_aliases)
        {
            self.sheet_error = Some(error);
            cx.notify();
            return;
        }
        if self.editing_custom_alias() == Some(alias) {
            self.cancel_alias_edit(cx);
        }
        let msg = format!("略称「{alias}」を削除しました");
        let _ = self.reimport_after_alias_quiet();
        self.notify_toast(Some(&msg), Some(ALIAS_UNDO_STAYS), cx);
        self.undo = Some(UndoItem::Alias(removed));
    }

    /// Restores a deleted `CustomAlias` when the user presses `元に戻す` on the undo toast.
    pub(super) fn restore_deleted_alias(&mut self, entry: CustomAlias, cx: &mut Context<Self>) {
        let Some(student) = crate::cached_students()
            .iter()
            .find(|s| s.id == entry.student_id)
        else {
            return;
        };
        sheet::apply_alias_edit(&mut self.custom_aliases, None, &entry.alias, student);
        if let Err(error) =
            sheet::save_custom_aliases(&self.core.places.aliases_csv(), &self.custom_aliases)
        {
            self.sheet_error = Some(error);
            cx.notify();
            return;
        }
        let fallback = format!("略称「{}」を元に戻しました", entry.alias);
        let synced = format!("略称「{}」を元に戻して反映しました", entry.alias);
        self.resync_after_alias_change(&fallback, &synced, cx);
    }

    /// Opens the native file chooser to import an external UTF-8 CSV (`正式名,略称`) directly
    /// into Rio's Green (`追加`) rows, saving `aliases.csv` and immediately re-importing.
    pub(super) fn browse_sheet_alias_csv(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.import_external_alias_file(&chosen, cx);
            });
        })
        .detach();
    }

    /// Reads `path` as UTF-8 `正式名,略称` CSV and merges any new/overridden entries into
    /// `custom_aliases` (`aliases.csv`), displaying them in Green in the 2D table.
    pub(super) fn import_external_alias_file(
        &mut self,
        path: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(error) => {
                self.sheet_error = Some(format!(
                    "CSV ファイルを読めませんでした ({}): {error}",
                    path.display()
                ));
                cx.notify();
                return;
            }
        };
        let (valid_rows, added) = sheet::import_alias_csv_into_custom(
            &text,
            crate::cached_students(),
            &self.default_aliases,
            &mut self.custom_aliases,
        );
        if valid_rows == 0 {
            self.sheet_error = Some(
                "有効な「正式名,略称」の行が見つかりませんでした。UTF-8 の CSV（1列目: 生徒の正式名称、2列目: 略称）か確認してください。"
                    .to_owned(),
            );
            cx.notify();
            return;
        }
        if added == 0 {
            self.sheet_error = None;
            self.notify_toast(
                Some("すべての項目が登録済みのため、新規追加はありませんでした"),
                Some(TOAST_STAYS),
                cx,
            );
            return;
        }
        if let Err(error) =
            sheet::save_custom_aliases(&self.core.places.aliases_csv(), &self.custom_aliases)
        {
            self.sheet_error = Some(error);
            cx.notify();
            return;
        }
        self.sheet_error = None;
        self.alias_table_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        let fallback = format!("CSV から {added}件の略称を取り込みました");
        let synced = format!("CSV から {added}件の略称を取り込んで反映しました");
        self.resync_after_alias_change(&fallback, &synced, cx);
    }

    /// Re-imports the cached spreadsheet silently (used before showing the undo toast on delete).
    fn reimport_after_alias_quiet(&mut self) -> Result<(), String> {
        let Some(url) = self
            .settings
            .sheet_url
            .clone()
            .filter(|u| sheet::export_url(u).is_ok())
        else {
            return Ok(());
        };
        if self.sheet_syncing {
            self.pending_alias_resync = Some("略称の変更を反映しました".to_owned());
            return Ok(());
        }
        if let Some(outcome) = self.core.reimport_cached_sheet(&url, None) {
            match outcome {
                Ok(report) => {
                    self.sheet_error = None;
                    self.sheet_report = Some(report);
                }
                Err(err) => {
                    self.sheet_error = Some(err.clone());
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    /// Re-runs spreadsheet import if a valid URL is configured (using the in-memory CSV cache
    /// when available, or queueing behind an in-flight download), or shows `saved_toast` directly.
    pub(super) fn resync_after_alias_change(
        &mut self,
        saved_toast: &str,
        synced_toast: &str,
        cx: &mut Context<Self>,
    ) {
        let valid_url = self
            .settings
            .sheet_url
            .clone()
            .filter(|url| sheet::export_url(url).is_ok());
        let Some(url) = valid_url else {
            self.notify_toast(Some(saved_toast), Some(TOAST_STAYS), cx);
            return;
        };
        if self.sheet_syncing {
            self.pending_alias_resync = Some(synced_toast.to_owned());
            cx.notify();
            return;
        }
        if let Some(outcome) = self.core.reimport_cached_sheet(&url, None) {
            match outcome {
                Ok(report) => {
                    self.sheet_error = None;
                    self.sheet_report = Some(report.clone());
                    let message = format!("{synced_toast}（保存 {}件）", report.total);
                    self.notify_toast(Some(&message), Some(TOAST_STAYS), cx);
                }
                Err(error) => {
                    self.sheet_error = Some(error);
                    cx.notify();
                }
            }
            return;
        }
        self.sync_sheet_with_toast(false, Some(synced_toast.to_owned()), cx);
    }

    /// Restores the default spreadsheet URL and immediately syncs it so SQLite and `sheet_report`
    /// stay consistent with the displayed URL.
    pub(super) fn reset_sheet_url(&mut self, cx: &mut Context<Self>) {
        self.sheet_sync_gen = self.sheet_sync_gen.wrapping_add(1);
        self.sheet_syncing = false;
        self.pending_alias_resync = None;
        self.sheet_url_input
            .update(cx, |input, cx| input.set_text(sheet::DEFAULT_URL, cx));
        self.settings.sheet_url = Some(sheet::DEFAULT_URL.to_owned());
        self.sheet_error = None;
        if self
            .sheet_report
            .as_ref()
            .is_some_and(|r| r.source_url != sheet::DEFAULT_URL)
        {
            self.sheet_report = None;
        }
        self.keep_settings();
        self.sync_sheet_with_toast(
            false,
            Some("スプレッドシートを既定に戻して更新しました".to_owned()),
            cx,
        );
    }

    /// Clears the spreadsheet URL, cancels any in-flight sync so stale fetches cannot resurrect
    /// cleared data, and removes imported spreadsheet reference rows.
    pub(super) fn clear_sheet_url(&mut self, cx: &mut Context<Self>) {
        self.sheet_sync_gen = self.sheet_sync_gen.wrapping_add(1);
        self.sheet_syncing = false;
        self.pending_alias_resync = None;
        self.sheet_url_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.settings.sheet_url = None;
        self.sheet_report = None;
        self.sheet_error = None;
        self.keep_settings();
        match self.core.clear_sheet_data() {
            Ok(()) => self.notify_toast(
                Some("スプレッドシートの設定と参考データをクリアしました"),
                Some(TOAST_STAYS),
                cx,
            ),
            Err(error) => {
                self.sheet_error = Some(error);
                cx.notify();
            }
        }
    }

    /// Updates how `統計 = FALSE` spreadsheet rows are treated and refreshes live counsel.
    pub(super) fn set_sheet_bias(&mut self, policy: SheetBiasPolicy, cx: &mut Context<Self>) {
        self.settings.sheet_bias = policy;
        self.keep_settings();
        self.not_kept = self.core.set_sheet_bias(policy).err();
        cx.notify();
    }

    /// Starts an asynchronous spreadsheet fetch and import without blocking the UI thread.
    pub(super) fn sync_sheet(&mut self, manual: bool, cx: &mut Context<Self>) {
        self.sync_sheet_with_toast(manual, None, cx);
    }

    pub(super) fn sync_sheet_with_toast(
        &mut self,
        manual: bool,
        custom_done_toast: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.sheet_syncing {
            return;
        }
        if manual {
            let typed_url = self.sheet_url_input.read(cx).text().trim().to_owned();
            if typed_url.is_empty() {
                self.sheet_error = Some("スプレッドシートの URL が空です。".to_owned());
                cx.notify();
                return;
            }
            if let Err(error) = sheet::export_url(&typed_url) {
                self.sheet_error = Some(error);
                cx.notify();
                return;
            }
            self.settings.sheet_url = Some(typed_url);
            self.keep_settings();
        }
        let Some(url) = self.settings.sheet_url.clone() else {
            return;
        };
        self.sheet_sync_gen = self.sheet_sync_gen.wrapping_add(1);
        let my_gen = self.sheet_sync_gen;
        self.sheet_syncing = true;
        self.sheet_error = None;
        if manual || custom_done_toast.is_some() {
            self.notify_toast(Some("スプレッドシートを更新しています…"), None, cx);
        } else {
            cx.notify();
        }
        let fetch = self.sheet_fetcher.fetch;
        let url_for_fetch = url.clone();
        let fetched = cx
            .background_executor()
            .spawn(async move { fetch(&url_for_fetch) });
        cx.spawn(async move |this, cx| {
            let csv_res = fetched.await;
            let _ = this.update(cx, |this, cx| {
                // Ignore stale downloads cancelled by `クリア` or superseded by `既定に戻す`.
                if this.sheet_sync_gen != my_gen {
                    return;
                }
                this.sheet_syncing = false;
                let outcome = csv_res.and_then(|csv| this.core.import_sheet_csv(&url, &csv, None));
                match outcome {
                    Ok(report) => {
                        this.sheet_error = None;
                        this.sheet_report = Some(report.clone());
                        if let Some(custom) = custom_done_toast {
                            let message = format!("{custom}（保存 {}件）", report.total);
                            this.notify_toast(Some(&message), Some(TOAST_STAYS), cx);
                        } else if manual {
                            let message = format!(
                                "スプレッドシートを更新しました（保存 {}件・新規 {}件）",
                                report.total, report.imported
                            );
                            this.notify_toast(Some(&message), Some(TOAST_STAYS), cx);
                        }
                    }
                    Err(error) => {
                        if manual || custom_done_toast.is_some() {
                            this.notify_toast(None, None, cx);
                        }
                        this.sheet_error = Some(error);
                    }
                }
                if let Some(queued) = this.pending_alias_resync.take() {
                    this.resync_after_alias_change(&queued, &queued, cx);
                    return;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Triggers a startup background sync when a spreadsheet URL is configured and either
    /// has never been synced, changed URL, or exceeded `AUTO_SYNC_INTERVAL_SECS`.
    pub(crate) fn maybe_auto_sync(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.settings.sheet_url.as_deref() else {
            return;
        };
        let needs_sync = match &self.sheet_report {
            None => true,
            Some(report) => {
                report.source_url != url
                    || watch::clock().saturating_sub(report.synced_at_epoch)
                        >= sheet::AUTO_SYNC_INTERVAL_SECS
            }
        };
        if needs_sync {
            self.sync_sheet(false, cx);
        }
    }
}

/// Renders one row of the virtualized 2D CSV nickname dictionary table (`36px` tall).
fn render_alias_table_row(
    theme: &Theme,
    at: usize,
    row: &MergedAliasRow,
    rio: gpui::WeakEntity<Rio>,
) -> gpui::Stateful<Div> {
    let is_custom = row.kind.is_custom();
    let row_bg = if is_custom {
        theme.alias_added_bg
    } else {
        theme.alias_default_bg
    };
    let badge_color = if is_custom { theme.ok } else { theme.accent };
    let row_sel = format!("alias-row:{at}");
    let row_clone = row.clone();
    let rio_edit = rio.clone();
    let edit_btn = compact_button(
        theme,
        &format!("alias-row-edit-{at}"),
        format!("alias-row-edit:{at}"),
        "編集",
        false,
    )
    .bg(theme.surface)
    .tooltip(widgets::tooltip(if is_custom {
        "上の入力欄へ読み込み、略称や対応する生徒を変更します。"
    } else {
        "上の入力欄へ読み込み、別の略称を追加したり対応する生徒を上書きできます。"
    }))
    .on_click(move |_, window, cx| {
        let _ = rio_edit.update(cx, |this, cx| {
            this.begin_edit_alias_row(&row_clone, window, cx);
        });
    });

    let del_btn = is_custom.then(|| {
        let alias_to_del = row.alias.clone();
        compact_button(
            theme,
            &format!("alias-row-del-{at}"),
            format!("alias-row-del:{at}"),
            "削除",
            false,
        )
        .bg(theme.surface)
        .on_click(move |_, _, cx| {
            let _ = rio.update(cx, |this, cx| {
                this.delete_custom_alias(&alias_to_del, cx);
            });
        })
    });

    div()
        .id(SharedString::from(format!("alias-row-{at}")))
        .debug_selector(move || row_sel.clone())
        .w_full()
        .h(px(36.))
        .flex()
        .items_center()
        .bg(row_bg)
        .border_b_1()
        .border_color(theme.border)
        .text_size(FS_SM)
        .child(
            div()
                .w(px(54.))
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .px(SP_2)
                .text_size(FS_CAPTION)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(badge_color)
                .child(text(row.kind.label())),
        )
        .child(
            div()
                .w(px(120.))
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .px(SP_2)
                .border_l_1()
                .border_color(theme.border)
                .overflow_hidden()
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text(row.alias.clone())),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .gap(SP_2)
                .px(SP_2)
                .border_l_1()
                .border_color(theme.border)
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .size(px(22.))
                        .rounded(px(4.))
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.surface)
                        .child(icons::student(row.student_id, px(22.))),
                )
                .child(div().truncate().child(text(row.student_label.clone()))),
        )
        .child(
            div()
                .w(px(106.))
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .justify_end()
                .gap(SP_1)
                .px(SP_2)
                .border_l_1()
                .border_color(theme.border)
                .child(edit_btn)
                .children(del_btn),
        )
}
