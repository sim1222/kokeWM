// SPDX-License-Identifier: GPL-3.0-or-later
using Koke.Policy.Sdk;

namespace Koke.AgentPanel.Consent;

/// <summary>What agents may do now, each with its way back.</summary>
internal static class Active
{
    private const float Padding = 12;
    private const float Inner = 2 * Padding;
    private const float Gap = 7;
    private const float Stop = 116;
    private const float Toggle = 56;
    private const float StopAll = 82;
    private const float Head = Inner + StopAll + Toggle + Gap + 6;

    public static Part Card => Controls.Card(Extent.Whole, Controls.Sides(10, Padding), 16,
        Theme.Mix(Theme.Hairline, Theme.Accent, 0.45f),
        Controls.Column(8,
            new Choose(
                new Case(Given.Many, Header(Summary, Controls.Plain(Act.TakeAll, Words.StopAll, Extent.Of(StopAll), 32))),
                new Case(When.Always, new Each(Compact))),
            new Choose(
                new Case(Given.Expanded & Given.Many, new Each(Entry)),
                new Case(Given.Expanded, new Each(Details)))));

    private static Part Header(Part text, Part stop) =>
        Controls.Spread(text, Controls.Row(Gap,
            new Choose(
                new Case(Given.Forced),
                new Case(Given.Expanded, Controls.Plain(Act.ToggleList, Words.Close, Extent.Of(Toggle), 32)),
                new Case(When.Always, Controls.Plain(Act.ToggleList, Words.Open, Extent.Of(Toggle), 32))),
            stop));

    private static Part Summary => new Choose(
        new Case(Given.AnyJoint & Given.AnyControls & Given.AnyViews, Count(Words.SomeJoint, Words.SomeControlled, Words.SomeViewed)),
        new Case(Given.AnyJoint & Given.AnyControls, Count(Words.SomeJoint, Words.SomeControlled)),
        new Case(Given.AnyJoint & Given.AnyViews, Count(Words.SomeJoint, Words.SomeViewed)),
        new Case(Given.AnyJoint, Count(Words.SomeJoint)),
        new Case(Given.AnyControls & Given.AnyViews, Count(Words.SomeControlled, Words.SomeViewed)),
        new Case(Given.AnyControls, Count(Words.SomeControlled)),
        new Case(When.Always, Count(Words.SomeViewed)));

    private static Part Count(params UiList<Say> parts) =>
        new Label(parts.Count == 1 ? parts[0] : new Say.Join(parts), Type.Caption, Extent.FullLess(Head)) { Ink = Theme.Text };

    private static Part Compact => new Choose(
        new Case(Given.Japanese, Line(84, 72, 30, 96)),
        new Case(Given.Joint, Line(96, 102, 32)),
        new Case(Given.Controls, Line(96, 52, 52)),
        new Case(When.Always, Line(Stop, 42, 44)));

    private static Part Line(float button, float state, float narrowName, float desktop = 56)
    {
        const float name = 100;
        var reserved = Inner + Controls.NumberWidth + state + button + Toggle + 4 * Gap;
        return Header(Controls.Row(Gap,
            Controls.Number,
            new Choose(
                new Case(Given.Desktop & Given.Named,
                    Name(Extent.FullLess(reserved + Gap + desktop)),
                    new Label(Words.CompactDesktop, Type.Caption, Extent.Of(desktop)) { Ink = Theme.Text }),
                new Case(Given.Named & Given.Narrow, Name(Extent.Of(narrowName)), Target(narrowName + Gap)),
                new Case(Given.Named, Name(Extent.Of(name)), Target(name + Gap, full: true)),
                new Case(When.Always, Target(0))),
            new Choose(
                new Case(Given.Joint, State(Words.Both)),
                new Case(Given.Controls, State(Words.Controlled)),
                new Case(When.Always, State(Words.Viewed)))),
            Return(button));

        static Part Name(Extent width) => new Label(new Say.Of(Data.AgentName), Type.Caption, width) { Ink = Theme.Quiet, Fit = Fit.Ellipsis };

        Part State(Say text) => new Label(text, Type.Caption, Extent.Of(state)) { Ink = Theme.Accent };

        Part Target(float used, bool full = false)
        {
            var less = reserved + used;
            var width = full ? Extent.Of(Panel.FullWidth - less) : Extent.FullLess(less);
            return new Choose(
                new Case(Given.Desktop, new Label(Words.CompactDesktop, Type.Caption, width) { Ink = Theme.Text }),
                new Case(When.Always, new Label(new Say.Of(Data.AppName), Type.Caption, width) { Ink = Theme.Text, Fit = Fit.Ellipsis }));
        }
    }

