//! The sub-tab the user sorts the students in (Tier表): those they use often into tiers, to
//! pick them quickly where a formation is put together, and those they cannot send into the
//! row of the barred (編成NG). The two do not depend on each other: a student of a tier who
//! is barred stands in both rows. The table's rows stand over a search for the students in
//! no row. Everything is done by a drag: into a row, from a row to another, and back onto
//! the list to take a student out of the row dragged from. A click does nothing.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Role, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};

use super::{
    Rio, Sub,
    students::{Dragged, TILE, grid_columns},
    theme::{self, FS_CAPTION, FS_SM, RADIUS_SM, SP_1, SP_2, SP_3, Theme},
    widgets::{self, text},
};
use crate::{
    Student,
    search::{self, Filter},
    tier::{self, Change, Row, Sorted},
};

/// The sides of a student's icon in a row of the table: smaller than in the list, a row
/// holds many.
const TIERED: Pixels = px(44.);
/// How tall a row is at the least: a student's icon and the row's own edges, whether
/// anybody is in it or not, so that nothing moves as the first student comes into it. And
/// how wide its plate.
const ROW: Pixels = px(44. + 5.);
const PLATE: Pixels = px(28.);
/// How much of the window's height the table takes at most before it scrolls by itself:
/// the students to sort keep their room.
const TABLE_MOST: f32 = 0.45;

/// The student whose tile is dragged and what dropping it onto a row of the table (none:
/// the list) changes; none for what changes nothing there (a place of the teams put
/// together, a row the student stands in already): no drop is taken then.
fn change(dragged: &dyn std::any::Any, onto: Option<Row>) -> Option<(i64, Change)> {
    match *dragged.downcast_ref::<Dragged>()? {
        Dragged::Student {
            id, from, sorted, ..
        } => tier::dropped(sorted, from, onto).map(|change| (id, change)),
        Dragged::Place(_) => None,
    }
}

impl Rio {
    /// Where a student stands in the table: her tier, and whether she is barred.
    fn sorted(&self, student: i64) -> Sorted {
        Sorted::of(&self.shown.tiers, &self.shown.barred, student)
    }

