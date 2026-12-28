# laneflow-lust-converter

LuST Scenario v2.0 source/static converter for Issue #253.

规范契约：[`docs/design/real-road-workloads.md`][real-road-workloads]。

## 当前范围（A 部分）

`verify-source` 按 §2.2 核验固定提交和各文件的长度与 SHA-256。`convert` 先做同样的源校验，
再按配置交付制品。两种模式均记录精确人口、转换报告、清单、来源包、provenance 和许可文件。

- 默认的 `diagnostic` 模式交付固定源的全网不可行诊断清单 `issue253-infeasible-survey.md`。
- `executable` 模式按入选车辆的来源到达位置切分车道，分别编制 `network.lfca` 与 `profiles.lfps`，
  再按 DUE 道路顺序展开边链、路口机动与允许换道的站位区间。全部行程成功后交付
  `routes.toml` 0.4 和 `lust-static.tar`。
  目录中的 `profile_set_id` 指定独立的参与者配置集。报告仍为 0.3，
  `digests.profilesLfps` 记录 LFPS 文件的 SHA-256。
  每条人口记录保存参考车道、参考长度、实际终到车道和来源位置。宿主用 `read_route_catalog`
  核对清单、LFCA 和 LFPS，按 `selection.arrival_derivation_id` 复算位置，核对终到片段、车型、机动和窗口，
  将返回值交给 `TrafficWorld::register_route`。

当前可从同路同向、全长对齐的相邻平行直车道编制连续换道区间，前提是中心线、宽度、
路口端切线及通行规则均相符。遇到缺少对应几何或无法表达的条件许可，必须换道的行程会报告
车辆与道路出现位置。固定 LuST 中的 1,935 条多车道道路均未通过这项全长分组。源车道的
历史横向布局偏移见[真实路网设计 §3.1.1][real-road-workloads]。全网转换还会在内部连接几何
编译阶段中止，尚无可运行的全城静态包。
TOPO 与 DEMAND 的执行计划分别由 #254 和 #255 跟踪。

