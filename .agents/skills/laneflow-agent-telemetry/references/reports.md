# 报告选用与效率分析

按[遥测 Skill][telemetry]第 2、3.6 节先核对开关、目标和缓存。将获准查询的数据仓
根目录绝对路径保存为 `$data`。即使多个仓都有 `laneflow` 数据集和相同工作项，也只查
指定的仓。下例假设未配置默认数据库，使用内存缓存。若已有默认数据库，每条查询都加
`--db "$cache"` 指定可重建的专用缓存。

`$task` 是已核实的工作项 ID（如 `gh:illusion-tech/laneflow#42`），`$run` 是完整 Run ID。
只选回答当前问题所需的查询。口径见[指标定义与可信度约束][contract]。

## 查总量还是明细

```powershell
art --json --minify --repo laneflow --data-repo "$data" report task "$task"
art --json --minify --repo laneflow --data-repo "$data" report runs "$task" --run "$run"
```

工作项总量取 `task`。只取关键字段或按页核对 Run 时，分别使用以下查询。

```powershell
art --json --repo laneflow --data-repo "$data" report task "$task" --fields total_runs,total_tokens,metric_coverage.total_tokens
art --json --repo laneflow --data-repo "$data" report task "$task" --fields total_runs,runs --limit 20 --offset 0
```

每次只对一个集合分页。保持同一份数据和查询条件，用 `page.next_offset` 继续，直至
返回 `null`。`total_runs` 是工作项总数。`total_tokens` 为 `null` 时，按覆盖状态解释
`metric_coverage.total_tokens`，不能把下界当作精确总量。

已知 Run 时直接用 `runs`。把 `--run "$run"` 换成 `--unmeasured` 查没有用量证据的 Run，
即使它曾声明完整。另用 `--incomplete` 或 `--failed-or-cancelled` 查缺口或失败、取消。
组合条件取交集。`matched_runs` 为零就停止。直接记录与子树记录可能重叠，不能逐行累加。

## 先核对每项指标能回答什么

对照 `runs[].end_declaration` 的收尾声明和[当前覆盖情况][metrics]。工作项、Run、
分组、比较中的整段样本和诊断报告都提供 `metric_coverage`。逐项看 `state`、
`measured`、`eligible` 与 `reasons`，原因可能重叠。

| 状态             | 如何报告                                   |
| :--------------- | :----------------------------------------- |
| `exact`          | 给出精确值                                 |
| `lower_bound`    | 给出已知下界，即使下界为零也不能说没有消耗 |
| `unknown`        | 证据不足，保留未知                         |
| `not_applicable` | 没有适用对象                               |

只有前两种状态带 `value`。核对 `request_coverage` 与独立请求清单。历史日志显示 37 次
已观测请求时，缺少独立清单就不能断言实际仅有 37 次。重读旧数据时保留口径变化，
不改写原始文件。T3 另查 `runs[].t3_turns`，披露缺失启动、部分匹配和未采集的末尾。

工具在发起时计尝试。等待输出、已有文本却未知结局、确认成功、失败或取消各自列出。
`tool_results` 包含已解析的观测，终态看 `outcomes.tools.confirmed`。Code Mode 轮询
返回时，脚本可能仍在执行。缺结果时回到发起 Run 核对晚到证据，不能由工具状态推断
Token 是否齐全。计算成功率时只用同一范围内已确认的终态，分母为零时不算。

```powershell
art --json --minify --repo laneflow --data-repo "$data" report doctor
```

`doctor` 覆盖整个数据集。同时看 `lower_bound_runs` 与 `completeness_gaps`，另查
`open_runs` 中超过一天未结束的 Run。Claude Code 转录的 `coverage_checks` 见
[来源说明][art-coverage]。补导前按遥测 Skill 第 3.5 节核对授权。
对 `unresolved_commits` 中的重写失败，按原 Run 核对整条链和 `unresolved_reason`。
最终 PR 提交全部映射成功，仍可能有旧关联无法解析。

## 哪个引擎、执行者和模型承担了工作

```powershell
art --json --minify --repo laneflow --data-repo "$data" report task "$task" --members
art --json --minify --repo laneflow --data-repo "$data" report breakdown "$task" --by runtime
```

用 [`breakdown`][art-breakdown] 查看分布。`--by role`（默认）、`harness` 与 `status`
按 Run 分组。`runtime` 与 `agent` 只统计已有执行绑定的计量，执行者键为
`<run_id>:<agent_ref>`。根引擎声明不能代替子 Agent 身份。保留旧记录中未归属的份额。
用 `--members` 核对具体分工、修正与争议。区分原始关联和 `member_work.analysis`
中的有效归属。评审独立性还需核实执行者身份。修复者后续自检不能计作独立通过，
即使另开了 Run 或撤回标签，也要检查原生子 Agent 与委派关系。