    private static Part Return(float width) => new Choose(
        new Case(Given.Controls, Controls.Plain(Act.Take, Words.TakeBack, Extent.Of(width), 32)),
        new Case(When.Always, Controls.Plain(Act.Take, Words.StopViewing, Extent.Of(width), 32)));

    private const float Indent = Controls.NumberWidth + Gap;

    private static Part Details => new Box(
        new Choose(
            new Case(Given.Desktop, Whole(new Say.Join(Words.WholeDesktop, new Say.Of(Data.Requester)))),
            new Case(When.Always, Whole(new Say.Of(Data.Identity)), Whole(new Say.Of(Data.Requester)))),
        new Choose(
            new Case(Given.EndsControl, Whole(Words.EndsControl)),
            new Case(Given.EndsViewing, Whole(Words.EndsViewing)),
            new Case(Given.Ends, Whole(Words.Ends))),
        Warning(false))
    {
        Style = new() { Direction = UiDirection.Column, Gap = 4, Padding = new(0, 0, 0, Indent) },
    };

    private static Part Whole(Say text) => new Label(text, Type.Caption, Extent.FullLess(Inner + Indent)) { Ink = Theme.Quiet, Wrap = true };

    private static Part Warning(bool many) => new Choose(
        new Case(Given.Unused, Countdown(Words.Unused, many)),
        new Case(Given.Away, Countdown(Words.Away, many)),
        new Case(Given.Limit, Countdown(Words.Limit, many)));

    private static Part Countdown(Say reason, bool many)
    {
        var time = new Choose(
            new Case(Given.Japanese, Time(reason == Words.Limit ? 72 : 108)),
            new Case(When.Always, Time(reason == Words.Unused ? 73 : reason == Words.Away ? 94 : 109)));
        var extend = new Choose(new Case(Given.Extendable, Controls.Plain(Act.Extend, Words.Extend, Extent.Of(84), 32)));
        return many ? Controls.Row(Gap, time, extend) : Controls.Spread(time, extend);

        Part Time(float width) => Controls.Row(Gap,
            new Label(reason, Type.Caption, Extent.Of(width)) { Ink = Theme.Warning },
            Controls.Minutes());
    }

    private static Part Entry
    {
        get
        {
            const float tile = 34;
            const float less = Inner + tile + Stop + (2 * Gap);
            const float pid = 100;
            var room = Extent.FullLess(less);
            return Controls.Column(0,
                Controls.Row(Gap,
                    Controls.AccessTile(tile),
                    Controls.Column(1,
                        new Choose(
                            new Case(Given.Desktop, Name(Words.WholeDesktop)),
                            new Case(When.Always, Name(new Say.Of(Data.AppName)))),
                        new Choose(
                            new Case(Given.Named, Controls.Row(Gap,
                                Controls.Agent(Type.Caption, less + pid + Gap),
                                new Label(Words.Pid, Type.Caption, Extent.Of(pid)) { Ink = Theme.Quiet })),
                            new Case(When.Always, new Label(Words.NumberAndPid, Type.Caption, room) { Ink = Theme.Quiet }))),
                    Return(Stop)),
                // Reserve the same line when a warning comes and goes, so later buttons stay put.
                new Box(
                    new Choose(
                        new Case(Given.EndsControl, About(Words.EndsControl, Theme.Warning)),
                        new Case(Given.EndsViewing, About(Words.EndsViewing, Theme.Warning)),
                        new Case(Given.Ends, About(Words.Ends, Theme.Warning)),
                        new Case(Given.Joint, About(Words.Both, Theme.Accent)),
                        new Case(Given.Controls, About(Words.Controlled, Theme.Accent)),
                        new Case(When.Always, About(Words.Viewed, Theme.Accent))),
                    Warning(true))
                {
                    Height = 32,
                    Style = new() { Direction = UiDirection.Row, JustifyContent = UiJustify.SpaceBetween, AlignItems = UiAlign.Center, Padding = new(0, 0, 0, tile + Gap) },
                });

            Part Name(Say name) => new Label(name, Type.Button, room) { Ink = Theme.Text, Fit = Fit.Ellipsis };

            static Part About(Say doing, Tone ink)
            {
                var text = new Say.Join(doing, new Say.Of(Data.WindowNumber), new Say.Of(Data.Seat));
                return new Choose(
                    new Case(!Given.Unused & !Given.Away & !Given.Limit, Status(0)),
                    new Case(When.Always, Status(3 * Gap + 109 + Controls.ClockWidth + 84)));

                Part Status(float reserve) => new Label(text, Type.Caption, Extent.FullLess(Inner + tile + Gap + reserve)) { Ink = ink, Fit = Fit.Ellipsis };
            }
        }
    }
}
