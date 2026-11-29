# 安全输入模糊测试

本包是独立、不可发布的验证 harness，不属于产品 API 或已接受数据格式。
它与根 workspace 隔离，使 libFuzzer/AddressSanitizer 不进入生产依赖图；依赖仍由
`Dependency policy` 对 `fuzz/Cargo.toml` 单独审计，Dependabot 维护其锁文件。

## 目标与实际覆盖

| 目标                       | 输入与断言                                                                                                                                           |
| -------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `lfre_arbitrary_bytes`     | 任意 LFRE 字节进入受检准入，包含结构/计数/长度拒绝                                                                                                   |
| `lfre_writer_differential` | writer 合法种子及有界变异；未变异来源必须成功准入                                                                                                    |
| `portable_arbitrary_bytes` | LFCA/LFSM/LFSD/LFCP framing、registry 与字段值域；成功视图逐字段安全读取，LFCA 继续修订绑定                                                          |
| `portable_bundle_mutation` | 两个合法 LFCA/LFSM/LFSD bundle 与 LFCP 变异；保留摘要和重算 chunk 摘要两种路径，检查跨对象与 base 绑定                                               |
| `lfrs_restore`             | LFRS 7 任意字节和 Published/Editable 种子变异；来源错配、容量拒绝、过短 vtable（crash-9303b894 已入种子与回归）；成功恢复重新编码/恢复并比较逻辑摘要 |
| `cutover_inputs`           | 有车辆世界的同修订切换、跨修订 LFSD/描述符变异、追赶；失败比较完整快照、根指针、世代/游标并验证可重新准备事务；合法种子必须提交                      |
| `vehicle_geometry`         | 有界整数编制的退化道路上的四轮路幅、转向与整车扫过查询；重复查询一致、预算恰满与差一项、全程已证与子段不矛盾、直线候选后轴落在姿态包络内（见下节）   |

`seed_corpus` 通过生产 writer/受检读取/恢复构造种子；失效种子触发断言，不能
静默变成拒绝语料。`portable::tests::repaired_mutation_reaches_value_validation`
证明重算摘要后的变异可越过 chunk 和 registry 检查并到达值域拒绝。

结构变异不是任意脚本：最多 32 次操作，offset 来自有界整数，重算 chunk 时只使用
受检种子的范围，不信任变异后的 offset/count。这限制 harness 自身的分配，生产
入口的实际限制仍由生产类型拥有。随机探索不代替既有定向拒绝测试和状态迁移测试。

## 车身几何目标

`vehicle_geometry` 不变异已有字节，而是由输入前 46 字节按固定表编制一条两车道
完整横断面道路：首段为直线或圆弧，其后接平顺或不平顺的圆弧与回旋线，半径小至
3 米；车道两端宽度可以不同，形成斜向路缘；同一车道的两个切边可以只相距 1 毫米；
车道分界线上可放跨越规则、轴线可在分界线上的护栏，以及两端偏移不同的路缘。
其余字节选择车型、转向限值和候选：沿走廊的等偏移或换道候选，或首段直线上的
世界直线候选。走廊候选至少 1 毫米；贴着可用区间端点朝外时，起点收进 1 毫米，
避免起止站位相同。偏移取车道中心、分界线和车身恰好贴线的位置，再叠加整毫米微调。
编制、编译或建图拒绝的输入不算发现，所有长度都从固定表选取，不按输入分配。

每个输入在同一修订上执行 `vehicle_geometry` 与 `wheel_tracks`，检查下列不变量。
依据均为[走廊共享里程与横断面几何][geometry]的现行条款：

| 不变量                                                                                                                            | 依据     |
| --------------------------------------------------------------------------------------------------------------------------------- | -------- |
| 重复查询的裁决、已证前缀、未检范围和工作计数完全相同                                                                              | §6.2     |
| 已证结论覆盖整条候选；见证与未证区间落在候选内；工作不超过预算，带未检范围返回时预算恰已用完                                      | §6.2     |
| 以实际工作数为预算得到同一结果；全程已证的结论在少一项预算时只返回预算耗尽的未证                                                  | §6.2     |
| 全程已证覆盖或无接触时，已做对照的子段不被证实越出路幅、转向不可行、接触实体或触犯禁跨规则；参照查询在绑定阶段失败则 harness 失败 | §5、§6.1 |
| 直线候选的车体参考姿态包络包含后轴中点的实际水平位置                                                                              | §4.2     |

种子覆盖直线、回旋线接圆弧、弯道上预算耗尽、贴分界线的护栏、换道接触与世界
直线六种情形，单元测试固定各自应到达的结论种类。直走廊、曲线走廊和贴护栏的
种子各带一段长于 1 毫米的等偏移子段。同一进程缓存最近 32 条已编译道路，满后
整体清空，不改变单个输入的结果。

子段一致性只在截取后仍是原轨迹时检查：

