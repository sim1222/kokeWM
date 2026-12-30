// SPDX-License-Identifier: GPL-3.0-or-later
using System.Text.Json;

namespace Koke.Agent.Tests;

public sealed class GrantTests
{
    private static readonly AgentTarget Window = AgentTarget.Window("00000001.1");

    [Fact]
    public async Task ARequestReturnsOnceItsGrantIsActive()
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        var requesting = agent.RequestInputAsync(Window, SeatMode.Existing);
        var request = await kokewm.ExpectAsync("request");
        Assert.Equal("input", request.GetProperty("access").GetString());
        Assert.Equal("00000001.1", request.GetProperty("window").GetString());
        Assert.Equal("existing", request.GetProperty("seat").GetString());
        await kokewm.ReplyAsync(request, $"\"grant\":13,{FakeKokewm.Status(4, FakeKokewm.Grant(13, "input", "pending"))}");
        var since = 4ul;
        foreach (var (state, epoch) in new[] { ("presenting", (ulong?)null), ("active", 77ul) })
        {
            var wait = await kokewm.ExpectAsync("wait");
            Assert.Equal("grant", wait.GetProperty("for").GetString());
            Assert.Equal(since, wait.GetProperty("since").GetUInt64());
            Assert.False(requesting.IsCompleted);
            await kokewm.ReplyAsync(wait, $"\"reason\":\"changed\",\"revision\":{++since}");
            await kokewm.ReplyAsync(
                await kokewm.ExpectAsync("status"),
                FakeKokewm.Status(since, FakeKokewm.Grant(12, "screen", "active", 5), FakeKokewm.Grant(13, "input", state, epoch)));
        }

