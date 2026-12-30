+++
schema_version = 1
id = "design-agent-run-telemetry"
kind = "design"
status = "accepted"
revised_date = "2026-12-30"
summary = "定义 AI Agent 运行归因与可信采集的数据契约：实体模型、Agent 运行边界与工作项关联、Agent-Run ID 格式、指标定义、去重不变量与主仓边界。"
scope = "LaneFlow 提交运行引用（Agent-Run）与仓库外 Agent 运行采集、去重及按工作项/PR 汇总契约；不涉及交通仿真运行时。"
applicability = "#applicability"
issues = [
  "https://github.com/illusion-tech/laneflow/issues/1681",
  "https://github.com/illusion-tech/laneflow/issues/1682",
  "https://github.com/illusion-tech/laneflow/issues/1742",
  "https://github.com/illusion-tech/laneflow/issues/1826",
  "https://github.com/illusion-tech/laneflow/issues/1927",
  "https://github.com/illusion-tech/laneflow/issues/1931",
]
related = [
  "reference-commit-convention",
  "governance-documentation-policy",
  "governance-agent-development-guide",
]
+++

# Agent 运行归因与可信采集契约

## 1. 背景与设计原则

[提交规范][commit-convention]第 6 节要求 AI 参与的提交成对记录已登记规范 ID 的
`Harness:` 与 `Model:`，表达提交归属的执行框架入口与模型。随着仓库形成以 AI Agent
协作为主、人工监督验收的工作流，仅凭静态归属名称无法回答以下工程决策问题：

- 更高的 `effort` 配置是否提高了同类工作项的首次独立验收通过率，或降低了总返工投入？
- 工作项交付历时主要消耗在模型请求、本地工具执行、外部 CI 等待还是显式审批环节？
- 多 Agent 协作与失败重试带来的质量收益，能否覆盖额外 token 与时间消耗？

若直接把“执行框架会话总时长”“总 token”“档位配置”等聚合指标写进 commit，会引入四类
失真：

1. **提交时工作尚未结束**：生成 commit 后仍需推送、等待 CI、处理评审并补充说明；
   提交瞬间只能拿到中间快照，事后为回填终值而 `commit --amend` 又会改写提交哈希并
   制造额外消耗。
2. **提交与工作量非一一对应**：一个 Agent 运行可产出多个 commit，单个 commit 也可吸收
   多轮修复或人工改动；把执行框架会话的累计值复制到每个 commit 会导致重复累加。
3. **无提交工作被静默漏记**：架构分析、独立评审、证伪实验与失败放弃的尝试不产生
   commit，仅靠扫描 Git 历史会系统性低估真实投入。
4. **Agent 运行内部配置可变**：执行框架会话中途切换模型或 `effort`、子 Agent 采用不同
   档位时，单个标量字段无法表达真实配置分布。

本设计确立四条核心原则：

- **提交只留不可变指针**：commit 仅通过可选的稳定引用 `Agent-Run:` 指向 Agent 运行的
  外部记录，绝不在提交消息中写入易变聚合数值。
- **统计主体是工作项与 Agent 运行，而非执行框架会话或单次提交**：以工作项（`Task`）与
  合并请求（`PR`）为主要投入产出汇总单位；不把持续数天的执行框架会话寿命当成工作时长，
  也不强行按提交行数分摊前置调研成本。
- **双轨保留原始值与归一化值**：所有计量同时保存来源接口的原始字段及经版本化适配器
  转换后的统一字段，未知值严格记为 `null`，不得填 `0`。
- **去重与完整度优先于看板指标**：累计计数流求差、事件与实体身份分离、父子 Agent 去重
  和覆盖率显式标注是统计可信的前提；采集由外部适配器完成，不由 Agent 凭主观估计自报
  耗时或用量。

---

<a id="entity-model"></a>
## 2. 实体模型与关联契约

采集与汇总模型固定区分以下七类核心对象：

| 对象          | 主键 / 标识              | 职责定义                                                                                                                                                   | 关键关联字段                                                           |
| :------------ | :----------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------- |
| `Task`        | `task_id`                | 工作项：数据集所属仓库中一项有明确验收标准的需求、缺陷修复、评审或研究，即一个 GitHub Issue，或没有对应 Issue 的 PR（如 `gh:illusion-tech/laneflow#1682`） | 关联多个 `Run` 与零或多个 `PullRequest`                                |
| `Run`         | `run_id`                 | Agent 运行：一个执行框架会话对其工作项的一段连续工作，边界见第 2.2 节                                                                                      | 一个或多个 `task_id`（发布时必填）、可选 `parent_run_id`、`session_id` |
| `Session`     | `session_id`             | 执行框架会话：Harness 中持续存在的交互会话或线程（Thread）                                                                                                 | 一个 `Session` 可承载关联不同 `Task` 的多个 `Run`                      |
| `Request`     | `request_id`             | 单次发往模型服务端或本地推理接口的客户端请求                                                                                                               | 必填 `run_id`、可选原生消息标识 `native_message_id`                    |
| `ToolCall`    | `tool_call_id`           | 模型发起的一次逻辑工具调用及其底层执行尝试                                                                                                                 | 必填 `run_id`、可选 `request_id`、可选 `parent_tool_call_id`           |
| `CommitLink`  | `(run_id, original_oid)` | Agent 运行与代码提交之间的关联边                                                                                                                           | `run_id`、`original_oid`、可选 `main_oid`、`link_role`                 |
| `PullRequest` | `pr_number`              | 承载代码变更审阅、返工轮次与最终合并队列验收结果的交付单元                                                                                                 | 关联 `task_id`、包含最终入队有序提交与合入 `main` 提交列表             |

