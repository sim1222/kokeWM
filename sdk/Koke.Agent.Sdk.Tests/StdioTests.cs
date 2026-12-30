// SPDX-License-Identifier: GPL-3.0-or-later
using System.Diagnostics;
using System.Text.Json;

namespace Koke.Agent.Tests;

public sealed class StdioTests
{
    [Theory]
    [InlineData(null)]
    [InlineData("\"grant\":13,")]
    [InlineData("\"grant\":13,\"screen_grant\":13,")]
    public async Task DisposalReturnsTheGrantsAndTheOutputCarriesNothingButRequests(string? numbers)
    {
        var start = new ProcessStartInfo("dotnet")
        {
            ArgumentList = { typeof(StdioTests).Assembly.Location, numbers is null ? "stdio" : "joint" },
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        using var child = Process.Start(start)!;
        try
        {
            var hello = JsonDocument.Parse((await child.StandardOutput.ReadLineAsync().WaitAsync(FakeKokewm.Patience))!).RootElement;
            Assert.Equal("hello", hello.GetProperty("op").GetString());
            await child.StandardInput.WriteLineAsync("""{"ok":true,"id":1,"version":2,"peer":5,"environment":"host","max_request":16384,"max_reply":65536,"capabilities":["joint_request"]}""");
            await child.StandardInput.FlushAsync();
            var id = 2;
            var screen = FakeKokewm.Grant(12, "screen", "active", 5);
            var input = numbers is null ? FakeKokewm.Grant(13, "input", "pending") : FakeKokewm.Grant(13, "input", "active", 6);
            var status = FakeKokewm.Status(3, screen, input);
            if (numbers is not null)
            {
                var request = JsonDocument.Parse((await child.StandardOutput.ReadLineAsync().WaitAsync(FakeKokewm.Patience))!).RootElement;
                Assert.Equal("both", request.GetProperty("access").GetString());
                await ReplyAsync($$"""{"ok":true,"id":2,{{numbers}}{{status}}}""");
                id++;
            }

            // Closing the SDK's copies of the pipes leaves the runtime's copies open.
            await ExpectAsync($$"""{"op":"status","id":{{id}}}""");
            await ReplyAsync($$"""{"ok":true,"id":{{id}},{{status}}}""");
            id++;
            await ExpectAsync($$"""{"op":"release","grant":12,"id":{{id}}}""");
            id++;
            await ExpectAsync($$"""{"op":"release","grant":13,"id":{{id}}}""");
            await ReplyAsync($$"""{"ok":false,"id":{{id - 1}},"code":"inactive_grant","error":"over"}""");
            await ReplyAsync($$"""{"ok":true,"id":{{id}}}""");
            Assert.Equal("noise", await child.StandardError.ReadLineAsync().WaitAsync(FakeKokewm.Patience));
            Assert.False(child.HasExited);
        }
        finally
        {
            child.Kill();
        }

        async Task ExpectAsync(string line) =>
            Assert.Equal(line, await child.StandardOutput.ReadLineAsync().WaitAsync(FakeKokewm.Patience));

        async Task ReplyAsync(string line)
        {
            await child.StandardInput.WriteLineAsync(line);
            await child.StandardInput.FlushAsync();
        }
    }
}
