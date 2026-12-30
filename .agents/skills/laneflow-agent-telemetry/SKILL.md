---
name: laneflow-agent-telemetry
description: LaneFlow 的可选 AI Agent 运行遥测（art）。开工前检查跨 worktree 的本地开关；开关未设置时说明并询问，同意后自主初始化；按契约划定 Agent 运行并关联工作项（开工、Agent-Run trailer、按区间导入、收尾、核对 Token 与时间、合并后回填，经 art publish 发布）；为无适配器的 Harness 建单跟踪。
---

# LaneFlow Agent 运行遥测（`art`）

本 Skill 只写 LaneFlow 的约定和容易出错的要点。命令的完整参数与前置核对以 ART
自带的 Skill 为准：

- [ART Skill][art-skill]（面向 `art 0.13.0`）、[导入指南与来源索引][art-ingestion]、
  [桌面会话定位][art-locating]、[核对指南][art-reconciliation]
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

| 结果                 | 处理                                              |
| :------------------- | :------------------------------------------------ |
| `true`               | 按第 2 节确认环境就绪，再按第 3 节记录 Agent 运行 |
| `false`              | 静默跳过，不再询问、初始化、读日志、记录或发布    |
| 未设置（退出码 `1`） | 按下文询问；不得默认跳过，也不得擅自开启          |

只核对提交身份时按 `.agents/skills/laneflow-governance/SKILL.md` 操作。目录查询
与预检独立于遥测开关，不授予读取会话或写入数据的权限。

**询问时一次说清三点：**

1. **用途**：用外部工具 `agent-run-tracker`（`art`）记录 Agent 运行的元数据
   （Harness、模型、effort、耗时、工具调用次数、token 用量与 PR 合入映射），并在
   提交中写入可选的 `Agent-Run: <run_id>`。
2. **隐私**：写入前脱敏，不记录对话正文、提示、命令参数原文、本机绝对路径、账号
   或实际账单；数据不进 LaneFlow 主仓，存放在公开数据仓
   `illusion-tech/laneflow-agent-runs` 或本机、私有仓。
3. **持久化**：答复写入 `git config laneflow.telemetry.enabled`，所有 worktree
   生效，之后不再询问，随时可改。每次从全新克隆开始的会话（如云端会话）除外：答复只对
   这次克隆有效，询问时一并说明。

**按答复处理：**

- 不启用：执行 `git config laneflow.telemetry.enabled false`，继续主工作。
- 启用：按第 2 节初始化，由 Agent 执行，不让开发人员手动敲命令。
- 无人值守、无法询问：本次跳过，不写入 `false`，留待下次询问。只有会话期间没有开发人员
  能收到并答复询问，才算无人值守，如定时或事件触发的作业、CI 和没有对话的批处理。能收到
  答复的会话都不算，包括云端、远程和 Agent 平台上的会话，即使答复要等几个小时。

## 2. 初始化

开发人员同意启用，或开关为 `true` 但本机尚未就绪时执行。只在尚未明确时确认两项：

1. **数据仓位置**：把公开数据仓克隆到主仓同级目录（如
   `<workspace-parent>/laneflow-agent-runs`），还是使用开发人员指定的本机或私有仓。
2. **发布方式**（`git config laneflow.telemetry.publish`）：

| 值      | 适用         | 发布                                                                                                 |
| :------ | :----------- | :--------------------------------------------------------------------------------------------------- |
| `pr`    | 公开数据仓   | `art publish --via pr`：开出或更新数据 PR。授权包括合并时加 `--auto-merge`，检查通过后经合并队列合入 |
| `push`  | 私有仓       | `art publish --via push`：校验通过后直接推送到数据仓的默认分支                                       |
| `local` | 只在本机保存 | 不调用 `art publish`                                                                                 |

发布方式只决定推送到哪里，不代替每次发布前的授权（第 3.7 节）。

然后依次执行：

1. **先核对数据仓的版本**。公开数据仓以远端默认分支的 `art-version.json` 为准。
   更新远端跟踪分支后，比对版本、标签指向的完整提交和 `art --json version` 报告的
   `version`、`source` 及可用的提交信息。`xtask` 的锁文件只约束提交校验。
   下文示例适用于 0.13.0。数据仓仍固定旧版时，采集与发布沿用该版工具和配套 Skill，
   不把新版参数套到旧版上。来源或版本无法确认时，保留本地证据，暂停相关写入。
   如需保留既有安装，用 `--root` 单独安装并指定程序路径。

   ```powershell
   cargo install agent-run-tracker --version '=0.13.0' --locked
   ```

   crates.io 上的包由 ART 的发布工作流经可信发布上传，来源提交见对应版本的 GitHub
   [Release][art-release]。Release 另附预编译程序，支持 Windows `x86_64` 与 Linux
   `x86_64` / `aarch64`（glibc 2.35 起），可以代替从源码编译：

   ```powershell
   cargo binstall --strategies crate-meta-data agent-run-tracker@0.13.0
   ```

   ART 正式支持 Linux 和 Windows。macOS 无预编译程序，获准后可尝试源码构建。

   `cargo binstall` 不核对 GitHub 构建来源证明，安装后按
   [ART 的预编译程序说明][art-binary]用 `gh attestation verify` 核对。须从核对过的提交
   构建时，按 [ART Skill][art-skill] 检出 `v0.13.0` 标签指向的提交再安装。`0.5` 起只读写
   Schema 3：由 `0.4` 开始、尚未结束的 Run，先按 [ART 的转换说明][art-schema-v3]转换为
   Schema 3 再继续写入。

   升级前用原版本和原证据完成待处理的交接。共享新版记录前先升级读取器、校验器和数据仓
   锁定版本。有专用 SQLite 缓存时，按[升级说明][art-upgrade]重建，先核实 `$cache`
   可丢弃且未与他人共用。保留原始 Run 文件。无需为本次升级重写历史数据。

   `run start`、`publish` 和 `report doctor` 的 `art_pin` 仅提供诊断。`run start`
   和 `report doctor` 读取上次拉取的远端默认分支。遇到 `mismatched`、`unconfirmed`
   或 `invalid` 时说明原因，核实后再继续，不自行替换本机的 `art`。
2. **准备数据仓**：目录不存在时克隆
   `https://github.com/illusion-tech/laneflow-agent-runs`，或按开发人员指定的路径初始化。
   数据仓须含数据集声明 `data/v1/datasets.json`；公开数据仓已声明 `laneflow` 数据集，
   自建的数据仓由其维护者写入同样的声明。
