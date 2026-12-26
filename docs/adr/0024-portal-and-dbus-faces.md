<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR-024 ポータルと D-Bus インターフェース

2026-11-20 承認（J-8258）。kokeWM は GNOME ポータルが画面共有とスクリーンショットに使う Mutter、GNOME Shell のインターフェースを実装する。アイドル抑止とサスペンドの通知も同じ D-Bus スレッドで扱う。

2026-12-24 に決定 3 の標準システムバスへの接続と、決定 12 のスリープ前後の処理を追加・変更した。同日、決定 13 に ScreenCast と RemoteDesktop の連携を、決定 20 にセッションのロックを追加した。追加分は実機では未確認。

## 背景

ポータルにはウィンドウ一覧、モニタの識別情報、共有対象の選択、PipeWire ストリームが必要になる。[xdp-gnome 50 との通信記録](../research/evidence/m3-x5/README.md) を基に必要なメソッドと型を定義し、コアの状態を参照・変更する処理はメインループに集約する。

## 決定

### 1. D-Bus の処理を専用スレッドに集約する

[`DbusService::start(config, mutter, events)`](../../crates/koke-dbus/src/service.rs) が `koke-dbus` スレッドを 1 つ起動する。`async_io::block_on` で接続、オブジェクトの公開、通知を処理する。公開 API には zbus の型を出さず、スレッドを起動できない場合だけ `DbusError::Thread` を返す。バスへの接続失敗は警告にとどめる。

バスの接続期限は 5 秒、終了処理は 1 秒。サービス破棄後は executor を駆動しない。アプリへの通知には `Fn(DbusEvent) + Send` を使い、calloop との接続はアプリが担当する。

[`CloseOnExecStream`](../../crates/koke-dbus/src/bus_socket.rs) はすべての接続で `recvmsg` に `MSG_CMSG_CLOEXEC` を指定する。子プロセスに logind の inhibitor などの fd が漏れるのを防ぐためだ。1 回の受信は最大 1024 fd。接続待ちキューが満杯なら 10 ms 間隔で期限まで再試行する。

### 2. インターフェースごとにバス名を取得する

ScreenCast、DisplayConfig、Introspect、ServiceChannel、Screenshot、ScreenSaver、PowerManagement、RemoteDesktop、InputCapture、GlobalShortcuts の順に処理する。最後の 3 つは 2026-12-24 に加えた。

RemoteDesktop と InputCapture は [ADR-042](0042-remote-desktop-and-input-capture.md)、kokeWM 自身のポータルバックエンドである GlobalShortcuts は [ADR-037](0037-global-shortcuts-portal.md) による。[`publish`](../../crates/koke-dbus/src/publish.rs) はオブジェクトを先に登録してから `DO_NOT_QUEUE` で名前を要求し、取得直後の呼び出しに備える。

取得失敗や名前の衝突時は該当オブジェクトだけを外して警告し、`DbusEvent::NameLost(name)` を通知する。公開対象がない場合や接続失敗時も、最後に `DbusEvent::Ready` を 1 回送る。

### 3. 公開範囲とバスはアプリが指定する

`config.toml` の `[portal] mutter` は TTY でデフォルト有効、ネストでは無効。アプリが `DBUS_SESSION_BUS_ADDRESS` を明示的に渡し、ライブラリ側で別のバスを探さない。

システムバスも `DBUS_SYSTEM_BUS_ADDRESS` があればその値をそのまま使う。2026-12-24 以降、未設定の場合は実機の seat で動く TTY セッションに限り、標準の `unix:path=/run/dbus/system_bus_socket` を使う。ログインマネージャーはこの変数を設定しないため、以前は実際のセッションで logind に一度も接続していなかった。

接続先は [`portal::system_bus`](../../crates/kokewm-core/src/app/portal.rs) で決める。`tty::run` だけが `Runtime::on_seat` を呼ぶ。ネスト、headless、模擬 seat で動く TTY のテストでは、この変数がなければ接続しない。

`BusAddress::parse` は `unix:path=` 形式のアドレス 1 件だけを受け付ける。`guid` は指定可能で、`%XX` をデコードしたパスは絶対パスに限る。別のトランスポート、`runtime=`、複数候補は受け付けない。

### 4. サービスの起動は公開処理を待つ

