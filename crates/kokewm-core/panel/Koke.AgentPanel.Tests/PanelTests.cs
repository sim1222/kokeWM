// SPDX-License-Identifier: GPL-3.0-or-later
using Koke.Policy.Sdk;

namespace Koke.AgentPanel.Tests;

public sealed class PanelTests
{
    private static readonly PanelDefinition Defined = Panel.Define();

    private static readonly Fact[] Asked =
        [Fact.Controls, Fact.Desktop, Fact.SeparateSeat, Fact.Conflict, Fact.OtherWhole, Fact.OtherPart, Fact.Narrow, Fact.Japanese, Fact.Named];

    private static readonly Fact[] Listed =
        [Fact.Controls, Fact.Desktop, Fact.Ends, Fact.Many, Fact.AnyJoint, Fact.AnyControls, Fact.AnyViews, Fact.Narrow, Fact.Named];

    private static readonly Say Number = new Say.Words("#{Peer}", "#{Peer}");
    private static readonly Say Pid = new Say.Words("PID {Pid}", "PID {Pid}");
    private static readonly Say AgentName = new Say.Of(Data.AgentName);

    private static IEnumerable<Part> Roots => [Defined.Prompt, Defined.Active, Defined.Notice, Defined.Badge];

    private static IEnumerable<Part> Everything => Roots.SelectMany(Shown.All);

    private static UiColor[] Accents => [Defined.Accents.View, Defined.Accents.Control, Defined.Accents.Desktop];

    private static Shown Prompt(params Fact[] facts) => new(Defined.Prompt, facts);

    [Fact]
    public void ItIsTheSameEachTime() => Assert.Equal(Defined, Panel.Define());

    [Fact]
    public void APromptAlwaysHasOneDenyThenOneAllow()
    {
        foreach (var facts in Shown.Sets(Asked))
        {
            Assert.Equal([Act.Deny, Act.Allow], Prompt(facts).Buttons.Select(b => b.Act));
        }
    }

    [Fact]
    public void APromptAlwaysTellsWhoAsksAndForWhat()
    {
        foreach (var facts in Shown.Sets(Asked))
        {
            var shown = Prompt(facts);
            var data = shown.Labels.Where(l => l.Text is Say.Of).ToDictionary(l => ((Say.Of)l.Text).Data);
            Assert.True(data[Data.Requester].Wrap);
            Assert.Equal(!facts.Contains(Fact.Desktop), data.ContainsKey(Data.AppName));
            if (!facts.Contains(Fact.Desktop))
            {
                Assert.True(data[Data.Identity] is { Wrap: true, Fit: Fit.Whole });
            }

            Assert.Equal(facts.Contains(Fact.Conflict), shown.English.Contains("Allowing this ends the grants marked \"Ends\"."));
            // The app's and the requester's names are cut at worst; what we say never is.
            Assert.All(shown.Labels.Where(l => l.Text is Say.Words), l => Assert.Equal(Fit.Whole, l.Fit));
        }
    }

    [Theory]
    [InlineData("Allow viewing and control of this window?", "Allow viewing and control", Fact.Controls, Fact.Joint)]
    [InlineData("Allow viewing and control of the desktop?", "Allow viewing and control", Fact.Controls, Fact.Joint, Fact.Desktop)]
    [InlineData("Allow window control?", "Allow control", Fact.Controls)]
    [InlineData("Allow desktop control?", "Allow control", Fact.Controls, Fact.Desktop)]
    [InlineData("Allow window viewing?", "Allow viewing")]
    [InlineData("Allow desktop viewing?", "Allow viewing", Fact.Desktop)]
    [InlineData("Allow window control?", "Switch and allow", Fact.Controls, Fact.Conflict)]
    public void TheTitleAndTheAnswerNameTheSameAccess(string title, string allow, params Fact[] facts)
    {
        var shown = Prompt(facts);
        Assert.Equal(title, shown.English.First());
        Assert.Equal([new Say.Words("拒否", "Deny").En, allow], shown.Buttons.Select(b => ((Say.Words)b.Text).En));
    }

