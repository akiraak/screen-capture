# 配る

2026-12-06 作成。

## 目的・背景

- Arm64 と x64 の exe を GitHub Releases に置き、3 台の PC で使う（2026-12-05、利用者）。最初は手でビルドして上げ、あとで GitHub Actions にする

## 対応方針

- `scripts/release.sh` が、両方の exe と `SHA256SUMS.txt` を `dist/` に作る。上げるのは手で行う
- ふつうのビルドの exe には、配る前に直すことが 2 つあった（2026-12-06 に調べた）
  - ビルドした PC のパス（ユーザー名が入る）が、パニックの文の中に残る → `--remap-path-prefix` で置きかえる。残っていたらスクリプトが止まる
  - `VCRUNTIME140.dll` が要る → C のランタイムを exe に入れる（`crt-static`）
- 版は `Cargo.toml` の `version`。タグは `v0.1.0` の形
- exe を置く場所の案: `%LOCALAPPDATA%\Programs\screen-capture\screen-capture.exe`（管理者の権限が要らず、うっかり消しにくい）。自動起動と右クリックのメニューは exe の場所で登録するので、置いてから設定画面で入れる
- exe に署名はしない。ダウンロードした exe を初めて動かすと、SmartScreen の警告が出ることがある

## 影響範囲

- 新しく `scripts/release.sh`。`README.md`、`CLAUDE.md`
- GitHub: main の push、タグ、Release（どれも公開される）

## テスト方針

- スクリプトの中で、パスが残っていないこと、`VCRUNTIME140.dll` が要らないこと、CPU の種類を見る
- 上げる前に、配布用の Arm64 の exe で `--selftest` を流す（PC に触らないとき）
- x64 の PC で、`--selftest` と手での確認

## Step

1. `scripts/release.sh` と、使い方（README）
2. 配布用の exe で自動の試験を流す
3. main を push し、Release を作る（利用者に確かめてから）
4. 3 台に入れて確かめる
5. GitHub Actions でビルドする

## 結果（2026-12-06）

- Step 1: 作った。Arm64 は約 650 KB、x64 は約 720 KB。スクリプトの確認はどちらも OK
- Step 2: 配布用の Arm64 の exe で `--selftest` を流した。1 回目は、モニターの境目をまたぐウィンドウの枠の太さで NG。アプリはウィンドウの真ん中があるモニターの拡大率で太さを決めるのに、試験は左端のモニターで計算していた。試験を直して作り直し、2 回目はすべて OK
- x64 の exe は、まだ動かしていない
- Step 3: main を push し、v0.1.0 の Release を公開した。上げた exe を落とし直して、`SHA256SUMS.txt` と合うことを確かめた。説明に、x64 版は動作未確認と書いた
