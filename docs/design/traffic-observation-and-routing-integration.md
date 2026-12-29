+++
schema_version = 1
id = "design-traffic-observation-and-routing-integration"
kind = "design"
status = "accepted"
revised_date = "2026-12-28"
summary = "定义交通观测、动态成本与宿主候选路线接入。"
scope = "宿主按车型静态选路、已提交交通观测的 full/delta/partition 导出、动态成本绑定、候选路线注册、过期语义、#302 切换/快照交互与独立性能验收"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/303", "https://github.com/illusion-tech/laneflow/issues/1288", "https://github.com/illusion-tech/laneflow/issues/1526", "https://github.com/illusion-tech/laneflow/issues/1532", "https://github.com/illusion-tech/laneflow/issues/1539", "https://github.com/illusion-tech/laneflow/issues/1540", "https://github.com/illusion-tech/laneflow/issues/1637", "https://github.com/illusion-tech/laneflow/issues/1904"]
related = ["adr-0020", "adr-0021", "adr-0029", "adr-0033", "adr-0036", "design-borrowed-lane-turns", "design-cross-section-stationing-and-lateral-geometry", "design-participant-profile-set", "design-shared-static-network", "design-traffic-runtime-revision-cutover", "design-traffic-runtime-shared-consumption", "design-traffic-runtime-snapshot"]
+++

# 交通观测与 Routing 接入

<a id="applicability"></a>
## 适用边界与依据

`AllLaneEdges` 复用身份索引顺序，具体枚举合同见正文；修订依据见 #1296。

关联文档：
[`../adr/0020-compiler-owned-static-network-and-static-image.md`][adr-0020]、
[`../adr/0021-traffic-infrastructure-and-host-boundary.md`][adr-0021]、
[`../adr/0029-retire-precompiled-static-route.md`][adr-0029]、
[`../adr/0033-digest-role-and-algorithm-selection-authority.md`][adr-0033]、
[`traffic-runtime-shared-consumption.md`][shared-consumption]、
[`traffic-runtime-revision-cutover.md`][revision-cutover]、
[`traffic-runtime-snapshot.md`][runtime-snapshot]

本文是 #303 已接受的 G1 实现输入。Rust 名称、错误枚举与具体容器布局由 G2 落定；
G2 不得静默改变本文的职责分层、绑定集、时点、失败关闭
和预算口径，发现需要改变时必须返回 G1。

1.0 前的“冻结”只表示当前证据下供实现消费的唯一规范依据，不是不可推翻的铁律，也不是
对外兼容承诺。实现证据、可复现的真实工作负载、产品现实或 #302/#303 接缝若证明本文
错误、过度设计或走了弯路，应先修改本 design/相关 ADR，并在新的 exact head 重新取得
G1；不得为了维护旧文字堆兼容层、双轨或错误实现。

## 1. 产品选择与正本边界

v1 选择**宿主自有 Routing 实现 + LaneFlow 纯契约边界**：

- 不新增 reference `laneflow-routing` 算法 crate；当前仓库没有已经验证的全图算法、
  OD/交通分配产品范围、远程服务部署需求或对应 SLA，不能凭接口想象制造新产品。
- 不新增 LaneFlow 持久化或发布格式。观测批次和候选输入是同进程版本化类型；宿主若
  把 Routing 放到进程外，自行拥有传输格式、认证、重试和兼容，不能把宿主 wire
  宣称为 LaneFlow 制品。LFCA/LFSM/LFSD/LFCP 与 Runtime Snapshot 的格式集合不变。
- `laneflow-runtime` 新增两类边界：从当前已提交状态按请求导出观测；把带完整来源
  绑定的候选边序列和横向交接窗口交给现有唯一路线编译器。
- 动态成本快照及其成本条目载荷由 Routing/出行编排拥有。Runtime 不接收、不保存、
  不解释成本条目；只接收由候选复制的成本快照绑定，以执行修订/时点/过期核对。
- Spatial、Engine Adapter 与 scenario catalog 不拥有观测聚合、成本模型或路线选择。
  Adapter 可以薄转发生命周期命令，但不得在 ECS schedule、位姿提取或表现层隐藏寻路。

四层命令/快照/事件裁决权如下：

| 层级                        | 拥有                                                   | 不拥有                              |
| --------------------------- | ------------------------------------------------------ | ----------------------------------- |
| 宿主应用层                  | 应用业务，例如经济、建筑、人口、收费与游戏规则         | Traffic tick、候选路线内容验证      |
| 出行与交通编排层            | 出行需求、出发时刻、目的地、路线选择、调用方随机流     | 静态路网或车辆推进正本              |
| Routing service（宿主实现） | 观测消费、成本模型、动态成本快照、候选边序列与交接窗口 | 参与单元 fixed tick、Runtime 路线表 |
| Traffic Runtime             | 已提交观测事实、候选内容验证/注册、路线与车辆执行      | 全图寻路、成本政策、需求与选择策略  |

`register_route` 仍是唯一出现记录编译器：场景 catalog 可继续把同修订共享静态路网边序号
直接交给它；Routing 候选入口只是在它之前增加稳定标识解析和来源绑定校验，不得
复制第二套连通、机动、门、等待区或准入编译器。

<a id="host-static-routing"></a>
### 1.1 宿主按起终车道和车型静态选路

发车前、同一修订内的静态选路采用方案 2。LaneFlow 在共享静态路网中维护
[单边合法转移查询][static-route-steps]，宿主在固定步进之外决定目的地、搜索算法、成本与
同成本路线的取舍。`SharedTrafficNetwork::route_steps` 提供普通后继与完整机动。
已有规划器可以直接提交自己的显式边序列。

