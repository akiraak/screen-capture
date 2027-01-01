# CLAUDE.md

## プロジェクト概要

Windows 用のスクリーンショットのアプリ。

欲しい機能（2026-12-05、利用者）:

- 画面の一部を範囲指定で撮る（ウィンドウ単位と全画面でも撮れる）
- 撮ったらすぐ保存し、すぐ編集画面を出す（モザイク前の画像が残ってよい）
- 塗りつぶし（色を選べる）とモザイクで編集する。元に戻す、クリップボードにコピーもできる。編集の保存は元のファイルに上書きする
- 保存した画像を、あとで編集画面で開ける。開く方法は、編集画面のウィンドウへのドロップと、エクスプローラーの右クリックのメニューだけ（開くための画面は入れない）
- 常駐し、ログオン時に自動で起動する。撮るときのキーは設定で変えられる（最初は Alt+C）
- 保存先を設定できる

足した機能（2026-12-25、利用者）:

- 動画を撮る。範囲・ウィンドウを選んで録画する（最初は Alt+V）。別のキーで、画面全体（カーソルのあるモニター）をすぐ録画する（最初は Alt+Shift+V）
- PC の音を入れた MP4 で保存し、動画の編集画面を出す。そこで再生して、音を消せる（絵の編集は入れない）

足した機能（2026-12-25、利用者。その 2）:

- 動画の編集画面で、動画の一部を切り抜く。開始と終了を、位置のバーのつまみで決める。保存する前に、範囲の中だけを再生して確かめられる
- 動画の編集画面の保存は、いつも別のファイルに書く（元の名前に ` edit` を付けた名前。音を消すだけのときも）。元の動画は変えない。保存したあと、編集画面は新しいファイルに切り替わる

2026-12-05 に作った（利用者）。

公開しない情報（PC の名前、ほかの非公開のプロジェクトとの関係）は、`CLAUDE.local.md` に書く。git に入れないので、PC ごとに置く。

## アプリの作り（2026-12-05 に決めた）

決めた経緯と試作の結果は `docs/plans/archive/decide-app-stack.md`。

- **言語: Rust + Win32 API**（`windows` クレート）。GUI のフレームワークは使わない。exe 1 つで動き、ランタイムは要らない
- **CPU: Arm64 と x64 の両方**で、ネイティブの exe を作る（`aarch64-pc-windows-msvc`・`x86_64-pc-windows-msvc`）。x64 版は Arm64 の PC からクロス ビルドできる
- **配り方: GitHub Releases** に両方の exe を置く。最初は手でビルドして上げ、あとで GitHub Actions にする
- **DPI**: Per-Monitor DPI Aware V2 で動かし、座標は物理ピクセルで扱う。範囲がずれないことが一番大事（モニターごとに拡大率が違っても、境目をまたいでも）
- 管理者の権限は要らないようにする。自動起動と右クリックのメニューは、ユーザー単位（HKCU）に登録する
- **動画**（2026-12-25 に決めた。経緯と試作の結果は `docs/plans/archive/video-recording.md`）: 画面は Windows.Graphics.Capture、音は WASAPI のループバック、MP4 は Media Foundation（H.264 と AAC）、再生は Media Engine。Media Foundation の DLL は遅れて読む（無い Windows でも、画像の機能は動くように）

## 実行環境

- クローンを置くのは 3 台の PC（どれも Windows と WSL2）。アプリはこの 3 台の Windows で使う。
- 3 台のうち 1 台が Arm64、2 台が x64。Arm64 の PC の WSL は aarch64 なので、x64 用のバイナリはそのままでは動かない。
- Windows 用のビルドは Windows 側の Rust で行う（下の「ビルドと試験」）。
- ssh のセッションから exe を動かすと、ログオン中の画面ではない場所で動き、画面を撮れない。ログオン中の画面で試すときは、`schtasks /create ... /it` で一時的なタスクを作って走らせ、終わったら消す。

## ビルドと試験

WSL から動かす。`scripts/cargo.sh` が Windows 側の cargo を呼び、ビルドの出力を Windows 側（`%LOCALAPPDATA%\screen-capture\target`。`scripts/cargo.sh --target-dir` で出る）に置く。

