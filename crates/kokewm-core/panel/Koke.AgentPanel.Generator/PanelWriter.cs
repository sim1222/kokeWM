// SPDX-License-Identifier: GPL-3.0-or-later
using System.Globalization;
using System.Text;
using System.Text.RegularExpressions;
using Koke.Policy.Sdk;

namespace Koke.AgentPanel.Generator;

/// <summary>
/// Writes a panel as the Rust constant that agent_ui/template.rs has the types of. It refuses
/// what Rust has no place for, and what a part of the consent controls must not do.
/// </summary>
internal static partial class PanelWriter
{
    private static readonly TimeSpan LongestMotion = TimeSpan.FromMilliseconds(200);

    private static readonly HashSet<string> Holes = ["{Joint}", "{Controls}", "{Views}", "{Peer}", "{Pid}", "{Unused}", "{Away}", "{Limit}", "{Minutes}"];

    /// <summary>Where a part is, as far as it matters to what it may be.</summary>
    private readonly record struct Place(bool MayRepeat = false, bool InCard = false);

    /// <exception cref="PanelRefused">With the root and the reason.</exception>
    internal static string Write(PanelDefinition panel)
    {
        Require(panel.MinWidth <= panel.MaxWidth, "the least width is over the greatest");
        Require(panel.BadgeWidth <= panel.NamedBadgeWidth, "a badge is narrower with a name");
        var rust = Rust.Struct(
            "PanelDefinition",
            ("accents", Accents(panel.Accents)),
            ("motion", Motion(panel.Motion)),
            ("types", Types(panel.Types)),
            ("prompt", Root("Prompt", panel.Prompt, new())),
            ("active", Root("Active", panel.Active, new(MayRepeat: true))),
            ("notice", Root("Notice", panel.Notice, new())),
            ("badge", Root("Badge", panel.Badge, new())),
            ("max_width", Size(panel.MaxWidth)),
            ("min_width", Size(panel.MinWidth)),
            ("gap", Size(panel.Gap)),
            ("badge_width", Size(panel.BadgeWidth)),
            ("named_badge_width", Size(panel.NamedBadgeWidth)),
            ("badge_height", Size(panel.BadgeHeight)),
            ("cursor", CursorWriter.Write(panel.Cursor)),
            ("pointer", CursorWriter.Write(panel.Pointer)),
            ("frame_width", CursorWriter.FrameWidth(panel.FrameWidth)));
        return $"pub(super) const PANEL: PanelDefinition = {rust};\n";
    }

    private static string Accents(Palette accents) => Rust.Struct(
        "Palette",
        ("view", Opaque(accents.View)),
        ("control", Opaque(accents.Control)),
        ("desktop", Opaque(accents.Desktop)));

    private static string Types(TypeScale types)
    {
        return Rust.Struct(
            "TypeScale",
            ("title", Style(types.Title)),
            ("name", Style(types.Name)),
            ("body", Style(types.Body)),
            ("caption", Style(types.Caption)),
            ("button", Style(types.Button)));

        static string Style(TypeStyle type)
        {
            Require(type.Size > 0 && type.Weight is >= 1 and <= 1000, $"{type} is no font size and weight");
            return Rust.Struct("TypeStyle", ("size", Size(type.Size)), ("weight", Rust.Int(type.Weight)));
        }
    }

    private static string Motion(ButtonMotion motion)
    {
        return Rust.Struct(
            "ButtonMotion",
            ("enter", Ease(motion.Enter)),
            ("leave", Ease(motion.Leave)),
            ("press", Ease(motion.Press)),
            ("release", Ease(motion.Release)));
    }

    internal static string Ease(UiAnimation.Timed timed)
    {
        var ms = timed.Duration.TotalMilliseconds;
        Require(
            timed.Duration > TimeSpan.Zero && timed.Duration <= LongestMotion && ms == Math.Truncate(ms),
            $"a motion takes {ms} ms, not a whole number up to {LongestMotion.TotalMilliseconds}");
        if (timed.Curve is not Curve.Bezier(var x1, var y1, var x2, var y2))
        {
            throw new PanelRefused("a motion's curve is not a Bezier");
        }

        double[] points = [x1, y1, x2, y2];
        Require(points.All(v => v is >= 0 and <= 1), "a motion's curve leaves 0 to 1");
        return Rust.Struct("Ease", ("ms", Rust.Int((int)ms)), ("bezier", Rust.Array([.. points.Select(Rust.Float)])));
    }

    private static string Root(string name, Part part, Place place)
    {
        try
        {
            return Write(part, place);
        }
        catch (PanelRefused refused)
        {
            throw new PanelRefused($"{name}: {refused.Message}");
        }
    }

