#!/usr/bin/env bash
# run-headless.sh —— 云端无头实机验收唯一入口（Xvfb + Mesa 软件 GL + 严格 JSON 判据 + 截图汇总）
# =====================================================================================
# 为什么不直接调仓库本机的 run-client-headless.sh：
#   本机脚本依赖 systemd-run --user --scope 防 16 GiB 桌面死机，而 GitHub 托管 Runner
#   没有 systemd 用户会话总线，但独享整台 16 GiB（公开仓库）云主机。
#   本脚本在云端 Runner 内提供等价的 Xvfb + LIBGL_ALWAYS_SOFTWARE=1 + 超时保护 +
#   单场景单客户端隔离 + 严格 JSON 判据 + Markdown Step Summary。
#
# 环境变量：
#   PROJECT_DIR              被测项目目录（默认 project）
#   GRADLE_TASK              客户端任务（默认 runClient）
#   SCENARIOS                场景列表，空格或逗号分隔（如 "coreStudioShot" 或 "conquestShot,terminalShot"）
#                            留空则按 EXTRA_ARGS / PROPS 跑一次通用无头启动
#   SCENARIO_PROP_PREFIX     场景属性前缀（默认 arsenalgraft；设空则不自动拼 -D<prefix>.<场景>=true）
#   ONE_CLIENT_PER_SCENARIO  true（默认）= 每个场景单独起一次客户端防互相干扰；false = 合并同一次启动
#   WORLD                    可选存档名（仅非空且存在前缀时传 -D<prefix>.quickPlaySingleplayer=<WORLD>）
#   GUI_SCALE                可选 GUI 缩放（如 2）
#   PROPS                    额外 -D 属性，每行一条 key=value（空行和 # 注释忽略）
#   GRADLE_JVMARGS           可选覆写 org.gradle.jvmargs
#   EXTRA_ARGS               额外 Gradle 参数
#   SCREEN_SPEC              虚拟屏幕规格（默认 1600x900x24）
#   TIMEOUT_SECONDS          单次客户端超时秒数（默认 900）
#   LP_NUM_THREADS           llvmpipe 渲染线程数（默认 4）
#   HEAP_PERCENT             JVM MaxRAMPercentage（默认 38）
#   VERIFY_VALIDATION        auto（默认：有 SCENARIOS 且有前缀则校验 run/validation/<场景>.json）| true | false
#   VALIDATION_DIR           结果 JSON 目录（相对 PROJECT_DIR，默认 run/validation）
#   SCREENSHOT_DIR           截图目录（相对 PROJECT_DIR，默认 run/screenshots）
#   LOG_DIR                  日志输出目录（默认 $PWD/hub-headless-logs）
#   SUMMARY_OUT              结构化汇总 JSON 落盘路径（默认 $PWD/hub-headless-summary.json）
#   HEADLESS_CMD_OVERRIDE    仅自检用：替代实际 xvfb-run ./gradlew 的命令
set -uo pipefail

PROJECT_DIR="${PROJECT_DIR:-project}"
GRADLE_TASK="${GRADLE_TASK:-runClient}"
SCENARIOS_RAW="${SCENARIOS:-}"
SCENARIO_PROP_PREFIX="${SCENARIO_PROP_PREFIX-arsenalgraft}"
ONE_CLIENT_PER_SCENARIO="${ONE_CLIENT_PER_SCENARIO:-true}"
WORLD="${WORLD:-}"
GUI_SCALE="${GUI_SCALE:-}"
PROPS_RAW="${PROPS:-}"
GRADLE_JVMARGS="${GRADLE_JVMARGS:-}"
EXTRA_ARGS="${EXTRA_ARGS:-}"
SCREEN_SPEC="${SCREEN_SPEC:-1600x900x24}"
TIMEOUT_SECONDS="${TIMEOUT_SECONDS:-900}"
LP_NUM_THREADS="${LP_NUM_THREADS:-4}"
HEAP_PERCENT="${HEAP_PERCENT:-38}"
VERIFY_VALIDATION="${VERIFY_VALIDATION:-auto}"
VALIDATION_DIR="${VALIDATION_DIR:-run/validation}"
SCREENSHOT_DIR="${SCREENSHOT_DIR:-run/screenshots}"
LOG_DIR="${LOG_DIR:-$PWD/hub-headless-logs}"
SUMMARY_OUT="${SUMMARY_OUT:-$PWD/hub-headless-summary.json}"
HEADLESS_CMD_OVERRIDE="${HEADLESS_CMD_OVERRIDE:-}"