`Runtime::start_services` は `[[startup]]`、ポリシーホスト、Xwayland の satellite、入力メソッドの起動を `Ready` または 2 秒のタイムアウトまで保留する。ポータルを公開しない設定なら直ちに起動する。

### 5. メインループへの要求には応答期限を設ける

`MutterBackend: Send + Sync` が `display_state()` や `windows()` などの操作を定義する。`Reply<T>` は容量 1 の `Reply::channel()` または即答用の `Reply::ready` で返す。D-Bus スレッドだけが応答を待つ。

| 操作 | 期限 |
|---|---|
| 通常のアプリへの問い合わせ | `DEFAULT_ANSWER_DEADLINE` の 2 秒 |
| スクリーンショット | 10 秒と応答期限の長い方 |
| ユーザーによる対話的な選択 | 期限なし。呼び出し元の切断を監視 |
| 名前解決や logind などバスへの呼び出し | `DEFAULT_CALL_DEADLINE` の 25 秒。`DbusConfig::with_call_deadline` で変更可能 |

ログイン直後に polkit の起動が遅れても `Inhibit` の応答を待てるよう、バスへの要求には通常のアプリ応答より長い期限を設ける。

### 6. メインループからの変更通知は非同期で送る

`State::link_portal` で渡した `MutterHandle` から、上限なしのチャネルに通知を送る。`add_output`、`remove_output`、`outputs_changed` では `monitors_changed()`、公開ウィンドウ一覧の変更時には `windows_changed()` を呼ぶ。D-Bus スレッドが公開中のインターフェースに対応するシグナルを送る。

### 7. DisplayConfig は読み取り専用にする

`org.gnome.Mutter.DisplayConfig` を `/org/gnome/Mutter/DisplayConfig` に公開する。`GetCurrentState() → (u serial, a((ssss) a(siiddada{sv}) a{sv}) monitors, a(iiduba(ssss)a{sv}) logical_monitors, a{sv} properties)` で現在の出力を返す。

- モニタ ID は `(connector, make, model, serial)`。後ろの 3 項目を EDID から得ることで、再起動や接続先の変更後も restore token を照合できる。
- 各出力につき現在の `WxH@HZ` モードとスケールだけを返し、`is-current` と `is-preferred` を立てる。`display-name` はメーカーとモデル、なければコネクタ名。eDP、LVDS、DSI は `is-builtin` とする。
- 論理モニタには原点、スケール、`wl_output` の transform を設定し、先頭を primary とする。`layout-mode` は 1、`supports-changing-layout-mode` は false。
- `PowerSaveMode` は 0、`PanelOrientationManaged` と `NightLightSupported` は false、`Backlight` は `(0, [])`。`HasExternalMonitor` は外部モニタの有無を返し、応答がなければ false。

出力構成は `DesiredOutputs` で管理する。`ApplyMonitorsConfig` には `org.freedesktop.DBus.Error.NotSupported` を返し、`GetResources`、`ApplyConfiguration`、バックライト、ガンマ、CTM の操作は公開しない。

### 8. zbus のログは debug までに制限する

`key_cap` で trace を抑止する。メッセージ本体にはウィンドウタイトルやトークンが含まれ得るためだ。

### 9. Introspect のウィンドウ一覧はポータルバックエンドに限定する

`org.gnome.Shell.Introspect` を `/org/gnome/Shell/Introspect` に公開する。`GetWindows() → a{ta{sv}}` は `wm::export` と同じ一覧を `ExportId` で返す。`RecordWindow` もこの ID を受け取る。

各項目には `app-id` `title` `client-type` `is-hidden` `has-focus`、枠の論理サイズ `width` `height` を含める。X のウィンドウも satellite 経由なので `client-type` は 0。最小化中やポリシーが非表示にしたものは `is-hidden` とする。`sandboxed-app-id` は security-context のクライアントが空でない ID を申告した場合のみ付ける。変更時は `WindowsChanged()` を送る。

起動時にバックエンドが名前を取得する前でも読めるよう、プロパティは公開する。`AnimationsEnabled` は true、`version` は 3、`ScreenSize` は全出力の論理的な外接矩形のサイズで、応答がなければ `(0, 0)`。`GetRunningApplications` と `RunningApplicationsChanged` は提供しない。

### 10. ServiceChannel の権限をダイアログ表示に絞る

