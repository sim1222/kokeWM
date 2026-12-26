<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# kokeWM

kokeWM is a floating Wayland compositor written in Rust on [Smithay](https://github.com/Smithay/smithay), with its own Vulkan renderer and an out-of-process C# (.NET 11) policy host.
It is tested on Intel Arc (A770) and runs on Vulkan only. It is GPL-3.0-or-later, with an MIT side for policy authors and an additional permission under GPLv3 section 7 (see [COPYING](COPYING) and [LICENSES/](LICENSES/)).
The documentation is in Japanese.

Rust と [Smithay](https://github.com/Smithay/smithay)、独自の Vulkan レンダラで実装したフローティング型 Wayland コンポジタです。

## 主な特徴

- **Vulkan ベースの描画**: FP16 でのシーン合成とダイレクトスキャンアウトに対応しています。TTY では出力ごとに [VRR と HDR10](docs/daily-use.md#vrr-と-hdr-の設定) を設定できます。HDR10 は手動で切り替えるか、全画面表示に合わせて自動で切り替えられます。
- **C# / .NET 11 によるポリシー拡張**: ウィンドウ配置・フォーカス・ワークスペース・スナップ・ウィンドウ装飾・アニメーション・Wobbly・Expo / Cube / Switcher・カスタムシェーダ・ライブカーソルなどを `~/.config/kokewm/policy/` 配下の C# コードで記述でき、ファイル保存時にホットリロードされます。ポリシーが実行時例外でクラッシュしても自動で多段フォールバックし、セッションを維持します。
- **デスクトップ統合**: `fcitx5` で日本語を入力でき、`xwayland-satellite` で X11 クライアントを使えます。`xdg-desktop-portal` 経由で画面共有、スクリーンショット、リモート操作、グローバルショートカットも使えます。スリープ前や無操作時の画面ロック、再起動したアプリのウィンドウ位置の復元もできます。
- **モニターと入力機器**: [画面のミラーリング](docs/daily-use.md#別のモニターと同じ画面を映す)、[ペンタブレット](docs/daily-use.md#ペンタブレット)、[有線 VR ヘッドセットの DRM リース](docs/daily-use.md#vr-ヘッドセットを使う)を実装しています。いずれも自動テストのみで確認しており、実機では未確認です。
- **`kokectl`**: ウィンドウの移動・サイズ変更・ワークスペース間の移動、画面の電源、セッションの終了などをコマンドで操作できます。

## 対応環境

- **主な対象**: シングル GPU の Intel Arc A770 + Vulkan 環境です。
- **それ以外の環境**: AMD RADV や Intel UHD 620 向けの起動・動作修正も含まれていますが、自動テストは行っていません。マルチ GPU、GLES、NVIDIA は対象外です。他環境での注意点やドライバ選択は [docs/daily-use.md](docs/daily-use.md) の「ほかの機械で使う」を参照してください。

## クイックスタート

### Arch Linux / AUR

AUR パッケージ [kokewm-git](https://aur.archlinux.org/packages/kokewm-git) は GitHub の `main` ブランチ最新版をソースからビルドします。

```sh
yay -S kokewm-git
```

インストール後はログアウトし、DM のセッションメニューから **kokeWM** を選んでログインします。ようこそ kokeWM へ。

デフォルトでは初回起動時に `~/.config/kokewm/config.toml` `~/.config/kokewm/policy/` `~/.config/kokewm/outputs.toml` が自動作成されます。

## 必要な環境

### 実行時の推奨パッケージ

- **IME**: `fcitx5` kokeWM から特権接続で起動します。
- **X11 互換**: `xwayland-satellite`
- **画面共有・スクリーンショット等**: `xdg-desktop-portal` `xdg-desktop-portal-gnome` `xdg-desktop-portal-kde` `xdg-desktop-portal-gtk`
- **デフォルトのキーバインド用アプリ**: `alacritty` `wofi` `dolphin` `swaylock` `amixer` `light` いずれも `config.toml` で変更できます
- **カスタムシェーダ用ツール**: `glslc` `spirv-opt` `spirv-val`

### ビルド

- **Rust**: Edition 2024 対応バージョンは [Cargo.toml](Cargo.toml) の `rust-version` を参照してください
- **.NET 11 SDK**: [global.json](global.json) で指定された `11.0.101` 系 対応する .NET 11 ランタイムと targeting pack も必要です
- **システムライブラリ**: Vulkan、libgbm、libseat、libinput、udev、xkbcommon、PipeWire の各開発パッケージ
- **ツールチェイン**: C コンパイラ、`pkg-config` `clang` PipeWire バインディングの生成で `bindgen` が `libclang` を使用します
- **パッケージビルド**: `scripts/system-install.sh build` のライセンスバンドル生成に `jq` が必要です

## 基本操作

デフォルトのキーバインド一覧です。TTY / GDM セッションでは `Mod` は `Super` です。

| 操作 | キー |
|---|---|
| セッション終了 | `Mod+Shift+E` を 2 秒以内に 2 回 |
| ターミナル | `Mod+Return` |
| アプリランチャー | `Mod+R` / `Mod+Shift+Return` |
| ファイルマネージャ | `Mod+F` |
| 画面ロック | `Mod+Shift+Escape` |
| ウィンドウを閉じる | `Mod+Q` / `Alt+F4` |
| 最大化 / 元に戻す / 左右半分 | `Mod+Up` / `Mod+Down` / `Mod+Left` / `Mod+Right` |
| グリッド配置 | `Mod+テンキー 0–9` |
| フルスクリーン切り替え | `Alt+Mod+F` |
| 4×3 ワークスペース切り替え | `Ctrl+Mod+矢印` |
| ウィンドウを別ワークスペースへ移動 | `Ctrl+Shift+Mod+矢印` |
| Switcher / Fast Switcher | `Alt+Tab` / `Alt+Escape` |
| Expo — ワークスペース一覧・ドラッグ移動 | `Mod+E` |
| Cube — ワークスペース回転 | `Alt+Ctrl+左ドラッグ` |
| 画面ズーム | `Super+マウスホイール` |
| 魚眼ズーム | `Ctrl+Super+F` |
| ウィンドウを中心の周りに回す（2D） | `Ctrl+Super+右ドラッグ` |
| ウィンドウを奥行き方向に傾ける（3D） | `Shift+Super+右ドラッグ` |
| フォーカス中のウィンドウの2D・3D回転をリセット | `Ctrl+Super+R` |

2Dでは、回転した位置でウィンドウの中身やタイトルバーのボタンを操作でき、枠をドラッグしてサイズも変えられます。回転操作中にポインターをウィンドウの中心に近づけると、2Dの回転だけが戻ります。

3Dでは、正面を向いた窓を上にドラッグすると上辺が奥に、下にドラッグすると下辺が奥に傾きます。縦横ともに何回転でもでき、2Dと組み合わせられます。遠近感で縮んだ部分や左右・上下が反転した裏側でも、見えている位置をクリックしたりドラッグしたりできます。

回転の対象はポインターの下のウィンドウです。回転操作だけではフォーカスは移りません。真横を向いてクリックできなくなった窓は、`Alt+Tab` などで選んでから `Ctrl+Super+R` で戻せます。

Cubeでワークスペースを回している間も、Expoで一覧を表示している間も、窓ごとの2D・3D回転が保たれます。Expoでは回転した窓の見えている位置から選択やドラッグができます。

`config.toml` の `[bindings]` では、`"wrot-reset-one"` がフォーカス中の1枚、`"wrot-reset"` が全ウィンドウの回転を戻します。

## 設定と運用

- **設定ディレクトリ**: `$XDG_CONFIG_HOME/kokewm/` デフォルトは `~/.config/kokewm/` です
  - `config.toml`: 入力、キーバインド、自動起動、アニメーション、VRR、キャプチャなどの設定 保存時に自動リロードされます。構文チェックは `kokewm --check-config` で行えます。
  - `outputs.toml`: モニタの解像度・リフレッシュレート・スケール・配置・HDR・VRR `kokectl output ... --save` で保存できます。
  - [TOML エディタでの補完と検証](docs/daily-use.md#toml-エディタでの補完と検証)には、同梱の JSON Schema をオフラインで使えます。
  - `policy/` は C# ポリシーの既定のディレクトリです。`.cs` を保存すると自動で再コンパイル・ホットリロードされます。[別のディレクトリを使う場合](docs/daily-use.md#ポリシーのソースディレクトリ)は `config.toml` の `[policy]` に `path` を指定して再ログインします。
- **CLI**: セッション内では同一ビルドの `kokectl` に `PATH` が通っています。使い方は `kokectl help` や [data/man/kokectl.1](data/man/kokectl.1) を参照してください。シェル補完は [data/completions/](data/completions/) にあります。
- **ログ**: `~/.local/state/kokewm/logs/latest.log` 直近 10 セッションを保持します。
- **状態・キャッシュ**: `~/.local/state/kokewm/` `~/.cache/kokewm/`

## ドキュメント

- [ドキュメント一覧](docs/README.md)
- [起動・設定・トラブルシューティング](docs/daily-use.md)
- [カスタムシェーダの書き方](docs/writing-shaders.md)
- [Waybar にキャプチャ状態を表示する](docs/examples/waybar-capture-indicator.md)
- [アーキテクチャ](docs/architecture.md)と[設計判断の記録](docs/adr/README.md)
- [設計メモと仕様表](docs/design/README.md)

ドキュメントに関する補足:

- ドキュメント内で参照している `target/` 配下のログや `handoff.md` はローカル作業用のため、このリポジトリには含まれません。
- リポジトリの Git 履歴は公開時点から始まっているため、ドキュメント内に記載されたそれ以前のコミットハッシュはこのリポジトリ上には存在しません。
- 開発には Claude Code や Codex といった AI コーディングエージェントを利用しています。

## ライセンス

kokeWM 本体は **GPL-3.0-or-later** です。全文は [COPYING](COPYING) を参照してください。

ポリシー開発者向けコンポーネントおよびサンプルは **MIT** で提供しています。著作権表記は `Copyright (c) 2026 sim1222`、ライセンス本文は [LICENSES/MIT.txt](LICENSES/MIT.txt) にあります。対象は以下のとおりです。

- `policy/Koke.Policy.Sdk/` — ポリシー SDK。シェーダ ABI ヘッダの `koke/*.glsl` を含む
- `policy/Koke.Policy.Wire/` — Wire
- `policy/Koke.Policy.Defaults/` — デフォルトポリシーパッケージ
- `policy/Koke.Policy.Translate/` — Translate
- `proto/` — プロトコル定義およびデータ
- `data/skel/` — 設定テンプレート
- `policy/Koke.Policy.Tests/Shaders/Samples/` — シェーダサンプル
- `policy/samples/` — UI サンプル
- `crates/koke-ir/data/kir1-ops.txt` — KIR1 命令テーブル

`docs/` は GPL-3.0-or-later ですが、`docs/writing-shaders.md` と `docs/daily-use.md` 内のポリシー・シェーダコード例、および `docs/examples/` 配下の設定・コードは MIT ライセンスで利用できます。`docs/research/evidence/` 配下のプロトコル XML などのアップストリーム由来ファイルは、それぞれの元のライセンス表記に従います。

MIT ライセンス対象部分へのコントリビューションは MIT ライセンスで受け付けます。上記の著作権表記は kokeWM の MIT 対象部分のものであり、`third_party/` 配下はそれぞれの LICENSE に従います。

### GPLv3 第 7 条の追加許可

kokeWM 本体の GPL-3.0-or-later には、GPLv3 第 7 条に基づく追加許可を付与しています。原文は [LICENSES/kokeWM-policy-exception.txt](LICENSES/kokeWM-policy-exception.txt) にあります。

上記の MIT 対象のうち、`policy/Koke.Policy.Sdk/` `policy/Koke.Policy.Wire/` `policy/Koke.Policy.Defaults/` `policy/Koke.Policy.Translate/` `proto/` および KIR1 命令テーブルのみを介して kokeWM と連携する C# ポリシーおよびシェーダは、kokeWM のポリシーホスト・コンパイラ・ランチャー・コンポジタによってコンパイル・ロード・リンク・実行・描画される場合でも、任意のライセンス条件で配布できます。kokeWM 本体とあわせて配布する場合も同様ですが、その際は kokeWM 自身を GPL-3.0-or-later と本追加許可の条件のまま配布する必要があります。

この追加許可は kokeWM の GPL コードを改変したもの、および GPL コードから流用したコードには適用されません。正確な条件は [LICENSES/kokeWM-policy-exception.txt](LICENSES/kokeWM-policy-exception.txt) の原文に従います。追加許可はそのファイルにのみ記載しており、各ソースファイルの SPDX タグ自体は変更していません。

### SPDX / REUSE 管理

`docs/research/evidence/` を除く各ソースファイルに SPDX タグを付与しています。JSON・生成コード・`third_party/` 配下は [REUSE.toml](REUSE.toml) で管理しており、`scripts/check-spdx.sh` でライセンス整合性や `REUSE.toml` の適用範囲を検証できます。

### サードパーティコード

`third_party/` には kokeWM 独自のパッチを適用したアップストリームクレートを配置しています。一覧は [third_party/README.md](third_party/README.md) を参照してください。いずれもアップストリームと同じ **MIT** ライセンスであり、各 `kokewm.patch` および `third_party/` へのコントリビューションも MIT ライセンスとなります。

- [third_party/smithay/](third_party/smithay/README.md) — [LICENSE.txt](third_party/smithay/LICENSE.txt)
- [third_party/drm-ffi/](third_party/drm-ffi/README.md) — [LICENSE](third_party/drm-ffi/LICENSE)
- [third_party/wayland-backend/](third_party/wayland-backend/README.md) — [LICENSE.txt](third_party/wayland-backend/LICENSE.txt)

本体コードのうち以下のファイルは他プロジェクトからの移植コードを含みます。該当部分は元のライセンスのまま SPDX タグに併記し、ファイル先頭に元の著作権表示とライセンス全文を残しています。

- `crates/koke-gpu/src/format.rs` — wlroots 由来、MIT
- `crates/kokewm-core/src/app/xwayland/sockets.rs` — Smithay 由来、MIT
- `crates/koke-anim/src/wobbly.rs` — Compiz の wobbly 由来、`GPL-3.0-or-later AND HPND-sell-variant`
- `policy/Koke.Policy.Defaults/Wobbly.cs` — Compiz の wobbly 由来、`MIT AND HPND-sell-variant`
