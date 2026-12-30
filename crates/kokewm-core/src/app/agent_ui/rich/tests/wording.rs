// SPDX-License-Identifier: GPL-3.0-or-later
//! What a prompt must say for every request, whatever the template chooses by.

use super::*;

type Words = (&'static str, &'static str);

const TITLES: [Words; 4] = [
    ("ウィンドウの操作を許可しますか？", "Allow window control?"),
    (
        "デスクトップの操作を許可しますか？",
        "Allow desktop control?",
    ),
    ("ウィンドウの閲覧を許可しますか？", "Allow window viewing?"),
    (
        "デスクトップの閲覧を許可しますか？",
        "Allow desktop viewing?",
    ),
];
const INPUT_WINDOW: Words = (
    "このウィンドウでクリック、スクロール、キー入力ができます",
    "It can click, scroll and type in this window.",
);
const INPUT_DESKTOP: Words = (
    "すべてのアプリでクリック、スクロール、キー入力ができます",
    "It can click, scroll and type in every app.",
);
const LOSE_WINDOW: Words = (
    "許可中は、あなたはこのウィンドウを操作できません",
    "You cannot use this window meanwhile.",
);
const LOSE_DESKTOP: Words = (
    "許可中は、あなたはアプリを操作できません",
    "You cannot use your apps meanwhile.",
);
const SEPARATE: Words = (
    "エージェント専用のポインターとキーボードを使います",
    "It uses a pointer and keyboard of its own.",
);
const OR_EXISTING: Words = (
    "アプリが対応していない場合は、あなた自身の入力と同じように届きます",
    "If an app cannot use them, its input looks like your own.",
);
const EXISTING: Words = (
    "アプリには、あなた自身の入力と同じように届きます",
    "To apps, its input looks like your own.",
);
const SEE_WINDOW: Words = (
    "このウィンドウの表示内容を画像で取得できます",
    "It can take images of this window.",
);
const SEE_DESKTOP: Words = (
    "すべてのディスプレイの表示内容を画像で取得できます",
    "It can take images of all displays.",
);
const KEEP: Words = (
    "あなたの操作はそのまま続けられます",
    "You can keep working as usual.",
);
const VIEWS_ALL: Words = (
    "閲覧は許可済みです。許可すると閲覧と操作の両方ができます",
    "It can already view this, and could then do both.",
);
const VIEWS_SOME: Words = (
    "一部のウィンドウの閲覧は許可済みです",
    "It can already view some of the windows.",
);
const NO_VIEW: Words = (
    "画面の閲覧は含みません",
    "Viewing the screen is not included.",
);
const CONTROLS_ALL: Words = (
    "操作は許可済みです。許可すると閲覧と操作の両方ができます",
    "It can already control this, and could then do both.",
);
const CONTROLS_SOME: Words = (
    "一部のウィンドウの操作は許可済みです",
    "It can already control some of the windows.",
);
const NO_CONTROL: Words = ("操作は含みません", "Control is not included.");
const CONFLICT: Words = (
    "許可すると「終了予定」の許可は終了します",
    "Allowing this ends the grants marked \"Ends\".",
);
const ALLOWS: [Words; 3] = [
    ("切り替えて許可", "Switch and allow"),
    ("操作を許可", "Allow control"),
    ("閲覧を許可", "Allow viewing"),
];
const FACTS: [Words; 17] = [
    INPUT_WINDOW,
    INPUT_DESKTOP,
    LOSE_WINDOW,
    LOSE_DESKTOP,
    SEPARATE,
    OR_EXISTING,
    EXISTING,
    SEE_WINDOW,
    SEE_DESKTOP,
    KEEP,
    VIEWS_ALL,
    VIEWS_SOME,
    NO_VIEW,
    CONTROLS_ALL,
    CONTROLS_SOME,
    NO_CONTROL,
    CONFLICT,
];

