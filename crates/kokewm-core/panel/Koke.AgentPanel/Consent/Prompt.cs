// SPDX-License-Identifier: GPL-3.0-or-later
namespace Koke.AgentPanel.Consent;

/// <summary>The card that asks: who for what, what allowing it means, and the time to decide.</summary>
internal static class Prompt
{
    private const float Padding = 24;
    private const float Inner = 2 * Padding;

    public static Part Card => Controls.Card(Extent.Whole, Controls.Sides(Padding, Padding), 22, Theme.Mix(Theme.Hairline, Theme.Accent, 0.35f),
        Controls.Column(18,
            Heading,
            Target,
            Facts,
            new Choose(new Case(Given.Conflict, Conflict)),
            Controls.Column(8,
                new Meter(Extent.FullLess(Inner), 4, Theme.Accent, Theme.Track),
                Controls.Column(2,
                    Controls.Spread(
                        new Choose(
                            new Case(Given.HasLimit, Term(Words.Renewable, 110)),
                            new Case(When.Always, Term(Words.UntilReturned, 110))),
                        Controls.Seconds()),
                    new Choose(
                        new Case(Given.HasAway, Term(Words.IdleOrAway)),
                        new Case(When.Always, Term(Words.Idle))))),
            // Two fixed widths for Deny, so that Allow has whole pixels at any width between.
            new Choose(
                new Case(Given.Joint & Given.Narrow, Answers(104)),
                new Case(Given.Narrow, Answers(135)),
                new Case(When.Always, Answers(182)))));

    private static Part Term(Say text, float reserve = 0) => new Label(text, Type.Caption, Extent.FullLess(Inner + reserve)) { Ink = Theme.Quiet, Wrap = true };

    private static Part Heading
    {
        get
        {
            const float tile = 48, gap = 16;
            const float less = Inner + tile + gap;
            var beside = Extent.FullLess(less);
            return Controls.Row(gap,
                Controls.AccessTile(tile),
                Controls.Column(3,
                    // The title is never cut, so a narrow output has a smaller one.
                    new Choose(
                        new Case(Given.Narrow, Title(Type.Name)),
                        new Case(When.Always, Title(Type.Title))),
                    new Choose(new Case(Given.Named, Controls.Agent(Type.Button, less))),
                    // It has its room: the ellipsis only lets a font without the dots say it otherwise.
                    new Label(new Say.Of(Data.Requester), Type.Caption, beside) { Ink = Theme.Quiet, Fit = Fit.Ellipsis, Wrap = true }));

            Part Title(Type type)
            {
                return new Choose(
                    new Case(Given.Joint & Given.Desktop, Joint(Words.AskDesktopBoth)),
                    new Case(Given.Joint, Joint(Words.AskWindowBoth)),
                    new Case(Given.Controls & !Given.Desktop, Line(Words.AskWindowControl)),
                    new Case(Given.Controls, Line(Words.AskDesktopControl)),
                    new Case(!Given.Desktop, Line(Words.AskWindowView)),
                    new Case(When.Always, Line(Words.AskDesktopView)));

                Part Joint(Say text) => new Label(text, type, beside) { Ink = Theme.Text, Wrap = true };

                Part Line(Say text) => new Label(text, type, beside) { Ink = Theme.Text };
            }
        }
    }

    /// <summary>What the request is about: the app's own name for itself, then the whole identity.</summary>
    private static Part Target
    {
        get
        {
            const float padding = 14, tile = 40, gap = 14;
            var room = Extent.FullLess(Inner + (2 * padding) + tile + gap);
            return Controls.Inset(Theme.Well, Theme.Hairline, Controls.Sides(12, padding), new Choose(
                new Case(Given.Desktop, About(Glyph.Display, Words.WholeDesktop, Words.AllDisplays, wrap: false)),
                new Case(When.Always, About(Glyph.Window, new Say.Of(Data.AppName), new Say.Of(Data.Identity), wrap: true))));

            Part About(Glyph glyph, Say name, Say identity, bool wrap) => Controls.Row(gap,
                Controls.Tile(glyph, tile, Theme.Quiet),
                Controls.Column(2,
                    new Label(name, Type.Name, room) { Ink = Theme.Text, Fit = wrap ? Fit.Ellipsis : Fit.Whole },
                    new Label(identity, Type.Caption, room) { Ink = Theme.Quiet, Wrap = wrap }));
        }
    }

    /// <summary>What allowing it permits, then what it means for the user and for the other access.</summary>
    private static Part Facts => Controls.Column(4,
        new Choose(
            new Case(Given.Joint & Given.Desktop, First(Words.ImagesOfDisplays)),
            new Case(Given.Joint, First(Words.ImagesOfWindow))),
        new Choose(
            new Case(Given.Controls & !Given.Desktop,
                First(Words.InputToWindow),
                Then(Words.WindowIsTaken)),
            new Case(Given.Controls,
                First(Words.InputToApps),
                Then(Words.AppsAreTaken)),
            new Case(!Given.Desktop,
                First(Words.ImagesOfWindow),
                Then(Words.NothingIsTaken)),
            new Case(When.Always,
                First(Words.ImagesOfDisplays),
                Then(Words.NothingIsTaken))),
        new Choose(
            new Case(Given.Controls & Given.SeparateSeat & !Given.Desktop, Then(Words.OwnSeat), Then(Words.OrYourSeat)),
            new Case(Given.Controls & Given.SeparateSeat, Then(Words.OwnSeat)),
            new Case(Given.Controls, Then(Words.YourSeat))),
        new Choose(
            new Case(Given.Joint),
            new Case(Given.Controls & Given.OtherWhole, Then(Words.AlreadyViews)),
            new Case(Given.Controls & Given.OtherPart, Then(Words.AlreadyViewsSome)),
            new Case(Given.Controls, Then(Words.WithoutViewing)),
            new Case(Given.OtherWhole, Then(Words.AlreadyControls)),
            new Case(Given.OtherPart, Then(Words.AlreadyControlsSome)),
            new Case(When.Always, Then(Words.WithoutControl))));

    private static Part First(Say text) => Sentence(text, Theme.Text);

    private static Part Then(Say text) => Sentence(text, Theme.Quiet);

    private static Part Sentence(Say text, Tone ink) => new Label(text, Type.Body, Extent.FullLess(Inner)) { Ink = ink, Wrap = true };

    private static Part Conflict => Controls.Inset(
        Theme.Mix(Theme.Surface, Theme.Warning, 0.1f),
        Theme.Mix(Theme.Surface, Theme.Warning, 0.3f),
        Controls.Sides(9, 12),
        new Label(Words.Conflict, Type.Caption, Extent.FullLess(Inner + 24)) { Ink = Theme.Warning });

    private static Part Answers(float deny)
    {
        const float gap = 12, height = 46;
        return Controls.Row(gap,
            Controls.Plain(Act.Deny, Words.Deny, Extent.Of(deny), height),
            new Choose(
                new Case(Given.Conflict, Allow(Words.SwitchAndAllow)),
                new Case(Given.Joint, Allow(Words.AllowBoth)),
                new Case(Given.Controls, Allow(Words.AllowControl)),
                new Case(When.Always, Allow(Words.AllowViewing))));

        Part Allow(Say text) => Controls.Main(Act.Allow, text, Extent.FullLess(Inner + gap + deny), height);
    }
}
