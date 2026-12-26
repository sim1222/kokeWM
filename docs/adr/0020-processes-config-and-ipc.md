<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR-020 プロセス管理、設定、IPC

一部置き換え済み。決定 1 は [ADR-026](0026-supervised-instance-end-and-exit.md) を参照。決定 13〜16 は 2026-12-24 に追加した。実機のセッションと実際の C# ポリシーでは未確認。

子プロセスの状態を監視し、起動時に必要な権限を割り当てる。ローカル IPC は接続元の UID を確認し、同じユーザーからの要求だけを受け付ける。

## 背景

セッションでは IME、Xwayland、ポリシーホストなどを起動する。子プロセスごとに必要な権限や再起動の条件が異なる。さらに、同じユーザーが複数のコンポジタを起動していても、設定変更や IPC は意図したセッションに届く必要がある。

## 決定

### プロセスと権限

1. `Supervisor` が起動と再起動の時期を決め、`Services` が実行する。監視対象の終了判定とセッション終了時の処理は [ADR-026](0026-supervised-instance-end-and-exit.md) に従う。
2. `ClientCaps` で接続ごとに利用できる Wayland グローバルを制限する。IME 専用の接続に `INPUT_METHOD` と `VIRTUAL_KEYBOARD` を付与する。ポータルのダイアログには `PORTAL_DIALOG` だけを付与する。サンドボックスと通常接続の違いは [ADR-024](0024-portal-and-dbus-faces.md) を参照。
3. 子プロセスは専用のプロセスグループで起動する。通常のアプリは `WAYLAND_DISPLAY` で接続する。権限を指定する場合は socketpair の片端を fd 3 に置き、`WAYLAND_SOCKET=3` で渡す。ポリシーホストの専用チャネルは Wayland 接続と分ける。kokeWM が引き上げたファイル記述子数の上限は、子プロセスでは元に戻す。
4. X11 用のソケットは起動時に確保し、接続を受けてから `xwayland-satellite` を起動する。使用中の番号は避け、終了時には自分で作成したソケットとロックファイルだけを削除する。起動できない場合は接続をすぐに閉じ、X11 の応答を同期的に待つ IME が止まるのを防ぐ。
5. `[session] import_environment` を指定するとその値を優先する。未指定時は TTY と GDM から起動した独立セッションで systemd と D-Bus に環境を渡す。ネストと headless ではホスト側の環境を変更しない。

### 設定ファイル

6. `config.toml` はファイル全体を読み、各項目の値と組み合わせを検証してから適用する。スキャンアウト、カーソル、キャプチャの表示方法もここで指定する。
7. 再読み込み時に検証に失敗した場合は、直前の有効な設定を維持する。ファイル変更の監視では短時間に続く更新をまとめ、シンボリックリンク経由の変更にも対応する。
8. モニターごとのプロファイルは `outputs.toml` に保存する。コマンドラインで指定した一時設定や外部ツールからの出力変更は自動保存しない。[ADR-019](0019-outputs-hotplug-and-frame-clock.md) に優先順位を示す。

### IPC とログ

9. `koke-ipc` は UNIX ソケットで JSON Lines を送受信する。`XDG_RUNTIME_DIR` が絶対パスでなければソケットを作らない。`SO_PEERCRED` で接続元の UID を確認し、異なる場合は接続を閉じる。1 行のサイズと未送信の応答サイズはそれぞれ 1 MiB まで。イベントループを占有しないよう、1 回に受け付ける接続は 16 件、接続ごとの処理は 32 要求、読み取りは 64 KiB までとする。
10. `kokectl` は通常、コマンドごとに 1 件の要求を送る。`kokectl events` はイベントを購読する。`kokectl screenshot window` は受付時にチケットを受け取り、保存状況を問い合わせる。画像をコピーする前に一時ディレクトリの権限を確認し、ファイル名が `<ticket>.png` と一致するか確かめる。
11. 入力内容、keysym、keycode はログに出さない。`smithay::input::keyboard` のログは、セッション全体で trace を有効にしていても debug までに制限する。
12. セキュリティコンテキストやシェルの権限は、各プロトコルで接続の種類に応じて制御する。[ADR-030](0030-shell-protocols.md) にシェルの権限をまとめた。

### `kokectl` からのウィンドウ操作と終了

13. 操作対象のウィンドウは `WindowSelector` で指定する。JSON では識別子か文字列 `focused` を使う。`focused` は `activated` と同じくウィンドウマネージャのフォーカスを指す。ランチャーやログアウトメニューがキーボードフォーカスを持っていても、直前のウィンドウを指定できる。

    `toplevel` `workspace` `session` `outputs` に `--json` を付けると、kokeWM の応答を 1 行の JSON でそのまま出力する。失敗時は標準出力に何も出さず、標準エラーに理由をテキストで出力する。終了コードはオプションを付けない場合と同じ。

    `toplevel list` の応答にはフレームの位置とサイズ、ワークスペースの ID を加えた。テキスト形式の出力は変えていない。これらの情報は購読イベントには含めず、ウィンドウを動かしてもイベントは増えない。
