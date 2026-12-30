// SPDX-License-Identifier: GPL-3.0-or-later
using System.Runtime.CompilerServices;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Koke.Agent;

/// <summary>An agent's connection to kokeWM. Keep it in a
/// variable of the REPL, and dispose it to return everything.</summary>
/// <example><code>
/// await using var agent = await KokeAgent.ConnectAsync(AgentEndpoint.Host(), name: "Claude");
/// var (screen, input) = await agent.RequestScreenAndInputAsync(AgentTarget.Window(id));
/// var seen = await screen.ObserveAsync();
/// await input.ClickAsync(seen.At(420, 180));
/// </code></example>
public sealed class KokeAgent : IAsyncDisposable
{
    private readonly AgentConnection _connection;
    private readonly AgentWaits _waits;
    private readonly ReplySlot _requesting = new();

    private KokeAgent(AgentConnection connection, AgentEnvironment environment, Wire.Hello hello, string? name)
    {
        _connection = connection;
        _waits = new AgentWaits(connection);
        Environment = environment;
        PeerId = hello.Peer;
        Name = name;
        Capabilities = hello.Capabilities.ToHashSet();
    }

    /// <summary>The number the panel and <c>kokectl agent list</c> show for this connection.</summary>
    public ulong PeerId { get; }

    /// <summary>The name given for this connection, which kokeWM shows beside the number. Null
    /// without one, or if kokeWM did not take it.</summary>
    public string? Name { get; }

    /// <summary>What the connection reaches.</summary>
    public AgentEnvironment Environment { get; }

    /// <summary>The optional parts of the protocol this kokeWM has.</summary>
    public IReadOnlySet<string> Capabilities { get; }

    /// <summary>Connects to <paramref name="endpoint"/> and to nothing else. It asks for no
    /// access yet.</summary>
    // Before the overload with a name where both would do: a call written `default` means the token.
    [OverloadResolutionPriority(1)]
    public static Task<KokeAgent> ConnectAsync(AgentEndpoint endpoint, CancellationToken ct = default) =>
        ConnectAsync(endpoint, null, ct);

    /// <summary>Connects to <paramref name="endpoint"/> and to nothing else, for an agent that
    /// tells the user what it is. It asks for no access yet.</summary>
    /// <param name="endpoint">Where to connect.</param>
    /// <param name="name">What to call this agent: 1 to 24 characters, at least one of them a
    /// letter or a digit. If kokeWM does not take it, the connection goes on without a name (see
    /// <see cref="Name"/>).</param>
    /// <param name="ct">Cancels the attempt.</param>
    public static async Task<KokeAgent> ConnectAsync(AgentEndpoint endpoint, string? name, CancellationToken ct = default)
    {
        ArgumentNullException.ThrowIfNull(endpoint);
        var connection = await endpoint.OpenAsync(ct).ConfigureAwait(false);
        try
        {
            var (hello, taken) = await connection.GreetAsync(name, ct).ConfigureAwait(false);
            var expected = endpoint.Environment == AgentEnvironment.Host ? "host" : "dedicated";
            return hello.Environment == expected
                ? new KokeAgent(connection, endpoint.Environment, hello, taken)
                : throw new AgentException(
                    AgentErrorCode.EnvironmentMismatch, $"the connection is to a '{hello.Environment}' kokeWM, not to a '{expected}' one");
        }
        catch
        {
            connection.Dispose();
            throw;
        }
    }

    /// <summary>Asks to see the target, and returns once the user has allowed it and is shown
    /// so. It gives no control. Cancelling withdraws the request.</summary>
    /// <exception cref="AgentException"><see cref="AgentErrorCode.RequestEnded"/> when the user
    /// denies it or does not answer.</exception>
    public Task<ScreenGrant> RequestScreenAsync(AgentTarget target, CancellationToken ct = default) =>
        RequestAsync("screen", target, null, ct, (screen, _) => new ScreenGrant(_connection, _waits, screen));

