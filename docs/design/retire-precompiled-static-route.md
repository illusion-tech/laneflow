+++
schema_version = 1
id = "design-retire-precompiled-static-route"
kind = "design"
status = "accepted"
revised_date = "2026-12-28"
summary = "定义移除静态路线后的场景目录与运行时接入。"
scope = "从路网产品删除 StaticRoute 后的制品表、连续身份登记、运行时编译、 走廊场景 catalog 0.5 与每世界路线表形状"
applicability = "#applicability"
related = ["adr-0029", "design-compiler-foundation", "design-example-scenarios", "design-portable-canonical-artifact", "design-route-system", "design-shared-static-network", "design-traffic-runtime-shared-consumption"]
+++

# 退役预编译静态路线

<a id="applicability"></a>
## 适用边界与依据

关联文档： [`../adr/0029-retire-precompiled-static-route.md`][adr-0029]、
[`traffic-runtime-shared-consumption.md`][shared-consumption]、
[`portable-canonical-artifact.md`][portable-artifact]、
[`shared-static-network.md`][shared-static-network]、
[`route-system.md`][route-system]、
[`compiler-foundation.md`][compiler-foundation]、
[`example-scenarios.md`][example-scenarios]

本文是 ADR 0029 的实现级合同。为什么删除见 ADR。旧对象由 exact version 整体拒绝；
现行登记不保留 `StaticRoute` 编号墓碑，也不恢复制品路线。

## 1. 单一路线入口

`TrafficWorld` 安装后没有路线。调用方提交边序号序列：

```text
register_route([e0, e1, …, eN]) → RouteHandle
remove_route(handle)
spawn_vehicle(profile, handle, route_edge_index, progress_mm, speed_mm_s)
```

`RouteHandle` 只有槽位下标与 generation。没有静态种类、没有共享静态路网序号别名。
`remove_route` 不再区分「静态句柄」；stale / in-use / 容量仍然失败关闭。

注册期编译器（`compile_route`）是**唯一**出现记录编译器。
输入是共享静态路网交通视图 + 边序号切片；输出只进入本世界表。共享静态路网不保存路线。

匹配规则与现行动态路径相同，且必须覆盖现行静态 seal 已接受的语义：

| 检查                                      | 失败       |
| ----------------------------------------- | ---------- |
| 空序列                                    | 空序列     |
| 边序号越界                                | 未知边     |
| 相邻边不连通                              | 不连通     |
| 首/末边是路口内部边，或末边带停止线       | 机动不匹配 |
| 入口候选对不上完整 `ManeuverPath.edges()` | 机动不匹配 |
| 两条不同 path 都完整匹配                  | 机动歧义   |
| 路口内部边无出现记录覆盖                  | 机动不匹配 |
| 出现记录 hop 区间相交                     | 机动不匹配 |

hop 是否受控：用已编译机动出现记录定位 path，再在共享静态路网
`transition_candidates(from)` 上找 `successor == to && path && transition_index`
对应的门。无门则该 hop 不受信号限制。禁止再读已删除的
`StaticRoute.transitionGates`。

`register_route` 必须在本世界 compiled 表物化下列 **tick 索引**（不进共享静态路网、不进
磁盘快照；切修订原地重编译时一并重生；形状与现行
`RouteDistanceIndexView` 相同）：

- 分段 `u32` 前缀（段下标、段内偏移、段合计）：下一条边长会让当前段溢出时封段、
  开新段。Finite 侧不上 `u64`。城市一趟行程（Spatial 单 frame 约 32 km，通勤/
  过境几十公里）落在约 4295 km 的 `u32` 窗口内；为「理论最长边序列 × 10 km」加宽
  会改查询合同（ADR 0028）。占用 `i64` 只服务有符号空隙，不是前缀先例。
- 每条边的后缀 `BoundedDistance`（到路终）。`remaining_to_route_end` 必须 O(1)
  读该列（扣当前边内进度），不得扫描剩余边，也不得用饱和起点前缀相减。从起点
  跨段总和仍可 `BeyondFinite`；靠近终点后缀可再 `Finite`，`Completed` 只在
  `Finite(0)`。
- 每个 hop 的下一受控门（绑定 `SignalGroup` 的门）及其沿路线的有界距离。这是
  **拓扑链**（下一盏有信号的门），不是「当前红灯」。信号停车沿该链走到第一盏
  **当前**限制的门；不得扫全部剩余 hop，也不得在槽位里存相位相关的红灯列。