```mermaid
flowchart LR
    Task["Task（工作项）"] <-->|"多对多"| Run["Run（Agent 运行）"]
    Run -->|"parent_run_id"| Run
    Session["Session（执行框架会话）"] -->|"承载"| Run
    Run --> Request["Request（模型请求）"]
    Run --> ToolCall["ToolCall（逻辑工具调用）"]
    Run <-->|"CommitLink（多对多）"| Commit["Commit（提交）"]
    Commit --> PR["PullRequest 与验收结果"]
    Task --> PR
```

本文中 `Task` 称工作项，`Run` 称 Agent 运行，`Session` 称执行框架会话，中文名以
[术语表][glossary]为准。遥测语境中可以直接写 Run，但不简称“运行”，术语表中的
“单次运行”指测试或测量的一次执行；也不把工作项称作“任务”，GitHub 原生 Issue Type
`Task` 与 PR 任务类别另有所指；裸写的“会话”指宿主或空间层的活动上下文。

### 2.1 `Run` 的角色、状态与父子边界

每条 `Run` 记录必须具备：

- `role`：枚举值 `implementation`、`review`、`research`、`verification`、`triage`，
  取开工时声明的值，`Run` 内不更改。同一 `Run` 中途从调研转为实现时 `role` 不变，
  是否产出提交由 `CommitLink` 表达。独立代码审阅或无需改码的问题排查同样生成完整
  `Run`。
- `status`：终态枚举 `succeeded`、`failed`、`cancelled`、`aborted`、`incomplete`。
  失败、中断或被用户取消的尝试必须保留，计入其每个工作项的尝试次数与投入（汇总规则
  见第 2.3 节）。
- `parent_run_id`：子 Agent 的记录与主 `Run` 同属一个执行框架会话时并入主 `Run`，
  不另建 `Run`；子 Agent 以独立 `Run` 记录时，通过该字段挂载到发起它的父 `Run`，形成
  有向无环树。顶层 `Run` 的 `parent_run_id` 为 `null`。
- 环境快照元数据：`harness_id`（[ART 执行框架目录][art-registry]中已登记的
  规范 ID）、`harness_version`、工作区起始基准提交 `base_oid`、技能与规则树摘要或版本、
  以及可选服务档位 `service_tier`。

<a id="run-boundaries"></a>
### 2.2 Agent 运行的边界

一个 `Run` 记录一个执行框架会话对其工作项的一段连续工作。同一线程可以容纳多个
`Run`。先确认工作项与执行框架会话，再核对宿主是否切换了主执行者。

| 情形                                                               | 处理                                 |
| :----------------------------------------------------------------- | :----------------------------------- |
| 持续处理同样的工作项，仅等待、换模型、调 `effort` 或从调研转为实现 | 沿用 `Run`，保留开工时的 `role`      |
| 改为处理其他工作项，或在此之后返回                                 | 分别开始新 `Run`                     |
| 一起处理一批工作项                                                 | 关联同一个 `Run`，结束前补齐新增关联 |
| 上下文用尽，执行框架明确记录续接，且主执行者连续                   | 沿用 `Run`，各文件按各自区间导入     |
| 人另开执行框架会话或从原会话分叉                                   | 新 `Run`                             |
| 执行框架会话内的子 Agent                                           | 并入主 `Run`，单独保留执行者证据     |
| 另起独立会话处理其自身工作项                                       | 独立 `Run`，不记 `parent_run_id`     |

**T3 中的引擎与会话。** 分别识别 T3 Code 线程、单次启动与 ART 的 `Run`。连续处理同一工作项时，
主执行引擎、提供方实例、原生会话三者都连续，才能把多次启动归入同一 `Run`。任一变化
都开始新 `Run`，包括宿主把上下文传给新原生会话的情形。Codex → Claude Code → Codex
对应同一工作项下三个并列的 `Run`。返回原文件也不能接着写第一个 `Run`。仅有模型名或
线程 ID 不足以证明连续。启动序号缺失或中间来源从未核实时，保留缺口，下一段已核实的
工作另起 `Run`。后续补齐证据时保留已分配的 ID。

