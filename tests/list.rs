//! Reading the list of battle records (戦闘履歴, the dialog that lists the battles) from a
//! screen: a row is read right or not at all. The fixtures are a 2370×1333 window's lists,
//! blacked out around the parts read; other window sizes are drawn from them. They show
//! players' names, so the repository does not hold them: they lie in `tests/fixtures/` where
//! Rio is developed, and these tests fail without them.

use bluearchive_rio::{
    history::Reader,
    list::{self, Row, Shown, Unit},
};
use image::{RgbImage, imageops};

fn screen(name: &str) -> RgbImage {
    let path = format!("tests/fixtures/{name}.png");
    image::open(&path)
        .unwrap_or_else(|error| panic!("{path} (kept out of the repository): {error}"))
        .to_rgb8()
}

/// A screen as a window `width` wide draws it.
fn drawn(screen: &RgbImage, width: u32) -> RgbImage {
    let height = (screen.height() as f32 * width as f32 / screen.width() as f32).round() as u32;
    imageops::resize(screen, width, height, imageops::FilterType::Triangle)
}

/// A Full HD screen, a window on one, the least width read (1280) and some between.
const WIDTHS: [u32; 8] = [1280, 1500, 1520, 1600, 1760, 1830, 1920, 2222];
/// The widths every row must read at.
const READ: [u32; 3] = [1280, 1600, 1920];

/// What a row tells but for the opponent's name: defended or attacked, won or lost, whether
/// the opponent has a name, and the time.
type Told = (bool, bool, bool, u32, Unit);

fn told(row: &Row) -> Told {
    (
        row.attacked,
        row.won,
        row.opponent.is_some(),
        row.ago.count,
        row.ago.unit,
    )
}

/// The list at its top: three rows whole, the fourth cut by the list's end. The user
/// defended thrice: won against an anonymous player 5 minutes ago, lost 2 hours ago and won
/// 5 hours ago against players with names.
const TOP: [(f32, Told); 3] = [
    (398.0, (false, true, false, 5, Unit::Minute)),
    (573.0, (false, false, true, 2, Unit::Hour)),
    (747.0, (false, true, true, 5, Unit::Hour)),
];

/// The list scrolled by 22 pixels: the first row cut by the list's top, two rows whole (a
/// defense won 22 hours ago, and one won against an anonymous player 23 hours ago), the
/// fourth cut by the list's end.
const SCROLLED: [(f32, Told); 2] = [
    (551.0, (false, true, true, 22, Unit::Hour)),
    (726.0, (false, true, false, 23, Unit::Hour)),
];

/// Another list, scrolled: two attacks won 21 hours ago, the first against an anonymous
/// player. No reference is cut from this screen, and none of the others shows a "1": its
/// reference is drawn from the countdown's digits (see `make_refs`).
const ATTACKS: [(f32, Told); 2] = [
    (560.0, (true, true, false, 21, Unit::Hour)),
    (735.0, (true, true, true, 21, Unit::Hour)),
];

/// The list right after a battle: the attack just won tells "0分前", under attacks 2 and 5
/// minutes old. No reference is cut from this screen either.
const FRESH: [(f32, Told); 3] = [
    (398.0, (true, true, true, 0, Unit::Minute)),
    (572.0, (true, true, true, 2, Unit::Minute)),
    (747.0, (true, false, true, 5, Unit::Minute)),
];

/// Three attacks 2, 3 and 6 minutes old, the last two against one player. No reference is
/// cut from this screen, and no screen the references are cut from shows a "6".
const SIX: [(f32, Told); 3] = [
    (398.0, (true, true, true, 2, Unit::Minute)),
    (573.0, (true, true, true, 3, Unit::Minute)),
    (747.0, (true, false, true, 6, Unit::Minute)),
];

/// The list's end: three attacks won 6 days ago. The reference of "日" is cut from another
/// screen of the same list, scrolled elsewhere.
const END: [(f32, Told); 3] = [
    (509.0, (true, true, true, 6, Unit::Day)),
    (684.0, (true, true, true, 6, Unit::Day)),
    (858.0, (true, true, true, 6, Unit::Day)),
];