- 世界直线按同一朝向平移起点，允许零长度单姿态。
- 等偏移走廊（`from_m` 与 `to_m` 相同，且不随起止截面变化）按站位截取正长度
  子段。生产入口拒绝起止站位相同的走廊，因此单姿态改为沿原走廊的 1 毫米子段；
  曲率与转向仍由该走廊轨迹计算，不用零曲率的世界直线代替。
- 两端偏移不同的横移候选不截短，也不按更短区间重算横移曲线，整段对照跳过。
  车道宽度沿程变化属于道路横断面，不是这种横移；等偏移候选仍做对照。

参照查询返回 `InvalidInput` 或 `Binding`，或没有实际几何工作时，harness 失败。
误差、边界或预算导致的其他未证结果仍按原不变量处理。

本目标只覆盖共享静态路网的单候选几何查询，不经过 Traffic Runtime 的路线交接
试算、已提交车辆占用和停止线核验。#1595（跨边零距离接触计为横移区间占用）与
#1597（源侧整车扫过与停止线分离）的修复都位于 `laneflow-runtime` 的交接试算，
本目标的调用路径到不了修复前后有差别的代码，因此不能重现这两项缺陷。覆盖它们
需要另设以 `TrafficWorld` 路线交接试算为入口、带已提交车辆与源侧停止线的目标。

## 运行与回执

规范运行平台为 GitHub `Fuzz` workflow 的 Ubuntu runner，固定 `cargo-fuzz 0.13.2`。
PR/队列 smoke 每目标 300 秒；手工 `duration_seconds=1800` 是 #536 的正式有界窗口。
`run_campaign` 固定单输入 25 秒、RSS 2048 MiB、输入 262144 bytes、seed 53601，
使用 cargo-fuzz 默认 AddressSanitizer。nightly 的完整 rustc/cargo 身份进入各回执。

GitHub Actions 并行运行两项共用准备。一个任务一次编译七个 AddressSanitizer
目标，另一个验证 harness 并准备语料和启动器。两者均成功后，各目标任务核对
同一运行的源码、锁文件、工具链、二进制摘要和初始语料，直接执行已编译的目标。
回执记录构建工具链和两项准备任务的运行身份。

在仓库根目录运行（正式窗口通过 `FUZZ_MAX_TOTAL_TIME=1800` 选择）：

```text
cargo +nightly test --manifest-path fuzz/Cargo.toml --locked --lib
cargo +nightly clippy --manifest-path fuzz/Cargo.toml --all-targets --locked -- -D warnings
cargo +nightly run --manifest-path fuzz/Cargo.toml --locked --example seed_corpus -- fuzz/corpus
cargo +nightly run --manifest-path fuzz/Cargo.toml --locked --example run_campaign -- cutover_inputs
```

`fuzz/receipts/<target>/receipt.json` 记录精确源码 SHA、工具链、命令、实际进程时间、
输入初末库存、日志与二进制摘要、锁文件是否变化，以及 libFuzzer 的执行量/coverage
原文。本地经 cargo 启动时，`process_elapsed_seconds` 包含构建时间。CI 中该值
记录下载的进程实际执行时间。fuzz 实际时长以日志
`Done ... runs in ... second(s)` 为准。`complete=true` 需要子进程成功、终态统计
存在且锁文件未漂移。crash/timeout/OOM/断言失败不改记为成功，目录保留首次失败。
同目录重跑被拒绝；新的运行应使用干净 checkout 或另行归档旧目录。

工作流无论成功失败都上传语料、crash、完整日志和回执，GitHub retention 为 90 天。
正式验收须另外保存下载制品及清单，记录本地位置、大小、SHA-256；仅剩过期 URL
不能宣称原始语料长期可用。语料、日志、二进制、锁文件采用原始文件字节 SHA-256，
外部重算方是验收时的 PowerShell `Get-FileHash` 与 GitHub 下载制品的通用工具；
这是 ADR 0033 的互操作摘要，持久化在 `laneflow-security-fuzz-1` 回执中。
LFCA/LFSM/LFSD chunk 继续采用其既有 wire 字节合同，快照逻辑对照沿用
`deterministic_state_digest`，不以文件摘要替代状态比较。

依赖审计：

```text
cargo deny --manifest-path fuzz/Cargo.toml --locked check advisories bans licenses sources
```

## 验收边界

这是特定提交和有界语料的验证，不能证明任意输入下绝无缺陷。当前随机恢复场景为
Published 的小型有车路网与 Editable 的空路网来源；迁移为 Published 来源、一个
有车跨修订 fixture 及同修订场景。复杂 Parking/Waiting/Conflict 迁移、Editable 跨修订
组合继续由 Runtime 定向回归覆盖，未宣称已在本 fuzz corpus 穷举。
Windows 仅承担非 sanitizer 的种子回归；不把其结果标注为正式 Linux fuzz 运行。

#536 的候选提交 receipt、unsafe 审计和仓库扫描通过后，只构成 #305 的安全轴输入。
#305 汇总时仍需对齐最终验收提交，不能外推到之后的代码改动。

[geometry]: ../docs/design/cross-section-stationing-and-lateral-geometry.md
