+++
schema_version = 1
id = "governance-security-scanning"
kind = "governance"
status = "active"
revised_date = "2026-12-25"
summary = "规定安全扫描的期望配置与发布边界。"
scope = "LaneFlow 仓库的 Code Scanning、Secret Scanning、Dependabot 状态审计与公开发布阻断"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/451", "https://github.com/illusion-tech/laneflow/issues/56", "https://github.com/illusion-tech/laneflow/issues/88", "https://github.com/illusion-tech/laneflow/issues/1574", "https://github.com/illusion-tech/laneflow/issues/1779", "https://github.com/illusion-tech/laneflow/issues/1781"]
+++

# 安全扫描基线

<a id="applicability"></a>
## 适用边界与依据

关联 Issue： `#88`、`#56`、`#451`、`#1779`、`#1781`

## 1. 目标

本文定义 LaneFlow 的最小安全扫描基线，回答以下问题：

- 哪些 GitHub 安全能力必须启用。
- “零告警”“未配置”“已禁用”“无分析”和“不可用”如何区分。
- PR 合并与公开发布前需要哪些证据。
- 哪些依赖安全与许可证职责继续由 `#56` 承担。

GitHub 仓库设置和实时告警属于平台状态，不由仓库文件直接声明。文档只定义期望状态与判断规则；每次变更仍须通过 Issue、PR 和 GitHub API 保存可追踪证据。

## 2. 基线配置

### 2.1 Code Scanning

LaneFlow 使用仓库内 `.github/workflows/codeql.yml` 的 GitHub CodeQL advanced setup。#451 Related PR #452
合入后，default setup 已切换为 `not-configured`，advanced workflow 已启用，并在 exact `main` 的手工
dispatch 中完成 actions/rust 双语言 job 与 analysis；候选文件或历史 default analysis 不能替代该 active
setup identity。冻结配置为：

- 显式分析 `actions`、`rust` 与 `javascript-typescript`，使用 `default` query suite、GitHub-hosted Ubuntu runner 和
  `none` build mode。
- init 步骤带 `config-file: ./.github/codeql/config.yml`（#1781）：不指定查询套件，仍为
  `default`；`paths-ignore` 把测试类路径排除出分析——`**/tests/**`（含包根下的集成
  测试目录）与 `**/tests.rs`。依据是 #1779 的对照测量：排除测试类路径后 `Analyze`
  步骤中位耗时少约两成，SARIF 结果与基线逐条相同；基线的全部结果都在
  `tools/laneflow-lust-converter`，已按误报处置。这两条模式只匹配测试代码：集成测试
  目录、Cargo 测试目标的根文件、只经 `#[cfg(test)]` 引入的模块，落地时逐个核对并记在
  #1781。按文件名后缀排除的 `**/*_tests.rs` 不采用：它只多占 Rust 源码字节的 2%，
  却会带走名字像测试的生产模块。再排除 `tools/**`、`xtask/**`、`fuzz/**` 会丢掉基线
  的唯一结果，同样不在基线内。路径检测过滤器不随之收窄：只改测试类路径的 PR 照常
  触发分析；配置文件自身列在过滤器里（`.github/codeql/**`），只改它的 PR 与合并组
  必须真实分析。
