//! Cuts the references the reader compares a battle record with from screens showing
//! one, into `data/`: the title, the attacker's sword and the defender's shield, the
//! digits of the damage labels, and the "?" picture and the name ("匿名") of an anonymous
//! player.
//!   cargo run --example make_refs
//! The screen is `tests/fixtures/history.png`: the attacker on the left, whose labels show
//! every digit. The right side's labels are left out: the tests read them. The "?" and "匿名"
//! are the defender's picture and name in `tests/fixtures/anonymous.png` (the name is the
//! word of the game, not a player's), the opponent's dialog's title
//! that of `tests/fixtures/opponent.png`, and the formation dialog's (it lies in the same
//! place) that of `tests/fixtures/formation.png`. The attack screen's title is that of
//! `tests/fixtures/standby.png`, and the letters of the strikers' and specials' names on
//! it and on `standby-seven.png` and `standby-nine.png` are added to the game's letters
//! the students' names are told by (`data/names/letters.*`, see `name`): those were copied
//! once from Aoi's glyph bank, and a letter cut from the screen Rio reads lies nearer
//! than one cut from Aoi's, most of all a kanji in a smaller window. (`standby-apart.png`
//! and `standby-empty.png` give none: the tests read them with letters they had no part
//! in.) The words of a place nobody stands in are those of `standby-empty.png`, and what
//! the button of a screen turned to the specials says is cut from `standby-special.png`.
//!
//! The letters of the time a row of the list of records tells ("5分前") are cut from the
//! rows of `tests/fixtures/list.png`, `list-scrolled.png` and `list-days.png`. Those rows
//! show the digits 0, 2, 3, 5 and 6 only: the others are drawn from the countdown the game
//! shows over the list
//! (`tests/fixtures/timer.png`, ten frames of it, the last digit 0 to 9), whose digits are
//! the same letters drawn bolder and smaller.
//!
//! With the folder of Noto Sans JP's fonts (`NotoSansJP-Bold.otf` from
//! [noto-cjk](https://github.com/notofonts/noto-cjk/tree/main/Sans/SubsetOTF/JP), under the
//! SIL Open Font License) the words Rio says over the game are drawn too, into `data/words`,
//! and with `NotoSansJP-Regular.otf` the glyphs the students' names are drawn with (see
//! `name`), into `data/names/glyphs.*`: one for every letter of the snapshot's names, so
//! they are drawn anew only when a student's name brings a new letter.
//!   cargo run --example make_refs -- <folder of the fonts>

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use bluearchive_rio::{
    guide::{ROWS_UNIT, Words},
    history::{self, digit_cells, icon_shape, role_shape, title_shape},
    list::{self, DIGIT_SIZE, DIGIT_WIDE, KANJI, KANJI_SIZE},
    name::{self, CELL, GLYPHS_ROW, PEN, TILE, TILES_ROW},
    opponent,
    ranking::{self, RANK_DIGIT_SIZE, RANK_KANJI_SIZE, STAR_DIGIT_SIZE},
    standby,
};
use image::{GrayImage, Luma, RgbImage, imageops};

/// The widths the digits are drawn at: a smaller window blurs them, and the references
/// are their mean over the sizes read. From the 2370 wide screen alone, 4 of the 88 widths
/// from 1500 to 2370 (every 10 pixels) left a digit unread; drawn so, 1 did.
const WIDTHS: [u32; 4] = [1500, 1800, 2100, 2370];

/// The damage of the fixture's left side, slot by slot.
const DAMAGE: [&str; 6] = ["60812", "156315", "720028", "516569", "543051", "0"];

/// The rows of the list's fixtures: a row's top, and the time it tells.
const LISTS: [(&str, &[(f32, &str)]); 3] = [
    (
        "list",
        &[(398.0, "5分前"), (573.0, "2時間前"), (747.0, "5時間前")],
    ),
    (
        "list-scrolled",
        &[
            (376.0, "20時間前"),
            (551.0, "22時間前"),
            (726.0, "23時間前"),
        ],
    ),
    (
        "list-days",
        &[(396.0, "6日前"), (570.0, "6日前"), (745.0, "6日前")],
    ),
];