**工作树交接。** 同一工作树只允许一个执行者持有活动指针。须先核实原执行者已交出
控制权，才能把指针交给新 `Run`。旧日志仍可写完，原段由原 `Run` 收尾。并行工作的
执行者使用独立工作树。交接本身不产生父子关系，只有可核实的委派才建立该关系。

**委派与继承。** 原生子 Agent 日志如含父段副本，只计已核实的子段新增请求。
独立委派须有发起方凭据与匹配的父子身份。T3 委派的 Claude Code 线程归子 `Run`，
父段不得重复申报子段用量或压缩调用。缺少归属证据时保留缺口。

**收尾与补证。** 已结束的 `Run` 不再承担新工作。原区间的晚到结果、用量与归属证据
可按原身份幂等补入，保留既有收尾声明。漏登记的历史工作在核实工作项、原生会话和
来源区间后可单独登记，保持当前活动指针与 Git 历史不变。已知原 `run_id` 时保留原身份。
登记不产生用量。后续导入必须核实适配器实际选中的会话和区间，不能凭路径推定归属。

直接导入时，`source_anchor` 是执行框架会话锚点的摘要。T3 还须将宿主启动记录与
原生请求相互核对。同一原生会话可以跨段复用，单凭锚点不能分配整份日志。没有导入器
或缺少可核实的归属证据时，按第 5.1 节标注缺口。

严禁把执行框架会话的首尾时间戳之差当作工作耗时。恢复已有执行框架会话继续执行时，新
`Run`（或续接段）必须按第 5.2 节定义的独立计数流身份记录恢复时刻的前序基线快照，后续
仅将同一计数流下超出基线的受控差值计入当前 `Run`。

<a id="work-item-links"></a>
### 2.3 工作项关联与汇总

- `Run` 与工作项为多对多关系。开工时可以暂未关联工作项，关联只增不删。
- 正式结束和发布前至少关联一个工作项。没有对应 Issue 或 PR 且工作已停止时，
  经确认可暂存或在本地放弃，保留未结束的草稿和原证据，释放工作树。草稿不纳入
  常规汇总或发布，不计作已取消的工作项。
- 工作项必须属于数据集所属的仓库：LaneFlow 数据集只接受 `illusion-tech/laneflow` 的
  Issue，或没有对应 Issue 的 PR（如 Dependabot PR）。其他仓库工作项的 `Run` 不记入
  LaneFlow 数据集。
- 按工作项汇总时，关联多个工作项的 `Run` 整体列出并标为共享，不按工作项拆分其用量与
  耗时；跨工作项合计时每个 `Run` 只计一次。
- 尝试次数按工作项计：关联多个工作项的 `Run` 在其每个工作项下各计一次尝试。
- 工作项关联与具体请求的执行者、阶段和分工分别保留。补充或撤回分工证据不能改写
  开工角色、复制请求或抹去已有的原生身份。独立验收须有明确结论且能核实审阅者与
  贡献者身份。参与修复后的自检不能证明独立通过。

---

## 3. `Agent-Run` 稳定标识与提交关联契约

### 3.1 `run_id` 语法规范

`run_id` 采用带固定类型前缀的小写 ULID（Universally Unique Lexicographically Sortable
Identifier）格式：

```text
run_<26 位小写 Crockford Base32 字符>
```

示例：`run_01kbg8m2q4r6t8v9x0z2b4d6f8`

具体约束：

1. **总长度固定为 30 个 ASCII 字节**：前缀精确为 `run_`（4 字节），主体固定为 26 字节。
2. **字符集与 128 位上界**：主体仅允许小写 Crockford Base32 字符集
   `0123456789abcdefghjkmnpqrstvwxyz`（不含易混淆字符 `i`、`l`、`o`、`u`，拒绝大写字母、
   连字符、空白与任何标点）；且**主体首字符仅允许 `0`–`7`**，严格拒绝超过 128 位 ULID
   上界的编码。
3. **位布局与生成规则**：高 48 位编码 `Run` 启动时的 UTC 毫秒级 Unix 时间戳，低 80 位由
   密码学安全随机数生成器产出；离线场景下无需中心化发号服务即可具备极高概率唯一性，且
   按编码的毫秒时间戳排序（同一毫秒内普通随机 ULID 不保证生成先后顺序）。
4. **与 Git 对象哈希解耦**：`run_id` 在 `Run` 启动时生成，不依赖任何待产生的 commit SHA。

### 3.2 提交 Trailer 归属与语法合同

在提交消息末尾的 Git trailer 段中，Agent 运行引用写为：

```text
Harness: openai/codex/cli
Model: openai/gpt-6-astra
Agent-Run: run_01kbg8m2q4r6t8v9x0z2b4d6f8
Refs: #1682
```

约束条款如下：