- workflow 覆盖 targeting `main` 的 `pull_request`、`main` 的 `push`、每周调度、手工
  dispatch 和 `merge_group/checks_requested`；矩阵检查名称固定为 `Analyze (actions)` 与
  `Analyze (rust)`。PR 与 `merge_group` 上按累计差异做适用源代码路径检测（#1283）：
  两个 job 恒运行并报告 required check，差异不含适用源代码路径时以显式 skip 模式成功
  完成并在日志记录理由，路径检测失败时失败关闭变红；`pull_request` 事件的 skip 分支
  并为两个类别各上传一份不含告警的 SARIF（`tool.driver.name` 为 `CodeQL`，`category`
  与真实分析一致，run 内写明未执行分析与 workflow 运行链接，生成或上传失败时 job
  红；`merge_group` 不上传），`main` 的 `push`、每周调度与手工 dispatch 恒全量分析。
  适用源代码路径以 `.github/workflows/codeql.yml` 的过滤器为准，
  与 `ci.yml` 的 Rust 过滤器同口径；`tools/**` 与 `xtask/**` 两侧精确到实际输入
  （CodeQL 侧只含 `.rs`——rust 库不含其他文件；CI 侧 tools 另含 Cargo 清单与
  锁文件及 tests/fixtures/evidence/licenses 内的嵌入与测试数据，xtask 另含
  Cargo 清单），依据全仓 100 目标编译期嵌入清点（#1293、#1298）。xtask/data
  的工具链钉版豁免清单与文档检查数据不再触发重活：其校验由常驻 `Commit message`
  job 承载（命令检查加 toolchain_pinning / doc_checks 模块级测试，#1459）。
  `crates/**`、`examples/**` 维持目录级：crate README 被 lib.rs 嵌入进
  doctest，examples 的 config/data 被工具测试嵌入。另含 `fuzz/**`（CodeQL 的
  rust 库按仓库全部非测试 Rust 文件构建，fuzz 独立包不在 workspace 但在扫描范围内）。
  过滤器是枚举输入的白名单，宁可多跑不少跑；但未列入清单的路径**不会**自动
  回退到全量——路径检测成功而无匹配时，重型检查照常跳过。目录级条目
  （crates/examples）内的未知新输入由目录通配兜底触发全量；`**/tests/**` 与
  `**/fixtures/**` 全局条目兜底测试数据类新位置；其余新增编译期嵌入位置必须
  在引入时同步补过滤器条目（#1299 评审更正）。
- `javascript-typescript` 分析对外网站的 `site/`（#1574，由 #1575 接入）。它与另外两种语言遵守
  同一套规则：PR 与 `merge_group` 的差异含适用路径
  时实际分析；不含时以显式 skip 模式完成，并在 PR 上传不含告警的 SARIF；路径检测失败时失败
  关闭；`main` 的 `push`、每周调度与手工 dispatch 恒全量分析。它的适用路径单独判定，覆盖
  `site/**` 中的 JavaScript 与 TypeScript 源码、清单与锁文件，以及本 workflow 与 CodeQL 配置。
  第 3 节与第 4 节对 `actions`、`rust` 的证据和阻断要求同样适用于它。它是单独的 job，不新增
  required check：必查的 `Analyze (actions)` 等待并核对它的结果，应分析而没有成功时一并失败。
- `actions/checkout` 与 `github/codeql-action` 使用完整 commit SHA pin，并由 Dependabot
  GitHub Actions updates 跟踪；更新后仍须完成安全与 Merge Group 验证。