    /// The sub-tab: the table's rows (`Row::ALL`), the row that finds students, and the
    /// students in no row, who scroll.
    pub(super) fn tiers_tab(
        &mut self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Every student, the strikers before the specials and by name within each, to stand
        // in a row in that order.
        let roster = crate::cached_students();
        let all = tier::by_squad(search::found(roster, "", &Filter::default()));
        let nobody = self.shown.tiers.is_empty();
        let rows = Row::ALL.into_iter().enumerate().map(|(at, one)| {
            let students: Vec<&Student> = (all.iter().copied())
                .filter(|student| self.sorted(student.id).stands_in(one))
                .collect();
            // With nobody in any tier yet, the first row says how one comes into it.
            let hint = (nobody && at == 0).then_some("一覧の生徒をドラッグして入れます");
            self.table_row(theme, (at, one), &students, hint, cx)
        });
        let most = px(f32::from(window.viewport_size().height) * TABLE_MOST);
        let table = div()
            .id("tiers")
            .debug_selector(|| "tiers".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .max_h(most)
            .overflow_y_scroll()
            .children(rows);

        let finder = self.finder(Sub::Tiers);
        let query = finder.query.read(cx).text().to_owned();
        let found = search::found(roster, &query, &finder.filter);
        // Whoever stands in a row is there, not in the list.
        let unsorted: Rc<Vec<&'static Student>> = Rc::new(
            found
                .into_iter()
                .filter(|student| self.sorted(student.id) == Sorted::default())
                .collect(),
        );
        let cols = grid_columns(window);
        let row_count = unsorted.len().div_ceil(cols);
        let none = unsorted.is_empty();
        let scroll = finder.scroll.clone();
        let grid = gpui::uniform_list("tier-student-rows", row_count, move |range, _, _| {
            range
                .map(|row| {
                    let start = row * cols;
                    let end = (start + cols).min(unsorted.len());
                    let tiles = unsorted[start..end].iter().map(|student| {
                        let frame = Self::squad_colour(student.squad);
                        Self::tile(student, None, TILE, frame, Sorted::default()).cursor_grab()
                    });
                    div()
                        .flex()
                        .flex_none()
                        .w_full()
                        .h(TILE + SP_1)
                        .pb(SP_1)
                        .gap(SP_1)
                        .children(tiles)
                })
                .collect()
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .track_scroll(&scroll);
        let over = theme.wash_base;
        let students = div()
            .id("students")
            .debug_selector(|| "students".to_owned())
            .role(Role::List)
            .aria_label("Tier にも NG にも入れていない生徒")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .mt(SP_2)
            .when(!none, |list| list.child(grid))
            .when(none, |list| {
                list.child(widgets::quiet(theme, "当てはまる生徒がいません。"))
            })
            // A student dragged back onto the list leaves the row her tile came from.
            .can_drop(|dragged, _, _| change(dragged, None).is_some())
            .drag_over::<Dragged>(move |style, _, _, _| style.bg(over))
            .on_drop(cx.listener(|this, dragged: &Dragged, _, cx| {
                if let Some((student, change)) = change(dragged, None) {
                    this.sort(student, change, cx);
                }
            }));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(table)
            .child(self.finding(theme, Sub::Tiers, true, window, cx).mt(SP_3))
            .child(students)
            .into_any_element()
    }

    /// A row of the table, the `at`th from its top: its plate (a tier's letter on the
    /// tier's colour, NG on the colour of danger), then its students as given (`tier::by_squad`). What is
    /// dropped on it comes into the row, and stays in the other kind of row it stands in.
    fn table_row(
        &self,
        theme: &Theme,
        (at, row): (usize, Row),
        students: &[&Student],
        hint: Option<&'static str>,
        cx: &Context<Self>,
    ) -> Stateful<gpui::Div> {
        let name = row.name();
        let (plate, letters, label): (gpui::Hsla, gpui::Hsla, String) = match row {
            Row::Tier(tier) => (
                theme::tier_colour(tier),
                theme::ON_TIER.into(),
                format!("Tier {name}"),
            ),
            Row::Barred => (theme.danger, theme.surface, "編成NG".to_owned()),
        };
        let tiles = students.iter().map(|student| {
            let frame = Self::squad_colour(student.squad);
            let sorted = self.sorted(student.id);
            Self::tile(student, Some(row), TIERED, frame, sorted).cursor_grab()
        });
        let over = theme.wash_base;
        div()
            .id(("tier", at))
            .debug_selector(move || format!("tier:{name}"))
            .role(Role::List)
            .aria_label(label)
            .flex()
            .flex_none()
            .gap(SP_2)
            .py(px(2.))
            .min_h(ROW)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(PLATE)
                    .rounded(RADIUS_SM)
                    .bg(plate)
                    .text_size(if name.len() > 1 { FS_CAPTION } else { FS_SM })
                    .font_weight(FontWeight::BOLD)
                    .text_color(letters)
                    .child(text(name)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(SP_1)
                    .children(tiles)
                    .when_some(hint, |row, hint| {
                        row.child(
                            div()
                                .text_size(FS_CAPTION)
                                .text_color(theme.muted)
                                .child(text(hint)),
                        )
                    }),
            )
            .can_drop(move |dragged, _, _| change(dragged, Some(row)).is_some())
            .drag_over::<Dragged>(move |style, _, _, _| style.bg(over))
            .on_drop(cx.listener(move |this, dragged: &Dragged, _, cx| {
                if let Some((student, change)) = change(dragged, Some(row)) {
                    this.sort(student, change, cx);
                }
            }))
    }

    /// Keeps what a drop in the table changed of where a student stands: her tier, or
    /// whether she is barred (see `Core::rank` and `Core::bar`); a failure stays in the
    /// page until the next thing asked is kept.
    fn sort(&mut self, student: i64, change: Change, cx: &mut Context<Self>) {
        let kept = match change {
            Change::Tier(tier) => self.core.rank(student, tier),
            Change::Barred(barred) => self.core.bar(student, barred),
        };
        self.not_kept = kept.err();
        cx.notify();
    }
}