3. **绑定数据仓**。将已获准使用、核实过的业务仓外数据仓根目录绝对路径保存为 `$data`。
   `--repo laneflow` 只选择数据集。非空 `ART_DATA_REPO` 优先于已保存的默认路径，
   显式 `--data-repo "$data"` 又优先于环境变量。能指定目标的命令都传这两项。
   `run status` 的读取目标由活动指针决定，按下一步核对。仅在需要保存默认值时执行
   `art init`。

   ```powershell
   art init --repo laneflow --data-repo "$data"
   git config laneflow.telemetry.enabled true
   git config laneflow.telemetry.publish <pr|push|local>
   ```

4. **确认就绪**。运行 `art --repo laneflow --data-repo "$data" validate`。发布方式为
   `pr` 时，`gh auth status --hostname github.com` 也须成功。仅在升级已有专用缓存时执行
   `art --repo laneflow --data-repo "$data" sync rebuild --db "$cache"`。

   **每次调用 `run status` 前先核对活动指针**，包括首次检查。ART 会按指针中的
   `data_repo` 和 `repo` 读取 Run 文件以取得工作项，显式参数也不能改变这次读取。

   - 在当前业务工作树用 `git rev-parse --absolute-git-dir` 确定本工作树的 Git 目录。
     先只读核对其中的 `art/active-run.json`，不要试读它指向的数据仓。
   - 只有确认指针不存在，或指针中的数据仓与数据集已核实为获准的 `$data` 和
     `laneflow` 时，才执行第 3.2 节的 `art --json run status` 并确认成功。
     目标冲突、无法核实或可能并发切换时，停止遥测，保留原指针。

某一步因网络、权限等原因无法完成时，说明阻塞点与原因，继续主工作。遥测从不阻断
主仓开发。

## 3. Agent 运行的记录

活跃 Run 记录在 `<git-dir>/art/active-run.json`，每个 worktree 各自独立。

### 3.1 开新 Run 还是沿用

按[契约 §2.2][contract-run-boundaries]核对工作项、执行框架会话与主执行者。
等待、调研转实现、仅换模型或 `effort` 可沿用 Run，保留开工时的角色。改做另一工作项、
切回、另开或分叉会话时开新 Run。一起处理的一批工作项按第 3.3 节关联。已证实的上下文
续接按各自文件的区间导入。会话内的子 Agent 并入主 Run，独立委派要核实父子证据。

**从 T3 Code 桌面端进入时**，同一线程内还要核对主引擎、提供方实例与原生会话。
任一变化或无法证实连续时另起 Run。先看[多引擎采集][t3-guide]，按其中的起点和证据
规则执行第 3.2、3.5 节，不套用直接启动 Codex 或 Claude Code 的选区方法。

**交接或漏登记时**，先核对工作树、工作项、Run、存储月份和双方会话，按
[ART 交接与补登记][art-handoff]准备私有凭据。以下命令按情形二选一，只作预览。

```powershell
art --json --repo laneflow --data-repo "$data" run handoff --evidence-file "$receipt"
art --json --repo laneflow --data-repo "$data" run backfill --evidence-file "$receipt" --file "$source"
```

- 原执行者明确释放控制权、仍持有活动指针时才交接。静默、切模型或线程相同都不能证明
  已释放。仍在并行工作时使用独立工作树。按第 2 节第 4 步核对指针与 `run status`。
  若为 `handoff_pending`，用原凭据和 `resume_selection` 恢复交接，核对接手方 ID。
- 原来没有 Run ID 才补登记。核实从 1 开始的闭区间行号、含换行符的原字节摘要和原生
  会话身份。已有原 ID 时按 `run restore` 的证据要求恢复，保留提交历史。补登记不移动活动
  指针，不计入用量。后续导入保留原行位，只能缩小范围。核对适配器实际选中的会话，
  包括目录推断和 `--session` 等参数，遇到不明、多义或冲突立即停止。
- 核实预览范围并获准写入后，原命令追加 `--expect-selection "$selection"`，值取自相应
  预览。中断恢复时取上述 `resume_selection`。旧 Run 与补登记 Run 的导入、收尾须明确传
  原 `--run` 和 `--year-month`。收尾后仍可补原区间的证据，后续新工作另开 Run。

### 3.2 开工

1. **预检工作树并查询能力**。按治理 Skill 核实主会话入口 `$harness`。已知工作项时，
   将一个完整工作项 ID 保存为 `$task`。按第 2 节核对指针，在业务工作树分别执行。
   T3 的前两条命令都加 `--runtime` 和实际引擎 ID。工作项未定时跳过第一条。

   ```powershell
   art --json --repo laneflow --data-repo "$data" preflight --task "$task" --harness "$harness"
   art --json ingest capabilities --harness "$harness"
   art --json describe run end
   ```

   [预检][art-preflight]不读取原生日志。退出码为零也可能要求停止。核对 `preflight_schema_version`、
   `decision`、`reasons` 和 `actions[].requires`。只有 `start` 才继续新建。核实已有 Run 时用
   原回执的 `--expect-run "$run" --year-month "$month"` 重查。`resume_candidate`
   仍需核实会话与角色，其他结果先处理归属、交接、清理或阻塞原因，未知值停止。
   用 `describe` 核对命令参数和副作用。需要分段续采时给能力查询加
   `--workflow incremental-replay`，核对对应来源的条件。

   核对 `art_version`、`registry_version` 和 `harness_id`。T3 还要核对引擎与时间线能力。
   成功返回 `supported: false` 时转第 4 节，跳过来源选择和预览。
   未登记或拼写不规范时按提交规范
   §6 核对，工具过旧或查询失败时按第 2 节处理，均不据此建单。
   `supported: true` 只说明本机工具支持读取某些格式，不会查找文件或证明日志可用。
2. **保存采集起点**。先按第 3.5 节核实读取授权。按实际格式选择 `sources` 中的一项，
   结合 `required_args`、`ranges`、`guidance` 和[对应来源说明][art-ingestion]，
   在 `run start` 前保存本 Run 首个请求在来源中的位置。执行 `run start` 的请求已属
   本 Run，不能拿 `started_at_ms` 代替起点。Claude Code 会话事件以轮为单位，改为保存本会话
   上一个 Run 的 `ended_at_ms`（没有则不需要）。一轮只归一个 Run：它开始时活跃的 Run，
   没有时归这一轮中最先启动的 Run，因此尽量在新的一轮里启动新 Run。只访问已获准且核实属于
   本会话的文件。T3 保存工作项首次启动的序号和对应活动，待取得 Run ID 后再预览。
   文件不可用时跳过预览和导入，记录缺口，不借用其他会话。
3. **预览并核对版本**。可在启动 Run 前按第 3.5 节预览已核实的区间。按来源的
   `version_source` 和 `identity.harness_version` 核对直接入口的执行框架版本。值为
   `null` 时查看 `identity.version_reason`，无可靠证据就省略 `--harness-version`，
   不用客户端、另装的 CLI 或协议版本代填。T3 的 `--harness-version` 只填已核实的宿主
   版本，`--runtime-version` 只填已核实的原生引擎版本，未知的版本分别省略。