    [Theory]
    [InlineData("It can click, scroll and type in this window.|You cannot use this window meanwhile.|To apps, its input looks like your own.|Viewing the screen is not included.", Fact.Controls)]
    [InlineData("It can click, scroll and type in this window.|You cannot use this window meanwhile.|It uses a pointer and keyboard of its own.|If an app cannot use them, its input looks like your own.|Viewing the screen is not included.", Fact.Controls, Fact.SeparateSeat)]
    [InlineData("It can click, scroll and type in every app.|You cannot use your apps meanwhile.|It uses a pointer and keyboard of its own.|Viewing the screen is not included.", Fact.Controls, Fact.Desktop, Fact.SeparateSeat)]
    [InlineData("It can click, scroll and type in every app.|You cannot use your apps meanwhile.|To apps, its input looks like your own.|It can already view some of the windows.", Fact.Controls, Fact.Desktop, Fact.OtherPart)]
    [InlineData("It can click, scroll and type in every app.|You cannot use your apps meanwhile.|To apps, its input looks like your own.|It can already view this, and could then do both.", Fact.Controls, Fact.Desktop, Fact.OtherPart, Fact.OtherWhole)]
    [InlineData("It can take images of this window.|You can keep working as usual.|Control is not included.")]
    [InlineData("It can take images of all displays.|You can keep working as usual.|It can already control some of the windows.", Fact.Desktop, Fact.OtherPart)]
    [InlineData("It can take images of this window.|You can keep working as usual.|It can already control this, and could then do both.", Fact.OtherWhole)]
    public void APromptSaysWhatAllowingMeans(string expected, params Fact[] facts)
    {
        var body = Prompt(facts).Labels.Where(l => l.Type == Type.Body).ToArray();
        Assert.Equal(expected.Split('|'), body.Select(l => ((Say.Words)l.Text).En));
        Assert.All(body, l => Assert.True(l.Wrap));
    }

    [Fact]
    public void EveryGrantAlwaysHasItsWayBack()
    {
        foreach (var facts in Shown.Sets(Listed))
        {
            var compact = new Shown(Defined.Active, facts);
            Assert.Equal([Act.ToggleList, facts.Contains(Fact.Many) ? Act.TakeAll : Act.Take], compact.Buttons.Select(b => b.Act));
            var shown = new Shown(Defined.Active, [.. facts, Fact.Expanded, Fact.Forced]);
            Act[] expected = facts.Contains(Fact.Many) ? [Act.TakeAll, Act.Take] : [Act.Take];
            Assert.Equal(expected, shown.Buttons.Select(b => b.Act));
            Assert.Equal(facts.Contains(Fact.Controls) ? "Take back" : "Stop viewing", Assert.IsType<Say.Words>(shown.Buttons.Last().Text).En);
        }

        foreach (var facts in Shown.Sets(Fact.Named, Fact.Narrow, Fact.Japanese))
        {
            Assert.Equal([Act.Take], new Shown(Defined.Badge, facts).Buttons.Select(b => b.Act));
        }

        Assert.Empty(new Shown(Defined.Notice, []).Buttons);
    }

    [Theory]
    [InlineData("Control", Fact.Controls)]
    [InlineData("View")]
    [InlineData("Ends", Fact.Controls, Fact.Ends)]
    [InlineData("Ends", Fact.Ends)]
    public void AnEntryTellsWhatItsAgentDoes(string doing, params Fact[] facts)
    {
        Say window = new Say.Of(Data.WindowNumber), seat = new Say.Of(Data.Seat);
        var agent = new Say.Join(new Say.Words("Agent #{Peer}", "Agent #{Peer}"), Pid);
        // The number, the PID and the name of an agent, and what is not cut of them.
        foreach (var more in Shown.Sets(Fact.Named, Fact.Narrow))
        {
            Say[] whole = more.Contains(Fact.Named) ? [Number, Pid] : [agent];
            var labels = new Shown(Defined.Active, [.. facts, .. more, Fact.Expanded, Fact.Forced, Fact.Many]).Labels.ToArray();
            var join = Assert.IsType<Say.Join>(Assert.Single(labels, l => l.Text is Say.Join { Parts: [Say.Words(_, var en), ..] } && en == doing).Text);
            Assert.Equal([window, seat], join.Parts.Skip(1));
            Assert.All(whole, say => Assert.Equal(Fit.Whole, Assert.Single(labels, l => l.Text == say).Fit));
            Assert.Equal(more.Contains(Fact.Named), labels.Any(l => l.Text == AgentName));
        }
    }

