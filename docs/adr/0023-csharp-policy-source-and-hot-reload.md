<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR-023 C# ポリシーのビルドとホットリロード

2026-11-20 承認（J-8258）。ホストはセッションを維持したまま C# ポリシーを差し替える。新しいソースのビルドや読み込みに失敗しても、稼働中の世代で応答を続ける。

## 背景

コンパイルと初回の JIT は通常の応答期限より長くかかる。さらに、ポリシーがタイマーやスレッドを残すと、古いアセンブリをアンロードしてもメモリを回収できない。そこで、セッション処理とコンパイルを分離し、世代の切り替え、障害からの復旧、プロセスの再起動を別々に扱う。

## 決定

### 1. ホスト、コンパイラ、ランチャーの責務

| コンポーネント | 責務 |
|---|---|
| [Koke.Policy.Host](../../policy/Koke.Policy.Host) | セッション、通信形式と SDK 型の変換、世代の選択、試用と隔離を管理する。コンパイルには `IGenerationSource` を使う |
| [Koke.Policy.Compiler](../../policy/Koke.Policy.Compiler) | `CompiledGenerations.Open(cacheDirectory, log)` が Roslyn、参照アセンブリ、キャッシュを管理する実装を返す |
| [Koke.Policy.Launcher](../../policy/Koke.Policy.Launcher/Program.cs) | 環境変数を読み、ホスト、コンパイラ、`DefaultPolicy.Create`、`DefaultEffects.Package` を組み合わせる |

組み込みポリシーだけで起動できるよう、Roslyn のロードは `NoInlining` を指定したコンパイラ生成メソッドまで遅らせる。

### 2. 公開 API は SDK の型で定義する

エントリポイントは `[PolicyEntry] public static IPolicy Create(PolicyContext context)`。`PolicyContext` から交渉済みの `ProtocolVersion` と標準エラー出力に接続した `Log` を取得できる。組み込みの `DefaultPolicy.Create` も同じ形にする。

`World` や `WindowInfo`、`WindowId`、`Rect` は SDK 独自の型とし、要求、応答、イベント、コマンドは継承範囲を限定した record で表す。`IPolicy.Decide` は応答と付随するコマンドを `Decision(Reply, Along)` にまとめる。`Connected` と `Notify` はコマンド列を返す。イベントは `PolicyBuilder.On<TEvent>` で購読する。

型変換はホスト内部の `WireMapping` に限定し、公開 API と SDK の参照に `Koke.Policy.Wire` や `Google.Protobuf` が混入しないことを `SdkApiTests` で検証する。未知の要求は空のコマンドで応答し、未知のイベントはポリシーへ渡さない。[SDK バージョン](../../policy/Koke.Policy.Sdk/IPolicy.cs) は `KokeSdkApi(5)`。機能追加時に番号を上げ、旧 API は `Obsolete` を付けて残す（ADR-022 決定 16）。

### 3. ソケット取得とハンドシェイクを先に済ませる

`PolicyHost.RunAsync` は `KOKE_POLICY_FD` を読み取って環境から削除し、`InheritedSocket.Take` で `FD_CLOEXEC` を設定する。専用の socketpair で JIT をウォームアップしてから接続する。

`Hello` を送った後に別タスクで `HostSetup.Generations` を呼び、参照アセンブリと Roslyn を準備する。これにより Debug ビルドで `Hello` までの追加時間が約 140 ms から約 40 ms に短縮された。ポリシーの生成は契約の Tier が確定する `Welcome` の後に行う。

### 4. 世代ごとに独立した AssemblyLoadContext を使う

`GenerationLoader.Load` は `AssemblyLoadContext(isCollectible: true)` に PDB 埋め込み済みの DLL を `LoadFromStream` でロードする。`Load(AssemblyName)` は null を返し、SDK とフレームワークをデフォルトの ALC から解決する。これでホストとポリシーが同じ `IPolicy` 型を共有できる。

入口は決定 2 のシグネチャを持つメソッド 1 つに限る。ジェネリックメソッドやジェネリック型のメソッド、値型を返す入口など、デリゲートに変換できないものは受け付けない。破損した DLL の `BadImageFormatException` や入口での例外も `GenerationLoadException` にまとめる。

ロード、入口の呼び出し、解放、生存確認は小さな `NoInlining` メソッドに分け、スタック上に参照が残るのを防ぐ。ロードに失敗した場合も `GenerationLoader.LetGo` で `Unload` し、`WeakReference` で追跡する。例外を投げる前にポリシーがスレッドやタイマーを作成した可能性があるためだ。