- `github/codeql-action` 是只在 GitHub-hosted CI runner 执行的工具依赖，不进入 LaneFlow runtime、
  library 或发布分发物。#1822 于 2026-12-23 核验当前 pin
  `536ab0cf61cdc964bbc218ac93b5274e7c297b2c`（`v4.39.7`；`init`、`analyze` 与 `upload-sarif`
  必须同版本，三行同钉该 commit；`upload-sarif` 行自 #1302 起用于 skip 分支上传）：official
  repository 的 annotated tag `v4.39.7`（tag object
  `faf3e3d1797bc5b1e86869552ce4a683cbc8d678`）peel 至该 commit，来源为
  [GitHub 官方仓库][codeql-action]，该 revision 的
  [许可证为 MIT][codeql-license]。
  当日 upstream advisory 核验：
  [GHSA-r4rr-x8p7-qv2x][codeql-advisory-r4rr]
  （high，2026-12-14 公布）公布受影响范围为 `>= 4.0.0 and < 4.39.7` 与 `< 3.39.7`，不包含
  `v4.39.7`；上一版 pin `v4.39.6` 落在该范围内。该公告当日未出现在全局 advisory API 索引
  （返回 404，未按零覆盖解释），范围取 repository advisory；
  [GHSA-vqf5-2xx6-9wfm][codeql-advisory-vqf5]
  公布受影响范围为 `>= 2.26.11, < 3.0.0` 与 `>= 3.26.11, <= 3.28.2`，不包含 `v4.39.7`；
  [GHSA-g36v-2xff-pv5m][codeql-advisory-g36v]
  当日仍未出现在全局 advisory API 索引（返回 404，未按零覆盖解释），维持 repository advisory
  公布的受影响范围（`CodeQL runner < codeql-bundle-20210304`，止于旧 CodeQL runner），同样不包含
  `v4.39.7`。当日仓库侧三类开放告警（code scanning、Dependabot、secret scanning）均为 0，
  Dependabot security updates、secret scanning 与 push protection 均为 enabled，default setup
  为 `not-configured`。
  `4.39.6 → 4.39.7` 是一次 patch 升级，也是安全修复版，release note 记三项变化。其一，修复
  `GHSA-r4rr-x8p7-qv2x`：传给 `init` 的 `registries` 与 `external-repository-token` 令牌可能经
  后续 job 步骤、调试制品或 Actions 缓存泄露，经 `GITHUB_TOKEN` 环境变量传递的默认令牌不受
  影响。本仓库的 `init` 只传 `build-mode`、`languages` 与 `config-file`，两种语言的 build mode
  均为 `none`，不满足触发条件，没有需要轮换或清理的暴露面。其二，调试制品与 overlay analysis
  只在 CodeQL CLI 2.27.7 及以上可用，对应 CodeQL CLI 的
  [GHSA-xxjw-29hm-5vc9][codeql-cli-advisory-xxjw]（high，受影响范围 `>= 2.5.6, < 2.27.7`）。
  其三，默认 CodeQL bundle 升至 2.27.7。对本仓库的 `init`、`analyze` 与 `upload-sarif` 用法
  无其他影响，无 breaking change；最低 CodeQL bundle 2.20.7 的要求已由 `v4.39.0` 引入，本仓库
  advanced setup 不受影响；不改变 `none` build mode 与 Ubuntu x64 runner 的适用性。这是有日期的
  upstream metadata 审计，不等于永久零漏洞；pin 更新仍须重新核验来源、许可证、advisory 与
  分发边界。
  前序 pin 只保留为历史审计，不再表示当前 pin：#1767 于 2026-12-14 核验的
  `819595899d1cfe1cc8699600736abce75d59edb3`（`v4.39.6`）、#1627 于 2026-11-30 核验的
  `915412ff23e8b7659517e607487dbeae018f2934`（`v4.39.5`）、#1316 于 2026-11-09 核验的
  `33d7b85da1a04171e211befe2c739303b9a4c066`（`v4.39.3`）、#1077 于 2026-10-26 核验的
  `9b3254085494b55a0f7c4c2b3d2d52cc712ce370`（`v4.39.1`）、#989 于 2026-10-21 核验的
  `6f2ac81f5cd81fe351a197ba0b00d91d03cd2aee`（`v4.39.0`）；更早的 #891（`v4.38.3`，2026-10-12）、
  #784（`v4.38.2`，2026-09-29）、#737（`v4.38.1`，2026-09-21）、#660（`v4.38.0`，2026-09-14）、
  #553（`v4.37.9`，2026-09-01）与 #485（`v4.37.8`，2026-08-24）的核验记录见各自 Issue。
- `main` ruleset 的原生 `code_scanning` rule 继续约束普通 PR：分析未配置、仍在运行或发现
  `high` / `critical` security alert 时阻断合并。原生规则要求的“结果存在”由 skip 分支
  上传的不含告警 SARIF 满足（#1302）：该上传不是扫描证据、不能替代包含适用源代码的
  PR 的实际分析，也不改变告警阈值；上传结果带 `skip` 标记与 workflow 运行链接，可与
  真实分析区分。
