#!/usr/bin/env bash
# selftest.sh —— 黑盒子自检：把整条链路在本地/CI 里验穿（不依赖 Minecraft）
# =====================================================================================
# 验什么（每一段都对应一个"线上会静默失效、事后极难排查"的点）：
#   ① 静态：所有脚本语法、workflow YAML 可解析、worker 代码可解析
#   ② 协议：缓存节点（自托管 Node 实现）通过一致性测试 —— 尤其"未命中必须精确 404"
#   ③ 指纹：预热包指纹可复现；换 MC 版本必然变（否则会把错的产物喂给别的项目）
#   ④ 闭环：干净 home 构建 → 远程缓存写入 → 再一个干净 home 构建 → **必须 FROM-CACHE**
#   ⑤ 预热包：打包 → 还原 → 内容对得上
#   ⑥ 报告：report.mjs 的 JSON/Markdown 两种口径都能出
#
# 用法：tools/selftest.sh [--keep]
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP="${SELFTEST_DIR:-$ROOT/.bench/selftest}"
PORT="${SELFTEST_PORT:-8789}"
TOKEN="hub:selftest"
KEEP=0
[[ "${1:-}" == "--keep" ]] && KEEP=1

PASS=0; FAIL=0
ok()  { printf '\033[32m  ✓\033[0m %s\n' "$*"; PASS=$((PASS + 1)); }
bad() { printf '\033[31m  ✗\033[0m %s\n' "$*"; FAIL=$((FAIL + 1)); }
sec() { printf '\n\033[1m== %s ==\033[0m\n' "$*"; }
# assert <描述> <命令...>
assert() { local name="$1"; shift; if "$@" >/dev/null 2>&1; then ok "$name"; else bad "$name"; fi; }
# assert_log <描述> <文件> <正则>
assert_log() { local name="$1" f="$2" re="$3"; if grep -qE "$re" "$f" 2>/dev/null; then ok "$name"; else bad "$name（在 $f 里没匹配到 /$re/）"; fi; }
# json <文件> <js表达式>
json() { node -e "const r=require(process.argv[1]);process.exit(($2)?0:1)" "$1" 2>/dev/null; }

NODE_PID=""
cleanup() {
  if [[ -n "$NODE_PID" ]]; then
    kill "$NODE_PID" 2>/dev/null || true
    wait "$NODE_PID" 2>/dev/null || true
  fi
  if [[ $KEEP -eq 0 ]]; then rm -rf "$TMP"; else echo "（保留现场：$TMP）"; fi
}
trap cleanup EXIT

rm -rf "$TMP"; mkdir -p "$TMP"

# shellcheck source=lib/java.sh
source "$ROOT/tools/lib/java.sh"
hub_pick_java_home || { bad "找不到可用 JDK（设 HUB_JAVA_HOME 指一个）"; exit 1; }
printf '\033[36m[selftest]\033[0m 使用 JDK：%s（%s）\n' "$JAVA_HOME" "$("$JAVA_HOME/bin/java" -version 2>&1 | head -1)"

# ---------------------------------------------------------------- ① 静态
sec "① 静态检查"
static_fail=0
while IFS= read -r f; do
  bash -n "$f" || { bad "bash -n $f"; static_fail=1; }
done < <(find "$ROOT" -name '*.sh' -not -path '*/.bench/*' | sort)
[[ $static_fail -eq 0 ]] && ok "所有 shell 脚本 bash -n 通过"

node_fail=0
while IFS= read -r f; do
  node --check "$f" || { bad "node --check $f"; node_fail=1; }
done < <(find "$ROOT" \( -name '*.mjs' -o -name '*.js' \) -not -path '*/.bench/*' -not -path '*/node_modules/*' | sort)
[[ $node_fail -eq 0 ]] && ok "所有 JS 文件 node --check 通过"

