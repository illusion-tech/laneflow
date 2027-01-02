+++
schema_version = 1
id = "governance-github-workflow"
kind = "governance"
status = "active"
revised_date = "2027-01-02"
summary = "规定 GitHub 议题、PR、项目与合并队列工作流。"
scope = "LaneFlow 的 Issue、PR、Project、Milestone、Release 和 CI 治理"
+++

# GitHub 工作流

## 1. 工作流原则

LaneFlow 采用 GitHub-first 治理：

- Issue 是任务入口。
- Pull Request 是合并审查单元。
- Project 是当前进度看板。
- Milestone 是版本目标容器。
- Actions 是自动化质量检查。
- Releases 是发布事实记录。

长期设计、架构决策和规范必须进入仓库文档，不应只留在 GitHub 页面中。合并证据模型
见 [ADR 0026][adr-0026] 与
[ADR 0027][adr-0027]。

## 2. Issue 规则

所有可执行开发任务应先有 Issue。

Issue 的结构化字段各自只表达一个维度：

| 维度                | 规范出处                                  | 用途                                        |
| ------------------- | ----------------------------------------- | ------------------------------------------- |
| 工作性质            | GitHub 原生 Issue Type                    | 这是功能、缺陷还是任务                      |
| 影响范围 / 工作方式 | Labels                                    | 影响哪些领域、采用什么工作方式              |
| 当前阶段            | Project Status                            | 任务处于 Backlog、Ready、实施、评审还是终态 |
| 交付目标            | Milestone                                 | 任务是否属于一个已排期的版本或具名交付      |
| 任务关系            | parent / sub-issue、blocked-by / blocking | 分解层级与真实依赖                          |

标题只写简短、可验证的中文结果陈述；精确标识符保留原文。禁止用 `[功能]`、`[Core]`、
`[数据规范]` 等方括号前缀重复分类，也不得让机器解析标题、正文或评论来恢复元数据。

Issue 应至少说明：

- 背景
- 目标
- 非目标
- 验收标准
- 影响范围
- 关联文档

不要在正文抄 Project / Milestone / parent / blocked-by。那些字段在 GitHub 侧边栏。

### 2.1 原生 Issue Type

LaneFlow 使用组织已启用的三个 GitHub 原生类型；英文名称是平台精确标识符，不翻译或
复制成同义标签：

| Type      | 选择标准                                                 |
| --------- | -------------------------------------------------------- |
| `Feature` | 新增产品能力，或有意改变现行行为、API、数据契约          |
| `Bug`     | 当前规范契约与实际行为不一致                             |
| `Task`    | 设计、调研、文档、治理、重构、验证、依赖、发布或清理工作 |

判定顺序：非预期行为优先 `Bug`；设计、调研、文档、治理使用对应专用模板并归为
`Task`；新增 Traffic Runtime、数据规范或 Adapter 能力使用专用模板并归为 `Feature`；
其余使用通用功能或任务模板。不得为 LaneFlow 单独新增组织级 Issue Type，除非另开
治理 Issue 评估对组织内全部仓库的影响。

### 2.2 Issue Forms

仓库默认关闭 blank issue。`.github/ISSUE_TEMPLATE/` 提供：

| 表单       | Type      | 自动标签          |
| ---------- | --------- | ----------------- |
| 功能       | `Feature` | 无                |
| 缺陷       | `Bug`     | 无                |
| 任务       | `Task`    | 无                |
| 设计       | `Task`    | `work:design`     |
| 调研       | `Task`    | `work:research`   |
| 交通运行时 | `Feature` | `area:runtime`    |
| 数据规范   | `Feature` | `area:data-spec`  |
| 适配器     | `Feature` | `area:adapter`    |
| 文档       | `Task`    | `area:docs`       |
| 治理       | `Task`    | `area:governance` |

高影响变更在实现前冻结 ADR / design。文档、缺陷、调研不默认要求 G1，但实际影响达到
G1 条件时仍必须补齐设计判断。

### 2.3 Labels

Labels 不重复 Type 或 Project Status。Issue 进入 `Ready` 前至少有一个 `area:*`；跨层
任务同时使用多个 area 标签，不创建 `cross-layer` 标签。

领域标签：

- `area:runtime`
- `area:compiler`
- `area:static-network`
- `area:spatial`
- `area:scenario`
- `area:data-spec`
- `area:adapter`
- `area:authoring`
- `area:example`
- `area:docs`
- `area:governance`
- `area:ci`
- `area:release`

工作方式标签：`work:design`、`work:research`、`work:verification`、`work:security`。
`dependencies`、`github_actions`、`rust` 只作为 Dependabot / PR 集成元数据，不是 Issue
必填分类。完成 Type 迁移后，Issue 不再使用 `feature`、`bug`、`enhancement`、
`documentation` 表达工作性质。

调度标签：`needs:quiet-window` 表示任务运行时须占用安静测量窗口，与 `work:*` 可以并用；
规则见 `development-gates.md` §5.1（#1280）。

由于 PR 没有原生 Issue Type，已有 `feature` / `bug` PR 标签暂时保留，但不得再添加到
Issue；本次迁移只从 Issue 移除它们。`enhancement` / `documentation` 在确认没有 PR
使用后删除。

