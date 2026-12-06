# AI Agent 实战手册：直接使用 dev-build-hub

> **前提**：Cloudflare R2 桶、预热包与 `dkjsiogu/dev-build-hub@v1` 公开枢纽**全部已经配置并线上验证通过**。
> 本手册面向直接干活的 AI Agent——只讲「怎么查状态、怎么一键触发云端任务、怎么拿回产物与截图、怎么给新项目接入」。
> 只有当用户明确要求**换新云存储账号**时，才需要翻阅 [`03-r2-setup.md`](03-r2-setup.md)。

---

## 0. 开工前 5 秒体检（必做）

不要盲猜目标项目有没有配置好，直接查本地 workflow 与远端 Secret 名称（GitHub 只返回名称，绝不暴露密文）：

```bash
# 1) 看目标仓库是否已有 dev-build-hub workflow
ls -la <目标仓库>/.github/workflows/hub-*.yml 2>/dev/null

# 2) 看目标仓库是否已有 R2 Secrets（任一套前缀即算就绪：HUB_S3_* 或 MC_HUB_S3_*）
gh secret list --repo <owner>/<repo>
```

判断规则：
- `hub-*.yml` 已存在 **且** Secret 列表里有 `HUB_S3_*` 或 `MC_HUB_S3_*` ⇒ **已完全就绪，直接跳到第 1~4 节执行任务！**
- 缺少 `hub-*.yml` ⇒ 跳到第 5 节跑 `tools/onboard.sh`。
- 看到 `gh secret list --repo dkjsiogu/dev-build-hub` 为空是**正常现象**（Secrets 始终配在消费仓库侧，经 `secrets: inherit` 传入）。

---

## 1. MC Java Mod：云端无头实机验收（释放本机 ~4 GiB 内存）

当本机内存余量不足、或多项目并行开发时，**不要硬挤本机跑软件 GL 无头客户端**，直接把当前开发分支推上去，让云端 Runner 跑完把截图和校验 JSON 传回来审图：

```bash
# 1) 推送当前开发分支（无须合到 main）
git -C <mod仓库> push -u origin <当前分支>

# 2) 触发云端无头实机验收（支持传多个场景与额外 -D 属性）
gh workflow run 'headless-verify (dev-build-hub)' \
  --repo <owner>/<repo> \
  --ref <当前分支> \
  -f scenarios='coreStudioShot' \
  -f props='arsenalgraft.coreStudioRoutes=magic' \
  -f artifact_name='magic-check-1'

# 3) 查最新 Run ID 并等待结束
RUN_ID="$(gh run list --repo <owner>/<repo> --workflow 'headless-verify (dev-build-hub)' --limit 1 --json databaseId -q '.[0].databaseId')"
gh run watch "$RUN_ID" --repo <owner>/<repo> --exit-status

# 4) 下载截图与校验 JSON 回本地目录审图
mkdir -p /tmp/headless-review
gh run download "$RUN_ID" --repo <owner>/<repo> -n magic-check-1 -D /tmp/headless-review
find /tmp/headless-review -type f
```

要点：
- `reusable-headless.yml@v1` 会自动从 R2 命中 NeoForm 预热包（`warmpack-*.tar.zst`）与原版资产包（`assets-mc<版本>.tar.zst`）；若首次遇到新 MC 版本的原版资产包，本轮结束后会自动打包回传 R2 供后续复用。
- 单次运行内每个场景会自动单独起一次客户端并严格校验 `status == PASS`、`completion == true` 且断言非空（防假绿）。
- 消费仓库若带有自动发版工作流（如 `release.yml`），请勿为跑无头验收直接往 `main` 推未经验证的代码；推到预览/功能分支配合 `--ref <分支>` 即可。

---

## 2. MC Java Mod：云端构建与预热

```bash
# 手动触发云端构建
gh workflow run 'build (dev-build-hub)' --repo <owner>/<repo> --ref <分支>

# 仅在首次引入新 MC / NeoForge / Gradle / JDK 版本组合时手动预热一次
gh workflow run 'warm-cache (dev-build-hub)' --repo <owner>/<repo> --ref main
```

检查有没有真正命中 R2 缓存：打开该次运行的 GitHub Job Summary，或查看 Artifact 中的构建统计：
- **配置缓存**显示「复用」⇒ `MC_HUB_CC_KEY` / `HUB_CC_KEY` 正常生效；
- **远程缓存命中 > 0** 且 **启动段很短** ⇒ R2 HTTP 缓存 + 预热包均已生效。

---

## 3. Rust：云端测试与满血 fat-LTO 正式发布

```bash
# 1) 普通测试 / Clippy（每次 push main / PR 也会自动跑，sccache 自动命中 R2 sccache/rust/）
gh workflow run 'rust (dev-build-hub)' --repo <owner>/<repo> --ref <分支>

# 2) 云端执行满血 fat-LTO 正式发布构建（opt-level=3, fat LTO, codegen-units=1）并上传产物
gh workflow run 'rust (dev-build-hub)' --repo <owner>/<repo> --ref <分支> -f release=true

# 3) 等待完成后下载产物
RUN_ID="$(gh run list --repo <owner>/<repo> --workflow 'rust (dev-build-hub)' --limit 1 --json databaseId -q '.[0].databaseId')"
gh run watch "$RUN_ID" --repo <owner>/<repo> --exit-status
gh run download "$RUN_ID" --repo <owner>/<repo> -D /tmp/rust-release
```