共享人口按 §4.1 使用 `LF-REAL-LUST-POPULATION-v2`、XXH3-64 seed 0 与原始
UTF-8 ID 次键。转换报告为 `formatVersion=0.3`，明确携带 `population.derivationId`；
来源、制品与 provenance 仍以 SHA-256 校验。人口迁移与诊断证据见
固定提交中的 [#1053 研究记录][lust-population-v2-readme]。

可执行转换从核验过的 `scenario/vtypes.add.xml` 读取六款乘用车，按车型 ID 和来源总长绑定
[`lust-v2-passenger-geometry-v1` 工程材料][lust-vehicle-geometry]。原文件提供车长和动力学，
材料给出轴距、轮距、车身包络和转向上限。成功交付时，转换报告在
`normalization.vehicleGeometryDerivationId` 记录材料版本。道路诊断可以直接消费原始车型。

编制来源让行时，转换器用六款车型的规范毫米值求全网统一的尺寸范围。冲突通行段覆盖前伸、后悬
和车宽的组合，门前储车与出口净空按实际最大车长检查。发射后从 LFPS 读回车型，从 LFCA 读回机动路径、
门和通行段，核对保护范围。详见[来源让行的编制][lust-source-yield]。这一步不改变制品格式。
独立夹具通过 `laneflow.geometry.*` 显式提供几何，其参数仅描述该夹具。

## 用法

```text
# 本地需先 checkout 精确 commit c4bd5bd3751d426d42a9a1749c815e47ea188549
cargo run -p laneflow-lust-converter -- verify-source --source-dir <LuSTScenario根目录>

cargo run -p laneflow-lust-converter -- convert --config <toml>

cargo run --release -p laneflow-lust-converter -- audit-routes --source-dir <LuSTScenario根目录>

cargo run --release -p laneflow-lust-converter -- assess-groups --source-dir <LuSTScenario根目录> --direction-profile 5deg
```

`audit-routes` 先按固定人口的全部到达位置编译路网，再逐车展开、核对稳定窗口并在同一
Runtime 世界登记。每次登记后释放路线槽。JSON 写到标准输出，可重定向到本地文件。
`selected`、`expanded`、`registered` 分别给出入选、展开成功及实际登记成功数。
`rows` 按原始 `population_rank` 排列，包含来源车辆及文件内序位、两个阶段的结果和失败原因。
一条行程失败后继续处理余下车辆。只有全数登记成功时命令才以 0 退出。

需要路权策略的修订可用 `--policy-id <稳定标识>` 指定已编入的策略，
`--step-ms <毫秒>` 指定宿主步长（默认 16）。如果世界无法安装，报告以
`world_install_error` 给出原因，仍逐条计算静态展开。若完整 LFCA 无法编译或加载，
命令在标准错误中给出前置失败原因，标准输出为空。正式制品仍通过 `convert` 交付。

`assess-groups` 逐来源组核查全网路口重新生成。可执行转换在第一处拒绝停止，只给出一个
原因；这个命令把来源网络按来源组逐一裁出，各自走一遍相同的转换流程。JSON 写到标准输出：

- `scope` 写明评估范围：评估全部来源组时 `coverage` 是 `allGroups`，只评估一部分时是
  `selectedGroups`，并列出指定的路口；`sourceGroups` 始终是来源网络的来源组总数。
- `summary` 给出评估的来源组数、机动数、转换成功的来源组数和机动数，以及各拒绝类别下的
  来源组数和机动数。
- `groups` 按来源组的确定顺序排列。每项有序号 `index`、来源路口、机动数和 `status`。`index`
  是全网里的序号，不随评估范围变化。转换成功的给出
  发布的机动数，停止线为避开接触而后移的机动另在 `stopLineSetbacksMm` 里逐条给出后移的距离，
  来源让它在路口内等候、改在停止线等候的机动列在 `stopLineWaits`；直行按道路限速定目标半径时
  不能转换、改为都以 6 m 为目标的来源组以 `turnTargets` 标出；
  直行都以 6 m 为目标仍不能转换的才算被拒，给出 `code`、`subjects` 和完整报错文字；由编译器直接拒绝的，
  `diagnostics` 另给出编译器的诊断代码。
- `code` 是拒绝类别的稳定名称，以 `LF-LUST-` 开头。没有登记类别的报错归入
  `LF-LUST-UNCLASSIFIED`，固定来源上是 0 组。每个来源组只记第一处拒绝。
- 来源文件解析和转换阶段的报错各带一个类别：来源文件的结构与数值
  （`LF-LUST-SOURCE-DOCUMENT`、`LF-LUST-SOURCE-NUMBER`），来源路网、信号和车辆不符合
  转换器的约定（`LF-LUST-SOURCE-TOPOLOGY`、`LF-LUST-SOURCE-SIGNAL`、
  `LF-LUST-SOURCE-DEMAND`），接点保不住来源站位（`LF-LUST-ATTACHMENT-UNAVAILABLE`），
  局部试编的选择不成立（`LF-LUST-TRIAL-SELECTION`），发布的连接没有通过路面与扫掠核验
  （`LF-LUST-CONNECTOR-CERTIFICATION`），以及转换器自身的一致性检查没有通过或调用方式
  不成立（`LF-LUST-CONVERTER-INVARIANT`），例如把不同次转换的 LFCA、LFPS、清单和路线目录混在
  一起读取。固定来源上没有来源组因这些类别被拒。
  `convert` 的输出目录不可用，或制品没有完整写入时，类别是
  `LF-LUST-OUTPUT-TRANSACTION`；`assess-groups` 不写输出目录，不会得到这个类别。
- 重新生成的路口连接有五个类别。`LF-LUST-CONNECTION-WEAVE` 表示可用路面内的候选来回拐都
  超过 10°，`LF-LUST-CONNECTION-NEAR-LANE` 表示连接与路口外的其他车道新靠近到 2.5 m 以内，
  找不到可用的候选、又不全是前两种原因的记为 `LF-LUST-CONNECTION-MISSING`。取不到连接时，
  这三类原因都取自按 10° 上限规划整个路口时的候选。随后单独补连接、放宽到 20° 仍没有补上的，
  沿用这个原因，不说明最后差在来回拐、半径、接点还是同一路口的其他机动。读回制品时才发现
  新靠近的，收齐这一轮全部新靠近的车道，按它们在制品中的中心线重选连接，至多两轮，仍然
  新靠近才拒绝，记为 `LF-LUST-CONNECTION-NEAR-LANE`。两条连接的中心线近于 2.5 m、
  来源没有给出先后时须加占用互斥：两侧可能同时受来源信号保护、互斥不能成立的记为
  `LF-LUST-OCCUPANCY-AT-SIGNAL`，读回制品时仍没有保护的记为 `LF-LUST-CONNECTION-UNPROTECTED`。
- 来源让行的编制规则见[设计][lust-source-yield]，信号路口另见[信号路口的编制][lust-signal-yield]，
  不成立时有四个类别。`LF-LUST-INTERIOR-GATE`
  表示受信号控制的路口里，在路口内等候的机动在最早可能的接触之前既没有规范点，也不能在连接的
  首弦内插点，设不了内部机动门。没有信号控制的路口里，这样的机动改在停止线等候。
  `LF-LUST-GATE-STORAGE` 表示门前停不下最长的车型。`LF-LUST-CONFLICT-PASSAGE` 表示冲突通行段
  不成立，包括在门前就可能接触，而门前的停止线受来源信号控制，或后移 3 m 以内仍避不开；越过
  出口车道的第一个片段；从通行段结束处到出口车道末端停不下最长的车型；进出车道过短、扫掠没有
  覆盖须核对的位置；接触只出现在路口外；以及设内部机动门后，已移除让行的双方不再能证明不接触。
  `LF-LUST-SOURCE-CONTINUATION` 表示来源内部等候点列出的来车与请求矩阵的让行对象不一致，或须等
  其清空的机动与本机动没有已发布的冲突区。
- 形状恢复没有取得合格几何时有两个类别。`LF-LUST-RECOVERY-EXHAUSTED` 表示已取得的候选
  都没有通过核对、没有候选，或这组车道不在恢复范围内。`LF-LUST-RECOVERY-BUDGET` 表示
  候选搜索、组合试编或邻近核对用完了额度，还有组合没有试到或没有结论，不能据此断定
  没有合格的几何。车道本身发不出几何、恢复也没有成功的，仍记为
  `LF-LUST-LANE-NOT-EMITTABLE`。固定来源上，沿用来源路口几何核查时，有 559 组是前一类、
  12 组是后一类；重新生成路口几何时没有来源组是后一类。

- `lanes` 是外部车道的独立校验。完成转换的来源组从制品读回每条外部车道的发布点列，
  与来源折线比较，不依赖生成这些点列的代码。它给出读回的车道数、发布几何离来源的
  最大横向距离不小于 50 mm、300 mm、500 mm、1 m 的车道数和最大值，以及来源里路幅
  分离或恰好相接、发布后路幅重叠超过 10 mm 的车道对。参加核对的车道对是同一道路的
  相邻车道和对向道路的内侧车道。`deviations` 列出偏离不小于 50 mm 的车道，`overlaps`
  列出新增重叠的车道对。
- 有新增重叠车道对的来源组被拒，类别是 `LF-LUST-LANE-NEW-OVERLAP`，报错给出重叠最深的
  一对；这个来源组读回的车道数据仍计入 `lanes`。`convert` 在交付前运行同一校验，有新增
  重叠时拒绝整次转换。
- `arrivals` 是固定人口的到达位置在完成转换的来源组里的提供情况，按切点的键从制品里逐个
  查找。一个到达位置只要有一条车道发布了切点，就算已提供。它给出有到达请求的道路数、
  不同的到达位置数、已提供的位置数，以及没有车道提供任何到达位置的道路数；`missing` 按
  道路列出没有提供的位置和以这些位置为终点的行程数。没有提供不使来源组被拒：车道照常
  发布，以该处为终点的行程在登记路线时才会失败。已提供也只表示切点存在，不表示行程的
  路线可以登记。
- `maneuvers` 是整网逐条机动的核查，只在核查重新生成的路口几何时给出。它在不裁剪的
  来源网络上取得，不含停止线后移，与逐来源组的转换结果相互独立，也不受 `--skip-source-controls` 影响。
  `rows` 里每条机动一项：所属路口、来源组的序号、转向、连接规划的结果
  `connection`，以及来源控制检查在它上面的全部发现 `sourceControls`。连接规划不经来源
  控制检查；没有取得连接的给出原因：`junction` 是所属路口在规划前即被拒绝，
  `attachment` 是进出车道上没有可用的接点，`candidates` 是候选都未通过，并列出各原因
  的次数，只计按 10° 上限规划时的候选，不计单独补连接时的候选。取得连接的给出
  `minRadiusMm` 和 `weaveMillidegrees`：前者是约 1 m 长度内的平均转弯半径的最小值，
  超过 1 km 时省略；后者是来回拐，即从入口车道驶到出口车道途中各处转角的绝对值之和，
  减去两条车道方向之差的绝对值，单位千分之一度。这两项在规划的中心线上计算，
  不在发布的点列上复算。来回拐超过 10° 的，是按 10° 取不到连接而放宽到 20° 的机动。最小半径
  小于目标的机动照常转换，`belowTargetRadius` 按半径从小到大列出它们和各自的目标
  `targetRadiusMm`：转弯是 6 m，直行按道路限速定，不小于 6 m。
  高速公路出入口的渐变段另给出 `taperLengthMm`，即渐变段连同路口内的部分按发布
  坐标量得的长度；`motorwayTapers` 是取得连接的这类机动数，短于 80 m 的照常转换，
  `belowTargetTaper` 按长度从小到大列出它们。渐变段只用于进出车道方向相差不到 0.17 rad
  （约 9.7°）的机动；`turn` 把夹角小于 30° 的机动归为直行。转换报告里重新生成的连接记录同样给出
  `minRadiusMm`、`weaveMillidegrees` 和 `taperLengthMm`，并以 `turnTargets` 标出上述改以 6 m 为
  目标的路口。
  来源控制检查不在第一处停止，一条机动可以有多类发现；没有给出 `--gap-acceptance` 时，
  有来源让行义务的机动记为 `LF-LUST-SOURCE-YIELD-WITHOUT-PLAN`。请求行缺失、无法绑定或冲突关系不对称的机动
  没有可用的请求证据，只记这一项，不再检查它的让行和续行。汇总给出取得连接的机动数、各类发现所涉的
  机动数，以及全部机动都取得连接、都没有发现的来源组数。这项核查只到连接规划为止，
  不发射几何，不做制品读回的交会核对。`keptWindowLanes` 是所核查机动的进出车道里，
  来源有可执行换道窗口的车道数，每条车道只计一次：连接的接点不得进入这些车道上原窗口
  的范围，这个数变大时取得连接的机动数可能变小，对照两次核查时要一并看。

`--gap-acceptance urban-conservative-v1` 选定来源让行所用的间隙接受参数，含来源让行的来源组
随之编制让行。没有缺省值，未选定时这些来源组以 `LF-LUST-SOURCE-YIELD-WITHOUT-PLAN` 拒绝。
报告的 `gapAcceptance` 记录编制所用的参数，跳过来源控制检查或沿用来源的路口内部车道时不编制
让行，没有这一项。逐条机动的核查仍按所选参数判断来源让行，参数另记在 `maneuvers.gapAcceptance`。

`--skip-source-controls` 跳过来源控制检查，用来在来源控制尚不能表达时查看几何、交会
与读回的结果。跳过后各组的制品不绑定让行，只在内存中核查，不写出。

`--junction <路口标识>` 只评估这个路口所在的来源组，可以重复给出，用于开发中快速核对。
来源组在全网上划分，同一组的结论、拒绝代码和逐条机动的核查与全网评估相同；有一个路口
不属于任何来源组时整次拒绝。报告里的其余数量只统计所选的来源组，不代表全网，不能代替
提交前的全网评估。

`--junction-geometry source` 沿用来源的路口内部车道，不重新生成，用来取得现行发射
逻辑下的车道校验数字；缺省为 `regenerated`。`--lane-deviation-limit-mm <毫米>` 给出
偏离上限后，`lanes` 另外报告超限的车道数。偏离在发布顶点和各弦中点上取值，是真实
最大值的下界。

结果只用于核查，不是验收：各来源组单独转换，跨来源组的车道对不参加核对，裁剪后的
网络缺少外围路口，所以转换成功的来源组数是整网结果的上界。单个来源组被拒不影响
退出码。正式制品仍通过 `convert` 交付。

### 按需测试

转换器的按需测试都在 `--lib` 中，标记为 `#[ignore]`，默认的 `cargo test` 不运行。它们都要求
`LUST_SOURCE_DIR` 指向固定提交 `c4bd5bd3` 的 LuSTScenario 检出。除两条 stub 测试外，读取前
都核对提交号和各输入文件的 SHA-256。两条 stub 测试直接读取 `scenario/lust.net.xml`，不核对
提交号和其他文件：`lust_stub_weld_candidates_match_manifest` 只把网图摘要与批准集合记录的
摘要比对，`regenerate_lust_stub_weld_candidates_manifest` 把读到的网图摘要写进诊断清单。
除下文的 stub 候选诊断清单外，全部由 `LuST baseline` workflow
（`.github/workflows/lust-baseline.yml`）按固定提交号检出来源后每周运行两次，也可手动触发。
流程只运行 `--lib` 中的测试：新增在 lib 中的按需测试随之运行，放在 `tests/` 或其他测试目标
中的不会自动纳入，须在流程中另行登记。需要固定来源以外输入的，须在流程中逐条排除，并在本节
写明理由。

本机运行全部按需测试，或只运行名称含指定文字的测试：

```text
set LUST_SOURCE_DIR=<LuSTScenario根目录>
cargo test -p laneflow-lust-converter --locked --lib --release -- --ignored --test-threads 1 --skip regenerate_lust_stub_weld_candidates_manifest
cargo test -p laneflow-lust-converter --locked --lib --release -- --ignored <测试名>
```

测试内部已按核数并行，`--test-threads 1` 让各条依次运行。
`full_lust_net_topology_matches_external_lane_anchor` 把诊断清单写到
`target/issue253-infeasible-survey.md`。`pinned_lust_population_source_regression` 缺省在本
crate 的 `target/` 下新建 `lust-population-regression-<进程号>` 目录，可用
`LUST_POPULATION_REGRESSION_OUTPUT_DIR` 改为另一个尚不存在的目录。

#### 评估基线

`fixed_lust_group_assessment` 记录显式 5° 下逐来源组核查的基线：转换成功的来源组数和各
拒绝类别下的来源组数，以及整网逐条机动的核查里取得连接的机动数和各类来源控制发现所涉
的机动数。它还核对两种取数方式一致：逐条机动都没有发现的来源组，正是逐组转换里没有被
来源控制拒绝的来源组。`fixed_lust_connection_coverage_at_2deg` 记录默认 2° 下取得连接的
机动数。`fixed_lust_source_yield_assessment` 记录显式 5°、选定间隙接受参数时的同类数字，即
编制来源让行后的基线。`fixed_lust_source_junction_lane_baseline` 记录沿用来源路口几何时
车道校验的基线：偏离各阈值的车道数、最大偏离和新增重叠的车道对数。转换器改进后在同一个
改动里更新这些数字。

`fixed_lust_slices_keep_source_continuation_evidence` 核对每个来源组裁剪后重新绑定的续行
证据与整网相同。

`fixed_lust_group_assessment`、`fixed_lust_source_yield_assessment` 和
`fixed_lust_source_junction_lane_baseline` 各自运行整网评估，合计四种 5° 配置。复测转换器改动时，设置 `LUST_ASSESSMENT_OUTPUT_DIR` 可在核对基线的同时
取得这四份报告，不必再用 `assess-groups` 重算相同的配置：

```text
set LUST_ASSESSMENT_OUTPUT_DIR=<输出目录的绝对路径>
cargo test -p laneflow-lust-converter --locked --lib --release -- --ignored --test-threads 1 fixed_lust_group_assessment fixed_lust_source_yield_assessment fixed_lust_source_junction_lane_baseline
```

| 报告                                         | 写出它的测试                               | 相同配置的 `assess-groups` 选项                                                     |
| :------------------------------------------- | :----------------------------------------- | :---------------------------------------------------------------------------------- |
| `5deg-regenerated.json`                      | `fixed_lust_group_assessment`              | `--direction-profile 5deg`                                                          |
| `5deg-regenerated-skip-source-controls.json` | `fixed_lust_group_assessment`              | `--direction-profile 5deg --skip-source-controls`                                   |
| `5deg-regenerated-source-yield.json`         | `fixed_lust_source_yield_assessment`       | `--direction-profile 5deg --gap-acceptance urban-conservative-v1`                   |
| `5deg-source.json`                           | `fixed_lust_source_junction_lane_baseline` | `--direction-profile 5deg --junction-geometry source --lane-deviation-limit-mm 500` |

报告与 `assess-groups` 的标准输出格式相同，在核对数字之前写出，所以基线数字变化、测试
失败时也能取得。已有同名报告时测试在评估之前报错，不覆盖旧报告。没有设置这个变量时
只核对数字。

#### 其余固定来源回归

| 测试                                                               | 核对内容                                                                                     |
| :----------------------------------------------------------------- | :------------------------------------------------------------------------------------------- |
| `full_lust_net_topology_matches_external_lane_anchor`              | 诊断转换两次结果逐字节相同，诊断清单摘要、发射失败的分类、点状 stub 处置和默认模式的首条报错 |
| `full_lust_convert_cli_end_to_end`                                 | `convert` 命令在诊断模式下的输出文件、清单与报告健康项，不产出 LFCA                          |
| `verified_record_with_tampered_bytes_fails_closed`                 | 核验后改动输入字节，组合入口在解析前拒绝                                                     |
| `full_lust_source_verification_precedes_diagnostic_convert`        | 提交号不符、没有仓库、同尺寸改写都在转换前拒绝                                               |
| `lust_stub_weld_candidates_match_manifest`                         | 重新扫描的 stub 候选与 `approved_stub_weld.json` 一致，处置分布不变                          |
| `pinned_lust_population_source_regression`                         | 一万辆人口的选取、来源到达位置和具名行程，诊断转换报告与来源绑定                             |
| `pinned_passenger_material_round_trips_in_a_controlled_junction`   | 六款来源车型的毫米尺寸、转向上限和路线绑定，并与树内 fixture 派生的车型逐项相同              |
| `pinned_lust_decimal_rendering_matches_reference`                  | 真实十进制值的渲染与参考实现逐项相同，见下文                                                 |
| `historical_layout_original_maneuvers`                             | 经过 `--30528#28_1` 的两次完整直行机动、0.10 m 间隔支撑、目录登记与端点位置                  |
| `historical_layout_interior_support_control`                       | 三种坐标系下内部支撑的编译、物理共域和反向跨越许可的读回                                     |
| `historical_layout_travel_budget`                                  | 公里级原坐标下双向交接的行程预算                                                             |
| `historical_offset_at_original_junctions`                          | 整网相邻外部车道对的数量、两点描述的对数和平移后通过的对数                                   |
| `pinned_lust_mixed_greens_compile_and_read_back_by_phase`          | 同为绿灯、保护等级改变的直行机动按相位编译并读回                                             |
| `lust_158_has_one_input_for_all_eight_source_maneuvers`            | `-158` 八条来源机动的输入与请求绑定、左转对三条对向直行的让行                                |
| `lust_158_scoped_seven_compile_with_source_yield`                  | `-158` 七条重新生成的机动带来源让行编译，一款车型                                            |
| `pinned_lust_continuations_distinguish_approach_and_occupancy`     | 内部续行的来车与占用分别绑定，逐路口核对具名续行                                             |
| `fixed_source_keeps_the_distinct_10130_lamps_and_admission_phases` | `-10130` 各灯位的灯色与逐相位准入证据                                                        |
| `fixed_lust_10130_reads_back_both_green_levels`                    | `-10130` 在首弦内插入的内部机动门，以及各绿灯相位从制品读回的等级                            |
| `fixed_lust_736_preserves_windows`                                 | `-736` 重新生成后保留原换道窗口                                                              |
| `pinned_signal_components_recover_through_executable_emission`     | 若干信号分量和路口内车道对的恢复、拒绝原因与编制长度                                         |
| `pinned_stop_line_partition_includes_every_departing_maneuver`     | 共享停止线的分组包含从该入口出发的全部机动                                                   |
| `pinned_short_internal_turns_use_the_same_source_fit_bound`        | 两条短路口内车道按公布的来源拟合界判定                                                       |
| `pinned_internal_seams_compile_with_their_emitted_programs`        | 三处原先方向不连续的接缝按发射的程序直接通过编译                                             |

人口回归核对 10,000 条真实入选记录的来源到达位置，并从固定输入中取出 `h27802c1:1`
的整条行程和原始道路。该车使用来源车型 `passenger1`，在 `--32338_0` 的来源位置为
60,128 毫米。读回目录并登记后，该车在编译车道的 60,129 毫米处完成。受控路口回归另行
读回六款固定源车型的毫米尺寸、转向上限与各自的路线绑定。

#### stub 候选诊断清单

`regenerate_lust_stub_weld_candidates_manifest` 不做检查，只把完整候选诊断清单写到
`target/issue253-stub-weld-candidates.json`，不覆写任何入库文件，流程中排除。候选身份、
度量或阈值变化后手动运行：

```text
set LUST_SOURCE_DIR=<LuSTScenario根目录>
cargo test -p laneflow-lust-converter --locked --lib --release -- --ignored --exact convert::junction::stub_weld_manifest_tests::regenerate_lust_stub_weld_candidates_manifest
```

生产批准集合是 `src/convert/approved_stub_weld.json`（net digest + 84 身份三元组，含 4 个
rejected-shared-entry），`lust_stub_weld_candidates_match_manifest` 对固定来源重扫比对身份
集合。批准范围变更须先回 #253 裁定并手工更新该文件，不以诊断清单覆写。

历史 pinned 重放入口与 `PINNED_RESEARCH_ROOT` 外部数据依赖已随 #1385 退役；
仍有效的最小回归输入已按文档边界归位到 `tests/fixtures/`（#1411 起信号闭合
局部输入统一复用 `issue-1113-controls.json`，历史迁入件已退役），源码注释与
输出来源字段中的
`research/...` 路径以含数据冻结提交 checkout 为根，正本在该提交可查。

#### 精确十进制渲染回归与局部测量

`sumo::decimal::tests::pinned_lust_decimal_rendering_matches_reference` 先通过
固定源集校验，再逐项比较参考实现与当前实现的字符串及 binary64 位模式。
输入覆盖全网 lane 的 length/speed/shape、精确投影与重定中心、相邻点和相对首点
差分、信号时长、车辆参数及全部 DUE 出发时间；普通测试另覆盖 i128 边界与
重复求中点产生的高精度小数。

这项回归随其余按需测试每周运行。局部性能测量须单独运行它，并设置 `LUST_DECIMAL_BENCH=1`：

```text
cargo test --release --locked -p laneflow-lust-converter --lib sumo::decimal::tests::pinned_lust_decimal_rendering_matches_reference -- --exact --ignored --nocapture
```

测量先验证等价性、预热两条路径，再交替先后顺序各取 10 个样本；每个样本遍历
同一输入集两遍，分别输出纯渲染和渲染后解析 binary64 的毫秒数组。源校验、XML
解析和输入集构造不计时。这是固定真实输入分布下的十进制局部微基准，不能据此
宣称全量转换或 Traffic Runtime 的端到端加速。完成后清除 `LUST_DECIMAL_BENCH`，
避免一并运行按需测试时进入 release 专用测量。

### 转换配置

```toml
source_dir = "E:/data/LuSTScenario"
output_dir = "E:/data/laneflow-lust-out"
# 默认 diagnostic 生成全网诊断清单。生成可执行路网与路线目录时启用下一行。
# delivery = "executable"
# 规范折线默认使用 2° 方向档。需要 5° 时显式启用下一行。
# direction_profile = "5deg"
# 来源形状缺省按原规则恢复。原失败边没有合格候选时，可显式启用下一行。
# source_shape_recovery = "50cm"
# 含来源让行的可执行转换须显式选定间隙接受参数，没有缺省值。
# gap_acceptance = "urban-conservative-v1"
# converter_commit 可省略：记录值锚定 converter 源码 checkout 的实时 HEAD；
# 显式给出（或设环境变量 LANEFLOW_CONVERTER_COMMIT）时仅作一致性校验，
# 与 HEAD 不符即 fail-closed（防笔误/陈旧 SHA 混入 provenance）。
# 发布后填入 Release asset URL（正本仍是 size + SHA-256）：
# source_bundle_url = "https://github.com/illusion-tech/laneflow/releases/download/.../lust-source.tar"
# static_bundle_url = "https://github.com/illusion-tech/laneflow/releases/download/.../lust-static.tar"
```

`direction_profile` 接受 `"2deg"` 和 `"5deg"`。方向档应用于整个修订，含相邻规范弦和
前后继车道的接缝。两档都要求规范弦严格长于 100 mm，实际到达站位误差至多 50 mm。
诊断清单列出两档共同的初次发射失败项，可执行转换随后按所选方向档恢复并验证完整分量。
逐车验收相同档位时使用 `audit-routes --source-dir <路径> --direction-profile 5deg`。

`source_shape_recovery` 接受 `"strict"`（默认）和 `"50cm"`，与方向档独立。
可选档对普通外边和路口内边的新增候选分别核对送编及 LFCA 读回的连续来源偏差，
上界为 500 mm。固定焊点与方向，真实到达位置仍限 50 mm。
相邻路幅或路口交会缺少可核对的证据时，整组拒绝该赋值。
逐车验收时用 `--source-shape-recovery 50cm` 选择相同规则。

`gap_acceptance` 只接受 `"urban-conservative-v1"`，即[路权策略][right-of-way-policy]第 7 节登记的
同名参数。未选定时，含来源让行义务的可执行转换拒绝。选定后，转换报告的 `gapAcceptance` 给出
参数的名称和版本；在路口内等候的机动，其重新生成的连接记录以 `interiorGate` 给出内部机动门和
来源等候点各自到路口入口的距离；取不到内部机动门、改在停止线等候的机动，其记录带有
`stopLineWait`，给出来源等候点到路口入口的距离；入口车道的停止线为避开接触而后移的机动，其记录以
`stopLineSetbackMm` 给出后移的距离，规则见[设计][lust-source-yield]；经证明不接触而移除的让行列在
`removedSourceYields`，`separatedOverMm` 是证明所覆盖的两侧全长。始终由红灯隔开、改编为占用互斥的让行列在
`signalOrderedYields`。来源为保护绿、因所让的机动在这个相位仍可能驶入或通过而编为许可的相位列在
`yieldingGreens`，每项给出相位和在这个相位须让的机动。

## 许可边界

上游 LuST MIT + OSM 派生 ODbL 1.0。Release 制品与 NOTICE 要求见 `real-road-workloads.md` §8。
converter 自带 `licenses/NOTICE` 与 `licenses/ODbL-1.0.txt`；upstream `LICENSE.md` 从 pinned source 复制。

[real-road-workloads]: ../../docs/design/real-road-workloads.md
[lust-source-yield]: ../../docs/design/real-road-workloads.md#lust-source-yield
[lust-signal-yield]: ../../docs/design/real-road-workloads.md#lust-signal-yield
[right-of-way-policy]: ../../docs/design/traffic-runtime-right-of-way-policy.md
[lust-vehicle-geometry]: ../../docs/design/lust-passenger-vehicle-geometry.md
[lust-population-v2-readme]: https://github.com/illusion-tech/laneflow/blob/e267d4c9eead22d14f7111555a70c70637cd9f04/research/issue-1053-lust-population-v2/README.md
