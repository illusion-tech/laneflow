+++
schema_version = 1
id = "design-real-road-workloads"
kind = "design"
status = "accepted"
revised_date = "2026-12-04"
summary = "定义 LuST 真实路网工作负载与验收范围。"
scope = "LuST Scenario v2.0 的可复现获取、LaneFlow 静态转换、一万 真实路网性能补充 workload 与需求代表性 observation"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/1051", "https://github.com/illusion-tech/laneflow/issues/1652", "https://github.com/illusion-tech/laneflow/issues/1655", "https://github.com/illusion-tech/laneflow/issues/1658", "https://github.com/illusion-tech/laneflow/issues/1665", "https://github.com/illusion-tech/laneflow/issues/1668", "https://github.com/illusion-tech/laneflow/issues/224", "https://github.com/illusion-tech/laneflow/issues/253", "https://github.com/illusion-tech/laneflow/issues/790", "https://github.com/illusion-tech/laneflow/issues/806"]
related = ["design-core-runtime-performance-baseline", "design-lust-passenger-vehicle-geometry", "design-spatial-geometry", "governance-dependency-security"]
+++

# 真实路网 Workload

<a id="applicability"></a>
## 适用边界与依据

本文冻结 v2 来源人口和 v3 到达位置、路线与工作负载契约；验收范围见 §3.6。

关联文档：