    /// <summary>Asks to control the target, and returns once the user has allowed it and is
    /// shown so. It gives no sight of it. Cancelling withdraws the request.</summary>
    /// <param name="target">What to control.</param>
    /// <param name="seat">The devices input arrives from: the user's (<see cref="SeatMode.Existing"/>)
    /// if not given. A window that cannot have <see cref="SeatMode.Separate"/> falls back to the
    /// user's without asking again; <see cref="InputGrant.SeatFallback"/> tells.</param>
    /// <param name="ct">Withdraws the request.</param>
    /// <exception cref="AgentException"><see cref="AgentErrorCode.RequestEnded"/> when the user
    /// denies it or does not answer.</exception>
    public Task<InputGrant> RequestInputAsync(AgentTarget target, SeatMode? seat = null, CancellationToken ct = default) =>
        // Always told: an older kokeWM takes control of a window without a seat as one of a separate seat.
        RequestAsync("input", target, seat ?? SeatMode.Existing, ct, (input, _) => new InputGrant(_connection, input));

    /// <summary>Asks to see and control the target together. Older servers ask for viewing first,
    /// then control. Cancellation or failure withdraws both. Dispose each grant when done.</summary>
    public Task<(ScreenGrant Screen, InputGrant Input)> RequestScreenAndInputAsync(
        AgentTarget target, SeatMode? seat = null, CancellationToken ct = default) =>
        RequestAsync("both", target, seat ?? SeatMode.Existing, ct,
            (input, screen) => (new ScreenGrant(_connection, _waits, screen!), new InputGrant(_connection, input)));

    /// <summary>The grants of this connection now.</summary>
    public async Task<AgentStatus> GetStatusAsync(CancellationToken ct = default)
    {
        var status = await _connection.StatusAsync(ct).ConfigureAwait(false);
        return new AgentStatus(status.Revision, [.. status.Grants.Select(GrantInfo.Of)])
        {
            Ended = [.. (status.Ended ?? []).Select(EndedGrant.Of)],
        };
    }

    /// <summary>Waits until the grants of this connection change from <paramref name="since"/>.</summary>
    public Task<WaitResult> WaitForGrantChangeAsync(AgentStatus since, TimeSpan timeout, CancellationToken ct = default) =>
        WaitForGrantsAsync(since.Revision, timeout, ct);

    /// <summary>Closes the connection. On standard streams, exit the child to ensure every grant is returned.</summary>
    public async ValueTask DisposeAsync()
    {
        try
        {
            if (!_connection.HangsUp)
            {
                await ReturnAllAsync().WaitAsync(TimeSpan.FromSeconds(2)).ConfigureAwait(false);
            }
        }
        catch (Exception e) when (e is AgentException or TimeoutException)
        {
            // The connection is over, or kokeWM ends the grants in its own time.
        }
        finally
        {
            _connection.Dispose();
        }
    }

    private Task<WaitResult> WaitForGrantsAsync(ulong since, TimeSpan timeout, CancellationToken ct) =>
        _waits.WaitAsync(() => new JsonObject { ["for"] = "grant", ["since"] = since }, timeout, AgentWaits.Turn, ct);

    private async Task ReturnAllAsync()
    {
        var status = await _connection.StatusAsync(CancellationToken.None).ConfigureAwait(false);
        await WithdrawAllAsync(status.Grants.Select(grant => grant.Number)).ConfigureAwait(false);
    }

    private async Task<T> RequestAsync<T>(
        string access, AgentTarget target, SeatMode? seat, CancellationToken ct, Func<Wire.Grant, Wire.Grant?, T> acquire)
    {
        ArgumentNullException.ThrowIfNull(target);
        var filed = new List<Task<JsonElement>>();
        async Task<Wire.Requested> FileAsync(string kind, ulong? previous = null)
        {
            var request = new JsonObject { ["op"] = "request", ["access"] = kind };
            target.WriteTo(request);
            if (kind != "screen")
            {
                request["seat"] = seat == SeatMode.Separate ? "separate" : "existing";
            }

            var reply = await _connection.SendAsync(request, ct).ConfigureAwait(false);
            if (access == "both")
            {
                // A late reply after cancellation must pass the same check before withdrawal.
                reply = CheckGrantNumbersAsync(reply, kind == "both", previous);
            }

            filed.Add(reply);
            return Wire.Read<Wire.Requested>(await reply.WaitAsync(ct).ConfigureAwait(false));
        }

        await _requesting.EnterAsync(ct).ConfigureAwait(false);
        var last = Task.CompletedTask;
        try
        {
            ulong? screen = null;
            if (access == "both" && !Capabilities.Contains("joint_request"))
            {
                var first = await FileAsync("screen").ConfigureAwait(false);
                await ActiveAsync(first, "screen", null, ct).ConfigureAwait(false);
                screen = first.Grant;
            }

            var request = await FileAsync(screen.HasValue ? "input" : access, screen).ConfigureAwait(false);
            if (access == "both")
            {
                screen ??= request.ScreenGrant;
            }

            var (primary, view) = await ActiveAsync(request, access == "both" ? "input" : access, screen, ct).ConfigureAwait(false);
            return acquire(primary, view);
        }
        catch (Exception e) when (access == "both" || e is OperationCanceledException)
        {
            last = Task.WhenAll(filed.Select(WithdrawAsync));
            throw;
        }
        finally
        {
            _requesting.LeaveAfter(last);
        }
    }