- **单值主 `Run` 归属语义**：每条 commit 最多包含一行 `Agent-Run:`，与 `Harness:` /
  `Model:` 一样只标识产出该提交的主 `Run`；不在单个值中拼接多个 ID，也不重复书写多行
  `Agent-Run:`。多个 `Run` 协作、评审辅助或前置调研的关联关系一律在外部 `CommitLink`
  表中以 `link_role = "contributing"` 记录。
- **严格顺序与成对前提**：`Harness:` 与 `Model:` 保持相邻；`Agent-Run:` 出现时必须紧跟
  在 `Model:` 之后，且位于 `Refs:` / `Closes:` 之前。仅当同一 trailer 段存在成对的
  `Harness:` 与 `Model:` 时才允许出现 `Agent-Run:`；纯人工提交不得孤立书写 `Agent-Run:`。
- **精确键名与单行格式**：键名大小写精确为 `Agent-Run`，冒号紧跟键名，冒号后接单个空格与
  30 字符 `run_id`，行首无缩进、取值不折行。
- **第一版可选且离线校验**：`Agent-Run:` 为可选 trailer。纯人工提交、托管 Web 入口或尚未
  接入采集适配器的入口可省略该行。主仓校验器仅执行离线语法、顺序与唯一性检查，不联网或
  查询外部存储核验 `run_id` 是否已落盘。

### 3.3 Merge Queue Rebase 后的逐提交主干 SHA 映射

LaneFlow 通过合并队列（Merge Queue）以最终 **Rebase** 方式合入 `main`，原始分支提交的
`original_oid` 在入主干后会变为新的 `main_oid`，提交消息中的 `Agent-Run:` 与 `Refs:`
trailer 原样保留。由于单个 `Run` 允许产出多个 commit，仅靠 `run_id` 无法区分同一个 `Run`
产出的多条提交各自对应哪一个 `main_oid`。

合入同步必须采用**先建逐提交映射、再统一更新全部关联边**的两步规则：

1. **建立唯一的 `original_oid -> main_oid` 逐提交映射**：锁定最终入队并合入的 PR head
   及其有序提交列表 `[original_oid_1, ..., original_oid_k]`（严禁使用 `force-push` 之前
   的旧提交顺序），与合入 `main` 后对应的有序提交列表 `[main_oid_1, ..., main_oid_k]`
   按序一一配对；并逐条核对两端提交的 `Agent-Run:` 与提交消息一致性。
2. **统一更新该提交对应的全部 `CommitLink`**：使用已确认唯一的 `original_oid -> main_oid`
   映射，同时回填该提交的 `primary_author` 与全部 `contributing` 关联边的 `main_oid`。
3. **歧义时失败关闭**：若提交数不一致、合并方式为非逐提交重放（如 squash）、或逐条核对
   发现不唯一，则保留 `main_oid = null` 并记录 `unresolved_reason`，不得任意填入或覆盖
   已有 SHA。

原型验收必须覆盖以下用例：同一个 `Run` 产出 2 个 commit，其中 1 个 commit 还关联另一个
`contributing` Run，经过 Rebase 合入后，3 条 `CommitLink` 的 `main_oid` 全部准确回填。

---

## 4. 指标定义契约

### 4.1 `Effort` 三层记录模型

不同模型与入口的 `effort` 档位（如 `low`、`medium`、`high`、`xhigh` 或预算数值）不具备
跨模型等价算力含义，严禁在采集层将其折算为固定推理 token 或等价时间。每条 `Request`
分别保存三层可空字符串及配置来源：

| 字段                | 含义                                               | 缺失处理              |
| :------------------ | :------------------------------------------------- | :-------------------- |
| `configured_effort` | 用户配置、执行框架会话设置或指令显式选择的档位原文 | 未显式指定记 `null`   |
| `requested_effort`  | Harness 实际在请求载荷中发出的档位或推理预算原文   | 接口不可见记 `null`   |
| `reported_effort`   | 模型服务端响应中明确回报的实际执行档位原文         | 服务端未回报记 `null` |

`Run` 与 `Task` 汇总层保存请求在各 `(model_id, effective_effort)` 组合上的计数分布（其中
`effective_effort` 按 `reported_effort -> requested_effort -> configured_effort` 优先级
取值，同时标注取值层级），允许一个 `Run` 呈现混合配置，不得仅以最后一次请求的配置覆盖
全程。

模型身份同样区分配置、请求和提供方回报。三个视角下的同一请求只计一次。提供方
证据缺失或相互冲突时保留未知，不用配置或提交归属代填。

### 4.2 多维时间指标

禁止使用单一笼统的 `duration` 字段，禁止将可能并行的耗时直接相加后称为“总工作时长”，
也禁止用“`Run` 历时减去工具时间”倒推所谓“模型纯思考时间”。统一定义六项毫秒级整数指标：

