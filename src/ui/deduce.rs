//! UI components and actions for anonymous player deduction hints, reversible user memos,
//! and tentative player links across the Match tab, Battle History, and Ranking list.
//!
//! All speculative results are explicitly labelled `推定`, use outlined controls with neutral
//! surfaces per `DESIGN.md`, and persist strictly to `deduction_notes` / `tentative_links`.

use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, Context, Div, Focusable as _, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, RenderImage, Role, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, img,
    prelude::FluentBuilder as _, px,
};

use super::{
    Field, HistorySub, Rio, Shown, TOAST_STAYS, group, plate_picture,
    theme::{self, FS_CAPTION, FS_SM, RADIUS_SM, SP_1, SP_2, SP_4, Theme},
    widgets::{self, text},
};
use crate::{
    deduce::{
        self, BattleDeduction, BattleSide, OpponentDeduction, RankingCandidate, TargetKey,
        TimedBattle,
    },
    history::Plate,
    store::RankingPlayer,
};

/// Side of a compact profile icon thumbnail shown beside a named candidate or tentative link.
pub(super) const MINI_AVATAR: Pixels = px(18.);

/// Which kind of annotation editor is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditorMode {
    Note,
    Link,
}

/// Active inline editor panel docked above History Records or Ranking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DeductionEditor {
    pub(super) target: TargetKey,
    pub(super) label: String,
    pub(super) allow_link: bool,
    pub(super) mode: EditorMode,
    pub(super) owner: HistorySub,
}

/// Compact outlined badge marking speculative (`推定`) information without accent fill.
pub(super) fn speculative_badge(theme: &Theme, label: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .px(SP_1)
        .py(px(1.))
        .border_1()
        .border_color(theme.border)
        .rounded(RADIUS_SM)
        .bg(theme.surface)
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted)
        .whitespace_nowrap()
        .child(text(label))
}

/// Compact outlined action button for dense history / ranking rows (never filled).
pub(super) fn compact_button(
    theme: &Theme,
    id: &str,
    selector: String,
    label: &str,
    primary: bool,
) -> Stateful<Div> {
    let (border, color) = if primary {
        (theme.accent, theme.accent)
    } else {
        (theme.border, theme.on_surface)
    };
    let focused = if primary { theme.accent } else { theme.muted };
    div()
        .id(SharedString::from(id.to_owned()))
        .debug_selector(move || selector.clone())
        .role(Role::Button)
        .aria_label(label.to_owned())
        .tab_index(0)
        .flex_none()
        .px(SP_2)
        .py(px(1.))
        .border_1()
        .border_color(border)
        .rounded(RADIUS_SM)
        .text_size(px(11.))
        .text_color(color)
        .whitespace_nowrap()
        .cursor_pointer()
        .focus_visible(move |s| s.border_color(focused))
        .child(text(label.to_owned()))
}

/// Renders a known `RankingPlayer` inline with their optional mini profile icon thumbnail.
pub(super) fn inline_player(
    theme: &Theme,
    shown: &Shown,
    avatar: Option<Arc<RenderImage>>,
    avatar_selector: Option<String>,
) -> Div {
    let thumb = avatar.map(|image| {
        div()
            .when_some(avatar_selector, |el, sel| {
                el.debug_selector(move || sel.clone())
            })
            .flex_none()
            .size(MINI_AVATAR)
            .rounded(px(4.))
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .child(img(image).size(MINI_AVATAR))
    });
    let name: AnyElement = match shown {
        Shown::Anonymous => div()
            .text_color(theme.muted)
            .child(text("匿名"))
            .into_any_element(),
        Shown::Named(name) => div()
            .truncate()
            .text_color(theme.on_surface)
            .child(text(name.clone()))
            .into_any_element(),
        Shown::Drawn(picture, wide, id) => {
            plate_picture(picture.clone(), *wide, &format!("プレイヤー#{id}"))
        }
    };
    div()
        .flex()
        .items_center()
        .gap(SP_1)
        .min_w_0()
        .children(thumb)
        .child(name)
}

