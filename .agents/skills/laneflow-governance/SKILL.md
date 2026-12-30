---
name: laneflow-governance
description: 应用 LaneFlow 项目治理（GitHub Issue、PR、commit、Project、Milestone、Release、双语术语、文档边界、G0-G2 人流程与合并检查）。适用于 governance、issue、PR、commit、workflow、terminology、milestone、project board、release、development gates 等任务。
---

# LaneFlow 治理

## 先读这些

1. `docs/governance/documentation-policy.md`
2. `docs/governance/github-workflow.md`
3. `docs/governance/development-gates.md`
4. `docs/reference/commit-convention.md`
5. `docs/reference/glossary.md`
6. `.github/pull_request_template.md`
7. `docs/adr/0026-merge-governance-rebuild.md`
8. `docs/adr/0027-retire-external-review-check.md`
9. 涉及安全设置、扫描或公开发布时，额外阅读 `docs/governance/security-scanning.md`
10. 涉及许可证、Cargo 依赖、RustSec、cargo-deny 或 Dependabot 时，额外阅读 `docs/governance/dependency-security.md`
11. 涉及公开组件定位、城市级范围、出行编排、Routing、路网修订、存档/回放、并行或
    fidelity 时，额外阅读 `docs/adr/0021-traffic-infrastructure-and-host-boundary.md`
12. 1.0 正式发布前阅读 `.agents/skills/laneflow-pre-1-0/SKILL.md`。

术语表是生成阅读页；新增或修改词条须编辑 `docs/reference/terms/` 的 TOML 正本，
按 `docs/reference/terminology-catalog.md` 运行 `generate-glossary`；语言用法与旧称
处理遵循 `docs/governance/terminology-policy.md`，不手改生成正文。

## 工作流

1. 将任务归类为任务类别之一：`docs-only`、`governance`、`core-runtime`、
   `data-spec`、`adapter`、`authoring-tool`、`example`、`cross-layer`。
2. 人流程：G0 立项、G1 设计冻结（高影响变更）、G2 开工。这些写在 Issue 里给人看，
   机器不解析正文。
3. 区分 GitHub 与仓库文档：GitHub 记录当前状态与评审；仓库文档保存长期事实。
   正式文档的 TOML 元数据、状态与取代关系以 `docs/reference/document-metadata.md`
   为准；索引从元数据生成。接受情况、有效性与实现边界分别表达。
4. 稳定结论回写到 `docs/adr/`、`docs/design/` 或 `docs/governance/`。
5. 中文术语以 `docs/reference/glossary.md` 为准；精确代码/协议标识符保留原文。
6. 交通仿真规模不得使用 `Agent` 或“代理”计数。
7. 任务终局后的分支与工作树清理按 `docs/governance/github-workflow.md` §5.1
   执行；合并真值、删除前核对与 Agent 自主边界以该节为准，本 Skill 不复制。

## Issue

- 使用仓库模板。不要填写已删除的元数据审计或 Gate Ledger。
- 用原生 `Feature` / `Bug` / `Task` 表达工作性质；不要用同义标签或标题前缀重复。
- 标题只写中文结果陈述，精确标识符保留原文。
- 用 `area:*` 表达影响范围，用 `work:*` 表达工作方式；进入 `Ready` 前至少一个
  `area:*`，跨层任务使用多个 area 标签。
- 含计量的任务按 `docs/governance/development-gates.md` §5.1 声明类别、判断是否拆分；
  运行时须占用安静测量窗口的任务使用 `needs:quiet-window`。
- 侧边栏的 Project、Milestone、parent、blocked-by 直接在 GitHub 上维护。
- parent / sub-issue 表达分解，blocked-by / blocking 表达真实依赖；父任务不自动等于
  blocker。
- 默认一个 Issue 一个完成它的 PR。PR body 使用 `Closes #<issue>`。
- commit footer 使用 `Refs: #<issue>`。
- 高影响变更在实现前确认 ADR / design；文档 / 缺陷 / 调研不强制 G1。

Project 状态只使用 `Backlog`、`Ready`、`In Progress`、`In Review`、`Done`、
`Cancelled`。不要设置 `Blocked` 状态；从原生依赖关系读取阻塞。G0/G1 完成、至少一个
area 标签且无 blocker 才能进入 `Ready`；G2 记录并有 assignee 后进入
`In Progress`；closing PR 打开后进入 `In Review`。

## Review conversation 与合并

- 普通 GitHub Review 用于协作，不由自定义 Check、受信名单或 reaction 计数。
- 当前 Ruleset 不要求固定批准数或 CODEOWNERS review；以后若要强制独立批准，先开
  治理 Issue 使用 GitHub 原生能力。
- 未解决对话由 GitHub `required_review_thread_resolution` 拦截，不要自己数 thread。
- `main` 走 Merge Queue（最终 Rebase）：

```powershell
gh pr merge <number> --repo illusion-tech/laneflow --match-head-commit <H_pr>
```

- required checks（PR 与 `merge_group` 同名）的名称清单以
  `docs/governance/development-gates.md` §6.2 为准；CodeQL 来源（`integration_id`）与队列
  live Ruleset 配置以 `docs/governance/github-workflow.md` §7 为准，本 Skill 不复制；执行合并前
  通过 GitHub API 核对实时 Ruleset。
- 禁止日常 `--admin`。owner bypass 的终态由 #493 独立治理。

## 提交说明