fn assert_rows(shown: &[Shown], rows: &[(f32, Told)], what: &str) {
    let tops: Vec<f32> = shown.iter().map(|shown| shown.top.round()).collect();
    let expected: Vec<f32> = rows.iter().map(|(top, _)| *top).collect();
    assert_eq!(tops, expected, "{what}: the rows in full sight");
    for (shown, (top, row)) in shown.iter().zip(rows) {
        let read = shown.row.as_ref().map(told);
        assert_eq!(read, Some(*row), "{what}: the row at {top}");
    }
}

#[test]
fn the_rows_in_full_sight_are_read() {
    let reader = Reader::new();
    let shown = reader.list(&screen("list")).expect("the list");
    assert_rows(&shown, &TOP, "the list at its top");
    let shown = reader.list(&screen("list-scrolled")).expect("the list");
    assert_rows(&shown, &SCROLLED, "the list scrolled");
    let shown = reader.list(&screen("list-attacks")).expect("the list");
    assert_rows(&shown, &ATTACKS, "a list of attacks");
    let shown = reader.list(&screen("list-fresh")).expect("the list");
    assert_rows(&shown, &FRESH, "the list right after a battle");
    let shown = reader.list(&screen("list-six")).expect("the list");
    assert_rows(&shown, &SIX, "a row six minutes old");
    let shown = reader.list(&screen("list-end")).expect("the list");
    assert_rows(&shown, &END, "rows days old, at the list's end");
}

#[test]
fn two_rows_of_two_players_show_two_names() {
    let reader = Reader::new();
    let shown = reader.list(&screen("list")).expect("the list");
    let name = |at: usize| {
        let row = shown[at].row.as_ref().expect("the row reads");
        row.opponent.clone().expect("an opponent with a name")
    };
    assert!(!name(1).same(&name(2)), "two players");
    assert!(name(1).same(&name(1)), "one player");
    // Two rows of one player.
    let shown = reader.list(&screen("list-six")).expect("the list");
    let name = |at: usize| {
        let row = shown[at].row.as_ref().expect("the row reads");
        row.opponent.clone().expect("an opponent with a name")
    };
    assert!(name(1).same(&name(2)), "one player on two rows");
    assert!(!name(0).same(&name(1)), "and another");
}

