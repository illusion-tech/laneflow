---
name: laneflow-development
description: 指导 LaneFlow 的 AI Agent 实现工作。适用于功能实现、缺陷修复、测试更新、Traffic Runtime 代码变更、数据格式修改或准备实现 PR。
---

# LaneFlow 开发

## 先读这些

1. `README.md`
2. `docs/governance/agent-development-guide.md`
3. `docs/governance/development-gates.md`
4. `docs/reference/commit-convention.md`
5. `docs/reference/glossary.md`
6. 修改 Rust 时读取 `docs/reference/rust-code-style.md`
7. 相关的 `docs/design/` 与 `docs/adr/` 文档；治理交付同时读取
   `docs/adr/0027-retire-external-review-check.md`
8. 涉及 #291 目标静态路网编译、#300 共享静态路网、静态执行约束/分区规划
   提示/运行时执行计划（Static Execution Constraint / Partition Planning Hints /
   Runtime Execution Plan），或 `laneflow-runtime/TrafficWorld` 时，读取
   `docs/adr/0020-compiler-owned-static-network-and-static-image.md`、
   `docs/adr/0025-checked-canonical-network-and-shared-static-network.md`、
   `docs/design/network-compiler.md`、`docs/design/shared-static-network.md` 与
   `docs/design/traffic-runtime-shared-consumption.md`
9. 涉及已关闭的 #308 编译器预算校准时，只读
   `docs/design/compiler-foundation.md` §11.3–11.5 的边界短结论（原校准页已随 #1382 退役）。查阅当时制品使用 G4
   精确证据提交 `de4cd460a96415cafbd811141568b81f74d73534` 与交付 PR #310。不得把该
   研究重新加回生产 crate 或工作区成员
10. 涉及 #292、#315、#296、#297、`laneflow-static-contract`、
    `laneflow-compiler`、官方前端共同受检模块接入、合成领域专用语言前端
    （Synthetic DSL Frontend）、道路编辑前端、current JSON 退役或集成专用
    LIR→当前态投影时，额外读取
   `docs/design/compiler-foundation.md`；#296 还须读取
   `docs/adr/0023-road-editing-state-and-phased-network-replacement.md` 与
   `docs/design/road-editing-source-and-geometry-frontend.md`；复核生产编译性能时读取其
   §11.5 及固定提交 3f80b65f 中的生产基线正本
11. 涉及 #298、`laneflow-format`、可移植规范制品、源映射封套、语义差异封套、
    规范发布描述符、逐字节确定性或原子发布时，额外读取
    `docs/design/portable-canonical-artifact.md` 与
    `docs/design/compiler-post-emission-check-and-minimal-publication-closure.md`
12. 涉及公开组件定位与宿主边界、Routing、路网修订、存档/回放、并行或 fidelity 时读取
   `docs/adr/0021-traffic-infrastructure-and-host-boundary.md`
13. 新增、更换或复核摘要、指纹，或新增摘要算法依赖时，读取
    `docs/adr/0033-digest-role-and-algorithm-selection-authority.md`

若任务涉及 Traffic Runtime API、数据格式或 Adapter API，
但缺少相关设计输入，应先停止实现并提出 G1 设计缺口。

术语表是生成阅读页；新增或修改词条须编辑 `docs/reference/terms/` 的 TOML 正本，
按 `docs/reference/terminology-catalog.md` 运行 `generate-glossary`；语言用法与旧称
处理遵循 `docs/governance/terminology-policy.md`，不手改生成正文。

## 工作流

1. 确认任务类别与影响范围。
2. 修改前先阅读现有代码与测试。
3. 变更范围限定在 Issue 或用户请求内。
4. 若改变长期行为或契约，同步更新文档。
   正式 docs 页面按 `docs/reference/document-metadata.md` 使用 TOML 页头；修改标题、
   状态、摘要或取代关系后运行 `generate-doc-indexes` 和 `check-docs`。不手改生成区，
   不以 accepted 推断实现完成，不恢复旧加粗页头或 YAML 双轨。
   新建或实质修订文档时按该规范维护 `revised_date`；纯格式迁移与生成区刷新不推进日期。