- hop → 门：按 hop 下标定位，不得对机动出现记录线性扫描。
- 限速下降转换：与现行共享静态路网 `speed_limit_transitions` 同形（`from` / 目标边 /
  目标限速）。tick 读该列做下游制动包络，不得扫剩余边。边限速**值**仍读共享静态路网
  边热列。

等待区出现记录按所属机动出现记录 + 入口门在注册时物化到本世界表。等待运行时行为仍
归独立能力；现行路线注册不得把「静态有、动态无」的出现记录缺口留在生产路径。

共享静态路网不再为路线预计算 `distance_to_end`、`next_controlled_transition` 或
`speed_limit_transitions`。这些索引改由本世界 compiled 在 `register_route` 时物化。

编制 `StaticRoute.canvas_selection` 随 table 删除，不迁入 Runtime。走廊生成器停止
`add_static_route`，把有序边键写进走廊目录。LFSM/LFSD 的现行来源登记排除静态路线，旧
StaticRoute table、关系和 property path 不能通过新格式闭合。

## 2. LFCA / 关系 / 身份删除清单

### 2.1 实体表

下文 format 4、23 张实体表和 33 张逻辑表记录 #498 路线退役时的基线。
#284 W1 的 LFCA 5 有 24 张实体表、38 张逻辑表。现行 LFCA 13 已移出车型，保留 23 张道路实体表。具体登记以
[`portable-canonical-artifact.md`][portable-artifact] 和
[`traffic-runtime-right-of-way-policy.md`][right-of-way] §8 为准。
以下退役语义继续适用，历史数量不作为当前 reader 的接纳条件。

退役时的 `CanonicalEntityTables` 包含连续 `0x0001..=0x0017`；现行表号为 `0x0001..=0x0013` 和 `0x0015..=0x0018`。其中以下三项沿用退役时的编号。

| tableKind | 现行名称            |
| --------- | ------------------- |
| `0x0015`  | `ConflictZone`      |
| `0x0016`  | `CanonicalFrame`    |
| `0x0017`  | `ParticipantStream` |

缺少任一当前登记表、版本不匹配当前登记，或 `0x0015` 行不满足 `ConflictZone` schema，读取器
失败关闭。format 4 对象精确逻辑表种类数为 `33`；每个实体逻辑表可由一个或多个
TableV1 chunk 承载。

StaticRoute 行上的 `3:edges`、`4:transitionGates` 一并消失。

### 2.2 出现记录与关系角色

静态路线边与三类出现记录不再拥有 LFCA 关系或 `sourceRelationRole`。现行 role 13–16
分别为 `ParkingFacilityVirtualEntry`、`ParkingFacilityVirtualExit`、
`JunctionConflictZone` 与 `JunctionParticipantStream`；其 owner/subject/schema 不接受
任何路线行。

派生索引（路线距离前缀、下一受控转换、限速下降转换、边/路径/门/等待区反向路线
出现记录）随实体删除。LaneEdge / ManeuverPath / ManeuverGate / WaitingZone 自身表
保留；它们不再持有「属于哪条静态路线」的反向向量。

既有合法关系角色代码不重编号。

### 2.3 Identity 登记表修订 3

路线退役时使用 `identityRegistryRevision = 3`。

| 编号空间     | 代码 | 修订 3                 |
| ------------ | ---: | ---------------------- |
| `EntityKind` |   21 | `ConflictZone`         |
| `EntityKind` |   22 | `CanonicalFrame`       |
| `EntityKind` |   23 | `ParticipantStream`    |
| field tag    |   23 | `ConflictZoneKey`      |
| field tag    |   30 | `ParticipantStreamKey` |
| field tag    |   31 | `CanonicalFrameKey`    |

修订 3 的 `EntityKind` 可构造集合为连续种类 1–23，共 23 项。共享身份表按
`kind_index = code() - 1` 寻址，backing 精确为 23 格。字段标签连续为 1–34；
`ConflictZone` 与 `ParticipantStream` 的 required tag 分别为 `[1,23,34]` 与
`[1,30,34]`。身份编码版本仍为 1，既有合法实体的规范字节不变。

现行身份登记修订为 4，种类 1 至 24，字段标签 1 至 35。路网身份索引按种类编号保留 24 格，
其中种类 20 只用于 LFPS，路网没有对应行。种类 24 由路权策略使用。
`CanonicalIdentityTable` 的 kind 21 行只允许 `ConflictZone` 原像；旧路线原像失败关闭。

