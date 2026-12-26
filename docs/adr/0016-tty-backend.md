<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR-016 TTY バックエンドとセッション管理

一部置き換え済み。決定 3 は [ADR-019](0019-outputs-hotplug-and-frame-clock.md)、決定 8 の終了操作は [ADR-017](0017-input-and-key-ownership.md) に従う。他の決定は 2026-10-08 に承認、2026-10-09 に適用範囲を確認した。デスクトップとの往復テストの条件は 2026-10-10 に確定した。

## 背景

実機でモニターと入力デバイスを制御できるのは、セッションがアクティブな間に限られる。VT の切り替えで DRM master を失ってもクライアントの状態を維持し、復帰時に現在のモニター構成で描き直せるようにする。

## 決定

### 1. seat を通して GPU にアクセスする

[`backend::tty`](../../crates/kokewm-core/src/backend/tty/) は libseat と logind を使い、seat の有効化を最大 5 秒待つ。最初の render node で GPU を選び、同じ GPU の primary node を seat 経由で開く。Smithay の `DrmDevice` と `DrmCompositor` を使い、`ScanoutChain`、`KmsSession`、`VtSwitch` の境界でテスト用の実装と切り替える。

### 2. 合成用バッファは primary プレーンの制約に合わせる

GBM の `RENDERING | SCANOUT` を指定し、プレーンとレンダラーに共通するモディファイアを使う。`--modifiers` で LINEAR、4_TILED、RC_CCS、RC_CCS_CC の許可範囲を絞れる。MC_CCS は使わない。

`ScanoutDepth` は 8 bit に XR24、10 bit に XR30 を優先し、予備として AR24 と AR30 を使う。8 bit で作成し、HDR では `KmsScanout::set_format` で切り替える。直接スキャンアウト、カーソル、オーバーレイの選択は [ADR-028](0028-planes-scanout-and-vrr.md) に従う。

### 3. 接続された出力をプロファイルに従って有効化する

起動時は `StartState::AllOff` でデバイスを開く。`outputs.toml` と起動オプションから有効な出力を決め、出力ごとに最初のフレームをコミットする。複数出力の割り当てと構成変更は ADR-019 の決定 1〜6 を参照。VR ヘッドセットと貸し出し用のコネクターは対象から外す([ADR-044](0044-drm-lease-for-vr-headsets.md))。

### 4. スケールとリフレッシュレートは出力ごとに管理する

デフォルトの倍率は 1。`--tty-scale` を指定すると全出力の倍率を上書きする。リフレッシュレートは DRM モードから取得する。色設定は [ADR-008](0008-connector-color-state-and-hdr-switch.md) の `ColorWriter` が管理する。

### 5. 出力ごとに未完了のフリップを 1 件に制限する

vblank でフレームクロックを進め、前のフリップが完了してから次を送る。通常は 1 秒以上の遅延を警告し、12 秒で終了コード 4 とする。サスペンドをまたぐ遅延は INFO に下げるが、12 秒の上限は維持する。

### 6. フリップと GPU の書き込みを同期する

KMS に `IN_FENCE_FD` を渡す。`needs_sync` で未完了のフェンスを KMS に渡せない場合は、書き込み中のフレームを表示せず終了コード 4 とする。[ADR-015](0015-external-dmabuf-sync.md) の同期条件を参照。

### 7. VT 切り替えではセッションの状態を保つ

- 一時停止時は押したままのキーとボタンを解放し、libinput を停止する。各出力の時計を止め、クライアントには代替タイマーで約 1 Hz の応答を返す。
- 停止中は出力構成を保持し、ホットプラグを KMS に反映しない。`kokectl` による出力変更も拒否する。
- 停止時にすべての DRM リースを終了する。カーネルに残ったリースは、復帰時に `KmsSession::activate` と `reset` が最初に取り消す(ADR-044 の決定 7)。
- 復帰時は `KmsSession::activate` に出力ごとの色設定を渡す。表示中の出力をリセットし、履歴を無効化して全面を描き直す。

停止処理と競合してページフリップが `EACCES` になった場合は再試行する。DRM master 喪失による modeset の拒否は実機で未確認。`scripts/tty-run.sh` はデスクトップの停止時の CRTC と起動時の `current_crtc` が食い違う場合、往復テストを中断する。VT 切り替え前に全コネクタを CRTC から外す案は採用していない。

### 8. 終了時は出力と色設定を解放する

通常は `Mod+Shift+E` を 2 秒以内に 2 回押す。ロック中は無効で、ロック開始時に 1 回目の入力も取り消す。`Ctrl+Alt+F1–F12` はロック中も VT 切り替えに使える。

`Runtime::exit` がクライアント接続を閉じ、GPU の処理完了を待つ。出力を破棄した後、`ReleasedOnDrop` が変更済みのコネクタを SDR のデフォルトに戻してデバイスを停止する。

### 9. `--tty-check` では表示内容を変えない

`StartState::Unchanged` で seat、GPU、KMS、EDID とプロファイルを調べる。選んだ出力で `TEST_ONLY` と黒いフレームの描画まで確認し、フレームは送らない。クライアントを起動せず、接続も受け付けない。

### 10. 実機固有の操作と共通の処理を分ける

TTY 固有の処理は seat、libinput、DRM/KMS と VT の制御。入力の振り分けは ADR-017、出力の再構成は ADR-019、GPU の再作成は [ADR-021](0021-device-loss-recovery.md) に従う。往復テストには `--tty-vt-roundtrip VT:AFTER[:N]` を使い、デフォルトで 3 回復帰する。TTY で任意指定の `--exit-after` は 600 秒以下とする。
