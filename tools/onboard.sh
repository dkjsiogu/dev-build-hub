#!/usr/bin/env bash
# onboard.sh —— 一条命令把 MC Mod / Rust / C++ 项目接到 dev-build-hub 云端算力枢纽
# =====================================================================================
# 自动识别三种项目类型（不改项目自身源码与构建配置）：
#   · MC Java Mod（含 gradlew） → hub-build.yml + hub-warm.yml（可选 --with-headless 加 hub-headless.yml）
#   · Rust（含 Cargo.toml）     → hub-rust.yml（sccache 直连 R2 + 云端 fat-LTO release，自动识别 eframe GUI 依赖）
#   · C/C++（含 CMakeLists.txt）→ hub-cpp.yml（CMake + Ninja + CTest + sccache 直连 R2，自动识别 STM32/ARM）
#
# 用法：
#   tools/onboard.sh --dir /path/to/any-repo [--dry-run] [--no-secrets] [--commit]
#   tools/onboard.sh --dir /path/to/mod-repo --with-headless [属性前缀]
#   tools/onboard.sh --repo owner/name
#
# 常用选项：
#   --kind mc|rust|cpp       显式指定项目类型（默认自动识别）
#   --tasks <Gradle 任务>    MC 默认 assemble（想跑测试写 build）
#   --java <大版本>          MC 默认自动探测或 21
#   --scope <标签>           MC 默认自动生成 mc<MC>-<loader><版本>
#   --project-path <子路径>  子项目相对路径，默认 .
#   --secrets-from <文件>    默认 <hub>/.env.local
#   --no-secrets             只生成 workflow，不碰 secret
#   --with-headless [前缀]   MC 顺带生成云端无头实机验收 .github/workflows/hub-headless.yml
#   --commit                 顺手提交并推送（默认只写文件，留给你 review）
#   --dry-run                只打印计划，什么都不改
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HUB_ROOT="$(cd "$HERE/.." && pwd)"
DEFAULT_HUB_REPO="dkjsiogu/dev-build-hub"
HUB_REPO="$(git -C "$HUB_ROOT" remote get-url origin 2>/dev/null | sed -E 's|.*github\.com[:/]||; s|\.git$||' || true)"
if [[ ! "$HUB_REPO" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
  HUB_REPO="$DEFAULT_HUB_REPO"
fi
HUB_REPO_LINE=""
if [[ "$HUB_REPO" != "$DEFAULT_HUB_REPO" ]]; then
  HUB_REPO_LINE="      hub-repository: '${HUB_REPO}'"$'\n'
fi

TARGET_DIR=""; TARGET_REPO=""; KIND=""; TASKS="assemble"; JAVA_VER="21"; SCOPE=""; PROJECT_PATH="."
SECRETS_FROM="$HUB_ROOT/.env.local"; DO_SECRETS=1; DO_COMMIT=0; DRY=0
WITH_HEADLESS=0; HEADLESS_PREFIX=""
BRANCH=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dir) TARGET_DIR="${2:-}"; shift 2 ;;
    --repo) TARGET_REPO="${2:-}"; shift 2 ;;
    --kind) KIND="${2:-}"; shift 2 ;;
    --tasks) TASKS="${2:-}"; shift 2 ;;
    --java) JAVA_VER="${2:-}"; shift 2 ;;
    --scope) SCOPE="${2:-}"; shift 2 ;;
    --project-path) PROJECT_PATH="${2:-}"; shift 2 ;;
    --secrets-from) SECRETS_FROM="${2:-}"; shift 2 ;;
    --no-secrets) DO_SECRETS=0; shift ;;
    --with-headless)
      WITH_HEADLESS=1
      if [[ -n "${2:-}" && "${2:-}" != --* ]]; then HEADLESS_PREFIX="$2"; shift 2; else shift; fi
      ;;
    --commit) DO_COMMIT=1; shift ;;
    --branch) BRANCH="${2:-}"; shift 2 ;;
    --dry-run) DRY=1; shift ;;
    -h|--help) sed -n '2,28p' "$0"; exit 0 ;;
    *) echo "未知参数：$1（--help 看用法）" >&2; exit 2 ;;
  esac