| 指标字段                  | 定义                                                                                               | 适用层级       |
| :------------------------ | :------------------------------------------------------------------------------------------------- | :------------- |
| `task_lead_time_ms`       | 首个关联 `Run` 或显式开工事件至工作项满足验收条件（如关联 PR 合入或 Issue 验收关闭）的日历跨度     | `Task` / `PR`  |
| `run_wall_time_ms`        | 一个 `Run` 从 `started_at` 到 `ended_at` 的墙钟历时                                                | `Run`          |
| `request_latency_ms`      | 客户端发起模型请求至完整接收响应、报错或取消的端到端延迟（含网络、排队、输入处理与生成）           | `Request`      |
| `tool_cumulative_time_ms` | 同一 `Run` 内全部顶层逻辑工具调用各自执行耗时的算术和 $\sum_i (e_i - s_i)$                         | `Run`          |
| `tool_active_time_ms`     | 同一 `Run` 内工具执行闭开区间 $[s_i, e_i)$ 在时间轴上的并集长度 $\lvert\bigcup_i [s_i, e_i)\rvert$ | `Run`          |
| `known_wait_time_ms`      | 有明确起止事件支撑的等待时长（仅限权限审批挂起、显式暂停、外部 CI 队列等待）                       | `Run` / `Task` |

延后结束的 `Run` 先保存收尾所需的信息，待执行框架会话停止写入后再补导记录并结束。这类
`Run` 以实际结束的时刻为 `ended_at`，`run_wall_time_ms` 因此包含等待结束的时间，不得当作
工作时长。

区分登记时间、请求与工具的观测时间、已证实的工作区间和交付时间。交接、补登记
和收尾的管理时间不能代替工作起止。缺时间戳的已观测请求照常计数，耗时保留未知。
补充元数据或更新计量证据不增加请求数。

人工介入仅记录离散事件（如人工提示发送、审批放行、手工接管提交）；两条对话消息之间的
静默间隔归为未分类间隔，绝不自动折算为人工工时。

### 4.3 工具调用计数层级

每条 `ToolCall` 必须区分以下三个层级，防止因不同 Harness 的批处理粒度或轮询习惯产生误判：

1. **逻辑调用（`logical_call`）**：模型单次决策发起的一个工具调用单元，拥有唯一
   `tool_call_id`、标准化工具类别（如 `file_read`、`file_write`、`shell_exec`、
   `search`、`subagent_spawn`、`mcp_call`）与当前可证实的状态。
2. **执行尝试总次数（`attempt_count`）**：该逻辑调用实际发起的执行尝试总次数，**包含首次
   执行**；执行一次且无重试记 `1`，重试一次后成功记 `2`。
3. **编排子调用（`parent_tool_call_id`）**：工作流脚本或批处理工具内部派生的子步骤通过
   `parent_tool_call_id` 指向外层编排调用；顶层统计默认只汇总 `parent_tool_call_id`
   为空的逻辑调用，并单独统计子调用总数与等待轮询调用，不把轮询次数当作重跑次数。

发起即记一次尝试。等待结果、已有输出但结局未知、明确成功、失败或取消分别保留。
文本输出不能证明成功，缺少结果不能证明取消。轮询返回时脚本仍可能在执行。晚到结果
须匹配原发起记录、执行者和阶段，只更新原尝试的证据。成功率只用已确认的结局计算，
同时披露待定与未知数量。模型请求重试、工具重试与另一个 `Run` 中的返工分别统计。

### 4.4 Token 分类与包含关系不变量

**计入范围**：`Run` 的用量只计 Agent 工作调用，即输出会进入 Agent 工作上下文的模型调用：

- 计入主循环、并入本 `Run` 的子 Agent，以及上下文压缩。压缩结果即使未被采用也计入。
- 不计入只服务于执行框架界面或流程控制的辅助调用，如生成会话标题、提示建议和自动权限判断。
  不进入主会话的旁支对话同样不计入。

请求数与费用估计采用同一范围，因此费用估计只对应 Agent 工作，不是账户账单。来源无法区分
辅助调用时，观测总量可能包含范围外的调用，对应 `Run` 的有效完整度（第 5.1 节）不得为
`complete`。

每条 `Request`（以及仅有 `Run` 级汇总的记录）同时保存：

1. `raw_usage`：原样保留来源接口返回的 JSON 键值对象与接口标识；
2. 归一化五字段（均为非负整数或 `null`；接口未提供某细分项时必须记 `null`，严禁填 `0`）：

| 统一字段                   | 规范化含义与包含关系                                                                                                            |
| :------------------------- | :------------------------------------------------------------------------------------------------------------------------------ |
| `input_tokens`             | **规范化输入总量**：包含未命中缓存的新增输入、缓存读取输入与缓存创建输入的完整输入 token 总数                                   |
| `cache_read_input_tokens`  | **输入子集**：`input_tokens` 中命中缓存读取的部分（满足 `cache_read_input_tokens <= input_tokens`）                             |
| `cache_write_input_tokens` | **输入子集**：`input_tokens` 中用于写入/创建缓存的部分（满足 `cache_write_input_tokens <= input_tokens`）                       |
| `output_tokens`            | **规范化输出总量**：包含可见文本、工具参数输出与推理链输出的完整输出 token 总数                                                 |
| `reasoning_output_tokens`  | **输出子集**：`output_tokens` 中属于模型推理链（reasoning / thinking）的部分（满足 `reasoning_output_tokens <= output_tokens`） |