### 2.4 编制来源与 IR

现行道路编辑来源采用 `LFRE`，`format_version = 12`，`frontendVersion = 12`，
`SourceLanguage::RoadEditingSource = 2`。没有 `StaticRoute` 或 `RoadEditingSource.static_routes`。
顶层 23 个稳定声明向量中，`canonical_frames`、`conflict_zones`、`participant_streams` 的字段号依次为 24 至 26，
路权策略声明向量为字段 28。字段号由 `schemas/road-editing/v12/road-editing.fbs` 冻结。

合成 DSL / typed AST / HIR / MIR / LIR：不再有静态路线声明或出现记录表。
首批支持矩阵「静态路线」行改为明确拒绝。

生产 `CompileProfile` 不再包含 `RouteOccurrenceCount`。该限额不改挂到运行时。
现行树不保留 `add_static_route`；也不为已删除路径恢复 1920 限额。

## 3. 共享静态路网

`SharedTrafficNetwork` 不再提供：

- 静态路线计数与 `StaticRouteOrdinal` 域
- `static_route_edges` / `static_route_transition_gates` / `static_route_reverse`
- `route_maneuver_*` / `route_gate_*` / `route_waiting_*` / `route_distance_to_end`

仍提供机动路径、转移候选、门、等待区、停止线、边长、后继 CSR、准入平面。
`register_route` 只读这些。

seal 不再为路线做 owner-local 分区或出现记录闭合。空路线不是合法可选；根本不存在
该实体。

## 4. 走廊场景 catalog 0.5

`catalog_version = "0.5"`，只接受当前版。顶层必填 `profile_set_id` 和
`policy_selection`，闭合形状与世界策略绑定见
[`signalized-corridor-population.md`][corridor-population-catalog]。
`bind` 核对配置集标识，解析策略、车型与边序号。宿主提供共享路网修订、受检配置集与路权策略选择，安装世界后再 `install_routes`。

`RouteCatalogEntry` 使用有序边键，语义如下：

```text
route_id: string
exit_portal_id: string
edge_ids: [laneEdgeKey, ...]   # 非空；允许同一边多次出现
```

- `edge_ids` 使用走廊编制 Identity v1 的 `laneEdgeKey`，与 LFCA 边身份同一套键。
- bind 经 `SharedIdentityIndex` 把每个键解析为 `LaneEdgeOrdinal`；未知键失败。
- 对 catalog 中每条路线恰好 `register_route` 一次；失败则整个 bind 失败，不留半份句柄。
- 本世界 `route_capacity >= 28`。
- 人口 / 回流继续用 `route_id` 交叉引用，运行时只持 `RouteHandle`。
- 生成器写 catalog 边键，不写 LFCA 路线，不在编制来源声明路线。

封闭规模不变：6 个 portal、32 条 ManeuverPath、28 条路线。路线仍是有限显式边
序列；受保护转向覆盖由注册期编译器证明，不靠共享静态路网预编译出现记录。

`quickstart` / 集成 fixture 同样改为显式边序号 + `register_route`。`lfca-full-spatial`
不再含静态路线行。

## 5. 每世界热表、磁盘快照与在线切换

三者不是同一份布局。

**内存热表**（tick 只读这一套 + 共享静态路网机动/信号/边长）：

```text
slot.generation: u32
slot.compiled:
  edges: [LaneEdgeOrdinal]
  maneuvers: [{path, entry_route_edge_index, exit_route_edge_index}]
  hop_gate[hop]                      # 受控门或缺失；O(1)
  distance segments/offsets/totals   # 分段 u32 前缀；不上 u64
  remaining_to_end[i]                # BoundedDistance 后缀；O(1) 路终剩余
  next_controlled[hop]               # 下一有信号的门及有界距离；tick 沿链找当前限制
  nearest_motion_barriers[occurrence] # 最近冲突准入 / 等待入口的有界距离；只用于本拍查询裁剪，不进快照
  speed_limit_drop[k]                # from / 目标边 / 目标限速；同形于 speed_limit_transitions
  waiting: 注册时必须能编译；#282 未消费前仍不得静默丢弃
slot.live_vehicles: u32
RouteHandle = { slot_index, generation }   # 只在产生它的 TrafficWorld 内有效；不编码 world
```

