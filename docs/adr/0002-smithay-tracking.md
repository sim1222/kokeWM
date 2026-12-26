<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR-002 Smithay のバージョン管理とローカルパッチ

一部置き換え済み。2026-09-29 に承認。2026-10-09 に決定 2 を [ADR-025](0025-smithay-bump-per-milestone.md) で置き換えた。ソースの同梱は 2026-12-08、upstream への提出方針は 2026-12-10 に決定した。

## 決定

### 1. Smithay は master のリビジョンを固定する

[ワークスペース](../../Cargo.toml) で `rev = "24647fc8d00131eb7f388efed26e35ea316b0018"` と `default-features = false` を指定する。開発者のローカルクローンに依存せず、ビルドごとに同じコードを使うため。

必要な feature は [kokewm-core](../../crates/kokewm-core/Cargo.toml) だけが指定する。現在は `wayland_frontend` `desktop` `backend_drm` `backend_gbm` `backend_session_libseat` `backend_libinput` `backend_udev` を使う。

独自の Vulkan レンダラーを使うため、`renderer_gl` `renderer_multi` や GL を有効にする `backend_winit` は使わない。`use_system_lib` も `ImportAll` に `ImportEgl` が必要になるため無効にする。X11 は xwayland-satellite に任せ、`xwayland` は無効にする。

### 2. 更新のタイミングは ADR-025 に従う

マイルストーン開始時に upstream の変更を確認する。週次の先行ビルドは実施しない。各パッチに相当する修正が upstream に入ったかを調べ、重複があれば差分を取り除く。I3-01 の監視も継続する。J-8264 に対応する。

### 3. ローカルパッチは実装を妨げる問題に限る

ソースを [third_party](../../third_party/README.md) に同梱し、Cargo の `[patch."https://github.com/Smithay/smithay.git"]` で参照先を切り替える。GitHub のタグから生成されるアーカイブにもパッチ適用済みのコードが入る。AUR 向けの `cargo fetch --locked` と `cargo build --frozen` で別途 Git の取得先を増やさずに済む。

各パッチは小さく保ち、必要な公開 API は追加する形にする。差分は各ディレクトリの `kokewm.patch` にまとめる。Cargo の該当設定と同梱ディレクトリを外せば元の依存先に戻せる。独立した開発系統は持たない。

[drm-ffi 0.9.1](../../third_party/drm-ffi/README.md) と [wayland-backend 0.3.17](../../third_party/wayland-backend/README.md) は `[patch.crates-io]` で同様に切り替える。

- drm-ffi は `get_connector` の書き込み先と、2 回の ioctl で配列を取得する 10 個の処理を修正する。問い合わせ後に件数が増減する場合もテストする。
- wayland-backend は `MSG_CTRUNC`、Linux と Android で必要な FD が欠けた要求、未使用の FD が 1024 個を超えた接続を処理する。別の要求に FD が誤って割り当てられるのを防ぐ。

同梱した 3 crate とパッチは MIT のまま管理する。更新時は [ADR-001](0001-license-and-code-provenance.md) に従って出所を確認し、各 README の手順で再適用とテストを行う。

Smithay の実装が要件を満たさずパッチが必要な場合、プロトコル自体が小さければ kokeWM の `protocols` に実装する（2026-12-24）。Smithay を更新するたびにパッチを当て直すより負担が小さいためだ。

| プロトコル | Smithay の実装を使わない理由 |
|---|---|
| `ext-background-effect-v1` | `capabilities` をバインド時にしか送らない([ADR-040](0040-client-background-blur.md)) |
| `xdg-system-bell-v1` | ベルを鳴らしたクライアントの情報を渡さない([ADR-035](0035-small-window-protocols-and-tier-7.md)) |
| `xdg-dialog-v1` | クライアントがオブジェクトを破棄せずに終了すると、サーフェスが解放されない(ADR-035) |
| `drm-lease-v1` | `DrmDevice` を直接受け取り、その場で貸し出しの可否を返す([ADR-044](0044-drm-lease-for-vr-headsets.md)) |

`xdg-session-management-v1` と `xdg-toplevel-drag-v1` は Smithay に実装がないため、同じ場所に実装した。

### 4. 新しいパッチはユーザーの承認を得る

ユーザーが個別に提出を決めた場合を除き、パッチの提出や不具合の報告は行わない。Smithay、drm-ffi、wayland-backend のほか、wlroots や Firefox も対象とする。J-12538、J-12559 に対応する。

[Smithay の README](../../third_party/smithay/README.md) に各パッチの実装、制約、削除手順を記載する。以下は承認済みのパッチ一覧。次のパッチ番号は 27 とする。

| パッチ | 対象 | 承認日と記録 |
|---|---|---|
| 1〜2 | インポートした syncobj の解放と同一バッファ再コミット時の release point | 2026-10-05 |
| 3〜4 | ポップアップ破棄後のコミットと未適用の release point | 2026-10-07 |
| 5〜7 | 装飾の破棄通知、適用前に置き換えた release point、ドラッグ元の通知 | 2026-10-08 |
| 8 | `ContextId::retire` で古いレンダラーへの参照を除去 | 2026-10-09 |
| 9〜11 | カーソルセッションの重複、循環参照、キャプチャ対象消失時の失敗通知 | 2026-11-20、J-8263 |
| 12〜13 | `invalid_listen_fd` と modeset なしでの VRR 切り替え | 2026-11-20、J-8263 |
| 14〜17 | DMA-BUF の解放追跡、破棄時の保留状態、サブサーフェスの同期、オーバーレイの変更領域 | 2026-11-26、J-11001。15 の追加修正と wayland-backend の 3 は J-11131 |
| 18 | 自分自身を基準にしたサブサーフェスの並べ替えを `bad_surface` として拒否 | 2026-11-28、J-11269 |
| 19 | `xdg_toplevel_icon_v1` の候補数と破棄フックを制限 | 2026-12-01、ユーザー本人の変更 `8eb56e68`、J-11365 |
| 20 | 発行元のサーフェスが消えてもアクティベーショントークンを保持 | 2026-12-06、J-12268 |
| 21 | 未知のトークンを使った要求をハンドラーに通知 | 2026-12-07、J-12336 |
| 22 | ポップアップの座標を 64 ビットで計算し、i32 の範囲外は `invalid_positioner` で拒否 | 2026-12-10、J-12572 |
| 23 | クライアント由来のサイズや座標によるパニックを防ぐ。プロトコル違反はエラーにし、有効な要求は安全な範囲で処理する。 | 2026-12-11、J-12577、J-12580、J-12581 |
| 24 | [Atomic Async Page Flip の要求と受理結果](../design/atomic-async-page-flip.md)を扱う。通常のフリップで再試行するときも同じフレームを使う。 | 2026-12-18、Atomic Async Page Flip の実装・マージ依頼 |
| 25 | 消えたポインターへの cursor-shape の要求で panic しないよう、何もしない device を返す | 2026-12-22、エージェントの seat の作業での個別承認 |
| 26 | 一部のクライアントにだけ見せる `wl_seat` を作れるようにする | 2026-12-22、X11 とのコピーの問題を再現した後の個別承認 |
