<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# wayvnc とエージェントのリモート入力

> これは実装前の計画です。現在の仕様は[ユーザーとエージェントの操作権](agent-control.md)を参照してください。wayvnc からの操作には現在、物理デバイスと同じ seat を使えます。設定と制限は[利用ガイド](../daily-use.md#wayvnc-から操作する)を参照してください。

M9 の設計候補。実装方式と権限モデルは未決。4 章の Q1〜Q11 に回答がそろってから実装計画と ADR に反映する。作業規模は概算。

- **P1** — wayvnc でデスクトップを閲覧・操作できるようにする。
- **P2** — エージェントがウィンドウを列挙し、個別に画像を取得して、仮想ポインタやキーボードで操作できる API を用意する。

**1 つのウィンドウに仮想ポインタをいくつでも作成できることが必須。** 各ポインタは独立した位置とボタンの状態を持つ。複数のポインタからの操作を同時に届けるか、順番に処理するかは Q2 で決める。

## 1. 現在の実装

| 機能 | 対応状況 |
|---|---|
| [入力デバイス](../../crates/kokewm-core/src/app/seat.rs) | `wl_seat` は `seat0` の 1 つ。ポインタとキーボードを持つ。 |
| [仮想キーボード](../../crates/kokewm-core/src/protocols/virtual_keyboard.rs) | `zwp_virtual_keyboard_manager_v1` v1 を独自実装し、`ORDINARY` の全クライアントに公開している。この公開範囲の承認は保留中。 |
| 仮想ポインタ | kokeWM は `zwlr_virtual_pointer_manager_v1` を公開していない。同梱の [Smithay](../../third_party/smithay/src/wayland/virtual_pointer/) に v2 の実装がある。 |
| 一時的な seat | `ext_transient_seat_manager_v1` は kokeWM、Smithay とも未対応。wayland-protocols の staging に XML とバインディングがある。 |
| [画面キャプチャ](../../crates/kokewm-core/src/app/capture.rs) | `CAPTURE` 権限で ext-image-copy-capture を利用できる。モニター、toplevel、カーソルの各セッションに対応。上限はクライアントごとに 64、全体で 1024。`zwlr_screencopy_manager_v1` は未対応。 |
| [シェル関連のプロトコル](../adr/0030-shell-protocols.md) | ext-foreign-toplevel-list、wlr-foreign-toplevel、wlr-output-management、output-power、wlr と ext の data-control に対応。 |
| [IPC](../../crates/koke-ipc/src/request.rs) | `SO_PEERCRED` で同じ UID に限定。ウィンドウ一覧、アクティブ化、終了要求、ワークスペース操作、イベント購読、`kokectl screenshot window` に対応。ID は ext-foreign-toplevel の identifier と共通で、タイトルは返さない。入力を送る API はない。 |
| [RemoteDesktop](../../crates/koke-dbus/src/mutter/screen_cast.rs) と libei | RemoteDesktop のセッション ID を指定すると `NotSupported` を返す。Smithay の libei バックエンドは無効。 |

[`ClientCaps`](../../crates/kokewm-core/src/app/client/caps.rs) は `u16` のうち 13 ビットを使用し、残りは 3 ビット。security-context 経由で接続するサンドボックス内のクライアントには権限を付与しない。

### Headless の制約

[`--backend headless`](../../crates/kokewm-core/src/app/headless.rs) には物理入力デバイスも仮想ポインタもない。仮想キーボードは他のバックエンドと同じ入力処理を通るが、キーバインドは発動しない。

出力 `HEADLESS-n` の構成は起動時の `--outputs` で固定する。[出力設定と電源操作](../../crates/kokewm-core/src/app/headless/ipc.rs) に対する応答は次のとおり。

- `kokectl` の出力変更と電源操作、output-management の `test` と `apply` は `Unsupported` を返す。
- [output-power](../../crates/kokewm-core/src/app/power.rs) は `failed` を返す。
- [カスタムモード](../../crates/kokewm-core/src/app/output_change.rs) は全バックエンドで拒否する。

## 2. P1 — wayvnc でデスクトップを操作する

### 必要なプロトコル

wayvnc のバイナリと man ページから整理した要件。実際の接続は未検証。

| 用途 | wayvnc の要件 | kokeWM で必要な対応 |
|---|---|---|
| 画面の取得 | ext-image-copy-capture と出力ソース、または `zwlr_screencopy_manager_v1` | 既存の ext 実装だけで `wayvnc -d` が動くか確認する。 |
| ポインタ入力 | `zwlr_virtual_pointer_manager_v1` v2 の `create_virtual_pointer_with_output` | 新規対応が必要。入力を無効にする `-d` では不要。 |
| キー入力 | `zwp_virtual_keyboard_manager_v1` | 既存実装のキーマップと修飾キーの扱いを確認する。`-d` では不要。 |
| クライアント別の seat | `-t` 使用時に `ext_transient_seat_manager_v1` | 一時的な seat を追加・削除できるようにする。 |
| その他のオプション | `-T` の toplevel ソース、カーソルセッション、output-power、output-management、data-control | 各プロトコルは実装済み。Headless での解像度変更には 1 章の制約がある。 |

### 入力処理で検討する点

- **キーマップ** — [仮想キーボードのキーマップ](../../crates/kokewm-core/src/app/ime/virtual_keyboard.rs) が seat 側と文字列で一致しない場合、最初のレイアウトの第 1 レベルの keysym でキーを変換し、修飾状態の指定を無視する。Shift が必要な記号がずれる可能性がある。まず `wayvnc -k <配列>` で seat と同じ配列を指定して検証する。
- **ショートカットと IME** — [仮想キー入力](../../crates/kokewm-core/src/app/input.rs) はキーバインドや IME のグラブを経由しない。現状では VNC から Super キーの組み合わせや Alt+Tab、fcitx5 の変換は使えない。緊急操作は引き続き物理キーに限定する。
- **ボタン** — Smithay は仮想ポインタごとに押下状態を記録し、ポインタの破棄時にボタンを解放する。kokeWM は [単一の `Vec`](../../crates/kokewm-core/src/app/input/pointer.rs) で管理している。物理マウスと VNC が互いのボタンを解放しないよう、入力元ごとに押下を数える。
- **アイドル判定** — [仮想キー入力は操作としてカウントしない](../../crates/kokewm-core/src/app/idle.rs)。ポインタイベントは入力元を区別できず、すべてカウントする。VNC でキーだけを使っていると、DPMS で画面が消えて wayvnc のキャプチャも止まる可能性がある。
- **絶対座標** — Smithay は座標を `0..1` に正規化する。kokeWM の `PointerMotionAbsolute` には `OutputId` が必要。出力指定がない場合は全出力の配置を基準に変換する。
- **公開範囲** — 仮想ポインタを `ORDINARY` に含めると、サンドボックス外のクライアントに入力の注入を許可することになる。キャプチャと同じ権限モデルを入力にも適用するにはユーザーの承認が必要。別案は fcitx5 と同様、kokeWM が `Socket(caps)` で起動するサービスに絞ること。
- **キャプチャ中の表示** — インジケーターはスキャンアウト時だけ描画するため、VNC の映像には映らない。

### 実装順の案

| 作業 | 規模 | 内容 |
|---|---|---|
| P1-0 | 小 | ネストした kokeWM で `wayvnc -d -L debug` を 1 回実行し、ext と screencopy のどちらを使うか確認する。ユーザーのセッションでは実行しない。 |
| P1-1 | 中 | `VIRTUAL_POINTER` 権限と Smithay の仮想ポインタ用グローバルを追加する。`InputEvent` への変換、入力元別のボタン管理、全出力にまたがる座標変換、テストクライアントを実装する。 |
| P1-2 | 小〜中 | Q11 の回答をもとにキーバインドとアイドル判定を実装する。キーマップの扱いを決め、[利用ガイド](../daily-use.md) に wayvnc の手順を追加する。 |
| P1-3 | 大 | 複数の seat に対応し、`ext-transient-seat-v1` の `ext_transient_seat_manager_v1` を独自実装する。ロック中はすべての VNC 用 seat の入力先をロック画面に限定する。Smithay の変更条件は 3 章を参照。 |
| P1-4 | 任意 | P1-0 で必要と判明した場合に限り wlr-screencopy を実装する。 |

RemoteDesktop ポータルと libei は別途検討する。この計画では [ADR-024](../adr/0024-portal-and-dbus-faces.md) の `NotSupported` を維持する。

## 3. P2 — エージェント向けの操作 API

### 入力の届け方

| 案 | 仕組み | 制約 |
|---|---|---|
| A. ポインタごとに専用の seat を作る | Smithay の `Seat` にポインタとキーボードを持たせる。フォーカス、ポップアップのグラブ、クリップボード、キーマップを seat ごとに管理する。 | クライアント側で複数の seat に対応する必要がある。kokeWM と Smithay の改修範囲も広い。 |
| B. `seat0` を一時的に使う | 物理ポインタが対象クライアント上にない間に、enter、移動、ボタン操作、leave をまとめて送る。 | 同じクライアントへの操作は順番に処理する。物理ポインタと競合した場合は待機または拒否する。 |
| C. 専用の Headless セッションを使う | `--backend headless` で `seat0`、仮想ポインタ、仮想キーボード、ext キャプチャを使う。 | ユーザーのセッションから分離できる。既存のユーザーウィンドウは操作できない。 |

推奨案は P1-1 だけで試せる C から始め、通常は A を使い、複数の seat に対応しないアプリ向けに B を用意する構成。採用する方式は Q1 で決める。

### API とモジュール

まず [`koke-ipc`](../../crates/koke-ipc/src/request.rs) に次の要求を追加し、`kokectl agent …` と MCP から呼び出す案を想定している。

| 操作 | IPC リクエスト案 |
|---|---|
| ポインタの作成・破棄 | `AgentPointerCreate{window}` `AgentPointerDestroy` |
| ポインタの移動・クリック・スクロール | `AgentPointerMove` `AgentPointerButton` `AgentPointerAxis` |
| キーと文字の入力 | `AgentKey` `AgentType{text}` |

kokeWM 独自の Wayland プロトコルを作る場合は新規設計になる。現在の [`proto/`](../../proto/) にあるのはポリシー用の Protobuf 定義のみ。

- `input::agent` は `AgentPointerId`、ウィンドウ内の位置、ボタンの押下状態、ポインタの寿命、A と B の選択と競合処理を管理する。Wayland に依存しない L0 のロジックとしてテストする。
- `app::agent` は seat を管理し、対象ウィンドウのサブサーフェスとポップアップだけをヒットテストする。結果を `PointerHandle` の `motion` `button` `axis` `frame` に渡す。モジュールの境界はトレイトで定義する。
- 既存の `pointer::button` は最初の押下時に `focus_and_raise` を呼ぶ。装飾、オーバービュー、対象選択、移動やリサイズ、xdg-activation のシリアルにも影響するため、エージェント用の処理を分ける。

座標はウィンドウのジオメトリを基準に論理 px で指定する。画像にはスケールと画像内のジオメトリ原点を添える。A 案では `PointerHandle::motion` に対象サーフェスと位置を渡せるため、非表示のウィンドウにも入力できる可能性がある。実際の挙動は未検証。

### 複数の seat に対応するための変更

Smithay の `wl_seat` グローバルには `can_view` フィルターがなく、エージェント用の seat が全クライアントに公開される。`Seat::global()` と `remove_global` で公開は止められるが、`SeatState.seats` から取り除く API はない。

公開範囲の制御と削除には Smithay のローカルパッチが必要になる。番号は 24 からとし、適用には [ADR-002 の決定 4](../adr/0002-smithay-tracking.md) に従ってユーザーの承認を得る。upstream には提出しない。

| 変更箇所 | 対応内容 |
|---|---|
| 入力とフォーカス | `SeatHandler` が対象の seat を確認してからテキスト入力のフォーカスとカーソルを更新するようにする。`focus::effective` もキーボードの所有者を 1 つしか想定していない。 |
| Wayland オブジェクト | `wl_pointer` `wl_keyboard` `wl_data_device`、text-input、cursor-shape、pointer-constraints を seat ごとに管理する。image-copy のカーソルセッションでも現在無視している `wl_pointer` を識別する。 |
| プロトコル | text-input-v3、input-method-v2、virtual-keyboard の単一 seat 前提を見直す。`xdg_popup.grab(seat, serial)` とクライアントごとの入力シリアルを seat 別に扱う。 |
| 参照箇所 | テストを除き `seat.pointer` と `seat.keyboard` への参照は 18 ファイルに 64 か所ある。 |

GTK、Qt、Chromium、Electron、xwayland-satellite で複数の seat を扱えるかは未確認。特に Chromium と Electron では 1 つしか使えない可能性がある。グローバル削除時に異常終了するクライアントがあれば、seat の再利用を検討する。

seat ごとに `wl_keyboard` がキーマップのファイルディスクリプターを送る。[`app::fd_limit`](../../crates/kokewm-core/src/app/fd_limit.rs) と [`app::fd_pressure`](../../crates/kokewm-core/src/app/fd_pressure.rs) への影響を確認する。リソース保護のためにポインタ数を制限する場合は、通常の用途を妨げない上限を検討し、事前にユーザーに確認する。

### フォーカスと文字入力

A 案ではエージェント用 seat のフォーカスを `wm::Focus` から分離する。物理ポインタを動かさず、ユーザーのフォーカスやウィンドウの重なり順も変えない方針を推奨する。エージェントが開いたウィンドウの xdg-activation でフォーカスが移らないようにする必要がある。

この場合、対象ウィンドウには xdg の `activated` 状態が付かない。キー入力を受け付けるかはアプリごとに検証する。

IME は seat ごとに 1 つ。エージェント用 seat では fcitx5 を経由せず、専用の `KeyboardHandle` とキーマップで日本語を含む Unicode の keysym を送る案がある。`seat0` のキーマップを差し替える `inject_text_keysyms` は使わない。text-input-v3 の commit を使う案は Q8 で比較する。

### キャプチャ

ext の toplevel キャプチャはオフスクリーンで描画するため、非表示でも取得間隔に合わせて更新できる。カーソルは映らず、ジオメトリの外に出たポップアップは切れる。たとえばメニューの一部が画像に入らない。

[`kokectl screenshot window`](../../crates/kokewm-core/src/app/screenshot/window.rs) は装飾と影を含めて撮影するが、非表示のウィンドウは撮影できない。エージェント向けに返す画像の範囲と、非表示のウィンドウを扱うかは Q6、Q7 で決める。

### 操作権限と停止手段の案

- デフォルトでは無効にし、設定で明示的に有効化する。同じ UID の IPC クライアントに許可するか、ウィンドウ単位で許可を求めるかは Q4 で決める。
- ロック中はエージェントの操作を拒否する。VNC 用 seat からはロック画面だけを操作できるようにする。
- ポータルのダイアログ `PORTAL_DIALOG`、polkit、kokeWM 自身の UI は操作対象から除外する。
- 共有中のウィンドウを示す `Captured` と同様に、操作中のウィンドウに印を付ける。仮想カーソルの描画は既存のカーソル処理と調整する。
- 物理キーでのみ実行できる緊急停止操作を用意する。操作状況を INFO ログと `kokectl debug` で確認できるようにする。

エージェントの状態を `World` に追加するには、凍結済みのポリシー契約を変更する必要がある。コンポジタがインジケーターを描画すれば契約を変更せずに済む。

### 実装順の案

| 作業 | 規模 | 内容 |
|---|---|---|
| P2-0 | 小 | P1-1 を使い、C 案の専用 Headless セッションを用意する。 |
| P2-1 | 大 | P1-3 を前提に A 案の seat、IPC、`kokectl agent`、キャプチャ拡張と安全対策を実装する。 |
| P2-2 | 中 | 複数の seat に対応しないクライアント向けに B 案を実装する。 |
| P2-3 | 小 | MCP アダプターとドキュメントを用意する。必要に応じて独自プロトコルを検討する。 |

## 4. 未決事項

| 項目 | 決めること |
|---|---|
| Q1 方式 | A、B、C のどれを採用するか。推奨は C から始め、A を標準、B を互換性確保の手段にする構成。 |
| Q2 同時操作 | 複数の seat に対応するクライアントでは、同じウィンドウへの操作を同時に届けるか。常に順番に処理するか。 |
| Q3 フォーカス | エージェントのクリックで対象にフォーカスを移すか、前面に出すか。推奨はどちらもしない。 |
| Q4 権限 | 設定で有効にすれば同じ UID から利用できるようにするか。ウィンドウごとに許可を求めるか。 |
| Q5 タイトル | 現在の IPC では返さないウィンドウタイトルをエージェントに渡すか。 |
| Q6 画像 | ジオメトリ内だけを返すか、ポップアップまで含めるか。スケールを 1 に固定するか。 |
| Q7 非表示のウィンドウ | 最小化したウィンドウや別のワークスペースにあるウィンドウも操作対象にするか。 |
| Q8 文字入力 | keysym を送るか、text-input-v3 の commit を使うか。 |
| Q9 クリップボード | エージェントとユーザーのクリップボードを分離するか。 |
| Q10 VNC の仮想ポインタ | 仮想キーボードと合わせて `ORDINARY` への公開を認めるか、kokeWM が起動したサービスだけに限定するか。 |
| Q11 VNC の仮想キーボード | キーバインドを有効にするか。キー入力をアイドル判定で操作としてカウントするか。 |

## 5. 検証環境と変更対象の ADR

[`scripts/check-forbidden.sh`](../../scripts/check-forbidden.sh) に従い、テストやスクリプトからユーザーのセッションに入力を送らない。E2E テストで入力を送る先はハーネスが起動した Headless のホストに限る。

既存の [testkit の injector](../../crates/kokewm-core/src/testkit/host_input/injector.rs) は `connect` で接続先をチェックし、Headless の sway に `zwlr_virtual_pointer_v1` と仮想キーボードから入力を送る。P1-1 のテストクライアントに流用できるか確認する。

| 設計判断 | 実装時に見直す内容 |
|---|---|
| [ADR-010](../adr/0010-capture-scheduling.md) | ポップアップを含む画像、非表示ウィンドウ、座標メタデータ |
| [ADR-017](../adr/0017-input-and-key-ownership.md) | キーボードの所有者、IME、緊急操作、入力元別のボタン管理 |
| [ADR-020](../adr/0020-processes-config-and-ipc.md) | IPC への入力要求の追加、専用ソケットで起動するサービスの権限 |
