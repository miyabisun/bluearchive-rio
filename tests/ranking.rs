//! Reading the tactical challenge ranking list (戦術対抗戦詳細 → 順位リスト) from game
//! screenshots: every visible complete row is read accurately or rejected, with yellow normal
//! stars (1..=5) and blue unique-weapon stars (1..=4) distinguished strictly, mid-transition
//! blink frames rejected as `None`, named players yielding profile icon PNGs, and anonymous
//! "?" rows never storing a profile icon.
//!
//! Fixtures live in `tests/fixtures/` outside the repository because they contain real game
//! screenshots; tests return early when a fixture is absent so `cargo test --locked` still
//! passes in fixtureless environments.

use std::path::Path;

use bluearchive_rio::{
    history::Reader,
    ranking::{ExposedUnit, PROFILE_ICON_SIZE, RankingRow, RankingTracker, RowStatus, ShownRow},
};
use image::{GenericImageView, Rgb, RgbImage, imageops};

fn screen_opt(name: &str) -> Option<RgbImage> {
    let path = format!("tests/fixtures/{name}.png");
    if !Path::new(&path).exists() {
        return None;
    }
    Some(
        image::open(&path)
            .unwrap_or_else(|error| panic!("{path}: {error}"))
            .to_rgb8(),
    )
}

fn drawn(screen: &RgbImage, width: u32) -> RgbImage {
    let height = (screen.height() as f32 * width as f32 / screen.width() as f32).round() as u32;
    imageops::resize(screen, width, height, imageops::FilterType::Triangle)
}

/// Summary tuple excluding raw plate/icon bytes for concise row assertions:
/// `(rank, is_named, has_icon, d1, sp1, sp2)`.
type RowSummary = (
    u32,
    bool,
    bool,
    ExposedUnit,
    Option<ExposedUnit>,
    Option<ExposedUnit>,
);

fn summarize(row: &RankingRow) -> RowSummary {
    (
        row.rank,
        row.plate.is_some(),
        row.profile_icon.is_some(),
        row.d1,
        row.sp1,
        row.sp2,
    )
}

fn assert_complete_rows(shown: &[ShownRow], expected: &[RowSummary], label: &str) {
    assert_eq!(shown.len(), expected.len(), "{label}: complete row count");
    for (idx, (s, exp)) in shown.iter().zip(expected).enumerate() {
        let got = s.row.as_ref().map(summarize);
        assert_eq!(got, Some(*exp), "{label}: row {idx} (top {:.1})", s.top);
    }
}

