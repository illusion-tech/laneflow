---
name: laneflow-agent-telemetry
description: LaneFlow 仓库的 AI Agent 运行遥测（art）接入工作流。覆盖跨 worktree 本地开关检查、首次未设置时的充分说明询问、全自主安装与初始化、标准 Run 生命周期（含 Agent-Run trailer）、无适配器 Harness 建单跟踪与脱敏红线。
---

# LaneFlow Agent 运行遥测（`art`）

## 先读这些

1. `docs/design/agent-run-telemetry.md`（冻结数据契约、`run_id` 语法、脱敏红线与仓库边界）
2. `docs/reference/commit-convention.md` §6（`Harness:` / `Model:` / 可选 `Agent-Run:` 顺序与格式）

进阶架构、SQLite 缓存原理与新适配器开发细节不抄入本 Skill，直接查阅工具正本：
[`illusion-tech/agent-run-tracker`][agent-run-tracker]。

## 1. 触发时机与跨 worktree 三态开关

仅在**开工执行有明确产出的任务**（功能实现、缺陷修复、治理、设计、评审等）前检查仓库级本地开关；纯问答或快速查代码不触发。

读取开关（该键保存在 `<git-common-dir>/config`，天然不入仓且跨主工作树与所有 `git worktree add` 子工作树共享）：

```powershell
git config --bool --get laneflow.telemetry.enabled
```

严格按三态语义处理：

| 结果 | 含义 | Agent 必须执行的动作 |
| :--- | :--- | :--- |
| `true`（退出码 `0`） | 已明确启用 | 执行第 2 节环境就绪检查，随后按第 3 节运行生命周期记录本次任务 |
| `false`（退出码 `0`） | 已明确关闭 | 静默跳过，不再重复询问或打扰开发人员 |
| 未设置（退出码 `1`） | 尚未做过选择 | **必须向开发人员明确询问**是否启用，不得默认跳过也不得擅自开启 |

### 未设置时的询问要求

向开发人员询问时，**必须一次提供足够信息帮助判断**：

1. **用途**：使用外部工具 `agent-run-tracker`（`art`）记录本次任务的运行元数据（`Harness`、`Model`、`effort`、耗时、工具调用计数、归一化 token 及 PR 合入映射），并在 commit trailer 中附带可选的 `Agent-Run: <run_id>` 指针。
2. **隐私与脱敏边界**：落盘前强制脱敏——**绝不记录**对话正文、Prompt、shell 命令参数原文、本机绝对路径、账号或私人实付账单；遥测数据**不写入 LaneFlow 主仓**，可选择公开数据仓（`illusion-tech/laneflow-agent-runs`）或本机/私有仓。
3. **持久化效果**：得到明确答复后，Agent 会将选择写入 `git config laneflow.telemetry.enabled`（仅存本机 `.git/config`，跨所有 worktree 生效、绝不入仓），后续不再重复询问；随时可通过 `git config` 变更。

根据答复持久化：

- **答复不启用**：立即执行 `git config laneflow.telemetry.enabled false`，随后静默跳过遥测并进入主任务。
- **答复启用**：立即进入第 2 节**全自主初始化**，无需人工手动敲命令。
- **非交互 / 无人值守环境**：无法向开发人员询问时，本次临时跳过且**不写入** `false`，留待下次交互确认。

## 2. 全自主初始化（得到允许后）

当开发人员同意启用（或开关为 `true` 但本机尚未完成初始化）时，由 Agent **全自主完成整套环境搭建**，最多仅向开发人员确认 1 项必要偏好（若尚未明确）：

- **必要确认项（按需，最多 2 项）**：
  1. **数据仓去向**：默认将公开数据仓 `illusion-tech/laneflow-agent-runs` 克隆到主仓同级目录（如 `<workspace-parent>/laneflow-agent-runs`），还是使用开发人员指定的已有本地/私有数据仓路径？
  2. **数据仓发布策略**（持久化到 `git config laneflow.telemetry.publish`）：
     - `pr`（公开数据仓推荐）：校验通过后自动切独立分支并创建 PR，走数据仓 CI 脱敏校验；
     - `push`（私有仓适用）：校验通过后直接拉取并推送；
     - `local`（仅本地分析）：只落盘与校验，不推送远端。