`org.gnome.Mutter.ServiceChannel` の `OpenWaylandServiceConnection(u) → h` はクライアント種別 1 のみを許可し、その他は `InvalidArgs` とする。`UnixStream::pair` の片端を Wayland クライアントとして登録し、他端を返す。`OpenWaylandConnection(a{sv})` は公開しない。

xdp-gnome は名前を取得する前にこの接続を開くため、呼び出し元の名前では制限できない。代わりに接続には `PORTAL_DIALOG` だけを付与する。`ORDINARY` に含まれるキャプチャ、ウィンドウ一覧、data-control、session-lock、仮想キーボード、security-context manager の権限は与えない。

### 11. 画面やウィンドウを公開する操作では所有者を照合する

[`require_portal_backend`](../../crates/koke-dbus/src/caller.rs) が呼び出しごとに `GetNameOwner("org.freedesktop.impl.portal.desktop.gnome")` を問い合わせ、メッセージの送信元と一致するか確認する。対象は `Introspect.GetWindows` `ScreenCast.CreateSession` `RemoteDesktop.CreateSession` `InputCapture.CreateSession` と Shell.Screenshot の操作。作成後のセッションは作成者の unique name に限定する。

GlobalShortcuts だけはフロントエンドの `org.freedesktop.portal.Desktop` の所有者と送信元を照合する（[ADR-037](0037-global-shortcuts-portal.md)）。

### 12. logind とサスペンドを調整する

`[power] logind` は TTY でデフォルト有効、ネストと headless では無効。決定 3 のアドレスを `DbusConfig::with_logind` に渡し、同じスレッドでシステムバスに接続する。アドレスが未設定か無効な場合は警告する。

[`watch_sleep`](../../crates/koke-dbus/src/logind.rs) は `PrepareForSleep` の購読後に `Inhibit("sleep", "kokeWM", 理由, "delay")` を取得する。失敗時も空の `SleepDelay` で通知を続け、復帰後に再取得する。取得のたびに `InhibitDelayMaxUSec` も読み、`SleepDelay::longest` で渡す。読み取れなければ logind のデフォルト値である 5 秒を使う。

`Preparing` の後は 2 段階で待ち、その間は fd を保持する（[`app::sleep`](../../crates/kokewm-core/src/app/sleep.rs)、2026-12-24）。

1. 決定 20 のロックが必要なら、点灯中の全出力にロック画面が表示されるまで待つ。
2. 点灯中の出力を消し、保留中のフリップが完了するまで待つ。`Runtime::settle_sleep` で完了を確認する。

| 上限 | 値 | `InhibitDelayMaxSec` が 5 秒の場合 |
|---|---|---|
| 全体 | logind が待つ時間の 9 割 | 4.5 秒 |
| ロック画面 | 2 秒と全体の半分のうち短い方を消灯用に確保し、残りをロック画面に割り当てる。最長 10 秒 | 2.5 秒 |
| 出力の消灯 | 消灯要求から 2 秒。全体の上限は超えない | 2 秒 |

上限を過ぎたら WARN を残して次へ進む。`Resumed` では残った fd を解放し、スリープのために消したモニターをすべて点灯する。スリープ前から消灯していた出力はそのままにする。

キーを離したときに画面が再点灯しないよう、スリープの準備開始から復帰まで入力による点灯を抑止する。抑止時間の上限は `INPUT_HOLD` で、消灯要求から 10 秒とする。

TTY ではスリープ中に消灯していた出力を点灯し、最初のフレームが表示されてからリンクと CRTC の状態を読み戻す（[`app::wake`](../../crates/kokewm-core/src/app/wake.rs)）。モニターが復帰していなければ、点灯したままスリープした出力と同じく、間隔を 250 ms から倍ずつ延ばして最大 5 回駆動し直す。別の VT を表示している間に復帰したときは読み戻さず、VT に戻ったときに全出力を駆動し直す。

logind が復帰を通知しなくても画面が消えたままにならないよう、次の場合も点灯する。ただし、システムバスが切断された場合を除き、セッションのスリープ準備が完了するのを待っている間は点灯しない。

| きっかけ | 点灯する時期 | 対象 |
|---|---|---|
| logind のシグナルが途切れた（システムバスの切断） | すぐ | スリープ前に消した全出力 |
| TTY がスリープしていた時間を検出した | すぐ | 同上 |
| VT を切り替えて戻った | すぐ | 同上 |
| 入力（`wake_on_input` の値によらない）、出力電源クライアントの点灯要求 | 消灯要求から 10 秒以上経過した後 | 同上 |
| `kokectl output … power on` | すぐ | 指定した出力 |