4. **启动**。只获准预览时不启动 Run。获准采集后，按第 2 节第 4 步核对指针，
   再调用 `run status`。确认查询成功且 `active` 为 `null`，为每个已知工作项各传一次
   `--task`。保存启动回执的 `run_id` 和 `year_month` 为 `$run` 和 `$month`。
   启动结果不明时先核实原回执与指针，不重试创建或把当前 ID 当作归属证据。

   ```powershell
   art --json run status
   ```

   下例为直接入口、单个工作项。将 `$role` 设为本次实际角色。

   ```powershell
   art --json --repo laneflow --data-repo "$data" run start --task "$task" --role "$role" --harness "$harness"
   ```

   T3 按实际引擎传 `--runtime`。尚无 Issue 时可以先省略 `--task`，按第 3.3 节补关联。

   对支持保护参数的活动 Run 写入从首次调用就传原 ID 的 `--expect-run`，重试也保持不变。若活动
   指针已切换，先核实接手者。处理已交接或结束的 Run 时，显式传原数据仓、数据集和
   `--run "$run" --year-month "$month"`，不与 `--expect-run` 并用。显式指定 Run
   不会清理活动指针。

### 3.3 关联工作项

- 工作项只能是 `illusion-tech/laneflow` 的 Issue，或没有对应 Issue 的 PR（如
  Dependabot PR）。其他仓库的工作项（如 ART 或数据仓自身的 Issue）不记入 LaneFlow
  数据集，`art` 会拒绝。
- 开工时还没有 Issue 的，在 Run 结束前建好 Issue 并补充关联；一批工作项在 Run 进行中
  加入新的工作项时同样补充：

  ```powershell
  art --json --repo laneflow --data-repo "$data" run link-task --expect-run "$run" --task "$task"
  ```

- 关联只增不删；Run 结束后不能再补充。
- 没有关联工作项的 Run 无法结束或发布。若工作确实搁置或取消，核实工作已停止、
  工作项列表为空且原执行者同意相应处置，在原工作树按[本地草稿][art-drafts]预览
  `run shelve --expect-run "$run"` 或 `run abandon --expect-run "$run"`。两次都指定
  数据仓和数据集，核对预览后追加 `--expect-selection "$selection"` 确认。两者均保留
  本地证据并释放指针，不写正式收尾。用 `run drafts` 核查，恢复时重新预览 `run resume`。

### 3.4 提交

按治理 Skill 重新核对提交时主会话的入口与实际模型，不从预览结果自动选取。
有已核实的 Run 时，在 trailer 段的 `Model:` 之后、`Refs:` / `Closes:` 之前写
`Agent-Run:`，提交后关联。无 Run 时省略这行。

```text
Harness: <已登记规范 ID>
Model: <已登记规范 ID>
Agent-Run: <run_id>
Refs: #<issue>
```

```powershell
$oid = git rev-parse --verify 'HEAD^{commit}'
if ($LASTEXITCODE -ne 0) { throw '无法核实提交' }
art --json --repo laneflow --data-repo "$data" run link-commit --expect-run "$run" --oid "$oid"
```

rebase 后提交 ID 改变时，对新提交再关联一次，并在本机保留旧提交及其父提交，合并后接上
旧关联时要用（第 3.7 节）。

默认关联当前 `HEAD`。用 `--oid` 指定提交时，ART 能核对到什么程度取决于能否确认仓库：

- **能确认**：Run 仍活跃的工作树，或同一仓库的关联工作树。ART 用 Git 解析，把缩写展开为
  完整提交 ID。不存在或不唯一的值以退出码 `2` 拒绝，不写入记录。
- **不能确认**：其他克隆、仓库之外，或 Run 已结束、已延后结束。ART 拒绝缩写，但完整提交
  ID 只检查是否为 40 或 64 位十六进制，不核对提交是否存在、是否属于该 Run，成功返回不能
  证明归属。关联前先在原仓库或可信的 PR 合并记录中核对完整 ID 与提交内容，再用 `--oid`
  显式传入。

### 3.5 导入与收尾

**先核对来源会读取哪些文件。** 启用遥测不授予目录读取权限。区间只限制选取的记录，
预览也可能读取文件前缀。

- **T3**。只按[多引擎采集][t3-guide]核对权限、预览和确认，完成后回到下文的[收尾][finish]。
  T3 活动、原生日志、凭据和选择摘要均留在本地。其余入口继续按下列来源核对。
- **已知文件**。用 `--file` 跳过目录搜索。MiniMax Code 预览和导入都会尝试读取
  `messages.jsonl` 解析到的实际路径旁的 `manifest.json`，即使指定 `--source-anchor`
  也会核对清单中的 `sessionId`。须先确认两者都在授权范围内。只获准读日志正文时，
  跳过该来源的定位、预览和导入。已启动的 Run 按实际缺口以 `partial` 收尾。
- **Claude Code 的相邻压缩调用日志**。读取原位置的主转录时，预览、导入和 `run finalize`
  都会尝试读取同一目录下的整份 `<会话 ID>/subagents/model-calls/calls.jsonl.record`，
  用来生成覆盖证明。没有单独导入过这份日志也会读取，且不受上下界限制。须先确认授权同时
  覆盖整份主转录和这份日志。只获准读主转录或本 Run 的区间时，不执行这些命令，按实际
  缺口收尾。
- **Claude Code 会话事件**。Claude 项目线程等云端会话在磁盘上没有转录，用量来自平台保存的
  会话事件，由会话中的 `list_events` 工具读取。事件包含整段对话，不限于本 Run，须先确认授权
  覆盖它。只读本会话，读取其他会话须另行获准。各页存放在所有仓库之外的私有目录，不展示、
  不提交，导入后删除。会话没有这个工具时跳过预览和导入，以 `partial` 和
  `unsupported_harness_adapter` 收尾，不按第 4 节建单。
- **目录定位**。仅当已独立核实原生会话 ID、来源的 `locate.supported` 为 `true`，
  且获准枚举指定目录并读取候选日志时，才按[桌面会话定位][art-locating]查询。
  MiniMax Code 还须获准读取所有候选会话的相邻清单，包括最终未匹配的候选。

MiniMax Code、Codex Desktop、Claude Code Desktop 分别按来源说明确定根目录和
区间。对唯一匹配，把 `art --json ingest locate --local` 的结果直接交给
`art --json ingest inspect <适配器> --located-stdin`。两端使用相同入口、根目录和会话 ID，
定位时指定来源，预览时给出本 Run 的区间。无匹配、多份副本或凭据失效时先复核，
不选最新文件、不扩大目录。本地定位结果含路径与绑定信息，不写进提交、Issue、PR 或数据仓。

