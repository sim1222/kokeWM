<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# 設計メモと仕様表

## 設定

- [TOML の読み込み、エラー診断、補完用スキーマの更新](config-schema.md)
- [トラックパッドの設定、ジェスチャーの振り分けと慣性](trackpad.md)

## 画面出力とキャプチャ

設定方法と動作条件は利用ガイドの [VRR と HDR の設定](../daily-use.md#vrr-と-hdr-の設定)を参照してください。

- [全画面表示に合わせた HDR の自動切替](automatic-hdr.md)
- [合成後の出力に適用するブルーノイズディザリング](blue-noise-output.md)
- [10 ビット SDR・HDR10 の直接スキャンアウトと HDR ハードウェアカーソル](deep-scanout.md)
- [PipeWire での HDR モニター共有と SDR への切り替え](pipewire-hdr-capture.md)
- [フレームの遅延と表示間隔](frame-latency.md) — VRR の適用状態と計測値の読み方
- [Wayland の tearing-control](tearing-control.md)
- [全画面表示で非同期フリップを使う条件と VRR の関係](tty-immediate-vrr.md)
- [Atomic KMS へのフリップ要求と再試行](atomic-async-page-flip.md)
- [VRR の FPS 上限、低 FPS 時のフレーム反復、ちらつき対策](vrr-pacing.md) — 出力ごとの設定と `kokectl debug vrr` の診断項目

## 入力

- [Wayland クライアントからのポインター移動](pointer-warp.md)
- [ユーザーとエージェントの操作権](agent-control.md) — デスクトップ全体とウィンドウ単位の委任、エージェントの名前、入力に使う seat、操作中の表示、ユーザーが取り戻す手順
- [Computer Use の CLI と C# SDK](agent-sdk.md) — REPL での使い方、接続先、観測と操作、seat の選択、スキルの有効化
- [エージェント専用セッション](agent-sessions.md) — headless とネストの起動、接続の受け渡し、アプリの隔離と限界

## 検討中の変更

- [エージェントの操作 API とリモート入力の検討経緯](remote-input-and-agent-plan.md) — wayvnc での操作は[実装済み](../daily-use.md#wayvnc-から操作する)です。
- [HDR 出力のカーソル](../adr/0009-hdr-output-cursor.md) — 白の明るさと輪郭を実機で確認してから承認します。
- Glass テーマでは、ウィンドウを `Drawn::Under` で描画すると枠のグラデーションが消えます。修正時は GPU テストを先に追加します。旧判断ログの J-12546 を参照してください。
- `kokectl` から C# ポリシーにメッセージを送る機能 — 2026-12-24 に対応を延期しました。契約にイベントを 1 種類だけ追加し、結果は返さず、タイマーも設けない案です。定期実行は systemd timer から `kokectl` を呼べば代用できます。
- 夜間の色温度調整 — `wlr-gamma-control` を公開していないため、wlsunset などは使えません。HDR と直接スキャンアウトを考慮すると、kokeWM の色変換に組み込む案が有力です。
- カスタムモード — EDID にない解像度やリフレッシュレートを指定する機能です。2026-12-24 に当面は不要と判断しました。実装する場合は、確認がなければ元のモードに戻す仕組みが必要です。[ADR-030](../adr/0030-shell-protocols.md) の決定 21 に従い、output-management からの要求も適用しません。

2026-12-24 に加えた機能の多くは、実機や実際のアプリでの確認待ちです。確認項目は [ADR-035](../adr/0035-small-window-protocols-and-tier-7.md) から [ADR-044](../adr/0044-drm-lease-for-vr-headsets.md) の「未確認」に記載しています。スリープとロックは [ADR-024](../adr/0024-portal-and-dbus-faces.md) の決定 12 と 20 を、実際の logind とモニターで確かめます。

[旧判断ログの付録](open-items.md)には、実機での検証を待っている項目や保留中の案も残っています。判断番号は[原文](judgment-log.md)で検索できます。

## ポリシーの互換性

現在のスキーマは [policy.proto](../../proto/kokewm/policy/v1/policy.proto)を参照してください。各 Tier の表にはフィールド番号、送信条件、Rust と C# で共用するテストデータをまとめています。

| 契約 v2 | 仕様表 |
|---|---|
| Tier 2 | [エフェクト](m4-stage2-freeze.md) |
| Tier 3 | [UI とシェル](m6-stage3-freeze.md) |
| Tier 4 | [C# エフェクトとシェーダ](m7-stage4-freeze.md) |
| Tier 5 | [テキストの影、カーソル、ワークスペース間の移動など](m8-stage5-freeze.md)・凍結候補 |
| Tier 6 | [カーソル移動とタイル配置](../adr/0022-policy-contract-v2.md) |
| Tier 7 | [ダイアログ、タグ、ベル](../adr/0022-policy-contract-v2.md#tier-7-のダイアログタグベル)・凍結候補 |

仕様変更時は [ADR-022](../adr/0022-policy-contract-v2.md) と[互換性テスト用の記述子](../../proto/kokewm/policy/v1/frozen/README.md)を確認してください。

## 実装・テストの参照資料

[システム全体へのインストール](system-install-plan.md)には、パッケージの構成とライセンス表記の要件をまとめています。

実装やテストでは、以下の表や手順を章番号で参照しています。当時の検証条件を確認する際に使ってください。

- [プレーン割り当てと VRR](m5a-tables.md)、[カラーマネジメントと YUV](m5b-tables.md)、[出力構成の変更案](m6-output-change.md)
- TTY テストの手順は [S9](m5a-s9.md)、[S10](m5b-s10.md)、[S11](m6-s11.md)を参照してください。
- GPU テストには、変更がなくても失敗するものがあります。[一覧と原因](gpu-test-failures.md)を参照してください。
- [M6 の完了条件とテスト](m6-plan.md)はテストコードが直接読み取ります。[照合方法](m6-conditions.md)も参照してください。