/// A frame of the countdown in `timer.png`, and the columns and rows of it the digits lie
/// in.
const TIMER_FRAME: u32 = 65;
const TIMER_DIGITS: (u32, u32, u32, u32) = (40, 10, 132, 52);
/// The countdown's digits beside a row's: 0.86 as large, and bolder by 0.1 of a pixel's
/// edge. Measured on 2026-11-18 against the rows' own 0, 2, 3 and 5: drawn so, a countdown
/// digit lay 15.9 at most from the row's same digit and 33.1 at least from another; as it
/// is (0.91 as large), 24.4 and 39.5.
const TIMER_SCALE: f32 = 0.86;
const TIMER_BOLDER: f32 = 0.1;
/// The brightest channel of a row's letters and of the ground behind them.
const ROW_INK: (f32, f32) = (60.0, 241.0);

/// The mean of the pictures added, one for each of some letters.
struct Means {
    sums: Vec<Vec<u32>>,
    counts: Vec<u32>,
    size: (u32, u32),
}

impl Means {
    fn new(letters: usize, size: (u32, u32)) -> Self {
        Self {
            sums: vec![vec![0; (size.0 * size.1) as usize]; letters],
            counts: vec![0; letters],
            size,
        }
    }

    fn add(&mut self, letter: usize, picture: &GrayImage) {
        assert_eq!(picture.dimensions(), self.size);
        for (sum, pixel) in self.sums[letter].iter_mut().zip(picture.iter()) {
            *sum += u32::from(*pixel);
        }
        self.counts[letter] += 1;
    }

    /// The means side by side, of the letters up to the first that has no picture.
    fn strip(&self) -> GrayImage {
        let known = self.counts.iter().take_while(|count| **count > 0).count();
        assert!(
            self.counts[known..].iter().all(|count| *count == 0),
            "a letter before one that has pictures has none"
        );
        let (width, height) = self.size;
        GrayImage::from_fn(width * known as u32, height, |x, y| {
            let letter = (x / width) as usize;
            let at = (y * width + x % width) as usize;
            Luma([(self.sums[letter][at] / self.counts[letter]) as u8])
        })
    }
}

/// The last digit of a frame of the countdown as a row `scale` large would draw it: the
/// digits thinned to a row's weight, on a row's ground.
fn timer_digit(timer: &RgbImage, frame: u32, scale: f32) -> GrayImage {
    let (x0, y0, x1, y1) = TIMER_DIGITS;
    let (width, height) = (x1 - x0, y1 - y0);
    let value = |x: u32, y: u32| {
        let pixel = timer.get_pixel(x0 + x, frame * TIMER_FRAME + y0 + y);
        f32::from(pixel.0.into_iter().max().unwrap_or(0))
    };
    let mut values: Vec<f32> = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| value(x, y))
        .collect();
    values.sort_by(f32::total_cmp);
    let (letters, ground) = (values[values.len() / 50], values[values.len() / 2]);
    // How much of each pixel the letters cover; then blurred, so an edge slopes over two
    // pixels, and the slope moved inwards.
    let cover = |x: i64, y: i64| -> f32 {
        if x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height) {
            return 0.0;
        }
        ((ground - value(x as u32, y as u32)) / (ground - letters).max(1.0)).clamp(0.0, 1.0)
    };
    let drawn = GrayImage::from_fn(width, height, |x, y| {
        let mut blurred = 0.0;
        for (down, tall) in [(-1, 0.25), (0, 0.5), (1, 0.25)] {
            for (across, wide) in [(-1, 0.25), (0, 0.5), (1, 0.25)] {
                blurred += cover(i64::from(x) + across, i64::from(y) + down) * tall * wide;
            }
        }
        let thin = ((blurred - 0.5) * 2.0 + 0.5 - TIMER_BOLDER).clamp(0.0, 1.0);
        Luma([(ROW_INK.1 - thin * (ROW_INK.1 - ROW_INK.0)).round() as u8])
    });
    let drawn = imageops::resize(
        &drawn,
        (width as f32 * scale).round() as u32,
        (height as f32 * scale).round() as u32,
        imageops::FilterType::Triangle,
    );
    // As `history::ink` has a row's letters.
    let ink = GrayImage::from_fn(drawn.width(), drawn.height(), |x, y| {
        let inked = (190 - i32::from(drawn.get_pixel(x, y).0[0])) * 2;
        Luma([inked.clamp(0, 255) as u8])
    });
    // The last digit: the last run of inked columns.
    let inked = |x: &u32| (0..ink.height()).any(|y| ink.get_pixel(*x, y).0[0] >= 128);
    let end = (0..ink.width()).rfind(inked).expect("the countdown") + 1;
    let start = (0..end).rfind(|x| !inked(x)).map_or(0, |blank| blank + 1);
    list::letter(
        &ink,
        (start, end),
        DIGIT_WIDE,
        TIMER_SCALE * scale,
        DIGIT_SIZE,
    )
    .expect("a digit")
}

