<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# アーキテクチャ決定記録

各 ADR には、設計を選んだ理由と採用しなかった案を記録しています。現在の構成は[アーキテクチャ](../architecture.md)、J 番号は[判断ログ](../design/judgment-log.md)を参照してください。

## 一覧

決定の一部を変更した場合は、各 ADR に対象の決定番号と適用範囲を記載します。

| 番号 | テーマ | ステータス |
|---|---|---|
| [ADR-001](0001-license-and-code-provenance.md) | ライセンスとコードの出所 | 承認済み |
| [ADR-002](0002-smithay-tracking.md) | Smithay のバージョン管理とローカルパッチ | 一部置き換え済み。決定 2 は [ADR-025](0025-smithay-bump-per-milestone.md) |
| [ADR-003](0003-renderer-boundary.md) | レンダラの責務とインターフェース | 承認済み |
| [ADR-004](0004-blend-space.md) | 色を合成する空間と基準白 | 承認済み |
| [ADR-005](0005-resource-census.md) | リソースの追跡とリーク検出 | 承認済み |
| [ADR-006](0006-time-model.md) | フレームの時刻とシミュレーションの進め方 | 承認済み |
| [ADR-007](0007-crate-boundaries-and-dependencies.md) | crate の分割と依存関係 | 承認済み |
| [ADR-008](0008-connector-color-state-and-hdr-switch.md) | コネクタの色設定と HDR の切り替え | 承認済み。決定 7 に 2026-12-25 付で追加した内容は実機での確認待ち |
| [ADR-009](0009-hdr-output-cursor.md) | HDR 出力のカーソル | 提案。実機での確認待ち |
| [ADR-010](0010-capture-scheduling.md) | 画面とウィンドウのキャプチャ周期 | 承認済み |
| [ADR-011](0011-damage-history.md) | 再描画領域の履歴とバッファの再利用 | 承認済み |
| [ADR-012](0012-coordinate-spaces-and-rounding.md) | 座標系とピクセルの丸め | 承認済み |
| [ADR-013](0013-nested-wayland-backend.md) | 開発用のネストした Wayland バックエンド | 承認済み |
| [ADR-014](0014-gpu-resource-ownership-and-unsafe-boundary.md) | GPU リソースの所有権と unsafe の境界 | 承認済み |
| [ADR-015](0015-external-dmabuf-sync.md) | 外部 DMA-BUF との同期 | 承認済み |
| [ADR-016](0016-tty-backend.md) | TTY バックエンドとセッション管理 | 一部置き換え済み。決定 3 は [ADR-019](0019-outputs-hotplug-and-frame-clock.md)、決定 8 の終了処理は [ADR-017](0017-input-and-key-ownership.md) |
| [ADR-017](0017-input-and-key-ownership.md) | 入力の振り分け、キーの所有権、IME | 承認済み。2026-12-24 の追加は実機での確認待ち |
| [ADR-018](0018-policy-contract.md) | ポリシーとの通信と応答期限 | 承認済み |
| [ADR-019](0019-outputs-hotplug-and-frame-clock.md) | 出力構成、ホットプラグ、フレームクロック | 承認済み。2026-12-24 の追加は実機での確認待ち |
| [ADR-020](0020-processes-config-and-ipc.md) | プロセス管理、設定、IPC | 一部置き換え済み。決定 1 は [ADR-026](0026-supervised-instance-end-and-exit.md)。決定 13〜16 は実機での確認待ち |
| [ADR-021](0021-device-loss-recovery.md) | GPU のデバイスロストからの復旧 | 承認済み |
| [ADR-022](0022-policy-contract-v2.md) | ポリシー契約 v2 とバージョン間の互換性 | 一部置き換え済み。Tier 4 以降、決定 8 の一部は [ADR-032](0032-csharp-effects-and-shaders.md) の決定 2 |
| [ADR-023](0023-csharp-policy-source-and-hot-reload.md) | C# ポリシーのビルドとホットリロード | 承認済み |
| [ADR-024](0024-portal-and-dbus-faces.md) | ポータルと D-Bus インターフェース | 承認済み。2026-12-24 の追加は実機での確認待ち |
| [ADR-025](0025-smithay-bump-per-milestone.md) | マイルストーン開始時の Smithay 更新 | 承認済み |
| [ADR-026](0026-supervised-instance-end-and-exit.md) | 子プロセスの監視と終了処理 | 承認済み |
| [ADR-027](0027-effects-and-fx.md) | エフェクトの状態管理と描画 | 一部置き換え済み。Tier 4 以降、決定 8〜10 の一部は [ADR-032](0032-csharp-effects-and-shaders.md) の決定 14・15 |
| [ADR-028](0028-planes-scanout-and-vrr.md) | プレーン割り当て、スキャンアウト、VRR | 承認済み |
| [ADR-029](0029-color-management-and-hdr-clients.md) | カラーマネジメントと HDR クライアント | 承認済み |
| [ADR-030](0030-shell-protocols.md) | シェル関連の Wayland プロトコル | 承認済み |
| [ADR-031](0031-ui-tree-and-text.md) | UI ツリーとテキスト描画 | 承認済み |
| [ADR-032](0032-csharp-effects-and-shaders.md) | C# で定義するエフェクト、物理シミュレーション、オーバービュー、シェーダ | 承認済み |
| [ADR-033](0033-wayland-socket.md) | Wayland ソケット名の自動選択 | 承認済み |
| [ADR-034](0034-agent-seats-names-and-switch.md) | エージェントの seat、名前、有効化の設定 | 提案。実際のアプリでの確認待ち |
| [ADR-035](0035-small-window-protocols-and-tier-7.md) | 単色バッファ、ダイアログ、ウィンドウのタグ、ベルと Tier 7 | 提案。対応アプリでの確認待ち |
| [ADR-037](0037-global-shortcuts-portal.md) | アプリのグローバルショートカット | 提案。実際のアプリでの確認待ち |
| [ADR-038](0038-session-restore.md) | アプリの再起動後にウィンドウを元の場所へ戻す | 提案。実際のセッションでの確認待ち |
| [ADR-039](0039-toplevel-drag.md) | ドラッグに付いたウィンドウの移動 | 提案。実機での確認待ち |
| [ADR-040](0040-client-background-blur.md) | アプリが求める背景のぼかし | 提案。実機での確認待ち |
| [ADR-041](0041-output-mirroring.md) | 出力のミラーリング | 提案。実機での確認待ち |
| [ADR-042](0042-remote-desktop-and-input-capture.md) | リモート操作と入力の持ち出し | 提案。実際のアプリでの確認待ち |
| [ADR-043](0043-drawing-tablets.md) | ペンタブレットの入力 | 提案。実機とアプリでの確認待ち。決定 7 の一部は [ADR-049](0049-input-devices.md) |
| [ADR-044](0044-drm-lease-for-vr-headsets.md) | VR ヘッドセットと DRM リース | 提案。実機での確認待ち |
| [ADR-045](0045-hiding-from-captures.md) | 共有から隠すルール | 提案。実際の共有での確認待ち |
| [ADR-046](0046-gamma-control.md) | 夜間モードと `wlr-gamma-control` | 提案。実機での確認待ち |
| [ADR-047](0047-policy-overlays-and-messages.md) | ポリシーが一時的に出すオーバーレイと `kokectl` からのメッセージ | 提案。実際の画面での確認待ち |
| [ADR-048](0048-output-color-correction.md) | 出力の色の補正 | 提案。実機での確認待ち |
| [ADR-049](0049-input-devices.md) | 入力機器ごとの設定と画面への割り当て | 提案。実機での確認待ち |
| [ADR-050](0050-touch-screens.md) | タッチパネルの入力 | 提案。実機での確認待ち |
| [ADR-051](0051-switchable-shares-and-virtual-monitors.md) | 共有中の対象の切り替えと、仮想モニターの共有 | 提案。仮想モニターはデフォルトで無効。実際の共有での確認待ち |
| [ADR-052](0052-agent-grant-lifetime.md) | エージェントの許可の期限と閲覧・操作の一括申請 | 提案。基本方針 3 点は承認済み |

