// SPDX-License-Identifier: GPL-3.0-or-later
//! Expands the template for what is shown: which node says which text, answers which decision
//! and is repainted with which others. Every text has a slot of a fixed size, so that where
//! the controls are does not depend on the fonts, the time left or the pointer.

use std::collections::BTreeMap;

use koke_ui::{
    Align, Color, Content, Direction, Fill, Justify, Length, Node, NodeId, Role as Act, Shadow,
    Sides, Style, Text, TextAlign,
};

use crate::app::agent::{Cue, Decision};
use crate::app::agent_ui::facts::{Facts, Subject};
use crate::app::agent_ui::motion::{ButtonKey, ButtonLook, ButtonPaint, ButtonState, SurfaceKey};
use crate::app::agent_ui::template::{BoxStyle, Clock, Data, Extent, Look, Part, Say, Tone};
use crate::app::agent_ui::typography::{Fit, Phrase, Role, TextLine};

/// Between a button's text and each of its ends.
const TEXT_INSET: f64 = 6.;

/// The texts of one output, each once.
#[derive(Debug, Default)]
pub(super) struct Lines(pub(super) Vec<TextLine>);

impl Lines {
    fn add(&mut self, line: TextLine) -> usize {
        self.0.iter().position(|l| *l == line).unwrap_or_else(|| {
            self.0.push(line);
            self.0.len() - 1
        })
    }

    fn figure(&mut self, c: char) -> usize {
        self.add(TextLine {
            phrase: Phrase::fixed(c, c),
            role: Role::Caption,
            room: 24.,
            fit: Fit::Whole,
        })
    }

    /// A clock's figures are always there, so that a second later nothing is asked for.
    pub(super) fn with_figures() -> Self {
        let mut lines = Self::default();
        for c in "0123456789:".chars() {
            lines.figure(c);
        }
        lines
    }
}

struct Slot {
    role: Role,
    width: f64,
    align: TextAlign,
    color: Color,
}

pub(super) struct Form<'a> {
    lines: &'a mut Lines,
    facts: Facts<'a>,
    surface: SurfaceKey,
    /// The surface's.
    width: f64,
    next: u32,
    layer: usize,
    last_layer: usize,
    pub(super) texts: BTreeMap<NodeId, usize>,
    pub(super) buttons: BTreeMap<NodeId, ButtonLook>,
    pub(super) layers: BTreeMap<NodeId, usize>,
    pub(super) cards: Vec<NodeId>,
    /// What the prompt shows, none of it cut but an app's name (its identity has it whole).
    pub(super) read: Vec<Data>,
}

fn px(v: f64) -> Option<Length> {
    Some(Length::Px(v as f32))
}

fn mix(a: Color, b: Color, part: f32) -> Color {
    let (a, b) = (a.rgba(), b.rgba());
    let channel = |i: usize| {
        let (a, b) = (f32::from(a[i]), f32::from(b[i]));
        (a + (b - a) * part).round() as u8
    };
    Color(u32::from_be_bytes([
        channel(0),
        channel(1),
        channel(2),
        0xFF,
    ]))
}

fn color(tone: &Tone, accent: Color) -> Color {
    match *tone {
        Tone::Fixed(color) => color,
        Tone::Accent => accent,
        Tone::Mix(a, b, part) => mix(color(a, accent), color(b, accent), part),
    }
}

fn names(say: &Say, found: &mut Vec<Data>) {
    match say {
        Say::Words { .. } => {}
        Say::Of(data) | Say::Known(data, _) => found.push(*data),
        Say::Join(parts) => parts.iter().for_each(|part| names(part, found)),
    }
}

impl<'a> Form<'a> {
    pub(super) fn new(
        lines: &'a mut Lines,
        facts: Facts<'a>,
        surface: SurfaceKey,
        width: f64,
    ) -> Self {
        Self {
            lines,
            facts,
            surface,
            width,
            next: 0,
            layer: 0,
            last_layer: 0,
            texts: BTreeMap::new(),
            buttons: BTreeMap::new(),
            layers: BTreeMap::new(),
            cards: Vec::new(),
            read: Vec::new(),
        }
    }

