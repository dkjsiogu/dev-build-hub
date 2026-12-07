# dev-build-hub —— 个人多语言云端算力与 R2 缓存枢纽（MC Java Mod · Rust · C/C++）

> **🤖 AI Agent 请先读 [`AGENTS.md`](AGENTS.md) 与 [`docs/07-agent-guide.md`](docs/07-agent-guide.md)**：本枢纽的公开仓库 `@v1`、Cloudflare R2 桶与预热包均**已配置并在线验证完毕**，请先检查目标消费仓库的 `hub-*.yml` 与 Secrets 后直接调用，**不要重复搭建或要求用户从头配置 R2**。

> **一句话**：让本机 16 GiB 内存专心跑 AI Agent 与轻量增量迭代，把最吃内存/耗时的全量编译、
> Rust fat-LTO 正式发布、C/C++ 交叉编译与 Minecraft 无头软件 GL 实机验收统统卸载到云端 Runner，
> **全部三类项目共用同一个免费 Cloudflare R2 桶（免出网费）**，接入项目零源码改动。

```
   MC Mod / Rust / C++ 仓库 ──uses: dkjsiogu/dev-build-hub/.github/workflows/reusable-*.yml@v1──┐
                                                                                                │
   ┌────────────────────────────────────────────────────────────────────────────────────────────┘
   ▼
┌────────────────────────────┐   MC Java Mod : Gradle L1 + R2 HTTP 缓存 + NeoForm/原版资产预热包 + 云端无头棚拍
│  dkjsiogu/dev-build-hub    │   Rust        : sccache 直连 R2 (sccache/rust/) + fat-LTO 发布产物
│  公开可复用黑盒子 = 本仓库  │   C / C++     : sccache 直连 R2 (sccache/cpp/)  + CMake/Ninja/CTest/交叉编译
└────────────────────────────┘
```

---

## 为什么需要它（问题不是"缓存没开"，而是"缓存跨不了仓库"）

托管 Runner 的硬约束是：**没有常驻 daemon，缓存也不会自己变热**。更关键的是三个常被忽略的事实：

1. **GitHub Actions 的缓存是按仓库隔离的** —— 仓库 A 的 `~/.gradle`，仓库 B 一个字节也拿不到。
   所以"集中缓存枢纽"必须有一个**仓库之外的中立存储**（本方案用 Cloudflare R2）。
2. **Gradle 9 起，配置缓存问题 = 构建失败**；而且配置缓存条目住在**项目目录**里，
   默认**不会**被 `setup-gradle` 带上 Runner —— 除非你给它一个 `cache-encryption-key`。
3. **`jar` / `processResources` 默认根本不进构建缓存**（Gradle 用 `@DisableCachingByDefault`
   标了"Not worth caching"），所以"命中率 80%"这类说法在打包阶段是不成立的。

这三条（以及另外 8 条）连同实测证据都写在 **[docs/02-hard-facts.md](docs/02-hard-facts.md)**。
本仓库的形态完全由它们决定：**能用内置能力就不用插件，能在 workflow 侧解决就不动项目配置。**

---

## 30 秒接入

**推荐：一条命令**（自动识别 **MC Mod / Rust / C++** → 生成对应 workflow → 配 R2 secret）：

```bash
tools/onboard.sh --dir /path/to/your-repo                  # 自动识别 MC / Rust / C++
tools/onboard.sh --dir /path/to/your-mod --with-headless   # MC 顺带接入云端无头实机验收
```

### 三大生态共用同一个 Cloudflare R2 桶（永久免费 10 GB / 免出网费）

| 生态 | 复用工作流 | R2 桶内前缀 | 卸载掉的本机痛点 |
| --- | --- | --- | --- |
| **Java · MC Mod** | `reusable-build.yml` / `reusable-warm-cache.yml` / `reusable-headless.yml` | `cache/` + `pack/` | NeoForm 反混淆（281s→28s）、800MB 原版资产、~4 GiB 无头软件 GL 棚拍 |
| **Rust** | `reusable-rust.yml` | `sccache/rust/` | 跨仓库共享所有公共 crate 编译产物 + 满血 `fat LTO` release 云端链接 |
| **C / C++** | `reusable-cpp.yml` | `sccache/cpp/` | CMake + Ninja + CTest + sccache 远程缓存，支持桌面与 STM32 嵌入式交叉编译 |

> **R2 免费防爆建议**：在 Cloudflare R2 桶控制台加一条 Object Lifecycle Rule——前缀 `cache/` 与 `sccache/` 设 **14～21 天自动过期**，`pack/` 同名覆盖无需短过期，长期稳在 5～8 GB（永久免费 10 GB 以内）。

