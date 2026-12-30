+++
schema_version = 1
id = "design-waiting-zone-conflict-right-of-way"
kind = "design"
status = "accepted"
revised_date = "2026-12-31"
summary = "定义等待区、冲突区与通行权联合分层。"
scope = "WaitingZone 本地准入、Conflict 路线出现记录、车辆级通行权、下游净空、 Parking 生命周期、持久化与 Runtime/Spatial/Adapter 边界"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/1272", "https://github.com/illusion-tech/laneflow/issues/235", "https://github.com/illusion-tech/laneflow/issues/282", "https://github.com/illusion-tech/laneflow/issues/284", "https://github.com/illusion-tech/laneflow/issues/1509", "https://github.com/illusion-tech/laneflow/issues/1512", "https://github.com/illusion-tech/laneflow/issues/1838", "https://github.com/illusion-tech/laneflow/issues/1790", "https://github.com/illusion-tech/laneflow/issues/1859", "https://github.com/illusion-tech/laneflow/issues/1874", "https://github.com/illusion-tech/laneflow/issues/1898", "https://github.com/illusion-tech/laneflow/issues/1903", "https://github.com/illusion-tech/laneflow/issues/1904"]
related = ["adr-0019", "adr-0036", "design-borrowed-lane-turns", "design-parking-system", "design-participant-profile-set", "design-signal-system", "design-traffic-runtime-conflict-occurrence", "design-traffic-runtime-integer-geometry", "design-traffic-runtime-near-gate-frontier", "design-traffic-runtime-revision-cutover", "design-traffic-runtime-right-of-way-policy", "design-traffic-runtime-shared-consumption", "design-traffic-runtime-snapshot", "design-traffic-runtime-waiting-zone", "design-vehicle-following"]
+++

# WaitingZone、ConflictZone 与通行权分层

<a id="applicability"></a>
## 适用边界与依据

本文定义等待区与正式冲突仲裁的联合架构；§8 包含停止目标的输入时序。

交付边界： WaitingZone 本地动态 authority 属于 #282；§6 的联合算法由 #235 接受，
#284 已交付 policy、downstream/Conflict 组合仲裁、持久化、修订迁移与生产 fixed tick。
§6.11 的叠放序列、叠放间距和限时驶离条件，以及 §6.6 中登记横移的硬边界，由 #1874 接受，运行时已实现
（#1879）。
§6.4.1 由 #1838 接受，#1842 已交付运行时实现，并取消转换器对让行死锁的拒绝。
旁支前车的规则由 #1790 接受，运行时已实现，涉及 §6.4.1 中旁支前车与“得不到下游空间”两处、§6.6 的
略过条件和授权后的空间保障，以及 §6.11 的直接前车。它们与 `vehicle-following.md` §6.6 同时交付。
间距段的规则由 #1859 接受，运行时已实现，涉及 §6.6、§6.9 和 §6.11。
腾让义务随预约保存（§6.11）由 #1898 接受，运行时已实现（#1879）。