差し替え時に、最後に解放した 1 世代を除いて生存数を確認する。最後の世代がすでに回収済みでも別の世代を除外しない。4 世代を超えた場合に限り要求処理の合間に GC を 2 回実行し、再集計しても 4 世代を超えていれば再起動を要求する。GC の実測は約 13–27 ms。

### 5. メッセージの境界で世代を切り替える

読み取りを担当するタスクはフレームを最後まで読み込んでから、メッセージを `Channel` に渡す。コンパイル済みの世代も `PolicySession.Offer` で同じキューに入れる。セッションは 1 件ずつ処理し、ポリシーの呼び出し中には切り替えない。

Tier 2 以降では `ResetDeclarations` で宣言をリセットし、グループ、バインド、その他の宣言をまとめて再適用する。グループを宣言しない場合は空の `DeclareGroups` を追加する。旧 Tier 1 では、差し替え時に `Connected()` が `SetBindings` を返さなければ空の `SetBindings` を先頭に加えていた。

### 6. CallbackId で世代を識別する

`SetBindings` のコールバック番号を `(世代の番号 & 0xFFFF) << 16 | n` に変換する。世代はホストプロセスごとに 0 から、SDK のローカル番号 n は 1 から数える。n が 65535 を超えた場合、初期コマンドならロード失敗、その後のコマンドなら呼び出しの例外として扱う。

`Binding` 要求の上位 16 ビットが現世代と一致しない場合、ポリシーを呼ばずに空のコマンドで応答する。差し替え前の押下で新しい世代の別の処理が動くのを防ぐためだ。

### 7. 例外とハングの扱い

`Create` または `Connected` が例外を投げたら新しい世代のロードを中止し、前の世代と試用状態を維持する。`Decide` や `Notify` の例外はソース位置とともに記録し、要求には空の `Reply { Commands {} }` を返す。成功時に連続例外数をリセットする。

同じ世代で 3 回連続して例外が発生した場合は次のように処理する。復帰先のバインドも再宣言する。

| 現在の世代 | 対応 |
|---|---|
| 試用中 | ソースを隔離して、保持していた直前の信頼済み世代か組み込みに戻す |
| `last-good` | 組み込みに戻す。この時点では隔離しない |
| 組み込み | 切り替えない |

[ウォッチドッグ](../../policy/Koke.Policy.Host/Watchdog.cs) はソースから生成したポリシーを専用スレッドで 10 ms ごとに確認する。ロードと `Create`、`Connected` には起動時の負荷を考慮して 1 秒、通常の呼び出しには 100 ms の上限を設ける（J-338）。返されたコマンド列の列挙、`Along` と `Reply` の処理も監視する。

上限超過は 1 回で隔離し、ホストを終了する。組み込みは対象外。kokeWM 側では別に、50 ms または 100 ms の応答期限を 3 回連続して超えると接続を切る。

### 8. 試用と隔離の状態を永続化する

`KOKE_POLICY_STATE/state` に `running` `pending` `compiling` `last-good` `quarantined` と `crashes <hash> <回数>` を記録する。未知の行と不正なハッシュは無視する。更新時は全体を書き出して flush、rename し、親ディレクトリを fsync する。昇格時は先に `last-good/<hash>/` にソースを保存する。

#### 起動時の判定

| 前回の状態 | `MarkerRules` の処理 |
|---|---|
| `running` なし | 正常終了。`pending` は隔離せず再試行可能にする |
| `running` と `pending` あり | 試用中のソースを隔離する |
| `running` と `compiling` あり | コンパイル中のソースに異常終了を 1 回加算する。`last-good` のコンパイルなら加算しない。`pending` があればその隔離も行う |
| `running` がハッシュで `pending` と `compiling` がない | 実行中だったハッシュに 1 回加算する |
| `running` が `builtin` で `compiling` なし | 加算しない |

異常終了が 3 回に達したソースは隔離し、`last-good` に該当する場合は登録も解除する。判定後は `pending` と `compiling` を消し、`running` を `builtin` にする。現在のソースが読み取れたら、現行と `last-good` 以外のクラッシュ回数を破棄する（J-5859）。

#### 実行中の遷移

