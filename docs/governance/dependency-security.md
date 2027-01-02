+++
schema_version = 1
id = "governance-dependency-security"
kind = "governance"
status = "active"
revised_date = "2027-01-03"
summary = "规定许可证、依赖安全与漏洞治理。"
scope = "LaneFlow 公开仓库的源代码许可、Rust/Cargo 依赖与网站 npm 依赖的许可证、漏洞、来源与持续更新治理"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/56", "https://github.com/illusion-tech/laneflow/issues/1574", "https://github.com/illusion-tech/laneflow/issues/1734", "https://github.com/illusion-tech/laneflow/issues/1847", "https://github.com/illusion-tech/laneflow/issues/1873", "https://github.com/illusion-tech/laneflow/issues/1963"]
+++

# 许可证与依赖安全基线

<a id="applicability"></a>
## 适用边界与依据

关联 Issue： `#56`

## 1. 目标

本文把 ADR 0002 的架构约束转换为可执行检查，并明确以下长期事实：

- LaneFlow 公开仓库按什么许可证分发。
- 开放 Core/Data 与未来商业产品如何隔离。
- Rust 依赖允许哪些许可证和来源。
- cargo-deny、Dependabot、CI 与人工评审分别承担什么职责。
- 例外需要哪些证据，何时阻断合并或发布。

本文不是针对某个司法辖区或具体发行方案的法律意见。正式商业发行仍应按实际分发物、第三方材料和目标市场复核合规要求。

## 2. LaneFlow 源代码许可证

### 2.1 公开仓库

LaneFlow 公开仓库采用 **Apache License 2.0-only**：

- 根目录 `LICENSE` 保存未经修改的 Apache License 2.0 标准文本。
- workspace package 使用 SPDX expression `Apache-2.0`。
- 除非文件或目录另有明确声明，本仓库自有源代码、schema、文档、治理工具和示例均按 Apache-2.0 分发。
- 第三方代码、数据、字体、素材或生成物继续遵循其自身许可证；不得用根许可证覆盖第三方条款。

当前仓库不提供 MIT 双许可。调整本仓库源代码许可证属于所有者法律与商业决策，必须通过独立 Issue、ADR 修订和显式批准，不得只修改 Cargo metadata。

### 2.2 开放与商业边界

开放仓库长期承载可复用的 Runtime、编译器/格式、道路编辑来源、公共 API、测试和最小示例。高级编辑器、城市级或分布式仿真、优化分析、企业 Adapter、云服务和商业支持可以在独立产品、独立仓库或独立分发物中使用商业许可证。

依赖方向固定为：

```text
commercial products -> open laneflow-runtime / laneflow-format
open repository -X-> commercial implementation
```

商业产品可以组合、修改和分发 Apache-2.0 代码，但仍须满足 Apache-2.0 的许可证副本、修改说明、既有 notices 保留和其他适用义务。开放仓库不得依赖未公开的商业实现，否则会破坏公开构建、测试和贡献边界。

### 2.3 NOTICE 与贡献

- Apache-2.0 不要求项目创建空的 `NOTICE`。只有实际分发内容带来需要传递的 attribution notices 时才新增并维护该文件。
- 贡献采用 inbound = outbound：除非贡献者明确书面声明并获得维护者同意，提交到本仓库并被接收的 Contribution 按 Apache-2.0 许可。
- 当前不要求 CLA。若未来需要把贡献同时用于不能由 Apache-2.0 覆盖的商业授权，再通过独立治理 Issue 评估 CLA 或其他贡献协议。

### 2.4 Schema 分发与网络输入

本仓库自有 schema 与代码、文档一样按 Apache-2.0 分发。ADR 0011 的公共 schema 发布义务已被 ADR 0026 取代；current JSON Schema 已随 #301 删除。道路编辑 FlatBuffers 与 Runtime、Adapter、hermetic tests 不联网解析 `$id` 或 `$schema`。

