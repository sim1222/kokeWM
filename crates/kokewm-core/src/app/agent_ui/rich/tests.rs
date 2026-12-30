// SPDX-License-Identifier: GPL-3.0-or-later

mod golden;
mod refusals;
mod wording;

use koke_geom::Scale120;

use self::glyph::Glyph;
use super::*;
use crate::app::agent::{Access, Cue, SeatMode};
use crate::app::agent_ui::motion::ButtonState;
use crate::app::agent_ui::samples::{Sample, samples};
use crate::app::agent_ui::template::{Data, Say};
use crate::app::agent_ui::typography::{Fit, Role, TextLine};
use crate::app::agent_ui::words::Values;

fn scales() -> impl Iterator<Item = Scale120> {
    [120, 150, 180, 240]
        .into_iter()
        .map(|n| Scale120::from_wire(n).unwrap())
}

fn sample(name: &str, language: Language) -> Sample {
    (samples(Scale120::ONE).into_iter())
        .find(|s| {
            s.name
                .split_once('-')
                .is_some_and(|(_, state)| state == name)
                && s.language == language
        })
        .unwrap()
}

fn rich(sample: &Sample) -> Rich {
    Rich::new(&sample.view, sample.language)
        .unwrap_or_else(|| panic!("{} does not fit", sample.name))
}

fn facts(sample: &Sample) -> Facts<'_> {
    Facts {
        view: &sample.view,
        language: sample.language,
        narrow: false,
        accents: PANEL.accents,
    }
}

fn middle(rect: Area) -> Location {
    Location::new(
        (rect.left() + rect.right()) / 2.,
        (rect.top() + rect.bottom()) / 2.,
    )
}

fn said(rich: &Rich) -> Vec<&str> {
    let lines = rich.set.lines.iter();
    lines.map(|line| line.phrase.native.as_str()).collect()
}

/// Where the lines along and beside every edge of the cards and buttons cross: their edges,
/// their corners and the gaps between them.
fn around_every_edge(rich: &Rich) -> Vec<Location> {
    let cards = rich.surfaces.iter().flat_map(|s| s.cards.iter().copied());
    let areas: Vec<Area> = cards.chain(rich.buttons().map(|(_, rect)| rect)).collect();
    let beside = |edge: f64| [-7., -1., -0.25, 0., 0.25, 1., 7.].map(|by| edge + by);
    let lines = |edges: &dyn Fn(&Area) -> [f64; 2]| -> Vec<f64> {
        let mut lines: Vec<_> = areas.iter().flat_map(edges).flat_map(beside).collect();
        lines.sort_by(f64::total_cmp);
        lines.dedup();
        lines
    };
    let xs = lines(&|r| [r.left(), r.right()]);
    let ys = lines(&|r| [r.top(), r.bottom()]);
    (xs.iter())
        .flat_map(|&x| ys.iter().map(move |&y| Location::new(x, y)))
        .collect()
}

#[test]
fn every_state_fits_and_each_button_is_hit_where_it_is() {
    for scale in scales() {
        for sample in samples(scale) {
            let rich = rich(&sample);
            let output = sample.view.frame.logical_rect().to_f64();
            for (decision, rect) in rich.buttons() {
                let name = &sample.name;
                assert!(output.contains_point(rect.origin()), "{name}");
                assert_eq!(rich.decision(middle(rect)), Some(decision), "{name}");
                assert!(rich.contains(middle(rect)));
                let beside = Location::new(rect.left() - 2., middle(rect).y());
                assert_ne!(rich.decision(beside), Some(decision), "{name}");
            }
            let card = rich.surfaces[0].cards[0];
            assert_eq!(rich.decision(card.origin()), None);
            // The tree fills the room under the cards; only the cards take the pointer.
            assert!(!rich.contains(Location::new(2., output.bottom() - 2.)));
            assert!(card.right() <= output.right() - CORNER);
        }
    }
}

