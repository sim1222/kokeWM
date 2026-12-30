<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Computer Use の CLI と C# SDK

エージェントから kokeWM の画面を観測・操作するための利用ガイド。許可パネルと通信仕様は[ユーザーとエージェントの操作権](agent-control.md)を参照。

## 配置場所

| 内容 | インストール先 | ソース |
|---|---|---|
| SDK | `/usr/lib/kokewm/agent-sdk/Koke.Agent.Sdk.dll` | [sdk/Koke.Agent.Sdk](../../sdk/Koke.Agent.Sdk/) |
| API の説明 | `/usr/lib/kokewm/agent-sdk/Koke.Agent.Sdk.xml` | 各 `.cs` のドキュメントコメント |
| スキルとサンプル | `/usr/share/kokewm/skills/kokewm-computer-use/` | [data/skills/kokewm-computer-use](../../data/skills/kokewm-computer-use/SKILL.md) |

表は AUR 版のパス。開発版を `scripts/install-session.sh` で入れた場合は、`/usr` を `~/.local/opt/kokewm/current` に読み替える。SDK は `~/.local/opt/kokewm/current/lib/kokewm/agent-sdk/` にある。

SDK には .NET 11 が必要。ポリシー用の SDK とは独立している。

ユーザーのデスクトップを操作するには、`config.toml` に次のように書く。[保存するとすぐに有効になる](agent-control.md#有効化と無効化)。専用セッションには不要。

```toml
[agent]
control = true
```

### スキルを有効にする

インストールしただけでは、エージェントはスキルを読み込まない。使う場合は、エージェントのスキル用ディレクトリに自分でリンクを張る。Claude Code の例:

```sh
mkdir -p ~/.claude/skills
ln -s /usr/share/kokewm/skills/kokewm-computer-use ~/.claude/skills/   # AUR 版
```

無効にするときはリンクを削除する。リンクの有無は、画面の閲覧や操作の許可には影響しない。

## 使い方の選択

| 作業 | 推奨 |
|---|---|
| 数回の操作 | [CLI](../../data/skills/kokewm-computer-use/references/cli.md) |
| 観測と操作の繰り返し | C# REPL と [SDK](../../data/skills/kokewm-computer-use/references/sdk.md) |
| ユーザーの画面を使わないテスト | headless の専用セッション |

対象はできるだけウィンドウ 1 つに絞る。見るだけなら `RequestScreenAsync`、操作だけなら `RequestInputAsync` を使う。両方必要なら `RequestScreenAndInputAsync` でまとめて申請する。seat は通常は指定しない。専用の seat が役立つ場面は [seat の選択](#seat-の選択)を参照。

## REPL

REPL は kokeWM に含まれない。`#r` と top-level の `await` に対応したものを用意し、[repl-session.csx](../../data/skills/kokewm-computer-use/samples/repl-session.csx) を 1 ブロックずつ実行する。

```csharp
#r "/usr/lib/kokewm/agent-sdk/Koke.Agent.Sdk.dll"
using System.IO;
using Koke.Agent;

var agent = await KokeAgent.ConnectAsync(AgentEndpoint.Host(), name: "Claude");
var target = AgentTarget.Window("00000001.1");
var (screen, input) = await agent.RequestScreenAndInputAsync(target);
var seen = await screen.ObserveAsync();
await File.WriteAllBytesAsync("window.png", seen.Png);

await input.ClickAsync(seen.At(420, 180));
```

ユーザーが 1 回許可し、閲覧と操作の両方が使えるようになると、`ScreenGrant` と `InputGrant` が返る。古い kokeWM では閲覧、操作の順に申請する。`Busy` でも自動では再試行しない。

申請をキャンセルしたときや申請に失敗したときは、SDK が許可された分を返却する。キャンセル後に一括申請の許可が届いた場合も、両方の `release` を送ってから応答を待つ。両方の応答が届くまで、SDK は同じ接続で次の申請を送らない。

閲覧と操作を求めたときは、古い kokeWM に 2 回に分けて申請する場合も、応答ごとに委任の番号を確認する。番号が欠けたり重複したりすると、どの委任を返せばよいか分からない。この場合は接続を閉じる。ソケットが切れると、同じ接続のほかの委任もすべて終わる。

`kokectl agent run` の子プロセスで標準入出力を使う場合、SDK がストリームを閉じても子プロセスが動いている間は接続が残ることがある。SDK は `status` で委任を調べ、すべての `release` を送ってから応答を待つ。待ち時間は `status` を含めて合計 2 秒。応答が間に合わなければ、子プロセスを終了して確実に返却する。

片方だけ返すには `await input.DisposeAsync()` や `await screen.DisposeAsync()` を使う。作業が終わったら `await agent.DisposeAsync()` ですべて返却する。

`#r` には絶対パスを書く。`~` は展開されない。開発版では `/home/ユーザー名/.local/opt/kokewm/current/lib/kokewm/agent-sdk/Koke.Agent.Sdk.dll` を指定する。サンプルのプロジェクトは `/usr/lib/kokewm/agent-sdk` を参照するので、開発版では環境変数 `KokeAgentSdkDir` に SDK のディレクトリを設定する。

REPL がなければ [window-task](../../data/skills/kokewm-computer-use/samples/window-task/Program.cs) を書き込めるディレクトリにコピーして `dotnet run` する。[desktop-task](../../data/skills/kokewm-computer-use/samples/desktop-task/Program.cs) は専用セッションでアプリを起動する例。

## 許可の期限

デフォルトでは、ウィンドウの許可は 10 分間使わないか、ユーザーの入力が 30 分間ないと切れる。デスクトップ全体ではそれぞれ 5 分と 10 分で、30 分ごとにユーザーによる延長も必要になる。時間は[設定](agent-control.md#期限の設定)で変更できる。専用セッションでは使わなかった時間だけで判定する。

`ExpiresAt` は、権限を受け取った時点での終了予定時刻。その後の利用や延長では変わらない。最新の残り時間は `(await agent.GetStatusAsync()).Grants` の各項目の `ExpiresIn` で確認する。`EndsBy` は最も近い期限を `GrantDeadline.Unused`、`Away`、`Limit` で示す。有効になる前や古い kokeWM では `null`、未知の条件なら `Unknown` になる。

## 接続先

| 指定 | 接続先 |
|---|---|
| `AgentEndpoint.Host()` | ユーザーのデスクトップ。`$KOKEWM_SOCKET`、なければ `$XDG_RUNTIME_DIR` と `$WAYLAND_DISPLAY` から決まる |
| `AgentEndpoint.Session(id)` | 指定した専用セッション |
| `AgentEndpoint.Stdio()` | `kokectl agent run` が中継する接続。専用セッションにつなぐ場合は `AgentEnvironment.Dedicated` を渡す |

接続に失敗しても別の接続先は試さない。接続先の種類が指定と違えば、申請を送る前に切断する。

`name` には、ユーザーが見て分かる名前を渡す。CLI では `--name`。パネルとカーソルの番号の後ろに表示される。[使えない名前](agent-control.md#エージェントの名前)や、名前に対応していない古い kokeWM では、名前なしで接続する。採用されたかどうかは `agent.Name` で分かる。

headless の専用セッションでは、申請が物理クリックなしで許可される。サンドボックスの外にいる同じ UID のプロセスなら、どれでも接続して許可を得られるため、信頼できる呼び出し元だけがいる環境で使う。nested では、開いたウィンドウの中でユーザーが許可する。

## 観測と操作

- `ObserveAsync` は、その時点の PNG、座標変換、ウィンドウの一覧を返す。ウィンドウ単位の観測に背後のアプリは写らない。
- SDK は PNG を `image_read` で 32 KiB ずつ読む。`kokectl agent observe` は、対応した kokeWM からは [memfd でまとめて受け取る](agent-control.md#画像をファイルで受け取る)。どちらも同じ画像になる。自分でソケットに接続して `image_fd` を使う場合、渡された画像は閲覧権が終わった後も読めることと、委任ごとに直近 60 秒間で 64 回、64 MiB までの制限があることに注意する。`kokectl agent run` の中では使えない。
- `seen.At(x, y)` は PNG のピクセルを指す。縮小した画像で位置を決めた場合は、`seen.At(x, y, width, height)` に縮小後の大きさを渡す。
- 観測を使った操作には、同じ接続で同じ対象の `screen` と `input` が必要。
- 操作の直前に、指定位置のウィンドウや重なりが観測時と同じかを確認する。違っていれば入力を送らず `StaleObservation` で失敗する。
- 画像の内容が変わっただけでは失敗しない。変化をすべて拒否するには `RequireUnchanged = true` を指定する。
- 操作の完了は、アプリに入力を送ったことを示す。結果はもう一度観測して確かめる。
- `ScrollAtAsync` は論理ピクセル、`ScrollNotchesAtAsync` はマウスホイールの目盛り数で指定する。画面が[どれだけ動くか](agent-control.md#スクロールの量)はアプリによって違うため、少し動かして観測する。

SDK は失敗した操作を再試行せず、期限切れの権限も再申請しない。操作中に権限が切れたら `AgentException.EndReason` を確認する。`GetStatusAsync` の `Ended` では、最近終わった権限と申請をまとめて確認できる。

`Unused` は未使用、`Away` はユーザーの入力がなかったこと、`Expired` は上限に達したことを示す。ユーザーに伝え、作業が残っている場合だけ再申請する。期限を延ばすためだけに操作を送らない。

### seat の選択

省略するとユーザーと同じ seat を使う。ユーザーが同じアプリの別ウィンドウを使いながら任せたい場合や、同じアプリの 2 つのウィンドウを同時に操作したい場合は、専用の seat を申請する。

```csharp
var input = await agent.RequestInputAsync(target, SeatMode.Separate);
Console.WriteLine($"{input.Seat}, fallback: {input.SeatFallback}");
```

アプリが追加の seat に対応していなければ、`Separate` で申請しても既存の seat で入力する。`SeatFallback` が `true` ならその状態。CLI では `--seat separate` を付け、切り替わったときは `open` か `wait --for active` が標準エラーに出す。デスクトップ全体では切り替えない。

専用の seat は Xwayland を除く全クライアントに見え、委任が終わってもセッションが終わるまで残る。ほかのアプリの入力やクリップボードに影響する可能性がある([詳しい影響](agent-control.md#専用の-seat-を作った後の影響))。必要なときだけ使う。GTK アプリは、専用の seat ができた後に起動したものだけが対応する。

## CLI

```sh
h=$(kokectl agent open --window 00000001.1 --screen --input --name Claude)
kokectl agent wait "$h" --for active
o=$(kokectl agent observe "$h" -o window.png)
kokectl agent click "$h" --observation "$o" 420 180
kokectl agent wait "$h" --for quiet --quiet-ms 400 --timeout-ms 5000
kokectl agent close "$h"
```

閲覧だけなら `--screen`、操作だけなら `--input` を指定する。両方を指定したときの確認は通常 1 回、古い kokeWM では 2 回。`kokectl agent status "$h"` には、そのハンドルで申請した委任と終了理由だけが出る。`SECONDS` と `ENDS_BY` で残り秒数と条件が分かる。

ハンドルを知っている同じ UID のプロセスは、許可が続く間、同じ権限で操作できる。

## 2 つのエージェントを同時に使う

エージェントごとに接続を分け、別々のウィンドウを任せる。片方が返却や切断をしても、もう片方の権限は残る。

```csharp
await using var alice = await KokeAgent.ConnectAsync(AgentEndpoint.Host(), name: "Alice");
await using var bob = await KokeAgent.ConnectAsync(AgentEndpoint.Host(), name: "Bob");

var browser = AgentTarget.Window("00000001.1");
var editor = AgentTarget.Window("00000002.1");

var (aliceScreen, aliceInput) = await alice.RequestScreenAndInputAsync(browser);
var (bobScreen, bobInput) = await bob.RequestScreenAndInputAsync(editor);

var page = await aliceScreen.ObserveAsync();
var text = await bobScreen.ObserveAsync();
await Task.WhenAll(
    aliceInput.ClickAsync(page.At(420, 180)),
    bobInput.ClickAsync(text.At(100, 80)));
```

この例をユーザーのデスクトップで実行すると、許可は 1 接続につき 1 回、合計 2 回で済む。古い kokeWM では合計 4 回になる。

`screen` は複数のエージェントで共有できるが、同じウィンドウの `input` を持てるのは 1 者だけ。既存の seat では、同じ Wayland 接続に属するウィンドウは 1 つしか任せられず、2 つ目の申請は `Busy` になる。同じアプリのウィンドウを 2 つ任せるには、2 つ目に `SeatMode.Separate` を指定する。アプリが専用の seat に対応していなければ、2 つ目は任せられない。

## テスト

リポジトリのルートで実行する。ユーザーのセッションには接続しない。

```sh
scripts/check-cs.sh
scripts/check-spdx.sh
scripts/check-forbidden.sh
```

`check-cs.sh` はポリシー側も含む C# 全体のゲートで、SDK のテストとサンプルのビルドも行う。SDK のテストには偽の kokeWM と kokectl を使う。続けて、SDK と kokectl を kokewm-core の実際のエージェント用ソケットに接続し、1 回の許可で閲覧と操作ができること、名前、seat の切り替え、取り戻しの理由が伝わること、kokectl が画像を memfd で受け取ることを確かめる。GPU は使わない。実機での許可や、実際のアプリへの入力は別途確認する。