按[导入指南][art-ingestion]固定本 Run 的上下界。保留原文件及累计基线。一个执行框架
会话承载多个 Run 时，各区间不得重叠，不得整文件导入。Claude Code 的预览与导入拒绝
下界晚于上界的区间（`inverted_range`）。

下面三条命令对应不同的区间单位，按实际来源选用。

```powershell
art --json ingest inspect mcode --file "$log" --since-ms "$start" --until-ms "$end"
art --json ingest inspect codex --file "$log" --from-ordinal "$first" --to-ordinal "$last"
art --json ingest inspect claude-code-events --file "$events" --turns --since-ms "$run_started_at"
```

- [MiniMax Code][art-minimax] 以首末请求的创建时间 `message.timestamp` 取毫秒闭区间，
  核对 `range.first_request_at_ms` 和 `range.last_request_at_ms`，工具随请求归属。
  `mcode` 是 ART 的适配器参数，无需另装同名命令。
- [Codex Desktop][art-codex] 以原生记录序号取闭区间。无显式编号时从零计非空记录。
  核对 `range.first_ordinal` 和 `range.last_ordinal`，顶层序号描述整个文件。
  CLI 与 Desktop 即使都使用 `codex`，也要分别按来源说明选区间。
- [Claude Code 会话事件][art-events] 以轮为单位，一轮是一条提示和为它做的全部工作。
  `--turns` 只列出本 Run 的各轮，`$run_started_at` 取 Run 的 `started_at_ms`。Run 已结束时
  另加 `--until-ms`（它的 `ended_at_ms`），会话中有上一个 Run 时另加 `--previous-ended-ms`。
  `read_before_id` 不为 `null` 时，以它为 `before_id` 再取一页，合并后重新列出，直到它为
  `null`。然后看 `turns`：
  - **不为空**：另写一条预览命令。`--turns` 和 `--previous-ended-ms` 只用于列轮，这里都不能
    带。`$start` 与 `$end` 取列出的 `since_ms` 与 `until_ms`，不沿用列轮时的参数值，
    `until_ms` 为 `null` 时省略 `--until-ms`。某一轮带 `refusal` 时按来源说明处理。

    ```powershell
    art --json ingest inspect claude-code-events --file "$events" --since-ms "$start" --until-ms "$end"
    ```

  - **为空**：本 Run 还没有属于自己的轮，例如它在上一个 Run 所在的那一轮里启动。这时
    `since_ms` 也是 `null`，不预览、不导入，也不自拟区间。Run 若在此时结束，按“无法划定
    区间”收尾。

**写入前逐项核对。**

1. 要求预览退出码为 `0`、`ok: true`、`dry_run: true`、无 `redaction_violations`，
   且 `identity.source` 与所选来源相符。将 `range.requested`、实际首末位置与独立核实的
   工作项边界比对。空区间、缺少时间或位置不符时先查原因。预览成功不能证明归属或覆盖完整。
2. 核对 `identity.observed_models` 各项的 `canonical_id` 和请求数。多个拼写可能指向
   同一模型，未知文本可能被隐藏。各项请求数加 `identity.unattributed_requests` 应等于
   `requests`。单独核对 `usage_summaries`，不把汇总算作请求。会话事件按轮和模型计数，不记
   请求：改为核对 `turn_usage_records`，并要求 `unmatched_turns` 为 `0`，例外见
   [来源说明][art-events]。
3. 检查来源声明的 `pending_fields`、`incomplete_tail` 和 `gap_reasons`。文件增长后
   重新预览最终区间。**只获准预览时到此停止，不写入 Run。**
4. **获准导入后，先绑定目标再确认**。定位快照与列轮结果只用于选择范围。按授权用
   显式文件和已核实的参数做[目标预览][art-preview]。重新核对上述各项，确认目标 Run、
   月份和数据集，保留非空的顶层 `selection` 为 `$selection`，只存于本地。
   下面以 Codex Desktop 为例。两条命令之间须完成核对，预览失败或缺少确认值时停止。

   ```powershell
   $target = @('--json', '--repo', 'laneflow', '--data-repo', $data)
   $batch = @('--file', $log, '--from-ordinal', $first, '--to-ordinal', $last, '--year-month', $month)
   art @target ingest inspect codex @batch --run "$run"
   ```

   审阅通过后，按第 2 节核实活动指针，检查 `run status` 和工作项，再写入。

   ```powershell
   art @target ingest codex @batch --expect-run "$run" --expect-selection "$selection"
   ```

   显式补导旧 Run 时，写入仍用预览的 `--run "$run"` 替代 `--expect-run "$run"`。
   文件、范围、会话、执行 ID 和选项保持一致。核对返回的 `run_id`、`selection`、
   `events_written` 和 `events_skipped_duplicate`。`stale_selection` 时重做预览，
   归属冲突时核实原记录，不扩大范围或移除确认参数。
5. **分批续采**。Codex Desktop 或 T3 时间线有明确完整边界时，可在每批预览与确认
   都加 `--checkpoint FIRST LAST`，用同一组获准的闭区间端点。每批只选其中一段。
   续采前用 `art --json --repo laneflow --data-repo "$data" run checkpoints --run "$run"`
   查已确认区间、待重放批次和缺口。
   [检查点][art-checkpoints]保存在原数据仓私有的 `.art/checkpoints/` 目录，须与
   `.art/checkpoint-owners/` 中的归属索引一起保留。换进程或业务工作树后，仍可用
   原数据仓根目录、数据集和原 Run ID 查询，无需活动指针。另一份克隆查不到检查点
   不能证明采集已完成，共享记录也不足以重建检查点。

- **续接的执行框架会话**：Run 在上下文用尽后的续接执行框架会话中继续时，上一执行
  框架会话的文件按它自己的区间导入；新文件从它自己写入的首条提示开始。
- **Claude Code 转录的精确值**。每次导入都会另写一条覆盖证明（`transcript_coverage`），
  只含所见请求、子 Agent、压缩调用与引擎版本的计数和摘要，不含用量、提示或原生 ID。
  Run 以 `complete` 结束且证明通过全部检查时，用量合计才是精确值，否则只是下限。
  - 按[来源说明][art-claude]，从 Claude Code 写入的原位置、以相同上下界分别导入主转录、
    每个子 Agent 文件和压缩调用日志 `subagents/model-calls/calls.jsonl.record`，
    待定记录写完后按原区间补导。
  - 已核实的引擎为 Desktop 与交互式 CLI `2.1.353` 起、`-p` `2.1.352` 起，其他仍是下限。
  - 由 `0.9.1` 之前的 ART 导入的 Run 仍是下限，用当前版本按原区间重新导入后才能通过检查。
  - `coverage_checks` 列出 `compaction_unmatched` 时，压缩调用可能在本 Run 开始前就已发出。
    不要为此前移下界。保持压缩调用日志在原位置，用 `0.11.0` 或更高版本按原区间重新导入主
    转录，ART 会在日志中找到这次调用，且不把它计入本 Run。调用落在另一个 Run 的区间内时，
    改为把日志按那个区间导入那个 Run。
  - 用量只计主循环、子 Agent 与压缩调用，不计会话标题、提示建议和权限检查等辅助调用。
