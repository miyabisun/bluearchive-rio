//! The defense research sub-tab under History (防衛研究): period filter, win rates per
//! user defense formation, attacking formations that broke through or were held, overall
//! 24-hour attack distribution, and per-opponent attack hours.

use std::collections::HashMap;

use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Toggled, Window, div,
    prelude::FluentBuilder as _, px,
};

use super::{
    HistorySub, Rio, SMALL, Shown, face, group, name_of, plate_picture, scroll,
    theme::{self, FS_CAPTION, FS_SM, RADIUS_SM, SP_1, SP_2, SP_3, SP_4, Theme},
    widgets::{self, text},
};
use crate::{
    defense::{self, AttackMatchup, AttackerStat, DefenseStat, HourlyDistribution, Period},
    view,
};

/// Maximum pixel height of a bar in the 24-hour attack distribution chart.
const BAR_MAX_HEIGHT: f32 = 44.;

impl Rio {
    /// Opens a sub-tab under History, reloading records when entering 戦闘履歴, 防衛研究, or ランキング.
    pub(super) fn open_history_sub(&mut self, sub: HistorySub, cx: &mut Context<Self>) {
        if self.history_sub != sub {
            self.deduction_editor = None;
        }
        self.history_sub = sub;
        match sub {
            HistorySub::Defense => self.reload_defense(cx),
            HistorySub::Ranking => {
                self.reload_ranking(cx);
                self.reload_deduction(cx);
            }
            HistorySub::Records => self.reload_deduction(cx),
        }
        cx.notify();
    }

    /// Reads defense battles from SQLite and recomputes the active period's report.
    pub(super) fn reload_defense(&mut self, cx: &mut Context<Self>) {
        match self.core.defense_battles() {
            Ok(battles) => {
                self.defense_battles = battles.into();
                self.recompute_defense();
            }
            Err(error) => self.not_kept = Some(error),
        }
        cx.notify();
    }

    /// Recomputes the defense research report for the currently loaded battles and period,
    /// keeping the selected defense formation if it still appears in the period.
    pub(super) fn recompute_defense(&mut self) {
        let now = (self.clock)();
        self.defense_report = defense::analyze(&self.defense_battles, self.defense_period, now);
        let still_present = self.selected_defense.is_some_and(|team| {
            self.defense_report
                .defenses
                .iter()
                .any(|stat| stat.defense == team)
        });
        if !still_present {
            self.selected_defense = self
                .defense_report
                .defenses
                .first()
                .map(|stat| stat.defense);
        }
    }

    /// Switches the lookback period and updates the aggregated report immediately.
    fn set_defense_period(&mut self, period: Period, cx: &mut Context<Self>) {
        if self.defense_period != period {
            self.defense_period = period;
            self.recompute_defense();
            cx.notify();
        }
    }

    /// Selects a defense formation to inspect its breakthrough/hold breakdown.
    fn select_defense(&mut self, defense: [i64; 6], cx: &mut Context<Self>) {
        self.selected_defense = Some(defense);
        cx.notify();
    }

    /// Renders the 防衛研究 sub-tab.
    pub(super) fn defense_tab(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let period_bar = self.period_bar(theme, cx);
        let page = scroll("defense", &self.defense_scroll).child(period_bar);

        if self.defense_battles.is_empty() {
            let none =
                "防衛の戦闘履歴がまだありません。ゲームで防衛の戦闘履歴を開くと集計されます。";
            return page
                .child(widgets::empty(theme, "defense", none))
                .into_any_element();
        }

        if self.defense_report.total_battles == 0 {
            let none = "この期間の防衛履歴はありません。期間を広げて確認してください。";
            return page
                .child(widgets::empty(theme, "defense-period", none))
                .into_any_element();
        }

        let report = self.defense_report.clone();
        let names = self.names.clone();
        let selected = self
            .selected_defense
            .or_else(|| report.defenses.first().map(|stat| stat.defense));

        let defenses_section = self.defenses_section(theme, &names, &report.defenses, selected, cx);
        let selected_stat = selected.and_then(|team| {
            report
                .defenses
                .iter()
                .find(|stat| stat.defense == team)
                .or_else(|| report.defenses.first())
        });
        let breakdown_section = selected_stat.map(|stat| breakdown_section(theme, &names, stat));
        let hourly_section = hourly_section(theme, &report.overall_hourly);
        let attackers_section = self.attackers_section(theme, &report.attackers, window, cx);

        page.child(defenses_section)
            .children(breakdown_section)
            .child(hourly_section)
            .child(attackers_section)
            .into_any_element()
    }

