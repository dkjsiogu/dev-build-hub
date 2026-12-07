# AGENTS.md —— 给所有仓库 AI Agent 的 dev-build-hub 直用指令

> **先读这三条铁律，再动手：**
> 1. **基础设施已全部上线并验证通过（49/49 全绿）**：`dkjsiogu/dev-build-hub@v1`（公开仓）与 Cloudflare R2 桶均已就绪。**禁止**让用户注册 Cloudflare、新建 R2 桶、部署 Worker 或重命名老仓库的 `MC_HUB_S3_*`。
> 2. **禁止在消费仓库里手写裸编译 CI**：任何 MC Java Mod / Rust / C/C++（含 CMake、Makefile、STM32 交叉编译）项目要上云编译、测试、发布或无头实机验收，**一律优先调用本仓库的 `reusable-*.yml@v1`**，无论是独立 `hub-*.yml` 还是多 Job 流水线的上游 `build:` Job。
> 3. **绝不因本机缺少 `.env.local` 或查不到 Secrets 而卡死停工**：`reusable-rust.yml@v1` 与 `reusable-cpp.yml@v1` 未拿到 R2 Secrets 时会自动降级本地 `sccache` + `lld` + Ninja，**先接入即可直接跑绿**；后续补上仓库/组织 Secrets 自动无痛升级为 R2 跨仓缓存。
>
> 完整命令、YAML 拼接范例与排错手册见 [`docs/07-agent-guide.md`](docs/07-agent-guide.md)。

---

## 1. 既定事实（勿重复排查或误判）

- **公开枢纽零 PAT 直连**：`dkjsiogu/dev-build-hub` 是公开仓库，所有第三方 Action 均锁定 40 位 Commit SHA、`run:` 块零 `${{ ... }}` 直接拼接；任何公开或私有仓库均可零 PAT 直接 `uses: dkjsiogu/dev-build-hub/.github/workflows/reusable-*.yml@v1`。
- **本仓库没有 Secrets 是正常设计**：公开仓刻意不放凭据；R2 Secrets 存在各消费仓库或所属 Organization 的 Actions Secrets 里，通过 `secrets: inherit` 传入。
- **Organization Secrets 探测盲区**：对组织下仓库执行 `gh secret list --repo <org>/<repo>` 只看仓库级 Secrets，且普通 token 调 `gh secret list --org <org>` 可能返回 403。**看不到仓库级 Secrets 不代表组织没配 Org Secrets**——接入时正常写 `secrets: inherit`，跑一次看日志显示 `sccache 已直连 R2` 还是降级本地即可确认。
- **新旧 Secret 命名全兼容**：全部 5 个入口原生兼容 `HUB_S3_* || MC_HUB_S3_*`，不要动老仓库的 `MC_HUB_*`。
- **R2 现成热包**：MC `1.21.1 / NeoForge 21.1.233 / Gradle 9.2.0 / JDK 21` 预热包（指纹 `604055c0ffd4`）与原版资产包（`assets-mc1.21.1.tar.zst`）已在 R2 就位，同工具链项目接入即温启动。

---

## 2. 面对任意目标仓库的 30 秒决策树

先跑两行只读探测（绝不修改文件）：

```bash
ls -la <目标仓库>/.github/workflows/ 2>/dev/null
gh secret list --repo <owner>/<repo> 2>/dev/null || true
```

然后按场景直接行动（**不要在步骤里停下来反复问用户基础配置**）：

| 场景 | 直接怎么干 |
| --- | --- |
| **A. 目标仓库已有 `hub-*.yml`** | **直接用！** `gh workflow run` 触发 → `gh run watch` 等待 → `gh run download` 拉回产物/截图（命令见 [`docs/07-agent-guide.md`](docs/07-agent-guide.md)）。 |
| **B. 仓库里还没有 CI，需要独立构建/测试/发布/无头验收** | 先 `bash tools/onboard.sh --dir <目标仓库> [--with-headless] --no-secrets --dry-run` 预览（保证不污染目录），确认后去掉 `--dry-run` 生成 `hub-*.yml` 并提交推送。若本机存在 `dev-build-hub/.env.local` 再去掉 `--no-secrets` 一并推 Secrets；不存在 `.env.local` 也**先生成 workflow 跑通**，最后仅顺口提示用户是否要补 R2 Secrets（或放进已配 Org Secrets 的组织）。 |
| **C. 仓库已有复杂多 Job 流水线（如先编 C++/Rust 可执行文件，下游跑 Python 矩阵/仿真）** | **不要另起炉灶**，直接把该 workflow 里的裸编译 `build:` Job 改成调用 `uses: dkjsiogu/dev-build-hub/.github/workflows/reusable-cpp.yml@v1`（或 `reusable-rust.yml@v1`），开 `upload-artifacts: true` + `artifact-path` + `artifact-name` + `secrets: inherit`，下游 Job `needs: build` + `download-artifact` 无缝衔接（完整模板见 [`docs/07-agent-guide.md`](docs/07-agent-guide.md) §5）。 |
| **D. 非 CMake 的 C/C++（如 STM32 `Makefile`）** | **无需扩展新 workflow**：直接调 `reusable-cpp.yml@v1`，填 `custom-commands:`（如 `make -C gcc -j$(nproc)`）、`apt-packages: 'gcc-arm-none-eabi libnewlib-arm-none-eabi'`、`run-ctest: false`、`upload-artifacts: true`（产物如 `gcc/build/*.elf`），自动获得 `sccache` + R2 + 产物打包。 |

