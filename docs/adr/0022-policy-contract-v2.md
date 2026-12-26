<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR-022 ポリシー契約 v2 とバージョン間の互換性

2026-11-20 承認、一部置き換え済み（J-8260）。承認範囲はハンドシェイクと Tier 2〜4。決定 8 の GLSL と組み込みシェーダに関する 2 規定は Tier 4 から [ADR-032](0032-csharp-effects-and-shaders.md) の決定 2 を適用する。Tier 5 は実装済みの凍結候補で、最終凍結前に追加変更するにはユーザーの承認が必要になる。

Tier 7 は 2026-12-24 に実装した凍結候補で、判断の理由は [ADR-035](0035-small-window-protocols-and-tier-7.md) にある。

## 背景

kokeWM と C# ポリシーホストは別々に更新できる。同じ [Protobuf スキーマ](../../proto/kokewm/policy/v1/policy.proto) を使い続けながら、新旧の組み合わせでも処理できる機能を接続ごとに選ぶ。以下では互換性の単位を Tier と呼ぶ。

## 決定

### 1. パッケージ名と既存の番号を維持する

`kokewm.policy.v1` にフィールドやメッセージを追加する。過去の Tier の型、番号、oneof の所属、列挙値は [凍結した記述子](../../proto/kokewm/policy/v1/frozen/) と照合する。パッケージを複製すると、同じ状態を表す型と変換処理をバージョンごとに保守する必要があるためだ。

### 2. バージョン番号は利用可能な機能の範囲を表す

| Tier | 導入 | 機能 |
|---|---|---|
| 1 | M2 | 初期の契約。現在は記述子だけを互換性検証に使う |
| 2 | M4 | `WorldDelta`、要求ごとのポインタ位置、遷移、グループ、スナップ領域、宣言のリセットと拒否通知、応答に伴うコマンド |
| 3 | M6 | UI ツリー、`Request::Toplevel`、画像と装飾カーソル |
| 4 | M7 | エフェクト、シミュレーション、オーバービュー、シェーダ |
| 5 | M8 | テキストの影、ライブカーソル、ウィンドウの移動、共有状態とアイコン、ホバー通知、クリック由来のトークン |
| 6 | 2026-12-17 | カーソル移動、タイルの辺の指定 |
| 7 | 2026-12-24 | モーダルダイアログ、クライアントが付けたタグ、ベル |

送信側はメッセージだけでなく、oneof、列挙値、フィールドを省略したときの意味も交渉済みの Tier に合わせる。kokeWM が未対応のコマンドを受信した場合は、その種類ごとに 1 回警告して拒否し、接続を維持する。

### 3. ハンドシェイクの形式を固定する

フレームは varint で表した本体の長さと最大 1 MiB の本体からなる。ホストが `FromPolicy.hello = 1` を送り、kokeWM が `ToPolicy.welcome = 1` と `ToPolicy.full_state = 4` を順に返す。

| メッセージ | 固定フィールド | 意味 |
|---|---|---|
| `Hello` | `protocol_version = 1`、`host_name = 2`、`min_version = 3` | 最大 Tier、ホスト名、最小 Tier。最小値の省略と 0 は 1 と解釈 |
| `Welcome` | `protocol_version = 1` | 選択した Tier。Tier 3 から `ui_limits = 2`、Tier 4 から `declaration_limits = 3` も返す |

### 4. 共通の範囲で最も高い Tier を選ぶ

[`Arbiter::hello`](../../crates/koke-policy/src/session.rs) は `chosen = min(MAX, Hello.protocol_version)` を計算し、両者がサポートする最小 Tier をどちらも下回らなければ採用する。共通の Tier がなければ `SessionError::Version` で切断する。[ホスト](../../policy/Koke.Policy.Host/PolicySession.cs) も `Welcome.protocol_version` が対応範囲外なら終了コード 1 で終了する。

| リリース | kokeWM | 同梱ホスト |
|---|---|---|
| M3 | [1, 1] | [1, 1] |
| M4〜M5b | [1, 2] | [1, 2] |
| M6 | [2, 3] | [2, 3] |
| M7 | [2, 4] | [2, 4] |
| M8 | [2, 5] | [2, 5] |
| 2026-12-17 以降 | [2, 6] | [2, 6] |
| 現行 | [2, 7] | [2, 7] |

### 5. 送信しなくなったフィールドもスキーマに残す

`World.pointer` は `[deprecated = true]` として残す。削除して番号を予約すると生成コードからプロパティが消え、利用者のソースがコンパイルできなくなる。`ToPolicy.full_state` も初期同期と再同期に引き続き使う。

### 6. 通常の状態更新は差分で送る

完全な `World` を送るのは `Welcome` の直後と `Resync` への応答時。以降は要求やイベントを送る前に前回の状態と比較し、変化があれば `WorldDelta` を送る。

- `base` は適用先の serial、`serial` は適用後の値。`windows` は追加・変更した `WindowInfo` の全体、`removed` は削除した ID の一覧。
- `outputs` `stack` `window_focus` `keyboard_owner` `groups` は変更時だけラッパーメッセージで全体を置き換える。proto3 の repeated だけでは空への変更と未変更を区別できない。
- `base` が一致しなければホストは `Resync` を送り、完全な状態が届くまでは手元の状態で応答する。

`apply(prev, delta(prev, now)) == now` と、同じ状態の差分が空になることをプロパティテストで検証する。変更理由や操作開始など差分に含まれないイベントも送る。プロセス内の `FloatingPolicy` は完全な状態を受け取る。

### 7. ポインタ位置は必要な要求とイベントに付ける

ポインタ移動だけでウィンドウ数に比例する通信が発生しないよう、`Manage.pointer` `Binding.pointer` `InteractiveStarted.pointer` に位置を含める。SDK は最後に受け取った位置を保持し、`OutputUnderPointer` から参照できるようにする。

`Activate.source` は CLIENT、OVERVIEW、SWITCHER を区別する。クライアント以外からの要求には `token` を付けない。

### 8. ポリシーがアニメーションを宣言し、Rust がフレームごとに評価する

`AnimationSpec` には効果、時間、曲線、対応するパラメータを指定する。省略時は S7.3 の次の列に進む。明示的な `EFFECT_NONE` は即時切り替えを意味する（J-152）。

Tier 2 と 3 ではユーザーの GLSL を契約に含めず、組み込みシェーダとパラメータだけを使う。Tier 4 以降では独自のエフェクトと検証済み SPIR-V も利用できる。評価時にポリシーホストとの往復は発生しない。

### 9. 閉じるときの遷移は事前の宣言から選ぶ

ウィンドウ消滅時にホストを待たずに済むよう、`SetAnimationRules` を宣言順に評価し、`trigger` と `WindowMatch` が最初に一致した規則を使う。CLOSE に加え、クライアント起点の MINIMIZE と STATE も対象とする（J-156）。規則がなければ設定ファイルのデフォルトを使う。

### 10. ワークスペースのグループはポリシーが管理する

`DeclareGroups` がグループと出力の対応を定義する。`SetGroup` で所属を、`ActivateGroup` で表示するグループを変更する。kokeWM が起点の切り替えでは `Request::ActivateGroup` で許可を求める（J-157）。表示条件と例外は S7.1、競合時の扱いは S7.2 に従う。