/// Formats a compact summary of a battle's top front-matching ranking candidate.
pub(super) fn candidate_brief(cand: &RankingCandidate) -> String {
    let who = match (&cand.player, &cand.tentative_link) {
        (Some(RankingPlayer { name: Some(n), .. }), _) => n.clone(),
        (Some(RankingPlayer { id, .. }), _) => format!("プレイヤー#{id}"),
        (None, Some(RankingPlayer { name: Some(n), .. })) => format!("匿名(仮:{n})"),
        (None, Some(RankingPlayer { id, .. })) => format!("匿名(仮:#{id})"),
        (None, None) => "匿名".to_owned(),
    };
    let stars = deduce::format_exposed_stars(cand.d1, cand.sp1, cand.sp2);
    format!("{}位 {who}・{stars}", cand.rank)
}

impl Rio {
    /// Reloads SQLite-backed deduction data (previous ranking, timed battles, annotations,
    /// known players) and recomputes cached Match and History hints.
    pub(super) fn reload_deduction(&mut self, cx: &mut Context<Self>) {
        match self.core.deduction_data() {
            Ok(data) => {
                self.deduction = data;
                self.recompute_deduction();
            }
            Err(error) => {
                self.not_kept = Some(error);
            }
        }
        cx.notify();
    }

    /// Recomputes cached `battle_hints` and `match_hint` from current `shown` snapshot and
    /// loaded `deduction` data (pure in-memory computation; never queries SQLite).
    pub(super) fn recompute_deduction(&mut self) {
        let mut timed = self.deduction.timed_battles.clone();
        // Include any in-memory battles from `shown.battles` not present in SQLite (e.g.
        // unit tests that inject `Snapshot.battles` directly) so exposed-front matching and
        // annotations still resolve uniformly.
        for kept in &self.shown.battles {
            if !timed.iter().any(|b| b.id == kept.id) {
                timed.push(TimedBattle {
                    id: kept.id,
                    attacker_id: kept.attacker.as_ref().map(|p| p.id),
                    defender_id: kept.defender.as_ref().map(|p| p.id),
                    attacker_won: kept.attacker_won,
                    user_attacked: None,
                    attack: kept.attack,
                    defense: kept.defense,
                    earliest: 0,
                    latest: 0,
                    from_list: false,
                });
            }
        }

        let battle_hints = deduce::deduce_battles(
            &timed,
            &self.shown.ranking,
            self.deduction.previous_ranking.as_ref(),
            self.deduction.me,
            &self.deduction.annotations,
        );
        self.battle_hints = Rc::new(battle_hints);

        self.match_hint = self.shown.opponent.as_ref().and_then(|opponent| {
            let is_hidden = opponent.name.as_ref().is_some_and(Plate::hidden);
            is_hidden.then(|| {
                deduce::deduce_opponent(
                    opponent.front,
                    &self.shown.ranking,
                    self.deduction.previous_ranking.as_ref(),
                    self.deduction.me,
                    &timed,
                    &self.deduction.annotations,
                )
            })
        });
    }

    /// Opens the inline memo editor for `target`, pre-filling any existing note.
    pub(super) fn open_note_editor(
        &mut self,
        target: TargetKey,
        label: String,
        allow_link: bool,
        owner: HistorySub,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self
            .deduction
            .annotations
            .note(&target)
            .unwrap_or("")
            .to_owned();
        self.deduction_note_input
            .update(cx, |input, cx| input.set_text(&existing, cx));
        self.deduction_note_input.focus_handle(cx).focus(window, cx);
        self.deduction_editor = Some(DeductionEditor {
            target,
            label,
            allow_link,
            mode: EditorMode::Note,
            owner,
        });
        cx.notify();
    }

    /// Opens the inline tentative-link picker for an anonymous `target`.
    pub(super) fn open_link_editor(
        &mut self,
        target: TargetKey,
        label: String,
        owner: HistorySub,
        cx: &mut Context<Self>,
    ) {
        if let Ok(data) = self.core.deduction_data() {
            self.deduction = data;
            self.recompute_deduction();
        }
        self.deduction_editor = Some(DeductionEditor {
            target,
            label,
            allow_link: true,
            mode: EditorMode::Link,
            owner,
        });
        cx.notify();
    }