**加总铁律**：

$$
\text{total\_tokens} = \text{input\_tokens} + \text{output\_tokens}
$$

任何汇总查询都不得把 `cache_read_input_tokens`、`cache_write_input_tokens` 或
`reasoning_output_tokens` 再次加到 `input_tokens` 或 `output_tokens` 之上：

- 对已将 `reasoning` 包含在 `output` 总量中的接口（如 OpenAI Responses / Chat
  Completions），直接映射总量与子集；
- 对将 `input_tokens` 定义为“不含缓存命中与缓存创建的纯未缓存输入”的接口（如 Claude Code
  OTel 指标），适配器转换时必须按 `input_tokens = uncached_input + cache_read + cache_creation`
  补齐规范化输入总量，并将转换逻辑绑定在明确的 `adapter_version` 上。

### 4.5 辅助速率指标与分析优先级

仅当单次请求的 `output_tokens` 与 `request_latency_ms`（`> 0`）均已知时，可派生客户端
端到端输出速率：

$$
\text{request\_e2e\_output\_tps} = \frac{\text{output\_tokens}}{\text{request\_latency\_ms} / 1000}
$$

该指标分母包含网络传输、排队、输入预填充与流式间隔，仅用于观察客户端调用体验与环境波动，
不代表服务端纯解码吞吐。若后续接口提供精确的首尾生成阶段时间戳与对应输出量，再另设独立
生成速率字段，不混用同一名称。

分析与报告按**质量**（首次独立验收通过率、评审返工轮次、回归/补救）、**投入**（分类 token、
分性质费用估计、工具与 CI 消耗、包含失败尝试的样本集总投入）与**交付速度**（到首次可评审
结果历时、验收完成历时、各阶段可观察延迟）三组并列呈现，不合成为单一总分。固定工作项
样本集的平均每个验收工作项投入定义如下，其中关联多个工作项的 `Run` 只计一次：

$$
\text{平均每个验收工作项投入} = \frac{\sum \text{样本集全部尝试（含失败、取消与放弃）的总投入}}{\text{验收通过的工作项数}}
$$

费用字段必须显式附带 `cost_basis` 枚举：`sdk_estimated`（客户端 SDK 估算）、
`pricelist_recomputed`（按固定价格表重算，须记录价格表版本）或 `billed_actual`（账单实付）；
订阅制入口不得将按量单价折算值直接标为实付支出。

---

## 5. 去重、完整度与可信度不变量

### 5.1 五元溯源与完整度标签

每一批落盘的用量或计时记录必须携带以下元数据：

| 字段                                 | 取值范围 / 类型                                              | 作用                                                                           |
| :----------------------------------- | :----------------------------------------------------------- | :----------------------------------------------------------------------------- |
| `source`                             | 非空字符串（如 `codex_cli_jsonl`、`claude_code_transcript`） | 标识原始遥测出口或本地观测机制                                                 |
| `metric_mode`                        | `delta` \| `cumulative_snapshot`                             | 区分单次增量事件与执行框架会话或 `Run` 的累计快照                              |
| `scope`                              | `request` \| `run_self` \| `run_tree` \| `session_total`     | 声明该数值覆盖的统计边界（是否含子 Agent 或整段历史执行框架会话）              |
| `completeness`                       | `complete` \| `partial` \| `unknown`（附可选 `gap_reason`）  | 声明采集完整度及已知缺口原因（如请求被取消未回传 `usage`、Web 入口无导出接口） |
| `schema_version` / `adapter_version` | 整数 / 语义化版本字符串                                      | 锁定契约结构版本与接口归一化规则版本                                           |

`Run` 的完整度须区分两种：

- **收尾声明**：结束 `Run` 时由调用方写入，只是声明，不是证明。
- **有效完整度**：报告结合导入记录核对后得出。只有现有记录能够证明第 4.4 节计入范围内的模型
  调用已全部采集，才是 `complete`。请求或工具记录不完整，或来源无法证明没有遗漏时，即使收尾
  声明为 `complete`，有效完整度也不是。未采集范围外的辅助调用不构成缺口。

逐项报告请求、Token、工具、时间和费用的覆盖情况。区分精确值、下界、未知和
不适用，只有实测为零才能报零。请求清单未经独立核实时，观测到 37 次请求就报告
已观测 37 次，实际总数未知。已核实的 Token 总量可以与未知的工具结局并存。
已观测的失败请求也计入投入，缺失证据不能靠收尾声明补齐。