Publication workflow 必须固定第三方 Action 完整 commit SHA，并以 catalog source revision/byte equality 防止 artifact 漂移。消费者下载 schema/package 时仍须在其边界处理来源、完整性、缓存、输入大小和网络失败；远端内容不能因 URL 位于本组织域名下就绕过不可信输入治理，也不得把网络 fetch 隐式加入生产 crate。

## 3. Cargo metadata

根 `Cargo.toml` 的 `[workspace.package]` 是 workspace package license 的唯一事实来源：

```toml
[workspace.package]
license = "Apache-2.0"
```

每个 workspace package 必须声明 `license.workspace = true`。新增 package 若不适用该许可证，必须先拆分分发边界并记录显式例外，不得静默省略 `license` 或使用模糊的 `license-file` 覆盖 workspace 决策。

不加入 workspace 的独立 research workspace 同样受本文约束，不得因脱离根依赖图而免于
许可证与 RustSec 审计；其归属、license 声明与审计入口要求见第 8 节。

## 4. 第三方依赖政策

### 4.1 允许列表

`deny.toml` 是机器可执行的精确允许列表。当前允许：

- `Apache-2.0`
- `MIT`
- `MIT-0`
- `Unicode-3.0`
- `Zlib`

MIT-0 允许商业使用、修改和再分发，分发者可自行决定是否随副本附上版权与许可声明。见 [SPDX 许可证原文][spdx-mit-0]。

SPDX `OR` 表达式中至少一个分支获准即可通过。`AND` 表达式要求每个组成许可证都获准。`OR` 表达式按获准分支通过后，如需全局允许同一表达式中的 BSD、Unlicense 或 LLVM exception，仍须单独评审。新增全局允许的许可证时，必须说明分发影响，并更新 ADR 0002 或记录无需更新的依据。

### 4.2 默认阻断

以下情况默认阻断合并和公开发布：

- cargo-deny 报告未允许或无法确定的许可证。
- GPL、AGPL 或其他强 copyleft 依赖进入发布依赖图。
- LGPL、MPL 等弱 copyleft 未经逐项分发审阅和显式例外。网站只在构建时使用的 npm 包按第 9.1 节处理。
- crates.io 之外的 registry 或任意 Git dependency 未进入明确允许范围。
- wildcard dependency requirement。
- RustSec vulnerability advisory 未修复且没有合格例外。

重复版本当前为 warning，不单独阻断。维护者应在升级 PR 中判断重复版本是否造成二进制体积、编译时间或安全修复分叉；需要长期保留时，应留下原因。

## 5. 自动化职责

### 5.1 cargo-deny

LaneFlow 固定 cargo-deny `0.22.3` 作为当前依赖政策执行器。CI 直接下载官方 `x86_64-unknown-linux-musl` release asset，并在解压执行前校验仓库固定的 SHA-256；不执行浮动 tag 或未经 checksum 校验的安装脚本。CI 运行：

```powershell
cargo deny --locked --all-features check advisories bans licenses sources
```

CI job 名称固定为 `Dependency policy`，并由 `main` ruleset 的 required status checks 强制要求成功。Merge Queue
启用后，`strict_required_status_checks_policy=false`：current exact `H_pr` 必须在合并前通过该检查，GitHub 还必须
在最新 `main` 与队列前序变更形成的真实 `H_mg` 上重新运行并成功后才可合并；目标分支单纯前进不要求作者
更新 PR 分支。仅新增 workflow job 而不维护 ruleset required context，或只验证 `H_pr` 而不验证 `H_mg`，
都不算建立硬性检查。

检查职责：

- `advisories`：读取 RustSec Advisory Database；未忽略的 vulnerability、直接依赖的 unmaintained advisory 与完整依赖图的 unsound advisory 阻断。
- `licenses`：验证 workspace 与完整依赖图的 SPDX expression。
- `bans`：拒绝 wildcard dependency，并报告重复版本。
- `sources`：只允许 crates.io registry，拒绝未知 registry 与 Git source。