#[test]
fn a_prompt_has_one_deny_and_one_allow_and_every_grant_a_way_back() {
    for sample in samples(Scale120::ONE) {
        let rich = rich(&sample);
        let panel = &sample.view.panel;
        let count = |d| {
            rich.buttons()
                .filter(|(decision, _)| *decision == d)
                .count()
        };
        let asked = usize::from(panel.pending.is_some());
        assert_eq!(count(Decision::Allow), asked);
        assert_eq!(count(Decision::Deny), asked);
        for grant in &panel.active {
            let back = count(Decision::Take(grant.id))
                + count(Decision::TakeAll)
                + grant.pair.map_or(0, |id| count(Decision::Take(id)));
            assert!(back >= 1, "{}", sample.name);
        }
    }
}

#[test]
fn the_pointer_the_time_and_arming_change_neither_the_hits_nor_the_texts() {
    let mut sample = sample("conflict", Language::Japanese);
    let before = rich(&sample);
    let boxes = |rich: &Rich| rich.buttons().collect::<Vec<_>>();
    let points = around_every_edge(&before);
    let hits = |rich: &Rich| -> Vec<_> {
        let hit = |at: &Location| (rich.contains(*at), rich.decision(*at));
        points.iter().map(hit).collect()
    };
    let expected = hits(&before);
    for (decision, _) in before.buttons() {
        assert!(expected.contains(&(true, Some(decision))));
    }
    sample.view.panel.armed = false;
    for left in sample.view.panel.left.values_mut() {
        left.secs = 3;
    }
    let mut cues = vec![None];
    for (decision, _) in before.buttons() {
        for pressed in [false, true] {
            cues.push(Some(Cue { decision, pressed }));
        }
    }
    for cue in cues {
        sample.view.cue = cue;
        let after = rich(&sample);
        assert_eq!(boxes(&after), boxes(&before));
        // Not the tables themselves: the bar's filled part is a node, without a role.
        let same = hits(&after) == expected;
        assert!(same, "{cue:?} changes what is hit");
        assert_eq!(after.set, before.set);
    }
}

#[test]
fn a_covered_window_keeps_the_texts_but_has_no_badge() {
    let mut sample = sample("badge", Language::English);
    let shown = rich(&sample);
    assert_eq!(shown.surfaces.len(), 2);
    let badge = shown.surfaces[1].cards[0];
    let (&id, (_, rect)) = sample.view.windows.iter().next().unwrap();
    let rect = rect.unwrap();
    sample.view.occluders.insert(id, vec![rect]);
    let covered = rich(&sample);
    assert_eq!(covered.surfaces.len(), 1);
    assert_eq!(covered.set, shown.set);
    assert!(!covered.contains(middle(badge)));
    // Nor where the cards at the top are.
    sample.view.occluders.clear();
    let card = shown.surfaces[0].cards[0];
    let under = Area::from_edges(card.left(), 0., card.right(), 400.).unwrap();
    sample.view.windows.get_mut(&id).unwrap().1 = Some(under);
    assert_eq!(rich(&sample).surfaces.len(), 1);
}

#[test]
fn the_whole_identity_is_shown_and_never_cut() {
    let sample = sample("control-long-name", Language::Japanese);
    let request = sample.view.panel.pending.clone().unwrap();
    let rich = rich(&sample);
    let whole: String = (rich.set.lines.iter())
        .filter(|l| l.fit == Fit::Whole && l.role == Role::Caption)
        .map(|l| l.phrase.native.as_str())
        .collect();
    let identity = facts(&sample).request(&request).values.identity;
    let Scope::Window(id) = request.scope else {
        panic!("a window's request");
    };
    assert!(identity.ends_with(&sample.view.windows[&id].0));
    assert!(whole.contains(&identity), "{whole}");
    assert!(said(&rich).contains(&request.label.as_str()));
}

