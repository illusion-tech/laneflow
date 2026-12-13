---
name: laneflow-agent-telemetry
description: LaneFlow 的可选 AI Agent 运行遥测（art）。开工前检查跨 worktree 的本地开关；开关未设置时说明并询问，同意后自主初始化；按契约划定 Agent 运行并关联工作项（开工、Agent-Run trailer、按区间导入、收尾、合并后回填，经 art publish 发布）；为无适配器的 Harness 建单跟踪。
---

# LaneFlow Agent 运行遥测（`art`）

本 Skill 只写 LaneFlow 的约定和容易出错的要点。命令的完整参数与前置核对以 ART
自带的 Skill 为准：

- [ART Skill][art-skill]（面向 `art 0.5.2`）、[导入指南][art-ingestion]、
  [核对指南][art-reconciliation]
- `docs/design/agent-run-telemetry.md`：数据契约、Agent 运行的边界、工作项关联、
  `run_id` 语法、脱敏要求与仓库边界
- `docs/reference/commit-convention.md` §6：`Harness:` / `Model:` / `Agent-Run:` 的顺序与格式

工具的架构与适配器开发见 [`illusion-tech/agent-run-tracker`][agent-run-tracker]。

用词以契约和术语表为准：**工作项**（`Task`）是 LaneFlow 的一个 Issue，或没有对应
Issue 的 PR；**Agent 运行**（`Run`）是一个执行框架会话对其工作项的一段连续工作；
**执行框架会话**（`Session`）是 Harness 中持续存在的交互会话或线程。本 Skill 中可以
直接写 Run，但不简称“运行”，也不把工作项称作“任务”。

## 1. 开关

开工处理有明确产出的工作（实现、修复、治理、设计、评审等）前读取开关；纯问答或
快速查代码不读。

```powershell
git config --bool --get laneflow.telemetry.enabled
```

开关存在 `<git-common-dir>/config`，不入仓，主工作树与所有 `git worktree add`
子工作树共享。

| 结果 | 处理 |
| :--- | :--- |
| `true` | 按第 2 节确认环境就绪，再按第 3 节记录 Agent 运行 |
| `false` | 静默跳过，不再询问 |
| 未设置（退出码 `1`） | 按下文询问；不得默认跳过，也不得擅自开启 |

**询问时一次说清三点：**

1. **用途**：用外部工具 `agent-run-tracker`（`art`）记录 Agent 运行的元数据
   （Harness、模型、effort、耗时、工具调用次数、token 用量与 PR 合入映射），并在
   提交中写入可选的 `Agent-Run: <run_id>`。
2. **隐私**：写入前脱敏，不记录对话正文、提示、命令参数原文、本机绝对路径、账号
   或实际账单；数据不进 LaneFlow 主仓，存放在公开数据仓
   `illusion-tech/laneflow-agent-runs` 或本机、私有仓。
3. **持久化**：答复写入 `git config laneflow.telemetry.enabled`，所有 worktree
   生效，之后不再询问，随时可改。

**按答复处理：**

- 不启用：执行 `git config laneflow.telemetry.enabled false`，继续主工作。
- 启用：按第 2 节初始化，由 Agent 执行，不让开发人员手动敲命令。
- 无人值守、无法询问：本次跳过，不写入 `false`，留待下次询问。

## 2. 初始化

开发人员同意启用，或开关为 `true` 但本机尚未就绪时执行。只在尚未明确时确认两项：

1. **数据仓位置**：把公开数据仓克隆到主仓同级目录（如
   `<workspace-parent>/laneflow-agent-runs`），还是使用开发人员指定的本机或私有仓。
2. **发布方式**（`git config laneflow.telemetry.publish`）：

   | 值 | 适用 | 发布 |
   | :--- | :--- | :--- |
   | `pr` | 公开数据仓 | `art publish --via pr --auto-merge`：开出数据 PR 并打开它的自动合并开关，数据仓的检查通过后经合并队列合入 |
   | `push` | 私有仓 | `art publish --via push`：校验通过后直接推送到数据仓的默认分支 |
   | `local` | 只在本机保存 | 不调用 `art publish` |

