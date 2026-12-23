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

工作项总量取 `task`。已知 Run 时直接用 `runs`。查覆盖缺口或失败、取消、中止时，
分别用 `--incomplete` 或 `--failed-or-cancelled` 替换 `--run "$run"`。组合条件取交集。
`matched_runs` 为零就停止。直接记录与子树记录可能重叠，不能逐行累加还原总量。

## 哪些用量只是下限

```powershell
art --json --minify --repo laneflow --data-repo "$data" report doctor
```

`report doctor` 覆盖整个数据集，按原因分开列出：

- `lower_bound_runs`：用量合计只是下限，但没有须处理的缺口，包括以 `uncollected_tail`
  收尾的 Run。MiniMax Code、ZCode、Codex CLI 和 Claude Code 会话事件等来源不能证明记录
  齐全，其 Run 以 `complete` 结束时也只有下限。
- `completeness_gaps`：缺少记录的 Run。要找出全部非完整的 Run，须同时读这两个数组。
- `open_runs`：开始超过一天仍未结束的 Run，包括延后结束而未执行 `finalize` 的。

Claude Code 转录 Run 的 `coverage_checks` 列出未通过的覆盖检查，处理方法见
[来源说明][art-coverage]。补导会写入记录，按遥测 Skill 第 3.5 节另行取得授权。

## Token 花在哪里，时间是否重叠

```powershell
art --json --minify --repo laneflow --data-repo "$data" report breakdown "$task" --by model
```

用 [`breakdown`][art-breakdown] 选择一个维度。`--by` 可选 `role`（默认）、`harness`、
`model` 或 `status`。不跨维度累加。报告覆盖情况和缺口原因。

- **Token**。输入加输出已包含缓存和推理子项。区分实测零、未知和
  `observed_tokens` 下界，不用两个下界相减推算差额。保留未归属部分，
  不按模型记录数分摊 Token 或墙钟时间。
- **时间**。同时给出 `timing.reported_wall_ms` 和 `timing.wall_records`。仅在已核实
  时钟可比时加 `--same-clock`。先看 `timing.unavailable_reason` 和冲突，再区分
  区间并集 `union_ms`、首末跨度 `span_ms` 与并行时长 `parallel_ms`。
  并行时长不能推算节省的时间，Run 墙钟之和也不能代替交付历时。
- **费用**。`agent-run-registry` `0.11.0` 内置公开参考价格表 `2026-12-23`，覆盖 26 个
  模型（可用 `art registry pricelist` 离线查看），报告查询阶段只读重算，不改写 Run
  JSONL 或 v1 Task link 文件。价格表更新后，同一批记录的估算可能变化，比较两份报告前先
  核对价格表版本。按提示长度分档计价的模型只用基础单价，长提示的估算可能偏低。
  原生请求费用优先；不同 `cost_basis`（`sdk_estimated`、`pricelist_recomputed`、
  `billed_actual`、历史或无版本的 `unknown`）严格隔离，混合口径标 `mixed`、顶层金额置
  `null` 并通过 `cost_by_basis` 拆分。区分精确 `estimated_cost_usd` 与下界
  `observed_estimated_cost_usd`，一并核对 `pricing_gaps`、`pricelist_versions` 与
  `pricelist.registry_version`；订阅制按公开单价重算仍标 `pricelist_recomputed`，不得标为
  `billed_actual`。

## 哪些投入有返工或重试证据

```powershell
art --json --minify --repo laneflow --data-repo "$data" report links "$task"
```

按 [`links`][art-links] 读取已核实范围，合计取并集 `linked.union`，避免重复计算交集。
已关联小计不能代表全部成本。评审轮次、失败或先后顺序不能证明关联。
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

[telemetry]: ../SKILL.md
[contract]: ../../../../docs/design/agent-run-telemetry.md
[art-breakdown]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.11.0/docs/cli-design.md#work-item-breakdown
[art-coverage]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.11.0/skills/agent-run-tracker/references/sources/claude_code_transcript.md#reach-exact-totals
[art-links]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.11.0/docs/cli-design.md#repair-and-retry-evidence
[art-link-write]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.11.0/skills/agent-run-tracker/references/reconciliation.md#record-a-verified-link
[art-compare]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.11.0/docs/cli-design.md#comparing-work-items