#[test]
fn no_japanese_text_is_wider_than_its_room() {
    // A full-width character is as wide as the font's size, whatever the weight.
    for sample in samples(Scale120::ONE) {
        for line in &rich(&sample).set.lines {
            let text = &line.phrase.native;
            let wide = text.chars().filter(|c| !c.is_ascii()).count();
            let narrow = text.chars().count() - wide;
            let width = (wide as f64 + 0.6 * narrow as f64) * line.role.size();
            let ours = line.fit == Fit::Whole && wide > 0;
            assert!(!ours || width <= line.room, "{}: {text}", sample.name);
        }
    }
}

/// One text to be read whole that is cut takes the fonts from all the others.
#[test]
fn english_to_be_read_whole_has_its_room_in_a_monospaced_font() {
    // A known overflow. `wrap` allows for less than a monospaced font takes, so on a card
    // narrower than the full one some sentences are too wide at some widths.
    let tight = ("It can click, scroll and type in this window.", 368.);
    let mut cut = Vec::new();
    for sample in samples(Scale120::ONE) {
        for line in &rich(&sample).set.lines {
            let text = line.phrase.native.as_str();
            let width = 0.6 * text.chars().count() as f64 * line.role.size();
            let whole = sample.language == Language::English && line.fit == Fit::Whole;
            if whole && width > line.room && (text, line.room) != tight {
                cut.push(format!("{}: {text}: {width} > {}", sample.name, line.room));
            }
        }
    }
    assert!(cut.is_empty(), "{cut:#?}");
}

#[test]
fn a_narrow_panel_leaves_no_word_alone_on_a_line() {
    let shown = rich(&sample("narrowest", Language::English));
    let said = said(&shown);
    assert!(said.contains(&"It can click, scroll and type in every app."));
    let request = "Agent #7 · PID 41207 · existing seat";
    assert!(said.contains(&request), "{said:?}");
}

#[test]
fn control_and_viewing_are_told_apart() {
    let says = |name, language, text: &str| {
        let sample = sample(name, language);
        said(&rich(&sample)).contains(&text)
    };
    let ja = Language::Japanese;
    let en = Language::English;
    assert!(says("control-window", ja, "画面の閲覧は含みません"));
    assert!(says(
        "control-window",
        en,
        "Viewing the screen is not included."
    ));
    assert!(says("control-window", ja, "操作を許可"));
    assert!(says("view-window", ja, "操作は含みません"));
    assert!(says("view-desktop", en, "Control is not included."));
    assert!(says("view-window", en, "Allow viewing"));
    assert!(!says("view-window", en, "Allow control"));
    assert!(says(
        "view-then-control",
        en,
        "It can already view this, and could then do both."
    ));
    assert!(!says("view-then-control", ja, "画面の閲覧は含みません"));
    assert!(says("conflict", ja, "切り替えて許可"));
    assert!(says(
        "conflict",
        ja,
        "許可すると「終了予定」の許可は終了します"
    ));
}

#[test]
fn the_seat_is_said_as_it_was_asked_for() {
    let mut sample = sample("control-window", Language::English);
    let own = "It uses a pointer and keyboard of its own.";
    let or_yours = "If an app cannot use them, its input looks like your own.";
    let separate = rich(&sample);
    assert!(said(&separate).contains(&own));
    assert!(said(&separate).contains(&or_yours));
    sample.view.panel.pending.as_mut().unwrap().access = Access::Input(SeatMode::Existing);
    let shared = rich(&sample);
    assert!(!said(&shared).contains(&own));
    assert!(said(&shared).contains(&"To apps, its input looks like your own."));
}

#[test]
fn another_connections_view_is_not_this_ones() {
    let mut sample = sample("view-then-control", Language::English);
    sample.view.panel.active[0].peer = 99;
    assert!(said(&rich(&sample)).contains(&"Viewing the screen is not included."));
}

/// The texts of `surface` in the template's order.
fn texts(surface: &Surface, set: &TextSet) -> Vec<TextLine> {
    let lines = surface.texts.values();
    lines.map(|&line| set.lines[line].clone()).collect()
}