#[test]
fn top_rows_read_blue_weapon_and_yellow_normal_stars_and_merge() {
    let (Some(blue_frame), Some(yellow_frame)) =
        (screen_opt("ranking_top_0"), screen_opt("ranking_top_1"))
    else {
        return;
    };
    let reader = Reader::new();
    let rows_blue = reader.ranking(&blue_frame).expect("ranking_top_0 reads");
    let rows_yellow = reader.ranking(&yellow_frame).expect("ranking_top_1 reads");

    assert_eq!(rows_blue.len(), 2, "2 complete rows visible at top");
    assert_eq!(rows_yellow.len(), 2, "2 complete rows visible at top");

    // Verify rank 1 & 2 blue weapon stars on top_0 and yellow normal stars on top_1.
    let r1_b = rows_blue[0].row.as_ref().expect("rank 1 blue");
    let r2_b = rows_blue[1].row.as_ref().expect("rank 2 blue");
    let r1_y = rows_yellow[0].row.as_ref().expect("rank 1 yellow");
    let r2_y = rows_yellow[1].row.as_ref().expect("rank 2 yellow");

    assert_eq!(r1_b.rank, 1);
    assert_eq!(r2_b.rank, 2);
    assert_eq!(r1_b.d1.star, None);
    assert_eq!(r1_b.d1.weapon, Some(4));
    assert_eq!(r1_b.sp1.and_then(|u| u.weapon), Some(3));
    assert_eq!(r1_b.sp2.and_then(|u| u.weapon), Some(3));
    assert_eq!(r2_b.d1.star, None);
    assert_eq!(r2_b.d1.weapon, Some(3));
    // Specials are canonicalized by ascending student id (20016 has weapon 3, 20053 has weapon 2).
    assert_eq!(r2_b.sp1.and_then(|u| u.weapon), Some(3));
    assert_eq!(r2_b.sp2.and_then(|u| u.weapon), Some(2));

    assert_eq!(r1_y.d1.star, Some(5));
    assert_eq!(r1_y.d1.weapon, None);
    assert_eq!(r2_y.d1.star, Some(5));
    assert_eq!(r2_y.d1.weapon, None);

    // Named players carry a valid 80x80 profile icon PNG.
    for row in [r1_b, r2_b] {
        assert!(row.plate.is_some(), "named player has plate");
        let icon_bytes = row.profile_icon.as_ref().expect("named player has icon");
        let decoded = image::load_from_memory(icon_bytes).expect("valid PNG icon");
        assert_eq!(decoded.dimensions(), (PROFILE_ICON_SIZE, PROFILE_ICON_SIZE));
    }

    // Multi-frame merging via RankingTracker confirms both yellow star and blue weapon star.
    let mut tracker = RankingTracker::new();
    let s1 = tracker.see(&rows_blue);
    assert!(s1.updated.is_empty());
    let s2 = tracker.see(&rows_blue);
    assert_eq!(s2.updated.len(), 2);
    assert_eq!(s2.observed_count, 2);
    assert!(
        s2.visible
            .iter()
            .all(|(_, st)| *st == RowStatus::WaitingStar)
    );

    let s3 = tracker.see(&rows_yellow);
    assert_eq!(s3.updated.len(), 2);
    assert!(s3.visible.iter().all(|(_, st)| *st == RowStatus::Complete));
    let merged1 = tracker.entry(1).expect("rank 1 merged");
    assert_eq!(merged1.d1.star, Some(5));
    assert_eq!(merged1.d1.weapon, Some(4));
    let merged2 = tracker.entry(2).expect("rank 2 merged");
    assert_eq!(merged2.d1.star, Some(5));
    assert_eq!(merged2.d1.weapon, Some(3));
}

#[test]
fn anonymous_row_never_extracts_profile_icon_and_reads_stars() {
    let Some(frame) = screen_opt("ranking_45") else {
        return;
    };
    let reader = Reader::new();
    let shown = reader.ranking(&frame).expect("ranking_45 reads");
    assert_eq!(shown.len(), 2, "ranks 4 and 5 visible in full");

    let r4 = shown[0].row.as_ref().expect("rank 4 reads");
    let r5 = shown[1].row.as_ref().expect("rank 5 reads");
    assert_eq!(r4.rank, 4);
    assert!(r4.plate.is_some(), "rank 4 is named");
    assert!(r4.profile_icon.is_some(), "rank 4 extracts profile icon");
    assert_eq!(r4.d1.weapon, Some(3));

    assert_eq!(r5.rank, 5);
    assert!(r5.plate.is_none(), "rank 5 is anonymous");
    assert!(
        r5.profile_icon.is_none(),
        "anonymous '?' row must NEVER extract or store a profile icon"
    );
    assert_eq!(r5.d1.weapon, Some(2));
}

