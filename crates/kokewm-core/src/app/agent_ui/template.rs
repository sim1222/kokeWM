// SPDX-License-Identifier: GPL-3.0-or-later
//! What the rich controls look like and say, as data. It is written in C# (`panel/`) and
//! compiled into `panel/generated/panel.rs`; nothing of it is read or run at run time.
//!
//! It names facts, data and acts, and holds none: which grant a button ends, whether it may be
//! pressed and whether the result is fit to ask with are decided in [`super::rich`].

pub(super) use koke_ui::{Align, Color, Direction, Justify, TextAlign};

pub(super) use super::motion::{ButtonMotion, Ease};
pub(super) use super::rich::glyph::Glyph;
pub(super) use super::typography::{Fit, Role as Type};

mod generated {
    use super::*;

    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/panel/generated/panel.rs"
    ));
}

pub(super) static PANEL: &PanelDefinition = &generated::PANEL;

#[derive(Debug, Clone, Copy)]
pub(super) struct PanelDefinition {
    pub(super) accents: Palette,
    pub(super) motion: ButtonMotion,
    pub(super) types: TypeScale,
    pub(super) prompt: Part,
    pub(super) active: Part,
    pub(super) notice: Part,
    pub(super) badge: Part,
    pub(super) max_width: f32,
    /// On a narrower output the bitmap controls show.
    pub(super) min_width: f32,
    /// Between the cards.
    pub(super) gap: f32,
    pub(super) badge_width: f32,
    /// Of an agent with a name, on a window that has the room.
    pub(super) named_badge_width: f32,
    pub(super) badge_height: f32,
    pub(super) cursor: CursorDefinition,
    /// The user's own pointer over the controls, back to front around the hotspot.
    pub(super) pointer: &'static [PointerDisc],
    /// Of the frames around what agents control, in logical px.
    pub(super) frame_width: f64,
}

/// An agent's pointer, in logical px from its hotspot to the right and down.
#[derive(Debug, Clone, Copy)]
pub(super) struct CursorDefinition {
    /// Back to front.
    pub(super) strokes: &'static [CursorStroke],
    pub(super) badge: CursorBadge,
    pub(super) name: CursorName,
    pub(super) ring: CursorRing,
}

/// A line with round ends.
#[derive(Debug, Clone, Copy)]
pub(super) struct CursorStroke {
    pub(super) from: [f64; 2],
    pub(super) to: [f64; 2],
    pub(super) width: f64,
    pub(super) ink: CursorInk,
}

/// The agent's number in the bitmap font, in a box as large as it and the padding.
#[derive(Debug, Clone, Copy)]
pub(super) struct CursorBadge {
    /// The corner next to the hotspot.
    pub(super) at: [f64; 2],
    /// On the left and right, and on the top and bottom.
    pub(super) padding: [f64; 2],
    pub(super) radius: f64,
    /// The width of the border, inside the box.
    pub(super) border: f64,
    /// The side of a dot of the font.
    pub(super) dot: f64,
    pub(super) fill: CursorInk,
    pub(super) edge: CursorInk,
    pub(super) ink: CursorInk,
}

/// A box behind the number's, which it reaches out from by `margin`, with the agent's name
/// after the number.
#[derive(Debug, Clone, Copy)]
pub(super) struct CursorName {
    pub(super) font: Type,
    pub(super) margin: f64,
    /// Between the number's box and the name.
    pub(super) gap: f64,
    /// After the name.
    pub(super) end: f64,
    pub(super) radius: f64,
    /// The width a name is cut at.
    pub(super) most: f64,
    pub(super) fill: CursorInk,
    pub(super) ink: CursorInk,
}