### 5.2 四条去重与身份硬性不变量

外部采集与汇总实现必须满足并由自动化测试验证以下四条不变量：

1. **按独立计数流身份做累计快照求差**：当原始事件 `metric_mode == "cumulative_snapshot"`
   时，归并器不得仅凭 `(source, session_id)` 共用基线，必须按完整的**独立计数流键**
   `counter_stream_key` 分别维护前序基线并求差：

   ```text
   (source, source_anchor, scope, owner_id, metric_name, dimensions_canonical, counter_start_time)
   ```

   - `source_anchor`：执行框架会话锚点的摘要（第 2.2 节），区分彼此独立的计数器。
   - `owner_id`：来源中持有该计数器的对象，取值与 `source_anchor` 相同，不使用 `run_id`。
     同一来源计数器可以跨 `Run` 延续，`Run` 只用于归因。
   - `dimensions_canonical`：规范化排序后的维度集合，只含会使来源另起计数器的维度。例如
     Codex 线程切换模型或 `effort` 后，累计值仍在同一计数器上增长，键中不含这两项。
   - `counter_start_time`：来源给出的计数器起点。来源不提供时取固定值，仅由锚点区分。

   同一计数流内单调递增的相邻快照方可求差。键中任一项不同即为不同计数流，须分别建立基线，
   严禁交叉相减。
2. **父子作用域严禁重叠求和**：汇总 `Task` 或 `PR` 的总消耗时，同一棵 `Run` 树上不得同时
   累加父节点的 `run_tree` 汇总值与子节点的 `run_self` / `request` 明细值。归并器优先使用
   覆盖完整的逐节点 `run_self`（或逐请求 `request`）求和；仅当子节点明细不可得而父节点提供
   可信 `run_tree` 汇总时，才回退采用父节点的 `run_tree` 并屏蔽其下属子节点的重复项。
3. **分离采集事件身份、原生事件 ID 与实体身份**：禁止假设所有接口都提供全局唯一的原生
   事件 ID，必须严格区分三类身份：
   - **采集事件身份（`ingest_event_id`）**：用于同一份原始数据重复导入时幂等去重；
   - **原生事件 ID（`native_event_id`，可空）**：来源接口提供真正唯一事件 ID 时保留，
     不提供时记为 `null`；
   - **请求 / 工具实体身份（`native_message_id` / `native_item_id`）**：用于关联同一请求
     或工具调用的 `started` / `updated` / `completed` 多次状态迁移。**绝不能**把未经合并的
     多条原生记录只按实体 ID 当作重复项丢弃（避免把完成事件当作开始事件的重复项，或在新进程
     重排 `item_0` 时发生碰撞）。

   采集事件身份标识一条发布到数据仓的记录，只由来源事实决定，不随导入路径、机器、采集器实例
   或导入顺序变化。各来源的具体取值以 [ART 的来源身份表][art-source-identity]为准，并遵守
   下列通则：

   - **有稳定的原生 ID**：按来源、记录种类和该 ID 标识。该 ID 可以属于单条事件，也可以属于
     一次请求或工具调用。属于后者时，归并到同一实体后只计一次。例如 Claude Code 转录
     中共享 `message.id` 的多条记录归并为一次请求。工具发起与结果可分批存证，
     补证须能追溯到原尝试，不能单独形成一次调用。
   - **没有可用的原生 ID**（如 Codex CLI 的 JSONL）：按来源、`source_anchor`、记录种类和记录
     在来源日志中的逻辑序号标识，不使用文件字节偏移。同一锚点下有多次各自重新编号的执行时，
     还须包含该次执行的稳定标识。
   - **锚点何时必需**：锚点参与记录身份或计数流键，或来源适配器要求指明执行框架会话时，日志中
     没有锚点就必须在导入时显式提供。只按原生 ID 标识的记录可以没有锚点，这类记录本身不能
     说明所属的执行框架会话：
     - 来源会在记录中发布锚点时，先无锚点导入的记录可以在之后补充锚点证据，记录身份不变。
     - 来源不发布锚点时（如 MiniMax Code），导入时提供的锚点只用于在本机核对日志所属的会话，
       不写入记录，也不能事后补充。
   - 不得用本机路径、采集器实例 ID 或随机值代替原生 ID 或锚点。

   `producer_instance_id` 只记录由哪个采集器实例写入，不参与身份、冲突和计数流比较。

   当单次模型响应同时触发多个并行工具调用且多条事件共享同一 `native_message_id` 时，模型
   请求级 token 按 `(run_id, native_message_id)` 去重只计一次，各工具耗时按各自
   `tool_call_id` 独立记录。
