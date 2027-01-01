+++
schema_version = 1
id = "design-vehicle-following"
kind = "design"
status = "accepted"
revised_date = "2027-01-01"
summary = "定义跟车、纵向控制、安全距离与投影。"
scope = "Vehicle Following 的 Vehicle Profile、纵向状态、leader/occupancy、IIDM、safe-speed、per-edge 道路限速、minimum-gap-preserving geometry projection、事件、确定性与性能验收"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/196", "https://github.com/illusion-tech/laneflow/issues/1272", "https://github.com/illusion-tech/laneflow/issues/1490", "https://github.com/illusion-tech/laneflow/issues/1526", "https://github.com/illusion-tech/laneflow/issues/1790", "https://github.com/illusion-tech/laneflow/issues/1855", "https://github.com/illusion-tech/laneflow/issues/1904"]
related = ["adr-0003", "adr-0005", "adr-0006", "adr-0008", "adr-0028", "adr-0036", "architecture", "design-borrowed-lane-turns", "design-core-id-handles", "design-lane-graph", "design-parking-system", "design-participant-profile-set", "design-route-system", "design-traffic-runtime-integer-geometry", "roadmap"]
+++

# Vehicle Following 设计

<a id="applicability"></a>
## 适用边界与依据

纵向分层与 IIDM／安全投影继续有效。已提交一维几何为整数毫米，IIDM 使用瞬时 SI 值。停止目标速度归约与制动前视窗已随 #1272 实现交付；性能与清空重验按 #1272 验收面跟踪。§9 的 IDM 接近速度项、§10.2 的整数停车界、砖墙包络与跟车可行条件按 #1490 修订，§9 的舒适层形式与前车速度口径在 #1489 实现时按维护者裁定收敛，实现由 #1489 交付。§8 的停车可行性保持由 #196 G1 冻结，已随 #1505 实现交付。

§6.6 的旁支前车由 #1790 接受并已实现：编译器求出分流邻接关系并写入制品，运行时在跟车、授权、放入车辆、
停车路线重绑和修订切换中使用。