然后依次执行：

1. **安装 `art`**：`art --version` 要求不低于 `0.5.2`，第 3.5 节的待定计数按该版本说明。
   未安装或版本较旧时：

   ```powershell
   cargo install agent-run-tracker --version 0.5.2 --locked
   ```

   crates.io 上的包由 ART 的发布工作流经可信发布上传，来源提交见对应版本的 GitHub
   Release。须从核对过的提交构建时，按 [ART Skill][art-skill] 检出 `v0.5.2` 标签
   指向的提交再安装。`0.5` 起只读写 Schema 3：由 `0.4` 开始、尚未结束的 Run，先按
   [ART 的转换说明][art-schema-v3]转换为 Schema 3 再继续写入。
2. **准备数据仓**：目录不存在时克隆
   `https://github.com/illusion-tech/laneflow-agent-runs`，或按开发人员指定的路径初始化。
   数据仓须含数据集声明 `data/v1/datasets.json`；公开数据仓已声明 `laneflow` 数据集，
   自建的数据仓由其维护者写入同样的声明。
3. **写入配置**（`~/.config/art/config.json`，不在仓库内）：

   ```powershell
   art init --data-repo <telemetry-root> --repo laneflow
   git config laneflow.telemetry.enabled true
   git config laneflow.telemetry.publish <pr|push|local>
   ```

4. **确认就绪**：`art validate` 与 `art --json run status` 均成功。发布方式为 `pr` 时，
   `gh auth status --hostname github.com` 也须成功。

某一步因网络、权限等原因无法完成时，说明阻塞点与原因，继续主工作。遥测从不阻断
主仓开发。

## 3. Agent 运行的记录

活跃 Run 记录在 `<git-dir>/art/active-run.json`，每个 worktree 各自独立。

### 3.1 开新 Run 还是沿用

边界只依据工作项、执行框架会话身份，以及续接、分叉、子 Agent 等能从记录核对的事实
划定，不依据“开始了新一轮工作”这类判断（契约 [§2.2][contract-run-boundaries]）：

| 情形 | 处理 |
| :--- | :--- |
| 同一执行框架会话继续处理同样的工作项 | 沿用当前 Run；等待回复多久都不切分 |
| 执行框架会话改为处理其他工作项 | 结束当前 Run，开新 Run；之后回到原工作项也开新 Run |
| 开工时确定一起处理的一批工作项 | 一个 Run 关联这一批工作项，按第 3.3 节声明 |
| 上下文用尽后，由执行框架记录为接续上一会话的新执行框架会话 | 沿用当前 Run，各执行框架会话的文件按各自的区间导入 |
| 人另开新的执行框架会话继续同一工作项 | 开新 Run |
| 分叉出的执行框架会话 | 开新 Run |
| 执行框架会话内的子 Agent | 并入主 Run，不另开 |
| 同一 Run 中从调研转为实现 | 不切分，`--role` 保持开工时的值 |

Run 结束后不再续写；之后再处理同一工作项，开新 Run。

### 3.2 开工

1. **记录采集起点**，在启动 Run 之前完成。执行 `art run start` 的那个请求本身属于本
   Run，且早于 Run 的起点，所以起点不能用 Run 的开始时间代替：

   | 来源 | 起点 |
   | :--- | :--- |
   | Claude Code | 本 Run 首条提示的时间；这条提示同时涉及上一个 Run 的收尾时，取经核对的本 Run 首个请求开始时间 |
   | Antigravity | 首个请求的 `step_index` 或时间 |
   | Codex Desktop | 首个请求的原生 ordinal |

2. **确定 `--harness-version`**。Claude Code 取本会话转录中最后一条带 `version` 的
   记录，即会话引擎版本；不用 Desktop 应用版本，也不用 `claude --version`（它报告
   安装的 CLI，可能与 Desktop 会话的引擎不同）。
