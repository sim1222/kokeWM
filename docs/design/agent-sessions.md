<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# エージェント専用セッション

ユーザーのデスクトップとは別に、エージェント用の kokeWM を起動する機能。操作 API は普段の kokeWM と同じものを使う。使い方は [CLI と SDK](agent-sdk.md)、許可の仕組みは[操作権](agent-control.md)を参照。

| 種類 | 画面 | 許可 |
|---|---|---|
| `--headless` | なし。オフスクリーンに描画する | 申請すると自動で有効になる |
| `--nested` | ユーザーのデスクトップ上のウィンドウ | ウィンドウ内のパネルをユーザーがクリックする |

どちらも閲覧と操作をまとめて申請できる。閲覧だけ、操作だけの申請もできる。自動許可でも、対象を確認し、描画とデバイスの準備が整うまで待つ。

[委任の期限](agent-control.md#委任の期限)のうち、専用セッションで使うのは `unused` だけ。デフォルトではウィンドウは 10 分、デスクトップ全体は 5 分使わないと切れる。ユーザーの入力がなくても、使っていれば時間の上限はない。接続がなくなってからセッション自体が終了するまでの時間とは別に数える。

## コマンド

```sh
id=$(kokectl agent session create --headless --size 1280x800)
kokectl agent session launch "$id" -- foot
kokectl agent open --session "$id" --desktop --screen --input
kokectl agent session list
kokectl agent session close "$id"
```

- `attach ID` は接続先のソケットのパスを表示する。接続の保持や申請はしない。
- `launch` は、300 ms 後もアプリが動いているか正常終了していれば成功とする。ウィンドウが開いたかどうかは観測 API で確かめる。
- `--json` を付けると、成功も失敗も 1 行の JSON になる。
- 同時に起動できるのは 4 セッションまで。1 セッションの接続とアプリは、それぞれ 16 まで。

セッションは次のいずれかで終了する。

- `close` を実行した
- `--owned` を付けて作成し、`create` に渡した標準入力が閉じた
- `--owned` を付けずに作成し、接続のない状態が 30 分続いた
- kokeWM または supervisor が終了した

## 構成

```text
kokectl agent session (supervisor)
├─ kokewm --reap-leftovers
│  └─ kokewm --agent-session --backend headless|nested
└─ bwrap → アプリ
```

supervisor は 1 セッションにつき 1 プロセス。`$XDG_RUNTIME_DIR/kokewm-agent-sessions/<ID>/` に次のファイルを置く。

| 名前 | 用途 |
|---|---|
| `agent.sock` | エージェントの接続先 |
| `control.sock` | `kokectl agent session` 用の内部ソケット |
| `lock` | supervisor が保持するロック。取得できれば終了済みと判断し、次の `create` か `list` で片付ける |
| `run/` | このセッションの `XDG_RUNTIME_DIR` |
| `kokewm.log` `app-N.log` | 出力の先頭 64 KiB。残りは読み捨てる。アプリのログは最新 16 回分 |

ディレクトリは 0700、ソケットは 0600。

### 接続の受け渡し

supervisor は `agent.sock` で受け付けた接続の UID を確認し、接続そのものを `SCM_RIGHTS` で kokeWM に渡す。以後の通信は中継しない。kokeWM が `SO_PEERCRED` で見る相手も元のクライアントになる。

supervisor は接続数を数えるため、渡したソケットの複製を保持する。kokeWM 側は、接続を閉じるときも拒否するときも `shutdown` を呼ぶ。閉じるだけでは複製が残り、クライアントに EOF が届かない。

### `--agent-session`

kokeWM は、標準入力として継承した `SOCK_SEQPACKET` のソケットから接続を受け取る。このソケットが閉じると終了する。

- 有効にできるのは、kokeWM を起動する親プロセスだけ。環境変数、設定、IPC からは有効にできず、起動済みの kokeWM が専用セッションに変わることもない。
- `--backend tty` と併用するとエラーになる。
- `config.toml` の `[agent] control = true` や `KOKEWM_AGENT_CONTROL=1` があっても、IPC ソケットの隣に `.agent` ソケットを作らない。
- この kokeWM に接続した Wayland クライアントは、画面キャプチャーや仮想入力などの特権プロトコルを使えない。

許可の方式はバックエンドで決まり、通信では変更できない。

headless では、既存の seat で委任中のアプリの別ウィンドウに、キーボードとポインターのフォーカスを移さない。フォーカスを外すユーザーがいないため、移すとエージェントの入力が止まったままになる。同じアプリの 2 つ目のウィンドウを既存の seat で申請すると `busy` になる。

### ホストへ切り替えない

- 指定したセッションが見つからなければエラーにする。普段の kokeWM には接続しない。
- `--nested` は `WAYLAND_DISPLAY` がなければ失敗する。headless には切り替えない。
- kokeWM は `kokectl` と同じディレクトリのものを使う。`PATH` からは探さない。
- 子の kokeWM の環境変数は作り直す。引き継ぐのは Vulkan ドライバーの指定だけで、ネストの場合は `WAYLAND_DISPLAY` も渡す。D-Bus と PipeWire のアドレスには存在しないパスを設定する。

## アプリの隔離

アプリは `bwrap` で起動する。`bwrap` が使えなければ失敗し、隔離なしでは起動しない。

| 見えるもの | 見えないもの |
|---|---|
| 読み取り専用の `/usr` と `/etc/fonts` | ユーザーのファイル |
| 空のホームディレクトリと `/tmp` | ホストの Wayland、D-Bus、制御ソケット |
| 専用セッションの Wayland ソケット | `agent.sock` と `control.sock` |
| 最小構成の `/dev`、新しい `/proc` | ネットワークと GPU |

描画には CPU を使う。ネットワークやユーザーのファイルが必要なアプリは動かない。

## 保証しないこと

- 隔離するのはアプリだけ。supervisor と kokeWM は、通常のユーザー権限で動く。
- 同じユーザーで動く隔離外のプロセスは `agent.sock` に接続でき、headless なら自動で許可される。ID は秘密情報ではない。
- kokeWM は GPU をホストと共有する。
- アプリのメモリー、CPU、`/tmp` の使用量は制限しない。
- ホストも kokeWM なら、[ネストしたウィンドウ](agent-control.md#ネストした-kokewm)は委任の対象から外す。ただし、ホストが仮想ポインターやリモート操作で送ったクリックと物理クリックの区別はつかない。