[#1904][issue-1904] 和 [ADR 0036][adr-0036] 规定 §6.6 的判定间距。两支沿合法连接可达的车道边共同给出车宽上限，见[参与者配置集与设计车辆][participant-profile-set] §3.5。

[借道转弯设计][borrowed-lane-turns] §3、§4 规定后轴过弯与回正期间的限速，以及分流和同一路径
前后车的车身分离证明。逐拍核对限速、单拍速度余量、跟入条件及 1 mm 纵向净距。
拍内速度按经过的每条边核对。沿路线的保险杠净距不能直接当作弯道上两车车身的距离。
按该文 §4.2、§4.3，后车本次借道期间、普通后车在共用进口跟随借道前车时，以及普通后车
尚未整车进入共用出口而跟随出口上的前车时，须提前建立并持续满足 §10.2 的跟车可行条件，
保留 1 mm 净距。出口上不问前车来路，普通后车车尾恰到出口起点即撤销该项要求。
仅有 §11.2 的拍末不重叠不能排除相切。其余普通跟车保持原规则，普通路线仍可使用零最小车距。
[清空与排队][timed-clearance]的单车间距只作用于门后空间及其保护，
不改变实际跟车间距。制动前视不得在原最小车距处截断对门后前车的查询。
运动求解把硬投影的前车可用距离限制在拍初净距减 1 mm 以内。§10.2 的停车界已扣同一份
容差。提交前按拍初占用复算已提交候选的整毫米进度差和余数差，再加候选末速所需的紧急
停车距离。即使前车本拍驶离也不能预支其行程。未到进口且拍末仍能停在进口前时，普通
前驱的静止相切不触发借道违约。

关联文档：

- `../architecture.md`
- `../roadmap.md`
- `../adr/0003-runtime-tick-and-determinism.md`
- `../adr/0005-core-identity-and-handle-model.md`
- `../adr/0006-vehicle-following-control-and-safety.md`
- `../adr/0008-pre-1.0-data-format-version-policy.md`
- `../adr/0028-integer-millimeter-traffic-geometry.md`
- `traffic-runtime-integer-geometry.md`
- `core-id-handles.md`
- `lane-graph.md`
- `route-system.md`
- `parking-system.md`

## 1. 目标与状态

本文定义 Vehicle Following 的可执行合同。

ADR 0028 规定已提交一维几何为整数毫米，占用/
重叠用整数比较，跨 hop 间隙为 `i64` mm，IIDM 仍为舒适层；`max_accel >= 0.5 m/s²`，
不另做速度余数。落地规则见 `traffic-runtime-integer-geometry.md`。下文的米制字段
只描述编制输入或瞬时 SI，不是已提交正本。

目标：

- 定义车辆纵向几何、profile 和 runtime state。
- 在 fixed tick 中稳定检测 leader，并实现平滑跟驰、停止和恢复。
- 在正常受控模式下保证 tick 后车辆不发生纵向几何重叠，并且不从可行 snapshot 主动侵入 follower `min_gap`。
- 保持 Traffic Runtime 引擎无关、确定性、失败原子性和可扩展性能。
- 明确 Traffic Runtime API、data format、未来 Adapter 和迁移影响。

非目标：

- lane changing、turn-lane selection 和 overtaking。
- signals、intersection priority、merge reservation 和 roundabout conflict。
- parking、事故碰撞和 out-of-control physics。
- 专业交通工程标定或 SUMO 行为兼容。
- public controller trait、插件 ABI 或 Adapter constraint injection。
- 跨 CPU bit-level determinism。
- 城市级多执行域交通运行时的分区/并行/中观实现；当前道路机动车一百万研究包络
  只是其中一个输入，该范围由 #72 跟踪。

## 2. 术语

- **Physical edge**：lane graph 中由 `LaneEdgeOrdinal` 标识的实际 lane edge。
- **Route occurrence**：同一个 physical edge 在有限 route sequence 中的一次出现，由 `route_edge_index` 区分。
- **Front progress**：车辆前保险杠沿当前 physical edge 的 progress。
- **Bumper gap**：follower 前保险杠到 leader 后保险杠的 route-relative 距离。
- **Leader**：沿 follower 已选 route、后杠间隙不超过 `bumper_gap_horizon` 的最近 Active 车辆（间隙可负）。查询行走以跟车前视为限。
- **Comfort controller**：正常驾驶时产生期望加速度的 IIDM 层。
- **Safe-speed**：把 next speed 限制在 emergency braking 可处理范围内的确定性上界。
- **Base speed limit**：Traffic/LaneGraph immutable per-edge 基础道路限速。
- **Effective speed ceiling**：纵向管线当前实际采用的速度上限；当前没有超车或驾驶风格放宽，因此等于 base speed limit。
- **Safety projection**：emergency braking 仍不能避免本 tick 重叠时的最终 travel 修正。
- **Occupancy snapshot**：单个 tick 内不可变的车辆物理占用视图。
- **跟车前视**：每车每拍由当前速度与 profile 按 §10.1 推导的出现记录行走窗（`front_query_horizon`）；不是目视距离，也不是后杠间隙接纳窗。

## 3. 分层与 tick phases

LaneFlow 将交通决策分为 route、maneuver/lane、longitudinal、conflict 和 presentation 层。route 与 maneuver 可低频或事件驱动；本文只定义每 fixed tick 执行的 longitudinal 层。

单次 step 的概念 phases 固定为：

```text
1. validate tick/time
2. freeze immutable current-state snapshot
3. build edge occupancy index
4. resolve leader and longitudinal constraints
5. evaluate IIDM comfort acceleration
6. apply current-edge ceiling and downstream speed-limit targets
7. apply emergency safe-speed envelope
8. integrate/reduce ballistic candidate movement
9. solve deterministic no-overlap projection
10. advance route using final travel
11. atomically apply state
```

Snapshot 是语义约束，不要求复制完整 world。当前 state 可以保持只读，candidate state 写入可复用 scratch；任一步失败都不得提交 tick/time/state。

## 4. Vehicle Profile 与持久化

### 4.1 Profile 字段

现行制品的纵向字段如下。道路机动车型的完整几何要求见 §4.5。

```text
VehicleProfile
  id: external ID
  length: meter
  model: iidm
  desiredSpeed: meter/second
  minGap: meter
  timeHeadway: second
  maxAcceleration: meter/second^2
  comfortableDeceleration: meter/second^2
  emergencyDeceleration: meter/second^2
```

IIDM exponent 固定为 `4`，不是每 profile 可调字段。所有行为字段必填，不使用隐式默认值。

Validation：

- 编制数值必须 finite；准入先量化再检查闭包。
- 车长 `100..=128_000` mm。
- `desiredSpeed` `1..=100_000` mm/s。
- `minGap` `0..=128_000` mm。
- `timeHeadway` 量化到 `f32` 后满足 `0 < x <= 60` s。
- `maxAcceleration` / `comfortableDeceleration` / `emergencyDeceleration` 量化到 `f32`
  后落在 `0.5..=50` m/s²，且 emergency ≥ comfort。
- spawn 用 `progress_mm` / `speed_mm_s` 且 `carry_um = 0`。不另做速度余数。
- 行程在跨拍相加后再提交整毫米，余数留给下一拍。例如速度保持 0.1 m/s、每拍
  4 ms 时，每拍行程为 0.4 mm，五拍累计前进 2 mm。车道占用和停车入口仍读整数毫米。
- `BeyondFinite` 降速目标本拍不参与包络。
- 来源中的 profile 标识遵循编译器的 ASCII token 规则，并在 profile domain 内唯一。

### 4.2 持久化

车辆配置持久化在独立的 [LFPS 1 车辆配置表][artifact]。每行含车型和类别的稳定标识、纵向参数、构型与几何。

- 每个车型按稳定标识引用一个参与者类别，安装时在目标路网中解析；静态 AccessRule 在
  `(ParticipantClass, Route)` 绑定期校验，不改变 IIDM profile 数值或 longitudinal solver。
- 不隐式合成 profile。
- 路网制品不持久化 initial vehicles、spawn schedule、demand、运行时句柄或 Adapter metadata。

### 4.3 Runtime identity

`VehicleProfileOrdinal` 是受检参与者配置集内的序号。世界安装后配置集不变，切换路网时只重新解析类别、
复算世界绑定并核对存量车辆。稳态步进按序号读取连续数组。恢复时须按稳定标识和内容重新解析，
持久缓存的车型序号须先核对路网修订、策略选择和配置集标识。

### 4.4 Crate 边界

编译器分别发射 LFCA 和 LFPS。`laneflow-format` 与 `laneflow-static-network` 分别检查并构建
共享路网修订与受检参与者配置集。Runtime 不依赖 Serde、JSON 或文件系统。

<a id="road-vehicle-profile-geometry"></a>
### 4.5 按构型编制的道路机动车型几何

所有道路机动车型在编制时都须声明构型，并提供该构型完整的几何与转向参数，包括只参与普通跟驰的车型。首版支持单个刚性车身、双轴、前轮转向且前后轮距相同的构型。下表九项对该构型全部必填，车长沿用 §4.1。
配置集的文本和程序化输入共用一套编制检查。读取 LFPS 时再次校验这些参数。缺项、非有限值、量化后失效或
尺寸互相矛盾时，报告对应的车型和字段，拒绝发布或加载。车型几何与 §4.1 的纵向字段位于同一 LFPS 行，共用车型稳定标识。[车型几何的制品格式][geometry-format]

| 参数                                       | 交通侧用途与校验                                                                                                             |
| ------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------- |
| 车长、轴距、后悬                           | 轴距为正，后悬非负，两者之和至多为车长。后轴到前保险杠的距离由车长减后悬得到，再减轴距即为前悬。跟车与整车扫过读取同一车长。 |
| 轮距、有效车宽                             | 两者均为正，轮距须小于或等于有效车宽。参考姿态按半轮距定位左右轮，整车扫过的左右外缘须覆盖两侧轮中心。                       |
| 后轴参考点离路面的基准高度、车身底高与顶高 | 基准高度沿竖直方向量取。底高与顶高相对该参考点沿车体上向量取，底高须小于顶高。                                               |
| 最大前轮绝对转角、最大绝对转向角速率       | 转角单位为弧度，范围为 `[0, π/2)`。角速率单位为弧度每秒，须非负。求证使用的后轴三维车速来自该次交通运动。                    |

半挂列车、全挂列车和铰接公交车需要各节车身、轴组及连接点的位置和运动约束。编制端遇到这些构型时先报告车型身份和未支持的构型，省略构型也须定位到声明。后续多节模型按一个交通参与单元维护路线与预约，逐节求姿态和扫过范围，源车道占用须等全部车节清空后才能释放。

两个转向上限以受检 `f32` 保存。编制时向下量化，求证时无损提升为 `f64`。改变规范几何值会改变
该款车型的内容摘要与配置集标识，路网修订保持不变。无窗口求证与恢复从绑定车型读取同一组值。宿主
轮位、动画和悬架只消费交通输出。对一个车长 4.15 米、轴距 2.60 米、后悬 0.75 米的
车型，前保险杠在后轴前方 3.40 米，前悬为 0.80 米。独立切边与交接的算例见
[走廊横向交接合同][handoff]。

## 5. Vehicle runtime state

最小 state：

```text
VehicleState
  handle: VehicleHandle
  profile: VehicleProfileOrdinal
  route: RouteHandle
  route_edge_index: u32
  progress_mm: u32
  carry_um: u16
  speed_mm_s: u32
  status: Active | Parked | Completed
```

规则：

- spawn input 使用必填 profile reference 与初始速度。
- 跟驰导致速度归零时仍保持 `Active`，下一 tick 可以恢复。`Completed` 的 current speed 必须为零。当前 `TrafficWorld` 没有独立 `Stopped` 状态。
- route completion 后 state 归零。
- desired speed、length 和 deceleration 参数只存在于 immutable profile，不复制进 mutable state。

## 6. Leader detection 与 route-relative distance

### 6.1 前保险杠语义

`edge_progress` 表示车辆前保险杠位置。对于 follower `F` 和 candidate leader `L`：

```text
bumper_gap = route_distance(F.front, L.front) - L.length
```

`edge_progress = 0` 允许车身暂时位于 route 入口外。Adapter 可从 front progress 和 length 推导车辆中心，但 Traffic Runtime 不消费世界坐标几何。

跨分支 overhang 候选——从其他 incoming branch 汇入共享 downstream edge、尾部仍悬在分支上的车辆——不按上式把尾部沿 follower 路线反推：其在共享边上的占用记录裁剪为 `lo_mm = 0`，跟车查询的实测后杠是共享边入口（`base_mm`），而非字面读出的 `base + p - L`。跨分支几何本就不参与纵向投影（§6.4）。

### 6.2 Leader 规则

查询顺序：

1. 当前物理边上所有 `hi_mm >` follower 前保险杠的占用记录中，取最小 `lo_mm`（最紧后杠）。同边占用重叠时不得只取最小 `hi_mm`。间隙大于 `bumper_gap_horizon` 则本边不接纳。
2. follower 路线跟车前视内后续出现记录上该桶全部非 self 记录中的最小 `lo_mm`。入口距离大于跟车前视则早停。
3. 取最小间隙（可负）。接纳以 `bumper_gap_horizon` 为准；超出则本拍无 leader。跟车前视不得短于 `bumper_gap_horizon`（见 §10.1）。`bumper_gap_horizon` 仍满足 ADR 0006 的搜索下界。

Candidate 自身 route 不影响它对当前 physical edge 的占用。分叉时不搜索 follower 未选 branch，§6.6 的旁支前车除外；其他 incoming branch 上、尚未进入共享 downstream edge 的车辆不是 longitudinal leader，而应由未来 merge/conflict constraint 处理。车辆进入共享 downstream edge 后，才按普通 leader 处理。支路汇入后同边占用可以重叠；跟车间隙仍取最紧后杠，不把重叠合法化。

### 6.3 Repeated edge 与 cycle

- 占用按物理边存储，route occurrence 由 follower `route_edge_index` 解释。
- 同一 candidate 映射多个 future occurrence 时，只保留最小间隙（可负）。
- Follower 始终按 `VehicleHandle` 全局排除 self。
- 环形 route 中，物理坐标位于 follower 后方的其他车辆可以通过下一 occurrence 成为前车。该出现记录须落在跟车前视内，且后杠间隙不超过 `bumper_gap_horizon`。

### 6.4 Overlap

- 同一 physical edge 上两个正 length vehicle 的相同 front progress 是非法重叠，不通过 tie-break 合法化。
- `bumper_gap` 小于负的物理 gap/overlap 阈值时非法。
- 物理 gap/overlap 阈值范围内规范化为零接触。
- 只违反 profile `min_gap`、但未发生物理重叠的 lifecycle command 输入仍合法；runtime final geometry projection 不得继续缩小该既有异常净距。
- `spawn_vehicle` 必须原子拒绝同 edge、相邻 route boundary 和 repeated occurrence 可见范围内的物理重叠。
- 其他 incoming branch 在进入共享 edge 前不做纵向 overlap 投影；Traffic Runtime 不读取空间坐标，不能自行判断分支间碰撞。分流一侧由编译器预先给出的关系处理，见 §6.6。
- 共享边上若已出现重叠占用，跟车查询取最紧后杠；这不把重叠变成合法几何。

已进入横移的车身按实际触及的两侧区间参与跟车。保守扫过区间约束潜在进入者，实体重叠依据实际车身见证。保护维持到车尾清空。[最小换道合同][lane-change-contract]

### 6.5 状态参与

当前 `TrafficWorld`：`Active` 进入车道占用。`Parked` 与 `Completed` 不进入。Snapshot 开始时仍为 Active、但本 tick 将完成 route 的车辆，在本 tick 仍可作为 leader；提交为 `Completed` 后，从下一 tick occupancy 消失。

<a id="diverging-leader"></a>
### 6.6 旁支前车（#1790）

从同一条边分出的两条路线，前车车尾离开共用边后，车身可能仍与后车的路线重叠。它让开之前，后车
须继续把它当作前车。这样的前车称为**旁支前车**。这一关系只在路线都经过同一条共用边的车辆之间成立。
从其他来路驶入分支的车辆与它们没有这一关系，按 §6.2 由汇入与冲突约束处理。

判断所需的几何由编译器求出，写入规范制品，格式见[分流邻接关系][diverging-branch-format]。运行时只
读取整数结果，不读取坐标，也不推导几何。

**分流邻接关系**。车辆从一条共用边的末端可以合法驶入两条以上的边时，该末端是分流点。分支是从分流点
出发、沿合法连接延伸的一串边，可以再次经过共用边。路线重复经过同一条边时，每次经过分别看待。对分流点的
每一对有向分支（后车分支、前车分支），关系给出两个里程，都向上取整到毫米：

- **让开位置** `D`：从分流点沿前车分支量起，前车车尾到达这里后不再是后车的前车；
- **投影提前量** `c`：前车分支上里程为 `s` 的点，在后车分支中心线上的最近点里程为 `p`；`c` 是
  `s` 从 0 到 `D` 时 `s - p` 的最大值，不小于 0。它表示后车可能比前车车尾的里程更早接触前车。

最近点在后车分支的**比较范围**内取。范围从分流点起，沿合法连接逐段延伸：每一段沿唯一的合法后继，到下一个
分流点或路口入口为止；进入路口后不分段，沿机动驶到出口车道，再同样延伸。路口入口是机动入口边的末端，机动
有没有内部边都一样。范围末端的里程比前车里程和最近点里程都至少大一个判定间距时，不再延伸；路口内的分流
按前车驶到出口车道起点时的里程判断。因此后车在同一段内折返、再次靠近时仍参与比较；后车沿弯道外侧驶来、
里程比前车大时，最近点之后紧接的路段也参与比较。把一条边切成首尾相接的几条，除各边长度取整到毫米的差别外，
不影响这两个里程。范围以外的路段再次靠近前车分支时，由汇入与冲突约束处理。

`D` 取前车分支上最先成立的一处：

1. **已分开**：两条中心线的距离达到判定间距。距离按三维坐标计算，判定间距取两支可达边的车宽上限最大值。
   按完整机动和普通连接搜索，路口内区分路径和边下标，不越过登记横移。两方向共用该距离。
   路口内的分流还要求从这里到该机动出口车道的起点，距离始终不小于判定间距，因此两条线在
   路口内分开后又靠近时，取最后一次分开的位置。到出口车道起点仍未分开的，沿出口车道取首次达到的位置；
2. **重新共边**：两条分支重新共用的边的起点。此后按 §6.2 的同边占用跟车；
3. **并行车道**：两条分支已分别位于同一 RoadSection 的不同 AuthoringLane，并且到该路段终点为止，
   两条中心线的距离再增大不超过 10 mm。此后能否并排由车道编制决定；
4. **分支终点**：前车分支没有合法后继，车辆在此离开道路。

前车分支再次分流、汇合或驶入路口，都不表示已经让开，搜索沿每条合法后继继续，各得一对关系。分流点
就是出口车道起点时，搜索直接沿出口车道进行。所以 `D` 总是大于 0。

搜索总在有限步内结束。以下所说走过的边，只指分支从分流点起经过的边；分流后第一次驶入共用边不算重复：

- 后车分支再次驶入自己走过的边时不再延伸，此后的几何都已比较过；
- 前车分支再次驶入自己走过的边，而以上四种情形都不成立时，再走多少圈也不会让开，编译失败；
- 搜索经过的边数计入编译配置档的操作资源预算，超出时编译失败。

两种失败使用不同的诊断，都指出分流点和两条分支，不产生部分制品。边重复或预算用尽都不能当作已经
让开。

分支有三条以上时逐对给出，不对入口车道取统一值。否则驶往相邻出口车道的一对分支会把
让开位置推得很远，使跟在右转车后面的直行车也多跟几十米。互换前后车是另一对关系，数值可以不同。

两车的关系由各自登记的完整路线决定，与谁在前无关。一对车辆可能与多对关系相容：一条分支是另一条的
开头，或车辆的路线在分支中途结束。这时两个里程各取其中的最大值。前车分支较长的一对，让开位置也更远，
所以取最大值不会提前解除跟车。路线在分支中途横移到相邻车道时，也按在此结束处理。

制品没有车道几何时没有这一关系，车尾离开共用边后不再跟车。编译器不按长度或转向推测。因此同一份
道路编制有无空间几何，跟车结果可能不同；同一份制品在加载时保留或省略 Spatial，结果相同。

关系只约束跟车距离，不产生路权，也不增删冲突通行段。汇入与交叉仍由冲突区处理，职责划分见
[ADR 0019][adr-0019]。

**取前车**。前车车尾从分流点沿前车分支量起的里程记为 `s`，它在后车路线上的位置为：

```text
projected_rear = max(0, s - c)    // 从分流点沿后车路线量起
```

- 两车的旁支关系以路线上最近一次共用、此后驶入不同分支的边为准，先后只按从它末端量起的里程比较。
- 车头已进入前车分支、车头里程大于后车，并且 `s < D` 的车辆是候选，不论它在哪一段边上。车尾仍在
  共用边上时 `s` 取 0，§6.2 的同边占用同时有效，取较小的间隙。
- 两车中只要有一辆已经让开，二者就互不作为前车，此后也不再恢复。车尾越过自己相对对方的让开位置，或者
  横移后离开这条分支，就是已经让开。后车让开后，整个车身都已离开对方的路线；对方即使车头更远、车尾
  还没有让开，也不再是它的前车。
- 旁支候选与 §6.2 的候选一起取最小间隙，以 `bumper_gap_horizon` 接纳。`projected_rear` 不早于
  分流点，所以跟车前视不必加长。但某条后续边上已有前车时，不能据此略过更早的分流点。

旁支候选与其他候选间隙相同时，先取拍初速度较低者，再取 `update_sequence` 较小者。同一占用桶内仍先按
§7 取出一个候选，再跨桶比较，结果与枚举次序无关。运动、授权、
[组合仲裁][waiting-zone] §6.4.1 的前车链、缓存复用、全扫描和新生成预览使用同一次序；预览中的
新车使用它提交后将得到的 `update_sequence`。

**投影间隙不为负**。两车都没有让开时，投影间隙始终不为负，这是已提交状态的不变量。两车依次驶离共用边
时它成立；此后 `projected_rear` 不后退，§10.2 又把前车当作原地停住，所以正常行驶中它保持成立，跟车可行也
逐拍保持。后车的车头因此总在前车的车尾之后，两车不会交换先后。两条分支经不同里程重新汇合时同样如此，
编译器不需要限制来路的里程。

**其他操作的检查**。其他操作使旁支关系新出现或改变时，须同时满足以下两项，否则拒绝：

- 投影间隙不为负；
- 后车按 §10.2 跟车可行，即从当前速度以紧急减速度能停在保留的最小间隙之前。只检查第一拍不够。

各操作的范围：

- **放入车辆**：生成、替换和驶离停车时，新车作为后车和作为前车都要检查，见
  [新生成的运动安全准入][placement] §3.3。车尾还在某条分支的让开位置之前时，路线须包含从共用边驶到
  当前位置依次经过的各条边；从其他来路驶入分支的，从那条来路起。
- **停车路线重绑**：从已经驶过的分流点出发的旁支关系，在新旧路线上须相同，即与相同的各行相容；本车按
  新旧两条路线都已让开的除外。只按原路线让开、按新路线没有让开的，也要拒绝。因此其他车辆看到的投影和
  让开位置不变，已经解除的关系不会恢复。本车前方的分流点可以改变，这时本车作为后车检查以上两项。
- **修订切换**：在目标修订中，路线须满足放入时的要求，新出现或改变的旁支关系检查以上两项，最小间距、
  余数和容差按切换后的状态取值。例如调高可达边的车宽上限，可能使并排的两车重新成为前后车。增删闲置车型不影响分流判定间距。
  车辆驶离后可以再次尝试。

快照恢复沿用已提交的状态，不重新检查。

**不保证通行**。以上各项只保证间距和制动，不保证车辆都能走完。旁支前车还没有让开时，后车的车头可能已经
进入汇合边，挡住从其他来路驶来的车辆。几处这样的汇入首尾相接，几辆车就会互相等待，这时各处间隙可以都
为正。

车辆能走完由路权保证。汇入编制了冲突区时，车辆进入之前须证明能够清空，不会停在那里等旁支前车，见
[组合仲裁][waiting-zone] §6.6。没有编制冲突区的汇入不在保证之内，放入车辆和修订切换也不检查这种等待。

**限度**。`minGap` 须吸收两项误差：投影位置与实际接触位置的差，以及车身偏离中心线的部分。在 6 m 至
30 m 半径及平移、反向弯等线形的算例中，前一项对 4.5 m 长的车不超过 0.5 m，对 12 m 长的车不超过
1.4 m。`minGap` 小于该值时不保证完全不重叠。12 m 长车在同向急弯中让开后，仍可能有约 1 m 的重叠。
规范位姿使车身沿车头切向，长车车尾外摆更大，这部分不由跟车消除。

## 7. 占用索引

### 7.1 Tick-local 扁平索引

占用索引（occupancy index / `OccupancyIndex`）是 `TrafficWorld` crate 私有、按物理边分桶的 tick-local scratch，不进入公开 API。占用桶当前与 `LaneEdgeOrdinal` 1:1（私有 newtype `OccupancyBucketOrdinal`）。

```text
OccupancyIndex
  bucketOffsets: usize[bucketCount + 1]
  records: OccupancyRecord[]

OccupancyRecord
  vehicle: VehicleHandle
  bucket: OccupancyBucketOrdinal
  lo_mm: u32
  hi_mm: u32
  updateSequence: u32
```

坐标为整数毫米。`hi_mm` 是该占用记录在本桶上的占用上沿（主记录为前保险杠进度；车身溢出占用为该边上车身片段上沿）。`lo_mm` 是同一片段下沿（后保险杠或该边上车尾起点）。同边间隙为 `i64`：`leader.lo_mm - follower_front_mm`；跨出现记录沿 follower 路线累计到该 `lo_mm`。禁止 `u32` 回绕。

每辆 Active 车辆通过 `for_each_admission_interval` 展开实际车身和零进度入口点：

- 实际车身片段仍由 `for_each_occupancy_interval` 生成，包括前保险杠所在边上的非空片段和车身仍覆盖的更早边。
- 正车长且 `progress_mm == 0` 时，另写入当前物理边的退化入口点 `[0, 0]`；此时该边没有非空主片段，车身可以仍在更早的 incoming branch，也可以在路线起点被截断。

一辆车可以向多个桶贡献占用记录，否则分叉共享茎上车尾不可见。入口点让其他 incoming branch 上的 follower 在后续共享边桶中看见已到达该边入口的车辆，并以 `lo_mm = 0` 计算后杠间隙；它不把路线外负坐标车尾恢复为道路占用。

`Parked` / `Completed` 不进入索引。

### 7.2 Build 与排序

每个成功 `step` 在运动循环前按已提交状态 T 完整重建；不跨生命周期命令增量修补。

1. 复用并清零 bucket counts。
2. 按稳定 `live_order` 对 Active 车辆计数占用记录。
3. Prefix sum 生成 bucket offsets。
4. 写入连续占用记录 buffer。
5. 每个 bucket 原地 unstable sort。

排序键为 `(hi_mm, lo_mm, update_sequence, vehicle.index)`。`update_sequence` 只做稳定 tie-break，不得把同边相同前缘的物理重叠合法化。安装不预留按边展开的峰值。首次重建把 bucket 表扩到边数。

占用记录上限为车辆容量 × (`MAX_VEHICLE_LENGTH_MM` / `MIN_LANE_EDGE_LENGTH_MM` + 1)。按当前 128,000 mm 最大车长和 100 mm 最短边，正进度车身含两端残段最多 1,281 条；零进度时实际车身最多 1,280 条，另加一个入口点，同样不超过 1,281 条。路线起点截断只会减少片段。该上限再与后缀下标 `u32` 可编码范围（不含哨兵 `u32::MAX`）取较小值，只作失败关闭天花板，不作为预留目标。

普通步进和切换重建、计数与写入两遍、测试扫描预言机均使用同一实际车身加入口点的记录集合。重建先按已提交状态计数全部记录数 `K`（包括入口点）：`K` 超过上限则失败关闭；否则 `try_reserve` 到 `K` 与已有高水位的较大者。分配失败失败关闭。车身跨边数上升允许一次增长；高水位内稳态 tick 不因占用索引新分配。占用区间遍历失败失败关闭，不得静默漏记。

### 7.3 Query 与复杂度

- 当前边：`partition_point` 定位 `hi_mm > follower_front` 的后缀，在该后缀的非 self 记录中取最小 `lo_mm`。间隙大于 `bumper_gap_horizon` 则本边不接纳。
- 后续出现记录：沿 **follower** 跟车前视内路线读取该桶非 self 记录中最小 `lo_mm`。按出现记录入口距离单调访问；入口等于跟车前视仍访问，大于则早停。接纳仅当后杠间隙不超过 `bumper_gap_horizon`。占用索引仍按全部 `Active` 重建。
- 实现按 `hi_mm` 排序后维护桶内后缀最小 `lo_mm`，以及车辆不同的次小 `lo_mm`；self 排除后查询仍 `O(1)`，避免密队列回到全对扫描。重叠占用不得只返回最小 `hi_mm`。
- 旁支前车按 §6.6 的关系查询，不增加占用记录。没有分流的边不增加查询。
- 前方距离用 follower 的 route occurrence 解释，不用 candidate 自己的路线。旁支前车的车尾按 §6.6 投影。
- 同一 candidate 映射多个 future occurrence 时取最小间隙（可负）。
- 构建：`O(B + K + Σ sort(K_bucket))`，`B` 为物理边桶数，`K` 为占用记录数（约为道路交通活动车辆数 × 车身跨边数）。
- 禁止每辆车扫描全体车辆和全局 `O(N_traffic_active^2)`。

占用索引不进入 public API、不允许 Adapter 缓存。测试可保留全扫描预言机，仅 `cfg(test)` 对拍，并按 `bumper_gap_horizon` 过滤，不进生产热路径。

### 7.4 道路准入候选索引

`spawn_vehicle`、`replace_completed_vehicle`、`leave_parking` 与跨修订重验证使用独立的
`SpawnOverlapIndex`，归属 `DerivedIndexes`。它按共享静态路网物理边 ordinal 保存有车身
或零进度前杠入口点的 Active 句柄；查询只访问候选覆盖的桶，再用已提交车辆的完整车身区间
验证。路线起点截断、非空区间和端点相接规则统一来自 `for_each_occupancy_interval`，
不使用未截断的同边保险杠捷径。查询不复制路线、不分配临时区间容器。

`for_each_admission_interval` 在实际车身之外登记零进度前杠的退化入口点 `[0, 0]`；
§7.1 的 tick 跟车索引复用同一展开，两个索引的生命周期与查询职责分别保留。
两个这样的点在同一物理边上不能重合，包括不同路线或不同 occurrence 的前杠。
这保留入口唯一性，防止两辆零进度车在下一拍同时进入同一非空区间；不把路线外
负坐标车尾重新当成道路占用。该约束同样属于重叠准入错误，恢复和切换复核也执行。

缓存首次查询才建立。成功生成、替换及离场增量登记，停车与移除在清除旧状态前
删除登记；保持完整物理 footprint 的停车路线重绑可保留登记。成功 tick、切换候选
整值改写或包含车辆状态的 tick 增量重放使缓存失效，下一次查询从活动车辆重建。
切换候选的构建与增量登记使用可失败预留；一轮批量重验证复用同一索引并排除自身。
生命周期增量在清除旧状态前注销、校验通过后登记；若该次查询已经冷重建到新状态，
不重复登记。仅路线或时钟变化不使索引失效，晋升时一并交换候选索引。失败操作
可以刷新缓存，但不能改变已提交状态、错误优先级或后续合法查询的结果。

多个物理 blocker 按几何选择：沿准入车身区间的遍历序（前杠所在边起）第一条出现
重叠的边；同边取对方重叠区间终点、起点最大者（离前杠最近）；区间完全相同时取
`live_order` 靠前者。选择只读已提交状态，与槽位分配、generation 和桶顺序无关，快照
恢复前后一致（快照 §6 恢复等价）；不为 opaque handle 增加公共排序 API。找到第一条
重叠边即结束查询，不再访问其余边。快照、摘要和共享静态路网不保存这个缓存。

设物理边数为 `E`、活动车辆数为 `A`、全部车身片段及入口点数为 `K`。冷重建为
`O(E + A + K)`，保留内存为外层边桶加各桶句柄容量的高水位。热查询成本由所访问桶
的候选数及其车身展开长度决定；重复边可以使同一句柄被访问多次。固定边集上的
密集热点仍可能随批量准入呈二次增长，不承诺任意负载线性。替换命令的 live 顺序
定位/更新与离场 follower 安全校验保留各自成本。跨修订每轮重验证的候选数受相关桶
约束；生命周期重放中的活动序、Waiting 聚合重建不属于本索引优化。

有限验证包括同边、跨边、重复边、路线起点、状态生命周期与失败重试，并与完整
扫描参考路径对拍。`kernel::spawn_overlap_tests::admission_scale_evidence` 提供
release 下千车、四千车、万车在 16/256 条边上的生成/恢复耗时、候选访问数和索引
保留字节；同机前后数据记录在对应 PR，不用跨机器耗时阈值充当 CI 检查。

## 8. Longitudinal constraints

Traffic Runtime 使用私有、tick-local 的纵向约束集合，分为：

- speed ceilings；
- spatial targets。

Spatial target 概念字段包括 source kind、distance ahead、target speed、desired clearance 和 hard clearance。各 subsystem 只从 snapshot 产生 candidate constraint，不直接修改 vehicle state。Reducer 选择最严格约束；稳定 tie-break 只用于 attribution，不使用任意 numeric priority 改变物理优先级。

Physical constraints 不可绕过；regulatory constraints 由后续 policy subsystem 产生。Road capacity、demand、route cost 和全局统计不进入 longitudinal controller。Signals、intersection 和 parking 后续产生 stop/reservation target，不把规则写入 IIDM。

不公开 constraint provider，也不允许 Adapter 任意注入 constraint。

#1272 把停止类 spatial target 冻结为**速度上界**归约（落地规则见
`traffic-runtime-integer-geometry.md` §5）：denied 信号/策略门、已判定的
Waiting/Conflict 停止、已知持续阻塞、横移保护、停车入口与有限路终，在制动
前视窗（§10.3）内以目标速度 `0` 参与「舒适可行域 → 紧急可行域 → 具名投影」
级联；紧急减速下界在共同候选形成时施加。「尚未申请」的资源本身不构成停止
目标；提前发现阻塞不等于提前申请或持有资源。求解器可行域（含本拍减速上界
与拍内停稳实际减速度定义域）与求根稳定性的行为要求由 integer-geometry 合同
规定，摆放预览共用同一求解函数。

#196 起，上述停止目标在最终整数提交上另受停车可行性保持约束
（`traffic-runtime-integer-geometry.md` §5.1）：拍初可停的车辆保持所在档位的
停车可行性，差带入口清除本拍有效余数，常规候选未通过提交判据时在不高于归约
速度上界（耗尽清零之前）的收紧候选中取最高可行速度，并保证持续目标在有限拍内
精确到位。保证由共同运动归约与数值提交层承担，与跟车安全速度、限速和其余停止
目标按同一归约组合；标量与列式路径、P2 预览、P5 重算与预览复用消费同一规则。
各来源只提供许可与停止目标，不另算速度。

Current Parking 复用本节 private spatial-target/safety ownership：ParkingStop 与 SignalStop/RouteEnd/SpeedLimit 从同一 snapshot 生成并按最严格 admissible motion 归约，spatial hard projection 先于 no-overlap projection。Parked vehicle 排除 lane occupancy；Arrived 但未 commit 的 Active vehicle 仍是 stationary leader。完整 event/order/performance 边界见 [`parking-system.md`][parking-system]。

#235 的 Accepted 设计
[`waiting-zone-conflict-right-of-way.md`][waiting-zone]
把 GateStop、WaitingZone capacity/storage 与 missing ConflictGrant 定义为新的
Runtime-owned spatial constraints。它们只能收紧 candidate motion；right-of-way
business priority 与 reducer attribution tie-break 完全分离，grant 不能覆盖
leader、safe-speed、minimum-gap、RouteEnd 或 final no-overlap。该设计还在 grant
前复用 route-local leader/hard-boundary query，证明车尾可清空全部 conflict
coverage，并针对 physical edge/progress 取得 committed + earlier-staged 可见的
downstream claim；出口存储不足或 claim 冲突是 normal no-grant。未落位 claim 不
伪装成可依赖其继续移动的 leader。同 edge 相邻 claims 必须按 progress 识别实际
follower，并复用本设计的 follower-owned minimum-gap tolerance；candidate 在前方时
不能错误使用 candidate profile 代替后方 existing owner。上述 #235 边界尚未
生产化，current longitudinal runtime 不因此改变。

### 8.1 Per-edge 道路限速

- `LaneEdge` 的 speed limit 是 immutable 基础道路事实；`effective_speed_ceiling = base_speed_limit`。
- 当前 edge 先令 IIDM free-flow target 为 `min(profile.desiredSpeed, effective_speed_ceiling)`；candidate speed 若仍会因离散 tick 越限，则先收紧 speed 并重新计算 ballistic motion，成功 step 后不得高于 committed current edge limit。
- route 注册时按 occurrence 预计算全部相邻降限速 transition；hot path 只遍历当前 occurrence 之后、comfortable braking horizon 内的 compact metadata，不查 external ID、不构造临时集合。
- 降限速边界是目标速度为该边限速的空间目标。拍初能以舒适减速度在边界前降到限速的车辆保持舒适可行，仅能以紧急减速度降到的保持紧急可行；越过边界的一拍，已提交速度不高于目标限速。判据、终速选取与余数处理见 `traffic-runtime-integer-geometry.md` §5.2。
- 所有 horizon 内的降限速边界都参与归约；更远但更陡的降速可以比最近边界更严格。升限速边界不提前加速，只有车辆以合规速度进入更高限速 edge 后，下一 tick 才恢复 IIDM 加速。
- 正常可行时允许同 tick 连续跨 edge。紧急减速度也不足以在边界前降到限速时，车辆在边界前只按紧急减速度制动，在实际越过边界的一拍把已提交速度收到不超过目标限速。
- `spawn_vehicle` 与原子替换的 initial speed 超过当前 edge base speed limit 时原子拒绝。
- 道路限速、SignalStop、ParkingStop、RouteEnd 与 leader/no-overlap 继续选择共同可行的更小 motion；限速不建立第二套车辆控制器，不能以 `desiredSpeed` 或最后一步 clamp 代替；Adapter 不做 clamp。

未来驾驶风格、边界后延迟合规、超车/换道和最高 20% 的短时超车授权不属于当前实现。未来必须由 Runtime-owned compliance/maneuver policy 单独设计，保持 base limit immutable，并优先用加载期归一化的 fixed-size preset/offset 复用同一 solver；不得引入每 tick PRNG、callback/trait object、external-ID lookup、完整 route 扫描或临时集合。

## 9. IDM comfort controller

舒适层采用带接近速度项的 IDM。文中其他处所说的 IIDM 舒适层即指本节。

### 9.1 变量

```text
v       follower current speed
v0      profile desired speed（已取当前边合法上限）
v_l     leader committed speed
delta_v v - v_l; positive means follower is faster
s       bumper gap
s0      profile min gap
T       profile time headway
a       profile max acceleration
b       profile comfortable deceleration
```

期望动态间距：

```text
s_star = s0 + max(0, v*T + v*delta_v/(2*sqrt(a*b)))
```

IDM 必须读取前车拍初已提交速度，不得省略 `v*delta_v/(2*sqrt(a*b))` 项；该项使
follower 按接近速度提前制动。处于停止目标耗尽的前车位移为零，已提交速度仍按耗尽
规则衰减，可能高于前车的实际运动；舒适层不作修正，由 §10.2 的砖墙包络保证安全。

### 9.2 舒适加速度

```text
speed_term = (v/v0)^4                     # v0 <= 0 时取 1
gap_term   = (s_star/s)^2                 # 无 leader 时取 0
a_idm      = clamp(a*(1 - speed_term - gap_term), -b, a)
v_comfort  = min(max(0, v + a_idm*dt), max(0, v0))
```

后杠间隙超出 `bumper_gap_horizon` 时本拍即无 leader。有 leader 且 `s <= 0`（接触或
重叠）时不做除法，舒适候选直接取零速，由紧急下界与几何投影处理。

不采用 IIDM 的自由路段与交互分支：分支含任意实数指数幂，运动内核要求标量与向量
后端逐位一致且禁止近似函数，向量指令没有满足该要求的幂运算。只含平方与开方的 IDM
在三个后端可以同式实现。

IDM evaluator 是 Traffic Runtime 私有纯计算单元：输入 profile 与 observation，输出 desired acceleration，不读取 wall clock、随机数或 world mutation。

## 10. Lookahead 与 safe-speed

### 10.1 Leader query horizon

每车每拍按静止前车最坏情况推导两个毫米窗。跟车前视是出现记录行走窗，不得缩短；后杠间隙窗决定本拍是否接纳 leader。

```text
dt = fixed_delta_time_ms / 1000
v_upper = v + a*dt
travel_upper = 0.5*(v + v_upper)*dt
hard_horizon = s0 + travel_upper + v_upper^2/(2*b_emergency) + 2 mm
comfort_horizon = s0 + v*T
minimum_gap_horizon = s0 + travel_upper + minimum_gap_tolerance
bumper_gap_horizon = max(hard_horizon, comfort_horizon, minimum_gap_horizon)
front_query_horizon = bumper_gap_horizon + max_vehicle_length
```

`hard_horizon` 含 `s0` 与 2 mm（覆盖 `minimum_gap_tolerance` 与 `carry_um`）：§10.2
以保留最小间隙处为停车界，前车必须在 follower 仍能以 emergency deceleration 停在该处
的距离内被接纳。`minimum_gap_horizon` 保证低速 follower 也能看到本 tick 内可能被侵入 minimum-gap floor 的车辆；专用 tolerance 覆盖 `s0` 边界附近的舍入。整数毫米合同下 `minimum_gap_tolerance` 取 1 mm。后杠间隙大于 `bumper_gap_horizon` 的车辆即使静止，follower 以 `travel_upper` 前进后仍不会低于 `s0`，本拍不接纳为 leader。

当前 `TrafficWorld` 每车每拍先在 SI 中求有限的 `bumper_gap_horizon`，再**向上取整**到毫米，并令 `front_query_horizon = bumper_gap_horizon + MAX_VEHICLE_LENGTH_MM`（溢出饱和，禁止缩短行走窗）。占用查询在跟车前视内行走；接纳以 `bumper_gap_horizon` 为准。占用索引仍按全部 `Active` 重建。ADR 0006 的搜索下界是 `minimum_gap_horizon`，不是跟车前视本身。

`+ MAX_VEHICLE_LENGTH_MM` 的行走窗余量恰好覆盖跨分支 overhang 候选（§6.1）按未裁剪投影语义进入视野所需的行走范围，可作未来 merge/conflict constraint 的讨论基础。

### 10.3 停止目标制动前视窗（#1272）

停止类空间目标的速度归约查询范围是**制动前视窗**，不是本拍位移上界：

```text
W = Δt·(v + u) + u² / b_c
```

`u` 取 raw proposal 与本拍已证速度上界中的较大者（保守）。该式约为舒适
全停距离的 2 倍；保守侧误差只增加窗内目标数，不改变行为。**查询窗在距离
比较前向上取整到整数毫米**，窗内距离排除用毫米值——毫米取整余量
（≤ 999 µm）覆盖 `carry_um` 与位移舍入；乘法余量不随速度缩小、不能覆盖
carry 的绝对上界。本拍位移上界（`MotionReach`）仍用于硬空间许可读取等
位置截断类裁剪，见 `traffic-runtime-phase-protocol.md` §3.1.1。门拓扑与
停止距离锚点在路线注册期预编译；逐目标判定 O(1)，窗内单调行走、窗外早停，
不逐车扫描全部目标或堆分配。已知持续阻塞事实的只读查询与缓存失效成本
计入 §16 性能验收。

### 10.2 Emergency safe-speed

令 `b_f` 为 follower 的 profile emergency deceleration，`u` 为待求 next speed，`v` 为
本拍开始时的已提交速度。

**整数停车界**（µm）按 §11.2 的同一间隙规则，在本拍开始时由已提交整数状态计算：

```text
raw_available_um = (g0_mm - min(g0_mm, min_gap_mm)) * 1000
s_a_um = max(0, raw_available_um - minimum_gap_tolerance_um - carry_um)
```

`g0_mm` 为拍初 route-aware 后杠间隙，`minimum_gap_tolerance_um = 1000`，`carry_um`
为 follower 拍初微米余数。扣除 tolerance：剩余正间隙不超过 1 mm 时 §11.2 把可用
间隙规范化为零；扣除 `carry_um`：余数已计入下一次整数位移。`s_a` 为 `s_a_um` 的 SI 值。

**砖墙包络**：safe-speed 把前车视为可在原地立即停住，不计入前车本拍行程或制动
距离。这与现行快照硬空间一致：`hard_room_mm` 只用拍初间隙，不加入 leader final
travel（§11.2、整数几何 ADR 0028）。前车行程的前向后传播实现之前不计入前车制动
距离；实现之后是否计入另经 G1。

停车不等式：

```text
0.5*(v + u)*dt + u^2/(2*b_f) <= s_a
```

整理：

```text
rhs = 2*b_f*s_a
B = b_f*dt
C = b_f*v*dt - rhs
```

当 `C <= 0` 时存在非负可行根。为避免直接使用 `(-B + sqrt(B^2 - 4*C))/2` 产生浮点消减，固定使用代数等价的稳定形式：

```text
discriminant = B^2 - 4*C
v_safe = (-2*C)/(B + sqrt(discriminant))
```

当 `C > 0` 时，next speed 为零仍不满足以梯形行程计的停车不等式，`v_safe = 0`。所有中间结果必须 finite；最终上界可以向安全方向 clamp，但不得因舍入得到比数学正根更大的速度。

Safe-speed 只产生上界：

```text
v_target = min(v_comfort_candidate, v_safe)
v_emergency_floor = max(0, v - b_f*dt)
v_candidate = max(v_target, v_emergency_floor)
```

无 leader 时不应用 leader safe-speed 上界。

**跟车可行**：本拍开始时 `v^2/(2*b_f) <= s_a`。跟车可行时 `v_safe >= v_emergency_floor`
（`v > b_f*dt` 时 floor 使停车不等式左侧恰为 `v^2/(2*b_f)`），下界不会把候选抬过安全
上界。落地顺序与量化（整数几何 §5 第 3、5、7 步）：

- `v_safe` 在共同候选形成时参与 `min`，之后的停止目标归约只收紧；SI 中按 §11.1 与
  整数几何 §5 确定一致的（速度、制动分支、行程）三元组，`v <= b_f*dt` 且候选为零时按
  拍内停稳取行程 `v^2/(2*b)`；
- 本拍开始时有 leader 且跟车可行的车辆走**跟车安全量化**：行程累加的微米增量与已
  提交速度都向零取整，替代 round-ties-to-even。量化只降低行程与速度，不改变 SI 三元组
  的制动分支；量化后速度为零时位移仍取 SI 三元组的行程，不重新解释为拍内停稳。

在紧急减速下界上，浮点积分可能在向零取整前就已高估行程。提交时用本拍整数行程和拍末整数速度再次核对
`traffic-runtime-integer-geometry.md` §5.1 的停车判据。行程加上按紧急减速度计算、向上取整的停车距离，须落在扣除有效余数的跟车停车界内。
常规候选越界时，与本拍的停止目标共同选取可行的终速和行程。只有真实停止目标可以触发到位。

前车不后退，下一拍的 `s_a` 不小于
本拍 `s_a` 减去本拍行程，跟车可行逐拍保持，与前车如何运动无关；整数位移不会使剩余
间隙落入 1 mm 归零区，§11.3 的几何投影不触发。单拍速度降幅不超过 `b_f*dt` 加向零
取整的 1 mm/s，由整数几何 §5 的 `ε_v` 覆盖。

[借道转弯设计][borrowed-lane-turns] §4.3 另规定了共用进口前的连续制动条件。最近前车的
停车界尚不可行时，如有该节适用的前车，仍按该节给出的可行停车界执行安全量化与整数
保持。该界只用于保持，不能充当新的前车或到位目标。

## 11. Ballistic integration 与 no-overlap

### 11.1 Ballistic candidate

Tick 内使用常加速度积分：

```text
v_candidate = max(0, v + acceleration*dt)
```

未在 tick 内停车：

```text
travel = 0.5*(v + v_candidate)*dt
```

若负加速度使车辆在 tick 中途停车：

```text
stop_time = v / -acceleration
travel = v*stop_time + 0.5*acceleration*stop_time^2
v_candidate = 0
```

不得产生负速度后再简单 clamp，也不采用 explicit/semi-implicit Euler 作为正本积分。
停车分支由**实际选中**的减速度决定（#1272：停稳分支实际减速度取档位值且
`A ∈ [v/Δt, b]`，未停稳分支由终速唯一反推）；停止目标归约产出的速度、制动
分支与位移是一致三元组，禁止用终态速度无条件重建梯形位移。

### 11.2 Final geometry constraint

对每个 follower/leader relation，先定义：

```text
g0 = max(0, normalized snapshot_bumper_gap)
g_floor = min(g0, follower.min_gap)
raw_available_gap = g0 - g_floor
available_gap = 0 if raw_available_gap <= minimum_gap_tolerance
                else raw_available_gap

follower_final_travel <= available_gap + leader_final_travel
final_gap = g0 + leader_final_travel - follower_final_travel
final_gap >= g_floor
```

`normalize_minimum_gap_slack` 把 minimum-gap 专用绝对阈值内的正 slack 规范化为零。因此：

- `g0 >= follower.min_gap` 时，最终至少保留 follower `min_gap`；
- `0 <= g0 < follower.min_gap` 时，最终至少保留 `g0`，不倒车、不瞬移；
- `follower.min_gap == 0` 时退化为原有 no-overlap 约束；
- 该约束在每个有 leader 的 tick 生效，不能等双方完全静止后再应用。

求解目标是在不超过各 vehicle candidate travel 的前提下，得到最大的可行 final travel。Spatial hard projection（Signal/Parking/SpeedLimit/RouteEnd）先确定 leader final travel，再从前向后传播 follower minimum-gap cap。

ADR 0028 的 `hard_room_mm` **不**实现本节 `leader_final_travel`：
它与现行 `advance_active_vehicle` 同构，只用 T 时刻 occupancy 快照的 `min_gap` 后空隙。
current `TrafficWorld` 也尚未做前向后传播；整数毫米任务不在本轴弥补该差距，也不取代
本节作为跟车投影的设计目标。

Leader graph 中每个 vehicle 至多指向一个 leader：

- 无环链从最前方 vehicle 向后传播。
- 多个 follower 读取同一 leader final travel。
- Cycle 选择 `(candidate_travel, update_sequence)` 最小的 vehicle 为 anchor，沿反向 follower 链传播一次，再验证 closing constraint。
- 非负 `available_gap` 下该过程给出确定性最大可行解，目标复杂度 `O(V)`；禁止迭代到收敛或 `O(V^2)`。

### 11.3 Emergency 包络与几何投影

Emergency braking 在本 tick 可达到的最小 ballistic travel 固定为：

```text
if v <= b_emergency*dt:
  emergency_min_travel = v^2/(2*b_emergency)
else:
  emergency_min_travel = v*dt - 0.5*b_emergency*dt^2
```

对 follower/leader relation：

```text
g0 = max(0, snapshot_bumper_gap)
preserved_gap = min(g0, follower.min_gap)
raw_available_gap = g0 - preserved_gap
available_gap = 0 if raw_available_gap <= minimum_gap_tolerance
                else raw_available_gap
geometry_cap = max(0, available_gap + leader_final_travel)
final_travel = min(candidate_travel, geometry_cap)
```

- Geometry cap 仍不小于 emergency minimum travel 时，属于普通 emergency clamp。
- Geometry cap 更小时，final travel clamp 到 cap，final speed 相应降低、必要时归零，允许 effective applied acceleration 超过 profile emergency deceleration。
- 本拍开始时跟车可行（§10.2）不会触发几何投影。几何投影只在本拍开始时跟车不可行
  时生效，原因须归入新前车进入视野（cut-in、合流、换道，或在前方插入车辆）或合同允许
  的既有异常初态；不得用于掩盖 follower 在可行阶段制动不足。

当 `final_travel < candidate_travel` 时，final speed 使用唯一映射：

```text
speed_from_travel = max(0, 2*final_travel/dt - current_speed)
final_speed = min(candidate_speed, speed_from_travel)
```

如果 final travel 小于常加速度减速到零所需距离，`final_speed = 0`；该结果是几何修正，而不是高精度车辆动力学。没有 geometry clamp 时直接保留 candidate speed。

## 12. 领域数值策略、finite 与错误语义

- 已提交占用、边界和间隙用整数毫米比较，不使用米制哨兵，也不得由通用近似比较 helper 代理。
- Vehicle Profile length 的输入下限独立于占用间隙。
- 已提交速度是 `u32` mm/s；IIDM 瞬时 SI 不算已提交正本，不得回写。
- 相对误差和 ULP 不进入 production predicate。
- 合法 finite 输入若导致中间计算非有限，返回结构化 longitudinal runtime error，step 原子失败。
- Safety projection、正常 emergency braking 和拥堵停车不是 validation error。

## 13. 观察边界

纵向管线不发布逐车事件：常规减速、紧急制动、跟车几何投影、限速投影、停车和恢复都由已提交
车辆状态观察。已实现的转移事件经 `TrafficWorld::latest_transition_events()` 读取，只随成功
原子提交返回，车辆间按稳定 update order。

## 14. Public/private API 边界

Public：

- `VehicleProfileOrdinal` 与世界绑定的车型只读视图。
- `VehicleState` / `VehicleSpawnInput`。
- 结构化 spawn / overlap / 纵向错误。
- 固定步进 `TrafficWorld::step` / `StepOutcome`。

Private：

- OccupancyIndex / OccupancyRecord。
- 前车观察。
- 纵向约束集合。
- IIDM evaluator、safe-speed solver 和 projection graph。
- Scratch/candidate buffers。

不公开 controller trait、callback、registry 或 arbitrary Adapter injection。第二个内置模型优先使用内部 enum/static dispatch；真正的第三方/跨语言扩展需要新 ADR。

## 15. Determinism 与测试

确定性范围沿用 ADR 0003。测试至少覆盖：

- 相同 world/input 序列逐 tick 状态与事件一致。
- Same-edge、cross-edge、branch、merge-after-shared-edge、repeated edge 和 self exclusion。
- §6.6 旁支前车：前车慢行、停住和正常通过时车身不重叠；两条分支由多段边组成；让开位置等值不再
  跟车、少 1 mm 仍跟车；车尾跨越分流点和下一处分流前后投影不后退。与全扫描结果一致，不同 worker 数、
  标量与列式路径、快照恢复前后结果相同。
- §6.6 让开位置：没有内部边的直达机动；共用最后一条内部边后分到不同出口；路口外连续分流，车尾已过
  第二处分流而两车仍未错开；路口内分开后又靠近；重新共边；中心距始终小于判定间距的并行出口车道；
  三条分支；前车先走同一段边、再驶入不同分支时，各自使用自己的让开位置；后车沿弯道外侧驶到分叉点，
  最近点恰在分叉点或略早于它。
- §6.6 搜索终止：两条分支各自驶入一条自环边，两环始终近于判定间距时编译失败，诊断指出分流点和两条
  分支；两环相距更远时编译成功；分开之后才成环的普通环路不受影响；预算用尽时给出另一种诊断。
- §6.6 路线前缀：车尾在让开位置之前时，直接放入的路线缺少共用边、来路或中间任一条已驶过的边即拒绝；让开
  之后可以裁去。
- §6.6 停车路线重绑：只换已驶过的中间边、改变本车或另一车的让开位置、改变投影提前量时都拒绝，并且路线、
  停车绑定和预约都不变。原路线已让开，而新路线的后段再次靠近旁支、使车尾又处于让开位置之前时，同样拒绝。
  新旧路线都已让开，或分叉在关系涉及的路段之后时成功。
- §6.6 解除后不恢复：两车都有后续分流，后车因前车已经让开而超过它，先后交换后仍互不作为前车，单拍降幅
  不超过紧急减速度允许的范围。交换发生在后车驶入下一处分流之前。
- §6.6 关系的范围：两条入口边各自分流、分支又交叉汇入相邻两条边时，来自不同入口的两车没有旁支关系，
  并排驶入后都能继续前进；来自同一入口的两车只有一种次序。生成次序和枚举次序颠倒后结果相同。
- §6.6 重新汇合：两条分支经不同里程重新汇合，里程差分别小于和大于车长，汇合处分别在两个让开位置之前和
  之后；另有第三条分支与两者都未让开。任意驶入次序下，车辆都能走完，投影间隙不为负。
- §6.6 修订切换：只调高可达边的车宽上限，使原已让开的两车或三车重新成为前后车。投影间隙为负时拒绝；间隙为
  正、第一拍可行但后车无法刹停时也拒绝。拒绝后旧世界不变，车辆驶离后切换成功。
- §6.6 通行：四个入口各有直行和右转，右转依次汇入下一组的出口，八辆车的间隙都为正但小于最小间距。汇入
  编制冲突区时，车辆依次驶入后都能走完。没有编制时允许互相等待，车身不重叠；去掉一辆后其余能走完。
- §6.6 任一车让开即解除：长车从已经让开的短车旁边驶过，车头超过短车后，短车不因它停下。
- §6.6 并列：两侧旁支前车的投影位置相同时，颠倒枚举次序、全扫描、缓存复用和新生成预览结论相同。
- Same progress/overlap rejection、min-gap-only 输入合法状态与 pre-existing sub-min-gap 非恶化。
- Active/Parked/Completed occupancy。
- IDM 舒适加速度的 `[-b, a]` 夹取、`delta_v` 项和 desired speed 上下边界。
- Safe-speed discriminant、emergency floor 和 projection threshold。
- §10.2 跟车可行：静止、匀速、制动与耗尽中的前车下，起始可行的 follower 逐拍保持
  可行、停在保留最小间隙处，单拍降幅不超过 `b_e·Δt + ε_v`，不触发几何投影；整数
  性质测试覆盖 `carry_um` 累积、1 mm 归零边界、mm/s 向零取整与最小合法减速度；起始
  不可行（如 cut-in）时投影生效并归因；IIDM 的 `delta_v` 项与 `hard_horizon` 的 `s0`
  项各有反例覆盖。
- 当前 edge ceiling、60→40 advance braking、40→60 不提前加速、连续多个降限、repeated edge、hard projection attribution 与 over-limit spawn 原子失败；接近降限速边界时逐拍保持所在制动档位，单拍降幅不超过该档减速上界，越过边界时不高于目标限速，标量与列式结果一致。
- 停止目标级联三域、实际加速度选择与三元组一致（含 raw 提案低于紧急下界而
  安全域非空、拍内停稳实际减速度越界两类反例）；制动前视窗毫米外取整；六源
  各自与混合目标；空闲绿灯入口无已知阻塞不出现非预期制动、入口在进窗前已
  持续阻塞时必须提前制动；耗尽决策表与正常停车 `v_n − v_{n+1} ≤ b_e·Δt + ε_v`。
- Ballistic 中途停车。
- Acyclic platoon、same-tick hard-stop 的三车以上 front-to-back 传播、multiple followers、repeated edge 和 explicit cycle anchor。
- `min_gap == 0` 的 no-overlap 退化行为，以及可行 snapshot 的 `final_gap >= min_gap` / 异常 snapshot 的 `final_gap >= g0` property。
- Spawn/despawn、stale handle 和失败原子性。
- route transition/completion 的状态一致性。
- 所有状态 finite、speed 非负、normal-mode no-overlap。

大文本 golden snapshot 不作为主要确定性证据。

## 16. 性能验收

### 16.1 分级

- 一万：每 tick 高精度 Vehicle Following，验收规模。
- 十万：复杂度和扩展性观察，不设置跨机器绝对时间门槛。
- 一百万：城市级容量探索，不承诺当前单线程实时。
- 一百万+：由 #72 设计 partition、parallel、multi-rate 和 mesoscopic/aggregate 模型。

### 16.2 一万协议

- 一万辆道路交通活动车辆，连续 60 个 16 ms fixed ticks。
- 场景：free-flow、dense platoon、stop-and-go；projection-heavy 单独报告。
- 指定 reference desktop 常规场景目标 median `<= 1 ms/tick`。
- 硬上限 median `<= 4 ms/tick`，即 60 ticks `<= 240 ms`。
- Benchmark 排除 world/schema 构建和样本重置，固定输入并消费状态/事件。
- 记录 CPU、OS、rustc、release profile 和电源模式。
- CI 运行一万功能 smoke 与 benchmark compile，不使用共享 CI wall-clock assertion。
- 基线建立后，同机受控三轮 median 回退超过 20% 必须分析，超过 30% 默认阻断，除非记录显式例外。

### 16.3 Scaling constraints

- 禁止 external ID hot-path lookup/clone/sort。
- 禁止 per-vehicle heap object 和 dynamic controller dispatch。
- Scratch buffers 必须复用，event 分配只与实际离散事件量相关。
- speed-limit transition metadata 按 route 共享；无 transition 时 fast reject，steady tick 不做 per-vehicle heap allocation。
- 一万到十万不得呈现 `O(V^2)` 趋势。

[timed-clearance]: borrowed-turn-timed-clearance.md#grant
[diverging-branch-format]: portable-canonical-artifact.md#diverging-branch-format
[adr-0019]: ../adr/0019-waiting-zone-conflict-right-of-way-authority.md
[placement]: traffic-runtime-vehicle-placement.md
[lane-change-contract]: lane-change-minimal-contract.md
[artifact]: portable-canonical-artifact.md#61-独立的参与者配置集-lfps-1
[geometry-format]: portable-canonical-artifact.md#vehicle-profile-geometry-format
[handoff]: cross-section-stationing-and-lateral-geometry.md#41-从换道意图到一次路线交接
[parking-system]: parking-system.md
[waiting-zone]: waiting-zone-conflict-right-of-way.md
[issue-1904]: https://github.com/illusion-tech/laneflow/issues/1904
[adr-0036]: ../adr/0036-participant-profile-set-and-road-design-vehicle.md
[participant-profile-set]: participant-profile-set.md
[borrowed-lane-turns]: borrowed-lane-turns.md
