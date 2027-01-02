# kasane

Windows 用の画面翻訳オーバーレイです。対象ウィンドウをキャプチャして英文を認識し、原文を消した背景の上に、字の大きさ・色・太さを合わせた和文を重ねます。スクロールや移動には訳文が追従し、手前に物が来れば、重なった部分だけ訳文を切り抜きます。

> **プレリリース版です。** 動作・設定項目・ファイル形式は予告なく変わります。認識と翻訳の誤りも残っています。

![Docker Desktop の設定画面: 英語の画面に訳文が重なり、スクロールに付いて動く。右下のタスクマネージャーに、kasane の CPU とメモリの使用量が出ている](docs/images/translate.gif)

エンジン: Sarashina（キャッシュあり）、追従: 予測（補間）、NPU: なし<br>
撮影: Ryzen AI 7 350、メモリ 32 GB<br>
[**NPU あり・なしの比較**](docs/images/npu-compare.gif): NPU があると、Windows の OCR に加えて kasane 専用の認識モデルも字を読むので、「/etc/hosts」の読み違いがなくなりました。メモリは約 270 MB 多く使います。

## クイックスタート

1. [Releases](../../releases) から、zip・setup.exe・MSI のどれか 1 つをダウンロードします。zip は展開するだけで使えます。setup.exe と MSI は、インストールして使います。
2. kasane のパネルを開いて、ホーム画面の「起動」を押します。zip なら `panel\kasane-panel.exe` です。インストールした場合は、スタートメニューの「kasane」から開くと、そのまま起動します。「Windows によって PC が保護されました」と出たら、「詳細情報」→「実行」を選びます。
3. 英語のウィンドウにカーソルを置いて <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>T</kbd> を押します。もう一度押すと戻ります。

API キーがなくても、PC 内の翻訳エンジンで動きます。ゲームや画像の中の英語も読むには、Windows に「英語（米国）」を追加してください。

## ダウンロード

| 版 | 段階 | ビルド済みのファイル |
|---|---|---|
| 新版（neo／通常のパネル） | 試作 | [preview-2027-01-02](../../releases/tag/preview-2027-01-02)（zip、setup.exe、MSI） |
| legacy | 比較的安定 | [legacy-2026-12-11](../../releases/tag/legacy-2026-12-11)（zip） |

2 つの版は同時には動きません。

<details>
<summary>プレビュー版の更新履歴</summary>

- **2027年1月2日**　[0.2.7](../../releases/tag/preview-2027-01-02) で、1 文字ずつ表示される台詞を途中で訳してしまう不具合と、前の訳文の一部が残る不具合を修正しました。「表示」の見本の置き方も変えました。試験的に、読める言語を増やしました。
- **2026年12月31日**　[0.2.6](../../releases/tag/preview-2026-12-31) で「スクロール時の追従」の選択肢を整理し、「予測」を改良して初期値にしました。暗い配色で、起動時などに一瞬黒い画面が見えることもなくしました。
- **2026年12月29日**　[0.2.4](../../releases/tag/preview-2026-12-29) で通常のパネルや neo を閉じる際のクラッシュを修正しました。 [0.2.5](../../releases/tag/preview-2026-12-29.2) では、左メニューの余白・neo の見本への表示モードの反映・右下の印のホバー動作を修正しました。
- **2026年12月27日**　[0.2.3](../../releases/tag/preview-2026-12-27) でローカルモデルの管理を追加し、数値の照合と箇条書きの表示を改善しました。
- **2026年12月26日**　[0.2.0](../../releases/tag/preview-2026-12-26) を公開し、[0.2.1](../../releases/tag/preview-2026-12-26.2) で認識モデルを同梱しました。[0.2.2](../../releases/tag/preview-2026-12-26.3) では「表示」のスクロールを修正しました。

</details>