    private static string Write(Part part, Place place) => part switch
    {
        Box box => Write(box, place),
        Label label => Write(label),
        Button button => Write(button, place),
        Picture picture => Rust.Struct(
            "Part::Picture",
            ("glyph", Name(picture.Glyph)),
            ("side", Size(picture.Side)),
            ("ink", Write(picture.Ink))),
        Meter meter => Rust.Struct(
            "Part::Meter",
            ("width", Write(meter.Width)),
            ("height", Size(meter.Height)),
            ("fill", Write(meter.Fill)),
            ("track", Write(meter.Track))),
        Figures figures => Rust.Struct(
            "Part::Figures",
            ("clock", Name(figures.Clock)),
            ("cell", Size(figures.Cell)),
            ("colon", Size(figures.Colon)),
            ("ink", Write(figures.Ink))),
        Choose choose => $"Part::Choose({Rust.Slice(choose.Cases.Select(c => Rust.Struct("Case", ("when", Write(c.When)), ("children", Write(c.Children, place)))))})",
        Each each => Write(each, place),
        _ => throw new PanelRefused($"no {part.GetType().Name} is known"),
    };

    private static string Write(UiList<Part> children, Place place) => Rust.Slice(children.Select(child => Write(child, place)));

    private static string Write(Each each, Place place)
    {
        Require(place.MayRepeat, "an Each is outside Active or in another one");
        return $"Part::Each(&{Write(each.Child, place with { MayRepeat = false })})";
    }

    private static string Write(Box box, Place place) => Rust.Struct(
        "Part::Box",
        ("style", Write(box.Style)),
        ("width", Rust.Some(box.Width is { } width ? Write(width) : null)),
        ("height", Rust.Some(box.Height is { } height ? Size(height) : null)),
        ("fill", Rust.Some(box.Fill is { } fill ? Write(fill) : null)),
        ("edge", Rust.Some(box.Edge is { } edge ? Write(edge) : null)),
        ("layer", Rust.Bool(box.Layer)),
        ("card", Rust.Bool(box.Card)),
        ("children", Write(box.Children, place with { InCard = place.InCard || box.Card })));

    private static string Write(UiStyle style)
    {
        var rest = style with
        {
            Direction = null,
            AlignItems = null,
            JustifyContent = null,
            Gap = null,
            Padding = null,
            CornerRadius = null,
            BorderWidth = null,
            Shadows = null,
        };
        Require(rest == new UiStyle(), $"a box's style has what it cannot take: {rest}");
        var padding = style.Padding ?? default;
        return Rust.Struct(
            "BoxStyle",
            ("direction", Name(style.Direction ?? UiDirection.Row, "Direction")),
            ("align", Name(style.AlignItems ?? UiAlign.Stretch, "Align")),
            ("justify", Justify(style.JustifyContent ?? UiJustify.Start)),
            ("gap", Size(style.Gap ?? 0)),
            ("padding", Rust.Array(Size(padding.Top), Size(padding.Right), Size(padding.Bottom), Size(padding.Left))),
            ("radius", Size(style.CornerRadius ?? 0)),
            ("border", Size(style.BorderWidth ?? 0)),
            ("shadows", Rust.Slice((style.Shadows ?? []).Select(Write))));
    }

    private static string Justify(UiJustify justify)
    {
        Require(justify is not (UiJustify.SpaceAround or UiJustify.SpaceEvenly), $"no justify {justify} in koke-ui");
        return Name(justify, "Justify");
    }

    private static string Write(UiShadow shadow)
    {
        Require(shadow is { Spread: 0, Blend: null }, "a shadow has a spread or a blend");
        Require(float.IsFinite(shadow.OffsetX) && float.IsFinite(shadow.OffsetY), "a shadow's offset is not finite");
        return Rust.Struct(
            "Shade",
            ("color", Color(shadow.Color)),
            ("radius", Size(shadow.Radius)),
            ("x", Rust.Float(shadow.OffsetX)),
            ("y", Rust.Float(shadow.OffsetY)));
    }

    private static string Write(Label label) => Rust.Struct(
        "Part::Label",
        ("text", Write(label.Text)),
        ("font", Name(label.Type)),
        ("width", Write(label.Width)),
        ("room", Rust.Some(label.Room is { } room ? Size(room) : null)),
        ("ink", Write(label.Ink)),
        ("align", Name(label.Align, "TextAlign")),
        ("fit", Name(label.Fit)),
        ("wrap", Rust.Bool(label.Wrap)));