| 契機 | 更新 |
|---|---|
| コンパイル開始 | ウォームアップや `last-good` も含め、対象を `compiling` に保存。試用とコンパイルは並行するので `pending` と分ける |
| コンパイル終了 | 成否や例外を問わず該当する `compiling` を消す |
| 未検証の世代のロード前 | 対象を `pending` に設定 |
| 世代の開始 | `running` を更新。組み込みと `last-good` は試用せず `pending` を消す |
| 初期化に失敗 | 元の試用世代があれば `pending` に戻し、なければ消す |
| 試用中に 3 回連続で例外 | 隔離して `pending` を消す |
| 試用開始から 10 秒経過し、要求に 1 件以上応答 | 別スレッドで `last-good` に昇格し、`pending` と対象のクラッシュ回数、隔離を消す。書き込みが終わったら状態を再通知 |
| 未検証のソースを試した前後で新たにメモリ上限超過 | 初回・差し替え、起動成功・失敗を問わず隔離。起動成功なら `pending` を消し、失敗なら元の試用状態に戻す |
| `ExitClosed` または再起動要求 75 | `running` とそのクラッシュ回数、`compiling` を消す |
| ウォッチドッグのタイムアウト | 対象を隔離し `pending` `running` `compiling` を消す。次回起動時の二重計上を防ぐ |
| 呼び出しの合間の SIGTERM または SIGHUP | 正常終了と同じ。`pending` は次回起動時に再試行する |
| 呼び出し中の SIGTERM または SIGHUP | 更新せず次の起動で判定する（J-328、J-5857） |

#### ユーザーが求めた再起動（2026-12-27、[Issue #65](https://github.com/sim1222/kokeWM/issues/65)）

過負荷で一度ハングしただけのソースも隔離されるため、`kokectl policy restart` では隔離済みのソースをもう一度試す。kokeWM はこの操作で起動するホストにだけ `KOKE_POLICY_RETRY=1` を渡す。プロセスの起動自体に失敗した場合は、次に起動できたホストへ渡す。異常終了後の自動再起動や終了コード 75 の再起動では渡さない。

`KOKE_POLICY_RETRY=1` のホストは、起動時に次の順で処理する。

1. `last-good` があれば従来どおりキャッシュから動かす。なければ組み込みで応答する。
2. 現行ソースが `last-good` と異なれば、隔離の有無やキャッシュにかかわらずコンパイルする。`last-good` と同じなら、保存したコピーがない場合も通常の起動と同じくキャッシュを優先する。
3. 成功したらキャッシュを置き換え、通常の試用を始める。失敗したら `does not compile` と診断を通知し、動作中のポリシーを維持する。

隔離は昇格するまで解除しない。試用中のクラッシュやハング、ビルドの失敗、10 秒以内のログアウトなどで昇格できなければ隔離されたままになり、自動再起動したホストはそのソースを試さない。もう一度試すには、再び `kokectl policy restart` を実行する。1 回の操作で試すのは起動時のソースだけで、保存によって隔離済みの内容に戻した場合は、それが試用中でなければ試さない。

ビルド成功の時点で隔離を解除する案は採らない。試用が始まる前にホストが終了すると、次の自動起動で未検証のソースが動くためだ。

#### 昇格の書き込み（2026-12-28、[Issue #68](https://github.com/sim1222/kokeWM/issues/68)）

昇格ではソースのファイルごとに fsync が 2 回走り、遅いディスクでは数百 ms から数秒かかる。セッション用スレッドで書くと、その間は要求に答えられず、kokeWM の応答期限を 3 回連続で超えて切断される。ウォッチドッグの監視対象ではないため正常終了とみなされ、次のホストが同じソースの試用を最初からやり直す。#68 ではこれが 2 回続いた。

そのため昇格は別スレッドで書き、セッション用スレッドは完了を待たない。書き終わるまでは試用中として扱い、完了後の最初のメッセージ処理で `last-good` として通知する。ウォームアップもそれまで始めない。

書き込み中に 3 回連続の例外や別の世代への差し替えが起きたら、マーカーと同じロックの中で昇格を取り消す。`state` への記録が先に済んでいれば昇格済みとして扱う。差し替えに失敗して試用が続く場合は、次のメッセージ処理で昇格をやり直す。この 2 つの処理はもともとセッション用スレッドでマーカーを書くため、`state` の書き込み中ならその完了も待つ。

以前の `last-good` のコピーは、昇格を記録した後にだけ削除する。削除の途中でホストが終了することもあるので、残っていたコピーはハッシュが一致する場合だけ再利用し、欠けていれば作り直す。試用に合格したソースの昇格は、セッションの正常終了と前後して記録されても有効とする。シグナルやハングの記録より後には行わない。