确认后由 Agent 自主依次执行（不要把命令列表甩给人工执行）：

1. **检查并安装 `art`**：
   ```powershell
   art --version
   ```
   若未安装，则自主执行安装：
   ```powershell
   cargo install --git https://github.com/illusion-tech/agent-run-tracker
   ```
2. **准备数据仓目录**：若目标数据仓目录不存在，自主执行 `git clone https://github.com/illusion-tech/laneflow-agent-runs <telemetry-root>`（或按用户指定路径初始化本地仓）。
3. **初始化用户配置**（写入 `~/.config/art/config.json`，不污染 LaneFlow 仓库）：
   ```powershell
   art init --data-repo <telemetry-root> --repo laneflow
   ```
4. **写入仓库开关与发布策略**：
   ```powershell
   git config laneflow.telemetry.enabled true
   git config laneflow.telemetry.publish <pr|push|local>
   ```
5. **冒烟验证**：运行 `art validate` 与 `art run status` 确认环境就绪，直接进入第 3 节开工记录。

若因网络、权限等外部环境受限确实无法自动完成某一步，明确告知阻塞点与原因，并继续完成主任务（遥测永不阻断主仓开发）。

## 3. 标准任务生命周期（`art` 核心命令速查）

`art` 通过 `<git-dir>/art/active-run.json` 维护每个 worktree 独立的活跃 Run 状态，多 worktree 并行开发互不干扰。

1. **开工启动 Run 并固定日志边界**：
   ```powershell
   art run start --task gh:illusion-tech/laneflow#<issue> --role <implementation|review|research|verification|triage> --harness <harness_id> --harness-version <ver>
   ```
   记录返回的 `run_<26 位小写 Crockford Base32 ULID>`（也可随时通过 `art run status --json` 读取）。
   **跨任务复用同一会话时（遵守 `docs/design/agent-run-telemetry.md` §2.2）**：必须在开工时同步记录来源会话标识与起始游标/基线（如 Antigravity 记录起始 `step_index` 或起始毫秒时间戳），作为收尾切片边界，禁止在收尾时把整份历史会话日志重复导入新 Run。
2. **提交写入 `Agent-Run:` 并关联 OID**：
   - 在 commit message 的末尾 trailer 段，将 `Agent-Run: <run_id>` 紧跟写在 `Model:` 的下一行、`Refs:` / `Closes:` 之前：
     ```text
     Harness: <已登记规范 ID>
     Model: <已登记规范 ID>
     Agent-Run: run_<26 位小写 Crockford Base32 ULID>
     Refs: #<issue>
     ```
   - 每次提交完成后关联当前 commit OID（默认 `HEAD`）：
     ```powershell
     art run link-commit
     ```
3. **按本 Run 边界导入日志与收尾**：
   - 若当前 Harness 已有受支持适配器，先干跑脱敏校验再导入，且**必须限定为本 Run 的日志范围**（同一会话跨多任务时严禁整文件重导）：
     - **Antigravity**（支持 `--from-step` / `--to-step` 或 `--since-ms` / `--until-ms` 切片，会话终止/中止时按需附加 `--finalize`）：
       ```powershell
       art ingest inspect antigravity --file <log-file> --from-step <N> --to-step <M>
       art ingest antigravity --file <log-file> --from-step <N> --to-step <M>
       ```
       （按时间切片时改用 `--since-ms <MS> --until-ms <MS>`。）
     - **Codex / Claude Code**（当前 `art v0.2.1` 正式 `ingest` 不接受上述切片参数，须传入已限定为本 Run 范围的独立会话日志或已切分输入及必要基线）：
       ```powershell
       art ingest inspect <codex|claude-code> --file <run-scoped-log-file>
       art ingest <codex|claude-code> --file <run-scoped-log-file>
       ```
     若跨任务长会话无法可靠划定或切分本 Run 边界，不得盲目整文件导入，应显式以 `--completeness partial --gap-reason <reason>` 收尾并记录缺口。
   - **任务结果（`--status`）与遥测完整度（`--completeness`）须分别表达**（`art run end` 默认 `--completeness complete`，不会因缺少用量而自动降级）：
     - 已完整导入本 Run 日志的常规收尾（**无论成功、失败或取消都必须记录**）：
       ```powershell
       art run end --status <succeeded|failed|cancelled|aborted|incomplete>
       ```
     - 当前 Harness 尚无适配器时，不伪造 token，收尾时**必须显式写入完整度与缺口原因**，并执行第 4 节建单跟踪：
       ```powershell
       art run end --status <succeeded|failed|cancelled|aborted|incomplete> --completeness partial --gap-reason unsupported_harness_adapter
       ```