ADR-036 は欠番です。アプリごとの systemd scope に割り当てましたが、2026-12-24 に実装しないと決めました。理由は [ADR-020](0020-processes-config-and-ipc.md) の「検討した代替案と結果」に記載しています。

## 書き方

1. ファイル名は `NNNN-短い-slug.md` とし、一度付けた番号は変更しません。
2. タイトル、ステータス、背景、決定、検討した代替案、結果、参照先を記載します。
3. 決定を変更するときは新しい ADR を作り、旧 ADR に置き換え先を明記します。一部だけ変更する場合は、対象の決定番号と残りの決定のステータスを記載します。
4. 適用範囲を広げる場合は、元の決定番号を保ち、該当箇所に適用条件とマイルストーン、日付を記載します。

実装との照合待ちは「草案」、比較テストなどの検証待ちは「提案」とします。ユーザーの承認を得たとき、またはマイルストーンの完了時に実装と照合して確定したときに「承認済み」にします。

## ソースコードの参照先

`SU/` は Smithay のソースを指します。初期のリビジョンは `928d4a9b` です。M3-0 で `cf43a02a`、M5a で `8a270232`、M5b で `023b78b1`、M6 で `24647fc8` に更新しました。以降は各 ADR に記載したリビジョンを使います。

`~/git/wlroots` `~/git/wayfire` `~/git/linux-6.17.9` は当時の調査環境にあるローカルのソースを指します。