#[test]
fn a_name_is_alone_in_its_text_after_the_whole_number() {
    for sample in samples(Scale120::ONE) {
        let rich = rich(&sample);
        let agents = &sample.view.panel.agents;
        let name = agents.values().find_map(|a| a.name.as_ref());
        let compact = sample.name.contains("compact");
        let named = sample.name.contains("named") || compact;
        assert_eq!(name.is_some(), named);
        let Some(name) = name.map(|n| n.as_str()) else {
            continue;
        };
        let mut seen = 0;
        for surface in &rich.surfaces {
            let texts = texts(surface, &rich.set);
            for (i, text) in texts.iter().enumerate() {
                let said = &text.phrase.native;
                assert!(said == name || !said.contains(name), "{said}");
                if said == name {
                    seen += 1;
                    assert_eq!(text.fit, Fit::Ellipsis);
                    let number = &texts[i - 1];
                    assert!(number.phrase.native.starts_with('#') && number.fit == Fit::Whole);
                }
            }
        }
        assert_eq!(
            seen,
            if sample.name.contains("compact-desktop") {
                0
            } else if compact {
                1
            } else {
                4
            },
            "{}: the question, two grants and a badge",
            sample.name
        );
    }
}

/// An ellipsis cannot reach them, whatever the sans-serif.
#[test]
fn the_number_and_the_pid_are_whole_in_the_question_and_the_list() {
    for (name, narrow) in [("named-wide", false), ("named-wide-narrow", true)] {
        for unnamed in [false, true] {
            let mut sample = sample(name, Language::Japanese);
            if unnamed {
                for agent in sample.view.panel.agents.values_mut() {
                    agent.name = None;
                }
            }
            let rich = rich(&sample);
            let texts = texts(&rich.surfaces[0], &rich.set);
            let whole = |wanted: &str| {
                (texts.iter()).any(|t| t.fit == Fit::Whole && t.phrase.native == wanted)
            };
            let request = sample.view.panel.pending.as_ref().unwrap();
            assert!(said(&rich).contains(&request.label.as_str()));
            for (peer, pid) in [(2, "PID 41202"), (1234, "PID 4194304")] {
                let number = format!("#{peer}");
                let agent = format!("Agent #{peer} · {pid}");
                match (narrow, unnamed) {
                    (true, false) => assert!(whole(&number) && whole(pid)),
                    (true, true) => {
                        // In two lines where one may be too short.
                        let start = (texts.iter()).position(|t| {
                            t.phrase
                                .native
                                .starts_with(&format!("Agent #{peer} · PID "))
                        });
                        let lines = &texts[start.unwrap()..];
                        let two = [&lines[0], lines.get(1).unwrap_or(&lines[0])];
                        assert!(two.iter().all(|t| t.fit == Fit::Whole) || whole(&agent));
                        let both = two.map(|t| t.phrase.native.as_str()).concat();
                        assert!(both.starts_with(&agent), "{both}");
                    }
                    (false, false) => {
                        assert!(whole(&number));
                        let line = texts
                            .iter()
                            .find(|t| t.phrase.native.contains(pid))
                            .unwrap();
                        let (upto, _) = line.phrase.native.split_once(pid).unwrap();
                        let values = Values {
                            requester: &format!("{upto}{pid}"),
                            ..Values::default()
                        };
                        let text = sample.language.say(&Say::Of(Data::Requester), &values);
                        assert_eq!(text.lines(line.room, line.role.size()).len(), 1);
                    }
                    (false, true) => assert!(
                        texts.iter().any(|t| t.phrase.native.contains(&agent)),
                        "as it always was"
                    ),
                }
            }
        }
    }
}