既有标签按下列单一映射迁移：`core-runtime` → `area:runtime`、`data-spec` →
`area:data-spec`、`adapter` → `area:adapter`、`governance` → `area:governance`、
`docs` → `area:docs`、`design` → `work:design`、`research` → `work:research`。

### 2.4 关系与交付目标

- parent / sub-issue 表达任务分解；父任务本身不自动阻塞子任务。
- blocked-by / blocking 只表达阻止当前 Gate 前进的真实依赖；不要用状态标签代替。
- Milestone 表达已排期的版本或具名交付。Backlog、调研与尚未排期的工作可以没有
  Milestone；承诺进入具体交付的工作必须设置。

默认一个 Issue 一个完成它的 PR。PR body 使用 `Closes #<issue>`。仓库打开
linked PR 合并后自动关闭 Issue。未完成验收时拆 follow-up Issue。

## 3. Project 规则

GitHub Project 用于管理当前状态。推荐列：

- `Backlog`：G0 未通过，或尚未排期。
- `Ready`：G0 完成；G1 已接受或不适用；至少有一个 `area:*`；没有开放 blocker。
- `In Progress`：G2 已记录，且已有 assignee。
- `In Review`：用于关闭 Issue 的 PR 已打开。
- `Done`：Issue 以 `Completed` 关闭。
- `Cancelled`：Issue 以 `Not planned` 或 Duplicate 关闭。

Project 不设置 `Blocked` 状态；阻塞由 GitHub 原生 blocked-by 关系实时派生。内置字段
启用 `Type`，自定义单选字段使用：

- `Priority`：`P0`、`P1`、`P2`、`P3`。
- `Design gate`：`N/A`、`Required`、`Accepted`。

Priority 含义：`P0` 是需要立即处理的安全、数据损坏、主干或发布阻断；`P1` 是当前
Milestone 关键路径；`P2` 是已排期但非关键路径；`P3` 是机会性 Backlog。没有排期
判断时字段可以暂空，不能用 Priority 代替 Status 或 Milestone。

LaneFlow Project 的规范工作项是 Issue。自动添加只匹配
`repo:illusion-tech/laneflow is:issue`；PR 通过 Issue 的 Linked pull requests 关联，不再
把新 PR 作为独立状态卡。历史 PR 卡片可分批归档，不在迁移中突然删除。

## 4. Milestone 规则

Milestone 用于表达版本边界，而不是单个大任务。每个 Milestone 应有明确的完成定义，
并由一组 Issue 组成。

## 5. 分支规则

推荐分支命名：

- `feature/<issue-id>-<short-name>`
- `fix/<issue-id>-<short-name>`
- `docs/<issue-id>-<short-name>`
- `design/<issue-id>-<short-name>`
- `adapter/<issue-id>-<engine-or-topic>`

`main` 应保持可发布或至少可演示状态。所有非平凡变更应通过 PR 合入。

### 5.1 分支与工作树清理

分支生命周期以合并终局为界：已合并 PR 不保留远端 head，任务终局后不保留本地
分支与临时工作树。

平台自动删除：仓库设置 `delete_branch_on_merge` 保持 `true`，PR 合入后由
GitHub 自动删除其远端 head 分支。设置以仓库 Settings 实际值为准，治理任务经
API 复核（#1379）。

删除以任务终局为前提，终局是以下两种状态之一：

- **合并终局**：关联 PR `state=MERGED`（经 API 读取）。Merge Queue 最终 Rebase
  使 PR head 与 `main` 提交 SHA 不同，`git branch --merged` / `git branch -d`
  判不出已合并；因此 git 侧优先 `-d`，PR 已 MERGED 而 `-d` 被拒时凭 GitHub
  真值使用 `-D`。不得只用 git 包含关系判定“未合并”。
- **被拒、被替代终局**：PR 被拒绝、关闭未合并或被替代 PR 取代而任务终局时，
  直接删除，不要求先建归档。

满足以下全部条件时，Agent 可不经逐次请示删除分支与工作树：

1. 终局状态成立（上述之一）。
2. 删除前核对：
   - 分支当前 tip 与关联 PR 的最终 head 一致；tip 上存在未进该 PR 的本地提交
     时，先单独处理这些提交（推送、迁移或交维护者裁决），不得随分支删除丢弃。
   - 目标分支不是任何 open PR 的 head 或 base；删除开放 PR 的 base 会连带
     关闭子 PR 并锁定 base。
   - 工作树 `git status` 干净；存在 untracked 文件时先列明并确认。
   - 归档物（`git bundle`、证据目录、`fuzz-archive-*` 等）永不进入清理范围。
3. 任务作用域：自主清理限于本任务创建的分支与工作树；不是本任务创建的对象
   （他人分支、其他工具的工作树、维护者搁置分支）一律不动。存量批量清理由
   维护者发起。
4. 其他含未进 `main` 提交的终局分支（如研究分支）是否归档后删除由维护者
   裁决。
5. fail-closed：任一条件无法核实时不删除，改为报告待裁决清单；不得推断
   “看起来没人用”。

清理时机是任务终局（合入 `main`，或被拒/被替代后关闭）且 GitHub 侧收尾
（关单、回执完成）之后。

## 6. PR 规则

每个 PR 应：