/// The sentences of `request`, in order.
fn expected(request: &Grant, active: &[Grant]) -> Vec<Words> {
    let window = request.scope != Scope::Desktop;
    let mut words = vec![match (request.controls(), window) {
        (true, true) => TITLES[0],
        (true, false) => TITLES[1],
        (false, true) => TITLES[2],
        (false, false) => TITLES[3],
    }];
    match (request.access, window) {
        (Access::Input(_), true) => words.extend([INPUT_WINDOW, LOSE_WINDOW]),
        (Access::Input(_), false) => words.extend([INPUT_DESKTOP, LOSE_DESKTOP]),
        (Access::Screen, true) => words.extend([SEE_WINDOW, KEEP]),
        (Access::Screen, false) => words.extend([SEE_DESKTOP, KEEP]),
    }
    match request.access {
        Access::Input(SeatMode::Separate) if window => words.extend([SEPARATE, OR_EXISTING]),
        Access::Input(SeatMode::Separate) => words.push(SEPARATE),
        Access::Input(SeatMode::Existing) => words.push(EXISTING),
        Access::Screen => {}
    }
    let others: Vec<_> = (active.iter())
        .filter(|g| g.peer == request.peer && g.controls() != request.controls())
        .collect();
    let whole = (others.iter()).any(|g| g.scope == Scope::Desktop || g.scope == request.scope);
    let some = !window && !others.is_empty();
    words.push(match (request.controls(), whole, some) {
        (true, true, _) => VIEWS_ALL,
        (true, false, true) => VIEWS_SOME,
        (true, false, false) => NO_VIEW,
        (false, true, _) => CONTROLS_ALL,
        (false, false, true) => CONTROLS_SOME,
        (false, false, false) => NO_CONTROL,
    });
    let conflict = active.iter().any(|g| g.ended_by_request(request));
    if conflict {
        words.push(CONFLICT);
    }
    words.push(match (conflict, request.controls()) {
        (true, _) => ALLOWS[0],
        (false, true) => ALLOWS[1],
        (false, false) => ALLOWS[2],
    });
    words
}

/// The sentences of `known` that the cards show, in order, each in one line or more.
fn shown(rich: &Rich, language: Language, known: impl Fn() -> Vec<Words>) -> Vec<Words> {
    let lines: Vec<&str> = (rich.surfaces[0].scene.items().iter())
        .filter_map(|item| match &item.paint {
            koke_ui::Paint::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect();
    let starts = |i: usize, sentence: &str| {
        (i + 1..=lines.len())
            .take(3)
            .any(|end| lines[i..end].concat() == sentence)
    };
    (0..lines.len())
        .filter_map(|i| {
            known().into_iter().find(|(ja, en)| match language {
                Language::Japanese => starts(i, ja),
                Language::English => starts(i, en),
            })
        })
        .collect()
}

#[test]
fn every_request_says_what_it_permits_and_nothing_else() {
    let conflict = sample("conflict", Language::English);
    let [first, second] = &conflict.view.panel.active[..] else {
        panic!("two windows' grants");
    };
    let windows = [first.scope, second.scope];
    let accesses = [
        Access::Input(SeatMode::Separate),
        Access::Input(SeatMode::Existing),
        Access::Screen,
    ];
    let mut others = vec![vec![]];
    for peer in [7, 99] {
        for access in accesses {
            for scope in [windows[0], windows[1], Scope::Desktop] {
                others.push(vec![Grant {
                    id: 1,
                    peer,
                    scope,
                    access,
                    ..first.clone()
                }]);
            }
        }
    }
    let known = || -> Vec<Words> { TITLES.into_iter().chain(FACTS).chain(ALLOWS).collect() };
    // The narrowest panel and the full one: the template chooses by the width too.
    let frames = [492, 1280].map(|width| {
        OutputFrame::new(
            koke_geom::Point::new(0, 0),
            koke_geom::Size::new(width, 1100).unwrap(),
            Scale120::ONE,
            koke_geom::Transform::Normal,
        )
        .unwrap()
    });
    let mut seen = Vec::new();
    for (scope, access) in [windows[0], Scope::Desktop]
        .into_iter()
        .flat_map(|scope| accesses.map(|access| (scope, access)))
    {
        for active in &others {
            for (language, frame) in [Language::Japanese, Language::English]
                .into_iter()
                .flat_map(|language| frames.map(|frame| (language, frame)))
            {
                let mut view = conflict.view.clone();
                view.frame = frame;
                let request = view.panel.pending.as_mut().unwrap();
                (request.peer, request.scope, request.access) = (7, scope, access);
                view.panel.active.clone_from(active);
                let expected = expected(view.panel.pending.as_ref().unwrap(), active);
                let rich = Rich::new(&view, language).unwrap();
                let said = shown(&rich, language, known);
                assert_eq!(
                    said, expected,
                    "{language:?} {frame:?} {scope:?} {access:?} {active:?}"
                );
                seen.extend(said);
            }
        }
    }
    for words in known() {
        assert!(seen.contains(&words), "{words:?} is never said");
    }
}