14. 最大化、最小化、全画面の変更は `State::taskbar_request` を通し、タスクバーと同じ `Request::Toplevel` としてポリシーに判断を求める。`toggle` の切り替え先は要求を受けた時点の状態から kokeWM が決める。状態が変わらなければポリシーに問い合わせない。ロック中の扱いもタスクバーと同じで、最小化の復元は解除まで待つ。
15. 移動、サイズ変更、別のワークスペースへの移動に当たる要求はタスクバーにもポリシーの契約にもない。[`app::policy::window_requests`](../../crates/kokewm-core/src/app/policy/window_requests.rs) がユーザーのドラッグと同じ扱いで実行し、結果を `WindowChanged{INTERACTIVE}` で伝える。ポリシーは通知を受けてウィンドウを再配置できる。
    - 位置とサイズはポリシーの `Place` と同じ `koke_policy::check` で補正する。サイズはさらに、全出力を囲む矩形の大きさとクライアントの最小・最大サイズの範囲内に収める。装飾より小さいサイズを指定されても、クライアントには 1 px 以上を要求する。0 を指定するとクライアントがサイズを選ぶことになるためだ。移動だけではフォーカスも重なり順も変えない。
    - 別の出力に移ったウィンドウは、その出力が表示中のワークスペースに入る。移動先の出力はアプリが実際に採用したサイズで判定する。ドラッグ後のドロップと同じ `wm::Arrival` の仕組みを使う。サイズの確定を待つ間にワークスペースが切り替わっても、移動完了時に表示中のワークスペースに入る。
    - 同じ出力の別のワークスペースに送るときは、Expo でのドラッグと同じ `send_applied` を使う。親子のウィンドウも一緒に移動し、表示中のワークスペースは切り替えない。
    - 別の出力に送るときは、出力の左上からの距離を保って使用可能領域に収める。スナップ中のウィンドウは元のサイズに戻して送る。最大化中や全画面表示中のウィンドウは送り先いっぱいに広げ、元のサイズに戻すときの位置も送り先に移す。通常サイズのウィンドウが送り先に収まらず別の出力にかかる場合は拒否する。
    - 送ったウィンドウのワークスペースは、実際のサイズで送り先に移った時点で変更する。サイズの変更を待つ親と待たないダイアログを一緒に送っても、どちらも途中で隠れない。アプリの応答が 100 ms を超えると位置だけが先に変わる。変更前のサイズでウィンドウがまだ元の出力に大きく重なる場合は、アプリがサイズを確定するまでワークスペースを変更しない。その間も `wm::Arrival::Sent` で表示とフォーカスを維持する。
    - 送り先で表示していないワークスペースに入ったウィンドウがフォーカスを持っていれば、フォーカスは元の出力で最前面にあるウィンドウに移る。
    - ほかに点灯中の出力があれば、消灯中の出力への移動は `move --output` でも `send` でも拒否する。
    - サイズの変更を待っているウィンドウは、移動先の位置にあるものとして次の要求を処理する。`resize` の直後に `send` を続けても、サイズと位置の両方が残る。直後に最大化や全画面にすれば移動先の出力いっぱいに広がり、解除すると要求した位置とサイズに戻る。100 ms を過ぎても、アプリがまだ要求されたサイズを反映していなければ、そのサイズを起点にする。
    - ロック中、ユーザーがドラッグ中、最大化中や全画面中の移動とサイズ変更は `refused` を返す。
    - `resize` でウィンドウの大半が隣の出力に移り、アプリの応答が 100 ms を超えた場合、kokeWM はウィンドウを元のワークスペースに残す。標準のポリシーはサイズの通知を受けて、移った先で表示中のワークスペースにすぐ入れ直す。出力をまたいだウィンドウを追わないポリシーでは、`toplevel activate` かタスクバーで選ぶまで隠れる。ユーザーが端をドラッグしたときと同じ挙動。
    - 状態の変更要求には、ポリシーに問い合わせた時点で応答を返す。変更の完了は通知しない。
16. `kokectl session exit` は、終了に割り当てたキーを 2 回押したときと同じ `request_exit` を呼ぶ。確認はしない。ロック中はキー操作と同じく終了しない。応答を返してからイベントループを止める。

これらの要求は `koke-ipc` だけにあり、エージェント用ソケットの `op` には加えない。

## 検討した代替案と結果