/// How tall the pictures of the words are, and the size of their letters in them.
const WORDS_TALL: u32 = 64;
const WORDS_EM: f32 = 44.0;

/// Words as a picture: how much of each pixel the letters cover, the line as wide as the
/// words.
fn words(font: &FontVec, text: &str) -> GrayImage {
    let size = PxScale::from(
        WORDS_EM * font.height_unscaled() / font.units_per_em().expect("a font with an em"),
    );
    let scaled = font.as_scaled(size);
    // A kanji's middle lies 0.38 of the letters' size above the line it stands on.
    let line = WORDS_TALL as f32 / 2.0 + WORDS_EM * 0.38;
    let mut pen = 0.0;
    let mut glyphs = Vec::new();
    for letter in text.chars() {
        let glyph = scaled.glyph_id(letter);
        glyphs.push(glyph.with_scale_and_position(size, point(pen, line)));
        pen += scaled.h_advance(glyph);
    }
    let mut picture = GrayImage::new(pen.ceil() as u32, WORDS_TALL);
    for glyph in glyphs {
        let Some(outline) = font.outline_glyph(glyph) else {
            continue;
        };
        let bounds = outline.px_bounds();
        outline.draw(|x, y, cover| {
            let (x, y) = (
                bounds.min.x as i64 + i64::from(x),
                bounds.min.y as i64 + i64::from(y),
            );
            if x >= 0 && y >= 0 && x < i64::from(picture.width()) && y < i64::from(WORDS_TALL) {
                let pixel = picture.get_pixel_mut(x as u32, y as u32);
                pixel.0[0] = pixel.0[0].max((cover * 255.0).round() as u8);
            }
        });
    }
    picture
}

/// The students the attack screen's fixtures name, by their places:
/// - マリナ, ホシノ, ケイ and ヒビキ（応援団）, with ミチル（ドレス） and イロハ;
/// - ハナコ（水着）, イロハ（水着）, ヒナ（ドレス） and シロコ＊テラー: seven letters, in one line
///   of smaller letters;
/// - マリナ（チーパオ）, カズサ（バンド）, マリー（アイドル） and ヨシミ（バンド）: nine letters in
///   lines of seven and two, eight in lines of six and two.
const STANDING: [(&str, [i64; 6]); 3] = [
    ("standby", [10037, 10005, 10135, 16010, 20053, 20016]),
    ("standby-seven", [10074, 10148, 10086, 10100, 20053, 20016]),
    ("standby-nine", [10103, 10091, 10105, 10092, 20053, 20016]),
];

/// A letter cut from a screen is kept unless one kept for it lies this near: a letter read
/// right lies some 5 to 10 from Aoi's, so one within 3 adds nothing.
const ALIKE: f32 = 3.0;

