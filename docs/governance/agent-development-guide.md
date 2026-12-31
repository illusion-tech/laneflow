+++
schema_version = 1
id = "governance-agent-development-guide"
kind = "governance"
status = "active"
revised_date = "2026-12-31"
summary = "规定 Agent 开发工作流与交付要求。"
scope = "使用 AI Agent 参与 LaneFlow 的设计、开发、测试、文档和治理工作"
+++

# AI Agent 开发指南

## 1. 目标

本文定义 AI Agent 在 LaneFlow 中的默认开发规则，确保 Agent 不只根据单条 prompt
编码，而是基于 GitHub Issue、仓库文档和现有代码上下文工作。

## 2. 开工前必须读取

AI Agent 开工前应读取：

1. 当前 GitHub Issue 或用户任务说明。
2. `README.md`。
3. `AGENTS.md`。
4. `.agents/README.md`。
5. 与任务匹配的 `.agents/skills/<skill-name>/SKILL.md`。
6. `docs/governance/development-gates.md`。
7. 与任务相关的 `docs/design/` 文档。
8. 与任务相关的 `docs/adr/` 文档。
9. 受影响代码区域的现有实现和测试。

如果相关 design 或 ADR 不存在，但任务涉及 Traffic Runtime API、数据格式或 Adapter 协议，应先
补设计或提出 G1 阻断。

`.agents/skills/` 是 Agent Skill 的唯一正本，Cursor、Codex 等工具直接从此目录自动发现，
不维护工具专用副本。跨 Agent 的执行规范应维护在该目录。

## 3. 默认工作方式

AI Agent 应遵守以下流程：

1. 确认 Issue 原生 Type、`area:*` 影响范围，以及 PR 验证任务类别；三者不是同一维度。
2. 在 GitHub 侧边栏维护 Project、Milestone、Labels、parent 与 blocked-by 等；不要把
   这些字段抄进 Issue 正文。高影响变更先确认 ADR / design。
3. 读取现有代码和测试。
4. 制定小范围实现计划。
5. 修改代码或文档。
6. 运行与变更匹配的检查。
7. 在 PR 中记录测试、风险和未覆盖范围。
8. 任务在 GitHub 侧终局后，按[分支与工作树清理][branch-cleanup]清理本任务创建的
   分支与工作树；超出该节自主边界的对象先请示维护者。

新实现默认使用 Rust。任何拟新增或修改的非 Rust 代码（含研究、测试、CI 和嵌入脚本，纯删除除外），
开工前必须按[代码语言立项审查][code-language-policy]取得维护者明确接受；
Agent 不得用实现方便、临时用途或 G1 不适用自行豁免。

提交信息应遵守 `docs/reference/commit-convention.md`：Conventional Commits 标题、
`Refs: #<id>`，标题带 `!` 时加上 `BREAKING CHANGE:`。AI 参与时在末尾 trailer 段成对写
`Harness:` 与 `Model:`，段前空一行；`BREAKING CHANGE:` 留在这段之前。已启用外部运行
遥测（`git config laneflow.telemetry.enabled = true`）时，在 `Model:` 的下一行附带可选的
`Agent-Run: <run_id>`，初始化与完整流程见 `.agents/skills/laneflow-agent-telemetry/SKILL.md`。
不要用 `Co-authored-by` 或 `Made-with:` 标注工具或模型。`Model` 须使用实际模型对应的已登记规范 ID，`Harness`
须使用实际产品与入口对应的已登记 `<发布者>/<产品>/<入口形态>`；别名、模糊名称和
未知 ID 均拒绝。提交前可按 `.agents/skills/laneflow-governance/SKILL.md` 核对身份，
无需启用遥测。登记与目录更新见 `docs/reference/commit-convention.md` 第 6 节。

修改 Rust 代码时还应读取 `docs/reference/rust-code-style.md`。其中无法由 `rustfmt`
表达的规则只约束本次触及范围；不得在无关功能 PR 中顺带重排历史格式。

## 4. Traffic Runtime 开发规则

- Traffic Runtime 不应依赖 Unity、Unreal、Godot、O3DE、WebGL、DOM 或任何具体引擎 API。
- Traffic Runtime 的性能设计优先比较同等有效工作下的整拍吞吐和尾延迟。选定的
  业务规则须能跨线程数复现。1.0 前可直接修订旧规则，注明收益和宿主影响。