- 关联一个 Issue，body 使用 `Closes #<issue>`。
- 明确本次变更范围和明确不做范围。
- 说明是否影响 Traffic Runtime API、数据格式、Adapter 协议或依赖。
- 记录测试、构建和文档检查结果。
- 记录已知风险。

不得用父任务标题合入只覆盖部分能力的实现。commit footer 使用 `Refs: #<issue>`，
不要为了关单把每个 commit 写成 `Closes`。

普通 GitHub Review 继续用于协作，但不由自定义 Check、受信名单或 reaction 计数。
未解决对话由 GitHub 原生规则拦截。不要在 PR 里抄 SHA 或 thread 计数。

fork / cross-repository PR 必须把最终 patchset 迁到同仓 PR。

### Copilot repository instructions

`.github/copilot-instructions.md` 只作为提示层，必须保持薄包装，转读 `AGENTS.md`、
`.agents/` 和 `docs/`。它不能替代 CI、Checks 或 GitHub 实时元数据。

## 7. PR 合并策略

LaneFlow 默认通过合并队列（Merge Queue）将 PR 合入 `main`，队列最终使用 **Rebase**。

原因：

- 保持 `main` 历史线性、清晰。
- 保留 PR 内各 commit 的 Conventional Commits 标题。
- 在最新 `main` 与队列前序变更的真实组合上重新运行 required checks。
- 避免只因 `main` 前进而要求其他 PR 手工 rebase。

`main` 的队列配置：

| 参数                                | 值         | 目的                                          |
| ----------------------------------- | ---------- | --------------------------------------------- |
| `merge_method`                      | `REBASE`   | 保持线性历史                                  |
| `grouping_strategy`                 | `ALLGREEN` | 每个进入合并组的 PR 都必须满足 checks         |
| `max_entries_to_build`              | `2`        | 排队 PR 并行验证（speculative），提高队列吞吐 |
| `min_entries_to_merge`              | `1`        | 单个已就绪 PR 不等待额外成员                  |
| `max_entries_to_merge`              | `2`        | 每轮最多两个 PR 写入 `main`                   |
| `min_entries_to_merge_wait_minutes` | `0`        | `min=1` 时无需额外等待                        |
| `check_response_timeout_minutes`    | `60`       | required check 超时后失败关闭                 |

启用队列时，`required_status_checks.strict_required_status_checks_policy` 必须为
`false`，但不得删除 required checks。

required status checks 固定为 `Commit message`、`Rust checks`、`Evidence fixture tests`、
`Wire toolchain audit`、`Placement fixture tests`、`Urban harness tests`、
`Dependency policy`、`Analyze (actions)`、`Analyze (rust)`，PR 与
`merge_group` 同名。九项机器检查 expected source 绑定 GitHub Actions App
`integration_id=15368`。原生 CodeQL rule 不能替代 `H_mg` 上的两个 `Analyze`。

非必查 workflow（`Fuzz`、`Schema Codegen`）同样在 `merge_group` 上触发，但按合并组
快照相对 base 的累计 diff 做路径门：纯文档合并组不执行昂贵检查，触及各自口径的
代码 / schema / workflow 变更时照常执行。门语义与失败关闭边界见 §8（#1363）。

### 7.1 日常入队与失效边界

- PR Head `H_pr` 是补丁身份，绑定 PR 级机器检查与 GitHub 原生协作状态。
- 合并组 Head `H_mg` 是集成候选身份，绑定 CI、依赖政策和适用安全扫描。
- Main Result `H_main` 是 GitHub 执行 rebase 后进入 `main` 的结果。

失效边界：PR 新 push、force-push 或冲突修复产生新 `H_pr` 时，入队资格与机器检查
按新 head 重跑。`main` 前进只废弃旧 `H_mg` 并重跑机器检查。未解决的 review
conversation 始终由 GitHub 原生规则判断。

```powershell
gh pr merge <number> --repo illusion-tech/laneflow --match-head-commit <H_pr>
```

required checks 全部通过后才可运行上述命令。检查尚未全部通过时，不得打开 PR 的自动
合并（auto-merge）开关；此时运行该命令，GitHub CLI 也会改为打开这一开关。禁止日常
`--admin`。owner bypass 的终态由 #493 独立治理；永久 bypass 不得被解释为 checks 已通过。

最终 merge method 例外必须先通过治理 Issue 修改队列 / 分支规则：

- **Squash and merge**：PR 内多个无独立意义的 wip commit，或明确要求 1 PR = 1 commit。
- **Create a merge commit**：发布分支、长期分支合流等场景。

仓库 Settings → General → Pull Requests 必须保持 **Allow rebase merging** 启用。

## 8. CI 规则

各 job 的 Rust 工具链经本地 composite action `.github/actions/setup-rust` 取得：读取
仓库根 `rust-toolchain.toml` 的 channel，安装后向 job 导出 `RUSTUP_TOOLCHAIN`，缓存键
引用同一 channel。workflow 里不写工具链版本，升级只改 `rust-toolchain.toml` 与根
`Cargo.toml`（#1564）；检查规则见 `../reference/validation-matrix.md` 第 10 节。

当前检查：