- 最大化や全画面のウィンドウを自動で通常サイズに戻してから動かす案は見送った。状態の変更にはポリシーの判断が必要で、拒否や応答の遅れで移動だけが残ることがある。移動を拒否し、最大化や全画面表示を解除するコマンドを示す。
- 移動やワークスペースの変更をポリシーに問い合わせるには、契約に新しい要求を追加する必要がある。問い合わせずに結果を通知する Expo のドラッグに合わせた。
- エージェントが操作中のウィンドウも `kokectl` で動かせる。タスクバーとポリシーのコマンドも止めていない。エージェントの操作中に抑止するのは、ユーザーのポインタとキーボードの入力だけとする。
- `kokectl agent offer` と `agent open` の `--window` は識別子だけを受け付ける。許可を待つ間にフォーカスが変わると、別のウィンドウを渡しかねない。
- `kokectl` が一覧を読んでから `toggle` の切り替え先を決める案は、2 回の要求の間に状態が変わりうるため見送った。
- 起動したアプリを 1 つずつ systemd の scope に入れる案は、2026-12-24 にユーザーが不要と判断した。アプリごとにメモリの上限を設定でき、ポータルもアプリの ID を判別できるようになる。一方、ログアウトしてもアプリが自動では終了しなくなり、kokeWM が scope を 1 つずつ止める必要がある。グローバルショートカットへの影響は [ADR-037](0037-global-shortcuts-portal.md) の「結果」に書いた。

ラッパーから複数のアプリを起動すると、継承した `WAYLAND_SOCKET` を共有してしまう。このため、専用接続は起動対象を特定できるサービスに限った。IPC の UID チェックは同じユーザーのプロセス同士を隔離しない。スクリーンショットを含む IPC はこの範囲で利用できる。

## 参照

- [接続ごとの権限](../../crates/kokewm-core/src/app/client/caps.rs)
- [IPC の接続管理](../../crates/kokewm-core/src/app/ipc.rs)
- [日常の操作と設定](../daily-use.md)

## システム全体へのインストール

