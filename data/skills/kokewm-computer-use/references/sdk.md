<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# SDK リファレンス

`Koke.Agent.Sdk.dll` を参照する。.NET 11 が必要で、ほかの依存はない。各メンバーの説明は同じ場所の `Koke.Agent.Sdk.xml` にある。

| kokeWM の入れ方 | SDK のディレクトリ |
|---|---|
| パッケージ | `/usr/lib/kokewm/agent-sdk` |
| `scripts/install-session.sh` | `~/.local/opt/kokewm/current/lib/kokewm/agent-sdk` |

両方あれば、動いている kokeWM と同じ方を使う。以下の例はパッケージの場合のパス。

## REPL で使う

`#r` と top-level の `await` に対応した C# REPL で、[repl-session.csx](../samples/repl-session.csx) を上から順に実行する。REPL は kokeWM に含まれない。`#r` には絶対パスを書く。`~` や環境変数は展開されない。

権限は `KokeAgent` の接続に結び付く。[期限](../SKILL.md#許可の期限)が来る前でも、REPL を終了すると失われる。変数を作り直すと、許可も取り直しになる。

REPL がない環境では、[window-task](../samples/window-task/Program.cs) をビルドして使う。1 本の接続を保ったまま、標準入力のコマンドで観測と操作を繰り返せる。

```sh
cp -r /usr/share/kokewm/skills/kokewm-computer-use/samples/window-task .
dotnet run --project window-task -- 00000001.1
```

サンプルはパッケージの SDK を参照する。別の場所にある場合は、環境変数で指定する。

```sh
export KokeAgentSdkDir="$HOME/.local/opt/kokewm/current/lib/kokewm/agent-sdk"
```

## 接続と申請

```csharp
var agent = await KokeAgent.ConnectAsync(AgentEndpoint.Host(), name: "自分の名前");
var target = AgentTarget.Window("00000001.1");
var (screen, input) = await agent.RequestScreenAndInputAsync(target);
```

| 接続先 | 用途 |
|---|---|
| `AgentEndpoint.Host()` | ユーザーのデスクトップ |
| `AgentEndpoint.Session(id)` | 専用セッション |
| `AgentEndpoint.Stdio()` | `kokectl agent run` の中。`Console.WriteLine` は標準エラーに出る |

- `name` は、許可を求める画面とカーソルの番号の後ろに表示される。1–24 文字で、文字か数字を含める。kokeWM が受け付けなければ名前なしで接続し、`agent.Name` は `null` になる。
- 見るだけなら `RequestScreenAsync`、操作だけなら `RequestInputAsync` を使う。両方が必要なら `RequestScreenAndInputAsync` でまとめて申請する。古い kokeWM では閲覧、操作の順に申請する。
- どのメソッドも、許可されて使えるようになるまで待つ。`CancellationToken` で取り消すと申請も取り下げる。
- 拒否と時間切れでは `AgentErrorCode.RequestEnded` になる。[理由](../SKILL.md#権限が終わった理由)は `EndReason` で分かる。
- 観測 ID を使った操作には、同じ `KokeAgent` で同じ対象の `screen` と `input` が必要。
- `ExpiresAt` は許可を得た時点での終了予定時刻で、その後の利用や延長は反映されない。現在の残り時間と理由は `GetStatusAsync()` で取得した各権限の `ExpiresIn` と `EndsBy` で確認する。
- 作業が終わったら `screen` と `input` をそれぞれ `DisposeAsync` で返却する。
- `RequestInputAsync(target, SeatMode.Separate)` は[専用の seat](cli.md#専用の-seat) を申請する。使うのは、ユーザーが同じアプリを同時に使う場合だけ。対応していないアプリではユーザーと同じ seat に切り替わり、`input.SeatFallback` が `true` になる。使っている方式は `input.Seat` で分かる。

## 観測と操作

```csharp
var seen = await screen.ObserveAsync();
await File.WriteAllBytesAsync("window.png", seen.Png);
await input.ClickAsync(seen.At(420, 180));
await input.TypeAsync("hello");
await input.ChordAsync([Key.LeftCtrl, Key.S]);
var settled = await screen.WaitForQuietAsync(TimeSpan.FromMilliseconds(400));
```

| メンバー | 内容 |
|---|---|
| `seen.At(x, y)` | 画像のピクセル。観測後に表示が変わっていれば、入力は送られない |
| `seen.At(x, y, width, height)` | 縮小して見た画像での位置 |
| `seen.At(x, y) with { RequireUnchanged = true }` | 時計や動画の変化も含め、少しでも変わっていれば拒否する |
| `new LogicalPoint(x, y)` | 論理ピクセル。観測との照合はしない |
| `seen.Windows` | 観測に含まれるウィンドウ |

- `ClickAsync` `ScrollAtAsync` `ChordAsync` は一度に送られ、押したままの状態を残さない。`ButtonAsync` と `KeyAsync` は押下と解放を自分で対応させる。
- `ScrollAsync` と `ScrollAtAsync` の量は論理ピクセル。`ScrollNotchesAsync` と `ScrollNotchesAtAsync` はマウスホイールの目盛り数で、整数、各方向 64 まで。どちらも右と下が正。どれだけ動くかはアプリが決めるので、少し動かして観測し、量を調整する。目盛り数を一度に多く送ると、1 画面分ほどで止まるアプリがある。
- `DragAsync` は途中で失敗すると、ドロップせずに `input` を返却する。
- `TypeAsync` は 247 文字ごとに分けて送る。途中で失敗すると、前半だけ入力されていることがある。
- `WaitForQuietAsync` と `WaitForChangeAsync` は時間切れでも例外にならない。戻り値の `Reason` を見る。

## エラー

失敗は `AgentException` になり、`Code` で判別する。SDK は再試行も再申請もしない。

```csharp
try
{
    await input.ClickAsync(seen.At(420, 180));
}
catch (AgentException e) when (e.Code == AgentErrorCode.StaleObservation)
{
    seen = await screen.ObserveAsync();
    // 画像を見て位置を決め直す。同じ座標をそのまま使わない
}
```

権限が終わっていた場合は、`EndReason` に理由が入る。`TakenBack` と `Denied` では再申請しない。`(await agent.GetStatusAsync()).Ended` では、最近終わったものをまとめて確認できる。接続が切れた後は取得できない。

`OutcomeUnknown` は、操作が実行されたか分からないことを示す。送り直さずに観測する。操作の取り消しも、送信済みの入力は戻さない。

## 専用セッション

```csharp
await using var session = await AgentSession.CreateAsync(new() { Backend = SessionBackend.Headless });
await session.LaunchAsync("foot", []);
await using var agent = await session.ConnectAsync(name: "自分の名前");
await using var screen = await agent.RequestScreenAsync(AgentTarget.Desktop);
```

- `CreateAsync` で作ったセッションは、`DisposeAsync` かプロセスの終了で終わる。
- `AttachAsync` で接続したセッションは、`DisposeAsync` の後も続く。終わらせるには `CloseAsync` を呼ぶ。
- 専用セッションの機能は `/usr/bin/kokectl` を使うため、`kokectl agent run` の中では動かない。

[desktop-task](../samples/desktop-task/Program.cs) は、アプリを専用セッションで起動して画像を保存する例。
