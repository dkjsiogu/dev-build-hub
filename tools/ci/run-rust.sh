#!/usr/bin/env bash
# run-rust.sh —— 云端 Rust 构建/测试/fat-LTO 正式发布统一入口（原生 sccache → R2）
# =====================================================================================
# 环境变量：
#   PROJECT_DIR        项目目录（默认 project）
#   CARGO_COMMANDS     多行命令（默认 cargo test --workspace），每行顺序执行
#   RUST_TARGET        可选交叉目标（如 x86_64-pc-windows-gnu）
#   RELEASE_OPTIMIZE   true（默认）= 同步 devbox 发布策略（opt-level=3, fat LTO, codegen-units=1）
#   USE_LLD            true（默认）= Linux 原生编译自动挂 -fuse-ld=lld（交叉编译自动跳过）
#   SCCACHE_PREFIX     R2 对象前缀（默认 sccache/rust/）
#   LOG                日志落盘路径（默认 $PWD/hub-rust.log）
#   STATS_OUT          汇总 JSON 路径（默认 $PWD/hub-rust-stats.json）
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=sccache-env.sh
source "$HERE/sccache-env.sh"

PROJECT_DIR="${PROJECT_DIR:-project}"
CARGO_COMMANDS="${CARGO_COMMANDS:-cargo test --workspace}"
RUST_TARGET="${RUST_TARGET:-}"
RELEASE_OPTIMIZE="${RELEASE_OPTIMIZE:-true}"
USE_LLD="${USE_LLD:-true}"
SCCACHE_PREFIX="${SCCACHE_PREFIX:-sccache/rust/}"
LOG="${LOG:-$PWD/hub-rust.log}"
STATS_OUT="${STATS_OUT:-$PWD/hub-rust-stats.json}"

[[ -d "$PROJECT_DIR" ]] || { echo "::error::Rust 项目目录不存在：$PROJECT_DIR"; exit 2; }

hub_sccache_setup "$SCCACHE_PREFIX"
if [[ "$HUB_SCCACHE_MODE" != "disabled" ]]; then
  export RUSTC_WRAPPER="$(command -v sccache)"
  # sccache 需要关闭增量编译才能命中远端 crate 缓存
  export CARGO_INCREMENTAL=0
fi

# 对齐本机 devbox 的优化策略：正式发布保持满血性能，fast profile 可开箱使用
if [[ "${RELEASE_OPTIMIZE,,}" == "true" ]]; then
  export CARGO_PROFILE_RELEASE_OPT_LEVEL="${CARGO_PROFILE_RELEASE_OPT_LEVEL:-3}"
  export CARGO_PROFILE_RELEASE_LTO="${CARGO_PROFILE_RELEASE_LTO:-fat}"
  export CARGO_PROFILE_RELEASE_CODEGEN_UNITS="${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-1}"
  export CARGO_PROFILE_FAST_INHERITS="${CARGO_PROFILE_FAST_INHERITS:-release}"
  export CARGO_PROFILE_FAST_OPT_LEVEL="${CARGO_PROFILE_FAST_OPT_LEVEL:-2}"
  export CARGO_PROFILE_FAST_LTO="${CARGO_PROFILE_FAST_LTO:-thin}"
  export CARGO_PROFILE_FAST_CODEGEN_UNITS="${CARGO_PROFILE_FAST_CODEGEN_UNITS:-16}"
fi

HUB_LLD_STATUS="disabled"
if [[ "${USE_LLD,,}" == "true" ]]; then
  if [[ "$(uname -s)" != "Linux" ]]; then
    HUB_LLD_STATUS="skipped (non-Linux)"
  elif [[ -n "$RUST_TARGET" ]]; then
    HUB_LLD_STATUS="skipped (cross-target: $RUST_TARGET)"
  elif [[ "${RUSTFLAGS:-}" == *"-fuse-ld="* || "${RUSTFLAGS:-}" == *"linker="* ]]; then
    HUB_LLD_STATUS="skipped (custom RUSTFLAGS linker)"
  elif command -v ld.lld >/dev/null 2>&1 || command -v lld >/dev/null 2>&1; then
    export RUSTFLAGS="${RUSTFLAGS:+${RUSTFLAGS} }-C link-arg=-fuse-ld=lld"
    HUB_LLD_STATUS="enabled (ld.lld)"
  else
    HUB_LLD_STATUS="skipped (lld not installed)"
  fi
fi

echo "::group::dev-build-hub Rust 构建配置"
echo "  项目         : $PROJECT_DIR"
echo "  rustc        : $(rustc --version 2>/dev/null || echo unknown)"
echo "  cargo        : $(cargo --version 2>/dev/null || echo unknown)"
echo "  交叉目标     : ${RUST_TARGET:-（宿主默认）}"
echo "  sccache 模式 : $HUB_SCCACHE_MODE（prefix=$SCCACHE_PREFIX）"
echo "  满血 release : $RELEASE_OPTIMIZE"
echo "  lld 链接器   : $HUB_LLD_STATUS"
echo "::endgroup::"

: >"$LOG"
t0=$(date +%s)
rc=0
while IFS= read -r cmd || [[ -n "$cmd" ]]; do
  cmd="$(printf '%s' "$cmd" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')"
  [[ -z "$cmd" || "$cmd" == \#* ]] && continue
  echo "[dev-build-hub:rust] >>> $cmd" | tee -a "$LOG"
  ( cd "$PROJECT_DIR" && bash -c "$cmd" ) 2>&1 | tee -a "$LOG"
  step_rc=${PIPESTATUS[0]}
  if [[ $step_rc -ne 0 ]]; then
    rc=$step_rc
    echo "::error::命令失败（rc=$step_rc）：$cmd"
    break
  fi
done <<< "$CARGO_COMMANDS"
t1=$(date +%s)
wall=$((t1 - t0))

hub_sccache_report "Rust" "$wall" "$rc" "$STATS_OUT"
exit "$rc"