本地工具版本必须与 CI 保持一致。升级 cargo-deny 时应单独审查 release notes、配置兼容性、release asset URL 与 SHA-256，不得只修改版本号或跳过 checksum 更新依据。

### 5.2 Dependabot

仓库必须保持以下状态：

- Dependabot vulnerability alerts 可用。
- Dependabot security updates 为 `enabled`。
- `.github/dependabot.yml` 每周检查 Cargo、npm 与 GitHub Actions version updates。
- `github/codeql-action` 的全部 step pin 经 `groups: codeql-action` 分组在同一 PR 内整体升级（init/analyze/upload-sarif 必须同版本，拆分单侧升级会以 configuration error 失败，#1326）。
- 每个 ecosystem 最多同时打开 5 个 version update PR，避免维护队列失控。

Dependabot PR 仍必须通过测试与 cargo-deny，并按 `security-scanning.md` 与 `development-gates.md` 完成 CodeQL 和 GitHub 原生对话处理。包括精确满足 `dependabot-cargo-lock-only-v1` 的 PR 在内，都必须让 `Analyze (actions)` 与 `Analyze (rust)` 实际成功；该窄 profile 不再提供 CodeQL `not applicable`。自动生成不等于自动批准或自动合并。

`fuzz/` 是独立 workspace（根 `Cargo.toml` 以 `exclude` 排除），自有 `fuzz/Cargo.lock`；`.github/dependabot.yml` 只覆盖根目录。fuzz 锁文件跟随根锁文件（#1734）：

- fuzz 锁文件中的外部包（带 `source` 的条目）若在根锁文件中也有同名外部包，则同一条记录（版本、`source`、`checksum`）必须出现在根锁文件中；根锁文件有多个版本时，锁定其中任一即可。
- 只有 fuzz 使用的 crate（当前为 `libfuzzer-sys`、`arbitrary`）与 path 包不受此约束，也不在 Dependabot 范围内。它们的公告、许可证与来源由 `Dependency policy` 中 fuzz 包的 cargo-deny 检查覆盖，需要升级时人工处理。
- `Dependency policy` 运行 `cargo run --locked -p xtask -- check-fuzz-lockfile` 强制该规则。根锁文件升级共有 crate 时（包括 Dependabot PR），同一 PR 须追加提交同步 fuzz 锁文件，命令由检查输出给出（`cargo update --manifest-path fuzz/Cargo.toml -p <crate>@<旧版本> --precise <新版本>`）。
- Dependabot 只保留根目录配置，这是本项目的取舍：由上述必过检查强制所有来源的 PR（Dependabot 或人工）保持共有依赖一致。Dependabot 支持把多个目录中同一依赖的版本更新合入一个 PR；未来若改用跨目录自动更新，须先验证经 path crate 传递进 fuzz 的间接依赖能否覆盖、按依赖名跨目录分组的配置，以及两侧版本约束不兼容时的处理。

Dependabot 无法生成 LaneFlow 的完整治理正文，因此 commit 校验器仅对同时满足以下条件的机器提交提供窄例外：

- Git author name 精确为 `dependabot[bot]`。
- Git author email 精确为 `49699333+dependabot[bot]@users.noreply.github.com`。
- 标题为非 breaking 的 `build(deps): <description>`。

该例外不是身份认证机制，也不适用于人工依赖提交、其他 bot 或其他 scope。PR 审阅和安全检查仍须完整执行。

### 5.3 sccache

LaneFlow 固定 sccache `0.19.0` 作为 CI 编译缓存（内容寻址编译缓存，#1074）。CI 直接下载官方 `x86_64-unknown-linux-musl` release asset，并在解压执行前校验仓库固定的 SHA-256（`aa73c7270c997894038c0d8f0d297865f57569e1687883322bc431713d4bb9dd`，与 GitHub 发布 API 的 asset digest 交叉核对）；不执行浮动 tag 或未经 checksum 校验的安装脚本。升级 sccache 时必须单独审查 release notes、release asset URL 与 SHA-256，并复核 GHA 后端行为语义，不得只修改版本号。

