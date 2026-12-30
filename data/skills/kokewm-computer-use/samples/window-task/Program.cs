// SPDX-License-Identifier: GPL-3.0-or-later
// ウィンドウ 1 つを、標準入力のコマンドで観測・操作する。操作が必要になったら control で申請する。
using System.Globalization;
using Koke.Agent;

if (args is not ([_] or [_, "--session", _]))
{
    Console.Error.WriteLine("usage: window-task WINDOW [--session ID]");
    return 2;
}

const string Picture = "window.png";
var target = AgentTarget.Window(args[0]);
// name は、許可を求める画面に出る。自分の名前に置き換える。
await using var agent = await KokeAgent.ConnectAsync(
    args.Length == 3 ? AgentEndpoint.Session(args[2]) : AgentEndpoint.Host(), name: "window-task");
Console.WriteLine($"connection {agent.PeerId}: waiting for the user to allow screen access");
await using var screen = await agent.RequestScreenAsync(target);
InputGrant? input = null;
var seen = await ObserveAsync();

Console.WriteLine("commands: observe | control | click X Y | type TEXT | enter | quit");
while (Console.ReadLine() is { } line && line != "quit")
{
    try
    {
        switch (line.Split(' ', 2))
        {
            case ["observe"]:
                seen = await ObserveAsync();
                break;
            case ["control"]:
                Console.WriteLine("waiting for the user to allow control");
                input = await agent.RequestInputAsync(target);
                break;
            case ["click", var at] when Point(at) is var (x, y):
                await Control().ClickAsync(seen.At(x, y));
                seen = await SettledAsync();
                break;
            case ["type", var text]:
                await Control().TypeAsync(text);
                seen = await SettledAsync();
                break;
            case ["enter"]:
                await Control().ChordAsync([Key.Enter]);
                seen = await SettledAsync();
                break;
            default:
                Console.WriteLine("unknown command");
                break;
        }
    }
    catch (AgentException e) when (e.Code is not (AgentErrorCode.ConnectionClosed or AgentErrorCode.OutcomeUnknown))
    {
        // 失敗した操作は繰り返さない。次に何をするかは、コマンドを送る側が決める。
        Console.WriteLine($"{e.Code}: {e.Message}");
    }
    catch (ArgumentOutOfRangeException e)
    {
        Console.WriteLine(e.Message);
    }
}

if (input is not null)
{
    await input.DisposeAsync();
}

return 0;

InputGrant Control() => input ?? throw new ArgumentOutOfRangeException(null, "send 'control' first");

async Task<Observation> SettledAsync()
{
    await screen.WaitForQuietAsync(TimeSpan.FromMilliseconds(300), TimeSpan.FromSeconds(3));
    return await ObserveAsync();
}

async Task<Observation> ObserveAsync()
{
    var now = await screen.ObserveAsync();
    await File.WriteAllBytesAsync(Picture, now.Png);
    Console.WriteLine($"{Picture}: {now.Width}x{now.Height}, access until {screen.ExpiresAt:T}");
    return now;
}

static (double X, double Y)? Point(string text) =>
    text.Split(' ') is [var x, var y]
    && double.TryParse(x, CultureInfo.InvariantCulture, out var left)
    && double.TryParse(y, CultureInfo.InvariantCulture, out var top)
        ? (left, top)
        : null;