    /// <summary>
    /// Nobody checks a name: it is cut where it has no room, alone in its label, and after the
    /// number, which is whole.
    /// </summary>
    [Fact]
    public void ANameFollowsItsNumberAndCutsNothingButItself()
    {
        foreach (var root in Roots)
        {
            foreach (var facts in Shown.Sets(Asked))
            {
                var labels = new Shown(root, facts).Labels.ToArray();
                var name = Array.FindIndex(labels, l => l.Text == AgentName);
                Assert.Equal(facts.Contains(Fact.Named) && root != Defined.Notice, name >= 0);
                if (name >= 0)
                {
                    Assert.True(labels[name] is { Fit: Fit.Ellipsis, Wrap: false, Align: UiTextAlign.Start, Room: null });
                    var number = labels[name - 1];
                    Assert.True(number.Text == Number && number.Fit == Fit.Whole);
                    // Six digits in a wide bold font.
                    Assert.InRange(Assert.NotNull(number.Room), 7 * 0.75f * Defined.Types.Caption.Size, 100);
                }
            }
        }

        Assert.All(Everything.OfType<Label>(), l => Assert.True(l.Text == AgentName || !(l.Text is Say.Join join && join.Parts.Contains(AgentName))));
    }

    [Theory]
    [InlineData("in control", Fact.Named)]
    [InlineData("操作中", Fact.Named, Fact.Japanese)]
    [InlineData(null, Fact.Named, Fact.Narrow)]
    [InlineData(null, Fact.Named, Fact.Narrow, Fact.Japanese)]
    public void ANamedBadgeHasRoomForTheNameAndSaysWhatItIsDoingIfItCan(string? doing, params Fact[] facts)
    {
        var width = facts.Contains(Fact.Narrow) ? Defined.BadgeWidth : Defined.NamedBadgeWidth;
        var shown = new Shown(Defined.Badge, facts);
        var name = Assert.Single(shown.Labels, l => l.Text == AgentName).Width;
        Assert.InRange(width + name.Px, 100, width);
        var words = shown.Labels.Select(l => l.Text).OfType<Say.Words>().Where(w => w != Number);
        Assert.Equal(doing is null ? [] : [doing], words.Select(w => facts.Contains(Fact.Japanese) ? w.Ja : w.En));
    }

    [Theory]
    [InlineData]
    [InlineData(Fact.Named)]
    [InlineData(Fact.Named, Fact.Narrow)]
    [InlineData(Fact.Named, Fact.Japanese)]
    [InlineData(Fact.Named, Fact.Narrow, Fact.Japanese)]
    public void ABadgeFillsItsWidth(params Fact[] facts)
    {
        var width = facts.Contains(Fact.Named) && !facts.Contains(Fact.Narrow) ? Defined.NamedBadgeWidth : Defined.BadgeWidth;
        var card = Assert.Single(new Shown(Defined.Badge, facts).Parts.OfType<Box>(), b => b.Card);
        var row = Assert.IsType<Box>(Assert.Single(card.Children));
        var parts = row.Children.SelectMany(p => p is Choose choose ? choose.Cases.First(c => c.When.Holds(facts)).Children : [p]);
        var used = parts.Sum(Width) + (row.Style.Gap * (row.Children.Count - 1)) + card.Style.Padding!.Value.Left + card.Style.Padding.Value.Right;
        Assert.Equal(width, used);

        float Width(Part part)
        {
            var extent = part switch
            {
                Box box => box.Width!.Value,
                Label label => label.Width,
                Button button => button.Width,
                _ => throw new InvalidOperationException($"{part}"),
            };
            return extent.Full ? width + extent.Px : extent.Px;
        }
    }