作用域与信任面边界（依据 #1071 评估记录 §2/§7）：

- `RUSTC_WRAPPER` 只在 `Rust checks`、`Evidence fixture tests`、`Placement fixture tests`、`Urban harness tests`、`Web demo checks` 与 `Site checks` 启用（#1074、#1963）；`Wire toolchain audit` 与官网发布工作流（`.github/workflows/site-release.yml`，`cache-mode: none`）不启用。wire 审计的 hermetic 子编译经 `HERMETIC_SCRUB_ENV_EXACT` 剔除包装器环境，`SCCACHE_*` 配置对审计编译惰性；审计器引导构建与官网发布均不经缓存路径，检查与发布信任面不扩大。
- 后端为 GitHub Actions 缓存（`SCCACHE_GHA_*`，键前缀 `sccache-v1-`）：写只在 `main` push，PR 与 `merge_group` 只读；失败语义为默认失败关闭，不设置 `SCCACHE_IGNORE_SERVER_IO_ERROR`。缓存内容无签名的残余风险按 #1071 评估记录 §4 的缓解清单处置（编译器身份入键、命中率统计进日志、`SCCACHE_GHA_VERSION` 换代清场、配额纳入运维观察）。
- sccache 以 Apache-2.0 发布，落在本文允许列表内；作为 workspace 外二进制工具，不新增 crate 依赖面，RustSec / cargo-deny 审计归属不变。

### 5.4 wasm-bindgen CLI

`Web demo checks`、`Site checks` 与官网的发布工作流使用 wasm-bindgen CLI `0.2.130`，由它为首页演示生成浏览器接口；`Web demo checks` 还用它在浏览器中执行测试（#1873）。三处都经 `.github/actions/setup-wasm-bindgen` 安装，直接下载官方 `x86_64-unknown-linux-musl` release asset，并在解压执行前校验仓库固定的 SHA-256（`9687f3bb551b9f66f37ed32a40d7913a00f7962db653054e56857bc306c3227f`，与同一发布的 `.sha256sum` 文件核对）；不使用 npm 包或安装脚本。

- CLI 版本必须与 `Cargo.lock` 中的 `wasm-bindgen` 相同，`xtask` 在构建前核对。升级该 crate 的 PR（包括 Dependabot PR）须在同一 PR 内更新 `.github/actions/setup-wasm-bindgen/action.yml` 与本节的版本和 SHA-256，否则 `Web demo checks` 失败。
- 它生成的 `.js` 与 `.d.ts` 是构建产物，不入库；其中的运行时代码随首页分发，许可证为 MIT OR Apache-2.0，落在第 4 节的允许列表内。
- 浏览器测试使用 runner 镜像自带的 Chrome 与 ChromeDriver，不另行下载。

## 6. 例外治理

`deny.toml` 中每个 advisory ignore、license exception、crate skip 或 source allow 都必须至少记录：

- 精确 advisory ID、crate/version、许可证或 source。
- 业务必要性与替代方案。
- 对发布物的法律、安全和维护影响。
- 接受范围与复核/到期条件。
- Cleanup owner。
- 跟踪 Issue。

没有理由的裸字符串 ignore、无到期边界的通配例外或仅为“让 CI 通过”的放宽均不接受。若工具配置无法承载全部字段，应在邻近注释与关联 Issue 中共同保存。

## 7. 合并与发布验证

修改依赖、Cargo manifest、许可证、`deny.toml`、Dependabot 或依赖 CI 的 PR，至少运行并记录：

```powershell
cargo metadata --locked --format-version 1
cargo deny --locked --all-features check advisories bans licenses sources
cargo deny --manifest-path fuzz/Cargo.toml --config deny.toml --locked --all-features check advisories bans licenses sources
cargo run --locked -p xtask -- check-fuzz-lockfile
cargo test --workspace --locked
```

