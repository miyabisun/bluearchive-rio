//! The ranking sub-tab under History (ランキング): displays the latest recorded top-100
//! tactical challenge roster with rank deltas (↑/↓/NEW), named player profile icons + name
//! plates (or user-assigned names), anonymous labels, and exposed D1/SP1/SP2 student icons
//! with their confirmed normal star and unique weapon star ratings.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    rc::Rc,
    sync::Arc,
};

use gpui::{
    AnyElement, App, Context, Div, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderImage, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div, img,
    prelude::FluentBuilder as _, px,
};

use super::{
    HistorySub, Rio, SMALL, Shown,
    deduce::{compact_button, inline_player, speculative_badge},
    icons::{self, rgba_to_render_image},
    name_of, plate_picture, scroll,
    theme::{self, FS_CAPTION, FS_SM, RADIUS_SM, SP_1, SP_2, Theme},
    widgets::{self, text},
};
use crate::{
    deduce::TargetKey,
    ranking::ExposedUnit,
    store::{RankingEntry, RankingPlayer},
    view,
};

/// Fixed height of one ranking row for virtualized `uniform_list`.
const RANKING_ROW: Pixels = px(92.);
/// Side of a named player's profile icon thumbnail.
const PROFILE_THUMB: Pixels = px(36.);
/// Maximum number of decoded named-player profile icons held simultaneously in memory.
const MAX_PROFILE_ICON_CACHE: usize = 48;

struct IconEntry {
    tick: u64,
    last_frame: u64,
    image: Arc<RenderImage>,
}

/// Bounded LRU cache of decoded named-player profile icon `RenderImage`s.
#[derive(Default)]
pub(super) struct ProfileIconCache {
    tick: u64,
    frame: u64,
    entries: HashMap<u64, IconEntry>,
}

impl ProfileIconCache {
    pub(super) fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    fn evict_if_full(&mut self, window: &mut Window, cx: &mut App) {
        while self.entries.len() >= MAX_PROFILE_ICON_CACHE {
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(_, e)| e.last_frame != self.frame)
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                cx.drop_image(evicted.image, Some(window));
            }
        }
    }

    pub(super) fn get_or_insert(
        &mut self,
        png: &[u8],
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<RenderImage>> {
        let mut hasher = DefaultHasher::new();
        png.hash(&mut hasher);
        let key = hasher.finish();
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let frame = self.frame;
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.tick = tick;
            entry.last_frame = frame;
            return Some(Arc::clone(&entry.image));
        }
        let rgba = image::load_from_memory(png).ok()?.to_rgba8();
        let image = rgba_to_render_image(rgba);
        self.evict_if_full(window, cx);
        self.entries.insert(
            key,
            IconEntry {
                tick,
                last_frame: frame,
                image: Arc::clone(&image),
            },
        );
        Some(image)
    }

    pub(super) fn clear(&mut self, window: Option<&mut Window>, cx: &mut App) {
        let mut window = window;
        for (_, entry) in std::mem::take(&mut self.entries) {
            cx.drop_image(entry.image, window.as_deref_mut());
        }
        self.entries.shrink_to_fit();
    }
}

/// Formats a compact star / unique-weapon label for one exposed student.
/// Never invents unobserved values.
pub(crate) fn star_caption(unit: ExposedUnit) -> (String, bool) {
    match (unit.star, unit.weapon) {
        (Some(s), Some(w)) => (format!("★{s} 固{w}"), false),
        (Some(s), None) if s < 5 => (format!("★{s}"), false),
        (Some(s), None) => (format!("★{s} 固未"), false),
        (None, Some(w)) => (format!("★未 固{w}"), false),
        (None, None) => ("未観測".to_owned(), true),
    }
}

/// Formats a hover tooltip describing an exposed student's name and confirmed stars.
fn unit_tooltip(names: &HashMap<i64, String>, place: &str, unit: ExposedUnit) -> String {
    let name = name_of(names, unit.student);
    let star = unit
        .star
        .map_or_else(|| "未観測".to_owned(), |s| format!("★{s}"));
    let weapon = match (unit.star, unit.weapon) {
        (_, Some(w)) => format!("固有★{w}"),
        (Some(s), None) if s < 5 => "なし".to_owned(),
        _ => "未観測".to_owned(),
    };
    format!("{place}: {name}\n通常星: {star} / 固有武器: {weapon}")
}