4. **覆盖率与缺口强制随结果公开**：任何跨模型、跨 `effort` 或跨 Harness 的汇总输出，必须
   同时展示总 `Run` 数、有效完整度（第 5.1 节）为 `complete` 的比例以及不含子 Agent 明细的
   比例，不得只统计收尾声明。
   遥测出口不可用或中断导致缺失 `usage` 时保留记录并标记 `gap_reason`，支持后续从补充日志
   幂等回填，不得因缺失用量而丢弃失败尝试记录。

---

## 6. 仓库职责边界与外部存储模型

遵循[文档边界政策][documentation-policy]中“研究与过程数据不入源码树”及主仓依赖精简原则，
职责严格切分为两部分：

- **LaneFlow 主仓职责**：
  1. 维护本设计契约与[提交规范][commit-convention]中的归因条款；
  2. 在 `xtask/src/commit_checks/` 中提供零网络、零外部数据库依赖的 `Agent-Run:` 语法与
     位置校验；
  3. 严禁将 Agent 运行的原始 JSONL、SQLite 数据库、逐请求耗时日志或采集机本机绝对路径
     提交入仓（文档示例统一使用 `<telemetry-root>` 占位符），也不向 `xtask` 引入 SQLite、
     OTel SDK 或各家客户端协议解析依赖。
- **外部独立采集工具与公开数据仓职责**：
  1. **开源工具 + 零云端数据库存储**：在独立公开仓库中维护采集分析工具，数据事实源以纯文本
     JSONL 存放在独立 Git 数据仓（不依赖云端数据库服务）；本地 SQLite（`telemetry.db`）
     仅作为被 `.gitignore` 忽略的派生查询索引，可随时从 JSONL 幂等重建。
  2. **一 Run 一文件防冲突布局**：按年月分目录、以全局唯一 `run_id` 命名单个文件（如
      `runs/YYYY-MM/<run_id>.jsonl` 与 `prs/<分桶>/pr-<编号>.json`）。各 `Run` 分开写入。
      共享 PR 记录更新前须保留既有映射，合入前核对远端基线。
  3. **公开仓库强制脱敏红线**：若数据仓对外公开，采集器在落盘前必须强制剥离对话正文、
     Prompt、shell 命令参数原文、本机绝对路径、账号标识与个人实付账单（公开记录仅保留
     结构化元数据、计数与公开价目表估算）；不愿公开个人开发时段的协作者可使用同一开源工具
     将数据写入本地或私有仓库。
  4. **外部协作者自愿提交与信任分层**：外部协作者可自愿通过 Fork + PR 向公开数据仓提交
     自己的 `runs/YYYY-MM/<run_id>.jsonl`（由数据仓 CI 校验 Schema、脱敏合规与 LaneFlow
     提交引用）；分析查询按 Git 提交/PR 作者区分核心维护者记录与社区自愿记录，不将自报记录
     宣称为官方认证。可选支持通过本地 `git notes` 挂载只读 `Run` 摘要视图，但不以
     `git notes` 作为主存储。

数据仓远端默认分支的 `art-version.json` 规定采集、校验与发布所用版本。主仓的
`Cargo.lock` 只固定提交校验使用的目录。读取私有来源、写入本地记录、发布与自动合并
分别核对授权。发布前审阅所有选中文件、目标、基线和合并选项，实推时核对同一范围。
检查点、选择摘要与草稿凭据仅留本地。

<a id="applicability"></a>
## 7. 适用与实现边界

[初始契约][issue-1682]、[外部采集验证][issue-1683]与[主仓接入][issue-1684]已完成。
[工作项关联][issue-1742]与[计量去重][issue-1826]的既有规则继续适用，身份依据见
[ART 的 Schema 3 说明][art-schema-v3]。
[ART 0.13.0 接入][issue-1931]保留[多引擎采集][art-t3]与[交接][art-handoff]的原有
身份，按来源补证。历史记录无需重写。按新证据规则重算时，精确值可能变为下界或未知。

`Agent-Run:` 仍为可选字段。采集覆盖率、`tok/s`、费用或外部数据仓上传均不作为
LaneFlow PR 或合并队列的阻断检查。

[issue-1931]: https://github.com/illusion-tech/laneflow/issues/1931
[art-t3]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/t3.md#collect-a-t3-task-across-engines
[art-handoff]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/ingestion.md#transfer-control-or-register-missed-work
[art-registry]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/registry.md
[commit-convention]: ../reference/commit-convention.md
[documentation-policy]: ../governance/documentation-policy.md
[glossary]: ../reference/glossary.md
[issue-1682]: https://github.com/illusion-tech/laneflow/issues/1682
[issue-1683]: https://github.com/illusion-tech/laneflow/issues/1683
[issue-1684]: https://github.com/illusion-tech/laneflow/issues/1684
[issue-1742]: https://github.com/illusion-tech/laneflow/issues/1742
[issue-1826]: https://github.com/illusion-tech/laneflow/issues/1826
[art-source-identity]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/sources/identity.md
[art-schema-v3]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/architecture/execution.md#6-identity-and-write-model-schema-v3