    /// Closes any open deduction editor without modifying stored data.
    pub(super) fn close_deduction_editor(&mut self, cx: &mut Context<Self>) {
        self.deduction_editor = None;
        cx.notify();
    }

    /// Persists the text in `deduction_note_input` to `deduction_notes` (deleting if blank).
    pub(super) fn save_deduction_note(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.deduction_editor.clone() else {
            return;
        };
        let typed = self.deduction_note_input.read(cx).text().trim().to_owned();
        match self.core.set_deduction_note(&editor.target, &typed) {
            Ok(()) => {
                self.not_kept = None;
                self.deduction_editor = None;
                self.reload_deduction(cx);
                let msg = if typed.is_empty() {
                    "メモを削除しました"
                } else {
                    "メモを保存しました"
                };
                self.notify_toast(Some(msg), Some(TOAST_STAYS), cx);
            }
            Err(error) => {
                self.not_kept = Some(error);
                cx.notify();
            }
        }
    }

    /// Deletes a memo from `deduction_notes`.
    pub(super) fn clear_deduction_note(&mut self, target: TargetKey, cx: &mut Context<Self>) {
        match self.core.clear_deduction_note(&target) {
            Ok(()) => {
                self.not_kept = None;
                if self
                    .deduction_editor
                    .as_ref()
                    .is_some_and(|e| e.target == target)
                {
                    self.deduction_editor = None;
                }
                self.reload_deduction(cx);
                self.notify_toast(Some("メモを削除しました"), Some(TOAST_STAYS), cx);
            }
            Err(error) => {
                self.not_kept = Some(error);
                cx.notify();
            }
        }
    }

    /// Saves a reversible tentative player link in `tentative_links` (never mutates `players`).
    pub(super) fn set_tentative_link(
        &mut self,
        target: TargetKey,
        player_id: i64,
        cx: &mut Context<Self>,
    ) {
        match self.core.set_tentative_link(&target, player_id) {
            Ok(true) => {
                self.not_kept = None;
                self.deduction_editor = None;
                self.reload_deduction(cx);
                self.notify_toast(
                    Some("仮紐付けを保存しました（推定）"),
                    Some(TOAST_STAYS),
                    cx,
                );
            }
            Ok(false) => {
                self.not_kept = Some("指定されたプレイヤーが見つかりません。".to_owned());
                cx.notify();
            }
            Err(error) => {
                self.not_kept = Some(error);
                cx.notify();
            }
        }
    }

    /// Clears a tentative player link from `tentative_links`.
    pub(super) fn clear_tentative_link(&mut self, target: TargetKey, cx: &mut Context<Self>) {
        match self.core.clear_tentative_link(&target) {
            Ok(()) => {
                self.not_kept = None;
                if self
                    .deduction_editor
                    .as_ref()
                    .is_some_and(|e| e.target == target)
                {
                    self.deduction_editor = None;
                }
                self.reload_deduction(cx);
                self.notify_toast(Some("仮紐付けを解除しました"), Some(TOAST_STAYS), cx);
            }
            Err(error) => {
                self.not_kept = Some(error);
                cx.notify();
            }
        }
    }

    /// Decodes a `RankingPlayer` into `(Shown, Option<Arc<RenderImage>>)` using the shared
    /// bounded LRU plate and profile-icon caches.
    pub(super) fn render_ranking_player(
        &mut self,
        player: &RankingPlayer,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Shown, Option<Arc<RenderImage>>) {
        let shown = match &player.name {
            Some(name) => Shown::Named(name.clone()),
            None => match self
                .plates
                .borrow_mut()
                .get_or_insert(&player.plate, theme, window, cx)
            {
                Some((picture, wide)) => Shown::Drawn(picture, wide, player.id),
                None => Shown::Named(format!("プレイヤー#{}", player.id)),
            },
        };
        let avatar = player.icon.as_deref().and_then(|png| {
            self.profile_icons
                .borrow_mut()
                .get_or_insert(png, window, cx)
        });
        (shown, avatar)
    }