要点：
- `reusable-rust.yml@v1` 默认把 `CARGO_PROFILE_RELEASE_OPT_LEVEL=3`、`CARGO_PROFILE_RELEASE_LTO=fat`、`CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1` 注入云端发布构建，与本机 `devbox release` 性能策略完全一致，但不会吃爆本机 16 GiB 内存。
- `sccache` 跨不同 Rust 仓库共享 `sccache/rust/`，所以公共大 crate（`eframe`、`egui`、`tokio`、`serde` 等）编译过一次后其他项目也能直接命中。

---

## 4. C / C++：云端 CMake + Ninja + CTest / 嵌入式交叉编译

```bash
# 手动触发云端构建与测试（sccache 自动命中 R2 sccache/cpp/）
gh workflow run 'cpp (dev-build-hub)' --repo <owner>/<repo> --ref <分支>

# 等待并拉取日志或固件/二进制产物
RUN_ID="$(gh run list --repo <owner>/<repo> --workflow 'cpp (dev-build-hub)' --limit 1 --json databaseId -q '.[0].databaseId')"
gh run watch "$RUN_ID" --repo <owner>/<repo> --exit-status
```

要点：
- 桌面项目默认启用 `run-ctest: true`；
- 嵌入式项目（如含 STM32 / `arm-none-eabi` 的 `CMakeLists.txt`）会被 `tools/onboard.sh` 自动识别，自动填入 `apt-packages: 'gcc-arm-none-eabi libnewlib-arm-none-eabi'` 并将宿主机 `run-ctest` 设为 `false`，可在 workflow 中按需填写 `cmake-args` 与 `artifact-path`（例如 `build/*.elf`、`build/*.bin`）。

---

## 5. 给一个尚未接入的新仓库一键接入

`tools/onboard.sh` 会自动识别项目类型（MC Mod / Rust / C++），**不改目标仓库任何源码或构建脚本**：

```bash
cd /path/to/dev-build-hub

# 第一步：先 --dry-run 预览识别结果与将生成的 workflow
bash tools/onboard.sh --dir /path/to/target-repo --no-secrets --dry-run
# 如果是 MC Mod 且需要云端无头实机验收：
bash tools/onboard.sh --dir /path/to/target-mod --with-headless --no-secrets --dry-run

# 第二步：真正写入
# 情况 A：本机 dev-build-hub/.env.local 存在（或有现成凭据 .env 文件）
bash tools/onboard.sh --dir /path/to/target-repo --secrets-from /path/to/.env.local

# 情况 B：本机没有 .env.local，但目标仓库在 GitHub 上已有 HUB_S3_* / MC_HUB_S3_*
bash tools/onboard.sh --dir /path/to/target-repo --no-secrets

# 情况 C：本机没有 .env.local，且目标新仓库也没有任何 R2 Secrets
# 先用 --no-secrets 生成 workflow，再只向用户询问已有 R2 凭据文件路径或请其从其他已接入仓库复制现成 Secrets（不要让用户新建 R2 桶）。
```

> **提示**：对于已有 `release.yml` 的仓库，如果只想往 `main` 提交 CI workflow 而不触发发版，提交信息带上 `[skip release]`（先检查目标仓库的 `release.yml` 跳过规则）。

---

## 6. 常见误区清单（避坑）

| 常见误判 | 真相与正确做法 |
| --- | --- |
| 「`dev-build-hub` 仓库里查不到 Secrets，是不是还没配 R2？」 | **正常！** 本仓库是公开仓库，刻意不放 Secrets；请用 `gh secret list --repo <消费仓库>` 检查消费仓库侧。 |
| 「老仓库里叫 `MC_HUB_S3_*`，是不是要改成 `HUB_S3_*`？」 | **不需要！** 所有可复用工作流全部原生兼容 `HUB_S3_* \|\| MC_HUB_S3_*`。 |
| 「新仓库还没接 R2，请用户先注册 Cloudflare 建桶……」 | **停！** R2 桶与凭据早已建好并在线服役，只需复用现有凭据写入该新仓库的 Secrets。 |
| 「改了 `dev-build-hub` 并推到 `main`，消费仓库怎么没变化？」 | 消费仓库引用的是 `@v1` 标签；在 `dev-build-hub` 通过 `bash tools/selftest.sh` 后，需挪动并强推 `v1` 标签。 |
| 「R2 免费 10 GB 够不够三个生态一起用？」 | 够用；建议在 R2 桶的 Object Lifecycle Rules 给 `cache/` 与 `sccache/` 设 14~21 天自动过期，`pack/` 保持同名覆盖。 |