### 11. スナップ領域の判定とプレビューは Rust で行う

`DeclareSnapZones` で定義した領域を `wm::snap::zone_at` が判定する。角を辺より優先し、同じ種類では宣言順に選ぶ。`corner` は隣の辺からの距離、`inner_edges` は隣接する出力との境界を使うかを指定する（J-155）。確定した領域は `WindowChanged.snap_zone` に入れる。

### 12. UI ツリーの差分とロールを宣言する

Tier 3 から `UiDeclare` で装飾を指定し、`UiPatch` で更新する。移動、リサイズ、閉じるなどのロールは Rust が処理する。`revision` が一致しない場合、スロット単位の更新には `STALE` を返し、ウィンドウ単位の更新は破棄する。`UiDeclare` の番号 3 は将来のオーバーレイ用に予約し、Tier 5 でも使用しない（J-5373、J-8400）。

### 13. 外部からのウィンドウ操作はポリシーに問い合わせる

Tier 3 からタスクバーの要求を `Request::Toplevel` で通知し、`Reply.allow` で許可を受け取る。`set_rectangle` は対象外で、`ToplevelAction` の番号 6 は予約する。ロック中の保留、タイムアウト、競合は Tier 3 の T3 に従う。

### 14. 画像を内容で識別し、カーソルの用途を分ける

画像キーは寸法とスケールを含む SHA-256。`DeclareImage` で送った画像は世代交代やホスト再起動後も利用できる。`ImagesEvicted` または `UNKNOWN_IMAGE` が届いたら再送する。`DeclareCursor` では通常のカーソルを置き換える REPLACE と、その下に重ねる DECORATE を区別する（J-4532）。

### 15. 宣言の有効期間を明示する

| 場面 | 宣言 | コールバック |
|---|---|---|
| 起動時・ホストなし | デフォルト。Tier 4 以降では最後に正常に保存した宣言のデフォルト層を使う | 組み込み |
| `Hello` | 新しい宣言を受け取るまで直前の状態を保持。非対応の機能は接続時に解除 | ホスト |
| 世代交代 | `ResetDeclarations` と新しい宣言をまとめて適用 | ホスト |
| 切断・再起動待ち | 最後の宣言を保持 | 同じキーの `FloatingPolicy` の処理。なければ何もしない |
| `GiveUp`（20 秒に 5 回失敗） | グループを維持してデフォルトへ戻す | 組み込み |
| 手動切り替え（Mod+Ctrl+Shift+P） | グループを維持。ホストの宣言を保留し、復帰時に再適用 | 組み込み |
| `GiveUp` 後の `kokectl policy restart` | 新しいホストの最初のバッチで置き換え | ホスト |

### 16. SDK の公開型を通信形式から独立させる

SDK は独自の型を公開し、プロトコル変換はホストが行う。既存のコンストラクタに必須引数を追加せず、追加機能には init プロパティやデフォルト実装を使う。`TierGate` は相手が扱えない機能を送信せず、種類ごとに 1 回警告する。[ADR-023](0023-csharp-policy-source-and-hot-reload.md) の決定 2 も参照。

### 17. 上限と参照先を検証し、拒否した項目を通知する

未知の ID や非有限値を無条件に適用しない。コマンドの種類、参照先、個別の上限、宣言全体の上限を確認する。無効な遷移は未指定として S7.3 の次の列に進む。`DeclarationsRefused` は拒否した種類、位置、理由を返す。UI パッチは全体を検証し、部分適用しない。

### 18. 実装と検証の単位

M3 で SDK の分離とバージョン交渉を導入し、M4 で決定 5〜11・15・17・20、M6 で決定 12〜14 を導入した。以降の拡張もフィールド番号、送信条件、宣言の有効期間、互換性を Tier ごとに定義する。

### 19. ADR-018 との関係

| [ADR-018](0018-policy-contract.md) の対象 | 本 ADR の適用範囲 |
|---|---|
| 決定 2・3 | Tier 3 から Toplevel を追加。手動切り替え中は宣言と画像を保持 |
| 決定 4・7 | 単一バージョンの一致判定を範囲の交渉に変更 |
| 決定 5 | Tier 2 から状態差分とグループを導入し、ポインタ位置を要求とイベントで通知 |
| 決定 8・11 | 宣言の検証と代替バインドの寿命を拡張 |
| 決定 13 | Tier 3 で `Command` と `Event` の 100、101 を使用。102–199 は引き続き予約 |
| 応答の種類が異なる場合 | 代替応答の規則を維持し、付随するコマンドも破棄 |

### 20. 応答と付随コマンドを一緒に扱う

Tier 2 以降は `Answer.along` に応答と同時に決めたコマンドを入れる。採用時には同じバッチで `along` を先に適用し、応答が破棄されたら `along` も破棄する。明示的な拒否は有効な応答なので `along` を適用する。保留中の再検証は S7.7、UI コマンドの送信方法は T9 に従う。

## Tier 2 の仕様

### S1. バージョン

[M4 の凍結仕様](../design/m4-stage2-freeze.md) で導入した Tier 2 は、現在サポートする最小のバージョンでもある。

### S2. フィールド番号と省略時の意味

| フィールド | 番号 | 型 | 意味・省略時の扱い | 決定、参照元 |
|---|---|---|---|---|
| `World.pointer` | 7 | 既存。`[deprecated = true]` | Tier 1 の接続でだけ送る。Tier 2 は送らない | 決定 5、7 |
| `World.groups` | 8 | repeated `GroupDecl` | 宣言されたグループ(宣言の順) | 決定 10 |
| `WindowInfo.group` | 12 | `GroupId` | 未所属。その出力でどのグループを選んでも表示する | 決定 10 |
| `OutputInfo.active_group` | 7 | `GroupId` | その出力にグループが宣言されていない | 決定 10 |
| `Manage.pointer` | 3 | `Point` | Tier 1 では `World.pointer` で通知 | 決定 7 |
| `Binding.pointer` | 2 | `Point` | Tier 1 | 決定 7 |
| `InteractiveStarted.pointer` | 3 | `Point` | Tier 1 | 決定 7 |
| `Activate.token` | 2 | 既存 `ActivationToken` | Tier 2 では要求元が CLIENT 以外なら省略。Tier 1 では常に送信 | 決定 7 の補足 |
| `Activate.source` | 3 | `ActivationSource` | Tier 1 では要求元を CLIENT とみなす | J-154 |
| `WindowChanged.snap_zone` | 3 | `SnapZoneId` | スナップ領域外にドロップ。reason が INTERACTIVE の場合のみ有効 | 決定 11 |
| `ManageReply.open` | 7 | `AnimationSpec` | 指定なし。遷移の優先順位表で次の列へ進む | 決定 8  |
| `ManageReply.group` | 8 | `GroupId` | 配置先の出力で選択中のグループ | 決定 10 |
| `Place.transition` `SetState.transition` `SetMinimized.transition` | 3 | `AnimationSpec` | 指定なし | 決定 8  |
| `AnimationSpec` の `effect` `duration_ms` `curve` | 1、2、3 | `Effect`、uint32 `Curve` | curve: linear | 決定 8 |
| `AnimationSpec.params`(oneof)の `zoom` `slide` `squeezimize` | 4、5、6 | `ZoomParams` `SlideParams` `SqueezimizeParams` | config.toml のデフォルトのパラメータ | 3 の 24 |
| `SnapZone.transition` | 5 | `AnimationSpec` | 指定なし(デフォルトは即時) | J-156 |
| `SnapTrigger.inner_edges` | 4 | bool | デフォルトは偽。従来どおり、別の出力と接する辺ではスナップしない | J-155 |
| `Request.activate_group` | 7 | `ActivateGroupRequest` | 6 は Tier 3 の `toplevel` 用に予約 | J-157 |
| `Reply.activate_group` | 4 | `ActivateGroupReply` | — | J-157 |
| `Answer.along` | 3 | `Commands` | 応答に付随するコマンドなし | 決定 20 |
| `Event.declarations_refused` | 11 | `DeclarationsRefused` | — | 決定 17 |
| `Event.answer_dropped` | 12 | `AnswerDropped` | — | 決定 20 |
| `Command.reset_declarations` | 13 | `Empty` | — | 決定 15 |
| `Command.set_animation_rules` | 14 | `SetAnimationRules` | — | 決定 9 |
| `Command.declare_snap_zones` | 15 | `DeclareSnapZones` | — | 決定 11 |
| `Command.declare_groups` | 16 | `DeclareGroups` | — | 決定 10 |
| `Command.set_group` | 17 | `SetGroup` | — | 決定 10 |
| `Command.activate_group` | 18 | `ActivateGroup` | — | 決定 10 |
| `ToPolicy.world_delta` | 6 | `WorldDelta` | — | 決定 6 |
| `FromPolicy.resync` | 5 | `Empty` | — | 決定 6 |