新版には、NPU で動く認識モデル（K2・R1・W1）が入っています。AMD Ryzen AI の NPU がある PC では自動で使い、ほかの PC では Windows OCR だけで読みます。legacy には入っていないので、どの PC でも Windows OCR だけです。

## 処理の流れ

![処理の流れ: 対象ウィンドウをキャプチャ（Windows Graphics Capture）したあと、2 本に分かれる。認識と翻訳は非同期で、入力欄の塗りつぶし、文字認識（Windows OCR + K2 / R1）、段落の復元、翻訳エンジン、背景の再構成・組版と進み、訳文をオーバーレイ（DirectComposition）に渡す。追跡は認識も翻訳も待たず、変化の検出・移動量の推定、手前の物に隠れた部分の切り抜きと進み、位置と形をオーバーレイに渡す。](docs/images/flow.svg)

| 段 | 方法 |
|---|---|
| **文字認識** | Windows OCR と、自作の行検出（K2）・行認識（R1）を併用し、行ごとに位置で突き合わせます。食い違った語は、辞書と確信度で選びます。K2 と R1 は AMD Ryzen AI の NPU で動き、NPU が無い環境では OCR だけで動作します。 |
| **背景の再構成** | 字の周囲の画素から下地を推定し、グラデーションや帯の境目を保って原文を消します。 |
| **組版** | 縮小・折り返し・横への拡張を合わせて評価し、元の枠に収まる配置を選びます。見出しや短い項目は BudouX で文節ごとに折り、本文は行いっぱいに詰めます。 |
| **追跡** | 端数ピクセルの移動と、ウィンドウの一部だけのスクロールも扱います。 |
| **オクルージョン** | 人物やツールチップが重なった部分だけ訳文を切り抜きます。全体が隠れた訳は保持し、見えた時点で再認識せずに戻します。 |
| **入力欄の保護** | 入力欄とパスワード欄の位置だけを問い合わせ、認識の前に塗りつぶします。問い合わせに応答しないウィンドウでは、塗りつぶさずに認識します。 |

設計の理由と、採用しなかった案は [docs/DECISIONS.md](docs/DECISIONS.md) に記録しています。

### コードを見るなら

使う人を待たせないことと、ほかのプロセスの邪魔をしないことを大事にしています。

| 場所 | 内容 |
|---|---|
| [`paragraph_breaks`](src/look/typeset.rs) | 本文の改行位置を、行数ごとに計算し直さず、1 回の計算で決めます。 |
| [`Painter::guard`](src/pipeline/painter.rs) | 訳を描くスレッドの優先度を下げ、ふだんはゲームに順番を譲ります。 |
| [`edge.rs`](src/pipeline/edge.rs) | 追跡と表示を分けて扱い、端で訳が丸ごと消えるのを防ぎます。 |

## 使い方

| 操作 | 動作 |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>T</kbd> | 対象ウィンドウの翻訳を開始・解除 |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>R</kbd> | レイアウトを再認識（訳文だけを訳し直すときは、ホームの「再翻訳」） |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>M</kbd> | 表示モードの切り替え |
| 訳文にカーソルを重ねて少し待つ | 「表示」→「表示のしかた」で「ポイントして待つと原文を透かす」をオンにすると、原文が透けて見えます（初期値はオフ） |

英語以外の画面も、試験的に読めます（韓国語・中国語・ドイツ語・フランス語・スペイン語・イタリア語・ポルトガル語・ロシア語）。パネルの「文字認識」→「読む言語」で選びます。翻訳エンジンの「最軽量・CPU」は英語だけに対応しています。Sarashina も、公式に対応しているのは英語だけです。

