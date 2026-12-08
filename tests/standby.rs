//! Reading the attack screen (攻撃編成) from a screen. The fixture is a 2354×1324 window,
//! of which the title, the six name plates, the formation button and the button that turns
//! the screen to the specials are kept; like the other screens it is kept out of the
//! repository (`tests/fixtures/`).

use bluearchive_rio::{
    history::Reader,
    standby::{Place, Team},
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

/// A team of six students.
fn team(students: [i64; 6]) -> Team {
    students.map(Place::Student)
}

/// マリナ, ホシノ, ケイ and ヒビキ（応援団）, with ミチル（ドレス） and イロハ: two of the names
/// stand in two lines of six letters and two.
const STUDENTS: [i64; 6] = [10037, 10005, 10135, 16010, 20053, 20016];

/// The names of the first two strikers and of the first special on the fixture: left and
/// top; each `NAME` wide and tall.
const NAMES: [(u32, u32); 3] = [(481, 955), (893, 955), (853, 1196)];
const NAME: (u32, u32) = (216, 88);

/// The screen with the name `from` written where the name `to` is.
fn moved(screen: &RgbImage, from: usize, to: usize) -> RgbImage {
    let (left, top) = NAMES[from];
    let name = imageops::crop_imm(screen, left, top, NAME.0, NAME.1).to_image();
    let mut moved = screen.clone();
    let (left, top) = NAMES[to];
    imageops::replace(&mut moved, &name, i64::from(left), i64::from(top));
    moved
}

#[test]
fn the_attack_screen_is_read() {
    let reader = Reader::new();
    assert_eq!(reader.standby(&screen("standby")), Some(team(STUDENTS)));
    // ハナコ（水着）, イロハ（水着）, ヒナ（ドレス） and シロコ＊テラー: seven letters, in one line
    // of smaller letters that reaches as far to the sides as a name does.
    assert_eq!(
        reader.standby(&screen("standby-seven")),
        Some(team([10074, 10148, 10086, 10100, 20053, 20016]))
    );
    // マリナ（チーパオ） and マリー（アイドル） in smaller letters in lines of seven and two,
    // カズサ（バンド） and ヨシミ（バンド） in lines of six and two.
    assert_eq!(
        reader.standby(&screen("standby-nine")),
        Some(team([10103, 10091, 10105, 10092, 20053, 20016]))
    );
}

/// The screens the game's letters were not cut from (see `make_refs`): their names are
/// told by the glyphs, Aoi's letters and the letters of other names.
#[test]
fn names_that_gave_no_letters_are_read_at_every_size() {
    let reader = Reader::new();
    // ミカ（水着）, チェリノ, キキョウ and アカリ (at Lv.65), the stars half faded.
    let apart = team([10122, 10017, 10083, 13002, 20053, 20016]);
    // コタマ（キャンプ） in lines of seven and two, ヒフミ（レーシング） of seven and three, コトネ,
    // and a place nobody stands in.
    let mut empty = team([10084, 10153, 10150, 0, 20053, 20016]);
    empty[3] = Place::Empty;
    for (name, team) in [("standby-apart", apart), ("standby-empty", empty)] {
        let standing = screen(name);
        assert_eq!(reader.standby(&standing), Some(team), "{name}");
        for width in [1280, 1500, 1760, 1920] {
            let read = reader.standby(&drawn(&standing, width));
            assert_eq!(read, Some(team), "{name} at {width}");
        }
    }
}

#[test]
fn other_window_sizes_read_the_same_or_nothing() {
    let reader = Reader::new();
    let teams = [
        ("standby", team(STUDENTS)),
        (
            "standby-seven",
            team([10074, 10148, 10086, 10100, 20053, 20016]),
        ),
        (
            "standby-nine",
            team([10103, 10091, 10105, 10092, 20053, 20016]),
        ),
    ];
    for (name, team) in teams {
        let standing = screen(name);
        // 1280, 1600, 1920 and 2222 are none of the widths the game's letters were cut at.
        for width in [1280, 1500, 1600, 1920, 2222] {
            let read = reader.standby(&drawn(&standing, width));
            for (place, shown) in read.iter().flatten().enumerate() {
                assert!(
                    *shown == Place::Untold || *shown == team[place],
                    "{name}: {shown:?} at {place}, {width} wide"
                );
            }
            assert!(
                read == Some(team) || ![1280, 1600, 1920, 2222].contains(&width),
                "{name} reads at {width}: {read:?}"
            );
        }
    }
}

#[test]
fn a_student_is_told_by_the_name_where_it_stands() {
    let (reader, standing) = (Reader::new(), screen("standby"));
    // The second striker's name in the first one's place: the team reads so.
    let read = reader.standby(&moved(&standing, 1, 0)).expect("the screen");
    assert_eq!(read[0], Place::Student(STUDENTS[1]));
    assert_eq!(read[1..], team(STUDENTS)[1..]);
}

#[test]
fn a_strikers_name_in_a_specials_place_is_nobodys() {
    let (reader, standing) = (Reader::new(), screen("standby"));
    let read = reader.standby(&moved(&standing, 0, 2)).expect("the screen");
    assert_eq!(read[4], Place::Untold, "no special is named マリナ");
    let all = team(STUDENTS);
    assert_eq!((&read[..4], read[5]), (&all[..4], all[5]));
}

/// The attack screens that show the strikers as figures, with every name.
const STRIKERS: [&str; 5] = [
    "standby",
    "standby-seven",
    "standby-nine",
    "standby-apart",
    "standby-empty",
];

#[test]
fn a_screen_turned_to_the_specials_tells_so_and_no_team() {
    let reader = Reader::new();
    // The button says "SPECIAL": the specials stand as figures on wider plates, and the
    // strikers are four pictures without a name. Nobody is read where the names stood.
    let turned = screen("standby-special");
    for width in [turned.width(), 2222, 1920, 1760, 1600, 1500, 1280] {
        let drawn = drawn(&turned, width);
        assert!(reader.turned(&drawn), "turned, {width} wide");
        assert_eq!(
            reader.standby(&drawn),
            Some([Place::Untold; 6]),
            "{width} wide"
        );
    }
    // The button says "STRIKER": the screen is not turned, at any size.
    for name in STRIKERS {
        let standing = screen(name);
        for width in [standing.width(), 2222, 1920, 1760, 1600, 1500, 1280] {
            assert!(
                !reader.turned(&drawn(&standing, width)),
                "{name}, {width} wide"
            );
        }
    }
}

#[test]
fn the_button_of_a_turned_screen_is_framed_for_an_attack_chosen() {
    use bluearchive_rio::{guide::Mark, overlay, watch::Standing};
    let (reader, turned) = (Reader::new(), screen("standby-special"));
    let mut standing = Standing::default();
    let (team, specials) = standing.read(&reader, &turned).expect("the screen");
    assert!(specials, "turned to the specials");
    // No attack chosen: nothing over the game.
    assert_eq!(standing.see(&team, specials, None).0, []);
    let (marks, _) = standing.see(&team, specials, Some(STUDENTS));
    assert!(
        matches!(
            marks[..],
            [Mark::Pick(_, bluearchive_rio::guide::Shape::Rounded)]
        ),
        "{marks:?}"
    );
    let over = overlay::draw(&marks, turned.width(), turned.height());
    let marked = |x: u32, y: u32| over.get_pixel(x, y).0[3] > 0;
    // What the button says is the blue of the screen's lower left corner: no letter of it
    // is covered, nor the plate about it and the key's hint over it.
    let blue = |x: u32, y: u32| {
        let [r, _, b] = turned.get_pixel(x, y).0;
        b > 200 && r < 100
    };
    let corner = (0..320).flat_map(|x| (960..1100).map(move |y| (x, y)));
    let letters: Vec<(u32, u32)> = corner.filter(|&(x, y)| blue(x, y)).collect();
    assert!(letters.len() > 500, "the letters of SPECIAL");
    assert!(letters.iter().all(|&(x, y)| !marked(x, y)));
    for (x, y) in (12..300).flat_map(|x| (974..1090).map(move |y| (x, y))) {
        assert!(!marked(x, y), "the button shows at ({x}, {y})");
    }
    // The frame goes around the letters: in their rows it lies left and right of them, in
    // their columns above and below.
    let (left, right) = letters
        .iter()
        .fold((u32::MAX, 0), |(left, right), &(x, _)| {
            (left.min(x), right.max(x))
        });
    let (top, bottom) = letters
        .iter()
        .fold((u32::MAX, 0), |(top, bottom), &(_, y)| {
            (top.min(y), bottom.max(y))
        });
    let (across, down) = ((left + right) / 2, (top + bottom) / 2);
    assert!((0..left).any(|x| marked(x, down)) && (right..360).any(|x| marked(x, down)));
    assert!((940..top).any(|y| marked(across, y)) && (bottom..1120).any(|y| marked(across, y)));
    // And nothing lies over the team: the frame ends left of the first striker's plate.
    assert!((365..turned.width()).all(|x| !marked(x, down)));
}

#[test]
fn each_screen_is_read_as_itself_only() {
    let reader = Reader::new();
    // The formation dialog lies over the attack screen, whose title still shows, dimmed;
    // so does the notice that the time to form the team is up.
    assert_eq!(reader.standby(&screen("formation")), None, "the dialog");
    assert_eq!(reader.standby(&screen("standby-notice")), None, "a notice");
    assert_eq!(reader.standby(&screen("opponent")), None, "the opponent");
    assert_eq!(reader.standby(&screen("history")), None, "a record");
    let standings = [
        "standby",
        "standby-seven",
        "standby-nine",
        "standby-empty",
        "standby-special",
    ];
    for name in standings {
        let standing = screen(name);
        assert_eq!(reader.formation(&standing), None, "no formation dialog");
        assert_eq!(reader.front(&standing), None, "no opponent's dialog");
        assert_eq!(reader.read(&standing), None, "no battle record");
        assert!(reader.list(&standing).is_none(), "no list of records");
    }
}