    /// `part` of `subject`, added to `out`. An error if it asks for what has no meaning there.
    pub(super) fn expand(
        &mut self,
        part: &Part,
        subject: &Subject<'a>,
        out: &mut Vec<Node>,
    ) -> Result<(), &'static str> {
        let accent = subject.accent;
        match part {
            Part::Box {
                style,
                width,
                height,
                fill,
                edge,
                layer,
                card,
                children,
            } => {
                let style = Style {
                    width: width.and_then(|w| px(self.extent(w))),
                    height: height.map(Length::Px),
                    fill: (fill.as_ref()).map(|fill| Fill::Solid(color(fill, accent))),
                    border_width: edge.map(|_| style.border),
                    border_color: edge.as_ref().map(|edge| color(edge, accent)),
                    ..boxed(style)
                };
                let node = if *layer {
                    self.apart(|f| f.parent(style, children, subject))?
                } else {
                    self.parent(style, children, subject)?
                };
                if *card {
                    self.cards.push(node.id);
                }
                out.push(node);
            }
            Part::Label {
                text,
                font,
                width,
                room,
                ink,
                align,
                fit,
                wrap,
            } => {
                let slot = |f: &Self| Slot {
                    role: *font,
                    width: f.extent(*width),
                    align: *align,
                    color: color(ink, accent),
                };
                let room = room.map_or_else(|| self.extent(*width), f64::from);
                // A name is optional. Below two letters and an ellipsis, keep just the number.
                if matches!(text, Say::Of(Data::AgentName)) && room < 30. {
                    return Ok(());
                }
                if subject.is_request() {
                    // A text that takes more than its slot may run under what is beside it.
                    let inside = room <= self.extent(*width);
                    let whole = |data: &Data| match data {
                        Data::AppName => true,
                        // Wrapped to its room by estimate: enough for our own words around a
                        // number, not for a name someone else chose.
                        Data::Requester => inside && (*wrap || *fit == Fit::Whole),
                        _ => inside && *fit == Fit::Whole,
                    };
                    let mut named = Vec::new();
                    names(text, &mut named);
                    self.read.extend(named.into_iter().filter(whole));
                }
                let text = self.facts.language.say(text, &subject.values);
                let phrases = if *wrap {
                    text.lines(room, font.size())
                } else {
                    vec![text.phrase()]
                };
                for phrase in phrases {
                    let slot = slot(self);
                    out.push(self.text(phrase, slot, room, *fit));
                }
            }
            Part::Picture { glyph, side, ink } => {
                let style = Style {
                    width: Some(Length::Px(*side)),
                    height: Some(Length::Px(*side)),
                    ..Style::default()
                };
                let key = glyph.key(color(ink, accent));
                out.push(self.node(Content::Image(key), style, Vec::new()));
            }
            Part::Meter {
                width,
                height,
                fill,
                track,
            } => {
                let bar = |width, color| Style {
                    width: px(width),
                    height: Some(Length::Px(*height)),
                    corner_radius: Some(height / 2.),
                    fill: Some(Fill::Solid(color)),
                    ..Style::default()
                };
                let width = self.extent(*width);
                let left = subject.left.map_or(0., |left| left.fraction());
                let filled = (width * left.clamp(0., 1.)).max(f64::from(*height));
                let node = self.apart(|f| {
                    let left = bar(filled, color(fill, accent));
                    let left = f.node(Content::Box, left, Vec::new());
                    f.node(Content::Box, bar(width, color(track, accent)), vec![left])
                });
                out.push(node);
            }
            Part::Figures {
                clock,
                cell,
                colon,
                ink,
            } => {
                let figures = match (clock, subject.left) {
                    (Clock::Seconds, Some(left)) => format!("{:>2}", left.secs.min(99)),
                    (Clock::Minutes, Some(left)) => {
                        format!("{}:{:02}", (left.secs / 60).min(9), left.secs % 60)
                    }
                    (Clock::Seconds, None) => "  ".to_owned(),
                    (Clock::Minutes, None) => "   ".to_owned(),
                };
                for c in figures.chars() {
                    let slot = Slot {
                        role: Role::Caption,
                        width: f64::from(if c == ':' { *colon } else { *cell }),
                        align: TextAlign::Center,
                        color: color(ink, accent),
                    };
                    out.push(if c == ' ' {
                        self.space(&slot)
                    } else {
                        let line = self.lines.figure(c);
                        self.line(c.to_string(), line, slot)
                    });
                }
            }
            Part::Button {
                act,
                text,
                width,
                height,
                radius,
                rest,
                hover,
                pressed,
                asleep,
            } => {
                let decision = subject
                    .decision(*act)
                    .ok_or("a button that decides nothing")?;
                let phrase = self.facts.language.say(text, &subject.values).phrase();
                if phrase.native.is_empty() {
                    return Err("a button that says nothing");
                }
                let state = self.state(decision);
                let look = match state {
                    ButtonState::Rest => rest,
                    ButtonState::Hovered => hover,
                    ButtonState::Pressed => pressed,
                    ButtonState::Asleep => asleep,
                };
                let size = (self.extent(*width), *height);
                let node =
                    self.apart(|f| f.button(phrase, decision, state, look, accent, size, *radius));
                out.push(node);
            }
            Part::Choose(cases) => {
                if let Some(case) = cases.iter().find(|case| subject.holds(case.when)) {
                    for child in case.children {
                        self.expand(child, subject, out)?;
                    }
                }
            }
            Part::Each(child) => {
                if !subject.is_active() {
                    return Err("each grant of what is not their list");
                }
                let facts = self.facts;
                for row in crate::app::agent_ui::rows::rows(&facts.view.panel) {
                    self.expand(child, &facts.entry(row), out)?;
                }
            }
        }
        Ok(())
    }

    /// The cards one below the other.
    pub(super) fn column(&mut self, gap: f32, align: Align, children: Vec<Node>) -> Node {
        let style = Style {
            direction: Some(Direction::Column),
            align_items: Some(align),
            gap: Some(gap),
            ..Style::default()
        };
        self.node(Content::Box, style, children)
    }

    fn extent(&self, extent: Extent) -> f64 {
        let px = f64::from(extent.px);
        if extent.full { self.width + px } else { px }
    }

    fn state(&self, decision: Decision) -> ButtonState {
        let view = self.facts.view;
        match view.cue.filter(|cue| cue.decision == decision) {
            _ if decision == Decision::Allow && !view.panel.armed => ButtonState::Asleep,
            Some(Cue { pressed: true, .. }) => ButtonState::Pressed,
            Some(_) => ButtonState::Hovered,
            None => ButtonState::Rest,
        }
    }

    fn node(&mut self, content: Content, style: Style, children: Vec<Node>) -> Node {
        self.next += 1;
        self.layers.insert(NodeId(self.next), self.layer);
        // Nothing gives way: what has no room shows as too tall, and is not shown.
        let style = Style {
            shrink: Some(0.),
            ..style
        };
        Node {
            children,
            ..Node::new(self.next, content).with_style(style)
        }
    }

    fn parent(
        &mut self,
        style: Style,
        children: &[Part],
        subject: &Subject<'a>,
    ) -> Result<Node, &'static str> {
        let mut nodes = Vec::new();
        for child in children {
            self.expand(child, subject, &mut nodes)?;
        }
        Ok(self.node(Content::Box, style, nodes))
    }

    /// What `make` makes is repainted apart from the rest.
    fn apart<T>(&mut self, make: impl FnOnce(&mut Self) -> T) -> T {
        let outer = self.layer;
        self.last_layer += 1;
        self.layer = self.last_layer;
        let made = make(self);
        self.layer = outer;
        made
    }

    fn text(&mut self, phrase: Phrase, slot: Slot, room: f64, fit: Fit) -> Node {
        if phrase.native.is_empty() {
            return self.space(&slot);
        }
        let native = phrase.native.clone();
        let line = self.lines.add(TextLine {
            phrase,
            role: slot.role,
            room,
            fit,
        });
        self.line(native, line, slot)
    }

    fn line(&mut self, native: String, line: usize, slot: Slot) -> Node {
        let style = Style {
            width: px(slot.width),
            height: px(slot.role.line_height()),
            font_size: Some(slot.role.size() as f32),
            color: Some(slot.color),
            text_align: Some(slot.align),
            ..Style::default()
        };
        let node = self.node(Content::Text(Text::Literal(native)), style, Vec::new());
        self.texts.insert(node.id, line);
        node
    }

    /// `slot` with nothing in it.
    fn space(&mut self, slot: &Slot) -> Node {
        let style = Style {
            width: px(slot.width),
            height: px(slot.role.line_height()),
            ..Style::default()
        };
        self.node(Content::Box, style, Vec::new())
    }

    #[allow(clippy::too_many_arguments)]
    fn button(
        &mut self,
        phrase: Phrase,
        decision: Decision,
        state: ButtonState,
        look: &Look,
        accent: Color,
        (width, height): (f64, f32),
        radius: f32,
    ) -> Node {
        let room = width - 2. * TEXT_INSET;
        let slot = Slot {
            role: Role::Button,
            width: room,
            align: TextAlign::Center,
            color: color(&look.ink, accent),
        };
        let label = self.text(phrase, slot, room, Fit::Whole);
        let paint = ButtonPaint {
            fill: color(&look.fill, accent),
            edge: color(&look.edge, accent),
        };
        let style = Style {
            direction: Some(Direction::Row),
            align_items: Some(Align::Center),
            justify_content: Some(Justify::Center),
            width: px(width),
            height: Some(Length::Px(height)),
            corner_radius: Some(radius),
            fill: Some(Fill::Solid(paint.fill)),
            border_width: Some(1.),
            border_color: Some(paint.edge),
            ..Style::default()
        };
        let node = self
            .node(Content::Box, style, vec![label])
            .with_role(Act::Custom);
        let key = ButtonKey {
            surface: self.surface,
            decision,
        };
        self.buttons
            .insert(node.id, ButtonLook { key, state, paint });
        node
    }
}

fn boxed(style: &BoxStyle) -> Style {
    let [top, right, bottom, left] = style.padding;
    let shadow = |shade: &crate::app::agent_ui::template::Shade| Shadow {
        color: shade.color,
        radius: shade.radius,
        offset_x: shade.x,
        offset_y: shade.y,
        spread: 0.,
        blend: None,
    };
    Style {
        direction: Some(style.direction),
        align_items: Some(style.align),
        justify_content: Some(style.justify),
        gap: Some(style.gap),
        padding: Some(Sides {
            top,
            right,
            bottom,
            left,
        }),
        corner_radius: Some(style.radius),
        shadows: (!style.shadows.is_empty()).then(|| style.shadows.iter().map(shadow).collect()),
        ..Style::default()
    }
}
