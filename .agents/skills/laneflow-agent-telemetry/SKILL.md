---
name: laneflow-agent-telemetry
description: LaneFlow 的可选 AI Agent 运行遥测（art）。开工前检查跨 worktree 的本地开关；开关未设置时说明并询问，同意后自主初始化；记录每个任务的 Run（启动、Agent-Run trailer、按区间导入、收尾、合并后回填与发布）；为无适配器的 Harness 建单跟踪。
---

# LaneFlow Agent 运行遥测（`art`）

本 Skill 只写 LaneFlow 的约定和容易出错的要点。命令的完整参数与前置核对以 ART
自带的 Skill 为准：

- [ART Skill][art-skill]（面向 `art 0.3.3`）、[导入指南][art-ingestion]、
  [核对指南][art-reconciliation]
- `docs/design/agent-run-telemetry.md`：数据契约、`run_id` 语法、脱敏要求与仓库边界
- `docs/reference/commit-convention.md` §6：`Harness:` / `Model:` / `Agent-Run:` 的顺序与格式

工具的架构与适配器开发见 [`illusion-tech/agent-run-tracker`][agent-run-tracker]。

## 1. 开关

开工执行有明确产出的任务（实现、修复、治理、设计、评审等）前读取开关；纯问答或
快速查代码不读。

```powershell
git config --bool --get laneflow.telemetry.enabled
```

开关存在 `<git-common-dir>/config`，不入仓，主工作树与所有 `git worktree add`
子工作树共享。

| 结果 | 处理 |
| :--- | :--- |
| `true` | 按第 2 节确认环境就绪，再按第 3 节记录本次任务 |
| `false` | 静默跳过，不再询问 |
| 未设置（退出码 `1`） | 按下文询问；不得默认跳过，也不得擅自开启 |

**询问时一次说清三点：**

1. **用途**：用外部工具 `agent-run-tracker`（`art`）记录本次任务的运行元数据
   （Harness、模型、effort、耗时、工具调用次数、token 用量与 PR 合入映射），并在
   提交中写入可选的 `Agent-Run: <run_id>`。
2. **隐私**：写入前脱敏，不记录对话正文、提示、命令参数原文、本机绝对路径、账号
   或实际账单；数据不进 LaneFlow 主仓，存放在公开数据仓
   `illusion-tech/laneflow-agent-runs` 或本机、私有仓。
3. **持久化**：答复写入 `git config laneflow.telemetry.enabled`，所有 worktree
   生效，之后不再询问，随时可改。

**按答复处理：**

- 不启用：执行 `git config laneflow.telemetry.enabled false`，继续主任务。
- 启用：按第 2 节初始化，由 Agent 执行，不让开发人员手动敲命令。
- 无人值守、无法询问：本次跳过，不写入 `false`，留待下次询问。

## 2. 初始化

开发人员同意启用，或开关为 `true` 但本机尚未就绪时执行。只在尚未明确时确认两项：

1. **数据仓位置**：把公开数据仓克隆到主仓同级目录（如
   `<workspace-parent>/laneflow-agent-runs`），还是使用开发人员指定的本机或私有仓。
2. **发布策略**（`git config laneflow.telemetry.publish`）：
   - `pr`：公开数据仓用。校验通过后开 PR，由数据仓 CI 再次校验。
   - `push`：私有仓用。校验通过后直接推送。
   - `local`：只在本机写入与校验，不推送。

然后依次执行：

1. **安装 `art`**：`art --version` 要求不低于 `0.3.3`。未安装或版本较旧时：

   ```powershell
   cargo install agent-run-tracker --version 0.3.3 --locked
   ```

   crates.io 上的包由 ART 的发布工作流经可信发布上传，来源提交见对应版本的 GitHub
   Release。须从核对过的提交构建时，按 [ART Skill][art-skill] 检出 `v0.3.3` 标签
   指向的提交再安装。
2. **准备数据仓**：目录不存在时克隆
   `https://github.com/illusion-tech/laneflow-agent-runs`，或按开发人员指定的路径初始化。
3. **写入配置**（`~/.config/art/config.json`，不在仓库内）：

   ```powershell
   art init --data-repo <telemetry-root> --repo laneflow
   git config laneflow.telemetry.enabled true
   git config laneflow.telemetry.publish <pr|push|local>
   ```

4. **确认就绪**：`art validate` 与 `art --json run status` 均成功。

某一步因网络、权限等原因无法完成时，说明阻塞点与原因，继续主任务。遥测从不阻断
主仓开发。

## 3. 每个任务的记录

活跃 Run 记录在 `<git-dir>/art/active-run.json`，每个 worktree 各自独立。

### 3.1 开工

1. **记录采集起点**，在启动 Run 之前完成。执行 `art run start` 的那个请求本身属于本
   Run，且早于 Run 的起点，所以起点不能用 Run 的开始时间代替：

   | 来源 | 起点 |
   | :--- | :--- |
   | Claude Code | 本任务首条提示的时间；一条提示承载多项任务时，取经核对的首个请求开始时间 |
   | Antigravity | 首个请求的 `step_index` 或时间 |
   | Codex Desktop | 首个请求的原生 ordinal |