### S3. 列挙値

| 列挙 | 値 |
|---|---|
| `Effect` | 0 `EFFECT_UNSPECIFIED` は未指定として受理、1 `EFFECT_NONE` は即時切り替え、2 `EFFECT_FADE`、3 `EFFECT_ZOOM`、4 `EFFECT_ZAP`、5 `EFFECT_SQUEEZIMIZE`、6 `EFFECT_SLIDE`、7 `EFFECT_CROSSFADE` |
| `AnimationTrigger` | 0 UNSPECIFIED、1 `CLOSE` はウィンドウの surface が消えたとき、2 `MINIMIZE` はクライアントからの最小化要求、3 `STATE` はクライアントからの最大化・fullscreen 要求 |
| `WindowRole` | 0 UNSPECIFIED、1 `NORMAL`、2 `DIALOG`(`WindowInfo.parent` のあるウィンドウ) |
| `SnapEdge` | 0 UNSPECIFIED、1 TOP、2 BOTTOM、3 LEFT、4 RIGHT、5 TOP_LEFT、6 TOP_RIGHT、7 BOTTOM_LEFT、8 BOTTOM_RIGHT |
| `GroupSwitchCause` | 0 UNSPECIFIED、1 `EXPO`、2 `CUBE`、3 `EXT_WORKSPACE` は M6 から使用、4 `BUILTIN` は kokeWM の設定で指定したバインドによる切り替え |
| `ActivationSource` | 0 UNSPECIFIED、1 `CLIENT` は xdg-activation の token による要求、2 `OVERVIEW` は expo での選択、3 `SWITCHER` は Alt+Tab または Alt+Esc での選択 |
| `DeclarationKind`  | 0 UNSPECIFIED、1 `ANIMATION_RULE`、2 `SNAP_ZONE`、3 `GROUP` |

### S4. Protobuf 定義

`ZoomParams` `SlideParams` `SqueezimizeParams` を `AnimationSpec.params` の oneof に割り当てる。`GroupSwitchCause.BUILTIN` はプロトコルに含むが、`FloatingPolicy` は切り替えをその場で許可する。旧 Tier 1 のオーバービューと switcher は `Activate { id, token { from_focused: true } }` を使用した。

### S5. 送信条件

| 項目 | Tier 1 | Tier 2 |
|---|---|---|
| `Welcome` の後の完全な `World` | 送る | 送る |
| 状態変更時に要求やイベントの前に送るデータ | 完全な `World` | `WorldDelta` |
| `World.pointer` | 送る | 送らない |
| `Manage` `Binding` `InteractiveStarted` の `pointer` | 送らない | 送る |
| `World.groups` `WindowInfo.group` `OutputInfo.active_group` | 送らない | 送る |
| `Activate.source` | 送らない | 送る。要求元が CLIENT 以外なら `token` を省略 |
| `Request.activate_group` | 送らない | 送る |
| `Event.declarations_refused` `Event.answer_dropped` `WindowChanged.snap_zone` | 送らない | 送る |
| ホストの `Answer.along` | Tier 1 では応答の前に独立した `Commands` を送る | 応答に含める |
| ホストの `Resync`、Tier 2 のコマンド、`Reply.activate_group`、および `AnimationSpec` を含むフィールド | 送らない | 送る |
| タイトルと app_id の上限（S6） | 適用 | 適用 |

### S6. 上限と超過時の扱い

| 項目 | 上限 | 上限を超えた場合 |
|---|---|---|
| `WindowInfo.title` `ManageHints.title` | 全 Tier 共通で 512 バイト（PR-16） | UTF-8 の文字境界で切り詰めて送る |
| `WindowInfo.app_id` `ManageHints.app_id` | 全 Tier 共通で 255 バイト | 同じ |
| `AnimationSpec.duration_ms` | 5000 | クランプ |
| `Lut.values` | 2–64 個、どれも有限 | その指定を拒否 |
| `CubicBezier` | x1、x2 は 0–1、y は有限 | x はクランプ、非有限は拒否 |
| `Spring` | 正で有限 | 拒否 |
| `ZoomParams.from_scale` | 0 より大きく 1 以下 | 0 以下と非有限値は拒否。1 を超える有限値は 1 に丸める |
| `SlideParams.gap_px` | 0–1000 | クランプ |
| `SqueezimizeParams.target` | 有限、幅と高さが 0 以上 | 拒否 |
| `SetAnimationRules.rules` | 256 | 超過分を拒否 |
| `WindowMatch.app_id` `GroupDecl.name` | 256 バイト(`MAX_TAG` と同じ) | その項目を拒否 |
| `DeclareSnapZones.zones` | 64 | 超過分を拒否 |
| `SnapTrigger.depth` `corner` | 0–1000、0–4000 論理 px | クランプ |
| `FractionRect` | 各 0–1、幅と高さが 0 より大きい | クランプ。幅か高さが 0 ならその領域を拒否 |
| `DeclareGroups.groups` | 256 | 超過分を拒否 |
| `GridCell` | 列・行ともに 64 まで | そのグループを拒否 |

文字列は UTF-8 の文字境界で切る。`MAX_TAG` は 256 バイト。すべてのフィールドが最大長で各ウィンドウが home を持つ場合、700 ウィンドウの `World` は 1 MiB に収まるが、1000 では収まらない。約 740 ウィンドウまで収まると推定しているが、保証はしない（J-757、J-1062）。Tier 7 のタグと説明もそれぞれ最大長の 128 バイトと 256 バイトにした場合は、550 ウィンドウまで収まる。