- GitHub 明确说明原生 code-scanning merge protection **不适用于 Merge Queue groups**；
  `H_mg` 因而必须由 required status checks 等待上述两个 advanced workflow 矩阵 job，不能把
  原生 rule、PR Head 或合并后的 `main` 分析当作队列证据。

#451 以两阶段完成迁移：Related PR #452 先部署最终 workflow；合入后保存 default setup / workflow state
before，禁用 default setup，并在 `main` 手工 dispatch，actions/rust 的 job 与 analysis 成功后，advanced
setup 成为队列 activation baseline。后续 Delivery canary 仍须事务式修改 Ruleset 与 repository queue
设置，并用真实 `H_mg` 完成合并前 canary；主线 dispatch 不是 Merge Queue 证据。

Merge Queue 的 required status checks 固定为：

- `Commit message`
- `Rust checks`
- `Evidence fixture tests`
- `Wire toolchain audit`
- `Placement fixture tests`
- `Urban harness tests`
- `Dependency policy`
- `Analyze (actions)`
- `Analyze (rust)`

机器检查绑定 GitHub Actions App expected source（当前 `integration_id=15368`），并在真实 `H_mg` 上合并前
完成。expected source 能拒绝其他 App 或用户提交的同名 status，但不能区分同一 GitHub Actions App 下的
不同 workflow。修改 required workflow 时仍须检查 workflow 来源与实际 Check Run；不得把 App 绑定写成
workflow 级防伪。

GitHub 官方说明见 [Code scanning merge protection][merge-protection]、
[CodeQL workflow configuration options][code-scanning-workflow]、
[Advanced setup][code-scanning-advanced-setup]
和 [Managing a merge queue][merge-queue]。

### 2.2 Secret Scanning

以下免费公开仓库能力必须保持启用：

- Secret Scanning user alerts。
- Secret Scanning push protection。

任何 push protection bypass 都必须在合并前复核；若推送内容包含真实 secret，必须撤销或轮换凭据并清理提交历史，不能只用 bypass 理由关闭告警。

以下能力不属于当前基线，不能在审计中写成“已覆盖”：

- non-provider patterns。
- validity checks。
- AI detection。
- delegated bypass。

这些能力未启用不等于存在安全告警，也不等于已经完成检测；需要时应先确认 GitHub plan、组织策略和仓库权限，再通过独立 Issue 扩展基线。

### 2.3 Dependabot 与依赖政策

本基线要求：

- Dependabot vulnerability alerts 可用。
- Dependabot security updates 保持启用。
- Cargo、npm 与 GitHub Actions version updates 由 `.github/dependabot.yml` 每周执行。
- 审计时读取 open alerts，并按严重级别执行第 4 节阻断规则。
- cargo-deny 在 CI 中检查 RustSec advisories、许可证、依赖约束和 crate 来源。

源代码许可证、允许的第三方许可证、cargo-deny 配置、Dependabot 更新策略和例外字段以 `dependency-security.md` 为事实来源。本文只定义 GitHub 安全能力的实时状态语义及合并/发布阻断；两份文档必须同时满足，不能以一方的空告警替代另一方的检查。

`#88` 建立 GitHub 扫描基线，`#56` 建立源代码许可证与依赖安全基线；对应长期规则已分别进入本文与 `dependency-security.md`，后续任务不得只引用已关闭 Issue 代替当前文档和实时 API 证据。

## 3. 状态语义

安全审计必须记录能力状态、最近运行状态和开放告警结果，不得只写“通过”。

