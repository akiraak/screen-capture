#!/usr/bin/env bash
# 試作を、Windows 側の cargo でビルド・試験する（scripts/cargo.sh と同じやり方。速い PC に頼む設定も同じ）。
#   prototypes/video/build.sh build --release
#   prototypes/video/build.sh -Local build --release   この PC で組む
#   prototypes/video/build.sh --target-dir             ビルドの出力の場所を答える
# 出力は %LOCALAPPDATA%\screen-capture\target-proto
set -euo pipefail

repo="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/cargo-common.sh
source "$repo/scripts/cargo-common.sh"
cargo_main "$repo" prototypes/video target-proto prototypes/video/build.sh "$@"