5. 按任务类别运行对应检查。
6. 记录验证结果、文档状态与剩余风险。
7. PR 准备合并时，冻结 current exact head `H_pr` 并完成该 head 的 required checks 与适用 CodeQL；
   未解决 review conversation 由 GitHub 原生规则阻断。全部 success 后才可运行入队命令；检查尚未全部通过时不得打开 PR 的自动合并（auto-merge）开关，
   此时运行入队命令也会改为打开这一开关。`main` 要求通过
   Merge Queue 入队，使用 `gh pr merge <number> --repo illusion-tech/laneflow --match-head-commit <H_pr>`，
   最终 Rebase 方式由队列规则控制。不得因 `main` 单纯前进手工 rebase；不得使用 `--admin` 绕过队列。
   集成结果由 GitHub 为最新目标分支组合生成的 `H_mg` 承载，`H_pr` 与真实 `H_mg` 都必须完成全部
   required checks。检查名称清单与入队要求以 `docs/governance/development-gates.md` §6 为准，
   CodeQL 来源（`integration_id`）与队列 live Ruleset 配置以 `docs/governance/github-workflow.md`
   §7 为准，本 Skill 不复制；执行合并前通过 GitHub API 核对实时 Ruleset。

### Rust 语义导航

使用 `rg` 搜索源码、配置、注释和未启用 feature 中的代码。需要定位 Rust 类型、
定义或引用时，可使用编辑器的 `rust-analyzer`。使用 `cargo check` 验证编译，
使用 `cargo test` 验证行为。

## 规则

- 新实现默认使用 Rust；任何拟新增或修改的非 Rust 代码（纯删除除外）必须先完成
  [`docs/governance/code-language-policy.md`][code-language-policy]
  的代码语言立项审查。研究、测试、CI 和嵌入脚本均按该唯一事实来源执行，Agent 不得自行豁免。

- 研究与实验类变更不设专用资料目录：现行结论原位回写所属 `docs/design/`、ADR 或
  现行 reference，计划、阶段记录与一次性结论报告由 Issue / PR 承载。逐区间或逐样本
  测量、搜索轨迹、全量结果集等研究过程数据留在 `target/` 或仓库外，不入仓，也不
  自发生产 manifest、逐字节一致性声明或 SHA-256 登记等归档物。冻结研究数据不得被
  `include_str!` / `include_bytes!` 编译期嵌入：活测试数据放所属 crate 的
  `tests/fixtures/`，新增大体量 fixture 在 PR 说明体积必要性；确需外部冻结数据的
  手动重放经环境变量从冻结提交 checkout 运行时读取（最后一个此类入口已随 #1385
  退役）。边界见
  `docs/governance/documentation-policy.md` 研究结论与过程数据边界。

- 含计量的任务按 `docs/governance/development-gates.md` §5.1 声明类别。Agent 不得
  自行占用安静测量窗口，未受控的时间数字不作为结论引用。

- 1.0 正式发布前遵守 `.agents/skills/laneflow-pre-1-0/SKILL.md`。
- 不要把引擎相关依赖引入 Traffic Runtime。
- 可运行世界使用中文规范名“LaneFlow 交通运行时”及精确标识符
  `laneflow-runtime` / `TrafficWorld`。`laneflow-core` / `CoreWorld` 与 current
  JSON 入口已拆除，不得再当作正式入口。契约见
  `docs/design/traffic-runtime-shared-consumption.md`。
- 不要在不更新 design 文档的情况下改变数据格式语义。静态数据现行路径是 LFCA /
  共享静态路网，不是已删除的 current JSON。
- 长期文档中的领域术语必须以中文为准、英文辅助；新术语先补
  `docs/reference/terms/` 并生成术语表，代码和协议标识符保留精确原文。