- Traffic Runtime API 变更需要同步更新 design 文档。
- 破坏性 Traffic Runtime API 变更需要 ADR 或明确的 design 决策。
- 新增或调整公开步进错误、并行暂存或输出增长时，按[逐车成功路径的回归检查][step-success-checks]
  核对逐车与分段类型、诊断转换、回退及首错。分别验证私有暂存不足和共享输出
  真实增长失败。区分提前扩容尝试与业务需要的增长，核对失败后容量对重试的影响。
  先核算成功路径省下的工作和新增的串行检查、搬运及保留容量。
  已有生产者、独占范围或归并能证明的条件，避免再逐行复查。改变业务批次或首错时
  明确宿主影响、新的串行参考和多错用例。机制计数与无插桩整拍计量分开。
- 路线、车道图、信号灯、避让、停车等核心规则应尽量有单元测试。

## 5. Data Spec 开发规则

- 明确数据格式版本影响。
- 明确是否兼容旧数据。
- 更新对应专题文档（LFCA / 共享静态路网 / 道路编辑来源 / Runtime 契约），不要
  把已删除的 current JSON 写成现行格式。
- 更新示例数据或记录不更新原因。
- 避免在代码中隐式定义未文档化的数据语义。

## 6. Adapter 开发规则

- Adapter 可以依赖引擎，Traffic Runtime 不可以。
- Adapter 负责展示、模型、动画、LOD、调试可视化和引擎生命周期对接。
- Adapter 不应复制 Traffic Runtime 的交通规则。
- Adapter 协议变化需要更新 `docs/design/adapter-api.md`。
- 新增 Adapter 时应提供最小示例或手工验证说明。

## 7. 文档开发规则

- 长期设计结论写入 `docs/adr/` 或 `docs/design/`。
- 当前任务状态写入 GitHub Issue，不写入长期设计文档。
- PR 验证和本次风险写入 PR，不写入 ADR。
- 目录入口文档应保持简短，负责导航而不是复制全部内容。

## 8. 测试与验证规则

- `docs-only`：Markdown 和链接基本检查。
- `governance`：模板、路径、引用一致性；涉及许可证或依赖时运行 cargo-deny。
- `core-runtime`：单元测试、确定性行为测试。
- `data-spec`：schema validation、示例数据检查。
- `adapter`：adapter build、手工运行说明或截图。
- `cross-layer`：相关测试加示例 smoke test。

如果检查无法运行，必须说明原因和剩余风险。

## 9. 禁止事项

AI Agent 不应：

- 未读相关文档就修改 Traffic Runtime API。
- 把引擎依赖引入 Traffic Runtime。
- 在一个 PR 中混合无关重构和功能开发。
- 修改数据格式但不更新文档。
- 声称父任务完成但只交付子范围。
- 用“测试未运行”结束而不说明原因。
- 为了兼容未发布的分支变更叠加无意义 shim。
- 1.0 前为开发弯路保留并行实现或兼容层（见
  `.agents/skills/laneflow-pre-1-0/SKILL.md`）。
- 把 GitHub 评论当成合并检查输入，或手写 G3 / G4 档案。

## 10. PR 交付说明要求

- 变更摘要
- 影响范围
- 已运行检查
- 未运行检查及原因
- 文档更新情况
- 已知风险
- 当前 head 的九项 required checks 与未解决 review conversation 状态
- 后续 Issue 或留白

## 11. PR 合并策略

先冻结 current exact head `H_pr`，确认该 head 的 required checks 已完成，
再加入 `main` 的合并队列：

```powershell
gh pr merge <number> --repo illusion-tech/laneflow --match-head-commit <H_pr>
```

`main` 前进只重建 `H_mg` 并重跑机器检查。任何 push 改变 `H_pr` 后，旧机器检查结果
不能复用于新 head。
禁止日常 `--admin`。核对 `Commit message`、`Rust checks`、`Evidence fixture tests`、
`Wire toolchain audit`、`Placement fixture tests`、`Urban harness tests`、`Dependency policy`、
`Analyze (actions)`、`Analyze (rust)`。CodeQL 两项须来自
GitHub Actions App `integration_id=15368`。

[code-language-policy]: code-language-policy.md
[branch-cleanup]: github-workflow.md
[step-success-checks]: ../design/traffic-runtime-parallel-execution.md#step-success-checks
