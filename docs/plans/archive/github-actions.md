# GitHub Actions でビルドする

2026-12-06 作成。「配る」（[plan](../release.md)）の Step 5。

## 目的・背景

- どの PC からでも、同じ手順で新しい版を出せるようにする（2026-12-05 の決定: 最初は手でビルドし、あとで GitHub Actions にする）

## 対応方針

- `.github/workflows/build.yml` を 1 つ作る
  - **main への push と pull request**: 単体の試験と、配布用と同じビルド・確認をする。Release は作らない
  - **`v0.1.3` のようなタグの push**: 上と同じことをして、exe 2 つと `SHA256SUMS.txt` を付けた **下書きの Release** を作る。説明を書いて公開するのは人が行う（公開する前に、exe を落として試せるように）
- x64 は x64 の、Arm64 は Arm64 の Windows のサーバーでビルドする。単体の試験も両方の CPU で流れる
- タグと `Cargo.toml` の版が違ったら止まる
- exe の確認（パスが残っていない、`VCRUNTIME140.dll` が要らない、CPU の種類）は `scripts/check-exe.py` に分け、`scripts/release.sh` と同じものを使う
- 権限は読むだけ。Release を作るジョブだけ書ける。外の action は GitHub 公式のものだけを、コミットの ID で固定して使う
- 画面を撮る自動の試験（`--selftest`）は、実際の画面とマウスが要るので、これまでどおり PC で流す

## 影響範囲

- 新しく `.github/workflows/build.yml`、`scripts/check-exe.py`。`scripts/release.sh`、`CLAUDE.md`

## テスト方針

- 手元で `scripts/release.sh` が前と同じに動くこと。確認のスクリプトが、ふつうのビルドの exe を NG にすること
- push して、Actions のビルドが両方の CPU で通ること
- 次の版のタグで、下書きの Release ができること

## Step

1. ワークフローと、確認のスクリプト
2. push して、ビルドが通ることを確かめる
3. 次の版を、タグから出す

## 結果（2026-12-08）

- main への push のビルドも、タグからの下書きの Release も、両方の CPU で通った。v0.1.3 をこの手順で公開した
