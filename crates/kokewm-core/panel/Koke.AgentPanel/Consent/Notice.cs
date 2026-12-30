// SPDX-License-Identifier: GPL-3.0-or-later
namespace Koke.AgentPanel.Consent;

/// <summary>What just happened to a grant.</summary>
internal static class Notice
{
    public static Part Card => Controls.Card(Extent.Of(356), Controls.Sides(12, 18), 19, Theme.Hairline,
        Controls.Row(12,
            Controls.Dot(Theme.Quiet),
            Controls.Column(2, new Choose(
                new Case(Given.Unused, Message(Words.EndedUnused)),
                new Case(Given.Away, Message(Words.EndedAway)),
                new Case(Given.Limit, Message(Words.EndedLimit)),
                new Case(When.Always, Message(Words.Notice))))));

    private static Part Message(Say text) => new Label(text, Type.Body, Extent.Of(300)) { Ink = Theme.Text, Wrap = true };
}