say() { printf '\033[36m[mc-build-hub:headless]\033[0m %s\n' "$*"; }

[[ -d "$PROJECT_DIR" ]] || { echo "::error::项目目录不存在：$PROJECT_DIR"; exit 2; }
if [[ -z "$HEADLESS_CMD_OVERRIDE" ]]; then
  [[ -x "$PROJECT_DIR/gradlew" ]] || { echo "::error::$PROJECT_DIR 下没有可执行的 gradlew"; exit 2; }
  command -v xvfb-run >/dev/null 2>&1 || { echo "::error::缺少 xvfb-run，请先安装 xvfb"; exit 2; }
fi

mkdir -p "$LOG_DIR" "$PROJECT_DIR/$VALIDATION_DIR" "$PROJECT_DIR/$SCREENSHOT_DIR"

# 解析场景列表（支持空格、逗号、换行；带尾换行避免 read 漏掉最后一项）
SCENARIO_LIST=()
if [[ -n "$SCENARIOS_RAW" ]]; then
  while IFS= read -r token || [[ -n "$token" ]]; do
    token="$(printf '%s' "$token" | tr -d '[:space:]')"
    [[ -n "$token" ]] && SCENARIO_LIST+=("$token")
  done < <(printf '%s\n' "$SCENARIOS_RAW" | tr ', ' '\n')
fi