タグを途中で切ると復元用の情報が失われるため、完全な `World` が収まらない場合は警告してホストを切断し、`FloatingPolicy` に移る。再接続後も同じ状態が続くと `GiveUp` に達する。

### S7. 状態遷移と規則

#### 7.1 グループの表示条件

最小化中または `hidden_by_policy` が有効なら表示しない。それ以外は、グループ未所属、現在のグループに所属、所属先の出力が未接続、ドラッグ中のいずれかで表示する。

| 操作 | 所属先 | 表示と通知 |
|---|---|---|
| `SetGroup` または `ManageReply.group` | 指定どおり | 表示条件を再評価し `WindowChanged` |
| `ManageReply` に指定なし | 出力の現在のグループ。なければ未所属 | `WindowChanged` |
| ドラッグ中 | 維持 | 出力判定に使う 1.5 倍のヒステリシスでウィンドウが消えないよう、表示を続ける |
| 別の出力にドロップ | ドロップ先の現在のグループ | `WindowChanged` の INTERACTIVE と `info.group` |
| 出力の取り外しで rehome | 維持 | REHOMED と `info.output` を通知。未接続中は表示し、再接続後に home へ復帰 |
| グループ削除 | バッチ適用後に出力の現在のグループへ移動 | `WindowChanged` |
| 現在のグループ削除 | 行、列の順で先頭のセルに変更。なければ未所属 | `OutputsChanged` の `active_group` |
| 旧 Tier 1 への切り替え | グループを解除 | 非表示の状態を `hidden_by_policy` に移行 |
| Reset・GiveUp・手動切り替え | 維持 | 通常の表示条件に従う |
| アクティブ化時に接続中の別のモニターに属するグループが指定された | 現在の出力のグループへ移動 | 出力の表示グループを変更しない（J-798、J-8044） |

`WindowInfo.home.rect` は元の出力が接続中なら現在の表示領域とモードに合わせた復帰位置、未接続なら保存した矩形を返す。ウィンドウを元の出力に戻すか、配置前とは別の出力に移すと home を解除する。ウィンドウを閉じた場合も解除する。

#### 7.2 `Request::ActivateGroup`

| 状況 | 処理 |
|---|---|
| `allow = true` | `along` 適用後もグループと出力が有効なら切り替える。遷移は `transition` または S7.3 に従う |
| `allow = false` | `along` だけ適用。オーバービューを元のグループで終了 |
| 100 ms 経過、または応答の種類が不一致 | `FloatingPolicy` が許可。遅延・不一致の応答と `along` は破棄して `AnswerDropped` を通知 |
| グループ・出力が消失、または所属が変化 | 要求を取り消す。同じ ID で再宣言しても以前の応答は無効 |
| 同じ出力で続けて要求 | 最新の要求を優先 |
| 手動切り替え・ホスト不在・GiveUp | `FloatingPolicy` が即座に許可。手動切り替え中は `AnswerDropped` を送らない |
| ロック中 | オーバービューを終了。ext-workspace の activate はロック解除まで保留 |
| 旧 Tier 1 | 要求を送らない |

#### 7.3 遷移の優先順位

| トリガー | 1. コマンドの遷移 | 2. 規則(`SetAnimationRules`) | 3. config.toml の `[animations]` |
|---|---|---|---|
| 開く | `ManageReply.open` | — | `open`(zoom 400 ms circle) |
| 閉じる | — | trigger CLOSE | `close`(zap 250 ms linear) |
| 最小化(ポリシー) | `SetMinimized.transition` | — | `minimize`(squeezimize 500 ms sigmoid) |
| 最小化(クライアント) | — | trigger MINIMIZE | `minimize` |
| サイズ変更(ポリシー) | `SetState.transition` `Place.transition` | — | なし(即時) |
| サイズ変更(クライアントの最大化と fullscreen) | — | trigger STATE | なし(即時) |
| グループの切り替え(ポリシーのコマンド) | `ActivateGroup.transition` | — | `group`(slide 300 ms circle、隙間 20) |
| kokeWM の要求に応じたグループ切り替え | `ActivateGroupReply.transition` | — | `group` |
| スナップの結果 | `SnapZone.transition` | — | なし(即時) |
| layer surface の map と unmap | —(契約にない) | — | `layer_fade`(overlay だけ、fade 250 ms circle) |

サイズ変更の遷移は `wm::txn` がコミットするか 100 ms 経過したときに開始する。装飾の最大化・復元ボタンにも STATE を適用する。全画面への遷移でも選択した CROSSFADE や宣言済みの STATE エフェクトを使い、指定がなければ即時に切り替える。SDK の `Changes.ToggleState(id, state, transition)` は `SetState.transition` を使う（J-8933–J-8935、J-8959）。

#### 7.4 エフェクトとパラメータの対応

| トリガー | NONE 以外に指定できるエフェクト |
|---|---|
| 開く | FADE、ZOOM |
| 閉じる | FADE、ZOOM、ZAP |
| 最小化(ポリシー、クライアント) | FADE、ZOOM、SQUEEZIMIZE |
| サイズ変更、配置、スナップの結果 | CROSSFADE |
| グループの切り替え | SLIDE |

どの操作でも NONE を指定できる。ZOOM、SLIDE、SQUEEZIMIZE はそれぞれ同名の Params 型を受け取り、他の組み込みエフェクトではパラメータを指定しない。不正な組み合わせは未指定として処理する（J-658）。

#### 7.5 コマンドバッチの適用

`bundle::check` はコマンドを順に検証し、先行する宣言と `Place` の結果を作業用の状態に反映する。各ウィンドウの出力は重なりが最大の出力、同じ面積なら後の出力とする。実際のリサイズがクライアントの commit 待ちでも、検証には確認済みの矩形を使う。

グループの移行は最終的な宣言に対して 1 回だけ計算する。バッチの途中で入力や描画を挟まず、拒否した項目はその直前の値を維持する。

#### 7.6 宣言の有効期間

`app::policy::declarations` がバインド、遷移規則、スナップ領域などを保持し、`wm::groups` がウィンドウの所属と表示を管理する。手動切り替え中の `stash()` と `restore()` ではリセットや再宣言の順序も保持する。詳細は決定 15 の表を参照。

#### 7.7 応答を保留・破棄した場合

期限超過、種類の不一致、アクティブ化の事前チェック失敗では `AnswerDropped { seq }` を通知する。手動切り替え中は通知しない。

ロック解除や map 待ちでは `Waiting::Allowed { along }` を保持する。待機中に対象が消えたら応答ごと破棄する。解除時はその時点の状態で再検証し、無効な項目だけ除いて残りをアクティブ化と同じバッチで適用する（J-158）。待機中に届いた別のコマンドが先に適用される。

### S10. 確定した遷移の扱い

`UNSPECIFIED` は未指定、`NONE` は即時として区別する。クライアントの最小化と状態変更は規則で判定し、グループ切り替えも応答の付随コマンドを処理する。これらは決定 7〜11・15・17・20 に反映している。

### S11. 旧バージョンとの互換性

