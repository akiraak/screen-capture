#!/usr/bin/env bash
# WSL のリポジトリを、Windows 側の cargo でビルドする。
#   scripts/cargo.sh build --release
#   scripts/cargo.sh build --release --target x86_64-pc-windows-msvc
#   scripts/cargo.sh test --release
#   scripts/cargo.sh -Local build --release   速い PC に頼む設定があっても、この PC で組む
#   scripts/cargo.sh --target-dir             ビルドの出力の場所を答える
# ビルドの出力は Windows 側の %LOCALAPPDATA%\screen-capture\target に置く。
# 速い PC に頼む設定（PC ごとの値。無ければ、いつもこの PC で組む）は scripts/cargo-common.sh の頭に書いてある。
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/cargo-common.sh
source "$repo/scripts/cargo-common.sh"
cargo_main "$repo" . target scripts/cargo.sh "$@"