还必须按 `security-scanning.md` 读取 GitHub 的实际 Dependabot setting 与 open alerts。API 失败、功能 disabled、cargo-deny 未运行或 policy check 失败都不能记为零告警或通过。

合并前还必须确认 GitHub 上的 `Dependency policy` required check 已成功完成；missing、pending、skipped、cancelled 或 failure 均阻断。

公开发布前重新验证目标 commit，不得复用历史截图或旧 PR 的空告警结果。发布分发物若包含仓库外第三方材料，还必须单独生成/复核 attribution 清单。

## 8. 研究与非生产 crate 的归属与审计

研究代码（调研 spike、基准工具、诊断执行器）不是生产包、公共应用程序接口（API）或
已接受的数据格式，但其第三方依赖、许可证与来源同样受本文约束，不因不加入 workspace
而脱离本文范围。

### 8.1 workspace 归属

research crate 可以是 workspace 成员，也可以用独立 `[workspace]` 自隔离。归属由立项
Issue 决定，并在该目录 `README.md` 声明理由；两种形态都不是默认合规，也不是默认违规：

- **workspace 成员**：必须声明 `license.workspace = true` 并继承 workspace lints，由
  根 `cargo deny check` 与 CI `Dependency policy` 覆盖。
- **独立 `[workspace]`**：脱离根依赖图，必须显式声明 license，并另行提供等价审计入口，
  不得默认逃逸 `cargo deny` 与 Dependabot；逐目录审计命令必须写进该目录 `README.md`。

两种形态都必须 `publish = false`，并在 `README.md` 声明非生产身份（不是生产包、不是公共
API、不是已接受的数据格式）。

### 8.2 审计覆盖

任何形态的研究 crate 的第三方依赖都必须进入许可证与 RustSec 审计，使审计范围与实际
依赖范围一致。若再次出现独立 research workspace，必须在 `Dependency policy` required
check 中逐目录执行 `cargo deny check`（或等价方案），并由 Dependabot 逐目录维护；不得把
「未执行」「不可读取」记为零告警。

### 8.3 历史禁令的适用范围

`#308` 的「研究执行器不得加回工作区」只约束 #308 自身（原文见基线提交 3f80b65f 的
`docs/design/compiler-budget-calibration.md` 副本），不是项目级通则。不得把它扩写成
「研究代码不得进入生产 crate 或 workspace 成员」一类的全局规则；引用历史禁令时必须
保留其原本的适用范围。

## 9. 网站的 npm 依赖

`site/` 使用 npm 依赖，设计见[对外网站][website]。这些包不进入 Cargo 依赖图，cargo-deny 不检查它们，
因此由 `Site checks` 执行 `xtask check-site`，按本节检查。

### 9.1 许可证

依赖按是否随网站分发分为两类：

- **随网站分发的内容**：访客会下载，只允许第 4.1 节的许可证。字体另外允许 `OFL-1.1`，须逐个登记。
- **只在构建时使用的包**：不随网站分发，除第 4.1 节外另外允许 `ISC`、`BSD-2-Clause`、
  `BSD-3-Clause`、`0BSD`、`BlueOak-1.0.0`、`CC0-1.0`、`MPL-2.0` 与 `LGPL-3.0-or-later`。

归类以最终发布的静态目录为准，不以打包工具的模块清单为准。目录中的每个文件都须对应到来源：

- 本仓库自有的源码与素材；
- 打包工具的输出，逐个列出其中模块所属的包；
- 构建工具生成或复制的文件，例如搜索工具的脚本与 WebAssembly、Rustdoc 的脚本、样式与字体，以及
  `public/` 中的文件；
- Rust 编译出的 `.wasm`：所含 crate 由锁定的依赖图确定，按第 4 节检查；标准库以工具链自带的许可证
  说明为准。

