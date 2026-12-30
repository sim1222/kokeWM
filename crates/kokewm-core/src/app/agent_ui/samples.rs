// SPDX-License-Identifier: GPL-3.0-or-later
//! The states of the controls to look at and to test the layout with.

use koke_geom::{OutputFrame, Point, Rect, Scale120, Size, Transform};

use super::words::Language;
use super::{Area, View};
use crate::app::agent::{
    Access, Agent, AgentName, Closing, Cue, Decision, EndsBy, Grant, Notice, Panel, Remaining,
    Scope, SeatMode, Terms,
};
use crate::wm::WindowId;

pub(super) struct Sample {
    /// `<language>-<state>`.
    pub(super) name: String,
    pub(super) view: View,
    pub(super) language: Language,
}

const EDITOR: (u32, &str) = (3, "k3f9a27c1.4 org.gnome.TextEditor");
const BROWSER: (u32, &str) = (5, "k3f9a27c1.7 org.mozilla.firefox");
const LONG: (u32, &str) = (
    8,
    "k3f9a27c1.12 com.example.workspace.WonderfullyWideMultimediaWorkstation.Main1",
);

/// Names agents may give themselves: what they are of, and the longest in each.
pub(super) const NAMES: [(&str, &str); 4] = [
    ("short", "Claude"),
    ("long", "Release notes researcher"),
    ("wide", "長い名前を付けた調査エージェントの動作確認用の例"),
    ("rtl", "مساعد البحث والكتابة"),
];

fn window((index, _): (u32, &str)) -> Scope {
    Scope::Window(WindowId::from_parts(index, 1))
}

fn grant(id: u64, peer: u64, scope: Scope, access: Access) -> Grant {
    let seat = match access {
        Access::Input(SeatMode::Existing) => "existing seat",
        Access::Input(SeatMode::Separate) => "separate seat",
        Access::Screen => "view screen",
    };
    Grant {
        id,
        peer,
        label: format!("Agent #{peer} · PID {} · {seat}", pid(peer)),
        scope,
        access,
        fallback: false,
        epoch: 1,
        sole: false,
        terms: Terms::for_scope(&Default::default(), scope, false),
        pair: None,
    }
}

/// As large as one can be for the agents of large numbers.
fn pid(peer: u64) -> u32 {
    if peer < 1000 {
        41_200 + peer as u32
    } else {
        4_194_304
    }
}

const OWN: Access = Access::Input(SeatMode::Separate);
const SHARED: Access = Access::Input(SeatMode::Existing);

/// An output of `width` by `height` logical px at `scale`.
fn frame(scale: Scale120, width: f64, height: f64) -> OutputFrame {
    let physical = |v: f64| (v * scale.as_f64()).round() as i32;
    OutputFrame::new(
        Point::new(0, 0),
        Size::new(physical(width), physical(height)).unwrap(),
        scale,
        Transform::Normal,
    )
    .unwrap()
}

fn view(frame: OutputFrame, pending: Option<Grant>, active: Vec<Grant>) -> View {
    let time = |grant: &Grant, secs, total| (grant.id, Remaining { secs, total });
    let left = pending.iter().map(|g| time(g, 24, 30)).collect();
    let agent = |g: &Grant| {
        let (pid, name) = (pid(g.peer), None);
        (g.peer, Agent { pid, name })
    };
    let panel = Panel {
        revision: 4,
        agents: active.iter().chain(&pending).map(agent).collect(),
        pending,
        active,
        notice: None,
        expanded: false,
        closing: Default::default(),
        left,
        armed: true,
    };
    let label = |scope| {
        [EDITOR, BROWSER, LONG]
            .into_iter()
            .find(|w| window(*w) == scope)
            .map_or("All displays", |w| w.1)
            .to_owned()
    };
    View::new(frame, panel, label, |_| None)
}

fn at(mut view: View, app: (u32, &str), rect: Area) -> View {
    let Scope::Window(id) = window(app) else {
        unreachable!("a window's scope");
    };
    view.windows.get_mut(&id).expect("a shown target").1 = Some(rect);
    view
}

/// `view` with every agent called `name`.
fn named(mut view: View, name: &str) -> View {
    for agent in view.panel.agents.values_mut() {
        agent.name = Some(AgentName::parse(name).unwrap());
    }
    view
}

