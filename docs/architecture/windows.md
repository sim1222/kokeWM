<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ウィンドウ管理とポリシー

[アーキテクチャ](../architecture.md) / [ポリシーの設計](../adr/0018-policy-contract.md) / [プロトコルの互換性](../adr/0022-policy-contract-v2.md)

## ウィンドウが表示されるまで

1. クライアントが `xdg_toplevel` を作ると、[`app::windows`](../../crates/kokewm-core/src/app/windows.rs) がウィンドウを [`wm::Windows`](../../crates/kokewm-core/src/wm/mod.rs) に登録する。
2. 最初の `commit` でポリシーに初期配置を問い合わせる。応答を受け取るか、期限に達して配置が決まるまで、最初の `configure` は送らない。
3. クライアントが最初のバッファをコミットすると、決定した位置にウィンドウを表示する。ユーザーが別のウィンドウに入力中なら、原則としてその背後に置く。
4. `xdg_toplevel` とサーフェスのどちらかが破棄された時点で登録を解除する。切断時には両方の通知が届くため、二重に解除しても状態が壊れないようにする。

クライアントが `xdg-session-management-v1` でウィンドウの復元を要求した場合は、手順 2 の応答に含まれる位置、サイズ、最大化などの状態、ワークスペースを[`app::session_restore`](../../crates/kokewm-core/src/app/session_restore.rs) の記録に置き換える。ただし、通常の起動を要求された場合など、ワークスペースを復元しないときはポリシーの応答に従う。

ポリシーがまだワークスペースを宣言していなければ、宣言を受け取った時点で元のワークスペースへ移す。前回のモニターが外れていれば、ウィンドウがそのモニターに戻った時点で元のワークスペースへ移す。ログイン中はポリシーが宣言し直しても元のワークスペースに置き続け、ユーザーが自分で動かしたウィンドウは移さない。詳細は [ADR-038](../adr/0038-session-restore.md) を参照。

表示後に複数のウィンドウをまとめて操作するとき、サイズ変更があれば [`wm::txn`](../../crates/kokewm-core/src/wm/txn.rs) が位置と重なり順の変更を保留する。[配置処理](../../crates/kokewm-core/src/app/arrange.rs) は全対象が新サイズの `configure` に対応する変更をコミットするか、100 ms 経過した時点でまとめて反映する。移動だけなら即座に反映する。

## ポリシーへの問い合わせ

C# ホストが `Hello` で対応バージョンの範囲を送り、[`koke-policy::session`](../../crates/koke-policy/src/session.rs) が双方で使える最新バージョンを選ぶ。コンポジタはバージョン 2〜7 に対応する。共通のバージョンがなければ接続を拒否する。

接続時にウィンドウや出力の状態をまとめた `World` を送り、その後は要求やイベントに先立って差分を送る。ホストが `Resync` を要求すると全体を再送する。