ハングの記録も同じロックを使う。昇格の `state` の書き込みが 5 秒の終了猶予を超えて止まり、その間にポリシーがハングすると、隔離を記録する前にホストが強制終了されることがある。その場合は次の起動で異常終了を 1 回加算し、再びハングした時点で隔離する。

ソースのコピーだけを別スレッドに移す案は採らない。`state` の書き込みにも fsync が 2 回あり、同じ問題が残るためだ。試用前の `pending` の記録は、世代をロードする前にディスクへ届いている必要があるので、従来どおりセッション用スレッドで書く。

#### 判定と終了

昇格条件は応答時とメッセージ処理後に `TimeProvider` で判定する。kokeWM は 1 秒ごとに ping を送る。`AppDomain.ProcessExit` や finally で一律に状態を消すと `Environment.Exit(0)` も正常終了になるため、終了経路を区別する。

ログアウト時の SIGTERM と SIGHUP は `PosixSignalRegistration` で処理し、最初の更新だけを確定する（J-8357–J-8364）。ポリシーが `Cancel` を設定したシグナルでは何も変更しない。ホストより先に登録されたハンドラでのキャンセルは検知できない。親から SIGHUP の無視を継承した場合は .NET もハンドラを設定しない。

`Watchdog.EndsInACall` はタイムアウトを検出した呼び出しが戻った後も真になる。ハングの記録はシグナルによる更新後も許可し、逆順には上書きしない。ただし `EndWell` とハング記録の間にプロセスが終了する競合は残る。

### 9. コンパイルとファイル監視

[`PolicyCompiler`](../../policy/Koke.Policy.Compiler/PolicyCompiler.cs) は専用の `koke-policy-compiler` スレッドで 1 件ずつ処理する。`setpriority(PRIO_PROCESS, gettid(), 19)` と `concurrentBuild: false` でセッション用スレッドとの競合を抑える。デフォルトの期限は 10 秒（J-5558）。ジェネレーターの `KOKE7xxx` エラーやタイムアウトはコンパイル失敗として扱う。

[IDE 用のプロジェクト](../../data/skel/policy/Policy.csproj)は .NET 11 と C# 14.0 を指定し、ホスト内のコンパイラに合わせる。ホストはこのファイルを読み込まない。

出力は `OptimizationLevel.Release`、nullable 有効、決定的ビルドのライブラリ。言語バージョンは Roslyn のデフォルト、プリプロセッサ定義なし、`global using` は SDK と同じ 7 行とする。PDB を埋め込み、アセンブリ名は `koke-policy-<ハッシュの先頭 16 桁>`。診断は英語でエラーを警告より先に表示し、`path(line,col): error CSxxxx: message` の行番号・列番号は 1 から数える。

`FileSystemWatcher` は初回の読み取り前から再帰的に監視し、最後の変更から 200 ms 後に再読込する。新規作成は `.cs` とディレクトリ、書き込みは `.cs`、削除は種別を問わず対象とする。rename は旧名と新名の両方を扱う。親ディレクトリも監視し、ソースディレクトリの再作成やシンボリックリンクの付け替えに追従する。親が存在しなければ監視できない。

### 10. 参照アセンブリとキャッシュ

実行環境と major.minor が一致する最新の targeting pack を `<dotnet>/packs/Microsoft.NETCore.App.Ref/<版>/ref/net<major>.<minor>` から選ぶ。なければ理由を 1 回ログに出し、実行中のランタイムの `TRUSTED_PLATFORM_ASSEMBLIES` を使う。SDK と Defaults はファイルを読み込んで `MetadataReference.CreateFromImage` で保持する。起動直後のパッケージ更新で、ロード済みの MVID と参照ファイルが食い違う可能性がある。

`SourceSet.Hash` は名前順に並べた `*.cs` のファイル名と内容を長さ付きで連結した SHA-256。`bin` `obj`、隠しディレクトリ、シンボリックリンクは除外する。

[キャッシュキー](../../policy/Koke.Policy.Compiler/CompileCache.cs) は `kokewm-policy-cache 2`、ソースハッシュ、SDK、Wire、Defaults、Translator の MVID、Roslyn のバージョン、言語バージョン、定義、参照元を改行区切りで連結した SHA-256 とし、小文字の 16 進数 64 桁で表す。コンパイル成功時だけ `KOKE_POLICY_CACHE/<key>/policy.dll` に一時ディレクトリ経由で配置し、同時書き込みでは先着を優先する。ユーザーが求めた再起動でのコンパイルでは、既存の `policy.dll` を rename で置き換える。