#[test]
fn a_named_badge_is_as_wide_as_the_window_lets_it_and_asks_for_no_text_as_that_changes() {
    let mut sample = sample("named-long", Language::English);
    let (&id, (_, rect)) = (sample.view.windows.iter())
        .find(|(_, (_, rect))| rect.is_some())
        .unwrap();
    let window = rect.unwrap();
    let from = |x| Area::from_edges(x, window.top(), window.right(), window.bottom()).unwrap();
    let mut at = |width: f64, above: Vec<Area>| {
        let (x, y) = (window.left(), window.top());
        let rect = Area::from_edges(x, y, x + width, window.bottom()).unwrap();
        sample.view.windows.get_mut(&id).unwrap().1 = Some(rect);
        sample.view.occluders.insert(id, above);
        rich(&sample)
    };
    let badge = |rich: &Rich| Some(rich.surfaces.get(1)?.cards[0]);
    let full = at(700., vec![]);
    assert_eq!(badge(&full).unwrap().width(), 400.);
    assert!(said(&full).contains(&"in control"));
    for (width, above, expected) in [
        (416., vec![], Some(400.)),
        (415., vec![], Some(300.)),
        (316., vec![], Some(300.)),
        (315., vec![], None),
        // The other window is over the end of the wide one only.
        (700., vec![from(350.)], Some(300.)),
        (700., vec![from(20.)], None),
    ] {
        let rich = at(width, above);
        let card = badge(&rich);
        assert_eq!(card.map(|c| c.width()), expected, "{width}");
        assert_eq!(rich.set, full.set);
        if let Some(card) = card {
            let button = rich.buttons().find(|(_, rect)| rect.intersects(&card));
            assert_eq!(button.unwrap().0, Decision::Take(1));
            assert_eq!(
                rich.badge_at(Location::new(card.left() + 60., middle(card).y())),
                Some(id)
            );
        }
    }
}

#[test]
fn too_small_an_output_has_no_rich_panel() {
    let mut sample = sample("control-window", Language::Japanese);
    for (width, height) in [(400, 900), (1280, 240)] {
        sample.view.frame = OutputFrame::new(
            koke_geom::Point::new(0, 0),
            koke_geom::Size::new(width, height).unwrap(),
            Scale120::ONE,
            koke_geom::Transform::Normal,
        )
        .unwrap();
        assert!(Rich::new(&sample.view, sample.language).is_none());
    }
}

#[test]
fn glyphs_come_back_from_their_keys_and_no_other_image_is_drawn() {
    for glyph in [Glyph::Pointer, Glyph::Eye, Glyph::Display, Glyph::Window] {
        let key = glyph.key(PANEL.accents.view);
        assert_eq!(Glyph::of_key(&key), Some((glyph, PANEL.accents.view)));
    }
    assert_eq!(Glyph::of_key(b"icon.png"), None);
    assert_eq!(Glyph::of_key(&[]), None);
}

#[test]
fn every_width_between_the_narrowest_and_the_full_one_shows_all_of_it() {
    for scale in scales() {
        let at_one = samples(Scale120::ONE).into_iter();
        for mut sample in at_one.filter(|s| s.view.panel.pending.is_some()) {
            for logical in (492..=640).step_by(3) {
                let physical = |v: i32| (f64::from(v) * scale.as_f64()).ceil() as i32;
                sample.view.frame = OutputFrame::new(
                    koke_geom::Point::new(0, 0),
                    koke_geom::Size::new(physical(logical), physical(1100)).unwrap(),
                    scale,
                    koke_geom::Transform::Normal,
                )
                .unwrap();
                let rich = rich(&sample);
                let card = rich.surfaces[0].cards[0];
                let button = |decision| {
                    let mut buttons = rich.buttons();
                    buttons.find(|(d, _)| *d == decision).unwrap().1
                };
                let (deny, allow) = (button(Decision::Deny), button(Decision::Allow));
                let near = |a: f64, b: f64| (a - b).abs() < 0.6;
                let name = &sample.name;
                assert!(near(deny.left() - card.left(), 24.), "{name} {logical}");
                assert!(near(allow.left() - deny.right(), 12.), "{name} {logical}");
                assert!(near(card.right() - allow.right(), 24.), "{name} {logical}");
                assert!(allow.width() > deny.width(), "{name} {logical}");
                let stray = |line: &&str| line.starts_with(['、', '。']);
                assert_eq!(
                    said(&rich).into_iter().find(stray),
                    None,
                    "{name} {logical}"
                );
            }
        }
    }
}