| 変更したい内容 | 実装 |
|---|---|
| メッセージの定義 | [policy.proto](../../proto/kokewm/policy/v1/policy.proto) と [Rust の契約型](../../crates/koke-policy/src/contract.rs) |
| バージョン別の送信内容 | [Rust の送信フィルター](../../crates/koke-policy/src/tier.rs) と [C# の TierGate](../../policy/Koke.Policy.Host/TierGate.cs) |
| 内部 ID や座標と契約型の変換 | [`app::policy::bridge`](../../crates/kokewm-core/src/app/policy/bridge.rs) |
| 操作の検証と補正 | [`koke-policy::check`](../../crates/koke-policy/src/check.rs) |
| 互換性の確認 | [互換性テスト](../../crates/koke-policy/tests/compatibility.rs) と [共通テストデータ](../../proto/kokewm/policy/v1/testdata/) |

### 応答が遅れたとき

[`Failover`](../../crates/kokewm-core/src/app/policy/failover.rs) は配置を問い合わせる時点で、同じ状態から Rust の `FloatingPolicy` にも回答を作らせておく。採用する回答は [通信処理](../../crates/kokewm-core/src/app/policy/remote.rs) が応答を受信した時刻で決める。

- 期限内に受信した有効な回答は、メインループが取り出した時点で期限を過ぎていても採用する。
- 期限を過ぎて届いた回答は破棄し、用意しておいた配置を使う。未接続の場合や回答の種類が異なる場合も、すぐに代替の配置を使う。
- ポリシーが登録したキーバインドのコールバックは登録元だけが処理する。コールバックのタイムアウト時に別の操作を代行することはない。

### ホットリロード

[C# ホスト](../../policy/Koke.Policy.Host/GenerationalPolicy.cs) は各メッセージの処理が終わった時点でポリシーを切り替える。`ResetDeclarations` と新しい宣言をまとめて送り、キーのコールバック ID にも世代番号を含める。古い世代へのコールバックを新しいポリシーで実行すると、別の処理が起動しかねない。

新しいポリシーが試用中に例外を繰り返すと、直前の世代か C# ホスト内蔵のポリシーに戻る。ホスト自体が応答できない場合は Rust 側で処理する。詳細は [ADR-023](../adr/0023-csharp-policy-source-and-hot-reload.md) を参照。

### `kokectl` からの操作

`kokectl toplevel` の状態変更は、タスクバーと同じ [`app::policy::toplevel`](../../crates/kokewm-core/src/app/policy/toplevel.rs) を通じてポリシーに判断を求める。移動、サイズ変更、別のワークスペースや出力への移動は [`app::policy::window_requests`](../../crates/kokewm-core/src/app/policy/window_requests.rs) がその場で実行する。結果はドラッグ終了時と同じ `WindowChanged{INTERACTIVE}` でポリシーに伝える。移動とサイズ変更には、ポリシーの `Place` と同じ検証を行う。

別の出力へ送ったウィンドウは `wm::Arrival::Sent` で追跡する。`app::arrange` の `join_arrival` は、実際のサイズに基づいてウィンドウが移動先の出力にあると判定したときだけワークスペースを変える。100 ms の期限が来て位置を反映してもウィンドウが元の出力に残っていれば、`wm::txn` の `hold_until` で `Held::Join` だけを再び保留する。移動時に送った configure に対する commit は期限を設けずに待つ。

待機中は元の出力が以前のワークスペースを表示している限り、ウィンドウを隠さない。ユーザーのドラッグ、ポリシーの `SetGroup`、新しい要求、アンマップのいずれかで待機を終了する。

ワークスペースが変わったときは、サイズの `GeometryTaken` より先に `WindowChanged{INTERACTIVE}` で新しいワークスペースを伝える。サイズだけが先に届くと、標準のポリシーは前のワークスペースのままモニターを移ったと見なし、表示中のワークスペースへ入れ直してしまう。

## Tier 6 のカーソル移動とタイル配置

### カーソル移動

- `Changes.WarpCursor(Point)` が `Command.WarpCursor` を作成し、ホストの `WireMapping` が `Command.warp_cursor` に変換する。Tier 5 以下の接続では `TierGate` がこの命令だけを除外する。古い接続から届いても `bundle::check` が拒否する。宣言やその保存形式は変わらない。
- `app::policy::bridge` から `Effect::WarpCursor` を受けた `app::arrange::Batch` は最後の有効な点だけを保つ。`commit_batch` で今すぐ反映できる窓の変更を済ませてから一度だけ動かす。サイズ変更の確定を待つ取引には残さない。後から届く commit でマウスの操作を巻き戻さないため。
- `app::input::pointer` の `State::warp_cursor` が掴み、ロックと制約を確かめ、相対移動と同じ `onto_desktop` で出力内に収める。`move_to` が移動先を当て直し、座席の motion と frame、デコレーション、カーソルの更新を行う。`cursor_moved` から通常のカーソルの再描画が全出力に届く。装置からの入力や相対移動は作らない。束の最後の `refresh_pointer` が窓の変化だけを `Scene` で知らせる。

### タイル配置

- `Changes.SetTiled(id, TiledEdges)` が `Command.SetTiled` を組み(世界にある窓には毎回)、`Reply.Manage` の `Tiled` が新しい窓の辺を持つ。ホストの `WireMapping` が `Command.set_tiled` と `ManageReply.tiled` に写し(辺がなければ外す)、段 5 以下には `TierGate` がどちらも外す。kokeWM も古い接続からの `SetTiled` を版で断り、`within_version` が `ManageReply.tiled` を外す。
- `app::policy::bridge` が `Effect::Tiled(id, wm::ops::TiledEdges)` と `Placement.tiled` に写す。辺は `wm::Windows` が窓ごとに持つ(`set_tiled`、`tiled`)。スナップの辺も `wm::Windows` が持つ(`set_snapped(id, Option<TiledEdges>)`、`snapped`)。どちらも値が変わったときだけ `generation` を進める。
- `app::arrange` の `retile` だけが、クライアントの次の configure に載せる `tiled_*` を決める: 最大化と全画面はなし、スナップした窓はスナップの辺、ほかはポリシーの辺。載せる辺で装飾の insets(`configured_insets`)が変わるときは、保留の大きさを、それを求めた枠のまま新しい insets の内側に直す(保留の大きさがなければ `held_place` か今の枠)。`set_mode_on`、`forget_snapped`、`unsnap`、`snap_to`、ポリシーの `Place`(`batch_effect`)、`commit_batch`、`place_new` がそれを呼ぶ。`set_tiled` は辺を覚えて束に印(`Batch::retile`)を付けるだけで、configure の状態には触らない(束の最大化が取り消す大きさ変えの configure に途中の辺が乗らない)。`apply_batch` は束の `Effect::Tiled` を先に当てるので、同じ窓の `Place` や大きさの状態の configure に辺が乗る。印の付いた窓(`SetTiled` と、スナップを終えた `Place` と `SetState`)には `commit_batch` が `retile` して辺だけの configure を送り、待たない。`resize_to` は枠が同じでも、次の configure の insets が見えている insets と違うか、前の束がまだその窓を待つなら configure を送り(状態が前と同じなら新しい serial で)、`Place` はそれを待つ(古い束の置き場が後の `Place` を上書きしない)。新しい置き場(`Place`、大きさの状態の置き場、スナップの戻し)は `supersede_places` で、待つ束と同じ束が持つその窓の `Place` と真ん中への置きを外し、その窓の落としの到着・加わり・動かしの終わりを新しい束へ移す。加わり(`Held::Join`)は落としを外した最も新しい置き場の矩形を持ち(同じ束の後の置き場は `Batch::superseded` が書き換える)、当たるときに `join_arrival` がそれを見て、落としの出力の上なら加わり、ほかでは到着を終えるだけにする(J-12838)。同じ束の 2 つ目の `Place` は、束がもう待つ configure に乗るが、その大きさが前に求めたものと違えば `resize_to` が求め直す(J-12836、J-12837)。
- kokeWM の装飾の状態 `SnappedLeft` などは、`ui::drive` の `window_states` がクライアントの状態から読むので、ポリシーの辺も映す。

## クライアントが伝えるウィンドウの情報(Tier 7)

- [`app::xdg_shell`](../../crates/kokewm-core/src/app/xdg_shell.rs) が xdg-dialog の `modal` を `ClientFacts` に格納する。[`app::toplevel_tag`](../../crates/kokewm-core/src/app/toplevel_tag.rs) が xdg-toplevel-tag の識別子と説明を契約で定めた上限で切り詰めて `wm::Windows` に渡す。識別子と説明はアンマップで消える。
- クリック時とアクティブ化を許可したときは `WmOp::FocusFront` でフォーカスを移す。親に表示中のモーダルダイアログがあれば、`wm::Windows::modal_front` がフォーカス先を選ぶ。ポリシーの `Command::Focus` は `WmOp::Focus` のまま。
- [`app::bell`](../../crates/kokewm-core/src/app/bell.rs) がクライアントごとにベルの間隔を確認し、ポリシーに通知して枠を光らせ、`[bell] command` を起動する。光はスキャンアウト専用の図形としてシーンに追加する。出力が光を描画している間だけ次のフレームを要求する。

上限や条件は [ADR-035](../adr/0035-small-window-protocols-and-tier-7.md) を参照。

## 入力とフォーカス

ポリシーはフォーカスするウィンドウを選ぶ。キーボード入力を受け取るサーフェスは、ロック画面、パネル、ポップアップのグラブも考慮して [`app::focus`](../../crates/kokewm-core/src/app/focus.rs) が決める。

- [`app::input`](../../crates/kokewm-core/src/app/input.rs) は libinput、Nested のホスト、テストからの入力を同じ経路で処理する。キーをショートカットとして消費した場合、キーを離したイベントだけがクライアントに届くことはない。
- [`app::input::tablet`](../../crates/kokewm-core/src/app/input/tablet.rs) はペンの位置へポインターを移動する。tablet-v2 に対応したクライアントの上ではペンのイベントだけを送り、それ以外の場所ではペンをポインターとして扱う([ADR-043](../adr/0043-drawing-tablets.md))。
- [`app::global_shortcuts`](../../crates/kokewm-core/src/app/global_shortcuts.rs) は、フォーカスのないアプリにも割り当てたキーの押下と解放を知らせる。物理キーボードのキーだけを使い、設定のキーバインドを優先する([ADR-037](../adr/0037-global-shortcuts-portal.md))。
- [`app::input::remote`](../../crates/kokewm-core/src/app/input/remote.rs) はポータル経由のリモート操作を受け取り、[`app::input::capture`](../../crates/kokewm-core/src/app/input/capture.rs) はポインターが画面の端を越えた後の入力を、別のマシンに送信するアプリへ渡す。どちらも `Mod+Shift+F12` で終了する([ADR-042](../adr/0042-remote-desktop-and-input-capture.md))。
- [`app::activation`](../../crates/kokewm-core/src/app/activation.rs) はアクティベーション要求時にトークンの有効期限を確認する。ポリシーの応答を待つ間にも入力やロック状態は変わるため、適用前にもう一度フォーカスを移せるか判定する。
- [ロック中](../../crates/kokewm-core/src/app/lock.rs) は各出力を不透明な背景で覆う。入力先はロック画面に限定し、IME にキーやテキストを渡さない。ミラー中のモニターを含む点灯中の全出力でロック画面か背景が表示されてからロック完了を通知する。
- [`app::locker`](../../crates/kokewm-core/src/app/locker.rs) は logind の `Lock` シグナルを受け取ったとき、スリープ前、無操作時間が設定値に達したときに `[lock]` のプログラムを起動し、ロックの状態を logind に伝える。解除できるのはロック画面のクライアントだけだ([ADR-024](../adr/0024-portal-and-dbus-faces.md) の決定 20)。

### ドラッグに付いたウィンドウ

切り離したタブなど、クライアントが `xdg_toplevel_drag_v1` でドラッグに関連付けたウィンドウは、ドラッグ中にポインターに追従する。

- [`protocols::xdg_toplevel_drag`](../../crates/kokewm-core/src/protocols/xdg_toplevel_drag.rs) がデータソースごとに関連付けたウィンドウとオフセットを保持する。
- [`app::toplevel_drag`](../../crates/kokewm-core/src/app/toplevel_drag.rs) の `follow_toplevel_drag` が、[`app::dnd`](../../crates/kokewm-core/src/app/dnd.rs) のドラッグに関連付けたウィンドウを確認し、マップ済みなら移動を開始する。ドラッグ開始時、`attach` 時、コミット時、関連付けの解除時に呼び出す。
- 移動は [`app::interactive`](../../crates/kokewm-core/src/app/interactive.rs) で処理する。Smithay がドラッグ中のポインターをグラブしたままなので、`HeldBy::Drag` として移動を開始する。
- `scene_hit` と `fullscreen_hit` はドラッグに関連付けたウィンドウをスキップする。ドロップ先は背後のサーフェスになる。
- Smithay は `dropped` と `cancelled` をポインターのロックを持ったまま呼ぶ。ここでは結果だけを記録し、`finish_interactive` で移動を終了する。入力後に加え、ディスパッチ後の `settle_drag` からも呼び出す。

詳細は [ADR-039](../adr/0039-toplevel-drag.md) を参照。

## 装飾とエフェクト

[`app::ui`](../../crates/kokewm-core/src/app/ui.rs) はポリシーの宣言を UI ツリーに変換する。ウィンドウごとにレイアウト結果と描画要素、ヒット領域をまとめて公開する。描画とヒットテストで同じリビジョンを使うため、レイアウトの更新中もボタンの位置とクリック判定が一致する。

エフェクトや物理シミュレーションにはループのない中間表現 KIR1 を使う。[`Program::check`](../../crates/koke-ir/src/lib.rs) が入力、スロット、エントリーポイント、計算コストを検証する。ユーザー定義のフラグメントシェーダーは [別プロセスで SPIR-V を検証](../../crates/kokewm-core/src/app/shaders/mod.rs) し、親プロセスでも結果をチェックする。

詳細は [UI とテキスト](../adr/0031-ui-tree-and-text.md)、[エフェクトとシェーダー](../adr/0032-csharp-effects-and-shaders.md) を参照。