    /// Top control row: segmented period selector on the left, overall defense summary on the right.
    fn period_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let hover = theme.surface;
        let items = Period::ALL.into_iter().map(|period| {
            let selected = self.defense_period == period;
            let selector = if selected {
                format!("period-selected:{}", period.id())
            } else {
                format!("period:{}", period.id())
            };
            div()
                .id(SharedString::from(format!("period-{}", period.id())))
                .debug_selector(move || selector.clone())
                .role(Role::RadioButton)
                .aria_label(period.label())
                .aria_toggled(if selected {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .tab_index(0)
                .flex()
                .flex_none()
                .items_center()
                .gap(SP_1)
                .px(SP_2)
                .py(px(3.))
                .border_1()
                .border_color(if selected {
                    theme.border
                } else {
                    gpui::transparent_black()
                })
                .rounded(px(4.))
                .text_size(FS_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .when(selected, |el| {
                    el.bg(theme.surface).text_color(theme.on_surface)
                })
                .when(!selected, |el| {
                    el.text_color(theme.muted).hover(move |s| s.bg(hover))
                })
                .child(
                    div()
                        .w(px(14.))
                        .flex_none()
                        .when(!selected, gpui::Styled::invisible)
                        .child("✓"),
                )
                .child(text(period.label()))
                .on_click(cx.listener(move |this, _, _, cx| this.set_defense_period(period, cx)))
        });

        let report = &self.defense_report;
        let summary = (report.total_battles > 0).then(|| {
            let rate = report
                .win_rate_pct()
                .map_or_else(|| "-".to_owned(), |pct| format!("{pct}%"));
            div()
                .debug_selector(|| "defense-summary".to_owned())
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(SP_2)
                .text_size(FS_SM)
                .font_features(theme::tabular())
                .child(text(format!("計 {}戦", report.total_battles)))
                .child(
                    text(format!("防衛 {}勝", report.total_wins))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ok),
                )
                .child(
                    text(format!("{}敗", report.total_losses))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.danger),
                )
                .child(
                    text(format!("防衛率 {rate}"))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.on_surface),
                )
        });

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(SP_2)
            .mb(SP_4)
            .child(
                div()
                    .id("defense-periods")
                    .role(Role::Group)
                    .aria_label("集計期間")
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(2.))
                    .p(px(2.))
                    .border_1()
                    .border_color(theme.border)
                    .rounded(RADIUS_SM)
                    .bg(theme.wash_base)
                    .children(items),
            )
            .children(summary)
    }

    /// List of the user's defense formations in the selected period.
    fn defenses_section(
        &self,
        theme: &Theme,
        names: &HashMap<i64, String>,
        defenses: &[DefenseStat],
        selected: Option<[i64; 6]>,
        cx: &mut Context<Self>,
    ) -> Div {
        let aside = widgets::quiet(
            theme,
            format!("{}編成（選ぶと下の内訳を表示）", defenses.len()),
        )
        .text_size(FS_CAPTION)
        .font_weight(FontWeight::NORMAL)
        .font_features(theme::tabular())
        .into_any_element();

        let rows =
            defenses.iter().enumerate().map(|(idx, stat)| {
                let is_selected = selected == Some(stat.defense);
                let team = stat.defense;
                let rate = stat
                    .win_rate_pct()
                    .map_or_else(|| "-".to_owned(), |pct| format!("{pct}%"));
                let label = format!(
                    "防衛編成 {}: {} ({}戦 {}勝{}敗 防衛率 {})",
                    idx + 1,
                    team_label(names, &stat.defense),
                    stat.battles,
                    stat.wins,
                    stat.losses,
                    rate
                );
                let faces = team_faces(theme, names, &format!("def-team-{idx}"), &stat.defense);
                widgets::candidate(theme, &format!("defense-team-{idx}"), &label, is_selected)
                    .child(faces)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .font_features(theme::tabular())
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_x(SP_2)
                                    .text_size(FS_SM)
                                    .child(text(format!("{}戦", stat.battles)))
                                    .child(
                                        text(format!("{}勝", stat.wins))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ok),
                                    )
                                    .child(
                                        text(format!("{}敗", stat.losses))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.danger),
                                    )
                                    .child(
                                        text(format!("防衛率 {rate}"))
                                            .font_weight(FontWeight::SEMIBOLD),
                                    ),
                            )
                            .child(div().text_size(FS_CAPTION).text_color(theme.muted).child(
                                text(format!("最終 {}", defense::short_day(&stat.last_day))),
                            )),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.select_defense(team, cx)))
            });

        div()
            .flex()
            .flex_col()
            .mb(SP_4)
            .child(group(theme, "自分の防衛編成", Some(aside)))
            .child(div().flex().flex_col().gap(SP_1).children(rows))
    }

    /// Opponent-by-opponent attack frequency and peak hours.
    fn attackers_section(
        &mut self,
        theme: &Theme,
        attackers: &[AttackerStat],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let aside = widgets::quiet(theme, format!("{}件", attackers.len()))
            .text_size(FS_CAPTION)
            .font_weight(FontWeight::NORMAL)
            .font_features(theme::tabular())
            .into_any_element();

        let mut rows = Vec::with_capacity(attackers.len());
        {
            let mut plate_cache = self.plates.borrow_mut();
            for (idx, stat) in attackers.iter().enumerate() {
                let shown = plate_cache.player(stat.player.as_ref(), theme, window, cx);
                rows.push(attacker_row(theme, idx, stat, &shown));
            }
        }

        div()
            .flex()
            .flex_col()
            .mb(SP_4)
            .child(group(theme, "相手別の攻撃時間帯", Some(aside)))
            .child(div().flex().flex_col().children(rows))
    }
}