| 状态               | 判定要求                                                       | 可否写“零开放告警”                          |
| ------------------ | -------------------------------------------------------------- | ------------------------------------------- |
| 已配置且成功       | 功能已启用；CodeQL 最近适用分析成功；alerts API 成功返回空集合 | 可以，同时记录时间、分支或 commit、运行链接 |
| 已配置，分析待完成 | 功能已启用，但首次或最近适用分析仍为 `pending` / `queued`      | 不可以                                      |
| 已配置，无分析     | 功能已启用，但找不到适用分析或分析未覆盖目标语言 / commit      | 不可以                                      |
| 分析失败或降级     | 最近适用分析失败、取消、超时，或预期语言缺失                   | 不可以                                      |
| 未配置             | 平台返回 `not-configured` 或没有对应 setup                     | 不可以                                      |
| 已禁用             | 平台明确返回 `disabled`                                        | 不可以                                      |
| 无权限或不可用     | API 返回权限、plan、组织策略或平台可用性错误                   | 不可以；必须记录显式例外                    |

对三类能力分别采用以下最低证据：

- Code Scanning：记录 active setup identity；default setup 必须为 `not-configured`，advanced workflow 必须
  已启用且最近 `actions` / `rust` 适用 run / analysis 成功；同时要求 open alerts API 成功返回。历史
  default analysis、候选 workflow 或同时自报两种 active setup 不得通过。
- Secret Scanning：功能与 push protection 均为 `enabled`，open alerts API 成功返回。
- Dependabot：vulnerability alerts 可用，security updates 为 `enabled`，open alerts API 成功返回；version updates 配置存在且适用。设置状态、空告警和 cargo-deny 结果必须分别记录。

API 返回空集合只表示该次查询范围内无开放告警。未配置、已禁用、404、403、无分析或命令失败都不能解释为零告警。

## 4. 阻断规则

### 4.1 合并前

- 修改安全设置、扫描 workflow、依赖策略或安全治理规则的 PR，必须在合并前验证受影响配置，并等待对应首次或最新扫描完成。
- 对包含适用源代码的 PR，GitHub 为当前 PR 产生的 CodeQL check 必须成功；`pending`、`failure`、`cancelled` 或缺少预期语言分析均不能作为通过。
- 当前 PR 没有产生预期扫描时，必须说明原因；若属于配置、权限或平台异常，应记录显式例外，不得静默忽略。路径检测判定无适用源代码路径时，job 内的显式 skip 日志即理由说明（#1283）；skip 分支随后上传的不含告警 SARIF 只满足原生 `code_scanning` 规则的结果存在要求，不得计为该 PR 的扫描证据（#1302）。
- #451 advanced setup 主线首次验证后，不再使用 default setup 的 lockfile-only `NEUTRAL` 语义。
  包含适用源代码路径的 PR 都必须让 `Analyze (actions)` 与 `Analyze (rust)` 按 advanced
  workflow 实际完成分析；路径检测跳过时两个 job 以显式 skip 模式成功完成；
  activation 前保存的历史 `NEUTRAL` 只保留原时点证据，不能复用于新 head 或 Merge Group。
- 任何与当前变更相关且仍为 open 的 Secret Scanning alert 默认阻断合并。
- CodeQL 或 Dependabot 的 `high` / `critical` 开放告警默认阻断合并；若确认与本次变更无关，仍须链接修复 Issue 或按 `development-gates.md` 记录显式例外。
- 修改 Cargo dependency、许可证、`deny.toml` 或依赖更新配置时，cargo-deny 的 advisories、licenses、bans 和 sources 检查必须成功；规则见 `dependency-security.md`。

普通 PR 不要求在正文重复完整 API 快照。改变仓库设置的治理 PR 还应在 Issue 或 PR 中保留设置变更前后证据。

### 4.2 公开发布或对外分发

公开发布前必须重新读取三类开放告警和能力状态：

- 任何 open Secret Scanning alert 阻断发布。
- CodeQL / Dependabot `high` 或 `critical` 开放告警阻断发布。
- 其他开放告警必须完成分诊，并链接修复 Issue、接受依据或显式例外。
- 未配置、已禁用、目标发布 commit 的适用分析失败或无分析、无权限和 API 不可用均视为未通过，不得用历史零告警替代。

## 5. 可复现验证