| 翻訳エンジン | 送信先 | 訳す文のほかに送るもの |
|---|---|---|
| DeepL | サービス | ウィンドウのタイトル、アプリ名、画面の種類、画面のほかの文 |
| Claude | サービス | 同上（ほかの文は、翻訳済みなら訳も送る） |
| Sarashina（推奨、[API キーの設定](docs/SARASHINA.md)） | サービス。無償ベータ版では、送信した文章が学習に使われます | 周りの文（短い文のときだけ） |
| Azure AI Translator | サービス | なし |
| ローカルモデル（[大きいモデルの追加](#ローカルのモデルを追加する)） | なし（PC 内で完結） | — |

設定の `context` を無効にすると、これらは送りません。例外として、Claude には画面の種類（ゲーム、チャットなど）を送り、DeepL には種類から決めた文体の指定を送ります。

### ローカルのモデルを追加する

最初から入っているのは「最軽量・CPU」だけです。ほかのローカルのエンジンは、パネルの「翻訳エンジン」で選び、「ダウンロード」を押すと使えます。

| エンジン | 必要なもの | ダウンロード |
|---|---|---|
| 高速 | GPU（あれば NPU も） | 2.1 GB（NPU がない PC では 1.5 GB） |
| NPU のみ | AMD Ryzen AI の NPU（XDNA2）、NPU ドライバー 32.0.203.311 以降 | 1.7 GB |
| 高品質 | GPU（メモリ 約 9 GB） | 4.7 GB（NPU の下訳も入れると 6.4 GB） |

モデルと実行用のソフトは、それぞれの配布元（Hugging Face と GitHub）から直接ダウンロードします。開始前に配布元・容量・ライセンスを表示します。途中で止めても、再開時にファイルを確認して続きから取得できます。

ダウンロード途中のファイルと導入済みのファイルは、同じ画面から別々に削除できます。パネルで導入した後に編集したファイルや、手動で追加したファイルは残ります。

NPU 用のエンジンは Powered by [FastFlowLM](https://github.com/ROCm/FastFlowLM) です。

## 操作パネル

本体とは別プロセスの WinUI 3 アプリです。設定・依頼・状態の 3 つの JSON ファイルだけで本体と通信するので、パネルを閉じても翻訳は続きます。

| neo | 通常のパネル | legacy |
|:-:|:-:|:-:|
| <img src="docs/images/panel-neo.png" width="260" alt="neo の最初の画面。紙の船の絵に訳文が重なる"> | <img src="docs/images/panel-now.png" width="260" alt="通常のパネルの「表示」ページ"> | <img src="docs/images/panel-legacy.png" width="260" alt="legacy のパネルの「表示」ページ"> |
| **試作中**<br>処理の各段を<br>見本に触れながら設定 | **開発中**<br>すべての設定と<br>開発者向けの機能 | **比較的安定**<br>2026-12-11 時点の<br>本体とパネル |

![通常のパネル: 表示の頁で背景の形を替え、翻訳エンジンを選ぶ](docs/images/panel.gif)

neo は、体験を損なわずに、最低限の設定を直感的に触れることを優先しています。設定できる範囲は、今は通常のパネルより狭く、これから増やす予定です。

![neo: 停止中から起動し、原文が訳文に替わり、処理の各段を開いて背景の形を選ぶ](docs/images/neo.gif)

neo は初期設定では表示されません。通常のパネルの「開発者向け」→「このパネルの見た目・配置」で「試作中のものを表示」を有効にし、「neo の設定」から開きます。ショートカットキーも同じ場所で変更できます。

| neo の操作 | 動作 |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>K</kbd> | ウィンドウの呼び出し・格納 |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>K</kbd> | 展開・縮小 |

## 動作環境とビルド

- Windows 10 バージョン 2004（ビルド 19041）以降、x64
- 英語の Windows OCR（言語と地域で「英語（米国）」を追加）
- Rust（MSVC ツールチェーン）、.NET 10 SDK

動作を確認している環境は、Ryzen AI 7 350（内蔵 GPU と NPU）、メモリ 32 GB、Windows 11 Home 26H2 の 1 台だけです。NVIDIA や Intel の GPU では、まだ動作を確認していません。legacy は、公開した zip と同じ頃の別のビルドで、NPU の無い仮想環境（VMware）でも起動と翻訳を確認しています。

```powershell
cargo build --release
dotnet build panel-winui -c Release -p:Platform=x64
```

`panel/` は、WinUI 3 に移る前の Godot 製パネルです。ビルドには不要です。

K2・R1・W1 の重みと、同梱しているローカル翻訳のモデル（最軽量・CPU）は、ソースコードには含めていません。[Releases](../../releases) の `models-` で始まる版に置いています。

## データの扱い

- **ネット上の翻訳エンジンを選ぶと、認識した文章がそのサービスへ送信されます。** 外部に出せない画面では、ローカルのエンジンを使ってください。
- 原文と訳文は、翻訳メモリとして `%USERPROFILE%\.kasane` に保存されます。zip 版では、フォルダー内の `data\` です。
- 認識や表示の判断も、同じ場所の `trace.jsonl` に記録されます。残るのはアプリ名、文の指紋（ハッシュ値）、字数などで、文そのものは残りません。
- 次の 2 つは初期設定で無効です。パネルの「開発者向け」で有効にできます。
  - `snapshot`: 右ダブルクリックでレイアウトを再認識するとき、画面の画像と、読み取った文・訳文・ウィンドウのタイトルを保存します。入力欄は塗りつぶし、場所が分からないときは何も保存しません。
  - `stake_shadow`: 文字を追えたかどうかの数値を記録します。文と画像は残しません。legacy では初期設定で有効です。
- 「プライベート」が有効な間は、ここに挙げたものを保存しません。
- 独自に描画された入力欄は検出できないことがあります。見られて困る内容を表示しているウィンドウでは使わないでください。

## 今後

部分翻訳の拡張、再認識の削減、読める言語の拡大と自動判別、文中の要素の対応付け、neo の待機時の負荷の低減、Android 版などを検討しています。詳しくは [docs/OUTLOOK.md](docs/OUTLOOK.md) にあります。

## このリポジトリについて

2026-12-25 までのコミットは、非公開で開発しているリポジトリから、履歴を整理して移したものです。コミットはまとめ直していますが、日時は元のままです。

開発には AI エージェントを使い、体験に関わる部分や設計の大きな判断は人間が行っています。操作パネルの見本の絵は生成 AI によるもので、人が描いた絵に差し替える予定です。

## ライセンス

プレリリース期間中の暫定的な条件です。今後の版では変わることがあります。各版には、その版に付いている条件が適用されます。

対象は、このリポジトリのソースコードと、[Releases](../../releases) で配布しているファイル（自作の認識モデル K2・R1・W1 を含む）です。画像は、この条件の対象に含めていません。

- 無償で使えます。自分で使うために改変することもできます。
- 再配布はできません。改変したものも同じです。
- AI の学習データには使えません。
- 無保証です。使用によって生じた損害について、作者は責任を負いません。
- 含まれている第三者のソフトウェア、モデル、素材には、それぞれのライセンスが適用されます（[THIRD-PARTY.txt](THIRD-PARTY.txt)）。
- GitHub の利用規約で認められている閲覧とフォークは妨げません。

<details>
<summary>English</summary>

The Japanese text above prevails.

These are provisional terms for the pre-release period. They may change in future versions. Each version is governed by the terms that come with it.

They cover the kasane source code and the files distributed in [Releases](../../releases), including the K2, R1 and W1 recognition models. Images are not covered by these terms.

- You may use kasane free of charge, and modify it for your own use.
- You may not redistribute it, modified or not.
- You may not use it as training data for AI.
- It is provided without warranty of any kind. The author is not liable for any damage arising from its use.
- Third-party software, models and materials included in it are governed by their own licenses ([THIRD-PARTY.txt](THIRD-PARTY.txt)).
- Nothing here restricts viewing and forking as permitted by the GitHub Terms of Service.

</details>
