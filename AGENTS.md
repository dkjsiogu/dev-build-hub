# AGENTS.md —— 给下一位 AI Agent 的直用提示

> **停！本枢纽的基础设施已经全部配置并在线验证完毕，请直接使用，不要重新搭建，也不要让用户从头配置 Cloudflare R2。**
>
> 完整命令速查与排错见 [`docs/07-agent-guide.md`](docs/07-agent-guide.md)。

---

## 1. 当前已就绪的既定事实（勿重复折腾）

1. **云端公开枢纽已上线**：`dkjsiogu/dev-build-hub` 为 **PUBLIC** 仓库，`@v1` 标签指向最新三栖稳定版，任何公开或私有仓库均可零 PAT 直接调用 `reusable-*.yml@v1`。
2. **Cloudflare R2 桶与缓存已在线跑通**：
   - 三大生态共用同一个免费 R2 桶（免出网费）：MC Mod 占 `cache/` 与 `pack/`、Rust 占 `sccache/rust/`、C/C++ 占 `sccache/cpp/`。
   - MC `1.21.1 / NeoForge 21.1.233 / Gradle 9.2.0 / JDK 21` 的预热包（指纹 `604055c0ffd4`）与原版资产包（`assets-mc1.21.1.tar.zst`）**已在 R2 就位**，同工具链项目接入即温启动。
3. **本仓库本身没有 Secrets 是正常设计**：
   - `gh secret list --repo dkjsiogu/dev-build-hub` 返回空是**刻意为之**（公开仓库禁止存放私密凭据）。
   - 真正的 R2 Secrets 存放在**各个消费仓库**的 GitHub Actions Secrets 中，通过 `secrets: inherit` 传入。
4. **新旧 Secret 命名完全兼容**：
   - 所有 5 个可复用工作流均同时接受 `HUB_S3_*` 与历史命名 `MC_HUB_S3_*`。
   - **不要**要求用户把已配好 `MC_HUB_*` 的老仓库重命名为 `HUB_*`。
5. **三栖端到端自检与安全门禁已全绿**：MC Java Mod（构建 + 预热 + 无头实机判据）、Rust（`sccache` + `lld` + fat-LTO）、C/C++（CMake + Ninja + CTest + `sccache` + `lld`），外加第三方 Action 40 位 Commit SHA 锁定与 `run:` 零 `${{ ... }}` 拼接门禁，已在本地与 `ubuntu-latest` 云端自检 **48/48 全绿**。

---

## 2. 动手前先查两步，不要一上来问用户要配置

当你在某个**消费仓库**（MC Mod / Rust / C++）里想卸载重构建或无头实机验收时，先执行只读探测：

```bash
ls -la <目标仓库>/.github/workflows/hub-*.yml 2>/dev/null
gh secret list --repo <owner>/<repo>
```

根据探测结果直接分支：

| 探测结果 | 你该怎么做 | 禁止做的事 |
| --- | --- | --- |
| **① 已有 `hub-*.yml` 且已有 `HUB_S3_*` 或 `MC_HUB_S3_*`** | **直接用！** 用 `gh workflow run` 触发云端任务、`gh run watch` 等待、`gh run download` 拉回截图或产物（命令见 [`docs/07-agent-guide.md`](docs/07-agent-guide.md)）。 | 不要再跑 `onboard.sh`、不要向用户要 R2 凭据、不要建议改写 workflow。 |
| **② 没有 `hub-*.yml`，但已有 `HUB_S3_*` / `MC_HUB_S3_*`** | 运行 `tools/onboard.sh --dir <目标仓库> [--with-headless] --no-secrets --dry-run` 确认后去掉 `--dry-run` 生成 workflow 并提交推送即可。 | 不要重置或覆盖已存在的 Secrets。 |
| **③ 新仓库：既没有 `hub-*.yml` 也没有 R2 Secrets** | 先检查本机 `dev-build-hub/.env.local` 是否存在；存在则直接跑 `tools/onboard.sh --dir <目标仓库> [--with-headless]` 一步到位；若不存在，先加 `--no-secrets` 生成 workflow，再只向用户询问**已有 R2 凭据 `.env` 文件路径**或请用户把现成 R2 Secrets 复制到该新仓库。 | **绝对不要**指导用户去注册 Cloudflare、新建 R2 桶、部署 Worker 或生成新架构——桶早就建好了。 |

---

## 3. 五个现成的可复用工作流入口（`@v1`）

| 任务 | 可复用入口 | 典型场景 |
| --- | --- | --- |
| MC Mod 构建 | `dkjsiogu/dev-build-hub/.github/workflows/reusable-build.yml@v1` | 全量 `assemble` / `build` + R2 远程构建缓存 + 预热包 |
| MC Mod 预热 | `dkjsiogu/dev-build-hub/.github/workflows/reusable-warm-cache.yml@v1` | 新 MC/NeoForge 版本首次制作预热包 |
| MC 无头实机验收 | `dkjsiogu/dev-build-hub/.github/workflows/reusable-headless.yml@v1` | 把 ~4 GiB Xvfb + Mesa 软件 GL 棚拍/AutoShot 卸载到云端，拉回截图与校验 JSON |
| Rust 构建 / 发布 | `dkjsiogu/dev-build-hub/.github/workflows/reusable-rust.yml@v1` | `cargo test` / `clippy` / 满血 `fat LTO` release / 交叉编译（`sccache` 直连 R2） |
| C / C++ 构建 / 测试 | `dkjsiogu/dev-build-hub/.github/workflows/reusable-cpp.yml@v1` | CMake + Ninja + CTest / STM32 `arm-none-eabi` 等交叉编译（`sccache` 直连 R2） |

---

## 4. 修改本仓库时的硬约束

1. **公开仓库防泄露红线**：`dkjsiogu/dev-build-hub` 是公开仓库，**严禁**提交 `.env*`、R2 Key/Secret、Cloudflare Account ID、PAT、以及任何私有消费仓库的日志或截图。
2. **改完必跑自检**：修改任何脚本或 workflow 后，必须执行 `bash tools/selftest.sh` 并确认全绿（0 失败；含第三方 Action SHA 锁定与 `run:` 零拼接静态检查）再提交。
3. **生效到消费仓库需挪 `@v1` 标签**：所有消费方默认锁定 `@v1`，推送 `main` 后需同步更新带注释标签 `v1`（`git tag -af v1 -m "..." && git push origin refs/tags/v1 --force`）才能立即对消费方生效。
4. **本地与云端分工**：轻量增量检查/小单测走本机隔离环境（`devbox`）；吃内存/吃 CPU 的全量构建、fat-LTO 链接、无头实机软件 GL 棚拍一律优先卸载到云端 Runner。