- `Commit message`：Conventional Commits 标题（description 不含 `#<数字>` Issue
  引用、无破折号分段、不超过 40 个字符）、`Refs` / `Closes`、必要时
  `BREAKING CHANGE:`，以及 AI 署名（禁止工具 `Co-authored-by`，`Harness:` /
  `Model:` 成对出现）。规则见 `../reference/commit-convention.md`。该 job 常驻执行不受路径门控制，同时承载
  文档模型检查（`check-docs` 与 `doc_checks` 模块测试）与工具链钉版检查
  （`check-toolchain-pinning` 与 `toolchain_pinning` 模块测试），因此 `xtask/data/**` 变更
  不再触发重活（#1459）。执行框架与模型目录随 `agent-run-registry` 依赖升级，按
  `Cargo.lock` 变更运行完整检查。定时与手工运行上跳过提交信息检查，原因见下文
  周期性主干全量回归（#1795）。
- `Markdown tables`：表格格式，只警告。
- `Detect path changes`：`CI` 的路径门，PR、`merge_group` 与 main push 共用
  一份过滤器。workflow 目录整体触发 Rust 检查，再用排除规则摘出已核实与
  Rust 检查无关的 workflow：只改这些文件内容的变更不跑 Rust 重活。排除只认
  普通修改，新增、删除、改名照常全量。清单是 `codeql.yml`、`evidence.yml`、
  `lust-baseline.yml`、`portable-exact-bytes.yml`、`schema-codegen.yml`。排除按
  文件算，是最终的：`ci.yml`、它直接或间接引用的本地 workflow 与 composite
  action、被 Fuzz 选测对照读取的 `fuzz.yml`，以及没有列出的 workflow（含以后
  新增或改名的）照常全量。清单与计划器注册表
  `xtask/data/ci-extra-inputs.toml` 的 `independent_workflows` 一致，两边由
  xtask 的测试核对（#1802）。
- `Rust checks` 核对前置检查和并行的四个默认测试 job、
  `Rust lint checks`、`Rust feature checks`、`Format derived check` 与
  `Web demo checks`。
  默认测试按组拆在 `Rust default tests (runtime)`、`Rust default tests (converter)`、
  `Rust default tests (compiler)` 与 `Rust default tests (rest)` 四个 job 里并行
  执行，四组正好分完默认测试的包；分组表在 xtask 里，是唯一的出处（#1464）。
  四个 job 的前置、条件与环境相同，只差 `--group` 的组名。PR 上本组没有选中
  的包时，测试步骤照常进入，xtask 什么都不做，把覆盖清单留空。依赖缓存只由
  rest 组写回：它做的是完整 workspace 构建，依赖的闭包最全。
  格式、clippy、doctest、Bevy 示例与全特性的 clippy
  在 `Rust lint checks` 里，与默认测试不在同一个 job；各 job 的
  前置与环境相同，汇总步要求静态检查 job 的结论是成功。
  PR 上按计划用 nextest 精确选择受影响包，保留原工作区的默认配置。
  每组只执行本组里选中的包；构建能否只编这些包仍由等价性证明决定，证明不了
  时按原工作区编译，再由 nextest 选测。
  两个 Urban 包和走廊 smoke 由 Evidence 负责。空计划跳过默认测试。
  选中包却没有可运行测试时，补跑完整默认套件。
  nextest 优先调度占用四槽的冲突探针和已知长用例。编译器常规档的各组
  负载在同一个测试二进制内分别调度。
  feature job 执行 `execution-evidence` 与 `motion-trace` 检查。
  runtime 或 urban-harness 受影响时运行两包的 `execution-evidence` clippy，
  runtime 受影响时运行其 `execution-evidence` 测试。
  只读运动诊断 feature `motion-trace`（#1500）默认关闭。该 job 另跑
  `laneflow-runtime` 与 `laneflow-scenario` 开启该 feature 的 clippy，并运行
  Runtime lib 中的黄灯骑界对照回归与 `signalized_corridor_yellow_trace` 集成目标
  （含开关记录一致性与预览复用记录）。
  doctest 由 `cargo test --workspace --doc --locked`
  单独覆盖（nextest 不执行 doctest）。走廊 catalog 与
  LFCA 对拍由 `laneflow-corridor-generator` 测试覆盖，不再单独跑 generator `check`。
  `schemas/road-editing/` 由独立 Codegen workflow 覆盖，不因 `.fbs` 变更拉起整仓
  Rust 测试。Bevy native example 在 Adapter/Runtime/Spatial/scenario、format、
  static-contract、static-network、compiler 或 `examples/data/` 变更时编译。
  汇总步逐组核对四个测试组的测试步骤结论：范围里有包时必须是 success，
  范围是空集时是 skipped。PR 上默认测试成功覆盖的包由四个 job 各报
  一份，汇总步按分组的固定顺序拼起来，与计划的回执比较。其余事件没有
  回执，范围是完整 workspace 时逐组核对本组报告的覆盖清单与本组在分组
  表里的全部包相同。定时与手工运行上，汇总步另核对路径门输出为真
  （#1795）。