- 面向读者的数量必须让数量级、单位和计数对象清楚且无歧义；零较多的中文正文建议
  使用规范中文数量，表格、公式和机器输入建议使用完整十进制数字。上下文明确时
  `k`/`M` 等缩写或 `1 万` 等写法可以保留，仅作可读性与一致性建议，不设自动检查；
  小写 `m` 应特别避免与米混淆。交通仿真规模不使用 `Agent` 或“代理”计数。长期
  通用规模使用交通参与单元并按交通执行域分解；当前 `Vehicle*` API、车辆 workload
  与历史证据保持车辆特化标注，不得冒充其他执行域。不可改的代码、测试、文件和
  协议标识符保持原文并用代码格式标明。
- 不要把无关重构与功能开发混在同一 PR。
- 不要把城市经济、出行需求或路线选择策略隐藏进 Traffic Runtime；不要把最终
  partition/worker、world seed、runtime snapshot 或 working/candidate 道路编辑状态
  写入共享静态路网。共享静态路网不是文件 ABI、磁盘缓存或存档对象。
- 精确并行路径不得用分区导致的额外一 tick 延迟（Partition-induced Extra-tick
  Delay）换吞吐；Adapter LOD 和多世界吞吐也不能冒充 Traffic Runtime 保真度或
  单世界扩展。
- Rust 数字字面量等仓库级可读性规则只应用于本次触及范围；历史格式问题应单独跟踪。
- 三角、指数、对数、幂和 `hypot` 等浮点数学函数使用 `libm`，不调用标准库的同名方法；写法与例外
  见 `docs/reference/rust-code-style.md` §7，由仓库根的 `clippy.toml` 检查。
- 注释按功能分层（`docs/reference/rust-code-style.md` §5）：注释只写代码无法自表达
  的契约（不变量、失败语义、成本、治理锚点），可进类型或属性的不得降级为注释；
  新增公开可失败 API 必须带 `# Errors`，存在 panic 路径的公开 API 加 `# Panics`
  （标题英文、正文中文）；`assert!` 短英文标签是显式例外；禁止无 Issue 锚点的
  TODO、变更日志式注释与注释掉的代码。
- 不要在只完成子任务时声称父任务已完成。
- 不要隐瞒未运行的检查；说明未运行项及原因。
- 提交标题使用 Conventional Commits；scope 可省略，使用时表示主要受影响的组件或职责域，不等同于 PR 任务类别。正文写原因、契约变化与影响，`feat`、`fix`、`refactor`、`perf` 与带 `!` 的提交必须有正文，内容、篇幅与 72 列换行见 `docs/reference/commit-convention.md` 第 2.1、2.2 节。footer 使用 `Refs` / `Closes`；标题带 `!` 时必须有 `BREAKING CHANGE:`。禁止用 `Co-authored-by` 或 `Made-with:` 标注 AI 工具或模型；AI 参与时在末尾 trailer 段成对写 `Harness: <执行框架与入口形态的已登记规范 ID>` 与 `Model: <实际模型的已登记规范 ID>`，段前空一行，`BREAKING CHANGE:` 留在段前；已启用本地 `art` 运行遥测时在 `Model:` 下一行附带可选 `Agent-Run: <run_id>`（流程见 `.agents/skills/laneflow-agent-telemetry/SKILL.md`）。纯人工提交可以不写。`Harness` 与 `Model` 均只接受已登记的精确 ID；别名、模糊名称、未知 ID 和未登记入口组合均拒绝，先登记再使用。详见 `docs/reference/commit-convention.md` 第 6.1、6.2 节。

## 交付说明

完成实现工作后，应汇报：

- 变更摘要
- 对 Traffic Runtime API、数据格式、Adapter API 的影响
- 已运行的验证
- 文档是否更新或为何无需更新
- 剩余风险或后续 Issue
- PR 合并路径（默认 Merge Queue，队列最终 Rebase）与 `H_pr/H_mg/H_main` 状态

[code-language-policy]: ../../../docs/governance/code-language-policy.md