    private static string Write(Button button, Place place)
    {
        Require(place.InCard, "a Button is outside a card, which takes the pointer");
        Require(
            button.Hover.Ink == button.Rest.Ink && button.Pressed.Ink == button.Rest.Ink,
            $"the Ink of {button.Act} changes with the pointer");
        return Rust.Struct(
            "Part::Button",
            ("act", Name(button.Act)),
            ("text", Write(button.Text)),
            ("width", Write(button.Width)),
            ("height", Size(button.Height)),
            ("radius", Size(button.CornerRadius)),
            ("rest", Write(button.Rest)),
            ("hover", Write(button.Hover)),
            ("pressed", Write(button.Pressed)),
            ("asleep", Write(button.Asleep)));
    }

    private static string Write(Look look) => Rust.Struct(
        "Look",
        ("fill", Write(look.Fill)),
        ("edge", Write(look.Edge)),
        ("ink", Write(look.Ink)));

    private static string Write(When when)
    {
        Require(when.Terms.DistinctBy(t => t.Fact).Count() == when.Terms.Count, "a condition has a Fact more than once");
        return Rust.Slice(when.Terms.Select(t => $"({Name(t.Fact)}, {Rust.Bool(t.Holds)})"));
    }

    private static string Write(Tone tone)
    {
        switch (tone)
        {
            case Tone.Fixed(var color):
                return $"Tone::Fixed({Opaque(color)})";
            case Tone.Accent:
                return "Tone::Accent";
            case Tone.Mix(var a, var b, var part):
                Require(part is >= 0 and <= 1, $"a mix takes the part {part}, not 0 to 1");
                return $"Tone::Mix(&{Write(a)}, &{Write(b)}, {Rust.Float(part)})";
            default:
                throw new PanelRefused($"no tone {tone.GetType().Name} is known");
        }
    }

    private static string Write(Say say)
    {
        switch (say)
        {
            case Say.Words(var ja, var en):
                var holes = HolesOf(en);
                Require(holes.SequenceEqual(HolesOf(ja)) && holes.All(Holes.Contains), $"the holes of \"{en}\" are unknown or not those of \"{ja}\"");
                return Rust.Struct("Say::Words", ("ja", Text(ja)), ("en", English(en)));
            case Say.Of(var data):
                return $"Say::Of({Name(data)})";
            case Say.Join(var parts):
                return $"Say::Join({Rust.Slice(parts.Select(Write))})";
            case Say.Known(var data, var table):
                Require(table.DistinctBy(k => k.En).Count() == table.Count, $"a text of {data} is known twice");
                return $"Say::Known({Name(data)}, {Rust.Slice(table.Select(k => $"({English(k.En)}, {Text(k.Ja)})"))})";
            default:
                throw new PanelRefused($"no text {say.GetType().Name} is known");
        }
    }

    private static string[] HolesOf(string text) => [.. Hole().Matches(text).Select(m => m.Value).Order(StringComparer.Ordinal)];

    [GeneratedRegex(@"\{\w*\}")]
    private static partial Regex Hole();

    private static string English(string text)
    {
        Require(Ascii.IsValid(text), $"the English \"{text}\" is not ASCII, all the built-in font has");
        return Text(text);
    }

    private static string Text(string text)
    {
        // A format character could reorder what the user reads.
        Require(
            text.EnumerateRunes().All(r => Rune.GetUnicodeCategory(r) is not (UnicodeCategory.Control or UnicodeCategory.Format)),
            $"a control or format character is in \"{text}\"");
        return Rust.String(text);
    }

    private static string Write(Extent extent)
    {
        Require(float.IsFinite(extent.Px) && (extent.Full ? extent.Px <= 0 : extent.Px >= 0), $"{extent} is no size");
        return Rust.Struct("Extent", ("full", Rust.Bool(extent.Full)), ("px", Rust.Float(extent.Px)));
    }

    private static string Size(float px)
    {
        Require(float.IsFinite(px) && px >= 0, $"{px} is no size");
        return Rust.Float(px);
    }

    private static string Opaque(UiColor color)
    {
        Require((color.Rgba & 0xFF) == 0xFF, $"{Color(color)} is not opaque");
        return Color(color);
    }

    private static string Color(UiColor color) => $"Color(0x{color.Rgba.ToString("X8", CultureInfo.InvariantCulture)})";

    /// <summary>A value of an enum that Rust has by the same name, or as <paramref name="rust"/>.</summary>
    internal static string Name<T>(T value, string? rust = null)
        where T : struct, Enum
    {
        Require(Enum.IsDefined(value), $"no {typeof(T).Name} is {value}");
        return $"{rust ?? typeof(T).Name}::{value}";
    }

    private static void Require(bool holds, string otherwise)
    {
        if (!holds)
        {
            throw new PanelRefused(otherwise);
        }
    }
}