/// Renders the breakdown of attacking formations for the selected defense formation.
fn breakdown_section(theme: &Theme, names: &HashMap<i64, String>, stat: &DefenseStat) -> Div {
    let rate = stat
        .win_rate_pct()
        .map_or_else(|| "-".to_owned(), |pct| format!("{pct}%"));
    let aside = widgets::quiet(
        theme,
        format!(
            "{}戦 {}勝{}敗・防衛率 {rate}",
            stat.battles, stat.wins, stat.losses
        ),
    )
    .text_size(FS_CAPTION)
    .font_weight(FontWeight::NORMAL)
    .font_features(theme::tabular())
    .into_any_element();

    let broken_heading = div()
        .text_size(FS_SM)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.danger)
        .font_features(theme::tabular())
        .mb(SP_1)
        .child(text(format!(
            "突破された攻撃編成（敗北・{}編成）",
            stat.broken_by.len()
        )));

    let broken_body = if stat.broken_by.is_empty() {
        div().mb(SP_3).child(widgets::quiet(
            theme,
            "この期間に突破された記録はありません。",
        ))
    } else {
        div().flex().flex_col().gap(SP_1).mb(SP_3).children(
            stat.broken_by
                .iter()
                .enumerate()
                .map(|(idx, matchup)| matchup_row(theme, names, "broken", idx, matchup, true)),
        )
    };

    let held_heading = div()
        .text_size(FS_SM)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.ok)
        .font_features(theme::tabular())
        .mb(SP_1)
        .child(text(format!(
            "防いだ攻撃編成（勝利・{}編成）",
            stat.held_against.len()
        )));

    let held_body = if stat.held_against.is_empty() {
        div().child(widgets::quiet(theme, "この期間に防いだ記録はありません。"))
    } else {
        div().flex().flex_col().gap(SP_1).children(
            stat.held_against
                .iter()
                .enumerate()
                .map(|(idx, matchup)| matchup_row(theme, names, "held", idx, matchup, false)),
        )
    };

    div()
        .flex()
        .flex_col()
        .mb(SP_4)
        .child(group(theme, "選択中の防衛編成の内訳", Some(aside)))
        .child(broken_heading)
        .child(broken_body)
        .child(held_heading)
        .child(held_body)
}

