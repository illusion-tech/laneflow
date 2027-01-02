+++
schema_version = 1
id = "design-parking-system"
kind = "design"
status = "accepted"
revised_date = "2027-01-02"
summary = "定义停车资源、预留、停入、离场与车辆移除。"
scope = "ParkingFacility / ParkingSpace 静态模型、显式与虚拟停车资源、 Traffic Runtime 生命周期、快照/修订切换、Spatial/Adapter 和复杂度边界"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/1272", "https://github.com/illusion-tech/laneflow/issues/1904", "https://github.com/illusion-tech/laneflow/issues/540", "https://github.com/illusion-tech/laneflow/issues/1925"]
related = ["adr-0010", "adr-0025", "adr-0036", "design-adapter-api", "design-borrowed-lane-turns", "design-chinese-style-city-workload", "design-network-compiler", "design-participant-profile-set", "design-portable-canonical-artifact", "design-shared-static-network", "design-traffic-runtime-integer-geometry", "design-traffic-runtime-revision-cutover", "design-traffic-runtime-shared-consumption", "design-traffic-runtime-snapshot"]
+++

# 停车系统设计

<a id="applicability"></a>
## 适用边界与依据

§5.3 到位拍语义的停止约束提前制动边界已随 #1272 实现交付。

[#1904][issue-1904] 接受对 §5.6 停车路线重绑的补充检查（[ADR 0036][adr-0036]），尚未实现。
届时车身占用相同也须保留仍受尺寸约束的原机动路径及其出现位置，见[参与者配置集与设计车辆][parking-rebind]
§5.3。在此之前，路线重绑仍执行现行生产检查。

[#1925][issue-1925] 采用 §6 的首条到达内联，多条复用向量。
这改变了第一条观测的分配行为，不改变到达判据或停车命令。
[#1946][pr-1946] 的本机四线程对照显示，新建小世界的首拍尾延迟下降，零到达
也有同类收益，不能单独归因于内联。预热后 64 辆同时到达时，固定四核下的 P99
降幅未能跨版本稳定复现，默认调度下也未见稳定改善。
普通万车未见跨调度与布局的稳定提速，测量未覆盖 #707 城市认证。

[借道转弯设计][borrowed-lane-turns] §2.3 限制借道路口内部边及邻接位置的停车接入。
单路口编制先核对外部停车锚点和进出轨迹的占用范围。仅当作者另行指定平面虚拟停车池时，
才编制容量和进出口，按完整前伸量范围核对后轴位置。离场仍须通过实际入流检查，出口被占
时保留原停车状态。现行普通路口的停车锚点仍按本文检查。
涉及[清空与排队][timed-clearance]时，预约和改绑不得缩短固定目标、
所需间距及依赖的共同路段。驶离时按全部未兑现义务和各自受益预约重新检查。

实现状态： 当前实现已以 `ParkingFacility + ParkingSpace`、tagged
`ExplicitSpace | VirtualPool` 和按车辆下标、句柄代际读取的私有 binding 槽位表完成 clean break；旧
`ParkingArea` / `occupy_parking` 入口、Runtime Snapshot v1 reader/writer 均不保留。
关联文档：

- `../adr/0010-parking-binding-and-vehicle-lifecycle-authority.md`
- `../adr/0025-checked-canonical-network-and-shared-static-network.md`
- `traffic-runtime-shared-consumption.md`
- `traffic-runtime-snapshot.md`
- `traffic-runtime-revision-cutover.md`
- `traffic-runtime-integer-geometry.md`
- `shared-static-network.md`
- `network-compiler.md`
- `portable-canonical-artifact.md`
- `adapter-api.md`
- `chinese-style-city-workload.md`

## 1. 结论

停车只有一套设施模型：

```text
ParkingFacility
  ├─ 0..N 个显式 ParkingSpace
  └─ 0..virtual_capacity 个不可见容量单位
```

两部分可以同时存在。`ParkingSpace` 是有排他占用和 parked pose 的具体资源；
`ParkingFacility` 的 virtual pool 是不物化具体位置的计数资源。caller 必须精确选择
`ExplicitSpace` 或 `VirtualPool`，Runtime 不负责在地面泊位、室内车库或多个设施之间
替玩家/玩法层做策略选择。

虚拟停车不是销毁车辆、聚合车辆或隐藏路网：车辆仍是 live `Parked` identity，保留
route/profile/binding；只是退出 travel-lane 运行集合，并且不产生 committed pose。

## 2. 产品边界

### 2.1 首版必须支持

- 独立显式路侧/专用泊位；
- 只含显式泊位的设施；
- 只含虚拟容量的设施；
- 同一设施同时含显式泊位和虚拟容量；
- 虚拟池多个入口、多个出口以及入口=出口的合法场景；
- caller-selected reservation、到达、显式 park、cancel、leave、despawn、route rebind、
  初始/恢复 parked spawn；
- 快照、回放、同/跨修订恢复和失败原子性；
- 显式 parked pose 与虚拟 parked 无 pose；
- 声明虚拟容量不物化为具体车位；虚拟池只保留计数，binding 槽位不按该容量展开。

### 2.2 明确不做

- 设施内部道路、寻位轨迹、楼层、倒车、排队车道或车库交通仿真；
- Runtime 自动选设施/泊位、最近匹配、随机分配、满位 reroute 或排队调度；
- 收费、营业时间、住户/访客权限、充电、vehicle-size fit、valet 或停车运营；
- 共享正常行车道上的双排停车或动态缩窄道路；
- 以 despawn/respawn 代替正常停车；
- 把 10k/100k 声明容量直接等同于 LFCA 某张表的行数；
- 为理论极限容量或声明虚拟容量预留 slot、位图或容量等长数组。

这些能力只有形成实际产品闭环时才另开 G1；首版不为“也许以后会有”的车库内部模拟
预付复杂度。

## 3. 静态领域模型

### 3.1 `ParkingFacility`

来源语义形状如下；字段名用于冻结概念，不承诺最终 Rust/FlatBuffers 拼写：

```rust
struct ParkingFacilitySource {
    parking_facility_key: String,
    virtual_capacity: u32,
    virtual_entries: Vec<ParkingLaneAnchor>,
    virtual_exits: Vec<ParkingLaneAnchor>,
    provenance: SourceProvenance,
}
```

显式成员只由 `ParkingSpace.parking_facility` 正向引用声明。compiler 在引用解析和规范排序
后生成设施的 reverse member range；source 不再保存第二份 `parking_space_keys`，避免
双向事实漂移。

编译后共享静态语义形状：

```rust
struct ParkingFacilityStatic {
    stable_id: StableId128,
    explicit_spaces: RangeU32,
    virtual_capacity: u32,
    virtual_entries: RangeU32,
    virtual_exits: RangeU32,
}

struct ParkingFacilityAnchorStatic {
    lane_edge: LaneEdgeOrdinal,
    progress_mm: u32,
}
```

不保存 `total_capacity`；公开查询以
`u64::from(explicit_space_count) + u64::from(virtual_capacity)` 派生，避免为了不会发生的
极端组合压缩两个真实分量或额外限制 authoring。

### 3.2 `ParkingSpace`

```rust
struct ParkingSpaceStatic {
    stable_id: StableId128,
    parking_facility: Option<ParkingFacilityOrdinal>,
    entry: ParkingLaneAnchorStatic,
    exit: ParkingLaneAnchorStatic,
    geometry: ParkingSpaceGeometry,
}
```

显式泊位保持现行几何和 Spatial 语义。可选设施只用于组织、反向查询和统计，不参与
`ParkingSpace` 稳定身份。没有设施的泊位仍是合法 exact target。

### 3.3 编译不变量

对每个设施：

1. `explicit_spaces.len + virtual_capacity > 0`；
2. `virtual_capacity == 0` 当且仅当 virtual entry/exit 都为空；
3. `virtual_capacity > 0` 时 entry/exit 都非空；
4. 同一 entry 集或 exit 集内 `(edge StableId, progress_mm)` 不重复；
5. anchor edge 存在，且相对提交后边长 `L` 满足 `1 <= progress_mm <= L - 1`
   （两端各留 `1 mm`），并通过现行 route/access 静态闭合；
6. 每个 `ParkingSpace` 至多归属于一个设施；reverse range 与正向引用恰好互证；
7. total capacity 以 `u64` 派生，不因整数溢出回绕。

虚拟 entry/exit 按 `(LaneEdge StableId128, progress_mm)` 排序并从零生成 owner-local
ordinal。来源 vector 顺序不是语义；LFSM 仍保存各声明的来源位置。

#540 首版不扩展 `AccessRule` 的 target kind。车辆能否到达/离开设施由所选 anchor 所在
LaneEdge、动态 Route 和现行 participant-class access 闭合；设施级住户、收费、营业时间
等 policy 需要另开 G1。这样不把尚未存在的运营系统伪装成 Runtime parking authority。

### 3.4 静态制品与公共登记边界

`ParkingFacility`、virtual anchors、来源映射、语义差异、公共 registry 和静态制品
版本轴均直接沿用 `portable-canonical-artifact.md` 及其关联 ADR 的当前规范；本文不再
复制编号、版本值、表布局或容量上限。#541 只实现并消费该正本，不得从本停车文档
反向生成另一套登记。

停车域只补充一个跨层不变量：virtual anchor 是 owner-local occurrence，不获得全局
StableId。Runtime 同修订热状态可以保存 typed selector；快照和跨修订迁移必须保存
facility StableId 与精确 `(LaneEdge StableId, progress_mm)`，不能持久化 owner-local
ordinal，也不能用“设施 StableId 未变”掩盖 anchor 位移。

## 4. 运行时资源与唯一规范依据

### 4.1 精确停车目标

```rust
enum ParkingTarget {
    ExplicitSpace(ParkingSpaceOrdinal),
    VirtualPool(ParkingFacilityOrdinal),
}
```

`ParkingTarget` 是命令、binding、查询、快照和观察共同使用的 tagged semantic。不能用
特殊 ordinal、空 space、负数或单独布尔值编码 virtual target。

设施 aggregate 查询同时返回：

```text
explicit: capacity / reserved / occupied / vacant
virtual:  capacity / reserved / occupied / vacant
total:    capacity / reserved / occupied / vacant (checked derived)
```

调用方做 admission 时必须使用 target 对应的 pool。`total.vacant > 0` 不代表某个指定
pool 一定有资源，因此不得只公开一个含糊的 `available` 作为命令判断依据。

### 4.2 私有 aggregate

逻辑不变量：

```text
vehicle_binding[v] = None
  | Reserved {
      target,
      route,
      entry_route_occurrence,
      virtual_entry_selector: RequiredExactlyForVirtualPool
    }
  | Occupied { target }

explicit_state[s] = Vacant | Reserved(v) | Occupied(v)

virtual_state[f] = {
  reserved_count,
  occupied_count,
  sparse reserved/occupied vehicle membership
}
```

这些结构由一个 `ParkingRuntimeState` 私有 aggregate 拥有。`VehicleState` 可以只读暴露
tagged binding/status，但不是可独立修改的第二 authority。

`VehicleStatus` 与 parking binding 是两条正交但受约束的状态轴，合法组合只有：

| `VehicleStatus` | parking binding      | 语义                         |
| --------------- | -------------------- | ---------------------------- |
| `Active`        | `None` 或 `Reserved` | 正常道路车辆或正在驶向入口   |
| `Parked`        | `Occupied`           | 已由停车资源持有             |
| `Completed`     | `None`               | 已到路线终点，等待替换或移除 |

`Reserved` / `Occupied` 不是 `VehicleStatus`。Reserved binding 的 `route` 必须与
`VehicleState.route` 相同；Occupied 后车辆仍通过 `VehicleState` 保留 live route
reference。任何其他组合都是 aggregate invariant violation，不得被 snapshot、cutover 或
despawn 当作可修复输入。

虚拟设施按 `F` 保存 counts/ranges，按实际 binding `B` 保存稀疏成员；不得按
`virtual_capacity` 建 slot vector、bitset、free list 或伪 space handles。显式泊位保持
`O(S)` 排他状态，因为它们本来就是实际静态资源。

### 4.3 资源守恒

对每个显式泊位：

```text
vacant + reserved + occupied == 1
```

对每个虚拟设施：

```text
reserved_count == exact Reserved(VirtualPool(f)) member count
occupied_count == exact Occupied(VirtualPool(f)) member count
reserved_count + occupied_count <= virtual_capacity
```

对每辆车，vehicle binding 与资源反向 binding 恰好互证。counts 可增量维护，但每个
validation/snapshot/cutover 测试必须能从 canonical sparse members 重算并比较。

## 5. 生命周期命令

### 5.1 命令集合

语义 API（不冻结最终 Rust 拼写）：

```rust
reserve_parking(vehicle, reserve_target)
cancel_parking(vehicle, target)
park_vehicle(vehicle, target)
leave_parking(vehicle, leave_target)
rebind_parking_route(vehicle, rebind_target)
spawn_parked_vehicle(parked_input, target)
despawn_vehicle(vehicle)

enum ReserveParkingTarget {
    ExplicitSpace {
        space,
        entry_route_occurrence,
    },
    VirtualPool {
        facility,
        entry_anchor: VirtualEntryAnchorSelector,
        entry_route_occurrence,
    },
}

enum LeaveParkingTarget {
    ExplicitSpace {
        space,
        route,
        exit_route_occurrence,
    },
    VirtualPool {
        facility,
        route,
        exit_anchor: VirtualExitAnchorSelector,
        exit_route_occurrence,
    },
}

enum RebindParkingTarget {
    ExplicitSpace {
        space,
        new_route,
        new_current_route_occurrence,
        new_entry_route_occurrence,
    },
    VirtualPool {
        facility,
        new_route,
        new_current_route_occurrence,
        new_entry_anchor: VirtualEntryAnchorSelector,
        new_entry_route_occurrence,
    },
}

struct ParkedVehicleSpawnInput {
    profile,
    route,
    route_occurrence,
    progress_mm,
}
```

命令仅在 step 之间同步执行。caller 顺序就是提交和 replay 顺序；不建立隐式异步队列。

`VirtualEntryAnchorSelector` / `VirtualExitAnchorSelector` 是安装修订内、设施所有者局部的
typed selector；它必须解析到该设施对应集合中的一个精确
`(LaneEdgeOrdinal, progress_mm)`。route occurrence 只选择动态 route 中第几次经过该
LaneEdge，不能代替 anchor selector：同一个 LaneEdge 上可以合法存在多个不同
`progress_mm` 的入口或出口。

presence 规则是封闭的：virtual reserve/rebind 必须携带 entry selector，virtual leave
必须携带 exit selector；显式泊位命令禁止这些字段，因为泊位静态事实已唯一给出
entry/exit。park/cancel/despawn 消费既有 exact binding，parked spawn 直接构造
Occupied 且不发生道路边界穿越，因此也不虚构 selector。

Reserve 使用车辆当前 `VehicleState.route`；成功 record 与 Reserved binding 都回显/保存
该 route。Leave 必须显式携带要恢复的 route。Rebind 必须同时给出新 route 上与车辆当前
物理边对应的 current occurrence，以及该 route 上的 entry occurrence；只给 entry
occurrence 无法在 repeated-edge route 上无损迁移当前 cursor。`ParkedVehicleSpawnInput`
携带的是 Parked 状态必须保留的 retained route cursor，不是 entry/exit selector，也不授予
lane occupancy；命令固定提交 `speed_mm_s = 0`、`carry_um = 0` 和零 acceleration。

Reserved entry 的前向可达性比较当前或映射后的路线出现序号与已提交整数毫米进度。

```text
forward_reachable := (current_occurrence, current_progress_mm) <= (entry_occurrence, entry_progress_mm)
```

车辆在同一出现位置且进度等于入口毫米时，入口可达；超过该毫米或驶过该出现位置时拒绝。
运动积分余数留给下一拍累积。reserve、rebind、snapshot restore 与 cutover revalidation
使用同一谓词。

### 5.2 Reserve

Reserve 依次验证：

1. vehicle live、`VehicleStatus::Active` 且未绑定，target ordinal/kind 当前有效；
2. 显式 space Vacant，或虚拟 pool 的 `reserved + occupied < capacity`；
3. entry 属于 target：显式 target 必须匹配 space entry；虚拟 target 的显式 entry
   selector 必须由该设施拥有，并解析出唯一 exact anchor；
4. caller 指定的动态 route occurrence 必须是车辆当前 route 上该 anchor 所在 LaneEdge 的 exact
   occurrence；anchor 内的 `progress_mm` 只来自 selector，不能由 occurrence 或 facility
   猜测；entry 必须按 §5.1 谓词从当前 cursor 前向可达，route/class/access 必须合法；
5. route 引用容量和全部 checked arithmetic 可提交。

成功后立即消耗资源。binding 保存当前 route 与 exact entry occurrence；对虚拟 target
另保存所选 entry ordinal。同修订内使用 typed ordinal，snapshot 使用 semantic anchor。
Runtime 不在多个 entry 之间自动选一个，也不接受已经位于 committed cursor 后方的 entry。

### 5.3 Approach 与 arrival

Reserved Active vehicle 仍由 route/lane position 提供 authority。所选 entry 进入现行
ParkingStop/constraint/traversal 边界：车辆不能越过目标后仍保持未解释 reservation。

车辆申请横移时，若从候选结束处的目标侧前杠出发已无法沿路线抵达预约入口，世界保留停车预约，车辆继续按原路线行驶。已经进入横移的车辆再申请停车时，也从该前杠的路线出现和边内进度核对可达性。入口恰在候选终点或其后的普通续行范围内时，车辆仍须在所选入口零速到达。到达观测取自最终提交的车辆位置和速度。

arrival 是 committed observation/query state，不新增可任意写入的 public `Arrived`
vehicle status。它只在以下五项同时成立时为真：

1. vehicle 与 target 是 exact Reserved pair；
2. vehicle 当前 route handle 仍是 reservation 绑定的 route；
3. 当前 `route_edge_index` 等于 reservation 保存的 exact entry occurrence；
4. 当前 `progress_mm` 精确等于所选 entry anchor 的整数毫米 `progress_mm`；
5. `speed_mm_s == 0`。

落在入口前后相邻毫米、另一处路线出现位置或仍有速度时，arrival 为假。
到达提交若由 ParkingStop 截停，必须一次把 occurrence/progress 归一到上述 exact
值并把 speed/carry 清零。信号、leader、waiting/conflict 和 ParkingStop 从同一
tick-start snapshot 归约 final admissible motion；数值 target 完全相同时，归因顺序沿用
`SignalStop -> ParkingStop -> RouteEnd`，只改变 observation attribution，不改变运动结果。
当 ParkingStop 与 RouteEnd 同值时，ParkingStop 归因意味着车辆保持
`Active + Reserved + Arrived`，不得同时提交 `Completed`；相同的是数值运动结果，不是
生命周期结果。合法 Reserved entry 始终前向可达，因此正常步进不存在
`Completed + Reserved` 或 route-completion 自动释放分支；若实现仍推导出该组合，整拍以
内部不变量错误失败关闭。

#1272 下 ParkingStop 的接近过程由停止目标速度归约承担（目标速度 0、制动前视窗
查询）。ParkingStop 截停提交零速并清零运动余数。车辆已停在入口毫米、又由 reserve 或
rebind 建立预约时，命令可直接观察到位；随后 park 命令将运动余数归零。
同值归因只用于 observation attribution。

### 5.4 Park

`park_vehicle` 只接受 exact `Reserved(vehicle,target)` 且已经 committed arrival 的 pair。
成功原子提交：

- binding `Reserved -> Occupied`；
- vehicle `Active -> Parked`；
- 从 lane occupancy/leader/motion/traversal 执行集合移除；
- `speed_mm_s`、`carry_um` 和 acceleration 归零；
- 显式 target 的 position authority 切到 ParkingSpace geometry；
- 虚拟 target 的 position authority 变为“无 committed pose”。

route/profile/identity 保留。虚拟 park 不生成内部 route progress、随机 slot 或虚拟 world
transform。

### 5.5 Leave

显式 target 的 exit 由 space 静态事实确定；virtual leave 必须由 caller 显式携带设施
exit selector。调用方同时给出恢复 route 和 occurrence。Runtime 在仍为
`Parked + Occupied` 的提交态上验证：

- exact vehicle/target binding；
- virtual exit selector 属于 target，并解析出 exact anchor；route occurrence 的 LaneEdge
  精确匹配该 anchor，插入 progress 精确使用 selector 的整数毫米值；
- route/class/access 有效；
- 车辆在该 occurrence 的前后间隙满足下述 no-overlap/safe insertion 规则；
- 所有 handle、索引和算术可提交。

全部通过后才一次提交 `Parked -> Active`、用命令 route/occurrence/exit progress 替换 retained
route cursor、清零 motion、建立 lane authority、原子轮换 route reference 并释放 parking
resource。任何失败保持 binding、容量、vehicle status、retained route cursor、lane
occupancy 和 pose source 全部不变。

安全插入必须在车辆仍为 `Parked + Occupied` 时，先暂存一个位于 exact exit anchor 的
`Active` candidate；candidate 的 route/occurrence 来自命令，progress 来自静态 space
exit 或 virtual selector，speed/carry/acceleration 均为零。提交前必须同时满足：

1. 与全部已提交 Active lane occupants 无物理 overlap，覆盖 same edge、相邻 route
   boundary、车身跨边、repeated occurrence，以及 candidate/existing 双向 route
   visibility；
2. 对所有会把 candidate 视为新 stationary direct leader 的 Active follower，复用
   `vehicle-following.md` 的 emergency safe-speed 与 projection 判据，证明下一 tick 无需
   依赖 geometry hard projection 就能保持无重叠；
3. 静止 follower 只需通过物理几何检查；不额外要求 comfort `min_gap`，小于 comfort
   目标但 emergency-feasible 的 gap 由后续 Following 自然恢复；
4. 不借用当前 SignalStop、ParkingStop、Waiting/Conflict constraint 来放宽 gap，也不在
   leave 命令中修改 follower、tick 或事件；
5. 满足 `traffic-runtime-vehicle-placement.md` §3.3 对旁支前车的各项要求（#1790）。投影
   间隙为负的旁支前车，以及离分流点等距的旁支车辆，按物理 overlap 拒绝；旁支后车和因此
   走不完所需路程的预约持有者、负有腾让义务的车辆，按 unsafe-follower 拒绝，静止的旁支后车
   也不例外。恢复 route 没有写明驶入分支所经的边时返回 `BranchOriginMissing`，同一输入再试
   仍会失败。

若已有车辆持有横移预约，驶出车辆还要满足普通放车使用的保护区准入条件。沿驶出路线从静止前杠到前方保护区入口的距离须达到该车型的最小间距。间距为 2,500 毫米时，2,499 毫米须保留原泊位，恰有 2,500 毫米时此项检查通过。前杠触及保护区入口时视为占用。下游保护区为半开区间，驶出车辆的车尾恰在终点时已清空该区间。

离场的 follower 查询复用每世界 `DerivedIndexes.occupancy`，构建缓冲归
`TickWorkspace`。索引只在成功重建后绑定 `(WorldGeneration,
ObservationStateSequence)`；重建开始先清除来源标记，失败不能留下可复用标记。
同一提交态下的重复拒绝复用索引，仍重新执行相同的 overlap、follower 和后续检查。
成功状态变更或 step 推进状态序号，恢复/切换更换世界世代或索引，后续查询必须重新
匹配来源。事务中的纯构造索引初始不带活动来源标记。该缓存不进入快照、摘要、公开
观测或 Adapter，也不保存离场决定。

第 2 项的 admission predicate 不是实现自行解释的“看起来够远”。对每个 direct follower，
把 candidate 视为静止前车，要求 follower 对 candidate **跟车可行**
（`vehicle-following.md` §10.2）：按 §10.2 的同一整数规则，由 route-aware 后杠间隙
`g0_mm`、follower `min_gap_mm`、`minimum_gap_tolerance` 与 follower `carry_um` 求整数
停车界 `s_a_um`，令 `v` 为 follower 已提交速度、`b_f` 为其 emergency deceleration：

```text
v^2 / (2 * b_f) <= s_a_um / 1_000_000
```

左侧是 follower 以 `b_f` 制动的实际停车距离，未拍内停稳与拍内停稳两个分支都等于该值
（`emergency_min_travel + u_min^2/(2*b_f)`），不以整拍梯形行程替代拍内停稳。判据成立时，
下一 tick 起 follower 无需 geometry hard projection 即可停在保留最小间隙处；不成立返回
leave-unsafe-follower，而不是允许下一 tick 用 geometry hard projection 补救。`v == 0`
时左侧为零，静止 follower 只剩物理几何要求；`v > 0` 且 `s_a_um` 为零时必须拒绝。
全部中间值必须 finite，比较按 §10.2 的安全方向舍入。

生产查询可以用 edge-local/route-aware index 缩小候选，但必须保留 full-scan reference
oracle 对拍。多个物理 overlap blocker 按 `vehicle-following.md` §7.4 的几何规则
选择，与槽位分配无关，区间及缓存规则同见该节；多个 unsafe-follower
仍按稳定 live/update order 选择。物理 overlap 与
unsafe-follower 必须是两个可区分错误，不能统一为含糊的 `unsafe exit`。

### 5.6 Cancel、rebind、despawn 与 parked spawn

- cancel 只接受 exact Reserved pair，释放资源并删除 reservation/entry binding；车辆仍为
  Active，`VehicleState.route/cursor` 不变并继续持有该 live route reference。Occupied
  不能 cancel。
- rebind 只接受 `Active + Reserved`。`new_current_route_occurrence` 必须在 `new_route` 上解析
  到车辆当前 physical LaneEdge；命令保留当前 `progress_mm/carry_um/speed_mm_s`、length 和
  acceleration。Runtime 必须分别按旧 route/cursor 与 candidate 新 route/cursor 展开该车
  完整车身占用区间，并要求规范序列 `(physical LaneEdge, lo_mm, hi_mm)` 逐项完全相同。
  只匹配前缘所在边不够：只要车尾仍跨在一个或多个 predecessor occurrence 上，新旧
  predecessor footprint 不同就必须以 body-footprint-mismatch 失败，不能把车尾 teleport 到
  另一条支路；车身已完全进入当前边，或新旧 predecessor 物理区间完全相同，才可继续。
  footprint 相同还不够：已经驶过的分流点上，本车与旁支车辆的关系不得改变；前方的分流点上
  出现新的旁支前车时，本车须能停在它后面。不满足时同样以 body-footprint-mismatch 失败，见
  `vehicle-following.md` §6.6（#1790）。
  通过 footprint equality 后，再按 §5.1 从映射 cursor 验证新 entry 前向可达及
  route/class/access。成功后一次替换 `VehicleState.route/current occurrence` 与 Reserved
  binding 的 route/entry/selected entry；virtual rebind 必须显式携带新的 entry selector，
  旧 route reference 的释放与新 route reference 的取得同一提交，全程不得暂时释放容量或
  产生无 route 的中间状态。
- `despawn_vehicle` 是真正移除 live vehicle 的独立原子命令，不是回流的“先删后建”。它
  接受全部 live `VehicleStatus`（`Active | Parked | Completed`），并按合法状态矩阵同步
  释放可选 `Reserved | Occupied` binding、资源/count、route 引用和 vehicle identity；stale
  handle 失败不能释放后来占用同槽位的车辆。
- parked spawn/restore 是专用构造入口：一次验证容量、target、profile、retained route
  cursor 与 route/class/access 后建立完整 `Occupied + Parked` invariant；retained cursor
  必须在 route/edge/progress 闭包内，但不进入 lane occupancy，也不要求等于任何 entry。
  这使 only-virtual 或多入口设施无需伪造“停车时采用哪个入口”。普通 park 不能借此跳过
  reservation。

### 5.7 幂等和错误分类

窄幂等只允许当前 committed state 能完整证明同一命令载荷的情形，返回显式
`NoChange`/等价结果，不能伪装成新提交：

| 命令    | 允许 `NoChange` 的唯一条件                                                                                                             |
| ------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| reserve | 已存在完全相同的 Reserved payload：vehicle、target、route、entry occurrence，以及 virtual 时的 entry selector；资源反向 binding 也一致 |
| park    | 已是同一 vehicle/target 的 `Parked + Occupied` exact pair                                                                              |
| rebind  | 当前 vehicle route/current occurrence 与完整 Reserved payload 已逐字段等于请求的新 route/current occurrence/entry occurrence/selector  |

cancel 与 leave 成功后已删除证明旧命令的 binding，不能仅凭“现在未绑定/目标空闲”猜测曾经
成功，重复调用返回 not-reserved/not-occupied。parked spawn 创建新 identity，无 no-op；
despawn 的 stale handle 是错误，也不能当 no-op。不同车辆、不同 target 或任一 payload
字段不同均不得被幂等吞掉。

`NoChange` 判定只能在 vehicle/target/route/selector/occurrence 均解析并通过 kind、ownership、
edge 与数值闭包后执行；malformed 或 stale payload 不能因当前最终状态相似而被吞掉。
reserve/rebind 的成功 record、输入命令日志与 replay payload 都保存同一完整字段集。

至少区分：

- stale/unknown vehicle、route、facility、space；
- target kind mismatch、vehicle already bound、target bound by another vehicle；
- virtual capacity exhausted；
- entry/exit selector missing/not owned by target、route occurrence/anchor mismatch；
- entry behind cursor/not forward reachable、rebind current occurrence/physical edge mismatch、
  rebind body footprint mismatch；
- not reserved/not arrived/not occupied；
- leave physical overlap、leave unsafe follower；
- route referenced/cannot remove；
- arithmetic/configuration capacity exceeded。

错误分类必须足以让 caller 决定改目标、等待、改 route 或报告坏数据；不得把所有失败压成
`Unavailable`。

## 6. Tick、确定性与观察

- Parked vehicle 不进入 lane occupancy、leader、vehicle-following、signal/waiting/conflict
  projection、longitudinal motion 或 route traversal。
- Reserved Active vehicle仍正常参与上述道路行为，并受所选 entry 的 ParkingStop 约束。
- arrival 按 §5.3 的 exact occurrence/integer-mm progress/zero-speed 谓词成立；
  `SignalStop -> ParkingStop -> RouteEnd` 的同值归因顺序保持不变。
- arrival query 始终从 committed state 派生；successful step 只在 tick-start 为 false、提交后
  为 true 时产生一次 arrival observation。reserve/rebind 命令若直接建立 already-arrived
  committed pair，命令 result 回显该事实，但不补造延迟 step observation；后续 step 也不
  重复发送。
- command 在 step 边界线性化；step 内只读一个 tick-start committed snapshot，并一次提交。
- 单次车辆推进可复用从该拍初视图读取的 parking binding，供状态校验、预约与停车距离
  计算共同消费；全部校验及其先后保持不变。该值只在本次调用内传递，不跨车辆或跨
  tick 缓存，不新增可独立修改的 binding 正本。
- 合法 `NoChange` 仍是成功消费的一条输入命令，input command cursor checked `+1`；它不改变
  parking/vehicle authority、`observationStateSequence`、tick/time 或事件游标。cursor 耗尽
  时连 no-op 也必须零副作用失败，不能返回未计数成功。
- parking member/query/observation 按既有 live/stable vehicle order；不能改用槽位表顺序或哈希顺序。
- 批量 despawn/restore/cutover 可以一次 canonical scan 处理 `B` 个 binding；不得对每个
  facility 再扫描全部 vehicle 形成 `O(F*V)`。
- counts 是提交时更新、测试中可重算的缓存。摘要必须覆盖 target tag、stable identity、
  binding state、车辆所属 route group、Reserved entry route occurrence、selected entry 和
  canonical member order。
- reserve result 必须回显 target、bound route、entry occurrence 与 virtual entry selector；
  leave result 必须回显 target、恢复 route、exit occurrence 与 virtual exit selector；rebind
  result 必须回显 old/new route、current/entry occurrence 与 virtual entry selector。不能只
  回显 facility 后要求 Adapter、snapshot 或 replay 侧重新猜 route/anchor。
- 不为 command 重新引入全局 event sequence。成功 lifecycle command 的 committed record
  按 command cursor/caller order 观察；step 只产生 arrival observation，按稳定 live order
  观察。cancel/leave/despawn 的资源释放由同步 typed record 表达，不产生延迟 release
  observation。同步 typed command result 与 step/observation cursor 按各自既有合同输出，
  不能把两条顺序轴混成延迟 backlog。

<a id="parking-arrivals"></a>
### 6.1 停车到达结果的所有权与增长

`StepOutcome` 拥有本拍的停车到达序列。`parking_arrivals()` 按稳定车辆顺序返回
`&[ParkingArrivalObservation]`，借用期只依赖这份结果。这样，宿主在同一帧内多次
步进仍能读取每一拍。比较和克隆按逻辑内容处理，存储形式、容量和重建过程不参与
相等判断。到达容器的 `Debug` 委托给逻辑切片，使现有 `StepOutcome` 轨迹比较
只看到有序内容。此处不将 Rust 调试文本约定为长期对外格式。结果不进世界快照。

P5 在每次步进开始收集时使用空序列。按规范顺序接纳每条到达，依次使用三种私有表示。

1. 空序列返回空切片。第一条记录直接放入结果，单条切片借用该值。这两种状态都
   无需为到达记录申请堆空间。
2. 第二条记录到达时，先确保向量能容纳两条。新向量执行可失败的
   `try_reserve(2)`，已有缓冲足够时直接复用。准备成功后再依次移入首条和第二条，
   切换到多条表示。
3. 后续只在容量不足时按当前追加需求增长。不得按预约总数预分配。真实增长失败
   在该条记录的位置返回 `ParkingObservationAllocFailed`，整拍不发布任何更新。

普通收集按拍初未到达、普通运动后到达的变化暂存记录。通过后才处理横移。横移
改变到达判定时按最终更新顺序重建。仅对有预约、拍末满足
入口与零速条件且拍末不在横移的车辆，检查以下两种情况，满足任一项只报一次。

- 拍初尚未满足到达条件。
- 拍初仍在横移，本拍已解除横移。即使拍初位置和速度已满足条件，也须触发重建
  并报告到达。

重建仍从首条内联开始，复用本拍已取得的向量容量，足够时不再预留。交付前将
空或单条结果归入相应表示，不让宿主为已移除的记录保留向量。最终条数不能证明
此前没有增长。普通收集或重建任一失败，均不交付原序列或部分重建结果。

**重建范围。** 已掌握普通到达和全部受横移影响的车辆时，可按规范更新位置
合并这两个集合。受影响的车辆须重判，覆盖新增、撤销和仍然到达的情况。相同车辆
只处理一次。重用向量时不得覆盖尚未读取的普通记录。新增项排在未读记录之前时，
可用已有余量腾挪，或借用现成暂存。若保护未读项或找齐并排好受影响车辆的代价过高，
直接遍历最终更新表。全表重建优先沿更新顺序按槽位排除没有停车预约的项，
再对可能命中的车辆核对完整句柄和代次，按需读取前后运动及横移状态。槽位相同
不能证明预约仍归当前车辆。两种办法都按最终序列追加，增长位置相同。

**生成时机的取舍。** 普通收集与运动一起完成，未改变到达集合时省去额外遍历。
若横移频繁移除记录，普通阶段为多条记录支付的分配可能没有交付收益。另测延迟到
横移通过后才生成最终序列，优先复用已知的到达行和受影响行，计入标记、归并、
补查及无变化拍的成本。这一变体让运动和已有横移的证明错误先于结果增长失败。
若选用，须同步调整阶段协议和宿主故障用例，统一替换普通收集规则。

## 7. Snapshot、回放与修订切换

### 7.1 Runtime Snapshot

每个停车 binding 保存：

```text
vehicle snapshot-local id
binding state: Reserved | Occupied
target:
  ExplicitSpace { parking_space_stable_id }
  VirtualPool { parking_facility_stable_id }
Reserved additionally:
  bound route is the vehicle record's snapshot_route_id
  entry_route_edge_index within the bound dynamic route
Reserved VirtualPool additionally:
  selected_entry { lane_edge_stable_id, progress_mm }
```

显式 target 的 entry/exit 和所有 target 的 capacity/membership counts 不重复入档；恢复从
目标共享修订解析并从 binding 重建。若存档同时保存派生 count，reader 必须拒绝该未登记
字段，不能容忍第二 authority。

route 不在 parking binding 中重复编码：Reserved binding 所属 route 必须是同一 vehicle
record 的 `snapshot_route_id`，确定性摘要中的 route-group 也覆盖该关系。恢复顺序：
解析/版本检查 → 稳定 identity 解析 → target/anchor/route 闭合 → 状态矩阵与前向可达
检查 → 资源守恒检查 → 分配新 runtime handles → 构建完整 aggregate → 原子发布。任何
一步失败都没有部分 world。

### 7.2 精确回放

精确回放要求相同语义容量和相同 command input sequence。容量不同可能改变后续 reserve
成败，因此只允许恢复，不宣称跨容量精确 replay 等价。digest 至少覆盖 parking binding
tag、target StableId、state、Reserved entry route occurrence、selected entry 与 stable
vehicle order。

### 7.3 跨修订迁移

迁移先按 StableId 解析 target：

| 变化                                               | 处理                                                     |
| -------------------------------------------------- | -------------------------------------------------------- |
| facility/space 同身份且兼容                        | 继续验证并重绑                                           |
| virtual capacity 增大                              | 允许                                                     |
| virtual capacity 减小但仍 `>= reserved+occupied`   | 允许                                                     |
| virtual capacity 小于现有 binding                  | 整体失败                                                 |
| bound facility/space 缺失或 kind 改变              | 整体失败                                                 |
| Reserved explicit entry 在目标修订中仍前向可达     | 以目标 space 当前静态 entry 继续重绑                     |
| Reserved explicit entry 移到 committed cursor 后方 | 整体失败；不倒车、不 teleport、不自动改派                |
| Reserved virtual selected entry 缺失/位移          | 整体失败                                                 |
| Occupied virtual facility 更换 entry               | 不影响该 parked binding                                  |
| Occupied virtual facility 无合法 exit              | 静态候选本身拒绝；不能发布                               |
| bound explicit space 被移出设施                    | target 仍是同一 space 时可保留；设施报表归属随新修订更新 |
| bound explicit space 被删除                        | 整体失败                                                 |

显式 reservation 不把静态 entry 重复写进快照；跨修订时从同一 `ParkingSpace` 的目标静态
事实重新解析，再用 §5.1 谓词相对车辆 committed cursor 检查前向可达。entry 向前移动可以
继续接近；移到 cursor 后方则整个事务失败。virtual reservation 保存的是 caller 已选的
semantic entry，必须 exact 重绑，不应用上述“采用目标当前 entry”规则。设施 StableId
不含 capacity、anchors 或成员集合，因此调整这些业务事实不会无谓创建新设施 identity；
迁移策略负责判断活动 binding 是否仍兼容。

## 8. Spatial 与 Adapter

Runtime 输出 committed pose source 时：

```text
Active                    -> PoseSource::Lane
Parked(ExplicitSpace)     -> PoseSource::Parking(space)
Parked(VirtualPool)       -> no committed pose source
Completed / not presented -> according to their own existing contract
```

Spatial 只采样传入的 Lane/ParkingSpace source，不接受 `ParkingFacility` pose，也不从设施
entry 推断 parked transform。

Adapter 的表现状态机：

1. park 命令成功且 committed status 为 virtual Parked 后，隐藏或回收表现实体；
2. park 失败时保持原 lane 表现；
3. leave 失败时继续隐藏；
4. leave 成功并出现 committed lane pose 后，才创建/复用并显示表现实体；
5. 车辆 identity/binding 由 Runtime typed observation/query 获取，不能由“这一帧没有 pose”
   反推 despawn 或停车。
6. `despawn_vehicle` 成功后，无论实体当前可见、隐藏还是已回收到表现池，Adapter 都必须
   原子删除 Runtime handle ↔ 宿主实体/池槽映射，并把该结果解释为真正移除；virtual
   Parked 的无 pose 本身绝不能触发这条路径。

Adapter 可以自行选择对象池和视觉过渡，但不能延迟、回滚或提前宣告 Runtime 的资源提交。

## 9. 复杂度与资源账本

定义：

- `F`：设施数；
- `S`：显式泊位数；
- `A`：全部 virtual entry/exit anchor 数；
- `C`：声明 virtual capacity 总和；
- `B`：实际 Reserved/Occupied parking binding 数；
- `V_cap`：世界配置的车辆容量；
- `H`：binding 槽位表覆盖的最高车辆下标加 1；安装时 `H = V_cap`；
- `V_active`：道路 Active vehicle 数。

目标边界：

| 路径                    | 时间/空间边界                                                                               |
| ----------------------- | ------------------------------------------------------------------------------------------- |
| shared static retained  | `O(F + S + A)`，与 `C` 无关                                                                 |
| 每世界 parking retained | `O(F + S + max(V_cap, H))`，与 `C` 无关；账本按槽位 `Vec` 的 `capacity` 计，不按 `B` 计     |
| reserve/park/cancel     | ordinal 已解析后摊销 `O(1)`；anchor membership 可用有序 range 查找                          |
| leave safety            | 一次扫描 `V_active` 并复用 route-aware occupancy 查询；不扫描 Parked 或 `C`                 |
| fixed tick              | `O(V_active + active constraints)`；不扫描 Parked、全部槽位或 `C`                           |
| snapshot/cutover        | `O(V + B + routes)`，无 `O(C)` 展开；binding 写入按车辆下标落槽，不按槽位顺序重排观察或快照 |

10 万声明虚拟容量、100 辆实际 parked 仍不展开具体车位。binding 槽位在安装时按车辆容量
建立，不随这 100 个 binding 逐条增长。句柄代际耗尽后追加的更高下标只在写入预检扩容。
10 万辆实际 parked 仍需要对应的 live vehicle 与 binding 状态，不能伪装成常数内存。

当前 `parking_sparse_scale_evidence` 对只改变 virtual capacity 的 10k/100k 两个根给出
相同 shared-static retained 与相同单 binding 世界分配形状；该证据只闭合 #541 的稀疏
容量轴，不替代 #543 对 #304 exact topology、制品和加载峰值的核算。

#543 负责在 #304 exact topology 上测 declarations、各 IR、静态制品、共享静态路网和
build/load 峰值；本设计不复制或改写其格式容量上限，所有判断回到对应静态格式正本。

### 9.1 命令批次成本与等价优化边界

上表是停车资源聚合的目标边界，不表示当前完整生命周期命令已达到相同复杂度。
#678 检查基线中，成功 park/leave 还调用 `rebuild_active_order`，从全部 live 车辆
保序重建 Active 向量；leave 的后车安全检查另扫描 Active。连续 leave 成功会改变
`ObservationStateSequence`，使下一次到达占用查询的命令重建索引。重复拒绝不改变
该序号，因而复用同一索引；不能把重复拒绝的优化当成连续成功的优化。

对只包含 leave、且到达安全检查的批次，设 `L` 为 live 数、`A_i` 为第 i 次命令前
Active 数、`S` 为成功数、`J` 为成功完成的占用重建次数（不含分配失败重试）。该基线
成本包括逐命令的 Active
访问及其路线出现记录/leader 查询、`J` 次完整占用构建，以及 `S × L` 次 live 访问和
相应 Active 写入。冷索引下 `J <= S + 1`；最后一次成功之后没有读取就不会额外
重建。占用构建按边数、实际车身片段数和桶内排序计成本，不能总以车辆数代替片段数。
调研入口、有限结构比较和测量口径见
[#678 命令研究][parking-commands-readme]。

内部等价优化须保持以下约束，不改变 §5.5 的准入判据：

1. Active 仍是 `live_order` 的保序投影。局部插入/移除不能以 slot 下标、hash 遍历或
   公共调用之外的批量延迟替代正式顺序；完整句柄世代和首错顺序必须保留。
2. 顺序定位缓存只属于 Derived，可由当前 live 顺序重建；spawn、despawn、replace、
   恢复和修订切换必须同步维护或失效。park/leave 仅改变状态时可以复用定位。
   所有可能失败的预留先于提交；可选缓存失败可以回退既有计算，不能增加部分提交。
3. 局部占用更新或覆盖层必须在每次成功命令返回前建立下一命令可见的完整状态；
   删除、槽位复用和 route/footprint 改变不能留下旧记录。占用记录中的顺序键、
   suffix minima、同车排除和跨边片段都属于等价性证明，不能只更新出口所在桶。
   来源标记与覆盖层只能在成功提交后一起前进；失败、step、restore/cutover 的失效
   边界须在实施设计中逐项闭合。固定 step 的正式索引仍消费唯一提交态。
4. 后车候选剪枝必须证明覆盖上游、所有合流分支、循环/重复出现记录和跨边车身，并
   按原稳定顺序执行精确谓词。仅查出口边、固定一层 predecessor 或仅按物理边去重
   不能作为完整性证明；没有证明时保留现有全扫描。

#696 保留 Active 向量，在成功 park 时保序移除，在成功 leave 时按 live 位置二分
定位后插入。定位表属于 Derived：slot 对应 `u32` live rank，查询同时核对完整句柄，
不以 slot 顺序替代 live 顺序。第一次成功 leave 在所有领域检查通过后、提交前按
实际槽位长度可失败预留；失败退回原有全量重建，不新增公共错误或改变首错。
仅追加 live 时复用旧前缀并补录新增成员；删除、replace 或整体重建使定位失效。
park/leave、普通 step 和 Completed 不改变 live 顺序，定位仍有效。恢复与跨修订
候选从空定位开始；同修订原地切换保留 live 句柄和顺序，因此可保留定位。

设 `H` 为实际槽位高水位。首次定位含 `O(H + L)` 初始化，热定位为 `O(log A_i)`；
Active 插入/删除仍有 `O(A_i)` 查找或连续内存移动。位置表保留容量按实际槽位增长，
不按声明 vehicle capacity 分配；堆成本为 `4 × positions.capacity()` 字节，另有
向量头和前缀长度的内联成本。连续 leave 成功不再各自扫描全部 live，但后车安全
扫描和 Occupancy 重建未改变。冷首次成功、热成功、全拒绝、高声明容量及高槽位
水位的实际 A/B 见 [#696 测量][active-order-readme]。
位图、分块顺序和占用覆盖层仍未升级为生产实现方案，不据此新增格式、公共 API
或并行路径。

## 10. 验证矩阵

#541 至少提供以下 directed 证据；通用 broad tests 不能替代边界反例：

### 10.1 静态/compiler/LFCA

- only-explicit、only-virtual、mixed factory、standalone space；
- capacity 0 + no anchors 合法（仅当有 explicit member）；capacity 0 + anchors 拒绝；
- capacity > 0 的 entry/exit 缺失、重复、越界、unknown edge 拒绝；
- source 顺序扰动产生相同 canonical anchors、identity 和 LFCA；
- `ParkingArea` 被唯一生产入口拒绝；格式版本、公共 registry、未知字段与 verifier
  拒绝面直接复用各自 SSOT 的既有测试，不在 #540 复制一份登记；
- clean regeneration 与静态制品 → SharedNetworkRevision round-trip；
- 10k/100k virtual capacity 不生成对应 ParkingSpace/geometry/relation 行。

### 10.2 Runtime lifecycle

- virtual capacity `1` 的 exact/exact+1、两车竞争和 caller order；
- mixed facility 中 explicit pool 与 virtual pool 独立守恒；
- 多入口 reservation 精确绑定，错误入口/route occurrence 失败零副作用；
- 同一 LaneEdge 上两个不同 progress 的 virtual anchor 必须由 selector 区分；只给
  facility + route occurrence 的输入在类型/校验边界不可表达；
- arrival 必须覆盖路线出现位置、整数毫米入口与零速的单项反例，并覆盖
  `SignalStop -> ParkingStop -> RouteEnd` exact-tie attribution；
- 用同拍到达不同目标的车辆覆盖空、单条、第二条和越过已有容量的后续增长。
  注入只命中真实增长。有余量或只有一条时不能屏蔽较晚的运动错误。第二条增长
  失败先于晚车运动错误，解除增长故障后须能观察到该运动错误。清除全部故障后
  同拍重试结果与独立无故障执行一致。后续增长用实测容量加一触发，不能假定第三条
  必然增长。LF_SYNTH 的 `AfterTransitions` 仅验证整拍回滚，另测真实增长。
- 横移重建覆盖空与单条、单条与多条的双向转换，以及长度不变但车辆或目标不同的
  情形。核对拍初仍在横移且已满足位置和零速条件的车辆，本拍解除横移时恰好报
  一次，继续横移时不报。区分合法交通输入的端到端验证与控制流注入，不将后者
  当成前者的可达性证据。
- 若普通收集两条而重建后只剩一条，普通第二条增长失败即终止，不进入横移处理。
  若普通收集一条而重建会产生两条，已有横移证明失败先报 `HandoffUnproven`。
  解除该故障再验证重建增长失败。重建仍有多条且旧容量足够时，增长故障不得命中。
- 逐项核对身份、目标、顺序、克隆、相等性与切片调试输出。以独立冻结的
  `phase_equivalence` 轨迹复核重试、各线程档与运动后端，不从候选输出重写夹具。
  Bevy 同帧多拍及后续一次失败后，复查先前保留的结果。
- 按普通条数、最终条数和成员是否改变记录联合分布。使用空、单条、多条、等长换车
  以及多条缩至单条的输入，分开核算分配、重分配、内联分支、重建遍历和同帧持有成本。
  对照全表重建与稀疏合并，计入受影响集合的发现、排序、去重和额外缓冲。用无预约、
  少量预约、密集预约和同槽换代核对过滤前后组装的车辆状态数与实际结果。比较延迟
  生成时也要计入最终成员的发现工作。另测宿主同帧连续收集四拍、逐条读取并在
  帧尾释放全部结果的耗时和峰值。
- reserve/rebind 拒绝已驶过的出现位置与同一出现位置上已驶过的毫米；
  相同入口毫米取 `carry_um` 为 0、1 或 999 时，到位和可达结果相同；
- park 前未到达、重复 park、错误 target、stale handle；
- 多出口 leave、same-edge/相邻边/车身跨边/repeated occurrence overlap、移动 direct
  follower unsafe 与静止 follower、错误出口；direct follower 覆盖 gap 小于/等于/略高于
  `min_gap`、1 mm tolerance 两侧、`carry_um` 使停车界不足的反例，以及 follower 可拍内停稳
  而整拍梯形行程超出停车界时应接受的离场；
  失败后仍 Parked/Occupied/无 pose；
- cancel、跨 route rebind 的 current occurrence 映射、车尾跨 predecessor 时不同 physical
  footprint 拒绝/相同 footprint 放行/车身完全进入当前边放行、三种 `VehicleStatus` 加可选
  Reserved/Occupied binding 的 despawn、route removal、explicit/virtual parked spawn；
- `NoChange` 逐字段反例：reserve/rebind 任一 route/occurrence/selector 改变必须失败而非
  no-op；cancel/leave/despawn/spawn 的重复调用不得被含糊吞掉；
- counts 从成员重算，stable member/observation order；
- Parked 不进入 occupancy/leader/motion/traversal。

### 10.3 Snapshot/replay/cutover

- explicit/virtual Reserved 与 Occupied save/load；
- same bytes + same input 的 digest/replay 等价；
- missing/wrong-kind target、duplicate binding、capacity overcommit 失败关闭；
- 状态矩阵、Reserved route ownership 与前向可达损坏失败关闭；
- capacity increase、safe decrease、unsafe decrease；
- reserved virtual selected entry 移除失败；reserved explicit entry 前移允许、移到车辆
  cursor 后方失败；occupied entry 变化按合同允许；
- zero-publish：任一 parking migration 失败不改变旧 world/root/cursors/Adapter。

### 10.4 Adapter/资源

- explicit Parked 仍有 space pose；virtual Parked 无 pose 但 vehicle 查询仍 live；
- 成功 park 后隐藏、失败 park 不隐藏；失败 leave 不显示、成功 leave 后显示；
- virtual Parked 无 pose 不触发 removal；成功 despawn 对可见/隐藏/已池化表现都恰好一次
  清除 Adapter 映射；失败 despawn 零副作用；
- 10k/100k 声明容量稀疏占用下无容量等长 allocation；
- 10k/100k 实际 parked 的 retained bytes 按车辆/binding 线性且无额外伪 space 放大。

## 11. 实施批次边界

- **#540 / G1**：本文、ADR、跨层影响、术语和 #304 停车 workload 合同已接受；不改
  production schema 或代码，也不把 Accepted 设计写成已经实现。
- **#541 / G2+**：当前 clean-break 实现消费静态制品正本，并同步
  Runtime/snapshot/cutover/Spatial/Adapter/API/fixtures/docs；定向证据按上节闭合。
- **#543 / research**：只做 exact capacity report；格式容量裁决留在对应独立正本。
- **#304**：消费已接受的停车部分；首版场景、其他域的支持/依赖/延期状态及整体 G1
  合同以[城市工作负载设计][chinese-style-city-workload]为准。该设计独立接受七项
  场景的有限矩阵；公交运营、出租派单、上下客与动态路侧摩擦明确延后，不由本停车
  设计追加为首版前置。停车部分自身的冻结不能代替整体 workload 的 G1 判断。

当前实现报告仍必须区分已满足、依赖绑定和明确延后的验收项。#541 的停车部分不完成
#542 的正式拓扑生成、#544 的车辆运行或 #545 的跨层取证；#543 的研究容量报告也不
代替这些交付。#304 整体 G1 接受不等于工作负载已经交付或达到 Product Pass。

[timed-clearance]: borrowed-turn-timed-clearance.md#grant
[parking-commands-readme]: https://github.com/illusion-tech/laneflow/blob/e267d4c9eead22d14f7111555a70c70637cd9f04/research/issue-678-parking-commands/README.md
[active-order-readme]: https://github.com/illusion-tech/laneflow/blob/e267d4c9eead22d14f7111555a70c70637cd9f04/research/issue-696-active-order/README.md
[chinese-style-city-workload]: chinese-style-city-workload.md
[issue-1904]: https://github.com/illusion-tech/laneflow/issues/1904
[issue-1925]: https://github.com/illusion-tech/laneflow/issues/1925
[pr-1946]: https://github.com/illusion-tech/laneflow/pull/1946
[adr-0036]: ../adr/0036-participant-profile-set-and-road-design-vehicle.md
[parking-rebind]: participant-profile-set.md#parking-rebind
[borrowed-lane-turns]: borrowed-lane-turns.md
