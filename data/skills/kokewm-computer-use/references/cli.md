<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# CLI リファレンス

`kokectl agent open` は権限を保持するプロセスを起動し、ハンドルを表示する。以降のコマンドは、同じハンドルを渡せば別々のプロセスから実行しても同じ権限を使う。全オプションは `man kokectl` を参照。

## 申請と返却

```sh
h=$(kokectl agent open --window 00000001.1 --screen --input --name '自分の名前')
kokectl agent wait "$h" --for active
kokectl agent status "$h" --json
kokectl agent close "$h"
```

- `--screen` と `--input` は少なくとも一方が必要。見るだけなら `--screen` を使う。両方を指定すると 1 回で申請できる。古い kokeWM では閲覧が許可されてから操作を申請する。
- デスクトップ全体を対象にするには `--window ID` の代わりに `--desktop` を指定する。
- `--name` は、許可を求める画面とカーソルの番号の後ろに表示される。1–24 文字で、文字か数字を含める。kokeWM が受け付けなければ標準エラーに理由が出て、名前なしで続く。
- `kokectl agent list` の NAME は各接続の名前。自己申告なので、本人の確認には使えない。
- パネルに表示される PID は、ハンドルを保持するプロセスのもの。
- ハンドルが無効になっても、新しい接続は作られない。以後のコマンドは失敗し、[終わった理由](../SKILL.md#権限が終わった理由)が分かれば表示する。
- `status` の SECONDS は、このままエージェントもユーザーも操作しなかった場合の残り秒数。ENDS_BY は最初に来る[期限](../SKILL.md#許可の期限)を示す。未使用なら `unused`、ユーザーの入力がなければ `away`、時間の上限なら `limit`。申請中や古い kokeWM では `-` になる。JSON では `expires_ms` と `ends_by` を見る。
- ほかの権限が残っている間、`status` には一度分かった終了理由が残る。kokectl が確認する前に kokeWM の履歴から消えた理由は分からない。

### 専用の seat

省略するとユーザーと同じ seat を使い、入力はユーザーのものと同じようにアプリに届く。ユーザーが同じアプリの別ウィンドウを使っている間は、エージェントの入力が止まる。

`--seat separate` を付けると、専用のキーボードとポインターを使う。同じアプリをユーザーと同時に使う場合に限って指定する。

- 対応していないアプリでは、許可の後にユーザーと同じ seat に切り替わる。切り替わると `open` か `wait --for active` が標準エラーに出す。`--desktop` では切り替わらず、対応していないアプリには入力が届かない。
- 専用の seat は X11 アプリ以外の全アプリに見え、返却してもユーザーがログアウトするまで残る。アプリによってはユーザーの入力やコピーに影響する可能性があるので、使う前にユーザーに伝える。
- GTK アプリは、専用の seat ができた後に起動したものだけが対応する。ユーザーのアプリを勝手に再起動しない。

## 観測

```sh
o=$(kokectl agent observe "$h" -o window.png)
kokectl agent observe "$h" -o window.png --json
```

標準出力は観測 ID。`--json` では画像の大きさ、座標変換、ウィンドウの一覧、変更番号 `revision` も分かる。画像に写るのは許可された対象だけで、背後のウィンドウは含まれない。

## 操作

```sh
kokectl agent click "$h" --observation "$o" 420 180
kokectl agent click "$h" --observation "$o" --button right 420 180
kokectl agent click "$h" --observation "$o" --count 2 420 180
kokectl agent scroll "$h" --observation "$o" 420 180 0 120
kokectl agent scroll "$h" --observation "$o" --notches 420 180 0 3
kokectl agent drag "$h" --observation "$o" 100 100 300 100
kokectl agent chord "$h" ctrl+l
kokectl agent type "$h" 'hello'
```

- `--observation` を付けると、座標は画像のピクセルになる。省略すると論理ピクセルになり、観測との照合もしない。
- 縮小した画像を見て位置を決めた場合は、元の画像のピクセルに換算する。
- `scroll` の量は、右と下が正。通常は論理ピクセル、`--notches` を付けるとマウスホイールの目盛り数になる。目盛り数は整数で、各方向 64 まで。どれだけ動くかはアプリが決めるので、少し動かして観測し、量を調整する。目盛り数を一度に多く送ると、1 画面分ほどで止まるアプリがある。
- `type` は 1 回に 247 文字まで。キーボードレイアウトの影響は受けない。
- `chord` のキー名は US 配列での位置を表す。一覧にないキーは `code:N` で Linux のキーコードを指定する。
- `drag` が途中で失敗すると、ドロップせずに `input` を返却する。続けるには申請し直す。

## 待機

```sh
kokectl agent wait "$h" --for change --timeout-ms 10000
kokectl agent wait "$h" --for quiet --quiet-ms 400 --timeout-ms 5000
```

`change` は最後の観測からの変更を、`quiet` は表示が落ち着くのを待つ。どちらも `screen` が必要。動画のように変化し続ける画面では `quiet` は成立しない。

終了コードは、成功が 0、拒否や時間切れが 1、使い方の誤りが 2、kokeWM に接続できない場合が 3。

## 専用セッション

ユーザーのデスクトップとは別の kokeWM を起動する。`--headless` は画面に表示されず、申請は自動で許可される。`--nested` はデスクトップ上のウィンドウとして開き、許可にはユーザーのクリックが必要。

```sh
s=$(kokectl agent session create --headless --size 1280x800)
kokectl agent session launch "$s" -- foot
h=$(kokectl agent open --session "$s" --desktop --screen --input)
kokectl agent wait "$h" --for active
kokectl agent observe "$h" -o session.png
kokectl agent close "$h"
kokectl agent session close "$s"
```

- 起動したアプリからは、ネットワーク、GPU、ユーザーのファイルを使えない。
- `launch` の成功は、ウィンドウが開いたことを示さない。観測して確かめる。
- 接続のない状態が 30 分続くと終了する。残っているものは `kokectl agent session list` で分かる。
- 隔離されるのはアプリだけで、セッション本体はユーザーの権限で動く。

## 隔離した環境で動かす

`kokectl agent run -- COMMAND` は、ホームやネットワークの見えない環境でプログラムを動かし、標準入出力で kokeWM とつなぐ。.NET のプログラムには `--dotnet` を付ける。

```sh
kokectl agent run --dotnet -- dotnet /usr/lib/my-agent/agent.dll
```

見えるのは `/usr/bin` と `/usr/lib`、`--dotnet` を付けた場合の `/usr/share/dotnet` だけなので、プログラムもその中に置く。標準エラー出力は表示されない。