- `Workspace default test reuse shadow` 仅在 main push 的四个默认测试 job 与
  前置判定影子都结束后发布复用影子报告，逐项核对合并组的提交、配置与实际
  通过的用例。报告
  独立于 `Rust checks`，默认测试按原路径门完整执行。它另往 job 日志写一行
  `workspace-test-reuse postjudge=…`，并把前置判定影子的结论并排写进报告。两个
  判定各自查一次合并组回执。结论行的 `prejudge_pair` 写来源是不是同一份，同一次
  运行的同一次尝试是 `same_source`；`prejudge_sample` 写两个判定合起来算不算
  样本：前置判定的 job 成功、两边都真的得出过判定（`reusable` 或 `fallback`）
  且来源相同才是，取不到证据、不适用、job 没成功、来源不同或缺失各有取值，
  报告里单列，既不计一致，也不计不一致。
  两个判定比的都是单独一个 job 里的完整默认测试。默认测试按组拆分后（#1464），
  合并组与 main 都没有这样的 job，两个影子都不适用：job 照常运行并以成功结束，
  不构建、不读日志，报告与结论行（`not_applicable`，`reason` 写明原因）写明
  不适用，不产生样本。判定按组适配之前，#1786 的样本暂停积累。
  证据规则见 `../design/ci-affected-verification-plan.md` 第 6 节。
- `Workspace default test reuse pre-judgment shadow`（#1786 第二批）在带 Rust
  改动的 main push 上与默认测试的分组 job 并行，不依赖它们。它在默认测试执行
  之前出结论：经
  Actions 查证同提交的合并组运行并取成功回执；预期证据只取自本轮，即
  `cargo nextest list` 的可执行清单与跳过数量、本步骤启动时的环境里构建与测试
  相关的变量（workflow 在调用 cargo 之前用 `env -0` 把它存成文件：回执的环境读自
  步骤头，存的是同一个位置，rustup 的代理与 `cargo run` 此后写入或改写的变量都不
  在里面；只比回执里有的那几项）、工具链与 nextest 自报的版本、runner 镜像信息、
  检出的 `ci.yml` 里默认测试步骤的命令。它不门禁；三个缓存
  步骤都只恢复、不写回。结论写进自己的 summary，并往 job 日志写一行
  `workspace-test-reuse prejudge=…`。两份判定在多次运行里一致之前，默认测试照常
  执行；判定移进默认测试步骤、可复用时只构建不执行，另行提议。
  它的步骤与环境沿用拆分前的默认检查，与 rest 组最接近；默认测试按组拆分后
  它同样不适用，见上一条。
- `Wire toolchain audit`：`xtask check-wire-audit` 与
  `xtask check-runtime-architecture`，覆盖仓库 cargo config 卫生、依赖与生成物
  钉版、workspace unsafe 边界（含 `laneflow-os-probe` 受审计例外）的 hermetic
  双特性编译与注入金丝雀，以及运行时模块架构检查（#1061）。Wire 审计与
  Schema Codegen 共用手写源码检查，扫描两个 wire 包中除各自钉版生成物外的所有
  `.rs` 文件，包括未接入模块树的文件。与 `Rust checks` 并行执行，压缩合并
  路径关键路径；非 Rust 路径变更时以 skip 模式成功完成。
- `Format derived check`：独立 job 执行 `xtask format-derived --check`（#1785）。
  触发条件与 `Wire toolchain audit` 相同，与它并行，不是 required check，
  由 `Rust checks` 核对它的结果。
- `Web demo checks`：首页演示 crate 的 wasm32 clippy 与
  `xtask check-web-demo`（#1873）。后者编译 `wasm32-unknown-unknown`、核对
  压缩后的下载体积，并在 runner 自带的 Chrome 里装载生成的模块，经公开接口
  推进 5 个种子各 6000 拍，与同一提交的原生程序逐个比较摘要。PR 计划选中
  `laneflow-web-demo` 时运行，其余事件按 Rust 路径检测；不适用时以显式 skip
  成功。它不是 required check，由 `Rust checks` 核对它的结论与核对步骤的
  结果。它只对一个场景做回归检查，不表示浏览器是受支持的平台。
- `Site checks`：`xtask check-site`（#1575）。它从锁文件安装 `site/` 的 npm 依赖并
  审计漏洞，构建网站，核对许可证、每个文件的来源、站内链接、安全策略与大小，再在
  runner 自带的 Chrome 里打开两个首页，确认演示能播放、哈希核对一致、语言可以切换。
  PR 的构建结果作为产物 `site` 保留 7 天（#1580）。PR 计划选中站点
  输入或 `laneflow-web-demo` 时运行，其余事件按 `ci.yml` 的 `rust` 与 `site` 过滤器；
  不适用时以显式 skip 成功。它不是 required check，由 `Rust checks` 核对。规则见
  `dependency-security.md` 第 9 节。
- `Evidence fixture tests` 与 `Rust checks` 的 workspace 步分别负责专项和其余测试
  （#1108）。在 PR 上，计划分别选择 urban-harness 与 urban-generator 两包的完整
  测试，以及 bevy 的 `corridor_traffic_smoke` 目标。`RUSTC_WRAPPER` 与 sccache
  接线同默认测试的四个分组 job。
- `Placement fixture tests`：`placement-fixtures` 是空 feature，开启时全量重跑
  运行时、情景包与 junction-generator 以护栏 feature 副作用，用来编译并执行
  “已经在路上”的回归：
  `cargo clippy -p <crate> --all-targets --locked --features placement-fixtures -D warnings`
  与 `cargo nextest run -p <crate> --locked --features placement-fixtures`
  各跑三个包。PR 计划选中三包之一时，完整运行这两步（#748 P3）。
