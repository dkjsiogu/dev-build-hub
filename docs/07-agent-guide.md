# AI Agent 实战手册：直接使用 dev-build-hub

> **核心原则**：Cloudflare R2 桶、预热包与 `dkjsiogu/dev-build-hub@v1` 公开枢纽**全部已经在线就绪**。
> 遇到 MC Mod / Rust / C++ 云端编译、测试、发布或无头验收任务，**直接套用本手册范例开干**——不要手写裸 CI 步骤，不要因为本机没有 `.env.local` 就卡死停工，更不要让用户重搭 R2。

---

## 0. 开工前 5 秒只读体检

```bash
# 1) 看目标仓库现有 workflow（区分“无 CI”还是“已有流水线需改造 build job”）
ls -la <目标仓库>/.github/workflows/ 2>/dev/null

# 2) 看仓库级 Secrets（任一套前缀即算就绪：HUB_S3_* 或 MC_HUB_S3_*）
gh secret list --repo <owner>/<repo> 2>/dev/null || true
```

注意两条常见盲区：
1. `gh secret list --repo dkjsiogu/dev-build-hub` 为空是**正常设计**（公开仓不存密钥，密钥在消费仓或所属 Organization 里通过 `secrets: inherit` 传入）。
2. 如果目标仓库属于某个 **Organization**，`gh secret list --repo` **可能看不到组织级 Org Secrets**，且 `gh secret list --org` 没 `admin:org` 权限会报 403——**不要因此卡住**，正常写 `secrets: inherit` 接入，实跑一次看日志里 `sccache 已直连 R2` 还是自动降级本地即可确认。
3. 即使新仓库**暂时真的没配任何 R2 Secrets**，`reusable-rust.yml@v1` 和 `reusable-cpp.yml@v1` 也能立刻跑通（自动降级本地 `sccache` + `lld` + Ninja + SHA 锁定），后续补上 Secrets 零改动自动升档 R2 跨仓缓存。

---

## 1. MC Java Mod：云端无头实机验收（替代本机 ~4 GiB 软件 GL）

```bash
# 1) 推送当前开发分支（不要为跑验收直接推未验证代码到 main）
git -C <mod仓库> push -u origin <当前分支>

# 2) 触发云端无头实机验收
gh workflow run 'headless-verify (dev-build-hub)' \
  --repo <owner>/<repo> \
  --ref <当前分支> \
  -f scenarios='coreStudioShot' \
  -f props='mymod.coreStudioRoutes=magic' \
  -f artifact_name='headless-check-1'

# 3) 跟踪运行并在完成后拉回截图与校验 JSON 审图
RUN_ID="$(gh run list --repo <owner>/<repo> --workflow 'headless-verify (dev-build-hub)' --limit 1 --json databaseId -q '.[0].databaseId')"
gh run watch "$RUN_ID" --repo <owner>/<repo> --exit-status
mkdir -p /tmp/headless-review
gh run download "$RUN_ID" --repo <owner>/<repo> -n headless-check-1 -D /tmp/headless-review
find /tmp/headless-review -type f
```

要点：自动命中 R2 预热包（`warmpack-*.tar.zst`）与原版资产包（`assets-mc<版本>.tar.zst`）；单场景单客户端隔离 + 严格 `PASS / completion / 非空断言` 闸门防假绿。

---

## 2. MC Java Mod：云端构建与预热

```bash
gh workflow run 'build (dev-build-hub)' --repo <owner>/<repo> --ref <分支>

# 仅在首次引入新 MC / NeoForge / Gradle / JDK 组合时预热一次
gh workflow run 'warm-cache (dev-build-hub)' --repo <owner>/<repo> --ref main
```

验收是否真命中 R2：查看 Job Summary——配置缓存为「复用」、远程缓存命中 > 0、启动段仅几秒。

---

## 3. Rust：云端单测与满血 fat-LTO 正式发布

```bash
# 普通测试 / Clippy（自动启用 Linux 原生 lld + sccache 跨仓 R2）
gh workflow run 'rust (dev-build-hub)' --repo <owner>/<repo> --ref <分支>

# 满血 fat-LTO 正式发布（opt-level=3, fat LTO, codegen-units=1）并上传产物
gh workflow run 'rust (dev-build-hub)' --repo <owner>/<repo> --ref <分支> -f release=true

RUN_ID="$(gh run list --repo <owner>/<repo> --workflow 'rust (dev-build-hub)' --limit 1 --json databaseId -q '.[0].databaseId')"
gh run watch "$RUN_ID" --repo <owner>/<repo> --exit-status
gh run download "$RUN_ID" --repo <owner>/<repo> -D /tmp/rust-release
```

公开 Rust 仓库如需原生 ARM64 编译，可在 consumer workflow 里把 `runner:` 设为 `ubuntu-24.04-arm`（无需改 hub）。

---

## 4. C / C++：独立 CMake+Ninja+CTest 或嵌入式 Makefile

### 4a. 桌面 CMake + OpenCV / Eigen + CTest（独立 workflow）

```yaml
jobs:
  cpp:
    uses: dkjsiogu/dev-build-hub/.github/workflows/reusable-cpp.yml@v1
    with:
      project-path: '.'
      build-type: 'Release'
      apt-packages: 'libeigen3-dev libopencv-dev'
      cmake-args: '-DBUILD_TESTING=ON'
      run-ctest: true
      runner: 'ubuntu-22.04'   # 若需对齐特定 OpenCV/glibc ABI 可显式指定，默认 ubuntu-latest
    secrets: inherit
```