KMS が点灯を拒否した出力については消灯理由を保持し、次の機会に点灯を再試行する。独自の消灯理由を持たないミラー先も同様に扱う。

消灯した出力は `OutputId` の代わりにコネクターの `HeadId` で記録する。スリープ中のモード変更、ミラーの開始と終了、`outputs.toml` の読み直し、リースの開始と終了では、同じモニターの出力が作り直され、`OutputId` が変わるためだ。

その時点で出力がないコネクターについても点灯指示を保持する。消灯理由はモニターごとに管理しているため、点灯時にはスリープが消灯理由に残っているすべてのモニターからその理由を削除する。取り外したモニターや別のコネクターに移したモニターも、再接続時に点灯する。

次の場合は、上の処理どおりに消灯や点灯ができないことがある。

- `kokectl output … power on` を KMS に拒否された出力は、明示的に消した出力として扱う。再び明示的に点灯を要求するまで点灯しない（J-3613）。
- HDR の切り替え中は消灯要求を拒否するため、モニターが点いたままスリープすることがある。
- スリープ準備の完了を待つ間にスリープ時間を検出しても、その検出結果は準備完了後に再利用できない。logind から復帰通知も届かなければ、入力、VT の往復、`kokectl` のいずれかで点灯する。
- suspend-then-hibernate の途中で短く復帰したときに、画面が点くことがある。

### 13. ScreenCast v4 のセッションを作成者に結び付ける

`org.gnome.Mutter.ScreenCast` の `Version` は 4。`CreateSession(a{sv}) → o` は決定 11 の照合後に `/org/gnome/Mutter/ScreenCast/Session/u<n>` を返す。所有者以外の操作は `AccessDenied` とする。`remote-desktop-session-id` は当初 `NotSupported` としていたが、2026-12-24 からは [ADR-042](0042-remote-desktop-and-input-capture.md) の決定 6 に従って RemoteDesktop のセッションに結び付ける。

`RecordMonitor(s connector, a{sv})` と `RecordWindow(a{sv})` は `/org/gnome/Mutter/ScreenCast/Stream/u<n>` を返す。未知のコネクタや `window-id`、不正な `cursor-mode` は `InvalidArgs`。カーソルの指定は 0 が非表示（デフォルト）、1 が埋め込み、2 がメタデータで、ポータル側の 1、2、4 に対応する。

`Parameters` はモニタなら論理座標の `position` と `size`、および `output-name` `mapping-id`（ADR-042）を含む。ウィンドウなら記録要求時の `share_width` と `share_height` を `size` に使う。`[capture] window_decoration = "frame"` では装飾込み、`"none"` ではウィンドウのジオメトリに従う。後のバッファ交渉で値を更新しない。

`Start()` はストリーム登録後に 1 回だけ許可する。各 `start_cast` の応答を待ち、`PipeWireStreamAdded(u)` を送ってから戻る。1 件でも失敗した場合は、タイムアウト後に開始する可能性のあるものにも `stop_cast` を送り、セッションを閉じる。

`Stop()` に応答したとき、`cast_closed(id)` を受け取ったとき、または所有者が切断したときに残りのキャストを停止し、`Closed()` を送ってオブジェクトを削除する。`RecordArea`、`RecordVirtual`、ストリーム単位の `Start` と `Stop` は公開しない。

### 14. PipeWire の接続先を限定する

`PIPEWIRE_REMOTE` には絶対パスだけを許可する。未設定時は TTY に限り `$XDG_RUNTIME_DIR/pipewire-0` を使う。接続先がなければ ScreenCast は公開しない。初回のキャスト時に接続し、メインループで fd を監視する。切断時は全キャストを終了し、次回の要求で再接続する。

### 15. Shell.Screenshot の操作とエラー

`org.gnome.Shell.Screenshot` を `/org/gnome/Shell/Screenshot` に公開する。通常の撮影は成功時に `(true, path)`、撮影や保存の失敗時には `Failed` を返す。失敗を空の URI を伴う成功としてクライアントへ伝えないためだ。