実行可能な DLL を読むため、`PrivateDirectory` はディレクトリを 0700 で作成し、既存なら `statx` でリンクをたどらずに所有者と権限を確認する。自分が所有し、グループとその他のユーザーに書き込み権限がないことが条件となる。キャッシュとキーのディレクトリは読むたびに再確認する。

### 11. 起動順序と再起動の条件

[`GenerationFeed`](../../policy/Koke.Policy.Host/GenerationFeed.cs) はまず `last-good` をキャッシュから取得し、必要なら保存したソースから再コンパイルする。次に、現行ソースが `last-good` と異なり隔離対象でもなければビルドする（ユーザーが求めた再起動では隔離対象もビルドする。決定 8）。コールドスタート時の初回コンパイルは約 1.8 秒かかるため、その間は組み込みか `last-good` が応答する。

監視中に起動時のコンパイルを省略できた場合は、現世代の起動から 10 秒が経過し、要求に 1 件以上応答してから Roslyn をウォームアップする（J-5966、J-6111–J-6115）。この間に保存があれば直ちにビルドし、追加のウォームアップは行わない。起動直後のクラッシュをバックグラウンドコンパイルの失敗と誤認しないためだ。

| 終了コード | 意味 |
|---|---|
| 0 | kokeWM がストリームを閉じた |
| 1 | 接続失敗またはプロトコル違反 |
| 2 | 使用可能なソケットなし |
| 75（EX_TEMPFAIL） | 未回収の世代が 4 つを超えた、またはワーキングセットが 300 MiB を超えたため再起動を要求 |

75 では接続切断を障害と誤認されないよう、プロセス終了までソケットを保持する。[ADR-026](0026-supervised-instance-end-and-exit.md) の決定 3 に従い、10 分間に 3 回まで失敗に数えない。自発的な終了コード 0 は失敗とする。

### 12. 設定とエラーの通知

セッション起動時に [`app::policy_host`](../../crates/kokewm-core/src/app/policy_host.rs) が `[policy]` の `source` を決める。省略時はインストール版または `host` 指定時に `"policy"`、それ以外は `"none"` になる。`path` はこの選択に影響しない。

`source = "policy"` で設定・状態・キャッシュのディレクトリが揃う場合に限り、`path` を `KOKE_POLICY_SOURCE` に使う。`--config-dir` を指定した場合は `--state-dir` と `--cache-dir` も必要になる。絶対パスはそのまま、相対パスは設定ディレクトリを基準に解決する。空文字列、空白のみの文字列、NUL を含む文字列は設定エラーとする。前後の空白は保持し、`~` や環境変数は展開しない。

`path` 省略時だけ設定ディレクトリの `policy/` に既定のソースを初回コピーする。`path = "policy"` と明記した場合もコピーしない。状態とキャッシュはソースの場所にかかわらず共通で、変更前の `last-good` も復元対象になる。ホストの再起動にはセッション起動時の環境を再利用するため、[読み込み先の変更](../daily-use.md#ポリシーのソースディレクトリ)は次のセッションから反映される。

パスは kokeWM から受け取る。`KOKE_POLICY_SOURCE` `KOKE_POLICY_STATE` `KOKE_POLICY_CACHE` がすべて絶対パスで、状態とキャッシュのディレクトリが利用できる場合にソースをビルドする。それ以外は理由を 1 回ログに出して組み込みで動作する。`KOKE_POLICY_WATCH=0` は起動時のみビルドする。`data/skel/policy/Policy.csproj` は IDE 用であり、ホストは読み込まない。

`KOKE_POLICY_STATUS` に絶対パスを指定すると、組み込みでも `host` `pid` `source` `generation` `policy` `on_trial` `problem` を JSON で出力する。`problem` は null または `{ policy, what, details[] }`。新しい試用開始時に消し、復帰時は理由を残す。非公開ディレクトリに一時ファイルを作成して rename し、書き込めなければ 1 回だけログに出して以降の更新を止める。

デスクトップ通知はデフォルトで無効。`[policy] notify = true` に対応する `KOKE_POLICY_NOTIFY=1` では、状態を管理するホストが `setsid notify-send --app-name=kokeWM "kokeWM: the policy <what>" "<ハッシュ>\n<最初の 3 つの詳細>"` を非同期で起動する。ホスト終了時に通知まで停止しないようセッションを分け、2 秒で打ち切る。起動できなければ 1 回だけログに出し再試行しない。
