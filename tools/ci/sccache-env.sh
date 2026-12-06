#!/usr/bin/env bash
# sccache-env.sh —— Rust / C++ 共用的 sccache + Cloudflare R2 接线、预检与命中率统计
# =====================================================================================
# 环境变量输入（兼容新 HUB_S3_* 与已有 MC_HUB_S3_* 两套 secret 名，老仓库零改动）：
#   HUB_S3_ENDPOINT / MC_HUB_S3_ENDPOINT
#   HUB_S3_BUCKET   / MC_HUB_S3_BUCKET
#   HUB_S3_KEY_ID   / MC_HUB_S3_KEY_ID
#   HUB_S3_SECRET   / MC_HUB_S3_SECRET
#   HUB_SCCACHE_PREFIX   如 sccache/rust/ 或 sccache/cpp/
#   HUB_SCCACHE_LOCAL_DIR 降级本地磁盘目录（默认 ${TMPDIR:-/tmp}/hub-sccache）

hub_sccache_setup() {
  local prefix="${1:-sccache/misc/}"
  HUB_SCCACHE_MODE="disabled"

  if ! command -v sccache >/dev/null 2>&1; then
    echo "::warning::未找到 sccache，本次不启用编译缓存"
    return 0
  fi

  local endpoint="${HUB_S3_ENDPOINT:-${MC_HUB_S3_ENDPOINT:-}}"
  local bucket="${HUB_S3_BUCKET:-${MC_HUB_S3_BUCKET:-}}"
  local key_id="${HUB_S3_KEY_ID:-${MC_HUB_S3_KEY_ID:-}}"
  local secret="${HUB_S3_SECRET:-${MC_HUB_S3_SECRET:-}}"
  local local_dir="${HUB_SCCACHE_LOCAL_DIR:-${TMPDIR:-/tmp}/hub-sccache}"

  # 先清掉可能残留的旧 server，确保新环境变量生效
  sccache --stop-server >/dev/null 2>&1 || true

  if [[ -n "$endpoint" && -n "$bucket" && -n "$key_id" && -n "$secret" ]]; then
    export SCCACHE_ENDPOINT="$endpoint"
    export SCCACHE_BUCKET="$bucket"
    export SCCACHE_REGION="${HUB_S3_REGION:-auto}"
    export SCCACHE_S3_KEY_PREFIX="$prefix"
    export AWS_ACCESS_KEY_ID="$key_id"
    export AWS_SECRET_ACCESS_KEY="$secret"
    unset SCCACHE_DIR

    if sccache --start-server </dev/null >/dev/null 2>&1; then
      sccache --zero-stats >/dev/null 2>&1 || true
      HUB_SCCACHE_MODE="r2"
      echo "[dev-build-hub] sccache 已直连 R2：bucket=${bucket} prefix=${prefix}"
      return 0
    fi
    echo "::warning::sccache 直连 R2 预检失败（请检查 R2 凭证权限：需 Object Read & Write），已自动降级为本地磁盘 sccache"
    unset SCCACHE_ENDPOINT SCCACHE_BUCKET SCCACHE_REGION SCCACHE_S3_KEY_PREFIX AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY
  else
    echo "[dev-build-hub] 未配置 R2 凭证 ⇒ 使用本地磁盘 sccache（${local_dir}）"
  fi

  mkdir -p "$local_dir"
  export SCCACHE_DIR="$local_dir"
  export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-4G}"
  if sccache --start-server </dev/null >/dev/null 2>&1; then
    sccache --zero-stats >/dev/null 2>&1 || true
    HUB_SCCACHE_MODE="local"
  else
    echo "::warning::本地 sccache 启动失败，本次禁用编译缓存"
    HUB_SCCACHE_MODE="disabled"
  fi
}

hub_sccache_report() {
  local lang="$1"
  local wall="$2"
  local rc="$3"
  local stats_out="$4"
  local raw_json="{}"

  if [[ "${HUB_SCCACHE_MODE:-disabled}" != "disabled" ]] && command -v sccache >/dev/null 2>&1; then
    raw_json="$(sccache --show-stats --stats-format=json 2>/dev/null || echo '{}')"
    sccache --show-stats 2>/dev/null || true
    sccache --stop-server >/dev/null 2>&1 || true
  fi

  python3 - "$lang" "$wall" "$rc" "${HUB_SCCACHE_MODE:-disabled}" "$stats_out" "$raw_json" "${GITHUB_OUTPUT:-}" "${GITHUB_STEP_SUMMARY:-}" <<'PY'
import json, sys

lang, wall, rc, mode, stats_out, raw_json, gh_out, gh_sum = sys.argv[1:9]
wall, rc = int(wall), int(rc)
try:
    raw = json.loads(raw_json)
except Exception:
    raw = {}

s = raw.get("stats") or {}
def sum_counts(val):
    if isinstance(val, int):
        return val
    if isinstance(val, dict):
        if "counts" in val and isinstance(val["counts"], dict):
            return sum(int(v) for v in val["counts"].values() if isinstance(v, (int, float)))
        return sum(int(v) for v in val.values() if isinstance(v, (int, float)))
    return 0

hits = sum_counts(s.get("cache_hits", 0))
misses = sum_counts(s.get("cache_misses", 0))
reqs = int(s.get("compile_requests", hits + misses) or 0)
denom = hits + misses
hit_rate = round((hits * 100.0 / denom), 1) if denom > 0 else 0.0
result = "SUCCESSFUL" if rc == 0 else "FAILED"

out = {
    "lang": lang,
    "result": result,
    "wallSeconds": wall,
    "sccacheMode": mode,
    "compileRequests": reqs,
    "cacheHits": hits,
    "cacheMisses": misses,
    "cacheHitRatePct": hit_rate,
}
with open(stats_out, "w", encoding="utf-8") as f:
    json.dump(out, f, ensure_ascii=False, indent=2)

print(f"\n=== dev-build-hub ({lang}) 汇总：{result} | 墙钟 {wall}s | sccache={mode} | 命中 {hits}/{denom} ({hit_rate}%) ===")

if gh_out:
    with open(gh_out, "a", encoding="utf-8") as f:
        f.write(f"result={result}\n")
        f.write(f"wall-seconds={wall}\n")
        f.write(f"cache-hit-rate={hit_rate}\n")
        f.write(f"cache-hits={hits}\n")
        f.write(f"cache-misses={misses}\n")

if gh_sum:
    badge = "✅ SUCCESSFUL" if rc == 0 else "❌ FAILED"
    md = [
        f"## ⚡ dev-build-hub · {lang} 构建报告（{badge}）",
        "",
        "| 指标 | 数值 |",
        "| --- | --- |",
        f"| 结果 | {badge} |",
        f"| 墙钟耗时 | `{wall}s` |",
        f"| sccache 后端 | `{mode}` |",
        f"| 编译命中 / 未命中 | `{hits}` / `{misses}`（命中率 **`{hit_rate}%`**） |",
        "",
    ]
    with open(gh_sum, "a", encoding="utf-8") as f:
        f.write("\n".join(md) + "\n")
PY
}