| メソッド | 対象・操作 |
|---|---|
| `Screenshot` | 全出力。カーソルの有無を指定可能 |
| `ScreenshotWindow` | フォーカス中のウィンドウ。`include_frame` と `include_cursor` を指定可能 |
| `ScreenshotArea` | 論理座標の領域。幅と高さは 1 以上。カーソルなし |
| `FlashArea` | 何も描画せず成功。通常撮影の `flash` も無視する |
| `InteractiveScreenshot` | Enter で選択範囲、未選択ならデスクトップ全体。クリックでウィンドウの枠か背景の出力を撮影。成功時に `(true, uri)`、キャンセル時は `(false, "")` |
| `SelectArea` | ドラッグ終了時に論理座標の `(x, y, w, h)` を返す |
| `PickColor` | クリック位置の物理画素から SDR の RGB コード値を 255 で割って返す。HDR では画面キャプチャと同じクリップまたはトーンマップを適用 |

対話的な選択は同時に 1 件だけ受け付ける。左ボタンを押して 3 論理 px を超えて移動したらドラッグとし、選択後は角のハンドルで調整できる。前面のレイヤーをクリックした場合は画面を選ぶ（J-4872）。右クリックはドラッグ中もキャンセルする。暗幕、枠、サイズ表示はスキャンアウトだけに描く。

色選択時は暗幕を表示せず、ポインタ周辺の 9×9 画素を拡大する。左クリック後は拡大鏡を消し、カーソルを除いて読み戻す（J-4738）。終了時とデバイスロスト時は直ちに読み戻し用リソースを解放し、旧デバイスへの参照を残さない（J-4849–J-4851）。

呼び出し元の切断は `NameOwnerChanged` で検知する。選択領域に関係する出力か最後の出力が消えたら `OutputGone` とする。キャンセルには上記の例外を除き `org.gtk.GDBus.UnmappedGError.Quark._g_2dio_2derror_2dquark.Code19`、競合には同じ形式の `Code26` を使う。未対応の操作は `NotSupported`。

### 16. 撮影とファイル保存を分ける

出力ごとに `CaptureDest::Host` を使って読み戻し、撮影ごとのスレッドで RGBA PNG を保存する。対象は全出力の外接矩形でクリップし、出力と重ならない要求は拒否する。出力のない領域は透明。関連する出力のうち制限を満たす最大のスケールを選び、他の出力は線形補間で拡大する（J-4869）。

確保前に各辺 16,384、64 Mi 画素、読み戻しと画像の合計 512 MiB の上限を確認する。いずれのスケールでも収まらない場合は `Failed` とする。

ディレクトリを含まないファイル名だけを受け付け、末尾の `.png` は省略できる。拡張子を除いた名前が空文字、`.`、`..` のいずれかである場合や、`/` を含む場合は `InvalidArgs`。`user-dirs.dirs` の `XDG_PICTURES_DIR` が既存ディレクトリならそこへ、なければ `$HOME` へ保存する。`O_CREAT | O_EXCL | O_NOFOLLOW`、モード 0600 で `NAME.png` から `NAME-10000.png` まで順に試し、書き込みに失敗したファイルは削除する。

`ScreenshotWindow` とクリック選択は、画面から切り出すので重なったウィンドウや影も映る。`kokectl` のウィンドウ撮影では対象とポップアップだけを透明な背景に描く。形状の影は `--no-shadow` で省略できるが、文字の影は残す。ガラスは tint のみで、シェーダによる塗りは省略する（J-12363）。CSD、全画面、色変換が必要なウィンドウには装飾を加えない。

`--id` は非表示や最小化中のウィンドウにも使える。ロック中は新規要求を拒否する。ロック前に読み戻した画像は、受け取りまで最長 30 秒間は同一 UID で読める。撮影中はインジケータを表示する（J-12398–J-12401）。

### 17. アイドル抑止を一元管理する

`org.freedesktop.ScreenSaver` を `/org/freedesktop/ScreenSaver` と `/ScreenSaver` に公開する。`org.freedesktop.PowerManagement` は `/org/freedesktop/PowerManagement/Inhibit` に `org.freedesktop.PowerManagement.Inhibit` を公開する。後者のインターフェース名を別途バス名として取得しない（J-10314）。