使用已认证且具备仓库读取权限的 `gh`。以下命令只读取状态，不应输出或记录 token：

```powershell
gh api repos/illusion-tech/laneflow/code-scanning/default-setup
gh api 'repos/illusion-tech/laneflow/code-scanning/analyses?per_page=100'
gh api 'repos/illusion-tech/laneflow/code-scanning/alerts?state=open&per_page=100'
gh api 'repos/illusion-tech/laneflow/secret-scanning/alerts?state=open&per_page=100'
gh api 'repos/illusion-tech/laneflow/dependabot/alerts?state=open&per_page=100'
gh api repos/illusion-tech/laneflow
cargo deny --locked --all-features check advisories bans licenses sources
```

验证时至少记录：

- 仓库、时间与目标分支或 commit SHA。
- CodeQL setup 的状态、语言、query suite、调度和 runner 类型。
- 最近适用 CodeQL run / analysis 的结论与链接。
- Code Scanning、Secret Scanning、Dependabot 的开放告警数量。
- Secret Scanning、push protection 和 Dependabot security updates 的独立状态。
- `.github/dependabot.yml` 对 Cargo / GitHub Actions 的适用配置，以及 cargo-deny 的版本和四类检查结果。
- 命令失败、权限不足或 plan 限制，以及对应显式例外。

GitHub API 版本或返回结构变化时，应在验证脚本或命令中固定当前受支持版本，并通过治理 PR 更新本文；不得靠忽略字段或错误保持表面通过。

### 5.1 单次分析的回执与两侧同树比较

`xtask codeql-receipt` 是只读的离线工具（#1804 第一批），不接入门禁，用已认证的 `gh` 取数：

```powershell
cargo run --locked -p xtask -- codeql-receipt run --run <运行号> --repo illusion-tech/laneflow
cargo run --locked -p xtask -- codeql-receipt compare --pull <已合并 PR 号> --languages rust,actions --markdown --repo illusion-tech/laneflow
cargo run --locked -p xtask -- codeql-receipt summarize --input <逐 PR 一行的 JSONL>
```

- `run` 读一次 CodeQL 运行，按语言各出一份回执。回执里的事实全部取自接口与 job 日志，
  不读 workflow 文件去推断：实际检出的提交（检出后 `git log -1 --format=%H` 的下一行，
  不是运行接口里的 `head_sha`）与它的源码树；`Initialize CodeQL` 与 `Analyze` 两步的结论
  和实际输入；两步各自固定的 action 提交号；日志里生效的配置；CodeQL CLI、action、
  runner 镜像的版本；查询包与加载的查询；代码扫描里这次分析的记录。记录按引用分页
  取全，再绑到挂在检出的提交上、类别相同、又是这个 job 的时间窗里上传的那一条。
  只有两步都成功、日志里有加载的查询和上传结果才产出回执。skip 分支、失败、取消、
  读不出事实、空的代码扫描分析都不产出回执，只留下不产出的原因。
- `compare` 比较一个已合并 PR 的两侧，没合并的 PR 不比：PR 一侧取头提交上最后一次
  证实属于这个 PR 的 `pull_request` 运行，合并组一侧取合并提交上的 `merge_group` 运行。
  头提交上的运行不一定属于这个 PR，归属先看运行清单自带的证据（清单里的 PR 号、分支
  名；PR 合并后清单里不再带 PR 号），再看 job 日志里检出命令拉的
  `refs/pull/<号>/merge`。证实是别的 PR 的跳过；比选中的运行更新的那几次里只要有
  确认不了归属的（日志取不到、没有 Analyze job）就不比，不拿更旧的运行当最新。
  `--languages` 是 workflow 应当分析的语言，清单里两侧运行都没有的语言也各占一行，
  记成两侧都没有。逐语言先比源码树，再比回执；哪一侧没有运行、运行都是别的 PR 的、
  有确认不了归属的运行、没有这个语言的 job 或没有回执，判不等价并写明缺的是哪一样。
  两侧同树时分析方式仍有两处不同：PR 事件多做一步按 diff 的分析，并往生效配置末尾
  追加一段过滤；合并组算了基线。这两处单列，不算回执不一致；比较配置内容时只去掉
  日志写明做了按 diff 的分析那一侧正好追加在末尾的那段，别处出现的相同行照常比。
  两侧的代码扫描记录都在时再对一下结果数与规则数，不同也单列，不改变判定；有一侧
  读不出的不比。