标题使用 Conventional Commits。标题中的 scope 可省略；使用时表示主要受影响的组件
或职责域，不等同于 PR 任务类别，具体规则见 `docs/reference/commit-convention.md`。
footer 使用 `Refs: #<id>`；标题带 `!` 时必须有 `BREAKING CHANGE:`。不要再写
`Gate` / `Slice` / `Impact` / `Scope` / `Validation` / `Docs`。

正文写原因、契约变化与影响，`feat`、`fix`、`refactor`、`perf` 与带 `!` 的提交必须
有正文。内容、篇幅与 72 列换行以 `docs/reference/commit-convention.md` 第 2.1、2.2 节
为准；**自行按 72 列折行**（一段写成一行也行，但要自己断开）。hook 与 CI 只检查、
不改写提交信息：超宽行会以 rustc 风格诊断指出行号、原文与超出位置。

禁止用 `Co-authored-by` 或 `Made-with:` 标注 AI 工具或模型。人类合作者的 `Co-authored-by` 仍然允许，
且必须放在 `Refs:` / `Closes:` 之前。AI 参与的提交在末尾 trailer 段成对写入下面两行，段前空一行；
`BREAKING CHANGE:` 留在这段之前。纯人工提交可以不写。两行各出现一次，键名大小写必须精确，
取值非空，`Harness:` 的下一行就是 `Model:`。`Model` 填提交时实际模型对应的已登记规范 ID，
不要照抄工具自动生成的值。`Harness` 填实际产品与入口对应的已登记
`<发布者>/<产品>/<入口形态>`；CLI/TUI、Web、Desktop、IDE 扩展与完整 IDE 分别登记。
别名、模糊名称和未知 ID 均拒绝，登记与升级见 `docs/reference/commit-convention.md` 第 6 节。

### 提交前核对身份

只核对身份时，无论遥测开关如何，都可以用 [ART 0.13.0 的离线查询][art-identity]。
无需初始化、读取日志、启动 Run、克隆 ART 或另行下载目录。以下示例适用于
T3 Code 桌面端通过 Codex 使用该模型的情形，实际提交时按已核实的身份替换。

```powershell
art --json registry lookup --harness "T3 Code" --model gpt-6.3-astra
art --json registry check --harness t3tools/t3code/desktop --model openai/gpt-6.3-astra
```

1. 按需查执行框架、模型或两者。`lookup` 成功只说明查询完成。分别看 `match` 和
   `candidates`，有 `refine` 时缩小查询范围。即便提示、短名或别名只命中一项，也要
   核对主会话实际入口和提交时的实际模型后才用第二条命令。`Codex` 有多个入口，
   Codex Desktop 调用终端仍属该桌面入口。T3 Code 桌面端切换引擎后仍用 T3 入口，
   重新核实提交时的模型和可选 Run。不能由产品、模型系列、子 Agent 或请求次数推定归属。
2. `check` 只校验各 ID 在本机目录中的精确拼写与登记状态。要求退出码为 `0` 且
   各项 `valid: true`。退出码 `2` 时读标准错误中的校验详情，`1` 表示运行失败。
   它不证明两个 ID 的实际组合、采集能力或提交合规。归属不明时先核实，不代选。
3. 对照返回的 `registry_version` 和本工作树 `Cargo.lock` 中的 `agent-run-registry`。
   未安装、版本过旧、查询失败或目录版本不同时，直接用已缓存的锁定依赖离线核对
   拟提交的完整说明（含 trailer）。可从该 crate 的 `data/` 查原始登记值。
   下面的 `$messageFile` 指向拟提交的说明文件。

   ```powershell
   cargo run --offline --locked -p xtask -- check-commit-message-file "$messageFile"
   ```

   缺依赖时先按仓库流程准备锁定依赖。最终以本工作树的 `xtask`、`commit-msg` 和
   CI 为准。新 CLI 认可但锁定目录拒绝时，按提交规范 §6.3 登记或升级，不自动改写
   ID、跳过 hook 或放宽校验。

### 提交格式与本地设置

```text
<type>[optional scope][optional !]: <description>

<正文：原因、契约变化与影响>

Harness: <已登记的执行框架 ID，如 openai/codex/desktop>
Model: <提交时实际模型的已登记规范 ID>
Agent-Run: <可选：已启用 art 遥测时填写 run_<26 位小写 ULID>>
Refs: #<id>
```

已启用本地遥测开关 `git config laneflow.telemetry.enabled`（或未设置待确认）时，按
`.agents/skills/laneflow-agent-telemetry/SKILL.md` 完成询问、初始化与 `Agent-Run:` 关联。

关闭 Cursor 的 Commit Attribution / PR Attribution，CLI 再把 `attribution.attributeCommitsToAgent`
和 `attribution.attributePRsToAgent` 设为 `false`。Codex 不再使用已删除的 `commit_attribution`，
账号设置里的 `commit_attribution_enabled` 才是现行开关。Claude Code 清空 `attribution.commit`。
漏网的 `Co-authored-by` 与 `Made-with: Cursor` 由 commit-msg hook 拒绝。

本地 hook：

```powershell
git config core.hooksPath .githooks
```

## 安全扫描

安全设置、扫描 workflow、依赖策略或公开发布任务以
`docs/governance/security-scanning.md` 与 `docs/governance/dependency-security.md`
为事实来源。必须通过 GitHub API / Checks 读取实际配置；404、403、disabled 都不能
记为零告警。

## 交付说明

汇报治理类工作时，应包含：

- 改了什么
- 更新了哪些文档或 GitHub 模板
- PR 合并路径（默认 Merge Queue）与 `H_pr` / `H_mg` 检查
- 还有哪些必须在 GitHub 上手动完成的设置

[art-identity]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/SKILL.md#check-identity-offline