両者は [`IdleHolds`](../../crates/koke-dbus/src/mutter/idle_holds.rs) を共有する。`Inhibit` が発行する cookie は全体で一意とし、取得した接続が同じインターフェースでのみ `UnInhibit` できる（J-10328）。違反時は `InvalidArgs`。`HasInhibit` と `HasInhibitChanged` は両方の合計を反映し、`MutterBackend::idle_holds(usize)` がコンポジタに件数を通知する。

- cookie は 1 接続 64 個、合計 4096 個まで。監視する接続も 4096 件までとし、超過時は状態を変えず `LimitsExceeded` で拒否する。
- 初回の発行前に `NameOwnerChanged` の `AddMatch`、`NameHasOwner` の順で監視を確立する。失敗や切断時は `Failed` を返して同一接続の cookie も解放する。並行して成功した cookie がこの時点で無効になる場合がある。
- cookie が 0 になっても接続の監視は続ける。切断時にその接続の全件、セッションバス終了時には全接続の全件を解放する。
- INFO は取得・解放時の `face` `cookie` `sender` `holds`、切断時の `sender` `faces` `released` `holds` に限る。申告された application と reason は DEBUG で各 128 バイトまで、文字境界で切り詰める。

### 18. ポータルダイアログを親子グループごと前面に保つ

`PORTAL_DIALOG` のクライアントには `ClientFacts::above` を設定する。`Stack::regroup` は該当ウィンドウを含む親子グループを他のグループより前に置く。同じ優先度のグループ内では最前面のメンバーの順序を維持する。ポリシー契約にダイアログ専用の属性は追加しない（J-421）。

### 19. セッション開始時にポータルの環境を更新する

[設定例](../../data/kokewm-portals.conf) は `default=kde`、ScreenCast と Screenshot は `gnome`、Inhibit は `gtk`（J-12540）、GlobalShortcuts は `kokewm` とする。RemoteDesktop、Clipboard、InputCapture も `gnome` とする（ADR-042）。GNOME の AccessDialog は GNOME Shell に依存するので Access は KDE に任せる。`Inhibit=none` はポータル自体を無効にする設定で、アプリ側のフォールバックは保証しない。

`[session] import_environment` を有効にした TTY セッションでは次の順で処理する。ネストと headless では環境をインポートしない。

1. `XDG_SESSION_TYPE=wayland` を含む環境をインポートする。`systemd-run` の一時ユニットで `graphical-session.target` を維持し、`graphical-session-pre.target` も `Wants=` で起動する。ユーザーの関連サービスも起動する。各コマンドの期限は 5 秒。失敗は警告し、インポートした環境は維持する。
2. `Ready` の後、監視対象サービスの起動前に `systemctl --user --no-block stop xdg-desktop-portal-gnome.service xdg-desktop-portal.service` を実行する。次の要求で両者が新しい環境を使って起動する。バックエンドだけ再起動すると ScreenCast のプロパティが再取得されず、`SelectSources` が失敗するためだ。
3. 終了時は `systemctl --user --no-block stop` で一時ユニットを停止してから環境を復元する。restore token は `$XDG_DATA_HOME/flatpak/db/screencast` に残る。

一時ユニットでは `--hold-graphical-session <pid> <start>` を実行する。`kokewm-hold` は pidfd を開いて `/proc/<pid>/stat` の第 22 フィールドで開始時刻を照合する。一致した場合だけ pidfd で終了を待ち、PID 再利用時やゾンビ状態で待ち続けない（J-8341–J-8344、J-8348）。終了コードは正常時 0、監視失敗 1、引数エラー 2。実行ファイルのパスをそのまま渡すため systemd 254 以降の `--expand-environment=no` を使う。

### 20. セッションのロックは外部のプログラムに任せる

2026-12-24 追加。kokeWM はロック画面を持たず、必要に応じて `[lock] command` で指定した ext-session-lock-v1 クライアントを起動する（[`app::locker`](../../crates/kokewm-core/src/app/locker.rs)）。`command` のデフォルトは未設定で、その場合は何も起動しない。

| きっかけ | 条件 |
|---|---|
| logind の `Session.Lock` シグナル | `[power] logind` が有効 |
| スリープ前 | 上に加えて `before_sleep = true`（デフォルト） |
| 無操作 | `after` が 1 秒以上。デフォルトの 0 では無効。DPMS と同じ無操作時間と抑止要求、`disable_on_fullscreen` に従う |