本仓库是**公开**仓库，所以消费方可以**零凭证**直接调它的 reusable workflow
（公开仓库的 reusable workflow 可被任何仓库调用，含私有仓库 ✓）。
**mod 项目本身零改动**：不改 `build.gradle` / `settings.gradle` / `gradle.properties`。
手工等价流程（想自己控节奏时）见 [docs/05-onboarding.md](docs/05-onboarding.md)。

```bash
# 1) 配 secret（仓库 Settings → Secrets and variables → Actions）
#    方案 A（推荐，不需要 Workers 权限）：给 R2 密钥，工作流在作业内起代理直连
MC_HUB_S3_ENDPOINT  = https://<account>.r2.cloudflarestorage.com
MC_HUB_S3_BUCKET    = <你的R2桶名>
MC_HUB_S3_KEY_ID    = <R2 Access Key ID>
MC_HUB_S3_SECRET    = <R2 Secret Access Key>
MC_HUB_CACHE_USER   = hub
MC_HUB_CACHE_PASS   = <与 hub 侧一致>
MC_HUB_CC_KEY       = $(openssl rand -base64 16)     # 配置缓存跨 Runner 复用的开关
#    方案 B：只给一个现成的缓存端点（Cloudflare Worker / 自托管节点）也行
# MC_HUB_CACHE_URL  = https://<worker>.workers.dev/cache/

# 2) 拷两个 workflow（或用 tools/onboard.sh 自动生成）
cp examples/consumer/.github/workflows/{build,warm-cache}.yml <你的仓库>/.github/workflows/

# 3) 先跑一次预热（把 NeoForm 产物喂进 R2），再正常 push
gh workflow run warm-cache.yml && gh workflow run build.yml
```

> 想把黑盒子保持私有？那就走 [`examples/consumer-private-hub/`](examples/consumer-private-hub/)：
> 自己检出黑盒子（用 PAT）再跑它的脚本。**为什么必须多这一步**：
> GitHub 不允许一个私有仓库调用另一个私有仓库的 reusable workflow —— 实测运行 0 秒失败、jobs 数 0，
> 而同仓库调用 8 秒成功（对照实验见 [docs/06-github-notes.md](docs/06-github-notes.md) G1）。


细化的接入顺序与排错清单见 **[docs/05-onboarding.md](docs/05-onboarding.md)**。

---

## 它到底做了什么

| 层 | 内容 | 谁负责 | 跨仓库？ |
|---|---|---|---|
| **L1 依赖层** | 依赖 jar、Gradle 发行版、transforms、build-logic | `gradle/actions/setup-gradle`（`cache-provider: basic`，MIT） | ❌ 同仓库 |
| **L2 任务输出层** | `compileJava`、NeoForm 各阶段… 的产物 | `gradle/mc-build-hub.init.gradle` + R2（Worker 或作业内直连代理） | ✅ |
| **L3 分析产物层** | NeoForm 反混淆/重编译产物、依赖、发行版（实测 540MB 压缩包） | `tools/warmpack.sh`（`warmpack-<指纹>.tar.zst`） | ✅ |
| **L3b 原版资产层** | 原版静态游戏资产（材质/音效/语言，约 800MB，与代码包分离） | `tools/warmpack.sh pack-assets`（`assets-mc<版本>.tar.zst`） | ✅ |
| **L4 云端无头实机** | Xvfb + Mesa 软件 GL 跑 `runClient`（AutoShot / 棚拍）+ 严格 JSON 判据 + 截图 Artifact 回传 | `.github/workflows/reusable-headless.yml` + `tools/ci/run-headless.sh` | ✅ |

外加两件"让收益可见、可核对"的事：

- **每次构建自动生成 Job Summary**：五段时间分布（启动 / Settings / 配置 / 转换 / 执行）+ 命中率 + 最慢任务；
- **远程缓存预检**：凭证错了会**静默**把命中率清零（Gradle 只记一条 warning），所以构建前先探一次并吼出来。

---

## 实测数据

大型实测 Mod（NeoForge 1.21.1 / moddev 2.0.120 / Gradle 9.2.0 / JDK 21，任务 `assemble`）：

**A. 本机 16 核 —— 冷/温对比（同一台机器，逐层剥离）**