[パッケージの設計](../design/system-install-plan.md)に従い、AUR 版は `/usr` 以下に配置する。開発版との併用や移行の手順は[利用ガイド](../daily-use.md#パッケージと並べる)を参照。

1. **配置** — 計画 1 章の 6、7、10 に従い、パッケージには次のファイルを含める。
   - `/usr/bin/kokewm` `/usr/bin/kokectl` `/usr/bin/kokewm-session`。最後のファイルは `scripts/kokewm-session.sh` そのものを通常のファイルとして配置する。
   - `/usr/share/kokewm/skel` と `/usr/lib/kokewm/policy`。後者には `Koke.Policy.Launcher` と `BUILD` を配置する。
   - `/usr/share/wayland-sessions/kokewm.desktop`
   - `/usr/share/xdg-desktop-portal/kokewm-portals.conf` と [ADR-037](0037-global-shortcuts-portal.md) の `/usr/share/xdg-desktop-portal/portals/kokewm.portal`
   - kokectl の man ページと bash、zsh、fish 用の補完
   - `/usr/share/licenses/<パッケージ名>/` のライセンス表示。2026-12-08 時点では `third_party/` にコピーした Smithay、drm-ffi、wayland-backend のライセンス本文を配置した。2026-12-12 からは下の 10 で説明する notices bundle を配置する。
   - kokewm は `KOKEWM_DATADIR=/usr/share/kokewm` と `KOKEWM_LIBDIR=/usr/lib/kokewm` を埋めてビルドする(Z10 の 2 の組み込みの置き場。引数なしの `kokewm` も skel とポリシーのホストを見つける)。開発のビルドと試験はこれを埋めない(`option_env!` を読むのは `crates/kokewm/src/main.rs` だけ)。
   - 起動役は今までの `ROOT`(自分の `bin/` の上の dir)の決め方のまま `ROOT=/usr` になり、`--data-dir /usr/share/kokewm --lib-dir /usr/lib/kokewm` を渡す(計画 2.4)。版の行のビルド ID は `ROOT/lib/kokewm/policy/BUILD` から読む(開発版の揃った版もパッケージも持つ。前は開発版にだけある `ROOT/BUILD`)。`ROOT/bin` を `PATH` の先頭に足すのは、それがまだ `PATH` の要素でないときだけ(`:$PATH:` が `:$ROOT/bin:` か `:$ROOT/bin/:` を含むかを文字列で比べる)。パッケージの `/usr/bin` はふつうもう `PATH` にあるので、ユーザーの `~/.local/bin` などの順を崩さない。
   - 版ごとの dir は作らない(1 章の 9)。pacman の更新は走っているセッションの下でファイルを置き換える。ポリシーのホストが起き直すと新しい DLL が古い kokewm と組むが、契約は両方が話す一番高い段を選ぶか断る(`koke-policy` の `PROTOCOL_VERSIONS`)。文書は更新の後にログインし直すことを言う(`docs/daily-use.md` の「パッケージと並べる」)。
   - ユーザーごとの設定、状態、キャッシュは開発版とパッケージで共有のまま(1 章の 3)。どちらのセッションも同じ `config.toml` を読む(片方の版だけが知る鍵は、もう片方がファイルを丸ごと断る: 上の追記「M8 の普段使いの画面共有のポリシーのカーソル」の 2 と同じ規則)。portal の設定も、同じ `XDG_CURRENT_DESKTOP=kokeWM` で同じ `kokewm-portals.conf` を読む。
2. **`scripts/system-install.sh` の 3 つの段**(計画 2.2、2.3): パッケージを作る人のための入口で、PKGBUILD の `prepare()`、`build()`、`package()` が `fetch`、`KOKEWM_BUILD_ID=$pkgver-$pkgrel … build`、`install "$pkgdir" "$pkgname"` と呼ぶ。prefix は `/usr` に固定。どの段も git を読まない。
   - `fetch`(ネットあり): `cargo fetch --locked` と `scripts/stage.sh` の新しい `stage_restore`(subshell の中で、呼び手のフィードの変数を落とし(`policy_host_drop_nuget_feeds`)、`dotnet restore <Launcher> --configfile policy/nuget.config --locked-mode --disable-build-servers -p:NuGetAudit=false`)。Launcher を取るのは、既定の `Koke.Policy.Default` のロックが Google.Protobuf だけで、Compiler の Roslyn が抜けるため。`NuGetAudit=false` は、出した後に公開された脆弱性の知らせ(NU1901–NU1904)が `TreatWarningsAsErrors` で誤りになり、そのタグのビルドが落ちるのを避けるため。`stage.sh` と `policy-host.sh` の main は変えない。
   - `build`(ネットなし): 始めに `target/system/BUILD` を消し、`env -u RUSTC_WRAPPER -u CARGO_BUILD_RUSTC_WRAPPER -u RUSTC_WORKSPACE_WRAPPER -u CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER CARGO_TARGET_DIR=target/system/cargo KOKEWM_BUILD_ID=… KOKEWM_DATADIR=… KOKEWM_LIBDIR=… cargo build --frozen --profile session --target x86_64-unknown-linux-gnu -p kokewm -p kokectl`(target の dir と三つ組を固定し、呼び手の `CARGO_TARGET_DIR`、`CARGO_BUILD_TARGET` や cargo の設定の古いバイナリを詰めない。三つ組は notices bundle(10)の `cargo tree --target` と同じ。cargo の設定ファイルの `build.rustc-wrapper` と `build.rustc-workspace-wrapper` は外さない)、`stage_tree target/system/stage ID`(後の restore は空のフィードからで、同じ `NUGET_PACKAGES` のグローバルの包みの dir に全部を見つける)、段のホストの `BUILD` とバイナリが ID を持つことの確かめ(`install-session.sh` と同じ。kokewm と kokectl があることも)、最後に `target/system/BUILD`。
   - `fetch` と `build` は自分を `capped.sh --mem 16G --timeout 2h` の下で起こし直し(インストーラのビルドと同じ)、`WAYLAND_*`、`DISPLAY`、`DBUS_SESSION_BUS_ADDRESS` を外し、`TMPDIR=target/tmp`。`NUGET_PACKAGES` と `DOTNET_CLI_HOME` は、未設定か空なら木の `target/system/nuget` と `target/system/dotnet-home`(2 つの段が PKGBUILD の export なしに同じ場所を使い、`makepkg -e` や `--noprepare` でもユーザーの cache を黙って使わない)。
   - `install DESTDIR [LICENSE_NAME]`: cargo も dotnet も `capped.sh` も呼ばない。`DESTDIR` のなしと相対は与えた引数で、`/` になるもの(`//`、`/.`、`/tmp/..`、`/` への symlink)は `realpath -m` の後で断る(終了コード 2。EUID 0 の fakeroot は断らない)。`LICENSE_NAME`(既定 `kokewm`)はパッケージの名の形 `[A-Za-z0-9@_+][A-Za-z0-9@._+-]*` だけ(2)。`DESTDIR` は新しいものだけ(`DESTDIR/usr` があれば、symlink も、何も書く前に 2。makepkg の `$pkgdir` のように)。`target/system/BUILD` がないか段とバイナリの ID と合わなければ 1。写すものが全部あることと、bundle と段の木がファイルと dir だけなことを書く前に確かめ、`umask 022` の上で各々に `install -m` で、`DESTDIR/usr` の下にだけ書く(dir 755、ファイル 644、プログラム 755。段の木のファイルは 644、実行できるものは 755)。
   - 2026-12-12 の見直しの直し(Codex のコードの見直しの指摘 1–5 と 16 を確かめた後。計画 11 章): `DESTDIR/usr` やその下の symlink を辿って `DESTDIR` の外に書けた(makepkg の空の `$pkgdir` では起きない)ので、新しい `DESTDIR` に限った。この 1 つの確かめで、前のインストールのファイルが残ることも閉じる。段の skel と policy の symlink は空の dir か辿った中身になって入ったので、bundle と同じく断る。検査と写しの `find` と GDM の項目の `sed` が落ちても 0 で終わりえたので、検査の `find` は代入で受け、木の一覧は先に受けて `wait` で確かめ、項目は書く前に変数に埋める(どれも 1)。呼び手の `CARGO_BUILD_TARGET` や cargo の設定の `build.target` で、ビルドが bundle と別の三つ組になり、前のビルドが残した `target/system/cargo/session/` のバイナリが入りえたので、`--target` で bundle の三つ組に固定し、三つ組の dir から読む。kokeWM の CLI に `--print-build-id` は足さない(ID を部分の文字列で探すのは `install-session.sh` と同じ形のまま)。
3. **ビルド ID は環境から**(計画 1 章の 8): `.git` のない木(GitHub のタグのアーカイブ)では木からビルド ID を作れないので、`build` は `KOKEWM_BUILD_ID` を受ける(PKGBUILD は `$pkgver-$pkgrel`)。形は kokewm が受けるものと同じ(`app::trial::records`: 1–128 バイトの、空白のない印字できる ASCII。`LC_ALL=C` の `[[:graph:]]` で比べる)で、なし、空、ほかは 2。上限の下で起こし直す前に確かめる。ID は kokewm(上の追記「M4 の波 2 の G7 と G8」の 3)と段のホストの `BUILD` に入り、`install` は `target/system/BUILD` と両方が合うときだけ入れる。`stage_tree DIR ID` と `policy_host_publish DIR ID` は ID を引数で受け、git を使わないので、確かめた ID でそのまま呼ぶ。
4. **開発版の項目の移し**(計画 1 章の 1、2.5): パッケージが `/usr/share/wayland-sessions/kokewm.desktop`(一覧の名「kokeWM」)を持ち、開発版の項目は `/usr/local/share/wayland-sessions/kokewm-dev.desktop`(「kokeWM (dev)」)に移した。GDM は `XDG_DATA_DIRS` の既定 `/usr/local/share:/usr/share` から読む(この機械の `gdm.service` は変えていない)。
   - 雛形 `data/session/kokewm.desktop.in` は 2 つのインストーラが分け合い、`@NAME@`、`@COMMENT@`、`@LAUNCHER@` をそれぞれが sed で埋める。印は鍵の行に 1 回ずつで、注の行はどちらのインストーラも、`~/.local` も `current/bin` も名指さない(sed は注の行も写すため)。`TryExec` はどちらも書かない。
   - `install-session.sh` の sudo の行は `sudo install -D -m 644 <接頭辞の写し> /usr/local/share/wayland-sessions/kokewm-dev.desktop`(Arch は `/usr/local/share/wayland-sessions` を作らない)。前の場所に移る前のこの接頭辞の項目があれば(`old_dev_entry`: 最初の Exec の行の最後の語が `PREFIX/current/bin/kokewm-session`。`env VK_DRIVER_FILES=…` で包んだものも)、その `sudo rm --` を install の行の前に出す(`gdm_step OLD NEW`。install と dry run が同じものを呼ぶ)。パッケージの項目には rm の行を出さない。前の場所のファイルをパッケージが持つとき(`pacman -Qqo` が名を答える。パッケージを入れた後に古い手順で上書きしたもの)も rm の行を出さず、パッケージを入れ直すように言う(2026-12-08 の見直しの指摘。消すとパッケージのファイルがなくなる)。
   - 移す順(文書): 新しい `install-session.sh` を回す → その rm と install の行を打つ → `makepkg -si`(`--overwrite` は使わない) → GDM で一度「kokeWM (dev)」を選ぶ。パッケージを入れた後に、この改めより前のチェックアウトのインストーラが出す sudo の行は打たない(パッケージの項目を上書きする)。
5. **`!strip` と `!debug`**(計画 1 章の 2): パッケージの cargo のプロファイルは `session`(普段使いと同じ: 最適化し、debug-assertions、overflow-checks、`debug = "line-tables-only"` の行番号の情報)。PKGBUILD の見本は `!strip` と `!debug` を持つ: makepkg の strip はその行番号の情報を落とし、makepkg の `debug` は `-C debuginfo=2` を足して `session` の `line-tables-only` を上書きする(見直しの major)。見本は `!lto` も持つ(計画 4 章)。PKGBUILD はリポジトリで追跡しない(1 章の 4。見本の置き場は主のチェックアウトの `target/aur/kokewm-git/`)。
6. **`capped.sh` の上限なしの道**(計画 2.1。見直しの critical): systemd のユーザーのマネージャがない所(makechrootpkg、コンテナ、`sudo -u builduser makepkg`)では、`capped.sh` は警告して上限なしで動かすが、前は `KOKEWM_CAPPED` を置かなかった。自分を上限の下で起こし直すスクリプト(`stage.sh`、`policy-host.sh`。新しい `system-install.sh` も同じ形)は `KOKEWM_CAPPED` がないと `capped.sh` を呼ぶので、終わりなく自分を起こし直した。今は `exec env KOKEWM_CAPPED=none …` で動かす(`KOKEWM_CAPPED` は有無だけが見られる)。`--unit` のある呼び出しは今までどおり 75 で断る。
7. **portal の試験の継ぎ目**(計画 2.6。見直しの major): パッケージを入れた機械では `/usr/share/xdg-desktop-portal/kokewm-portals.conf` があり、インストーラ、起動役、U4 の portal の試験の 9 か所が黙って飛ばされる。`portal_config_dirs` の 3 つの写し(`install-session.sh`、`kokewm-session.sh`、`u4-session.sh`)に、xdg-desktop-portal 自身の 2 つの dir を置き換える `KOKEWM_PORTAL_OWN_DIRS`(`:` 区切り)を足した。未設定か空なら既定の `/etc/xdg-desktop-portal` と `/usr/share/xdg-desktop-portal`。1 つ目は `/etc/xdg-desktop-portal` の位置(`XDG_CONFIG_DIRS` の後)、2 つ目は最後の `/usr/share/xdg-desktop-portal` の位置に出る。ない、空、相対のものはその位置に何も出さず、3 つ目から後は数えない。`XDG_DATA_DIRS` の既定から来る `/usr/share/xdg-desktop-portal` は XDG の側なので変わらない。セッションは置かないので、並びは前のまま。試験はそれを自分の dir に向け、飛ばしをなくした。
8. **試験**(計画 3 章。e2e の crate の純粋な試験): `system_install_script`(新しいモジュール。`.git` のない写しの木と、代わりの `cargo`(本物と同じ三つ組の dir に作る)、`dotnet`、落ちる `git` で、3 つの段と、入れた `usr/bin/kokewm-session --print`。2026-12-12 から、新しい `DESTDIR` だけを受けること、段の木の symlink、印で落ちる代わりの `find` と `sed`、呼び手の `CARGO_BUILD_TARGET` と古いバイナリも)、`gate_scripts::uncapped`(6)、`stage_script` と `gate_scripts::restore_feeds`(`stage_restore`)、`install_session_script`(項目の名と場所、`old_dev_entry` の場合分け、`gdm_step` の場合(前の場所をパッケージが持つときを含む。代わりの `pacman` で)、rm の行が install の行より前、継ぎ目の順)、`kokewm_session_script`(版の行、`PATH`)、`u4_session_script`(継ぎ目)。本物の cargo と dotnet での `fetch` から `install` まで(空の `CARGO_HOME` と空の NuGet の cache)、makechrootpkg、本物の makepkg、GDM が `/usr/local/share` の項目を出すことは確かめていない(ネットが要る。ユーザーが)。
9. **残すこと**(計画 5 章): 移植したコード(wlroots、Smithay、Compiz の wobbly)の許諾の文と、Roslyn、Google.Protobuf の notices を `/usr/share/licenses/` に入れること(次の段。2026-12-12 に 10 で入れた)。man ページの FILES の文(`man.rs`)はリポジトリのパスを挙げたまま。`README.md` の GDM の手順(前の場所へ写す `sudo install` の行)はこの改めで古くなるが、README は変えない決定(1 章の 5)なので、ユーザーが AUR のことを足すときに直す(2026-12-13、judgment-log 152 章: マージで README の GDM の段を直した。2026-12-15: README にパッケージを作る人への節を足した。AUR の行は AUR のパッケージができてから)。

10. **notices bundle**(2026-12-12。計画 2.8、10 章。Codex の計画の見直しを取り入れた): `/usr/share/licenses/<パッケージ名>/` には、パッケージのプログラムが持つコードの表示を集めた bundle を入れる。前の 3 つの `LICENSE-*` は入れない(3 つの写しは bundle の `crates/` に入る)。
   - 新しい `scripts/license-bundle.sh ROOT NUGET_PACKAGES OUT` が、空の `OUT` に組み、足りない表示があれば名を挙げて失敗する(1 つの仕事)。`bundle/` の下に `crates/<name>-<version>/`(kokewm と kokectl が組み込む crate と、ビルドの時にそこへコードを作る crate: `cargo tree --frozen --target x86_64-unknown-linux-gnu -e normal,build -p kokewm -p kokectl` の集合。proc-macro と build の依存とその先も入り、dev の依存は入らない(初めは `-e normal,no-proc-macro`。下のコードの見直しの直しで広げた)。`cargo metadata` は workspace の feature の合わせで、製品が組み込まない crate まで含むので、パスと属性にだけ使う。workspace の member は載せない)、`nuget/<id>-<version>/`(ポリシーのホストのロックのパッケージ。nuspec を丸ごとと根の表示)、`rust-std/`(標準ライブラリの表示。rustup か Arch の形)、`kokewm/`(kokeWM が移植したか自分のファイルに持つコードの表示と、policy の作者側の MIT。2026-12-13 から GPLv3 第 7 条の追加の許可の文(`LICENSES/kokeWM-policy-exception.txt`)も。judgment-log 152 章。`data/licenses/kokewm/INDEX.tsv` のとおり。それと、bundle が書く PipeWire の SPA ヘッダの権利者。下)、`README.txt`。隣に、入れない `license-expressions.txt` と `license-symbols.txt`(PKGBUILD の `license=()` を手で見直すため)。JSON は jq で読む(makedepends)。
   - 本文のない crate と表示のない NuGet パッケージは、リポジトリの見直した代わりの表示(`data/licenses/{crates,nuget}/<名>-<版>/`。`FALLBACK.txt` が出どころと訳を言う。本文はディスクのものだけから)がなければ失敗し、どれにも使われない代わりも失敗にする(版を上げたときに見直させる)。今は 9 つの crate と Google.Protobuf。
   - 同じ日の見直しの直し: crate が根より下に持つライセンスファイルは、crate の見直し(`data/licenses/crates/<名>-<版>/EXTRA.tsv`)が 1 つずつ取るか外し、どちらでもなければ失敗する(regex-syntax の Unicode の表のライセンス(Unicode-DFS-2016)と wayland-protocols のプロトコルの `COPYING` を取る)。式が `AND` でつなぐ部分ごとに本文が要る(名前で見る近似)。式は SPDX の形を読み、演算子は大文字だけ。代わりの `FALLBACK.txt` は本文のライセンスを `License:` の行で言う。kokeWM が書いた MIT の本文はそう言う段落を頭に持ち、harfrust には権利者を作らない(crate が名指さない。後のコードの見直しの直しで、同じリポジトリの後の版の `LICENSE` の写しに替えた。下)。bundle の段の cargo はビルドと同じく wrapper の変数なしでビルドの target の dir を使う。
   - 2026-12-12 のコードの見直しの直し(計画 12 章): 一覧を作る `find` が途中で落ちれば、黙って欠けた bundle を作らず失敗する。ロックが Project のほかを挙げなければ失敗する。NuGet パッケージ自身の本文は LICEN[CS]E*、COPYING*、UNLICENSE* と `<license type="file">` だけで、NOTICE や ThirdPartyNotices だけのパッケージは、代わりの表示か見直した記録(`data/licenses/nuget/<名>-<版>/NOTICES.tsv`: 自分のライセンスを持つ根の表示(`own`)、またはポリシーホストが持たない開発の依存(`unshipped`。nuspec と `lib/`、`runtimes/`、`contentFiles/`、`content/` のないことを bundle が確かめる))が要る。Roslyn の Common と CSharp は `ThirdPartyNotices.rtf` に自分の MIT を持つが、Analyzers は持たない(前の「3 つとも持つ」は誤り)。同じ日の直しの見直しの直し(計画 13 章): crate の根の一覧も落ちれば失敗にし(OR の 2 つの本文の 1 つが残る欠けが通っていた)、代わりの表示の本文はファイルへの symlink も写し、ほかのものは失敗にし、`unshipped` は `contentFiles/` と `content/` も断る。`build` は `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER` も外す。コードの見直しの残りの直し(計画 12 章): harfrust 0.5.2 の代わりの本文は、手元の registry にある同じリポジトリの後の版 0.12.0 の `LICENSE`(「HarfBuzz developers」と「2020 Yevhenii Reizner」の著作権の行を持つ MIT)のままの写しにした(0.5.2 も覆うと見たのは推測で、上流の 0.5.2 とは突き合わせていない。計画 12 章)。写した本文の試験は、ロックの crate の元(gbm と gbm-sys)が registry になければ落ち、作った MIT の著作権の行の試験はどの crate も registry の Cargo.toml と比べる(前は、ないものを黙って比べなかった)。crate の集合は、プロジェクトの責任者の決定で保守的な閉包に広げた(表示が多すぎても害はないが、欠ければ害になる): `cargo tree` の辺を `-e normal,build` にし、proc-macro と build の依存とその先も入れる(192 から 235 の crate。本文のない profiling-procmacros 1.0.18 に profiling と同じ代わりを足した。target-lexicon の `Apache-2.0 WITH LLVM-exception` で `LLVM-exception` が OR の外に出るので、PKGBUILD の `license=()` に足す(見本には 2026-12-12 に足した)。計画 12 章の 7)。確かめの側の気づきから、同じくプロジェクトの責任者の決定で多すぎる側に倒し、bundle が置く crate の XML(Wayland のプロトコルの定義)の `<copyright>` の塊を、crate ごとの `PROTOCOL-COPYRIGHT.txt` に集める(ライセンスファイルの名でないので、それまで権利者が bundle になかった。式は NOASSERTION。awk で読み、makedepends を足さない。ホストのパスの確かめも、書いたファイルの名の一覧を `grep` で見る形にしてこのファイルを含める。wayland-protocols-misc の `server-decoration.xml` の塊は `LGPL-2.1-or-later` と言い、`license=()` にどう映すかはユーザーが決める(2026-12-16 の注: 入れると決まった。bundle は LGPL 2.1 の本文も `kokewm/kde-server-decoration.txt` に持つ。judgment-log 152 章)。計画 12 章と 5 章)。libspa-sys が kokewm に組み込む PipeWire の SPA ヘッダの inline 関数の権利者は、kokewm に入る関数を手の `nm` で見た結果(`buffer.h` の Wim Taymans)に拠らず、bundle が `pkg-config --cflags-only-I libspa-0.2` の名指すディレクトリの `spa/` のすべてのヘッダの著作権の SPDX タグから `kokewm/pipewire-spa-holders.txt` に集める(式は MIT。MIT の本文は `pipewire-spa.txt`、その元は libpipewire の `COPYING`)。Codex の案の版と hash の固定は、Arch の PipeWire を上げるたびに -git のパッケージのビルドを落とすので取らず、ライセンスのタグが MIT でないヘッダだけを失敗にする(計画 12 章の 9)。その直しの見直しの直し(計画 14 章): crate の XML と SPA のヘッダの一覧はディレクトリへの symlink の先もたどる(前は `spa/` が symlink なら、ヘッダを読まずに MIT の確かめを飛ばして通った)。libspa-sys のビルドが pkg-config の代わりに読む上書きの変数(system-deps の `SYSTEM_DEPS_LIBSPA_*` と `SYSTEM_DEPS_LIBPIPEWIRE_*`、pkg-config-rs の `HOST_`、`TARGET_` と三つ組の付いた `PKG_CONFIG*`)が環境にあれば、追わずに断る(ビルドが別のヘッダを組みうる)。pkg-config の `\ ` を空白と読み、タグでない `Copyright` の行の権利者も一覧に入れる。`license-symbols.txt` を作る段が落ちれば失敗する。入れる README.txt は、bundle がプロトコルの塊からライセンスを読まないと言う(名指す塊もある)。その直しの見直しの直し(計画 15 章): SPA のヘッダの `Copyright` で始まり権利者の名を持たない行(年だけで、名が次の行にあるものなど)は、名のない権利者として載せず失敗にする。pkg-config は pkg-config-rs と同じく `PKG_CONFIG_ALLOW_SYSTEM_CFLAGS=1` で問う(`CPATH` が SPA の include を名指す呼び手で、bundle だけが断っていた)。cargo の設定ファイルの `[env]` がビルドにだけ渡す変数は bundle に見えず、追うかはユーザーが決める(計画 5 章)。
   - `build` は bundle を `target/system/licenses.next` に組み、通ったときだけ `target/system/licenses` と入れ替え、BUILD を最後に書く。`install` は bundle のないビルドを断り、専用の写しで dir 755、ファイル 644(実行の bit なし)に入れる。出来上がりは入力の順によらず、書いたファイルにホストのパスを含まない。
   - `data/licenses/` は第三者の表示の写し(MIT も含む)なので、`check-spdx.sh` の見ない場所に足した(`third_party/`、`docs/research/evidence/` と同じ扱い。MIT の注釈が MIT の場所の外に出ることを禁じる規則に当たるため)。ライセンスと権利者は `REUSE.toml` の注釈。
   - 試験: e2e の crate の `license_bundle_script`(代わりの `cargo`、`rustc` と `pkg-config`(試験の SPA ヘッダ)、試験の NuGet のフォルダ。本物の cargo の小さな workspace。リポジトリの表示が元の塊と同じこと。リポジトリそのものの bundle)と、`system_install_script` の入れ替え、断り、モード。
   - 残すこと(ネットか clean chroot が要る。ユーザーが): `makepkg --cleanbuild`(または makechrootpkg)での通し、namcap、出来たパッケージのファイルの一覧の確認。代わりの表示と lockless の表示(ファイルの中の 2 行に標準の MIT の許諾文をつないだ仮のもの)は上流と突き合わせていない。