4. **PR 经 Merge Queue Rebase 合入 `main` 后回填并按策略发布**：
   ```powershell
   art sync pr --pr <pr_number> --pr-range <base>..<pr_head> --main-range <main_before>..<main_after> --task gh:illusion-tech/laneflow#<issue>
   art validate
   art report doctor
   ```
   若无 PR 闭环的任务（如纯调研/评审），使用 `art sync task` 记录结单状态。校验通过后，读取 `git config --get laneflow.telemetry.publish`（未设置时询问开发人员并持久化）执行发布：
   - **`pr`（公开数据仓推荐）**：为避免并发 Agent 互相干扰数据仓主工作树，**禁止在数据仓主目录直接切换分支，也禁止 `git add -A`**；基于数据仓 `origin/main` 在临时目录创建独立 `git worktree`（分支名如 `telemetry/laneflow-pr-<pr_number>` 或 `telemetry/<run_id>`），仅复制并精确 `git add` 本次任务生成的 `runs/YYYY-MM/<run_id>.jsonl` 与对应的 `prs/.../pr-<n>.json` / `tasks/.../task-<n>.json`，在临时 worktree 中复跑 `art validate` 后提交推送并创建 PR，随后立即清理临时 worktree。
   - **`push`（仅私有仓）**：拉取最新远端后，仅精确暂存本次任务生成的文件并推送。
   - **`local`**：保持本地落盘与校验，不推送远端。

## 4. 无适配器 Harness 的跟踪要求

当开关已开启，且当前会话使用的已登记 `harness_id` 尚无对应的 `art ingest` 适配器时：

1. 本次任务仍完整执行 `art run start` → `Agent-Run:` → `art run link-commit` → `art run end --status <status> --completeness partial --gap-reason unsupported_harness_adapter`，确保 `art report doctor` 与汇总报告显式呈现完整度缺口。
2. 先在 `illusion-tech/agent-run-tracker` 查重，避免重复建单：
   ```powershell
   gh issue list --repo illusion-tech/agent-run-tracker --search "<harness_id>" --state all
   ```
3. 若尚未存在对应跟踪 Issue，则在 `illusion-tech/agent-run-tracker` 创建 Issue，内容必须充分且脱敏：
   - **规范标识与环境**：`harness_id`（对应 `xtask/data/harness-registry.json`）、`harness_version`、入口形态（`cli`/`desktop`/`ide`/`ide-extension`/`web`）与操作系统；
   - **遥测出口线索**：已观测到的本地日志格式、OTel 导出能力或 CLI/SDK 接口线索；若确认无官方导出接口则明确注明；
   - **契约缺口清单**：对照 `docs/design/agent-run-telemetry.md` 列出当前缺失的字段（token、effort、逐请求延迟、工具调用等）；
   - **脱敏检查**：Issue 正文严禁包含任何本机绝对路径、会话正文、Prompt、命令参数原文或凭证。

## 5. 硬性红线

- **绝不**把原始运行 JSONL、SQLite 缓存（`telemetry.db`）、本机绝对路径或实付账单写入 LaneFlow 主仓或公开数据仓。
- **绝不**在 commit message 中写入 token、耗时、费用或 `Effort:` 等易变汇总值。
- **绝不**把 `art` 运行结果、覆盖率或上传状态作为 LaneFlow PR 或合并队列的阻断门禁。

[agent-run-tracker]: https://github.com/illusion-tech/agent-run-tracker