# 可选：装了 actionlint 就顺手做一次真实语义校验（比 YAML 解析严格得多）
if command -v actionlint >/dev/null 2>&1; then
  assert "actionlint：hub 工作流语义校验" actionlint "$ROOT"/.github/workflows/*.yml
  assert "actionlint：消费者模板语义校验" actionlint "$ROOT"/examples/consumer/.github/workflows/*.yml "$ROOT"/examples/consumer-private-hub/.github/workflows/*.yml
else
  echo "  · 跳过 actionlint（未安装：brew/apt 或从 GitHub Releases 取单文件二进制）"
fi

yaml_fail=0
for f in "$ROOT"/.github/workflows/*.yml "$ROOT"/examples/consumer/.github/workflows/*.yml "$ROOT"/examples/consumer-private-hub/.github/workflows/*.yml; do
  python3 -c "import yaml,sys; yaml.safe_load(open(sys.argv[1],encoding='utf-8'))" "$f" 2>/dev/null || { bad "YAML 解析失败：${f#$ROOT/}"; yaml_fail=1; }
done
[[ $yaml_fail -eq 0 ]] && ok "workflow YAML 全部可解析（含 headless 与消费者模板）"
assert "cache-node.sh 密钥走环境变量而非命令行参数" bash -c "! grep -qE -- '--s3-secret|--token' '$ROOT/tools/ci/cache-node.sh'"
assert "所有工作流第三方 Action 均锁定 40 位 Commit SHA" python3 - "$ROOT" <<'PY'
import glob, re, sys
root = sys.argv[1]
files = sorted(glob.glob(f"{root}/.github/workflows/*.yml") + glob.glob(f"{root}/examples/consumer-private-hub/.github/workflows/*.yml"))
bad = []
for f in files:
    for i, line in enumerate(open(f, encoding="utf-8"), 1):
        m = re.match(r"^\s*(?:-\s*)?uses:\s*([^\s#]+)", line)
        if not m:
            continue
        ref = m.group(1).strip("'\"")
        if ref.startswith("./"):
            continue
        if not re.search(r"@[0-9a-f]{40}$", ref):
            bad.append(f"{f}:{i}: {ref}")
if bad:
    print("\n".join(bad), file=sys.stderr)
    sys.exit(1)
PY
assert "所有工作流 run: 块零 \${{ ... }} 直接拼接（全部走 env:）" python3 - "$ROOT" <<'PY'
import glob, re, sys
root = sys.argv[1]
files = sorted(glob.glob(f"{root}/.github/workflows/*.yml") + glob.glob(f"{root}/examples/*/.github/workflows/*.yml"))
bad = []
for f in files:
    lines = open(f, encoding="utf-8").read().splitlines()
    in_run, run_indent = False, 0
    for i, line in enumerate(lines, 1):
        s = line.lstrip()
        ind = len(line) - len(s)
        if re.match(r"^(?:-\s*)?run:\s*", s):
            in_run, run_indent = True, ind
            if "${{" in s:
                bad.append(f"{f}:{i}: {s}")
            continue
        if in_run:
            if s and ind <= run_indent:
                in_run = False
            elif "${{" in line:
                bad.append(f"{f}:{i}: {s}")
if bad:
    print("\n".join(bad), file=sys.stderr)
    sys.exit(1)
PY

# ---------------------------------------------------------------- ② 缓存节点协议
sec "② 缓存节点一致性（含鉴权）"
node "$ROOT/tools/local-cache-server.mjs" --port "$PORT" --dir "$TMP/node" --token "$TOKEN" >"$TMP/node.log" 2>&1 &
NODE_PID=$!
for _ in $(seq 1 40); do curl -sf "http://127.0.0.1:$PORT/healthz" >/dev/null 2>&1 && break; sleep 0.25; done
assert "缓存节点健康检查" curl -sf "http://127.0.0.1:$PORT/healthz"
assert "一致性测试（Gradle HTTP 构建缓存协议）" node "$ROOT/worker/test/conformance.mjs" "http://127.0.0.1:$PORT" "$TOKEN"
CACHE_URL="http://127.0.0.1:$PORT/cache/"
# 关键：自检节点开了鉴权，就必须把同一套凭证交给 Gradle —— 否则 401 会把命中率**静默**清零，
# 于是"什么都没省"却看不出原因（这正是本自检第一次在 GitHub Runner 上翻车的现场）。
export MC_HUB_CACHE_USER="${TOKEN%%:*}"
export MC_HUB_CACHE_PASS="${TOKEN#*:}"

# ---------------------------------------------------------------- ③ 指纹
sec "③ 预热包指纹"
FP1="$(bash "$ROOT/tools/warmpack.sh" fingerprint "$ROOT/tests/fixture")"
FP2="$(bash "$ROOT/tools/warmpack.sh" fingerprint "$ROOT/tests/fixture")"
[[ "$FP1" == "$FP2" && -n "$FP1" ]] && ok "同工程指纹可复现（$FP1）" || bad "指纹不可复现：$FP1 vs $FP2"
mkdir -p "$TMP/other"
cp -a "$ROOT/tests/fixture/." "$TMP/other/"
cat >>"$TMP/other/gradle.properties" <<'EOF'
minecraft_version=1.20.1
neo_version=20.4.100
EOF
FP3="$(bash "$ROOT/tools/warmpack.sh" fingerprint "$TMP/other")"
[[ "$FP1" != "$FP3" ]] && ok "换 MC/loader 版本 → 指纹变化（$FP1 → $FP3）" || bad "换版本指纹却没变：$FP1 == $FP3"

# ---------------------------------------------------------------- ④ 端到端闭环
sec "④ 端到端闭环：冷 home 写入 → 干净 home 必须命中"
PROJECT="$TMP/fixture"; cp -a "$ROOT/tests/fixture" "$PROJECT"
mkhome() { # mkhome <目录> [--seed-dist-from <gradle-home>]
  local h="$1"; mkdir -p "$h/init.d"
  cp "$ROOT/gradle/mc-build-hub.init.gradle" "$h/init.d/00-mc-build-hub.init.gradle"
  if [[ "${2:-}" == "--seed-dist-from" && -d "$3/wrapper" ]]; then
    mkdir -p "$h/wrapper"; cp -a "$3/wrapper/." "$h/wrapper/" 2>/dev/null || true
  fi
  echo "$h"
}
# 首次：把发行版下载算进去太慢，这里允许从本机 ~/.gradle 借一份（自检只关心缓存闭环，不测下载耗时）
SEED="${SELFTEST_SEED_DIST:-$HOME/.gradle}"
HOME_A="$(mkhome "$TMP/home-a" --seed-dist-from "$SEED")"
HOME_B="$(mkhome "$TMP/home-b" --seed-dist-from "$SEED")"

mkdir -p "$TMP/run1" "$TMP/run2"
stats_before="$(curl -s "http://127.0.0.1:$PORT/stats")"

( cd "$TMP/run1" && PROJECT_DIR="$PROJECT" GRADLE_USER_HOME="$HOME_A" MC_HUB_CACHE_URL="$CACHE_URL" \
  MC_HUB_CACHE_PUSH=true GRADLE_TASKS=build bash "$ROOT/tools/ci/run-gradle.sh" ) >"$TMP/run1.out" 2>&1
rc1=$?
[[ $rc1 -eq 0 ]] && ok "第一次构建成功" || { bad "第一次构建失败（rc=$rc1，见 $TMP/run1/hub-build.log）"; tail -20 "$TMP/run1/hub-build.log"; }

stats_after1="$(curl -s "http://127.0.0.1:$PORT/stats")"
json "$TMP/run1/hub-stats.json" "r.tasks.executed>=3" && ok "第一次构建确实执行了任务（executed≥3）" || bad "第一次构建没有执行任务，缓存断言没意义"
puts1="$(node -e 'const a=JSON.parse(process.argv[1]),b=JSON.parse(process.argv[2]);console.log((b.puts||0)-(a.puts||0))' "$stats_before" "$stats_after1")"
[[ "${puts1:-0}" -gt 0 ]] && ok "远程缓存写入成功（$puts1 个条目）" || bad "远程缓存没有写入（puts=$puts1）"

# 第二次：模拟"另一台干净 Runner 上重建同一个提交"
rm -rf "$PROJECT/build" "$PROJECT/.gradle"
( cd "$TMP/run2" && PROJECT_DIR="$PROJECT" GRADLE_USER_HOME="$HOME_B" MC_HUB_CACHE_URL="$CACHE_URL" \
  MC_HUB_CACHE_PUSH=false GRADLE_TASKS=build bash "$ROOT/tools/ci/run-gradle.sh" ) >"$TMP/run2.out" 2>&1
rc2=$?
[[ $rc2 -eq 0 ]] && ok "第二次构建成功" || { bad "第二次构建失败（rc=$rc2）"; tail -20 "$TMP/run2/hub-build.log"; }

assert_log "日志里出现 FROM-CACHE" "$TMP/run2/hub-build.log" '^> Task .* FROM-CACHE'
json "$TMP/run2/hub-stats.json" "r.tasks.fromCache>=1" && ok "有任务命中构建缓存（命中 $(node -e 'console.log(require(process.argv[1]).tasks.fromCache)' "$TMP/run2/hub-stats.json") 个）" || bad "没有任何任务命中构建缓存"
# 精确断言关键路径：:compileJava 必须能从远程缓存命中（这才是"省时间"的实际来源）
json "$TMP/run2/hub-stats.json" "(r.fromCacheTasks||[]).some(t=>t.endsWith(':compileJava'))" \
  && ok "关键路径 :compileJava 命中缓存" || bad ":compileJava 未命中缓存（远程缓存没真正生效）"
json "$TMP/run2/hub-stats.json" "r.cacheHitRatePct>0" && ok "命中率 >0" || bad "命中率为 0"
assert_log "配置缓存被复用/存储" "$TMP/run2/hub-build.log" 'Reusing configuration cache|Configuration cache entry (stored|reused)'

sec "④b 报告口径"
assert "report.mjs --json 可输出" node "$ROOT/tools/report.mjs" "$TMP/run2/hub-build.log" --json
assert_log "report.mjs --markdown 出表格" <(node "$ROOT/tools/report.mjs" "$TMP/run2/hub-build.log" --markdown) 'mc-build-hub 构建报告'
mkdir -p "$TMP/run-nocc"
( cd "$TMP/run-nocc" && PROJECT_DIR="$PROJECT" GRADLE_USER_HOME="$HOME_B" MC_HUB_CACHE_URL="$CACHE_URL" \
  MC_HUB_CACHE_PUSH=false CONFIGURATION_CACHE=false GRADLE_TASKS=compileJava bash "$ROOT/tools/ci/run-gradle.sh" ) >"$TMP/run-nocc.out" 2>&1 \
  && ok "CONFIGURATION_CACHE=false 开关生效（兼容 :test 禁用 CC 场景）" \
  || bad "CONFIGURATION_CACHE=false 开关失败"

# ---------------------------------------------------------------- ⑤ 预热包往返（含独立原版资产包分离验证）
sec "⑤ 预热包与独立原版资产包往返"
marker="$HOME_A/caches/modules-2/.hub-selftest-marker"
mkdir -p "$(dirname "$marker")" && echo "marker-$(date +%s)" >"$marker"
# 构造模拟的原版静态资产目录：常规预热包必须排除它，独立资产包必须精准打包并还原它
assets_real="$TMP/shared-assets"
mkdir -p "$assets_real/indexes" "$assets_real/objects/ab"
echo '{"objects":{}}' >"$assets_real/indexes/17.json"
echo "dummy-sound" >"$assets_real/objects/ab/abcdef"
mkdir -p "$HOME_A/caches/neoformruntime"
ln -s "$assets_real" "$HOME_A/caches/neoformruntime/assets"

bash "$ROOT/tools/warmpack.sh" pack "$HOME_A" "$TMP/wp.tar.zst" "$ROOT/tests/fixture" >"$TMP/pack.log" 2>&1
[[ -s "$TMP/wp.tar.zst" ]] && ok "常规预热包打包成功（$(du -h "$TMP/wp.tar.zst" | cut -f1)）" || bad "常规预热包打包失败"
HOME_C="$TMP/home-c"; mkdir -p "$HOME_C"
bash "$ROOT/tools/warmpack.sh" restore "$TMP/wp.tar.zst" "$HOME_C" >"$TMP/restore.log" 2>&1
assert "还原后 marker 内容一致" grep -q "marker-" "$HOME_C/caches/modules-2/.hub-selftest-marker"
assert "还原后不含 lock 文件（排除规则生效）" bash -c "! find '$HOME_C' -name '*.lock' | grep -q ."
assert "还原后不含 build-cache-1（分离关注点）" bash -c "[[ ! -d '$HOME_C/caches/build-cache-1' ]]"
assert "常规预热包已排除 neoformruntime/assets（防包体膨胀）" bash -c "[[ ! -e '$HOME_C/caches/neoformruntime/assets' ]]"

akey="$(bash "$ROOT/tools/warmpack.sh" assets-key "$TMP/other")"
[[ "$akey" == "mc1.20.1" ]] && ok "assets-key 正确提取 MC 版本（$akey）" || bad "assets-key 异常：$akey"
bash "$ROOT/tools/warmpack.sh" pack-assets "$HOME_A" "$TMP/assets.tar.zst" "$TMP/other" >"$TMP/pack-assets.log" 2>&1
[[ -s "$TMP/assets.tar.zst" ]] && ok "独立原版资产包打包成功（兼容软链目录）" || bad "独立原版资产包打包失败"
HOME_D="$TMP/home-d"; mkdir -p "$HOME_D"
bash "$ROOT/tools/warmpack.sh" restore-assets "$TMP/assets.tar.zst" "$HOME_D" >"$TMP/restore-assets.log" 2>&1
assert "原版资产包还原后 indexes/17.json 完整" test -f "$HOME_D/caches/neoformruntime/assets/indexes/17.json"
assert "原版资产包还原后 objects 完整" grep -q "dummy-sound" "$HOME_D/caches/neoformruntime/assets/objects/ab/abcdef"

# ---------------------------------------------------------------- ⑥ 云端无头验收判据（真绿 / 真红 / 空断言拦截）
sec "⑥ 云端无头验收判据（run-headless.sh）"
MOCK_PROJ="$TMP/mock-headless"
mkdir -p "$MOCK_PROJ/run/validation" "$MOCK_PROJ/run/screenshots"
mock_pass_cmd='
  mkdir -p run/validation run/screenshots
  printf "{\"status\":\"PASS\",\"completion\":true,\"checks\":[{\"name\":\"render\",\"passed\":true,\"detail\":\"ok\"}]}\n" > "run/validation/${HEADLESS_BATCH}.json"
  printf "PNG" > "run/screenshots/${HEADLESS_BATCH}.png"
'
( cd "$TMP" && PROJECT_DIR="$MOCK_PROJ" SCENARIOS="coreStudioShot,terminalShot" \
  LOG_DIR="$TMP/hlogs-pass" SUMMARY_OUT="$TMP/hsum-pass.json" GITHUB_STEP_SUMMARY="$TMP/hsum-pass.md" \
  HEADLESS_CMD_OVERRIDE="$mock_pass_cmd" bash "$ROOT/tools/ci/run-headless.sh" ) >"$TMP/h-pass.out" 2>&1 \
  && ok "run-headless.sh：双场景单客户端隔离 PASS 通过" || bad "run-headless.sh：PASS 场景误判失败"
json "$TMP/hsum-pass.json" "r.result==='PASS' && r.passed===2 && r.failed===0 && r.screenshots===2" \
  && ok "run-headless.sh：汇总 JSON 读数准确（passed=2, screenshots=2）" || bad "run-headless.sh：汇总 JSON 异常"
assert_log "run-headless.sh：生成 Markdown Step Summary 表格" "$TMP/hsum-pass.md" '云端无头验收报告（PASS）'

mock_fail_cmd='
  mkdir -p run/validation
  printf "{\"status\":\"PASS\",\"completion\":true,\"checks\":[{\"name\":\"frame\",\"passed\":false,\"detail\":\"missing\"}]}\n" > "run/validation/${HEADLESS_BATCH}.json"
'
if ( cd "$TMP" && PROJECT_DIR="$MOCK_PROJ" SCENARIOS="badShot" \
  LOG_DIR="$TMP/hlogs-fail" SUMMARY_OUT="$TMP/hsum-fail.json" \
  HEADLESS_CMD_OVERRIDE="$mock_fail_cmd" bash "$ROOT/tools/ci/run-headless.sh" ) >"$TMP/h-fail.out" 2>&1; then
  bad "run-headless.sh：含失败断言却放行（假绿）"
else
  ok "run-headless.sh：含失败断言正确判红"
fi

mock_vacuous_cmd='
  mkdir -p run/validation
  printf "{\"status\":\"PASS\",\"completion\":true,\"checks\":[]}\n" > "run/validation/${HEADLESS_BATCH}.json"
'
if ( cd "$TMP" && PROJECT_DIR="$MOCK_PROJ" SCENARIOS="emptyShot" \
  LOG_DIR="$TMP/hlogs-vac" SUMMARY_OUT="$TMP/hsum-vac.json" \
  HEADLESS_CMD_OVERRIDE="$mock_vacuous_cmd" bash "$ROOT/tools/ci/run-headless.sh" ) >"$TMP/h-vac.out" 2>&1; then
  bad "run-headless.sh：空断言无豁免却放行（假绿）"
else
  ok "run-headless.sh：空断言无豁免正确拦截"
fi

# ---------------------------------------------------------------- ⑦ Rust sccache 闭环
sec "⑦ Rust 云端入口与 sccache 命中闭环（run-rust.sh）"
if command -v cargo >/dev/null 2>&1 && command -v sccache >/dev/null 2>&1; then
  RUST_PROJ="$TMP/rust-fixture"
  mkdir -p "$RUST_PROJ/src"
  cat >"$RUST_PROJ/Cargo.toml" <<'EOF'
[package]
name = "hub_selftest_rust"
version = "0.1.0"
edition = "2021"
EOF
  cat >"$RUST_PROJ/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 { a + b }
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn works() { assert_eq!(add(2, 3), 5); }
}
EOF
  RUST_SC="$TMP/sccache-rust"
  RUST_PATH="$PATH"
  # 本机若装了容器 shim 版 cargo（如 ~/.local/bin/cargo），测试隔离夹具时直调原生 rustup cargo，
  # 避免容器把 SCCACHE_DIR/CARGO_TARGET_DIR 重定向到宿主机共享目录。
  [[ -x "$HOME/.cargo/bin/cargo" ]] && RUST_PATH="$HOME/.cargo/bin:$PATH"
  mkdir -p "$TMP/rust-r1" "$TMP/rust-r2"
  ( cd "$TMP/rust-r1" && PATH="$RUST_PATH" SCCACHE_SERVER_PORT=4229 \
    PROJECT_DIR="$RUST_PROJ" HUB_SCCACHE_LOCAL_DIR="$RUST_SC" \
    CARGO_COMMANDS="cargo test" LOG="$TMP/rust-r1.log" STATS_OUT="$TMP/rust-r1-stats.json" \
    bash "$ROOT/tools/ci/run-rust.sh" ) >"$TMP/rust-r1.out" 2>&1 \
    && ok "Rust 第一次构建与单测通过" || bad "Rust 第一次构建失败（见 $TMP/rust-r1.log）"
  rm -rf "$RUST_PROJ/target"
  ( cd "$TMP/rust-r2" && PATH="$RUST_PATH" SCCACHE_SERVER_PORT=4229 \
    PROJECT_DIR="$RUST_PROJ" HUB_SCCACHE_LOCAL_DIR="$RUST_SC" \
    CARGO_COMMANDS="cargo test" LOG="$TMP/rust-r2.log" STATS_OUT="$TMP/rust-r2-stats.json" \
    GITHUB_STEP_SUMMARY="$TMP/rust-summary.md" \
    bash "$ROOT/tools/ci/run-rust.sh" ) >"$TMP/rust-r2.out" 2>&1 \
    && ok "Rust 清空 target 后二次构建通过" || bad "Rust 二次构建失败（见 $TMP/rust-r2.log）"
  json "$TMP/rust-r2-stats.json" "r.result==='SUCCESSFUL' && r.cacheHits>=1" \
    && ok "Rust sccache 跨干净 target 真实命中（hits=$(node -e 'console.log(require(process.argv[1]).cacheHits)' "$TMP/rust-r2-stats.json")）" \
    || bad "Rust sccache 未命中（$(cat "$TMP/rust-r2-stats.json" 2>/dev/null)）"
  assert_log "Rust Step Summary 表格生成" "$TMP/rust-summary.md" 'dev-build-hub · Rust 构建报告'
  if command -v ld.lld >/dev/null 2>&1 || command -v lld >/dev/null 2>&1; then
    assert_log "Rust Linux 原生自动启用 lld 链接器" "$TMP/rust-r1.out" 'lld 链接器\s*:\s*enabled \(ld\.lld\)'
  fi
  assert "onboard.sh --dry-run 自动识别 Rust 项目" bash -c "bash '$ROOT/tools/onboard.sh' --dir '$RUST_PROJ' --no-secrets --dry-run | grep -q 'hub-rust.yml'"
else
  echo "  · 跳过 Rust 闭环（本机未装 cargo 或 sccache）"
fi

# ---------------------------------------------------------------- ⑧ C/C++ CMake + Ninja + CTest + sccache 闭环
sec "⑧ C/C++ 云端入口与 sccache 命中闭环（run-cpp.sh）"
if command -v cmake >/dev/null 2>&1 && command -v ninja >/dev/null 2>&1 && command -v g++ >/dev/null 2>&1 && command -v sccache >/dev/null 2>&1; then
  CPP_PROJ="$TMP/cpp-fixture"
  mkdir -p "$CPP_PROJ"
  cat >"$CPP_PROJ/CMakeLists.txt" <<'EOF'
cmake_minimum_required(VERSION 3.16)
project(hub_selftest_cpp LANGUAGES CXX)
set(CMAKE_CXX_STANDARD 17)
enable_testing()
add_library(mathlib STATIC math.cpp)
add_executable(test_math test_math.cpp)
target_link_libraries(test_math PRIVATE mathlib)
add_test(NAME math_ok COMMAND test_math)
EOF
  cat >"$CPP_PROJ/math.cpp" <<'EOF'
int mul(int a, int b) { return a * b; }
EOF
  cat >"$CPP_PROJ/test_math.cpp" <<'EOF'
int mul(int a, int b);
int main() { return mul(6, 7) == 42 ? 0 : 1; }
EOF
  CPP_SC="$TMP/sccache-cpp"
  mkdir -p "$TMP/cpp-r1" "$TMP/cpp-r2"
  ( cd "$TMP/cpp-r1" && SCCACHE_SERVER_PORT=4229 PROJECT_DIR="$CPP_PROJ" HUB_SCCACHE_LOCAL_DIR="$CPP_SC" \
    LOG="$TMP/cpp-r1.log" STATS_OUT="$TMP/cpp-r1-stats.json" \
    bash "$ROOT/tools/ci/run-cpp.sh" ) >"$TMP/cpp-r1.out" 2>&1 \
    && ok "C++ 第一次 CMake + Ninja + CTest 通过" || bad "C++ 第一次构建失败（见 $TMP/cpp-r1.log）"
  rm -rf "$CPP_PROJ/build"
  ( cd "$TMP/cpp-r2" && SCCACHE_SERVER_PORT=4229 PROJECT_DIR="$CPP_PROJ" HUB_SCCACHE_LOCAL_DIR="$CPP_SC" \
    LOG="$TMP/cpp-r2.log" STATS_OUT="$TMP/cpp-r2-stats.json" \
    GITHUB_STEP_SUMMARY="$TMP/cpp-summary.md" \
    bash "$ROOT/tools/ci/run-cpp.sh" ) >"$TMP/cpp-r2.out" 2>&1 \
    && ok "C++ 清空 build 后二次构建与 CTest 通过" || bad "C++ 二次构建失败（见 $TMP/cpp-r2.log）"
  json "$TMP/cpp-r2-stats.json" "r.result==='SUCCESSFUL' && r.cacheHits>=2" \
    && ok "C++ sccache 跨干净 build 真实命中（hits=$(node -e 'console.log(require(process.argv[1]).cacheHits)' "$TMP/cpp-r2-stats.json")）" \
    || bad "C++ sccache 未命中（$(cat "$TMP/cpp-r2-stats.json" 2>/dev/null)）"
  assert_log "C++ Step Summary 表格生成" "$TMP/cpp-summary.md" 'dev-build-hub · C/C\+\+ 构建报告'
  if command -v ld.lld >/dev/null 2>&1 || command -v lld >/dev/null 2>&1; then
    assert_log "C++ Linux 原生自动启用 lld 链接器" "$TMP/cpp-r1.out" 'lld 链接器\s*:\s*enabled \(ld\.lld\)'
  fi
  assert "onboard.sh --dry-run 自动识别 C++ 项目" bash -c "bash '$ROOT/tools/onboard.sh' --dir '$CPP_PROJ' --no-secrets --dry-run | grep -q 'hub-cpp.yml'"
  assert "onboard.sh --dry-run 绝不污染目标仓库（不创建 .github 目录）" bash -c "test ! -e '$CPP_PROJ/.github'"
else
  echo "  · 跳过 C++ 闭环（本机未装 cmake / ninja / g++ / sccache）"
fi

# ---------------------------------------------------------------- 汇总
printf '\n\033[1m自检结果：%d 通过 / %d 失败\033[0m\n' "$PASS" "$FAIL"
[[ $FAIL -eq 0 ]] || exit 1