/// The size the names' glyphs are drawn at (Aoi draws its names so), and how far under a
/// cell's top the letters' tops lie at most.
const GLYPH_SIZE: f32 = 64.0;
const GLYPH_TOP: f32 = 0.2;

/// The glyphs of `letters` side by side, `GLYPHS_ROW` a row, each in a cell (`CELL`) with
/// the pen `PEN` from its left: a pixel is ink where the letter covers more than half of
/// it. With how far the pen moves after each.
fn glyphs(font: &FontVec, letters: &[char]) -> (GrayImage, Vec<f32>) {
    let size = PxScale::from(GLYPH_SIZE);
    let scaled = font.as_scaled(size);
    let line = GLYPH_SIZE * GLYPH_TOP + scaled.ascent();
    let rows = (letters.len() as u32).div_ceil(GLYPHS_ROW);
    let mut picture = GrayImage::new(GLYPHS_ROW * CELL.0, rows * CELL.1);
    let mut advances = Vec::new();
    for (at, letter) in letters.iter().enumerate() {
        let (left, top) = (
            at as u32 % GLYPHS_ROW * CELL.0,
            at as u32 / GLYPHS_ROW * CELL.1,
        );
        let glyph = scaled.glyph_id(*letter);
        assert_ne!(glyph.0, 0, "the font has no {letter}");
        advances.push(scaled.h_advance(glyph));
        let placed = glyph.with_scale_and_position(size, point(PEN as f32, line));
        let outline = font.outline_glyph(placed).expect("a letter with ink");
        let bounds = outline.px_bounds();
        outline.draw(|x, y, cover| {
            let (x, y) = (
                bounds.min.x as i64 + i64::from(x),
                bounds.min.y as i64 + i64::from(y),
            );
            assert!(
                x >= 0 && y >= 0 && x < i64::from(CELL.0) && y < i64::from(CELL.1),
                "{letter} reaches out of its cell"
            );
            if cover > 0.5 {
                picture.put_pixel(left + x as u32, top + y as u32, Luma([255]));
            }
        });
    }
    (picture, advances)
}

