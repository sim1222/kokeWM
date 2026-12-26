<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR-007 crate の分割と依存関係

承認済み。2026-09-29 に承認し、2026-10-08 に実装と照合した。D-Bus と PipeWire の分離および依存規則は 2026-11-20 に確定した。J-8259 に対応する。決定 5 の `reis` `wayland-protocols-plasma` `wayland-scanner` は 2026-12-24 に追加した。

## 決定

### 1. 依存関係をコンパイル時に制限する単位で crate を分ける

座標計算やアニメーションのテストに Wayland や GPU の初期化を要求しない。外部ライブラリに依存する実装は境界の内側に置く。機能が増えるたびに crate を増やすと公開 API とビルド設定が増えるため、同じ依存規則で扱える処理はモジュールで分ける。

### 2. 純粋な処理、GPU、通信、アプリケーションを分離する

| 区分 | 責務と禁止する依存 |
|---|---|
| L0 | 時刻、座標、色、物理計算、リソース管理。Smithay、Wayland、calloop、Vulkan、KMS、入力デバイス、D-Bus、PipeWire に依存しない。 |
| L1 | GPU オブジェクトと描画。Smithay、Wayland、calloop、入力、D-Bus、PipeWire に依存しない。Vulkan の型は `koke-gpu` に閉じ込める。 |
| 通信仕様 | `koke-policy` と `koke-ipc` に L0 と同じ禁止事項を適用する。`koke-policy` の `contract` で prost の型を使わず、`wire` で変換する。 |
| 外部サービス | `koke-dbus` と `koke-pipewire` がそれぞれのライブラリを所有する。互いの IPC ライブラリ、tokio、calloop、Smithay、GPU、アプリケーションには依存しない。 |
| UI | `koke-ui` でレイアウト、`koke-text` で文字の整形とラスタライズを行う。L0 と同じ禁止事項を適用する。 |
| L2 / L3 | `kokewm-core` の各モジュールで Smithay と統合し、`app` で設定や実装を組み合わせる。 |

外部サービスとの通信には独自の要求型と応答型を使う。接続先はアプリケーションから明示的に渡す。[D-Bus](../../crates/koke-dbus/src/address.rs) では絶対パスの `unix:path=` 1 件だけを受け付ける。[PipeWire](../../crates/koke-pipewire/src/stream.rs) では指定したソケットに接続し、`connect_fd_rc` に FD を渡す。接続先がなければ機能を公開しない。テストがユーザーのセッションに接続するのを防ぐため、デフォルト接続先へのフォールバックは禁止する。

### 3. 実行ファイルとアプリケーションを分ける

[`kokewm`](../../crates/kokewm/src/main.rs) では起動引数、環境変数、ログ、プロセスのエントリーポイントを扱う。セッションの起動は `kokewm-core::app` に委譲し、統合テストも同じ実装を呼び出す。操作用の `kokectl` は `koke-ipc` の通信仕様だけに依存する。

### 4. テスト用の実装は testkit にまとめる

[testkit](../../crates/kokewm-core/src/testkit/mod.rs) は `kokewm-core` の内部モジュールとし、`testkit` feature で公開する。自分自身を開発用依存に追加し、crate 内のテストでもこの feature を有効化する。製品ビルドに `testing` `testkit` `gpu-tests` `e2e` を混ぜない。GPU ハングの再現用 feature `s7-hang` を宣言できるのは `koke-render` のみ。

### 5. 許可する依存関係を明示する

[check-deps.sh](../../scripts/check-deps.sh) が通常依存とビルド依存を検査する。表の範囲で必要なものだけを使い、循環依存を作らない。開発用依存は他の層のテスト機能を使えるが、[ライセンスの検査](0001-license-and-code-provenance.md) は開発用も含む。

| crate | 直接依存を許可するワークスペース内の crate |
|---|---|
| `koke-time`、`koke-geom`、`koke-color`、`koke-ir`、`koke-ipc` | なし |
| `koke-resource`、`koke-timing`、`koke-policy`、`koke-dbus`、`koke-pipewire` | `koke-time` |
| `koke-anim` | `koke-time`、`koke-geom`、`koke-ir` |
| `koke-gpu` | `koke-resource` |
| `koke-render` | `koke-gpu`、`koke-color`、`koke-geom`、`koke-resource`、`koke-time` |
| `koke-ui` | `koke-geom`、`koke-anim`、`koke-time` |
| `koke-text` | `koke-geom`、`koke-ui` |
| `kokewm-core` | 上記の全ライブラリ |
| `kokewm` | `kokewm-core` |
| `kokectl` | `koke-ipc` |

[Cargo.toml](../../Cargo.toml) で互換性や描画結果に影響する依存のバージョンと feature を固定する。

- `koke-gpu` は ash 0.38.0 と gpu-allocator 0.28.0 を使う。gbm の直接依存はテスト用に限る。`kokewm-core` で GPU 形式の型を扱うのは `vk_smithay` だけ。
- `koke-ui` は taffy 0.12.1 の `parse` を無効にする。`koke-text` は cosmic-text 0.19.0 を使う。レイアウトのコストとフォントのフォールバック順に依存するため、更新時は [ADR-031](0031-ui-tree-and-text.md) の条件を確認する。
- `koke-dbus` は zbus 5.14.0 を async-io で動かす。`koke-pipewire` は pipewire 0.10.0 を使い、libspa は `pipewire::spa` 経由で参照する。
- SVG アイコンは `kokewm-core` で resvg 0.47.0 を使って描画する。デフォルト feature は無効にする。

次の 3 つは 2026-12-24 に `kokewm-core` の依存に加えた。

- `reis` 0.7.1 はリモート操作と入力の持ち出しに使う([ADR-042](0042-remote-desktop-and-input-capture.md))。デフォルトの feature は無効にし、`ei` モジュールだけを使う。
- `wayland-protocols-plasma` 0.3.12 からは KDE の blur だけを使う([ADR-040](0040-client-background-blur.md))。`blur.xml` は LGPL-2.1-or-later なので、ライセンス本文を[ライセンスのバンドル](../../data/licenses/README.md)に含める。
- `wayland-scanner` 0.31.11 は、バインディングを提供する crate がないプロトコルの XML からコードを生成する。対象は `xdg-session-management-v1`([ADR-038](0038-session-restore.md))。

### 6. 公開 API とエラー型を限定する

通常は `pub(crate)` にし、crate の外で必要な型と操作だけを `pub` にする。L0 と L1 には `#![warn(missing_docs)]` を指定する。ライブラリごとに `thiserror` でエラー型を定義し、`anyhow` は実行ファイルに限定する。外部ライブラリのエラー型を直接公開しない。

### 7. unsafe と時計の利用をワークスペース全体で検査する

`unsafe_code = "deny"` を全 crate で継承する。[ADR-014](0014-gpu-resource-ownership-and-unsafe-boundary.md) とチェック用スクリプトで指定した次の箇所だけに例外を認める。

- `koke-gpu` の FFI モジュール宣言と専用テスト
- `koke-render` の `PipelineKind::shaders` と `ValidatedSpirv::shaders`
- `ShmBuffer::copy_rows` と `ShmBuffer::write_rows`
- `koke-pipewire` の `spa_fill` と WSI テストクライアントの Vulkan モジュール宣言

[clippy.toml](../../clippy.toml) は `Instant::now` `SystemTime::now` `smithay::utils::Clock::now` を禁止する。アプリケーションから `koke_time::Clock` を渡し、`koke-anim` には時刻の値だけを渡す。[check.sh](../../scripts/check.sh) でテスト、書式、Clippy、依存規則をまとめて検証する。
