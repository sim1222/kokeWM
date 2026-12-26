<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# kokeWM のアーキテクチャ

kokeWM は Rust と Smithay で実装した Wayland コンポジタ。ウィンドウの配置やキーバインドは別プロセスの C# ポリシーが決める。Rust 側がウィンドウの状態を管理し、ポリシーから受け取った操作を検証して適用する。ポリシーが応答しないときは内蔵の `FloatingPolicy` が引き継ぐ。

```text
Wayland clients ── Wayland ─────┐
kokectl ────────── JSON Lines ──┤
Desktop portal ─── D-Bus ───────┤
                                ▼
                         kokewm-core::app ◀── Protobuf ──▶ C# policy host
                            │        │
                            │        └── capture ──▶ PipeWire
                            ▼
                       vk_smithay ──▶ koke-render ──▶ koke-gpu
```

- [ウィンドウ管理とポリシー](architecture/windows.md) — 初期配置、入力とフォーカス、ホットリロード、UI とエフェクト
- [描画と出力](architecture/rendering.md) — フレームの同期、色変換、バッファの寿命、画面共有、GPU 障害からの復旧
- [設計判断の記録](adr/README.md) — 設計上の制約とその理由

## 起動とイベントループ

[`kokewm`](../crates/kokewm/src/main.rs) が引数を解析し、ログを初期化して [`app::run`](../crates/kokewm-core/src/app/entry.rs) を呼ぶ。バックエンドごとに出力の作成方法とフレームを表示するタイミングが異なる。

| バックエンド | 出力先 | 描画のタイミング |
|---|---|---|
| [TTY](../crates/kokewm-core/src/app/tty.rs) | DRM/KMS で制御するモニター | 出力ごとの vblank とページフリップ |
| [Nested](../crates/kokewm-core/src/app/nested.rs) | ホストの Wayland ウィンドウ | ホストからのフレームコールバック |
| [Headless](../crates/kokewm-core/src/app/headless.rs) | オフスクリーンバッファ | タイマーで生成する仮想 vblank |

どのバックエンドでも [`Runtime`](../crates/kokewm-core/src/app/runtime.rs) が Wayland ディスプレイ、レンダラー、クライアント接続、IPC、子プロセスを管理する。Headless でも実際の Vulkan レンダラーを使う。

イベントループはクライアントの要求や入力を処理し、変更のあった出力に再描画を要求する。各出力のフレームクロックが描画開始時刻と表示予定時刻を決める。フェンスの待機中に保留した変更も取りこぼさないよう、ループを一周するたびに [`app::redraw`](../crates/kokewm-core/src/app/redraw.rs) に蓄積した要求を取り出す。

## プロセス間通信