| 场景 | 墙钟 | 执行段 | 配置缓存 | 远程缓存 |
|---|---|---|---|---|
| **黑盒子完整形态**（L1 依赖 + L2 远程缓存 + L3 预热包） | **42.4s** | 37.8s | stored | 0 命中 |
| 只缺远程构建缓存（L1+L3） | 42.4s | 38.5s | stored | — |
| 改一行代码、没有预热包（L1+L2） | 96.1s | 91.8s | stored | 0 命中 |
| 同一次提交重建（L1+L2） | 91.0s | 87.3s | stored | **1 命中** |
| 真·冷启动（什么都不缓存） | ✗ 失败于反编译（338s 处） | — | — | — |

**B. GitHub 托管 Runner（2 核）—— 真实 mod、真实 R2 桶，接 R2 前后对照**

| 场景 | Gradle 构建 | 执行段 | `:createMinecraftArtifacts` | `:compileJava` | 整个 job | 证据 |
|---|---|---|---|---|---|---|
| 冷启动（无远程缓存） | 281.4s | 237.5s | **212.1s** | 24.1s | ~5min | [evidence/03](evidence/03-hosted-runner-cold.md) |
| **接上 R2 之后** | **28s** | **13.3s** | **3.2s** | 7.7s（FROM-CACHE） | **~65s** | [evidence/04](evidence/04-r2-live.md) |

> 这就是最终答案：**托管 Runner 上 `assemble` 从 4 分 41 秒降到 28 秒**，整 job 65 秒。
> 其中 19 秒花在从 R2 拉 540MB 预热包上，真正"构建"只占 29 秒。
> 托管 Runner 的发行版下载只要 14.2s（本机约 10 分钟）——本机那些"启动 58.6s"不代表线上。


**三条读数**（细节与边界见 [docs/04-benchmark.md](docs/04-benchmark.md)）：

1. **决定性的 2.3 倍来自 L3 预热包**：最慢任务 `:createMinecraftArtifacts` 从 **85.3s → 30.3s**；
   剩下的 30.3s 是 NFRT 自身缓存校验的地板。
2. **远程构建缓存对这个 NeoForge 项目几乎无贡献**，而且是结构性的：
   `jar`/`processResources` 被 Gradle 标为 "Not worth caching"（`@DisableCachingByDefault`，F5），
   反混淆任务则写着 `Implements its own caching`（F12）—— 它压根不在 Gradle 构建缓存的管辖范围内。
3. **"配置阶段 30~60 秒"其实是下载**：预热之后配置段实测只要 **0.4~0.7s**。
   所以 Configuration Cache 是好习惯，但在冷 Runner 上不是最大杠杆。