#[test]
fn mid_low_and_end_fixtures_read_ranks_up_to_100_and_reject_faded_stars() {
    let reader = Reader::new();

    if let Some(mid0) = screen_opt("ranking_mid_0")
        && let Some(mid2) = screen_opt("ranking_mid_2")
    {
        let r0 = reader.ranking(&mid0).expect("ranking_mid_0 reads");
        let r2 = reader.ranking(&mid2).expect("ranking_mid_2 reads");
        assert_eq!(r0.len(), 1, "rank 7 complete in mid_0");
        assert_eq!(r2.len(), 1, "rank 7 complete in mid_2");
        let row0 = r0[0].row.as_ref().expect("rank 7 blue");
        let row2 = r2[0].row.as_ref().expect("rank 7 yellow");
        assert_eq!(row0.rank, 7);
        assert_eq!(row2.rank, 7);
        assert!(row0.plate.is_some() && row0.profile_icon.is_some());
        assert_eq!(row0.d1.weapon, Some(3));
        assert_eq!(row2.d1.star, Some(5));
        assert!(row0.same_entry(row2));
    }

    if let Some(low0) = screen_opt("ranking_low_0")
        && let Some(low1) = screen_opt("ranking_low_1")
    {
        let r0 = reader.ranking(&low0).expect("ranking_low_0 reads");
        let r1 = reader.ranking(&low1).expect("ranking_low_1 reads");
        assert_eq!(r0.len(), 2, "ranks 27 and 28 complete");
        assert_eq!(r1.len(), 2, "ranks 27 and 28 complete");
        let r27_y = r0[0].row.as_ref().expect("rank 27 yellow");
        let r28_y = r0[1].row.as_ref().expect("rank 28 yellow");
        let r27_b = r1[0].row.as_ref().expect("rank 27 blue");
        let r28_b = r1[1].row.as_ref().expect("rank 28 blue");

        assert_eq!(r27_y.rank, 27);
        assert!(r27_y.plate.is_some() && r27_y.profile_icon.is_some());
        assert_eq!(r27_y.d1.star, Some(5));
        assert_eq!(r27_b.d1.weapon, Some(1));

        assert_eq!(r28_y.rank, 28);
        assert!(r28_y.plate.is_none() && r28_y.profile_icon.is_none());
        assert!(r28_b.plate.is_none() && r28_b.profile_icon.is_none());
        assert_eq!(r28_y.d1.star, Some(5));
        assert_eq!(r28_b.d1.weapon, Some(4));
    }

    if let Some(end0) = screen_opt("ranking_end_0")
        && let Some(end1) = screen_opt("ranking_end_1")
    {
        let r0 = reader.ranking(&end0).expect("ranking_end_0 reads");
        let r1 = reader.ranking(&end1).expect("ranking_end_1 reads");
        assert_eq!(r0.len(), 2, "ranks 99 and 100 complete");
        assert_eq!(r1.len(), 2, "ranks 99 and 100 complete");
        let r99 = r0[0].row.as_ref().expect("rank 99");
        let r100 = r0[1].row.as_ref().expect("rank 100");
        assert_eq!(r99.rank, 99);
        assert_eq!(r99.d1.weapon, Some(3));
        assert_eq!(r100.rank, 100);
        assert_eq!(r100.d1.weapon, Some(1));
        assert!(r99.plate.is_some() && r99.profile_icon.is_some());
        assert!(r100.plate.is_some() && r100.profile_icon.is_some());

        // Mid-transition faded frame (ranking_end_1): stars MUST be rejected as None,
        // while rank, player, and students still read cleanly.
        let r99_fade = r1[0].row.as_ref().expect("rank 99 faded frame");
        let r100_fade = r1[1].row.as_ref().expect("rank 100 faded frame");
        assert_eq!(r99_fade.rank, 99);
        assert_eq!(r99_fade.d1.star, None);
        assert_eq!(r99_fade.d1.weapon, None);
        assert_eq!(r99_fade.sp1.and_then(|u| u.star), None);
        assert_eq!(r99_fade.sp1.and_then(|u| u.weapon), None);
        assert_eq!(r99_fade.sp2.and_then(|u| u.star), None);
        assert_eq!(r99_fade.sp2.and_then(|u| u.weapon), None);
        assert_eq!(r100_fade.rank, 100);
        assert_eq!(r100_fade.d1.star, None);
        assert_eq!(r100_fade.d1.weapon, None);
    }
}