fn main() {
    let screen = image::open("tests/fixtures/history.png")
        .expect("the fixture")
        .to_rgb8();
    let save = |shape: Option<GrayImage>, name: &str| {
        shape
            .unwrap_or_else(|| panic!("the screen shows no {name}"))
            .save(format!("data/{name}.png"))
            .expect("data/ is written");
    };
    save(title_shape(&screen), "title");
    save(role_shape(&screen, false), "attack");
    save(role_shape(&screen, true), "defense");
    let hidden = image::open("tests/fixtures/anonymous.png")
        .expect("the fixture")
        .to_rgb8();
    save(icon_shape(&hidden, true), "anonymous");
    save(
        history::name(&hidden, true).map(|name| name.0),
        "anonymous-name",
    );
    let dialog = image::open("tests/fixtures/opponent.png")
        .expect("the fixture")
        .to_rgb8();
    save(opponent::title_shape(&dialog), "opponent");
    let forming = image::open("tests/fixtures/formation.png")
        .expect("the fixture")
        .to_rgb8();
    save(opponent::title_shape(&forming), "formation");
    let standing = image::open("tests/fixtures/standby.png")
        .expect("the fixture")
        .to_rgb8();
    save(standby::title_shape(&standing), "standby");
    // "STRIKER SLOT", where the fourth striker's place of `standby-empty.png` is empty.
    let empty = image::open("tests/fixtures/standby-empty.png")
        .expect("the fixture")
        .to_rgb8();
    save(standby::vacant_shape(&empty, 3), "standby-empty");
    // "SPECIAL", what the button at the lower left says on a screen turned to the specials.
    let turned = image::open("tests/fixtures/standby-special.png")
        .expect("the fixture")
        .to_rgb8();
    save(standby::turn_shape(&turned), "standby-special");

    // The game's letters: those kept, and those of the attack screens' names at the widths
    // the digits are drawn at and at their own. A letter is taken only from a name that
    // compares as its student's.
    let (names, mut letters) = (name::names(), name::game_letters());
    for (fixture, team) in STANDING {
        let standing = image::open(format!("tests/fixtures/{fixture}.png"))
            .unwrap_or_else(|error| panic!("the fixture {fixture}: {error}"))
            .to_rgb8();
        for drawn in WIDTHS.into_iter().chain([standing.width()]) {
            let tall =
                (standing.height() as f32 * drawn as f32 / standing.width() as f32).round() as u32;
            let screen = imageops::resize(&standing, drawn, tall, imageops::FilterType::Triangle);
            for (place, student) in team.into_iter().enumerate() {
                let lines = standby::lines(&screen, place)
                    .unwrap_or_else(|| panic!("{fixture}: the name at {place}, {drawn} wide"));
                let near = names.nearest(&lines, standby::squad(place), None);
                assert_eq!(
                    near.map(|near| near.student),
                    Some(student),
                    "{fixture}: the name at {place}, {drawn} wide"
                );
                for cut in names.cut(&lines, student).expect("a name of the snapshot") {
                    let kept = letters.entry(cut.letter).or_default();
                    let known = |kept: &name::Tile| name::distance(&cut.tile, kept) < ALIKE;
                    if !kept.iter().any(known) {
                        kept.push(cut.tile);
                    }
                }
            }
        }
    }
    let tiles: Vec<&name::Tile> = letters.values().flatten().collect();
    let rows = (tiles.len() as u32).div_ceil(TILES_ROW);
    let side = TILE as u32;
    let mut picture = GrayImage::new(TILES_ROW * side, rows * side);
    for (at, tile) in tiles.iter().enumerate() {
        let (left, top) = (at as u32 % TILES_ROW * side, at as u32 / TILES_ROW * side);
        for (i, value) in tile.iter().enumerate() {
            picture.put_pixel(
                left + i as u32 % side,
                top + i as u32 / side,
                Luma([*value]),
            );
        }
    }
    save(Some(picture), "names/letters");
    let index = serde_json::json!({
        "letters": letters.keys().collect::<String>(),
        "counts": letters.values().map(Vec::len).collect::<Vec<_>>(),
    });
    std::fs::write("data/names/letters.json", index.to_string()).expect("data/ is written");

    // Each digit is the mean of the cells showing it.
    let mut sums: Vec<Vec<u32>> = vec![Vec::new(); 10];
    let mut counts = [0u32; 10];
    let (mut width, mut height) = (0, 0);
    for drawn in WIDTHS {
        let tall = (screen.height() as f32 * drawn as f32 / screen.width() as f32).round() as u32;
        let screen = imageops::resize(&screen, drawn, tall, imageops::FilterType::Triangle);
        for (slot, shown) in DAMAGE.iter().enumerate() {
            let cells = digit_cells(&screen, false, slot).expect("a label over every slot");
            assert_eq!(
                cells.len(),
                shown.len(),
                "the label over slot {slot} at {drawn}"
            );
            for (cell, digit) in cells.iter().zip(shown.bytes()) {
                let digit = usize::from(digit - b'0');
                (width, height) = cell.dimensions();
                sums[digit].resize(cell.len(), 0);
                for (sum, pixel) in sums[digit].iter_mut().zip(cell.iter()) {
                    *sum += u32::from(*pixel);
                }
                counts[digit] += 1;
            }
        }
    }
    let mut digits = GrayImage::new(width * 10, height);
    for (digit, (sum, count)) in sums.iter().zip(counts).enumerate() {
        assert!(count > 0, "no label shows the digit {digit}");
        for (at, sum) in sum.iter().enumerate() {
            let (x, y) = (at as u32 % width, at as u32 / width);
            digits.put_pixel(
                digit as u32 * width + x,
                y,
                image::Luma([(sum / count) as u8]),
            );
        }
    }
    save(Some(digits), "digits");

    // The times of the list's rows: the digits the rows show, the other digits from the
    // countdown, and the kanji.
    let fixture = |name: &str| {
        image::open(format!("tests/fixtures/{name}.png"))
            .unwrap_or_else(|error| panic!("the fixture {name}: {error}"))
            .to_rgb8()
    };
    let (mut digits, mut kanji) = (
        Means::new(10, DIGIT_SIZE),
        Means::new(KANJI.len(), KANJI_SIZE),
    );
    for (name, rows) in LISTS {
        let screen = fixture(name);
        for drawn in WIDTHS {
            let tall =
                (screen.height() as f32 * drawn as f32 / screen.width() as f32).round() as u32;
            let screen = imageops::resize(&screen, drawn, tall, imageops::FilterType::Triangle);
            for (top, shown) in rows {
                let words = shown.chars().filter(|letter| !letter.is_ascii_digit());
                let letters = list::ago_letters(&screen, *top, words.count())
                    .unwrap_or_else(|| panic!("{shown} at {drawn}"));
                assert_eq!(letters.len(), shown.chars().count(), "{shown} at {drawn}");
                for (letter, shown) in letters.iter().zip(shown.chars()) {
                    match shown.to_digit(10) {
                        Some(digit) => digits.add(digit as usize, letter),
                        None => {
                            let at = KANJI.iter().position(|kanji| *kanji == shown);
                            kanji.add(at.expect("a kanji of a time"), letter);
                        }
                    }
                }
            }
        }
    }
    let timer = fixture("timer");
    for digit in 0..10 {
        if digits.counts[digit] == 0 {
            for drawn in WIDTHS {
                let letter = timer_digit(&timer, digit as u32, drawn as f32 / 2370.0);
                digits.add(digit, &letter);
            }
        }
    }
    save(Some(digits.strip()), "ago-digits");
    save(Some(kanji.strip()), "ago-kanji");

    // Ranking modal UI references (pure UI chrome/digits/stars only: zero player names,
    // titles, or profile icons).
    let ranking_top = fixture("ranking_top_0");
    save(ranking::title_shape(&ranking_top), "ranking-title");
    save(ranking::tab_shape(&ranking_top), "ranking-tab");
    let ranking_anon = fixture("ranking_45");
    save(
        ranking::anonymous_icon_shape(&ranking_anon, 803.4),
        "ranking-anonymous",
    );

    const RANK_ROWS: [(&str, &[(f32, &str)]); 5] = [
        ("ranking_top_0", &[(390.6, "1"), (683.6, "2"), (976.6, "3")]),
        ("ranking_45", &[(510.4, "4"), (803.4, "5")]),
        ("ranking_mid_0", &[(334.2, "6"), (627.2, "7"), (920.2, "8")]),
        (
            "ranking_low_0",
            &[(401.7, "27"), (694.7, "28"), (987.7, "29")],
        ),
        ("ranking_end_0", &[(560.8, "99"), (853.8, "100")]),
    ];
    let mut rank_digits = Means::new(10, RANK_DIGIT_SIZE);
    let mut rank_kanji = Means::new(1, RANK_KANJI_SIZE);
    for (name, rows) in RANK_ROWS {
        let screen = fixture(name);
        for drawn in WIDTHS {
            let tall =
                (screen.height() as f32 * drawn as f32 / screen.width() as f32).round() as u32;
            let screen = imageops::resize(&screen, drawn, tall, imageops::FilterType::Triangle);
            for &(top, shown) in rows {
                let (cells, k) = ranking::rank_letters(&screen, top)
                    .unwrap_or_else(|| panic!("{name} rank {shown} at {drawn}"));
                assert_eq!(cells.len(), shown.len(), "{name} rank {shown} at {drawn}");
                for (cell, ch) in cells.iter().zip(shown.bytes()) {
                    rank_digits.add(usize::from(ch - b'0'), cell);
                }
                rank_kanji.add(0, &k);
            }
        }
    }
    save(Some(rank_digits.strip()), "ranking-digits");
    save(Some(rank_kanji.strip()), "ranking-kanji");

    // Star badge digits 1..=5 from both blue unique-weapon stars (1..=4) and yellow stars (4..=5).
    type StarSample = (f32, usize, usize);
    const STAR_SAMPLES: [(&str, &[StarSample]); 5] = [
        (
            "ranking_end_0",
            &[
                (560.8, 4, 1),
                (853.8, 0, 1),
                (853.8, 4, 2),
                (853.8, 5, 2),
                (560.8, 0, 3),
                (560.8, 5, 3),
            ],
        ),
        (
            "ranking_45",
            &[
                (510.4, 0, 3),
                (510.4, 4, 3),
                (510.4, 5, 2),
                (803.4, 0, 2),
                (803.4, 4, 4),
                (803.4, 5, 2),
            ],
        ),
        (
            "ranking_top_0",
            &[
                (390.6, 0, 4),
                (390.6, 4, 3),
                (390.6, 5, 3),
                (683.6, 0, 3),
                (683.6, 4, 2),
                (683.6, 5, 3),
            ],
        ),
        (
            "ranking_low_0",
            &[(987.7, 4, 4), (401.7, 0, 5), (401.7, 4, 5), (401.7, 5, 5)],
        ),
        (
            "ranking_top_1",
            &[
                (390.6, 0, 5),
                (390.6, 4, 5),
                (390.6, 5, 5),
                (683.6, 0, 5),
                (683.6, 4, 5),
                (683.6, 5, 5),
            ],
        ),
    ];
    let mut star_digits = Means::new(5, STAR_DIGIT_SIZE);
    for (name, samples) in STAR_SAMPLES {
        let screen = fixture(name);
        for drawn in WIDTHS {
            let tall =
                (screen.height() as f32 * drawn as f32 / screen.width() as f32).round() as u32;
            let screen = imageops::resize(&screen, drawn, tall, imageops::FilterType::Triangle);
            for &(top, slot, digit) in samples {
                let (_, cell) = ranking::star_digit_cell(&screen, top, slot)
                    .unwrap_or_else(|| panic!("{name} star {digit} (slot {slot}) at {drawn}"));
                star_digits.add(digit - 1, &cell);
            }
        }
    }
    save(Some(star_digits.strip()), "ranking-stars");

    // The words Rio says over the game.
    if let Some(fonts) = std::env::args().nth(1) {
        let path = format!("{fonts}/NotoSansJP-Bold.otf");
        let font = std::fs::read(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
        let font = FontVec::try_from_vec(font).expect("a font");
        std::fs::create_dir_all("data/words").expect("data/ is written");
        for said in Words::ALL {
            save(
                Some(words(&font, said.text())),
                &format!("words/{}", said.name()),
            );
        }
        // The digits and the unit the rows to a student sought are written with.
        for digit in 0..10 {
            save(
                Some(words(&font, &digit.to_string())),
                &format!("words/digit-{digit}"),
            );
        }
        save(Some(words(&font, ROWS_UNIT)), "words/rows");

        // The glyphs the students' names are drawn with.
        let path = format!("{fonts}/NotoSansJP-Regular.otf");
        let font = std::fs::read(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
        let font = FontVec::try_from_vec(font).expect("a font");
        let letters: std::collections::BTreeSet<char> = bluearchive_rio::students()
            .iter()
            .flat_map(|student| student.name.chars().collect::<Vec<_>>())
            .collect();
        let letters: Vec<char> = letters.into_iter().collect();
        let (picture, advance) = glyphs(&font, &letters);
        std::fs::create_dir_all("data/names").expect("data/ is written");
        save(Some(picture), "names/glyphs");
        let index = serde_json::json!({
            "letters": letters.iter().collect::<String>(),
            "advance": advance,
        });
        std::fs::write("data/names/glyphs.json", index.to_string()).expect("data/ is written");
    }
}