- [`core-runtime-performance-baseline.md`][performance-baseline]
- [`spatial-geometry.md`][spatial-geometry]
- [`../governance/dependency-security.md`][dependency-security]
- [#224 当前 G1 纠偏冻结判断][issue-224-g1]

## 1. 目的、状态与声明边界

本文是 LaneFlow 真实路网 workload 的长期设计事实来源。首个来源固定为 LuST
Scenario v2.0，并拆成两个不能互相冒充的稳定 workload：

- `LF-REAL-LUST-TOPO-v3`：真实静态拓扑、Signals、lane/connection 密度和
  demand-derived 长路线条件分布下的一万 active 性能补充。
- `LF-REAL-LUST-DEMAND-v3`：固定 DUE 样本的 departure schedule、route 和自然
  lifecycle observation。

两个 workload 都是道路机动车特化，统一声明
`execution_domain=road_motor_vehicle`。可运行世界是 `TrafficWorld`（见 §3.6）。LuST 五轴验收已移至 v0.11（#1269），
本文工作负载尚未在 `TrafficWorld` 上执行。以下计数约定沿用立项时的口径：#291 G1 与性能基线状态原子化更新前，本文
继续使用 #215 Accepted 的 current 五项计数字段；无下标的 `N_individual`、
`N_traffic_active`、`N_intent`、`N_presented` 与 `N_aggregate` 都是道路机动车
计数，不能将结果解释为非机动车、行人或轨道交通能力。六项分执行域字段只属于
#291 已接受目标态契约；在目标态实现与性能基准迁移完成前，不能改写本 current
Accepted 工作负载。

旧的 `LF-REAL-LUST-v1` 在任何 artifact 或 benchmark result 产生前退役。不得用
旧 ID 生成新结果，也不得把两个新 workload 的结果合并回旧 ID。

#253 已交付来源转换器与确定性诊断清单。#790 负责全城静态机动几何，
#1652 已裁定历史车道布局偏移的支撑与跨越规则（§3.1），现行生产制品可在保留两个原机动的同一修订中执行这段横移。
#1665 按[乘用车型工程几何][lust-vehicle-geometry]编制具名车型材料。#806 在同一受检修订
验收固定一万条行程，#252 整合并发布城市制品。TOPO 与 DEMAND 的执行证据分别由
#254、#255 承担（见 §10）。在这些实现和证据完成前：

- `LF-SYNTH-v2` 继续是一万/十万唯一 canonical product Gate baseline；
- TOPO 只能形成真实拓扑压力的补充结果，不能单独形成 Product Pass；
- DEMAND 全部结果都是 observation，不适用 #215 的 performance budget；
- 不得宣称真实城市 workload SLA、LuST travel-time fidelity、真实停车代表性或中国
  交通代表性。

v0.8 Signalized Corridor 的 50–200 车辆 native reference 场景仍由
[`example-scenarios.md`][example-scenarios] 和
[`signalized-corridor-population.md`][corridor-population] 管理。它
验证信号、人口与回流闭环，不承担本文一万真实路网
workload 的规模或代表性职责。

## 2. 来源选择

### 2.1 候选结论

候选评估以可公开再获取、许可和署名可执行、lane-level 数据、一万/十万规模适配、
Signals/route 完整度及长期可复现性为主要条件：

| 候选                                       | G1 记录的许可/数据边界                  | 结论                                                              |
| ------------------------------------------ | --------------------------------------- | ----------------------------------------------------------------- |
| LuST Scenario v2.0                         | LuST MIT；底层 OSM 派生数据 ODbL 1.0    | 选择为首个一万来源；使用固定 commit 和消费子集                    |
| BeST Berlin                                | CC BY 4.0；约 800 km²、71,651 edges     | 十万首选候选，由下游 G 独立 G1，不在当前 ID 中预留                |
| Alicante–Murcia                            | MIT；高速 corridor                      | 可作吞吐专项，但缺少当前需要的信号和停车语义                      |
| InTAS / MoST / TuST                        | GPLv3 场景数据叠加 OSM 派生义务         | 当前工程分发边界不采用；MoST 规模也不匹配一万目标                 |
| TAPAS Cologne / Bologna                    | 分别为 CC-NC / 未找到可执行的明确许可   | 排除                                                              |
| nuScenes、nuPlan、Argoverse 2 等 HD 地图集 | NC 或 research-gated                    | 排除                                                              |
| MATSim open scenarios                      | link-level，且来源/标注不能闭合 lane 级 | 排除                                                              |
| 中国城市公开/商业地图与路口数据            | lane 级开放来源不足或存储/派生受限      | 不进入当前真实路网计划；由手工 authoring 样本独立覆盖中国特色语义 |

上表是 #224 G1 的工程适用性结论，不是针对任一司法辖区的法律意见。

### 2.2 固定来源

唯一允许的 LuST v1 source revision 为：

```text
repository = https://github.com/lcodeca/LuSTScenario
tag        = v2.0
commit     = c4bd5bd3751d426d42a9a1749c815e47ea188549
```

tag 只用于人类识别，commit SHA 才是 revision authority。获取工具必须请求精确
commit，不得解析默认分支、浮动 tag 或 latest release。

固定消费输入及已复核 digest 为：

| 文件                                        |      bytes | SHA-256                                                            |
| ------------------------------------------- | ---------: | ------------------------------------------------------------------ |
| `scenario/lust.net.xml`                     | 10,940,662 | `6f5d76223cf14b797ae6267f13b23eb6c872d76adec1fb22a8569a806dc09341` |
| `scenario/lust.poly.xml`                    |  2,743,451 | `abb519b3e12e0392111e9d0c3517e8f54ec424dedbb54dd9ceaf31a9eb3fcc8e` |
| `scenario/tll.static.xml`                   |     83,530 | `893f4e0e9ffb8e8eed67caeafada8fec958fb92f437aa41f69783c059c474102` |
| `scenario/vtypes.add.xml`                   |      1,707 | `8bfa1f4f2c51f4f15066e5d799027572f3482aaaa67fb37ee10a75cecf42ee92` |
| `scenario/DUERoutes/local.static.0.rou.xml` | 41,634,764 | `08a76518941bcb56ee42a50e34a360efade103a21a6ea3d7d19f5a66765e6503` |
| `scenario/DUERoutes/local.static.1.rou.xml` | 42,862,343 | `1e657f82da83d43869d9bf91d7f20c997bc9b2d031cd4f08ccdc3ccd84836ccf` |
| `scenario/DUERoutes/local.static.2.rou.xml` | 44,934,267 | `bdd93df275c624f44db4d3bbdc659cd91f237a5951b1d09fa0be105264ecdd35` |
| upstream `LICENSE.md`                       |      1,134 | `9a16c8681095f730e72ad6efe2b56c30a924552d4b6b6326868309749d64837b` |

`buslines.rou.xml`、DUA routes、公交、检测器和其他 upstream tree 内容不进入 v1。
converter 不能因缺少某个固定文件而从完整 tree 中寻找替代输入。

#### 2.2.1 诊断实验记录：junction -1000 内车道修源实证（#253，已回退）

基线保持 v2.0 @ `c4bd5bd3751d426d42a9a1749c815e47ea188549` 原样，
`scenario/lust.net.xml` 的 SHA-256 复核验讫，精确等于上表 pinned digest
`6f5d76223cf14b797ae6267f13b23eb6c872d76adec1fb22a8569a806dc09341`
（补丁已回退，源数据无任何本地改动）。本节保留「逐点修源数据」路线的
诊断实验记录——该路线已实证证伪，详见全网普查（§2.2.1 末）与 #253。

实验（2026-06 执行、同月回退）：为通过 Balanced2Deg 全角 2° + 0.1 m
退化段下限的 compiler 验收（#253 G1 修订），曾对 junction `-1000` 两条
内车道试打 shape 补丁（端点保持与相邻 external lane 精确对齐，maneuver
边界位置容差 5 mm 不受影响）：

| lane         | 原始 shape / length                                                        | 实验 shape / length（已回退）                                                                                                                                                                                                                                                                                                                               |
| ------------ | -------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `:-1000_2_0` | `7325.49,7162.74 7324.51,7165.20 7323.36,7166.12` / 4.11 m                 | `7325.49,7162.74 7325.35,7163.37 7325.15,7163.97 7324.89,7164.56 7324.58,7165.12 7324.21,7165.65 7323.80,7166.14 7323.34,7166.59 7322.84,7166.99 7322.30,7167.34 7321.73,7167.64 7321.14,7167.88 7320.52,7168.07 7319.89,7168.19 7319.26,7168.26 7318.61,7168.26 7317.98,7168.20 7317.23,7168.09 7316.48,7167.99 7315.74,7167.88 7314.99,7167.78` / 13.28 m |
| `:-1000_7_0` | `7323.36,7166.12 7322.44,7166.86 7319.26,7167.72 7314.99,7167.78` / 8.75 m | `7323.36,7166.12 7321.40,7166.86 7319.30,7167.42 7314.99,7167.78` / 8.59 m                                                                                                                                                                                                                                                                                  |

实验结论一（可修通的情形存在）：SUMO 自动生成的 `:-1000_2_0`（4.11 m
承载约 85° 转向）与 `:-1000_7_0`（23.7° 软折压在 1.18 m 弦上）在 f32
量化 + 2° weld + 0.105 m 发射弦长下限的预算下原样不可发射。`:-1000_2_0`
重设计为 r≈6.7 m 圆弧 + 3 m 收束直线（起点随 fan-out 钳制共识方向、
终点对齐 `-32592#0` 首弦），量化后单片最大转角 1.53°，**实测通过
compiler 验收**；`:-1000_7_0` 平滑为 159°/165°/175° 三折线。

实验结论二（同路口的反面证据）：`:-1000_3_0`、`:-1000_5_0` 同属 SUMO
自动生成产物，端点由 5 mm 边界容差固定，可达路径被路口边界与其余内
车道夹限，闭合几何的曲率半径上限分别为 3.404 m 与 3.06 m（对应弦长
下限处单片几何转角 1.77° / 1.97°，预检门限 1.9° 之上），shape 重设计
无法使其达标；如需修复须扩大路口口袋（移动 `-32592#0` 起点或路口
角点），属于超出内车道 shape 范围的源几何修改。

固定源有 24,575 条车道，按规则 `stub-weld/g1-six-cond@2` 焊接 80 条短连接后，
原发射策略在 24,495 条保留车道中生成 16,265 条真实程序。8,230 条失败，
其中 7,533 条内部车道、697 条外部车道，涉及 1,854 个路口。此普查记录原发射器的
失败范围；启用 §3.2 的恢复时继续沿用该分母。早期的 9,735 条使用改进前的口径。
全量清单由转换器诊断模式生成（验收以固定 SHA-256 摘要锁定；#1386 前入库的正本见该单退役
提交的 `tools/laneflow-lust-converter/evidence/lust-infeasible-survey.md`，
运行产物落 `target/`）。

已复核的 source health anchors 为：

- 5,779 个 external edges、8,622 条 external lanes、30,051 条 connections；
- network `<location>` 精确为
  `netOffset="-285448.66,-5492398.13"`、`convBoundary="0.00,0.00,13613.76,11455.04"`；
- external lane 的 `length`、`speed`、`shape` 均完整；
- network 与 `tll.static.xml` 各有 201 个 controller，ID 集合精确相等；
- 1,298 个 static phases，零时长 phase 为 0；
- 三个 DUE static 文件共 215,526 个 vehicles/routes 和 8,771,017 个 edge
  references，引用 5,777 个 external edge IDs，dangling reference 为 0；
- 14,170 个 polygons，其中 `parking` 为 175 个；
- 7 个 vehicle types，其中 6 个 passenger type、1 个 bus type。

任一 source bytes、计数或 closure 与上述事实不一致都属于 source mismatch，必须
fail closed 回到 #224 G1。

## 3. 共享静态转换

### 3.1 Lane graph、ID 与 route

- 每个 SUMO external `<lane>` 与 junction internal / `via` `<lane>` 都映射为一个
  LaneFlow `LaneEdge`；`length` 和 `speedLimit` 分别取 lane 的 `length` 与
  `speed`，单位保持 m 和 m/s。不得丢弃 internal lane 或把路口两侧 external lane
  直接连接。唯一例外是 #253 G1 最终确认（2026-09-30，issuecomment-5902944418）
  的点状 stub 删焊：pinned 基线内经
  `tools/laneflow-lust-converter/src/convert/approved_stub_weld.json` 生产批准
  集合（net digest + 84 身份三元组，含 4 个 rejected-shared-entry；处置由
  动态复核裁定）
  确认的单段 stub（完整展开后恰一条、端点距 < 0.5 m 的点状边），在位移
  ≤ 0.5 m、形状局部性 ≤ 0.05 m、via/from 引用各唯一、共享入口关联穿越重验
  通过时可移除并把入口末点焊到出口首点（有界源几何归一化，实测 80 条）；
  不满足任一条件的对象拒绝处置、保留原始连接走正常穿越并记录诊断（实测
  4 条），集外对象不得仅凭端点距套用。
- 只有拥有至少一条 normalized external-entry → external-exit traversal 的 SUMO
  road junction 才映射为 current Traffic v0.10 `Junction`。该 identity/owner shape
  由 v0.8 引入并被 v0.9 继承；owner 由 external from-edge 的 `to`、external
  to-edge 的 `from`、`junction@intLanes` 显式 membership 与完整 connection chain
  共同确定；四者不能唯一闭合时 fail closed。
- `type="internal"` helper node、dead-end node，以及 normalization 后没有合法
  traversal 的 source junction 不生成 LaneFlow `Junction`。helper/internal node
  只通过上述显式 topology membership 折叠进所属 traversal，不允许用 `:j` 等 ID
  substring 推断 owner。最终每个 emitted Junction 至少一个 Movement，每个
  Movement 至少一个 ManeuverPath。
- 同一 emitted Junction 内按 `(from road edge ID, to road edge ID)` 冻结道路级
  转向意图并映射为 `Movement`；相同意图的多条 lane-level traversal 仍是不同
  `ManeuverPath`。
- 每条 external-lane connection 从 entry external lane 开始，按 SUMO `via` 和
  internal connection 链顺序遍历零到多条 internal lane，最后到达 exit external
  lane；该完整序列映射为
  `ManeuverPath(entryEdgeId, ordered internalEdgeIds, exitEdgeId)`。空 `via` 只在
  source 确实没有 internal lane 时允许。
- LFRE 发射时，仅从归一化后 `internalEdgeIds` 为空的合法路径派生 entry → exit
  后继，按稳定边键排序并去重。接触内边的转换继续只由路径声明；不得为了补后继
  删除内边、改变归一化结果或调整几何。无内边路径自身以及关联的控制器、相位、
  机动门和停止线全部保留，符合道路编辑前端 §9.3.1 的普通段间连接要求。
- source connection 与 `via` chain normalization 使用
  `(junction ID, from road edge ID, to road edge ID, from lane index, to lane index,
  ordered internal lane IDs)` 的稳定顺序。unknown/dangling `via`、cycle、跨
  Junction owner、非连通 sequence 或重复 traversal signature 都是 fatal error。
- 所有 external ID 使用 `sumo:` namespace，不能按 ID 首字符选择性加前缀。

<a id="lust-route-handoffs"></a>
#### 3.1.1 在道路级需求中登记动态换道

LuST 需求指定有序的 SUMO 道路，车辆可能从一条车道驶入该道路，又从另一条车道驶出。
转换器代表宿主按车型选择道路内的走法，保留每次道路出现。跨道路时，只能选择源
`connection` 归一化得到、连接本次道路与下一次道路的完整机动。路口内的每次边出现
和出口边都写入路线。每次路口穿越在登记时须唯一匹配该机动，未知边、缺段、重叠或
多义匹配均拒绝。这沿用[宿主静态选路][host-route-steps]与[路线登记][route-registration]。

**编制换道材料。** 将同一条有向外部道路上几何可共同表达的并行车道编入一个走廊。
保留原车道身份和行驶方向，按转换后中心线在走廊横轴上的实际位置排列区段成员。
SUMO 的 0 号车道在源行驶方向最右侧。§3.2 将东、北分别映到 +X、+Z。沿 +X
行驶时，编译器的结构左向是 −Z，而源道路向北的一侧是 +Z。转换器须把源左右许可先
还原为有向车道对，再由实际成员顺序确定规则方向。用源下标直接指定结构左右会镜像车道。
用各车道中心线、长度、宽度与路口出入端核对编译后的几何和站位。固定来源缺少车道宽度时
沿用转换器的 3.2 m 默认值，仍须用相邻中心线核验。保留 §3.2
的精度与连续性要求。在成员出现、结束或几何无法覆盖的地方划清可用范围，禁止跨越
设施带、不同道路、反向成员或跳过中间车道。[SUMO 车道编号][sumo-lanes] · [横断面设计][handoff-targets]

LuST v2.0 上游使用 SUMO 0.26 测试。该版本默认车道宽 3.20 m，铺设中心线时在
相邻车道的两个半宽之和外再加 0.10 m。固定源中，两条中心线各由两个点描述的
689 对相邻外部车道，按第一条车道单位法向测得的两端平均间距中位数为 3.3003 m。
该偏移解释来源坐标。车道之间的路面和可跨越区间按[历史布局偏移的编制约定][lust-lateral-support]取证。
[LuST v2.0 发布说明][lust-v2-release] · [SUMO 0.26 宽度与偏移][sumo-026-width] · [中心线铺设][sumo-026-layout]

固定来源的外部车道没有显式的 `changeLeft` 或 `changeRight`。v0.11 工作负载把
**同道路、同向、物理相邻的可行驶机动车道**作为派生许可的候选。只在有完整站位与路面
覆盖、已证明几何对应、该方向符合来源限制的区间生成具名跨越规则。按车型分别核对两边
的准入。显式禁跨优先，方向或类别限制无法忠实表达时，该处保留缺口。每条规则可通过
现有来源记录和局部键追溯到固定修订、原始道路与两侧车道，并可核对方向、站位及派生依据。
该许可表达工作负载的编制选择。源路口连接、路面标线实测和派生规则的出处分别保留。

**沿固定行程展开。** 枚举起始道路上允许该车型使用的所有外部车道。在同一受检修订上，
沿道路的普通后继与完整机动取自 `route_steps`。横移取自 `handoff_targets`；
对每个目标只采用 `allowed_stations_mm()` 返回的允许段。将当前源边与目标边相邻写入
路线，并在源出现下标登记选中的毫米站位闭区间。只有结构邻接或共同站位时不得生成换道。
同一道路内可连续横移，但须存在按行驶方向依次可达的交接站位。允许区间可重叠，
不能靠倒退来完成后一次换道；后一段的可达范围受前一段到达位置约束。因此搜索保留
道路出现下标、当前边和可达站位，回到同名道路时重新处理。进入下一条道路必须兑现
一条完整的源机动，不能沿其他道路绕开 DUE 要求。完整路线须在末条道路上为本车目标
编制的外部边出口结束，且末边无停止线。搜索可沿普通后继或合法窗口到达该边；
每次末道路横移及其余程均须能沿行驶方向到达本车目标。终点的派生与切边见 §3.1.2。

在完整解中优先选横移次数最少者，再按外部车道下标出现序列的字典序取舍。同一次道路
出现中连续经过同一源车道的多个片段，仅计一次车道下标。这使零换道
路线沿用原选择。仍相同时依次比较完整边稳定标识序列，以及按源出现下标排列的窗口
序列（依次比较边界所有者种类、所有者、左右成员与低、高站位）。使用数值或稳定标识
字节序，结果与来源声明、散列表遍历顺序无关。对给定道路序列与车型，分别报告已穷尽
合法转移仍无路可达、站位或许可资料不足、输入或机动无效。正式转换保留失败
车辆和道路出现位置，依 §4 处理入选人口。

**目录与读回。** 含到达位置的工作负载路线目录采用 `format_version = "0.3"`。
其配对 `network.lfca` 由 §3.6 的 manifest 确认。每条路线保留有序 `edge_ids`，
新增按源出现下标严格递增的 `handoffs`，零换道时为空数组。每个窗口取
`StableRouteHandoffWindow` 的 `source_index`、`owner_kind`、`owner`、
`left_member`、`right_member` 与 `stations_mm`。每个稳定标识按其原始 16 字节顺序
写为 32 个小写十六进制字符。`source_index` 从零计数，指向相邻源、目标两边的第一项。
`owner_kind` 取 1 表示走廊，取 2 表示区段。结构左右依走廊参考方向，站位为有序的
非负整毫米闭区间。读取方先核实目录版本，再在
配对修订解析边与成员，核对终点、物理边界、允许站位和出现位置后通过 `register_route`
登记。修订不符、未知成员、重复或越界下标和失效窗口都拒绝整条路线。
目录仅当完整边序列与全部窗口都相等时复用；每条人口记录仍持有原 rank、车型和
路线引用。应先编译并读取真实 LFCA，再求路线；诊断模式可继续独立验证人口和来源。

**车辆执行。** 工作负载宿主读取已提交的车辆进度、车型和下一处登记窗口，在车辆仍可
完成横移的位置提出 `RouteHandoffRequest`。Runtime 核验车辆几何、可用路面与当拍
交通约束。准入后用正常步进推进前保险杠交接和车尾清空。申请未获准时保留原车道；
仍有可用行程可在后续步进重新申请，耗尽窗口则记录车辆和路线出现位置。

**验收。** 单车从 A 经 B 到 C，只能由 B 的 0 号车道驶入、由 1 号车道驶出。允许区间
存在时，验证目录写出/读回、路线登记，并分别在区间内两个不同进度申请，核验实际交接
与抵达。撤去许可、在目标车道禁止该车型、把两次交接站位次序倒置时，分别验证相应
原因。另保留可直行的对照、
重复道路、同边序列不同窗口和完整机动。城市人口逐条统计静态展开及注册，车辆运行
另取执行证据；分类诊断和小路网抵达不能代替 §4 的完整入选人口验收。

<a id="lust-lateral-support"></a>
##### 历史布局偏移的编制约定

固定修订中，同一条有向道路的相邻机动车道可以在两个标称路幅之间留出约 0.10 m。
本工作负载采用以下路面假设：在能够证明两侧中心线与同一横截面对应、两条标称路幅之间
只有 SUMO 0.26 铺设偏移的区间，将间隔作为连续的车轮支撑。原始中心线、3.20 m 默认宽
（有显式宽度时取来源值）、两侧外缘及路口机动各自保留。该假设的出处是工作负载，
路面标线、路肩或隔离设施有独立来源时须按其实际含义处理。[历史铺设算法][sumo-026-layout]

- **几何与站位。** 用参考线截面上的有向法向与两侧原线相交，证明整个候选区间内均有唯一、
  严格单调的车道进度。以两条中心线和各自半宽确定间隔两侧。直段按两侧半宽之和加
  0.10 m 重建相邻中心线，核对全段及首末点在现行 5 mm 位置容差内。曲段还须证明
  截面法向、两侧偏移原线及站位误差在整个区间内有界。
  编制后逐段核对有界误差的中心线、原始端点、普通后继及完整机动的出入切向。来源折点、
  两侧车道起止、路口修复影响范围及规则变化处划分区间；声明长度、原始弦长和规范进度分别换算。
  裁剪后须在同一份 LFCA 中证明与保留的前后段连续。没有共同站位、间隔重叠或误差跨出既有
  几何预算的部分，保留各车道及其原机动，停止生成该处的横移窗口。
- **车轮支撑与跨越。** 车轮可以使用两侧标称路幅及其间经过证明的支撑范围。将间隔中线
  作为两个有序车道之间的逻辑边界，前保险杠中点经过中线时交接。车辆占用覆盖两侧及其间
  的扫过范围，车尾完全进入目标标称路幅才可释放源侧保护。间隔没有行驶边、发车点或独立
  路线出现。只有两侧均准入该车型、该方向满足 §3.1.1 的来源约束时，才在已证范围内产生
  具名跨越规则。单向禁跨仍允许车轮支撑；有实体隔离或缺少支撑证据时不授予交接。
- **身份与交付。** 每段可追溯到固定源修订、原始有向道路、按横断面排序的两条车道、
  来源站位与规范站位、支撑假设及方向依据。同一受检修订同时发布实际路幅、支撑和规则。
  路线端只消费 `handoff_targets` 返回的允许毫米区间，沿用 `routes.toml` 0.3 的有序成员身份。
  需要横移且没有可登记完整解的入选 DUE 行程，按 §9 拒绝可执行交付并报告车辆和道路出现。

**共享合同的缺口。** LFRE 8 以相邻成员半宽之和推导中心距。两个 3.20 m 车道直接共边
时中心距为 3.20 m。全部加宽到 3.30 m 会把两侧外缘各外移 50 mm。插入 0.10 m 的设施带
可以保留中心距，但设施带不提供车轮支撑，两侧也不再构成 `handoff_targets` 的相邻车道。
三车道直段对照把中间车道加宽到 3.40 m，能同时保持三个中心和两条外缘，却把两条间隔
都写成了中间车道的路幅。LFRE 9 的目标合同独立声明间隔宽度及具名支撑区间。LFCA 9 将其与
标称车道路幅和既有定向规则配对读回，供四轮支撑、前杠交接和车尾释放使用。格式布局、
修订绑定及固定片段的实现验收见[相邻车道间隔][lane-gap-support]。

**固定源的验收边界。** 全网 2,843 对相邻外部车道中，128 对按 3.30 m 平移后通过现行
直线、长度及端点位置判定。把真实机动提供的首末切向一并代入，同一全长直线判定通过 0 对。
`--30528#28` 的 0/1、1/2 两对都属于这 128 对。1 号车道进入 `:-27500_1_1` 时，
原直线与钳制末切向相差约 1.425°。`--31056#2` 的中心线平移残差约 0.47 mm，
但声明长度与弦长相差 5.132 mm，已超出现行 5 mm 条件。其下游 `--31056#1` 的
0/1 号车道各有三个点，折角约 5.60° 和 5.56°；两个折点沿第一条车道入段切向
错开约 162 mm。首末中心距接近 3.30 m 不足以认定弯中存在完整的共同站位。
[直段与原始车道][lust-lateral-straight] · [折点与长度反例][lust-lateral-bend] · [源机动][lust-lateral-connections]

在 #1652 的旧格式对照中，截取经过 `--30528#28_1` 的两次完整直行机动，LFCA 保留五条边的连续
接点，测试车辆能从 `--30528#29_1` 驶至 `--30528#27_1`。单独截取中间道路原始直弦的
5–46 m 时，三个 3.20 m 来源路幅均无横移目标。在上述 3.40 m 中间路幅对照中，读回的
物理共域长 41 m，原坐标下双向允许区间均为局部 2–40,998 mm；显式禁跨可撤销其中一个
方向。使用夹具 `passenger1`，以 16 ms 步长、3 m/s 申请 25 m 后轴行程时，旧版能在原坐标
定位前杠交接，但两向的速度计划都在累计行程求界时用尽 4,096 项预算，未取得预约。

原点位置和直弦朝向都会影响编译后曲面的误差界。旧版对两个世界坐标端点分别求界后相减，
在原坐标的斜向片段上反复细分。现行算法用中点速度及其泰勒余项约束分段水平位移。
保留同一 3.40 m 路幅、3,000 mm 净空分段上限与 5 mm 行程容差后，原坐标、仅平移、
仅旋转及平移并旋转四组均能在标准预算内完成双向速度计划。#806 复验这一片段时可保留
源坐标。两向工作数、旧版耗尽的位置和同制品对照见[行程预算调查][lust-travel-budget]。

固定源的生产转换在 5–46 m 保留三条 3.20 m 车道及两个 0.10 m 具名支撑间隔。两段独立端部接回原线，两个原机动与中段共用同一制品。原坐标、相同步长、速度和 4,096 项预算下，两个方向均可获得预约、交接、清尾并到站。车尾进入间隔时的双侧占用可从 LFRS 8 冷恢复，下一拍及最终状态均与连续运行一致。全城几何与一万人口验收由 §3.6、§4 跟踪。固定输入、几何预算与复验入口见[设计任务][lust-lateral-issue]。

<a id="lust-arrival-cuts"></a>
#### 3.1.2 在受控路口之前结束行程

**来源坐标。** 固定人口的 `arrivalPos="random"` 只给出取样规则。SUMO 0.26 用末道路
0 号车道的声明长度确定取样范围，车辆用自己在末车道上的纵向进度与该位置比较。
LuST 工作负载按车辆原始 ID 独立派生一个可重建的位置。固定源的 `arrivalLane` 省略，
因此保留所有准入车道作候选；同一车辆在各候选上使用同一个来源距离。其他到达属性
取值、缺失的随机位置或无法唯一识别的 0 号车道在这份固定人口上均报来源不符。
[SUMO 取样][sumo-026-arrival] · [车辆到达判断][sumo-026-arrived]

令 `L` 为 0 号车道声明长度的正整数毫米，按精确十进制乘 1000，范围须能表示为
`u32`。使用 §4.1 的 XXH3-64、零 seed 和默认 secret，独立用途前缀末尾是一个零字节。
下式均取非负整数，乘积以足够宽的整数计算，位置 `p` 自道路行驶起点量起。

```text
u = XXH3_64bits_withSeed(UTF-8("LF-REAL-LUST-ARRIVAL-v1\0") || UTF-8(vehicle ID), 0)
n = u >> 11
K = floor(L / 202)
j = floor(n * K / 2^53)
p = floor((2*j + 1) * L / (2*K))
```

将长度均分成 `K` 格，在抽中的格取中点并向下取整毫米。`K = 0` 时没有可取的内点。
规范折线的每段须长于 100 毫米，202 毫米的一格给两端各留下至少 101 毫米的来源距离。
同一格允许多个车辆共用切点。此离散化是工作负载的取样选择，改变它须换派生标识。
10,000 条固定行程涉及 2,501 条末道路、9,947 个不同的（道路、位置）对。若直接取
`floor(n L / 2^53)`，53 条道路出现 67 个不超过 100 毫米的间隔（含路端）。
按上式取点后最小来源间隔为 101 毫米，与直接取整毫米的最大差为 101 毫米。
这些数是来源坐标上的观测。入选第 9 号记录 `h18980c1:1` 的末道路
`--31496#1` 声明长 472,430 毫米，取点在 334,924 毫米。各候选车道仍须逐一通过实际几何编译。固定向量为
`1` → `c126a43e916a1b0b`、`veh_000001` → `6254e021593dbce0`、
`车辆-1` → `1e1b839f8d3fec33`。当 `L = 20000` 时依次得到 15050、7777、2323 毫米。

**来源到切边。** 对准入车道，以它自己的声明长度和原始折线弧长将 `p` 映到源形状，
再用该车道的单调位置对应关系定位到受检编制车道的走廊站位。SUMO 的几何位置同样
按本车道的形状长度与声明长度之比换算。映射须标明来源车道、位置、最终切点，以及
修复或量化使用的误差界。只接受能唯一定位并通过编译的内点；路口焊接、曲线重拟合、
相邻车道的长度差、越界或误差横跨两个候选位置时不能以比例猜测结果。原始中心线与
编制中心线重合的直段可直接核验。未证车道不能作为终点，其他可证车道仍参与搜索。
若没有可登记路线，应区分映射材料缺失与已穷尽合法路径。源车道分别切边，无需相邻车道在同一站位分段。
[SUMO 车道位置映射][sumo-026-lane-position] · [独立切边及切点归属][handoff-targets]

转换器按归一化弧长配对焊接前的来源折线与实际发射的车道中心线，检查两条折线全部折点
之间的行驶方向与最大位置偏差。相邻折点间的位置差是仿射函数，距离上界由区间端点给出。
此偏差、坐标量化误差和半毫米站位舍入误差之和须满足 `Balanced5Cm` 的位置误差目标。
共享走廊上的平行车道以各自中心线核对偏差，以共同参考线生成切点站位。

先固定 §4 的人口，再按（原车道、`p`）汇集所有已证的候选内点，按行驶方向排序，
相同锚点只切一次。每个以内部切点结束的片段使用局部键
`arrival.<源车道 ID 的 UTF-8 小写十六进制>.<p 的无前导零十进制>`。目录中的
`edge_ids` 给这个局部键加上 `sumo:` 前缀。链尾保留原车道键。
所有键须满足现有标识约束且唯一。每段继承原限速、车型准入和适用路面规则。
相邻片段以普通有向后继相连。原机动从进口车道的链尾驶出，进入出口车道的链首；
原停止线及机动门留在进口链尾。两个不同的锚点若无法同时编译，须报告受影响的车道、
位置及车辆，整次正式转换拒绝发布。不得为通过编译而移动位置、重抽或删除入选记录。

切点截面沿用有向归属规则。途经车辆在接缝处进入下游片段；终到车辆按路线 D2 在
上游片段的出口完成。沿每次 DUE 道路出现展开普通边链，发生换道时由同修订查各自
实际边对和站位窗口，在最终边序列上重新计算 `source_index`。路口机动、重复经过的
道路与沿途他车的切点均保留。只有完整边序列及全部窗口都相等的路线才可复用。
[路线完成与登记][route-registration]

**目录和验证。** `routes.toml` 0.3 的 `selection.arrival_derivation_id` 固定为
`LF-REAL-LUST-ARRIVAL-v1`。每条人口记录附 `arrival` 表，包含来源原文车道
`reference_lane_id`（末道路 0 号）、`lane_id`（实际终到车道），以及整数
`reference_length_mm` 和 `position_mm`。原有道路出现、车辆、rank 与来源序号保留。
生产转换用固定源核实道路、准入、原长度和位置映射；读回用车辆 ID 和记录长度复算
`position_mm`，由实际终到车道及位置还原局部键，在配对 LFCA 上核对它与最后一条边
相同，再核对无停止线、完整机动和窗口。遇到错误须指出人口记录并拒绝交付。

20 米受控进口的生产转换对照中，读回目录后，三辆车在同一修订上分别于 2,323、7,777、
15,050 毫米处完成。途经车辆沿普通边链行至原 20 米停止线，南向红灯最后一拍仍静止，
绿灯后经原机动抵达南向出口车道的切点。来源位置 5,778 与 5,981 毫米在另一份夹具上
映成不足 100 毫米的间隔，转换错误列出原车道、两个位置和两辆车。

固定人口中 `population_rank = 3317` 的车辆 `h27802c1:1` 的完整道路序列只有 `--32338`。取其原始道路与
DUE 记录单独编译，来源位置为 51,235 毫米。使用来源车型 `passenger1` 和 §3.4 的工程几何，
读回目录并登记后，车辆在编译片段的 51,236 毫米处完成。全城一万条路线的编制、读回和登记
仍由 #806 验收。[设计任务][lust-arrival-issue] · [生产实现][lust-arrival-implementation]

### 3.2 Spatial geometry

- external 与 internal lane 的 `shape` 都生成对应 LaneEdge 的 Spatial centerline；
- source shape 坐标、`netOffset` 与 `convBoundary` 的 lexical decimal 都按精确
  十进制有理数解析。对 source point `(sx, sy)`，先用
  `projected = (sx - netOffset.x, sy - netOffset.y)` 撤销 SUMO offset；canonical
  origin 固定为 projected `convBoundary` 的精确中点：
  `(292255.54, 5498125.65)`；随后必须计算
  `(x, z) = (projected.x - origin.x, projected.y - origin.y)`。完整三步公式精确化简为
  `(x, z) = (sx - 6806.88, sy - 5727.52)`；不得省略 origin subtraction，也不得改用
  geometry centroid、首点、bounding box of selected lanes 或实现自选 origin；
- canonical frame 为右手 Y-up，`x=easting`、`z=northing`，可用 elevation 写入
  `y`；二维 source 没有 elevation 时 `y=0`。SpatialPackage `frameId` 固定为
  `lust-v2.0-c4bd5bd3-convboundary-center`；
- midpoint 与 subtraction 全部在精确十进制有理数域完成，然后只进行一次
  IEEE-754 binary64 round-to-nearest, ties-to-even 转换；`-0.0` 规范化为 `0`，
  JSON number 使用能 round-trip 到相同 binary64 的最短十进制表示。重复转换必须
  byte-identical；
- Traffic edge length 与 Spatial quantized polyline arc length 必须通过现有
  binding validation；ManeuverPath 中每一对相邻 external/internal edge 也必须通过
  current Spatial endpoint 连续性验证。不能用丢弃 internal geometry 或放宽
  tolerance 规避验证。§3.1 的点状 stub 删焊是 G1 授权的有界源几何归一化
  （有独立门控与逐条记录），不属于本条的「丢弃 internal geometry」；焊接后
  入口末点与出口首点一致，连续性验证照常执行。

**原成功内部边的方向接缝。** 当两条车道各自能生成几何、同一机动却被编译器判为方向
不连续时，先保留共享端点和外部车道的完整程序。内部边可以在原末段曲线上增加采样点，
或以相邻外部规范弦为方向参考，调整靠近接缝的内部折线。原程序作为拒绝对照保留。
以相同的规范坐标和估计器分别比较候选、原成功折线及稠密原参考到来源的双向距离，
两个方向都须不劣于两份基准。另行记录绝对偏差并核对两端位置、最短弦、边内转角和接缝方向。

局部机动通过后，验收从接缝两边的全部使用方开始，沿缺少几何的边继续纳入其余机动、
停止线和完整信号控制器。只有整个分量使用同一组程序通过编译和 LFCA 后检，才计为分量恢复。
固定源的三个接缝均能只改内部边通过目标机动。扩大到所有使用方后仍缺几何程序。涉及外部
车道的后续方案还须在同一修订复核来源站位的单调映射与 5 cm 预算、到达切点、入口末段、
出口首段、停止线及动态换道窗口。移动共享端点须另行裁定。[固定来源接缝调查][lust-seam-study]

**固定端点平面短边的来源拟合下界。** 对端点固定、使用来源平面和入口钳制方向的规范折线，
可先判断它能否贴近来源弯道。取两个规范 `f32` 端点的连线为纵轴，间距为 $D$，来源折点
到该直线的最大垂距为 $H$。发射器要求每弦超过 100 mm，相邻弦转角至多 1.95°。复核时把
最短弦放宽到 $l=99.9$ mm，把最大转角放宽到 $a=2°$，并给横向距离再留 1 mm 数值余量。

取 $R=l/(2\tan(a/2))$。在每个折点插入半径 $R$ 的相切圆弧，每侧占用的弦长至多
$l/2$，相邻倒圆能同时放下，折线与倒圆曲线的距离至多 $e=R(1/\cos(a/2)-1)$。
把来源的横向范围向两侧各扩张，扩张量取折线到来源的拟合上限、$e$ 和 1 mm 之和。若此带宽小于
$R\cos\alpha$（$\alpha<90°$ 为入口钳制方向相对纵轴的夹角加上允许的端弦偏角），
倒圆曲线始终沿纵轴向前。否则，在来源平面内，从入口或最近的平行纵轴切向转到首次
垂直纵轴切向，曲率至多 $1/R$，这段至少要走出 $R\cos\alpha$ 的横向距离。

当 $D<2R$ 时，在倒圆曲线横向最远处，切线与纵轴平行。设纵向坐标为 $x$、切向角为
$\theta$，则 $|d\sin\theta/dx|\le 1/R$。向纵向较近的端点积分，横向高度至多
$S=R-\sqrt{R^2-(D/2)^2}$。若正向拟合合格，来源到原规范折线的反向距离下界取
$H-S-e$ 再扣除 1 mm。只有下界严格超过该边稠密参考的反向拟合上限时才能排除候选。
这个判据允许边内转向变号，前述条件不足时不作裁定。对 `sumo::-25490_4_0` 和
`sumo::-19726_2_0`，下界分别超过 82.5 和 163.7 mm，各自的上限分别小于 66.4 和
68.1 mm。两处分量各还有一条短内部边无法取得候选资格。

LuST 约 13.6 × 11.5 km 的范围在重定中心后位于现有每轴
`[-16_384, 16_384] m` canonical frame 边界内。超界不能通过缩放、分片或改变
Spatial contract 在本 ID 下解决。

#### 固定焊接点下的机动几何恢复

转换器先用原发射策略处理每条边。S1 可改变原失败内部边的分段和控制柄；
共享焊接点、原成功边程序、来源站位与信号声明固定。依赖分量从共用失败边的
机动、信号门引用的停止线所在边及同一控制器的全部机动传递闭合。原成功边可被
多个分量共同引用。仅缺内部边时，一次可联合恢复一条或两条独立车道，每条边
至多处理六个参考段。含原失败外部车道时，按下文的外部车道预算处理混合分量。
两类分量的使用方涉及固定共享走廊时都要对走廊独立编译取证。[固定边界 S1 的维护者裁定][lust-geometry-s1]

[lust-geometry-s1]: https://github.com/illusion-tech/laneflow/issues/790#issuecomment-6549567209

先搜索整边合段。若未找到能发射的程序，依次保留一个与原始来源顶点重合的内部参考段
边界，两侧各构造一段三次曲线，共用一对控制柄长度系数。两段保留各自两端的参考
位置与方向，控制点沿各自端点连线向前。曲线的双向来源拟合通过后，每半段等分参数
为 256 份，将两段的规范取点连成有向弦图。每条弦严格长于 100 mm，曲线至弦的
偏差上界为 10 mm，相邻弦转角至多 1.95°，首末弦相对已有端点钳制方向至多 0.95°。
弦链须经过保留点，接入另一半时继续检查转角。每条有向弦保留首个广度优先前缀，
每半段最多 96 弦。按末弦方向偏差、弦数和取点顺序选至多 32 条路径重放，再从
所有形状中保留至多 8 个不同规范程序送审。

上述网格未生成可送审程序时，从入口正向、从出口反向分别保留可达弦链。若两端可达
位置之间留有缺口，且缺口位于同一半段，可在原三次曲线上局部重取点。按两端合计
回退的网格步数由少到多选接点，最多 32 步，每端累计规范网格弧长最多 200 mm。
接点之间按参数等分，弦数取该段规范网格弧长除以 100 mm 后向下取整的值及其相邻
两个整数，在 1 至 96 弦内从多到少尝试。将原前缀、新弦与原后缀连起来，重放整条
边的弦长、偏差、转角和端点钳制检查。局部重取点沿用该候选的控制点、来源弯点及
每半段 96 弦的上限。

所有形状在原曲线上重取点仍未得到可送审程序时，可在同一半段局部重拟合。两端合计
最多回退 16 个网格步，每端至多 200 mm。中段的各弦等长，相邻弦等转角，各弦方向
关于两个接点的连线对称。转向平面由接点连线和原曲线在两端的切向差确定。两侧
各取至多三条可达弦，优先选入口方向角较大、出口方向角较小的弦。由两处接缝和边内
转角上限约束候选转角，由接点间距求弦长。中段用连续切向的三次曲线拟合，接回原
前后段后重放规范弦长、曲线至弦偏差、转角及端点钳制检查。只复核首个得到候选的
回退步数下的连接方案。重拟合形状与最终规范折线分别通过双向来源拟合。所有搜索
共用每条边的剩余预算。双向可达弦链可跨两轮复用，缓存最多 131,584 个可达状态，
超出后按需重算。

若此前的搜索均未生成送审程序，可用首末切向构造相切双圆弧的三次曲线近似。
两端可各保留一段沿切向的直线，直段长度取端点间距的 0、1/8 或 1/4。
枚举九种首末切向距离比，按粗网格到来源的拟合距离排序，从至多 81 组形状中
取前 16 组做完整拟合与规范发射。若仍无送审程序，两端直段可各取端点间距的
0 至 8/16，步长 1/16，两端合计至多 11/16。每组配七种切向距离比，两条向前
切线共面相交时再从交点等距回退构造至多 32 个圆角。在至多 494 组形状中按同一
办法排序，取前 32 组。根据各弧的总转角及相对整弧弦的偏差分别估计弦数，在估计
值减 2 至加 5 的范围内尝试等参数及等转角取点。每条弧独立选出合格弦链，
连接后再验中间接缝、两端钳制及全边至多 96 弦。所有阶段共用每条边的预算。

对仍无候选的水平内部边，若已知两端钳制方向，可在两端方向间按等转角排列弦，
再解各弦的长度。每弦先留 101.7 mm，将剩余端点位移分解为两条弦方向上的
非负延长量。可行分解的加权平均仍闭合原端点，最多迭代 18 次选择更贴近来源
形状的长度分配。首末弦在端部方向限值内取 10 组偏角，分别按至多 1.91°、
1.83°、1.72° 三种角增量划分，全边至多 96 弦。按两向粗拟合从至多 30 组形状
中选前四组精查。构造、评分和复核均计入既有逐边预算。待送编折线和规范折线
分别与原稠密参考做双向不劣验证，最后按完整分量验收。

若等转角排列仍不能贴合来源，可把来源线段的方向作为弦方向序列的分界，
在相邻分界之间分别等分转角。所有弦的最短长度先行分配，再在可用弦长内
调整各弦的位置，使折线沿各弦法向的最外侧位置接近来源。这样可以在入口或
出口多用一段直线，同时在弯道另一端更早开始转向。按八组端部偏角、三种最大
角增量（1.94°、1.87°、1.72°）、三种来源方向选择（无分界、中间一处、全部）
和两种预留弦长（100.55、102.5 mm）枚举，至多 144 组，每组至多 96 弦。

按相同的粗双向拟合分数保留前 12 组。首末点取原焊接点；直接舍入后无法发射时，
才在内部点的最近单精度坐标及其紧邻值中择点。每个水平点至多有九种坐标，匹配
时保留此前两个点，以便检验相邻三点共同决定的转角。在合格序列中选择内部点
位移平方和最小的一组。每边至多检查 500,000 次坐标组合，共用既有逐边采样预算。
按序取至多四个可发射形状做完整双向拟合，再复查规范点列、固定邻边、完整分量
编译和 LFCA。转换报告的 `sourceTurn` 记录实际端弦偏角、角增量、来源方向选择、
预留弦长及是否用了相邻规范坐标。

上述构造未得到送审程序时，可在一条来源线段中选取公共接点和切向，将内部边分成两段。
这允许前半段向左转、后半段向右转，或先沿来源直行再转弯。只枚举长度至少 260 mm 的
来源线段，在其 1/2、1/4、3/4 处取点；沿法向的位移取零或原正向拟合上限的 ±0.4 倍。
公共切向取该线段方向及其 ±3°、±7°。每半段先试直弦，再按既有支撑线构造弦链。
允许外端弦相对钳制方向偏转至多 0.86°，按 1.88° 细分转角，预留弦长 101.3 或
103 mm。按各自与来源的双向距离取每侧前两组。拼接后重验公共接点的实际规范转角，
整边至多 96 弦；取整边双向评分前四组做原有资格审查。

这轮粗筛在每条边的剩余预算内最多使用 4,096 次划分、6,000,000 个采样单位和
5,000,000 次距离计算。中断时，已构造的整条形状仍须通过编制与规范坐标的完整拟合。
没有通过的程序时报告中断原因。转换报告的 `sharedTurn` 保留实际来源段、接点位置、
公共切向偏转和两侧选用的构造，完整分量按原有规则编译并从 LFCA 读回。

这几步仍未取得候选时，可复用之前按来源拟合保留的最多 12 条整边折线，再选一次
规范坐标。每个内部点沿前后两点确定的切线尝试零和 ±0.30 mm，沿水平法线尝试
±0.18、±0.36、±0.72、±1.20 mm。固定两个端点，内部点转成单精度并去重，
再联合选择满足弦长、相邻转角及端向限制的点列。同样的米制偏移在不同坐标大小处
可跨越不同数量的单精度间隔。全部折线合计最多检查 450,000 次相邻点组合，
每次从原逐边采样预算扣四个单位，另计点集构造、去重和来源拟合。
按粗双向距离排序取前四条做原有精查，只有通过完整分量编译及 LFCA 后检才计入恢复。
转换报告的 `metricChords` 保留方向划分参数、是否采用米制偏移及是否触及本轮组合上限。

候选资格按四项验收执行。

1. 将原参考每段按 512 弦取样并量化到规范 `f32`，对原参考与候选折线以相同的
   64 区间估计器比较到来源的双向距离，两个方向均须不劣。另记最终折线的双向绝对
   偏差、跨过的倒圆切点和长度。普通浮点估计的适用范围止于该离散检查。
2. 从实际道路编辑来源模块读回候选程序，逐位核对 `f64` 点和段属性。编译后核对
   规范 `f32` 点列和编译器派生长度。来源声明长度保持原值。
3. 核对完整机动边序列、停止线所在边末端、信号门的路径和转换下标、相位组绑定。
   同一控制器保留全部组和相位，入口用切分末段，出口用首段。
4. 对完整分量进行候选资格编译、赋值试编译及选中后终验。每次编译均通过
   LFCA 后发射检查。对外交付还须整网通过同一套编译和后检。

分量缺两条内部边时，按来源边 ID 排序，各边独立生成至多 8 个候选。按两边
各自的候选顺序依次尝试至多 64 组完整赋值。每次同时核对两条边以及完整机动与
信号绑定。固定邻边沿用原发射程序，未切分时核对规范点列，含到达切点时核对首片
起点与末片终点。每组试编都计入分量赋值预算，包括被拒绝的组合。首组试编通过后，
再对这组候选独立做一次联合资格编译，最后做一次选中后终验。三次 LFCA 一致后，
整网发射才复用这一组程序。任一边的候选为空时，整个分量拒绝。

每条失败边最多保留 8 个候选，搜索上限为 32,768 次划分、3,200 万次采样工作和
3,200 万次来源距离计算。独立复核预留 `8,448 × W × C_ref × (2 + K)` 次距离计算，
`W` 为来源线段数，`C_ref` 为完整原参考弦数上限，`K` 为送审候选数，每候选
另有一次编译及 LFCA 后检。每分量最多试 256 个赋值和一次选中后终验。预算耗尽
记录停止域，未复核候选不得入池。墙钟与内存只作观察，任一分量缺完整赋值就拒绝
整网交付。来源诊断模式继续单独统计原始失败。

成功交付时，转换报告的可选 `geometryRecovery` 字段按来源边 ID 保存所选控制柄、
跨倒圆切点、两向拟合、独立绝对偏差、来源声明及折线长度、参考与新曲线长度估计、
规范弧长和编译后毫米长度。保留来源弯点时，`retainedReferenceKnot` 记录从零计数的
右侧原参考段索引。局部重取点时，`localSampling` 记录正、反向可达边界
（`frontiers`）、实际接点（`interval`）及中段弦数（`segments`）。两组索引均自入口
起按 0 至 512 编号，保留弯点的索引为 256。局部重拟合时，`localRefit` 记录同一组
索引、弦数以及中段构造采用的相邻转角（`turnRadians`）。双圆弧程序以
`tangentBiarc.leadFractions` 记录首末直段与端点间距之比，以 `tangentRatio`
记录第二个切向距离与第一个切向距离之比。没有恢复边的转换沿用原报告字节。

**原成功外部车道的到达切分。** #1664 允许在固定端点下调整单车道路段的原成功
程序。编译诊断为切片退化或几何细分未收敛时，在全网端点方向下单独重放该车道。
带实际到达站位须能复现原诊断，去掉站位须能编译。保留原首末两条端点弦，
在原程序中移去距任一映射站位小于 101 mm 的可调整内点，然后用原声明长度和
原到达位置重建单调站位映射。候选继续满足规范弦长和转角，相对原成功程序及
稠密参考的双向拟合均须不劣。全程映射误差和编译后每个切点的位置误差各自
受 50 mm 约束。转换报告的 `geometryRecovery` 以 `arrivalKnot` 记录被移去
的程序点索引、两份参照、候选的双向拟合及独立绝对偏差。

从调整车道的所有使用方出发，合入共用失败边和已调整边的机动、控制器的全部
机动及固定道路的成员车道。用相同赋值两次编译完整使用方，LFCA 字节须一致。
读回时验证全部来源到达站位、片段顺序、末段停止线及机动绑定。对涉及固定
多车道路段的分量，另用原程序并移除待修车道的到达站位作对照，保留其他道路的
实际切点，逐车型比较并在各自的修订上绑定可用换道窗口。多条调整可分别通过
全部使用方验证后进入整网重试。多个切点必须同时改变不同车道才能编译的情况
继续拒绝。共享走廊的几何调整和移动共享焊接点仍需另行裁定。具名车型的物理
通行取决于车身几何、转向与扫掠包络，约 5 m 半径仅供搜索初值。

#### 原失败外部车道的固定端点恢复设计

本设计适用于中心线与端点钳制方向均在同一水平面、由独立道路参考线发布、原发射
失败的外部车道。转换时先在完整来源上确定焊接端点、钳制方向、道路成员、已获准
的共享走廊、停止线和机动。多车道路段中的独立车道也按完整来源判断其归属。
候选只能改变该车道端点之间的参考线。保留来源车道和机动身份、声明长度、
通行权限及所有实际到达站位。转换器按下述规则选择程序并验证制品。[固定来源与实现进度][external-recovery]

**形状和来源资格。** 在来源折点的两边按相同切距取点，插入与两侧相切的圆弧。
对受钳制的端点，可用三次曲线从固定方向接回第一段来源直线，出口按相反顺序构造。
同一来源线段上的两个切点须按行驶方向排列，并给端部过渡留足长度。按规范
`f32` 量化后，逐弦验证长度严格大于 100 mm、相邻转角至多 1.95°、相对端点
钳制方向偏差至多 0.95°。按构造曲线逐段核对至规范弦的 10 mm 偏差上界。
分别对待送编折线和规范折线计算双向来源拟合，两项估计均须不劣于相同来源上原
发射策略的稠密参考。另记规范折线相对于来源的独立绝对偏差。按来源与候选
折点的归一化弧长并集检查同向单调映射，含规范坐标量化及毫米站位舍入的上界
须在 50 mm 内。车道经过既有焊接时，来源站位仍以焊接前记录的末点计算。

**长车道搜索预算。** 对一条原失败外部车道，在相同来源与端点方向下只计算一次
本候选族。所有圆角半径、端部组合和后续拟合共用一组计数器。圆角依次试
2.95、3.1、3.3、3.8、4.5、6 m，端部过渡按长度及分段数递增。通过形状及
站位初筛的不同点列按站位误差上界升序排列，同值保留先枚举项，同时最多保留
8 个送验。既有短边搜索保留自身预算，其合格程序优先，两种来源合计最多 8 个
候选进入分量赋值。

若这些半径全部试完且候选池仍为空，可复用首末端过渡，按各折点的转角选半径。
设折角绝对值为 `a`、最大分段转角为 `s`、目标弦长为 `l`。小于 `s` 的来源折点
直接保留，较大折角分成 `n = ceil(a / s)` 段，半径取 `l / (2 sin(a / (2n)))`。
两侧切距相同，整条车道继续接受相同的拟合和站位检查。依次试 (1.78°, 103 mm)
和 (1.64°, 101.2 mm)，在剩余预算内按站位误差选取前八项。
转换报告在 `externalFillet` 中记录这类程序的 `stepDegrees` 和 `chordM`；
按原半径序列选中的程序继续记录 `radiusM`。

两种圆角构造都未能给出合格程序时，还可沿该车道各来源线段的方向分配弦长。
按来源顺序排列方向，在转向处插入过渡方向，并为每条弦预留最短长度。以来源
线段的长度作初值，在水平面上求剩余弦长，使各弦位移之和到达原终点。首末弦
仍受原端向约束。整条车道至多 192 弦，最大方向步长试 1.86°、1.73°、1.52°，
弦长下界试 101.6、109 mm。报告的 `externalBearingMesh` 记录选用的最大方向步长、
弦长下界、端弦朝来源方向可偏转的角度以及中间弦的权重。候选须通过待送编折线与规范
折线的双向来源拟合、全程站位映射及完整分量编译和读回。每一批计算开始前均从
同一条外部车道的剩余额度中扣费。已有初筛结果且下一轮的费用上界超过余额时，
记录该上界、余额和阶段，先复核已保留的点列。复核自身耗尽预算时报告实际超额的批次。

| 资源 | 每边上限及计量口径 |
|---|---|
| 输入与候选大小 | 来源至多 128 个线段，每个候选至多 4,096 个点 |
| 枚举与采样 | 32,768 次端部划分试探或首末组合，400 万单位点列采样、检查与归并工作，含去重及站位映射 |
| 稠密参考 | 每个参考段划分 512 弦，共至多 32,768 弦；双向拟合每弦再分 64 份，瞬时至多 2,097,152 个子弦 |
| 拟合 | 3,200 万次点到线段距离求值和另计的 3,200 万单位空间索引工作；计入稠密参考、送编折线、规范折线与绝对偏差 |

候选进入分量赋值前须完成全部单边资格检查。若下一批费用超额，停止该边搜索，
保留此前已完成全部检查的候选；记录中断阶段、计数器及下一批所需费用。只有
未完成的候选时，报告该边无合格程序。其他使用方复用同一结果。固定来源的长边
`-31828_0` 在 52 个来源线段上产生 26,624 条参考弦。首个候选在累计
15,526,412 次距离求值后合格，第五个候选超出预算时已有四个合格。同一分量采用
首个候选即可通过终验。[预算与固定来源对照][external-recovery]

**分量及制品验收。** 从被调整的每条边纳入全部使用机动，沿共用失败边、已调整边、
停止线及同一控制器递归扩展。固定走廊要带齐构成该许可的车道成员。每条改变的
边在一个赋值中只取一个程序，所有使用方复用。按稳定的边及候选顺序，每分量至多
试 256 个完整赋值。对首个通过项进行独立资格编译和选中后终验，三份 LFCA 须一致。
从实际送编的道路编辑来源和交付的 LFCA 分别读回，核对以下内容。

1. 从道路编辑来源按参考线所有者读取外部边程序，核对端点、点列与段属性。由 LFCA
   读回空间几何和派生毫米长度，依行驶方向拼接切片。相邻片段首末点须相同，
   原规范点须依序保留，新插入的切点须落在对应弦上。按来源行程核对到达站位及
   对应的几何位置，声明长度和片段编译长度分别记录。
2. 受控机动从入口末段进入路口，从出口首段接回外部车道。核对全部机动的边序列、
   停止线所在边、信号门及其转换下标、信号组和相位。终到片段与途经末段按原
   信号关系登记。任何一个使用方失去几何、绑定或必需的通行权限，整个赋值拒绝。
3. 固定走廊从保留源方向、成员、许可及实际站位的对照修订取得窗口，再从候选修订
   逐车型查询。两个修订分别绑定本修订的窗口，按源与目标片段的稳定标识、边界
   所有者、左右成员及毫米区间比较。对照中有实际可用窗口时，用依赖该方向
   换道的路线核对同修订目录读回及运行时登记；撤销该方向许可时，同一路线须拒绝。
   对原失败车道
   所属参考线本身需要改变共享横断面的情形，整个分量留待共享走廊设计。

[external-recovery]: https://github.com/illusion-tech/laneflow/issues/790#原失败外部边的预算与受控通行验证

### 3.3 Static Signals

v1 只接受已复核的 201 个 static controllers：

- network controller ID 与 `tll.static.xml` 必须精确闭合；
- 每个 phase duration 必须严格正，并按精确 source decimal 转为整数毫秒；
- `G/g -> Green`、`y/u -> Yellow`、`r/o/O -> Red`；SUMO major/minor green 的
  让行差异不能由 current LaneFlow static indication 表达，必须在转换报告中记录；
- group 由“全部 phases 中状态向量相同的受控 connection 等价类”确定，成员
  connection 的字典序决定稳定 group ID；
- 每个受控 (from_edge, from_lane) 各生成一条 edge-end StopLine（`edge_id =
  sumo:{该 (from_edge, from_lane) 声明的 lane id}`，即 LaneEdge 所用 id
  `SumoLane::laneflow_id`；pinned LuST 全部 24,575 条车道的声明 id 均符合
  `{from_edge}_{from_lane}` 约定，但不得按约定拼造——声明 id 偏离约定时拼造
  会制造悬空 StopLine 引用），该车道的 gates 绑本车道线——compiler 的
  `ManeuverGateStopLineMismatch` 校验是 LaneEdge 粒度（gate 的 StopLine 必须
  位于 `pathEdges[transitionIndex]` 同一边），from-edge 级共享会让多车道
  进口道的车道 ≥1 gate 绑错线（#253 C4 修正，pinned 536 个多车道受控进口道）；
- 每个受控 lane-level connection 必须解析到唯一 `ManeuverPath`，并生成
  `ManeuverGate(maneuverPathId, transitionIndex=0)`；Gate crossing 是
  `entryEdge -> first internalEdge`，无 internal edge 时才是
  `entryEdge -> exitEdge`。不得生成 pair-based `MovementGate` 或从 connector ID
  推断 Junction/Movement owner；
- controller、phase、group、gate 与 StopLine 的对象计数和 stable order 写入
  转换报告。

不得固化 actuated program，也不存在“缺失 controller 时降级为 unsignalized”的
路径。任一 controller 缺失、损坏、需要丢 phase 或需要降级时，转换立即失败。
**例外（#253 K4a 契约修订）**：「声明的相位状态位置无受控 link」——相位状态向量中无任何
connection 认领的位置——不判失败，作为 source-health 事实记入 conversion
report（明列 controller id 与缺失 index；pinned 实例：controller `-13968`
缺 index 9，相位状态串长 14）。受控 link 的 index 仍必须在相位向量范围内。

### 3.4 Vehicle Profile

只允许六个 passenger vtypes。Traffic v0.10 输出固定声明
`motorVehicle -> car` 两级 ParticipantClass，全部六个 profile 必填
`participantClassId: "car"`；bus class/profile 不生成。Traffic v0.10 wire
normalization 使用：

| SUMO vtype 输入 | Traffic v0.10 wire field  |
| --------------- | ------------------------- |
| `accel`         | `maxAcceleration`         |
| `decel`         | `comfortableDeceleration` |
| `length`        | `length`                  |
| `minGap`        | `minGap`                  |
| `maxSpeed`      | `desiredSpeed`            |

`emergencyDeceleration = 8 m/s²`、`timeHeadway = 1.0 s` 是 v1 常量；
`speedDev` 不展开为随机 profile。未知 vtype 和 bus type 都是 source selection
error。

六种来源车型均缺少可执行编译所需的显式几何。固定源可执行交付使用
[乘用车型工程几何][lust-vehicle-geometry]定义的材料、绑定与拒绝规则。
按具名车型检查通过的机动才可计入其几何通行证据。

### 3.5 Parking

LuST v1 不把 polygons 合成为 ParkingArea 或 ParkingSpace。175 个 `parking`
polygons 只作为 source health 和转换报告事实；Traffic Parking registry 必须为空。
TOPO 和 DEMAND 均不得声明停车代表性。未来引入真实或合成 Parking 会改变 state 和
artifact digest，必须使用新 workload ID。

### 3.6 共享输出

> #253 的交付是来源转换和确定性诊断清单（§2.2.1）。完整城市交付由 #252 将
> #790 的全城静态几何、符合[历史布局偏移设计][lust-lateral-support]的横移几何、
> #1665 的来源车型材料与 #806 的固定人口
> 路线登记整合到同一修订，核对 `network.lfca`、`routes.toml`、清单及转换报告，
> 再发布可离线消费的制品。受检的单个路口仅支持该分量的静态结论。

converter 分别生成（G1 修订，2026-09-27：产物轴从旧 JSON 三件套 retarget 至
compiler/LFCA，原因见 #253 的 G1 修订评论——#301 拆除旧 JSON schema 与 Core 装载
入口后，旧产物轴在仓库内已无可装载的生产路径）：

- `network.lfca`（道路编辑来源经 `laneflow-compiler` 受检编译发射）：junctions、
  movements、maneuverPaths、signals（stopLines / maneuverGates / groups /
  controllers / phases）、上述 ParticipantClass/profile binding、CanonicalFrame 与
  全部车道几何。允许换道的道路按 §3.1.1 提供区段、完整路面、具名跨越规则和车型准入；
  设施带等声明须有来源依据。compiler 受检编译（preflight / lowering fail-closed）即产物
  验收，不再存在独立的 JSON Schema 校验或 Core admission 环节。路口穿越由
  ManeuverPath 独占裁决权：路径链不写 LaneEdge 后继，approach 边界边由
  alignment → corridor → section → lane 链派生；
- `routes.toml`：DUE 展开后的 route catalog 与精确一万 population record（含
  selection config），替代旧 Traffic package 内嵌 routes 与独立 population JSON；
  路线登记字段见 §3.1.1。固定源可运行制品的交付状态见 §4；
- `manifest.toml`：以 size 和 SHA-256 配对 `network.lfca` / `routes.toml`，并记录
  normalization object counts 与 fixed step（16 ms）；
- conversion report，记录 source health、normalization object counts、
  warning/loss boundaries，以及 `network.lfca` / `routes.toml` / `manifest.toml`
  三个 direct payload 的 raw digests；report 不记录自身、shared static archive 或
  外部 manifest 的 digest；
- semantic provenance manifest，记录第 2 节 source chain、config digest、licenses、
  Release assets 和 normalized semantic output digests；其内容和 digest 不包含
  converter commit、toolchain、build timestamp 或 host；config digest 只对语义
  配置子集（Release asset URL）的规范化序列化求值，converter_commit、
  source_dir、output_dir 等执行侧配置字段留在 build provenance 的全量配置
  摘要中；
- build provenance record，记录 converter commit、锁定 toolchain/依赖、调用参数、
  semantic provenance digest 和本次生成的 raw output digests；它使用 canonical
  serialization，且不得写入 wall-clock timestamp、host name、绝对路径或未冻结的
  environment value，也不记录自身 digest。

`network.lfca`、`routes.toml`、`manifest.toml` 与 conversion report 组成 shared
static bundle。semantic provenance manifest 是 bundle 外的 versioned index，记录该
bundle 和其他 Release assets 的 URL/size/digest；它不得嵌入任何由自己索引的
asset，否则会形成 self-digest cycle。build provenance record 同样位于 bundle 外，
作为逐次生成审计证据，不进入 semantic bundle 或 cross-build comparison digest。
初始车辆、release schedule、runtime handles、Parking binding、lifecycle call log
和 presentation selection 不写入 `network.lfca` / `routes.toml` / `manifest.toml`。

## 4. 共享精确一万 source population

候选记录只来自 `.0`、`.1`、`.2` 三个 DUE static 文件，并按该文件顺序解析：

1. 只保留 `depart` 位于精确秒区间 `[28800, 30600)` 且引用六个 passenger
   vtypes 之一的 `<vehicle>`。
2. vehicle ID 使用原始 UTF-8 bytes；禁止 trim、case folding 或 Unicode
   normalization。空 ID、重复 ID、未知 vtype/route 或 dangling edge 立即失败。
3. 主排序键按 §4.1 的 `LF-REAL-LUST-POPULATION-v2` 原像计算 XXH3-64，按无符号
   `u64` 数值升序；碰撞时以原始 vehicle-ID UTF-8 bytes 字典序为第二键。
4. 候选数必须精确为 10,592。按上述顺序取前 10,000，并依次赋
   `population_rank = 0..9999`。

source-file ordinal 与 XML vehicle ordinal 进入转换报告，但不参与唯一 vehicle ID 的
排序。不得扩窗、换 seed、跳过无法转换的已选 record 或用第 10,001 个候选补位。

> **#253 K3(a) 注记**：上述失败契约（空 ID / 重复 ID / 未知 vtype / unknown
> route / dangling edge）针对**入选的** 10,000 候选——截断先行，route /
> dangling-edge 验证在选取集合上进行。截断尾部候选不参与验证；排序与截断
> 不能解释为路线质量判定，也不能用尾部候选补位。
>
> **实现状态。** 转换器的可执行模式从同一份 LFCA 查询完整机动和有向换道区间，
> 按入选车辆的来源终点编制 `routes.toml` 0.3。当前车道几何导入覆盖全长对齐且路口端切线相符的相邻平行直车道。
> 固定源在内部连接几何编译阶段仍会中止，全城一万人口的登记与可达性验收由
> [#806][lust-routing-issue] 跟踪。历史严格续行基线中有 9,344 条入选行程无法展开，
> 其余 592 个候选中有 564 条无法展开。
> [人口诊断基线][lust-population-v2-readme]

固定源的 10,592 个候选均指定 `arrivalPos="random"`，并省略 `arrivalLane`。
SUMO 0.26 按末条道路第 0 条车道的长度抽取到达位置。按来源准入与转换器生成的停止线核对，固定一万人口中
有 2,196 条行程落在 453 条末道路上，其所有准入车道都带停止线。另有 1 条行程
的末道路仅部分准入车道带停止线。其余 592 个候选中有 132 条的末道路也只有带
停止线的准入车道。0.2 目录以整条车道出口作终点，上述 2,196 条入选行程即使在末道路换道也
无法合法结束。0.3 把来源到达位置编制为车道内的切点，受控进口仍保留原停止线。
每条路线都须在同一 LFCA 上展开和登记。[受控路口之前的行程终点][lust-arrival-cuts]
[SUMO 0.26 到达位置][sumo-026-arrival] · [路线系统 D2][route-registration]

完整一万 record table、selection config 和各自 digest 是 TOPO/DEMAND 的共享输入。

### 4.1 排序摘要的角色与算法

本用途属于 [ADR 0033][adr-0033] 的
**确定性派生摘要（deterministic derivation digest）**。重建方为 LaneFlow 转换器与
工作负载构建流程，持久化范围是共享人口表、报告及由其派生的工作负载输入。
排序主键不充当车辆身份，不以主键相等证明 ID 或内容相同。

分布合同只要求固定总顺序和可复查的精确一万人口，不保证等概率抽样、独立性或
交通代表性，也不按输出分布反复挑选 seed。新人口的分布观察必须保留，但不能
用粗分箱结果替代路线与 workload 验收。

**算法采用 XXH3-64。** 固定参数和原像为：

```text
population_derivation_id = "LF-REAL-LUST-POPULATION-v2"
preimage = UTF-8("LF-REAL-LUST-POPULATION-v2\0") || UTF-8(vehicle ID)
key = XXH3_64bits_withSeed(preimage, seed = 0)
order = (key as unsigned u64 ascending, original vehicle-ID bytes lexicographic)
```

算法以 [xxHash v0.8.3 参考实现][xxhash]
的 `XXH3_64bits_withSeed` 为定义，使用标准 192 字节 `XXH3_kSecret`，禁止替换 secret、
加入运行时随机 seed 或用 XXH64 / XXH3-128 代替。`\0` 是单个 `0x00` 字节；前缀为
27 字节，之后恰好一个变长 ID 字段，不加长度字段、终止零或其他分隔符。不得使用
Rust `Hash` trait 的对象编码或机器原生结构体内存作为原像。

`u64` 数值升序等价于其八字节大端表示的字典序；不得比较原生端序字节。主键碰撞时
仍以完整 ID 字节排序，不能去重或丢弃记录。重复 ID 继续遵循 §4 入选集合的失败域。
每个候选只计算一次并缓存排序键；不在排序比较器中反复计算。

输入须先通过 §2 固定 commit、文件长度和 SHA-256 检查；这些检查负责冻结来源的
字节一致性，与派生算法独立。该 workload 不提供参与者自由提交 ID 的公平抽签服务，
不承诺不可预测性或抗操纵；若引入此类输入边界，须另行设计，不能仅换一个哈希名称。

[固定输入实验][xxh3-review]在保留旧原像的
对照中测得 XXH3 的候选哈希快约 11–12 倍、每批节省约 0.41–0.43 ms，但未证明
转换器整体提速。此处选择 XXH3 的依据是角色匹配及有证据的单项收益；占比小与
一次性重建成本不单独否决迁移。该实验没有使用本节的新域前缀，其 559 条人口替换
和耗时数值不得作为 v2 的基线，实施时须重测最终原像。

转换报告的 `formatVersion` 从 `0.2` 提升为 `0.3`，在 `population` 对象中新增
`derivationId`，值固定为上述 `population_derivation_id`。它不是用户可选配置，
也不携带算法选择开关。报告字节仍由既有 SHA-256 产物摘要覆盖，并进入 semantic
provenance；不改制品完整性算法或 `SemanticConfig` 的执行侧隔离规则。

LuST/Bevy 示例的 seeded 无放回抽样另由
[`lust-bevy-population-control.md`][lust-bevy-population-control] §4 约束，不替代
这里的共享人口选取规则。

### 4.2 固定派生测试向量

下列向量固定算法、seed、默认 secret、前缀和 ID 原始字节。`key/u` 是无符号
64 位结果的 16 位十六进制表示，`n` 是 §6.2 的位置分子；人口键不生成位置分子。
ID `车辆-1` 的 UTF-8 字节为 `e8 bd a6 e8 be 86 2d 31`。

| 用途前缀                       | ID           | 原像字节数 | `key/u`（十六进制） |    `n`（十进制） |
| ------------------------------ | ------------ | ---------: | ------------------- | ---------------: |
| `LF-REAL-LUST-POPULATION-v2\0` | `1`          |         28 | `01e8f0dbf24df715`  |                — |
| `LF-REAL-LUST-POPULATION-v2\0` | `veh_000001` |         37 | `db5d822d0369b7be`  |                — |
| `LF-REAL-LUST-POPULATION-v2\0` | `车辆-1`     |         35 | `36452967b188f5c5`  |                — |
| `LF-REAL-LUST-DEMAND-v2\0`     | `1`          |         24 | `b42cb2d2df97c583`  | 6339330295198456 |
| `LF-REAL-LUST-DEMAND-v2\0`     | `veh_000001` |         33 | `74ede418993b02b0`  | 4114082652432224 |
| `LF-REAL-LUST-DEMAND-v2\0`     | `车辆-1`     |         31 | `ff9c87c7547b7831`  | 8993528254992239 |

这些是算法/编码向量，不是源数据有效性证明；空 ID 仍按 §4 拒绝。实现须以常量
期望值回归，不能在测试中调用待测实现重新生成期望值。实现升级须保持这些值，
并另测候选输入置换、强制主键碰撞、Unicode/字节边界与源校验失败路径。

## 5. `LF-REAL-LUST-TOPO-v3`

### 5.1 用途与时间协议

TOPO 是真实拓扑压力的一万 active supplement。它不忠实回放 LuST departure
timing，也不代表 LuST 出行需求或旅行时间。

fixed delta 固定为 `16 ms`。从转换后的最长 discrete static-signal cycle 得到
`C_signal_ticks`，并使用：

```text
warm_up_ticks     = max(512, 4 * C_signal_ticks)
observation_ticks = max(4096, 8 * C_signal_ticks)
T_case_us          = (warm_up_ticks + observation_ticks + 1) * 16_000
T_case_s           = T_case_us / 1_000_000
```

额外的一个 tick 是严格的 remaining-free-flow-time 安全边界。
`remaining_free_flow_time_s` 由 source `length` / `speed` lexical decimal
作为精确十进制有理数求和；实现用交叉相乘比较
`remaining_free_flow_time_s * 1_000_000 > T_case_us`，不得先转浮点、舍入到
整数毫秒，或把秒值直接与毫秒值比较。

### 5.2 Template 与 physical slots

对共享一万 records 的每条 converted lane route，任一候选 progress 的最快剩余自由流
时间为：

```text
current edge remaining length / speedLimit
  + sum(all later edge lengths / their speedLimits)
```

同一源车道的多个片段按各自覆盖的来源长度计时，每次出现只累计实际经过的部分。
“all later edge”包含 Route 中的完整 internal-edge sequence。只有存在
`remaining_free_flow_time_s > T_case_s` 合法位置的 record 才进入 template list；
template 按 `population_rank` 升序。

令六个 passenger profiles 的 envelope 为：

```text
Lmax  = max(profile.length)
Gmax  = max(profile.minimumGap)
pitch = Lmax + Gmax
```

只有 external route edge 可以提供 tick-0 physical slot；internal edge 参与 Route、
ManeuverPath、剩余自由流时间和 digest，但不作为初始车辆承载位置。每条外部源车道
上的候选 front-bumper progress 为
`Lmax + k * pitch`，其中 `k = 0, 1, ...`，且
`progress <= laneLength - Gmax`。在编制车道全长上只铺设一次，再将候选位置映到
对应的物理边与边内进度。只使用路线实际覆盖且可摆放车身的出现。不同路线和不同
出现映到相同 `(edge, progress)` 时共同竞争一个容量位置。

logical slot `i` 的唯一 `logical_rank = i`，范围精确为 `0..9999`；它使用
`template[i mod template_count]` 的 route/profile，并把该 template record 的
`population_rank` 单独保存为 `source_population_rank` provenance。template
重复不能复制 source rank 成为 logical rank。其可选 placement identity 为
`(route_edge_index, edge, progress)`；必须位于该 route occurrence 的 external
edge 上，并同时满足 slot envelope 和从该 occurrence 开始计算的
`remaining_free_flow_time_s > T_case_s`。同一 Route 重复经过同一 edge 时，各
occurrence 是不同 placement candidate，但继续竞争同一个 `(edge, progress)`
physical capacity slot。

车辆按 logical index 升序，placement candidate 按
`(sumo edge ID UTF-8 bytes, route_edge_index, finite progress total order)`
排序。最终布局是在“每个 logical slot 恰好一个 placement、每个 physical capacity
slot 至多一次”的约束下，对 ordered assignment tuple 求
**lexicographically smallest perfect matching**；plan 必须保存
`route_edge_index` 作为唯一 Traffic Runtime spawn cursor。无 template、重复 physical
capacity、非唯一 occurrence、无一万 perfect matching 或 Runtime tick-0 batch
validation 失败均使 workload 构造失败；不能修改 pitch、时间窗、人口或匹配规则后
沿用本 ID。

### 5.3 Runtime population 与 Gate

- 一万辆车在 tick 0 均以 `VehicleStatus::Active`、`initialSpeed=0` 建立；
- Parking registry 为空；
- warm-up 和 observation 内不执行 spawn、despawn、replace 或 Parking command；
- remaining-time 条件必须保证完整 protocol 内不产生 Completed；
- 每个 successful pre/post-step 精确满足
  `N_individual=10000`、`N_traffic_active=10000`、`N_aggregate=0`；
- 任一 Completed、人口变化、caller mutation、overlap 或 unexpected status change
  都使 round 无效。

presentation 主行为 100%；1%/10%/50% 是 observation。选择以第 5.2 节唯一
`logical_rank=i`、canonical seed 0 沿用 #215 的
`SplitMix64(logical_rank xor seed)` stable-rank 算法；不得使用可能因 template
重复而重复的 `source_population_rank`，也不按 vehicle status 或 external-ID
prefix 选择。

TOPO 适用 #215 的 warm-up、fresh-process rounds、latency/tail、memory、
hard-invariant 和 exact-only oracle 纪律，但它是 supplemental row，不产生独立
Product Pass/Fail。结果只能声明真实静态拓扑/控制和“从固定 DUE 样本条件化得到的
长路线”压力。

## 6. `LF-REAL-LUST-DEMAND-v3`

### 6.1 Departure 与 pending authority

DEMAND 忠实回放共享 source records 的固定 departure schedule：

- source anchor 固定为 `t0 = 28800 s`；
- source `depart` lexical decimal 作为精确十进制有理数解析；
- `release_tick = ceil((depart - t0) * 1000 / 16)`，不得先转浮点或先舍入到毫秒；
- pre-step boundary `k` 尝试所有 `release_tick <= k` 且尚未进入 Traffic Runtime 的 records；
- release 前的 record 只存在于 caller-owned `DemandPending` table，不创建伪造
  Parked Traffic Runtime vehicle，不占 ParkingSpace，也不计入 `N_individual`；
- 每个 selected record 从 case 开始就在 `DemandPending`，直到成功插入 Traffic Runtime 才从
  table 原子移除。尚未到 release boundary 的 future record 与已经到期但因
  `VehiclePhysicalOverlap` blocked 的 record 都由同一 table 持有；blocked 不是第三
  个 owner，也不能从 pending 中临时移除。

同一 boundary 按 `(release_tick, population_rank)` 升序尝试。

### 6.2 确定性 `departPos`

全部已选 source records 必须具有 lexical value `departPos="random"`；任何其他值
都是 workload/source mismatch。

对 record 计算：

```text
preimage = UTF-8("LF-REAL-LUST-DEMAND-v2\0") || UTF-8(vehicle ID)
u = XXH3_64bits_withSeed(preimage, seed = 0)
n = u >> 11
q = n / 2^53
```

沿行程起始车道的连续普通边链计算前保险杠区间。`length` 量到这次出现的出口；
若本车提前终到，则只量到本车切点；若先要横移，则最多量到首个登记窗口沿行驶方向
的最远可达站位。位于窗口内的出发位置须保留后续交接机会。对只因他车到达而增加的
内部切点连续累计距离。按下式选点，再用切点归属求实际的 `route_edge_index` 和边内进度。

```text
low  = vehicle.length
high = length - vehicle.minimumGap
progress = low + q * (high - low)
```

`high < low`、相应出现或车身摆放未证时构造失败。input 使用本车 route/profile 和
`initialSpeed=0`。只按切后第一小段计算时，在固定源的道路长度坐标上有 176 条记录的
起始段短于其车型长度与最小间距之和。20 米直道对照在来源 6 米处摆放 5 米车辆，前杠
位于第二段，车尾仍在第一段。实际一万人口的发车需在编制后的路线逐条验收。

本用途同属**确定性派生摘要**，由 DEMAND 构建/重建方消费；比例值不证明输入或
状态完整性，也不要求各车辆位置分子互不相同。算法变体和默认 secret 与 §4.1
一致，但必须独立计算此处的 23 字节域前缀和 ID，不复用人口排序键。

分布要求为可重建的有界比例；不承诺固定一万样本的严格均匀性、独立性、空间
均匀分布或 SUMO 随机位置等价。实施须报告最小值、最大值、均值、重复数与固定
16 箱计数作为检查材料；这些描述值不新增统计显著性检查，也不能支持更强的质量声明。

`u` 直接作为无符号 `u64` 右移 11 位，不读取原生端序内存，不取低 53 位或使用
取模代替；`n` 范围是 `0..=2^53-1`。`q` 按 binary64 将精确整数 `n` 除以精确
`2^53` 得到，范围为 `[0, 1)`。不得先舍入到 binary32；实际 `progress` 构造继续
遵守上述合法区间和所消费 Runtime 数值域，不借本派生修改物理坐标合同。

旧前缀的固定输入实验测得该单项比 SHA 快约 4.8 倍、每批节省约 0.37–0.38 ms，
没有执行实际 `progress` 构造或 DEMAND 回放。新前缀须重新生成位置与回放基线，
不沿用旧实验的一万条 `q` 差异或耗时作为新合同认证。每条记录只派生一次，§6.3
的 blocked retry 保留原值，不重算；派生不进入稳态 tick。

### 6.3 Blocked、Completed 与结束条件

只有 Traffic Runtime `VehiclePhysicalOverlap` 是可恢复的 blocked 结果：

- blocked record 保留完全相同的 route/profile/progress/input；
- 每个后续 boundary 最多重试一次；
- retry 不重新 hash、不换 lane、不降速、不消耗随机状态；
- `N_demand_pending` 是 `DemandPending` 的当前总 cardinality；
  `N_spawn_blocked` 是其中 `release_tick <= current boundary` 且最近一次 insertion
  attempt 返回 `VehiclePhysicalOverlap` 的子集 cardinality，不是累计失败次数；
- 其他 validation 或 invariant error 均为 fatal。

route completion 自然进入 `Completed`，并保留 live identity 到 case 结束；不
recycle、不 despawn、不补位。

release phase 固定为 112,500 ticks（1,800 s）。随后 drain phase 最多运行
112,500 ticks，或在
`N_demand_pending=0 && N_spawn_blocked=0 && N_traffic_active=0`
时提前结束。到达 drain 上限时仍 blocked 的 records 继续保留在
`DemandPending`，其完整 caller state 必须进入 final replay digest；不得把它们当作
已回放或静默丢弃。每 tick 必须报告：

- `N_source_total=10000`；
- `N_demand_pending`；
- `N_spawn_blocked`；
- `N_individual`；
- `N_traffic_active`；
- `N_completed`；
- `N_presented`；
- `N_aggregate=0`。

每个 pre/post-step boundary 还必须满足
`N_source_total = N_demand_pending + N_individual = 10000`、
`N_spawn_blocked <= N_demand_pending` 和
`N_individual = N_traffic_active + N_completed`；任何 record 无 owner、重复 owner
或跨 owner 重复计数都是 fatal。

DEMAND 不设置 active lower bound。1%/10%/50%/100% presentation rows 全部只是
observation；selection 沿用稳定 `population_rank`，但不能据此形成 performance
Gate。结果只能声明固定 LuST DUE 样本的 departure/route/lifecycle 分布。
blocked insertion 和 LaneFlow longitudinal behavior 不能作为 SUMO travel-time
fidelity 证据。

## 7. Oracle、digest 与可比性

converter 必须分别生成 shared static bundle、TOPO plan 和 DEMAND plan。plan 是
caller/harness 输入，不进入 production Traffic/Spatial/ScenarioManifest schema。

两个 workload 都必须在相同 converter commit、锁定 toolchain/config 下，于 fresh
process 中从 pinned source 重建两次，并得到相同的：

- semantic provenance manifest digest；
- build provenance record digest；
- conversion config digest；
- static bundle 和 conversion report digest；
- workload plan digest；
- topology digest；
- initial/state digest；
- fixed-input-sequence digest。

TOPO 还要以 exact-only Traffic Runtime 验证完整 protocol 每个 pre/post-step 的一万 active
invariant。DEMAND 比较 ordered command outcomes、ordered events、per-tick count
digest 和 final state。exact-only Traffic Runtime 是 oracle；本文不新增候选 runtime 语义。

其中 build provenance record digest 只证明同一 build identity 的重复生成；它不是
跨 converter build 的 semantic comparison key。可比性规则固定为：

- 同 workload ID、同 scale 只有在全部 applicable **semantic** digest 相同时才能
  直接比较；两次运行都必须保留自己的 build provenance record，但 record digest
  不要求跨 build 相同；
- source snapshot、转换配置、normalization algorithm 或任一 semantic output
  digest 改变时，必须提升受影响 workload ID；
- converter 纯重构且所有 semantic bytes/digests 不变时可以保留 ID，但运行记录必须
  保存新的 converter commit 和 build provenance record；
- TOPO、DEMAND 与 `LF-SYNTH-v2` 不直接比较绝对值；同硬件、同 build、同协议的
  跨 ID 差异只能标为相对 observation；
- production runtime 不得识别 workload ID、source、seed、population rank 或
  external-ID prefix 走专用路径。

### 7.1 XXH3 迁移与验收边界

#1051 将人口派生提升为 `LF-REAL-LUST-POPULATION-v2`，当时共享该人口的 TOPO 和 DEMAND
分别提升为 `LF-REAL-LUST-TOPO-v2`、`LF-REAL-LUST-DEMAND-v2`。算法、原像及结果
一起重建，不将旧人口表、旧报告或旧 plan 改标签充作 v2。旧 v1 只从历史证据查阅；
生产不保留算法选择开关、回退分支、双算或旧格式读取兼容。历史研究中的对照算法
不构成生产双路径。

生产实现按下列边界验收：

1. **转换器人口切换**：用 §4.1 的唯一算法替换现有排序键，保留候选过滤、缓存一次、
   截断后验证及原 ID 次键。将 `twox-hash` 纳入转换器生产依赖与根许可名单的对应
   用途；版本升级须保持向量和原像结果。新增报告 `population.derivationId`，
   `formatVersion=0.3`。来源验证、制品和 provenance 的 SHA-256 不迁移。
2. **人口与诊断重建**：固定源验证后，在同一 build 的两个 fresh process 中比较全部
   选中记录及顺序、rank、source ordinal、类型、departure 和 road-edge 序列；重新
   固定人口/报告摘要，检查输入置换与强制碰撞次键。使用最终前缀重测局部成本，并
   保留与完整选取的边界。新人口的 route 诊断必须真实保留；禁止改 seed、扩窗、
   跳过错误记录或补位来凑齐可运行的一万条。
3. **TOPO/DEMAND 消费**：终点切边改变 LFCA、路线及 plan 的语义摘要。两种工作负载采用
   §1 的 v3 标识，沿用 v2 人口排序与 §6.2 的发车派生前缀，另核对 §3.1.2 的到达派生标识。
   DEMAND 以 §6.2 构造位置，覆盖 `q` 边界、`high==low`、非法区间、非有限值和
   blocked retry 原值复用。固定测试向量须核对到 `u` 与 53 位分子，不只比较浮点
   打印文本。不得把测试专用公式或未被生产调用的 helper 宣称为 DEMAND 已交付。
4. **运行认证**：现有路线/几何语义缺口未解决时，只能验收第 1、2 项的算法和诊断部分；不产出伪造的完整 bundle/plan，不宣称新人口可运行。完整 v3 workload
   认证须在这些既有前置条件满足后重跑 §7 的全部适用 oracle、digest 与回放检查。

此设计不新建 Runtime 算法回调、公共摘要类型或工作负载专用执行路径。人口切换与
实际位置构建由各自生产消费者落地，不为尚未交付的 harness 创建无调用方公共 API。

## 8. 许可、制品与离线消费

LaneFlow converter、config、manifest schema 和项目自有文档仍按仓库
Apache-2.0 分发。LuST/source/static/plan 数据保留自己的第三方许可边界：

- source bundle 原样包含 upstream `LICENSE.md`；
- bundle 包含 ODbL 1.0 全文；
- bundle 包含 NOTICE，至少保留
  `Road network data © OpenStreetMap contributors`、ODbL 1.0 链接、LuST
  Scenario v2.0 来源、MIT 和 LuST 作者 attribution；
- semantic provenance manifest 逐项记录上述 license/NOTICE bytes 和 SHA-256；
- LuST 作者请求的论文 citation 进入 NOTICE，但不改写为项目自有许可证要求。

所有 raw snapshot、Traffic/Spatial static package、TOPO plan 和 DEMAND plan，无论
大小，一律作为 `illusion-tech/laneflow` GitHub Release assets 保存，不提交 Git。
Git 只保存 converter、config、semantic provenance manifest、build provenance
record、digests、转换报告摘要、license/NOTICE 文本和长期设计文档。

四类 asset bundle 固定为 source、static、TOPO、DEMAND。每个 Release asset 的
pinned URL、byte size 和 SHA-256 写入 versioned semantic provenance manifest。archive
必须是 deterministic uncompressed POSIX tar：

- path 按原始 UTF-8 bytes 升序；
- `mtime=0`；
- `uid=0`、`gid=0`；
- owner/group 为空；
- regular-file mode 为 `0644`；
- 不调用会引入版本相关 bytes 的压缩器。

regeneration/preflight 可以显式下载 manifest 中的 pinned Release URL，但下载完成后
必须先核对 byte size，再核对 SHA-256，之后才能解包。benchmark/runtime 禁止联网，
只接受 caller 显式提供且 digest 已验证的本地 artifact directory。离线 cache 以
asset SHA-256 为 key，不以 tag、latest、文件名或 URL basename 作为 authority。

上述内容是 LaneFlow 的工程合规边界，不替代具体分发场景的法律审查。

## 9. Fail-closed 条件

以下任一条件失败都停止转换或运行，并回到 #224 G1：

- 固定 source URL/commit/file bytes、对象计数或 201-controller closure 不匹配；
- XML shape、current Traffic v0.10 schema/full-reference、ParticipantClass/profile
  binding、显式 CrossSection/Access arrays、Junction/Movement/ManeuverPath
  ownership/path connectivity、ManeuverGate binding 或 Traffic/Spatial
  length/endpoint binding 失败；
- SUMO internal / `via` chain unknown、dangling、cyclic、跨 Junction，或任何
  internal lane 的 Traffic/Spatial geometry 被丢弃（§3.1 的 G1 点状 stub 删焊
  例外除外：该例外仅在 pinned 批准域内经独立门控放行，拒绝或集外对象一律
  保留原始连接并记录诊断）；
- source junction owner 不能由 edge endpoint、`junction@intLanes` 和 connection
  chain 唯一闭合，或 emitted Junction / Movement 为空；
- selected candidate 数不等于 10,592 或精确一万 table digest 不匹配；
- selected record 无法转换，或 profile/route/source reference 非法；
- repeated conversion 不是 byte-identical；
- TOPO 秒/微秒 exact-unit comparison 不成立，或没有 template、一万 perfect
  matching、重复 edge 的 occurrence/capacity identity 不唯一、tick-0 Traffic Runtime
  validation、`logical_rank=0..9999` 唯一性或完整一万-active oracle；
- DEMAND departure/departPos、ordered outcomes/events/counts 或 final replay
  digest 不一致；
- license/NOTICE、Release URL、size 或 SHA-256 preflight 不完整。

失败后不得扩窗、替换 record、调整 pitch/人口/时间、降级 Signal、合成 Parking、
跳过 source file 或静默切换来源。若未来从 Luxembourg OSM 自建 snapshot，必须
独立来源 G1 并使用新 ID，例如 `LF-REAL-OSM-LUX-v1`；不得复用任何 LuST ID。

## 10. 下游任务与治理边界

各方向按下列任务推进（#224 本体已完成；A 已交付，其余未交付）：

| 任务     | 交付                                                                                                          | 依赖/边界                                                                                                                                                             |
| -------- | ------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A (#253，已交付) | source/static converter、provenance 与 conversion report；验收为 converter 交付 + 确定性 fail-closed 诊断清单 | 实现入口：[`tools/laneflow-lust-converter`][laneflow-lust-converter]；`routes.toml` 0.3 支持车道内部终点和按窗口换道，完整人口验收见 #806；全城几何见 #790，整包发布见 #252；其他 workload 的共同前置 |
| B        | TOPO plan、harness 与 evidence                                                                                | 依赖 A                                                                                                                                                                |
| C        | DEMAND caller policy、plan、harness 与 evidence                                                               | 依赖 A                                                                                                                                                                |
| D        | DUA rerouting                                                                                                 | 独立 G1/ADR 判断                                                                                                                                                      |
| E        | bus/stop semantics                                                                                            | 独立 G1                                                                                                                                                               |
| F        | 中国特色手工 authoring 样本和独立 workload ID                                                                 | 独立排期                                                                                                                                                              |
| G        | BeST 十万来源、裁剪和 workload                                                                                | 一万获取/转换链路稳定后独立 G1                                                                                                                                        |

产品路径上另有示例层任务（Parent #252），**不**改变上表 A–G 的 workload 语义：

| 任务     | 交付                               | 依赖/边界                                                                             |
| -------- | ---------------------------------- | ------------------------------------------------------------------------------------- |
| H (#256) | LuST/Bevy 一至一万个体人口调节契约 | 设计已 Accepted；见 [`lust-bevy-population-control.md`][lust-bevy-population-control] |
| I (#257) | Bevy LuST native 示例与调节 UI     | 依赖 A 的 static、B 的 TOPO plan（placement 正本）与 H 的契约；C/DEMAND 仍可选        |

本文不改变 Traffic Runtime API、Data format、Spatial API、Adapter API、production runtime
behavior 或 crate dependency direction，也不新增 ADR。

若任一实现要求新的通用 scenario controller、batch lifecycle API、public schema、
Parking 合成、感应信号、rerouting、bus stop、partition/scheduler 或新的 Spatial
frame contract，必须停止对应任务类别并完成独立 G1；满足 ADR 触发条件时先写 ADR，再
进入实现。

[performance-baseline]: core-runtime-performance-baseline.md
[spatial-geometry]: spatial-geometry.md
[dependency-security]: ../governance/dependency-security.md
[issue-224-g1]: https://github.com/illusion-tech/laneflow/issues/224#issuecomment-5078718717
[example-scenarios]: example-scenarios.md
[corridor-population]: signalized-corridor-population.md
[lust-population-v2-readme]: https://github.com/illusion-tech/laneflow/blob/e267d4c9eead22d14f7111555a70c70637cd9f04/research/issue-1053-lust-population-v2/README.md
[host-route-steps]: traffic-observation-and-routing-integration.md#host-static-routing
[handoff-targets]: cross-section-stationing-and-lateral-geometry.md#handoff-targets
[lane-gap-support]: cross-section-stationing-and-lateral-geometry.md#lane-gap-support
[route-registration]: route-system.md
[sumo-lanes]: https://sumo.dlr.de/docs/Networks/SUMO_Road_Networks.html#lanes
[lust-v2-release]: https://github.com/lcodeca/LuSTScenario/releases/tag/v2.0
[sumo-026-width]: https://github.com/eclipse-sumo/sumo/blob/v0_26_0/sumo/src/utils/common/StdDefs.h#L45-L50
[sumo-026-layout]: https://github.com/eclipse-sumo/sumo/blob/v0_26_0/sumo/src/netbuild/NBEdge.cpp#L1263-L1291
[sumo-026-arrival]: https://github.com/eclipse-sumo/sumo/blob/v0_26_0/sumo/src/microsim/MSBaseVehicle.cpp#L312-L338
[sumo-026-arrived]: https://github.com/eclipse-sumo/sumo/blob/v0_26_0/sumo/src/microsim/MSVehicle.cpp#L526-L531
[sumo-026-lane-position]: https://github.com/eclipse-sumo/sumo/blob/v0_26_0/sumo/src/microsim/MSLane.h#L296-L315
[lust-arrival-issue]: https://github.com/illusion-tech/laneflow/issues/1655
[lust-arrival-implementation]: https://github.com/illusion-tech/laneflow/issues/1658
[lust-arrival-cuts]: #lust-arrival-cuts
[lust-lateral-support]: #lust-lateral-support
[lust-seam-study]: https://github.com/illusion-tech/laneflow/issues/1664
[lust-lateral-issue]: https://github.com/illusion-tech/laneflow/issues/1652
[lust-travel-budget]: https://github.com/illusion-tech/laneflow/issues/1668
[lust-lateral-straight]: https://github.com/lcodeca/LuSTScenario/blob/c4bd5bd3751d426d42a9a1749c815e47ea188549/scenario/lust.net.xml#L43455-L43459
[lust-lateral-bend]: https://github.com/lcodeca/LuSTScenario/blob/c4bd5bd3751d426d42a9a1749c815e47ea188549/scenario/lust.net.xml#L45505-L45513
[lust-lateral-connections]: https://github.com/lcodeca/LuSTScenario/blob/c4bd5bd3751d426d42a9a1749c815e47ea188549/scenario/lust.net.xml#L85236-L85242
[lust-vehicle-geometry]: lust-passenger-vehicle-geometry.md
[lust-routing-issue]: https://github.com/illusion-tech/laneflow/issues/806
[adr-0033]: ../adr/0033-digest-role-and-algorithm-selection-authority.md
[xxhash]: https://github.com/Cyan4973/xxHash/blob/e626a72bc2321cd320e953a0ccf1584cad60f363/xxhash.h
[xxh3-review]: https://github.com/illusion-tech/laneflow/blob/e267d4c9eead22d14f7111555a70c70637cd9f04/research/issue-1029-lust-digest/xxh3-review.md
[lust-bevy-population-control]: lust-bevy-population-control.md
[laneflow-lust-converter]: ../../tools/laneflow-lust-converter/