3. **启动**：`active` 为 `null` 时才启动，保存返回的 `run_id`。开工时已知的每个工作项
   各给一个 `--task`：

   ```powershell
   art --json run status
   art --json run start --task gh:illusion-tech/laneflow#<issue> [--task gh:illusion-tech/laneflow#<issue> ...] --role <implementation|review|research|verification|triage> --harness <harness_id> --harness-version <version>
   ```

   开工时还没有对应的 Issue 时，可以先不带 `--task` 启动，按第 3.3 节补充关联。

### 3.3 关联工作项

- 工作项只能是 `illusion-tech/laneflow` 的 Issue，或没有对应 Issue 的 PR（如
  Dependabot PR）。其他仓库的工作项（如 ART 或数据仓自身的 Issue）不记入 LaneFlow
  数据集，`art` 会拒绝。
- 开工时还没有 Issue 的，在 Run 结束前建好 Issue 并补充关联；一批工作项在 Run 进行中
  加入新的工作项时同样补充：

  ```powershell
  art --json run link-task --task gh:illusion-tech/laneflow#<issue>
  ```

- 关联只增不删；Run 结束后不能再补充。
- Run 结束时仍未关联工作项的，不得发布。

### 3.4 提交

在 trailer 段的 `Model:` 之后、`Refs:` / `Closes:` 之前写 `Agent-Run:`，提交后关联：

```text
Harness: <已登记规范 ID>
Model: <已登记规范 ID>
Agent-Run: <run_id>
Refs: #<issue>
```

```powershell
art --json run link-commit
```

rebase 后提交 ID 改变时，对新提交再关联一次。

### 3.5 导入与收尾

按 [导入指南][art-ingestion]先预览，再以相同的区间与选项导入。只导入本 Run 的区间；
同一执行框架会话承载多个 Run 时遵守 `docs/design/agent-run-telemetry.md` 的边界规则，
不得整文件导入。

| 来源 | 区间参数 | 下界 |
| :--- | :--- | :--- |
| Claude Code | `--since-ms` / `--until-ms`（按请求起点选择，回复与工具随请求归属） | 3.2 记录的起点 |
| Codex Desktop | `--from-ordinal` / `--to-ordinal` | 3.2 记录的 ordinal |
| Antigravity | `--from-step` / `--to-step` 或 `--since-ms` / `--until-ms` | 3.2 记录的 step 或时间 |

- **续接的执行框架会话**：Run 在上下文用尽后的续接执行框架会话中继续时，上一执行
  框架会话的文件按它自己的区间导入；新文件从它自己写入的首条提示开始。
- **待定计数**：Claude Code 的预览与导入报告 `pending_requests` / `pending_tools`。
  每个文件、每个区间最近一次报告都为零，才能以完整覆盖收尾；否则以
  `--completeness partial --gap-reason missing_response_records` 收尾，之后按同一区间
  补导。没有回复的请求尝试，在同一执行框架会话写入下一条请求后即视为结束，不计为
  待定。
- **`--finalize`**：只用于已停止写入的会话日志。
- **无法划定区间**：不导入，以 `partial` 和具体的缺口原因收尾。

收尾时分别给出 Agent 运行的结果（`--status`）与遥测完整度（`--completeness`）。成功、
失败、取消都要收尾。`art run end` 默认 `--completeness complete`，不会因缺少用量
自动降级。

### 3.6 合并后回填与发布

工作项的 PR 经 Merge Queue rebase 合入 `main` 后回填提交映射：

```powershell
art sync pr --pr <pr_number> --pr-range <base>..<pr_head> --main-range <main_before>..<main_after> --task gh:illusion-tech/laneflow#<issue>
art report doctor
```

没有 PR 的工作项（如纯调研、评审）改用 `art sync task`。然后按
`git config --get laneflow.telemetry.publish` 的发布方式发布该工作项（未设置时询问并
写入）：

```powershell
# pr
art --json publish --task gh:illusion-tech/laneflow#<issue> --via pr --auto-merge
# push
art --json publish --task gh:illusion-tech/laneflow#<issue> --via push
```

`local` 不发布。`art publish` 选出关联该工作项的全部 Run（包括同时关联其他工作项的
Run）及其 PR、Task 记录，在临时 worktree 中对照数据仓的远端基线校验后提交，不改动
数据仓的工作树；不要再在数据仓中手工建分支、暂存、提交或推送。关联多个工作项的 Run
随每个工作项发布，与基线相同的文件不会重复发布。