| 接続先 | 通信と責務 |
|---|---|
| [C# ポリシーホスト](../policy/Koke.Policy.Host/) | [`koke-policy`](../crates/koke-policy/src/lib.rs) がポリシーとの通信仕様を定義し、応答を検証する。 |
| [`kokectl`](../crates/kokectl/src/) | [`koke-ipc`](../crates/koke-ipc/src/lib.rs) が要求と応答、イベント購読を定義する。Unix ソケットへの接続は同じ UID のプロセスに限る。 |
| デスクトップポータル | [`koke-dbus`](../crates/koke-dbus/src/lib.rs) が専用スレッドで D-Bus の要求を受け、[`app::portal`](../crates/kokewm-core/src/app/portal.rs) がメインループで応答する。アプリのグローバルショートカットでは kokeWM 自身がポータルのバックエンドになり、[`app::global_shortcuts`](../crates/kokewm-core/src/app/global_shortcuts.rs) がキーを割り当てる。 |
| リモート操作のクライアント | [`ei`](../crates/kokewm-core/src/ei/mod.rs) が libei（EIS）のソケットを処理し、[`app::remote_desktop`](../crates/kokewm-core/src/app/remote_desktop.rs) がポータルのセッションごとに入力とクリップボードをつなぐ。[`app::input_capture`](../crates/kokewm-core/src/app/input_capture.rs) はポインターが画面の端を越えた後の入力を、別のマシンに送信するアプリに渡す。 |
| PipeWire | [`koke-pipewire`](../crates/koke-pipewire/src/lib.rs) が映像フォーマットをネゴシエーションし、キャプチャしたフレームを配信する。 |
| X11 クライアント | [`app::xwayland`](../crates/kokewm-core/src/app/xwayland.rs) が X11 の接続を待ち受け、最初の接続時に `xwayland-satellite` を起動する。 |

専用の接続を持つサービスを再起動するときは、プロセスの終了と接続の切断を両方確認する。古い接続が残っていると、再起動した IME などが二重起動と判定されることがある。再起動の条件と待ち時間は [`app::supervisor`](../crates/kokewm-core/src/app/supervisor.rs) で管理する。

X11 のディスプレイ番号を確保するときは、[ソケットの管理処理](../crates/kokewm-core/src/app/xwayland/sockets.rs) が作成したロックファイルや、終了したプロセスのロックファイルを削除の判定まで開いたままにする。同じパスに作り直されたファイルに元の inode 番号が再利用されるのを防ぎ、削除前にデバイス番号と inode 番号を照合する。

## crate と責務

[`kokewm-core`](../crates/kokewm-core/src/lib.rs) が Smithay と各ライブラリを統合する。アプリケーション固有の設定やバックエンドの選択は [`app`](../crates/kokewm-core/src/app/mod.rs) に集約する。

| 分野 | ライブラリ |
|---|---|
| 時刻 | [`koke-time`](../crates/koke-time/src/lib.rs) は単調時刻とテスト用の時計、[`koke-timing`](../crates/koke-timing/src/lib.rs) は出力ごとのフレームクロックと共通のシミュレーション時計を扱う。 |
| 座標と色 | [`koke-geom`](../crates/koke-geom/src/lib.rs) は座標空間を型で区別する。[`koke-color`](../crates/koke-color/src/lib.rs) は色変換の定義と GPU の結果を比較するための CPU 実装を持つ。 |
| UI | [`koke-ui`](../crates/koke-ui/src/lib.rs) が装飾のレイアウトとヒットテストを行い、[`koke-text`](../crates/koke-text/src/lib.rs) が文字を整形してラスタライズする。 |
| エフェクト | [`koke-ir`](../crates/koke-ir/src/lib.rs) は中間表現 KIR1 を検証・実行する。[`koke-anim`](../crates/koke-anim/src/lib.rs) は引数で受け取った時刻からアニメーションの状態を計算する。 |
| GPU | [`koke-render`](../crates/koke-render/src/lib.rs) が描画コマンドを組み立て、[`koke-gpu`](../crates/koke-gpu/src/lib.rs) が Vulkan デバイスと GPU オブジェクトを管理する。 |
| リソース | [`koke-resource`](../crates/koke-resource/src/lib.rs) が使用量の集計、プールでの再利用、GPU 完了後の解放を担う。 |

## 依存のルール

- Smithay のレンダラートレイトを実装するのは [`vk_smithay`](../crates/kokewm-core/src/vk_smithay/mod.rs) だけ。描画ライブラリは Smithay や Wayland に依存しない。
- `koke-gpu` は公開 API に Vulkan やアロケーターの型を出さない。ワークスペースでは `unsafe_code` を原則禁止し、監査対象のモジュールと関数に限って許可する。
- ライブラリごとにエラー型を定義する。`anyhow` を使えるのは実行ファイルだけ。

許可する依存関係と `unsafe` の例外は [`scripts/check-deps.sh`](../scripts/check-deps.sh) でチェックする。設計上の理由は [ADR-007](adr/0007-crate-boundaries-and-dependencies.md) と [ADR-014](adr/0014-gpu-resource-ownership-and-unsafe-boundary.md) にある。

## テスト

バックエンドやポリシーとのやりとりは [`testkit`](../crates/kokewm-core/src/testkit/mod.rs) で再現できる。実際のクライアントを接続するテストは [`kokewm/tests/e2e`](../crates/kokewm/tests/e2e/) にある。

文字描画のテストでは[同梱フォント](../crates/koke-text/tests/fonts/README.md)を使う。同じ太さの候補が複数あるときにファイルシステムの列挙順で字形が変わらないよう、`FontLibrary::from_dirs` は指定されたディレクトリの順に、各ディレクトリ内ではファイルパス順にフォントを登録する。通常のセッションでのシステムフォントの読み込みは fontconfig の設定に従う。

[GitHub Actions の CI](../.github/workflows/ci.yml) はプルリクエスト、`main` への push、手動実行で起動する。HDR キャプチャのビルドに必要な PQ と HLG の定数を含む PipeWire の SPA ヘッダーを使えるよう、Ubuntu 26.04 上で次の 4 ジョブを並列に実行する。

| ジョブ | 検証内容 |
|---|---|
| Static checks | ライセンス表示、禁止パターン、Rust の書式、シェルスクリプト、同梱パッチ |
| Rust gate | [`scripts/check.sh`](../scripts/check.sh) でワークスペースのテスト、E2E ハーネスの単体テスト、Clippy、依存関係の検査などを実行 |
| C# gate | [`scripts/check-cs.sh`](../scripts/check-cs.sh) で生成コードの照合、ポリシーのビルドとテスト、Rust との結合テスト、インストール先を再現した環境での動作確認、操作権パネルのテストと生成コードの照合 |
| Session build | `session` プロファイルでビルドし、ディスプレイを使わずに `kokewm --version` と `kokectl --help` を実行 |

各ジョブは必要な依存パッケージをロックファイルに従って事前に取得し、既存のチェックをオフラインで実行する。Rust 側のライセンス検査にも C# ランチャーの NuGet パッケージが必要になる。生成コードとシェーダーのバイト列を再現するため、[`setup-ci-tools`](../.github/actions/setup-ci-tools/action.yml) で `protoc` と Vulkan SDK のバージョンを固定している。

C# の `DeepStruct` テストは、6,000 段の構造体をコンパイラのスタック保護機構が拒否することを確認する。拒否される深さはスタック容量に依存するため、C# ジョブでは .NET のスレッドスタックを 8 MiB に固定する。手元では `DOTNET_Thread_DefaultStackSize=800000 scripts/check-cs.sh` で同じ条件にできる。値はバイト数の 16 進表記である。

GPU を使うテストと実際のセッションを起動する E2E は、GPU のある環境で [`scripts/check-gpu.sh`](../scripts/check-gpu.sh) を別途実行する。
