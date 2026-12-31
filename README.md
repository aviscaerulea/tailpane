# tailpane
[![日本語](https://img.shields.io/badge/lang-日本語-red)](README.md)
[![English](https://img.shields.io/badge/lang-English-blue)](README.en.md)
[![Release](https://img.shields.io/github/v/release/aviscaerulea/tailpane)](https://github.com/aviscaerulea/tailpane/releases/latest)
[![License](https://img.shields.io/github/license/aviscaerulea/tailpane)](LICENSE)
[![Build](https://github.com/aviscaerulea/tailpane/actions/workflows/release.yml/badge.svg)](https://github.com/aviscaerulea/tailpane/actions/workflows/release.yml)

サーバーなどの常駐コマンドを起動し、その出力を専用のウィンドウに流し続ける Windows アプリです。
ターミナルもタスクバーも占有せず、システムトレイに常駐します。
実行ファイルは 1MB 未満で、GPU を使わず、出力がない間は CPU も使いません。
メモリの使用量は、動かすサーバーなどを除いた本体だけで 4〜7MB ほどです（参考値）。

![サーバーのログを色付きで表示しているウィンドウ](docs/screenshot.png)

## 機能

- 起動と停止の代行：起動したときにサーバーを動かし、終了するときに止める
- トレイに常駐：ウィンドウを閉じたとき、サーバーを動かしたままトレイに隠れる
- ログの表示：出力を色付きで表示し、新しい行に合わせてスクロールする
- 一定のメモリ：決めた行数を超えたとき、古い行から消す
- 邪魔をしない起動：入力中のアプリからフォーカスを奪わずに開く
- 使い回し：設定ファイルを替えると、別のサーバーを別のウィンドウで動かす

## インストール

### 動作要件

- Windows 11

### 手順

#### リリースの ZIP から

1. [リリースページ](https://github.com/aviscaerulea/tailpane/releases/latest)から `tailpane-<バージョン>-x64.zip` をダウンロードする
2. 好きなフォルダーに展開する

更新するときは、先に tailpane を終了します。
次に、新しい ZIP の中身で上書きします。

#### Scoop から

```powershell
scoop bucket add aviscaerulea https://github.com/aviscaerulea/scoop-bucket
scoop install aviscaerulea/tailpane
```

更新するときは、先に tailpane を終了します。
次に `scoop update tailpane` を実行します。

#### アンインストール

アプリを消した後に、ウィンドウの位置と大きさを記録した `%LOCALAPPDATA%\tailpane` が残ります。
不要なら削除してください。

## 使い方

サーバーごとに設定ファイルを作ります。
起動するときは、そのファイルを引数に渡します。

```bat
tailpane.exe D:\servers\sample.toml
```

サインインしたときに自動で起動するには、この内容のショートカットをスタートアップフォルダー（`shell:startup`）に置きます。

| 操作 | 動き |
| --- | --- |
| ウィンドウを閉じる、最小化する | トレイに隠れる（サーバーは動き続ける） |
| トレイのアイコンをクリック | ウィンドウを開く |
| トレイのアイコンを右クリックして「設定ファイルを開く」 | 起動に使った設定ファイルを既定のアプリで開く |
| トレイのアイコンを右クリックして「終了」 | サーバーを止めて終了する |
| トレイのアイコンを右クリックして、一番上のバージョン | GitHub のページをブラウザで開く |
| F5、同じ設定ファイルでもう一度起動 | 同じウィンドウでサーバーを再起動する |
| ドラッグ、Ctrl+C | ログを選択してコピーする |
| 「最新」ボタン、Ctrl+End | ログの末尾へ戻り、新しい行を追う（ボタンは過去の行を見ている間だけ出る） |

コマンドラインから終了させるには、`--quit` に続けて、起動したときと同じ設定ファイルを指定します。

```bat
tailpane.exe --quit D:\servers\sample.toml
```

サーバーが止まるまで待ってから次へ進むには、コマンドプロンプトでは先頭に `start /wait` を付け、PowerShell では `Start-Process -Wait` で実行します。
待っている間に起動か再起動をすると、tailpane は動き続け、`--quit` は終了コード 1 で終わります。

## 設定

まず `tailpane.example.toml` を写します。
次に、写したファイルを書き換えます。
すべての項目の説明は `tailpane.example.toml` にあります。

| 項目 | 内容 |
| --- | --- |
| `[command] start` | サーバーを起動するコマンド（必須） |
| `[command] start_direct` | `true` にすると、`start` をコマンドプロンプトなしで起動し、メモリを 10MB ほど減らす |
| `[command] before` | 起動前に実行するコマンド |
| `[command] stop` | サーバーを止めるコマンド |
| `[window] title` | ウィンドウのタイトル |
| `[window] tray` | `false` にすると、トレイに常駐せずタスクバーに表示し、閉じたときに終了する |
| `[log] font`、`font_size` | ログのフォントと文字の大きさ |
| `[log] max_lines` | 残す行数 |
| `[log] bold_pattern` | 太字にする行を選ぶ正規表現 |
| `[log] bold_color` | 太字にする行の文字色 |

## 制限事項

- 出力は UTF-8 として読むため、ほかの文字コードの出力は文字化けする
- 出力の中の絵文字は、指定したフォントになければ四角の記号になる
- タスクマネージャーなどで強制終了した tailpane は、サーバーを止めるコマンドを実行しない
- ネットワーク上（`\\server\share` など）の設定ファイルは使えないため、`C:` などのドライブに置く