检查 `--json` 输出：

- `files`：每个 `path` 都应属于本工作项；`status` 为 `unchanged` 的文件不再发布，全部
  `unchanged` 时 `published` 为 `false`，表示数据仓已有这些记录。
- `pull_request.url`（`pr` 方式）：数据 PR 的地址，报告给开发人员；
  `pull_request.auto_merge` 或 `in_merge_queue` 为 `true`，表示检查通过后会自动合入。

失败时：

- **退出码 `2`**：例如 `run_record_rewritten`（会改写已发布的记录）、`run_not_ended`、
  `run_without_work_item`、`unit_branch_ahead`（数据 PR 的分支上有本机没有的记录）。
  停止并告知开发人员，不得手工推送或改写已发布的记录来绕过。
- **退出码 `1`**：读取 stderr 的 JSON。`published` 为 `true` 或给出 `commit` 时推送已
  完成：没有 `pull_request` 时重新运行同一命令，它不会重复推送，只开出或复用 PR；有
  `pull_request_unknown: true` 时先查看该分支已有的 PR。推送被拒、提示分支已被另一次
  发布更新时，重新运行即可。

**自动合并开关的两条规定。** `docs/governance/development-gates.md` §6.3 规定检查未
全部通过时不得打开 PR 的自动合并开关，这条只适用于 LaneFlow 主仓的 PR：主仓入队前
还要处理评审讨论。数据仓的数据 PR 没有评审环节，由 `art publish --auto-merge` 在开出
PR 时打开该开关，数据仓的必需检查通过后经合并队列合入。需要开发人员先查看的数据，
发布时不带 `--auto-merge`。数据 PR 的自动合并开关一经打开，之后再次发布同一工作项时
仍保持打开。

## 4. 无适配器的 Harness

开关开启，而当前已登记的 `harness_id` 没有 `art ingest` 适配器时：

1. 照常执行第 3 节，收尾使用
   `--completeness partial --gap-reason unsupported_harness_adapter`，不伪造 token。
2. 在 `illusion-tech/agent-run-tracker` 查重：

   ```powershell
   gh issue list --repo illusion-tech/agent-run-tracker --search "<harness_id>" --state all
   ```

3. 没有跟踪 Issue 时新建，写明：
   - `harness_id`（见 [ART 的执行框架目录][art-registry]）、`harness_version`、入口形态
     （`cli` / `desktop` / `ide` / `ide-extension` / `web`）与操作系统；
   - 已观测到的本地日志格式、OTel 导出能力或 CLI / SDK 接口；确认没有官方导出接口时注明；
   - 对照 `docs/design/agent-run-telemetry.md` 缺失的字段（token、effort、逐请求延迟、
     工具调用等）。

   正文不得包含本机绝对路径、会话正文、提示、命令参数原文或凭据。

## 5. 禁止事项

- 不把原始日志、SQLite 缓存（`telemetry.db`）、本机绝对路径或实际账单写入 LaneFlow
  主仓或公开数据仓。
- 不在提交说明中写 token、耗时、费用或 `Effort:` 等会变化的汇总值。
- 不绕过 `art publish` 手工发布，不改写或删除已发布的记录。
- 不把 `art` 的运行结果、覆盖率或发布状态作为 LaneFlow PR 或 Merge Queue 的阻断检查。

[agent-run-tracker]: https://github.com/illusion-tech/agent-run-tracker
[art-skill]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.5.2/skills/agent-run-tracker/SKILL.md
[art-ingestion]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.5.2/skills/agent-run-tracker/references/ingestion.md
[art-reconciliation]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.5.2/skills/agent-run-tracker/references/reconciliation.md
[art-registry]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.5.2/docs/registry.md
[art-schema-v3]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.5.2/docs/architecture.md#67-schema-version-and-existing-data
[contract-run-boundaries]: ../../../docs/design/agent-run-telemetry.md#run-boundaries
