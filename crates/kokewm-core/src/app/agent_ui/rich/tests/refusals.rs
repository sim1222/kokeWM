// SPDX-License-Identifier: GPL-3.0-or-later
//! A template that asks with a part missing is not shown, whatever wrote it.

use super::*;
use crate::app::agent_ui::layout::Layout;
use crate::app::agent_ui::template::{
    Act, Align, BoxStyle, Data, Direction, Extent, Fit, Justify, Look, PANEL, PanelDefinition,
    Part, Say, TextAlign, Tone, Type,
};

const INK: Tone = Tone::Fixed(koke_ui::Color::WHITE);
const FILL: Tone = Tone::Fixed(koke_ui::Color(0x1119_24FF));
const LOOK: Look = Look {
    fill: FILL,
    edge: INK,
    ink: INK,
};
const COLUMN: BoxStyle = BoxStyle {
    direction: Direction::Column,
    align: Align::Start,
    justify: Justify::Start,
    gap: 4.,
    padding: [8.; 4],
    radius: 8.,
    border: 1.,
    shadows: &[],
};

const fn px(px: f32) -> Extent {
    Extent { full: false, px }
}

const fn button(act: Act) -> Part {
    Part::Button {
        act,
        text: Say::Words {
            ja: "答え",
            en: "Answer",
        },
        width: px(120.),
        height: 32.,
        radius: 8.,
        rest: LOOK,
        hover: LOOK,
        pressed: LOOK,
        asleep: LOOK,
    }
}

const fn label(data: Data, fit: Fit, wrap: bool) -> Part {
    Part::Label {
        text: Say::Of(data),
        font: Type::Caption,
        width: px(380.),
        room: None,
        ink: INK,
        align: TextAlign::Start,
        fit,
        wrap,
    }
}

fn boxed(children: &[Part], card: bool) -> Part {
    Part::Box {
        style: COLUMN,
        width: Some(px(400.)),
        height: None,
        fill: Some(FILL),
        edge: Some(INK),
        layer: false,
        card,
        children: Box::leak(children.to_vec().into_boxed_slice()),
    }
}

fn card(children: &[Part]) -> Part {
    boxed(children, true)
}

const APP: Part = label(Data::AppName, Fit::Ellipsis, false);
const IDENTITY: Part = label(Data::Identity, Fit::Whole, true);
const REQUESTER: Part = label(Data::Requester, Fit::Ellipsis, true);
const DENY: Part = button(Act::Deny);
const ALLOW: Part = button(Act::Allow);
const TAKE: Part = button(Act::Take);
const TAKE_ALL: Part = button(Act::TakeAll);

fn shows(panel: &PanelDefinition, sample: &Sample) -> bool {
    Rich::of(panel, &sample.view, sample.language).is_some()
}

/// `prompt` laid out for the request of `sample` and not checked, and what it shows whole.
fn laid(prompt: &Part, sample: &Sample) -> (Surface, Vec<Data>) {
    let facts = facts(sample);
    let request = sample.view.panel.pending.as_ref().unwrap();
    let mut lines = Lines::with_figures();
    let mut form = Form::new(&mut lines, facts, SurfaceKey::Main, 540.);
    let mut cards = Vec::new();
    form.expand(prompt, &facts.request(request), &mut cards)
        .unwrap();
    let root = form.column(0., Align::Center, cards);
    let read = std::mem::take(&mut form.read);
    let room = Area::from_edges(16., 16., 556., 716.).unwrap();
    (Surface::new(form, root, room).unwrap(), read)
}