- `Urban harness tests`：`cargo nextest run -p laneflow-urban-harness
  --features adapter`。PR 计划选中 urban-harness 时运行。
- `Dependency policy`：根 workspace 与 fuzz 包的 cargo-deny，以及 fuzz 锁文件跟随
  根锁文件的检查（`xtask check-fuzz-lockfile`，规则见 `dependency-security.md` §5.2，
  #1734）。
- `Analyze (actions)` / `Analyze (rust)`：advanced CodeQL。PR 与 merge_group 上由
  `Detect CodeQL paths` job 判定适用源代码路径（与 Rust 路径过滤器同口径，
  `tools/**` 精确到实际输入，另含 `fuzz/**` 与 `.github/codeql/**`），无适用路径时
  两个 job 以显式 skip 模式成功完成，且 PR 的 skip 分支另上传不含告警的 SARIF
  以满足原生 `code_scanning` 规则（仅 `pull_request` 事件，不构成扫描证据），
  检测失败时失败关闭；main push、每周调度与手工 dispatch 恒全量
  （#1283、#1293、#1298、#1302）。事实源见 `security-scanning.md`。
- `Fuzz`：八路 Input fuzz 有界 campaign（nightly 与 cargo-fuzz 0.13.2 钉版，PR
  默认 300 秒、`workflow_dispatch` 可选 1800）。PR 是否触发由 workflow 级
  `pull_request.paths` 决定（九个 wire / format / compiler / static / runtime 相关
  crate、`schemas/road-editing/`、`schemas/runtime-snapshot/`、`fuzz/**` 与本
  workflow 文件）；merge_group 由 `Detect fuzz path changes` job 按合并组快照相对
  base 的累计 diff 判定同口径路径，纯文档合并组 job 级跳过、不分配 runner；
  检测失败或输出缺失时失败关闭——照常全跑，不静默跳过；`workflow_dispatch`
  恒全量（#1363）。非必查。
  两个共用 job 并行准备。一个执行一次全目标 AddressSanitizer 构建，另一个执行
  harness 自测、全目标 Clippy、种子生成及启动器构建。两者均成功后，八路任务
  按制品 ID 下载该次运行的构建和输入，核对源码、锁文件、工具链、二进制摘要
  和初始语料，再独立执行各自的目标并发布语料、日志与回执。
  PR 与合并组的 CI 计划 job 同时发布 Fuzz 选测对照。首批核对注册表中登记的
  Cargo 测试目标和私有模块，Fuzz 的字面量嵌入及已登记的跨包输入优先计入范围。
  报告逐文件记录候选范围和原因，读取失败或缺少输入依据时记录全量回退。
  八路任务由现行 Fuzz 路径门调度。
- `Schema Codegen`：钉版 flatc 的 Ubuntu / Windows 精确代码生成与 unsafe 边界
  检查、生成 Rust 绑定编译，以及 Cross-language LFRE writer fixtures 字节对拍。
  PR 与 main push 是否触发由 workflow 级 `paths` 决定（schemas、两个 wire crate、
  Cargo 清单 / 锁、xtask 源码、工具链、`.github/**` 与 crosslang 工具 / fixture）；
  merge_group 由 `Detect codegen path changes` job 按累计 diff 判定同口径路径，
  纯文档合并组不拉起 Windows runner 与 crosslang 构建；检测失败时失败关闭——
  照常全跑（#1363）。定时与手工运行不看路径门（#1795）。非必查。

  线格式或编译输出升级后的派生值由
  `cargo run --locked -p xtask -- format-derived --check` 统一只读复核；
  `--write` 经同一生产 writer 重建 portable fixture 与运行时固定窗口摘要，
  并同步各 fixture 的 `bindings.txt`、wire 生成物 SHA-256 源码钉版。
  该命令不替代上述固定 flatc clean-regeneration。
- `PR verification plan` 按 PR 合并快照对其 base 父提交的完整差异生成计划
  （#1464）。base 取合并快照自身，不取事件载荷的 `pull_request.base.sha`：载荷
  可能滞后于 base 分支，滞后时会把两次提交之间合入主干的变更算进本 PR（#1641）。
  成员 `Cargo.toml` 按内容分级，计划器之外的 xtask 源码以 xtask 包为种子
  （#1784），规则见 `../design/ci-affected-verification-plan.md` 第 6 节。
  计划在 Actions summary 记录逐文件归类、受影响包、任务与回退原因。`Rust checks`、
  Evidence、Placement 与 Urban 四个 required job 核对计划与实际工作步骤的结果，
  workspace 默认测试还核对成功覆盖的包。计划计算失败时选中全部八项，
  发布失败、任务漏跑或结果不符会使对应检查失败。其余任务继续做影子对照。
  部分执行时，只有候选 Cargo 构建图保留了所选包的默认目标及其传递配置才收窄构建。
  核对未通过时仍用完整工作区编译，由 nextest 执行所选包的测试。