done

say()  { printf '\033[36m[onboard]\033[0m %s\n' "$*"; }
ok()   { printf '\033[32m  ✓\033[0m %s\n' "$*"; }
warn() { printf '\033[33m  !\033[0m %s\n' "$*"; }
die()  { printf '\033[31m[onboard]\033[0m %s\n' "$*" >&2; exit 1; }
run() { if [[ $DRY -eq 1 ]]; then echo "  [dry-run] $*"; else "$@"; fi; }

check_yaml_scalar() {
  local label="$1" val="$2"
  if [[ "$val" == *"'"* || "$val" == *'${{'* || "$val" == *$'\n'* || "$val" == *$'\r'* ]]; then
    die "${label} 包含不安全的 YAML 字符"
  fi
}

# 仅做字面量 KEY=VALUE 解析，禁止 shell source/eval 执行凭证文件
read_env_file() {
  local file="$1" line key val
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%$'\r'}"
    [[ "$line" =~ ^[[:space:]]*($|#) ]] && continue
    line="${line#export }"
    [[ "$line" == *=* ]] || continue
    key="${line%%=*}"
    val="${line#*=}"
    key="${key#"${key%%[![:space:]]*}"}"
    key="${key%"${key##*[![:space:]]}"}"
    if [[ ( "$val" == \'*\' ) || ( "$val" == \"*\" ) ]]; then
      val="${val:1:${#val}-2}"
    else
      val="${val%% #*}"
    fi
    case "$key" in
      R2_ENDPOINT|R2_BUCKET|R2_ACCESS_KEY_ID|R2_SECRET_ACCESS_KEY|CACHE_TOKEN|MC_HUB_CC_KEY)
        printf -v "$key" '%s' "$val"
        ;;
    esac
  done <"$file"
}

# ---------------------------------------------------------------- 定位目标仓库
if [[ -n "$TARGET_REPO" && -z "$TARGET_DIR" ]]; then
  TMPC="$(mktemp -d)"
  say "浅克隆 $TARGET_REPO → $TMPC（只为了读配置、写 workflow）"
  git clone --depth 1 "https://github.com/$TARGET_REPO.git" "$TMPC/repo" >/dev/null 2>&1 || die "克隆失败：$TARGET_REPO"
  TARGET_DIR="$TMPC/repo"
fi
TARGET_DIR="${TARGET_DIR:-$PWD}"
SCAN_DIR="$TARGET_DIR/$PROJECT_PATH"
[[ -d "$SCAN_DIR" ]] || die "目录不存在：$SCAN_DIR"

if [[ -z "$KIND" ]]; then
  if [[ -f "$SCAN_DIR/gradlew" && ( -f "$SCAN_DIR/build.gradle" || -f "$SCAN_DIR/build.gradle.kts" ) ]]; then
    KIND="mc"
  elif [[ -f "$SCAN_DIR/Cargo.toml" ]]; then
    KIND="rust"
  elif [[ -f "$SCAN_DIR/CMakeLists.txt" ]]; then
    KIND="cpp"
  else
    die "$SCAN_DIR 下未检测到 gradlew / Cargo.toml / CMakeLists.txt（可用 --kind mc|rust|cpp 显式指定）"
  fi
fi

REPO_SLUG="$(git -C "$TARGET_DIR" remote get-url origin 2>/dev/null | sed 's|.*github.com[:/]||; s|\.git$||')"
PROJECT_NAME="$(basename "$TARGET_DIR")"
check_yaml_scalar "项目名称" "$PROJECT_NAME"
check_yaml_scalar "project-path" "$PROJECT_PATH"
check_yaml_scalar "tasks" "$TASKS"
check_yaml_scalar "scope" "$SCOPE"
check_yaml_scalar "headless-prefix" "$HEADLESS_PREFIX"
WF_DIR="$TARGET_DIR/.github/workflows"
GENERATED=()

write_wf() {
  local rel="$1" content="$2"
  local full="$TARGET_DIR/$rel"
  GENERATED+=("$rel")
  if [[ $DRY -eq 1 ]]; then
    echo "  [dry-run] 将写入 $full"
    printf '%s\n' "$content" | head -n 22 | sed 's/^/    /'
  else
    mkdir -p "$(dirname "$full")"
    printf '%s\n' "$content" >"$full"
    ok "已写入 $rel"
  fi
}

echo
say "目标项目：$PROJECT_NAME${REPO_SLUG:+ （$REPO_SLUG）}  |  识别类型：${KIND^^}"

# ---------------------------------------------------------------- ① 按项目类型生成 workflow
case "$KIND" in
  mc)
    BUILD_GRADLE="$SCAN_DIR/build.gradle"
    [[ -f "$BUILD_GRADLE" ]] || BUILD_GRADLE="$SCAN_DIR/build.gradle.kts"
    mc="$(grep -hE '^(minecraft_version|mc_version)=' "$SCAN_DIR/gradle.properties" 2>/dev/null | head -1 | cut -d= -f2)"
    gw="$(grep -h 'distributionUrl' "$SCAN_DIR/gradle/wrapper/gradle-wrapper.properties" 2>/dev/null | sed -E 's/.*gradle-([0-9.]+)-.*/\1/')"
    if grep -q 'net.neoforged' "$BUILD_GRADLE" 2>/dev/null; then
      loader="neoforge"; lver="$(grep -hE '^(neo_version|neoforge_version)=' "$SCAN_DIR/gradle.properties" 2>/dev/null | head -1 | cut -d= -f2)"
    elif grep -q 'fabric-loom' "$BUILD_GRADLE" 2>/dev/null; then
      loader="fabric"; lver="$(grep -hE '^(loader_version|fabric_loader_version)=' "$SCAN_DIR/gradle.properties" 2>/dev/null | head -1 | cut -d= -f2)"
    elif grep -qE 'net\.minecraftforge|forgegradle' "$BUILD_GRADLE" 2>/dev/null; then
      loader="forge"; lver="$(grep -hE '^(forge_version|minecraftforge_version)=' "$SCAN_DIR/gradle.properties" 2>/dev/null | head -1 | cut -d= -f2)"
    else
      loader="unknown"; lver=""
    fi
    toolchain_java="$(grep -hE 'JavaLanguageVersion\.of\(([0-9]+)\)|jvmToolchain\(([0-9]+)\)' "$BUILD_GRADLE" 2>/dev/null | head -1 | grep -oE '[0-9]+' | head -1)"
    JAVA_VER="${toolchain_java:-$JAVA_VER}"
    SCOPE="${SCOPE:-mc${mc:-x}-${loader}${lver}}"
    check_yaml_scalar "cache-scope" "$SCOPE"

    find_jdk() {
      local want="$1" d ver
      for d in /usr/lib/jvm/* "$HOME"/.gradle/jdks/* "$HOME"/java/*; do
        [[ -x "$d/bin/javac" ]] || continue
        ver="$("$d/bin/java" -version 2>&1 | head -1 | sed -E 's/.*version "([0-9]+).*/\1/')"
        [[ "$ver" == "$want" ]] && { echo "$d"; return 0; }
      done
      return 1
    }
    FP_JDK="$(find_jdk "$JAVA_VER" || true)"
    if [[ -n "$FP_JDK" ]]; then
      FP="$(JAVA_HOME="$FP_JDK" bash "$HUB_ROOT/tools/warmpack.sh" fingerprint "$SCAN_DIR" 2>/dev/null || echo '?')"
    else
      FP="$(bash "$HUB_ROOT/tools/warmpack.sh" fingerprint "$SCAN_DIR" 2>/dev/null || echo '?')"
    fi
    printf '  %-14s %s\n' "MC" "${mc:-未识别}" "loader" "$loader ${lver}" "Gradle" "${gw:-?}" "JDK" "$JAVA_VER"
    printf '  %-14s %s\n' "预热包指纹" "$FP" "cache-scope" "$SCOPE"

    if [[ -f "$SECRETS_FROM" ]]; then
      read_env_file "$SECRETS_FROM"
      if [[ -n "${R2_ENDPOINT:-}" && -n "${R2_BUCKET:-}" && -n "${R2_ACCESS_KEY_ID:-}" && -n "${R2_SECRET_ACCESS_KEY:-}" ]]; then
        EMPTY=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
        code="$(curl -s -I -o /dev/null -w '%{http_code}' --aws-sigv4 'aws:amz:auto:s3' \
          --user "${R2_ACCESS_KEY_ID}:${R2_SECRET_ACCESS_KEY}" -H "x-amz-content-sha256: $EMPTY" \
          "${R2_ENDPOINT}/${R2_BUCKET}/pack/warmpack-${FP}.tar.zst" 2>/dev/null || echo 000)"
        [[ "$code" == "200" ]] && ok "R2 已有指纹 ${FP} 预热包 ⇒ 接入即温启动" \
          || warn "R2 未命中指纹 ${FP}（HTTP $code）⇒ 先跑一次预热工作流"
      fi
    fi

    say "生成 MC Mod workflow（项目零改动）"
    read -r -d '' BUILD_YML <<YAML || true
# 由 dev-build-hub 的 tools/onboard.sh 生成（$(date -I)）
name: build (dev-build-hub)

on:
  push:
  pull_request:
  workflow_dispatch:

concurrency:
  group: hub-build-\${{ github.ref }}
  cancel-in-progress: true

jobs:
  build:
    uses: ${HUB_REPO}/.github/workflows/reusable-build.yml@v1
    with:
${HUB_REPO_LINE}      gradle-tasks: '$TASKS'
      java-version: '$JAVA_VER'
      cache-scope: '$SCOPE'
      project-path: '$PROJECT_PATH'
      artifact-name: '$PROJECT_NAME'
    secrets: inherit
YAML
    read -r -d '' WARM_YML <<YAML || true
# 由 dev-build-hub 的 tools/onboard.sh 生成（$(date -I)）
name: warm-cache (dev-build-hub)

on:
  schedule:
    - cron: '0 18 * * 0'      # 每周日 UTC 18:00 = 北京周一 02:00
  workflow_dispatch:

concurrency:
  group: hub-warm
  cancel-in-progress: false

jobs:
  warm:
    uses: ${HUB_REPO}/.github/workflows/reusable-warm-cache.yml@v1
    with:
${HUB_REPO_LINE}      warm-tasks: 'classes'
      java-version: '$JAVA_VER'
      cache-scope: '$SCOPE'
      project-path: '$PROJECT_PATH'
      save-warmpack: true
    secrets: inherit
YAML
    write_wf ".github/workflows/hub-build.yml" "$BUILD_YML"
    write_wf ".github/workflows/hub-warm.yml" "$WARM_YML"

    if [[ $WITH_HEADLESS -eq 1 ]]; then
      if [[ -z "$HEADLESS_PREFIX" ]]; then
        HEADLESS_PREFIX="$(grep -hE '^[[:space:]]*mod_id[[:space:]]*=' "$SCAN_DIR/gradle.properties" 2>/dev/null | head -1 | cut -d= -f2 | tr -d '[:space:]')"
      fi
      read -r -d '' HEADLESS_YML <<YAML || true
# 由 dev-build-hub 的 tools/onboard.sh 生成（$(date -I)）
name: headless-verify (dev-build-hub)

on:
  workflow_dispatch:
    inputs:
      scenarios:
        description: 场景名（空格或逗号分隔）
        required: true
        default: 'coreStudioShot'
      props:
        description: 额外 -D 属性（每行一条 key=value，可选）
        required: false
        default: ''
      artifact_name:
        description: 截图与报告 Artifact 名称
        required: false
        default: '${PROJECT_NAME}-headless'

concurrency:
  group: hub-headless-\${{ github.ref }}-\${{ inputs.artifact_name || '${PROJECT_NAME}-headless' }}
  cancel-in-progress: true

jobs:
  headless:
    uses: ${HUB_REPO}/.github/workflows/reusable-headless.yml@v1
    with:
${HUB_REPO_LINE}      scenarios: \${{ inputs.scenarios }}
      scenario-prop-prefix: '${HEADLESS_PREFIX}'
      props: \${{ inputs.props }}
      java-version: '$JAVA_VER'
      project-path: '$PROJECT_PATH'
      artifact-name: \${{ inputs.artifact_name || '${PROJECT_NAME}-headless' }}
    secrets: inherit
YAML
      write_wf ".github/workflows/hub-headless.yml" "$HEADLESS_YML"
    fi
    ;;

  rust)
    rust_ver="$(grep -hE '^[[:space:]]*rust-version[[:space:]]*=' "$SCAN_DIR/Cargo.toml" 2>/dev/null | head -1 | sed -E 's/.*"([^"]+)".*/\1/')"
    apt_deps=""
    if grep -qE '\b(eframe|egui|winit|rfd)\b' "$SCAN_DIR/Cargo.toml" 2>/dev/null; then
      apt_deps="pkg-config libxkbcommon-dev libgl1-mesa-dev libxcb-shape0-dev libxcb-xfixes0-dev"
    fi
    printf '  %-14s %s\n' "MSRV" "${rust_ver:-stable}" "GUI 系统依赖" "${apt_deps:-无}"
    say "生成 Rust 云端构建/测试/fat-LTO 发布 workflow（sccache 直连 R2）"
    read -r -d '' RUST_YML <<YAML || true
# 由 dev-build-hub 的 tools/onboard.sh 生成（$(date -I)）
name: rust (dev-build-hub)

on:
  push:
    branches: [main]
  pull_request:
  workflow_dispatch:
    inputs:
      release:
        description: 是否执行满血 fat-LTO release 构建并上传产物
        type: boolean
        default: false

concurrency:
  group: hub-rust-\${{ github.ref }}
  cancel-in-progress: true

jobs:
  rust:
    uses: ${HUB_REPO}/.github/workflows/reusable-rust.yml@v1
    with:
${HUB_REPO_LINE}      project-path: '$PROJECT_PATH'
      toolchain: 'stable'
      apt-packages: '$apt_deps'
      cargo-commands: |
        cargo test --workspace
        \${{ inputs.release && 'cargo build --workspace --release' || 'cargo clippy --workspace --all-targets' }}
      release-optimize: true
      upload-artifacts: \${{ inputs.release || false }}
      artifact-path: 'target/release/*'
      artifact-name: '${PROJECT_NAME}-release'
    secrets: inherit
YAML
    write_wf ".github/workflows/hub-rust.yml" "$RUST_YML"
    ;;

  cpp)
    apt_deps=""
    extra_cmake=""
    run_ctest="true"
    if grep -qiE 'stm32|cortex-m|arm-none-eabi' "$SCAN_DIR/CMakeLists.txt" 2>/dev/null; then
      apt_deps="gcc-arm-none-eabi libnewlib-arm-none-eabi"
      run_ctest="false"
    fi
    printf '  %-14s %s\n' "探测依赖" "${apt_deps:-桌面宿主 GCC/Clang}" "默认 CTest" "$run_ctest"
    say "生成 C/C++ 云端 CMake + Ninja + sccache(R2) workflow"
    read -r -d '' CPP_YML <<YAML || true
# 由 dev-build-hub 的 tools/onboard.sh 生成（$(date -I)）
name: cpp (dev-build-hub)

on:
  push:
    branches: [main]
  pull_request:
  workflow_dispatch:

concurrency:
  group: hub-cpp-\${{ github.ref }}
  cancel-in-progress: true

jobs:
  cpp:
    uses: ${HUB_REPO}/.github/workflows/reusable-cpp.yml@v1
    with:
${HUB_REPO_LINE}      project-path: '$PROJECT_PATH'
      build-type: 'Release'
      apt-packages: '$apt_deps'
      cmake-args: '$extra_cmake'
      run-ctest: $run_ctest
      artifact-name: '${PROJECT_NAME}-cpp'
    secrets: inherit
YAML
    write_wf ".github/workflows/hub-cpp.yml" "$CPP_YML"
    ;;

  *)
    die "不支持的 --kind：$KIND（支持 mc | rust | cpp）"
    ;;
esac

# ---------------------------------------------------------------- ② 配 secret
if [[ $DO_SECRETS -eq 1 ]]; then
  if [[ -z "$REPO_SLUG" ]]; then
    warn "该项目没有 GitHub 远端 ⇒ 跳过 secret"
  elif [[ ! -f "$SECRETS_FROM" ]]; then
    warn "找不到凭证文件 $SECRETS_FROM ⇒ 跳过 secret（可用 --secrets-from 指定）"
  else
    say "写入 R2 secrets → $REPO_SLUG"
    read_env_file "$SECRETS_FROM"
    set_secret() {
      local name="$1" val="${2:-}"
      [[ -n "$val" ]] || { warn "跳过 $name（本机凭证文件里没有）"; return 0; }
      if [[ $DRY -eq 1 ]]; then echo "  [dry-run] gh secret set $name --repo $REPO_SLUG（值 ${#val} 字节）"; return 0; fi
      printf '%s' "$val" | gh secret set "$name" --repo "$REPO_SLUG" >/dev/null 2>&1 \
        && ok "$name" || warn "$name 写入失败（权限？）"
    }
    set_secret HUB_S3_ENDPOINT "${R2_ENDPOINT:-}"
    set_secret HUB_S3_BUCKET   "${R2_BUCKET:-}"
    set_secret HUB_S3_KEY_ID   "${R2_ACCESS_KEY_ID:-}"
    set_secret HUB_S3_SECRET   "${R2_SECRET_ACCESS_KEY:-}"
    if [[ "$KIND" == "mc" ]]; then
      if [[ "${CACHE_TOKEN:-}" == *:* ]]; then
        set_secret MC_HUB_CACHE_USER "${CACHE_TOKEN%%:*}"
        set_secret MC_HUB_CACHE_PASS "${CACHE_TOKEN#*:}"
      else
        warn "跳过 MC_HUB_CACHE_USER/PASS（缺少 user:pass 格式的 CACHE_TOKEN）"
      fi
      set_secret MC_HUB_CC_KEY     "${MC_HUB_CC_KEY:-}"
    fi
  fi
else
  warn "--no-secrets：未写入任何 secret"
fi

# ---------------------------------------------------------------- ③ 提交（可选）
if [[ $DO_COMMIT -eq 1 ]]; then
  say "提交并推送"
  run git -C "$TARGET_DIR" add -- "${GENERATED[@]}"
  run git -C "$TARGET_DIR" commit -q -m "ci: 接入 dev-build-hub（$KIND）"
  if [[ -n "$BRANCH" ]]; then run git -C "$TARGET_DIR" push -u origin "HEAD:$BRANCH"; else run git -C "$TARGET_DIR" push; fi
  ok "已推送"
else
  say "文件已就位但**未提交**（review 后提交）：
  git -C '$TARGET_DIR' add ${GENERATED[*]}
  git -C '$TARGET_DIR' commit -m 'ci: 接入 dev-build-hub（$KIND）'
  git -C '$TARGET_DIR' push"
fi
