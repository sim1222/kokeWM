<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# GDM から kokeWM を使う

AUR 版のインストールと基本のキー操作は [README](../README.md) を参照してください。このページではセッションの運用、設定例、トラブルの調べ方をまとめます。

- [ログインと終了](#ログインと終了)・[応答がないとき](#応答がないとき)・[更新とロールバック](#更新とロールバック)
- [設定ファイル](#設定ファイル)・[ロックとスリープ](#ロックとスリープ)・[ワークスペースとモニター](#ワークスペースとモニター)・[ミラーリング](#別のモニターと同じ画面を映す)・[VR ヘッドセット](#vr-ヘッドセットを使う)・[ペンタブレット](#ペンタブレット)・[VRR と HDR](#vrr-と-hdr-の設定)・[ほかの機械で使う](#ほかの機械で使う)
- [画面共有](#画面共有)・[ウィンドウのスクリーンショット](#ウィンドウのスクリーンショット)
- [ポリシーと装飾](#ポリシーと装飾)・[wayvnc](#wayvnc-から操作する)・[リモート操作](#ポータル経由のリモート操作)・[別のマシンの操作](#別のマシンに入力を送る)・[操作権](#エージェントに操作を任せる)・[グローバルショートカット](#アプリのグローバルショートカット)・[フォーカス](#フォーカス)・[ベル](#ベルが鳴ったときの表示)
- [VRAM の使用量](#vram-の使用量)・[動画再生のトラブル](#動画再生のトラブル)・[描画の負荷](#描画の負荷)・[GPU が停止したとき](#gpu-が停止したとき)・[ログ](#ログ)

本文は GPL-3.0-or-later です。この文書のポリシーとシェーダのコード例は [MIT](../LICENSES/MIT.txt) で利用できます。コピーする際は MIT のライセンス表記と Copyright (c) 2026 sim1222 を残してください。

## インストール

GDM から kokeWM を起動し、自分の設定で普段使うための手順。Arch Linux では AUR 版を選ぶと、GDM の一覧に「kokeWM」が加わる。特定のコミットを試したいときは、開発版をユーザーごとに入れて「kokeWM (dev)」から起動できる。両方を入れても設定は共有する。

### AUR 版

以前の開発版で `/usr/share/wayland-sessions/kokewm.desktop` を手で登録した場合は、先に [古い項目を移す](#パッケージと並べる)。

AUR の [kokewm-git](https://aur.archlinux.org/packages/kokewm-git) は、ビルド時に GitHub の `main` の最新版を取ってくる。`yay` なら `yay -S kokewm-git`、`paru` なら `paru -S kokewm-git` で入れる。手で入れる場合は [README のクイックスタート](../README.md#クイックスタート) に従い、`git` と `base-devel` を用意する。一般ユーザーで AUR のリポジトリをクローンし、`PKGBUILD` を確認してから `makepkg -si` を実行する。

GDM の項目もパッケージに含まれる。`scripts/install-session.sh` や `sudo install` は要らない。`pacman -Qi kokewm-git` で任意の依存を見て、端末(`alacritty`)、入力メソッド(`fcitx5`)、画面共有などに使うものを用意し、[自分の設定に要るもの](#自分の設定に要るもの) に進む。

### 開発版

リポジトリの根から(デスクトップの端末からでよい。ビルドは `scripts/capped.sh` の下で、エージェントのビルドと同じ `target/locks/build.lock` を待ってから動く。W8 から、錠は主のチェックアウトの `target/locks/build.lock` で、linked worktree から回しても同じ錠):

```sh
scripts/install-session.sh --dry-run   # 何をするかだけを出す。何も書かない
scripts/install-session.sh             # チェックアウトの HEAD をビルドして入れる
```

引数を省略すると、チェックアウト中の HEAD をインストールします。別のコミットやブランチを選ぶには `--commit <rev>` を使います。[更新とロールバック](#更新とロールバック)も参照してください。

- `target/locks/build.lock` をエージェントのビルドや試験が持っていれば、インストーラは `waiting for ...` の行を出して待つ(長くなりうる。Ctrl+C で止めても、入っている版はそのまま)。W8 から、ビルドの要る install は錠を最初に(接頭辞の `.install.lock` より先に)取り、ビルド、.NET の restore、`stage.sh` の終わりまで持つ(`waiting for` の行は `building` の前に出る。前は段ごとに待ち直し、錠を持ったまま `--no-lock` で入れる手の install と互いに待ちえた)。
- .NET の包み(W8 から): まず手元の NuGet の cache だけで restore し(同じ錠と `capped.sh` の下。出力は `target/install-session/restore-offline.log`)、包みがないとき(NU1101、NU1102)だけネットから取る。ほかの誤りではそこで止まり(終了コード 1)、その log を名指す(2026-12-11 から、手元の restore が時間切れや kill で終わったときも、コードのない誤りを出したときもそこで止まり、終わりのコードも添える。前は包みのなさを出した後ならネットへ進んだ)。どの restore も、環境の `RestoreSources`、`RestoreAdditionalProjectSources`、`RestoreFallbackFolders`、`RestoreAdditionalProjectFallbackFolders`(とその `Excludes`)、`NUGET_FALLBACK_PACKAGES` を見ない(`--configfile` の feed だけ。2026-12-11 から後ろの 3 つも。`NUGET_PACKAGES` は効く)。`--dry-run` は、ネットに出うるとき `would restore: dotnet restore --locked-mode (online, only when the local NuGet cache lacks a package)` の行も出す(`--offline` では出さない)。
- ビルドは `target/install-session/tree`(コミットに detached の worktree。毎回まっさらにする)と `target/install-session/cargo`(Cargo の target)で、session のプロファイル(最適化し、overflow の検査と debug assertions を残す。TTY のセッションと同じ)と木のビルド ID で行う。手元の変更は入らない。C# のポリシーのホスト(`Koke.Policy.Launcher`)と skel は同じ木から `scripts/stage.sh` で作る。
- 接頭辞の中: `versions/<ビルド ID>/`(`bin/kokewm`、`bin/kokectl`、`bin/kokewm-session`、`share/kokewm/`、`lib/kokewm/`)、`current`(GDM が起動する版)、`previous`(その前の版)、`share/wayland-sessions/kokewm-dev.desktop`(GDM の項目の写し。2026-12-08 から。前の名の `share/wayland-sessions/kokewm.desktop` は残っても消さない: GDM はそこを読まない)、切り替えの間だけ `.switch`(2 本のリンクを書く間の記録。W9 から。[更新とロールバック](#更新とロールバック))。`current` は rename で切り替えるので、動いているセッションは始めた版のまま動き続ける。版は新しい 3 つと `current`、`previous`、動いているものを残し、ほかは消す。
- 同じコミットをもう一度入れると、ビルドせずに `current` だけを切り替える。

## GDM に載せる(sudo、1 回だけ)

この作業は開発版だけに要る。`scripts/install-session.sh` が最後に出す `To list kokeWM (dev) in GDM, type once:` の後に、次のような行がある。

```sh
sudo install -D -m 644 ~/.local/opt/kokewm/share/wayland-sessions/kokewm-dev.desktop /usr/local/share/wayland-sessions/kokewm-dev.desktop
```

(`~` はインストーラが出す絶対パスのとおりに。)GDM の一覧の名は「kokeWM (dev)」。

- 置き場(2026-12-08 から): `/usr/local/share/wayland-sessions/kokewm-dev.desktop`。前は `/usr/share/wayland-sessions/kokewm.desktop` で、そこはパッケージの項目「kokeWM」の場所になった(下の「パッケージと並べる」)。GDM は `XDG_DATA_DIRS` の既定 `/usr/local/share:/usr/share` の両方の `wayland-sessions` を読む想定で、置き場を分けた。Arch は `/usr/local/share/wayland-sessions` を作らないので、`install -D` が親の dir も作る。
- 前の場所の項目を消す `sudo rm` が出ても、先に [パッケージと並べる](#パッケージと並べる) の手順で所有者と起動先を確かめる。インストーラは `pacman -Qqo` の失敗と、どのパッケージも持たない場合を区別できない。
- 項目の `Exec` は `~/.local/opt/kokewm/current/bin/kokewm-session` の絶対パスなので、更新や戻しのたびに打ち直す必要はない。接頭辞を変えたときだけ打ち直す(同じ項目が入っていれば、インストーラは sudo の行を出さずに `GDM's entry … is this one already: nothing to do with sudo` と言う)。
- 項目と sudo の行は、入れるコミット(`--commit`)でなく、回したチェックアウトの `scripts/install-session.sh` と雛形が決める。
- 項目に `TryExec` はない: GDM のログインの画面は自分のユーザーでそれを確かめ、0700 の `~/.local` の下には届かないので、kokeWM を一覧から外してしまう。そのかわり、接頭辞を消した後に「kokeWM (dev)」を選ぶと、すぐ GDM に戻る。

## 自分の設定に要るもの

起動役もインストーラも `~/.config/kokewm/` を書かない。`config.toml` があれば、AUR 版は `/usr/bin/kokewm --check-config`、開発版は `~/.local/opt/kokewm/current/bin/kokewm --check-config` で確かめる。

1. `[session] import_environment`: 何も書かなくてよい(2026-12-01 から。書かなければ kokeWM 自身のセッションでは入る)。前の手順で書いた `import_environment = true` は残してよい(同じ意味)。`false` と書くと、systemd と D-Bus が起動する portal が kokeWM のセッションを知らない(画面の共有、スクリーンショット)。入れ子(`--backend nested`)と headless では、書かなければ入れず、`true` と書くと WARN で断る(ホストのセッションを変えない)。
   - 普段使いの直し 4(2026-11-20。judgment-log 125.1、125.3)から、これは `graphical-session.target` も起こす。一時の unit `kokewm-graphical-session-<kokewm の pid>.service` が kokeWM の動く間それを持つ。unit は kokeWM が終われば(落ちても殺されても)一緒に終わり、target は、それを要る unit が動いていなくなると止まる(GNOME の portal も要る unit で、kokeWM が接続を閉じると終わる)。GNOME の portal の backend(xdg-desktop-portal-gnome)はこの target がないと起動しないので(`Requisite=`)、前の版では普通に起動した kokeWM で画面の共有ができなかった。
   - `graphical-session.target` に `WantedBy` したユーザーの service も、それで起動する(ユーザーが受け入れた。J-8278)。何が起動するかは `systemctl --user list-dependencies graphical-session.target` で見られる。`xwayland-satellite.service` を有効にしていると、kokeWM の `[xwayland]` の satellite と別にもう 1 つ起きる(X のディスプレイが 2 つになりうる。要らなければ無効にする)。target と一緒に止まるのは、target に `PartOf=`、`BindsTo=`、`Requires=`、`Requisite=` したもの(portal はそう)。`Requires=`、`Requisite=`、`Wants=`、`BindsTo=` で target を要る unit が動いている間は(`Restart=` で起き直す間も)、target は止まらない。
   - 直し 4 の締め(2026-11-21。judgment-log 125.4。ユーザーの答え)から、unit は `graphical-session-pre.target` も引く(systemd.special(7) が graphical session の前に起こすとする target。GNOME と Plasma のセッションも引く)。それに `WantedBy` した service も起動する。この机の作りでは、`/etc/systemd/user/graphical-session-pre.target.wants/` が全ユーザーに有効にした `xdg-user-dirs.service` が `xdg-user-dirs-update` を走らせる。何が起動するかは `systemctl --user list-dependencies graphical-session-pre.target` で見られる。引くのは `Wants=` だけで順は付けないので、kokeWM の起動はそれらの service を待たない。`graphical-session.target` は、それらが済んでから active になる(pre target が `Before=graphical-session.target`)。pre target も、それを要る unit が動いていなくなると止まる。
   - Codex の見直し(2026-11-21。judgment-log 125.5)から、unit の中で kokeWM の終わりを待つのは kokewm 自身(`kokewm --hold-graphical-session <pid> <始まりの時>`。プロセスの名は `kokewm-hold` で、`pgrep -x kokewm` には当たらない)。kokeWM を pid の番号と始まりの時で見るので、落ちた後にその番号が別のプロセスに使われても、unit と target は残らない(前の `tail --pid` は番号だけを見ていた)。
   - 手で起こしていた回避(kokewm の pid を `tail --pid` で待つ一時の unit `kokewm-graphical-session.service`)は要らない。それを起こす自分のスクリプトや unit のファイルがあれば消してよい。残っていても名が違うので、ぶつからない。
   - 確かめ: `grep graphical-session ~/.local/state/kokewm/logs/latest.log` に INFO `the unit that holds graphical-session.target runs until kokeWM ends unit=kokewm-graphical-session-<pid>.service` が出る(WARN `cannot bring up graphical-session.target` が出れば、その行を報告する。理由が行の中にある)。この INFO は unit が走り出したことで、target そのものは次で確かめる: `systemctl --user is-active graphical-session.target` は `active`。Firefox などで画面の共有を始めると、画面を選ぶダイアログが出る。
   - 終わった後(2026-11-21。judgment-log 125.7 の J-8354): 画面の共有かスクリーンショットを使ったセッションの後は、`systemctl --user --failed` に `xdg-desktop-portal-gnome.service` が failed と出ることがある。GNOME の portal は GTK の Wayland のクライアントで、kokeWM との接続を失うと 0 でない終了コードで終わるため(この机では見ていない。前の `tail --pid` の形でも同じ)。そのあと target も止まり、動くものは残らないので害はない。次のセッションでは、求めがあれば普通に起動する。記録を消すなら `systemctl --user reset-failed xdg-desktop-portal-gnome.service`。
2. `[policy]` に開発用の `host` が残っていれば、削除するかコメントアウトする。インストール先の `lib/kokewm/policy/` のホストより優先され、通信仕様が合わないことがある。既定では初回起動時に `~/.config/kokewm/policy/` に C# のソースをコピーする。[別のディレクトリを使う場合](#ポリシーのソースディレクトリ)は `path` を指定する。
3. 入力メソッド: `[ime]` は既定で `fcitx5` を kokeWM 自身が起動する(入力メソッドの権限つきの接続で)。何も書かなくてよい。ほかの道(systemd のユーザーのユニット、自分のスクリプト)で fcitx5 を起動しないこと: 先に動いている fcitx5 がいると kokeWM は自分のものを起動せず、その fcitx5 には入力メソッドの権限がない。fcitx5 自身の設定(`~/.config/fcitx5/`)は Wayfire と同じものをそのまま使う。入力メソッドが効かないときは、`latest.log` に `org.fcitx.Fcitx5 is owned by pid <PID>` の行がないかを見る。あれば別の fcitx5(Wayfire のセッションから残ったものや、D-Bus が起動したもの)が動いているので、`kill <PID>` の後に `kokectl ime restart`。
4. ポータルを設定します。AUR 版には `/usr/share/xdg-desktop-portal/kokewm-portals.conf` が含まれます。開発版のインストーラは、xdg-desktop-portal が設定を探す次のディレクトリのどこにも `kokewm-portals.conf` がないときだけ、開発版に付属のファイルをコピーします。

   - `~/.config/xdg-desktop-portal/`
   - `/etc/xdg/xdg-desktop-portal/`
   - `/etc/xdg-desktop-portal/`
   - `~/.local/share/xdg-desktop-portal/`
   - `/usr/local/share/xdg-desktop-portal/`
   - `/usr/share/xdg-desktop-portal/`

   検索先はセッションの XDG 環境変数で決まります。`XDG_CONFIG_HOME` `XDG_CONFIG_DIRS` `XDG_DATA_HOME` `XDG_DATA_DIRS` が設定されていれば、その値に従います。xdg-desktop-portal の開発用の設定 `XDG_DESKTOP_PORTAL_DIR` は参照しません。

   コピー先は `XDG_CONFIG_HOME` が絶対パスなら `$XDG_CONFIG_HOME/xdg-desktop-portal/kokewm-portals.conf`、未設定か相対パスなら `~/.config/xdg-desktop-portal/kokewm-portals.conf` です。以前は `~/.config` にしか書き込んでいませんでしたが、2026-12-12 に修正しました（151 章の CP3 の段 N、W9#11）。

   コピーすると `installed:` の行が表示されます。既存のファイルは上書きしません。W8 以降はリンク切れのシンボリックリンクも含め、そのパスにあるものをすべて残します。書き込み中に作成されたファイルも残し、`kept:` の行を表示します。削除すると、次回のインストール時に再びコピーされます。

   下の「パッケージと並べる」で説明するパッケージの `/usr/share/xdg-desktop-portal/kokewm-portals.conf` も検索対象です。2026-12-08 以降、このファイルがあればインストーラはコピーせず、起動スクリプトも設定ファイルが見つからないという通知を出しません。

   親が通常のファイルだったり、権限やディスク容量が不足していたりすると、設定ディレクトリに書き込めません。W8 以降はその場合も開発版をインストールしたまま、WARN `install-session: could not write …; the version is installed: copy … there by hand` を表示し、GDM の案内に進みます。以前は終了コード 1 で終了し、初回インストールでは GDM の案内も表示されませんでした。

   手動でコピーするには `install -D -m 644 data/kokewm-portals.conf ~/.config/xdg-desktop-portal/kokewm-portals.conf` を実行します。`install -D` は親ディレクトリも作ります。インストール済みの `~/.local/opt/kokewm/current/share/xdg-desktop-portal/kokewm-portals.conf` も同じ内容です。

   `XDG_CURRENT_DESKTOP` の値は `kokeWM` です。xdg-desktop-portal はこの値を小文字にした名前のファイルを読みます。画面のキャプチャには、kokeWM の Mutter 互換 D-Bus インターフェースを通じて xdg-desktop-portal-gnome を使います。

   2026-12-10 以降は、アプリが画面の消灯を抑止する Inhibit の要求を xdg-desktop-portal-gtk に送ります。あらかじめインストールしておいてください。

   以前インストールしたファイルは上書きされないので、Inhibit の行は自分で追加してください。下の「動画再生のトラブル」にある「動画の再生中に画面が消える」のポータル設定を参照してください。

   GlobalShortcuts と、2026-12-24 に加わった RemoteDesktop、InputCapture、Clipboard の行も同様です。これらの行が不足していれば、インストーラと起動スクリプトが `note:` にまとめて表示します。それ以外のポータルには、画面のキャプチャと Inhibit を除き、KDE のバックエンドを使います。

   詳しくは[アプリのグローバルショートカット](#アプリのグローバルショートカット)、[ポータル経由のリモート操作](#ポータル経由のリモート操作)、[別のマシンの操作](#別のマシンに入力を送る)を参照してください。
5. `outputs.toml`(モニタのモード、スケール、位置)は、なければ kokeWM が既定から書く。`kokectl output ... --save` が書き直す。

起動スクリプトは次の場合にログの先頭に `note:` を出力します。

- 上記のどのディレクトリにも `kokewm-portals.conf` がない場合。付属のファイルをコピーする `install -D -m 644 …` コマンドと、インストーラで再インストールする方法を案内します。パスは引用符で囲んであるので、そのまま貼り付けて実行できます。W8 以降は、xdg-desktop-portal が「another portals configuration or its defaults」でバックエンドを選ぶことも表示します。
- 設定ファイルに上記 4 つのポータルの行が足りない場合。
- `config.toml` で `[policy] host` を指定している場合。

## ログインと終了

- ログアウトし、GDM のパスワード欄の歯車から、AUR 版なら「kokeWM」、開発版なら「kokeWM (dev)」を選んでログインする。
- 自動ログインで別のセッションに入ったときも、一度ログアウトして選び直す。元に戻すときは歯車から前のセッション(たとえば「Wayfire」)を選んでログインする。
- 終了するには Mod+Shift+E を 2 秒以内に 2 回押します。kokeWM とその中のすべてのプログラムが終了し、GDM に戻ります。コマンドで終了するには `kokectl session exit` を使います。詳しくは[ログアウトメニューから終了する](#ログアウトメニューから終了する)を参照してください。
- 起動役は `--print` で、どの版のどの kokewm を何の引数と Vulkan のドライバで起動するかとログの場所を出す(セッションは起動せず、何も書かない): `~/.local/opt/kokewm/current/bin/kokewm-session --print`(パッケージは `/usr/bin/kokewm-session --print`)。
- 起動役は、使う版の `bin/` が `PATH` にないときだけ先頭に足す。AUR 版の `/usr/bin` はふつうすでにある。`command -v kokectl` でどの版のコマンドを使うか確かめられる。

### ログアウトメニューから終了する

`kokectl session exit` は確認なしでセッションを終了します。保存していない内容は失われるので、キーに割り当てるより wlogout などのメニューから呼ぶのが安全です。画面のロック中は終了しません。

wlogout では `/etc/wlogout/layout` を `~/.config/wlogout/layout` にコピーし、`logout` の項目を次のように書き換えます。

```json
{
    "label" : "logout",
    "action" : "kokectl session exit",
    "text" : "Logout",
    "keybind" : "e"
}
```

メニューは `config.toml` のキー割り当てから開けます。

```toml
[bindings]
"Super+Shift+Q" = { spawn = ["wlogout"] }
```

### Wayland の接続先

kokeWM は起動時に `wayland-1` から `wayland-32` まで順に空き番号を探します。セッション内のターミナルで `echo "$WAYLAND_DISPLAY"` を実行すると、選ばれた名前を確認できます。

スクリプトで `WAYLAND_DISPLAY=kokewm-0` を指定している場合は、その指定を外してセッションの環境変数を引き継いでください。ソケット名を固定する必要がある場合は、`kokewm` の起動引数に `--socket NAME` を指定できます。

### 応答がないとき

1. `Ctrl+Alt+F3` などで空いている VT に切り替え、ログインします。切り替わらない場合は `Alt+SysRq+R` の後にもう一度試します。
2. `grep stop: ~/.local/state/kokewm/logs/latest.log` で対象セッションの停止コマンドを確認します。以下の `<PID>` はログにある **セッションランチャーの PID** です。
3. `kill -TERM <PID>` を実行します。ランチャーが kokeWM に終了を通知します。
4. 10 秒待っても終了しなければ `pkill -USR1 -P <PID> -x kokewm-reap` を実行します。`kokewm-reap` が kokeWM を強制終了し、残ったプロセスを終了します。

プロセス名だけで終了すると、別のテストセッションも巻き込みます。ランチャーや `kokewm-reap` を直接 `-KILL` で終了すると fcitx5 などが残るので避けてください。

## パッケージと並べる

AUR 版は `/usr/bin/` に `kokewm`、`kokectl`、`kokewm-session` を入れる。GDM の「kokeWM」は `/usr/share/wayland-sessions/kokewm.desktop` から `/usr/bin/kokewm-session` を起動する。「kokeWM (dev)」は `/usr/local/share/wayland-sessions/kokewm-dev.desktop` から開発版の `current/bin/kokewm-session` を起動する。

以前の開発版で「kokeWM」を手で登録していたら、AUR 版を入れる前に次の順で移す。古い項目がなければ移す作業は要らない。

1. `/usr/share/wayland-sessions/kokewm.desktop` があれば、`LC_ALL=C pacman -Qo -- /usr/share/wayland-sessions/kokewm.desktop` で所有者を、`grep '^Exec=' /usr/share/wayland-sessions/kokewm.desktop` で起動先を確かめる。パッケージが持つファイルは消さず、手順 2 と 3 は飛ばす。開発版で上書きしていたら、所有するパッケージを入れ直して戻す。
2. `No package owns …` (終了コード 1)と明示され、`Exec` の最後の語が自分の旧接頭辞の `current/bin/kokewm-session` の絶対パスなら、ファイルの控えを別の場所に取る。照会に失敗した場合や、出所や起動先がわからない場合はここで止める。`exists in filesystem` でインストールを断られても `--overwrite` は使わない。
3. `kokewm-dev.desktop` に対応した kokeWM の最新のチェックアウトで `scripts/install-session.sh --dry-run` を実行する。以前の接頭辞が `~/.local/opt/kokewm` 以外なら `--prefix` でそのパスを指定する。手順 2 で自分の古い項目と確認できた場合に限り、表示された `sudo rm -- /usr/share/wayland-sessions/kokewm.desktop` を実行する。表示されなければ消さず、接頭辞と `Exec` を再確認する。
4. 開発版も使う場合だけ、同じ接頭辞で `scripts/install-session.sh` を `--dry-run` なしで実行する。これで `kokewm-dev.desktop` ができる。最後に `sudo install -D …` が出たら実行して `/usr/local/share/wayland-sessions/` に登録する。
5. [AUR 版](#aur-版) がまだなら入れ、GDM で使いたい版を選び直す。以前の項目の名 `kokewm` は今は AUR 版を指す。自動ログインで意図せず AUR 版に入ったら、ログアウトして「kokeWM (dev)」か元のセッションを選ぶ。

移した後は、古い `install-session.sh` が出す `/usr/share/wayland-sessions/kokewm.desktop` への `sudo install` を実行しない。AUR 版の項目を上書きしてしまう。

並べるときに知っておくこと:

- 設定、状態、キャッシュは共有(`~/.config/kokewm`、`~/.local/state/kokewm`、`~/.cache/kokewm`。ログも同じ `logs/` に並ぶ)。どちらのセッションも同じ `config.toml` を読み、片方の版だけが知る鍵があれば、もう片方はファイルを丸ごと断って組み込みの既定で動く(WARN)。鍵を足したら両方で確かめる: `~/.local/opt/kokewm/current/bin/kokewm --check-config` と `/usr/bin/kokewm --check-config`。
- portal の設定も共有: 2 つのセッションは同じ `XDG_CURRENT_DESKTOP=kokeWM` で、同じ `kokewm-portals.conf` を読む。パッケージの `/usr/share/xdg-desktop-portal/kokewm-portals.conf` があると、インストーラは入れず、起動役も注を書かない(上の「自分の設定に要るもの」の 4)。前に入ったユーザーの側の写し(`$XDG_CONFIG_HOME/xdg-desktop-portal/kokewm-portals.conf`。`XDG_CONFIG_HOME` がないか相対パスなら `~/.config` の下)は残り、xdg-desktop-portal はどちらのセッションでもそれを先に読む。パッケージの設定を使いたいときは、内容を比べてからユーザー側の写しを別の場所に退避する。
- [AUR 版を更新](#更新とロールバック) すると、動いているセッションが使うファイルも置き換わる。ログインし直す前にポリシーのホストが起き直すと、新しいホストが古い kokeWM と組む。開発版は版ごとに置き場が分かれ、動いているセッションは始めた版のまま。
- 版の見分け: ログの頭の `version` の行。開発版は `version <ビルド ID> (<接頭辞>/versions/<ビルド ID>)`、パッケージは `version <pkgver>-<pkgrel> (/usr)`(どちらもポリシーのホストの `BUILD` から)。
- `PATH` で `~/.local/bin` が `/usr/bin` より前にあり、そこに開発版の `kokectl` へのリンクがあると、AUR 版のセッションでもそちらが使われる。AUR 版を指定するには `/usr/bin/kokectl` を使う。
- パッケージ内の GDM の項目と起動先は確認済み。実機の GDM で両方の項目が並ぶことと、移行後に自動ログインでどちらが選ばれるかは未確認。

## 設定ファイル

以下の `~/.local/opt/kokewm/current/bin/kokewm` は開発版のパスです。AUR 版では `/usr/bin/kokewm` に読み替えてください。

初回起動時に `$XDG_CONFIG_HOME/kokewm/` 配下に不足している設定を作成します。以下はデフォルトの `~/.config/kokewm/` を使う例です。

| ファイル | 用途 |
|---|---|
| `config.toml` | キーバインド、入力、自動起動、キャプチャなど。保存時に再読み込み |
| `outputs.toml` | モニターの解像度、配置、スケールなど。`kokectl output ... --save` で保存 |
| `policy/` | C# ポリシーの既定のディレクトリ。`[policy]` の `path` で変更可能 |

`config.toml` を変更したら `~/.local/opt/kokewm/current/bin/kokewm --check-config` で `ok` を確認します。起動時にエラーがあると設定全体がデフォルトになります。既存のセクションに項目を追加するときは、セクション名を重複させないでください。

### TOML エディタでの補完と検証

`#:schema` に対応した TOML エディタでは、オフラインで設定項目の補完や値の検証ができます。インストール版の kokeWM はセッション起動時に、設定ディレクトリの `schemas/` に 2 つの JSON Schema を配置します。`kokewm --check-config` はファイルを作成・更新しません。

新規作成した設定ファイルには、先頭に次のコメントが入ります。以前の設定ファイルは起動時に書き換えないため、コメントがなければ各ファイルの 1 行目に追加し、次の 1 行を空けてください。`outputs.toml` には `kokectl output ... --save` で保存するときにもコメントが入ります。

| ファイル | 1 行目 |
|---|---|
| `config.toml` | `#:schema ./schemas/config.schema.json` |
| `outputs.toml` | `#:schema ./schemas/outputs.schema.json` |

設定ディレクトリ自体やその親がシンボリックリンクでも使えます。`schemas/` 自体や各スキーマファイルがシンボリックリンクの場合、kokeWM はそのリンク先に書き込みません。

バージョンを切り替えると、kokeWM が配置したままのスキーマだけを更新します。ファイルの拡張属性に保存したチェックサムで未編集かどうかを確認します。拡張属性を保存できない場合や、コピーや同期で拡張属性が失われた場合は自動更新されません。最新版に戻すには、古いスキーマを別の場所に移してセッションを起動し直してください。

項目の組み合わせなど、エディタだけでは確認できない制約もあるので、保存後は `kokewm --check-config` で両方のファイルを確認してください。

### 日本語入力が効かないとき

kokeWM はデフォルトで fcitx5 を入力メソッド用の権限付きで起動します。systemd ユーザーサービスや自作スクリプトで二重に起動しないでください。

`latest.log` に `org.fcitx.Fcitx5 is owned by pid <PID>` と出ていたら、先に起動した fcitx5 を確認します。不要なプロセスなら `kill <PID>` で終了し、`kokectl ime restart` を実行します。

## ロックとスリープ

デフォルトでは `Mod+Shift+Escape` で swaylock を起動したときだけロックします。スリープの前や無操作のときにもロックするには、`config.toml` に `[lock]` を追加します。

```toml
[lock]
command = ["swaylock", "-f"]
after = 600
```

| 項目 | 内容 |
|---|---|
| `command` | 画面をロックするプログラムと引数です。swaylock や gtklock のように ext-session-lock-v1 に対応したものを指定します。未設定なら何も起動しません。 |
| `before_sleep` | スリープの前にロックします。デフォルトは `true` です。 |
| `after` | 操作がなくなってからロックするまでの時間を 0〜86400 秒で指定します。デフォルトの 0 では無操作時にロックしません。`[power] dpms_timeout` と同じく、動画の再生などでアプリが消灯を抑止している間は数えません。`disable_on_fullscreen` が有効で全画面ウィンドウを表示している間も同様です。消灯タイマーと違い、消灯後や別の VT にいる間も数えます。 |

`command` を設定すると、`loginctl lock-session` でもロックできます。ロック済みなら 2 つ目のプログラムは起動しません。`loginctl unlock-session` では解除されず、解除できるのはロック画面だけです。

スリープするときは、点灯中の全モニターにロック画面が表示されるまで待ってから画面を消します。待つ時間は logind の `InhibitDelayMaxSec` に合わせて決まり、デフォルトの 5 秒なら 2.5 秒までです。間に合わなければログに WARN を残し、**ロック画面を待たずにスリープします**。

起動の遅いロック画面を使うなら `/etc/systemd/logind.conf` の `InhibitDelayMaxSec` を延ばしてください。変更は再起動後に反映されます。延ばしても、ロック画面を待つのは最長 10 秒です。

- スリープから復帰しても画面が点かないときは、10 秒ほど待ってからキーを押すか、`Ctrl+Alt+F3` などで別の VT に切り替えて戻ります。
- swayidle など別のプログラムでもロックしている場合は、どちらか一方だけを使ってください。
- `[power] logind = false` にすると、スリープ前のロックと `loginctl lock-session` は使えません。`after` は引き続き有効です。`logind` の変更は保存しただけでは反映されないため、ログインし直してください。
- AUR 版と開発版を併用している場合は、両方が `[lock]` に対応してから追加します。対応していない版は設定ファイル全体を読み込めません。

ロックされない場合は、kokeWM が logind に接続できているか確認します。1 つ目のコマンドで `kokeWM` が `sleep` と `delay` の行に表示され、2 つ目では何も表示されないのが正常です。

`cannot start a program` はキーに割り当てたプログラムなどの起動に失敗したときにも表示されます。ロックに関係するのは `program=` が `command` で指定したプログラムと一致するときだけです。

```sh
systemd-inhibit --list | grep kokeWM
grep -E 'WARN.*(logind|the bus|locker|lock client went|faces are not published|cannot start a program|machine sleeps)' ~/.local/state/kokewm/logs/latest.log
```

## ワークスペースとモニター

`Super+E` で Expo を開き、ウィンドウを 8 px より大きくドラッグして同じモニターの別のタイルにドロップします。親ウィンドウとダイアログは一緒に移動します。最大化、フルスクリーン、スナップ中はサイズと位置を維持します。

- タイルの外か別のモニターで離すと移動をキャンセルします。ドラッグ中に `Escape` または `Super+E` を押すと Expo も閉じます。
- 移動後に元へ戻すには、元のタイルへドラッグし直すか、Expo を閉じて `Ctrl+Shift+Mod+矢印` を使います。
- `Alt+Tab` でウィンドウを切り替えます。`Alt+Escape` では切り替えを開始したモニターの対象ウィンドウが薄くなります。複数のモニターにまたがるウィンドウは両方で薄くなります。

### コマンドでウィンドウを動かす

`kokectl toplevel` でウィンドウの移動やサイズ変更ができます。対象は `kokectl toplevel list` に表示される ID か、フォーカス中のウィンドウを指す `--focused` で指定します。

```bash
kokectl toplevel move --focused 100 80                        # 全モニター共通の座標
kokectl toplevel move --focused 0 0 --output DP-2             # DP-2 の左上から数える
kokectl toplevel resize --focused 1280 800
kokectl toplevel maximize --focused toggle                    # fullscreen も同じ
kokectl toplevel minimize --focused on                        # 戻すときは ID を指定して off
kokectl toplevel send --focused --workspace 3                 # ID は kokectl workspace list で調べる
kokectl toplevel send --focused --output DP-4                 # DP-4 に表示中のワークスペースへ
```

座標とサイズは枠を含み、影を含まない論理ピクセルです。`resize` のサイズはアプリが決めた最小・最大の範囲に収まり、全モニターを合わせた大きさも超えません。`move` でも `resize` でも、ウィンドウは画面内に 32 px 以上残ります。`send` は親ウィンドウとダイアログも一緒に移し、表示中のワークスペースは切り替えません。

- 最大化中と全画面表示中は `move` と `resize` を使えません。先に `toplevel maximize WINDOW off` などで解除してください。
- `maximize` などの状態変更は、ポリシーに依頼した時点で完了を待たずに戻ります。直後に `move` を続けるスクリプトでは、`toplevel list` で状態を確かめてから実行してください。
- `resize` もアプリに依頼した時点で戻ります。アプリが描き直すまで、`toplevel list` には元のサイズが出ます。
- 消灯中のモニターには `move --output` も `send` も使えません。先に `kokectl output NAME power on` で点けてください。全モニターが消灯中なら使えます。
- ドラッグ中のウィンドウは動かせません。画面のロック中は `move` `resize` `send` のどれも使えません。
- 標準以外のポリシーは、移動の通知を受けて別の位置に置き直すことがあります。

スクリプトからは `--json` を使います。`toplevel list --json` には位置とサイズ、モニター、ワークスペースが入ります。失敗したときは `--json` を付けても標準出力には何も出ず、標準エラーに理由がテキストで表示されます。成否は終了コードで判定してください。1 は拒否、2 は引数の誤り、3 は kokeWM に接続できないか応答がないことを示します。

```bash
kokectl toplevel list --json | jq -r '.toplevels[] | "\(.id) \(.app_id) \(.output) \(.workspace) \(.geometry.x),\(.geometry.y)"'
```

### モニターを外したとき

モニターの切断は 5 秒待って判定します。切断したモニターのウィンドウは、非表示のワークスペースにあるものも含めて隣のモニターに移ります。

デフォルトのポリシーでは `ReturnWindowsHome()` が同じモニターの再接続時に元の位置とワークスペースを復元します。移動先で配置を変えても戻りますが、次の制約があります。

- さらに別のモニターに自分で移したウィンドウと、切断中に新しく開いたウィンドウは戻りません。切断中に開いたウィンドウでも、[前回の場所を復元したもの](#アプリを起動し直したときにウィンドウを元の場所へ戻す)は、前回のモニターに戻ります。
- スナップしていたウィンドウは同じ位置とサイズの通常ウィンドウに戻ります。画面構成が変わった場合は画面内に収まるように調整します。
- シリアル番号がないモニターは接続端子で識別します。端子や AV アンプが返す情報が変わると別のモニターと判定することがあります。

### VR ヘッドセットを使う

テストで動作を確認したのはフェイクの DRM デバイスだけです。実機のヘッドセットでは未確認です。

カーネルが `non-desktop` と判定した有線の VR ヘッドセットは、つないでもデスクトップのモニターになりません。`kokectl outputs` にも出ません。SteamVR など `drm-lease-v1` に対応したアプリがヘッドセットを借りて直接描画します。設定は不要です。

つないだヘッドセットを kokeWM が認識したかは、ログで確認できます。

```sh
grep -iE 'set aside|lease' ~/.local/state/kokewm/logs/latest.log
```

- `a DRM lease is refused: no CRTC is left for a connector` と出たら、GPU が同時に出力できる数を使い切っています。モニターを 1 台、`outputs.toml` の `enabled = false` で無効にし、`kokectl config reload` を実行してから VR を始めてください。電源を切るだけでは空きません。VR の間に `enabled = true` へ戻して読み直すと、VR が終わったときに点灯します。
- 別の VT に切り替えると VR は止まります。戻ってから VR のアプリを起動し直してください。
- キーボードとマウスを操作しない間は、VR の使用中でも `[power] dpms_timeout` でモニターが消えます。ヘッドセットの表示は続きます。
- Flatpak などのサンドボックスから、security-context を通して接続したアプリは借りられません。

普通のモニターを貸し出すには、`config.toml` に端子名を書きます。指定したモニターはデスクトップから外れます。外れるまでの時間は、モニターを抜いたときと同じです。

```toml
[lease]
connectors = ["DP-3"]
```

デスクトップを映せるモニターが 1 台も残らない設定では、リスト全体を無視してログに警告を出します。ミラー元がなく、残りのモニターがすべて黒くなる場合も同じです。後からモニターをつないだときは、`config.toml` を保存し直すと適用されます。適用された後で残りのモニターを抜くと、デスクトップを映せるモニターが 1 台もなくなります。

`[lease]` に対応していない版へ戻すときは、先にこのセクションを消してください。

ヘッドセットを普通のモニターとして使うには、`outputs.toml` でヘッドセットを指定して `enabled = true` を設定し、`kokectl config reload` を実行します。端子名だけの指定は無視します。`make` と `model` は、ログの `set aside` の行にあります。

そのヘッドセットの `[[output]]` がすでにあれば、新しく書かず、そこに `enabled = true` を足してください。指定した項目が多い方が優先されるため、別に書いても反映されないことがあります。

```toml
[[output]]
match = { make = "ABC", model = "Headset" }
enabled = true
```

### アプリを起動し直したときにウィンドウを元の場所へ戻す

`xdg-session-management` に対応したアプリは、起動し直すと前回の位置とサイズで開きます。最大化、フルスクリーン、スナップも戻ります。設定は不要です。

2026-12-24 の時点では、普段使うアプリの多くでまだウィンドウを復元できません。kokeWM は対応済みなので、アプリやツールキットが対応すれば復元できるようになります。

- mpv 0.42: `mpv --wayland-session=名前` のように、名前を付けて起動すると戻ります。同時に開く mpv には別々の名前を付けます。
- Firefox 162 での復元には GTK 3 の新しいシグナルが必要です。GTK 3.24.52 にはこのシグナルがないため、復元を見送ります。
- GTK 4.24 のアプリ: アプリから使う公開 API がまだありません。
- Qt 6.12 のアプリ: アプリがウィンドウに復元用の ID を付け、前回のセッションの ID を `-session` で渡して起動した場合だけ戻ります。

復元の動作は次のとおりです。

- どのワークスペースで開くかはアプリの要求によって決まります。通常の起動を要求した場合は、表示中のワークスペースで開きます。アプリが復元を要求したウィンドウと、ログイン時に `[[startup]]` から起動したアプリのウィンドウは、元のワークスペースで開きます。どちらも起動から 60 秒以内に限ります。
- `[[startup]]` のコマンドで `setsid` や systemd のユニットを通して起動したアプリは、ログイン時でも普段の起動と同じ扱いになります。
- 元のワークスペースが見えていないと、起動しても何も開かなかったように見えます。フォーカスも表示中のワークスペースも変わらないので、元のワークスペースに切り替えて確かめてください。最小化していたウィンドウは最小化したまま戻ります。
- 前回のモニターがなければ近くのモニターに開き、接続すると `ReturnWindowsHome()` で元のモニターに戻ります。ワークスペースも戻りますが、モニターで表示中のワークスペースに入ることもあります。
- どのウィンドウを開き直すかはアプリが決めます。kokeWM は、終了時に開いていたアプリを起動しません。
- 対応していないアプリは、これまでどおりポリシーが配置します。

使わない場合は `config.toml` に次のように書きます。保存するとすぐに反映され、動いているアプリのウィンドウも記録しなくなります。それまでの記録は残ります。

```toml
[session]
restore = false
```

記録は `~/.local/state/kokewm/sessions/toplevels.json` にあります。ファイルが壊れていた場合は `toplevels.json.bad` に移し、空の状態から始めます。記録をすべて削除するには、kokeWM を終了してから両方のファイルを消します。

- 変更は 1 秒から 10 秒後に書き込みます。kokeWM が異常終了すると、その間の変更は残りません。通常の終了では失われません。
- 動いている kokeWM の中で 2 つ目の kokeWM を起動した場合、2 つ目の記録はその kokeWM を終了すると消えます。
- `restore` に対応していない古い版へ戻すときは、先に `restore` の行を消してください([開発版の更新](#開発版の更新))。

## タブを切り離して動かす

ブラウザのタブや Qt アプリのドックをウィンドウの外へドラッグすると、切り離したウィンドウがその場で開き、ポインターについてきます。別のウィンドウのタブバーに重ねて離すと、そちらに移ります。設定は要りません。アプリが `xdg-toplevel-drag` に対応している必要があります。

- 何もない場所で離すと、ウィンドウはそこに残ります。画面の端で離したときは、通常の移動と同じくスナップします。背後に元のブラウザがあっても同じです。
- タブが一つしかない場合などに、最大化やフルスクリーンのウィンドウを丸ごと動かすと、少し動かした時点で元のサイズに戻ります。タブを切り離した元のウィンドウは、最大化のままです。
- `Escape` を押すと取り消します。元のタブに戻るか、ウィンドウが残るかはアプリしだいです。`Escape` にキーバインドを割り当てていると、そちらが動きます。
- 画面をロックしたとき、オーバービューを開いたとき、VT を切り替えたときも取り消します。
- 移動中にウィンドウは揺れません。
- エージェントが操作中のウィンドウは動きません。

## トラックパッドとジェスチャー

設定を追加するまでは、アプリがスワイプ、ピンチ、ホールドを受け取ります。次の例を `~/.config/kokewm/config.toml` に追加すると、3 本指で左右にスワイプして隣のグループへ移動でき、上にスワイプすると Expo が開きます。4 本指の左右スワイプでは Cube を続けて回せます。2 本指のピンチはアプリでそのまま使えます。

```toml
[input.touchpad]
tap = true
natural_scroll = true
disable_while_typing = true

[input.gestures]
scroll_factor = 1.0
distance = 240
inertia_ms = 90
bindings = [
  { fingers = 3, gesture = "swipe-left", action = "next-group" },
  { fingers = 3, gesture = "swipe-right", action = "previous-group" },
  { fingers = 3, gesture = "swipe-up", action = "expo" },
  { fingers = 4, gesture = "swipe-left", action = "cube" },
  { fingers = 4, gesture = "swipe-right", action = "cube" },
]
```

指を動かすと表示が追従します。半分を越えて離すと操作が確定し、手前に戻して静止してから離すと取り消せます。素早く離すと短い距離でも進みます。Expo が開いたら通常どおりグループを選ぶか `Escape` で戻ります。グループの切替と Cube には同じ行に複数のグループと利用可能な Cube モードが必要です。

| 項目 | 指定できる値 |
|---|---|
| `gesture` | `swipe-left`・`swipe-right`・`swipe-up`・`swipe-down` は 3 本以上、`pinch-in`・`pinch-out` は 2 本以上、`hold` は 3 本以上。上限は 10 本で、機器の対応範囲に限ります。 |
| `action` | `previous-group`、`next-group`、`expo`、`cube`。ホールドは指を置いている間にプレビューし、離すと確定します。ホールドに `cube` は割り当てられません。 |
| `scroll_factor` | 指スクロールの倍率。0.1〜10、既定は 1。ホイールには影響しません。 |
| `distance` | スワイプで 1 面分を動かす距離。40〜2000 論理ピクセル、既定は 240。ピンチは倍率が 2 倍または半分で 1 面分です。 |
| `inertia_ms` | 離したときの速度から移動先を予測する時間。0〜300 ミリ秒、既定は 90。0 で慣性を無効にできます。 |

同じ指の本数とジェスチャーの組には 1 つの操作だけを指定します。例えば 4 本指のピンチで Expo を開くには `{ fingers = 4, gesture = "pinch-in", action = "expo" }` を配列に追加します。

`[input.touchpad]` は TTY の機器に共通の設定です。タップ、ドラッグ、クリック方法、外付けマウス接続時の無効化は[機器設定の一覧](design/touchpad-settings.md)を参照してください。Nested モードではホスト側で機器を設定します。ホストが転送するジェスチャーだけが kokeWM に届きます。

## ペンタブレット

接続するだけで使えます。Krita、Blender、GTK 4 のアプリなど、タブレットに対応したアプリには、筆圧、傾き、消しゴム、ペンのボタンをそのまま渡します。対応していないアプリ、ウィンドウの枠、パネル、Expo、ロック画面では、ペンがマウスの代わりになります。ペン先を押し当てると左クリックになります。ペン先やボタンで触れたウィンドウは、クリックしたときと同じようにフォーカスを得て前面に出ます。

デフォルトでは、タブレット全体がすべてのモニターを合わせた範囲に対応します。範囲は `~/.config/kokewm/config.toml` で変更できます。液晶タブレットをほかのモニターと並べて使うときは、`output` に液晶タブレット自身の接続端子を指定してください。指定しないと、ペン先とカーソルの位置がずれます。

```toml
[input.tablet]
output = "DP-2"
keep_aspect = true
```

| 項目 | 指定できる値 |
|---|---|
| `output` | タブレットを割り当てる範囲です。デフォルトの `"layout"` は全モニター、`"focused"` はフォーカス中のウィンドウがあるモニターに割り当てます。ウィンドウがなければカーソルのあるモニターを使います。`"DP-2"` のように端子名を指定すると、そのモニターに割り当てます。ミラー中なら黒い余白を除いた表示範囲に割り当てます。指定したモニターがない間は `"layout"` と同じです。 |
| `area` | タブレット上で使用する範囲です。`[左, 上, 幅, 高さ]` を 0〜1 の割合で指定します。デフォルトは `[0.0, 0.0, 1.0, 1.0]` です。使わない部分にペンを置くと、画面の端を指します。 |
| `keep_aspect` | `true` にすると、描いた円が画面上でゆがまないように、使用範囲の幅か高さを縮めます。サイズを通知しないタブレットでは無効です。 |
| `left_handed` | `true` にすると、タブレットを 180 度回転させて使えます。 |
| `pressure_range` | 筆圧を 0 とみなす値と、最大とみなす値を指定します。軽い力で最大にしたいときは `[0.0, 0.7]` のように上限を下げます。 |
| `relative` | `true` でマウスのように、動かした分だけカーソルを動かします。`false` では常にタブレット上の位置を指します。省略すると、タブレット用のマウスとレンズだけが相対的に動きます。 |
| `display` | `true` で液晶タブレットとして扱い、モニターの回転に合わせて座標を回します。割り当て先が 1 台のモニターのときだけ効きます。省略すると機器の情報に従いますが、判別を誤る機種があります。モニターを回したときに向きが合わなければ、`true` か `false` を指定してください。 |
| `buttons` | タブレットに対応していないアプリで、ペンの 1、2、3 番目のボタンに割り当てる操作です。`left` `right` `middle` `back` `forward` `none` から選びます。デフォルトは `["right", "middle", "back"]` です。対応しているアプリには、この設定によらずペンのボタンがそのまま届きます。ただし `none` にしたボタンでは、ウィンドウの移動やドラッグを始められません。 |

設定はすべてのタブレットに共通です。ストロークの途中で設定やフォーカスが変わっても、範囲はペンを離すまで変わりません。

- タブレット本体のボタン、リング、ストリップには対応していません。
- Nested モードでは、ホストが送るポインターの操作だけが届きます。
- 3D ビューの操作などでアプリがマウスカーソルを固定している間は、そのアプリの上ではペンを使ってもカーソルは動きません。ペンの操作そのものはアプリに届きます。
- X11 アプリに筆圧が届くかどうかは `xwayland-satellite` によります。

## VRR と HDR の設定

TTY でモニターに直接出力する場合の設定です。デフォルトでは SDR で表示し、対応するモニターでは必要に応じて VRR を要求します。

**モニターごとの設定**

`outputs.toml` で対象のモニターに一致する `[[output]]` に設定を追加します。

| 機能 | 設定 | 動作条件 |
|---|---|---|
| 可変リフレッシュレート（VRR） | デフォルトは `vrr = "on-demand"`。ほかに `"always"` と `"off"` を選べます。 | KMS の `vrr_capable` が有効で、EDID に現在のモードで使える VRR 範囲が必要です。デフォルトでは全画面のウィンドウが最前面にあるときなどに VRR を要求します。 |
| SDR と HDR10 | デフォルトは `hdr = false` で、通常は SDR です。`hdr = true` は自動切替より優先され、常に HDR10 を要求します。 | モニターの EDID が HDR 静的メタデータ type 1 と PQ への対応を示し、KMS がそのモードで BT.2020 RGB の 10 bit 出力を受け付ける必要があります。 |
| [HDR の自動切替](design/automatic-hdr.md) | `auto_hdr = true` で有効にします。`hdr` は省略するか `false` にします。 | 最前面でフォーカスのある全画面ウィンドウが対象です。ルートサーフェスが SDR の基準白を超える輝度を申告し、同じウィンドウが 500 ms 連続で条件を満たすと HDR10 を要求します。通常は対象がなくなってから 500 ms 後に SDR に戻ります。 |
| [ブルーノイズディザリング](design/blue-noise-output.md) | `blue_noise = true` で有効にします。 | SDR と HDR の合成出力に適用します。直接スキャンアウトとキャプチャには適用しません。 |

HDR の自動切替とブルーノイズディザリングはデフォルトで無効です。アプリごとの VRR の例外は `config.toml` の `[[vrr.rule]]` で指定します。

**描画と画面共有の設定**

次の機能は `config.toml` で有効にします。

| 機能 | 設定 | 動作条件と制約 |
|---|---|---|
| [10 bit RGB の直接スキャンアウト](design/deep-scanout.md) | `[scanout]` で `direct = true` にし、SDR には `rgb10 = true`、HDR10 には `hdr10 = true` を指定します。どちらの形式もデフォルトでは無効です。 | SDR では対象の `[[output]]` に `sdr_10bit = true` も指定します。HDR10 では映像と出力がともに PQ・BT.2020 で、色変換が不要な場合に直接表示を試みます。 |
| [HDR ハードウェアカーソル](design/deep-scanout.md) | `[cursor]` で `plane = true` と `hdr_plane = true` を指定します。デフォルトでは `hdr_plane` が無効です。 | 対応するカーソルプレーンがあり、カーソルの各ピクセルが完全に透明か不透明な場合に使えます。輪郭などに半透明の部分があれば合成します。 |
| [PipeWire の HDR 共有](design/pipewire-hdr-capture.md) | `[capture]` で `pipewire_hdr = true` を指定します。デフォルトは無効です。 | HDR10 表示中のモニターを共有する際に、10 bit で描画と読み戻しができれば PQ・BT.2020 の XR30 を候補に加えます。受信側が HDR に対応していなくても SDR を選べます。ウィンドウ共有は SDR のみです。 |

HDR10 の直接スキャンアウトでは、映像が申告した最大輝度を信頼して直接表示できるかどうかを判定します。実際のピクセルの輝度が申告値を超えていると、画面共有の開始時や終了時などに明るさが変わることがあります。

### 別のモニターと同じ画面を映す

プロジェクターなどに、別のモニターと同じ画面を映せます。DP-4 に DP-2 の画面を映すには次のようにします。

```console
$ kokectl output DP-4 mirror DP-2          # 始める
$ kokectl output DP-4 mirror off           # やめる
$ kokectl output DP-4 mirror DP-2 --save   # 始めて、outputs.toml に保存する
```

`outputs.toml` を編集するときは、ミラー先のモニターに対応する既存の `[[output]]` に `mirror` を 1 行追加します。1 台のモニターに適用されるのは、`match` の項目が最も多く一致する `[[output]]` だけです。そのため、コネクター名だけの `[[output]]` を新しく書いても使われないことがあります。

```toml
[[output]]
match = { make = "…", model = "…", serial = "…" }   # 映す側のモニター。書き換えない
mirror = "DP-2"
```

`mirror` にはコネクター名のほか、`match` と同じ書き方のテーブルも使えます。たとえば `mirror = { make = "…", model = "…" }` と指定します。

ミラー中のモニターはデスクトップから外れます。そこにあったウィンドウは残りのモニターに移り、ミラーをやめると戻ります。始めるときとやめるときは画面が一度消えます。

- 縦横比を保って拡大・縮小し、余白は黒になります。解像度、リフレッシュレート、回転、HDR は映す側の設定に従います。HDR と SDR の組み合わせでは映す側に合わせて色を変換します。VRR とティアリングは使いません。
- 元のモニターを外すと、普通のモニターに戻ります。代わりに黒い画面にするには `mirror_fallback = "black"` を追加します。つなぎ直すとまたミラーになります。残りのモニターがすべて黒くなる構成では、元のモニターをつなぐまで操作できず、画面のロックも解除できません。
- 電源は元のモニターに連動します。ミラーだけを `kokectl output … power` で消すことはできません。
- ミラーは画面共有やスクリーンショットの対象に選べません。元のモニターを選んでください。
- 自分自身やミラー中のモニター、無効にしたモニターは指定できません。`kokectl` は指定を拒否し、理由を表示します。`outputs.toml` に自分自身やミラー中のモニターを書くと、`kokewm --check-config` で見つからなくても、接続時にログへ警告を出して普通のモニターとして扱います。元のモニターを無効にしている間は、外したときと同じ扱いです。
- 同じ画面を 2 回描くため、GPU の負荷が増えます。

`kokectl outputs` でミラー先とミラー元のモニターを確認できます。仕組みは [ADR-041](adr/0041-output-mirroring.md) を参照してください。

### VRR の FPS 上限と明滅対策

`kokectl debug vrr` で出力ごとの VRR 範囲と適用状況を確認できます。FPS 上限、低 FPS 時に同じフレームを再表示するソフトウェア LFC、ちらつき対策はすべてデフォルトで無効です。

VRR の上限が 144 Hz のモニターで 3 Hz の余裕を持たせるには、対象の `[[output]]` に `vrr_limiter = true` と `vrr_headroom_hz = 3.0` を設定します。別途 FPS 上限を指定していなければ、VRR 適用中の上限は 141 FPS が目安です。

LFC の動作状況には推定値も含まれます。ドライバーがすでにフレームを再表示しているかどうか不明な場合は、ソフトウェア LFC を無効のままにしてください。ちらつき対策の選び方や設定を一時的に変更するコマンドは、[出力別の設定と診断](design/vrr-pacing.md)を参照してください。

### 4K 144 Hz で SDR と HDR を切り替えながら VRR を使う

普段は SDR で表示し、HDR ゲームを全画面でプレイするときに HDR10 に切り替える設定例です。モニター設定ファイルと `config.toml` の 2 ファイルを編集します。すでに同じセクションや項目があれば、重複して追加せずに値を更新してください。

```toml
# outputs.toml の対象モニターの [[output]] 内
mode = "3840x2160@144"
vrr = "on-demand"
hdr = false
auto_hdr = true
```

```toml
# config.toml
[outputs]
hdr_max_refresh_hz = 144
```

プロファイルで `hdr = false` にしても自動切替は使えます。手動で切り替えるには `kokectl output <出力名> hdr` に `on` `off` `toggle` のいずれかを指定します。変更が受理されると、そのセッション中は設定を再読み込みしても、対象の出力では手動指定が優先されます。

`config.toml` で指定する HDR のリフレッシュレート上限は全出力で共通です。デフォルトは 60 Hz で、自動切替にも `hdr = true` にも適用されます。モードの選択と切替には次のルールが適用されます。

- 対象の `[[output]]` で `hdr_mode` を指定していればその値を、省略していれば `mode` を使います。一致するモードがなければモニターの推奨モードを候補にします。
- SDR からの切替時に候補が上限を超えていれば、同じ解像度で上限内の最も高いリフレッシュレートを選びます。該当するモードがなければ切り替えません。
- KMS が切替を拒否した場合は元の SDR 表示を維持するか、復元を試みます。リフレッシュレートを下げて HDR への切替を再試行することはありません。

144 Hz で HDR10 に切り替わらない場合は、対象の `[[output]]` で HDR 用のリフレッシュレートだけを下げられます。たとえば 4K 120 Hz の HDR10 に対応するモニターなら、`mode = "3840x2160@144"` を残して `hdr_mode = "3840x2160@120"` を追加します。SDR は 144 Hz のままで、ほかの出力の上限も変わりません。

4K 144 Hz で HDR10 と VRR を併用できるかどうかは、モニター、接続経路、GPU、ドライバーによって異なります。設定だけでは DSC が有効かどうかは分かりません。HDR10 出力時に SDR の基準白を調整するには、対象の `[[output]]` で `sdr_white` を cd/m² 単位で指定します。

| コマンド | 確認できる項目 |
|---|---|
| `kokectl outputs` | 解像度、リフレッシュレート、SDR/HDR |
| `kokectl output status` | VRR の要求値 `wanted` と適用結果 `applied` |
| `kokectl debug frames` | [フレームの表示間隔](design/frame-latency.md) |

### 全画面表示でティアリングを許可する

ティアリングはデフォルトで無効です。VRR を有効にしても、自動では許可されません。

許可するには `outputs.toml` で対象モニターの `[[output]]` に `tearing = true` を追加します。通常は、全画面を覆うサーフェスが [Wayland の tearing-control](design/tearing-control.md) でティアリングを許可した更新に限り、対応する KMS で[非同期ページフリップ](design/atomic-async-page-flip.md)を試みます。

アプリが要求しなくてもティアリングを許可したい場合は、`kokectl debug toplevels` でアプリ ID を確認します。たとえば ID が `osu!` なら、`config.toml` の `[vrr]` に `force_tearing_for = ["osu!"]` を追加します。この設定はアプリが明示的に同期を指定した場合にも適用されます。

VRR 適用中は `config.toml` の `[vrr]` で指定した `immediate` の条件も満たす必要があります。

| 設定 | VRR 適用中の動作 |
|---|---|
| `immediate = "above-ceiling"` | デフォルト。アプリのバッファ更新頻度が VRR 上限を超えた場合だけ非同期フリップを試みます。 |
| `"always"` | VRR 範囲内でも非同期フリップを試みます。 |
| `"never"` | VRR 適用中は常に同期フリップを使います。 |

固定リフレッシュ時もティアリングを禁止するには、対象出力で `tearing = false` にしてください。

全画面に切り替えた直後の最初のフレームは同期します。KMS が非同期フリップの要求を受理しても、実際のスキャンのタイミングや遅延はドライバーによって異なります。詳しくは[判定条件と表示結果の確認方法](design/tty-immediate-vrr.md)を参照してください。

## VRAM の使用量

セッション内で次のコマンドを実行します。`watch` は Ctrl+C で止めてから次の行へ進んでください。

```sh
kokectl debug census | grep -E 'dmabuf|plane_views|clients|buffers_in_flight'
watch -n 5 "kokectl debug census | grep -E 'dmabuf|plane_views'"   # 5 秒ごとに見る(Ctrl+C で止める)
s=$(readlink ~/.local/state/kokewm/logs/latest.log); s=${s%.log}; s=${s##*-}   # 起動役の PID(ログの名の最後の数)
k=$(pgrep -P "$(pgrep -P "$s" -x kokewm-reap)" -x kokewm)                       # このセッションの kokewm
ls -l /proc/$k/fd | grep -c dmabuf                                             # kokewm が持つ dma-buf の fd の数
```

`kokectl debug census` は値が 0 の項目を省略します。

| 項目 | 見方 |
|---|---|
| `vk_smithay.dmabuf_cache` | インポート済みのバッファ。最終使用から 10 秒、512 枚または 1 GiB を目安に解放 |
| `gpu.image.imported_dmabuf` / `gpu.image.plane_views` | GPU に取り込んだ画像とビュー |
| `app.dmabuf_buffers` | クライアントが保持している `wl_buffer` の数 |
| `app.dmabuf_destroyed_alive` | クライアントの破棄後も 2 秒以上残っているバッファ。通常は 0 |
| `gpu.image.ui_text_shadow` | テキストの影に使うマスク |

## ポリシーと装飾

### ポリシーのソースディレクトリ

インストール版は既定で `config.toml` と同じ場所にある `policy/` を使います。別の場所にある C# ポリシーを使うには、`config.toml` の `[policy]` にソースのディレクトリを指定して再ログインします。`config.toml` の再読み込みや `kokectl policy restart` では切り替わりません。

```toml
[policy]
path = "my-policy"
```

- 相対パスは `config.toml` のあるディレクトリが基準です。上の例では通常 `~/.config/kokewm/my-policy/` を使います。絶対パスも指定できます。`~` や環境変数は展開されません。
- `path` を指定すると、`path = "policy"` でも既定のソースの自動コピーは行いません。ログイン前にディレクトリと `.cs` を用意し、配下の `[PolicyEntry]` は 1 つにしてください。
- `path` は `source = "policy"`（インストール版の既定）のときだけ使います。`"builtin"` と `"none"` では使いません。`watch = true`（既定）なら、指定先の `.cs` を保存すると再コンパイルします。

状態（`~/.local/state/kokewm/policy/`）とキャッシュ（`~/.cache/kokewm/policy/`）は変更前と共通です。指定先に読み込める `.cs` がない場合やビルドに失敗した場合は、変更前に正常に動作したポリシーか組み込みのポリシーが使われます。

### デコレーションを kokeWM に描かせる(`[decoration]`)(2026-12-17)

窓の題の帯と縁を、アプリ(CSD)と kokeWM(SSD)のどちらが描くかは、`~/.config/kokewm/config.toml` の `[decoration]` で決める。

```toml
[decoration]
preferred = "server"   # "client"(既定)か "server"
force = true           # 既定は false
```

- **`preferred`**: アプリもポリシーも何も言わないときの描き手。**`force` がなければ、これはほぼ効かない**: 決める順は「アプリの希望 → ポリシーの選び → `preferred`」で、既定のポリシー(C# の `WindowRules` も、ポリシーが答えないときの kokeWM 組み込みの FloatingPolicy も)は、規則が決めない窓に必ず「アプリ」(`DecorationMode.Client`)を答えるから。`preferred = "server"` だけでは、KDE の server decoration の既定の広告と、その object を作った直後に送る mode(ポリシーが答えるまで)が変わるだけ。窓ごとに kokeWM に描かせるなら、ポリシーの `WindowRule.Decoration(DecorationMode.Server)`(希望を言わないアプリにだけ効く)。
- **`force = true`**: `preferred` が、アプリの希望にもポリシーの選びにも勝つ。上の例(`preferred = "server"` と `force = true`)で、デコレーションのプロトコルを話すアプリには kokeWM がデコレーションを描く。
  - xdg-decoration のアプリ(自分で描くと希望したものも): ServerSide を送る(プロトコルが許す: 「The compositor can decide not to use the client's mode and enforce a different mode instead」)。
  - KDE の server decoration のアプリ: 求めた mode を同じ mode で返す KDE の慣例から外れ、窓を描く側の mode を伝える。KDE のプロトコルでは、言われた mode に対してアプリが別の mode を求め直してよく、行き来を防ぐのはサーバの務め(GTK 3 は、求めていない mode を言われると求め直す)なので、伝えた mode と同じ側の求めには何も返さない。たとえば `preferred = "server"` の強制では、伝えるのは object を作ったときと、伝えるべき mode が変わったとき(読み直しなど)だけで、Client や None をまた求められても送り直さない。`preferred = "client"` の強制では、None の求めは None のまま扱う(どちらもアプリ側)。強制された mode に従わないアプリは自分の題の帯を描き続けることがあり、帯が二重に見えうる。
  - `force` を書かない(既定の)ときの KDE への伝え方は前の版のまま: アプリが mode を求めた後は、求めた mode を返すだけで、ほかには何も送らない。強制をやめる読み直しのときだけ、各窓に最後に求めた mode(描く側と同じ側なら。違えば描く側の mode)を伝え直す。
  - **その窓に xdg-decoration の object も KDE の server decoration の object もないアプリ**(libadwaita のアプリなど。xdg のデコレーションを壊した窓も、KDE の object がなければ同じ)には、強制しても枠を描かない。アプリに自分の帯を描くのをやめさせる手段がなく、帯が二重になるから。全画面の窓も今までどおり枠なし。
- **読み直し**: 保存したら `~/.local/opt/kokewm/current/bin/kokewm --check-config` で `ok` を見る(前の版は `decoration.force: unknown key` と断るので、前の版に戻す前にこの行を消す)。読み直しで `[decoration]` が変われば、開いている窓もその場で決め直す(アプリがその configure を ack して commit したときに枠が付く、外れる。最大化の窓とスナップした窓は、その枠(最大化の領域、スナップの矩形)から新しいデコレーションを引いた大きさを同じ configure で求め、枠からはみ出さない)。`force` をやめると、各窓はアプリの希望(KDE は最後に求めた mode。None も求めたまま)とポリシーの選びに戻る。

### 自分のポリシーが反映されないとき

起動に失敗したソースを隔離すると、前回正常に動作したバージョンか組み込みのポリシーに切り替わります。

1. `grep 'was put aside' ~/.local/state/kokewm/logs/latest.log` と前のセッションの `koke-policy:` の行で原因を確認します。
2. `cat "$XDG_RUNTIME_DIR"/kokewm-*/policy-status.json` で読み込み先の `source`、実行中の `policy`、問題のある `problem.policy` を確認します。
3. 読み込み対象の `.cs` を修正して保存します。`[policy] watch` が無効なら再ログインします。元の内容に戻すと同じハッシュで再び隔離されます。`~/.local/state/kokewm/policy/state` は手で編集しないでください。

### タイトルに影を付ける

[テキストの影のサンプル](../policy/samples/ui-text-shadow/UiTextShadow.cs) のように、ポインターを重ねたときだけ光らせることもできます。

```csharp
new WindowTitle
{
    Colour = Colour.White,
    // ふだんは下へ 1 px の暗い影、ポインタが乗ると青い光。色とずれはばねで動く。
    TextShadows = Prop.Look(n => n.Hovered
        ? TextShadow.Of(TextShadow.Glow(Colour.FromHex("#40A0FFCC"), 8))
        : TextShadow.Of(TextShadow.Drop(Colour.FromHex("#00000066"), 3, offsetY: 1))),
    Animations = { [Prop.TextShadows] = Spring.Smooth },
}
```

`TextShadow.Drop` は影、`TextShadow.Glow` は光、`TextShadow.Outline` は縁取りです。1 ノードに 4 つまで指定できます。半径は 0–64、オフセットは ±64、spread は 0–16 です。子ノードへの継承は `TextShadow.Of()` で解除します。

1 辺が 8192 px または面積が 4 M 画素を超えるマスクは描画しません。件数は `kokectl debug ui` の `text_shadows_dropped` で確認できます。

### 最大化とフルスクリーンをクロスフェードする

ポリシーで `return policy.Build();` の前に次のルールを追加します。

  ```csharp
  policy.Animate(AnimationTrigger.State, Transition.Crossfade(TimeSpan.FromMilliseconds(300), Curve.WayfireCircle));
  ```

フルスクリーンのキー操作で `ToggleState` を呼ぶ場合は、トランジションを直接渡します。省略すると即座に切り替わります。

  ```csharp
  changes.ToggleState(focused.Id, WindowState.Fullscreen, Transition.Crossfade(TimeSpan.FromMilliseconds(300), Curve.WayfireCircle));
  ```

### アプリの後ろをぼかす

背景を半透明にしたアプリから要求があると、ウィンドウ、ポップアップ、パネルの後ろをぼかします。ポリシーの変更は要りません。`ext-background-effect-v1` と KDE の blur プロトコルに対応しています。

アプリ側でも設定が必要です。

  ```ini
  # ~/.config/foot/foot.ini
  [colors-dark]
  alpha=0.8
  blur=yes
  ```

  ```toml
  # ~/.config/alacritty/alacritty.toml
  [window]
  opacity = 0.8
  blur = true
  ```

Waybar ではバーの設定に `"blur": true` を足し、`style.css` で背景を半透明にします。

ぼかしの強さは `config.toml` で変更できます。保存するとすぐに反映されます。

  ```toml
  [effects.client_blur]
  enabled = true      # false ならアプリにも「ぼかしなし」と知らせる
  radius = 20         # 論理ピクセル。0–64。0 でぼかしなし、それ以外は 3 物理ピクセル以上に揃える
  saturation = 1.3    # 後ろの色の鮮やかさ。0–2、1 で元のまま
  ```

デフォルトの装飾はクライアント領域の下にも半透明の色を塗るので、装飾のあるウィンドウではぼけた背景が少し暗く見えます。

ぼかしの後ろやすぐ隣で動画を再生すると、動画はオーバーレイプレーンに載らず、1 フレームごとにぼかし直します。半透明のバーの下で動画を最大化したときも同じです。

ぼかしが出ない場合は次を確認します。

- アプリの背景が不透明なら、後ろは見えないのでぼかしません。装飾がクライアント領域の下を不透明に塗っている場合も、ぼかしは見えません。
- 装飾が `UiBackdrop` でクライアント領域の下までぼかしている場合は、装飾のぼかしを使います。
- 回転中のウィンドウや Expo、Cube、Switcher 内のウィンドウでは背景をぼかしません。装飾のないウィンドウでは、揺れている間や、最小化するときと閉じるときのアニメーション中もぼかしが消えます。
- ウィンドウの共有とスクリーンショットには写りません。モニターの共有には写ります。
- KDE のプロトコルだけを使うアプリは、`enabled` を `true` に戻した後に再起動します。

### 背景のぼかしが止まるとき

1 フレームで新たにぼかせる面積は、出力ごとに物理画素数の 2 倍までです。`UiBackdrop` とアプリのぼかしの合計にこの上限が適用されます。手前のウィンドウを優先し、上限を超えた部分には前回の結果を使います。背景が変わってから 250 ms 以内に更新できない場合、装飾は `Tint` だけを描画し、アプリのぼかしは消えます。

GPU 時間を測るには、ガラス越しに動画が見えるようにウィンドウを重ねます。次の例では `DP-2` を 60 秒間測定して `blur-time.txt` に保存します。出力名は環境に合わせて変更してください。

  ```sh
  kokectl effects status | grep -E '^blur|DP-2'   # 始め
  for i in $(seq 60); do
    date +%T
    cat /sys/class/drm/card*/gt/gt0/rps_act_freq_mhz 2>/dev/null   # GPU の今の周波数(MHz)
    kokectl debug frames | sed -n '/^DP-2:/,/^[^ ]/{/^DP-2:/p;/^  blur /p;/^  total /p;/^  frame .* blur /p}'
    sleep 1
  done | tee blur-time.txt
  kokectl effects status | grep -E '^blur|DP-2'   # 終わり
  grep -cE 'backdrop blur overran|past the output' ~/.local/state/kokewm/logs/latest.log
  grep -E '^  frame .* blur ' blur-time.txt | sort -u | sed -E 's/.* blur ([0-9.]+) .*/\1/' | sort -n |
    awk '{v[NR] = $1} END {if (NR) print NR " frames: p50 " v[1 + int((NR - 1) * 0.5 + 0.5)] ", p90 " v[1 + int((NR - 1) * 0.9 + 0.5)] ", max " v[NR] " ms"}'
  ```

`kokectl debug frames` の `blur` は直近 120 フレームのうち、ぼかしを実行したフレームの集計です。再利用だけのフレームは含みません。上のスクリプトは毎秒最大 5 フレームを抽出し、重複を除いて集計します。

測定した全フレームが 2 秒間連続で 1 ms を超え、かつ 24 フレーム以上になると、その出力では一時的に色だけを描きます。再試行までの時間は 10 秒から最大 80 秒まで倍増します。

## 動画再生のトラブル

### Firefox が落ちる・Meet の映像が黒い

映像が黒くなる場合は `latest.log` の `dmabuf import rejected` と `kokectl debug census` の `vk_smithay.unusable_dmabufs` を確認します。kokeWM がインポートできないバッファは黒く表示されます。

Firefox が終了した場合は、まずファイルディスクリプタの使用状況を確認します。`open files near the limit` は上限の 50 % と 75 % で WARN、90 % で ERROR になります。

  ```sh
  grep -E 'census at=|dmabuf holders|open-file limit|open files|half the dmabuf|past its cap|past its budget|ended by a protocol error|disconnecting a client' ~/.local/state/kokewm/logs/latest.log > fds-report.txt
  ```

次に、色管理のオブジェクトを作成中のまま保持していないか調べます。未完了の image description creator がクライアントごとの上限 4096 を超えると、そのクライアントとの接続が切れます。

  ```sh
  grep -E 'census at=|unfinished image description creators|too many image description creators|ended by a protocol error' ~/.local/state/kokewm/logs/latest.log > creators-report.txt
  ```

### 動画の再生中に画面が消える

動画を再生して停止し、アプリからのスリープ抑止要求が届いたか確認します。

  ```sh
  grep -E 'D-Bus face|idleness back|every idle hold|idle inhibitor|its face is not published|cannot publish the face' ~/.local/state/kokewm/logs/latest.log | tail -20
  ```

[ポータル設定](../data/kokewm-portals.conf) の `[preferred]` に `org.freedesktop.impl.portal.Inhibit=gtk` があることと、`xdg-desktop-portal-gtk` がインストール済みであることを確認します。変更後は再ログインしてください。

GTK バックエンドが GNOME セッションマネージャーのない環境で `org.freedesktop.ScreenSaver` を呼ぶかは実機で未確認です。ログの `face="org.freedesktop.ScreenSaver"` の `sender` を `busctl --user list` で引くと呼び出し元が分かります。

`org.freedesktop.impl.portal.Inhibit=none` にすると Inhibit ポータルが無効になります。ポータルに依存するアプリは画面の消灯を防げません。Wayland の idle inhibitor は対象のサーフェスが点灯中の出力に見えている間だけ有効です。

Firefox では `about:logging` で `LinuxWakeLock:5` を有効にし、`SendInhibit() WakeLockType …` で実際の経路を確認できます。

## wayvnc から操作する

kokeWM のセッション内で wayvnc を起動すると、通常の Wayland ソケットから物理キーボード・マウスと同じ seat を操作できる。kokeWM 側の追加設定は不要。security-context で隔離した接続には仮想入力を公開しない。ロックの解除にも使えるため、接続先を信頼できる相手に限り、認証と暗号化を設定する。

- 1 台だけ操作する場合は `wayvnc -o 出力名`、全体なら `wayvnc -a`。出力を指定したポインタはその出力が外れると絶対移動を受け付けなくなるので、別の出力を選び直す。
- 遠隔入力でも idle の時間を数え直し、DPMS で消えた画面を点ける。ロック中はロック画面だけを操作でき、IME とショートカットは働かない。解除後は通常のショートカットと IME が使える。VT 切り替えやポリシーの切り替えなど緊急の組は物理キーボード専用。
- 動作確認では、各画面の隅への移動、ドラッグ、縦横のスクロール、文字の変換と確定、ボタンを押したままの切断を試す。入力を無効にする `-d` は付けない。

## ポータル経由のリモート操作

デスクトップポータルの RemoteDesktop に対応したリモートデスクトップサーバーから、kokeWM のセッションを操作できます。画面共有、キーボード、ポインター、クリップボードの利用を 1 回でまとめて許可できます。`xdg-desktop-portal-gnome` が必要です。

以前のバージョンから使っている場合は、`kokewm-portals.conf` を手動で更新してください。インストーラは既存のファイルを上書きしません。`~/.config/xdg-desktop-portal/kokewm-portals.conf` があれば、`[preferred]` に次の 2 行を追加します。

```ini
org.freedesktop.impl.portal.RemoteDesktop=gnome
org.freedesktop.impl.portal.Clipboard=gnome
```

追加したらログインし直してください。この設定がないと要求が KDE のバックエンドに送られるため、操作を開始できません。

アプリが操作を要求すると、GNOME のダイアログが開きます。ここで操作を許可するかどうかと、共有する画面を選びます。許可するとリモート操作が始まります。許可している間は画面の右上に橙色の印が出ます。`[capture] indicator = "none"` でもこの印は消えません。

**手元で止めるには、物理キーボードで `Mod+Shift+F12` を押してください。** ポータル経由の操作がすべて終了し、押したままのキーとボタンも解放されます。エージェントに操作を任せていれば、その操作権も同時に取り戻せます。アプリ側から切断したときや、アプリが異常終了したときもリモート操作は終了します。

- wayvnc と同じく、ロック中はロック画面だけを操作でき、IME とショートカットは使えません。緊急操作のキーと VT の切り替えも wayvnc と同じく物理キーボード専用です。
- タッチ操作には対応していません。
- クリップボードはアプリが要求したときだけ共有します。許可した相手はロック中も含め、コピーした内容をいつでも読めます。
- ウィンドウを共有した場合も、キーはフォーカスのあるウィンドウに届きます。操作できる範囲は共有中のウィンドウに限られません。
- 共有しているウィンドウを閉じるか、共有しているモニターが外れると、操作も終了します。

操作を求めてもダイアログが出ず、すぐに失敗するときは `systemctl --user restart xdg-desktop-portal` を試してください。

## 別のマシンに入力を送る

Input Leap や Deskflow など、ポータルの InputCapture に対応したアプリを使います。画面の端からポインターを出すと、手元のキーボードとマウスで別のマシンを操作できます。`xdg-desktop-portal-gnome` が必要です。

以前のバージョンから使っている場合は、[リモート操作](#ポータル経由のリモート操作)と同じように `kokewm-portals.conf` に次の行を追加し、ログインし直してください。`Clipboard` の行がすでにあれば、`InputCapture` だけを追加します。

```ini
org.freedesktop.impl.portal.InputCapture=gnome
org.freedesktop.impl.portal.Clipboard=gnome
```

アプリが画面の端を使い始めると、GNOME のダイアログが開きます。許可した後、アプリが設定した端からポインターを出すと、以後のキーボードとマウスの入力はすべて相手のマシンに届きます。

その間は画面の右上に橙色の印が出ます。手元のウィンドウとショートカットには何も届きません。ペンタブレットの入力は相手に送れず、その間は手元でも使えません。

**手元に戻すには、物理キーボードで `Mod+Shift+F12` を押してください。** 相手のアプリが応答しなくても操作を取り戻せます。通常は相手の画面の端からポインターを戻せば、アプリが入力を返します。

`Mod+Shift+F12` で戻した後は、アプリが再び有効にするまでポインターは画面の端を越えません。約 1 秒で自動的に有効にするアプリもあるので、続けて使わないならアプリを止めてください。

- `Ctrl+Alt+F1`〜`F12` を押すと、操作が手元に戻ってから VT が切り替わります。それ以外のキーは、ほかの緊急操作のキーも含めて相手に届きます。
- 画面のロック、サスペンド、モニター構成の変更でも操作が手元に戻ります。モニター構成が変わると、アプリが画面の端を設定し直すまで使えません。
- 使えるのは、外側に別の画面がない端だけです。モニター同士の境界は使えません。
- 端を越える前から押していたキーは、押し直すまで相手に届きません。`Mod+Shift+F12` と `Ctrl+Alt+F1`〜`F12` は、押したまま越えても有効です。
- ボタンを押している間やドラッグの途中、アプリがポインターを固定している間、エージェントに操作を任せている間は、ポインターが画面の端を越えません。
- クリップボードに対応しているアプリでは、マシン間でコピーと貼り付けができます。ダイアログでは共有がデフォルトでオンになっているので、共有しない場合はオフにしてください。アプリが内容を読み書きできるのは、別のマシンに入力を送っている間だけです。

## エージェントに操作を任せる

操作を取り戻すには、画面上部の「取り戻す」を押します。**すべての操作権を取り戻すには、物理キーボードで `Mod+Shift+F12` を押します。** このキーの組み合わせで[ポータル経由のリモート操作](#ポータル経由のリモート操作)も終了します。通常のクリックでは操作権は移りません。wayvnc からは許可も取り戻しもできないので、手元で操作できる環境で使ってください。

デフォルトでは無効。使うには `config.toml` に次のように書いて保存する。ログインし直す必要はない。`false` に戻すと、許可中の操作と閲覧もその場で終わる。

```toml
[agent]
control = true
```

kokeWM の起動時に環境変数 `KOKEWM_AGENT_CONTROL` が `1` か `0` なら、設定ファイルより優先する。

操作を任せると、対象アプリでのファイル操作やコマンド実行もできる。信頼できるエージェントを選び、まずはウィンドウを 1 つだけ指定する。

次の例は入力を送らず、60 秒間だけ接続を維持する。動作確認には `/usr/bin/bwrap` と名前空間を作る権限が必要。

```sh
kokectl agent run -- sh -c 'sleep 60'
```

別のターミナルで接続番号とウィンドウ ID を調べる。例の `5` と `00000001.1` は実際の値に置き換える。

```sh
kokectl agent list
kokectl debug toplevels
kokectl agent offer 5 --window 00000001.1
```

全モニターを任せる場合は最後の行を `kokectl agent offer 5 --desktop` に替える。

画面上部に申請が出たら、接続番号、PID、対象、入力に使う seat、許可する内容を確認し、「操作を許可」か「拒否」を押す。ほかの許可が終わる場合は、一覧の該当する行に「終了予定」が付き、ボタンは「切り替えて許可」になる。表示直後の 0.5 秒間は許可を受け付けない。申請は 30 秒、許可は最長 5 分で切れる。接続を閉じても操作権が戻る。

パネルの言語はロケールに従い、日本語以外では英語になる。フォントの準備中や、フォントが見つからない場合は、英語の簡易表示に変わる。ボタンは `Allow control` `Deny` `Take back` などになるが、同じように操作できる。ラベルの対応は[操作権の仕様](design/agent-control.md#ボタンのラベル)を参照。

エージェントの操作位置には、パネルと同じ番号の付いた[矢印](design/agent-control.md#エージェントのカーソル)が出る。青緑はウィンドウ、オレンジはデスクトップ全体の操作を表す。ボタンを押すと矢印の先に輪が付く。ユーザーのポインターは別に動かせる。

エージェントが接続時に名前を付けると、パネルと矢印の番号の後ろに表示する。名前は自己申告なので、見分けるには番号と PID を使う。

操作を任せたままウィンドウを動かすには、ウィンドウ上部の「操作中」の表示にポインターを合わせ、手の形に変わったら左ドラッグする。隣の「取り戻す」を押すと操作権が戻る。表示がないときも、`Mod`（既定は `Super`）を押しながらウィンドウ内を左ドラッグできる。デスクトップ全体を任せている場合は、先に操作権を取り戻す。

エージェントの入力は、ユーザーの入力と同じようにアプリに届く。そのため、同じアプリの別ウィンドウをユーザーが操作すると、エージェントの入力は止まる。ポインターとキーボードのフォーカスをそのアプリから外すと再開できる。

同じアプリを同時に使いたい場合は `--seat separate` を付け、エージェント専用のキーボードとポインターで入力する。

```sh
kokectl agent offer 5 --window 00000001.1 --seat separate
```

- アプリが対応していなければ、許可した後に通常の方法に切り替わる。入力に使う seat は、画面上部の一覧で `existing seat` か `separate seat` かを確認できる。
- デスクトップ全体を任せる場合は切り替わらない。対応していないアプリには入力が届かない。
- GTK アプリと Firefox は、専用のキーボードとポインターができた後に起動したものだけが対応する。初めて `--seat separate` を許可した後に、アプリを起動し直す。

**`--seat separate` を一度許可すると、専用のキーボードとポインターはログアウトするまで残り、X11 アプリ以外のすべてのアプリから見える。** 最後に追加されたものだけを使うアプリでは、自分の入力が届かなくなったり、コピーや日本語入力ができなくなったりする可能性がある。`xwayland-satellite` を自分で起動している場合は、X11 アプリと Wayland アプリの間でコピーと貼り付けもできなくなる。どちらもログインし直すと元に戻る。[詳しい影響](design/agent-control.md#専用の-seat-を作った後の影響)も参照。

ウィンドウを指定した場合は、許可後 5 秒以内に表示と両デバイスの準備が整わなければ委任を解除する。Xwayland は対象外。画面共有は別に設定する。対応条件と入力の送り方は[操作権の仕様](design/agent-control.md)と `man kokectl` を参照。

### コマンドで 1 操作ずつ任せる

画面の閲覧と操作は別々の許可になる。閲覧の申請では、許可ボタンが「閲覧を許可」、許可後のボタンが「閲覧を終了」になる。`--screen` と `--input` の両方を指定すると、先に閲覧、許可後に操作の申請が表示される。閲覧を拒否すると、操作は申請しない。

```sh
h=$(kokectl agent open --window 00000001.1 --screen --input --name 'My agent')
kokectl agent wait "$h" --for active
seen=$(kokectl agent observe "$h" -o window.png)
kokectl agent click "$h" 420 180 --observation "$seen"
kokectl agent type "$h" 'hello'
kokectl agent close "$h"
```

`--observation` を付けると、座標は画像のピクセルになる。撮影後にクリック位置のウィンドウが閉じたり別のウィンドウに隠れたりした場合は、入力を送らずに失敗する。もう一度 `observe` で確認してから操作する。

`open` は接続を保持するプロセスを残し、パネルにはその PID が表示される。`close`、パネルでの取り戻し、期限切れのいずれかですべての許可がなくなると終了し、自動では再申請しない。ハンドルを知っている同じユーザーのプログラムは、許可が続く間そのハンドルで操作できる。終了後のコマンドは失敗し、拒否、取り戻し、期限切れなどの[理由](design/agent-control.md#委任が終わった理由)を表示する。

デスクトップと分けて動かす場合は、専用の kokeWM を起動して `--session` で指定する。

```sh
s=$(kokectl agent session create --headless --size 1280x800)
kokectl agent session launch "$s" -- foot
h=$(kokectl agent open --session "$s" --desktop --screen --input)
kokectl agent session close "$s"
```

`--headless` では起動した側が所有者になるため、画面での許可は不要。`--nested` は開いたウィンドウの中で許可する。指定したセッションに接続できなければ失敗し、普段のデスクトップには接続しない。

## アプリのグローバルショートカット

通話アプリのプッシュトゥトークや録画ソフトの開始と停止を、別のウィンドウを使っている間もキーで操作できます。アプリがポータルの GlobalShortcuts に対応している必要があります。

### 準備

`~/.config/xdg-desktop-portal/kokewm-portals.conf` が以前の版のままだと、アプリの要求が KDE のバックエンドへ送られて何も起きません。`[preferred]` に次の行を追加して、ログインし直してください。行が足りなければ、インストール時と起動時のログにも `note:` で表示されます。

  ```ini
  org.freedesktop.impl.portal.GlobalShortcuts=kokewm
  ```

AUR 版の `/usr/share` の設定をそのまま使っている場合、この作業は不要です。ただし、`~/.config/xdg-desktop-portal/` などに `portals.conf` を自分で置いていると、そちらの指定が先に使われることがあります。`note:` はこのファイルを調べません。

開発版では、インストーラが `~/.local/share/xdg-desktop-portal/portals/kokewm.portal` にリンクを作ります。xdg-desktop-portal はこのファイルで kokeWM のバックエンドを見つけます。

### キーを割り当てる

1. アプリを起動し、設定画面でグローバルショートカットを有効にします。
2. ターミナルで ID を調べます。

  ```sh
  kokectl shortcuts list
  ```

  ```text
  [global_shortcuts."org.example.Talk"] # running
    "push-to-talk": no keys (it asks for CTRL+ALT+t) - Push to talk
    "toggle-mute": no keys - Toggle mute
  ```

3. 表示された見出しと ID を `config.toml` にコピーし、キーを指定します。保存するとすぐに反映されます。

  ```toml
  [global_shortcuts."org.example.Talk"]
  push-to-talk = { key = "F13", consume = false }
  toggle-mute = "Ctrl+Alt+M"
  ```

キーの書き方は `[bindings]` と同じで、`F13` のように修飾キーのない単独のキーも使えます。

| 書き方 | 動作 |
|---|---|
| `"F13"` | キーをアプリのショートカットだけに使います。ウィンドウには届きません。 |
| `{ key = "F13", consume = false }` | ウィンドウにも届きます。Shift などを一緒に押していても反応し、`Control_R` のような修飾キーだけの指定もできます。 |
| `{ key = "F13", when_inhibited = true }` | リモートデスクトップやゲームがショートカットを抑止している間も反応します。 |
| `"none"` | キーを割り当てません。 |

ゲーム中のプッシュトゥトークには `{ key = "...", consume = false, when_inhibited = true }` が向いています。文字キーを `consume = false` なしで指定すると、その文字を入力できなくなります。

`[global_shortcuts]` に `auto_assign = true` と書くと、設定のないショートカットにアプリが希望するキーを割り当てます。対象は Super を含むか、Ctrl と Alt の両方を含む組み合わせです。kokeWM またはポリシーが使っているキーは対象外です。デフォルトでは無効です。

### 反応しないとき

- `kokectl shortcuts list` にアプリが出ない場合は、「準備」で追加した行を確認してからアプリを起動し直します。それでも出なければ、下の「一覧にアプリが出ない場合」を見てください。
- `no keys` の後に理由が出る場合は、`[bindings]` か kokeWM の緊急操作が同じキーを使っています。別のキーに変えてください。
- キーが割り当て済みなのに反応しない場合は、書き方を確認します。競合の判定にはキーの名前と修飾キーを使います。`code:67` のようなキーコードや、`Mod+Shift+1` のバインドに対する `Mod+Shift+exclam` のような別の書き方では、競合していても理由が出ません。

  また、`Ctrl+Alt+plus` のように Shift が要る記号は、US 配列や JP 配列では `consume = false` にしないと反応しません。`auto_assign` で割り当てたキーにも同じことが起こります。
- 次の場合は反応しません。
  - ロック中
  - 概要表示モードの間
  - スクリーンショットの対象を選んでいる間
  - エージェントにデスクトップを任せている間と、エージェントに任せたウィンドウにフォーカスがある間
  - [別のマシンに入力を送っている](#別のマシンに入力を送る)間
- wayvnc などの仮想キーボードやポータル経由のリモート操作でキーを押しても反応しません。

アプリの画面からキーを変えようとしても、kokeWM には設定画面がないため、`config.toml` を案内する 1 行がログに出るだけです。ショートカットを受け取ったアプリが自分のウィンドウを前面に出すこともできません。

設計は [ADR-037](adr/0037-global-shortcuts-portal.md) にあります。

#### 一覧にアプリが出ない場合

アプリがポータルを使わず、X11 でキーを読んでいる可能性があります。

ポータルに対応したアプリでも、ポータルがアプリの ID を特定できないと要求が拒否され、kokeWM には届きません。Flatpak 以外のアプリでは、次のどちらかに該当すれば ID が決まります。

- アプリが自分で ID をポータルに登録します。
- `app-` で始まる systemd ユニットでアプリが動いていて、ID と同じ名前の `.desktop` ファイルがあります。kokeWM の `[[startup]]`、ポリシー、ターミナルから起動したアプリは、このユニットに入りません。

登録するかどうかはアプリによって違います。Chromium と Electron 40 以降のバイナリには、登録用のインターフェースと GlobalShortcuts の両方の名前がありました。Electron 35〜39 には GlobalShortcuts の名前しかないため、起動する側が ID を与えないと使えないはずです。どちらも名前の有無を調べただけで、動作は確認していません。

登録しないアプリは、次のように起動すると使える可能性があります。**この方法は未確認です。** `<ID>.desktop` がインストールされている必要があります。

  ```sh
  systemd-run --user --scope --unit=app-<ID>-1 <コマンド>
  ```

## 画面共有

### 共有する画面を選べないとき

1. `config.toml` の `[session]` で `import_environment` を省略するか `true` にします。TTY と GDM ではデフォルトで systemd と D-Bus にセッション環境を渡します。ネストと headless ではホスト環境を変更しません。
2. `systemctl --user is-active graphical-session.target` が `active` を返すことを確認します。起動に失敗した場合は `grep graphical-session ~/.local/state/kokewm/logs/latest.log` で原因を調べます。
3. `kokewm-portals.conf` を確認します。付属の設定では画面共有とスクリーンショットに GNOME のバックエンドを使います。リモート操作、別のマシンへの入力の送信（InputCapture）、この 2 つが使うクリップボードも GNOME が担当します。Inhibit には GTK、グローバルショートカットには kokeWM 自身、それ以外には KDE のバックエンドを使います。

`graphical-session.target` と `graphical-session-pre.target` に登録したユーザーサービスも起動します。`xwayland-satellite.service` が有効だと `[xwayland]` で起動したプロセスと重複する場合があります。`systemctl --user list-dependencies graphical-session.target` で確認できます。

開発版のインストーラは XDG の設定・データディレクトリに `kokewm-portals.conf` がない場合のみ、`$XDG_CONFIG_HOME/xdg-desktop-portal/` にコピーします。`XDG_CONFIG_HOME` が未設定か相対パスなら `~/.config/xdg-desktop-portal/` を使います。開発用の `XDG_DESKTOP_PORTAL_DIR` は参照しません。

書き込みに失敗しても本体はインストール済みです。ログのコマンドに従って手動でコピーしてください。標準のパスなら `install -D -m 644 data/kokewm-portals.conf ~/.config/xdg-desktop-portal/kokewm-portals.conf` です。既存の設定があると上書きするため、先に確認してください。

### ポリシーのカーソルを共有する

[カーソルのサンプル](../policy/samples/ui-cursor/UiCursor.cs) のようにポリシーで描いたカーソルを共有する場合、`config.toml` の `[capture]` で表示方法を選べます。

  ```toml
  [capture]
  policy_cursor = "embed"
  ```

カーソルをメタデータで渡す形式では、次のように動作します。

| `policy_cursor` | モニター共有 | ウィンドウ共有・ext-image-copy のカーソル |
|---|---|---|
| `"theme"`（デフォルト） | テーマのカーソル | テーマのカーソル |
| `"embed"` | ポリシーのカーソルを映像に合成 | テーマのカーソル |
| `"image"` | アプリがポリシーのカーソル画像を描画 | 同左 |

1. 設定を保存します。共有を再開しなくても次のフレームから反映されます。カーソルを埋め込む形式と非表示の形式には影響しません。
2. 共有中のログを確認します。

     ```sh
     grep -E 'the policy cursor in captures|a screen cast (started|stopped|ended)' ~/.local/state/kokewm/logs/latest.log | tail -4
     ```

## ほかの機械で使う

継続的にテストしている GPU は Intel Arc A770 です。AMD RX 7900 XTX と Intel UHD 620 向けの修正もありますが、両機種での日常利用は未検証です。マルチ GPU、GLES、NVIDIA は対象外です。

ランチャーは番号が最も小さい render node のカーネルドライバを確認します。i915 と xe なら `intel_icd.json`、amdgpu なら `radeon_icd.json` を選びます。対応するマニフェストが見つからない場合やその他の GPU では Vulkan ローダーに任せます。

- `VK_DRIVER_FILES` または `VK_ICD_FILENAMES` に空でない値があれば、その指定を優先します。`VK_ERROR_INCOMPATIBLE_DRIVER` が出たら `kokewm-session: vulkan driver:` の行を確認してください。
- AMD では LINEAR バッファを使います。`a vblank without a timestamp; it is timed by now` は時刻のないイベントを受け取ったという情報ログです。
- `rendering a frame failed` が続く場合は、切り分けのために `config.toml` でオーバーレイを無効にできます。

    ```toml
    [scanout]
    overlay = false
    ```

    保存後に `~/.local/opt/kokewm/current/bin/kokewm --check-config` を実行してください。GPU の負荷と消費電力が増える場合があります。フルスクリーンのダイレクトスキャンアウトは引き続き使えます。

## 共有するウィンドウの外観

デフォルトの `window_decoration = "frame"` では、タイトルバーと枠も相手に見えます。ウィンドウの影、装飾のシェーダ、背景のぼかしは含みません。文字の影とガラスの色は残ります。HDR など色変換が必要なウィンドウには装飾が付きません。

ウィンドウを最小化したり別のワークスペースへ移したりしても共有は続きます。内容だけを共有するには `config.toml` で次のように指定します。

  ```toml
  [capture]
  window_decoration = "none"
  ```

変更後のログで設定と共有状態を確認できます。

  ```sh
  grep -E 'a screen cast started|the window decoration in shares|share shows it without' ~/.local/state/kokewm/logs/latest.log | tail -4
  ```

### 共有中のウィンドウに目印を付ける

`DecorationState.Captured` はウィンドウ単位の共有が 1 秒続くと有効になり、最後の共有が終わってから 3 秒で解除されます。モニター共有やポータルのスクリーンショットは対象外です。長時間のプレビューでも有効になるため、共有の有無を確かめる唯一の手段には使えません。

次の例では共有中の枠を赤くします。枠の色は共有映像にも反映されます。影として描いた光はウィンドウ共有には入りません。`Insets` から `Captured` を読むと例外になります。

  ```csharp
  sealed class Framed : DecorationComponent
  {
      static readonly UiColor Active = Colour.FromHex("#3584E4FF");
      static readonly UiColor Inactive = Colour.FromHex("#9A9996FF");
      static readonly UiColor Shared = Colour.FromHex("#E81123FF");

      protected override Insets Insets(DecorationState s) => new(28, 1, 1, 1);

      protected override Node Build(DecorationState s) => new ResizeFrame(band: 4)
      {
          BorderWidth = 1,
          // 赤い縁: この窓そのものが共有されている間。
          BorderColour = s.Captured ? Shared : s.Focused ? Active : Inactive,
          // 影として描いた光: 枠の共有は影を切るので、画面にだけ出る。
          Shadows = s.Captured ? Shadow.Of(Shadow.Drop(Colour.FromHex("#E81123CC"), 10)) : Shadow.Of(),
          Children = [new ClientArea { Grow = 1 }],
      };
  }
  ```

目印が切り替わったタイミングはログで確認できます。

  ```sh
  grep -E 'a shared window wears its look|a window no longer shared puts its look off' ~/.local/state/kokewm/logs/latest.log | tail -4
  ```

## ウィンドウのスクリーンショット

`kokectl screenshot window` はウィンドウ、ポップアップ、枠、影を透過 PNG に保存します。`--no-shadow` でウィンドウの影を除いても文字の影は残ります。背景のぼかしと装飾のシェーダは写りません。アプリ自身が装飾する場合やフルスクリーン、色変換が必要な場合は kokeWM の枠が付きません。

`config.toml` の `[bindings]` に次の設定を追加すると、`Alt+Print` でフォーカス中のウィンドウを撮影できます。

  ```toml
  "Alt+Print" = { spawn = ["bash", "-c", "f=~/Pictures/window-$(date +%Y%m%d-%H%M%S).png; kokectl screenshot window --focused -o \"$f\" && wl-copy < \"$f\""] }
  ```

ファイルの保存に成功したときだけクリップボードにコピーします。シェルから実行する場合は先に `$f` に保存先を設定してください。

  ```sh
  kokectl screenshot window --focused -o "$f" && wl-copy < "$f"
  ```

- 別のウィンドウを指定するには、`kokectl debug toplevels` で ID を調べて `kokectl screenshot window --id 0000002a.7 -o shot.png` のように実行します。
- 同じ UID で IPC ソケットにアクセスできるプロセスは、最小化中や別ワークスペースのウィンドウも撮影できます。ロック中の新規撮影は拒否されます。ロック前に読み出した画像は取得されるか 30 秒経過するまで残ります。
- 保存先に既存ファイルやシンボリックリンクがあれば置き換えます。パーミッションは umask に従います。自分だけが読めるようにするには `umask 077;` をコマンドの先頭に付けます。
- 1 枚の上限は 32 Mi 画素です。`$XDG_RUNTIME_DIR/kokewm-<display>-shots/` に一時ファイルが 32 枚または 256 MiB あると、新規撮影を拒否します。
- 撮影中はキャプチャのバッジが表示され、その間はダイレクトスキャンアウトが止まります。`[capture] indicator = "none"` ではバッジは表示されません。ただし、リモート操作中や別のマシンに入力を送っている間は、`"none"` でも橙色のバッジが表示され、ダイレクトスキャンアウトも止まります。

撮影に失敗したら次のログを確認します。

  ```sh
  grep -E 'a window screenshot is (asked|refused|written)|a window screenshot failed' ~/.local/state/kokewm/logs/latest.log | tail -4
  ```

## 描画の負荷

`kokectl debug frames` で出力ごとの再描画回数とフレームの処理結果を確認します。

  ```
  DP-2: 120 frames, GPU times of 118
    output 3: damage in 812 of 5021 iterations (commit 640, scene 12, cursor 150); animation asks 7, frame-callback asks 30; 900 attempts: 70 submitted, 826 skipped, 4 failed; 17 wl_outputs bound
  ```

`damage` は再描画が必要になったループの回数です。複数の原因が重なると内訳の合計が回数を超えます。`attempts` の内訳は画面への送信が `submitted`、変更なしが `skipped`、キャプチャのみが `captured`、失敗が `failed` です。

画面が静止しているときに負荷が高ければ、次のコマンドで 60 秒間の差を比較します。

  ```sh
  kokectl debug frames | grep '^  output '; sleep 60; kokectl debug frames | grep '^  output '
  ```

## キーでワークスペースを切り替えたときにカーソルを移す(段 6)

SDK 6 の `Changes.WarpCursor` で、移動先をデスクトップ全体の論理ピクセルで指定できる。たとえば、キーの処理で出力 `output` (`OutputInfo`) にワークスペース `target` (`GroupId`) を表示して、その画面の中央に移すには、同じ `Changes` に二つの命令を足す。

```csharp
if (output.ActiveGroup != target)
{
    var r = output.Rect;
    changes.ActivateGroup(output.Id, target)
           .WarpCursor(new Point(r.X + r.Width / 2, r.Y + r.Height / 2));
}
```

パネルを除いた中央なら `output.Usable` を使う。負の座標や小数も使える。画面の外や隙間なら一番近い画面の内側に収める。出力がないとき、ポインタがまだ入っていないときや外に出た後、画面ロック中、ボタンを押している間、ドラッグやメニューの掴み、ポインタの固定や移動範囲の制限、概観やスクリーンショットの選択中は移さない。段 5 以下の接続でもワークスペースの切り替えは届くが、カーソルは移さない。

移動だけでキーボードのフォーカスは変わらない。下の窓が変われば `HoverCause.Scene` で知らせる。これに応じてまた移すと往復しかねないので、キーの処理でだけ移す。既定のポリシーの動きは変わらない。

## タイルのポリシーで窓に「タイルされている」と伝える(段 6)

SDK 6 の `Changes.SetTiled` で、窓のクライアントに xdg-shell のタイルの辺(`tiled_*`)を伝えられる。GTK、Qt、Electron などは伝えた辺の影や角の丸みを外し、与えた大きさをそのまま取る。Sway のように出力の使える範囲を左右に分けて並べるなら、置き場と一緒に辺を足す。

```csharp
var u = output.Usable;
var half = u.Width / 2;
changes.SetTiled(left.Id, TiledEdges.All).Place(left.Id, new Rect(u.X, u.Y, half, u.Height))
       .SetTiled(right.Id, TiledEdges.All).Place(right.Id, new Rect(u.X + half, u.Y, u.Width - half, u.Height));
// 浮かせる窓は辺を外す。
changes.SetTiled(floating.Id, TiledEdges.None);
```

画面の端だけを辺にするなら `new TiledEdges(Top: true, Bottom: true, Left: true, Right: false)` のように書く。新しい窓は `Reply.Manage` の `Tiled` で、最初の configure から伝えられる(`new Reply.Manage(x, y, size, WindowState.Normal, true, DecorationMode.Client) { Tiled = TiledEdges.All }`)。

- 同じ `Changes` の `SetTiled` と `Place` は、順によらず 1 つの configure で届く。辺が前と同じなら何も送らない。`SetTiled` は世界にある窓には毎回送られる(世界は辺を持たない)。
- 辺はポリシーが別の辺を言うまで窓に残る。最大化と全画面の間は伝えず、戻るとまた伝える。スナップの区域に落とした間はスナップの辺になり、ドラッグで外すとポリシーの辺に戻る。ユーザーの移動や大きさ変えでは変わらないので、窓を浮かせるならポリシーが `TiledEdges.None` を送る。
- kokeWM の装飾の状態 `SnappedLeft` などもこの辺を映すので、スナップした窓と同じ見た目になる。装飾が辺で縁を外すとき(`UiDecorationGlass` の左右の縁のように `Snapped*` で insets を変える装飾)、窓の枠はそのままで、クライアントには新しい縁の内側の大きさを求める(辺だけを変えた `SetTiled` でも)。
- 段 5 以下の接続では送られない(ホストが外して一度警告する)。既定のポリシーの動きは変わらない。

## フォーカス

### マウスに追従させる

ポリシーの `Create` で `Build()` の前に 1 回だけ指定します。

  ```csharp
  // Create の中、Build() の前に(policy は今の PolicyBuilder)。
  // Sway の focus_follows_mouse yes: ポインタが別の窓へ動いたら、その窓にフォーカス。
  policy.FocusFollowsMouse(FocusFollowsMouseMode.Yes);
  ```

`Yes` はポインターが別のウィンドウへ移ったとき、`Always` はフォーカスのない同じウィンドウ内で動いたときにもフォーカスします。`raise: true` を追加すると手前に移動します。

フォーカスを変えずに手前へ移動するには、代わりに `OnPointerHover` を使います。ウィンドウの重なりが変わるだけでも `Scene` が発生するため、ここでは `Motion` に限定します。

  ```csharp
  policy.OnPointerHover((changes, hover) =>
  {
      // Motion でだけ上げる。Scene(場面の変わり)で重ねを変えると、その下の窓がまた知らされて
      // はね返りうる。
      if (hover.Cause == HoverCause.Motion
          && changes.World.Window(hover.Window) is { } window
          && changes.World.Shows(window))
          changes.Raise(window.Id);
  });
  ```

### タスクバーや通知からウィンドウを開く

Waybar の `wlr/taskbar` では `on-click` に `minimize-raise` を指定できます。ポリシーが復元を許可すると、最小化していたウィンドウにフォーカスが移ります。モーダルダイアログを開いているウィンドウは選択中の表示にならないので、`minimize-raise` では最小化できません。タイトルバーのボタンを使ってください。

デフォルトの `Activation.FromFocused` では、フォーカスを持たない mako の通知をクリックしてもフォーカスが移りません。通知やパネルをクリックしたときにも許可する場合は、ポリシーの `AllowActivation` を変更します。複数指定すると最後の設定が有効です。

  ```csharp
  // Create の中、Build() の前に(policy は今の PolicyBuilder)。
  // 今クリックした通知やパネルからもフォーカスを渡す(段 5)。
  policy.AllowActivation(Activation.FromFocusedOrClicked);
  ```

この設定では、クリックで作成したトークンを 30 秒間何度でも利用できます。通知が消えた後や別の入力をした後でも、トークンを受け取ったアプリがフォーカスを取得できます。有効期間内に受け付けた要求は、ロック解除やウィンドウの表示まで保留され、30 秒を過ぎてから反映される場合があります。

フォーカスが移らないときは、アプリが通知のトークンを使っているかと、次のログを確認してください。

  ```sh
  grep "an activation" ~/.local/state/kokewm/logs/latest.log
  ```

### 開いているダイアログにフォーカスを移す

アプリがモーダルダイアログを指定している場合、親ウィンドウをクリックするとダイアログにフォーカスが移ります。タスクバーやウィンドウ切り替えで親を選んだ場合も同じです。クリック自体は親にも届くので、タイトルバーのボタンや移動はそのまま使えます。

`Alt+Tab` と `Alt+Escape` では、同じ画面にモーダルダイアログを開いている親を飛ばして次のウィンドウに進みます。クリックや切り替えで選んだダイアログを閉じると、親にフォーカスが戻ります。

ダイアログを最小化しているときや、別のワークスペースにあるときは、親にフォーカスします。ポリシーが `Focus` で親を選んだ場合もそのままです。`FocusFollowsMouseMode.Always` では、親をクリックした後に親の中でポインターを動かすと、親にフォーカスが戻ります。モーダルの指定に対応していないアプリの動作は変わりません。

## ベルが鳴ったときの表示

ターミナルなどのアプリがベルを鳴らすと、そのウィンドウの枠が一瞬光ります。ウィンドウを特定できないときは、ポインターのある画面の縁が光ります。音は鳴りません。xdg-system-bell に対応したアプリが対象です。

`config.toml` で変更できます。保存すると反映されます。

  ```toml
  [bell]
  # 光らせない場合は false。
  visual = true
  # ベルが鳴ったときに起動するコマンド。省略すると何も起動しない。
  command = ["pw-play", "/usr/share/sounds/freedesktop/stereo/bell.oga"]
  ```

- 続けて鳴らしても、1 つのアプリにつき 0.5 秒に 1 回だけ反応します。コマンドは全体でも 0.5 秒に 1 回までで、前のコマンドが終わるまで次は起動しません。
- 画面のロック中は光らず、コマンドも起動しません。
- 全画面のウィンドウの後ろにあるウィンドウや、最小化したウィンドウ、表示していないワークスペースのウィンドウは光りません。コマンドは起動します。
- 光は画面共有やスクリーンショットには入りません。
- 背後のウィンドウでベルが鳴っても、タスクバーの表示は変わりません。印を残したい場合は、次の `OnBell` で処理してください。

## アプリが付けたタグとベルをポリシーで使う(段 7)

SDK 7 では、アプリが xdg-toplevel-tag で付けた識別子と説明、モーダルダイアログかどうかを配置の規則に使えます。

```csharp
// Create の中、Build() の前に(policy は今の PolicyBuilder)。
policy.OnBell((changes, window) =>
{
    // 後ろのウィンドウが鳴ったら手前に出す。フォーカスは動かさない。
    if (window is { } id)
        changes.Raise(id);
});
```

- `WindowInfo` と、新しいウィンドウの `NewWindow` に `Modal` `ToplevelTag` `ToplevelDescription` があります。`WindowInfo.Tag` はポリシーが自分で付ける値で、アプリが付ける `ToplevelTag` とは別です。
- `ToplevelTag` は 128 バイト、`ToplevelDescription` は 256 バイトまでで、超えた分は切り捨てます。ウィンドウを閉じるか、アプリが表示を取り下げると消えます。
- [前回の場所に戻る](#アプリを起動し直したときにウィンドウを元の場所へ戻す)ウィンドウでは、位置、サイズ、状態、ワークスペースの復元時に、`ToplevelTag` などで決めた規則より記録が優先されます。
- `NewWindow` の値は、アプリが最初のコミットの前に設定した場合だけ入ります。後から設定した値は `WindowInfo` で受け取れます。値が変わっただけでは `OnWindowChanged` は呼ばれず、次の呼び出しの `World` に反映されます。
- `OnBell` はロック中のベルや、`visual = false` のときのベルでも呼ばれます。ウィンドウが分からなければ `window` は `null` です。
- Tier 6 以下の接続では、値は空のままで `OnBell` は呼ばれません。

## GPU が停止したとき

ドライバがデバイスロストを通知すると、kokeWM は GPU デバイスの再作成を試みます。復旧に成功すればウィンドウとアプリを維持したまま操作を再開できます。

次の場合はセッションが終了し、GDM に戻ります。

- カーネルが 2 秒以内に以前の GPU 処理の完了を通知しない
- デバイスを再作成できない
- 再作成から 10 秒以内に画面が表示されない
- 60 秒以内に 3 回目のデバイスロストが起きる

試用中のエフェクトとシェーダはそのセッション中は隔離されます。`kokectl effects reset` で解除できます。試用を終えたものは隔離されません。

  ```sh
  grep -E 'gpu (lost|recover)' ~/.local/state/kokewm/logs/latest.log
  journalctl -k -b | grep -E 'GPU HANG|reset|wedged'
  ```

`gpu recovered` または `gpu recovery failed` の時刻と、カーネルログの `GPU HANG`、`reset`、`wedged` を照合します。

## 更新とロールバック

### AUR 版の更新

`pacman -Q kokewm-git` でインストール済みの版がわかる。`pacman -Syu` だけでは AUR 版は更新されない。AUR の `PKGBUILD` が変わっていなくても、GitHub の `main` の変更を取り込むにはビルドし直す。

前の版に戻せるようにしておくには、更新前にビルド先や AUR ヘルパーのキャッシュにあるパッケージファイルを別の場所に保存する。`pacman -Qp <ファイル>` で名前と版がインストール済みのものと一致することを確かめる。

- `yay` なら `yay -S --rebuild kokewm-git`、`paru` なら `paru -S --rebuild=yes kokewm-git` で再ビルドして入れ直す。
- 手で更新するなら [初回と同じ手順](../README.md#クイックスタート) で AUR のリポジトリを新しいディレクトリにクローンし、`PKGBUILD` を確認して `makepkg -si` を実行する。

更新後はログインし直してください。前の版に戻すには、手元に保存した信頼できる旧版のパッケージファイルを 1 つ選び、`sudo pacman -U` にそのパスを渡します。依存関係を確認してから再インストールし、再びログインします。

`scripts/install-session.sh --rollback` は開発版専用です。前の版が対応していない設定は、[開発版の注意](#開発版の更新)に従って先に削除してください。

### 開発版の更新

```sh
git pull   # など。入れたいコミットにしてから
scripts/install-session.sh                    # チェックアウトの HEAD を入れる
scripts/install-session.sh --commit <REV>     # ほかのコミットを入れる
scripts/install-session.sh --list             # 入っている版(current と previous の印つき)
scripts/install-session.sh --rollback         # previous を current に戻す(current は previous になる)
scripts/install-session.sh --rollback --dry-run
```

変更が反映されるのは次のログインからです。`current` は次回起動するバージョン、`previous` はその前のバージョンを指します。最新 3 件に加え、両リンクの参照先と実行中のバージョンを保持します。

- ロールバック前に、戻す先で未対応の設定キーや C# API を使っていないか確認します。設定やポリシーのソースは自動では戻りません。
- 戻す先の版が対応していない設定は先に削除します。古い版は未対応の項目をエラーとして扱い、起動時にエラーがあるとそのファイル全体を無視してデフォルトの設定で動きます。次の項目は 2026-12 に加わりました。
  - `config.toml`: `[agent]` `[bell]` `[lease]` `[lock]` `[global_shortcuts]` `[input.tablet]` `[effects.client_blur]` の各セクションと、`[session]` の `restore` が対象です。`[global_shortcuts."アプリの ID"]` も削除します。
  - `outputs.toml`: `mirror` と `mirror_fallback`。残すと、全モニターのモード、スケール、位置、HDR がデフォルトに戻ります。`kokectl output … mirror … --save` で書いたものも同じです。
- 切り替え中に中断すると `.switch` に記録が残ります。次のインストールかロールバック時に切り替えを完了します。ロールバックの中断後に再び `--rollback` を実行しても、さらに前のバージョンには戻りません。

### 使わなくなった版を外す

Wayfire など別のセッションにログインしてから、外したい版の手順だけを行う。どちらを外しても共有の設定、状態、キャッシュは残してよい。

- **AUR 版**は `sudo pacman -R kokewm-git` で外す。GDM の項目も一緒に消える。開発版を残し、`kokewm-portals.conf` がどの場所にもなくなったら、[自分の設定に要るもの](#自分の設定に要るもの) の 4 に従って開発版の写しを入れる。
- **開発版**は、自分で登録した項目であることを確認してから `sudo rm -- /usr/local/share/wayland-sessions/kokewm-dev.desktop` で一覧から外します。`~/.local/share/xdg-desktop-portal/portals/kokewm.portal` がこの版へのリンクなら `rm` で削除します。リンク先がなくなると、xdg-desktop-portal が起動のたびに警告を出すためです。

  以前の場所にある項目は[移行手順](#パッケージと並べる)の 1〜3 に従ってください。インストール先のデフォルトは `~/.local/opt/kokewm` です。インストール先とビルド用の `target/install-session/` が不要になったら、中身を確認して削除します。専用の worktree があれば先に `git worktree remove target/install-session/tree` で外してください。

## ログ

`~/.local/state/kokewm/logs/latest.log` は直近のログを指します。`$XDG_STATE_HOME` を設定している場合はその配下です。`session-<日時>-<pid>.log` を最新 10 件まで保持します。

- ログが作成されない場合は `journalctl -b` でログイン時刻の前後を確認します。クラッシュした場合は `coredumpctl list kokewm` と `coredumpctl info <PID>` も確認してください。
- `log writer dropped` が出ていたら記録が一部欠けています。異常終了時も直前のログが残らない場合があります。
- 異常終了後に `could not put back` と出た場合は、systemd ユーザーマネージャーにセッションの環境変数が残っています。別のデスクトップに入る前にすべてのセッションからログアウトしてください。
- 不具合を報告するときは発生時刻、操作内容、症状、ログ冒頭の `version`、関連するログを添えてください。起動したアプリの標準出力や標準エラーも含まれるため、送信前に内容を確認してください。