- **Claude Code 会话事件的下限**。这类 Run 的用量始终是下限。含压缩或子 Agent 的一轮标为
  `unseparated_turn_usage`，报告只计主循环自报的部分。
- **Claude Code 会话事件的末轮**。一轮结束后才有用量，执行导入的当前一轮因此总是待定，要在
  下一轮补导。本 Run 有自己的轮时：
  1. 收尾前导入一次，没有导入过时 ART 拒绝以 `uncollected_tail` 收尾。此前已导入过时，事件
     仍存到同一路径，`$start` 不变。本 Run 只有当前一轮时，返回结果中没有用量，只有待定项，
     属正常情况。
  2. 从 `run status` 记下 `run_id`、`started_at_ms`、`year_month`、数据仓和数据集，再以
     `partial` 和 `uncollected_tail` 收尾，记下返回的 `ended_at_ms`。
  3. 在下一轮把事件重新存到同一路径，在原来的列轮命令上加 `--until-ms "$run_ended_at"`
     重新列出各轮，再按上文另写预览命令。
   4. 按上文第 4 步，以原数据仓、数据集和 `--run "$run" --year-month "$month"`
      重新预览并补导。写入须传本次 `--expect-selection "$selection"`，
      核对回执与原 Run 文件，跨月仍用原存储月份。

  补导与首次导入需要同样的授权。它只补上属于原 Run 的各轮，每轮按整轮计，包括收尾之后同一
  轮里的工作。它不重新开启 Run，也不使用当前的活动 Run。
- **其他来源的压缩调用**。不估算补齐缺少的用量：
  - OpenCode 压缩操作不产出请求记录，其用量不计入已观测总量，完整总量仍未知。
  - Codex Desktop 的压缩响应只计一次。整份日志都缺少该响应时，ART 标记
    `missing_compaction_response`，以 `partial` 收尾，日志补全后再按原区间导入。
  - Codex CLI 输出可能漏掉远端压缩。存在 `codex_compaction_unverified` 时仅报下界。
    具备受支持的独立进程计量证据时，按[原生计量说明][art-meter]核对请求与压缩响应。
- **GitHub Copilot**。本 Skill 暂不采集 Copilot 的来源。它的预览读取整份文件，App 的
  文件还由多个会话共用，导入以整个会话为单位，上面的区间与核对规则不适用。即使能力查询
  返回 `supported: true`，也跳过预览和导入，以 `partial` 和 `missing_usage` 收尾，不据此
  建单。需要采集时先由开发人员决定，再按 [Copilot 来源说明][art-copilot]补充规则。
- **待定与缺口**。按来源逐文件、逐区间看最近一次报告。日志仍在写入时保留待定项，
  只有来源支持且已停止写入时才在预览和导入中同时用 `--finalize`。会话事件和 T3 的
  活动前缀均不使用它。缺口按下表区分。
- **只剩本次请求待定**。Claude Code 会话导入自己的转录时，执行导入的那次请求总是待定。
  所有非零报告都带 `pending_tail_only: true` 时，改用
  `--completeness partial --gap-reason uncollected_tail` 收尾，或按下文延后结束。

<a id="finish"></a>
**收尾。** 按第 2 节第 4 步复核指针，核实工作项、Run、月份和开始时间。活动 Run
有冲突时不要隐式结束。按[收尾指南][art-finish]区分缺口，多个原因用逗号并列。

| 证据                                                             | `--completeness partial` 对应的 `--gap-reason`     |
| :--------------------------------------------------------------- | :------------------------------------------------- |
| Codex Desktop 或受保护导入已记录工具尝试，结果待定、未知或有争议 | `unresolved_tool_results`                          |
| 已确认区间仅有尚未导入的工具结果待补                             | `pending_tool_result`                              |
| 缺模型响应或导入区间已过时、未经确认                             | `missing_response_records`                         |
| 无法确认工作边界或没有用量来源                                   | 分别用 `uncertain_run_boundary` 或 `missing_usage` |

晚到工具结果重导**原 Run 的发起区间**，不重新发起工具，也不归给接手方。保留首次
收尾声明。工具结局未知不能推出模型用量缺失。

正常收尾先用[收尾检查][art-end]核对能否结束和能否声明完整。下例针对活动 Run。
使用检查点时，两条命令都为每份获准的原生文件各加一次 `--checkpoint-source "$log"`。
若私有检查点损坏，先按下文的恢复步骤处理。

```powershell
art --json --repo laneflow --data-repo "$data" run readiness --run "$run" --year-month "$month"
```

核实下列条件后再结束。下例仅适用于工作成功、已采到用量且工具结果仍不完整的情形。

```powershell
art --json --repo laneflow --data-repo "$data" run end --expect-run "$run" --require-ready --status succeeded --completeness partial --gap-reason unresolved_tool_results
```

退出码为零仍要读 `can_end`、`can_declare_complete`、`blockers` 和 `needs_confirmation`。
无法结束时先处理阻塞。按真实结果选 `--status`，再结合 `suggested_declaration` 和原始
证据决定完整度。只有独立确认所有区间均已覆盖才能声明 `complete`。`partial` 要写明
缺口，未测得用量时注明 `missing_usage`。一般的 `run_not_ready` 须核实阻塞原因，
保留 `--require-ready`。分别核对回执的 `declaration` 与 `coverage`，已有声明不会被改写。

**私有检查点损坏时**，先按[检查点恢复说明][art-checkpoints]排查。

1. 遇到 `checkpoint_unavailable` 时，保留原 Run 文件、来源和私有目录。核实数据仓、
   数据集、Run ID、存储月份与读写权限，先尝试恢复相互匹配的检查点日志和归属索引。
   恢复成功后重新检查并正常收尾。缺少来源授权或区间未采完不适用此例外。
2. 确认原 Run 受影响、工作已停止、检查点无法恢复且获准收尾后，保持原目标与身份。
   原工作树仍持有该 Run 时用 `--expect-run "$run"`。已交接时显式使用
   `--run "$run" --year-month "$month"`，保留接手方的活动指针。
