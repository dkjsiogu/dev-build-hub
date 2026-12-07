#!/usr/bin/env bash
# run-cpp.sh —— 云端 C/C++（CMake + Ninja + CTest）统一入口（原生 sccache → R2）
# =====================================================================================
# 兼容宿主桌面 C++（OpenCV/Eigen/单元测）与嵌入式交叉编译（如 STM32 arm-none-eabi）。
#
# 环境变量：
#   PROJECT_DIR        项目目录（默认 project）
#   BUILD_DIR          构建子目录（相对 PROJECT_DIR，默认 build）
#   BUILD_TYPE         CMAKE_BUILD_TYPE（默认 Release）
#   CMAKE_GENERATOR    默认 Ninja
#   CMAKE_ARGS         额外 cmake 配置参数（如 -DCMAKE_TOOLCHAIN_FILE=...）
#   BUILD_TARGETS      可选构建目标列表（空格分隔；留空编全部默认目标）
#   RUN_CTEST          true（默认）| false
#   CTEST_ARGS         传给 ctest 的额外参数（默认 --output-on-failure）
#   CUSTOM_COMMANDS    可选：若非空则直接执行多行自定义命令（仍自动注入 sccache 环境）
#   USE_LLD            true（默认）= Linux 原生 CMake 自动挂 -fuse-ld=lld（交叉编译自动跳过）
#   SCCACHE_PREFIX     R2 对象前缀（默认 sccache/cpp/）
#   LOG                日志落盘路径（默认 $PWD/hub-cpp.log）
#   STATS_OUT          汇总 JSON 路径（默认 $PWD/hub-cpp-stats.json）
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=sccache-env.sh
source "$HERE/sccache-env.sh"

PROJECT_DIR="${PROJECT_DIR:-project}"
BUILD_DIR="${BUILD_DIR:-build}"
BUILD_TYPE="${BUILD_TYPE:-Release}"
CMAKE_GENERATOR="${CMAKE_GENERATOR:-Ninja}"
CMAKE_ARGS="${CMAKE_ARGS:-}"
BUILD_TARGETS="${BUILD_TARGETS:-}"
RUN_CTEST="${RUN_CTEST:-true}"
CTEST_ARGS="${CTEST_ARGS:---output-on-failure}"
CUSTOM_COMMANDS="${CUSTOM_COMMANDS:-}"
USE_LLD="${USE_LLD:-true}"
SCCACHE_PREFIX="${SCCACHE_PREFIX:-sccache/cpp/}"
LOG="${LOG:-$PWD/hub-cpp.log}"
STATS_OUT="${STATS_OUT:-$PWD/hub-cpp-stats.json}"

[[ -d "$PROJECT_DIR" ]] || { echo "::error::C++ 项目目录不存在：$PROJECT_DIR"; exit 2; }

hub_sccache_setup "$SCCACHE_PREFIX"
LAUNCHER_ARGS=()
if [[ "$HUB_SCCACHE_MODE" != "disabled" ]]; then
  SCCACHE_BIN="$(command -v sccache)"
  export CMAKE_C_COMPILER_LAUNCHER="$SCCACHE_BIN"
  export CMAKE_CXX_COMPILER_LAUNCHER="$SCCACHE_BIN"
  LAUNCHER_ARGS=("-DCMAKE_C_COMPILER_LAUNCHER=$SCCACHE_BIN" "-DCMAKE_CXX_COMPILER_LAUNCHER=$SCCACHE_BIN")
fi

LINKER_ARGS=()
HUB_LLD_STATUS="disabled"
if [[ "${USE_LLD,,}" == "true" ]]; then
  cross_hint="${CMAKE_ARGS} ${CC:-} ${CXX:-}"
  if [[ "$(uname -s)" != "Linux" ]]; then
    HUB_LLD_STATUS="skipped (non-Linux)"
  elif [[ "$cross_hint" =~ (CMAKE_TOOLCHAIN_FILE|CMAKE_SYSTEM_NAME|arm-none-eabi|aarch64-|mingw|riscv|xtensa) ]]; then
    HUB_LLD_STATUS="skipped (cross-compile detected)"
  elif [[ "$CMAKE_ARGS" == *"-fuse-ld="* ]]; then
    HUB_LLD_STATUS="skipped (custom linker in CMAKE_ARGS)"
  elif command -v ld.lld >/dev/null 2>&1 || command -v lld >/dev/null 2>&1; then
    LINKER_ARGS=(
      "-DCMAKE_EXE_LINKER_FLAGS_INIT=-fuse-ld=lld"
      "-DCMAKE_SHARED_LINKER_FLAGS_INIT=-fuse-ld=lld"
      "-DCMAKE_MODULE_LINKER_FLAGS_INIT=-fuse-ld=lld"
    )
    HUB_LLD_STATUS="enabled (ld.lld)"
  else
    HUB_LLD_STATUS="skipped (lld not installed)"
  fi