打包工具的输出以构建时写出的模块清单为来源记录。构建工具直接写入、没有源文件可对应的文件，逐个登记在
`xtask/data/site.toml` 中。

预编译文件内嵌的第三方代码，不能用外层 npm 包声明的许可证代替，须有上游清单或逐项核对记录。脚本中打包
进来的 npm 包代码，以及编译进 `.wasm` 的 Rust 标准库，都须有这样的记录。记录写在同一文件中，写明包版本与
文件摘要，任一项改变后重新核对，因此工具链升级后须更新标准库的记录。摘要只用来发现记录过期：npm 包取
锁文件的 `integrity`，其他文件取 SHA-256。

npm 包中取自他处的片段如果许可证不在允许范围内，而网站没有用到，可以在构建时删去，并在核对记录中逐项写明。
构建时找不到要删的片段就失败，不能跳过。保留在制品中的片段须在核对记录中登记名称、出处、许可证与原文，由检查
写入第三方声明；外层包自己附带的许可证说明已经列出的，不重复登记。

直接写在网站源码中、取自他处的内容，例如图标的图形，同样在该文件中登记名称、出处、许可证与原文，由检查写入
第三方声明。

字体登记在同一文件中，写明名称、版本、上游来源、取舍、文件的 SHA-256 与许可证原文。只保留部分汉字的子集还须
列出所含的字，检查据此找出页面用到而子集缺少的字。字体改名、合并或修改后不得使用许可证声明的保留名称。

npm 包的许可证从锁文件读取，`OR` 与 `AND` 表达式按第 4.1 节判断。来源未知、许可证无法确定、不在允许
范围，或属于 GPL、AGPL 等强 copyleft 时，检查失败。

制品包含一份第三方声明 `third-party-notices.txt`，列出随网站分发的第三方内容及其版本、许可证原文、版权
声明与适用的 NOTICE。声明不手工维护：检查按刚核对过的来源生成它，缺少许可证原文时失败。

检查自身的测试至少包含以下负例，每一项都必须失败：把依赖包中的文件直接复制到 `public/`、制品中出现没有
登记来源的生成文件、内嵌内容的核对记录缺失或过期、保留的内嵌片段没有写明出处或缺少许可证原文、依赖只附带
版权或 NOTICE 而没有许可证原文、字体没有登记或摘要过期、字体的许可证不是 OFL-1.1、子集缺少页面用到的字。

只在构建时使用的许可证范围与字体的 `OFL-1.1` 都不加入 `deny.toml`，不适用于 Cargo 依赖，也不适用于任何
发布的 crate 或 Adapter。

### 9.2 安装与更新

- Node 使用仍在长期支持期的主版本，版本号只写在 `site/.node-version`，CI 从该文件读取。
- 使用随 Node 提供的 npm，依赖由 `site/package-lock.json` 锁定。
- 安装一律使用 `npm ci --ignore-scripts`，不执行依赖的安装脚本。
- 只使用 npm 官方 registry，不使用 Git、URL 或本地路径依赖。
- `.github/dependabot.yml` 每周检查 `/site` 的 npm 更新，Astro 与 `@astrojs/*` 在同一 PR 内升级。
- 间接依赖的漏洞没有兼容升级时，可以在 `site/package.json` 的 `overrides` 中指定已修复的版本，须核对构建
  结果不变。上游跟进后删除。

### 9.3 漏洞

- 影响网页代码或发布步骤的 `high` 与 `critical` 告警阻断合并。
- 只影响构建工具、且该工具只处理仓库自有输入的告警，可以按第 6 节登记例外。没有登记的 `high` 与
  `critical` 告警仍然阻断。
- `Site checks` 每次执行都向 npm 官方 registry 审计锁文件。审计失败或不可用时检查失败，不记为没有
  告警。

[website]: ../design/website.md
[spdx-mit-0]: https://spdx.org/licenses/MIT-0.html
