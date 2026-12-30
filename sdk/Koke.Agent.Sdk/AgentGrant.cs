// SPDX-License-Identifier: GPL-3.0-or-later
using System.Text.Json.Nodes;

namespace Koke.Agent;

/// <summary>Access the user has given. It ends when it is disposed, when the user takes it back,
/// when it expires, when its target is gone, or with its connection.</summary>
public abstract class AgentGrant : IAsyncDisposable
{
    private readonly AgentConnection _connection;
    private readonly ulong _epoch;
    private int _returned;

    private protected AgentGrant(AgentConnection connection, Wire.Grant grant)
    {
        _connection = connection;
        _epoch = grant.Epoch ?? throw AgentException.Protocol("an active grant has no epoch");
        Number = grant.Number;
        Target = grant.Target.ToPublic();
        ExpiresAt = DateTimeOffset.UtcNow
            + TimeSpan.FromMilliseconds(grant.ExpiresMs ?? throw AgentException.Protocol("an active grant does not expire"));
    }

    /// <summary>Its public number, as the panel shows it.</summary>
    public ulong Number { get; }

    /// <summary>What it covers.</summary>
    public AgentTarget Target { get; }

    /// <summary>Estimated end at acquisition without further activity or extension.
    /// This value stays fixed. See <see cref="KokeAgent.GetStatusAsync"/> for a fresh estimate.</summary>
    public DateTimeOffset ExpiresAt { get; }

    /// <summary>Returns the access.</summary>
    public async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref _returned, 1) != 0)
        {
            return;
        }

        GC.SuppressFinalize(this);
        try
        {
            await _connection.CallAsync(
                new JsonObject { ["op"] = "release", ["epoch"] = _epoch }, CancellationToken.None).ConfigureAwait(false);
        }
        catch (AgentException e) when (e.Code is AgentErrorCode.InactiveGrant or AgentErrorCode.Locked or AgentErrorCode.ConnectionClosed)
        {
            // Already over.
        }
    }

    /// <summary>The outcome of an operation under this grant. If it was refused since the grant is
    /// over, the failure tells why.</summary>
    private protected async Task<T> OutcomeAsync<T>(Task<T> operation, CancellationToken ct)
    {
        try
        {
            return await operation.ConfigureAwait(false);
        }
        catch (AgentException e) when (e is { Code: AgentErrorCode.InactiveGrant, EndReason: null })
        {
            if (await EndAsync(ct).ConfigureAwait(false) is not { } ended)
            {
                throw;
            }

            throw new AgentException(
                e.Code, $"the grant is over: {ended.ServerReason} ({e.ServerCode})", e, e.ServerCode, ended.Reason);
        }
    }

    private async Task<EndedGrant?> EndAsync(CancellationToken ct)
    {
        try
        {
            return (await _connection.StatusAsync(ct).ConfigureAwait(false)).EndOf(Number);
        }
        catch (Exception e) when (e is AgentException or OperationCanceledException)
        {
            // The refusal itself is the news.
            return null;
        }
    }

    /// <summary>A request made with the grant's authority.</summary>
    private protected JsonObject Request(string op)
    {
        if (Volatile.Read(ref _returned) != 0)
        {
            throw new AgentException(AgentErrorCode.InactiveGrant, "the grant was returned", endReason: GrantEndReason.Returned);
        }

        return new JsonObject { ["op"] = op, ["epoch"] = _epoch };
    }
}