#[test]
fn each_button_is_in_the_state_of_the_pointer_and_allow_sleeps_until_armed() {
    let mut sample = sample("conflict", Language::English);
    let states = |sample: &Sample| -> Vec<_> {
        let looks = rich(sample).button_looks();
        looks.iter().map(|l| (l.key.decision, l.state)).collect()
    };
    let all = states(&sample);
    assert_eq!(all.len(), 5);
    assert!(all.iter().all(|(_, state)| *state == ButtonState::Rest));
    for (over, _) in all {
        for (pressed, state) in [(false, ButtonState::Hovered), (true, ButtonState::Pressed)] {
            sample.view.cue = Some(Cue {
                decision: over,
                pressed,
            });
            sample.view.panel.armed = true;
            for (decision, now) in states(&sample) {
                let expected = if decision == over {
                    state
                } else {
                    ButtonState::Rest
                };
                assert_eq!(now, expected, "{decision:?} with the pointer on {over:?}");
            }
            sample.view.panel.armed = false;
            let allow = (Decision::Allow, ButtonState::Asleep);
            assert!(states(&sample).contains(&allow));
        }
    }
}

#[test]
fn a_joint_request_and_its_single_way_back() {
    let prompt = rich(&sample("joint-window", Language::Japanese));
    let words = said(&prompt).join("");
    assert!(words.contains("閲覧と操作を許可"));
    assert!(words.contains("10 分") && words.contains("30 分"));
    assert!(!words.contains("含みません"));
    let pair = rich(&sample("compact-pair", Language::Japanese));
    let card = pair.surfaces[0].cards[0];
    for (_, rect) in pair.buttons() {
        assert_eq!(rect.top() - card.top(), 10.);
        assert_eq!(card.bottom() - rect.bottom(), 10.);
        assert_eq!(rect.height(), 32.);
    }
    assert!(said(&pair).contains(&"閲覧・操作中"));
    assert_eq!(pair.buttons().count(), 2);
    for wanted in [Decision::Take(9), Decision::ToggleList] {
        assert!(pair.buttons().any(|(d, _)| d == wanted));
    }
    let partial = rich(&sample("partial", Language::Japanese));
    assert!(said(&partial).join("").contains("操作のみ終了予定"));
}

#[test]
fn extension_stays_put_when_activity_changes_the_reason() {
    let mut s = sample("closing-limit", Language::Japanese);
    let before = rich(&s);
    assert!(before.buttons().any(|(d, _)| d == Decision::Extend(9)));
    let closing = s.view.panel.closing.get_mut(&9).unwrap();
    closing.by = crate::app::agent::EndsBy::Unused;
    closing.left.secs = 10;
    let after = rich(&s);
    assert_eq!(
        before.buttons().collect::<Vec<_>>(),
        after.buttons().collect::<Vec<_>>()
    );
    assert!(said(&after).contains(&"使われていません"));
}

#[test]
fn orphaned_and_independent_access_stay_separate() {
    let mut s = sample("compact-pair", Language::Japanese);
    s.view.panel.active[1].pair = None;
    let separate = rich(&s);
    assert!(separate.buttons().any(|(d, _)| d == Decision::TakeAll));
    s.view.panel.active.pop();
    let orphan = rich(&s);
    assert!(orphan.buttons().any(|(d, _)| d == Decision::Take(10)));
    assert!(said(&orphan).contains(&"閲覧中"));
}

#[test]
fn terms_use_the_snapshot_and_skip_disabled_conditions() {
    use std::time::Duration;
    let mut s = sample("joint-narrow", Language::Japanese);
    for away in [None, Some(Duration::from_secs(480 * 60))] {
        for limit in [None, Some(Duration::from_secs(1440 * 60))] {
            let terms = &mut s.view.panel.pending.as_mut().unwrap().terms;
            terms.unused = Duration::from_secs(120 * 60);
            terms.away = away;
            terms.limit = limit;
            let words = said(&rich(&s)).join("");
            assert!(words.contains("120 分"));
            assert_eq!(words.contains("480 分"), away.is_some());
            assert_eq!(words.contains("1440 分"), limit.is_some());
            assert_eq!(words.contains("返却"), limit.is_none());
        }
    }
}