---

## 3. 五个可复用入口与核心参数速查（`@v1`）

| 入口（前缀均省略 `dkjsiogu/dev-build-hub/.github/workflows/`） | 适用场景 | 常用 `with:` 参数 |
| --- | --- | --- |
| `reusable-build.yml@v1` | MC Java Mod 构建/测试 | `gradle-tasks`（默认 `build`）、`java-version`、`project-path`、`configuration-cache`、`assetspack`、`upload-artifacts` |
| `reusable-warm-cache.yml@v1` | MC 新工具链首次打预热包 | `warm-tasks`、`save-warmpack`、`save-assetspack` |
| `reusable-headless.yml@v1` | MC 云端无头实机验收（Xvfb+Mesa） | `scenarios`、`scenario-prop-prefix`、`props`、`warmpack: auto`、`assetspack: auto`、`artifact-name` |
| `reusable-rust.yml@v1` | Rust 测试 / Clippy / 满血 fat-LTO 发布 / 交叉编译 | `project-path`、`cargo-commands`、`toolchain`、`target`、`apt-packages`、`release-optimize`（默认 `true`）、`use-lld`（默认 `true`，交叉自动跳过）、`runner`、`upload-artifacts`、`artifact-path`、`artifact-name` |
| `reusable-cpp.yml@v1` | C/C++ CMake+Ninja+CTest / Makefile / 嵌入式交叉编译 | `project-path`、`build-dir`、`build-type`、`cmake-args`、`build-targets`、`run-ctest`、`custom-commands`、`apt-packages`、`use-lld`（默认 `true`，交叉自动跳过）、`runner`（如需 ABI 对齐可设 `ubuntu-22.04`）、`upload-artifacts`、`artifact-path`、`artifact-name` |

> **说明**：`reusable-rust.yml@v1` 与 `reusable-cpp.yml@v1` 默认在 Linux 原生构建自动开启 `lld` 快速链接器；检测到 `target`、`CMAKE_TOOLCHAIN_FILE`、`arm-none-eabi` 等交叉特征时自动跳过。

---

## 4. 本地 vs 云端分工与额度纪律

- **留在本机（`devbox`）**：秒级增量 `check`、单文件/小模块单测、本地快速迭代。
- **卸载到云端（`dev-build-hub@v1`）**：MC 全量构建与 ~4 GiB 无头软件 GL 棚拍、Rust 多 crate 与 `fat-LTO` 正式发布、C++（OpenCV / Eigen / CTest / STM32）全量编译与跨版本 ABI 校验。
- **计费与可见性红线**：
  - Actions 分钟数**归调用方仓库计费**：公开仓库调用免费无限分钟，私有仓库消耗调用方账号/组织的月度私有额度；日志与 Artifact 也始终留在调用方仓库（私仓不泄露）。
  - **严禁**把私有仓库代码拉到公开仓 `dev-build-hub` 里代跑。
  - **严禁**在私有仓库里盲跑上百个并发 Job 的参数大扫描（会瞬间吃光月度私有额度）；大矩阵实验优先放公开仓或组织仓。

---

## 5. 修改 `dev-build-hub` 本身时的硬约束

1. **公开仓库防泄露**：严禁提交 `.env*`、R2 密钥、Account ID、PAT、以及私有消费仓库的名称/桶名/日志/截图。
2. **第三方 Action 必须锁 40 位 Commit SHA**，**`run:` 块内严禁直接拼 `${{ ... }}`**（全部走 `env:`）——这两条已写入 `tools/selftest.sh` 静态门禁。
3. **改完必跑全量自检并挪 `@v1`**：执行 `bash tools/selftest.sh` 确认 **49/49 全绿**后推送 `main`，并同步强推带注释标签 `v1`（`git tag -af v1 -m "..." && git push origin refs/tags/v1 --force`）才能对消费方生效。