| ホスト(Hello) \ kokeWM | M3-0（Z7b 導入前の `main` ではバージョンの完全一致が必要） | M3([1, 1]) | M4([1, 2]) |
|---|---|---|---|
| M2、M3-0(`protocol_version` 1 `min_version` なし) | 1 | 1 | 1 |
| M3(1、1) | 1 | 1 | 1 |
| M4(2、1) | Hello のバージョンが 1 と異なるため拒否。ホストは終了コード 1 で終了 | 1 | 2 |
| Tier 2 だけ(2、2) | 拒否 | 拒否(`SessionError::Version`) | 2 |

### S12. 記述子とテスト

`frozen/tier2.binpb` と `stage2-groups.json` `stage2-grid.json` `stage2-world-changes.json` でフィールド、状態差分、グループ移動の互換性を検証する。

### S13. 運用時の確認

接続時の INFO ログ `a policy host was welcomed` と宣言数・拒否数で再接続と宣言の復元を確認する（J-1293）。完全な状態を同期できるサイズの制約は S6 のとおり。

## Tier 3 の仕様

### T0. 適用範囲

2026-11-07 に凍結。[Tier 3 仕様](../design/m6-stage3-freeze.md) は UI ツリー、カーソル、画像、タスクバー操作を扱う。ホストとコンポジタの対応範囲は M6 で [2, 3] に変更した（J-4612）。1 MiB のフレーム上限は維持し、分割送信は導入しない（J-4614）。

### T1. スキーマ

#### T1.1 契約のエントリポイント

| フィールド | 番号 | 型 | 意味・省略時の扱い |
|---|---|---|---|
| `Request.toplevel` | 6 | `ToplevelRequest` | — |
| `Reply.allow` | 3 | 既存の bool | `Request::Toplevel` の応答にも使う(既存のフィールドを再利用する) |
| `FromPolicy.declare_image` | 6 | `DeclareImage` | — |
| `Event.images_evicted` | 13 | `ImagesEvicted` | — |
| `Welcome.ui_limits` | 2 | `UiLimits` | UI のない Tier 2 以下では省略。Tier 3 では必須 |
| `Event.ui` | 100 | `UiEvent` | — |
| `Event.ui_state` | 101 | `UiStateNotice` | — |
| `Command.ui_declare` | 100 | `UiDeclare` | — |
| `Command.ui_patch` | 101 | `UiPatch` | — |
| `Command.declare_cursor` | 19 | `DeclareCursor` | — |
| `RefusedDeclaration.reason` | 4 | `DeclarationRefusal` | Tier 2 では `detail` のテキストだけで理由を伝える |
| `RefusedDeclaration.image` | 5 | bytes(32) | 理由が `UNKNOWN_IMAGE` でない |
| `RefusedDeclaration.slot` | 6 | `UiSlotId` | UI の宣言でない |

#### T1.2 ウィンドウ操作

```proto
// Where a taskbar wants a window fullscreen. Version 3.
message FullscreenAction {
  bool fullscreen = 1;
  // Absent: the output the window is on. Not sent when `fullscreen` is false.
  PolicyOutputId output = 2;
}

// What a taskbar (wlr-foreign-toplevel-management) asks of a window. Version 3.
message ToplevelAction {
  oneof kind {
    Empty activate = 1;
    Empty close = 2;
    bool set_minimized = 3;
    bool set_maximized = 4;
    FullscreenAction set_fullscreen = 5;
  }
  // 6: set_rectangle, a hint kokeWM keeps itself (m6-plan 12.6): never a request.
  reserved 6;
}

// Answered as Activate is: `Reply.allow`, after the commands decided along with it.
// 100 ms; FloatingPolicy allows. Version 3.
message ToplevelRequest {
  PolicyWindowId id = 1;
  ToplevelAction action = 2;
}
```

#### T1.3 画像

```proto
// An image the policy's declarations name by its key, sent once per connection before its
// first use (one image a message). kokeWM checks the key and keeps the image across
// generations and the host's restarts. Version 3.
message DeclareImage {
  // SHA-256 of "kokewm-image-v1", width, height and scale120 (each a little-endian u32),
  // then rgba.
  bytes key = 1;
  uint32 width = 2;
  uint32 height = 3;
  // The output scale the pixels are for, in 120ths (120 to 480).
  uint32 scale120 = 4;
  // Premultiplied RGBA8, rows top to bottom, SDR colors (1.0 is the reference white).
  bytes rgba = 5;
}

// kokeWM no longer holds these images: the host sends them again before it uses them.
// Version 3.
message ImagesEvicted {
  repeated bytes keys = 1;
}
```

#### T1.4 UI ツリー

フィールド番号は [Tier 3 仕様の 1.4 節](../design/m6-stage3-freeze.md) を参照。ホストがスロットごとに ID を割り当てる。ノード ID の 0 は参照先なしを表す。役割のないノードでは `role` を省略する。タイトルと app_id の照合には `UiMatcher` を使う。

ウィンドウ別のパッチは前のパッチ全体を置き換える。押下時の revision と現在値が異なれば、コールバックを呼ばない。`rebuild_id` はウィンドウとスロットごとに増やす uint32 で、値の一致だけを比較するためオーバーフローを許容する。

カーソルは最大 64 ID、画像キーは 32 バイトとする。未知の画像には `UNKNOWN_IMAGE` を返す。ツリーは最大 64 ノードで、クライアント領域、ロール、リサイズ境界、ガラスを含めない。`brightness` は 0 なら 1.0、範囲は 0–8、hotspot は ±256 に制限する。非有限値は `INVALID`。

#### T1.5 列挙値

[列挙値と拒否理由](../design/m6-stage3-freeze.md) は Tier 3 仕様の 1.5 節にまとめた。`DeclarationRefusal` の値と、拒否時に SDK が参照するフィールドを併記している。

#### T1.6 メッセージの分類

ウィンドウ操作は `FullscreenAction` `ToplevelAction` `ToplevelRequest`、画像は `DeclareImage` `ImagesEvicted`、上限は `UiLimits` を使う。UI ツリーとカーソルの各型は T1.4、拒否理由は T1.5 の `DeclarationRefusal` に従う。

### T2. 送信条件

| 対象 | Tier 2 | Tier 3 |
|---|---|---|
| `Welcome.ui_limits` | 省略 | 必須 |
| `Request.toplevel` | `FloatingPolicy` が即時許可 | ポリシーに問い合わせる |
| `Event.ui` `Event.ui_state` `Event.images_evicted` | 送らない | 送る |
| `RefusedDeclaration.reason` `image` `slot`、`DeclarationKind` の 4–6 | 送らない | 送る |
| `FromPolicy.declare_image` | 受信時に警告して破棄 | 送る |
| `Command.ui_declare` `ui_patch` `declare_cursor` | `check::version` で拒否 | 送る |
| `Welcome` 後の状態 | 保存済みのデフォルト装飾か非常用の枠と通常カーソルに戻す。ウィンドウ別の差分は破棄し、画像は保持 | 宣言を更新するまで直前の状態を維持 |

### T3. `Request::Toplevel` の状態遷移

[状態遷移表](../design/m6-stage3-freeze.md) は Tier 3 仕様の 3 章にある。行 0a〜0f で問い合わせの要否を決め、行 1〜9 で応答と保留中の要求を処理する。

タスクバーからの activate には入力中のフォーカス移動制限を適用しない（J-3369）。`set_fullscreen(output)` が指す出力が不明なら現在の出力を使う。`Reply.allow` は遷移を持たない。

