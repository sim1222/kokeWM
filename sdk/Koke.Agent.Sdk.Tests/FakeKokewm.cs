// SPDX-License-Identifier: GPL-3.0-or-later
using System.Net.Sockets;
using System.Runtime.Versioning;
using System.Text.Json;

[assembly: SupportedOSPlatform("linux")]

namespace Koke.Agent.Tests;

/// <summary>A scripted compositor: a Unix socket in a temporary directory and one client.</summary>
internal sealed class FakeKokewm : IAsyncDisposable
{
    public static readonly TimeSpan Patience = TimeSpan.FromSeconds(10);
    private readonly Socket _listener = new(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified);
    private StreamReader? _reader;
    private StreamWriter? _writer;

    public FakeKokewm()
    {
        Directory = System.IO.Directory.CreateTempSubdirectory("ka").FullName;
        SocketPath = Path.Combine(Directory, "s");
        _listener.Bind(new UnixDomainSocketEndPoint(SocketPath));
        _listener.Listen(4);
    }

    public string Directory { get; }

    public string SocketPath { get; }

    public AgentEndpoint Endpoint => AgentEndpoint.Socket(SocketPath, AgentEnvironment.Host);

    /// <summary>A connected agent, past its hello.</summary>
    public static async Task<(FakeKokewm Kokewm, KokeAgent Agent)> StartAsync(bool joint = false)
    {
        var kokewm = new FakeKokewm();
        var connecting = KokeAgent.ConnectAsync(kokewm.Endpoint);
        await kokewm.AcceptAsync();
        await kokewm.HelloAsync(joint: joint);
        return (kokewm, await connecting.WaitAsync(Patience));
    }

    public async Task AcceptAsync()
    {
        var stream = new NetworkStream(await _listener.AcceptAsync().WaitAsync(Patience), ownsSocket: true);
        _reader = new StreamReader(stream);
        _writer = new StreamWriter(stream) { AutoFlush = true, NewLine = "\n" };
    }

    public async Task HelloAsync(string environment = "host", string? name = null, bool joint = false)
    {
        var hello = await ExpectAsync("hello");
        Assert.Equal(name, hello.TryGetProperty("name", out var told) ? told.GetString() : null);
        Assert.Equal(2, hello.GetProperty("version").GetInt32());
        await ReplyAsync(hello, $$"""
            "version":2,"peer":5,"environment":"{{environment}}","max_request":16384,"max_reply":65536,"capabilities":["observe","wait","compound_input"{{(joint ? ",\"joint_request\"" : "")}}]
            """);
    }

    /// <summary>The next request, or null at the end of the connection.</summary>
    public async Task<JsonElement?> ReadAsync()
    {
        try
        {
            return await _reader!.ReadLineAsync().WaitAsync(Patience) is { } line
                ? JsonDocument.Parse(line).RootElement
                : null;
        }
        catch (IOException)
        {
            return null;
        }
    }

    public async Task<JsonElement> ExpectAsync(string op)
    {
        var request = await ReadAsync();
        Assert.NotNull(request);
        Assert.Equal(op, request.Value.GetProperty("op").GetString());
        return request.Value;
    }

    public Task SendAsync(string line) => _writer!.WriteLineAsync(line);

    public Task ReplyAsync(JsonElement request, string fields = "") =>
        SendAsync($$"""{"ok":true,"id":{{request.GetProperty("id")}}{{(fields.Length > 0 ? "," : "")}}{{fields.Trim()}}}""");

    public Task RefuseAsync(JsonElement request, string code) =>
        SendAsync($$"""{"ok":false,"id":{{request.GetProperty("id")}},"code":"{{code}}","error":"no: {{code}}"}""");

    /// <summary>Answers a request for access and its first status with an active grant.</summary>
    public async Task GrantAsync(string access, ulong grant = 12, ulong epoch = 123)
    {
        var request = await ExpectAsync("request");
        Assert.Equal(access, request.GetProperty("access").GetString());
        await ReplyAsync(request, $"\"grant\":{grant},{Status(9, Grant(grant, access, "active", epoch))}");
    }

    public static string Status(ulong revision, params string[] grants) =>
        $"\"revision\":{revision},\"grants\":[{string.Join(",", grants)}]";

    /// <summary>A status with the grant that ended for this reason.</summary>
    public static string Ended(ulong revision, ulong grant, string reason, params string[] grants) =>
        $$"""{{Status(revision, grants)}},"ended":[{"grant":3,"reason":"expired"},{"grant":{{grant}},"reason":"{{reason}}"}]""";

    /// <param name="grant">Its number.</param>
    /// <param name="access">What it allows.</param>
    /// <param name="state">Where it stands.</param>
    /// <param name="epoch">What authorizes requests, once it is active.</param>
    /// <param name="more">More fields, each after a comma.</param>
    public static string Grant(ulong grant, string access, string state, ulong? epoch = null, string more = "") =>
        $$"""{"grant":{{grant}},"access":"{{access}}","state":"{{state}}","epoch":{{epoch?.ToString() ?? "null"}},"target":{"window":"00000001.1"},"expires_ms":287000{{more}}}""";

    public void Hangup() => _writer!.BaseStream.Dispose();

    public async ValueTask DisposeAsync()
    {
        _listener.Dispose();
        if (_writer is not null)
        {
            await _writer.BaseStream.DisposeAsync();
        }

        System.IO.Directory.Delete(Directory, recursive: true);
    }
}

internal static class Expect
{
    public static async Task<AgentException> FailureAsync(AgentErrorCode code, Task task)
    {
        var e = await Assert.ThrowsAsync<AgentException>(() => task.WaitAsync(FakeKokewm.Patience));
        Assert.Equal(code, e.Code);
        return e;
    }
}