    [Theory]
    [InlineData("Control {Controls}", Fact.AnyControls)]
    [InlineData("View {Views}", Fact.AnyViews)]
    [InlineData("View + control {Joint}", Fact.AnyJoint)]
    [InlineData("View + control {Joint} · Control {Controls} · View {Views}", Fact.AnyJoint, Fact.AnyControls, Fact.AnyViews)]
    public void SeveralGrantsAreCounted(string expected, params Fact[] facts)
    {
        var summary = new Shown(Defined.Active, [.. facts, Fact.Many]).Labels.First().Text;
        var parts = summary is Say.Join join ? join.Parts.ToArray() : [summary];
        Assert.Equal(expected, string.Join(" · ", parts.Cast<Say.Words>().Select(w => w.En)));
    }

    [Fact]
    public void TheButtonsOfAPromptFillItsWidth()
    {
        Assert.Equal((135f, 540f - 416f), (Deny(Fact.Narrow), Defined.MaxWidth - Defined.MinWidth));
        Assert.Equal(182f, Deny());

        float Deny(params Fact[] facts)
        {
            var buttons = Prompt(facts).Buttons.ToArray();
            Assert.False(buttons[0].Width.Full);
            Assert.Equal(Extent.FullLess(48 + 12 + buttons[0].Width.Px), buttons[1].Width);
            return buttons[0].Width.Px;
        }
    }

    [Theory]
    [InlineData(6 * 0.6f)] // "s left" in a monospaced font
    [InlineData(1, Fact.Japanese)]
    public void AWideFontKeepsTheUnitOffTheSecondsAndOnTheCard(float ems, params Fact[] facts)
    {
        var shown = Prompt(facts);
        var card = Assert.Single(shown.Parts.OfType<Box>(), b => b.Card);
        var unit = Assert.Single(shown.Labels, l => l.Text == new Say.Words("秒", "s left"));
        Assert.Equal(UiTextAlign.Start, unit.Align);
        var room = Assert.NotNull(unit.Room);
        Assert.InRange(room, ems * Defined.Types.Caption.Size, unit.Width.Px + card.Style.Padding!.Value.Right);
    }

    [Fact]
    public void NothingIsWiderThanTheNarrowestSurface()
    {
        foreach (var part in Everything)
        {
            Extent? width = part switch
            {
                Box box => box.Width,
                Label label => label.Width,
                Button button => button.Width,
                Meter meter => meter.Width,
                _ => null,
            };
            if (width is { } w)
            {
                Assert.InRange(w.Full ? Defined.MinWidth + w.Px : w.Px, 1, Defined.MinWidth);
            }
        }
    }

    [Fact]
    public void EnglishIsAsciiAndBothLanguagesHaveTheSameHoles()
    {
        var says = Everything.Select(p => p is Label label ? label.Text : (p as Button)?.Text).OfType<Say>()
            .SelectMany(s => s is Say.Join join ? join.Parts : [s]).OfType<Say.Words>();
        Assert.All(says, words =>
        {
            Assert.True(System.Text.Ascii.IsValid(words.En));
            Assert.Equal(Holes(words.Ja), Holes(words.En));
        });

        static IEnumerable<string> Holes(string text) =>
            System.Text.RegularExpressions.Regex.Matches(text, @"\{\w*\}").Select(m => m.Value).Order();
    }

    [Fact]
    public void ANoticeIsKnownOnceAndSaidInJapanese()
    {
        var known = Assert.IsType<Say.Known>(Assert.Single(new Shown(Defined.Notice, []).Says));
        Assert.Equal(Data.Notice, known.Data);
        Assert.Equal(9, known.Table.Select(t => t.En).Distinct().Count());
        Assert.Equal(9, known.Table.Count);
        Assert.Contains(new Known("Control returned", "許可を取り消しました"), known.Table);
    }