### 4b. 嵌入式 Makefile（如 STM32 `arm-none-eabi`，非 CMake 也能直接用！）

```yaml
jobs:
  firmware:
    uses: dkjsiogu/dev-build-hub/.github/workflows/reusable-cpp.yml@v1
    with:
      project-path: 'control'
      apt-packages: 'gcc-arm-none-eabi libnewlib-arm-none-eabi make'
      run-ctest: false
      use-lld: false
      custom-commands: |
        make -C gcc -j"$(nproc)"
      upload-artifacts: true
      artifact-path: |
        gcc/build/*.elf
        gcc/build/*.bin
      artifact-name: 'stm32-firmware'
    secrets: inherit
```

---

## 5. 深度接入：在已有「编译 → 下游矩阵/仿真」流水线里直接嵌入调用

当目标仓库**已经有**类似 `build → run_matrix` 的多 Job 流水线时，**不要在 `build` 里手写裸 `apt-get` + `cmake`/`g++`**，直接把 `build` Job 替换成调用 `reusable-cpp.yml@v1`（或 `reusable-rust.yml@v1`），把编出来的二进制通过 Artifact 喂给下游矩阵：

```yaml
jobs:
  build:
    uses: dkjsiogu/dev-build-hub/.github/workflows/reusable-cpp.yml@v1
    with:
      project-path: 'stack/planner'
      build-dir: 'build'
      build-type: 'Release'
      runner: 'ubuntu-22.04'             # 与下游 run 矩阵保持同一 Ubuntu / OpenCV ABI
      apt-packages: 'libopencv-dev libeigen3-dev'
      run-ctest: false
      upload-artifacts: true
      artifact-path: 'build/grasp_plan'  # 相对 project-path，支持多行 glob
      artifact-name: 'grasp-plan-bin'
    secrets: inherit

  run_matrix:
    needs: build
    runs-on: ubuntu-22.04
    strategy:
      matrix:
        shard: [0, 1, 2, 3]
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8
        with:
          name: grasp-plan-bin
          path: planner-bin
      - run: |
          chmod +x planner-bin/build/grasp_plan
          # 下游仿真脚本直接调用 planner-bin/build/grasp_plan
```

> **注意**：`reusable-cpp.yml@v1` 与 `reusable-rust.yml@v1` 使用 `cp -a --parents` 归集 `artifact-path`，因此下载后保留相对 `project-path` 的子路径（例如 `build/grasp_plan`）。

---

## 6. 给全新仓库一键生成独立 `hub-*.yml`

```bash
cd /path/to/dev-build-hub

# 1) 预览（--dry-run 保证零副作用，不创建任何目录）
bash tools/onboard.sh --dir /path/to/target-repo --no-secrets --dry-run
# MC Mod 若需顺带接云端无头实机验收，加 --with-headless

# 2) 写入 workflow
# 情况 A：本机存在 dev-build-hub/.env.local（或已知凭据文件）→ workflow + Secrets 一步到位
bash tools/onboard.sh --dir /path/to/target-repo --secrets-from /path/to/.env.local

# 情况 B：本机没有 .env.local → 直接先 --no-secrets 写入 workflow 并跑通（Rust/C++ 自动降级本地 sccache，不阻塞！）
bash tools/onboard.sh --dir /path/to/target-repo --no-secrets
```

> 若目标仓库带自动发版 `release.yml`，仅往 `main` 提交 CI workflow 时在提交信息附 `[skip release]`（先核对目标仓库跳过条件）。

---

## 7. 避坑与额度红线

| 常见误判 | 真相与正确做法 |
| --- | --- |
| 「本机没有 `.env.local`、仓库查不到 Secrets，我先停下来问用户？」 | **别停！** Rust / C++ 没配 R2 Secrets 也能立刻走本地 `sccache` + `lld` 跑通；且组织仓可能已配 Org Secrets（CLI 受 scope 限制查不到）。先接入跑起来，再顺口提醒是否需要补 R2 Secrets。 |
| 「这个仓库是已有复杂流水线，不是纯空白仓库，用不了 `onboard.sh`？」 | 按第 5 节把上游 `build:` Job 直接改成 `uses: ...reusable-cpp.yml@v1` + `upload-artifacts: true` 即可，下游矩阵无缝吃 Artifact。 |
| 「这个 STM32 项目用的是 `Makefile` 不是 CMake，用不了 `dev-build-hub`？」 | 按第 4b 节直接传 `custom-commands:` 给 `reusable-cpp.yml@v1`，一样吃 `sccache` + 产物打包。 |
| 「大并发仿真矩阵跑在私有仓库没事吧？」 | **危险！** 私有仓库每个并发 Job 独立按分钟计费，200 个 Job 一晚就能把月度私有额度吃空。不含涉密代码的扫参仓库应设 **Public**（免费无限分钟）或改跑自托管 Runner。 |
| 「改了 `dev-build-hub` 推到 `main`，为什么消费仓库没生效？」 | 消费仓库锁定 `@v1`；改完 `dev-build-hub` 跑通 `bash tools/selftest.sh` 后，必须同步强推带注释标签 `v1`。 |