Tier 3 以降の `set_minimized(false)` は、適用時に map 済みなら復元と同時にアクティブ化する。ポリシーによる非表示を解除し、対象のワークスペースを表示する。ウィンドウを最前面に移し、フォーカスを与える。未 map なら復元だけ行う。`BuiltPolicy` は `ActivateGroup` を `along` に含め、独自のポリシーと `FloatingPolicy` には `ShowGroupOf` が対応する（J-12266、J-12267、J-12271–J-12277）。

### T6. 互換性の検証

#### T6.1 バージョンの交渉

| ホスト | M4〜M5b | M6 |
|---|---|---|
| M3 [1, 1] | 1 | 拒否 |
| M4〜M5b [1, 2] | 2 | 2 |
| M6 [2, 3] | 2 | 3 |
| Tier 3 限定 | 拒否 | 3 |

#### T6.2 コンポジタとホストの組み合わせ

| 対象 | テスト |
|---|---|
| Tier 2 ホスト × Tier 3 コンポジタ | `nested_tier2_host_on_tier3_compositor` |
| Tier 3 ホスト × Tier 2 コンポジタ | `nested_tier3_host_on_tier2_compositor` |
| 3 → 2 → 3 の切り替え | `nested_tier_switch_3_2_3` |
| 手動切り替えと復帰 | `nested_tier_manual_failover_return` |
| Tier 2 の再接続、旧イベントの破棄、送信制限 | `app::policy::tests::tier3` |
| 応答の不一致や遅延 | T3 の行 3、4 |
| 切り替え中の更新 | `images_and_trees_while_handed_over` |

#### T6.3 Tier 1 の扱い

M6 以降は Tier 1 専用ホストを拒否し、`FloatingPolicy` が処理を引き継ぐ。実行時の Tier 1 変換は廃止したが、`World.pointer` と記述子、既存の適合テスト用データは引き続き互換性の検証に使う。

### T7. 記述子と通信テスト

`tier3.binpb` は Tier 2 の定義を継承し、`Command` と `Event` の予約領域から 100、101 を使う。C# の `Tier3FixtureTests` と Rust の `tier3_fixtures.rs` は `declare-cursor` を含む 25 ファイルを照合する。

### T8. 適用する決定

UI のロールとテキストは [ADR-031](0031-ui-tree-and-text.md)、操作要求と画像は決定 13・14、拒否条件は決定 17 に従う。Tier 3 ではカーソルの負の明るさとウィンドウタイトル・app ID の扱いを変更しない。

### T9. 応答の破棄と UI の一貫性

C# ホストの `TakeUi` は `Along` と `Reply.Run` から UI コマンドを順に抽出し、応答の前に独立した `Commands` として送る。応答が遅れたり破棄されたりしても送信済みの UI 更新は取り消せない。以前の応答を 64 件まで追跡する方式では、長い保留後に履歴から外れる問題があった（J-4629、J-4630）。スロットの更新が古ければ `STALE` を受けて再宣言する。

## Tier 4 の仕様

### T0. 適用範囲

[Tier 4 仕様](../design/m7-stage4-freeze.md) は 2026-11-16 に凍結した。同梱ホストの最小 Tier は M5b と接続できる 2 を維持する。デフォルトパッケージの初期バッチは 27,048 バイトで、`Commands.continues` は導入しない。

### T1. 追加フィールド

| 対象 | 番号と意味 |
|---|---|
| `Command` | 20 `declare_effect`、21 `declare_simulation`、22 `set_simulation_rules`、23 `declare_overview`、24 `overview` |
| `FromPolicy` | 7 `declare_shader` |
| `Event` | 14 `shader_rejected`、15 `overview_custom` |
| `Welcome` | 3 `declaration_limits` |
| `AnimationSpec` | 7 `user_effect` |
| `RefusedDeclaration` | 7 `declared_id`、8 `shader` |
| `Activate` と `ActivateGroupRequest` | 4 `mode` |
| `UiFill` | 4 `shader_fill` |
| 列挙値 | `AnimationTrigger` 4–6、`DeclarationKind` 7–11、`DeclarationRefusal` 5、6 |

### T2. 送信条件

Tier 4 からカーソルの負の明るさと、カーソルツリーに含めたウィンドウタイトル・app ID を `INVALID` で拒否する（J-5502、J-5755、J-5756）。旧 Tier の `Effect` は保存したデフォルト層の `stands_for` に対応させる。

### T3. 宣言とスナップショット

[ADR-032](0032-csharp-effects-and-shaders.md) の決定 13 に従って最後に正常に適用した宣言を保存する。シェーダのキーと検証済みバイナリは再起動後も対応を保つ。デフォルトパッケージは `SetAnimationRules` を宣言しない。

### T6. 互換性

`Hello` の最大値・最小値が (4, 3) のホストと、同梱の (4, 2) の両方を検証する。前者は M5b に接続できず、後者は Tier 2 で接続できる。

### T7. 記述子

`tier4.binpb` は 45,579 バイト。`the_fourth_stage_holds_its_entries` が T1 の番号と列挙値を照合する。

### T8. シェーダと評価コスト

`DeclarationLimits` ではエフェクトとシミュレーションのステップ各 4,096、オーバービューとシミュレーションイベント各 8,192、展開後のオーバービュー合計 65,536 を最小保証値とする。シミュレーションの `Reach` は 2,048。

シェーダ 1 件の上限は SPIR-V 960 KiB、展開後 4,096 命令、16 サンプル。接続ごとに拒否済みを含め 1,024 キーを追跡する。保存する 64 件の対象は検証中・参照中のもの、使用中の旧版、前回の `ResetDeclarations` 以降に送信したもの。超過時は `DeclarationsRefused(SHADER, BUDGET)` を返す。

### T9. 制約と例外

開始時にシェーダを利用できなければ `EffectBody.fallback` を実行し、なければ即時に切り替える。描画中の上限超過や隔離では同じエフェクトをカスタムシェーダなしで続ける。[シェーダの仕様](../writing-shaders.md) に詳細がある。ライセンスは [ADR-001](0001-license-and-code-provenance.md) を参照。

### T10. 凍結した予約番号

`OverviewBody` の番号 6 は廃止した `ends_on_output_change` 用のため再利用しない。`OverviewNode` の番号 6 は将来の UI ノード用に予約する（J-5557）。閉じるフェーズと OPEN の向き、出力スケール、キー入力のトリガー、OPEN による背景の α は未対応のまま残る（J-6256）。

## Tier 5 の凍結候補

### T0. 適用範囲

[Tier 5 仕様](../design/m8-stage5-freeze.md) は 2026-11-21 に凍結候補となり、現行の記述子は 2026-12-06 の承認内容を含む。M8 時点の対応範囲は両側とも [2, 5]。`CursorLive.mark = 2` と `OverviewSend.window.focused = 10` は未使用で、予約番号にはしていない。

### T1. 追加フィールドと列挙値