#[test]
fn a_prompt_with_a_part_missing_is_not_shown() {
    let asked = sample("control-window", Language::English);
    let with = |prompt| PanelDefinition { prompt, ..*PANEL };
    let whole = [APP, IDENTITY, REQUESTER, DENY, ALLOW];
    assert!(shows(&with(card(&whole)), &asked));

    let cut = label(Data::Identity, Fit::Ellipsis, false);
    let wrapped = label(Data::Identity, Fit::Ellipsis, true);
    let Part::Label {
        text,
        font,
        width,
        ink,
        align,
        fit,
        wrap,
        ..
    } = IDENTITY
    else {
        unreachable!("a label");
    };
    let with_room = |room| Part::Label {
        text,
        font,
        width,
        room: Some(room),
        ink,
        align,
        fit,
        wrap,
    };
    let within = [APP, with_room(380.), REQUESTER, DENY, ALLOW];
    assert!(shows(&with(card(&within)), &asked));
    let refused: [(&str, Part); 13] = [
        ("nothing", card(&[])),
        ("no Allow", card(&[APP, IDENTITY, REQUESTER, DENY])),
        ("no Deny", card(&[APP, IDENTITY, REQUESTER, ALLOW])),
        (
            "two Allows",
            card(&[APP, IDENTITY, REQUESTER, DENY, ALLOW, ALLOW]),
        ),
        ("no app", card(&[IDENTITY, REQUESTER, DENY, ALLOW])),
        ("no identity", card(&[APP, REQUESTER, DENY, ALLOW])),
        ("cut identity", card(&[APP, cut, REQUESTER, DENY, ALLOW])),
        (
            "identity in lines that may be cut",
            card(&[APP, wrapped, REQUESTER, DENY, ALLOW]),
        ),
        (
            "identity past its slot",
            card(&[APP, with_room(381.), REQUESTER, DENY, ALLOW]),
        ),
        ("no requester", card(&[APP, IDENTITY, DENY, ALLOW])),
        (
            "a way to end a grant that is none",
            card(&[APP, IDENTITY, REQUESTER, DENY, ALLOW, TAKE]),
        ),
        (
            "a way to end everything",
            card(&[APP, IDENTITY, REQUESTER, DENY, ALLOW, TAKE_ALL]),
        ),
        ("no card", boxed(&whole, false)),
    ];
    for (name, prompt) in refused {
        assert!(!shows(&with(prompt), &asked), "{name}");
    }
    // Deny is taller than the box it is in, so it reaches over Allow below that box.
    let low = Part::Box {
        style: BoxStyle {
            padding: [0.; 4],
            ..COLUMN
        },
        width: None,
        height: Some(10.),
        fill: None,
        edge: None,
        layer: false,
        card: false,
        children: &[DENY],
    };
    let over = card(&[APP, IDENTITY, REQUESTER, low, ALLOW]);
    let (surface, read) = laid(&over, &asked);
    let buttons: Vec<Area> = surface.decisions.values().map(|(_, area)| *area).collect();
    let [deny, allow] = buttons[..] else {
        panic!("Deny and Allow: {buttons:?}");
    };
    assert!(deny.intersects(&allow), "{deny:?} {allow:?}");
    assert_eq!(
        check::cards(&surface, &asked.view.panel, &read),
        Err("a button over another")
    );
    assert!(!shows(&with(over), &asked), "one button over another");
    let mut far = COLUMN;
    far.padding = [8., 8., 8., 380.];
    let Part::Box { children, .. } = card(&whole) else {
        unreachable!("a card is a box");
    };
    let beside = Part::Box {
        style: far,
        width: Some(px(400.)),
        height: None,
        fill: Some(FILL),
        edge: Some(INK),
        layer: false,
        card: true,
        children,
    };
    let (surface, read) = laid(&beside, &asked);
    assert_eq!(
        check::cards(&surface, &asked.view.panel, &read),
        Err("a button that is not on a card")
    );
    assert!(!shows(&with(beside), &asked), "the buttons beside the card");

    // The bitmap controls ask instead.
    let bitmap = Layout::new(&asked.view).unwrap();
    let answers: Vec<_> = (bitmap.cards.iter())
        .flat_map(|card| &card.buttons)
        .map(|button| button.decision)
        .collect();
    assert!(answers.contains(&Decision::Deny) && answers.contains(&Decision::Allow));
}

#[test]
fn a_list_without_a_way_back_from_each_grant_is_not_shown() {
    let several = sample("open", Language::English);
    let with = |active| PanelDefinition { active, ..*PANEL };
    const EACH: Part = Part::Each(&TAKE);
    const TOGGLE: Part = button(Act::ToggleList);
    let compact = sample("several", Language::English);
    assert!(shows(&with(card(&[TAKE_ALL, TOGGLE])), &compact));
    assert!(!shows(&with(card(&[TOGGLE])), &compact));
    assert!(!shows(&with(card(&[TAKE_ALL, TOGGLE])), &several));
    assert!(shows(&with(card(&[TAKE_ALL, TOGGLE, EACH])), &several));
    let closing = sample("closing-limit", Language::English);
    assert!(!shows(&with(card(&[EACH])), &closing));
    assert!(!shows(&with(card(&[EACH])), &several));
    assert!(
        !shows(&with(card(&[TAKE_ALL, EACH])), &several),
        "no list toggle"
    );
    assert!(!shows(&with(card(&[TAKE_ALL])), &several));
    assert!(!shows(&with(card(&[EACH, EACH])), &several));
    assert!(!shows(&with(card(&[APP])), &several));
    assert!(!shows(&with(card(&[EACH, ALLOW])), &several));
}

#[test]
fn a_badge_ends_its_own_grant_or_is_not_shown() {
    let controlled = sample("badge", Language::English);
    let with = |badge| PanelDefinition { badge, ..*PANEL };
    let small = |children: &[Part]| {
        let Part::Box {
            style, children, ..
        } = card(children)
        else {
            unreachable!("a card is a box");
        };
        Part::Box {
            style: BoxStyle {
                padding: [0.; 4],
                ..style
            },
            width: Some(px(200.)),
            height: None,
            fill: None,
            edge: None,
            layer: false,
            card: true,
            children,
        }
    };
    assert!(shows(&with(small(&[TAKE])), &controlled));
    for wrong in [&[][..], &[TAKE_ALL], &[DENY], &[TAKE, TAKE]] {
        assert!(!shows(&with(small(wrong)), &controlled));
    }
}