2. **确定 `--harness-version`**。Claude Code 取本会话转录中最后一条带 `version` 的
   记录，即会话引擎版本；不用 Desktop 应用版本，也不用 `claude --version`（它报告
   安装的 CLI，可能与 Desktop 会话的引擎不同）。
3. **启动**：`active` 为 `null` 时才启动，保存返回的 `run_id`。

   ```powershell
   art --json run status
   art --json run start --task gh:illusion-tech/laneflow#<issue> --role <implementation|review|research|verification|triage> --harness <harness_id> --harness-version <version>
   ```

### 3.2 提交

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

### 3.3 导入与收尾

按 [导入指南][art-ingestion]先预览，再以相同的区间与选项导入。只导入本 Run 的区间；
同一会话承载多个任务时遵守 `docs/design/agent-run-telemetry.md` §2.2，不得整文件导入。

| 来源 | 区间参数 | 下界 |
| :--- | :--- | :--- |
| Claude Code | `--since-ms` / `--until-ms`（按请求起点选择，回复与工具随请求归属） | 3.1 记录的起点 |
| Codex Desktop | `--from-ordinal` / `--to-ordinal` | 3.1 记录的 ordinal |
| Antigravity | `--from-step` / `--to-step` 或 `--since-ms` / `--until-ms` | 3.1 记录的 step 或时间 |

- **续接会话**：任务在上下文用尽后的续接会话中继续时，上一会话的文件按它自己的区间
  导入；新文件从它自己写入的首条提示开始。
- **待定计数**：Claude Code 的预览与导入报告 `pending_requests` / `pending_tools`。
  每个文件、每个区间最近一次报告都为零，才能以完整覆盖收尾；否则以
  `--completeness partial --gap-reason missing_response_records` 收尾，之后按同一区间
  补导。被重发的请求尝试在重发写入后即视为结束，不计为待定。
- **`--finalize`**：只用于已停止写入的会话日志。
- **无法划定区间**：不导入，以 `partial` 和具体的缺口原因收尾。

收尾时分别给出任务结果（`--status`）与遥测完整度（`--completeness`）。成功、失败、
取消都要收尾。`art run end` 默认 `--completeness complete`，不会因缺少用量自动降级。

### 3.4 合并后回填与发布

PR 经 Merge Queue rebase 合入 `main` 后：

```powershell
art sync pr --pr <pr_number> --pr-range <base>..<pr_head> --main-range <main_before>..<main_after> --task gh:illusion-tech/laneflow#<issue>
art validate
art report doctor
```

没有 PR 的任务（如纯调研、评审）改用 `art sync task`。校验通过后，按
`git config --get laneflow.telemetry.publish` 的发布策略处理（未设置时询问并写入）：

- **`pr`**：基于数据仓 `origin/main` 在临时目录创建独立的 `git worktree`（分支名如
  `telemetry/laneflow-pr-<pr_number>`），只复制本任务的
  `runs/YYYY-MM/<run_id>.jsonl` 与对应的 `prs/.../pr-<n>.json` 或
  `tasks/.../task-<n>.json`，逐个 `git add`。在临时 worktree 中复跑 `art validate`，
  提交、推送、开 PR，然后删除临时 worktree。不在数据仓主目录切换分支，不用
  `git add -A`，以免干扰并行的 Agent。
- **`push`**：拉取远端后，只暂存本任务的文件并推送。
- **`local`**：不推送。

## 4. 无适配器的 Harness

开关开启，而当前已登记的 `harness_id` 没有 `art ingest` 适配器时：

1. 照常执行第 3 节，收尾使用
   `--completeness partial --gap-reason unsupported_harness_adapter`，不伪造 token。
2. 在 `illusion-tech/agent-run-tracker` 查重：

   ```powershell
   gh issue list --repo illusion-tech/agent-run-tracker --search "<harness_id>" --state all
   ```

3. 没有跟踪 Issue 时新建，写明：
   - `harness_id`（见 `xtask/data/harness-registry.json`）、`harness_version`、入口形态
     （`cli` / `desktop` / `ide` / `ide-extension` / `web`）与操作系统；
   - 已观测到的本地日志格式、OTel 导出能力或 CLI / SDK 接口；确认没有官方导出接口时注明；
   - 对照 `docs/design/agent-run-telemetry.md` 缺失的字段（token、effort、逐请求延迟、
     工具调用等）。

   正文不得包含本机绝对路径、会话正文、提示、命令参数原文或凭据。

## 5. 禁止事项

- 不把原始日志、SQLite 缓存（`telemetry.db`）、本机绝对路径或实际账单写入 LaneFlow
  主仓或公开数据仓。
- 不在提交说明中写 token、耗时、费用或 `Effort:` 等会变化的汇总值。
- 不把 `art` 的运行结果、覆盖率或发布状态作为 LaneFlow PR 或 Merge Queue 的阻断检查。

[agent-run-tracker]: https://github.com/illusion-tech/agent-run-tracker
[art-skill]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.3.3/skills/agent-run-tracker/SKILL.md
[art-ingestion]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.3.3/skills/agent-run-tracker/references/ingestion.md
[art-reconciliation]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.3.3/skills/agent-run-tracker/references/reconciliation.md