| 機能 | 定義 |
|---|---|
| テキストの影 | `UiStyle.text_shadows = 36`、`UiTextShadows`、`UiTextShadow`、`UiProperty` の 10 |
| ライブカーソル | `DeclareCursor.live = 7`、`CursorLive`、`UiBindTarget` の 11、`UiInputComponent` の 7 |
| 回転の追従と復帰 | `UiBinding` の `chase = 6` `spin_back = 7` `spin_back_ms_per_degree = 8`（J-9039） |
| オーバービューから移動 | `OverviewAction.send_window = 9`、`OverviewSend`、`OverviewInput.on` の `drop = 5`、`WindowChanged.overview = 4` |
| 共有状態 | `UI_STATE_ATOM_CAPTURED = 14`。kokeWM が切り替え、共有対象はホストに通知しない。再構築と insets の条件には使えない（J-11504） |
| アプリアイコン | `UiContent.kind` に `Empty window_app_icon = 6`、`UI_STATE_ATOM_HAS_ICON = 15` |
| ホバー通知 | `Event.pointer_hover = 16`、`PointerHover`、`HoverCause`（J-12198、J-12230） |
| アクティブ化 | `ActivationToken.from_press = 2`（J-12268） |

### T2. 送信条件

未対応のフィールドを上位 Tier から順に取り除き、残ったコマンドの必要バージョンを再判定する（J-8419、J-8438）。Tier 4 以下には `PointerHover` と `from_press` を送信しない。

`from_press` はトークンを作ったクライアント自身のサーフェスでポインタまたはタッチの押下があったことを示す。押下からの経過時間が 30 秒未満で、その間に同じ seat で別の押下やキー入力がないことが条件となる。SDK では `ActivationToken.FromPress` と `Activation.FromFocusedOrClicked` を選択できる。デフォルトは `FloatingPolicy` と同じ `Activation.FromFocused`（J-12280–J-12285）。トークンは発行元のサーフェスが消えても有効で、何も変更しなかったアクティブ化も INFO に記録する。

### T3. 宣言とスナップショット

Tier 5 の機能を含む層があるときだけ宣言スナップショットに Tier 5 を記録する。UI のスナップショットには静的なテキストの影を残し、Tier 5 のアニメーションとバインディングを外す。

### T6. 互換性

`every_host_and_kokewm_talk_at_the_highest_stage_they_share` で M2 から現行版まで の組み合わせを検証する。M8 の (5, 2) と Tier 5 限定の (5, 5) を含む。切り替えとロールバックは `nested_stages_tier5` と `nested_rollback_tier5` で各 4 件を検証する。

### T7. 記述子と相互運用テスト

[再生成手順](../../proto/kokewm/policy/v1/frozen/README.md) に従い、`protoc` 36.1 の `--include_imports` でソース情報を含めずに生成する。下表は現在のファイルの値。

| 記述子 | バイト数 | SHA-256 |
|---|---:|---|
| `tier1.binpb` | 8512 | `e86b80fe8a18484dd6bd5d0e39f81cfd8109a907d338465d1f82ba5898ec1039` |
| `tier2.binpb` | 15410 | `4493053c14133f59dbed49789389ba2dee6ef5825c50222fd35d25dd7d0ae133` |
| `tier3.binpb` | 31014 | `b91d97ed837fda94b615173064e8641ddd3782c5915c0b035daa5ad29fa31be5` |
| `tier4.binpb` | 45579 | `3a8ca5102f633c22357b03dda339c94ad90f0bc9cd10780d69f0d942f0612f7b` |
| `tier5.binpb` | 47402 | `19d5d9b02f45863898ab1b07c81566b22ff592a01474af2c4ce4b844dcf11c35` |

[互換性テスト](../../crates/koke-policy/tests/compatibility.rs) で旧フィールドの維持、追加フィールドと予約番号を確認する。C# の `Tier5FixtureTests` と Rust の `tier5_fixtures.rs` が同じデータを読み、`unknown-enum-from-policy-tier5` と `cursor-turning` も検証する。スキーマ内のコメントだけを変更する場合も Rust と C# の生成コードを更新する。

### T8. 上限と予約

テキストの影の半径は最大 64、ライブカーソルは 64 ノードまで。これらは契約の固定値で `Welcome.declaration_limits` に含めない。拒否理由には既存の列挙値を使う。`Event.pointer_hover` は UI 用の予約領域を消費しない。

### T9. 未決事項

ANGLE の不感帯とドラッグ開始距離は記述子に含まれず、操作感の確認後に最終値を決める。Tier 5 の最終凍結は再検証とユーザーの判断を待つ。

## Tier 6 のカーソル移動とタイル配置

### カーソル移動

導入時に kokeWM とホストが対応していたバージョンはともに [2, 6]、SDK API は 6。カーソル移動には `Command.kind` の `Point warp_cursor = 25` を使う。Tier 5 以下の相手に未知の oneof を送ると、同じバンドル内のほかの命令や応答も失われることがある。ホストは交渉したバージョンに応じてこの命令だけを除外し、一度警告する。

Tier 6 の記述子と両言語で読み込むサンプルは、それぞれ `frozen/tier6.binpb` と `testdata/tier6/warp-cursor.frames`。

`compatibility.rs` の `the_frozen_stages_are_in_the_schema_unchanged` は、凍結済みの Tier と凍結候補をすべてチェックする。凍結表と比較するテストは Tier 5 の `the_fifth_stage_s_entries_are_the_freeze_table_s` から `stage_six_adds_only_its_commands_and_tiled_edges_to_stage_five` に移した。移行先の旧名は `stage_six_adds_only_warp_cursor_to_stage_five`。Tier 6 の記述子が Tier 5 の記録にカーソル移動とタイル配置のフィールドと型だけを追加したものか確認する。

座標は `OutputInfo.rect` と同じ大域の論理ピクセル。NaN と無限大を含む命令は個別に断る。束の最後の有効な点を現在の出力の和集合に収める。右端と下端は含めない。出力がない、ポインタが外にある、移動先が同じ、セッションがロック中、ボタン押下や窓の移動・大きさ変え、popup やドラッグなどの掴み、概観や画面の選択、クライアントの有効な lock または confine の間は何もしない。後で再生しない。移動の前に、同じ束でほかの出力にキーボードのフォーカスが移ったときも、フォーカスを失った窓の制約を解除する。

移動はポインタのフォーカスを更新する。キーボードのフォーカス、相対移動、アイドル時間は変えない。下の窓の変化は束の最後に `PointerHover` の `SCENE` として知らせる。成否の返答はなく、SDK の `Changes.World.Pointer` は観測した位置のまま保つ。

### タイルの辺

Sway のようなタイルのポリシーが、窓のクライアントに xdg-shell の `tiled_*` を伝えられるようにした(GTK、Qt、Electron などが影と角の丸みを外し、与えた大きさをそのまま取る)。段 6 はまだ凍結していないので、同じ段 6 に足す(段 7 は作らない。judgment-log の J-12824)。段 6 は段 5 の記録に、`Command.kind` の `Point warp_cursor = 25` と `SetTiled set_tiled = 26`、`ManageReply` の `TiledEdges tiled = 9`、メッセージ `SetTiled { PolicyWindowId id = 1; TiledEdges edges = 2; }` と `TiledEdges { bool top = 1; bool bottom = 2; bool left = 3; bool right = 4; }` だけを足す。`TiledEdges` は `ResizeEdges` と同じ形。辺がないことは、フィールドがないことでも、全部 false の `TiledEdges` でもよい(送るときはどちらの言語も外す)。両言語で読む見本は `testdata/tier6/set-tiled.frames`(辺のある `SetTiled` と辺のない `SetTiled`)。