/// Formats the rank-change indicator text and tone for one entry.
pub(crate) fn delta_label(entry: &RankingEntry) -> (String, DeltaTone) {
    if entry.is_new {
        return ("NEW".to_owned(), DeltaTone::New);
    }
    match entry.rank_delta {
        Some(d) if d > 0 => (format!("↑{d}"), DeltaTone::Up),
        Some(d) if d < 0 => (format!("↓{}", d.abs()), DeltaTone::Down),
        Some(_) => ("→".to_owned(), DeltaTone::Flat),
        None => ("-".to_owned(), DeltaTone::Flat),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeltaTone {
    Up,
    Down,
    New,
    Flat,
}

impl Rio {
    /// Reloads the latest ranking snapshot from SQLite if not yet populated in `shown`.
    pub(super) fn reload_ranking(&mut self, cx: &mut Context<Self>) {
        match self.core.latest_ranking() {
            Ok(snapshot) => {
                self.core.update(|s| s.ranking = snapshot);
            }
            Err(error) => {
                self.not_kept = Some(error);
                cx.notify();
            }
        }
    }

    /// Renders the ランキング sub-tab under History.
    pub(super) fn ranking_tab(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let snapshot = &self.shown.ranking;
        if snapshot.entries.is_empty() {
            let none = "ランキングがまだ記録されていません。ゲームで「戦術対抗戦詳細」の「順位リスト」タブを開いてスクロールすると記録されます。";
            return scroll("ranking-empty", &self.ranking_scroll)
                .child(widgets::empty(theme, "ranking", none))
                .into_any_element();
        }

        let observed_count = snapshot.entries.len();
        let observed_at = snapshot
            .observed_at
            .as_deref()
            .map(view::kept_at)
            .unwrap_or("-");
        let summary_tip = "ゲームの「順位リスト」をゆっくりスクロールすると、交互に点滅する通常星と固有武器星の両方を記録します。";
        let summary = div()
            .id("ranking-summary")
            .debug_selector(|| "ranking-summary".to_owned())
            .tooltip(widgets::tooltip(summary_tip))
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(SP_2)
            .pb(SP_2)
            .mb(SP_2)
            .border_b_1()
            .border_color(theme.border)
            .text_size(FS_CAPTION)
            .text_color(theme.muted)
            .font_features(theme::tabular())
            .child(text(format!("上位 {observed_count}/100 人を記録済み")))
            .child(text(format!("最終観測 {observed_at}")));

        let editor = self.deduction_editor_panel(theme, HistorySub::Ranking, window, cx);

        let shown = Arc::clone(&self.shown);
        let names = Rc::clone(&self.names);
        let plates = Rc::clone(&self.plates);
        let profile_icons = Rc::clone(&self.profile_icons);
        let annotations = Rc::new(self.deduction.annotations.clone());
        let rio = cx.weak_entity();
        let list = gpui::uniform_list(
            "ranking-list",
            shown.ranking.entries.len(),
            move |range, window, cx| {
                let theme = Theme::get(cx);
                let mut plate_cache = plates.borrow_mut();
                let mut icon_cache = profile_icons.borrow_mut();
                range
                    .map(|idx| {
                        let entry = &shown.ranking.entries[idx];
                        let (player_shown, avatar) = match &entry.player {
                            None => (Shown::Anonymous, None),
                            Some(RankingPlayer {
                                id,
                                name: Some(name),
                                icon,
                                ..
                            }) => {
                                let thumb = icon
                                    .as_deref()
                                    .and_then(|png| icon_cache.get_or_insert(png, window, cx));
                                let _ = id;
                                (Shown::Named(name.clone()), thumb)
                            }
                            Some(RankingPlayer {
                                id, plate, icon, ..
                            }) => {
                                let name_shown =
                                    match plate_cache.get_or_insert(plate, &theme, window, cx) {
                                        Some((picture, wide)) => Shown::Drawn(picture, wide, *id),
                                        None => Shown::Named(format!("プレイヤー#{id}")),
                                    };
                                let thumb = icon
                                    .as_deref()
                                    .and_then(|png| icon_cache.get_or_insert(png, window, cx));
                                (name_shown, thumb)
                            }
                        };
                        let target_key = match &entry.player {
                            Some(p) => TargetKey::Player(p.id),
                            None => TargetKey::RankingRow {
                                session_id: entry.session_id,
                                rank: entry.rank,
                            },
                        };
                        let note = annotations.note(&target_key).map(str::to_owned);
                        let linked = if entry.player.is_none() {
                            annotations.link(&target_key).map(|lp| {
                                let l_shown = match &lp.name {
                                    Some(n) => Shown::Named(n.clone()),
                                    None => match plate_cache
                                        .get_or_insert(&lp.plate, &theme, window, cx)
                                    {
                                        Some((pic, w)) => Shown::Drawn(pic, w, lp.id),
                                        None => Shown::Named(format!("プレイヤー#{}", lp.id)),
                                    },
                                };
                                let l_avatar = lp
                                    .icon
                                    .as_deref()
                                    .and_then(|png| icon_cache.get_or_insert(png, window, cx));
                                (l_shown, l_avatar)
                            })
                        } else {
                            None
                        };
                        let ann = RowAnnotation {
                            target_key,
                            note,
                            linked,
                            rio: rio.clone(),
                        };
                        ranking_row(&theme, &names, entry, &player_shown, avatar, ann)
                    })
                    .collect()
            },
        )
        .flex_1()
        .min_h_0();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(summary)
            .children(editor)
            .child(list)
            .into_any_element()
    }
}

/// User memo, tentative link, and action handle attached to one rendered ranking row.
struct RowAnnotation {
    target_key: TargetKey,
    note: Option<String>,
    linked: Option<(Shown, Option<Arc<RenderImage>>)>,
    rio: WeakEntity<Rio>,
}

/// Renders one row in the top-100 ranking list, with reversible memo and tentative-link
/// badges and controls on the bottom strip.
fn ranking_row(
    theme: &Theme,
    names: &HashMap<i64, String>,
    entry: &RankingEntry,
    player: &Shown,
    avatar: Option<Arc<RenderImage>>,
    ann: RowAnnotation,
) -> Stateful<Div> {
    let (delta_text, tone) = delta_label(entry);
    let delta_color = match tone {
        DeltaTone::Up => theme.ok,
        DeltaTone::Down => theme.danger,
        DeltaTone::New => theme.accent,
        DeltaTone::Flat => theme.muted,
    };

    let rank_col = div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(52.))
        .items_center()
        .justify_center()
        .font_features(theme::tabular())
        .child(
            div()
                .text_size(FS_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.on_surface)
                .child(text(format!("{}位", entry.rank))),
        )
        .child(
            div()
                .text_size(FS_CAPTION)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(delta_color)
                .child(text(delta_text.clone())),
        );

    let thumb: AnyElement = match (player, avatar) {
        (Shown::Anonymous, _) => div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(PROFILE_THUMB)
            .rounded(RADIUS_SM)
            .border_1()
            .border_color(theme.border)
            .bg(theme.wash_base)
            .text_size(FS_SM)
            .text_color(theme.muted)
            .child("?")
            .into_any_element(),
        (_, Some(image)) => div()
            .debug_selector({
                let rank = entry.rank;
                move || format!("ranking-avatar:{rank}")
            })
            .flex_none()
            .size(PROFILE_THUMB)
            .rounded(RADIUS_SM)
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .child(img(image).size(PROFILE_THUMB))
            .into_any_element(),
        (_, None) => div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(PROFILE_THUMB)
            .rounded(RADIUS_SM)
            .border_1()
            .border_color(theme.border)
            .text_size(FS_CAPTION)
            .text_color(theme.muted)
            .child("-")
            .into_any_element(),
    };

    let who: AnyElement = match player {
        Shown::Anonymous => div()
            .text_size(FS_SM)
            .text_color(theme.muted)
            .child(text("匿名"))
            .into_any_element(),
        Shown::Named(name) => div()
            .truncate()
            .text_size(FS_SM)
            .text_color(theme.on_surface)
            .child(text(name.clone()))
            .into_any_element(),
        Shown::Drawn(picture, wide, id) => {
            plate_picture(picture.clone(), *wide, &format!("プレイヤー#{id}"))
        }
    };

    let who_label = match player {
        Shown::Anonymous => "匿名".to_owned(),
        Shown::Named(name) => name.clone(),
        Shown::Drawn(_, _, id) => format!("プレイヤー#{id}"),
    };

    let player_col = div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(SP_2)
        .overflow_hidden()
        .child(thumb)
        .child(div().flex_1().min_w_0().overflow_hidden().child(who));

    let sp_slot = |place: &'static str, unit: Option<ExposedUnit>| match unit {
        Some(u) => unit_cell(theme, names, entry.rank, place, u).into_any_element(),
        None => div().flex_none().w(px(52.)).into_any_element(),
    };
    let units_col = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(SP_2)
        .child(unit_cell(theme, names, entry.rank, "D1", entry.d1))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(SP_1)
                .pl(SP_1)
                .child(sp_slot("SP1", entry.sp1))
                .child(sp_slot("SP2", entry.sp2)),
        );

    let d1_name = name_of(names, entry.d1.student);
    let (d1_stars, _) = star_caption(entry.d1);
    let aria = format!(
        "{}位 ({delta_text}) {who_label} 代表: {d1_name} {d1_stars}",
        entry.rank
    );
    let rank = entry.rank;
    let is_anon = entry.player.is_none();
    let editor_label = format!("{rank}位 {who_label}");
    let has_link = ann.linked.is_some();
    let has_note = ann.note.is_some();

    let unlink_btn = (is_anon && has_link).then(|| {
        let rio = ann.rio.clone();
        let target = ann.target_key.clone();
        compact_button(
            theme,
            &format!("rk-unlink-{rank}"),
            format!("ranking-unlink:{rank}"),
            "解除",
            false,
        )
        .on_click(move |_, _, cx| {
            let _ = rio.update(cx, |this, cx| {
                this.clear_tentative_link(target.clone(), cx);
            });
        })
    });
    let linked_badge = ann.linked.map(|(l_shown, l_avatar)| {
        div()
            .flex()
            .items_center()
            .gap(SP_1)
            .min_w_0()
            .child(speculative_badge(theme, "推定"))
            .child(text("仮:").text_size(FS_CAPTION).text_color(theme.muted))
            .child(inline_player(
                theme,
                &l_shown,
                l_avatar,
                Some(format!("ranking-link-avatar:{rank}")),
            ))
            .children(unlink_btn)
    });
    let note_badge = ann.note.map(|note| {
        div()
            .truncate()
            .text_size(FS_CAPTION)
            .text_color(theme.muted)
            .child(text(format!("メモ: {note}")))
    });

    let link_btn = is_anon.then(|| {
        let rio = ann.rio.clone();
        let target = ann.target_key.clone();
        let label = editor_label.clone();
        compact_button(
            theme,
            &format!("rk-link-{rank}"),
            format!("ranking-link:{rank}"),
            if has_link {
                "仮変更"
            } else {
                "仮紐付け"
            },
            false,
        )
        .on_click(move |_, _, cx| {
            let _ = rio.update(cx, |this, cx| {
                this.open_link_editor(target.clone(), label.clone(), HistorySub::Ranking, cx);
            });
        })
    });
    let note_btn = {
        let rio = ann.rio;
        let target = ann.target_key;
        let label = editor_label;
        compact_button(
            theme,
            &format!("rk-note-{rank}"),
            format!("ranking-note:{rank}"),
            if has_note { "メモ編集" } else { "メモ" },
            false,
        )
        .on_click(move |_, window, cx| {
            let _ = rio.update(cx, |this, cx| {
                this.open_note_editor(
                    target.clone(),
                    label.clone(),
                    is_anon,
                    HistorySub::Ranking,
                    window,
                    cx,
                );
            });
        })
    };

    let main_line = div()
        .flex()
        .items_center()
        .gap(SP_2)
        .w_full()
        .child(rank_col)
        .child(player_col)
        .child(units_col);

    let bottom_strip = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(SP_2)
        .w_full()
        .h(px(24.))
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(SP_2)
                .overflow_hidden()
                .children(linked_badge)
                .children(note_badge),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(SP_1)
                .children(link_btn)
                .child(note_btn),
        );

    div()
        .id(SharedString::from(format!("ranking-row-{rank}")))
        .debug_selector(move || format!("ranking-row:{rank}"))
        .role(Role::ListItem)
        .aria_label(aria)
        .w_full()
        .flex()
        .flex_col()
        .justify_center()
        .h(RANKING_ROW)
        .gap(px(2.))
        .px(SP_1)
        .border_b_1()
        .border_color(theme.border)
        .child(main_line)
        .child(bottom_strip)
}

/// Renders one exposed student icon (D1 / SP1 / SP2) with its confirmed star/weapon caption.
fn unit_cell(
    theme: &Theme,
    names: &HashMap<i64, String>,
    rank: u32,
    place: &'static str,
    unit: ExposedUnit,
) -> Div {
    let (caption, unobserved) = star_caption(unit);
    let tip = unit_tooltip(names, place, unit);
    let icon = div()
        .id(SharedString::from(format!("rk-{rank}-{place}")))
        .role(Role::Image)
        .aria_label(tip.clone())
        .tooltip(widgets::tooltip(tip))
        .flex_none()
        .size(SMALL)
        .rounded(RADIUS_SM)
        .overflow_hidden()
        .child(icons::student(unit.student, SMALL));

    div()
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .w(px(52.))
        .child(icon)
        .child(
            div()
                .text_size(px(11.))
                .font_features(theme::tabular())
                .text_color(if unobserved {
                    theme.muted
                } else {
                    theme.on_surface
                })
                .when(!unobserved, |el| el.font_weight(FontWeight::MEDIUM))
                .child(text(caption)),
        )
}