按 [#1904][issue-1904] 与 [ADR 0036][adr-0036]，编译器按
总长上限核对下一道机动门前的物理空间，绑定仍按实际路线、车长和最小车距检查。叠放间距由世界绑定
的车型和固定步长决定，纳入世界绑定的认证，单独切换路网不会改变它。停车路线重绑时，即使腾让义务
允许改变来路，也须保留仍受尺寸约束的机动路径出现记录。见[参与者配置集与设计车辆][participant-profile-set]
§3.4、§4.5、§5.3 和 §5.5。

[借道转弯设计][borrowed-lane-turns] §4 至 §7 规定借道路径的冲突保护、让行和排空条件。
生产仍拒绝借道。隔离验收中，同一借道路径在适用本文 §6.11 前还要核对前车车尾与出口的位置。合法跟入仍须满足
本文 §6.11 的间隙、叠放和腾让义务。受配时约束的预约还须按该文 §5.4 保留清空窗口，
期限届满不能替代车尾清空。预约释放后仍须遵守该文 §4.3 的跟车条件。
同一门保护多个冲突区时，部分通行段清空不释放整份预约。按该次经过的最远清空点核对
车尾，恰到该点才可释放。提前放车和冷恢复都使用同一边界。

关联文档：

- `traffic-runtime-waiting-zone.md`
- `traffic-runtime-conflict-occurrence.md`
- [`traffic-runtime-right-of-way-policy.md`][right-of-way]（#284 已接受实施合同）
- `traffic-runtime-shared-consumption.md`
- `traffic-runtime-integer-geometry.md`
- `traffic-runtime-snapshot.md`
- `traffic-runtime-revision-cutover.md`
- `parking-system.md`
- `signal-system.md`
- `vehicle-following.md`
- `../adr/0019-waiting-zone-conflict-right-of-way-authority.md`
- GitHub: #235、#281、#282、#283、#284、#541、#559

## 1. 当前基线与用途

本文描述 Waiting、Conflict 和 downstream clearance 在同一车辆 traversal 中如何组合，
并给各实施批次划定唯一 ownership。#282 的字段、固定步进、持久化和验收细节见
`traffic-runtime-waiting-zone.md`；本文不另造一套实现合同。

当前生产基线为：

- LFCA `formatVersion = 13`，受检 LFCA 构造唯一 `SharedNetworkRevision`；
- `TrafficWorld` 是唯一运行世界；
- 已提交纵向 authority 是整数毫米、`mm/s` 与 `carry_um`；
- WaitingZone identity、entry/release Gate、`maxOccupancy` 和 route
  `WaitingOccurrence` 已存在；
- `ParkingBinding`、reserve/park/leave/rebind/despawn 生命周期已存在；
- `ConflictPassageOccurrence`、`route_conflict_occurrence_capacity`、路线 conflict
  Gate ranges、正式组合仲裁及 lifecycle/restore/cutover authority 检查已存在；
- 当前实现使用 LFRS 11、runtime state 9、deterministic digest 12。§6.11 的预约终点
  与任意位置换道的登记窗口、已提交横移及组合预约一同入档，字段见 `traffic-runtime-snapshot.md` §2.1；
  腾让义务见同文 §2.2。

#282 只新增 WaitingZone 本地动态能力。#284 已将 Conflict/right-of-way 组合资源、
持久状态和生产固定步进接入同一 `TrafficWorld`。

## 2. Authority 地图

| 对象或职责                                                    | 唯一 owner                     | 本阶段合同                                  |
| ------------------------------------------------------------- | ------------------------------ | ------------------------------------------- |
| WaitingZone 静态 identity、entry/release Gate、`maxOccupancy` | LFCA / `SharedNetworkRevision` | Runtime 只消费受检 ordinal 和局部整数距离   |
| Waiting membership、occupancy、counter、queue、phase          | `TrafficWorld` / #282          | 本地动态 authority                          |
| zone-local `WaitingAdmissionClaim`                            | `TrafficWorld` / #282          | 只证明一个 WaitingZone 的 admission/storage |
| `ConflictPassageOccurrence` 与 conflict Gate ranges           | 路线编译器 / #559              | route-local 派生热表                        |
| Conflict interior lifecycle authority guard                   | `TrafficWorld` / #284          | 普通命令不凭空创建 reservation              |
| downstream-clearance claim                                    | `TrafficWorld` / #284          | 通用物理下游资源                            |
| `ConflictArbiter`、grant、reservation、腾让义务               | `TrafficWorld` / #284、#1898   | 车辆级冲突 authority                        |
| Waiting/Conflict/downstream 组合 ledger                       | `TrafficWorld` / #284          | 原子取得、未提交选择与 cycle prevention     |
| signal indication                                             | Signal Runtime                 | 许可输入，不是最终车辆 grant                |
| canonical 3D 几何与 pairing validation                        | Spatial                        | 不反推行为或修改 claim                      |
| 只读状态与事件消费                                            | Adapter / Scenario / caller    | 不获得 mutation authority                   |

## 3. 静态区间与路线出现记录

### 3.1 WaitingZone

WaitingZone 是同一 ManeuverPath 上 entry/release Gate 之间的有界区域。相邻 zone 可以
共享 release/entry boundary；内部重叠或嵌套由静态验证拒绝。

路线注册按 route order 编译：

```text
WaitingOccurrence
  zone
  maneuverOccurrenceIndex
  entryHop
  releaseHop
  storageLengthMm
```

`storageLengthMm` 是 zone-local 有界整数毫米距离，不使用可能因更早 route prefix
溢出而错误拒绝合法局部区间的全路线 `u32` 前缀。路线注册保持
profile-agnostic；实际车型能否放入空 zone 在 Active 候选绑定时验证。

### 3.2 Conflict passage

#559 已按稳定 stream/passage identity 编译：

```text
ConflictPassageOccurrence
  conflictZone
  participantStream
  maneuverOccurrenceIndex
  conflictGateRange
  entry/clearance route-local anchors
```

具体字段以 `traffic-runtime-conflict-occurrence.md` 为准。出现记录数量由
`route_conflict_occurrence_capacity` 独立约束，不能借用 Waiting 数量、route edge
数量或 `vehicle_capacity` 猜测。

### 3.3 绑定时能力检查

`spawn_vehicle`、`replace_completed_vehicle` 与 `leave_parking` 产生的无既有 Waiting
authority 的 Active 候选必须依次通过：

1. 现有 Access、route/cursor/progress/speed 与 Parking 合法性；
2. future Waiting occurrence 的 empty-zone 车型可行性与 stateful interior guard；
3. 正式 Conflict authority 的 Gate side、reservation 与整车身检查；
4. existing occupancy/no-overlap 等提交前验证。

任一步失败都保持旧 world、旧 lifecycle 状态和 command cursor。Gate 上游与边界由后续
fixed tick 正式仲裁；普通命令试图在 passage 内创建无 reservation 状态时返回
`ConflictAuthorityRequired`。

`rebind_parking_route` 先执行 #541 的 current occurrence 与完整 physical footprint
等价检查。已有 traversal/membership 时，目标 route 必须按稳定 ManeuverPath、Gate 与
WaitingZone identity 精确映射当前 phase、crossing side、membership、admission sequence
与 release Gate；queue/occupancy/counter 原样保留。没有既有 authority 时才执行上述
interior guard。任一映射失败都不改变旧 route、Parking 或 Waiting 状态。

`reserve_parking` 与 `rebind_parking_route` 还必须对实际选择的 Parking entry 执行
route-specific Waiting 检查。按精确 route occurrence/hop 和 segmented route anchor，
entry 落在任一 Waiting occurrence 的
`[waitingEntryBoundary, waitingReleaseBoundary]` 时拒绝；entry 正好在 Waiting entry
boundary 时虽没有 membership，仍有 `PreGate` traversal。绑定还必须证明 exact parking
arrival 提交后没有 traversal state，覆盖 entry 上游但仍处于 stateful maneuver 的锚点。
该规则同样用于 restore 与 same/cross-revision cutover，不让 route registration 全局
禁止未被选择的停车 entry。

## 4. 车辆 traversal 与正交状态

#282 的 committed traversal phase 为：

```text
PreGate -> Committed -> Waiting -> Committed -> ... -> completed traversal
```

- `PreGate`：尚未跨过当前 stateful entry Gate，无 Waiting membership；
- `Committed`：已经跨过 entry，可能仍在 zone 内运动并持有 membership；
- `Waiting`：member 已到 release Gate，且 release Gate 是最终最严格约束的归因；
- release 重新允许但车辆尚未 crossing 时，回到 `Committed`，membership 不变；
- successful release crossing 才移除 membership；
- shared release/next-entry boundary 在一个事务内先 leave、后 enter。

`Clearing` 与正式 Conflict reservation、tail-clear、快照、恢复和切换验证共同实现；
其 authority 与 Waiting membership 的边界见 §6.8。

Waiting membership 与 `ParkingBinding` 正交：

- `Active + Reserved` 可继续拥有 Waiting membership；
- Parking 预约不改变 Waiting queue；
- 合法 Parking arrival 后不得仍有 traversal state，且 entry 不得落入相关 Waiting
  occurrence 的 `[entry, release]`；非法 reserve/rebind 原子失败，不通过停车自动清除
  traversal 或 membership；
- `park_vehicle` 前 traversal/membership 必须已清空；
- Parked 与 Completed 不得持有 Waiting membership；
- 离场创建的新 Active 候选从无 membership 开始；
- completion、replace、despawn、route rebind/remove 都不得留下悬空 link 或 occupancy。

## 5. #282 的本地 admission 与物理存储

### 5.1 每 tick 的有限 horizon

每辆车每 tick 只为 route order 中最早一个尚未持有的 Waiting occurrence 请求新
`WaitingAdmissionClaim`。即使 unconstrained motion 能在同 tick 到达第二个 Waiting
entry，也只能到该 boundary，下一 tick 再申请。

车辆 tick-start 已持有旧 membership 时，shared release/next-entry 上的 next entry 是
本 tick 唯一可请求的新 claim，并与旧 membership release 原子替换。

该规则解决的是 #282 的现实实施边界：本地 reducer 不产生半成功的多 zone claim。
它不是网络级 deadlock 算法；跨 zone 原子取得、未提交 bundle 选择和 prospective cycle
prevention 归 #284。

### 5.2 本地容量与存储

同一 zone reducer 只观察：

```text
tickStartOccupancy + earlierStagedAdmissionCount < maxOccupancy
```

同 tick staged release 不返还 capacity。claim 还必须证明实际车身能放入 zone，满足
队尾车辆作为 leader 时的 minimum gap，并与 committed/staged member no-overlap。

`maxOccupancy` 不等于固定 slot 数。同样两辆车在不同长度和 gap 下可能得到不同结果；
这是现实车辆组合，不是需要通过理论 worst-case 常驻预算解决的问题。

取得 claim 只移除对应 Waiting entry stop，不能越过 leader、signal、RouteEnd、
ParkingStop 或任何更严格 hard boundary。未 crossing 的 claim tick 末失效，不消费
admission sequence。

## 6. #284 的组合仲裁

本节以当前规范保存 #235 已接受、由 #284 生产化的 right-of-way/policy/arbiter 语义；
ownership 分离不重新打开这些算法选择。#282 的本地 Waiting reducer 与本节组合仲裁
共同运行，不能用本地 claim 或简化 ledger 取代完整资源证明。

### 6.1 authority、当前输入与交付边界

最终 vehicle-specific right-of-way authority 是 `TrafficWorld` 私有
`ConflictArbiter`：

- policy 只把已提交 signal/regulatory snapshot 解释为
  `DenyAndStop | Candidate(Protected | Permissive | Uncontrolled)`；
- `ConflictArbiter` 才结合 Waiting state、`ConflictPassageOccurrence`、approach
  frontier、gap、Conflict occupancy/reservation 与 downstream storage 决定 grant；
- candidate producer 只读 tick-start snapshot；唯一 single-writer reducer 拥有
  tick-local claim ledger mutation；
- Adapter、Scenario、SignalController、Spatial 与 caller 只能读取 committed decision、
  state 和 event，不能注入 winner、grant 或 reservation。

当前共享静态路网仍是受检 LFCA / `SharedNetworkRevision`，route conflict operands 来自 #559
已经交付的 `ConflictPassageOccurrence`、Gate ranges 与
`route_conflict_occurrence_capacity`。regulation/policy source 由两个官方前端经唯一
compiler/LFCA/shared static network 路径引入。`TrafficWorld` 不解析文件。
具体来源、世界绑定与唯一原子版本组合见
[`traffic-runtime-right-of-way-policy.md`][right-of-way] §2–§8；
该合同与正式 Runtime state/digest 共同实现。

#284 消费 #282 已提交的 Waiting membership、occupancy、counter 与 local admission
outcome，但 mutation owner 仍留在各 zone reducer。#284 将 zone-local claim 纳入
组合事务，不能重新定义 Waiting queue、admission sequence 或释放语义。

### 6.2 policy normalization

目标语义 shape 保持：

```text
RegulationIdentity
  jurisdiction
  version
  source?

RightOfWayPolicySet
  regulation
  evidenceRefs[]
  gapProfiles[]
  streamRules[]

StreamRightOfWayRule
  participantStream
  participantClasses[]? // omitted = fallback
  priority              // higher first
  yieldToStreams[]
  gapProfile?

GapAcceptanceProfile
  minimumLeadGapMs
  minimumLagGapMs
  clearanceBufferMs
```

normalization 必须在 world/policy 安装前完成并失败原子：

- Scenario/world 显式 pin policy identity；业务时间、历法与规则启用时机由宿主产品
  决定，覆盖游戏、数字孪生、仿真等场景。核心不按真实公历或宿主墙钟筛选规则，
  不按“最新”猜测，也不在 tick 热切换；
- 重复或 dangling evidence/rule/profile 引用拒绝；provenance 用于追溯，
  不触发网络抓取或按日期判定策略有效性；
- participant class specificity 使用已受检 class hierarchy；显式 class 规则优先于
  fallback，同 specificity/priority 的冲突拒绝，不在 tick 做字符串或祖先遍历；
- self-yield、duplicate yield edge、严格 priority cycle、未共享 passage cell 的 yield
  target 拒绝；同 priority all-way-stop 使用稳定 arrival ticket，不伪造 yield cycle；
- 对每个受静态 Access 允许、可能形成 active Conflict passage 的 `(stream, ParticipantClass)`，
  必须恰好解析一个 `ResolvedStreamRule`；missing/ambiguous 不默认 allow、deny 或 priority；
- yield set 非空时 gap profile 必填，空时必须省略；target stream 的所有准入类别
  effective priority 必须严格高于 subject，否则需要显式 target-class 设计并返回 G1；
- 每个 subject static passage cell 按自身 `ConflictPassageAddress` 预编译 exact
  `yieldTargetCellRange`；target 不参加该 cell 所属 zone 时不合成 missing cell；
- target ranges 按 stable canonical rank 编译，wire declaration order 只参与
  normalization first-error；tick 不做 zone × stream、route × policy 笛卡尔查询；
- 一个 Gate coverage 包含多个 subject streams 时逐 cell 解析 rule，candidate policy
  priority 取 distinct resolved rules 的最小值；yield/gap 仍按各 cell 的 exact range
  求值，不能任选第一条、最后一条或最高 priority；
- pure Waiting request 没有 Conflict policy row，priority 必须用显式 absent rank 表达，
  不能造一个默认数值 priority。

`Protected` 只跳过 yield/gap，不跳过 rule resolution、Conflict occupancy/reservation、
downstream clearance 或 motion safety；`Permissive` 与 `Uncontrolled` 都执行 policy
yield/gap。任一 signal/Access/regulatory deny 都得到 `DenyAndStop`，任何 policy allow
不能覆盖另一个约束平面的 deny。

policy 安装还必须对全部 steady signal phase 做 protected coherence：两个 Gate coverage
共享 incompatible ConflictZone，且某对准入类别在同一 phase 都会得到
`Candidate(Protected)` 时，安装失败；不能把错误 authoring 静默降级为运行时排队。

#### 6.2.1 中国机动车红灯右转的最小策略

#284 首版包含中国机动车红灯条件右转。法规依据是
[《中华人民共和国道路交通安全法实施条例》2017 年修订本][moj-law]
第 38、41、51、53 条；国家行政法规库将该版本列为现行有效，本次核验日期为
2026-09-02。圆形灯、方向指示灯及禁止右转标志的区别同时参照
[盐城市公安局 2025-11-26 公开说明][yancheng-notice]。
本节将已核实规则映射为运行时合同，不把地方说明作为额外的全国性法规。

- 普通圆形红灯、右转且没有适用的禁止右转约束时，在不妨碍被放行车辆、行人的
  条件下可以通行。中国策略将其解析为 `Candidate(Permissive)`，仍须取得最终 grant。
- 适用于该右转方向的箭头红灯，或适用的“禁止右转”“红灯时禁止右转”约束，解析为
  `DenyAndStop`。不能因为车辆是右转就绕过该限制，也不能把其他方向的箭头灯误用到右转。
- 同车道前车正在等候放行时，右转车辆依次等候；没有方向指示灯时还须表达转弯让直行、
  相对方向右转让左转。前方路口交通阻塞时不得进入。这些分别由编译的让行关系、
  Waiting/leader 顺序和 mandatory downstream-clearance 共同落实。
- source 必须明确表示适用的灯态解释、机动方向和禁令条件，经唯一 compiler/LFCA/shared static network
  路径规范化。`signalControl:none` 不是“没有右转专用灯”的别名：普通圆形灯仍有真实
  信号组绑定。缺失或含糊的输入不能当成圆形灯，也不能推断不存在禁令。
- `SignalAspect::Red` 本身不预先生成不可撤销的 deny；先由已 pin 的地区策略解释灯态，
  再组合真实的 signal/Access/regulatory deny。已解析的 deny 仍不能被其他 allow 覆盖。
  不在 SignalController 或 Adapter 内硬编码中国右转特例。

全国规则、地区/标志限制与工程间隙参数分别保留来源和版本。法规中的行人让行义务不因
当前 Runtime 只实现机动车而消失；#284 的可运行参考场景和支持声明限定为已建模的
机动车冲突，不能将未实现的行人/非机动车交通当作已经验证安全。更广泛的中国复杂道路
法规矩阵和跨层场景由 #238、#285 承接。

#### 6.2.2 首版参考间隙参数

#284 提供一套由项目维护、具名且版本化的保守参考 `GapAcceptanceProfile`，调用方必须
显式选入 policy；缺失必需参数仍拒绝，不新增隐式 fallback。具体数值通过短长车型、
让行汇入、无保护转向、饱和主路和下游堵塞的受控场景确定，并记录适用范围、通行量、
等待分布与拒绝归因。这些数值是工程参考，不冒充法规规定或专业交通工程校准结果；
参数调整不得放宽本设计的安全不变量。

### 6.3 Gate evaluation frontier 与稳定 candidate

next Gate 已进入本 tick lookahead 的车辆都进入 Gate evaluation frontier；不能因 Waiting
已满、gap/downstream 不足或 request 构造失败而从 latest decision 消失：

- regulatory deny：`NotEvaluated`，保留 GateStop；
- candidate 的 coverage 没有 Waiting/Conflict/downstream resource：`NotRequired`；
- finite authoritative input 下 Waiting、gap、Conflict 或 downstream 不满足：
  `NoGrant(reason)` normal outcome；
- metadata/handle/状态不变量破坏：step error，整个 tick 不提交；
- 只有完整 request 与稳定 `firstEligibleTick` 的车辆进入 arbitration candidate set。

Gate 求值以已编译路线的有序 `gate_hops` 为入口，先定位本拍可达 Gate，再判断法规与
资源需求；不能从非空 Conflict coverage 或已通过本地准入的 Waiting plan 反推求值范围。
无资源 Gate 不截断同拍后续 Gate 的资源准备，其决定不进入资源候选排序；运动约束完成
后按最终可达范围生成 `NotRequired` 或 `NotEvaluated`，避免报告被前方资源拒绝挡住的
Gate，并覆盖车辆持有旧 reservation 或本拍新 grant 后实际经过的无资源 Gate。
Waiting 本地拒绝分别以 `WaitingCapacity`、`WaitingPhysicalStorage` 进入
Conflict/Gate 决定批次；只有取得本地 entitlement 的 Waiting 请求可构造资源候选。

candidate 规范排序键为：

```text
(
  protectedRank ASC,                 // Protected = 0
  policyPriorityPresentRank ASC,     // conflict-backed = 0, pure Waiting = 1
  candidateRightOfWayPriority DESC,  // present 时为 coverage minimum
  firstEligibleTick ASC,
  waitingTicketPresentRank ASC,      // existing member = 0
  waitingAdmissionSequenceOrZero ASC,
  vehicleUpdateSequence ASC
)
```

任何需要新 `WaitingAdmissionClaim` 的 request 都必须先取得 zone-local
`WaitingAdmissionEntitlement`。它是 tick-local、不可提交、不可由 Adapter 构造的
eligibility token，不是第二套 Waiting authority：

1. 按 WaitingZone 分组，从同一 tick-start snapshot 冻结 §7.1 的
   `(approachDistanceMm, vehicleUpdateSequence, entryHop)`；
2. 在 staged release 不返还 capacity 的前提下，按该顺序预演本地 count/storage，只有
   物理队首到可用名额范围内的 request 取得 entitlement；
3. entitlement 进入 candidate bundle，但 occupancy、queue、counter 和最终 claim 仍只由
   `TrafficWorld` 的 Waiting reducer 在组合事务成功时提交；
4. §6.3 的法规/冲突全局键只排列已经通过本地 entitlement 的 bundle，不能让较高
   `candidateRightOfWayPriority`、较早 ticket 或 existing-member rank 把同 zone 物理后车
   提到前车之前。

若物理前车随后因 Conflict/gap/downstream no-grant 或更严格 motion constraint 未 crossing，
同 tick 不把 entitlement 转授给其物理后车：后车不能越过前车，转授只会恢复活锁。
不同 WaitingZone 的 `approachDistanceMm` 没有可比较的全局坐标，因此不得把它直接插入
§6.3 全局 comparator。

组合 reducer 以各 zone 的就绪游标保存上述局部先后关系，只在当前可处理的队首与
无 Waiting 前驱的 request 之间比较全局键。一个 request 完成求值后才开放其后继；
后继已有的冻结 entitlement 不因前驱失败而取消，也不得重新分配失败 request 的名额。
物理前驱仍由路线和 occupancy 确定，不能将不同汇入支路仅因 zone 相同视为同一车道。

presence rank 不能用合法整数 sentinel 冒充 absent。`firstEligibleTick` 在车辆首次满足
同一 Gate occurrence arrival predicate 时建立；离开 lookahead、换 route/occurrence、
crossing 或法规判定变为拒绝后清除，predicate 持续成立时保留原值。
raw vehicle/route/entity handle、worker、锁竞争、HashMap iteration 与
proposal 完成顺序都不得参与业务排序。

### 6.4 directed lower-bound ETA 与 top-two frontier

v1 保留性能优先、保守确定性的 current/upcoming/repeated-passage frontier，不引入概率
driver model、长时域 trajectory search 或 per-Junction solver dispatch。

policy 安装对每条 yield rule checked 计算：

```text
requiredLeadMs = fixedDeltaTimeMs + minimumLeadGapMs + clearanceBufferMs
maxRequiredLeadMs = max(all requiredLeadMs)
frontierProofHorizonMs = maxRequiredLeadMs + 1
```

所有加法必须在 portable integer-ms 上 checked；超界使安装失败。route compiler 复用
#559 occurrence，并构造从任意 cursor 开始有界访问 current/upcoming/repeated passage 的
forward range/index；不能为每个 cursor 复制 remainder list，也不能只看当前 maneuver。

Committed longitudinal authority 仍是 integer `progress_mm / speed_mm_s / carry_um`。对
cursor 到 passage entry 的 segmented route distance，先得到 exact integer millimetres，
再把 `carry_um` 作为 1/1000 mm 的已前进余数扣除，形成非负 directed lower enclosure：

```text
dLowerMm = lower_sub(
  exactF64(segmentedDistanceMm),
  upper_div(exactF64(carry_um), 1000.0))
vUpperMmPerSecond = exactF64(speed_mm_s)
aUpperMmPerSecondSquared =
  upper_mul(exactF64(maxAccelerationMetersPerSecondSquared_f32), 1000.0)

if dLowerMm == 0:
  etaLowerSeconds = 0
else if aUpperMmPerSecondSquared > 0:
  etaLowerSeconds = lower_div(
    lower_mul(2, dLowerMm),
    upper_add(
      upper_sqrt(upper_add(
        upper_mul(vUpperMmPerSecond, vUpperMmPerSecond),
        upper_mul(upper_mul(2, aUpperMmPerSecondSquared), dLowerMm))),
      vUpperMmPerSecond))
else if vUpperMmPerSecond > 0:
  etaLowerSeconds = lower_div(dLowerMm, vUpperMmPerSecond)
else:
  OutsideHorizon

foeEarliestEntryMs = floor(max(0, lower_mul(etaLowerSeconds, 1000.0)))
```

canonical `f32` acceleration 转 `f64` 是 exact，随后显式向上乘 1000；整数 mm、mm/s 与
`carry_um` 转换不先走 round-to-nearest 米制状态。`lower_* / upper_*` 对 `+ - * / sqrt`
按指定方向扩一 representable value；NaN、非法除数、upper infinity、checked floor 转换
失败或无法证明运行环境 primitive 契约时得到 `Unprovable`，不是 optimistic finite。
公式、operation order 与上下界方向属于合同，不能换成普通“数学等价”式后直接 floor。

Outside proof 使用同一 upper speed/acceleration 与
`frontierProofHorizonMs` 的 upper travel enclosure；只有严格证明最大可达距离仍小于
`dLowerMm` 才是 `OutsideHorizon`。无法严格证明时继续 ETA；仍失败才是
`Unprovable`。`OutsideHorizon` 不贡献，`Unprovable` 是保守 normal no-grant。

同车同拍的 frontier 遍历只准备一次 carry 上界、速度、加速度上界、proof horizon
可达距离上界及二次项公共因子。准备对象只在该车辆遍历的栈上存在，不跨车辆或 tick
保留；无未来冲突出现记录时无需准备。每个出现记录仍独立验证 exact distance，按上述
directed 运算顺序计算距离下界及 ETA，保留 `Finite(0)`、`OutsideHorizon` 和
`Unprovable` 边界。不重结合浮点表达式、不改变 `next_up` / `next_down` 的位置。

frontier cell 使用 static `ConflictPassageAddress`/zone cell，不按动态 Route occurrence
建表。每个 vehicle 对同一 cell 的 current/upcoming/repeated contributions 先 owner-local
归约：任一 `Unprovable` 则 owner 为 `Unprovable`，否则取最小 `Finite(ms)`。cell 只保存
按下列顺序最保守的 top-two distinct owners：

```text
Unprovable before Finite
Finite(ms) by ms ASC
exact tie by vehicleUpdateSequence ASC
```

candidate 查询 `valueExcluding(subject)`：first owner 不是 subject 时取 first，是 subject
时取 second；两者均无才是 `OutsideHorizon`。因此 looping/repeated Route 的 subject 自己
不会阻塞自己，其他 vehicle 仍保留；retained cells 不随动态 Route 数复制。

#### 6.4.1 被等候车辆挡住的来车（#1838）

等候让行的车辆会挡住同车道的后车。后车若仍按随时可能到来计入，对向车辆等它，它等前车，
前车又等对向车辆，三方都不能放行。因此，能证明越不过 Gate 的来车不向该 Gate 之后的
cell 贡献接近记录。

**等候车辆**是拍初已在某个 Gate occurrence 上有 `firstEligibleTick` 的 Active 车辆：
它在此前的 tick 已经申请，至今没有越过这道 Gate。未 crossing 的 grant 不跨 tick 保留
（§6.8），所以它此时没有这道 Gate 的 reservation；不论能否舒适停住，Gate 硬约束都使它
本拍重新获准之前不能越过。

**最远位置**。从来车 `v` 起，沿各车自己的路线逐辆取前车，直到第一辆等候车辆。前车按
`vehicle-following.md` §6.2 与 §6.6 取最近的 Active 车辆，间隙并列时按同文 §6.6 的次序取一辆，
不受跟车前视与 `bumper_gap_horizon` 限制。假定等候车辆至多前进到它的 Gate，后面各车依次至多前进到
前车车尾之后一个自身 `minGap` 处，已经更近的保持原位，由此得到 `v` 车头的最远位置。后车能
前进的最远距离按不小于前车的计算：间距已不足 `minGap` 时，不从中扣除不足的部分。这一距离因此
沿车队向后不减；与逐辆扣除相比，只会多计入来车，不会少计入。

已经**停稳**的车辆取当前位置，停稳时留下的毫米级余量不算作还能前进。停稳从等候车辆起向后
逐辆判定：等候车辆速度为 0，且到它的 Gate 的余量已不足以使它前进；其后的车辆速度为 0，前车
已停稳，且扣除 `minGap` 后到前车车尾的余量已不足以使它前进。因此只要等候车辆不离开，停稳的
车辆就一直停在原处。前车没有停稳时，后车即使本拍不能前进，也按前车的最远位置计算。

出现下列任一情况时，`v` 没有最远位置：

- 链上没有等候车辆，或前车关系成环；
- 链上某两辆前后相邻的车各自前进到最远位置之前，按同一取法已不再是前后车，例如前车的车尾
  离开了后车的路线，或其中一辆的车尾越过了旁支前车关系的让开位置；
- 链上某辆旁支前车可以按 §6.6 略过；
- 所需的路线、距离或车辆参数无法确定。

**不计入的条件**。对 `v` 的每个冲突出现记录，同时满足以下各项时不贡献，与 ETA 的类别
无关：

1. `v` 没有冲突 reservation；
2. `v` 有最远位置，且满足以下之一：
   - 不越过绑定该出现记录的 Gate；
   - 到不了这道 Gate 的 `clearanceFrontTarget`（§6.6）。前车离开之前，`v` 得不到所需的下游空间，
     这道 Gate 不会放行它；
3. `v` 以紧急减速度能停在这道 Gate 前，判据与 `traffic-runtime-near-gate-frontier.md`
   §5 的红灯判据相同。

`v` 自身是等候车辆时，同样只看它的前车；前方没有等候车辆就照常计入，因此队首之间仍按
优先关系让行。不计入先于车辆内归约和 top-two 归约，否则被挡住的来车会占去名额，遮住
仍会到来的车辆。

条件 2 的第二种情形是旁支前车所必需的。例如两侧各有左转和直行共用入口车道，左转车在路口内等候，
车尾越过了停止线却没有让开。直行车被它挡在停止线，到它的车尾还有几米，最远位置因此越过 Gate。
若照常计入，两侧的左转车各等对向直行车，直行车又等各自前面的左转车，都不能放行。

判断只读拍初已提交状态，每拍重新进行，不新增持久状态，不进快照与摘要；结果与遍历顺序、
worker 数无关。

**安全性**。cell 的独占仍由 reservation 与组合 ledger 保证，本节只改变提前间隙计入哪些
来车。等候车辆没有离开时，`v` 越不过自己的 Gate。

等候车辆在本拍离开时，条件 2 的两种情形分别如下：

- 最远位置不越过 Gate：`v` 本拍仍以拍初的前车位置为界。前车在 `bumper_gap_horizon` 以内时按
  `vehicle-following.md` §10.2 跟车；在此以外时，该视窗已计入本拍加速后的紧急制动距离（同文
  §10.1）。因此拍初跟车可行的 `v`，拍末仍能以紧急减速度停在最远位置之前；
- 到不了 `clearanceFrontTarget`：`v` 本拍的下游空间按拍初的前车位置求值，仍然不足，不会获准。
  它按条件 3 停在 Gate 前。

下一 tick 按已提交状态求值。对向车辆若已 crossing 且尚未清空 `v` 要用的 cell，它持有的
资源对 `v` 是已知持续阻塞，`v` 停在 Gate 前，至多多等到该车清空；若它没有 crossing 或
已经清空，`v` 按通常的占用与滞后间隙规则求值。拍初跟车不可行的车辆仍按既有几何投影处理，
本节不改变其结果。

**能解开的循环等候**。一组车辆同时满足以下条件时，至少有一辆队首不再因提前间隙被拒：

1. 全部静止，彼此只因提前间隙或前车而等候。因前车而等候的车辆已停稳，或停在 Gate 前、只因前车
   占用下游空间而得不到授权；
2. 没有车辆持有尚未释放的 reservation；
3. 被计入的队首所等候的 Gate，就是绑定该出现记录的 Gate；
4. Gate 级让行关系无环。Gate G 的 coverage 中任一 cell 让行于绑定 Gate G' 的 stream 时，
   G 指向 G'。

停稳的车辆都取当前位置，因此前车关系不变，最远位置不越过尚未通过的 Gate，紧急制动条件也
成立。因下游空间不足而停在 Gate 前的车辆，到不了 `clearanceFrontTarget`，同样不计入。于是排在
等候车辆后面的来车都不计入，提前间隙只剩队首对队首的等候，而这些等候沿 Gate 级让行关系，
不成环。这一结论与固定步长、车型和车辆数无关。

条件 2 不能由 §6.6 推出。净空恰好等于所需值时可以获准，而跟车会留出至少 1 mm 的停车余量
（`vehicle-following.md` §10.2），车尾可能差几毫米没有清空，reservation 要到前车离开才释放。

以下情形不在保证之内：

- policy 只逐条 stream 拒绝成环的优先关系。一道 Gate 的 coverage 含多条 stream 时，Gate 级
  关系仍可能成环，两辆队首会互相等候；
- 队首在一个路口等候，它在相邻路口的出现记录又被计入时，等候可能跨路口成环；
- 来车停在等候车辆后面时，此前的 reservation 尚未释放，来车照常计入；
- 出口排满造成的回堵；
- 前车因红灯、停车入口等原因停下，链上又没有等候车辆，来车照常计入。

### 6.5 gap acceptance

对 subject coverage 的每个 exact cell 按 compiled target-cell range 求值：

1. incompatible occupant、committed reservation 或 earlier staged grant 存在时
   no-grant；同一跟入链的持有按 §6.11 处理，不属于 incompatible；
2. 若 target cell 有滞后基准，要求
   `currentTimeMs - referenceTimeMs >= minimumLagGapMs + clearanceBufferMs`；
   实际清空时 referenceTimeMs 即 `lastClearTimeMs`，跨修订无法继承历史时使用下面的
   保守切换基准；
3. target 的 `valueExcluding(subject)` 为 `OutsideHorizon` 时通过 lead check；为
   `Finite(ms)` 时必须严格大于 `requiredLeadMs`，等于仍 no-grant；`Unprovable`
   no-grant；
4. coverage 全部 cells 通过，才允许进入组合 resource acquisition。

`fixedDeltaTimeMs` 覆盖 subject 可能在本 interval 末尾才 crossing 的最坏时点。
stationary foe 只要 max acceleration 为正仍产生 finite earliest ETA；除 §6.4.1 能证明
越不过 Gate 的来车外，不能因当前红灯、leader 或 ParkingStop 推断未来不动。clear 发生在
`[T,T+D)` 时，`lastClearTimeMs` 记录 post-step `T+D`；下一 tick elapsed 从 0 开始。
future timestamp、状态不一致或非法 finite input 是 step error，lead equality、任一 gap
不足与 `Unprovable` 是 normal no-grant；lag equality 通过该项检查。

#284 实施合同对跨修订新 cell 补充保守初始化：只有真正无既往运行历史的新世界可以
直接使用无历史；切换新增或无法证明语义连续的无 occupant/reservation cell，以最终
静默提交的模拟时刻作为 lag 基准，不从 Prepare 起算，也不生成实际 clear 事件。
具体 tagged value、持久化和独立迁移期望值见
[`traffic-runtime-right-of-way-policy.md`][right-of-way] §6.1–§6.2
（Accepted）。ActualClear 与 CutoverFloor 使用同一间隙比较边界，lead 检查不变。

### 6.6 mandatory downstream-clearance

grant 前必须从 tick-start committed occupancy、route-local hard boundaries 与 actual
vehicle profile 证明：subject 不依赖任何前车继续移动，也能在下一未获准 Gate/RouteEnd
前让车尾清空本 Gate coverage 的全部 passage，并原子取得对应物理 span。前方有须计入
叠放的车辆时，以 §6.11 的空间条件代替这一单车证明；其余候选不变。

route compiler 对每个 Gate occurrence 复用 #559 ordered coverage range/farthest clearance，
并编译 next Gate/route terminal fast boundary；Runtime 对具体车辆计算：

```text
clearanceFrontTarget = advance(farthestPassageClearance, vehicle.length_mm)

storageUpperBound = min(
  next leader rear - singleGap(subject, gate, clearanceFrontTarget),
  next ManeuverGate boundary,
  RouteEnd,
  ParkingStop,
  Waiting/other committed hard boundary)

downstreamClearanceAvailable =
  clearanceFrontTarget is finite
  AND storageUpperBound >= clearanceFrontTarget
  AND tryClaim(clearanceSpan) against committed + earlier staged owners
```

比较使用规范的路线出现位置与分段距离。target 位于整数毫米处，存储上界向下取整后
等于 target 即通过，仍在前一个毫米就拒绝。coverage 有多个 passages 时取 route order 最远
clearance。next Gate 当前即使 allow 也仍是 boundary；一个 grant 不预借后续 Gate。

**单车间距**。在[清空与排队][timed] §1 的门上，`singleGap` 为 §3.1 的独立到达间距
`A`，其余门仍为本车最小间距。此处及下文授权后的空间保障、声明、相邻区间冲突、
换道保护和接管检查中的单车最小间距均按此取值。用实际车型、目标前 1 mm 处的限速及
固定步长求取，不取当前车速或当前限速代替。前车查询必须覆盖该间距。若当前前车车尾
不足，按 §6.11.1 从这辆车开始检查，不能先以最小间距截断查询。起步判定、放入试算、
制动前视、正式运动及恢复均须一致。硬边界、实际跟车和提前间隙不增加该余量。

**登记横移的硬边界**（#1874）。车辆只有获准换道才能越过登记横移的源边末端，否则停在那里。因此路线前方有尚未
完成的登记横移时，最近一处的源边末端是已提交硬边界，车头交接到目标边才算完成。

- 这一边界对 subject、跟入链成员、§6.11.1 计入的前车和负有腾让义务的车辆都相同，与是否持有预约无关；
- 前车换道获准后，它的保护区保留到车尾清空，与保护区重叠的声明都不能获准。来车的结论只在换道获准时可能
  改变，由下文的换道一项处理，车头交接时不会再变；
- 清空所需的位置须在源边末端以内，否则 subject 一直不能获准，与下一道 Gate 过近时相同。

**独立到达**。车辆 `v` 在给定的限制下能独立到达车头位置 `P`，是指限制它的车辆都不再前进时，`v` 仍会
到达 `P`。判定时假定 `v` 静止、车头在 `P` 之前 1 mm，行程余数取最不利的值，若按 §6.4.1 的停稳判定它
仍会前进，即为能独立到达。各处使用时分别写明计入哪些限制。

停稳判定对余量是单调的，所以 `v` 从更靠后的位置出发也能到达 `P`。

**旁支前车**。`next leader` 包含 `vehicle-following.md` §6.6 的旁支前车，车尾取投影位置。旁支
前车 `f` 同时满足以下各项时略过它，改取再前方的最近前车，并按同样条件判断：

1. `f` 的车尾已经离开共用边；
2. `f` 持有 committed reservation，且其 coverage 最远 clearance 不早于 `f` 相对 subject 的让开
   位置；
3. `f` 能独立到达使车尾处于让开位置的车头位置。计入的限制有：
   - 拍初在它前方的车辆，包括旁支前车。`f` 在途中就能让开的旁支前车，只计到 `f` 让开为止；
   - 尚未获准的 Gate、RouteEnd、ParkingStop 与其他已提交硬边界；
   - `f` 路线上、车头前方每一处其他来路的汇入点，都当作停着一辆车的车尾，不论那里此刻有没有车、来车
     是否需要授权。其他分支上的汇入点不计，从那里驶入的车辆与 `f` 没有旁支关系；
4. `f` 让开后不会过早回到 subject 的路线：从 `f` 所在位置出发，不经过须重新授权的 Gate 就能合法到达的
   每一处 subject 路线汇入点，都当作停着一辆车的车尾时，subject 仍能独立到达 `clearanceFrontTarget`。
   本条不看 `f` 此刻登记的路线。经过这类 Gate 之后才汇入的，与从其他来路驶入的车辆相同，不在此列。
   沿途经过的边超出固定上限、不能查完时，按不满足本条处理。

不满足时按投影位置比较，通常要等 `f` 让开。没有 reservation 的旁支前车不能略过，包括停在路口内
等候让行的车辆。

只持有 reservation 还不够。净空恰好等于所需值时可以获准，而跟车会使车辆停在所需位置之前几毫米
（§6.4.1）：下游车队一直不动时，`f` 就停在让开位置之前，也不释放 reservation。条件 3 和条件 4 用独立
到达排除这种情形。`f` 在跟入链中、还要等前面的成员前进时不满足条件 3，等前面的成员走远后再略过。

条件 2 使 `f` 在让开之前不释放 reservation，并使生命周期命令不能在此之前新设停车点（§6.11 的逐车
可达）。因此 subject 不会被一辆不再前进的旁支前车留在 passage 内。`f` 让开不依赖其他车辆，所以依赖
不成环。跟车仍以 `f` 为前车，两车间距不受影响。

**授权后的空间保障**（#1790）。车辆获准后，前方原来不妨碍它清空的车辆，在它的车尾清空之前始终不能变得
妨碍它。一辆车留出了所需的下游空间，或者按上文可以略过，就是不妨碍。这是已提交状态的不变量。随预约保存的
只有授权终点和腾让义务（§6.11，#1898），一辆车是否妨碍由已提交状态判断，结论不保存。它由以下各处共同保证，
对预约持有者和负有腾让义务的车辆都成立。
按叠放取得的预约，持有者和为它腾让的车辆在以下各处都以叠放间距代替最小间距（#1874，见 §6.11）：

- **固定步进**：前方车辆只会前进或离开。从同一条共用边驶来、车头在 `f` 后面的车辆一直跟在它后面，有一方
  让开后又互不作为前车，不会超到前面挡住它。从其他来路驶到 `f` 路线上的车辆，车尾不早于条件 3 已计入
  的汇入点；`f` 不经重新授权就回到 subject 路线时，车尾不早于条件 4 已计入的汇入点。这里不依靠声明，
  因为来车可能没有声明汇入点；
- **换道**（#1859）：持有预约或负有腾让义务的车辆，车头到达自己所负最远 `requiredFront`（§6.11）之前，
  前方换道保护的起点沿其路线须在这一位置之后至少一个自身最小间距处。跨边同样计入，也不要求下一条边另有
  来路，因为换道车从相邻车道进入，不经过汇入点。先授权后换道、先换道后授权都按此判定。换道会使尚未获准
  的来车不能通过前方的 Gate 时，来车须能在 Gate 前停住，按服务减速度计算并计入两拍反应时间，否则拒绝
  这次换道。换道保护在 Gate 之后，只核对来车能否在保护前停住并不够。负有腾让义务的车辆还在受益者的声明
  以内，它自己离开当前车道的换道与这份声明重叠，不能获准；
- **放入车辆**：生成、替换和驶离停车按[准入][placement] §3.3 判定；
- **停车预约**：不得在车辆所需位置之前新设停车点，见 §6.11；
- **停车路线重绑**：所需路段连同其后的最小间距，以及由此出发的旁支关系，都不得改变，见 §6.11；
- **跨修订直移**：在目标修订中重新核对，见 §6.11。

从其他来路驶入的车辆由声明排除。汇入点在授权终点或间距段以内时，双方的声明在汇入边上重叠，不会同时
获准；在此之外时，驶入的车辆不妨碍 subject 清空。`f` 让开后重新取得授权、经过下一道 Gate 再汇入的也是
如此。

来车没有声明汇入点时，例如两条来路没有覆盖汇入点的共同冲突区，已获准的 subject 仍可能在 passage 内
等候。不变量不包括这种情形，须由信号或编制避免两侧同时驶入，见 `vehicle-following.md` §6.6。条件 3 和
条件 4 因此仍把汇入点当作停着一辆车。

这样的来车在授权以后驶到持有者前方时（#1898）：

- 它没有腾让义务，持有者等它走开。针对它的命令不因此被拒绝；
- 授权时已计入的车辆，义务不变；
- 固定步进到达的状态都可以保存、恢复。

拍初预览、正式授权和新生成准入使用同一取法。冲突区空闲时，预览同样核对旁支前车：不能略过的旁支前车没有
让出空间时，车辆以 Gate 为停止目标。同一路线上的前车按 §6.11.1 计入叠放序列。

`clearanceSpan` 从本 Gate crossed side 贯穿全部 coverage 到
`clearanceFrontTarget`，规范化成有序 physical edge/progress intervals；不能只 claim 最终
vehicle footprint。不同 Route/Junction 汇入同一 physical edge 时仍冲突。同一 owner 的
Waiting/downstream overlap 在 bundle 内去重，不得自阻塞；对不同 owner：

- interval overlap 直接冲突；§6.11 同一跟入链成员之间的重叠除外；
- 同向同 edge 的相邻 intervals 先确定 physical follower，再使用实际 follower profile
  的 `minimum_gap_mm`，不能无条件使用 candidate gap；
- committed 与 earlier staged claims 都可见；同 tick staged clear/release 不返还资源；
- 未落位 staged claim 不能作为可依赖其继续移动的虚拟 leader；必经 span 冲突即
  no-grant；不共享 physical span 的 candidates 互不阻塞。

<a id="gap-span"></a>
**间距段**（#1859）。声明在经过的每条边上都从边的起点算起，因此两份声明只要共边就必然重叠。授权终点
之后的最小间距跨到下一条边时，从其他来路驶入该边的车辆与 subject 没有共边的声明，须把这段间距也声明
下来：

- **范围**：从授权终点起，沿 subject 的路线向前一个自身最小间距，到路线终点或下一次登记横移的源边末端
  为止。按叠放取得的预约改为一个叠放间距（#1874，见 §6.11）；
- **并入声明**：间距段在授权终点之后进入的每一条边，若另有来路，它在该边上的部分并入 `clearanceSpan`。
  授权终点恰在两条边的接缝时，后一条边也算在此后进入。另有来路，是指该边在车道图中有 subject 路线上
  前一条边以外的前驱，不论那里有没有车、由信号还是让行控制。留在授权终点所在边上的部分由上文的同边
  比较计入；
- **只占用空间**：并入的部分不包含所经 Gate 的通行许可，也不改变授权终点、`storageUpperBound` 和下一道
  Gate 的边界。它本身就是间距，比较时不再向前扩展；
- **同一推导**：拍初预览、正式授权、新生成准入、保存、恢复和修订切换，都由授权终点、路线、车型和车道图
  推导间距段，不另存字段。

例：车长 4.5 m，最小间距 2 m。S 的授权终点在边 K1 末端之前 1 m，下一条边 K2 另有来路，S 因此还声明
K2 的前 1 m。G 从另一来路驶来，要停在 K2 上，它的声明从 K2 起点开始，与 S 重叠，两车逐辆获准。K2 没有
其他来路时，S 的声明止于授权终点。

间距段会带来以下等待。持有者清空 passage 不依赖等候的车辆，所以不形成循环等候；净空恰好等于所需值时的
毫米级停车余量仍是例外，见 §6.4.1：

- 两辆车都停在汇入点之前时，间距段仍然重叠，也要逐辆获准；
- 同车道的前车持有汇入边的声明时，后车要等它释放；
- 后一道 Gate 的连续车队占用汇入边时，subject 要在前一道 Gate 等到车队出现间隔。它与车队没有冲突的
  cell，不构成 §6.11 的截断源。

路线登记只编译与车型无关的操作数。生成、替换、离场、停车路线重绑、恢复和修订切换在静态准入
之后，对实际车型和剩余路线上每道未通过的冲突门检查空下游净空（#1903）。令 `D` 为从门线到
最远清空点的路线距离加车长，单位为毫米。两项约束须同时满足：

- 物理空间要求 `D` 不超过从门线到下一道门、登记横移源边末端或路线终点的最短距离。
  车头可以恰好停在该边界，无需额外预留最小跟车间距。
- 有限距离要求授权目标和前车查询末端均可表示。车头恰在门线上时查询距离最短，前车恰好留足
  间距就可通行，因此闭区间查询到 `D + min_gap_mm - 1` 为止。两者合并得到
  `D <= u32::MAX - max(min_gap_mm - 1, 0)`，零间距时仍须能表示授权目标。

取两个上限中的较小值，相等时报告物理边界。超限时 `ConflictDownstreamClearanceError` 报告
冲突门、最紧限制来源（`DownstreamClearanceLimit`）与 `D` 超过该上限的毫米数（`deficit_mm`）。
已通过并清空的门、可取消的临时停车预约和临时排队不触发静态拒绝。其他车型的长度不影响准入。
逐拍授权时，当前可用空间不足属于正常拒绝，操作数、身份或不变量损坏才报错。
热路径使用路线索引和前车查询，不扫描整条路线、全部车辆或全部冲突条目。

### 6.7 single-writer 组合 ledger

每个 candidate 的 staged capability 为：

```text
GrantResourceBundle
  WaitingAdmissionClaim?
  ConflictZoneClaims[]
  DownstreamClearanceClaim?
```

Waiting 依赖由同一组合 reducer 按候选的局部 plan 索引暂存到本 tick 共享依赖图，
不在每份 bundle 中复制全图 footprint。资源拒绝时同步撤销候选图事务，只有 bundle
和 Waiting claim 都准备成功才接受该图变化。

reducer 按 §6.3 candidate order，对 tick-start committed authority 加 earlier successful
staged claims 顺序执行一次 `tryAcquireGrantBundle`：

- 每辆车的 `WaitingAdmissionClaim?` 仍至多一个，只能对应 route order 中最早一个尚未
  持有的 Waiting occurrence；`downstreamDependencies[]` 是只读 cycle-proof operands，
  不是更晚 occurrence 的 claim 或 reservation；
- 一个 candidate 要么取得所需全部资源，要么一项都不提交；
- 完整 preflight 后一次 stage，失败 ledger 不变；不允许 partial acquisition、
  hold-and-wait 或“先占 Waiting 再等 Conflict/downstream”；
- bundle 内 resources 按 stable canonical rank/physical interval order preflight；跨
  WaitingZone 相反 route order 仍使用同一规范读取顺序；该顺序只防止实现层锁顺序
  漂移，业务 cycle prevention 必须通过下述 dependency graph 证明；
- grant 已取得也只移除对应 Gate resource stop，不能覆盖 leader、minimum gap、
  no-overlap、safe speed、ParkingStop 或 RouteEnd；
- motion 最终未 crossing 时整份 tick-local bundle 失效，不提交 membership、reservation
  或 downstream owner；
- proposal 可以并行，resource mutation 必须单 writer；Mutex/CAS/worker completion
  不得决定 winner。

等待依赖视图让 #284 在提交新 membership 前证明不会形成 committed
hold-and-wait cycle。route compiler 为每个 Waiting occurrence 编译车辆在释放该
membership 之前必须取得的后继 Waiting occurrences；当前禁止 overlap/nesting 后，现实
热路径主要是 shared release/next-entry，但算法不能按 LaneEdge 名称猜测。reducer 对
candidate 的 tentative admission、committed/earlier-staged memberships 与这些依赖建立
owner/resource wait-for graph：

- resource 只有在 count/storage 对该依赖不足时才产生 wait edge；
- tentative owner 与其 retained membership/release intent 全部进入同一次 checked graph；
- 加入 candidate 后若出现含两个或以上 distinct owner 的 SCC，candidate 得到 normal
  `NoGrant(WaitingCycle)`，ledger、entitlement 与 world 均不改变；
- 同 tick 后续 candidate 只观察此前成功 staged 的无环结果，因此任何 successful tick
  都不能创建 committed Waiting cycle；
- SCC 的 node/edge、扫描与首个拒绝原因按 WaitingZone stable canonical rank、
  `vehicleUpdateSequence`、route occurrence/hop 总序，不能依赖容器顺序。

基础依赖图每 tick 构建一次；候选暂存必须计入自己的 count/storage 占用，并更新因此
受阻的既有 owner。zone 的反向依赖与实际容量阈值索引用于定位变化，不逐候选重建全图。
owner 已持有的资源按完整 prospective hold set 排除自等待：二部图中的单 owner 环必然
包含自等待边，因此此合同下任何环都含至少两个 owner，可等价使用增量 DAG 判环。
候选失败同时撤销暂存边、阈值游标与拓扑变化；本拍资源释放不返还容量，并不意味着
owner 取得其所等待资源时不能删除相应 wait edge。安装、restore、cutover 仍完整校验。

cycle prevention 是提交前预防，不是把已经占位的车辆原子换位。same-tick staged release
仍不返还 capacity，不把 committed membership 转给另一车辆，也不为同一车辆取得多个新
Waiting claim。所谓重分配只允许在 committed mutation 前改变尚未提交的 candidate
bundle 选择；#284 安装、restore 或 cross-revision cutover 若发现输入世界已经含 wait-for
cycle，整体失败关闭，由宿主在旧 world 清空后重试，不通过 teleport、capacity 透支或
忽略 leader/no-overlap 修复。

同一次 evaluation 的 normal no-grant attribution 固定为：Waiting capacity、Waiting
physical storage、Waiting cycle、Conflict occupied/reserved/staged、platoon truncated、lag gap、approach
`Unprovable`、lead gap、downstream storage boundary、claim conflict。同类实体按
canonical rank，physical intervals 按 route/edge order。该顺序只决定审计 record，不
允许“先报错”留下部分 claim。

### 6.8 grant、reservation、Clearing 与 lifecycle

`ConflictGrant` 是当前 tick、私有、不可伪造/复制的 staged capability。只有 successful
Gate crossing 消费它并原子提交：vehicle traversal、可选 Waiting leave/enter、non-empty
`ConflictReservation` 与 committed downstream claim。没有 Conflict passage 的 pure
Waiting admission 不创建空 reservation。

non-empty reservation 保存 vehicle、route/maneuver/Gate occurrence、exact passage range、
downstream owner 与 acquired tick；按叠放取得的预约还保存授权时确定、尚未兑现的腾让义务（§6.11，#1898）。front crossing passage entry 建立 zone occupancy；
actual vehicle rear 到达/越过 exact clearance 才 clear。全部 coverage clear 后释放
reservation/downstream claim；post-step occupancy 已成为下一 tick 正本后才释放，不能出现
无 owner 空窗。完整 reservation 只由 `ConflictArbiter` 持有；vehicle traversal 不复制
passages、downstream claims 或 acquired tick，避免两个可独立漂移的 owner authority。

#284 与正式 reservation 同时为 `ManeuverTraversalState` 增加真实 `Clearing`：

```text
PreGate | Committed | Waiting
  -> Clearing { admission_gate_hop }
Clearing
  -> Committed | PreGate | completed traversal
```

crossing release Gate 时先移除旧 Waiting membership，再提交可选下一-zone membership 与
reservation；`Clearing` 只保留定位 phase 所需的 Gate route anchor，不携带 Waiting
membership 或 reservation 副本。未 crossing 的 grant 不改变 committed
phase。route completion 前必须清空 reservation；despawn 原子释放 Waiting、Conflict 与
downstream authority。active reservation 的 arbitrary route replace/rebind 除非完整证明
同一 stable passages/claims/footprint，否则失败关闭；不能只迁移 enum。

当前静态合同拒绝同一 ManeuverPath 上 passage 与 WaitingZone 内部重叠，并把 passage
分配给 entry 之前最近的 Gate。因此 Waiting entry Gate 不拥有非空 Conflict coverage；
此前 reservation 又必须在下一 Gate 边界前满足整车净空，合法提交不会同时保留 Waiting
membership 与 `Clearing`。运行时保留该互斥校验，不通过延期提交 membership 或放宽
静态重叠规则补偿非法组合。

route completion 按拍后转移判断：同拍达到 RouteEnd 且车尾已清空全部 coverage 时，
先暂存 passage clear/reservation release，再允许 Completed；不得按拍初 reservation
阻断这一正常转移。Waiting 与 Conflict 先分别暂存资源变化，再唯一推导 traversal 和
输出事件，禁止先生成 Waiting phase/events 后再覆盖为 Conflict phase。

Gate 硬约束独立于申请资格：持有 reservation 的车辆仍保留后续未授权资源 Gate 屏障，
本拍 grant 只解除其精确 Gate，不能解除下一资源 Gate。旧尾部在下一 Gate 边界等值净空
时允许释放，下一 tick 再申请；距离使用规范坐标，跨 Gate 仍必须经过许可的 hop 转移。
completion 来自已确认的 traversal 结束转移，车头先经过 exit 而尾部尚未净空时延期，
之后清空的 tick 恰一次发布。journal 一帧中的 absent eligibility/authority 允许对应车辆
已经 Completed；非空设置仍要求 Active，一帧末尾校验最终组合状态。

#284 已在本节 policy、arbiter、grant/reservation、组合 ledger、snapshot/cutover 与生产
tick 同批次安装后原子移除 #559 临时错误；当前不存在单独绕过资源 owner 的生产入口。

### 6.9 fixed step、观察、事件与 first-error

上述领域算法在串行阶段协议中的读写集、内部所有权与提交计划细化见
[`traffic-runtime-phase-protocol.md`][traffic-runtime-phase-protocol]。
P0～P8 不改变本节候选、转移、输出和首错顺序。

#284 扩展 staged step，但不改变“只收紧 motion”：

1. 冻结 signal、vehicle、route、Waiting/Conflict/downstream committed state；
2. 重建 route-relative occupancy、leaders 与 top-two approach frontier；
3. 解析 Gate regulatory decisions，构造完整 evaluation records/requests；
4. 对 claim/decision/transition/event 的 actual checked count 在 mutation 前
   `try_reserve`；
5. stable-sort candidates，single-writer acquire all-or-nothing bundles；
6. 把缺失 grant 加为 Gate hard stop，与 Parking/RouteEnd/leader/no-overlap 共同归约；
7. stage motion、crossing、Waiting/Conflict/reservation/claim transitions；
8. 在复用缓冲中计算下一提交时刻的信号，按拍后位置、资源转移与该信号规范化待提交
   eligibility；迁移日志记录规范化后的值；
9. 原子提交 state、latest batches、events、tick/time 与信号。

grant 准备后的全部可恢复错误统一丢弃 tick-local staging，保留拍初 committed authority、
latest batches、tick/time 与复用缓冲容量。所有资源转移、输出容量预留及校验完成后才
进入不可失败的单写者提交段；不克隆 world，不用 snapshot 或通用 undo log 回滚。
拍初运动与法规求值使用已发布信号，资格发布使用下一时刻信号，两者共用显式接收信号
视图的 policy 判定内核。资格规范化、snapshot restore 与 migration/aggregate 校验共用
完整资格谓词；成功 step 返回时即可捕获、恢复合法快照，不能依赖下一次 step 补清理。
下一时刻信号每拍仅计算一次，提交时交换缓冲；资格检查合入已有车辆转移遍历。
车辆到 grant、grant 到车辆更新、车辆到 Waiting plan 使用预建槽位索引连接，索引只在
本 tick 有效且不参与 candidate 排序或 winner 选择。

latest decision 至少区分 `NotEvaluated | NotRequired | Granted | NoGrant(reason)`，只描述
刚完成 successful tick，不是下一 tick lease。normal no-grant 不 spam error/event；
projection 只在首次 hard boundary contact transition 产生。
因此信号在拍末切换时，latest decision 保留本拍按拍初信号作出的结果；已提交 eligibility
则必须满足拍末信号下的资格条件，不以拍末信号重写已发生的决定或运动历史。

统一 transition event batch 继续以
`(vehicleUpdateSequence, routeAnchor, eventKindRank, staticCanonicalRank)` 总序。#284 在不
改变 #282 Waiting 相对顺序的前提下扩展同 anchor rank：projection、Gate crossing、
Waiting leave、Waiting enter、reservation acquire、Conflict enter、Conflict clear、
reservation release、maneuver completion。route anchor 使用 exact occurrence/hop/position；
raw handle、producer 或 arbitration completion 不参与。

正式观察接口使用统一 `TrafficTransitionEvent` 批次；排序锚点包含 exact route position，
尾部触发的 clear/release 与延期 completion 使用实际触发位置，语义 payload 保留其
passage/maneuver occurrence。事件从已验证的暂存转移派生；同拍 acquire 后 release
即使拍初、拍后 authority 都为空也保留两种事件，未 crossing 的 grant 不发布 acquire。
输出容量按实际转移数在提交前预留，不用固定 Waiting 事件槽数限制 Conflict passage。
图、调度和 owner/zone/physical-edge 索引为可重建执行数据，不进入 snapshot 或 LFCA。

单写者维护一份 owner authority。车辆槽位索引核对世代后定位紧凑 owner 行，行内保存
自身 committed/staged cell 和 downstream 连续段、grant 位置与未净空 cell 计数；
删除行时更新被移动 owner 的索引。zone 首个规范 cell 保存其 staged/committed owner
摘要，不能把另一 passage 或 stream 的占用当作本 zone 空闲。
downstream 使用按物理边分组的增广 AVL 区间树，每个区间只向前扩展自己的最小间距，
并入声明的间距段（§6.6）不再扩展，因此两车间距始终来自实际后车；
以宽整数保存扩展端点，精确等值允许相接。
树、图及事件缓冲按实际工作量 fallible 增长并复用，空资源世界不预配理论笛卡尔积。
所有 crossing 先按 owner 范围建立裁决权，再一次移动 staged 资源；最后净空只遍历本
owner 的 cell 段，整拍释放结束后统一稳定压缩并更新剩余范围。拓扑序、紧凑行位置和
树形状均不决定业务顺序、摘要或公开输出。

下列是 normal outcome：regulatory deny、Waiting capacity/storage 不足、prospective
Waiting cycle、Conflict occupied、lag/lead gap 不足、approach `Unprovable`、downstream
storage/claim conflict、priority loser、grant 因更严格 motion constraint 未 crossing。
下列使 step 零提交失败：unknown/invalid
occurrence、non-canonical/non-finite authoritative input、occupancy/membership/reservation
不一致、duplicate/stale claim、partial bundle、no-grant Gate 被 crossing、completion 留下
authority、counter/tick/time overflow。

policy/source normalization 的 first-error 位于 compiler/LFCA
既有规范 prefix 之后，不能重排无关现行错误。policy 内按 declaration phase，再按 wire
order；derived pair/cycle 按 owner/member canonical tuple。Runtime 多错误候选按 logical
phase、stable vehicle/route/entity key 选择首错，不能依赖 scan/worker 完成顺序。

### 6.10 snapshot、cutover、容量与验证矩阵

#284 交付时的 snapshot/runtime/digest 版本组合为 5/5/7，历史矩阵见实施合同 §8。
以下是此后版本继续履行的验证义务，跟入预约的目标持久形状见 §6.11。

- 持久化 pinned policy identity、`firstEligibleTick`、Clearing/reservation、下游空间的
  授权范围、尚未兑现的腾让义务（§6.11，#1898）、Conflict 滞后基准与必要 semantic owner；occupancy 从 reservation
  和实际位置重建，基准类别及保守切换起点见实施合同 §6.1，不伪造实际 clear 事件；
- tick-local grants、approach frontier、target ranges、dense handles 与 scratch 是派生状态，
  restore 从 stable policy/route/vehicle identity 重建；
- restore/same/cross-revision cutover 必须重新编译 policy/route operands、核对 capacity、
  重建 ledger/occupancy/Waiting dependency graph，并验证 owner 闭合且不存在 committed
  wait-for SCC；reservation passage range 必须精确等于该 Gate 的完整编译区间，车辆 front
  必须已在 Gate crossed side，已 clear cell 的 `ActualClear` 不得早于
  `acquiredTick × fixedDeltaTimeMs`；同一 cell 的多个持有者与跟入取得的 claim 按
  §6.11 预约区间有效性校验（capture 同样适用）；任一失败零发布；
- 不保留旧 reader、双写、迁移 shim 或 feature flag；可恢复、可切换能力与生产接线、
  journal 增量和临时保护移除共同实现。

容量按现实 retained payload 收费：static frontier cell/top-two 按共享静态路网 passage cell 数，
route occurrences 继续由独立 route conflict capacity 约束；reservation/owner 由
`vehicle_capacity` 约束；entitlement 与 wait-for node/edge scratch 按 actual checked
request/dependency count 扩至 high-water mark，不保留 `O(V²)` 邻接矩阵。一辆车可以对多份预约各负一项腾让
义务（§6.11，#1898），总数不受车辆数或物理区间数的线性约束，同样按实际项数预留。dynamic
Route/repeated occurrence 只增加 route metadata/contribution visits，不能复制 static
frontier cells。warm-up 后 steady tick 零 heap allocation。

#284 targeted validation 至少覆盖：

- policy provenance、specificity、totality、cycle、protected coherence、multi-subject
  coverage-min priority 与 exact target-cell ranges；
- current/upcoming/repeated passage、cursor `carry_um`、directed helper predecessor/equal/
  successor、subnormal/overflow oracle、Finite/OutsideHorizon/Unprovable；
- looping subject self contribution 与 top-two distinct-owner exclusion；dynamic Route 数
  增长不增加 static cell count；
- lead strict equality 拒绝、lead +1 ms、lag equality 接受、post-step last-clear time、
  protected/permissive/uncontrolled；
- downstream target 所在毫米及前一毫米的不同运动余数、variable length/minimum gap、next Gate/
  RouteEnd/ParkingStop、跨 Route/Junction physical span conflict 与 disjoint span；
- bundle all-or-nothing、相反 Waiting route order、committed/earlier staged visibility、
  zone-local entitlement 不受 policy priority 覆盖、prospective wait-for SCC rejection、
  same-tick release 不返还、每车一个新 claim、unused grant expiry、crossing commit 与
  tail-clear/despawn release；
- proposal/worker/container/handle/static declaration permutation 下 winner、state、decision、
  event 与 digest 相同；allocation/counter/invariant failure 全事务回滚；
- restore/replay、same/cross-revision cutover、policy/route drift、malformed owner 与正式
  Conflict authority 的失败关闭；
- 10k 产品档报告 p50/p95、zero allocation 与 retained bytes；100k scaling 档报告
  contributions、visited passages、static cells、top-two bytes、claim/collision/query counts。

这些是 #235 已接受的 #284 实现合同，不是 #282 的本地验收项；若变更上述行为，必须
重新评估 G1 并同步修改规范设计。

#282 不实现上述组合 ledger 的简化副本。#284 也不得重新定义 Waiting counter、queue
或 membership。

### 6.11 同路径车队连续通过（#1509）

§6.5–§6.8 原先按车辆独占冲突资源，按车辆预约从 Gate 到 clearance 的下游空间，并要求
授权前不依赖前车继续移动就能清空全部 passage。三条规则合起来使同一路径上的后车在
前车驶过全部 passage 之前得不到授权，车队只能逐辆通过冲突区。本节定义同一路径后车
的跟入条件；不满足时仍按 §6.5–§6.8 的单车规则求值。

**跟入关系**：

- 两份 reservation 的跟入键相同，是指二者来自同一 ParticipantStream，Gate coverage
  的 passage 集合逐项相同。不同 stream，或同 stream 而 passage 集合不同，都不构成
  跟入关系；同属一个 SignalGroup 或同一 policy 规则不构成兼容理由。不同路径共享冲突
  资源须另立 G1，按实际几何与通行关系证明；
- 跟入链是跟入键相同、尚未完成 tail-clear 的 committed 与 earlier staged reservation，
  按车辆在该路径上的物理先后排序。链和成员顺序每次从 reservation
  与已提交车辆位置派生；
- 链尾是链中最后一辆车。候选只有在其路线上的直接前车就是链尾、二者之间没有其他车辆
  时，才能作为跟入候选。旁支前车也算前车：它在候选与链尾之间时，候选要等它让开才能跟入，
  §6.6 的略过条件在此不适用。

**跟入条件**：跟入候选在 §6.3 的 arbitration 中，除下列替换外，其余条件不变：

1. **冲突占用**：coverage 的每个 cell 要么无 occupant、reservation 与 earlier staged
   grant，要么只被同一跟入链持有。其他 stream 的任何 occupant、reservation 或 staged
   grant 仍拒绝；
2. **截断**：本拍存在截断事实（见下文）时拒绝跟入，原因为
   `NoGrant(PlatoonTruncated)`；
3. **gap acceptance**：§6.5 第 1 步按上面第 1 项判定；cell 只被同一跟入链持有时不求
   第 2 步滞后间隙，第 3 步提前间隙照常求值。Protected 候选仍跳过 yield/gap；
4. **下游空间**：以叠放序列的空间条件代替单车的“不依赖前车继续移动”证明，见下文。

法规决定、黄灯困境区许可、Waiting entitlement 与 cycle prevention 均不变：跟入不产生
新的红灯跨越，也不绕过黄灯规则；后车本拍的法规决定拒绝时不能因前车在链中而跟入。

**截断事实**：

资源授权仍只在车辆到达 Gate 时申请，但截断必须在后车仍停得住时就进入制动归约，不能
等后车成为到达候选才判定。截断事实因此从拍初已提交状态派生，不依赖本拍的到达预览：

- 截断源是另一 stream 的车辆：它在与该跟入链任一 cell 冲突的 Gate occurrence 上已有
  `firstEligibleTick`，拍初本拍有效法规决定为 `Candidate`；
- 对跟入键相同、位于链尾之后同一路径上的车辆 `v`，若某个截断源的
  `(protectedRank, policyPriorityPresentRank, candidateRightOfWayPriority, firstEligibleTick)`
  按 §6.3 先于 `v`，则 `v` 本拍被截断。`v` 尚无 `firstEligibleTick` 时按缺省排在任何
  已建立的值之后；
- 截断事实是对 `v`、精确 route occurrence 的真实不可用，按
  `traffic-runtime-phase-protocol.md` §3.1.1 作为已知持续阻塞，在制动前视窗
  （`vehicle-following.md` §10.3）内参与停止归约，并负
  `traffic-runtime-integer-geometry.md` §5.1 的保持义务；截断源取得授权、离开或法规
  决定变为拒绝后，事实随之失效；
- 拍初按整数几何 §5.1 的连续紧急停车距离判断：距离等于 Gate 的剩余整数毫米时仍须
  截断，只有严格超出时才豁免。此处读取拍初速度与车型紧急减速度，位移积分余数由离散
  运动提交处理。制动前视窗约为舒适全停距离的两倍，截断事实存在期间进入窗口的车辆在进入时
  舒适可停，此后由保持义务维持可停，不会转为不可停；因此豁免只落在事实出现之拍已处于
  紧急停车距离内的有限车辆上，后续车辆不会逐辆重新取得豁免。该判定逐拍从已提交状态
  求值，不保存事实出现的时刻。

例：两条同优先级、无信号的相交来向，B 来向已有车辆在 Gate 前等待并建立了
`firstEligibleTick`，A 来向车队以 8 m/s 连续行驶。A 来向的后续车辆在进入制动前视窗时
就看到截断事实并减速停车；A 链清空后 B 按现行规则取得授权。

**下游空间**：

设叠放序列（§6.11.1）从最前一辆起依次为 `m_1 … m_k`，候选为 `m_{k+1}`，`F` 为 coverage 最远
passage clearance，`stackGap(m_i)` 为 `m_i` 作为跟随车的叠放间距，见下文。序列包含跟入链的全部
成员，以及链首前方还没有让出空间、仍须计入的车辆。成员 `m_i` 在叠放中需要前进到的车头位置为：

```text
stackFront(m_i) = advance(F, Σ_{j=i..k+1} length(m_j) + Σ_{j=i+1..k+1} stackGap(m_j))
```

`stackFrontTarget = stackFront(m_1)`。序列为空时 `m_1` 就是候选，以下各项与 §6.6 的单车证明
相同。以下各项合称**空间条件**，须同时满足：

- **共同路段**：每个成员 `m_i` 从车尾到 `stackFront(m_i)` 所经的物理边与候选的路线相同；成员在此之前
  分叉时不满足，不推断分叉后的空间关系；
- **序列前方的前车**：`m_1` 路线上第一辆不属于序列的前车，其车尾减去 `stackGap(m_1)` 不小于
  `stackFrontTarget`；不得改用候选的间距。序列为空时按 §6.6 取候选的 `singleGap`。前车的取法与旁支
  前车的略过条件同 §6.6，其中条件 4 的 subject 与 `clearanceFrontTarget` 换成
  `m_1` 与 `stackFrontTarget`；
- **间距段覆盖**（#1859）：候选的声明按候选自己的路线和间距推导间距段（§6.6），而前方成员的间距和此后的
  路线可以不同。因此对每个 `i = 1 … k+1`，从 `stackFront(m_i)` 起，按 `m_i` 自己的路线和间距求间距段，它
  落在另有来路的边上的部分，须由候选的声明覆盖。不能用 `m_i` 自己的预约代替，因为它可能先释放。不满足时
  不得跟入；授权终点和下一道 Gate 的许可都不因此改变；
- **成员自身硬边界**：对每个 `i = 1 … k+1`，`m_i` 的 next 未获准 ManeuverGate、
  RouteEnd、ParkingStop、Waiting、登记横移的源边末端（§6.6）与其他已提交硬边界都不早于
  `stackFront(m_i)`。成员已到达预约停车入口而保持 `Active + Reserved + Arrived` 时，其停车位置就是
  硬边界；
- 比较按 §6.6 使用整数毫米终点，恰好到达时通过。

例：车长 4.5 m、叠放间距 2 m，`F = 100 m`，两车的 `stackFrontTarget = 111 m`，共用边止于 112 m。链首随后
驶入另有来路的 B，候选驶入没有其他来路的 A。候选的声明止于 111 m，没有覆盖链首所需的 B 的前 1 m，所以
不得跟入。否则来车可以停进这 1 m，链首到不了 111 m，候选也就清不出 passage。

<a id="stacking-gap"></a>
**叠放间距**（#1874）。`stackGap(v) = minimumGap(v) + restMargin(v)`。

<a id="rest-margin"></a>
`restMargin(v)` 是**停稳余量**：前车不动时，静止的 `v` 本拍末速仍为零的最大可用间隙。可用间隙是到前车车尾的
距离减去 `minimumGap(v)`，行程余数取最不利的值。车辆停在不动的前车后面时，留下的间距会比最小间距大，最多大
这么多；此后即使还有位移，也不到 1 mm/s，可能很久都走不完。Gate、停车入口等硬边界不经过跟车计算，车辆能停到
边界上，因此不另留余量。

停稳余量由车型和固定步长决定，步长越小越大。最大加速度 1.5 m/s²、最小间距 2 m 的车辆，步长 4、16、
100 ms 时分别为 190、43、6 mm。它不小于 §6.4.1 停稳判定的上限，后者还要求位移为零。

余量并入间距以后，`stackFront`、授权终点、声明和下文的 `requiredFront` 都已包含它，授权时证明的空间一直受
保护，直到义务兑现：

- `m_i` 前方的空间留足 `stackGap(m_i)` 时，`m_i` 一定能到达 `stackFront(m_i)`，后一辆因此也有
  `stackGap` 可用。逐辆推到候选，它的车尾一定能驶过全部 passage；
- 按叠放取得的预约，持有者和为它腾让的车辆，在其他车辆换道、从其他来路驶入、放入车辆、停车路线重绑和修订
  切换时，都按叠放间距保护所需位置之后的空间，见 §6.6；
- 余量只用来占用空间，不是通行许可。包含余量的授权终点同样不得越过下一道未获准的 Gate。

候选自身的一份也计入。序列为空时按 §6.6 的单车间距取等。仅按最小间距检查的门上，
仍可能因 §6.4.1 的停车余量差几毫米没有清空。适用独立到达间距的门不允许此例外。

制动前视检查上述空间条件，不论门后的冲突区是否空闲（#1874）。拍初预览读取已提交预约，P5 正式运动还
计入 P4 刚授予的前车，并从同一拍暂存记录取得其通行段。序列前方的前车、成员停车入口或下一道
未获准的门限制了空间，路线在所需区段内分离，或间距段覆盖不成立时，该门作为停止目标参与逐拍制动。
链外来向的门即使空闲，只要其所需下游区间与车队预约冲突，或已获准的换道使它不能获准（§6.6），也应在
制动窗内停车；换道在获准的当拍就计入。候选因间距段覆盖不成立而不能跟入时，前方车辆释放预约后，在它们让出
候选所需的空间之前，该门仍是停止目标。
申请时按本拍资源视图重新核验，并计入暂存的预约与等待决定。验收同时核对每拍位移
和末速，防止门前位移被截短而末速仍落在减速度限值内。

候选的 `clearanceSpan` 从 Gate crossed side 贯穿 coverage 到 `stackFrontTarget`，并按 §6.6
并入间距段；`tryClaim` 时与同一跟入链成员的 claim 重叠不构成冲突，与其他 owner 的规则不变。

满足上述条件时，序列中每辆车都能在已 claim 的空间内、在自身硬边界之前前进到所需位置，候选的车尾
因此能驶过全部 passage；车辆只依赖序列中的前车继续移动，依赖关系按物理顺序无环。序列外的车辆不会因
claim 被挤入，序列前方的车辆只会前进或离开，不会使已证明的空间缩小。从其他来路驶入和换道的
车辆见 §6.6。

<a id="clearance-obligation"></a>
**腾让义务**（#1898）：本车冲突占用的结束与为后车腾出空间的义务结束是两个条件。车尾越过 clearance 只结束
本车的冲突占用；后车仍依赖它前进时，它继续负有腾让义务。义务在授权时确定，随预约保存。授权以后不再由车辆的
位置推导，因为同一已提交状态可以来自义务不同的两段历史。

`requiredFront_f` 是各车为 `f` 清空所须到达的车头位置。持有者自己的位置由通行段和车长求出，不另外保存；
序列成员的位置就是授权时的叠放位置：

```text
requiredFront_f(f)   = advance(F_f, length(f))
requiredFront_f(m_i) = 授权时的 stackFront(m_i)
```

- **产生**：`f` 按非空叠放序列获准，并在同一拍实际过门时，序列成员对 `f` 各负一项义务。从 `f` 向前，第一个车头
  已到达自己所需位置的成员，和它更前方的成员，没有义务。没有过门的授权不产生义务；
- **内容**：每项义务记录受益的预约、负义务的车辆和所需位置，按授权时的物理先后排列。所需位置是该车自己路线
  上的精确出现与边内位置。所需位置之后的间距由车型推导，不写入义务；
- **不重算**：其他车辆的驶入、离开或移除都不改变所需位置。路网切换保持叠放间距不变。该车重绑停车路线时，只
  换算为新路线上的同一次物理出现；
- **结束**：车头到达所需位置时义务兑现，同一预约中排在它前方的各项义务同时结束，因为 `f` 清空不需要它们再前进
  （#1874）。`f` 释放预约，或者该车被移除时，相应义务也结束。兑现按拍末位置判断，提交以后不留下已兑现的义务；
- **没有记录就没有义务**：没有计入序列的车辆不论何时、从哪里驶到 `f` 前方，都不负义务，见 §6.6；
- **各自独立**：一辆车可以对多份预约各负一项义务，各自兑现，也与它自己是否持有预约无关。

义务未兑现期间：

- 该车从车头到所需位置的路段都在 `f` 的授权终点以内，自身硬边界不早于所需位置，其后的间距段由 `f` 的声明
  覆盖（#1859）；
- 停车路线重绑还须保留所需位置之后的一段路线和由此出发的旁支关系，见下文。比这一段更远的路线不受 `f` 约束；
- 停车预约、路线重绑、路线替换等生命周期命令若使以上两款不再成立，按该命令的既有失败分类拒绝，世界不变。命令
  只核对命令所针对车辆的义务，和它自己持有的预约。

例：A、B 同路径，车长 4.5 m、叠放间距 2 m，B 跟入后 `E_B = F + 11 m`。A 车头到达
`F + 5 m` 时车尾越过 `F`，释放 reservation 并退出链；B 仍在 passage 内，
`requiredFront_B(A) = F + 11 m`。此时为 A 预约 `F + 8 m` 的停车入口会被拒绝。

例：接上例，D 从没有声明的汇入点驶到 A、B 之间。D 没有义务，为它预约停车不因 B 的预约被拒绝，B 等它离开。
A 的所需位置仍是 `F + 11 m`。此时世界可以保存，恢复后 A 的义务不变，D 仍没有义务。

例：车长 4.5 m、叠放间距 2 m，C 依次计入 B 和 A，`requiredFront_C(B) = F + 11 m`、
`requiredFront_C(A) = F + 17.5 m`。B 还没有到位就被移除时，A 仍须到达 `F + 17.5 m`，不缩回 `F + 11 m`。C 只会
因此多得到空间；它的授权终点在前车移除后同样不缩小。

**排队与停驻位置**：已获准的车辆只可能因跟随叠放序列中的前车而在 passage 内减速或停驻，不会因序列外的
障碍或自身硬边界停在 passage 内；序列为空时仍按 §6.6，不在 passage 内停驻。来车从没有声明的汇入点驶到前方时
除外（§6.6）：本车可能停在 passage 内，等它离开（#1898）。passage 之外
的 internal edge 区段按 Following 与 no-overlap 正常排队。

**资源生命周期**：

- reservation 仍按车辆保存，跟入不合并、不转移 reservation 或 downstream claim；后车
  跟入不修改前车已有的 claim；
- cell 的 occupant 集合可以含同一跟入链的多辆车，且始终只含一个跟入键；不同跟入键
  的 reservation 仍不得同时持有同一 cell；
- 每辆车车尾越过 clearance 时只释放自己的 reservation 与 claim。cell 在最后一个持有者
  释放后才清空；`ActualClear` 按每次 tail-clear 写入，最终值即最后一个持有者的清空
  时刻，供其他 stream 的滞后间隙使用；
- despawn、lifecycle 释放或修订切换移除链中任一车辆时，只释放该车资源；其余成员的
  reservation、claim 与 cell 持有不受影响；
- 车辆释放自己的 reservation 时，只结束以它为受益者的义务，它对其他预约负有的义务不变。车辆被移除时，两类都
  结束（#1898）。

**预约终点与有效性**：每份非空预约在实际过门时提交其授权终点 `E_f`。叠放序列为空时取
`E_single = advance(F, length(f))`，否则取授权时的 `stackFrontTarget`。前车清空或被
移除以后，本车仍持有原终点，直至自身预约释放。因此 `E_f > E_single` 就是按叠放取得的预约，与现在是否还有未兑现的
义务无关；`E_f == E_single` 是单车预约。判定比较同一路线的规范出现下标与
边内位置。直接读取、比较已求出的终点为常数成本；从 Gate 到终点构建空间占用仍须遍历
经过的路线段。重复经过同一物理边时，不同终点可以得到相同的物理并集。

预约持有者、Gate、passages 与获得刻度沿用现有身份。快照为下游空间写入终点，为按叠放取得的预约另写尚未
兑现的腾让义务（#1898）；区间投影与动态账本的验证见路权实施合同 §6，具体编码见
`traffic-runtime-snapshot.md` §2.1 和 §2.2。capture、restore、同修订及跨修订切换共用下列谓词：

- 将终点解析到本次机动的精确路线出现，验证坐标规范、`E_single ≤ E_f`，且
  `E_f` 在路线内并且不越过下一未获准 Gate，也不越过 `f` 尚未完成的登记横移的源边末端（#1874）。授权时
  同样检查此上界；等于边界允许。
  由 Gate crossed side 沿本车路线前向生成到 `E_f` 的物理并集，并按 §6.6 并入间距段；
  间距段可以越过下一道 Gate。同一 cell 的多个持有者
  属于同一跟入键且与物理先后顺序一致，只有同链 claim 可以重叠；
- 腾让义务按记录核对（#1898）。不寻找记录以外的车辆，也不因为它们挡在前方而判为非法：
  - **归属**：`E_f == E_single` 时没有义务。每项义务的受益预约存在，负义务的车辆是 `f` 以外的 Active 车辆，
    同一预约内不重复；
  - **尚未兑现**：车头都还没有到达所需位置；
  - **路线对应**：以下三款把各车的路线对应到 `f` 的路线，每辆车只取一种对应。该车与 `f` 持有跟入键相同的预约时，
    两份预约的 Gate 是同一次经过（`E_f` 不越过下一道 Gate，该车不会领先一圈），由此固定对应，不得改用重复边的另一次经过。没有这样的预约时，同一条边经过多次
    可能有几种对应，有一种同时满足以下三款即可；
  - **终点以内**：沿 `f` 的路线从本次 Gate 到 `E_f`，各车从车头到所需位置的路段按物理边的次序依次对应其中一段，
    所需位置不越过 `E_f`。并入声明的间距段在 `E_f` 之后，不计入；也不能用合并了重复边的物理并集代替；
  - **车序**：持有者 `f` 和各车的车头、所需位置都由近及远严格递增。`f` 身后的车辆因此不能对
    `f` 负有义务。只比较 `f` 和已记录的车辆；
  - **到位间距**：以 `f` 为 `w_0`，其余各项由近及远为 `w_1 … w_r`。每辆车停在所需位置时，都须为后一辆留足它的
    叠放间距：`requiredFront_f(w_j) − length(w_j) ≥ requiredFront_f(w_{j-1}) + stackGap(w_{j-1})`，`j = 1 … r`，
    位置和距离都沿 `f` 的路线计算。授权时各式都取等号；中间的车辆被移除后只会更宽松，不按现存车辆重新求等式；
  - **自身硬边界**：对持有者 `f`，以及每辆负有义务的车辆，自身硬边界不早于所需位置。停车入口等逐车硬边界以本车
    所需位置为准，不与 `E_f` 比较；
  - **间距段覆盖**（#1859）：对同样这些车辆，从所需位置起，按该车自己的路线和间距求间距段，它落在另有来路
    的边上的部分由 `f` 的声明覆盖，不论该车是否仍有预约；
  - **换道保护**（#1859）：对同样这些车辆，前方换道保护的起点满足 §6.6 的换道一项；
- cross-revision cutover 另要求源并集按稳定 edge identity 映射后逐项保持，目标边长、
  车长与最小跟车间隙不变；不满足即拒绝直移。此外还须满足 §6.6 的授权后空间保障（#1790）：用提交点的
  同一车辆状态在目标修订中重新判定，包括让开位置、投影和来路汇入，只拒绝切换后新出现的妨碍（#1898）。是否新出现，
  按同一对车分别在源、目标修订中判定，路线和距离按各自修订求出，所需间距由世界的车型与固定步长决定：源修订中不妨碍或不在前方、目标修订中妨碍
  的，拒绝；两边都妨碍的，不因此拒绝。间距段按各自修订的车道图推导；目标修订增减来路，使并入声明的部分改变或
  间距段覆盖不再成立时，同样拒绝直移，预约释放后可以再次尝试；
- 跨修订切换原样带过腾让义务（#1898）。世界绑定的车型和固定步长保持不变。车长从配置集读取，
  叠放间距按原步长复算并核对，不写入快照。沿目标路线重新核对到位间距，不满足时拒绝直移。
  此外，对持有者和每辆负有义务的车辆 `u`，沿 `u` 的路线从所需位置到前方另一辆车的车尾不足所需间距时，那辆车
  妨碍 `u`。是否新出现按上一款判定。声明以外的边变短也可能造成新的妨碍：
  - 所需间距按 `u` 所依据的那份预约确定：按叠放取得的预约，持有者和为它腾让的车辆用叠放间距；单车预约的持有者用
    §6.6 的单车间距。受信号控制的借道路口还须核对目标侧的空间保障。
  - 对同一预约仍负有义务的车辆不在此列，它们还会前进，已由“到位间距”核对；
  - 车尾按车身实际占用的路段计：还没有完全汇入的算到汇入点，车头已转入其他分支的照样计入。

  拒绝以后世界不变，义务兑现、车辆驶离后可以再次尝试。

停车路线重绑时分别处理预约持有者和为它腾让的前车。持有者 `f` 仍有预约时，新路线必须
以新旧路线的当前车辆出现为对应点，按相对 hop 定位原机动入口与 Gate 的同一次出现。
沿新锚点解析原 `E_f`，核验所经物理边的
稳定身份与次序、passages、完整车身足迹、终点所在出现与边内位置，以及前向重建的
物理区间并集，包括并入声明的间距段（§6.6）。
若只裁剪机动入口和 Gate 之前已驶过的前缀，允许绝对下标平移；
车辆路线、停车绑定与预约的出现锚点同次提交，预约的 owner、获得刻度与授权范围保持。
裁掉必要锚点或映射失败时命令原子拒绝。前车 `w` 只需保留其当前位置到各项
未兑现 `requiredFront_f(w)` 的路段，并按新路线满足间距段覆盖（#1859）；它的各项所需位置同次换算到新路线
（#1898）。已经驶过的来路可以改变，不影响任何义务。兑现后可在下游分叉；仍有自身
预约的车辆同时满足自身预约的重绑条件。其他车辆重绑不会改写 `f` 的终点，也不改写另一辆车的义务。

`f` 和 `w` 须保留的路段都再向后延长（#1790）：从 `E_f` 或未兑现的 `requiredFront_f(w)` 起，加上
该车自身的最小间距与停稳判定的上限（§6.4.1）；按叠放取得的预约和为它腾让的车辆加上叠放间距，它不小于前两项
之和（#1874）。从这一路段内的分流点出发的旁支关系也须与原路线相同，本车
按新旧路线都已让开的除外，见 `vehicle-following.md` §6.6。

这样，所需位置以内的前车投影、让开位置和来路汇入都不变，原来能独立到达所需位置的车辆重绑后仍能到达，
依赖它让开的授权不受影响。更远处的路线可以改变，那里的前车和汇入点离所需位置足够远。

例：A、B 车长 4.5 m、叠放间距 2 m，下游无其他车辆，B 预约了 `F + 6 m` 的停车入口。跟入时
`stackFront(A) = F + 11 m`、`stackFront(B) = F + 4.5 m`，`E_B = F + 11 m`；B 的停车
入口晚于 `F + 4.5 m`，跟入合法。保存时 `E_B` 不与 B 的停车入口比较，只检查
`requiredFront_B(B) = F + 4.5 m ≤ F + 6 m`，以及 A 的硬边界不早于 `F + 11 m`，状态可以保存。

例：A、B、C 车长 4 m、叠放间距 2 m，`F = 40 m`，C 跟入时 `E_C = 56 m`。三车车头分别到达
61、51、41 m 时，`requiredFront_C(B) = 50 m` 已被 B 越过，A、B 对 C 的义务都已结束；B 随后把停车路线重绑到
52 m 处分叉的支路，重绑命令通过，状态可以保存、恢复与切换。

命令准入与上述谓词对同一状态给出相同结论：命令通过的状态都能通过谓词。固定步进、授权和换道也保持这些谓词
成立，任一次成功的步进或命令之后，都不会因为它们而不能保存。固定步进只结束已兑现的义务，不逐拍重新核对其他各项。

恢复时只拒绝与预约、车辆状态或彼此矛盾的记录。另一段合法历史也能产生的记录，恢复时分不出来，须接受，例如漏记
一项义务，或者在循环路线上记错经过次数而以上各款仍成立。快照与原世界是否一致，由状态摘要核对。

任一失败即失败关闭：capture 不写入，restore 与 cutover 零发布。

**验收**：在 §6.10 的矩阵之外至少覆盖：

1. **连续通行成立**：在合理的道路长度、车距与速度下，后车在前车仍位于相关 passage
   时通过 Gate；仅“每辆车最终都通过”不能代替本项；
2. **交叉来向仍受约束**：链持有期间其他 stream 不能进入；链中任一车辆驶离、despawn
   或被移除，不误释放其他成员的占用；
3. **提前截断**：等优先级相交来向已有车辆等待时，持续来车在制动前视窗内被截断并
   正常停车，不逐辆取得不可停豁免；Protected 车队不被 Permissive 候选截断；
4. **信号规则保持明确**：跟入不产生新的红灯跨越，不绕过黄灯规则；
5. **停车符合物理约束**：下游减速、停车或空间不足时，链中车辆的位置、速度与制动
   过程一致，单拍速度降幅满足 `traffic-runtime-integer-geometry.md` §5 的
   `b_e·Δt + ε_v`；
6. **空间证明**：不同 `minimumGap` 的车队遇到下游静止的链外车辆；链首或中间成员有
   独立停车目标或路线分叉；叠放需求等值通过、少一毫米失败；链外 merge 被
   叠放 claim 阻挡；在腾让义务位置之前引入硬边界的生命周期命令被拒绝，包括已驶过
   冲突区、退出链但尚未为后车腾出空间的前车；义务未兑现时使路线区段与后车分离的
   重绑被拒绝；
7. **状态恢复一致**：两车、三车先后跟入，成员自身停车入口晚于其所需位置但早于
   `E_f`，三车连续通行中中间车兑现对末车的腾让义务后合法重绑到下游停车支路，以及链首
   驶离、中间成员移除后，capture、
   restore、same/cross-revision cutover 均成功，reservation、occupancy、claim 与链关系
   正确反映实际车辆；
8. proposal/worker/容器顺序置换下 winner、状态、决定、事件与摘要一致。

持久化定向用例还须覆盖：边接缝与路线末端的唯一坐标；`A → B → A` 上单车与两车、
两车与三车得到相同物理并集但不同终点；`A → B → A → B → A` 上的第三次出现；
合法前缀裁剪使下标平移与未兑现义务处提前分叉的原子拒绝。前车清空或移除后，在仅有
后车预约时做 capture → restore → capture，核对终点、重建账本与摘要，再验证后续命令。
少一毫米的空间边界、非规范终点、早于单车终点、越过 Gate、投影与热账本不符，以及
跨修订边序错配分别注入对应入口验证失败原子性。

在线切换验收从已预约停车目标、过 Gate 后仍持有自身冲突预约的车辆开始。在 Prepare
之后，源世界用 `rebind_parking_route` 裁去机动入口及 Gate 之前已驶过的前缀。追赶须
消费该命令增量并完成静默提交。逐项核对重绑后的出现下标、停车绑定、原 owner 与
获得刻度、`E_f` 的精确出现和边内位置、物理账本；提交摘要须等于在同一静默点从
源世界按目标修订独立推导的期望摘要。

不预先承诺吞吐提升比例，先证明行为可表达，再按既有性能矩阵测量。

<a id="stacking-sequence"></a>
#### 6.11.1 前车释放预约后继续计入（#1874）

前车的车尾驶出冲突区后释放预约，退出跟入链。如果随即要求它让出整段叠放空间，前后两拍各车的位置几乎
没变，后车的条件却由成立变为不成立。这时后车离 Gate 常常只有一两米，已经停不住，位移会被截在 Gate 前。
因此前车退出跟入链以后仍要计入叠放，直到让出所需空间。

**叠放序列**。从候选的直接前车起，沿候选的路线逐辆向前：

1. 有跟入链时，先计入链的全部成员；
2. 此后遇到的前车，若已满足空间条件中“序列前方的前车”一项，序列到此为止；
3. 否则，它计入后须满足空间条件的其余各项和下文的限时驶离条件。满足时计入，继续看再前方的一辆；
4. 不能计入的前车又没有让出空间时，不授权，原因为 `NoGrant(DownstreamStorageBoundary)`。其中的旁支
   前车可以按 §6.6 的条件略过，但不计入序列。

判断时还须遵守以下各点：

- 是否计入只看车辆的位置、速度、剩余路线和硬边界，与它登记哪一条路线、是否持有过同键预约无关。序列由
  已提交状态派生，不保存；过门以后保存的是由它产生的腾让义务（§6.11，#1898）；
- 同一辆车至多计入一次，候选自己不计入（#1898）。沿循环路线再次遇到已计入的车辆，或遇到候选自己，又没有让出
  空间时，不授权；
- 成员的硬边界一律按 §6.6 判定，与它是否属于跟入链无关。前车释放预约时，它的硬边界因此不变；
- 候选的 Gate 之后，成员在拍初尚未越过的下一道 Gate，即使本拍获准也仍是硬边界。§6.4.1 因此仍然成立：
  等候车辆在本拍离开时，被它挡住的来车本拍不会获准；
- 序列只用于下游空间。冲突占用、截断和间隙仍按跟入链判断，没有跟入链时按 §6.5 的单车规则判断；
- `stackFrontTarget` 不得越过候选的下一道未获准 Gate，序列长度因此有限。

**限时驶离条件**。候选还能停在 Gate 前时，序列中不属于跟入链的每个成员 `m_i`，按拍初速度须能在 3 s 内
驶到 `stackFront(m_i)`。能否停住按 `traffic-runtime-integer-geometry.md` §5.1 的连续判据以紧急减速度
判定。

- 空间条件只保证前车最终会让开。出口排着长队时，队首起步十几秒以后队尾才明显前进，候选不应进入冲突区
  等它；
- 候选已经停不住时不再检查。前车变慢不影响空间条件，候选仍能清空；据此拒绝反而会把它截停；
- 3 s 是固定值，不由 policy 配置；
- 停着的前车不满足这一条件，求值在此结束，不必走完整列排队车辆。

**何时求值**。候选与 Gate 之间没有其他车辆时，在制动前视窗内每拍求值，不成立时把 Gate 作为停止目标。
中间还有车辆、冲突区又空闲时不求值：前一辆获准时，候选跟车可行，能停在它的车尾之后，因此也能停在
Gate 前。

**停不住以后**。候选由停得住变为停不住时，空间条件若成立，就一直成立到它获准：

- 序列成员和前方的车辆只会前进或离开，它们的硬边界不会后退；
- 成员停下时，留下的间距最多比最小间距大一份停稳余量，已经计入叠放间距；
- 前车释放预约不改变空间条件；
- 前车都让开以后序列变为空，改按单车规则。§6.6 的单车间距不大于叠放间距，空间不会因此缩小。

例外只有以下几种，属于整数几何 §5 的“本拍新竞争落选”或“阻塞突然出现”：其他车辆先获准，或在同一拍竞争中
胜出；放入车辆、预约停车或改绑停车路线使空间缩小。换道若使停不住的候选失去空间条件，则拒绝换道，序列成员
自己换出时也是如此。

过门以后，成员按 §6.11 对候选负有腾让义务。

例：车长 4.5 m、最小间距 2 m，停稳余量 43 mm，叠放间距即 2.043 m。A 已释放预约，车尾在 `F + 0.5 m`，前方
停着 R。B 是候选，`stackFront(B) = F + 4.5 m`，`stackFront(A) = F + 11.043 m`，后者就是 B 的授权终点。
R 的车尾不早于 `F + 13.086 m` 时，空间条件成立。A 还差约 6 m：以 3 m/s 行驶时约 2 s 到达，B 可以获准；
以 1 m/s 行驶时要 6 s，B 若停得住就先等候，若已停不住仍可获准。

## 7. 确定性规则

### 7.1 Waiting candidate

同 zone candidate 从 tick-start committed snapshot 计算，并按：

```text
(approachDistanceMm ASC, vehicleUpdateSequence ASC, entryHop ASC)
```

`approachDistanceMm` 在 Waiting claim 改变 GateStop 前冻结。这样物理前车不会因后
spawn 或较大 update sequence 被物理后车长期抢走唯一容量。

#284 必须把该顺序的 zone-local entitlement 作为 bundle 前置条件；§6.3 的全局法规/
冲突 priority 只决定不同本地 entitlement 之间的组合仲裁，不能重新裁决同 zone winner。

### 7.2 admission sequence

successful entry 在 motion staging 后按 post-step 物理 front-to-back 顺序分配
admission sequence；`vehicleUpdateSequence`、`entryHop` 仅作防御性总序。
counter checked overflow 使整 tick 失败，不 rollover、不饱和、不重编号。

### 7.3 decision、phase 与事件

latest decision batch 按稳定 route order
`(vehicleUpdateSequence, entryHop)`。release Gate 与 leader/minimum-gap 得到相同
`finalTravelMm` 时，release Gate attribution 胜出；该规则只影响 phase/event 归因。

committed Waiting transition event batch 按
`(vehicleUpdateSequence ASC, routeAnchor ASC, eventKindRank ASC)` 形成全序；
`routeAnchor` 包含精确 route occurrence/hop，不能使用 raw handle 或 producer 完成顺序。
同一 anchor 的 rank 固定为 projection、Waiting leave、Waiting enter、maneuver
completion，因此同一 shared boundary 仍先 leave、后 enter，最后 completion。
per-vehicle horizon 首次把车辆从上游投影到更晚 entry boundary 时，产生
`EvaluationHorizon` projection event；下一 tick 的 capacity/storage no-grant 进入 latest
decision，不重复产生 boundary projection event。

## 8. 固定步进组合

#282 的 Waiting slice 接入现有 staged step：

1. 冻结 tick-start signal、vehicle、occupancy 与 route state；
2. 验证 Waiting state、Parking 正交状态及已编译 route operands；
3. checked 计数并预留 claim/decision scratch；
4. 按 zone stable order stage 本地 claims；
5. 将 Waiting GateStop 加入现有整数毫米 hard projection；
6. stage motion、crossing、phase、membership 与 queue transition；
7. checked 计数并预留 transition/event scratch；
8. 按 post-step 物理顺序分配 admission sequence；
9. stage snapshot/journal 可见增量并原子提交。

每个 scratch batch 都以实际 checked count 在 committed mutation 前 `try_reserve`。
不能把“每车最多一个新 claim”误用为 decision/transition/event 也必然每车一条：
same-tick enter+leave、shared boundary 与 traversal completion 都可能增加条目。

#1272 的停止目标时序（见 `traffic-runtime-phase-protocol.md` §3.1.1）：制动前视
窗内**已知持续阻塞**的入口（资源被占用或持有、满载，或门后空间不满足 §6.11 的空间条件与限时驶离
条件（#1874），且是对本车、精确 route
occurrence 的真实不可用；本车已有 ownership 或 membership 不计）以只读世界事实
形成提前停止目标，随其源事实失效；尚未申请且无已知阻塞的入口不因「没有
grant」自行制造目标。P4 确定的动态停止（授权拒绝、组合裁决落选）在 P5 最终
运动阶段合并并重新归约。Waiting/Conflict 候选的到达判定用申请预览，仅排除
本次待申请资源自身产生的停止目标造成的循环依赖。入口在车辆进入制动前视窗
之前已持续阻塞并在接近期间保持阻塞时，车辆必须提前制动，不得等近门申请
被拒后按「约束骤现」豁免。

## 9. 正式 Conflict authority 边界

共享静态路网与含冲突路线可以正常 build、install、register、保存和加载；正式 fixed tick
通过 policy、gap 与组合资源证明取得 grant/reservation。`ConflictRuntimeUnavailable`
临时失败保护已移除，不保留独立绕过入口。

普通 spawn、completed replacement 与 Parking 离场不能在已 crossing 而车尾尚未清空
passage 的位置凭空创建 authority。停车路线重绑同样不能取得新预约。没有预约时须通过
候选路线的 Gate 与车身检查；已有预约时，联合升版后按 §6.11 验证并迁移原预约。
`park_vehicle` 在车辆仍持有冲突预约时拒绝转为 Parked。
restore 与 same/cross-revision cutover 则须重建并验证完整 reservation、Gate side、
物理 footprint 与历史。Waiting claim 或信号允许都不能代替这些证明。

## 10. 快照、摘要与修订切换

当前快照保存本地等待状态、显式策略选择、配置集标识与在用车型表。
唯一版本轴与 `traffic-runtime-snapshot.md` 一致：

| 规范轴                  | 当前版本 |
| ----------------------- | -------: |
| LFRS `formatVersion`    |       11 |
| `runtime_state_version` |        9 |
| deterministic digest    |       12 |

只保留当前 writer/reader；旧版本快照明确失败关闭，不保留双读、双写或迁移 shim。
策略选择随快照恢复。跨修订时验证策略稳定身份、法域和法规版本连续性，按目标修订重建路权间隙。
世界使用同一个配置集和固定步长，逐车型叠放间距必须保持不变。组合 reservation、冲突滞后历史、passage locator 与 downstream
物理 claim 已由 #284 保存、恢复并迁移。

持久化保存 vehicle traversal/membership、zone occupancy、next admission counter 与稳定
queue order；稠密 handle/link 在 restore 重建。空 zone 只要 counter 非零就仍有逻辑
历史，跨修订不得因 occupancy 为零而丢弃其 stable identity。

restore/cutover 必须同时完成：

- Waiting stable identity、route occurrence、phase、capacity、物理顺序与 Parking
  正交状态验证，包括 `Active + Reserved` 的 parking arrival 后不得仍有 traversal，且
  entry 不得落入 `[waitingEntryBoundary, waitingReleaseBoundary]`；
- `ConflictPassageOccurrence` 重编译和
  `route_conflict_occurrence_capacity` 核对；
- 全部 Active 车辆的 Conflict Gate side、reservation 与车尾清空检查；
- journal replay 后 semantic digest 一致。

任一步失败都不发布候选 world，不清空旧 world 的 Waiting、Parking 或 Conflict 相关
状态。

验证必须覆盖 parking entry 位于 stateful maneuver 前、PreGate 区间、Waiting entry
boundary、内部、release boundary、maneuver exit 与 exit 后方，以及 repeated route
occurrence、reserve/rebind 原子失败和 restore/cutover 失败关闭；已有 Waiting authority
的 rebind 还要验证精确映射成功与任一 identity/phase/footprint 漂移失败。多车辆
producer/staging/container 顺序置换必须得到逐项相同 transition event batch。

## 11. 只读观察

当前 `TrafficWorld` 提供只读：

- vehicle traversal state；
- zone occupancy/`maxOccupancy` 与 admission order member batch；
- successful tick 的 latest Waiting 与 Conflict decision batch；
- 统一 `TrafficTransitionEvent` batch，Waiting transition 是其中的子集。

Waiting outcome 至少区分 `NotEvaluated`、`NotRequired`、`Granted`、
`NoGrant(Capacity)` 与 `NoGrant(PhysicalStorage)`。它们是刚完成 tick 的审计记录，
不是下一 tick 的 lease。

组合拒绝通过 `NoGrant(CombinedResource(reason))` 保留 Conflict/downstream 原因，
不改写为本地容量或存储不足；完整事件种类和顺序见 §6.9。
Adapter 和 Scenario 不获得 claim、queue、counter 或 phase mutation API。

## 12. 容量与性能

- zone state 按 `SharedNetworkRevision` 的静态 WaitingZone 数量稠密构造；
- 不新增调用方 WaitingZone capacity 轴；
- member/link 由 `vehicle_capacity` 约束；
- conflict occurrence 继续使用独立 `route_conflict_occurrence_capacity`；
- claim、decision、transition、event scratch 使用当 tick actual checked count；
- warm-up 后 steady Waiting phase 应为零 heap allocation；
- hot path 不扫描静态 catalog、不做 external string lookup、不依赖 HashMap iteration；
- 当前不把 fixed step 改为多 worker。

验证以现实产品规模为主：10k 道路机动车报告 Waiting 增量 phase p50/p95 与硬预算，
100k 报告 scaling、retained bytes 与 visit counts。不会为理论上全路线、全车辆、全
occurrence 同 tick 笛卡尔积预留常驻内存。

## 13. 实施与验收边界

### #282

必须覆盖：

- `PreGate / Committed / Waiting`、membership、queue 与 counter；
- variable vehicle length、minimum gap、no-overlap、满容量和物理空间不足；
- 同车同 tick 仅最早一个新 Waiting claim；
- stable candidate order、post-step admission order、release Gate tie；
- Parking lifecycle、completion、replace、despawn 同步 release record 与 route guard；
- 快照 11/9、摘要 12 中的等待状态、restore、journal 与 cutover；
- 普通生命周期 interior authority 检查与正式组合资源证明共同生效；
- checked exact-count scratch、失败原子性和 10k/100k 证据。

#282 不交付 downstream-clearance、Conflict arbitration、组合 ledger 或 cycle
prevention；这些由 #284 的完整合同覆盖。

### #284

已实现路径直接消费 §6 的 Accepted 合同并覆盖：

- regulation/policy normalization、multi-subject coverage-min priority 与 protected
  coherence；
- current/upcoming/repeated passage 的 directed lower-bound ETA、top-two distinct-owner
  frontier 与 gap acceptance；
- 通用 downstream-clearance 与 physical-span claim；
- stable candidate、conflict grant/reservation/Clearing/tail-clear；
- Waiting/Conflict/downstream single-writer 组合 ledger；
- zone-local physical entitlement 不受法规全局 priority 覆盖；
- 跨 WaitingZone 原子取得、未提交 bundle 选择与 prospective wait-for SCC cycle
  prevention；不交换 committed membership，不放宽每车一个新 claim；
- 与 #282 Waiting 状态、#559 occurrence、Parking、snapshot 和 cutover 的原子组合；
- first-error、ordered decision/event、10k/100k determinism/performance matrix；
- 正式能力安装与 3A 临时保护移除在同一任务完成。

### #1509

在 #284 已交付路径上实现 §6.11：跟入关系派生、跟入条件、拍初派生的截断事实、叠放
需求与成员硬边界、腾让义务对生命周期命令的约束、同链 claim 重叠、多持有者 occupancy
与逐车释放、capture/restore/cutover 共用的预约区间有效性，以及 §6.11 验收项。
实现同时接入预约终点、迁移日志和联合版本切换；交付矩阵见路权实施合同 §8。

### #1838

实现 §6.4.1，并让全量重走、缓存复用和新生成准入得到相同结论。必须覆盖：

- 两侧左转与直行共用入口车道的四车情形、前车与后车去向不同的三车情形，以及每侧多辆
  左转车排队的情形，车辆都能走完；
- 等候处在停止线和在路口内两种位置；来车静止与仍在驶近两种状态；
- 仍须计入的对照：前车正在行驶且链上没有等候车辆、前车因红灯停下、前车车尾会离开来车
  路线、最远位置达到 `clearanceFrontTarget`、来车停不住、来车持有 reservation；
- 队首之间仍按优先关系让行；被挡住的来车不占 top-two 名额；
- 停稳的中间车辆留有毫米级余量、车尾恰在路线分岔处；证明时窗只够到达队首自己的 Gate 时，停稳
  判定不变；
- 前车还有空间前进时，紧跟其后的静止车辆不算停稳：四辆车都静止，中间一辆前移后，它后面的
  车辆能离开来车路线，来车仍须计入；
- 一道 Gate 覆盖多条 stream、两辆队首互相等候的对照，本节不改变其结果；
- 净空恰好等于所需值时获准的来车，停稳后车尾是否清空、reservation 是否释放；未释放时照常
  计入；
- 等候车辆与对向车辆在同一 tick 获准的各种结果：对向车辆没有 crossing、已 crossing 未清空、
  同拍清空。拍初跟车可行的来车，减速度不超过紧急减速度；
- 新车插入前车链的首、中、尾各处，链上所有后车的结论与全量重建相同，包括由不计入变为计入，
  以及由计入变为不计入。后车紧贴着排成长队、新车车头恰在汇入后路段的起点时同样成立；
- 新车使来车不再计入、另一辆车因此获准，并使第三辆车超出紧急制动急停时，拒绝这次生成；
- 不同 worker 数、快照恢复前后结果相同，并报告 10k/100k 的单步耗时。

转换器已据此取消对让行死锁的拒绝，依据见 `real-road-workloads.md`。

### #1790

实现 §6.4.1、§6.6 与 §6.11 中旁支前车的规则，与 `vehicle-following.md` §6.6 同时交付。必须覆盖：

- 两侧左转与直行共用入口车道，左转在路口内等候，车尾分别在共用边上、让开位置之前和让开位置之后，
  车辆都能走完；固定步长取 4 ms、100 ms 和 1,000 ms；
- 最远位置比 `clearanceFrontTarget` 少 1 mm 时不计入，恰好等于时照常计入；
- 旁支前车没有 reservation、车尾仍在共用边上、最远 clearance 早于让开位置时，都不能略过；
- 独立到达的边界：在固定步长 4 ms、100 ms 和 1,000 ms 下，队尾或汇入点留下的余量恰为停稳判定的
  上限时不能到达，多 1 mm 时能到达并且实际到达；下一道 Gate 恰在所需位置时可以到达；
- 旁支前车的下游净空恰好够用且队尾一直不动：它停在让开位置前几毫米并持有 reservation，后车不能
  获准；队尾前移后可以。旁支前车在跟入链中时同样覆盖；
- 旁支前车让开后又驶入 subject 的路线，在汇入后的共用边上排队：汇入处恰为 `clearanceFrontTarget`
  加最小间距时不能略过；余量超过停稳判定的上限时可以，subject 随后清空 passage。§6.11 的链首同样覆盖；
- 三条分支：后车略过中间一辆获准后，分别以生成、替换和驶离停车把静止车辆放到第三条分支、后车的分支和
  中间一辆自己的路线上，包括投影间隙超出本拍跟车窗、中间另有更近前车的位置。使中间一辆到不了所需
  位置的都被拒绝，其余接纳；
- 第三条分支上跟在旁支前车后面的车辆先前进再停下；
- 来路汇入：汇入点在旁支前车自己的路线上，包括授权终点之后的下一条物理边。余量足够时可以略过，不足时
  不能；它的车头驶过汇入点后可以。汇入点在第三条分支上时不影响判断；
- 停车路线重绑：分叉处在所需位置之后、相距小于最小间距加停稳判定的上限时拒绝，路线、停车绑定和预约都
  不变；不小于时成功。改绑的车辆分别为被略过的旁支前车、略过它的后车和负有腾让义务的前车，其中后车
  改绑时包括旁支前车已经让开、尚未汇入的情形；
- 停车路线重绑的分叉在保留路段之后，但会改变本车与某辆旁支前车的关系：拒绝。包括改绑后仍满足本车的
  普通净空、只差独立到达的情形，此时略过它的后车原本能清空；
- 旁支前车让开并释放预约后，改绑到更早汇回后车路线的支路：这一汇入点在授权时已按条件 4 计入，后车仍能
  清空；
- 跨修订切换：让开位置和投影提前量不变，只新增一条来路。汇入点使下游空间不足时拒绝直移，在影响范围
  之外时成功；
- 以上授权后的变化都按授权后的空间保障验收，结果只有两种：已获准的后车随后清空 passage，或者相应的
  授权或操作被拒绝；
- 直行车同时跟在两侧旁支前车后面，投影位置相同，一辆在内部 Gate 等候、另一辆行驶：是否计入来车与
  枚举次序无关；
- 略过一辆旁支前车后，再前方的前车空间不足时仍拒绝；
- 候选与链尾之间有尚未让开的旁支前车时不能跟入，它让开后可以；链首前方有可略过的旁支前车时，后车
  仍可跟入；
- 拍初预览与正式授权结论一致，接近停止线的车辆不因此出现超出紧急减速度的制动；
- 报告与 #1838 相同规模的单步耗时。

### #1859

实现 §6.6、§6.9 与 §6.11 中间距段和换道的规则。必须覆盖：

- 汇入点由 subject 的后一道 Gate 管理，汇入边上停着车队，车队队首让行的车辆又等 subject 清空。两车
  先后获准的两种次序和同一拍申请，车辆都能走完；固定步长取 4 ms、100 ms 和 1,000 ms。没有来车时，
  subject 的获准与释放时刻不变；
- 间距段的边界：授权终点到边末恰为最小间距时不并入，少 1 mm 时并入 1 mm；授权终点恰在接缝；间距段跨过
  两条短边，只有第二条另有来路；下一条边没有其他来路，或路线在此终止时，声明不变；
- 两车都停在汇入点之前，或同车道前车持有汇入边的声明：后到的一方等待，车辆都能走完；
- 跟入链，间距相同而分支不同：链首与候选在授权终点之后驶入不同分支，只有链首的分支另有来路时不能
  跟入，链首释放预约后候选按单车规则获准，与来车都能走完；只有候选的分支另有来路，或两条分支都没有
  其他来路时，可以跟入；
- 跟入链，分支相同而间距不同：授权终点距接缝 2.5 m 时，间距 3 m 和 2 m 分别并入 0.5 m 和 0 m；距接缝
  1.5 m 时分别并入 1.5 m 和 0.5 m。链首与候选交换车型各测一次，候选并入的部分短于链首所需时不能跟入，
  否则可以。同链的间距段重叠不构成冲突；
- 换道：先授权后换道、先换道后授权两种次序，保护起点恰在所需位置之后一个最小间距处时允许，少 1 mm
  时拒绝；单车的所需位置与保护起点在同一条边上和分处相邻两条边时，结论相同；链首的间距大于末车的情形
  同样覆盖；
- 换道使来车不能获准：在途车辆提前停在 Gate 前，包括换道获准的当拍；停不住的新车拒绝生成，第一拍走不到
  Gate 的也不例外；换道申请时，来车到 Gate 的距离
  恰够按服务减速度停住则允许，少 1 mm 则拒绝。逐拍核对位移，不只核对末速；
- 停车路线重绑：新路线在间距段以内分叉，使并入声明的部分改变时拒绝，路线、停车绑定和预约都不变。
  前车已释放自身预约、仍负腾让义务时，改绑到另有来路的分支而使间距段覆盖不成立，同样拒绝；义务兑现后
  成功；
- 保存与恢复：持有间距段时保存、恢复，再次保存的内容相同，此后逐拍摘要与不间断运行一致；间距段与他车
  声明重叠，或间距段覆盖不成立的状态不能恢复，零发布；
- 跨修订切换：间距段所在的边增加或减少来路，使并入声明的部分改变时拒绝直移，预约释放后成功。目标修订只给
  前车驶入的分支增加来路，使间距段覆盖不成立时同样拒绝；
- 拍初预览与正式授权结论一致，后到的一方和因间距段覆盖不能跟入的车辆都提前停车，单拍降速不超过紧急
  减速度，行程不少于紧急制动的行程。后车不能跟入时，前车释放预约而空间尚未让出的一段同样核对；
- 混合车型、多 worker 与枚举次序置换下，winner、状态、决定、事件与摘要一致；
- 没有换道、间距段也不到达另有来路的边的参考路网，确定性摘要不变。换道负载的结果若有变化，逐例说明原因；
- 报告与 #1838 相同规模的单步耗时。这项计量属于负载敏感类，须在安静测量窗口内运行。

### #1874

实现 §6.11 的空间条件与 §6.11.1。必须覆盖：

- 逐拍核对位移：因门后空间停下的车辆，每拍行程不少于从拍初速度按紧急减速度制动的最短行程，容差 2 mm。
  只允许 §6.11.1 列明的例外，并逐例归因。以下各项的固定步长都取 4 ms、16 ms 和 100 ms；
- 门后停着已释放预约的前车；车队依次通过，前车在后车接近时释放预约；出口只容得下两辆来车中的第一辆。
  车辆提前制动或继续跟入，都不截停；
- 序列的组成：前车与候选登记不同路线而所需路段相同时计入，在所需路段内分叉时不计入；前车从其他来路
  驶入、从未持有同键预约；前车持有下一处路口的预约；前车还没有完成登记横移；前车在本拍才获准下一道
  Gate。没有跟入链、只有跟入链和两者都有时分别覆盖；
- 叠放间距：序列前方的车尾、成员的停车入口和下一道 Gate 恰好留足空间时获准，候选随后清空并释放预约；少
  1 mm 时拒绝。覆盖最大加速度 0.5 m/s² 的车型、加速度和最小间距不同的混合车型、跟入链成员，以及
  1,000 ms 步长。每组都包括成员停稳后间距恰为叠放间距、前车再让开时重新起步的情形；
- 登记横移的硬边界：候选自身、跟入链成员和不属于跟入链的成员各测一次，所需位置恰为源边末端时获准并清空，
  源边末端短 1 mm 时拒绝。前车在同一组位置释放预约前后，结论相同，停不住的候选不会因此被截停。前车换道
  获准、车头交接和车尾清空的各拍分别核对，候选停不住时拒绝换道。保存、恢复和修订切换按同一边界核对；
- 序列为空时，净空恰好等于所需值的候选仍按单车规则获准。仅在不适用独立到达间距的门上允许由 §6.4.1 的停车余量
  引起的未清空。另按[清空与排队][timed] §6 对照独立到达和叠放边界；
- 限时驶离条件：恰好 3 s 时通过，少走 1 mm 时拒绝；候选恰好停得住与刚好停不住时，结论分别按两种情形
  处理。出口长队起步时，候选不进入冲突区长时间等候，报告持有预约的时长；
- 授权后的空间保护：在所需位置之后恰好留出一个叠放间距时，换道、生成、替换和驶离停车都允许，候选随后清空；
  少 1 mm、但仍大于最小间距时都拒绝。先授权后换道、先换道后授权都覆盖。间距段按叠放间距才到达另有来路的下
  一条边时，从其他来路驶入的车辆与持有者逐辆获准；
- 腾让义务：成员的车头已越过按最小间距算出的位置、还没有到达 `requiredFront` 时，在此处预约停车、改绑停车
  路线或替换路线都被拒绝，到达后成功；从未持有同键预约的成员也是如此。成员已到达 `requiredFront`、更前方的
  车辆以大于最小间距而小于叠放间距的间距停着时，后者可以就地预约停车，保存、恢复和修订切换成功。
  只改变门的提前间隙时，按 §6.11 核对原有车型、叠放间距、授权终点与腾让义务。
- §6.4.1 的循环等候仍能解开；等候车辆在本拍离开时，被它挡住的来车不在同一拍获准；
- 换道使停不住的候选失去空间条件时拒绝，候选停得住时不因此拒绝；
- 拍初预览、正式授权和新生成准入结论一致；不同 worker 数、枚举次序和快照恢复前后结果相同；
- 城市参考路网一万辆的确定性摘要会改变，说明原因，并报告通过 Gate 的次数、门后空间引起的截停次数和持有
  预约的时长；
- 报告与 #1838 相同规模的单步耗时。这项计量属于负载敏感类，须在安静测量窗口内运行。

### #1898

实现 §6.11 的腾让义务，取代由授权终点和车辆位置推导义务的做法。必须覆盖：

- 来车没有声明汇入点，在授权以后自行驶到持有者前方：车长小于、等于和大于剩余空间，车尾还没有完全汇入，车头已
  转入另一条分支，以及先后驶入两辆。逐拍都能保存；恢复以后再走一拍，状态、决定、事件和摘要与原世界相同。来车
  停在前方时，持有者可以停在 passage 内等候，不算清空失败；来车不因这份预约负有义务。两车跟入获准后侧路来车
  以不同时刻和速度驶入的情形单独覆盖，#1898 之前的运行时在这里不能保存；
- 测试自己记下授权时计入的完整序列，核对车辆、次序和所需位置，其中最前一辆的所需位置等于授权终点。提交以后，
  测试按实际过门、拍末位置和释放情况自行删去应结束的各项，再与保存的义务逐项比较。跟入链成员、已释放预约的前车
  和从其他来路驶入的前车都覆盖。只有最远一辆在过门当拍到位时，其余义务保留，授权终点不变；没有过门的授权不留下
  义务；
- 存在后来驶入的车辆时，对授权时计入的车辆 `w`：停车入口恰为所需位置时可以预约，近 1 mm 时拒绝；在它前方放入
  车辆或换道，间距恰好够时允许，少 1 mm 时拒绝。改绑后来的车、改绑 `w` 已驶过的来路，都不改变这些结论。对后来
  驶入的车，同样的停车预约和重绑都允许；
- 义务的结束：成员到位、受益预约释放、车辆移除。较近的成员到位时，更远的义务同时结束；中间的成员被移除时，更远
  的所需位置不变。成员先释放自己的预约，对其他预约的义务仍在。成员停好后驶离、走完路线后被替换，都不恢复
  原来的义务；
- 一辆车同时对多份预约负有义务，各自兑现；循环路线上同一条边第二次、第三次经过时，所需位置定位到授权时的那次
  出现；同一辆车不能计入两次；
- 重绑：持有者、负有义务的车辆分别裁去已驶过的前缀，义务随之换算；在所需位置之前分叉时拒绝。在所需位置之后、
  不足一个叠放间距处分叉，绕过一小段又汇合到同一停车入口时，即使两条分支都没有其他来路、间距段覆盖仍成立，也
  拒绝；恰好一个叠放间距时允许。内存分配失败与义务不满足分别报告；
- 修订切换须保持原车型的车长和叠放间距。只缩短负有义务的车辆所走支路上、声明以外的一条边，
  使前方停着的车由不妨碍变为妨碍时拒绝。核对边界及其两侧 1 mm 的结论。切换
  前后都妨碍的车辆仍须通过适用的空间复核。没有未兑现义务的两种持有者互为对照：单车预约按 §6.6 的单车间距判断，前车已被移除的叠放
  预约按叠放间距判断，目标修订中的距离介于两者之间时，前者允许，后者拒绝。两处互不相连的路口分别判断。以上在
  Prepare 和静默点分别覆盖。在 Prepare 之后
  发生兑现、移除、重绑和预约释放，提交摘要等于从源世界独立推导的期望摘要；
- 同一拍先授权、后换道，和先换道、后授权，都按本拍授权产生的义务判断；
- 持久化：义务指向不存在的、非 Active 的或持有者自己的车辆，同一预约内重复或次序颠倒，车头已到达所需位置，
  坐标不规范，单车预约带有义务，分别拒绝，零发布。只改动一项的所需位置也须拒绝：改近 1 mm，使前车到位后留不出
  后车的叠放间距；改远到授权终点之后，但仍在并入声明的间距段以内。把持有者身后的跟入车辆记成它的前车，而所需
  位置和到位间距都成立时，也须拒绝。循环路线上两车仍持有跟入键相同的预约时，原来的出现偏移通过；
  只把偏移改到同一条边的另一次经过，按 Gate 固定对应后不满足终点、车序或到位间距的，拒绝；
- 循环路线上，两段合法历史的车辆位置、授权终点和 Gate 对应都相同，中间已移除的车辆恰好相差一圈，所需位置因此
  落在同一条边的不同次经过。两份快照都能恢复，摘要不同，义务各按自己的那次经过兑现；
- 同一通行段内的长车队，每辆后车获准时都计入全部前车，义务总数随车辆数按平方增长。核对预留、保存、恢复和修订
  切换；迁移日志恰好写满时成功，超出时只放弃候选，源世界不变；
- 各预留点失败时世界不变。不同 worker 数、不同枚举次序和恢复前后，状态、决定、事件、错误和摘要相同；
- 没有叠放预约的参考路网，运动结果不变。报告与 #1838 相同规模的单步耗时，这项计量属于负载敏感类，须在安静测量
  窗口内运行。

### 共同不变量

任何 successful tick 或 lifecycle transaction 后：

- occupancy 等于 semantic memberships 数；
- queue 与 admission sequence 严格一致；
- Parked/Completed 无 Waiting membership；
- no-overlap 与 minimum gap 成立；
- grant 不覆盖更严格 motion constraint；
- digest/replay 与稳定事件顺序不依赖本地 handle 或执行完成顺序。

[right-of-way]: traffic-runtime-right-of-way-policy.md
[moj-law]: https://xzfg.moj.gov.cn/law/download?LawID=1614&type=pdf
[yancheng-notice]: https://www.yancheng.gov.cn/art/2025/11/26/art_34214_4383922.html
[traffic-runtime-phase-protocol]: traffic-runtime-phase-protocol.md
[placement]: traffic-runtime-vehicle-placement.md
[issue-1904]: https://github.com/illusion-tech/laneflow/issues/1904
[adr-0036]: ../adr/0036-participant-profile-set-and-road-design-vehicle.md
[participant-profile-set]: participant-profile-set.md
[borrowed-lane-turns]: borrowed-lane-turns.md
[timed]: borrowed-turn-timed-clearance.md