- `Shadow plan` 在 merge_group 上独立计算计划并报告差异。PR 和合并组生成
  计划前均核对注册表与全仓 `include_str!` / `include_bytes!` 输入，发现
  差异则回退全量。合并组的影子 job 非必查，排在 `Rust checks` 与四个专项
  job 之后，同一份 summary 里追加逐任务影子回放（#1803）：读本次运行各
  job 与步骤的结论，逐任务并列现行执行、候选选测、候选复用与差异原因，
  并把任务分成只由文件树与固定配置决定、需要额外证明、必须现场执行三类。
  现行执行连 job 的结论和步骤的先后一起读。job 成功结束而任务的步骤都被
  跳过，或任务在出事的那一步之前就被跳过，是路径门跳过；job 里有步骤先
  失败或取消、任务排在它后面而被带过，是没执行到；任务自己出事、后面的
  步骤没执行到，是没跑完，不记作全量一致；步骤组只跑了一部分，是部分
  执行。没执行到、部分执行与确认不了的一样比不了。默认测试分摊在四个并行的
  job 上，每个 job 各有自己的结论，原样保留，计数也按 job 计。候选跳过的
  任务里现行执行没有成功的记为漏选，分摊的任务有一个 job 没成功就算；候选
  收窄而现行全量执行失败、超时或取消的记为覆盖未证实，要有 job 的失败已经
  证实落在被省掉的包里才改记漏选，别的 job 没执行到或确认不了不改变已确
  认的漏选。有一个 job 没执行到、部分执行或确认不了，证据就不完整，出事的
  job 另有定论也算没跑完。四个 job 都成功结束而测试步骤都被跳过，是非
  Rust 变更的正常结果。四组的 job 条件不读路径门，整个 job 被跳过不是路径
  门的结果；四组共用同一个测试步骤条件，有的 job 的步骤被跳过而别的 job
  执行了的记录也不该出现。出现这两种情况时，那个 job 按确认不了处理：候
  选要跑是比不了，候选不选时已确认的漏选照报，这次运行同样不计入样本。任
  务的差异由各 job 的差异合成，与 job 的排列无关。有覆盖未证实、没跑完或
  比不了的任务的运行不计入零漏选的有效样本。计划给任务列的包是触发范
  围，执行范围能按包裁剪的任务才会
  收窄；Wire 审计扫描整个 workspace，选中就是全量。回放确认不了现行执行
  时只列候选选测，不让 job 失败。第一批没有回执来源，候选复用一律不
  复用。回放结论另压成一行写进 job 日志（`queue-replay plan=… tasks=…`，
  各差异的计数与 summary 第一句出自同一份，漏选连任务名一起报；读不到现
  行执行或计划本身算不出来时只有 `unavailable` 与原因，后者 `plan=failed`），
  供按数量数样本时从接口读取。合并组上每次运行都有这一行，缺行按异常查；
  summary 只在网页上渲染。merge_group 和 main
  push 按原 Rust 路径门决定是否运行完整默认套件和各专项；定时与手工运行恒
  执行完整套件，见下文周期性主干全量回归。

除 `Evidence`、`LuST baseline` 与官网的发布工作流（均无 `pull_request` 触发）外，各 workflow 均设
`concurrency` 分组：`pull_request` 事件按「workflow 名 + PR 号」分组，推送新 head 即取消同 PR 未完成的
旧运行；merge_group、push、调度与手工事件以 `run_id` 兜底分组（唯一），永不互相
取消——merge queue 的每个候选必须完整执行检查，安全基线运行不受 PR 推送影响
（#1463）。

证据类测试（测量窗口 / 多进程独占测量）以 `#[ignore]` 移出常规检查，由
`Evidence` workflow（`schedule` + `workflow_dispatch`，钉版 nextest
`--run-ignored ignored-only --no-capture`）每日运行并可手动触发；不参与合并检查（#748）。
它运行在共享 runner 上，不构成安静测量窗口，其中的时间数字不算正式结果
（`development-gates.md` §5.1）。它还执行编译器常规档全部负载组的完整场景，承担 ADR 0035 §6
交给定时任务的部分；该用例核对发射结果与账本峰值，不测量时间。

固定 LuST 路网上的转换基线由 `LuST baseline` workflow（`schedule` +
`workflow_dispatch`）每周运行两次，不参与合并检查（#1756）。它运行转换器 lib 中的全部
按需测试，只排除手动生成诊断清单的一条（#1799）。其中四条基线测试记录转换成功的来源组数、
各拒绝类别的来源组数等数字，其余各条核对全网验收、人口和具名路口等固定来源上的结果；
结果与入库数字不一致即失败；转换器改进使数字变化时，在同一个 PR 里更新。每次运行按
固定提交号从上游检出来源，并以 `cache-mode: none` 禁止读写 Actions 缓存。PR 可能影响
转换结果时，合并前选择其分支手动触发。定时运行失败后，在其间的提交上建临时分支，逐个
选择这些分支手动触发，找出引起变化的改动。各条测试的内容见
`../../tools/laneflow-lust-converter/README.md`。