/// Every state in both languages, on outputs of `scale`.
pub(super) fn samples(scale: Scale120) -> Vec<Sample> {
    let wide = frame(scale, 1280., 800.);
    let ask = |app, access| grant(9, 7, window(app), access);
    let whole = |access| grant(9, 7, Scope::Desktop, access);
    let cued = |decision, pressed| {
        let mut v = view(wide, Some(ask(EDITOR, OWN)), vec![]);
        v.cue = Some(Cue { decision, pressed });
        v
    };
    let mut asleep = view(wide, Some(ask(EDITOR, OWN)), vec![]);
    asleep.panel.armed = false;
    let mut notice = view(wide, None, vec![]);
    notice.panel.notice = Some(crate::app::agent::Notice {
        text: "Control returned",
        expiry: None,
    });
    let room = Rect::from_edges(180., 260., 980., 700.).unwrap();
    let badge = at(
        view(wide, None, vec![grant(1, 2, window(EDITOR), OWN)]),
        EDITOR,
        room,
    );
    let conflict = view(
        wide,
        Some(ask(EDITOR, OWN)),
        vec![
            grant(1, 2, window(EDITOR), SHARED),
            grant(2, 3, window(BROWSER), Access::Screen),
        ],
    );
    let both = view(
        wide,
        Some(ask(BROWSER, SHARED)),
        vec![grant(1, 7, window(BROWSER), Access::Screen)],
    );
    let narrowest = view(
        frame(scale, 492., 960.),
        Some(whole(SHARED)),
        vec![grant(1, 2, window(EDITOR), OWN)],
    );
    let several = vec![
        grant(1, 2, window(EDITOR), OWN),
        grant(2, 3, window(BROWSER), Access::Screen),
        grant(3, 3, Scope::Desktop, Access::Screen),
    ];
    let views = [
        (
            "view-window",
            view(wide, Some(ask(BROWSER, Access::Screen)), vec![]),
        ),
        (
            "view-desktop",
            view(wide, Some(whole(Access::Screen)), vec![]),
        ),
        ("control-window", view(wide, Some(ask(EDITOR, OWN)), vec![])),
        ("control-desktop", view(wide, Some(whole(SHARED)), vec![])),
        (
            "control-long-name",
            view(wide, Some(ask(LONG, OWN)), vec![]),
        ),
        ("conflict", conflict),
        ("view-then-control", both),
        ("asleep", asleep),
        ("hover", cued(Decision::Allow, false)),
        ("pressed", cued(Decision::Allow, true)),
        ("hover-deny", cued(Decision::Deny, false)),
        ("badge", badge),
        ("several", view(wide, None, several.clone())),
        (
            "desktop-active",
            view(wide, None, vec![grant(1, 2, Scope::Desktop, SHARED)]),
        ),
        (
            "viewing",
            view(
                wide,
                None,
                vec![grant(1, 2, window(BROWSER), Access::Screen)],
            ),
        ),
        ("notice", notice),
        (
            "narrow",
            view(frame(scale, 540., 960.), Some(ask(EDITOR, OWN)), vec![]),
        ),
        ("narrowest", narrowest),
    ];
    let mut views: Vec<_> = views.map(|(name, view)| (name.to_owned(), view)).into();
    let mut joint = ask(EDITOR, OWN);
    joint.pair = Some(10);
    let mut desktop = whole(SHARED);
    desktop.pair = Some(10);
    let mut screen = grant(10, 7, window(EDITOR), Access::Screen);
    screen.pair = Some(9);
    let pair = vec![screen, joint.clone()];
    let mut desktop_pair = pair.clone();
    for grant in &mut desktop_pair {
        grant.scope = Scope::Desktop;
    }
    let compact = named(view(frame(scale, 492., 960.), None, desktop_pair), "Claude");
    let mut expanded = compact.clone();
    expanded.panel.expanded = true;
    let mut open = view(wide, None, several);
    open.panel.expanded = true;
    let single = named(view(wide, None, vec![ask(EDITOR, OWN)]), "Claude");
    views.extend([
        (
            "joint-window".into(),
            view(wide, Some(joint.clone()), vec![]),
        ),
        (
            "joint-desktop".into(),
            view(wide, Some(desktop.clone()), vec![]),
        ),
        (
            "joint-narrow".into(),
            view(frame(scale, 492., 960.), Some(desktop), vec![]),
        ),
        ("compact".into(), single),
        ("compact-desktop-narrow".into(), compact),
        ("compact-desktop-open".into(), expanded),
        (
            "compact-pair".into(),
            named(view(wide, None, pair.clone()), "Claude"),
        ),
        (
            "partial".into(),
            view(wide, Some(grant(11, 8, window(EDITOR), OWN)), pair),
        ),
        ("open".into(), open),
    ]);
    for (name, by, minutes) in [
        ("unused", EndsBy::Unused, 5),
        ("away", EndsBy::Away, 10),
        ("limit", EndsBy::Limit, 30),
    ] {
        let mut closing = view(wide, None, vec![whole(SHARED)]);
        closing.panel.closing.insert(
            9,
            Closing {
                by,
                left: Remaining {
                    secs: if by == EndsBy::Limit { 300 } else { 45 },
                    total: minutes * 60,
                },
                extendable: by == EndsBy::Limit,
            },
        );
        if by == EndsBy::Unused {
            let mut overlap = closing.clone();
            overlap.panel.closing.get_mut(&9).unwrap().extendable = true;
            views.push(("closing-extend".into(), overlap));
        }
        views.push((format!("closing-{name}"), closing));
        let mut ended = view(wide, None, vec![]);
        ended.panel.notice = Some(Notice {
            text: "Access expired",
            expiry: Some((by, minutes)),
        });
        views.push((format!("notice-{name}"), ended));
    }
    for (kind, name) in NAMES {
        // The question, the list and the window's own badge at once.
        let all = |frame: OutputFrame, width, access| {
            let pending = Some(ask(EDITOR, access));
            let active = vec![
                grant(1, 2, window(EDITOR), SHARED),
                grant(2, 1234, window(BROWSER), Access::Screen),
            ];
            let bottom = frame.logical_rect().to_f64().bottom() - 20.;
            let below = Rect::from_edges(20., bottom - 100., 20. + width, bottom).unwrap();
            named(at(view(frame, pending, active), EDITOR, below), name)
        };
        views.push((
            format!("named-{kind}"),
            all(frame(scale, 1280., 860.), 700., SHARED),
        ));
        // With the longest of what a request says.
        let narrow = all(frame(scale, 492., 960.), 400., OWN);
        views.push((format!("named-{kind}-narrow"), narrow));
    }
    let mut samples = Vec::new();
    for (prefix, language) in [("ja", Language::Japanese), ("en", Language::English)] {
        samples.extend(views.iter().map(|(name, view)| Sample {
            name: format!("{prefix}-{name}"),
            view: view.clone(),
            language,
        }));
    }
    samples
}