- ロッククライアントがセッションを保持している間は起動しない。起動したプログラムがまだロックしていない場合も、10 秒間は次を起動しない。ロックせずに終了するか 10 秒過ぎたら WARN を残し、次のきっかけで起動し直す。別のプロセスで動作を続けるプログラムもあるため、起動から 1 秒間は終了しても失敗とみなさない。
- スリープ前にロック画面を待っている間は、プログラムやロッククライアントが異常終了しても再起動する。起動のきっかけにかかわらず、起動間隔は 1 秒以上空ける。
- ロッククライアントが解除せずに終了すると、セッションはロックされたまま操作できなくなる。この場合は次のきっかけで新たにロッククライアントを起動する。
- `Session.Unlock` シグナルは INFO レベルでログに記録するだけで、ロックを解除しない。解除できるのは認証を済ませたロッククライアントだけとする。
- `SetLockedHint` には実際の状態を渡す。ロックの完了を通知してから解除されるまでが `true` で、クライアントが終了してもロックが続いていればこの値を維持する。ロック画面の準備中は前の値を変えない。`command` がなくても、`Mod+Shift+Escape` などで起動したクライアントの状態を渡す。
- セッションは `Manager.GetSession("auto")` で特定する。[`watch_lock`](../../crates/koke-dbus/src/logind/session.rs) はスリープの監視と独立しており、片方の失敗はもう片方に影響しない。
- ネストでは `logind = true` でも `Lock` シグナルと `LockedHint` を扱わない。どちらも外側のログインセッションのもので、ネストの状態で書き換えてはならない。headless ではテスト用に `logind = true` とバスのアドレスの両方を明示した場合だけ扱う。スリープ前と無操作時のロックは、設定があればどちらのモードでもその kokeWM 内で動作する。
- 起動時に logind からセッションを取得できなければ、そのセッションの間は `Lock` シグナルと `LockedHint` を扱わない。
- logind が再起動した場合は、次にロック状態が変わるまで `LockedHint` を再通知しない。

採用しなかった案:

| 判断 | 採用しなかった案と理由 |
|---|---|
| 標準アドレスは seat 上の TTY だけ | `kokewm-session.sh` で変数を設定する案は、起動するアプリにも変数が渡り、スクリプトを通らない起動には効かない。全モードで標準アドレスを使うと、テストが実機の logind に接続してしまう。 |
| ロックが間に合わなければそのままスリープする | fd を保持し続けても logind が `InhibitDelayMaxSec` で待機を打ち切るため、消灯する時間を失うだけになる。kokeWM 自身が画面を覆うと、ロックを解除できるクライアントがなく操作不能になる。 |
| 上限を logind の値から決める | 固定値では `InhibitDelayMaxSec` を短くした環境で間に合わず、長くした環境で遅いロック画面を待てない。 |
| `before_sleep` のデフォルトは `true` | `false` にすると、`command` だけを設定した人がスリープ前もロックされると誤解しやすい。`command` がなければ動作は変わらない。 |
| ロック要求時のプログラムは 1 つ | 要求のたびに起動すると、最初のプログラムがロックする前に要求が続いた場合に、同じプログラムが複数起動する。最初にロックしたもの以外は `finished` を受け取って終了する。 |
| `Unlock` を無視する | 認証なしで解除すると、同じユーザーの任意のプログラムがロックを解除できてしまう。ext-session-lock-v1 もクライアント以外による解除を想定していない。 |
| スリープ後の点灯は logind の通知を待たない（決定 12） | 通知だけに頼ると、スリープ中に logind が異常終了した場合に点灯する手段がなくなる。`ExplicitOn` でスリープの消灯も常に解除する案は、スリープの準備中に出力電源クライアントが点け直せてしまう。 |
| スリープ時に消灯した出力は `HeadId` で記録する（決定 12） | `OutputId` を引き継ぐには、出力を作り直すすべての箇所で処理が必要になり、漏れると画面が消えたままになる。復帰時に全モニターを点灯すると、スリープ前から消灯していたモニターまで点灯する。 |
| スリープ後の読み戻しは最初のフリップの後（決定 12） | 点灯直後に読み戻すと、リンク確立前の値を取得してしまう。駆動し直してから読み戻すと、復帰のたびに同じ画面を 2 回描く。 |
| 無操作時のロックは消灯後や別の VT でも動作する | 消灯時に計測を止めると、`dpms_timeout` より長い `after` が効かなくなる。 |