# 解析多行额外 -D 属性
EXTRA_PROPS=()
if [[ -n "$PROPS_RAW" ]]; then
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="$(printf '%s' "$line" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')"
    [[ -z "$line" || "$line" == \#* ]] && continue
    [[ "$line" == -D* ]] && EXTRA_PROPS+=("$line") || EXTRA_PROPS+=("-D$line")
  done <<< "$PROPS_RAW"
fi

# 判定是否校验 run/validation/<场景>.json
DO_VERIFY=0
case "${VERIFY_VALIDATION,,}" in
  true|1|yes) DO_VERIFY=1 ;;
  false|0|no) DO_VERIFY=0 ;;
  *) [[ ${#SCENARIO_LIST[@]} -gt 0 ]] && DO_VERIFY=1 || DO_VERIFY=0 ;;
esac

# 构造待执行的批次元组：默认单场景单客户端（避免多场景相互干扰）
BATCHES=()
if [[ ${#SCENARIO_LIST[@]} -eq 0 ]]; then
  BATCHES+=("__generic__")
elif [[ "${ONE_CLIENT_PER_SCENARIO,,}" == "false" ]]; then
  BATCHES+=("$(IFS=,; echo "${SCENARIO_LIST[*]}")")
else
  for s in "${SCENARIO_LIST[@]}"; do
    BATCHES+=("$s")
  done
fi

echo "::group::mc-build-hub 云端无头验收配置"
echo "  项目         : $PROJECT_DIR"
echo "  任务         : $GRADLE_TASK"
echo "  场景批次     : ${BATCHES[*]}"
echo "  属性前缀     : ${SCENARIO_PROP_PREFIX:-（无）}"
echo "  存档         : ${WORLD:-（不指定：由场景新建世界）}"
echo "  虚拟屏幕     : $SCREEN_SPEC（LP_NUM_THREADS=$LP_NUM_THREADS）"
echo "  超时         : ${TIMEOUT_SECONDS}s"
echo "  结果校验     : $DO_VERIFY（$VALIDATION_DIR）"
echo "::endgroup::"

# 若显式指定了 WORLD 但本地/检出中不存在，提前提醒（但不阻断，部分场景允许新建）
if [[ -n "$WORLD" && ! -d "$PROJECT_DIR/run/saves/$WORLD" ]]; then
  echo "::warning::指定了 WORLD=$WORLD，但 $PROJECT_DIR/run/saves/$WORLD 不存在；若场景支持自动建图，建议留空 WORLD。"
fi

run_single_batch() {
  local batch_label="$1"
  shift
  local batch_scenarios=("$@")
  local log_file="$LOG_DIR/headless-${batch_label}.log"

  # 清理本批旧 JSON，防陈旧 PASS
  for s in "${batch_scenarios[@]}"; do
    [[ "$s" == "__generic__" ]] || rm -f "$PROJECT_DIR/$VALIDATION_DIR/$s.json"
  done

  local args=()
  if [[ -n "$SCENARIO_PROP_PREFIX" ]]; then
    [[ -n "$WORLD" ]] && args+=("-D${SCENARIO_PROP_PREFIX}.quickPlaySingleplayer=$WORLD")
    [[ -n "$GUI_SCALE" ]] && args+=("-D${SCENARIO_PROP_PREFIX}.validationGuiScale=$GUI_SCALE")
    for s in "${batch_scenarios[@]}"; do
      [[ "$s" == "__generic__" ]] || args+=("-D${SCENARIO_PROP_PREFIX}.${s}=true")
    done
  fi
  if [[ ${#EXTRA_PROPS[@]} -gt 0 ]]; then
    args+=("${EXTRA_PROPS[@]}")
  fi
  if [[ -n "$GRADLE_JVMARGS" ]]; then
    args+=("-Dorg.gradle.jvmargs=$GRADLE_JVMARGS")
  fi
  if [[ -n "$EXTRA_ARGS" ]]; then
    # shellcheck disable=SC2206
    args+=($EXTRA_ARGS)
  fi

  verdict_count() {
    local n=0 s
    for s in "${batch_scenarios[@]}"; do
      [[ "$s" != "__generic__" && -f "$PROJECT_DIR/$VALIDATION_DIR/$s.json" ]] && n=$((n + 1))
    done
    echo "$n"
  }

  exec_once() {
    if [[ -n "$HEADLESS_CMD_OVERRIDE" ]]; then
      (
        cd "$PROJECT_DIR"
        HEADLESS_BATCH="$batch_label" HEADLESS_SCENARIOS="${batch_scenarios[*]}" \
        HEADLESS_ARGS="${args[*]}" bash -c "$HEADLESS_CMD_OVERRIDE"
      ) </dev/null >>"$log_file" 2>&1
      return $?
    fi
    (
      cd "$PROJECT_DIR"
      export LIBGL_ALWAYS_SOFTWARE=1
      export LP_NUM_THREADS="$LP_NUM_THREADS"
      export JAVA_TOOL_OPTIONS="${JAVA_TOOL_OPTIONS:-} -XX:MaxRAMPercentage=${HEAP_PERCENT}"
      unset DISPLAY WAYLAND_DISPLAY
      timeout --kill-after=30 "$TIMEOUT_SECONDS" \
        xvfb-run -a --server-args="-screen 0 ${SCREEN_SPEC} +extension GLX -nolisten tcp" \
        ./gradlew "$GRADLE_TASK" "${args[@]}" --console=plain --no-configuration-cache
    ) </dev/null >>"$log_file" 2>&1
    return $?
  }

  : >"$log_file"
  say "开始执行批次 [$batch_label] → 日志 $log_file"
  local t0 t1 rc attempt=1
  t0=$(date +%s)
  exec_once
  rc=$?
  # 仅在未产生任何判定 JSON 且命中 Mojang 会话服务器网络抖动时重试一次；有 JSON 则绝不重跑
  if [[ $rc -ne 0 && "$(verdict_count)" -eq 0 ]] && grep -qa 'sessionserver.mojang.com' "$log_file"; then
    say "批次 [$batch_label] 首次未产判定且命中 Mojang 会话超时，重试一次"
    attempt=2
    exec_once
    rc=$?
  fi
  t1=$(date +%s)
  LAST_RC=$rc
  LAST_SECS=$((t1 - t0))
  LAST_ATTEMPT=$attempt
  LAST_LOG="$log_file"
  say "批次 [$batch_label] 结束：rc=$rc 耗时=${LAST_SECS}s 尝试=${attempt}"
  if [[ $rc -ne 0 ]]; then
    echo "── 批次 [$batch_label] 日志尾部（最后 30 行）──"
    tail -30 "$log_file" || true
  fi
}

t_all_start=$(date +%s)
RESULTS_FILE="$(mktemp)"
trap 'rm -f "$RESULTS_FILE"' EXIT

for batch in "${BATCHES[@]}"; do
  if [[ "$batch" == "__generic__" ]]; then
    run_single_batch "generic" "__generic__"
    st="PASS"
    detail="rc=$LAST_RC"
    [[ $LAST_RC -ne 0 ]] && st="FAIL"
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "generic" "$st" "0/0" "$LAST_SECS" "$LAST_RC" "$detail" >>"$RESULTS_FILE"
    continue
  fi

  IFS=',' read -r -a b_scenarios <<< "$batch"
  label="${batch//,/_}"
  run_single_batch "$label" "${b_scenarios[@]}"

  for s in "${b_scenarios[@]}"; do
    jfile="$PROJECT_DIR/$VALIDATION_DIR/$s.json"
    if [[ $DO_VERIFY -eq 0 ]]; then
      st="PASS"; [[ $LAST_RC -ne 0 ]] && st="FAIL"
      printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$s" "$st" "-" "$LAST_SECS" "$LAST_RC" "未校验JSON(rc=$LAST_RC)" >>"$RESULTS_FILE"
      continue
    fi
    if [[ ! -f "$jfile" ]]; then
      reason="缺少结果文件 $VALIDATION_DIR/$s.json (rc=$LAST_RC)"
      [[ $LAST_RC -eq 124 || $LAST_RC -eq 137 ]] && reason="超时 ${TIMEOUT_SECONDS}s 被强杀"
      printf '%s\tFAIL\t0/0\t%s\t%s\t%s\n' "$s" "$LAST_SECS" "$LAST_RC" "$reason" >>"$RESULTS_FILE"
      continue
    fi
    # 严格复刻本机 run-client-headless.sh 判据：status=PASS && completion=true && 无失败断言 && 非空豁免
    verdict_line="$(python3 - "$jfile" <<'PY'
import json, sys
try:
    d = json.load(open(sys.argv[1], encoding="utf-8"))
except Exception as e:
    print(f"FAIL\t0/0\tJSON 解析失败: {e}")
    sys.exit(0)
checks = d.get("checks") or []
bad = [c for c in checks if not c.get("passed")]
waiver = d.get("checksWaiver")
vacuous = (not checks) and (waiver is None or str(waiver).strip() == "")
ok = (d.get("status") == "PASS") and (d.get("completion") is True) and (not bad) and (not vacuous)
ratio = f"{len(checks) - len(bad)}/{len(checks)}"
details = []
if d.get("status") != "PASS":
    details.append(f"status={d.get('status')}")
if d.get("completion") is not True:
    details.append(f"completion={d.get('completion')}")
if vacuous:
    details.append("空断言且无 checksWaiver")
for c in bad[:3]:
    details.append(f"{c.get('name')}: {c.get('detail')}")
summary = "; ".join(details) if details else str(d.get("summary") or "OK")
summary = summary.replace("\t", " ").replace("\n", " ")[:240]
print(f"{'PASS' if ok else 'FAIL'}\t{ratio}\t{summary}")
PY
)"
    v_status="$(printf '%s' "$verdict_line" | cut -f1)"
    v_ratio="$(printf '%s' "$verdict_line" | cut -f2)"
    v_detail="$(printf '%s' "$verdict_line" | cut -f3-)"
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$s" "$v_status" "$v_ratio" "$LAST_SECS" "$LAST_RC" "$v_detail" >>"$RESULTS_FILE"
  done
done

t_all_end=$(date +%s)
WALL_ALL=$((t_all_end - t_all_start))
SHOT_COUNT="$(find "$PROJECT_DIR/$SCREENSHOT_DIR" -type f -name '*.png' 2>/dev/null | wc -l | tr -d '[:space:]')"

# 生成结构化汇总 JSON + 终端打印 + GitHub Step Summary
python3 - "$RESULTS_FILE" "$SUMMARY_OUT" "$WALL_ALL" "$SHOT_COUNT" "${GITHUB_OUTPUT:-}" "${GITHUB_STEP_SUMMARY:-}" <<'PY'
import json, sys

results_file, summary_out, wall_all, shot_count, gh_out, gh_sum = sys.argv[1:7]
wall_all = int(wall_all)
shot_count = int(shot_count)
rows = []
with open(results_file, encoding="utf-8") as f:
    for line in f:
        parts = line.rstrip("\n").split("\t", 5)
        if len(parts) < 6:
            continue
        rows.append({
            "scenario": parts[0],
            "status": parts[1],
            "checks": parts[2],
            "seconds": int(parts[3]),
            "gradleRc": int(parts[4]),
            "detail": parts[5],
        })

passed = sum(1 for r in rows if r["status"] == "PASS")
failed = sum(1 for r in rows if r["status"] != "PASS")
overall = "PASS" if failed == 0 and len(rows) > 0 else "FAIL"

summary = {
    "result": overall,
    "passed": passed,
    "failed": failed,
    "wallSeconds": wall_all,
    "screenshots": shot_count,
    "scenarios": rows,
}
with open(summary_out, "w", encoding="utf-8") as f:
    json.dump(summary, f, ensure_ascii=False, indent=2)

print(f"\n=== mc-build-hub 云端无头验收汇总：{overall}（通过 {passed} / 失败 {failed} / 截图 {shot_count} 张 / 总耗时 {wall_all}s）===")
for r in rows:
    icon = "✓" if r["status"] == "PASS" else "✗"
    print(f"  {icon} {r['scenario']}: {r['status']} checks={r['checks']} time={r['seconds']}s — {r['detail']}")

if gh_out:
    with open(gh_out, "a", encoding="utf-8") as f:
        f.write(f"result={overall}\n")
        f.write(f"passed-count={passed}\n")
        f.write(f"failed-count={failed}\n")
        f.write(f"screenshot-count={shot_count}\n")
        f.write(f"wall-seconds={wall_all}\n")

if gh_sum:
    md = [
        f"## 🖥️ mc-build-hub 云端无头验收报告（{overall}）",
        "",
        f"- **结果**：通过 `{passed}` / 失败 `{failed}`｜**截图**：`{shot_count}` 张｜**总耗时**：`{wall_all}s`",
        "",
        "| 场景 | 状态 | 断言 | 耗时 | 说明 |",
        "| --- | --- | --- | --- | --- |",
    ]
    for r in rows:
        badge = "✅ PASS" if r["status"] == "PASS" else "❌ FAIL"
        safe_detail = r["detail"].replace("|", "\\|")
        md.append(f"| `{r['scenario']}` | {badge} | `{r['checks']}` | `{r['seconds']}s` | {safe_detail} |")
    md.append("")
    with open(gh_sum, "a", encoding="utf-8") as f:
        f.write("\n".join(md) + "\n")

sys.exit(0 if overall == "PASS" else 1)
PY