fi

echo "::group::dev-build-hub C/C++ 构建配置"
echo "  项目         : $PROJECT_DIR"
echo "  cmake        : $(cmake --version 2>/dev/null | head -1 || echo unknown)"
echo "  生成器/类型  : $CMAKE_GENERATOR / $BUILD_TYPE"
echo "  构建目录     : $BUILD_DIR"
echo "  sccache 模式 : $HUB_SCCACHE_MODE（prefix=$SCCACHE_PREFIX）"
echo "  lld 链接器   : $HUB_LLD_STATUS"
echo "  运行 CTest   : $RUN_CTEST"
echo "::endgroup::"

: >"$LOG"
t0=$(date +%s)
rc=0

if [[ -n "$CUSTOM_COMMANDS" ]]; then
  while IFS= read -r cmd || [[ -n "$cmd" ]]; do
    cmd="$(printf '%s' "$cmd" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')"
    [[ -z "$cmd" || "$cmd" == \#* ]] && continue
    echo "[dev-build-hub:cpp] >>> $cmd" | tee -a "$LOG"
    ( cd "$PROJECT_DIR" && bash -c "$cmd" ) 2>&1 | tee -a "$LOG"
    step_rc=${PIPESTATUS[0]}
    if [[ $step_rc -ne 0 ]]; then rc=$step_rc; break; fi
  done <<< "$CUSTOM_COMMANDS"
else
  cfg_args=(-S . -B "$BUILD_DIR" -G "$CMAKE_GENERATOR" "-DCMAKE_BUILD_TYPE=$BUILD_TYPE")
  [[ ${#LAUNCHER_ARGS[@]} -gt 0 ]] && cfg_args+=("${LAUNCHER_ARGS[@]}")
  [[ ${#LINKER_ARGS[@]} -gt 0 ]] && cfg_args+=("${LINKER_ARGS[@]}")
  if [[ -n "$CMAKE_ARGS" ]]; then
    # shellcheck disable=SC2206
    cfg_args+=($CMAKE_ARGS)
  fi

  echo "[dev-build-hub:cpp] >>> cmake ${cfg_args[*]}" | tee -a "$LOG"
  ( cd "$PROJECT_DIR" && cmake "${cfg_args[@]}" ) 2>&1 | tee -a "$LOG"
  rc=${PIPESTATUS[0]}

  if [[ $rc -eq 0 ]]; then
    bld_args=(--build "$BUILD_DIR" --parallel)
    if [[ -n "$BUILD_TARGETS" ]]; then
      # shellcheck disable=SC2206
      bld_args+=(--target $BUILD_TARGETS)
    fi
    echo "[dev-build-hub:cpp] >>> cmake ${bld_args[*]}" | tee -a "$LOG"
    ( cd "$PROJECT_DIR" && cmake "${bld_args[@]}" ) 2>&1 | tee -a "$LOG"
    rc=${PIPESTATUS[0]}
  fi

  if [[ $rc -eq 0 && "${RUN_CTEST,,}" == "true" ]]; then
    # 仅在构建目录里存在 CTestTestfile.cmake 时执行测试，交叉编译固件工程不会误报错
    if [[ -f "$PROJECT_DIR/$BUILD_DIR/CTestTestfile.cmake" ]]; then
      # shellcheck disable=SC2206
      ct_args=(--test-dir "$BUILD_DIR" $CTEST_ARGS)
      echo "[dev-build-hub:cpp] >>> ctest ${ct_args[*]}" | tee -a "$LOG"
      ( cd "$PROJECT_DIR" && ctest "${ct_args[@]}" ) 2>&1 | tee -a "$LOG"
      rc=${PIPESTATUS[0]}
    else
      echo "[dev-build-hub:cpp] 未检测到 CTestTestfile.cmake（如纯固件目标），跳过 ctest" | tee -a "$LOG"
    fi
  fi
fi

t1=$(date +%s)
wall=$((t1 - t0))

hub_sccache_report "C/C++" "$wall" "$rc" "$STATS_OUT"
exit "$rc"