**磁盘快照**（ADR 0029 §6）：

```text
snapshot_route_id                # 仅该快照内指名
edges: [LaneEdge StableId128]    # 有序；允许重复边
vehicle:
  snapshot_route_id
  route_edge_index               # 序列下标
  progress_mm / carry_um / speed_mm_s / status
profile / class / parking: StableId128
```

不存槽位、`generation`、任何密集序号、compiled 出现记录、catalog `route_id`。
读档经身份索引解析边身份，再 `register_route`，**新分配** 句柄。exact oracle 比对
边稳定身份序列与毫米游标，不比对 `RouteHandle`。

**同进程在线切修订**：允许原地改现有槽位的 compiled（新序号 + 重编译出现记录），
当期 `RouteHandle` 保持到该进程结束。不得把该布局写进快照。走廊 catalog
controller 校验的是 `(NetworkRevisionId, WorldPolicySelection, ParticipantProfileSetId)`，宿主保证同一世界
实例与局部句柄的对应关系（详见人口设计 §2、§6）：修订变化后 controller **失效**，
调用方按新修订重新 bind。重绑不得新分配句柄，也不得丢掉切修订已保住的句柄。本合同
不设计 catalog 原子热切换，也不让人口层在切修订后继续用旧修订句柄。

## 6. 必测项

- 版本不匹配当前登记的 LFCA 失败关闭；旧 `StaticRoute` 行不能通过当前
  `ConflictZone` 表、身份与关系闭合。
- LFCA 13 登记 51 张逻辑表，23 张道路实体表按 §2.1 编号。
- Identity kind `1..=24`、field tag `1..=35` 连续；kind 21 / tag 23 是
  `ConflictZone`，kind 23 / tag 30 是 `ParticipantStream`。
- identity backing 长度为 24，`kind_index(CanonicalFrame/ConflictZone/ParticipantStream)`
  均可寻址。
- 道路编辑只接受 `format_version = 12`。根表无
  `static_routes` 字段，field id 连续。其它未知槽仍忽略。
- 三边 `entry → middle → exit` fixture：`register_route` 后两车跟车，行为不弱于原
  `static_route(0)`。
- 走廊 28 条路线全部注册成功；受保护左转/直行/右转覆盖与现行静态 fixture 同等。
- 内部边缺口、停止线末端、歧义 path 在 `register_route` 失败，不留槽位。
- `remove_route` 在有车时失败；无车时旧句柄 stale。
- tick 源码路径不再按句柄种类分支（用测试或结构约束证明）。
- 前缀和溢出仍 `BeyondFinite`，注册成功。
- 快照 fixture 不得把 `RouteHandle` / 槽位 / 边序号写成耐久主键；完整快照实现由快照合同负责。
- tick 对路终剩余不扫描剩余边；compiled 索引在 `register_route` 后可查。
  索引是分段 `u32` + 后缀 `BoundedDistance`，不上 `u64`。
- 信号停车沿受控 hop 链走到第一盏当前限制的门，不扫全部剩余 hop，也不在 compiled
  里存当前红灯。
- 下游限速下降读本世界 `speed_limit_drop`，不扫剩余边；限速值仍读共享静态路网边热列。
- 同一修订上两个 `TrafficWorld` 各自 `register_route`；catalog / scenario 校验
  修订、配置集与策略，宿主保持 controller 与 world 的一对一绑定。`RouteHandle` 只有槽位
  与 generation，不编码 world。spawn 只查本世界表。跨 world 把句柄塞进另一个
  world 是调用方错误；不同配置集或策略必须在场景生命周期入口被拒绝。
- 同进程切修订后走廊 catalog controller 不得继续 `consume_world` / `apply_pending`；
  必须按新修订重新 bind。重绑不得新分配句柄、不得丢掉已保住的句柄。不测 catalog
  原子热切换。

[adr-0029]: ../adr/0029-retire-precompiled-static-route.md
[shared-consumption]: traffic-runtime-shared-consumption.md
[portable-artifact]: portable-canonical-artifact.md
[shared-static-network]: shared-static-network.md
[route-system]: route-system.md
[compiler-foundation]: compiler-foundation.md
[example-scenarios]: example-scenarios.md
[right-of-way]: traffic-runtime-right-of-way-policy.md
[corridor-population-catalog]: signalized-corridor-population.md#3-catalog-契约
