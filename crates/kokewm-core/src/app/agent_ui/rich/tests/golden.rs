// SPDX-License-Identifier: GPL-3.0-or-later
//! Every sample's boxes, texts and items at rest, as text.

use std::fmt::Write;

use koke_ui::{Fill, Paint, UiRect};

use super::*;

const GOLDEN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/agent-panel.txt");

const HEAD: &str = "\
# The agent controls in every state, Japanese at scale 1 and English at scale 1.5, written by
# app::agent_ui::rich::tests::golden. Check a change's intent in its diff, then write it again
# with KOKE_REGEN=1 cargo test -p kokewm-core --lib agent_ui::rich::tests::golden
# Boxes are left top width height in logical px, an item's in its surface.
";

fn area(r: Area) -> String {
    format!("{} {} {} {}", r.left(), r.top(), r.width(), r.height())
}

fn frame(r: UiRect) -> String {
    format!("{} {} {} {}", r.left(), r.top(), r.width(), r.height())
}

fn paint(surface: &Surface, set: &TextSet, item: &koke_ui::Item) -> String {
    match &item.paint {
        Paint::Fill(Fill::Solid(c)) => format!("fill {:08X} r{}", c.0, item.corner_radius),
        Paint::Border { width, color } => {
            format!("border {width} {:08X} r{}", color.0, item.corner_radius)
        }
        Paint::Shadow(s) => format!("shadow {:08X} {} {}", s.color.0, s.radius, s.offset_y),
        Paint::Image(key) => {
            let (glyph, color) = Glyph::of_key(key).unwrap();
            format!("{glyph:?} {:08X}", color.0)
        }
        Paint::Text(t) => {
            let line = &set.lines[surface.texts[&item.node]];
            format!("{:?} {:08X} {}", t.align, t.color.0, line.phrase.native)
        }
        other => panic!("{other:?} is not one of the controls' paints"),
    }
}

fn describe(name: &str, rich: &Rich) -> String {
    let mut out = format!("\n== {name}\n");
    for line in &rich.set.lines[11..] {
        let TextLine {
            phrase,
            role,
            room,
            fit,
        } = line;
        let (native, ascii) = (&phrase.native, &phrase.ascii);
        let text = format!("text {role:?} {fit:?} {room} | {native} | {ascii}");
        writeln!(out, "{}", text.trim_end()).unwrap();
    }
    for surface in &rich.surfaces {
        writeln!(out, "surface {:?}", surface.origin).unwrap();
        for card in &surface.cards {
            writeln!(out, "card {}", area(*card)).unwrap();
        }
        for (decision, rect) in surface.decisions.values() {
            writeln!(out, "button {decision:?} {}", area(*rect)).unwrap();
        }
        let mut layers = BTreeMap::<usize, Vec<_>>::new();
        for item in surface.scene.items() {
            layers
                .entry(surface.layers[&item.node])
                .or_default()
                .push(item);
        }
        for items in layers.values() {
            writeln!(out, "layer").unwrap();
            for item in items {
                let what = paint(surface, &rich.set, item);
                writeln!(out, "  {} {}", frame(item.frame), what.trim_end()).unwrap();
            }
        }
    }
    out
}

#[test]
fn every_state_at_rest_matches_the_golden() {
    let mut now = HEAD.to_owned();
    for (scale, language) in [(120, Language::Japanese), (180, Language::English)] {
        let scale = Scale120::from_wire(scale).unwrap();
        for sample in samples(scale) {
            // A name has the same boxes around it whatever it is.
            let name_as_another = ["long", "wide", "rtl"]
                .iter()
                .any(|kind| sample.name.contains(&format!("named-{kind}")));
            if sample.language == language && !name_as_another {
                now.push_str(&describe(&sample.name, &rich(&sample)));
            }
        }
    }
    if std::env::var_os("KOKE_REGEN").is_some_and(|v| v == "1") {
        std::fs::write(GOLDEN, &now).unwrap();
        return;
    }
    let golden = std::fs::read_to_string(GOLDEN).unwrap_or_default();
    let mut state = "";
    let mut differ = Vec::new();
    for (was, is) in golden.lines().zip(now.lines()) {
        if is.starts_with("==") {
            state = is;
        }
        if was != is {
            differ.push((state, was, is));
        }
    }
    differ.truncate(5);
    assert!(
        golden == now,
        "{GOLDEN} has {} lines, now {}; the first differing (golden, now): {differ:#?}",
        golden.lines().count(),
        now.lines().count()
    );
}