/// Around the hotspot: whole while a button is held, then it fades.
#[derive(Debug, Clone, Copy)]
pub(super) struct CursorRing {
    /// Back to front.
    pub(super) bands: &'static [RingBand],
    pub(super) release: Ease,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RingBand {
    /// To its outer edge.
    pub(super) radius: f64,
    pub(super) width: f64,
    pub(super) ink: CursorInk,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PointerDisc {
    pub(super) radius: f64,
    /// As [`CursorInk::Fixed`].
    pub(super) color: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum CursorInk {
    /// Opaque red, green and blue, 0 to 1, as the shapes take them.
    Fixed([f32; 3]),
    /// The grant's, from [`Palette`].
    Accent,
}

/// The accent of each kind of grant.
#[derive(Debug, Clone, Copy)]
pub(super) struct Palette {
    pub(super) view: Color,
    pub(super) control: Color,
    pub(super) desktop: Color,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TypeScale {
    pub(super) title: TypeStyle,
    pub(super) name: TypeStyle,
    pub(super) body: TypeStyle,
    pub(super) caption: TypeStyle,
    pub(super) button: TypeStyle,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TypeStyle {
    pub(super) size: f32,
    pub(super) weight: u16,
}

#[derive(Debug, Clone, Copy)]
#[allow(clippy::large_enum_variant, reason = "static data, never moved")]
pub(super) enum Part {
    Box {
        style: BoxStyle,
        width: Option<Extent>,
        height: Option<f32>,
        fill: Option<Tone>,
        /// Its border's color.
        edge: Option<Tone>,
        /// It is repainted apart from the rest.
        layer: bool,
        /// It takes the pointer from what is under it, and has to fit the output whole.
        card: bool,
        children: &'static [Part],
    },
    /// A line of text or, wrapped, as many as it takes, each a child of the box around it.
    Label {
        text: Say,
        font: Type,
        width: Extent,
        /// What the text may take, if more than `width`: a wider font reaches out of the box.
        room: Option<f32>,
        ink: Tone,
        align: TextAlign,
        fit: Fit,
        wrap: bool,
    },
    Picture {
        glyph: Glyph,
        side: f32,
        ink: Tone,
    },
    /// The part of the time that is left, a layer of its own.
    Meter {
        width: Extent,
        height: f32,
        fill: Tone,
        track: Tone,
    },
    /// The time left in figures, each in a cell that is a child of the box around it.
    Figures {
        clock: Clock,
        cell: f32,
        /// The colon's cell.
        colon: f32,
        ink: Tone,
    },
    /// A layer of its own.
    Button {
        act: Act,
        text: Say,
        width: Extent,
        height: f32,
        radius: f32,
        rest: Look,
        hover: Look,
        pressed: Look,
        asleep: Look,
    },
    /// The first case that holds, or nothing.
    Choose(&'static [Case]),
    /// Its child for every active grant, in order.
    Each(&'static Part),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Case {
    /// All of them as given.
    pub(super) when: &'static [(Fact, bool)],
    pub(super) children: &'static [Part],
}

#[derive(Debug, Clone, Copy)]
pub(super) struct BoxStyle {
    pub(super) direction: Direction,
    pub(super) align: Align,
    pub(super) justify: Justify,
    pub(super) gap: f32,
    /// Top, right, bottom, left.
    pub(super) padding: [f32; 4],
    pub(super) radius: f32,
    /// The border's width.
    pub(super) border: f32,
    pub(super) shadows: &'static [Shade],
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Shade {
    pub(super) color: Color,
    pub(super) radius: f32,
    pub(super) x: f32,
    pub(super) y: f32,
}

/// `px`, or with `full` the surface's width and `px` (0 or less).
#[derive(Debug, Clone, Copy)]
pub(super) struct Extent {
    pub(super) full: bool,
    pub(super) px: f32,
}

/// A button's colors in one state.
#[derive(Debug, Clone, Copy)]
pub(super) struct Look {
    pub(super) fill: Tone,
    pub(super) edge: Tone,
    pub(super) ink: Tone,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Tone {
    Fixed(Color),
    /// The grant's, from [`Palette`].
    Accent,
    /// This part of the second in the first, opaque.
    Mix(&'static Tone, &'static Tone, f32),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Say {
    /// Our own words; `{Controls}`, `{Views}`, `{Peer}` and `{Pid}` are numbers in them.
    Words {
        ja: &'static str,
        en: &'static str,
    },
    Of(Data),
    /// What is not empty of them, with ` · ` between.
    Join(&'static [Say]),
    /// Data of ours in English, with its Japanese; any other text shows as it is.
    Known(Data, &'static [(&'static str, &'static str)]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Act {
    Deny,
    Allow,
    Take,
    TakeAll,
    Extend,
    ToggleList,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Clock {
    /// Two figures.
    Seconds,
    /// `m:ss`, blank if not known.
    Minutes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Data {
    AppName,
    /// Which window it is, all of it.
    Identity,
    /// Empty for the desktop.
    WindowNumber,
    Requester,
    /// What the agent calls itself; empty without a name.
    AgentName,
    /// Empty for viewing.
    Seat,
    Notice,
}

/// Outside `Each`, the active grants have no fact of a single grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fact {
    /// The grant is for control, not for viewing.
    Controls,
    Desktop,
    SeparateSeat,
    /// Allowing the request ends another grant.
    Conflict,
    /// The connection has the other kind of access to all of the request's target.
    OtherWhole,
    /// To some windows of the requested desktop only.
    OtherPart,
    /// Allowing the pending request ends this grant.
    Ends,
    /// More than one grant is active.
    Many,
    AnyJoint,
    AnyControls,
    AnyViews,
    /// The surface is narrower than its full width.
    Narrow,
    Japanese,
    /// The agent gave itself a name.
    Named,
    Joint,
    HasAway,
    HasLimit,
    Expanded,
    Forced,
    EndsControl,
    EndsViewing,
    Unused,
    Away,
    Limit,
    Extendable,
}