#[test]
fn activity_in_one_row_cannot_move_a_take_back_or_extension_in_another() {
    use crate::app::agent::{Closing, EndsBy, Remaining};
    let mut s = sample("open", Language::Japanese);
    let closing = Closing {
        left: Remaining {
            secs: 55,
            total: 300,
        },
        by: EndsBy::Away,
        extendable: true,
    };
    s.view.panel.closing.insert(3, closing);
    let before = rich(&s);
    s.view.panel.closing.insert(
        1,
        Closing {
            extendable: false,
            by: EndsBy::Unused,
            ..closing
        },
    );
    let after = rich(&s);
    assert_eq!(
        before.buttons().collect::<Vec<_>>(),
        after.buttons().collect::<Vec<_>>()
    );
}

#[test]
fn a_single_desktop_row_never_ends_unrelated_access() {
    use crate::app::agent_ui::layout::Layout;

    let mut s = sample("desktop-active", Language::English);
    let mut screen = s.view.panel.active[0].clone();
    screen.id = 2;
    screen.access = Access::Screen;
    screen.pair = Some(1);
    s.view.panel.active[0].pair = Some(2);
    s.view.panel.active.push(screen);
    s.view.panel.pending = sample("view-desktop", Language::English).view.panel.pending;
    let rich = rich(&s);
    let plain = Layout::new(&s.view).unwrap();
    for actions in [
        rich.buttons().map(|(d, _)| d).collect::<Vec<_>>(),
        plain.cards[0].buttons.iter().map(|b| b.decision).collect(),
    ] {
        assert!(actions.contains(&Decision::Take(1)));
        assert!(!actions.contains(&Decision::TakeAll));
    }
}

#[test]
fn summary_counts_joint_rows_once_and_fits_the_smallest_card() {
    use crate::app::agent_ui::layout::Layout;

    for (language, joint, mixed, narrow) in [
        (
            Language::English,
            "View + control 2",
            "View + control 2 · Control 1 · View 11",
            "View+control 2·Control 1·View 11",
        ),
        (
            Language::Japanese,
            "閲覧・操作 2 件",
            "閲覧・操作 2 件 · 操作 1 件 · 閲覧 11 件",
            "閲覧・操作 2件·操作 1件·閲覧 11件",
        ),
    ] {
        let mut s = sample("compact-pair", language);
        let mut second = s.view.panel.active.clone();
        for grant in &mut second {
            grant.id += 20;
            grant.pair = grant.pair.map(|id| id + 20);
        }
        s.view.panel.active.extend(second);
        assert!(said(&rich(&s)).contains(&joint));
        let mut solo = s.view.panel.active[1].clone();
        solo.pair = None;
        for id in 40..52 {
            solo.id = id;
            s.view.panel.active.push(solo.clone());
            solo.access = Access::Screen;
        }
        assert!(said(&rich(&s)).contains(&mixed));
        s.view.frame = sample("joint-narrow", language).view.frame;
        let compact = rich(&s);
        let line = compact
            .set
            .lines
            .iter()
            .find(|l| l.phrase.native == narrow)
            .unwrap();
        let width: f64 = narrow
            .chars()
            .map(|c| if c.is_ascii() { 0.6 } else { 1.0 })
            .sum();
        assert!(width * line.role.size() <= line.room);
        let layout = Layout::new(&s.view).unwrap();
        assert_eq!(
            layout.cards[0].labels[0].text,
            "View + control 2 · Control 1 · View 11"
        );
    }
}