对照 `model_evidence` 中的配置、请求和提供方返回三种模型身份。`--by model` 看原生
模型和生效档位，`--by reported-model` 只认该请求唯一的提供方模型证据。缺失或冲突时
保留未归属，不用配置代填。`--by all` 可同时查看可用分布，不跨维度累加。

## Token 花在哪里，时间是否重叠

```powershell
art --json --minify --repo laneflow --data-repo "$data" report breakdown "$task" --by model
```

- **Token**。输入加输出已包含缓存和推理子项。区分实测零、未知和
  `observed_tokens` 下界，不用两个下界相减推算差额。保留未归属部分，
  不按模型记录数分摊 Token 或墙钟时间。
- **时间**。同时给出 `timing.reported_wall_ms` 和 `timing.wall_records`。仅在已核实
  时钟可比时加 `--same-clock`。先看 `timing.unavailable_reason` 和冲突，再区分
  区间并集 `union_ms`、首末跨度 `span_ms` 与并行时长 `parallel_ms`。
  并行时长不能推算节省的时间，Run 墙钟之和也不能代替交付历时。补登记时区分登记、
  请求观测、工具活动、工作与交付时间，先看 `timing.backfill_coverage.unverified_records`。
  无时间戳的原生请求可计次数，耗时仍未知。
- **费用**。`agent-run-registry` `0.13.0` 内置 `2026-12-30` 参考价表。用
  `art registry pricelist` 离线查看。已登记的模型可能没有公开价格，此时不能按零计价。
  查询阶段只读重算，不改写 Run
  JSONL 或 v1 Task link 文件。价格表更新后，同一批记录的估算可能变化，比较两份报告前先
  核对价格表版本。按提示长度分档计价的模型只用基础单价，长提示的估算可能偏低。
  原生请求费用优先。不同 `cost_basis`（`sdk_estimated`、`pricelist_recomputed`、
  `billed_actual`、历史或无版本的 `unknown`）严格隔离，混合口径标 `mixed`、顶层金额置
  `null` 并通过 `cost_by_basis` 拆分。区分精确 `estimated_cost_usd` 与下界
  `observed_estimated_cost_usd`，一并核对 `pricing_gaps`、`pricelist_versions` 与
  `pricelist.registry_version`。订阅制按公开单价重算仍标 `pricelist_recomputed`，不得标为
  `billed_actual`。T3 绑定请求缺少唯一的提供方模型证据时不能按参考价计费。
  假设更换模型的试算单列，缺价保留未知。

## 哪些投入有返工或重试证据

```powershell
art --json --minify --repo laneflow --data-repo "$data" report links "$task"
```

按 [`links`][art-links] 读取已核实范围，合计取并集 `linked.union`，避免重复计算交集。
已关联小计只覆盖有证据的部分。区分请求重试、工具重试与另开 Run 的返工，失败尝试仍计
投入。评审轮次、失败或先后顺序不能证明关联。
无证据时保留未知，不能当作零。普通工作无需写关联。确需记录时先取得授权并核实
外部证据，按[关联核对步骤][art-link-write]预览批次、核对摘要后确认，再复查报告。
共享前按遥测 Skill 第 3.7 节单独核对权限和数据仓支持情况。

## 比较同类工作项

```powershell
art --json --minify --repo laneflow --data-repo "$data" report compare --cohort "$cohort"
```

`$cohort` 指向数据仓外的本地样本清单。按 [`compare`][art-compare] 核实入组规则、
Token 口径、独立验收证据、观察窗口和截止点冻结的数据。口径不同或结果仍会变化时，
保留可比性告警，不下最终效率结论。

- **质量**。首次独立验收通过率只采用已知首次结果，同时披露未知和未提交数量。
  合并本身不能证明独立验收。
- **投入**。每个验收通过工作项的 Token 投入取 `all.per_accepted`，美元投入另取
  `all.per_accepted_cost`（读 `numerator_usd / denominator` 并保留 `lower_bound`），
  两者分子均保留失败、取消和放弃的尝试。共享 Run 只计一次，不累加各组或各工作项
  小计。确认验收数为零或验收结果未知时不算均值；分母已知且为正、投入不完整时只
  报告有依据的下界。混合 `cost_basis` 不提供统一的 `per_accepted_cost`，不得把
  不同口径金额拼成一个比率；跨调价日比较时保留 `pricelist_entry_mismatch` 告警，
  不将单价变化误判为效率变化。
- **交付**。使用已核实的开始和验收时间。分别报告质量、投入和交付历时，不合成总分。

[metrics]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/coverage.md#effective-coverage
[telemetry]: ../SKILL.md
[contract]: ../../../../docs/design/agent-run-telemetry.md
[art-breakdown]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/coverage.md#work-item-breakdown
[art-coverage]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/sources/claude_code_transcript.md#reach-exact-totals
[art-links]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/compare.md#repair-and-retry-evidence
[art-link-write]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/reconciliation.md#record-a-verified-link
[art-compare]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/compare.md#comparing-work-items