- 合并组的分析挂在组合分支下，PR 合并后分支随之删除，代码扫描里可能查不到这次分析。
  查不到不等于没上传：回执照出，代码扫描一项留空，原因写在 `code_scanning_note`，
  结果对照不比。同一个提交、类别、引用下只留最新一次上传，查旧 attempt 时它的记录
  多半已被重跑顶替，同样留空不比。
- `summarize` 汇总一批 PR 的比较结果：同树、不同树、不等价各多少，不等价按缺的是
  哪一样分开，回执不一致的字段按语言计数，两侧代码扫描记录都在的同树语言里结果
  一致、不一致、计数读不出各多少，比较失败的 PR 逐个列出。

## 6. 配置变更治理

- GitHub 网页或 API 中的设置变更属于仓库外状态变更，必须关联治理 Issue，并记录 G1 决策、G2 开工和实施证据。
- 修改现有 ruleset 时必须保留目标分支、既有规则和 bypass actor；变更后重新读取完整 ruleset，确认只改变预期安全规则。
- 新增 required workflow / required Check 时必须保存完整 before / after ruleset JSON，确认 workflow 或 expected source App 的身份绑定，并用同名 Actions spoof canary 和无 `--admin` 合并验证证明真实阻断。仅新增 non-required shadow workflow 不得同时改写为“已启用强制检查”；shadow 只在 publishable marker 事件发布 Check；review/thread、Related→Delivery 普通级联与 Draft/closed 失效属于仅遥测，不发布新 Check；marker 时序刷新只能作为 R1 telemetry 证据，不能替代 expected source 绑定。
- organization ruleset、required workflow 或安全设置 API 返回 `403` / `404` 时，记录 plan / permission 限制和原始错误；不得把不可读取解释为零规则、零告警或能力已关闭，也不得据此覆盖现有 ruleset。
- 降低或关闭本基线能力属于安全例外，必须在操作前记录原因、风险、到期条件和 Cleanup owner。
- 临时 bypass 只处理被明确阻断的操作，不改变扫描结论；永久 bypass 授权也不能把失败、无分析或开放告警记为通过。
- 结束本次治理工作前必须复核文档与 GitHub 实际设置一致，并确认未留下临时权限、临时 workflow 或未跟踪告警。

[codeql-action]: https://github.com/github/codeql-action
[codeql-license]: https://github.com/github/codeql-action/blob/536ab0cf61cdc964bbc218ac93b5274e7c297b2c/LICENSE
[codeql-advisory-r4rr]: https://github.com/github/codeql-action/security/advisories/GHSA-r4rr-x8p7-qv2x
[codeql-advisory-vqf5]: https://github.com/github/codeql-action/security/advisories/GHSA-vqf5-2xx6-9wfm
[codeql-advisory-g36v]: https://github.com/github/codeql-action/security/advisories/GHSA-g36v-2xff-pv5m
[codeql-cli-advisory-xxjw]: https://github.com/github/codeql-cli-binaries/security/advisories/GHSA-xxjw-29hm-5vc9
[merge-protection]: https://docs.github.com/en/code-security/concepts/code-scanning/merge-protection
[code-scanning-workflow]: https://docs.github.com/en/code-security/reference/code-scanning/workflow-configuration-options
[code-scanning-advanced-setup]: https://docs.github.com/en/code-security/how-tos/find-and-fix-code-vulnerabilities/configure-code-scanning/configuring-advanced-setup-for-code-scanning
[merge-queue]: https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/managing-a-merge-queue