    /// Renders the speculative anonymous-opponent deduction panel on the Match tab.
    pub(super) fn match_deduction_section(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let hint: OpponentDeduction = self.match_hint.clone()?;
        if !hint.has_hints() {
            return None;
        }

        let aside = widgets::quiet(theme, "推定・確定ではありません")
            .text_size(FS_CAPTION)
            .font_weight(FontWeight::NORMAL)
            .into_any_element();

        let mut panel = div()
            .id("anon-deduction-panel")
            .debug_selector(|| "anon-deduction-panel".to_owned())
            .flex()
            .flex_col()
            .gap(SP_2)
            .p(SP_2)
            .mb(SP_4)
            .border_1()
            .border_color(theme.border)
            .rounded(RADIUS_SM)
            .bg(theme.wash_base);

        // 1. Rank-swap correlations.
        for (idx, swap) in hint.rank_swaps.iter().enumerate() {
            let linked_el = swap.ranking_link.as_ref().map(|linked| {
                let (shown, avatar) = self.render_ranking_player(linked, theme, window, cx);
                div()
                    .flex()
                    .items_center()
                    .gap(SP_1)
                    .child(
                        text("仮紐付け:")
                            .text_size(FS_CAPTION)
                            .text_color(theme.muted),
                    )
                    .child(inline_player(
                        theme,
                        &shown,
                        avatar,
                        Some(format!("match-swap-avatar:{idx}")),
                    ))
            });
            let note_el = swap.ranking_note.as_ref().map(|note| {
                div()
                    .text_size(FS_CAPTION)
                    .text_color(theme.muted)
                    .child(text(format!("メモ: {note}")))
            });
            let stars = deduce::format_exposed_stars(swap.d1, swap.sp1, swap.sp2);
            let row = div()
                .id(SharedString::from(format!("match-swap-{idx}")))
                .debug_selector(move || format!("match-swap:{idx}"))
                .flex()
                .flex_col()
                .gap(px(2.))
                .pb(SP_1)
                .when(!hint.front_candidates.is_empty(), |el| {
                    el.border_b_1().border_color(theme.border)
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x(SP_2)
                        .gap_y(SP_1)
                        .text_size(FS_SM)
                        .font_features(theme::tabular())
                        .child(speculative_badge(
                            theme,
                            deduce::format_confidence(swap.confidence),
                        ))
                        .child(
                            text(deduce::format_rank_swap(swap))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.on_surface),
                        )
                        .when(swap.front_matched, |el| {
                            el.child(speculative_badge(theme, "露出編成一致"))
                        })
                        .child(text(stars).text_size(FS_CAPTION).text_color(theme.muted)),
                )
                .when(linked_el.is_some() || note_el.is_some(), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x(SP_2)
                            .gap_y(px(2.))
                            .text_size(FS_CAPTION)
                            .children(linked_el)
                            .children(note_el),
                    )
                });
            panel = panel.child(row);
        }

        // 2. Exposed-front matching top-100 candidates (both anonymous rows and named players).
        if !hint.front_candidates.is_empty() {
            panel = panel.child(
                div()
                    .text_size(FS_CAPTION)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted)
                    .child(text("露出編成（D1・SP）一致の上位候補")),
            );
            for (idx, cand) in hint.front_candidates.iter().enumerate() {
                let identity: AnyElement = match (&cand.player, &cand.tentative_link) {
                    (Some(player), _) => {
                        let (shown, avatar) = self.render_ranking_player(player, theme, window, cx);
                        div()
                            .flex()
                            .items_center()
                            .gap(SP_1)
                            .child(
                                text("名前付き候補:")
                                    .text_size(FS_CAPTION)
                                    .text_color(theme.muted),
                            )
                            .child(inline_player(
                                theme,
                                &shown,
                                avatar,
                                Some(format!("match-candidate-avatar:{idx}")),
                            ))
                            .into_any_element()
                    }
                    (None, Some(linked)) => {
                        let (shown, avatar) = self.render_ranking_player(linked, theme, window, cx);
                        div()
                            .flex()
                            .items_center()
                            .gap(SP_1)
                            .child(text("匿名").text_color(theme.on_surface))
                            .child(
                                text("仮紐付け:")
                                    .text_size(FS_CAPTION)
                                    .text_color(theme.muted),
                            )
                            .child(inline_player(
                                theme,
                                &shown,
                                avatar,
                                Some(format!("match-candidate-avatar:{idx}")),
                            ))
                            .into_any_element()
                    }
                    (None, None) => text("匿名").text_color(theme.on_surface).into_any_element(),
                };
                let stars = deduce::format_exposed_stars(cand.d1, cand.sp1, cand.sp2);
                let note_el = cand.note.as_ref().map(|note| {
                    div()
                        .text_size(FS_CAPTION)
                        .text_color(theme.muted)
                        .child(text(format!("メモ: {note}")))
                });
                let row = div()
                    .id(SharedString::from(format!("match-candidate-{idx}")))
                    .debug_selector(move || format!("match-candidate:{idx}"))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x(SP_2)
                            .gap_y(SP_1)
                            .text_size(FS_SM)
                            .font_features(theme::tabular())
                            .child(speculative_badge(
                                theme,
                                deduce::format_confidence(cand.confidence),
                            ))
                            .child(
                                text(format!("{}位", cand.rank))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.on_surface),
                            )
                            .child(identity)
                            .child(
                                text(deduce::format_match_kind(cand.match_kind))
                                    .text_size(FS_CAPTION)
                                    .text_color(theme.muted),
                            )
                            .child(
                                text(stars)
                                    .text_size(FS_CAPTION)
                                    .text_color(theme.on_surface),
                            ),
                    )
                    .children(note_el);
                panel = panel.child(row);
            }
        }

        Some(
            div()
                .flex()
                .flex_col()
                .child(group(theme, "匿名相手の推理ヒント", Some(aside)))
                .child(panel)
                .into_any_element(),
        )
    }

    /// Renders the docked annotation editor (memo input or tentative-link picker) above
    /// the History Records or Ranking list when open for `owner`.
    pub(super) fn deduction_editor_panel(
        &mut self,
        theme: &Theme,
        owner: HistorySub,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.deduction_editor.clone()?;
        if editor.owner != owner {
            return None;
        }

        let target = editor.target.clone();
        let subtitle = match editor.mode {
            EditorMode::Note => "メモ（確定プレイヤー表には影響しません）",
            EditorMode::Link => "仮紐付け（推定・確定データへは反映しません）",
        };
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(SP_2)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(SP_2)
                    .child(
                        text(editor.label.clone())
                            .text_size(FS_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.on_surface),
                    )
                    .child(text(subtitle).text_size(FS_CAPTION).text_color(theme.muted)),
            )
            .child(
                widgets::outlined_button(theme, "deduction-editor-close", "閉じる", false)
                    .on_click(cx.listener(|this, _, _, cx| this.close_deduction_editor(cx))),
            );

        let body: AnyElement = match editor.mode {
            EditorMode::Note => {
                let has_note = self.deduction.annotations.note(&target).is_some();
                let focused = self
                    .deduction_note_input
                    .focus_handle(cx)
                    .is_focused(window);
                let input_box = div()
                    .id("deduction-note-input")
                    .debug_selector(|| "deduction-note-input".to_owned())
                    .role(Role::TextInput)
                    .aria_label(Field::DeductionNote.name())
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            this.asks_field(Field::DeductionNote, event.position, window, cx);
                        }),
                    )
                    .flex_1()
                    .min_w_0()
                    .h(px(32.))
                    .px(SP_2)
                    .border_1()
                    .border_color(if focused { theme.accent } else { theme.border })
                    .rounded(RADIUS_SM)
                    .bg(theme.surface)
                    .text_size(FS_SM)
                    .child(self.deduction_note_input.clone());
                let clear_target = target.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(SP_2)
                    .child(input_box)
                    .child(
                        widgets::outlined_button(
                            theme,
                            "deduction-note-save",
                            "保存",
                            !self.update_has_primary(),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.save_deduction_note(cx))),
                    )
                    .when(has_note, |row| {
                        row.child(
                            widgets::outlined_button(theme, "deduction-note-delete", "削除", false)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.clear_deduction_note(clear_target.clone(), cx);
                                })),
                        )
                    })
                    .into_any_element()
            }
            EditorMode::Link => {
                let current_link = self.deduction.annotations.link(&target).cloned();
                let current_id = current_link.as_ref().map(|p| p.id);
                let clear_target = target.clone();
                let known = self.deduction.known_players.clone();

                let list_el: AnyElement = if known.is_empty() {
                    widgets::quiet(
                        theme,
                        "仮紐付けできる既知プレイヤーがまだいません。名前付きの戦闘履歴や順位リストを読むと選べます。",
                    )
                    .into_any_element()
                } else {
                    let mut rows = Vec::with_capacity(known.len());
                    for player in &known {
                        let pid = player.id;
                        let selected = current_id == Some(pid);
                        let (shown, avatar) = self.render_ranking_player(player, theme, window, cx);
                        let row_target = target.clone();
                        let hover = theme.wash_base;
                        let row = div()
                            .id(SharedString::from(format!("link-player-{pid}")))
                            .debug_selector(move || format!("link-player:{pid}"))
                            .role(Role::Button)
                            .aria_label(match &player.name {
                                Some(name) => name.clone(),
                                None => format!("プレイヤー#{pid}"),
                            })
                            .aria_toggled(if selected {
                                gpui::Toggled::True
                            } else {
                                gpui::Toggled::False
                            })
                            .tab_index(0)
                            .flex()
                            .items_center()
                            .gap(SP_2)
                            .px(SP_2)
                            .py(SP_1)
                            .rounded(RADIUS_SM)
                            .text_size(FS_SM)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .child(
                                div()
                                    .w(widgets::TICK)
                                    .flex_none()
                                    .when(!selected, gpui::Styled::invisible)
                                    .child("✓"),
                            )
                            .child(inline_player(
                                theme,
                                &shown,
                                avatar,
                                Some(format!("link-player-avatar:{pid}")),
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if selected {
                                    this.clear_tentative_link(row_target.clone(), cx);
                                } else {
                                    this.set_tentative_link(row_target.clone(), pid, cx);
                                }
                            }));
                        rows.push(row);
                    }
                    div()
                        .id("deduction-link-picker")
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .track_scroll(&self.deduction_picker_scroll)
                        .flex()
                        .flex_col()
                        .p(SP_1)
                        .border_1()
                        .border_color(theme.border)
                        .rounded(RADIUS_SM)
                        .bg(theme.surface)
                        .children(rows)
                        .into_any_element()
                };

                div()
                    .flex()
                    .flex_col()
                    .gap(SP_2)
                    .child(list_el)
                    .when(current_id.is_some(), |el| {
                        el.child(
                            div().flex().justify_end().child(
                                widgets::outlined_button(
                                    theme,
                                    "deduction-link-clear",
                                    "仮紐付けを解除",
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.clear_tentative_link(clear_target.clone(), cx);
                                    },
                                )),
                            ),
                        )
                    })
                    .into_any_element()
            }
        };

        Some(
            div()
                .id("deduction-editor")
                .debug_selector(|| "deduction-editor".to_owned())
                .flex()
                .flex_col()
                .flex_none()
                .gap(SP_2)
                .p(SP_2)
                .mb(SP_2)
                .border_1()
                .border_color(theme.border)
                .rounded(RADIUS_SM)
                .bg(theme.wash_base)
                .child(header)
                .child(body)
                .into_any_element(),
        )
    }
}

/// Helper used by `history_records` to look up the anonymous side and deduction info for a
/// `Kept` battle row.
pub(super) fn battle_anon_info(
    hints: &HashMap<i64, BattleDeduction>,
    battle_id: i64,
    attacker_is_none: bool,
    defender_is_none: bool,
) -> Option<(BattleSide, Option<&BattleDeduction>)> {
    if let Some(hint) = hints.get(&battle_id) {
        return Some((hint.anon_side, Some(hint)));
    }
    let side = if attacker_is_none && !defender_is_none {
        BattleSide::Attacker
    } else if defender_is_none {
        BattleSide::Defender
    } else {
        return None;
    };
    Some((side, None))
}
