// SPDX-License-Identifier: GPL-3.0-or-later
using Koke.AgentPanel.Consent;

namespace Koke.AgentPanel;

/// <summary>The controls that kokeWM shows, and what the generator writes.</summary>
public static class Panel
{
    internal const float FullWidth = 540;

    /// <summary>The whole definition, the same each time.</summary>
    public static PanelDefinition Define() => new()
    {
        Accents = Theme.Accents,
        Types = Theme.Types,
        Motion = Theme.Motion,
        Prompt = Prompt.Card,
        Active = Active.Card,
        Notice = Notice.Card,
        Badge = Badge.Card,
        MaxWidth = FullWidth,
        MinWidth = 416,
        Gap = 10,
        BadgeWidth = Badge.Width,
        NamedBadgeWidth = Badge.NamedWidth,
        BadgeHeight = Badge.Height,
        Cursor = Cursor.Agent,
        Pointer = Cursor.User,
        FrameWidth = Cursor.FrameWidth,
    };
}