3. 仅此次 `run end` 同时省略 `--require-ready` 和 `--checkpoint-source`。按实际结果
   传 `--status`，依据现有证据显式选择 `--completeness partial` 或
   `--completeness unknown`，用 `--gap-reason` 如实记录缺口。不得声明 `complete`。
   普通待定项和工具结果检查仍然生效。若被拒绝，先按上表核实并处理，不能换工作树
   绕过检查。核对收尾回执及指针状态，收尾授权不含发布。

ART 按同一工作树的 Claude Code 导入结果核对待定项。区间有待定记录、未经确认或已过时
时不得声明完整。`uncollected_tail` 要求每份区间都已确认，且所有待定项都在末尾。
若被拒绝，核实原因并重新预览相应区间。T3 活动前缀由报告标出尾部缺口，勿手工添加。

**延后结束。** 只含 Claude Code 转录导入的 Run，可以先记录截止时刻并释放活动指针，等会话
停止写入后再补导末尾并结束，步骤见 [ART 的延后结束说明][art-defer]：

```powershell
art --json --repo laneflow --data-repo "$data" run defer --expect-run "$run" --status <结果> [--gap-reason <原因>]
art --json --repo laneflow --data-repo "$data" run finalize --run "$run"
art --json run deferred
```

- **何时使用**。仅在已确定由谁在会话停止后执行 `finalize` 时使用，如会话结束 hook 或同一
  仓库的下一个会话，否则用 `uncollected_tail` 收尾。
- **延后前**。`defer` 只作用于当前工作树的活动 Run。先按第 2 节第 4 步核对活动指针，再用
  `run status` 确认活动 Run 的 ID 就是 `$run`。主转录、全部子 Agent 文件和压缩调用日志都
  已导入，工作项与提交都已关联。已导入的文件和区间之外还有已知缺口时，用 `--gap-reason`
  写明原因，否则 `finalize` 可能以 `complete` 结束。这里不接受 `uncollected_tail`，末尾由
  `finalize` 补导。延后期间不再向该 Run 导入。
- **补导并结束前**。`finalize` 写入待收尾记录所指的数据仓，只有传入 `--repo` 和
  `--data-repo` 时才比对目标，不符则拒绝，因此两项都不能省略。先只读核对
  `<git-common-dir>/art/deferred/<run_id>.json` 中的 Run ID、数据仓、数据集、截止时刻，
  以及各文件与区间，确认都在本次授权内。目标或范围不符、无法核实时停止。该文件含本机
  路径，不得公开。
- **读写范围**。`finalize` 只写入已导入过的文件和区间，但会读取这些文件的全文和相邻的
  压缩调用日志。它导入记录并结束 Run，与直接导入和收尾需要同样的授权。它不发布。
- **仍有缺口**。`finalize` 拒绝结束（`finalize_incomplete`）时稍后重试，或加
  `--allow-partial` 以 `partial` 结束。
- **历时**。Run 的结束时间取执行 `finalize` 的时刻，`run_wall_time_ms` 因此包含等待时间。
- `run deferred` 列出仍待 `finalize` 的 Run，不得遗留。

### 3.6 按需查询

按第 2 节核对 `$data` 和数据集，再核对缓存路径。报告可能重建旧版专用 SQLite 缓存
（0.13.0 使用布局 56）。无默认数据库时可用内存。已有配置时按[核对指南][art-reconciliation]
为每次查询指定已核实、可丢弃的专用 `--db`，不指向源数据或共享数据库。

给人看用默认 Pretty。Agent 快速浏览已核实的工作项 `$task` 时可用 Compact。

```powershell
art --repo laneflow --data-repo "$data" report task "$task" --compact
```

文本摘要只列代表 Run。核算用 `--json --minify`，与 `--json` 返回相同的完整查询结果。
只查一个 Run、分析 Token / 费用与时间（含内置公开参考价格表 `art registry pricelist`
离线查询与 `cost_basis` 隔离口径）、核对返工重试或比较工作项时，再读
[报告选用与效率分析][report-guide]。无需为每次提交生成报告。

### 3.7 合并后回填与发布

**先保护已有映射。** `sync pr` 会先替换记录，再返回核对结果，没有 `--dry-run`。
即使退出码为 `0`，也可能写入 `main_oid = null`。patch-id 不同时，ART 会重放原提交，
所得树一致才回填 `main_oid`，无法重放的计入 `replay.unavailable`。这不替代下述已有
记录保护与副本核对。

1. 确认 PR 经 Merge Queue rebase 合入 `main`。在 LaneFlow 工作树中按
   [归因契约][contract-mapping] §3.3 用完整 OID 固定最终入队的 `$prRange`（`base..pr_head`）
   和实际合入的 `$mainRange`（`main_before..main_after`），排除相邻合并。核对两边
   提交数相等且非零，按序逐条确认补丁唯一对应、完整消息和 `Agent-Run:` 一致。
2. 写入前检查 `$data` 中的 `data/v1/repos/laneflow/prs/<分桶>/pr-<编号>.json`。
   已有记录时保留原文，核实 `task_id`、`commit_mappings` 和评审事实。
   **一个 PR 只回填一个工作项**。即使 Run 关联了 A、B，若 PR 交付 A，`sync pr`
   也只传一次 `--task`，值为 A。再按 B 同步会替换同一份 PR 记录。重同步须保留已确认的
   `task_id`。归属不清或冲突时暂停回填和发布。下例中 `$pr` 是 PR 编号，`$task` 是
   该 PR 唯一确认的工作项 ID。有证据时带上 `--rework-rounds` 和 `--first-review-passed`，
   重同步时也要传入所有已知值，省略会写成 `null`。
3. **重同步先在副本试跑**，即使只补评审字段也一样。将完整数据（含未提交记录）
   复制到获准使用的本机隔离目录 `$trial`，确认绝对路径与文件都独立于 `$data`。
   范围存疑时也只在副本排查。

   ```powershell
   art --json --repo laneflow --data-repo "$trial" sync pr --pr "$pr" --pr-range "$prRange" --main-range "$mainRange" --task "$task"
   ```

4. 要求 `total_commits` 和 `resolved` 都等于预期提交数。读取返回的 `path` 所指记录，
   确认 `task_id` 等于 `$task`。按 `original_oid` 比对每个已有的非空 `main_oid`，
   并核对新映射与实际合入序列。
   **核对失败就停止覆盖和发布**。即使数量相符，也不得丢失或改变已确认的映射和事实。
   有歧义时检查 `unresolved_reason` 和两端历史，不猜填 SHA。
5. 首次回填须已核实范围。重同步还须通过副本核对，并确认原记录自核对以来未变。
   在同一业务工作树将上述命令的 `"$trial"` 换为 `"$data"`，保持其余参数一致。
   按第 4 步复核实际记录，再按第 3.6 节核对缓存并执行
   `art --repo laneflow --data-repo "$data" report doctor`。有异常时停止发布。
   `lower_bound_runs` 中的 Run 只是用量为下限，不算异常；缺少记录的 Run 仍列在
   `completeness_gaps`，开始超过一天仍未结束的 Run 列在 `open_runs`。