/// One attacking formation row inside the breakdown section.
fn matchup_row(
    theme: &Theme,
    names: &HashMap<i64, String>,
    kind: &'static str,
    idx: usize,
    matchup: &AttackMatchup,
    is_broken: bool,
) -> gpui::Stateful<Div> {
    let faces = team_faces(theme, names, &format!("{kind}-{idx}"), &matchup.attack);
    let primary_rate = if is_broken {
        matchup
            .break_rate_pct()
            .map_or_else(|| "-".to_owned(), |pct| format!("突破率 {pct}%"))
    } else {
        matchup
            .hold_rate_pct()
            .map_or_else(|| "-".to_owned(), |pct| format!("防衛率 {pct}%"))
    };
    let rate_color = if is_broken { theme.danger } else { theme.ok };
    let label = format!(
        "{}: {} ({}戦 突破{} 防衛{} {})",
        if is_broken {
            "突破された攻撃"
        } else {
            "防いだ攻撃"
        },
        team_label(names, &matchup.attack),
        matchup.battles,
        matchup.broken,
        matchup.held,
        primary_rate,
    );
    let selector = format!("{kind}:{idx}");

    div()
        .id(SharedString::from(format!("matchup-{kind}-{idx}")))
        .debug_selector(move || selector.clone())
        .role(Role::ListItem)
        .aria_label(label)
        .flex()
        .items_center()
        .gap(SP_2)
        .px(SP_2)
        .py(SP_1)
        .border_b_1()
        .border_color(theme.border)
        .child(faces)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .font_features(theme::tabular())
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x(SP_2)
                        .text_size(FS_SM)
                        .child(text(format!("{}戦", matchup.battles)))
                        .child(
                            text(format!("突破 {}", matchup.broken))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if matchup.broken > 0 {
                                    theme.danger
                                } else {
                                    theme.muted
                                }),
                        )
                        .child(
                            text(format!("防衛 {}", matchup.held))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if matchup.held > 0 {
                                    theme.ok
                                } else {
                                    theme.muted
                                }),
                        )
                        .child(
                            text(primary_rate)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rate_color),
                        ),
                )
                .child(
                    div()
                        .text_size(FS_CAPTION)
                        .text_color(theme.muted)
                        .child(text(format!(
                            "最終 {}",
                            defense::short_day(&matchup.last_day)
                        ))),
                ),
        )
}

/// Overall 24-hour attack distribution chart (neutral tones; no accent surface fill).
fn hourly_section(theme: &Theme, hourly: &HourlyDistribution) -> Div {
    let aside_text = if hourly.excluded() > 0 {
        format!(
            "時刻特定 {}件・除外 {}件（2時間超/不明）",
            hourly.timed,
            hourly.excluded()
        )
    } else {
        format!("時刻特定 {}件", hourly.timed)
    };
    let aside = widgets::quiet(theme, aside_text)
        .text_size(FS_CAPTION)
        .font_weight(FontWeight::NORMAL)
        .font_features(theme::tabular())
        .into_any_element();

    let body = if hourly.timed == 0 {
        widgets::quiet(
            theme,
            "時刻を特定できた防衛戦（2時間以内の誤差）がまだありません。",
        )
    } else {
        let max = hourly.max_count().max(1);
        let bars = (0..24usize).map(|hour| {
            let count = hourly.hours[hour];
            let bar_height = if count == 0 {
                2.
            } else {
                ((count as f32 / max as f32) * BAR_MAX_HEIGHT).clamp(4., BAR_MAX_HEIGHT)
            };
            let bar_color = if count == 0 {
                theme.border
            } else if count == max {
                theme.on_surface
            } else {
                theme.muted
            };
            let label = format!("{hour:02}時台: {count}回");
            let tick = if hour % 3 == 0 {
                format!("{hour}")
            } else {
                String::new()
            };
            div()
                .id(SharedString::from(format!("hour-{hour}")))
                .debug_selector(move || format!("hour:{hour}"))
                .role(Role::Group)
                .aria_label(label.clone())
                .tooltip(widgets::tooltip(label))
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(2.))
                .child(
                    div()
                        .h(px(14.))
                        .flex()
                        .items_end()
                        .justify_center()
                        .text_size(px(10.))
                        .font_features(theme::tabular())
                        .text_color(if count == max {
                            theme.on_surface
                        } else {
                            theme.muted
                        })
                        .when(count > 0, |el| el.child(format!("{count}"))),
                )
                .child(
                    div()
                        .h(px(BAR_MAX_HEIGHT))
                        .w_full()
                        .flex()
                        .items_end()
                        .child(
                            div()
                                .w_full()
                                .h(px(bar_height))
                                .rounded(px(2.))
                                .bg(bar_color),
                        ),
                )
                .child(
                    div()
                        .h(px(14.))
                        .text_size(px(10.))
                        .font_features(theme::tabular())
                        .text_color(theme.muted)
                        .child(tick),
                )
        });

        let peaks = defense::format_peak_hours(hourly, 3).map(|peaks| {
            div()
                .mt(SP_2)
                .text_size(FS_SM)
                .font_features(theme::tabular())
                .child(text(format!("よく攻められる時間帯: {peaks}")))
        });

        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .debug_selector(|| "hourly-chart".to_owned())
                    .flex()
                    .items_end()
                    .gap(px(2.))
                    .w_full()
                    .px(SP_2)
                    .py(SP_2)
                    .border_1()
                    .border_color(theme.border)
                    .rounded(RADIUS_SM)
                    .bg(theme.wash_base)
                    .children(bars),
            )
            .children(peaks)
    };

    div()
        .flex()
        .flex_col()
        .mb(SP_4)
        .child(group(theme, "攻撃時間帯の分布", Some(aside)))
        .child(body)
}