    private async Task<(Wire.Grant Primary, Wire.Grant? Screen)> ActiveAsync(
        Wire.Requested requested, string access, ulong? screen, CancellationToken ct)
    {
        var status = new Wire.Status(requested.Revision, requested.Grants, requested.Ended);
        while (true)
        {
            var primary = FindGrant(status, requested.Grant, access);
            var view = screen is { } number ? FindGrant(status, number, "screen") : null;
            if (primary.State == "active" && (view is null || view.State == "active"))
            {
                return (primary, view);
            }

            await WaitForGrantsAsync(status.Revision, TimeSpan.MaxValue, ct).ConfigureAwait(false);
            status = await _connection.StatusAsync(ct).ConfigureAwait(false);
        }
    }

    private static Wire.Grant FindGrant(Wire.Status status, ulong number, string access)
    {
        if (status.Grants.FirstOrDefault(g => g.Number == number) is { } grant)
        {
            return grant.Access == access ? grant : throw AgentException.Protocol("wrong grant access");
        }

        var ended = status.EndOf(number);
        throw new AgentException(
            AgentErrorCode.RequestEnded,
            ended is null ? "the request was denied, expired or was withdrawn" : $"the request is over: {ended.ServerReason}",
            endReason: ended?.Reason);
    }

    private async Task<JsonElement> CheckGrantNumbersAsync(Task<JsonElement> filed, bool joint, ulong? previous)
    {
        var reply = await filed.ConfigureAwait(false);
        var other = joint ? GrantNumber(reply, "screen_grant") : previous;
        var count = reply.EnumerateObject().Count(p => p.Name is "grant" or "screen_grant");
        if (GrantNumber(reply, "grant") is not { } grant || grant == other
            || (joint && other is null) || count != (joint ? 2 : 1))
        {
            // An uncertain number prevents withdrawal by ID.
            await DisposeAsync().ConfigureAwait(false);
            throw AgentException.Protocol("missing or ambiguous grant numbers");
        }

        return reply;
    }

    private async Task WithdrawAsync(Task<JsonElement> filed)
    {
        try
        {
            // Even a malformed status can carry valid numbers to return.
            var reply = await filed.ConfigureAwait(false);
            var numbers = new[] { GrantNumber(reply, "grant"), GrantNumber(reply, "screen_grant") };
            await WithdrawAllAsync(numbers.OfType<ulong>()).ConfigureAwait(false);
        }
        catch (AgentException)
        {
            // Refused, or the connection has already been closed.
        }
    }

    private static ulong? GrantNumber(JsonElement reply, string field) =>
        reply.TryGetProperty(field, out var value) && value.ValueKind == JsonValueKind.Number && value.TryGetUInt64(out var id)
            ? id : null;

    private Task WithdrawAllAsync(IEnumerable<ulong> grants) =>
        Task.WhenAll(grants.Distinct().Select(WithdrawAsync));

    private async Task WithdrawAsync(ulong grant)
    {
        try
        {
            await _connection.CallAsync(
                new JsonObject { ["op"] = "release", ["grant"] = grant }, CancellationToken.None).ConfigureAwait(false);
        }
        catch (AgentException)
        {
            // Already over, or the connection and all its grants are.
        }
    }
}