**接上 rebase 之前的关联。** Run 关联过 PR 分支 rebase 之前的提交时，上面的 `total_commits`
和 `resolved` 不含这些旧关联。`0.11.0` 起可以在 `sync pr` 中为每个 Run 与 PR 最终提交的组合
加一条链，按顺序列出中间每个版本的完整 OID：

```powershell
--rewrite "${run}:${old}:${middle}:${final}"
```

变量名须加花括号：PowerShell 会把 `$run:` 当作作用域或驱动器前缀而报错。

链的终点是 `$prRange` 中的提交，不是合入 `main` 后的提交。ART 用本机 Git 逐步重放，只接受
能证明的结果，因此旧提交及其父提交须仍在本机。确认 `run_links.resolved` 等于
`run_links.total`。仍有缺口时保留诊断，不另加关联掩盖，也不为通过核对而加 `--keep-base`：
它只用于已逐个确认冲突文件都保留新父提交内容的情形。重同步与更正见
[ART 的说明][art-rewrite]。

没有 PR 时，先确认 Issue 关闭并核对已有记录，再用实际编号 `$issue` 执行
`art --json --repo laneflow --data-repo "$data" sync task --issue "$issue" --task "$task"`。

**发布前预览。** 用 `git config --get laneflow.telemetry.publish` 核对发布方式，
未设置时询问并写入。`local` 不发布。其他方式先确认本机远端跟踪分支已更新，
将选定的 `pr` 或 `push` 保存为 `$via`。按目标仓核实远端名 `$remote` 和基线分支 `$base`。
已回填 PR 时，确认预览包含对应的 `pr-<编号>.json`。若只有共享 Run 而缺少预期 PR，
停止发布。用同一组参数预览和确认，默认保留数据 PR 供审阅。

```powershell
$publishArgs = @('--json', '--repo', 'laneflow', '--data-repo', $data, 'publish',
                 '--task', $task, '--via', $via, '--remote', $remote, '--base-branch', $base)
# 仅当采用 pr 且自动合并已获授权时，在预览前执行下一行。
# $publishArgs += '--auto-merge'
art @publishArgs --dry-run
```

先检查退出码与 `base_current`。文件全为 `unchanged` 时无需实推。有变更时，保存顶层
`selection` 为 `$scope`，只留在本地。确认值覆盖全部选中文件（含未变文件）、基线、
目标分支、读写地址和合并选项。它只用于核对范围，不能代替发布授权。

按工作项发布会带上该工作项的可选关联文件 `links-<编号>.json`。共享前须确认
数据仓的读取、校验和发布工具均已支持该格式，并另获共享授权。条件未满足时保留
在本机，停止本次发布。只发布单个 Run 不含工作项关联文件，不以此绕过核对。

工作项范围还会跟随[分工更正与工作成果][art-scope]的关联，撤回后仍须检查原关系。
预览含 `member_scope` 时，逐项核对 `files`、`member_scope.affected_tasks` 和
`member_scope.required_runs`。委派、审阅与交接所依赖的 Run 均须入选或已在基线上。
缺少依赖时停止发布，单独核对缺少的 Run。不能默认获准共享其他工作项。

下列记录同样须先确认目标仓的校验器与读取器不低于所列版本，更早的校验器会拒绝它们，即使
本机校验通过：

| 记录                                                                  | 最低版本 |
| :-------------------------------------------------------------------- | :------- |
| Claude Code 压缩记录（`compact_req` / `compact_attempt`）             | `0.8.0`  |
| Claude Code 转录的覆盖证明（`transcript_coverage`，每次导入都会写入） | `0.9.1`  |
| 含 `earlier_compaction_calls` 的覆盖证明                              | `0.11.0` |
| Claude Code 会话事件的用量                                            | `0.11.0` |
| 用 `--rewrite` 写入 `commit_rewrites` 的 PR 记录                      | `0.11.0` |
| T3 绑定、交接、补登记、工具补证或分项 `tool_gaps` 等新版记录          | `0.12.0` |
| `codex_child_history`、T3 委派的 Claude Code Run 或宿主压缩记录       | `0.13.0` |

公开数据仓以远端默认分支的 `art-version.json` 为准，自建的数据仓由其维护者确认。条件未确认
时仅留本机，不发布这些记录。

**每次实推前核对。** 推送到已有分支会更新以它为来源的全部打开的 PR。两种发布方式均要求
推送和读取地址指向同一仓库。`--via pr` 还会在以下情况下以退出码 `1` 停止推送。

- 远端地址不是 SSH 或默认端口的 HTTPS，或推送地址与读取地址不属于同一仓库；
- 推送会更新已有分支，而数据仓中以它为来源的某个 PR 已打开自动合并开关或已入队（带
  `--auto-merge` 时，合入默认分支的那个 PR 除外），或读不到它的合并队列状态；
- 推送会更新已有分支，而数据仓是 fork。

ART 看不到合入其他仓库的 PR，也不核对共享内容与授权。`push` 不检查 PR 状态。
每次可能写入远端前，包括重试，依次完成下列核对，步骤见 [ART 的发布说明][art-publish]。

1. **实际内容**。预览的 `base_current` 须为 `true`，否则先 `git fetch` 数据仓再重新预览。
   逐个查看 `status` 不是 `unchanged` 的文件改了什么。
2. **推送目标**。数据仓远端的读取地址与推送地址各只有一个，且都指向目标数据仓。
3. **受影响的 PR**。不论哪种发布方式，都按 [ART 的 PR 核对][art-pr-check]列出以预览返回的
   `branch` 为来源分支的全部打开的 PR，包括合入其他分支或其他仓库的。查询失败、结果不全，
   或任一 PR 的自动合并、合并队列状态未知时停止。远端不在 GitHub 时无法这样查询，由开发
   人员确认推送会更新哪些合并请求。

   这项查询需要 GraphQL。环境只开放 REST API 时，`--via push` 停止；`--via pr` 须先用
   `gh api --hostname <host> repos/<owner>/<repo>` 确认数据仓不是 fork，也没有任何 fork：
   `full_name` 是目标数据仓，`fork` 为 `false`，`forks_count` 与 `network_count` 都为 `0`。
   这时不会有合入其他仓库的 PR，可以由上述 ART 推送前检查代替本项，其余各项仍须核对。征求
   同意前和每次实推前（包括重试）各确认一次，因为其间可能出现新的 fork。读取失败、缺少字段
   或任一值不符时停止，已取得同意也不例外。
