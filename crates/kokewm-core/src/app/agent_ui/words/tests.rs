// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

const NOTICES: &[(&str, &str)] = &[("Window closed", "ウィンドウが閉じられました")];

fn values() -> Values<'static> {
    Values {
        app_name: "org.example.Editor".into(),
        identity: "Window 3.1, k1 org.example.Editor".into(),
        window_number: "3.1".into(),
        requester: "Agent #7 · PID 9",
        agent_name: "Claude",
        seat: "existing seat",
        notice: "Window closed",
        controls: 2,
        views: 1,
        peer: 7,
        pid: 9,
        ..Values::default()
    }
}

fn says(language: Language, say: &Say, values: &Values<'_>) -> (String, String) {
    let phrase = language.say(say, values).phrase();
    (phrase.native, phrase.ascii)
}

fn pair(native: &str, ascii: &str) -> (String, String) {
    (native.into(), ascii.into())
}

#[test]
fn the_language_is_the_locales() {
    for (locale, language) in [
        ("ja_JP.UTF-8", Language::Japanese),
        ("ja", Language::Japanese),
        ("en_US.UTF-8", Language::English),
        ("C", Language::English),
        ("jam_JM", Language::English),
        ("", Language::English),
    ] {
        assert_eq!(Language::of(locale), language, "{locale}");
    }
}

#[test]
fn our_words_have_their_numbers_and_always_their_english() {
    let say = Say::Words {
        ja: "操作中 {Controls} 件 · 閲覧中 {Views} 件 · #{Peer} {Pid}",
        en: "{Controls} controlled, {Views} viewed, #{Peer} {Pid}",
    };
    let english = "2 controlled, 1 viewed, #7 9";
    assert_eq!(
        says(Language::Japanese, &say, &values()),
        pair("操作中 2 件 · 閲覧中 1 件 · #7 9", english)
    );
    assert_eq!(
        says(Language::English, &say, &values()),
        pair(english, english)
    );
}

#[test]
fn joined_texts_have_a_dot_between_and_none_beside_an_empty_one() {
    const DOING: Say = Say::Words {
        ja: "操作中",
        en: "Control",
    };
    let say = Say::Join(&[DOING, Say::Of(Data::WindowNumber), Say::Of(Data::Requester)]);
    let mut values = values();
    assert_eq!(
        says(Language::Japanese, &say, &values),
        pair(
            "操作中 · 3.1 · Agent #7 · PID 9",
            "Control - 3.1 - Agent #7 - PID 9"
        )
    );
    values.window_number.clear();
    assert_eq!(
        says(Language::English, &say, &values).0,
        "Control · Agent #7 · PID 9"
    );
}

#[test]
fn a_number_in_someone_elses_text_is_not_filled_in_and_nothing_in_it_hides() {
    let mut values = values();
    values.app_name = "{Peer}\u{202E}日".into();
    assert_eq!(
        says(Language::English, &Say::Of(Data::AppName), &values),
        pair("{Peer}?日", "{Peer}??")
    );
    values.agent_name = "#{Peer} {Pid} 端";
    assert_eq!(
        says(Language::Japanese, &Say::Of(Data::AgentName), &values),
        pair("#{Peer} {Pid} 端", "#{Peer} {Pid} ?")
    );
    let joined = Say::Join(&[Say::Of(Data::AppName)]);
    assert_eq!(says(Language::English, &joined, &values).0, "{Peer}?日");
}

#[test]
fn a_known_notice_is_translated_and_another_shown_as_it_is() {
    let say = Say::Known(Data::Notice, NOTICES);
    let mut values = values();
    let (en, ja) = NOTICES[0];
    assert_eq!(says(Language::Japanese, &say, &values), pair(ja, en));
    assert_eq!(says(Language::English, &say, &values), pair(en, en));
    values.notice = "Else\u{200B}";
    assert_eq!(says(Language::Japanese, &say, &values).0, "Else?");
}

#[test]
fn wrapped_lines_have_every_character() {
    let mut values = values();
    values.identity = format!("Window 8.1, k1 org.example.{}", "Wm".repeat(150));
    let text = Language::Japanese.say(&Say::Of(Data::Identity), &values);
    let lines = text.lines(300., 12.);
    let all: String = lines.iter().map(|l| l.native.as_str()).collect();
    assert_eq!(all, values.identity);
}

#[test]
fn wrapping_keeps_every_character_within_the_room() {
    let text = format!("k1.2 org.example.{}.Editor-日本語", "Wm".repeat(30));
    let lines = wrap(&text, 300., 12.);
    assert_eq!(lines.concat(), text);
    assert!(lines.len() > 1);
    assert!(
        lines
            .iter()
            .all(|l| !l.is_empty() && l.chars().count() < 60)
    );
    assert_eq!(wrap("short", 300., 12.), ["short"]);
    assert_eq!(
        wrap("一二三四、五六七八九", 100., 12.),
        ["一二三四、", "五六七八九"]
    );
}