- 段 5 以下の相手: ホストの `TierGate` が `SetTiled` を外し、`ManageReply.tiled` を外して残りの答えを送る(それぞれ一度警告)。古いホストから届いても、kokeWM は `SetTiled` を版で断り、`ManageReply.tiled` を外して(`within_version`、一度警告)残りを当てる。
- 窓の辺は窓ごとに kokeWM が持ち、ポリシーが別の辺を言うまで変わらない(窓のタグと同じく、ポリシーの再起動、ホットリロード、FloatingPolicy への手渡しとクライアントの unmap をまたぐ)。`World` には出さない。SDK の `Changes.SetTiled` は世界にある窓には毎回送り、kokeWM はクライアントに伝える辺が変わらないとき configure を送らない。
- クライアントに伝える辺(`app::arrange` の `retile`): 最大化と全画面の間はなし。移動の落としでスナップした間はスナップの辺(`SetTiled` はスナップを終えず、辺を覚えるだけ。スナップの辺は窓ごとに覚え、クライアントの unmap と map の後の configure も伝える)。それ以外はポリシーの辺。最大化、全画面、スナップが終わると、その終わりの configure でポリシーの辺を伝える。ポリシーの `Place` と `SetState` は前のとおりスナップを終え、ほかに configure を送らない形(大きさの同じ移動、`SetState(Normal)` だけ)でも束の終わりにポリシーの辺を送る。ユーザーの移動と大きさ変えはポリシーの辺を変えない(ポリシーは `InteractiveStarted` を見て自分で変える)。
- 束の中: `SetTiled` は束のほかの操作より先に辺を覚える(クライアントの次の configure の中身しか変えないので、ポリシーからは順の違いが見えない)。辺を configure の状態に載せるのは configure を送る所だけ: 同じ窓の `Place` の configure、大きさの状態の configure、なければ束の終わりの辺だけの configure 1 つ。`SetTiled` と `Place` の順によらず configure は 1 つ。束の最大化が取り消す対話の大きさ変えの終わりの configure は、途中の辺を伝えない(2026-12-17、Codex の見直しの S2)。
- 辺と装飾の内側(2026-12-17、Codex の見直しの M1): 装飾の内側の幅(insets)が辺で変わるとき(`Snapped*` の状態で縁を外す装飾)、configure はそれが伝える辺の insets の内側の大きさを求める。辺だけが変わる configure と、今の枠と同じ大きさの `Place` は、求めていた枠(クライアントが大きさを選んだ窓は、待つ `Place` か見えている枠)を新しい insets の内側で求め直し(同じ大きさの `Place` もその configure を待つ)、新しい窓の最初の configure は答えの大きさから辺の insets を引く。insets の変わらない辺の変わりは大きさを変えず、束はその configure を待たない。前の束がまだ待つ窓への `Place` は、枠が同じでも自分の configure を待つので、前の束の置き場が後の `Place` を上書きしない(2026-12-17、Codex の 2 回目の見直しの M1。J-12835)。さらに新しい置き場は、待つ束(ほかの窓も待つ束を含む)と同じ束が持つその窓の置き場を外すので、ほかの窓を待って後で当たる古い束も窓を戻さない(Codex の 3 回目の見直しの M1。J-12836)。外された置き場と一緒に終わるもの(その窓の落としの到着、ワークスペースへの加わり、動かしの終わりの知らせ)は新しい置き場の束へ移り、加わるかどうかは、束が当たるときに、落としを外した最も新しい置き場が落としの出力の上にあるかで決まる(Codex の 5 回目の見直しの M1。J-12838)。同じ束で前の操作がもう大きさを求めた窓の `Place` は、枠が同じでも自分の大きさを求め直す(Codex の 4 回目の見直しの M1〜M3。J-12837)。
- 新しい窓: `ManageReply.tiled` は最初の configure に、答えの大きさと状態と一緒に乗る(最大化か全画面で始まる窓には伝えず、そこから出たときに伝える)。窓は地図に載るまで世界にないので、`Answer.along` の `SetTiled` は前のとおり断られる。
- kokeWM が描く装飾の状態 `SNAPPED_LEFT` などは、クライアントに伝える辺をそのまま映す。ポリシーが辺を言った窓も、スナップした窓と同じ見た目の状態になる。

## Tier 7 のダイアログ、タグ、ベル

kokeWM とホストが対応するバージョンは [2, 7]、SDK API は 7。値の決め方と画面での動作は [ADR-035](0035-small-window-protocols-and-tier-7.md) を参照。

### 追加フィールド

| 定義 | 内容 |
|---|---|
| `WindowInfo.modal = 13` `ManageHints.modal = 8` | 親のあるモーダルダイアログ。親がなければ常に `false` |
| `WindowInfo.toplevel_tag = 14` `ManageHints.toplevel_tag = 9` | クライアントが付けた識別子。128 バイトまで。空文字列は未設定と同じ |
| `WindowInfo.toplevel_description = 15` `ManageHints.toplevel_description = 10` | クライアントが付けた説明。256 バイトまで |
| `Event.bell = 17` `Bell.window = 1` | 1 つのクライアントにつき 0.5 秒に 1 回まで。サーフェスの指定がないか、マップ中のウィンドウのものでなければ `window` を省略 |

`WindowInfo.tag` はポリシーが `SetTag` で付ける値で、クライアントの `toplevel_tag` とは関係しない。長すぎる文字列はエラーにせず、UTF-8 の文字境界で切り詰める。

ポリシーから送るコマンドは増えていない。`kokectl` からポリシーにメッセージを送る機能とタイマーは、2026-12-24 にユーザーが延期を決めた。[検討中の変更](../design/README.md#検討中の変更)に残している。

### 送信条件と互換性

- kokeWM は Tier 6 以下のホストに `modal` `toplevel_tag` `toplevel_description` を送らない。`Bell` イベント自体も送信しない。新しい値だけが変わった場合も、旧 Tier には差分を送らない。`Resync` への応答も、交渉した Tier に合わせる。
- `ManageHints` の値は最初にウィンドウの管理をポリシーに問い合わせた時点のもの。以後の変更は `WorldDelta` で伝える。
- ロック中や `[bell] visual = false` の場合もベルを通知する。
- 新しいホストが古い kokeWM に接続すると、SDK の `Modal` は `false`、`ToplevelTag` と `ToplevelDescription` は空文字列のままで、`OnBell` は呼ばれない。
- 宣言スナップショットの形式は変わらない。

### 記述子と通信テスト

記述子の候補は `tier7.binpb`（48,113 バイト、SHA-256 `b8b205d8c1b7fc9ecb202b2ce36ec4bb362abff6e30d585fd914ac53cf291ca0`）。Rust の `tier7.rs` と C# の `Tier7Tests` が、同じ `testdata/tier7/toplevels-and-bell.frames` を読む。`stage_seven_adds_only_what_clients_say_of_toplevels_and_the_bell_to_stage_six` で、Tier 6 からの差が上の表だけであることを確認する。