    [Fact]
    public void ButtonsAreReadableInEveryState()
    {
        foreach (var button in Everything.OfType<Button>())
        {
            Assert.Equal(button.Rest.Ink, button.Hover.Ink);
            Assert.Equal(button.Rest.Ink, button.Pressed.Ink);
            foreach (var accent in Accents)
            {
                foreach (var look in (Look[])[button.Rest, button.Hover, button.Pressed, button.Asleep])
                {
                    Assert.InRange(Shown.Contrast(Shown.Rgba(look.Ink, accent), Shown.Rgba(look.Fill, accent)), 4.5, 21);
                }

                Assert.NotEqual(Shown.Rgba(button.Rest.Fill, accent), Shown.Rgba(button.Hover.Fill, accent));
                Assert.NotEqual(Shown.Rgba(button.Rest.Fill, accent), Shown.Rgba(button.Pressed.Fill, accent));
            }
        }
    }

    [Fact]
    public void ColorsAreOpaqueAndOneCardHoldsEachSurface()
    {
        Assert.All(Everything.OfType<Box>().SelectMany(b => new[] { b.Fill, b.Edge }).OfType<Tone>(), tone =>
            Assert.All(Accents, accent => Assert.Equal(0xFFu, Shown.Rgba(tone, accent) & 0xFF)));
        foreach (var root in Roots)
        {
            foreach (var facts in Shown.Sets([.. Asked, Fact.Many]))
            {
                var cards = new Shown(root, facts).Parts.OfType<Box>().Where(b => b.Card).ToArray();
                Assert.NotNull(Assert.Single(cards).Fill);
            }
        }
    }

    [Fact]
    public void MotionIsShortAndNeverOvershoots()
    {
        var motion = Defined.Motion;
        foreach (var timed in (UiAnimation.Timed[])[motion.Enter, motion.Leave, motion.Press, motion.Release])
        {
            Assert.InRange(timed.Duration.TotalMilliseconds, 1, 200);
            var curve = Assert.IsType<Curve.Bezier>(timed.Curve);
            Assert.All((double[])[curve.X1, curve.Y1, curve.X2, curve.Y2], v => Assert.InRange(v, 0, 1));
        }
    }

    [Fact]
    public void TheCursorIsADarkThenALightEdgeAroundTheAccent()
    {
        CursorInk dark = new CursorInk.Fixed(new(0.009f, 0.018f, 0.034f)), white = new CursorInk.Fixed(new(1, 1, 1)), accent = new CursorInk.Accent();
        CursorPoint tip = new(3.71, 3.71), wing = new(7.21, 19.71), notch = new(10.01, 10.01), other = new(19.71, 7.21);
        (CursorPoint, CursorPoint)[] lines = [(tip, wing), (wing, notch), (notch, other), (other, tip), (tip, notch)];
        (double, CursorInk)[] layers = [(10.5, dark), (8.5, white), (5.5, accent)];
        Assert.Equal(
            layers.SelectMany(layer => lines.Select(line => new CursorStroke(line.Item1, line.Item2, layer.Item1, layer.Item2))),
            Defined.Cursor.Strokes);
        Assert.Equal(
            new CursorBadge { At = new(13.5, 13.5), Padding = new(5, 4), CornerRadius = 7.5, Border = 1.5, Dot = 1, Fill = dark, Edge = accent, Ink = white },
            Defined.Cursor.Badge);
        Assert.Equal((Type.Caption, dark, white), (Defined.Cursor.Name.Type, Defined.Cursor.Name.Fill, Defined.Cursor.Name.Ink));
        Assert.Equal([new RingBand(11, 4, dark), new RingBand(10, 2, accent)], Defined.Cursor.Ring.Bands);
        Assert.Equal(new UiAnimation.Timed(TimeSpan.FromMilliseconds(120), new Curve.Bezier(0, 0, 1, 1)), Defined.Cursor.Ring.Release);
    }

    [Fact]
    public void TheUsersPointerAndTheFrameKeepTheirSizes()
    {
        Assert.Equal([new PointerDisc(5, new(0.009f, 0.018f, 0.034f)), new PointerDisc(3, new(1, 1, 1))], Defined.Pointer);
        Assert.Equal(4, Defined.FrameWidth);
    }
}