4. **授权**。向开发人员说明目标数据仓、发布方式、文件与 Run、受影响的 PR 及其状态，以及
   数据是否会合入，取得对这次内容和目标的同意。已有的明确批准覆盖这些时不重复询问。
   - 同意共享或更新数据 PR 不等于同意合并。只有授权明确包括合并时才加 `--auto-merge`。
   - 任一受影响的 PR 已打开自动合并开关或已入队，而授权不包括它的合并时停止。省略
     `--auto-merge` 不会关闭已有的开关。未经同意不改动 PR 或远端的设置。
   - `push` 直接写入默认分支，授权须包括这一点。

核对并获准后，对所有有变更的发布，均将原预览的 `--dry-run` 换成
`--expect-scope "$scope"`。普通工作项、单个 Run 和涉及 `member_scope` 的发布都用
同一个顶层字段。不得省略确认值，或在实推时才加 `--auto-merge`。

```powershell
art @publishArgs --expect-scope "$scope"
```

文件、范围、远端、基线、合并选项或 PR 状态变化时，重新预览并核对授权。
`publication_scope_changed` 或 `member_scope_changed` 时同样处理。

`art publish` 选出关联该工作项的全部 Run（包括同时关联其他工作项的
Run）及其 PR、Task 和关联记录，在临时 worktree 中对照数据仓的远端基线校验后提交，不改动
数据仓的工作树；不要再在数据仓中手工建分支、暂存、提交或推送。关联多个工作项的 Run
随每个工作项发布，与基线相同的文件不会重复发布。

检查 `--json` 输出：

- `files`：每个 `path` 都应属于本工作项；`status` 为 `unchanged` 的文件不再发布，全部
  `unchanged` 时 `published` 为 `false`，表示数据仓已有这些记录。
- `pull_request.url`（`pr` 方式）：数据 PR 的地址，报告给开发人员；
  `pull_request.auto_merge` 或 `in_merge_queue` 为 `true`，表示检查通过后会自动合入，
  授权不包括合并时立即告知开发人员。`in_merge_queue` 为 `null` 时状态未知，原因见
  `merge_queue_unknown`，先查看该 PR，不当作未入队。

失败时：

- **退出码 `2`**：例如 `run_record_rewritten`（会改写已发布的记录）、`run_not_ended`、
  `run_without_work_item`、`unit_branch_ahead`（数据 PR 的分支上有本机没有的记录）。
  停止并告知开发人员，不得手工推送或改写已发布的记录来绕过。
- **推送前停止**（退出码 `1`）：远端地址、仓库核对或受影响的 PR 不符合上述检查，或带
  `--auto-merge` 而 GraphQL 不可用。排除原因或告知开发人员。授权不包括合并时，不得为通过
  检查而加 `--auto-merge`。
- **其他退出码 `1`**：读取 stderr 的 JSON。只有 `published` 为 `true` 才表示本次运行已推送。
  给出 `commit` 只说明分支持有这些文件，也可能是之前发布的提交。没有 `pull_request` 时
  仍需再次运行才能开出 PR，但 `publish` 会重新选取本机记录，其间有新增或变化时会再次推送。
  因此先回到预览，从第 1 步起核对，待发布内容与已获准的不同时重新取得授权。预览只与默认
  分支比较，已推送而未合入的文件仍会列为有变化。有 `pull_request_unknown: true` 时还要先
  查看该分支已有的 PR。
- **推送被拒**：提示分支已被另一次发布更新，或 `push` 方式下默认分支已前进时，不直接重跑。
  回到预览，从第 1 步起重新核对内容、受影响的 PR 和授权。

**区分两仓的合并权限。** LaneFlow 主仓按 `docs/governance/development-gates.md` §6.3
先完成检查与评审。公开数据仓允许维护者的数据 PR 经检查和队列自动合入。只有获准合并
才在预览与确认时都带 `--auto-merge`。重用已有 PR 时，省略选项不会关闭已开启的自动合并。
对方要求先审阅时，先核对已有状态。发布后跟踪实际合并结果，并对照远端主干复核文件。

## 4. 无适配器的 Harness

仅在开关开启、入口已登记，且按第 3.2 节用当前正式版确认 `supported: false`、
`sources` 为空时执行。版本过旧、查询报错、无文件或无权限、格式不符、空预览与
不完整预览均不能据此认定缺少适配器。

1. 照常执行第 3 节，收尾使用
   `--completeness partial --gap-reason unsupported_harness_adapter`，不伪造 token。
2. 在 `illusion-tech/agent-run-tracker` 查重：

   ```powershell
   gh issue list --repo illusion-tech/agent-run-tracker --search "<harness_id>" --state all
   ```

3. 没有跟踪 Issue 时新建，写明：
   - `harness_id`（见 [ART 的执行框架目录][art-registry]）、有证据的 `harness_version`、入口形态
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

[finish]: #finish
[t3-guide]: references/t3.md
[art-preflight]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/preflight.md
[art-drafts]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/runs.md#local-drafts
[art-preview]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/preview.md#confirm-a-direct-import
[art-checkpoints]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/checkpoints.md
[art-end]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/end.md
[art-scope]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/members.md#member-attribution-and-corrections
[art-upgrade]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/CHANGELOG.md#upgrading
[art-handoff]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/ingestion.md#transfer-control-or-register-missed-work
[art-finish]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/ingestion.md#finish-once
[art-meter]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/cli/meter.md#verified-codex-process-metering
[report-guide]: references/reports.md
[agent-run-tracker]: https://github.com/illusion-tech/agent-run-tracker
[art-release]: https://github.com/illusion-tech/agent-run-tracker/releases/tag/v0.13.0
[art-skill]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/SKILL.md
[art-binary]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/installation.md#install-a-prebuilt-binary
[art-locating]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/locating.md
[art-ingestion]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/ingestion.md
[art-defer]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/ingestion.md#defer-the-end
[art-claude]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/sources/claude_code_transcript.md
[art-events]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/sources/claude_code_session_events.md
[art-copilot]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/sources/copilot_otel.md
[art-minimax]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/sources/minimax_code_session_jsonl.md
[art-codex]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/sources/codex_desktop_jsonl.md
[art-reconciliation]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/reconciliation.md
[art-rewrite]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/reconciliation.md#a-merged-pull-request
[art-publish]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/publication.md#publish-authorized-records
[art-pr-check]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/skills/agent-run-tracker/references/publication.md#check-the-affected-pull-requests
[art-registry]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/registry.md
[art-schema-v3]: https://github.com/illusion-tech/agent-run-tracker/blob/v0.13.0/docs/architecture/formats.md#67-schema-version-and-existing-data
[contract-run-boundaries]: ../../../docs/design/agent-run-telemetry.md#run-boundaries
[contract-mapping]: ../../../docs/design/agent-run-telemetry.md