#[test]
fn other_window_sizes_read_the_same_or_nothing() {
    let reader = Reader::new();
    let lists = [
        ("list", &TOP[..]),
        ("list-scrolled", &SCROLLED[..]),
        ("list-attacks", &ATTACKS[..]),
        ("list-fresh", &FRESH[..]),
        ("list-six", &SIX[..]),
        ("list-end", &END[..]),
    ];
    for (name, rows) in lists {
        let screen = screen(name);
        for width in WIDTHS {
            let shown = reader
                .list(&drawn(&screen, width))
                .unwrap_or_else(|| panic!("{name} at {width}: the list"));
            assert_eq!(shown.len(), rows.len(), "{name} at {width}: the rows");
            for (shown, (top, row)) in shown.iter().zip(rows) {
                assert!(
                    (shown.top - top).abs() <= 2.0,
                    "{name} at {width}: the row at {top} lies at {}",
                    shown.top
                );
                let read = shown.row.as_ref().map(told);
                if READ.contains(&width) {
                    assert_eq!(read, Some(*row), "{name} at {width}: the row at {top}");
                } else {
                    assert!(
                        read.is_none() || read == Some(*row),
                        "{name} at {width}: the row at {top} read wrong: {read:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn the_row_pressed_is_the_one_under_the_games_ring() {
    // The game draws a white ring where a press lands. Here it lies on the second row's
    // button, the list still lit.
    let lit = screen("list-pressed");
    let rows = Reader::new().list(&lit).expect("the list");
    let tops: Vec<f32> = rows.iter().map(|row| row.top).collect();
    assert_eq!(tops.len(), 3);
    assert_eq!(list::pressed(&lit, &tops), Some(1));
    // On the first row's, the list dimmed under the record that comes up: no row shows in
    // full then, and the tops are those of the rows told before.
    let dimmed = screen("list-pressed-dim");
    assert_eq!(Reader::new().list(&dimmed), Some(vec![]));
    assert_eq!(list::pressed(&dimmed, &[398.0, 572.0, 747.0]), Some(0));
    assert_eq!(
        list::pressed(&screen("list-six"), &[398.0, 572.0, 747.0]),
        None,
        "no press"
    );
    // The row cut by the list's top has no button in sight there.
    assert_eq!(list::pressed(&lit, &[223.0, 398.0]), None);
    for width in READ {
        let (lit, dimmed) = (drawn(&lit, width), drawn(&dimmed, width));
        assert_eq!(list::pressed(&lit, &tops), Some(1), "{width} wide");
        assert_eq!(
            list::pressed(&dimmed, &[398.0, 572.0, 747.0]),
            Some(0),
            "{width} wide"
        );
    }
}

#[test]
fn a_record_is_not_a_list_and_a_list_no_record() {
    let reader = Reader::new();
    for record in ["history", "attacked"] {
        assert!(reader.list(&screen(record)).is_none(), "{record}: a record");
    }
    for list in ["list", "list-scrolled"] {
        let list = screen(list);
        assert!(!reader.titled(&list), "a list is no record");
        assert!(reader.read(&list).is_none());
    }
}

#[test]
fn four_by_three_1280x960_centered_modal_list_reads_all_rows() {
    let reader = Reader::new();
    let scaled = drawn(&screen("list"), 1280);
    // Embed the 1280x720 16:9 dialog vertically centered in a 1280x960 4:3 frame.
    let mut canvas = RgbImage::new(1280, 960);
    imageops::replace(
        &mut canvas,
        &scaled,
        0,
        ((960 - scaled.height()) / 2) as i64,
    );
    let shown = reader.list(&canvas).expect("4:3 1280x960 list reads");
    assert_eq!(shown.len(), TOP.len(), "4:3 1280x960 row count");
    for (shown, (top, row)) in shown.iter().zip(&TOP) {
        assert!(
            (shown.top - top).abs() <= 2.0,
            "4:3 1280x960 row at {top} lies at {}",
            shown.top
        );
        assert_eq!(
            shown.row.as_ref().map(told),
            Some(*row),
            "4:3 1280x960 row at {top}"
        );
    }
}

#[test]
fn four_by_three_1280x960_scroll_reobservation_keeps_read_state_stable() {
    use std::{
        path::Path,
        time::{Duration, Instant},
    };

    use bluearchive_rio::{
        history::{Battle, Fighter, Party, Plate},
        store::Store,
        watch::Listing,
    };
    use image::{GrayImage, Luma};

    let reader = Reader::new();
    let native = screen("list-six");
    let scaled_1280 = drawn(&native, 1280);
    let mut canvas = RgbImage::new(1280, 960);
    imageops::replace(
        &mut canvas,
        &scaled_1280,
        0,
        ((960 - scaled_1280.height()) / 2) as i64,
    );

    let native_rows = reader.list(&native).expect("native list-six reads");
    let rows_1280 = reader.list(&canvas).expect("1280x960 list-six reads");
    let pic_1280 = list::picture(&canvas).expect("1280x960 picture");
    assert_eq!(rows_1280.len(), 3);

    // Plates read at 1280x960 must match native plates on all 3 rows.
    for (idx, (n, s)) in native_rows.iter().zip(&rows_1280).enumerate() {
        let np = n.row.as_ref().and_then(|r| r.opponent.as_ref()).unwrap();
        let sp = s.row.as_ref().and_then(|r| r.opponent.as_ref()).unwrap();
        assert!(
            np.same(sp) && sp.same(np),
            "list-six row {idx} plate matches between native and 1280x960"
        );
    }

    // Seed all 3 rows from native frames and mark all 3 as read in SQLite.
    let store = Store::open(Path::new(":memory:")).unwrap();
    let mut listing = Listing::default();
    let start = Instant::now();
    let clock = 1_796_700_000i64;
    let pic_native = list::picture(&native).expect("native picture");
    let _ = listing
        .see(&store, &native_rows, &pic_native, Some(clock), clock, start)
        .unwrap();
    let seeded = listing
        .see(
            &store,
            &native_rows,
            &pic_native,
            Some(clock),
            clock,
            start + Duration::from_millis(50),
        )
        .unwrap()
        .expect("seeded marks");
    assert_eq!(seeded.len(), 3);
    let listed = store.listed(0).unwrap();
    assert_eq!(listed.len(), 3);
    for (idx, item) in listed.iter().enumerate() {
        let team = [10005, 10037, 16010, 10124, 20016, 20053].map(|student| Fighter {
            student,
            damage: 1000 + (idx as u32) * 100,
        });
        let b = Battle {
            attacker: Party { plate: None, team },
            defender: Party {
                plate: native_rows[idx]
                    .row
                    .as_ref()
                    .and_then(|r| r.opponent.clone()),
                team,
            },
            attacker_won: item.fight.won,
            user_attacked: item.fight.attacked,
        };
        let saved = store.keep(&b).unwrap();
        store.link(item.id, saved.id).unwrap();
    }

    // Re-observe at 1280x960 (simulating reopening / scrolling back to the same 3 rows).
    listing.miss(false);
    let m1 = listing
        .see(
            &store,
            &rows_1280,
            &pic_1280,
            Some(clock),
            clock + 1,
            start + Duration::from_secs(1),
        )
        .unwrap()
        .expect("1280x960 frame 1");
    assert!(
        m1.iter().all(|&(_, read)| read),
        "all 3 rows immediately read at 1280x960 frame 1"
    );
    let m2 = listing
        .see(
            &store,
            &rows_1280,
            &pic_1280,
            Some(clock),
            clock + 1,
            start + Duration::from_secs(1) + Duration::from_millis(50),
        )
        .unwrap()
        .expect("1280x960 frame 2");
    assert!(
        m2.iter().all(|&(_, read)| read),
        "all 3 rows stay read at 1280x960 frame 2"
    );
    assert_eq!(
        store.listed(0).unwrap().len(),
        3,
        "zero duplicates on 1280x960"
    );

    // Simulate 2 consecutive frames where row 1 has a garbled/occluded name plate at 1280x960
    // (fresh scroll landing, carried empty).
    let mut garbled_plate = GrayImage::new(72, 32);
    for y in 6..26 {
        for x in [8u32, 24, 40, 56] {
            garbled_plate.put_pixel(x, y, Luma([240]));
            garbled_plate.put_pixel(x + 1, y, Luma([240]));
        }
    }
    let mut flickered = rows_1280.clone();
    flickered[1].row.as_mut().unwrap().opponent = Some(Plate(garbled_plate));
    listing.miss(false);
    let f1 = listing
        .see(
            &store,
            &flickered,
            &pic_1280,
            Some(clock),
            clock + 2,
            start + Duration::from_secs(2),
        )
        .unwrap()
        .expect("flicker frame 1");
    let f2 = listing
        .see(
            &store,
            &flickered,
            &pic_1280,
            Some(clock),
            clock + 2,
            start + Duration::from_secs(2) + Duration::from_millis(50),
        )
        .unwrap()
        .expect("flicker frame 2");
    assert_eq!(
        f1.iter().filter(|&&(_, read)| read).count(),
        2,
        "intact rows stay read during flicker frame 1"
    );
    assert_eq!(
        f2.iter().filter(|&&(_, read)| read).count(),
        2,
        "intact rows stay read during flicker frame 2"
    );
    assert_eq!(
        store.listed(0).unwrap().len(),
        3,
        "zero duplicate list_rows inserted during 1-row flicker"
    );

    // Dimmed frame (50% brightness): list reads 0 rows and leaves DB/state undisturbed.
    let mut dimmed = canvas.clone();
    for px in dimmed.pixels_mut() {
        px.0 = px.0.map(|c| c / 2);
    }
    assert!(
        reader.list(&dimmed).is_none_or(|r| r.is_empty()),
        "dimmed 1280x960 frame yields no readable rows"
    );

    // Return to clean 1280x960 frame: all 3 rows remain read with zero duplicates.
    listing.miss(false);
    let recovered = listing
        .see(
            &store,
            &rows_1280,
            &pic_1280,
            Some(clock),
            clock + 3,
            start + Duration::from_secs(3),
        )
        .unwrap()
        .expect("recovered frame");
    assert_eq!(recovered.len(), 3);
    assert!(
        recovered.iter().all(|&(_, read)| read),
        "all 3 rows stay read after recovery"
    );
    assert_eq!(store.listed(0).unwrap().len(), 3);
}

#[test]
fn real_list_screen_auto_links_detail_first_battles_and_joins_boundary_chain() {
    use std::{
        path::Path,
        time::{Duration, Instant},
    };

    use bluearchive_rio::{
        history::{Battle, Fighter, Party},
        listing::{Fight, Sighting},
        store::Store,
        watch::Listing,
    };

    let reader = Reader::new();
    let frame = screen("list-fresh");
    let rows = reader.list(&frame).expect("list-fresh reads");
    let pic = list::picture(&frame).expect("list-fresh picture");
    assert_eq!(rows.len(), 3, "list-fresh shows 0m, 2m, 5m rows");

    let now_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let start = Instant::now();
    let after = |ms: u64| start + Duration::from_millis(ms);

    let team = |base: u32| {
        [10005, 10037, 16010, 10124, 20016, 20053].map(|student| Fighter {
            student,
            damage: base,
        })
    };
    let make_battle = |idx: usize, dmg: u32| {
        let r = rows[idx].row.as_ref().expect("row reads");
        Battle {
            attacker: Party {
                plate: None,
                team: team(dmg),
            },
            defender: Party {
                plate: r.opponent.clone(),
                team: team(dmg + 10),
            },
            attacker_won: r.won,
            user_attacked: r.attacked,
        }
    };

    // Seed an existing 2-row chain whose top edge is row 2 (5m ago) -> older battle (30m ago).
    let r2_data = rows[2].row.as_ref().expect("row 2 reads");
    let store = Store::open(Path::new(":memory:")).unwrap();
    let opp2 = store.opponent(r2_data.opponent.as_ref()).unwrap();
    let old_edge = store
        .list(&Sighting {
            fight: Fight {
                attacked: r2_data.attacked,
                won: r2_data.won,
                opponent: opp2,
            },
            range: r2_data.ago.range(now_epoch, now_epoch),
        })
        .unwrap();
    let older = store
        .list(&Sighting {
            fight: Fight {
                attacked: true,
                won: true,
                opponent: None,
            },
            range: (now_epoch - 31 * 60, now_epoch - 30 * 60),
        })
        .unwrap();
    store.join(old_edge, older).unwrap();
    let b2 = store.keep(&make_battle(2, 300)).unwrap().id;
    store.link(old_edge, b2).unwrap();

    // Detail-first battle for row 0 ("0分前", `seen_at = now_epoch`), unlinked in DB.
    let b0 = store.keep(&make_battle(0, 100)).unwrap().id;

    let mut listing = Listing::default();
    let _ = listing
        .see(&store, &rows, &pic, Some(now_epoch), now_epoch, start)
        .unwrap();
    let marks = listing
        .see(&store, &rows, &pic, Some(now_epoch), now_epoch, after(50))
        .unwrap()
        .expect("settled list-fresh marks");
    assert_eq!(
        marks.iter().map(|&(_, read)| read).collect::<Vec<_>>(),
        vec![true, false, true],
        "row 0 auto-links detail-first battle as read, row 1 stays unread, row 2 keeps read"
    );
    let listed = store.listed(0).unwrap();
    assert_eq!(listed.len(), 4, "2 new rows + 2 existing chain rows");
    let linked_b0 = listed
        .iter()
        .find(|r| r.battle == Some(b0))
        .expect("b0 auto-linked");
    let row1 = listed
        .iter()
        .find(|r| r.above == Some(linked_b0.id))
        .expect("row 1 under row 0");
    let edge = listed
        .iter()
        .find(|r| r.id == old_edge)
        .expect("old edge present");
    assert_eq!(
        edge.above,
        Some(row1.id),
        "2 new rows connect to existing boundary chain without scrolling"
    );
}