        var input = await requesting.WaitAsync(FakeKokewm.Patience);
        Assert.Equal(13ul, input.Number);
        Assert.Equal(Window, input.Target);
        Assert.InRange(input.ExpiresAt - DateTimeOffset.UtcNow, TimeSpan.FromMinutes(4), TimeSpan.FromMinutes(5));
    }

    [Fact]
    public async Task TheDesktopIsAskedForAsSuch()
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        var requesting = agent.RequestInputAsync(AgentTarget.Desktop);
        var request = await kokewm.ExpectAsync("request");
        Assert.True(request.GetProperty("desktop").GetBoolean());
        Assert.False(request.TryGetProperty("window", out JsonElement _));
        await kokewm.RefuseAsync(request, "busy");
        await Expect.FailureAsync(AgentErrorCode.Busy, requesting);
    }

    /// <summary>An older kokeWM takes control of a window without a seat as one of a separate seat.</summary>
    [Fact]
    public async Task ControlAlwaysNamesItsSeatAndSightNone()
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        foreach (var (asking, seat) in new (Func<Task>, string?)[]
        {
            (() => agent.RequestInputAsync(Window), "existing"),
            (() => agent.RequestInputAsync(AgentTarget.Desktop), "existing"),
            (() => agent.RequestInputAsync(Window, SeatMode.Existing), "existing"),
            (() => agent.RequestInputAsync(Window, SeatMode.Separate), "separate"),
            (() => agent.RequestScreenAsync(Window), null),
        })
        {
            var requesting = asking();
            var request = await kokewm.ExpectAsync("request");
            Assert.Equal(seat, request.TryGetProperty("seat", out var told) ? told.GetString() : null);
            await kokewm.RefuseAsync(request, "busy");
            await Expect.FailureAsync(AgentErrorCode.Busy, requesting);
        }
    }

    [Theory]
    [InlineData(""","seat":"separate","seat_fallback":false""", SeatMode.Separate, false)]
    [InlineData(""","seat":"existing","seat_fallback":true""", SeatMode.Existing, true)]
    [InlineData(""","seat":"existing" """, SeatMode.Existing, false)]
    [InlineData("", null, false)]
    public async Task ControlTellsTheSeatItGot(string told, SeatMode? seat, bool fallback)
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        var requesting = agent.RequestInputAsync(Window, SeatMode.Separate);
        var status = FakeKokewm.Status(9, FakeKokewm.Grant(13, "input", "active", 77, told));
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("request"), $"\"grant\":13,{status}");
        var input = await requesting.WaitAsync(FakeKokewm.Patience);
        Assert.Equal((seat, fallback), (input.Seat, input.SeatFallback));
        var asking = agent.GetStatusAsync();
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("status"), status);
        var info = Assert.Single((await asking.WaitAsync(FakeKokewm.Patience)).Grants);
        Assert.Equal((seat, fallback), (info.Seat, info.SeatFallback));
    }

    [Fact]
    public async Task ASeatThatFellBackAfterTheApprovalIsTheOneTold()
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        var requesting = agent.RequestInputAsync(Window, SeatMode.Separate);
        var asked = FakeKokewm.Grant(13, "input", "pending", more: ""","seat":"separate","seat_fallback":false""");
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("request"), $"\"grant\":13,{FakeKokewm.Status(4, asked)}");
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("wait"), "\"reason\":\"changed\",\"revision\":5");
        var active = FakeKokewm.Grant(13, "input", "active", 77, ""","seat":"existing","seat_fallback":true""");
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("status"), FakeKokewm.Status(5, active));
        var input = await requesting.WaitAsync(FakeKokewm.Patience);
        Assert.Equal((SeatMode.Existing, true), (input.Seat, input.SeatFallback));
    }

    [Fact]
    public async Task AStatusTellsWhyGrantsEnded()
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        var asking = agent.GetStatusAsync();
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("status"), FakeKokewm.Ended(9, 12, "brand_new"));
        Assert.Equal(
            [new EndedGrant(3, GrantEndReason.Expired, "expired"), new EndedGrant(12, GrantEndReason.Unknown, "brand_new")],
            (await asking).Ended);
        asking = agent.GetStatusAsync();
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("status"), FakeKokewm.Status(9));
        Assert.Empty((await asking).Ended);
    }

    [Theory]
    [InlineData("denied", GrantEndReason.Denied)]
    [InlineData("taken_back", GrantEndReason.TakenBack)]
    [InlineData("returned", GrantEndReason.Returned)]
    [InlineData("unused", GrantEndReason.Unused)]
    [InlineData("away", GrantEndReason.Away)]
    [InlineData("expired", GrantEndReason.Expired)]
    [InlineData("unanswered", GrantEndReason.Unanswered)]
    [InlineData("replaced", GrantEndReason.Replaced)]
    [InlineData("prompt_outdated", GrantEndReason.PromptOutdated)]
    [InlineData("target_unavailable", GrantEndReason.TargetUnavailable)]
    [InlineData("seat_unavailable", GrantEndReason.SeatUnavailable)]
    [InlineData("seat_unsupported", GrantEndReason.SeatUnsupported)]
    [InlineData("display_unavailable", GrantEndReason.DisplayUnavailable)]
    [InlineData("brand_new", GrantEndReason.Unknown)]
    public async Task ARequestThatEndsTellsWhy(string told, GrantEndReason expected)
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        var requesting = agent.RequestInputAsync(Window);
        var request = await kokewm.ExpectAsync("request");
        await kokewm.ReplyAsync(request, $"\"grant\":12,{FakeKokewm.Status(4, FakeKokewm.Grant(12, "input", "pending"))}");
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("wait"), "\"reason\":\"changed\",\"revision\":5");
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("status"), FakeKokewm.Ended(5, 12, told));
        var e = await Expect.FailureAsync(AgentErrorCode.RequestEnded, requesting);
        Assert.Equal(expected, e.EndReason);
        Assert.Contains(told, e.Message);
    }

    [Fact]
    public async Task ADeniedRequestEndsAndIsNotAskedAgain()
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        var requesting = agent.RequestScreenAsync(Window);
        var request = await kokewm.ExpectAsync("request");
        await kokewm.ReplyAsync(request, $"\"grant\":12,{FakeKokewm.Status(4, FakeKokewm.Grant(12, "screen", "pending"))}");
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("wait"), "\"reason\":\"changed\",\"revision\":5");
        await kokewm.ReplyAsync(await kokewm.ExpectAsync("status"), FakeKokewm.Status(5));
        Assert.Null((await Expect.FailureAsync(AgentErrorCode.RequestEnded, requesting)).EndReason);
        await agent.DisposeAsync();
        Assert.Null(await kokewm.ReadAsync());
    }

    [Fact]
    public async Task ACancelledRequestWithdrawsItsOwnGrantBeforeTheNextOneIsFiled()
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        using var cancel = new CancellationTokenSource();
        var requesting = agent.RequestScreenAsync(Window, cancel.Token);
        var request = await kokewm.ExpectAsync("request");
        cancel.Cancel();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => requesting);
        var next = agent.RequestScreenAsync(Window);
        await kokewm.ReplyAsync(request, $"\"grant\":12,{FakeKokewm.Status(4, FakeKokewm.Grant(12, "screen", "pending"))}");
        var release = await kokewm.ExpectAsync("release");
        Assert.Equal(12ul, release.GetProperty("grant").GetUInt64());
        await kokewm.ReplyAsync(release, FakeKokewm.Status(5));
        await kokewm.GrantAsync("screen", 13);
        Assert.Equal(13ul, (await next.WaitAsync(FakeKokewm.Patience)).Number);
    }

    [Fact]
    public async Task RequestsOfOneConnectionTakeTurns()
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        var screen = agent.RequestScreenAsync(Window);
        var input = agent.RequestInputAsync(Window);
        await kokewm.GrantAsync("screen", 12);
        await kokewm.GrantAsync("input", 13);
        Assert.Equal(12ul, (await screen.WaitAsync(FakeKokewm.Patience)).Number);
        Assert.Equal(13ul, (await input.WaitAsync(FakeKokewm.Patience)).Number);
    }

    [Fact]
    public async Task DisposingAGrantReturnsItOnceAndLeavesTheOther()
    {
        var (kokewm, agent) = await FakeKokewm.StartAsync();
        await using var _ = kokewm;
        await using var __ = agent;
        var requesting = agent.RequestInputAsync(Window);
        await kokewm.GrantAsync("input", 13, 77);
        var input = await requesting;
        var disposing = input.DisposeAsync().AsTask();
        var release = await kokewm.ExpectAsync("release");
        Assert.Equal(77ul, release.GetProperty("epoch").GetUInt64());
        await kokewm.RefuseAsync(release, "inactive_grant");
        await disposing.WaitAsync(FakeKokewm.Patience);
        await input.DisposeAsync();
        var e = await Expect.FailureAsync(AgentErrorCode.InactiveGrant, input.TypeAsync("x"));
        Assert.Equal(GrantEndReason.Returned, e.EndReason);
        await agent.DisposeAsync();
        Assert.Null(await kokewm.ReadAsync());
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task BothGrantsAreActiveTogetherWithOrWithoutJointSupport(bool joint)
    {
        var (server, agent) = await FakeKokewm.StartAsync(joint);
        await using var _ = server;
        await using var __ = agent;
        var asking = agent.RequestScreenAndInputAsync(Window, SeatMode.Separate);
        if (!joint)
        {
            await server.GrantAsync("screen");
        }

        var request = await server.ExpectAsync("request");
        Assert.Equal(joint ? "both" : "input", request.GetProperty("access").GetString());
        Assert.Equal("separate", request.GetProperty("seat").GetString());
        var pending = FakeKokewm.Status(10, FakeKokewm.Grant(13, "input", "pending"),
            FakeKokewm.Grant(12, "screen", joint ? "pending" : "active", joint ? null : 123ul));
        await server.ReplyAsync(request, "\"grant\":13," + (joint ? "\"screen_grant\":12," : "") + pending);
        await server.ReplyAsync(await server.ExpectAsync("wait"), "\"reason\":\"changed\",\"revision\":11");
        var active = FakeKokewm.Status(11,
            FakeKokewm.Grant(12, "screen", "active", 123, ""","ends_by":"unused" """),
            FakeKokewm.Grant(13, "input", "active", 456, ""","seat_fallback":true,"ends_by":"away" """));
        await server.ReplyAsync(await server.ExpectAsync("status"), active);
        var (screen, input) = await asking.WaitAsync(FakeKokewm.Patience);
        Assert.Equal((12ul, 13ul, true), (screen.Number, input.Number, input.SeatFallback));
        var reading = agent.GetStatusAsync();
        await server.ReplyAsync(await server.ExpectAsync("status"), active);
        Assert.Equal([GrantDeadline.Unused, GrantDeadline.Away], (await reading).Grants.Select(g => g.EndsBy));
    }

    [Fact]
    public async Task LateJointApprovalAfterCancellationReturnsBothGrants()
    {
        var (server, agent) = await FakeKokewm.StartAsync(joint: true);
        await using var _ = server;
        await using var __ = agent;
        using var cancel = new CancellationTokenSource();
        var asking = agent.RequestScreenAndInputAsync(Window, ct: cancel.Token);
        var request = await server.ExpectAsync("request");
        cancel.Cancel();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => asking);
        var active = FakeKokewm.Status(4, FakeKokewm.Grant(12, "screen", "active", 123), FakeKokewm.Grant(13, "input", "active", 456));
        await server.ReplyAsync(request, "\"grant\":13,\"screen_grant\":12," + active);
        var next = agent.RequestScreenAsync(Window);
        var first = await server.ExpectAsync("release");
        var second = await server.ExpectAsync("release");
        Assert.Equal(13ul, first.GetProperty("grant").GetUInt64());
        Assert.Equal(12ul, second.GetProperty("grant").GetUInt64());
        await server.ReplyAsync(second);

        var status = agent.GetStatusAsync();
        await server.ReplyAsync(await server.ExpectAsync("status"), FakeKokewm.Status(5));
        await status.WaitAsync(FakeKokewm.Patience);
        await server.ReplyAsync(first);
        await server.GrantAsync("screen", 14);
        Assert.Equal(14ul, (await next.WaitAsync(FakeKokewm.Patience)).Number);
    }

    [Theory]
    [InlineData(false, false)]
    [InlineData(true, false)]
    [InlineData(true, true)]
    public async Task MissingFallbackNumberClosesEvenAfterCancellation(bool second, bool late)
    {
        var (server, agent) = await FakeKokewm.StartAsync();
        await using var _ = server;
        await using var __ = agent;
        using var cancel = new CancellationTokenSource();
        var asking = agent.RequestScreenAndInputAsync(Window, ct: cancel.Token);
        var active = new List<string> { FakeKokewm.Grant(12, "screen", "active", 123) };
        if (second)
        {
            await server.GrantAsync("screen");
            active.Add(FakeKokewm.Grant(13, "input", "active", 456));
        }

        var request = await server.ExpectAsync("request");
        if (late)
        {
            cancel.Cancel();
            await Assert.ThrowsAnyAsync<OperationCanceledException>(() => asking);
            await server.ReplyAsync(await server.ExpectAsync("release"));
        }

        await server.ReplyAsync(request, FakeKokewm.Status(4, active.ToArray()));
        if (!late)
        {
            await Expect.FailureAsync(AgentErrorCode.ProtocolError, asking);
        }

        Assert.Null(await server.ReadAsync());
    }

    [Fact]
    public async Task FallbackReturnsScreenIfInputIsRefused()
    {
        var (server, agent) = await FakeKokewm.StartAsync();
        await using var _ = server;
        await using var __ = agent;
        var asking = agent.RequestScreenAndInputAsync(Window);
        await server.GrantAsync("screen");
        await server.RefuseAsync(await server.ExpectAsync("request"), "busy");
        var release = await server.ExpectAsync("release");
        Assert.Equal(12ul, release.GetProperty("grant").GetUInt64());
        await server.ReplyAsync(release);
        await Expect.FailureAsync(AgentErrorCode.Busy, asking);
    }

    [Theory]
    [InlineData("\"grant\":13,")]
    [InlineData("\"screen_grant\":12,")]
    [InlineData("\"grant\":13,\"screen_grant\":13,")]
    public async Task UncertainJointNumbersCloseTheConnection(string numbers)
    {
        var (server, agent) = await FakeKokewm.StartAsync(joint: true);
        await using var _ = server;
        await using var __ = agent;
        var asking = agent.RequestScreenAndInputAsync(Window);
        var active = FakeKokewm.Status(4, FakeKokewm.Grant(12, "screen", "active", 123), FakeKokewm.Grant(13, "input", "active", 456));
        await server.ReplyAsync(await server.ExpectAsync("request"), numbers + active);
        await Expect.FailureAsync(AgentErrorCode.ProtocolError, asking);
        Assert.Null(await server.ReadAsync());
        await Expect.FailureAsync(AgentErrorCode.ConnectionClosed, agent.GetStatusAsync());
    }

    [Fact]
    public async Task MalformedJointStatusStillReturnsBothNumbers()
    {
        var (server, agent) = await FakeKokewm.StartAsync(joint: true);
        await using var _ = server;
        await using var __ = agent;
        var asking = agent.RequestScreenAndInputAsync(Window);
        await server.ReplyAsync(await server.ExpectAsync("request"), """
            "grant":13,"screen_grant":12,"revision":5,"grants":null
            """);
        await Expect.FailureAsync(AgentErrorCode.ProtocolError, asking);
        foreach (var number in new[] { 13ul, 12ul })
        {
            var release = await server.ExpectAsync("release");
            Assert.Equal(number, release.GetProperty("grant").GetUInt64());
            await server.ReplyAsync(release);
        }
    }

    [Fact]
    public async Task JointBusyIsFinal()
    {
        var (server, agent) = await FakeKokewm.StartAsync(joint: true);
        await using var _ = server;
        await using var __ = agent;
        var asking = agent.RequestScreenAndInputAsync(AgentTarget.Desktop);
        var request = await server.ExpectAsync("request");
        Assert.Equal("both", request.GetProperty("access").GetString());
        Assert.Equal("existing", request.GetProperty("seat").GetString());
        await server.RefuseAsync(request, "busy");
        await Expect.FailureAsync(AgentErrorCode.Busy, asking);
    }

    [Fact]
    public async Task CancellingTheSecondPromptReturnsTheFirstAndAnyLateApprovalBeforeTheNextRequest()
    {
        var (server, agent) = await FakeKokewm.StartAsync();
        await using var _ = server;
        await using var __ = agent;
        using var cancel = new CancellationTokenSource();
        var asking = agent.RequestScreenAndInputAsync(Window, ct: cancel.Token);
        await server.GrantAsync("screen");
        var input = await server.ExpectAsync("request");
        cancel.Cancel();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => asking);
        var next = agent.RequestScreenAsync(Window);
        var release = await server.ExpectAsync("release");
        Assert.Equal(12ul, release.GetProperty("grant").GetUInt64());
        await server.ReplyAsync(release);
        await server.ReplyAsync(input, $"\"grant\":13,{FakeKokewm.Status(5, FakeKokewm.Grant(13, "input", "active", 456))}");
        release = await server.ExpectAsync("release");
        Assert.Equal(13ul, release.GetProperty("grant").GetUInt64());
        await server.ReplyAsync(release);
        await server.GrantAsync("screen", 14);
        Assert.Equal(14ul, (await next.WaitAsync(FakeKokewm.Patience)).Number);
    }

    [Theory]
    [InlineData("", null)]
    [InlineData(",\"ends_by\":\"limit\"", GrantDeadline.Limit)]
    [InlineData(",\"ends_by\":\"future\"", GrantDeadline.Unknown)]
    public async Task DeadlinesAreOptionalAndExtensible(string extra, GrantDeadline? expected)
    {
        var (server, agent) = await FakeKokewm.StartAsync();
        await using var _ = server;
        await using var __ = agent;
        var asking = agent.GetStatusAsync();
        var grant = FakeKokewm.Grant(12, "screen", "active", 123, extra);
        await server.ReplyAsync(await server.ExpectAsync("status"), FakeKokewm.Status(4, grant));
        var info = Assert.Single((await asking).Grants);
        Assert.Equal(expected, info.EndsBy);
        Assert.Equal(TimeSpan.FromSeconds(287), info.ExpiresIn);
    }
}