/// One opponent row under "相手別の攻撃時間帯".
fn attacker_row(
    theme: &Theme,
    idx: usize,
    stat: &AttackerStat,
    shown: &Shown,
) -> gpui::Stateful<Div> {
    let who = match shown {
        Shown::Anonymous => div()
            .text_color(theme.muted)
            .child(text("匿名（まとめ）"))
            .into_any_element(),
        Shown::Named(name) => div()
            .truncate()
            .child(text(name.clone()))
            .into_any_element(),
        Shown::Drawn(picture, wide, player_id) => {
            plate_picture(picture.clone(), *wide, &format!("プレイヤー#{player_id}"))
        }
    };

    let hours_text = match defense::format_peak_hours(&stat.hourly, 3) {
        Some(peaks) if stat.hourly.excluded() > 0 => {
            format!("時間帯: {peaks}（除外 {}件）", stat.hourly.excluded())
        }
        Some(peaks) => format!("時間帯: {peaks}"),
        None => format!("時間帯: 不明（{}件）", stat.hourly.excluded()),
    };

    let recent_text = match &stat.last_fought {
        Some(fought) => format!("直近 {}", view::fought_at(fought)),
        None => format!("直近 登録 {}", view::kept_at(&stat.last_seen_at)),
    };

    let who_label = match shown {
        Shown::Anonymous => "匿名（まとめ）".to_owned(),
        Shown::Named(name) => name.clone(),
        Shown::Drawn(_, _, player_id) => format!("プレイヤー#{player_id}"),
    };
    let label = format!(
        "{who_label}: {}戦 防衛{}勝 {}敗 {hours_text} {recent_text}",
        stat.battles, stat.defense_wins, stat.opponent_wins
    );

    div()
        .id(SharedString::from(format!("attacker-row-{idx}")))
        .debug_selector(move || format!("attacker:{idx}"))
        .role(Role::ListItem)
        .aria_label(label)
        .flex()
        .flex_col()
        .gap(SP_1)
        .py(SP_2)
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(SP_2)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(FS_SM)
                        .child(who),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(SP_2)
                        .text_size(FS_SM)
                        .font_features(theme::tabular())
                        .child(text(format!("{}戦", stat.battles)))
                        .child(
                            text(format!("防衛 {}勝", stat.defense_wins))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.ok),
                        )
                        .child(
                            text(format!("{}敗", stat.opponent_wins))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.danger),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(SP_3)
                .gap_y(px(2.))
                .text_size(FS_CAPTION)
                .text_color(theme.muted)
                .font_features(theme::tabular())
                .child(text(hours_text))
                .child(text(recent_text)),
        )
}

/// Six student icons in one non-wrapping row: 4 strikers, a gap, then 2 specials.
fn team_faces(
    theme: &Theme,
    names: &HashMap<i64, String>,
    key_prefix: &str,
    team: &[i64; 6],
) -> Div {
    let faces = team.iter().copied().enumerate().map(|(slot, student)| {
        face(theme, names, format!("{key_prefix}-{slot}"), student, SMALL)
            .when(slot == 4, |el| el.ml(SP_2))
    });
    div().flex().flex_none().gap(SP_1).children(faces)
}

/// Accessible comma-separated student list for a 6-student team.
fn team_label(names: &HashMap<i64, String>, team: &[i64; 6]) -> String {
    team.iter()
        .map(|student| name_of(names, *student))
        .collect::<Vec<_>>()
        .join("、")
}
