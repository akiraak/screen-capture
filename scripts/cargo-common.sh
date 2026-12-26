# scripts/cargo.sh と prototypes/video/build.sh の中身（source して使う。じかには呼ばない）。
#
#   cargo_main <リポジトリ> <Cargo.toml のあるフォルダー> <置き場所の名前> <呼んだスクリプト> [-Local] <cargo の引数…>
#
# WSL のリポジトリを、Windows 側の cargo でビルドする。途中のファイルは %LOCALAPPDATA%\screen-capture\<置き場所の名前>。
#
# ビルドを、速い PC に頼める（頼む先が決めてあるときだけ。決めてなければ、いつもこの PC で組む）。
#   - 頼む先と、運ぶ道具の場所は、PC ごとの値から読む: 環境変数か、リポジトリの直下の .env（git に入れない）の
#     SCREEN_CAPTURE_BUILD_HOST（ssh で入る名前）と SCREEN_CAPTURE_BUILD_TOOL（道具のパス）。どちらかが無ければ頼まない
#   - 頼むのは build・test・check・clippy だけ。--target を付けたもの（配布用、Arm64 向け）と、-Local を付けたものは、この PC で組む
#   - 頼む先には、作業ツリーを送り（.git・.env・撮った画像は送らない）、同じスクリプトをそこで走らせ、build でできた exe を持ち帰る
#   - 頼む先に入れないときは、わけを出して止まる（黙ってこの PC で組まない）。この PC で組むなら -Local
#   - 頼む先では --locked で組む（Cargo.lock を書き変えない）。依存を変えたあとは、いちど -Local で組んで Cargo.lock を直す
#   - この PC の環境変数は、頼む先に届かない
# 頼む先で組んだ exe には、その PC のパスが残る。公開する exe は scripts/release.sh で作る。

# 置き場所の中の、exe ができるフォルダーの名前（cargo の引数から読む）
cargo_profile_dir() {
  local dir=debug prev="" a
  for a in "$@"; do
    [ "$a" != -- ] || break
    case "$a" in
      --release | -r) dir=release ;;
      --profile=*) dir="${a#--profile=}" ;;
    esac
    [ "$prev" != --profile ] || dir="$a"
    prev="$a"
  done
  case "$dir" in
    dev | test) dir=debug ;;
    bench) dir=release ;;
  esac
  printf '%s' "$dir"
}