#[test]
fn a_compact_name_gets_room_before_the_app_is_ellipsized() {
    let mut s = sample("compact", Language::Japanese);
    s.view.panel.agents.get_mut(&7).unwrap().name =
        Some(crate::app::agent::AgentName::parse("Research aide").unwrap());
    let card = rich(&s);
    let room = |name: &str| {
        card.set
            .lines
            .iter()
            .find(|line| line.phrase.native == name)
            .unwrap()
            .room
    };
    assert!(room("Research aide") >= 100.);
    assert!(room("org.gnome.TextEditor") >= 100.);
    let english = rich(&sample("compact", Language::English));
    assert!(
        english
            .set
            .lines
            .iter()
            .any(|line| { line.phrase.native == "org.gnome.TextEditor" && line.room >= 120. })
    );
}

#[test]
fn take_back_stays_on_the_right_when_details_and_warnings_appear() {
    for lang in [Language::Japanese, Language::English] {
        for name in ["compact-pair", "several"] {
            let mut s = sample(name, lang);
            let take = if name == "several" {
                Decision::TakeAll
            } else {
                Decision::Take(9)
            };
            let button = |r: &Rich, d| r.buttons().find(|(act, _)| *act == d).unwrap().1;
            let collapsed = rich(&s);
            let stop = button(&collapsed, take);
            assert!(button(&collapsed, Decision::ToggleList).right() < stop.left());
            assert!(
                (12.0..=15.0).contains(&(collapsed.surfaces[0].cards[0].right() - stop.right()))
            );
            s.view.panel.expanded = true;
            let open = rich(&s);
            assert_eq!(button(&open, take), stop);
            let id = if name == "several" { 1 } else { 9 };
            let warning = sample("closing-limit", lang).view.panel.closing[&9];
            s.view.panel.closing.insert(id, warning);
            s.view.panel.expanded = false;
            let warned = rich(&s);
            assert_eq!(button(&warned, take), stop);
            let extend = button(&warned, Decision::Extend(id));
            assert_eq!(extend.right(), stop.right());
            for (_, rect) in collapsed.buttons().chain(open.buttons()) {
                assert!(!extend.intersects(&rect));
            }
        }
    }
}

#[test]
fn narrow_joint_question_breaks_after_the_scope() {
    let question = rich(&sample("joint-narrow", Language::Japanese));
    assert!(said(&question).iter().any(|line| line.ends_with("操作を")));
    assert!(said(&question).contains(&"許可しますか？"));
}

#[test]
fn wrapped_notices_stay_inside_the_card() {
    for s in samples(Scale120::ONE)
        .into_iter()
        .filter(|s| s.name.contains("notice"))
    {
        let shown = rich(&s);
        let surface = &shown.surfaces[0];
        let card = surface.cards[0];
        for item in surface.scene.items() {
            if matches!(&item.paint, koke_ui::Paint::Text(_)) {
                let x = surface.origin.x() + item.frame.left();
                let y = surface.origin.y() + item.frame.top();
                assert!(
                    x >= card.left() && x + item.frame.width() <= card.right(),
                    "{}",
                    s.name
                );
                assert!(
                    y >= card.top() && y + item.frame.height() <= card.bottom(),
                    "{}",
                    s.name
                );
            }
        }
    }
}

#[test]
fn narrow_desktop_scope_is_whole_even_with_a_named_pair() {
    for (lang, label, details) in [
        (Language::Japanese, "デスクトップ全体", "デスクトップ全体"),
        (Language::English, "Desktop", "Entire desktop"),
    ] {
        for name in ["compact-desktop-narrow", "compact-desktop-open"] {
            let card = rich(&sample(name, lang));
            let target = card
                .set
                .lines
                .iter()
                .find(|l| l.phrase.native == label)
                .unwrap();
            assert_eq!(target.fit, Fit::Whole);
            assert!(target.room >= if lang == Language::Japanese { 96. } else { 51. });
            assert!(said(&card).contains(&"#7"));
            if name.ends_with("open") {
                assert_eq!(
                    said(&card).join("").matches(details).count(),
                    if lang == Language::Japanese { 2 } else { 1 }
                );
            }
        }
    }
}