#[test]
fn other_window_sizes_read_the_same_or_nothing() {
    let reader = Reader::new();
    let fixtures = [
        "ranking_top_0",
        "ranking_top_1",
        "ranking_45",
        "ranking_low_0",
        "ranking_end_0",
    ];
    let widths = [1280, 1500, 1600, 1760, 1920, 2222];
    let must_read = [1600, 1920];

    for name in fixtures {
        let Some(native) = screen_opt(name) else {
            return;
        };
        let baseline = reader
            .ranking(&native)
            .unwrap_or_else(|| panic!("{name}: native reads"));
        let expected: Vec<RowSummary> = baseline
            .iter()
            .map(|s| summarize(s.row.as_ref().expect("native row reads")))
            .collect();

        for width in widths {
            let scaled = drawn(&native, width);
            let shown = reader
                .ranking(&scaled)
                .unwrap_or_else(|| panic!("{name} at {width}: screen recognized"));
            if must_read.contains(&width) {
                assert_complete_rows(&shown, &expected, &format!("{name}@{width}"));
            } else {
                assert_eq!(shown.len(), expected.len(), "{name}@{width}: row count");
                for (s, exp) in shown.iter().zip(&expected) {
                    if let Some(row) = &s.row {
                        let got = summarize(row);
                        assert_eq!(
                            (got.0, got.1, got.2, got.3.student),
                            (exp.0, exp.1, exp.2, exp.3.student),
                            "{name}@{width}: rank/identity/D1 never misread"
                        );
                        // Stars may be None at extreme shrink, but must NEVER be wrong.
                        assert!(
                            got.3.star.is_none() || got.3.star == exp.3.star,
                            "{name}@{width}: D1 star misread: {:?} vs {:?}",
                            got.3.star,
                            exp.3.star
                        );
                        assert!(
                            got.3.weapon.is_none() || got.3.weapon == exp.3.weapon,
                            "{name}@{width}: D1 weapon misread: {:?} vs {:?}",
                            got.3.weapon,
                            exp.3.weapon
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn other_screens_and_inactive_reward_tab_are_rejected() {
    let reader = Reader::new();
    assert_eq!(reader.ranking(&RgbImage::new(1920, 1080)), None, "black");

    for other in ["history", "list", "opponent", "formation", "standby"] {
        if let Some(frame) = screen_opt(other) {
            assert_eq!(reader.ranking(&frame), None, "{other} is not ranking");
        }
    }

    let Some(ranking) = screen_opt("ranking_top_0") else {
        return;
    };
    // Too small a window is rejected.
    assert_eq!(reader.ranking(&drawn(&ranking, 1024)), None, "too small");

    // Simulate switching to the "報酬詳細" tab: left tab becomes inactive cyan and right tab
    // becomes active white.
    let mut reward_tab = ranking.clone();
    for y in 285..345 {
        for x in 250..500 {
            reward_tab.put_pixel(x, y, Rgb([169, 224, 244]));
        }
        for x in 1240..1490 {
            reward_tab.put_pixel(x, y, Rgb([255, 255, 255]));
        }
    }
    assert_eq!(
        reader.ranking(&reward_tab),
        None,
        "reward details tab must be rejected"
    );

    // Existing readers must not mistake the ranking modal for any other screen.
    assert!(!reader.titled(&ranking), "not a battle record");
    assert!(reader.list(&ranking).is_none(), "not the battle list");
    assert!(reader.front(&ranking).is_none(), "not opponent dialog");
    assert!(reader.formation(&ranking).is_none(), "not formation dialog");
    assert!(reader.standby(&ranking).is_none(), "not standby screen");
}

#[test]
fn ranking_plate_matches_battle_record_plate_for_same_player() {
    let (Some(ranking), Some(history)) = (screen_opt("ranking_top_0"), screen_opt("history"))
    else {
        return;
    };
    let reader = Reader::new();
    let rows = reader.ranking(&ranking).expect("ranking reads");
    let battle = reader.read(&history).expect("history reads");
    let rank2_plate = rows[1]
        .row
        .as_ref()
        .and_then(|r| r.plate.as_ref())
        .expect("rank 2 named plate");
    let rank1_plate = rows[0]
        .row
        .as_ref()
        .and_then(|r| r.plate.as_ref())
        .expect("rank 1 named plate");
    let attacker_plate = battle.attacker.plate.as_ref().expect("attacker plate");

    assert!(
        rank2_plate.same(attacker_plate),
        "same player plate matches across ranking and battle record"
    );
    assert!(
        !rank1_plate.same(attacker_plate),
        "different player plate does not match"
    );
    for width in [1280, 1600, 1920] {
        let rows_scaled = reader
            .ranking(&drawn(&ranking, width))
            .unwrap_or_else(|| panic!("ranking reads at {width}"));
        let r2_scaled = rows_scaled[1]
            .row
            .as_ref()
            .and_then(|r| r.plate.as_ref())
            .unwrap_or_else(|| panic!("rank 2 plate at {width}"));
        let r1_scaled = rows_scaled[0]
            .row
            .as_ref()
            .and_then(|r| r.plate.as_ref())
            .unwrap_or_else(|| panic!("rank 1 plate at {width}"));
        assert!(
            r2_scaled.same(attacker_plate) && attacker_plate.same(r2_scaled),
            "same player ranking plate at {width} matches battle record plate"
        );
        assert!(
            !r1_scaled.same(attacker_plate) && !attacker_plate.same(r1_scaled),
            "different player ranking plate at {width} does not match battle record plate"
        );
    }
}
