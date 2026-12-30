// SPDX-License-Identifier: GPL-3.0-or-later
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Koke.Agent;

/// <summary>The JSON of the replies. Fields added later are ignored; missing ones are errors.</summary>
internal static class Wire
{
    private static readonly JsonSerializerOptions Options = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        RespectRequiredConstructorParameters = true,
        RespectNullableAnnotations = true,
    };

    public static T Read<T>(JsonElement reply)
        where T : class
    {
        try
        {
            return reply.Deserialize<T>(Options) ?? throw AgentException.Protocol("a reply is null");
        }
        catch (JsonException e)
        {
            throw AgentException.Protocol($"a reply is not the protocol's: {e.Message}", e);
        }
    }

    internal sealed record Hello(
        uint Version, ulong Peer, string Environment, int MaxRequest, int MaxReply, IReadOnlyList<string> Capabilities);

    internal sealed record Target(string? Window = null, bool Desktop = false)
    {
        public AgentTarget ToPublic() => Desktop
            ? AgentTarget.Desktop
            : AgentTarget.Window(Window ?? throw AgentException.Protocol("a target names nothing"));
    }

    internal sealed record Grant(
        [property: JsonPropertyName("grant")] ulong Number,
        string Access,
        string State,
        Target Target,
        ulong? Epoch = null,
        string? Seat = null,
        bool SeatFallback = false,
        long? ExpiresMs = null,
        string? EndsBy = null)
    {
        public SeatMode? SeatMode => Seat switch
        {
            "separate" => Agent.SeatMode.Separate,
            "existing" => Agent.SeatMode.Existing,
            _ => null,
        };
    }

    internal sealed record Ended(ulong Grant, string Reason);

    internal sealed record Status(ulong Revision, IReadOnlyList<Grant> Grants, IReadOnlyList<Ended>? Ended = null)
    {
        /// <summary>How the grant of this number ended, if kokeWM tells.</summary>
        public EndedGrant? EndOf(ulong grant) => Ended?.FirstOrDefault(e => e.Grant == grant) is { } ended ? EndedGrant.Of(ended) : null;
    }

    internal sealed record Requested(
        ulong Grant, ulong Revision, IReadOnlyList<Grant> Grants, IReadOnlyList<Ended>? Ended = null, ulong? ScreenGrant = null);

    internal sealed record Wait(string Reason, ulong? Revision = null);

    internal sealed record Image(string Format, int Width, int Height, int Bytes);

    internal sealed record Mapping(
        [property: JsonPropertyName("scale_120")] double Scale120, double[] OriginPx, double[] LogicalSize);

    internal sealed record Window(
        [property: JsonPropertyName("window")] string Id, double[] Rect, string? AppId = null, string? Title = null);

    internal sealed record Seen(
        string Observation, ulong Revision, Target Target, Image Image, Mapping Mapping, IReadOnlyList<Window> Windows,
        int WindowsOmitted = 0);

    internal sealed record Piece(string Data, long? Next = null);

    internal sealed record Refusal(string? Code = null, string? Error = null);

    internal sealed record Session(
        [property: JsonPropertyName("session")] string Id, string Backend, string State, int Connections, string AgentSocket);

    internal sealed record Sessions([property: JsonPropertyName("sessions")] IReadOnlyList<Session> All);

    internal sealed record Launched(uint Launch, int Pid);
}