**托管 Runner 上的自检证据**：三栖全链路（MC Gradle 远程缓存闭环 + 预热/原版资产分包 + 无头判据 + Rust/C++ `sccache` 与 `lld` 闭环 + `onboard.sh --dry-run` 零污染 + 第三方 Action SHA 锁定与 `run:` 零拼接门禁）在本地与 GitHub `ubuntu-latest` 均已通过 **49 项全绿（49/0）**（早期的单语言 MC 初版自检记录为 [run 38296806476](https://github.com/dkjsiogu/dev-build-hub/actions/runs/38296806476)，最新三栖自检请看本仓库 Actions 的 `selftest` 工作流）。

原始 JSON：[`evidence/bench-results.json`](evidence/bench-results.json) ｜ 失败现场：[`evidence/02`](evidence/02-cold-start-failure.md)


---

## 自检：怎么证明"链路真的通"（而不是看起来通）

```bash
tools/selftest.sh          # 49 项断言：静态安全门禁（SHA 锁定 / run: 零拼接）+ MC 缓存与分包 + 无头判据 + Rust/C++ sccache 与 lld + onboard --dry-run 零污染
tools/bench.sh check       # 只做环境自检
tools/bench.sh all         # 跑完整冷/温基准矩阵，产出 Markdown 表格
```

`selftest.sh` 刻意用**一个不碰 Minecraft 的小夹具工程**（`tests/fixture/`）来验缓存闭环 ——
几秒就能知道"缓存通没通"，而不是每次都等 NeoForm 反混淆五分钟。

这条链路上绝大多数故障都是**静默**的（401 清零命中率、指纹算错喂错产物、init 脚本违规直接判构建失败），
所以自检不是可选项。

---

## 仓库地图

```
AGENTS.md                             ★ 给后续 AI Agent 的直用入口（基础设施已就绪，防重复配置）
gradle/mc-build-hub.init.gradle     ★ 核心接线：强制并行/构建缓存 + 接远程缓存 + 结构性告警
.github/workflows/
  reusable-build.yml                ★ MC 构建入口（workflow_call，支持 configuration-cache 开关与可选资产包）
  reusable-warm-cache.yml           ★ MC 预热入口（workflow_call，喂缓存 + 打包预热包 / 可选资产包）
  reusable-headless.yml             ★ MC 云端无头实机验收入口（Xvfb + Mesa 软件 GL + 截图/JSON 回传，释放本机内存）
  reusable-rust.yml                 ★ Rust 云端构建/测试/fat-LTO 发布入口（原生 sccache 直连 R2）
  reusable-cpp.yml                  ★ C/C++ 云端 CMake+Ninja+CTest 入口（原生 sccache 直连 R2，兼容嵌入式）
  selftest.yml                        三栖全链路自检（每次 push 验 MC + Rust + C++）
tools/
  bench.sh / report.mjs               冷/温基准 + 日志解析（命中率、五段时间分布）
  warmpack.sh / ci/warmpack-ci.sh     预热包与独立原版资产包打包/还原/上传
  local-cache-server.mjs              自托管缓存节点（与 Worker 同协议，零依赖）
  selftest.sh                         三栖全链路自检
  ci/run-gradle.sh                    CI MC 构建唯一入口（计时/汇总/预检/CC 开关）
  ci/run-headless.sh                  CI MC 云端无头实机验收入口（单场景单客户端隔离 + 严格 JSON 判据）
  ci/sccache-env.sh                   Rust / C++ 共用的 R2 sccache 接线、预检与命中率统计
  ci/run-rust.sh                      CI Rust 构建/测试/fat-LTO 发布入口
  ci/run-cpp.sh                       CI C/C++ CMake+Ninja+CTest 入口
worker/                              ★ Cloudflare Worker：R2 版 Gradle HTTP 构建缓存
docs/01-architecture.md               三层模型与设计取舍
docs/02-hard-facts.md                 ★ 11 条硬事实（含证据与出处）
docs/03-r2-setup.md                   R2 + Worker 部署步骤
docs/04-benchmark.md                  基准方法与结果
docs/05-onboarding.md                 接入与排错
docs/06-github-notes.md               ★ GitHub 侧实测限制（私有↔私有调用、默认分支、网络口径）
docs/07-agent-guide.md                ★ AI Agent 实战手册（三栖触发、拉取产物/截图、避坑清单）
evidence/                             实测证据（原始报错、失败现场、基准 JSON）
tests/fixture/                        自检用最小 Gradle 工程
```

---

## 当前状态

| 部分 | 状态 |
|---|---|
| init 脚本（并行/构建缓存强制、远程缓存接线、预检、告警） | ✅ 已在真实 NeoForge 工程上验证 |
| 可复用构建/预热工作流 | ✅ 第三方 Action 全锁 40 位 Commit SHA、`run:` 零表达式拼接，本地与云端 `ubuntu-latest` 三栖自检 **49/0** |
| R2 缓存后端 | ✅ **已接通真实桶**：协议一致性 13/13；**托管 Runner 实测 281.4s → 28s**（[evidence/04](evidence/04-r2-live.md)） |
| 自托管缓存节点（无 Cloudflare 也能用） | ✅ 本地 + GitHub 端到端验证（冷写入 → 干净 home 全部命中） |
| 预热包机制 | ✅ 打包/还原/排除规则验证通过（实测 1.4G / 22s 打包） |
| 冷/温基准 | ✅ 6 场景矩阵完成，数据见上；真·冷启动失败现场见 `evidence/02` |
| **云端无头实机验收** | ✅ `reusable-headless.yml` + `run-headless.sh` + 独立原版资产包 `assets-mc<版本>.tar.zst`，已在真实 NeoForge 1.21.1 Mod 上跑通并命中 R2 双包 |
| **Rust / C++ 云端枢纽** | ✅ `reusable-rust.yml` + `reusable-cpp.yml`（原生 `sccache` 直连同 R2 桶 + Linux 原生自动启用 `lld` 快速链接 + fat-LTO release + 嵌入式工具链支持） |
| **仓库可见性** | ✅ 已公开（`dkjsiogu/dev-build-hub`）⇒ 消费方 `uses: dkjsiogu/dev-build-hub/.github/workflows/reusable-*.yml@v1` 零凭证直连 |
| R2 凭证 | ✅ 已接通线上 R2 桶（各消费仓库按 [docs/05-onboarding.md](docs/05-onboarding.md) 配好对应 Secrets 即可直连） |

## 许可

MIT
