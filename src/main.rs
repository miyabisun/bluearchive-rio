//! Rio: without arguments, the window (`app::run`); with arguments, a command.
//!   bluearchive-rio                       opens the window: watches the game, keeps the battle
//!                                         records shown, and marks over it what the user chooses
//!   bluearchive-rio read <png>...         keeps the records of screenshots
//!   bluearchive-rio predict <png>...      what the records say against a screenshot's opponent
//!   bluearchive-rio list                  the battles kept, the latest first
//!   bluearchive-rio name <player> <name>  names a player
//!   bluearchive-rio roster                the students held, as Aoi wrote them
//!   bluearchive-rio mcp                   serves the registered formations to an agent (MCP)

// The release build has no console window: a command's words go to the console it was started
// from (`attach_console`).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{collections::HashMap, error::Error, ops::Range, path::PathBuf};

use bluearchive_rio::{
    aoi,
    history::Reader,
    mcp,
    opponent::{self, Front},
    settings::Settings,
    store::{Counsel, Kept, Player, Store, Who},
    students, view, watch,
};

const USAGE: &str = "使い方:
  bluearchive-rio                         ウィンドウを開き、ゲームを見て戦闘履歴を登録し、編成を案内する
  bluearchive-rio read <png>...           スクリーンショットの戦闘履歴を登録する
  bluearchive-rio predict <png>...        スクリーンショットの対戦相手の、防衛の候補と勝った攻撃の候補
  bluearchive-rio list                    登録した戦闘を新しい順に表示する
  bluearchive-rio name <プレイヤー番号> <名前>  プレイヤーに名前を付ける
  bluearchive-rio roster                  Aoi が書き出した手持ちの生徒を表示する
  bluearchive-rio mcp                     MCP サーバーとして動き、登録した編成を登録・編集・削除する";

/// Where Rio keeps its database (see `app::places`), its folder made.
fn database() -> Result<PathBuf, Box<dyn Error>> {
    let database = bluearchive_rio::app::places()?.database;
    if let Some(dir) = database.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(database)
}

/// A team in the players' terms: A1 to A4 or D1 to D4 the strikers from the left, SP the
/// specials.
fn team(team: &[i64; 6], side: char, names: &HashMap<i64, String>) -> String {
    let student = |slot: usize| {
        let place = if slot < 4 {
            format!("{side}{}", slot + 1)
        } else {
            "SP".to_owned()
        };
        let name = names
            .get(&team[slot])
            .cloned()
            .unwrap_or_else(|| format!("生徒#{}", team[slot]));
        format!("{place} {name}")
    };
    let of = |slots: Range<usize>| slots.map(student).collect::<Vec<_>>().join(" / ");
    format!("{} | {}", of(0..4), of(4..6))
}

/// A battle as the list shows it: the result, then each side's team.
fn describe(battle: &Kept, names: &HashMap<i64, String>) -> String {
    let player = |player: &Option<Player>| match player {
        None => "匿名".to_owned(),
        Some(Player {
            id,
            name: Some(name),
            ..
        }) => format!("{name}(#{id})"),
        Some(Player { id, name: None, .. }) => format!("プレイヤー#{id}"),
    };
    let team = |students: &[i64; 6], side: char| team(students, side, names);
    format!(
        "#{} {} {}\n  攻撃 {}: {}\n  防衛 {}: {}",
        battle.id,
        battle.seen_at,
        if battle.attacker_won {
            "攻撃側の勝ち"
        } else {
            "防衛側の勝ち"
        },
        player(&battle.attacker),
        team(&battle.attack, 'A'),
        player(&battle.defender),
        team(&battle.defense, 'D'),
    )
}

/// What the records say against an opponent's front: the defenses that may stand behind
/// it, the likeliest first, each with why it is likely and the attacks that won against
/// it: those the user can take, then those set aside for a student not `held` or `barred`,
/// with why. Which to take is the user's to say.
fn foretell(
    front: &Front,
    counsel: &Counsel,
    held: Option<&[i64]>,
    barred: &[i64],
    names: &HashMap<i64, String>,
) -> String {
    let name = |student: &i64| {
        names
            .get(student)
            .cloned()
            .unwrap_or_else(|| format!("生徒#{student}"))
    };
    let mut told = format!(
        "対戦相手の防衛: D1 {} | SP {} / SP {}",
        name(&front.first),
        name(&front.specials[0]),
        name(&front.specials[1])
    );
    if counsel.likely.is_empty() {
        told.push_str("\n  同じ D1 とスペシャルの防衛は、まだ登録がありません");
    }
    for (at, likely) in counsel.likely.iter().enumerate() {
        let [second, third, fourth] = likely.rest.each_ref().map(name);
        told.push_str(&format!(
            "\n  {}. D2 {second} / D3 {third} / D4 {fourth} （{}）",
            at + 1,
            view::basis(likely).join("、")
        ));
        if likely.attacks.is_empty() {
            told.push_str("\n     勝った攻撃は、まだ登録がありません");
        }
        for (tried, aside) in view::offered(&likely.attacks, held, barred) {
            told.push_str(&format!(
                "\n     {}{} {}",
                if aside { "除外 " } else { "" },
                view::fared(tried),
                team(&tried.attack, 'A', names)
            ));
            for student in &tried.attack {
                let reasons = view::reasons(view::out(*student, held, barred));
                if !reasons.is_empty() {
                    told.push_str(&format!(
                        "\n       {}: {}",
                        name(student),
                        reasons.join("、")
                    ));
                }
            }
        }
        if !likely.inferred.is_empty() {
            told.push_str("\n     類似防衛からの推論:");
            for (inferred, aside) in view::offered_inferred(&likely.inferred, held, barred) {
                told.push_str(&format!(
                    "\n       {}{} {} （{}・{}）",
                    if aside { "除外 " } else { "" },
                    view::fared(&inferred.tried),
                    team(&inferred.tried.attack, 'A', names),
                    inferred.basis.signature,
                    view::inferred_basis_text(inferred),
                ));
            }
        }
    }
    if counsel.likely.is_empty() && !counsel.inferred.is_empty() {
        told.push_str("\n  類似防衛からの推論:");
        for (inferred, aside) in view::offered_inferred(&counsel.inferred, held, barred) {
            told.push_str(&format!(
                "\n    {}{} {} （{}・{}）",
                if aside { "除外 " } else { "" },
                view::fared(&inferred.tried),
                team(&inferred.tried.attack, 'A', names),
                inferred.basis.signature,
                view::inferred_basis_text(inferred),
            ));
        }
    }
    told
}