cargo_main() {
  local repo="$1" project="$2" target_name="$3" self="$4"
  shift 4

  # PC ごとの値（環境変数が先、無ければ .env）
  val() {
    local v="${!1:-}"
    [ -n "$v" ] || v="$(sed -n "s/^$1=//p" "$repo/.env" 2> /dev/null | tail -n 1 | tr -d '\r"'"'"' ')"
    printf '%s' "$v"
  }
  local host tool
  host="$(val SCREEN_CAPTURE_BUILD_HOST)"
  tool="$(val SCREEN_CAPTURE_BUILD_TOOL)"

  # ssh の中では Windows の命令が PATH に無いので、場所で書く。cmd.exe は UNC のカレント ディレクトリを嫌うので、C: に移ってから呼ぶ
  local cmd=/mnt/c/Windows/System32/cmd.exe
  cd /mnt/c
  local localappdata target_dir
  localappdata="$("$cmd" /d /c 'echo %LOCALAPPDATA%' | tr -d '\r')"
  target_dir="$localappdata\\screen-capture\\$target_name"
  # 頼まれて組んでいるときは、頼んだ PC ごとに分ける（target-remote\<頼んだ PC>、target-remote\<頼んだ PC>-proto）
  if [ -n "${REMOTE_BUILD_FOR:-}" ]; then
    target_dir="$localappdata\\screen-capture\\target-remote\\$REMOTE_BUILD_FOR${target_name#target}"
  fi

  # 置き場所を聞かれたら、答えるだけ（scripts/release.sh などが使う）
  if [ "${1:-}" = --target-dir ]; then
    echo "$target_dir"
    return 0
  fi

  # この PC で組む切り替え
  local local_only=0
  if [ "${1:-}" = -Local ]; then
    local_only=1
    shift
  fi
  if [ "$#" = 0 ]; then
    echo "使い方: $self [-Local] <cargo の命令> [引数…]（例: $self build --release）、$self --target-dir" >&2
    return 64
  fi

  # 頼むのは、組む・試す命令だけ。向きを決めたもの（--target）は、この PC で組む
  local ask=0 a
  case "$1" in build | test | check | clippy) ask=1 ;; esac
  for a in "$@"; do
    [ "$a" != -- ] || break
    case "$a" in --target | --target=*) ask=0 ;; esac
  done

  if [ "$ask" = 1 ] && [ "$local_only" = 0 ] && [ -z "${REMOTE_BUILD_FOR:-}" ] \
    && [ -n "$host" ] && [ -n "$tool" ] && [ "$(uname -m)" = x86_64 ]; then
    if [ ! -x "$tool" ]; then
      echo "$self: ビルドを運ぶ道具が無い（SCREEN_CAPTURE_BUILD_TOOL を見る）。この PC で組むなら -Local を付ける。" >&2
      return 69
    fi
    local args=(--host "$host" --name screen-capture --src "$repo/" --exclude dist --exclude captures --exclude screenshots)
    # exe ができるのは build だけ。できた exe は、この PC で組んだときと同じ場所に入る
    [ "$1" != build ] || args+=(--out "$(wslpath -u "$target_dir")")
    exec "$tool" "${args[@]}" -- "$self" "$@"
  fi

  # ここから下は、この PC でも頼む先でも同じ。cargo.exe を直に呼ぶ（cmd.exe を通すと、引数の引用符がこわれる）
  local cargo_win
  cargo_win="$("$cmd" /d /c 'where cargo' 2> /dev/null | head -n 1 | tr -d '\r')" || true
  [ -n "$cargo_win" ] || cargo_win="$("$cmd" /d /c 'echo %USERPROFILE%' | tr -d '\r')\\.cargo\\bin\\cargo.exe"
  local opts=(--manifest-path "$(wslpath -w "$repo/$project/Cargo.toml")" --target-dir "$target_dir")
  # 頼まれているときは、Cargo.lock を書き変えない（書き変わっても、頼んだ PC に戻らない）。合わなければ、cargo が止まる
  if [ -n "${REMOTE_BUILD_FOR:-}" ]; then
    local has_locked=0
    for a in "$@"; do
      [ "$a" != -- ] || break
      case "$a" in --locked | --frozen) has_locked=1 ;; esac
    done
    [ "$has_locked" = 1 ] || opts+=(--locked)
  fi
  # cargo の引数は、命令の名前のすぐあとに足す（終わりに足すと、`test -- <試験への引数>` のときに試験へ渡ってしまう）
  local rc=0 log=/dev/null
  [ -z "${REMOTE_BUILD_FOR:-}" ] || log="$(mktemp)"
  "$(wslpath -u "$cargo_win")" "$1" "${opts[@]}" "${@:2}" 2>&1 | tr -d '\r' | tee "$log" || rc=$?
  if [ "$log" != /dev/null ]; then
    if grep -q -- '--locked was passed' "$log"; then
      echo "$self: Cargo.lock が、いまの Cargo.toml と合っていない。頼んだ PC で、-Local を付けていちど組むと、Cargo.lock が直る。" >&2
    fi
    rm -f "$log"
  fi

  # 頼まれて build したときは、できた exe を持ち帰りの場所に写す。組み直しが無かったときも、毎回写す
  # （今回できたものだけにすると、頼んだ PC に別のソースの exe が残る）。今回の build が使ったフォルダーの exe だけを写す
  # （ほかのフォルダーの exe は、いまのソースのものとは限らない）。
  # WSL の cp で写す（Windows のプログラムが WSL のフォルダーにじかに書くと、次の回に消せなくなる）
  if [ "$rc" = 0 ] && [ -n "${REMOTE_BUILD_OUT:-}" ] && [ "$1" = build ]; then
    local dir
    dir="$(cargo_profile_dir "$@")"
    mkdir -p "$REMOTE_BUILD_OUT/$dir"
    find "$(wslpath -u "$target_dir")/$dir" -maxdepth 1 -name '*.exe' -exec cp -p {} "$REMOTE_BUILD_OUT/$dir/" \;
  fi
  return "$rc"
}