- ビルド: `scripts/cargo.sh build --release`（その PC の CPU 用）、`scripts/cargo.sh build --release --target x86_64-pc-windows-msvc`（x64 用。Arm64 の PC からも作れる）
- 配布用のビルド: `scripts/release.sh`（Arm64 と x64 の exe を `dist/` に作る。ビルドした PC のパスを残さず、C のランタイムを入れる）。**ふつうのビルドの exe は、ユーザー名の入ったパスが残るので、公開しない**
- GitHub Actions（`.github/workflows/build.yml`）: main への push で、単体の試験と配布用のビルドをする。新しい版を出すときは、`Cargo.toml` の版を上げて push し、同じ版のタグ（`v0.1.3` の形）を push すると、exe の付いた下書きの Release ができる。説明を書いて公開するのは手で行う
- アイコン: `assets/screen-capture.ico` を `build.rs` が exe に入れる。絵を変えるときは `scripts/gen-icon.py`（Pillow が要る）を直して流す
- 単体の試験: `scripts/cargo.sh test --release`
- ビルドを速い PC に頼む（2026-12-25。入れた経緯と測った秒は `docs/plans/archive/video-trim.md` の「ビルドを速い PC に頼む」）: PC ごとの値があるときだけ、`scripts/cargo.sh` と `prototypes/video/build.sh` は、作業ツリーを速い PC に送って、そこで組み、`build` でできた exe をいつもの場所に持ち帰る。値が無ければ、いつもその PC で組む（中身は `scripts/cargo-common.sh`）
  - PC ごとの値: 環境変数か、リポジトリの直下の `.env`（git に入れない。形は `.env.example`）の `SCREEN_CAPTURE_BUILD_HOST`（頼む先）と `SCREEN_CAPTURE_BUILD_TOOL`（運ぶ道具のパス）。**PC の名前と道具の場所は、リポジトリに書かない**（書くのは `CLAUDE.local.md`）
  - 頼むのは `build`・`test`・`check`・`clippy` だけ。`--target` を付けたもの、`scripts/release.sh`、Arm64 の PC では、その PC で組む。頼まずに組むときは `scripts/cargo.sh -Local build --release`
  - 頼む先に入れないときは、わけを出して止まる（黙ってその PC で組まない）
  - 頼む先では `--locked` で組む。依存を変えたとき（`Cargo.lock` が変わるとき）は、いちど `-Local` で組む
  - 頼む先で組んだ exe には、その PC のパスが残る。公開しない（公開する exe は、いままでどおり配布用のビルドで作る）
- 自動の試験: `screen-capture.exe --selftest`。試験用の画面を出して、撮影とドラッグの範囲がずれないかを 1 ピクセルずつ見る。動画は、試験用の画面を録って、絵の位置、音と絵のずれ、動画の編集画面を見る。1 分ほどかかり、その間マウスとキーが動き、試験の音が鳴る。PC に触らないときに流す。何も保存しない（動画は一時フォルダーに作って消す）
  - `--audio-device <番号>`: 試験の音を、その番号の再生デバイスで、消音にして鳴らす（番号は、試験の出力の「再生デバイス」の並び。使っていないデバイスを選べば、音は聞こえない）。付けなければ、既定のデバイスから音が鳴る
  - `--no-input`: マウスとキーを動かす試験（範囲選択、編集画面）を飛ばす。PC を使っている最中でも流せる
  - `--no-record`: 録画を試さない（試験の音が鳴らない）。動画は、切り抜きだけを見る（コマごとに番号の入った動画を作って、切り抜いて書く処理と、編集画面のつまみ・再生・保存を試す）
  - `--no-video`: 動画を試さない
- 常駐の試験: Windows の PowerShell で `scripts\check-resident.ps1 -exe <exe のパス>`。2 回起動しても 1 つだけか、キーで範囲選択が出るか、Esc で閉じるか、動画のキーで録画が始まって止まり、MP4 ができて動画の編集画面が出るかを見る。画面全体と PC の音を 2 秒ほど録る（できた MP4 は消す）。動いている screen-capture を止めるので、常駐させて使っている PC では、終わったら起動し直す
- `.ps1` は BOM 付きの UTF-8 で保存する（Windows PowerShell 5 が日本語を読めるように）

設定ファイルは `%APPDATA%\screen-capture\settings.ini`（`hotkey = Alt+C`、`video_hotkey = Alt+V`、`video_full_hotkey = Alt+Shift+V`、`save_dir = <保存先>`）。保存先の既定は「ピクチャ」の下の `screen-capture`。設定画面（アイコンのメニューの「設定…」）で変えられる。

右クリックのメニューは、設定画面のスイッチで `HKCU\Software\Classes\SystemFileAssociations\.png\shell\screen-capture` と、同じ場所の `.mp4` に登録する。Windows 11 では「その他のオプションを確認」の中に出る。

## 守ること

- **公開のリポジトリ。** マシンごとの値（ホスト名・ユーザー名・パス）、`.env`、鍵、トークンを、リポジトリ、文書、コミット、タスクに書かない。
- **撮った画像と動画をリポジトリに入れない。** 個人の画面が写り、動画には音も入るため。試験や文書に画像が要るときは、試験用に作った画面だけを使う。
- ほかのプロジェクトのファイルは変えない（利用者が頼んだときを除く）。

## タスク管理ルール

- タスクは `TODO.md` で管理する。タスクの行は、親項目も含めて必ず `- [ ] 文面` の形で書く（`[ ]` 未着手 / `[x]` 完了 / `[~]` 進行中 / `[-]` 中止）。
- `TODO.md` に書くのはタスクだけ。メモや決定事項は、関係するタスクの下に字下げして付ける。字下げが親子。
- タスク同士の関係は `依存:` / `派生元:` / `関連:`、期日は `期日:` の行で書く。
- タスクが完了したら `TODO.md` から削除し、完了日（`YYYY-MM-DD`）を付けて `DONE.md` に移す。
- 作業の前とコミットの前に `TODO.md` を確認する。

## 作業着手ルール

1. `docs/plans/<task-name>.md` にプランを作る（目的・背景、対応方針、影響範囲、テスト方針）。
2. `TODO.md` に項目を足し、プランへのリンクを付ける。Phase / Step は子タスクとして並べる。
3. 完了したら、親タスクを `DONE.md` に移し、プランを `docs/plans/archive/` に移す。