/// The ids of the students held, as Aoi wrote them; `None` (with the reason told) when its
/// file does not read: no attack is then set aside for a student not held.
fn held() -> Option<Vec<i64>> {
    let held = aoi::held()
        .inspect_err(|error| {
            eprintln!(
                "Aoi の名簿を読めないので、手持ちにない生徒を含む攻撃も除外しません ({error})"
            );
        })
        .ok()?;
    Some(held.iter().filter_map(|student| student.id).collect())
}

fn names() -> HashMap<i64, String> {
    students()
        .into_iter()
        .map(|student| (student.id, student.name))
        .collect()
}

/// Lets a command's words reach the console it was started from: a release build is a
/// window's program, which Windows starts with no console of its own.
#[cfg(all(windows, not(debug_assertions)))]
fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: the call takes a constant; without a console to attach to it does nothing.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

#[cfg(not(all(windows, not(debug_assertions))))]
fn attach_console() {}

fn main() {
    if std::env::args().len() <= 1 {
        return bluearchive_rio::app::run();
    }
    // The MCP's client talks through the streams it gave: no console's take their place.
    if std::env::args().nth(1).as_deref() != Some("mcp") {
        attach_console();
    }
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["read", paths @ ..] if !paths.is_empty() => {
            let (reader, store) = (Reader::new(), Store::open(&database()?)?);
            for path in paths {
                let outcome = match reader.read(&image::open(path)?.to_rgb8()) {
                    None => "戦闘履歴を読めませんでした",
                    Some(battle) if store.save(&battle)? => "登録しました",
                    Some(_) => "登録済みです",
                };
                println!("{path}: {outcome}");
            }
            Ok(())
        }
        ["predict", paths @ ..] if !paths.is_empty() => {
            let places = bluearchive_rio::app::places()?;
            let settings = Settings::load(&places.settings);
            let (reader, store, names) = (Reader::new(), Store::open(&database()?)?, names());
            let held = held();
            let barred = store.barred()?;
            for path in paths {
                let screen = image::open(path)?.to_rgb8();
                match reader.front(&screen) {
                    None => println!("{path}: 対戦相手の画面を読めませんでした"),
                    Some(front) => {
                        let name = opponent::name(&screen);
                        let now = watch::clock();
                        let counsel = store.counsel_with(
                            &front,
                            Who::of(name.as_ref()),
                            now,
                            settings.sheet_bias,
                        )?;
                        let told = foretell(&front, &counsel, held.as_deref(), &barred, &names);
                        println!("{path}: {told}");
                    }
                }
            }
            Ok(())
        }
        ["list"] => {
            let names = names();
            for battle in Store::open(&database()?)?.battles()? {
                println!("{}", describe(&battle, &names));
            }
            Ok(())
        }
        ["name", player, name] => {
            let player: i64 = player.parse().map_err(|_| USAGE)?;
            if Store::open(&database()?)?.name(player, name)? {
                println!("プレイヤー#{player} を「{name}」にしました");
                Ok(())
            } else {
                Err(format!("プレイヤー#{player} はいません").into())
            }
        }
        ["mcp"] => {
            let (store, students) = (Store::open(&database()?)?, students());
            let (asked, answers) = (std::io::stdin().lock(), std::io::stdout().lock());
            mcp::serve(&store, &students, asked, answers)?;
            Ok(())
        }
        ["roster"] => {
            let path = aoi::latest().ok_or("ドキュメントのフォルダが分かりません")?;
            let held = aoi::held()?;
            for student in &held {
                let shown = |value: Option<u8>| value.map_or("?".to_owned(), |v| v.to_string());
                println!(
                    "{} Lv.{} ★{}",
                    student.name,
                    shown(student.level),
                    shown(student.rarity)
                );
            }
            println!("手持ちの生徒 {}人 ({})", held.len(), path.display());
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use bluearchive_rio::{
        opponent::Front,
        source::Reported,
        store::{Counsel, Ground, Kept, Likely, Player, Tried},
    };

    use super::{describe, foretell};

    fn names() -> HashMap<i64, String> {
        [
            (1, "ホシノ"),
            (2, "マリナ"),
            (3, "ヒビキ（応援団）"),
            (4, "ハスミ（水着）"),
            (5, "イロハ"),
            (6, "ミチル（ドレス）"),
            (7, "アツコ"),
            (8, "トキ"),
            (9, "イオリ"),
        ]
        .into_iter()
        .map(|(id, name)| (id, name.to_owned()))
        .collect()
    }

    #[test]
    fn the_defenses_likely_behind_a_front_are_told_with_the_attacks_against_each() {
        let front = Front {
            first: 7,
            specials: [5, 6],
        };
        let likely = |rest, ground, others, attacks: Vec<Tried>| Likely {
            rest,
            ground,
            again: None,
            their_last: (ground == Ground::Theirs).then(|| "2026-11-17".to_owned()),
            others,
            others_before: 0,
            mine: false,
            mine_before: false,
            registered: false,
            sheet_count: 0,
            attacks,
            inferred: Vec::new(),
        };
        let won = Tried {
            attack: [1, 2, 3, 4, 5, 6],
            wins: 2,
            battles: 3,
            registered: false,
            reported: None,
            sheet: None,
        };
        // The best attack needs トキ, whom the user barred, and one not held.
        let better = Tried {
            attack: [8, 2, 3, 4, 5, 99],
            wins: 1,
            battles: 1,
            registered: false,
            reported: None,
            sheet: None,
        };
        // One the user registered, with the record it was introduced with.
        let told = Tried {
            attack: [9, 2, 3, 4, 5, 6],
            wins: 0,
            battles: 0,
            registered: true,
            reported: Reported::new(20, 18),
            sheet: None,
        };
        let held: Vec<i64> = (1..10).collect();
        let counsel = Counsel {
            likely: vec![
                likely([2, 9, 99], Ground::Theirs, 0, vec![better, won, told]),
                likely([2, 8, 9], Ground::Trend, 2, Vec::new()),
            ],
            inferred: Vec::new(),
        };
        assert_eq!(
            foretell(&front, &counsel, Some(&held), &[8], &names()),
            "対戦相手の防衛: D1 アツコ | SP イロハ / SP ミチル（ドレス）
  1. D2 マリナ / D3 イオリ / D4 生徒#99 （本人 11-17）
     3戦2勝 A1 ホシノ / A2 マリナ / A3 ヒビキ（応援団） / A4 ハスミ（水着） | SP イロハ / SP ミチル（ドレス）
     紹介 20戦18勝 A1 イオリ / A2 マリナ / A3 ヒビキ（応援団） / A4 ハスミ（水着） | SP イロハ / SP ミチル（ドレス）
     除外 1戦1勝 A1 トキ / A2 マリナ / A3 ヒビキ（応援団） / A4 ハスミ（水着） | SP イロハ / SP 生徒#99
       トキ: 編成NG（右クリックで外せます）
       生徒#99: お迎えしていません（Aoi の生徒一覧にいません）
  2. D2 マリナ / D3 トキ / D4 イオリ （ほか 2人）
     勝った攻撃は、まだ登録がありません"
        );
        let none = Counsel::default();
        assert_eq!(
            foretell(&front, &none, None, &[], &names()),
            "対戦相手の防衛: D1 アツコ | SP イロハ / SP ミチル（ドレス）
  同じ D1 とスペシャルの防衛は、まだ登録がありません"
        );
    }

    #[test]
    fn a_battle_is_shown_with_both_teams_in_the_players_order() {
        let battle = Kept {
            id: 3,
            seen_at: "2026-11-17 03:10:00".to_owned(),
            attacker: Some(Player {
                id: 1,
                name: Some("シャーレの先生".to_owned()),
                plate: Vec::new(),
            }),
            defender: Some(Player {
                id: 2,
                name: None,
                plate: Vec::new(),
            }),
            attacker_won: true,
            attack: [1, 2, 3, 4, 5, 6],
            defense: [7, 2, 8, 9, 5, 99],
            fought: None,
        };
        let names = names();
        assert_eq!(
            describe(&battle, &names),
            "#3 2026-11-17 03:10:00 攻撃側の勝ち
  攻撃 シャーレの先生(#1): A1 ホシノ / A2 マリナ / A3 ヒビキ（応援団） / A4 ハスミ（水着） | SP イロハ / SP ミチル（ドレス）
  防衛 プレイヤー#2: D1 アツコ / D2 マリナ / D3 トキ / D4 イオリ | SP イロハ / SP 生徒#99"
        );
        let hidden = Kept {
            defender: None,
            ..battle
        };
        assert!(
            describe(&hidden, &names).contains("\n  防衛 匿名: D1 アツコ"),
            "an anonymous player has no number"
        );
    }
}