周期性主干全量回归（#1795）由 `CI`、`Schema Codegen` 与 `Portable exact bytes`
三个 workflow 的 `schedule` 与 `workflow_dispatch` 承担：每周日 21:37 UTC（周一
06:37 JST）对 `main` 各运行一次，也可以对任意分支手动触发，不参与合并检查。
设计合同把它列为恒全量的场合（`../design/ci-affected-verification-plan.md`
第 6 节），用来发现选测规则遗漏与环境变化。定时与手工运行不看路径门。`CI` 在
这两类事件上跳过路径检测，`rust`、`bevy` 两个输出恒为真，下游按「非 PR 事件且
`rust` 为真」执行完整套件，不生成验证计划；`Rust checks` 的汇总步核对两个输出
为真、默认测试步骤实际执行成功，否则运行失败。提交信息检查在这两类事件上
跳过：没有新推送的提交，`check-commit-messages` 也不支持从中推导提交区间。
缓存仍只在默认分支写。定时运行失败后，处理办法同 `LuST baseline`：在其间的
提交上建临时分支，逐个选择这些分支手动触发，找出引起变化的改动。CodeQL 有
自己的每周调度，不在这组回归里。Fuzz 保留 PR、合并组和手动触发，不纳入本次
每周回归。

官网由 `Site release` workflow（只有 `workflow_dispatch`，只接受 `main`）发布，它调用
可复用的 `Site publish` workflow 写发布记录并部署到 GitHub Pages（#1580）。两者不参与
合并检查，合入 `main` 不触发发布。规则见 `../design/website.md` 第 9 节，操作步骤见
`../guides/website-release.md`。

GitHub CodeQL、Secret Scanning 和 Dependabot 见 `security-scanning.md`。

### 8.1 本地验证口径

本地复现 `Rust checks` 与 `Placement fixture tests` 的测试执行时，使用与 CI 钉同版本的
`cargo-nextest 0.9.145`（官方 release asset，URL 与 SHA-256 见 `ci.yml`）：

```powershell
cargo run --quiet --locked -p xtask -- run-workspace-tests '*'
cargo nextest run -p laneflow-runtime --locked --features placement-fixtures
cargo nextest run -p laneflow-scenario --locked --features placement-fixtures
cargo nextest run -p laneflow-junction-generator --locked --features placement-fixtures
```

`cargo test --workspace --locked`（libtest）可作备用测试方式，但行为不同：同进程线程模型下
`laneflow-runtime` 的 `RESOURCE_TEST_LOCK` 会把资源探针类测试串行化，套件墙钟显著变长。
该锁保留——libtest 路径的测试正确性依赖它；本地并行测试使用 nextest。

开发中需要尽快得到反馈时，可以用 `quick` 配置跳过已登记的慢用例：

```powershell
cargo nextest run --profile quick --locked -p laneflow-runtime
```

`quick` 定义在 `.config/nextest.toml`，只排除登记为耗时 10 秒以上的用例，其余用例与默认配置
相同。名单之外的用例超过 10 秒时，输出中标为 `SLOW`，但不会因此失败；机器繁忙时会多标出一些
用例，须单独执行确认耗时。快速测试只用于开发中的反馈，不能代替提交 PR 前的验证，也不作为
配置档资格验证的依据（[ADR 0035][adr-0035] §6）。CI 与 `run-workspace-tests` 不使用 `quick`。

证据类测试不在本地常规运行；需要时按 `Evidence` workflow 的命令执行（钉版 nextest
`--run-ignored ignored-only --test-threads 1 --no-capture` 加 `-E` 过滤）。

### 8.2 偶发失败 triage

CI 失败不等于真回归，也不得默认当偶发放过。判读与处置按以下规则执行；签名判读
入口见 `../reference/validation-matrix.md` 第 8 节：

1. **分诊**：先按签名对照表判读失败面，按三类处置：
   - **谓词吻合**：命中已知签名且行内匹配谓词逐项吻合，偶发裁决成立，按第 2 条留档后
     重跑放行；
   - **待裁决**：命中无谓词（未归因）签名，事件**保持阻塞**，由维护者依现场数据与探针
     输出显式裁决（裁决记录进追踪 issue）后才可重跑放行；同签名重复命中不予裁决，
     升级真回归；
   - **真回归**：谓词外命中、未入表签名一律按真回归处理，**必须修复后合入，不得重跑
     放行**。

   任何情形都不得无留档放行。
2. **留档**：重跑放行前必须把失败日志片段（断言行、现场数据行与 run 链接）贴进
   对应追踪 issue。不留档的重跑等于销毁证据，禁止执行。
3. **取证优先**：命中已探针覆盖的签名时，直接读探针现场数据（如 `[digest-probe]`、
   `[tick-ledger]`）归因，不再做无探针盲跑循环；探针不足时按 #797 / #893 范式补
   留置探针后转自然取样。
4. **修复要求**：优先结构性隔离（#791 / #795 / #796 先例），不放缩真实断言、不为
   偶发叠加双轨隔离。修复完成以「连续 ≥10 次全量全绿」为准，重跑通过不算修复。

## 9. Release 规则

每次 Release 应说明版本目标、新增能力、修复、breaking changes、Traffic Runtime API 版本、
数据格式版本、Adapter 兼容情况和示例项目状态。公开发布前按 `security-scanning.md`
与 `dependency-security.md` 重新验证。

[adr-0026]: ../adr/0026-merge-governance-rebuild.md
[adr-0027]: ../adr/0027-retire-external-review-check.md
[adr-0035]: ../adr/0035-compile-limits-and-resource-ledger.md