选路查询按 [#1904][issue-1904] 和 [ADR 0036][adr-0036] 接受可选的车体尺寸参数。
给出时按与绑定相同的判定过滤起边、普通后继、机动路径及所经各边，包括起终同边和零内部边机动。
类别和尺寸可以分别省略，纯拓扑搜索须同时省略两项。见[参与者配置集与设计车辆][participant-profile-set] §5.2。

按[借道转弯设计][borrowed-lane-turns] §7，默认保留全部合法候选。明确选择
`RouteDisplayPreference::PreferOrdinary` 时，宿主可用 `TrafficWorld::can_hide_borrowed_route`
比较本世界已登记的两条完整路线，指定机动进口的出现下标、实际车型、停车请求及各登记窗口的
横移试算。两者须保留到进口为止的前缀和从出口开始的完整后缀。替换后从路线起点重查，
包括上游门的下游净空。缺少证据时仍保留两者。灯色和当前排队不参与检查，展示取舍也不改变
显式路线的独立绑定。借道候选目前仅用于隔离验收，生产入口仍拒绝借道。

选择这一边界的原因是 `successors` 同时包含普通后继和机动的各跳。两条机动可以共用
首跳和出口，而只有其中一条允许货车通过。按首跳合并候选会漏掉合法机动，只逐边检查
通行资格又会把禁行机动放行。零内部边机动同样受路径准入限制。[原有宿主验证][issue-1532]
表明外部 Rust 调用方能用底层接口实现这些规则，每个宿主都要重做相同的判定。把判定放回
共享静态路网后，宿主按返回的普通后继或完整机动扩展路线即可。

1. **解析起终点与车型。** 从同一路网修订解析两端的车道图边，从受检配置集取得车型和车体尺寸，
   在该修订中解析车型引用的参与者类别。
   起终边均须在路口内部以外，终点边不得带停止线，行程在终点边出口结束。未知标识和
   不支持的端点单独报告。起终同边时也须确认该边允许这类车辆通行。
2. **选择路线。** 按实际车型选路时，带上参与者类别和车体尺寸，核对当前边、普通后继、完整机动及其所经各边，
   包括用于抵达终点的那条边。宿主把每一步返回的边追加一次，按自己的成本和同成本规则
   选择路线。验证宿主采用整数毫米总长，同长时比较有序边稳定标识的字典序。
3. **解释无解。** 若要区分车型禁行与拓扑不连通，宿主可在带车型搜索无解后，以相同端点
   和转移规则做一次忽略车型的搜索。此时找到路才说明车型禁行。仅使用 `route_steps` 时，
   穷尽后无路表示沿普通后继与完整机动不可达。若行程允许换道，两次搜索还须纳入相应横向交接，
   才能诊断整段行程。单个起边的空迭代器只说明该处没有合法下一步。
4. **注册和绑定。** 同一修订内的静态边序列交给 `register_route`。使用已提交观测或动态
   成本快照的候选走 §4 的 `register_candidate_route`。宿主选定横向交接时，在边序列中相邻放入源、目标出现，附上所选物理窗口；可登记的交接目标与静态允许站位由[交接目标查询][handoff-targets]给出。Runtime 在注册时校验窗口、完整机动及其
   出现记录，绑定时检查实际车型、可达后缀、车身摆放及等待区存储跨度。宿主保留命令的具体错误。
   例如，已注册路线在生成时可能因车尾落在路线未包含的上游边而返回 `EntranceBody(InDomainTail)`。
   车辆长于等待区可用跨度时，绑定还可能返回 `WaitingVehicleTooLong`。

LaneFlow 维护查询与官方接入示例，宿主维护选路策略。#1329 清点公开 API，#1327 裁定 v0.12
Alpha 的支持范围。若 #1331 展示按起终点选路，应直接使用本查询。只演示注册
既有路线的宿主示例可以独立交付。公开分发包、等待区车长与城市规模搜索仍需各自的验证。

## 2. 已提交交通观测

### 2.1 一致性时点与 v1 行形状

导出只在两次 `step` 之间读取一个精确的已提交边界。它不得观察 snapshot(T) 到 T+D
之间的 `next_states`、部分占用重建或中间信号值。导出成功不推进 `tick_index`、
`time_ms`、命令游标、事件游标或下述观测状态序号。

`tick_index` 不是已提交状态的完整版本：`spawn_vehicle`、`replace_completed_vehicle`、
`park_vehicle` / `leave_parking` / `despawn_vehicle` 等生命周期命令可在同一 tick 内改变
观测事实。因此每个活动世界还
维护一个只在当前世界世代/观测 stream 内单调递增的
`ObservationStateSequence(u64)` / `observationStateSequence`：成功 `step` 以及每个会改变 v1 观测行的成功生命周期
提交各推进一次；失败、只读查询、导出和不影响 v1 行的路线表变更不推进。安装、
恢复或成功切换建立新 stream 时从该 stream 的初始值重新开始，旧 stream 的序号
不得跨世界世代比较。初值为 `0`，推进使用 checked `+1`；耗尽时本应改变观测行的
命令/step 失败且已提交世界不变，不得用饱和、回绕或仅看 tick 代替严格单调语义。

v1 每条物理 `LaneEdge` 行冻结为：

| 字段                       | 语义                                                                                         |
| -------------------------- | -------------------------------------------------------------------------------------------- |
| `laneEdgeStableId`         | 当前共享修订中 `EntityKind::LaneEdge` 的 `StableId128`                                       |
| `frontVehicleCount`        | 前保险杠当前落在该边上的 `Active` 车辆数；Parked/Completed 不计                              |
| `occupiedLengthMm`         | 所有 `Active` 车身在该物理边上已提交半开占用区间的并集长度；跨边片段分别计，同边重叠不重复计 |
| `frontSpeedSumMmPerSecond` | 上述前保险杠归属车辆的已提交 `speed_mm_s` 之和                                               |

前保险杠的边归属跟随车辆正本路线 occurrence，而不是另做几何猜测：当前
`route_edge_index` 指向哪条边，`frontVehicleCount` 与 `frontSpeedSumMmPerSecond`
就归哪条边。hop 被拒且 `progress_mm == edge_length` 时仍归旧边；hop 成功后
`route_edge_index` 已切到下一边且 `progress_mm == 0`，归新边；Active 车辆到达最后
一边端点后，在生命周期明确把它变为 Completed 前仍归最后一边。

三项数值分别用 checked `u32/u64/u64` 累加；溢出整批失败且不推进导出 session。
Routing 用边长与这些整数自行派生密度、平均速度或成本，不把浮点除法、舍入或成本
政策倒灌进 Runtime。当前 `TrafficWorld` 没有动态封闭/overlay 裁决权，因此 v1 不伪造
`closed` 行；#237 或后继若生产化 runtime overlay，须先回到 G1 扩展观测行。

三项聚合必须从同一个 `observationStateSequence` 的已提交 `VehicleState`、路线和
占用区间求值。当前步进求解用的私有 `OccupancyIndex` 在 snapshot(T) 上重建后才提交
T+D 状态。导出 T+D 的观测时，从 T+D 已提交的车辆和路线重新计算占用区间。
现行两遍扫描的取舍见 §7.4。

完整基线对所选边**逐边出行，包含全零行**，按 `laneEdgeStableId` 升序规范排列。
增量也按同序排列；值从非零变零时必须显式发全零行，不使用删除或 tombstone 语义。

每批头至少携带：封闭 `bindingVersion`、#302 世界身份/世界世代组成的
`ObservationStreamBinding`、
`NetworkRevisionId/networkRevisionDerivationVersion`、`selectionDigest`、full/delta kind、
base/current delivery sequence、tick 与
`observationStateSequence`、精确 `entryCount`。
批次另报告 `logicalBytes`（`size_of::<CommittedTrafficObservationBatch>() +
rows.len() * size_of::<CommittedTrafficObservationRow>()`）和 `retainedBytes`（同式把
`len` 换成实际 `capacity`）；session 对自身结构和 selection / ordinal map / baseline
三组缓冲按同一规则报告。它们是当前实现版本的精确资源观测，不是跨语言编码或稳定
ABI；所有乘加 checked，不能把 logical rows 冒充 retained capacity。

### 2.2 分区选择

观测分区是调用方声明的逻辑选择，不是 `RuntimeExecutionPlan` 的 worker/partition：

- `AllLaneEdges`；或
- 当前修订下按 `StableId128` 升序、无重复、非空的显式 LaneEdge 集合。

创建导出 session 时，Runtime 用 `SharedIdentityIndex` 一次性解析并验证选择，计算带
域分隔版本的 BLAKE3-256 `selectionDigest`（类型 `ObservationSelectionDigest`）。摘要
输入精确为 `"laneflow:runtime-observation-selection:v2\0" || entryCount:u64-le ||
laneEdgeStableId[0..N]:raw-16-bytes`；`AllLaneEdges` 与内容完全相同的显式选择得到相同
摘要，不把选择表达方式伪装成内容差异。该摘要按 ADR 0033 属于内部完整性摘要：只由
Runtime 产生和重算，宿主只做相等比较或把 32 字节原样写入其他摘要的输入（#1044 由
SHA-256、`v1` 前缀更换）。未知标识、错误实体 kind、重复或不规范排序
失败关闭，不留下 session。选择在 session 生命周期内不可变；调用方要换分区必须
新建 session 并先取完整基线。禁止把执行计划分区编号、dense ordinal 或几何包围盒
解释规则写进该契约。

### 2.3 导出 session、full 与 delta

语义 API（不承诺最终 Rust 拼写）：

```rust
TrafficWorld::open_observation_export(
    selection: ObservationSelection,
) -> Result<ObservationExportSession, ObservationError>;

TrafficWorld::export_observation(
    session: &mut ObservationExportSession,
    mode: FullOrDelta,
) -> Result<CommittedTrafficObservationBatch, ObservationError>;
```

session 是调用方持有、Runtime 签发且字段私有、无公共构造器的
`ObservationExportSession`，绑定：#302 同一世界身份/世代、当前
`NetworkRevisionId` / `networkRevisionDerivationVersion`、`selectionDigest`、观测
stream 身份、上一成功 delivery sequence / `tick` / `observationStateSequence` 与
上一行值。它不进入世界确定性状态。

每个活动世界世代只有一个观测 stream。字段私有的 `ObservationStreamBinding` 以世界
身份和 `WorldGeneration` 共同标识该 stream。`world_id()` 返回
`laneflow_runtime::WorldId`，见[具名安装设计][named-world-install]。
下文摘要原像中的 `worldId:u64-le` 始终编码该身份的小端八字节。
`ObservationExportMode::{Full, Delta}` 进入同一
`export_observation` 入口；新 session 首次 delta、旧世代/revision session、delivery
sequence 耗尽、聚合/资源算术溢出和分配失败全部失败关闭且不推进 session。

- 新 session 第一次只允许 `Full`。成功批次 `sequence = 0`，并成为下一增量的
  精确基线；full 的 base 字段必须缺失，不用零值伪造 base。
- `Delta` 只与该 session 上一次**成功**批次比较；批次头携带
  `(baseSequence, baseTick, baseObservationStateSequence, sequence, tick,
  observationStateSequence)`。消费者只能严格连续应用，缺批、重排、重复或 base
  不匹配必须丢弃局部结果并重新取 full。
- 调用方可随时显式 `Full` 重置基线；新的 full 递增 sequence，不复用旧基线身份。
- 同一已提交 tick 可重复导出：若中间没有观测相关提交，连续 delta 可以是零行，
  `observationStateSequence` 不变但 delivery sequence 仍唯一递增；若同 tick 内发生
  生命周期提交，则状态序号必须递增并按新状态计算变化行。批次
  `(tick, observationStateSequence)` 不得早于 base。
- 输出分配/容量、checked 算术或任何行构造失败时，不返回部分批次、不更新 session。

观测导出节奏完全由宿主调用决定。Runtime 不按墙钟自动调度，不为“以后可能导出”
在每个 tick 维护全网副本或变更日志。full/delta 都在显式导出调用内从一个已提交状态
求值；delta 减少跨边界条目与字节，不承诺免除当前状态扫描。多个消费者各持独立
session，不能共享并竞争一个隐式全局游标。

## 3. 动态成本快照

动态成本快照是 Routing service 拥有的不可变对象。LaneFlow 冻结其候选来源绑定，
不冻结成本条目 payload、算法或宿主 wire。每份快照至少提供：

| 字段                                                     | 契约                                                                                                                |
| -------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `bindingVersion`                                         | 本绑定封闭版本；未知值拒绝                                                                                          |
| `worldIdentity` / `worldGeneration`                      | 与观测 session 相同的 #302 `worldBinding` 世界身份及活动聚合世代；不复制其基线命令/事件游标                         |
| `networkRevisionId` / `networkRevisionDerivationVersion` | 从所消费观测原样复制                                                                                                |
| `observationTick` / `observationStateSequence`           | 形成成本的共同已提交 tick 与该 tick 内精确观测状态序号；多分区输入必须同世界、同世代、同修订、同 tick、同状态序号   |
| `observationSetDigest`                                   | 按 stream/delivery sequence/selection digest 规范排列后形成的观测输入集合摘要；不能把不同状态序号的分区拼成一份成本 |
| `costModelId` / `costModelVersion`                       | 宿主拥有的不透明模型身份与封闭版本，只做精确相等比较                                                                |
| `validThroughTick`                                       | 最后允许候选注册的已提交 tick（含）；必须 `>= observationTick`                                                      |
| `entryCount`                                             | Routing 接收并验证的精确成本条目数                                                                                  |
| `exactByteLength` / `snapshotSha256`                     | 宿主成本 payload 的精确字节数；摘要以域分隔版本前缀覆盖除自身外的上述绑定字段及 exact payload                       |

宿主不透明成本模型键为
`CostModelKey { modelId: CostModelId, modelVersion: u32 }`；`modelId` 是宿主所选模型
身份的 32 字节不透明标识，由宿主产生，Runtime 只做精确相等比较，不规定其产生算法，
也不证明来源或可信性。它不是 LaneFlow 摘要，ADR 0033 的角色划分不适用。形成成本前，
宿主通过
`bind_observation_set` 把一个或多个实际成功的观测批次降低为字段私有的
`ObservationSetBinding`。该入口逐项拒绝不同 stream、修订/派生版本、tick 或状态序号，
再按 `(worldId, worldGeneration, deliverySequence, selectionDigest)` 升序规范化；完全相同
的输入绑定重复出现也拒绝。`observationSetDigest`（类型 `ObservationSetDigest`）为
BLAKE3-256，与 `selectionDigest` 同属内部完整性摘要（#1044 由 SHA-256、`v1` 前缀
更换），精确输入为：

```text
"laneflow:runtime-observation-set:v2\0"
|| inputCount:u64-le
|| repeated(
     worldId:u64-le
     || worldGeneration:u64-le
     || deliverySequence:u64-le
     || selectionDigest:32 raw bytes
   )
```

`snapshotSha256` 为 SHA-256，按 ADR 0033 属于互操作摘要：外部重算方是宿主 Routing 的
成本快照接收方，它可以位于进程外、使用 Rust 以外的语言，按下列原像独立计算并核对；
Runtime 只携带该值，不重算、不比对。原像中的 `observationSetDigest` 与 `costModelId`
按 32 字节原样写入，接收方无需知道其产生算法。精确输入为：

```text
"laneflow:dynamic-cost-snapshot:v1\0"
|| bindingVersion:u16-le
|| worldId:u64-le
|| worldGeneration:u64-le
|| networkRevisionId:32 raw bytes
|| networkRevisionDerivationVersion:u16-le
|| observationTick:u64-le
|| observationStateSequence:u64-le
|| observationSetDigest:32 raw bytes
|| costModelId:32 raw bytes
|| costModelVersion:u32-le
|| validThroughTick:u64-le
|| entryCount:u64-le
|| exactByteLength:u64-le
|| exact payload bytes
```

这些摘要规则是同进程 contract 的规范输入，不新增 LaneFlow wire 或发布格式。
`selectionDigest` 与 `observationSetDigest` 的算法更换由各自的域分隔前缀版本区分，
摘要长度仍为 32 字节，因此观测批次与动态成本绑定的 `bindingVersion` 均不递增。

过期策略只使用 fixed tick：候选在 `currentTick < observationTick` 时是“来自未来”，
在 `currentTick > validThroughTick` 时过期；两者都失败关闭。在同一活动世界世代/
观测 stream 内，无论两个 tick 是否相等，只要当前 `observationStateSequence <` 绑定值，
该组合就不可能已被导出，必须按“来自未来或损坏来源”拒绝。状态序号证明成本的
多分区输入来自同一精确状态，不另发明 `validThroughStateSequence`；形成成本后的
同 tick 生命周期提交不会绕过或缩短宿主显式选择的 fixed-tick 有效窗。没有墙钟、
默认宽限、自动刷新或“版本较新即可”语义。`validThroughTick` 由成本模型/出行编排
在构造快照时显式决定并被摘要绑定，Runtime 不暗设产品政策。

`snapshotSha256` 证明候选引用的是哪份绑定 + payload，不授予信任或迁移权限。Routing
receiver 必须先核对调用方容量上限与 exact bytes，再解析/分配/哈希，并验证实际
条目数；Runtime 不重复解析成本 payload。调用方本就拥有路线选择权，伪造成本只能
产出一个仍须通过 Runtime 完整内容验证的候选，不能绕过静态安全规则。
候选是否确由该 payload 算出、候选边是否被成本条目覆盖，由 Routing receiver 在
产出候选前证明；Runtime 不复刻成本解析/算法来做第二预言机。

## 4. 候选路线注册

Routing 候选入口的语义输入为：

```rust
struct CandidateRouteInput {
    cost_snapshot: DynamicCostSnapshotBinding,
    lane_edges: Box<[StableId128]>,
    handoffs: Box<[StableRouteHandoffWindow]>,
}

TrafficWorld::open_routing_admission(
    cost_model: CostModelKey,
) -> RoutingAdmissionSession;

TrafficWorld::register_candidate_route(
    admission: &RoutingAdmissionSession,
    input: CandidateRouteInput,
) -> Result<RouteHandle, CandidateRouteError>;
```

普通路线的 `handoffs` 为空。宿主展开一次横向交接时保留源边和目标边各自的出现，
用 `source_index` 定位相邻的一对（第 `i` 和 `i + 1` 项）。窗口随附边界所有者种类与稳定标识、
按走廊参考方向排列的左右成员稳定标识，以及整数毫米站位闭区间。重复经过相同的两条边时，
每次交接各用自己的下标，窗口按下标严格递增。普通后继和路口机动仍按原拓扑展开。
登记窗口后，车辆在执行拍另行申请横移，按当拍车型、几何与交通条件裁决。窗口定位规则见[横断面设计 §4.1][route-handoff]。

G2 将 `open_routing_admission` 落为不可失败：它只复制当前世界/世代/修订与定长模型键，
不分配、不解析，也不在 Runtime 留隐式 session 状态；为不存在的失败原因保留 `Result`
只会形成空壳错误合同。

`RoutingAdmissionSession` 是 Runtime 签发、调用方持有的不可伪造能力，绑定当前
世界身份/世代、修订和调用方显式选择的 `(costModelId, costModelVersion)`；它不保存成本
payload，也不进入 Runtime Snapshot。模型升级必须开新 session，不存在“较新版本兼容”。

Runtime 按下列顺序失败关闭，任一失败不占路线槽、不留下 compiled occurrence：

1. O(1) 预检空序列、候选边数和 checked 大小；在解析/compiled 分配前按下文统一
   `route_edge_occurrence_capacity` 核对本次边出现记录数。候选入口可以提早返回同一错误，
   但最终规范检查必须在 direct/candidate/cutover/restore/replay 共用的注册/编译路径
   内完成。
2. 核对 `bindingVersion`、世界身份/世代、修订标识/派生版本、观测
   tick/state sequence/set digest、条目数/bytes/digest 字段完整且自洽；成本模型
   身份/版本必须与 admission session 精确相等。
3. 按 §3 比较当前已提交 tick 与 `[observationTick, validThroughTick]`；在同一活动
   世界世代/stream 内，无论 tick 是否相等，都拒绝大于当前值的
   `observationStateSequence`。
4. 用当前修订 `SharedIdentityIndex` 把每个 `LaneEdge StableId128` 解析成当前 dense ordinal；
   未知标识或错误 kind 拒绝。修订相等不能跳过这一步。
5. 在当前修订解析窗口的所有者和左右成员，按出现下标绑定到源边和目标边，
   重验两侧映射与物理区间。普通段共用现有路线编译器，检查连通、机动、门与等待区、
   端点及溢出。遗漏非连通横移的窗口、成员错配或下标无效均拒绝整条路线。

重复边允许，语义与 ADR 0029 的 `register_route` / snapshot 路线序列一致。候选成本
payload 不进路线表。注册成功后，候选成为普通每世界 `Route`：成本过期不会让已注册
路线或行驶中车辆突然失效；未使用路线由调用方显式 `remove_route`。新的 spawn 仍按
现行 `(ParticipantClass, Route)` 做后缀准入，不把成本模型当安全准入。

同修订场景 catalog 的 `register_route(LaneEdgeOrdinal...)` 继续存在，服务已绑定同一
根的本地数据；它不能接收 `StableId128`、revision/tick/model 自报字段，也不能被
包装成隐藏 Routing。跨观测/成本边界的候选必须走本节严格入口；两类入口最终消费
同一条路线容量和编译合同。

### 4.1 统一路线边出现记录容量

当前唯一 `compile_route` 会按输入长度物化边序列、后缀距离、分段坐标、hop、下一
受控转换等多组 O(n) 热表。候选入口若独有边数上限，direct `register_route`、恢复或
回放就能绕过同一资源合同；物理 LaneEdge 数也不能作为上限，因为路线允许重复边。

#303 G1 已接受合同因此给 `WorldConfig` 增加语义容量
`route_edge_occurrence_capacity`：它统计本世界全部**存活动态路线**有序边序列的
`edges.len()` 总和，每个重复 occurrence 都计一次。`register_route` 的唯一共享路径在
任何 compiled 分配前，以 checked 算术核对「当前已占用 + 本次输入」；direct、
candidate、cutover target 重绑、snapshot restore 与 replay 一视同仁。`remove_route`
成功后释放对应计数；注册失败、移除失败和切换放弃都不改变计数。恢复时快照路线总
occurrence 超过恢复配置则整次恢复失败关闭。

该容量不是共享静态路网物理边数，不是单条路线的产品长度政策，也不恢复已删除静态路线
出现记录的 `1920` 历史预算。单条路线只要不超过本世界剩余 occurrence 容量，仍可合法
重复边；G2 必须在同一共享路径实现 max/max+1、checked 溢出与分配失败零部分提交，
并以具名 Routing 工作负载登记配置值和 retained memory 证据。

`route_edge_occurrence_capacity` 的语义保持为边 occurrence，不能拿它隐式支付一条
边可能展开出的多个冲突通行段。#283 的
[`traffic-runtime-conflict-occurrence.md`][conflict-occurrence] 另设
`route_conflict_occurrence_capacity`；两个计数由同一注册提交点原子维护。

`WorldConfigInput` 要求调用方显式填写 `route_edge_occurrence_capacity: u64`。
活动总量计数器同为 `u64`。
空序列、路线槽容量、边 occurrence 容量依次预检；后两者分别返回
`RouteError::CapacityExceeded` 与 `RouteError::EdgeOccurrenceCapacityExceeded`，checked
加法不可表示与 max+1 共享后一个错误。仓库既有测试/证据 fixture 迁移时显式使用 `1_024`
只表示该 fixture 的配置 provenance，不是产品默认值或单条路线限制。G2 第二
该任务已将 compiled-route 的所有已知长度热表改为 `try_reserve_exact` 预留；任一预留失败
统一返回 `RouteError::AllocationFailed`，并由确定性失败注入覆盖「首次预留」与「部分热表
已物化」两个边界；两者都不提交路线槽、活动路线数、边 occurrence 计数或空闲表。
同修订 cutover 对 target 修订重编译路线时复用同一 `compile_route`；其热表预留失败映射为
`CutoverError::StagingAllocFailed`，并以确定性失败注入验证旧修订、来源、路线、车辆与
占用保持可继续步进的原子放弃状态。

## 5. 与 #302 切换、快照和回放的接缝

- **切换准备期**：对外观测只来自仍活动的旧聚合。候选世界不可见，不导出“新修订
  预览观测”。在旧世界成功注册的候选路线已经成为路线生命周期变更，必须进入 #302
  迁移增量日志并在 target 修订重绑/重验证；失败则整个切换失败关闭。
- **切换提交**：成功原子切换后，世界世代递增、观测 stream 与其
  `observationStateSequence` 同界重建；旧观测/admission session、未注册候选及旧修订
  成本绑定全部 stale。调用方须在新修订开新 session 并先取 full。已经注册的
  `RouteHandle` 按 #302 逻辑恒等迁移保持有效，不因成本来源过期被撤销。
- **切换放弃**：旧 session 与旧修订候选继续按原 tick 窗口工作；不得仅因出现过候选
  根而换 stream 身份。
- **保存/恢复**：观测/admission session/基线、动态成本快照、未注册候选和成本 provenance 都是
  调用方/派生交付状态，不进 Runtime Snapshot。已注册路线保存快照局部 ID、按行进顺序排列的边稳定标识和有序交接窗口。任何恢复（含同修订）建立新世界世代/观测 stream
  并从新 stream 的初始 `observationStateSequence` 开始；恢复前的 session 与候选不得
  复活。成功切换递增世界世代，放弃不递增。
- **回放**：观测导出不是输入命令，不改变确定性状态摘要；
  `register_candidate_route` 是带观测/成本/admission provenance 的派生准入请求，
  **不是**耐久回放命令。候选成功注册后，宿主命令序列只记录规范化的已准入路线
  注册命令：宿主自有耐久路线 ID、当时的
  `networkRevisionId/networkRevisionDerivationVersion` 与有序 LaneEdge `StableId128`
  序列，以及 §4 的全部交接窗口。它不记录世界世代、观测 stream/tick/state sequence、admission session、成本
  模型或成本摘要。检查点后重放时，宿主先核对当前修订绑定，Runtime 再以
  `SharedIdentityIndex` 解析稳定标识、消费 §4.1 同一容量并进入唯一
  `compile_route`/`register_route` 路径，把新 `RouteHandle` 回映到耐久调用方 ID；
  不重新执行 Routing，也不把已 stale 的成本绑定伪重绑到新世代。跨修订恢复若命令
  绑定与当前修订不同，只能经 #302 受信任迁移策略显式迁移稳定引用，否则失败关闭。

  G2 的 Runtime 实现接缝是
  `register_admitted_route(AdmittedRouteRegisterInput) -> Result<RouteHandle, ...>`：输入携带
  `networkRevisionId/networkRevisionDerivationVersion`、有序 LaneEdge `StableId128` 和稳定窗口。宿主
  耐久路线 ID 留在宿主命令序列，并用返回的新句柄回映。该同进程 Rust 输入没有独立
  wire/version 轴；若宿主持久化命令，由宿主拥有其容器版本。快照中的已准入路线可通过 `CapturedRoute::edges()` 和 `handoff_windows()` 读回这两组有序数据。

## 6. Adapter、Spatial 与 scenario 影响

- `laneflow-spatial` 不依赖观测或 Routing 类型；`committed_pose_sources()` 也不升级
  为交通观测，因为它按车辆输出、为位姿采样服务，不具备边聚合/full/delta 语义。
- `laneflow-bevy` 若暴露新入口，只能像现有 `register_route` 一样薄转发；默认 schedule
  不自动导出、不运行成本模型、不在 ECS component 中缓存另一份路线正本。
- 走廊场景目录 0.5 仍使用示例层预定边序列，可直接 `register_route`。若场景需要
  动态改道，必须由上层系统消费正式观测并走候选入口，不能在 scenario policy 中读
  pose 后静默选路。
- Adapter 只消费成功注册后的 `RouteHandle` / 车辆位姿；不得根据 cost digest、观测
  序号或 revision 自行判定路线安全。

## 7. 资源边界与独立 Gate

度量沿 `LF-P100-REF-01` 同机描述性基线；G2 登记首轮数值。1.0 前预算可依据可复现的
实现、工作负载和产品证据收紧、放宽或重构；每次变化必须说明原判据为何不再成立、
更新同一事实来源，并在影响实现合同或验收结论时返回 G1，不能在 G2 静默改口径。所有
条目数、exact bytes、累计分配、峰值 retained bytes（或由累计分配导出的同等保守
上界）、墙钟与 tick 间隔干扰同时报告，不能用单个平均耗时代替。

`LF-P100-REF-01` 只冻结参考机器，不是 workload。每个正式 case 必须绑定可重放的
workload ID、source commit、路网/状态/selection digest、车辆规模与 lifecycle mix、
seed、`WorldConfig` provenance、fixed-step 输入序列、导出 cadence、warm-up、样本/round
规则和 candidate/oracle 边界。观测 full/delta 优先复用
[`core-runtime-performance-baseline.md`][performance-baseline] 的
`LF-SYNTH-v2` W1–W4；新增 Routing 专用拓扑或成本 payload 时使用新的具名 workload，
不把“典型”“长路线”当作可重放身份。

| 边界                   | 必测任务                                                                    | 必过不变量                                                                         |
| ---------------------- | --------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| observation full       | All + 显式 1%/10%/100% 分区；零车、稀疏、一万/十万车辆；W1–W4 适用任务      | entryCount 等于选择边数（含零行）；失败零 session 推进                             |
| observation delta      | 0%/1%/10%/100% 行变化；同 tick 零行/生命周期提交；值归零                    | exact changed entries/bytes；严格 base/state 链；无导出时 tick 零新增观测工作/分配 |
| dynamic cost receive   | 合法 payload、length/count/digest 各类错配、上限+1、未知版本                | 容量预检先于解析/分配/哈希；不进入 Runtime tick                                    |
| candidate registration | 1/典型/长边序列；重复边；stale/future/revision/model/identity/topology 错配 | 唯一 route 编译器；direct/candidate 共用 occurrence 容量；失败零路线槽/计数变化    |
| cutover/restore        | prepare 中注册、commit、abort、同修订 restore、跨修订 cutover               | session/candidate 失效矩阵与 §5 精确一致；已注册句柄按 #302 保持                   |
| session retained       | 同 selection 的 1/10 个消费者；1%/10%/100% 选择；open/drop                  | 单 session 与总 logical/retained bytes、open/drop 成本分别报告且按消费者数可解释   |

实现级安全上限必须在读取调用方可变长度数据前从 `WorldConfig`/接收端容量合同取得；
至少覆盖 selection rows、输出 rows、成本 `entryCount/exactByteLength`、全部路线入口
共用的 `route_edge_occurrence_capacity` 和所有乘加溢出。共享静态路网物理 LaneEdge 数不得
冒充路线 occurrence 上限。G2 回写配置值、max、max+1 与不可达值证明。

观测导出与候选注册都是 step 之间的显式调用；允许它们延迟下一 tick，但不允许与
一次 tick 交错或产生半提交状态。无导出调用时，#303 不得新增 per-tick 全网复制、
dirty journal、墙钟任务或 allocator 活动。

### 7.1 `LF-ROUTING-G2-LINEAR-v1` 首轮描述性证据

2026-08-28，G2 以 source commit
`67c4cf2e89f7cef66b3ad6f2892fe8a261b6199d` 在当前
`LF-P100-REF-01` 物理机运行首轮具名 Routing case。机器按当前规范
`laneflow-p100-hardware-identity-v2` 复核通过；实际环境为 Windows 11 Insider build
29648、交流电/平衡电源计划、Rust 1.98.0 / LLVM 22.1.8。厂商性能模式未登记，因此
即使数值满足本 case 的描述性观察，也不能形成 Product Pass。

工作负载与绑定冻结为：

| 输入                   | 值                                                                                       |
| ---------------------- | ---------------------------------------------------------------------------------------- |
| topology               | seed 303；4096-edge directed linear chain；每边 100 m、13.9 m/s；Spatial omitted         |
| state                  | 0 vehicles；64 × 4 ms warm-up；AllLaneEdges；state sequence 64                           |
| `WorldConfig`          | vehicle 0；route 1；occurrence 4096；worker 1；fixed delta 4 ms                          |
| cost receiver          | binding v1；4096 × (`StableId128` + `u64-le`)；98304 exact bytes；上限恰为该 count/bytes |
| candidate              | 1 / 128 / 4096 edges；输入构造在测量区外；成功注册后在测量区外移除                       |
| allocation protocol    | 插桩 release 独立进程；steady tick 各 32 samples；墙钟不在该进程采信                     |
| wall-clock protocol    | 未插桩 release；3 个 fresh-process rounds；每操作 3 warm-up + 21 measured samples        |
| certification boundary | `Product TBD / Uncertified`；不是 `LF-SYNTH` W1–W4，也不覆盖真实车辆/产品组合            |

可重放身份为：LFCA exact bytes 1311878，artifact
`b65e84e4813d9298ce9d3c5f70abbb05c0ab24027b81b9b7762ef04a8e7119e4`，
`NetworkRevisionId = 5c55b3a80c544717bc912b7a3a5049cde6e7f4f9cd136be2fd214daa91d75861`，
workload manifest `2fb3ece10d5c20ba0394d52dfd5dfdda137a1d3dc8b71869b50e0896cc75c326`，
state `621c4e55ee2ec4e2587debc8d4b122929bc61ae3e3058bd99f855191a2ab8e82`，
selection `07854493ce2896c4b39df07c426fa8d73e558f16efe19cff2f37199a09afd204`，
observation set `2ca476504489ee1aead1484a3312efba95d0f1f2dac6f9a813f51a3d86da1505`，
dynamic cost snapshot
`e2d09babfe471eedb44b4a4b6fbb00b99e01d61667c54f948cf275e340413c19`。
allocation 与 wall-clock 分别使用独立 fixed-input-sequence digest
`405c07b9bd7f879ad8de57f473dc87e1da8e549a7151a5be99e7107d0503e72d` /
`2ab6edd3852bd6b3c7989b8389f8bbf259e4a4a7b6b18c27a96be05fbbf7ed01`。

分配/retained 账本如下。`peak live upper bound` 是测量区累计 allocated bytes 给出的
保守上界；candidate 的 `adjusted live` 把在测量区外分配、在注册时被消费的 caller
输入 bytes 加回，防止把 route retained 误算成较小值。

| 操作                   | allocation / reallocation | allocated / deallocated bytes | live/retained 结果                              | peak live upper bound |
| ---------------------- | ------------------------- | ----------------------------- | ----------------------------------------------- | --------------------- |
| steady tick before     | 0 / 0                     | 0 / 0                         | live delta 0                                    | 0                     |
| observation full       | 2 / 0                     | 327680 / 163840               | batch 164032；session 278720；live delta 163840 | 327680                |
| observation delta zero | 1 / 0                     | 163840 / 163840               | batch 192；session 278720；live delta 0         | 163840                |
| cost receiver          | 0 / 0                     | 0 / 0                         | live delta 0                                    | 0                     |
| candidate 1 edge       | 8 / 0                     | 40 / 32                       | adjusted live after registration 24             | 40                    |
| candidate 128 edges    | 12 / 0                    | 11216 / 4096                  | adjusted live after registration 9168           | 11216                 |
| candidate 4096 edges   | 12 / 0                    | 360400 / 131072               | adjusted live after registration 294864         | 360400                |
| steady tick after      | 0 / 0                     | 0 / 0                         | live delta 0                                    | 0                     |

墙钟表中 p50/MAD/p95/p99 均先逐 round 计算、再取三个 round-level 值的中位数；
`worst` 是全部 63 个 measured samples 的最大值。单位均为 ns。

| 操作                   | p50 median | MAD median | p95 median | p99 median | worst   |
| ---------------------- | ---------- | ---------- | ---------- | ---------- | ------- |
| steady tick before     | 19300      | 0          | 19500      | 27400      | 196000  |
| observation full       | 153500     | 10400      | 165700     | 180900     | 247200  |
| observation delta zero | 52500      | 100        | 56900      | 59600      | 196700  |
| cost receiver          | 99900      | 100        | 118500     | 122700     | 147100  |
| candidate 1 edge       | 1000       | 0          | 1100       | 1100       | 1100    |
| candidate 128 edges    | 26300      | 200        | 33700      | 35700      | 53800   |
| candidate 4096 edges   | 821000     | 4200       | 841300     | 1082700    | 3905400 |
| steady tick after      | 19100      | 100        | 19200      | 19600      | 23600   |

证据支持的结论仅为：无显式 #303 调用时，零车稳态 tick 前后保持 0 allocation / 0
reallocation；receiver 在 exact count/bytes 预检后零分配；candidate 的 retained 与墙钟
随 1/128/4096 edges 呈可解释扩展。4096-edge 最坏单样本 3.9054 ms 虽低于本 fixture 的
4 ms quantum，但它是 OS/tail 可见的描述值，不构成产品预算或 SLA。显式调用可能以自身
墙钟延迟下一 tick，但测试前后状态与分配不变量证明其不与一次 tick 交错，也未留下持续
allocator 工作。

完整环境、配置、逐 round raw samples、分配账本与复现命令登记在
[#521 raw evidence comment][pull-521-comment]。
该不可变 PR 证据与 source commit 配对，闭合 §7 的首轮具名描述性测量；真实 snapshot
restore/replay 消费仍由 #512 后续集成验证，不能由本 case 替代。

上述身份与数字只绑定首轮 source commit 与当时的输入，不随现行实现改写。首轮
workload manifest 记录的编译配置 `p100-initial-v1` 及其暂存上限已按 ADR 0035 退役。
现行入口（[#1288][issue-1288]）改用 `LF-COMP-SINGLE-NETWORK-10K-STABLE-ENTITIES`，
并分开两类摘要：来源参数摘要只覆盖编制输入（工作负载、种子、拓扑、边长与限速）；
运行 manifest 另外记录成功编译实际采用的配置档与其余运行选择，配置档从编译结果
读取。现行入口的 `NetworkRevisionId`、制品摘要与 manifest 摘要按实际运行结果登记
在 #1288，不替换首轮记录。恢复可运行只验证入口贯通，不构成新的正式测量；新的
正式数字只在按 §7 协议完成测量后登记。

常规测试 `routing_g2_fixture` 在默认测试流程中复用完整的 4,096 边 fixture，覆盖编译、
发射后检查、共享修订构建、世界安装、全量观测、成本接收与候选注册移除。两个证据
入口仍默认 ignored，以 release 独立进程手动运行。

### 7.2 `LF-ROUTING-CANDIDATE-LFSYNTH-v1` 首轮确定性证据（#1267）

本节历史表格中的 L1 使用固定过渡边。动态交接 L1 的候选携带物理窗口，工作负载与本节及 §7.3 的历次 L1 数字分别核验。

2026-11-05，#1267 在 §7.1 登记的同一 P100 参考物理机（硬件未变更，
未重新执行硬件身份规范复核）上，以 LF-SYNTH-v2 正式输入交付候选准入
三路径集成证据与确定性计量（实现提交为 main 上的 `e5bb741f`。取证运行的是 PR 分支提交 `bbc2665f`，合并队列 rebase 后得到 `e5bb741f`；两者的 `crates/laneflow-runtime/tests` 逐字一致，其余差异只有 #1278 在 `cfg(test)` 下的改动，不进入集成测试二进制）。
实际环境：Windows 11 Insider build 29698、交流电/平衡电源计划、
Rust 1.99.1（58cf8f9c3）/ cargo 1.99.1、单测试线程。计量类别按 §5.1：
条目数、exact bytes、分配、retained 属不敏感类，本节数字可采信；墙钟
与 tick 间隔干扰属负载敏感类，按维护者 2026-11-05 裁定分离到 #1279，
须在 #1282 冻结验收提交后的安静窗口运行；该两维由 §7.3 登记，与本节合起来
满足 §7 的计量义务。

工作负载族为 `LF-ROUTING-CANDIDATE-LFSYNTH-v1`，每个正式身份目录一个
case。身份选择（维护者 2026-11-05 裁定：W2 规模对 + L1 换道族）：

| 身份             | 边   | state 路线 | state 路线边 | 车辆（active/parked） | 典型/长候选 | occurrence 余量 |
| ---------------- | ---- | ---------- | ------------ | --------------------- | ----------- | --------------- |
| `10000-W2-16-a`  | 800  | 400        | 800          | 10000（10000/0）      | 2 / 2       | 12              |
| `100000-W2-33-a` | 8000 | 4000       | 8000         | 100000（100000/0）    | 2 / 2       | 12              |
| `10000-L1-16-a`  | 808  | 401        | 805          | 10002（7502/2500）    | 2 / 5       | 17              |

工作负载与绑定冻结为：

| 输入                   | 值                                                                                                                                                                                             |
| ---------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| topology               | LF-SYNTH-v2 正式身份目录；`verify_directory` 重编译逐字节比对通过（输入锚定提交 `8b05abce`，其后 generator 未变更）                                                                            |
| state                  | 全部 state 路线 `register_route`、全部车辆 spawn（L 族换道者开放入口、parked 车显式车位）；64 × delta 热身；AllLaneEdges                                                                       |
| `WorldConfig`          | vehicle = state+2；route = state+12；occurrence = state + max(2×长候选边数+7, 12)；conflict 与 harness 安装同式（W=0、L=max(2×簇数,16)）；worker 1                                             |
| cost receiver          | binding v1；全边 ×（`StableId128`+`u64-le`）24 B 条目；上限恰为该 count/bytes；容量预检先于解析/分配/哈希                                                                                      |
| candidate              | 1 边（机动完成末端边）/ 典型（中位边数 state 路线）/ 长（最长 state 路线：W=2、L1=5）；register-then-remove，输入构造在测量区外                                                                |
| 拓扑边界               | 输入族为无环短链：重复边在合法路线中不可构造（由合同测试在可控拓扑覆盖），长轴扩展性由 §7.1 的 4096 边 case 承担                                                                               |
| allocation protocol    | 插桩 release 独立进程；每操作 warm-up 丢弃后记 ledger；steady tick 各 32 samples                                                                                                               |
| wall-clock protocol    | 未插桩 release、无计数分配器；入口含干扰配对（显式调用后紧跟被计时 tick，candidate 保持存活越过该 tick）；每操作 3 warm-up + 21 samples、3 个 fresh-process rounds 由 #1279 编排（本轮未运行） |
| certification boundary | `Product TBD / Uncertified`；确定性维度亦仅为描述性                                                                                                                                            |

可重放身份（三身份的 manifest / network revision / workload manifest /
state / selection / observation set / cost snapshot digest 逐身份登记于固定提交中的
[#1267 研究记录][routing-candidate-admission]；三个证据面输出中的
workload manifest digest 逐身份一致，证明绑定同一冻结工作负载）。

三路径集成证据：三身份 `complete=true`。成功路径 27/27/30 个探针
（1/典型/长注册并精确核对边数、路线槽与出现记录的 max/max+1/回填
边界、成本过期后已注册路线存活、delta 批次派生的成本绑定可注册）；
拒绝路径各 13 个探针（空序列、模型失配、跨世界绑定失配、未知标识、
错误实体种类、不连通、stale、路线槽 max+1、出现记录 max+1、接收端
entry/byte 上限+1、exact bytes 失配、digest 失配），逐条精确归类并
断言零路线槽、零出现记录、零观测状态序号变化；不改世界状态的探针
前后世界快照摘要相等。检查点（含一条已注册长候选）恢复后，宿主命令
后缀（规范化 `register_admitted_route`、spawn、三拍推进、重开观测与
准入并注册候选）两侧 6 个对拍点 (command_cursor, tick, state digest)
逐点相等，零分歧。私有字段伪造类失败（绑定版本、会话修订、未来
tick/状态序号、非法时效窗）属合同测试面，真实宿主不可构造，不在
集成面重复。

分配/retained 账本（allocation/reallocation、allocated/deallocated
bytes、logical/retained；candidate 的 adjusted live 把测量区外分配的
caller 输入 bytes 加回）：

| 操作                       | `10000-W2-16-a`                 | `100000-W2-33-a`                   | `10000-L1-16-a`                 |
| -------------------------- | ------------------------------- | ---------------------------------- | ------------------------------- |
| steady tick before         | 0/0、0/0、live 0                | 0/0、0/0、live 0                   | 37/3、84328/480、live +83848    |
| observation full           | 3/0、224000/192000、live +32000 | 3/0、2240000/1920000、live +320000 | 3/0、184688/152368、live +32320 |
| observation delta zero     | 2/0、192000/192000、live 0      | 2/0、1920000/1920000、live 0       | 2/0、152368/152368、live 0      |
| cost receiver              | 0/0、0/0、live 0                | 0/0、0/0、live 0                   | 0/0、0/0、live 0                |
| candidate 1 edge           | 11/0、124/32、adjusted 108      | 11/0、124/32、adjusted 108         | 11/0、124/32、adjusted 108      |
| candidate 2 edges          | 19/0、318/66、adjusted 284      | 19/0、318/66、adjusted 284         | 18/0、310/66、adjusted 276      |
| candidate 5 edges（L1 长） | —                               | —                                  | 25/1、1960/1156、adjusted 884   |
| steady tick after          | 0/0、0/0、live 0                | 0/0、0/0、live 0                   | 0/0、0/0、live 0                |

注：full 的 batch logical/retained 为 192 + 40 × 边数（800→32192、
8000→320192、808→32512 B）；session logical/retained 为 28 × 边数 +
batch logical（22400/224000/22624 B 的选择表）；delta-zero 的 batch
logical 恒为 192 B 且 net 0；成本 payload 为 24 × 边数（19200/192000/
19392 B）。

证据支持的结论仅为：W2 两档规模（一万/十万全 active）稳态 tick 在
本 fixture 的 32 个采样拍内保持 0 allocation / 0 reallocation；L1 在
换道窗口内的稳态拍携带分配（37 alloc、live +83848 B），窗口过后
归零——按描述性观察登记，不构成预算判定；候选注册账本与车辆/边
规模无关（1 边 108 B、2 边 276–284 B 三身份一致），随边数扩展
（5 边 884 B）；receiver 在 exact count/bytes 预检后零分配。墙钟与
tick 间隔干扰见 §7.3。

#### 动态横移 L1 的候选与恢复验证

L1 的正式输入用两条外侧源路线共享中道。每条长候选含四条边和一个毫米交接窗口。
宿主按拍初状态生成申请，热身 64 拍后取全量观测与成本绑定，此时首车仍持有预约。
集成验证检查长候选的边与稳定窗口，保存已准入命令，从冷恢复后的新句柄读回同一出现对，
并核对重新登记候选、执行已准入命令及固定步进后的状态摘要。删除窗口或把窗口移至错误出现时，
候选和重放入口均应拒绝，命令游标、路线容量和已提交状态维持原值。

动态 L1 的 Routing 工作负载 ID 在身份目录名后附 `-route-handoff`。工作负载摘要绑定
正式输入中的窗口与驾驶参数。回执的 `state_digest` 记录热身后完整 LFRS 字节的 SHA-256，
连续与恢复两侧的状态等价使用运行时的 BLAKE3 规范摘要。统计分配和采样耗时时，
宿主准备本拍申请的成本在步进测量区间之外。旧 L1 的固定过渡计量见本节历史表格。

### 7.3 `LF-ROUTING-CANDIDATE-LFSYNTH-v1` 墙钟与 tick 间隔干扰（#1279）

2026-11-06，#1279 在 #1282 冻结的 v0.10 验收提交
`c0045f8f4fabc02335816c3e14d74214c36276af` 上，于维护者批准的安静测量窗口
（`development-gates.md` §5.1）运行 §7.2 冻结表中的三个身份。被测二进制为该提交
干净工作树构建的 release `routing_wall_clock_evidence`（SHA-256
`6ee14ead38339172d62473a6497214658f67a3e8a807aef933cd01b076ad721d`），入口为
`routing_candidate_lf_synth_wall_clock_evidence`，未安装计数分配器。输入与 §7.2
相同，三份 manifest 摘要逐字一致并经 `verify` 重编译比对。

协议沿用 §7.2：每操作 3 warm-up + 21 samples，每身份 3 个 fresh-process rounds，
三身份按轮交错。干扰配对为显式调用后紧跟一次被计时 tick。实际环境为 Windows 11
Insider build 29698、Ryzen 9 9955HX、交流电/平衡电源计划、Rust 1.99.1；厂商性能
模式未登记。窗口前后 CPU 负载采样均在平均 ≤6%、峰值 ≤10% 之内，无废弃轮次。
世界配置 1 个 worker。分类为 `Product TBD / Uncertified`，只作描述性登记。

下表 p50/p95 先逐 round 计算、再取三轮中位数，`worst` 为全部 63 个 measured samples
的最大值，单位 µs；“下一拍”取五种显式调用之后被计时 tick 中 p95 最高的一种。

| 操作                              | `10000-W2-16-a` p50 / p95 / worst | `100000-W2-33-a` p50 / p95 / worst | `10000-L1-16-a` p50 / p95 / worst |
| --------------------------------- | --------------------------------- | ---------------------------------- | --------------------------------- |
| 稳态 tick（前）                   | 1529.1 / 1577.9 / 1641.1          | 16364.3 / 16562.5 / 18068.2        | 1234.4 / 1293.2 / 1427.3          |
| observation full                  | 226.4 / 258.9 / 278.2             | 3360.3 / 3537.3 / 4731.2           | 179.1 / 200.4 / 221.2             |
| observation delta zero            | 225.0 / 230.7 / 252.5             | 3411.6 / 3569.4 / 4968.1           | 180.0 / 185.9 / 238.2             |
| cost receiver                     | 8.6 / 8.7 / 12.7                  | 78.4 / 79.0 / 85.0                 | 8.7 / 8.7 / 13.3                  |
| candidate 1 边 / 典型 / 长（p50） | 0.6 / 0.9 / 0.9                   | 0.6 / 0.9 / 0.9                    | 0.6 / 0.8 / 2.7                   |
| 显式调用后下一拍（p95 最高者）    | 1608.6（候选 1 边后）             | 18139.5（接收成本快照后）          | 1335.9（候选 1 边后）             |
| 稳态 tick（后）                   | 1526.0 / 1570.1 / 2351.6          | 16358.7 / 16997.7 / 19541.6        | 1242.5 / 1343.8 / 1864.7          |

证据支持的结论仅为：候选注册在三个身份上为微秒级且不随车辆规模变化，与 §7.2
的账本一致；10k 两个身份上显式调用后的下一拍与稳态 tick 基本重合；100k 上下一拍
p50 无可见差别，p95 有抬升（接收成本快照后最高，约高 10%），全部 worst 低于
19.6 ms。显式调用以自身墙钟延迟下一 tick，但不与 tick 交错。100k 的 tick 是单
worker 数字，不能与多 worker 整帧结果比较，也不构成产品预算判定。逐操作完整统计、
运行日志与逐 round 原始输出登记在
[#1279 正式记录][issue-1279-record]。

### 7.4 局部选边导出的索引取舍

**裁定：保留按需两遍扫描。** Full 和 Delta 都先遍历已提交的存活车辆，计算所选边上的
占用区间数并预留空间，再遍历一次，累计车头数与速度和、收集区间并按边求并集。
选择外的 Active 车辆仍增加扫描成本。#1337 以 `e1e164f7` 为基线，将一次步进、
可选的 Delta 导出和下一次步进合计为“两拍总耗时”，分别比较 p50 与 p95。

**双缓冲占用索引。** 原型每拍准备备用索引，提交时交换，导出时只查所选边。
在 256 条边、十万背景 Active 车辆、单 worker、两拍之间导出一次的合成负载中，
有车单边的步进后 Delta p50 从 1.078 ms 降至 0.0045 ms，两拍总耗时 p50 却从
32.001 ms 升至 32.192 ms。空单边和无导出的两拍总耗时分别增加 3.3% 和 5.5%。
有车单边的预热后堆驻留与堆峰值均增加 14.17 MiB。全边和等价显式全选的两拍总耗时 p50 分别下降
6.0% 和 4.8%，这项收益限于本次全边负载。原型还触发了预热后的额外分配，
并改变了损坏路线的首错。逐项数据与一致性验证见 [#1337 原型对照][issue-1337-ab]。

**单遍扫描与按路线筛车。** 两张路网各测三轮。十万背景车辆时，单遍扫描在独立
路网有车单边的两拍 p50 下降 1.0%，三轮均更快。共享路网的 253 条背景路线汇入同一主干道，
采样时背景车在各自支路上。
单遍扫描在主干道的两拍 p50 下降 0.1%，p95 从 32.056 ms 升至 36.339 ms，
有车支路的 p50 增加 0.7%。按路线筛车在支路节约 1.3%，主干道增加 1.7%，
无导出时增加 4.8% 并多驻留 1.50 MiB。
单遍扫描的预热后堆驻留与现行实现相同，全边峰值增加约 0.47 MiB。
[两种路网的对照][issue-1337-routes]

**小范围显式选边。** 原型仅对 1–8 条边且不超过全网 1/16 的显式选择启用单遍收集。两张路网
在一万、十万背景车辆下各完成四轮对照。18 种实际走单遍的工况均缩短了步进后
Delta 自身的 p50 和 p95，只有 5 种同时缩短了两拍总耗时的 p50 和 p95。
十万车的 8 边订阅在两张路网的两拍 p95 均下降约 4%，一万车独立路网的空单边
两拍 p95 则从 3.100 升至 3.512 ms，四轮均更慢。这一阈值未能在所测负载下稳定降低端到端耗时。
[小范围显式选择对照][issue-1337-small]

## 8. G2 边界与必测义务

G2 已按 §2 落定完整/增量/分区观测实现：

- `ObservationStateSequence(u64)` 安装/新世代初值 `0`，成功 step 与改变 v1 行的
  Active spawn/replace、park、leave、Active despawn checked 递增；reserve/cancel/rebind、
  parked spawn、Parked/Completed despawn、路线表变更、parking `NoChange`、失败和导出不推进；
- `ObservationStreamBinding` 直接复用世界身份/共同世界世代，不维护第三套 stream
  状态；成功切换与世代递增同界重置状态序号，旧 session stale；
- `AllLaneEdges` 与严格升序显式 LaneEdge 集合在 open 时一次性解析并摘要；full 含
  全零行，delta 严格比较上一次成功基线并显式发送归零行；
- 导出从当前 `VehicleState` / compiled route 重算前杠归属与跨边车身区间并集，不读取
  前一拍 `OccupancyIndex`；所有输出预留可失败，任一失败不推进 session；
- batch/session 的 logical/retained bytes 按 §2.1 的实现内布局函数精确报告。

`AllLaneEdges` 打开会话时直接按共享身份索引已有的 LaneEdge StableId 升序遍历，
再构建选择表、ordinal 映射与选择摘要。显式选择也为全网边序号建立映射。
见[共享静态路网 §6.1][shared-identity-order]。

G2 也已按 §4.1 落定 `route_edge_occurrence_capacity` 的公开配置、计数器与错误拼写，
并复用 #302 的字段私有 `WorldGeneration(u64)`：安装初值 `0`，成功切换 checked
递增并与 root 同界提交，失败/耗尽不变；`WorldBinding` 同时校验世界身份与该世代，
旧描述符即使 origin 相同也会 stale。恢复核对随 #302 快照实现接入。

G2 已进一步落定 `ObservationSetBinding`、`DynamicCostSnapshotBinding`、字段私有的
`RoutingAdmissionSession`、`CandidateRouteInput` 与规范化
`AdmittedRouteRegisterInput`；candidate/replay 都先把稳定标识解析为当前修订 ordinal，
有窗口时按原出现对重绑边界，普通段复用同一编译器。`open_routing_admission`
因无失败原因按事实落为无分配、不可失败入口；candidate/admitted Rust 输入也不新增
无事实依据的独立版本轴。

仅用于 contract/performance 的成本 receiver fixture 以
`u64::try_from(payload.len())` 度量 `exactByteLength`，并由调用方显式提供
`maxEntryCount/maxExactByteLength`；它在解析、分配和哈希前先拒绝 bytes/count 上限，
随后验证实际固定宽度 fixture 条目数与 §3 摘要。该配置是宿主 receiver provenance，
不进入 `WorldConfig`，也不是 LaneFlow 产品默认成本格式。§7.1 已登记具名 Routing
工作负载的 receiver 配置值与首轮 P100 参考机描述性结果；G2 剩余集成边界是 #512 的
真实 restore/replay 消费。若实现证明必须
新增跨进程 wire、`laneflow-routing` 算法 crate、tick 维护 journal、持久化成本
provenance，或无法复用唯一 route 编译器，必须停止并返回 G1。上述清单不穷尽返回
条件：即使未命中枚举，只要实现、实测或真实产品约束证明正本边界、字段、格式选择、
过期政策或预算有误，也必须修正设计，而不是服从错误文档。

#303 不另发明世界身份/世代：观测与 Routing token 必须直接复用上述
`TrafficWorld` / `worldBinding` 的唯一身份、世代字段和失效点，但不把命令/事件
游标复制进 Routing 绑定。
G2 同时交付的最小成本 receiver fixture 仅存在于 `#[cfg(test)]`，让宿主实现验证
length/count/digest 和上限矩阵；该 fixture 不成为 Routing 产品或算法 API。

自动化 contract tests 除 §7 矩阵外至少覆盖：full 首批约束；delta 缺批/重排/重复/
跨 selection 拒绝；全零清除；导出失败 session 不前移；同 tick 生命周期提交推进
状态序号；不同状态序号的分区拒绝拼接；成功跨边 step 后立即导出以及 step 间
spawn/park/leave/despawn/replace 后立即导出；不得复用旧 `OccupancyIndex` 形成混合状态；整数聚合
跨边车身；Parked/Completed 排除；前保险杠在 denied hop、permitted hop 与最后一边
端点的归属；未来/过期边界恰好等于两端时的判定；旧 tick 绑定大于当前值的状态序号
拒绝；修订相等但 StableId 内容非法；cost digest 不授予拓扑信任；direct/candidate/
cutover/restore/replay 在重复边与 occurrence capacity max/max+1 上同义且失败零路线槽/
计数变化；切换成功/放弃与 restore 的 session/candidate 失效；检查点后候选成功注册
只重放规范化已准入路线注册命令、不调用 Routing、不提交旧成本绑定。

[adr-0020]: ../adr/0020-compiler-owned-static-network-and-static-image.md
[adr-0021]: ../adr/0021-traffic-infrastructure-and-host-boundary.md
[adr-0029]: ../adr/0029-retire-precompiled-static-route.md
[adr-0033]: ../adr/0033-digest-role-and-algorithm-selection-authority.md
[shared-consumption]: traffic-runtime-shared-consumption.md
[revision-cutover]: traffic-runtime-revision-cutover.md
[runtime-snapshot]: traffic-runtime-snapshot.md
[route-handoff]: cross-section-stationing-and-lateral-geometry.md#41-从换道意图到一次路线交接
[conflict-occurrence]: traffic-runtime-conflict-occurrence.md
[performance-baseline]: core-runtime-performance-baseline.md
[pull-521-comment]: https://github.com/illusion-tech/laneflow/pull/521#issuecomment-5449994930
[issue-1288]: https://github.com/illusion-tech/laneflow/issues/1288
[issue-1279-record]: https://github.com/illusion-tech/laneflow/issues/1279#issuecomment-6676712976
[issue-1337-ab]: https://github.com/illusion-tech/laneflow/issues/1337#issuecomment-7048846420
[issue-1337-routes]: https://github.com/illusion-tech/laneflow/issues/1337#issuecomment-7049534712
[issue-1337-small]: https://github.com/illusion-tech/laneflow/issues/1337#issuecomment-7050422385
[routing-candidate-admission]: https://github.com/illusion-tech/laneflow/tree/e267d4c9eead22d14f7111555a70c70637cd9f04/research/issue-1267-routing-candidate-admission
[shared-identity-order]: shared-static-network.md#61-sharedidentityindex
[issue-1532]: https://github.com/illusion-tech/laneflow/issues/1532
[static-route-steps]: shared-static-network.md#static-route-steps
[handoff-targets]: cross-section-stationing-and-lateral-geometry.md#handoff-targets
[named-world-install]: traffic-runtime-execution-config.md#named-world-install
[issue-1904]: https://github.com/illusion-tech/laneflow/issues/1904
[adr-0036]: ../adr/0036-participant-profile-set-and-road-design-vehicle.md
[participant-profile-set]: participant-profile-set.md
[borrowed-lane-turns]: borrowed-lane-turns.md
