// SPDX-License-Identifier: GPL-3.0-or-later
// C# REPL に 1 ブロックずつ入力する。変数が権限を保持するので、途中で作り直さない。
// install-session.sh で入れた場合は、/home/ユーザー名/.local/opt/kokewm/current/lib/kokewm/agent-sdk の
// DLL を絶対パスで指定する。
#r "/usr/lib/kokewm/agent-sdk/Koke.Agent.Sdk.dll"
using System;
using System.IO;
using Koke.Agent;

// 1. 閲覧と操作をまとめて申請する。ウィンドウの識別子は `kokectl debug toplevels` で調べる。
//    name は、許可を求める画面に出る。自分の名前に置き換える。
var agent = await KokeAgent.ConnectAsync(AgentEndpoint.Host(), name: "REPL agent");
var target = AgentTarget.Window("00000001.1");
var (screen, input) = await agent.RequestScreenAndInputAsync(target);

// 2. 観測して、保存した画像を見る。
var seen = await screen.ObserveAsync();
await File.WriteAllBytesAsync("window.png", seen.Png);
Console.WriteLine($"{seen.Id}: {seen.Width}x{seen.Height}");

// 3. 画像で決めた位置に 1 つだけ操作を送り、結果を観測する。
await input.ClickAsync(seen.At(420, 180));
await screen.WaitForQuietAsync(TimeSpan.FromMilliseconds(400));
seen = await screen.ObserveAsync();
await File.WriteAllBytesAsync("window.png", seen.Png);

// 4. 終わったら返却する。
await input.DisposeAsync();
await screen.DisposeAsync();
await agent.DisposeAsync();
