+++
schema_version = 1
id = "design-adapter-api"
kind = "design"
status = "accepted"
revised_date = "2026-12-31"
summary = "定义引擎适配器与运行时、空间层的接口边界。"
scope = "交通运行时（Traffic Runtime）、Spatial 与引擎适配器（Engine Adapter）之间的只读位姿与生命周期契约；具体 Bevy 0.20 specialization 见 bevy-reference-adapter.md"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/301", "https://github.com/illusion-tech/laneflow/issues/1904"]
related = ["adr-0001", "adr-0012", "adr-0013", "adr-0015", "adr-0016", "adr-0020", "adr-0024", "adr-0025", "adr-0036", "architecture", "design-bevy-reference-adapter", "design-committed-pose-extraction", "design-example-scenarios", "design-junction-observation-and-validation", "design-parking-system", "design-participant-profile-set", "design-spatial-geometry", "design-traffic-runtime-shared-consumption", "reference-glossary"]
+++

# 适配器应用程序接口（API）

<a id="applicability"></a>
## 适用边界与依据

现行运行时与空间层分别为 `TrafficWorld` 和 `SpatialSession`。

按 [#1904][issue-1904] 与 [ADR 0036][adr-0036]，宿主在安装世界时分别提供共享路网修订与受检参与者配置集。
静态选路查询可按参与者类别和车体尺寸过滤。适配器缓存车型序号或派生数据时，使用前须核对路网修订、
策略选择与配置集标识。见[参与者配置集与设计车辆][participant-profile-set] §5.1、§5.2 和 §5.6。

停车生命周期通过有类型的适配器入口表达，具体合同见正文；修订依据见 #541。

关联文档：

- [`committed-pose-extraction.md`][committed-pose-extraction]：#681 来源缓冲、
  成功批次交换与按需提取的已接受设计，已由 #711、#712、#713 分别实施；全量与选择两种入口见 §6。

- [`junction-observation-and-validation.md`][junction-observation]：#285
  领域观测与跨层验证；Accepted。阶段一新增两个只读补充入口：Runtime
  `TrafficWorld::route_gate`（精确机动门定位）与 Bevy
  `LaneFlowSession::junction_observation`（复杂路口领域观测借用视图），不改变
  本文已接受的现行入口。
- `../architecture.md`
- `../adr/0001-project-scope.md`
- `../adr/0012-core-numeric-authority-and-presentation-precision.md`
- `../adr/0013-engine-neutral-spatial-geometry-and-length-authority.md`
- `../adr/0015-bounded-f32-canonical-spatial-frames.md`
- `../adr/0016-scenario-population-and-recycle-lifecycle-authority.md`
- `../adr/0020-compiler-owned-static-network-and-static-image.md`
- `../adr/0024-compiler-post-emission-check-and-minimal-publication-closure.md`
- `../adr/0025-checked-canonical-network-and-shared-static-network.md`
- `../reference/glossary.md`
- `spatial-geometry.md`
- `bevy-reference-adapter.md`
- `example-scenarios.md`
- `traffic-runtime-shared-consumption.md`
- `parking-system.md`

## 1. 目标与术语

适配器应用程序接口（API）让宿主引擎驱动 LaneFlow 的固定步长推进（fixed tick）、同步车辆生命周期，并把交通运行时已提交的交通状态转为宿主表现。它不复制交通运行时的交通规则，也不把引擎专用类型泄漏到 Runtime、Data 或 Spatial。

本文中的“宿主”指接入 LaneFlow 的 Bevy、Unity、Unreal、Godot 或 Web 运行环境；“位姿（pose）”指位置和朝向基向量；“批量（batch）”指按稳定顺序一次处理多辆车。组件名 Runtime、Data、Spatial、Adapter 和 Presentation 分别表示交通运行时、数据层、空间层、适配层和表现层。

可运行世界是 `laneflow-runtime::TrafficWorld`。

> **实现状态**：当前 Runtime/Spatial/Bevy 路径中，显式 parked vehicle 继续使用
> ParkingSpace pose；virtual
> parked vehicle 仍是 live Runtime identity，但不进入 committed pose source 集合。
> Bevy Session 已提供完整 typed parking lifecycle，只有 typed despawn-and-unbind 清除映射。

## 2. 最终裁决职责

“最终裁决职责（authority）”表示某项状态由哪一层定义并最终裁决。

| 关注点                               | 归属层                | 适配器职责                                        |
| ------------------------------------ | --------------------- | ------------------------------------------------- |
| 固定步长、车辆、路线、信号和停车状态 | Traffic Runtime       | 调度 `TrafficWorld::step`，读取已提交 pose / 信号 |
| 中心线、弧长和位姿采样               | Spatial               | 绑定同一共享路网修订，消费 pose 批次              |
| 交通与空间制品的解析                 | 编译器 / 共享静态路网 | 提供已构建的 `Arc<SharedNetworkRevision>`         |
| 实体、预制体、变换、动画和细节层次   | Adapter/Presentation  | 作为唯一的宿主表现事实来源                        |

适配器不得把宿主变换（Transform）反写为 Runtime 进度，也不得用引擎样条曲线长度覆盖共享静态路网 / Spatial 的长度绑定。

任意位置换道期间，适配器从同一提交拍读取车体参考点、三轴、路线出现和交接阶段。
前杠地面锚点与后轴姿态使用同一修订、规范坐标框架与所属路面。宿主在此基础上可计算
轮胎接触、悬架和最终车轮变换。开关车轮表现时，交通提交、预约与事件须逐拍一致。
Bevy 的 `LaneFlowRoadSurface` 绑定共享路网修订、规范框架和完整开放的走廊。宿主按走廊局部毫米站位读取参考线位置、水平切向、车道与设施带两侧的偏移，并可在命名区间内取得接缝位置。有显式车道间隔时，标线和附着实体的接缝位置取两条标称路幅内缘的中点，保留半毫米。路面曲线与横向宽度均来自同一修订，车道图的独立切边不改变显示宽度。宿主用有限护栏的锚点、水平切向、段长、半径和高度生成实体，用路缘两端的宽高生成沿弯道的实体。修订切换后从当前根重新绑定。[车体参考姿态][traffic-reference-pose]

[traffic-reference-pose]: cross-section-stationing-and-lateral-geometry.md#traffic-reference-pose

宿主 asset pipeline 为发布加载认证 LFCP v2 / manifest，或为本地编辑提供已提交道路
状态；`laneflow-format` 与 `laneflow-static-network` 产生完整
`Arc<SharedNetworkRevision>`。Runtime 安装完整修订。`SpatialSession::bind` 只接受该
根 `Arc`，**不**从 Runtime 发布的 snapshot/facade 借用，也不得依赖 `laneflow-runtime`。
同时持有 world 与 session 的 Adapter 必须 `Arc::ptr_eq`（或证明两者来自同一保留的根对象
`Arc`）。不存在独立的 Traffic 或 Spatial component 安装入口。Adapter 不解析 compiler IR
或 LFCA table，不重建 Traffic/Spatial binding，也不读取共享数组中的静态规则来自行裁决
行为或单独替换 component。pose 使用与 Runtime 无关的 `PoseRecordId`，见
`traffic-runtime-shared-consumption.md`。

## 3. 生命周期顺序

current 路径：

```text
读取引擎资源
  -> 加载认证 LFCP v2 / 已提交道路状态，构建 Arc<SharedNetworkRevision>
  -> 从独立的 LFPS 载入 Arc<CheckedParticipantProfileSet>
-> TrafficWorld::install(同一根 Arc、受检配置集和显式策略选择)
  -> SpatialSession::bind(同一根 Arc)；配对 Arc::ptr_eq
  -> 建立 PoseRecordId 与宿主实体的绑定
  -> 在 LaneFlowFixedSet::Lifecycle 经 world_mut 提交生命周期命令
  -> TrafficWorld::step
  -> LaneFlowSession::extract_committed_pose_batch（受控封闭提取，§9）
  -> 提交宿主生命周期、变换和表现结果
```

Bevy Reference Adapter 把上述 world 与可选 Spatial 收进唯一活动的 `LaneFlowSession`。
`LaneFlowSession::new` 在提供 Spatial 时强制 `Arc::ptr_eq`，失败为 `RevisionMismatch`。
宿主可在每个固定拍的生命周期阶段调用 `LaneFlowSession::set_next_route_handoffs`，
用按拍初状态生成的一批横移申请替换本 Session 待用的输入。下一次实际步进尝试消费整批，
包括失败的尝试。零步进帧保留输入；同帧追赶的后续固定拍各自重新供给。
同修订恢复或跨修订接管成功即丢弃旧世界尚待使用的输入。交通运行时裁决申请并提交运动。

生命周期命令经 `LaneFlowSession::world_mut()` 调用 `TrafficWorld` 的
`register_route` / `spawn_vehicle` / `remove_route`，并通过 Session typed wrapper 调用
`reserve_parking` / `cancel_parking` / `park_vehicle` / `leave_parking` /
`rebind_parking_route` / `spawn_parked_vehicle`。原子替换只走 typed
`laneflow_bevy::replace_completed_vehicle`；真正移除已绑定车辆只走 typed
`despawn_vehicle`/despawn-and-unbind 入口。两者都不得经 raw `world_mut()` 绕过宿主映射
事务，以免 Runtime 成功后留下 stale 映射。只读观察走 `world()`。

适配器只能从已提交状态生成表现结果。推进、Spatial 提取或宿主转换任一步失败时，都不能留下只完成一部分的车辆映射或变换批次。

## 4. 位姿输入与输出

Adapter 从 `TrafficWorld::committed_pose_sources()` 读取稳定顺序的
`(VehicleHandle, PoseSource)`，选取路径则按输入句柄查询。两条路径都为实际进入
本批的车辆分配连续、不透明的 `PoseRecordId`（`u32`），并保留对应的句柄序列。
Adapter 将批内身份和 Runtime 返回的来源直接传给 Spatial 的
`PoseInput::from_source`。Bevy 宿主通过选择句柄指定车辆，来源由 Session 从当前
世界读取，宿主自建的 `PoseInput` 不能代替该读取。根配对与整批提交均在 Session 内完成（§9）。
活动横移有同拍的稀疏车体观测。全量或按需选择同一辆车，均用该观测生成前杠位置和车体朝向，
并使用本批的记录序号关联后轴姿态。前杠刚换边或车尾刚离开源侧时仍沿已提交轨迹表现。
跨包类型及其与横移同拍观测的边界见[位姿来源的归属][pose-source]。

```text
PoseInput {
  record: PoseRecordId
  source: Lane { edge: LaneEdgeOrdinal, progress }
        | Parking { space: ParkingSpaceOrdinal }
}
```

- 行驶中或停止中的车道车辆使用 `Lane`；显式泊位中的已停放车辆使用 `Parking`。位置归属判别由 source enum 表达，不增加可互相矛盾的 status 字段。
- lane 进度与共享静态路网边长同域；parking 用共享静态路网停车位序号。
- 已完成或已移除车辆不出现在 `committed_pose_sources`，由调用方决定是否清理宿主实体。
- 输入和输出顺序必须稳定，不能依赖引擎实体组件系统（ECS）或散列表的遍历顺序。
- 一批必须同一 canonical frame；批次头带共享路网修订 `NetworkRevisionId`、
  `CanonicalFrameOrdinal` 与 `FramePlacementToken`，混 frame 整批失败。

#540 合同增加一种“live 但不可表现”的已提交状态，而不是给 `PoseInput` 增加
`ParkingFacility` 分支：

- 成功 virtual park 后，Runtime binding/status 已提交，车辆从
  `committed_pose_sources` 缺席；Adapter 此时才隐藏或回收宿主实体。
- virtual park 失败时仍保留原 lane pose 和实体；virtual leave 失败时继续隐藏。
- 成功 leave 后，Runtime 同一提交建立 Active/lane authority；Adapter 只在新的 committed
  Lane source 可见后重建/显示实体。
- “本批无 pose”本身不能判定 despawn、Completed 或 virtual Parked。Adapter 必须消费
  Runtime typed status/binding 或 committed lifecycle observation；可见性不能反向裁决
  parking authority。
- 成功 typed `despawn_vehicle` 才表示真正移除。Adapter 必须在同一组合事务中清除
  Runtime handle ↔ 宿主 Entity/池槽映射；对象当前可见、因 virtual Parked 隐藏或已经
  回收到表现池，都只能改变清理动作，不能改变 removal 语义。

Spatial 提供 LaneFlow 自有的有界 `f32` canonical 位姿。生产输出为：

```text
CanonicalPoseBatch {
  network_revision: Option<NetworkRevisionId>
  canonical_frame: Option<CanonicalFrameOrdinal>
  placement_token: FramePlacementToken
  records: Vec<CanonicalPoseRecord>
}

CanonicalPoseRecord { record: PoseRecordId, pose: CanonicalPoseF32 }
```

`canonical_frame` 和 `placement_token` 只在 batch header 保存一次，不逐车辆重复。批次内位置每轴位于 `±16_384 m`；点、切向量和上方向都不暴露宿主或第三方类型。LaneFlow 不维护默认 canonical `f64` 位姿作为第二套运行时正本。

适配器拥有 frame 到宿主场景的放置和生命周期映射，可以在宿主末端使用 double world placement、tile 或相机相对原点，但不得把转换后的宿主位置反写到 Spatial / Runtime。`FramePlacementToken(u64)` 是调用方颁发、只比较相等性的 opaque token；Spatial 原样回显，Adapter 在提交 Transform 前必须复核 token 仍是当前值。同一 frame 重新放置、切 tile 或 rebase 时必须换 token，因此旧批次不能在 placement 切换后提交。token 不包含世界坐标、origin value 或宿主 Transform。

## 5. 宿主转换

适配器必须显式完成：

- 从 LaneFlow 标准的右手、Y 轴向上坐标系映射到宿主的手性、上方向和前方向约定；
- 从 LaneFlow 的切向量和上方向向量构造宿主旋转与变换；
- canonical frame 的宿主放置、分块或相机相对定位；
- 引擎标量类型与数值范围检查；
- 实体生命周期、插值、细节层次（LOD）和调试绘制。

Bevy/glam、Unity `Vector3`、Unreal `FVector`、Godot `Vector3` 以及 JavaScript/Web 向量类型只能出现在对应适配器的末端。LaneFlow 不承诺宿主 `Transform` 的二进制接口（ABI）或序列化布局。

## 6. 批量处理与错误语义

Bevy 提供全量 `extract_committed_pose_batch(token, output)` 与选择
`extract_selected_committed_pose_batch(context, selected, token, output)` 两个封闭入口。
后者接收 `LaneFlowConsumptionContext` 和有序 `&[VehicleHandle]`，读取当前已提交来源，
不接受外部缓存的来源或几何。其固定首错顺序为上下文、Spatial 存在、根配对、整表
查重、顺序来源查询、Spatial 采样。重复报告首次/重复位置；失效来源报告位置、句柄
与原始 Runtime 错误。重复优先于任意 stale/unknown，合法无来源项才可省略。
输出按过滤后的选择顺序排列，记录编号从零连续。空选择提交带当前修订、新 token、
无 frame 的空批；失败保留完整旧输出与上下文。全量路径不先构造选择列表，不承担
查重开销；两者共用生产采样与提交逻辑。完整合同见
[已提交位姿缓冲与按需提取][committed-pose-extraction]。

- `SpatialSession::extract_pose_batch(&mut self, placement_token, inputs, output)`
  接收调用方拥有的 input slice 与可复用 `CanonicalPoseBatch`。session 内部保留
  scratch，成功时写入 `output`。
- 混用多个 canonical frame 在提交 `output` 前失败（`BatchFrameMismatch` 带
  `expected_frame` / `actual_frame`）；任一无效 edge、space、progress、朝向基或
  canonical 范围记录都会使整个批次失败，并报告稳定输入序号、`PoseRecordId` 和
  结构化 source。
- 全部 records 先写 scratch；只有全部成功后才写入 `output` 并更新 placement
  token。失败时旧 `output` 的 frame、token 和 records 逐项不变，scratch 清空但保留容量。
- 调用方可跨 tick 复用 `output` 与 session scratch；稳定容量下不要求每批新分配。
- canonical frame 与宿主坐标之间的转换不得修改 `TrafficWorld`、`SpatialSession` 或共享路网修订。
- 单记录查询可以用于调试，但不能作为当前道路机动车执行域一万或十万车辆运行单元的
  默认同步路径。

## 7. v0.7 Bevy specialization

#121 已在 `bevy-reference-adapter.md` 冻结 v0.7 的 Bevy 0.19 支持线、最小 modular dependency graph、专用 fixed schedule、单活动 Session、frame-root/child Transform、placement token 复核、两阶段原子批量提交、可选 Gizmos、最小 native example。#301 之后该 Session 持有 `TrafficWorld` 与可选 `SpatialSession`。可选 Gizmos 不是现行交付；#172 历史实现见 git，[#473][issue-473] 已关闭。

该 specialization 不改变本文的跨引擎最终裁决职责、`f32` canonical 精度边界、稳定批量顺序、失败原子性和宿主类型隔离。v0.7 仍不冻结 presentation interpolation、LOD/pooling、glTF/prefab/scene asset API、WASM、外语绑定的二进制接口、C 外部函数接口（FFI）或第二个 Engine Adapter。

现行入口是 `TrafficWorld` 与 `LaneFlowSession`。

## 8. 生命周期命令、原子替换与原子移除

#475 冻结 `TrafficWorld::replace_completed_vehicle` 与 Bevy typed replace-and-rebind。
#540 修订 ADR 0016：保留真正移除用的原子 `despawn_vehicle`，并要求 Adapter 提供 typed
despawn-and-unbind。它不得被拼成 replacement 的“先删后建”。

```rust
TrafficWorld::replace_completed_vehicle(
    old: VehicleHandle,
    input: VehicleSpawnInput,
) -> Result<VehicleReplaceRecord, ReplaceError>

replace_completed_vehicle(
    world: &mut bevy_ecs::world::World,
    old: VehicleHandle,
    input: VehicleSpawnInput,
) -> Result<LaneFlowVehicleReplaceOutcome, LaneFlowAdapterError>

TrafficWorld::despawn_vehicle(
    vehicle: VehicleHandle,
) -> Result<VehicleDespawnRecord, ParkingError>

despawn_vehicle(
    world: &mut bevy_ecs::world::World,
    vehicle: VehicleHandle,
) -> Result<LaneFlowVehicleDespawnRecord, LaneFlowAdapterError>
```

- 预检失败则已提交世界不变；成功则一次提交旧结束与新开始。
- `ReplaceError::Blocked` 仅入口占用/重叠，可重试；Adapter 此时映射与 Transform 不变。
- `ReplaceError::StopConstraintUnsatisfiable`、`UnsafeLeader`、`UnsafeFollower` 是当前暂时不能接纳的运动安全结果，同样可重试。旧车、Entity 映射和 Transform 都保持不变，不写入 `last_error`。宿主决定何时用同一输入再试；Adapter 不维护隐藏队列。
- `ReplaceError::DownstreamSpeedUnsatisfiable`、`ConflictDownstreamClearance`、`BranchOriginMissing`、`InvalidDepartureState`、`InitialSpeedExceedsDepartureBound` 和 `EntranceBody` 不是可重试结果。Adapter 把它们记入 `last_error` 并返回 `LaneFlowAdapterError::VehicleReplace`。世界和 Entity 映射保持不变。
- 其余 `ReplaceError` 仍是致命错误，写入 `last_error`，本次替换不改变世界或映射。
- 已绑定：成功则同一 Entity 轮换到新句柄。未绑定保持未绑定。
- 到达路线终点写成 `Completed`，保留句柄与容量，不进 pose、不占车道。
- Runtime despawn 对每个 live `VehicleStatus`（`Active | Parked | Completed`）都是真正
  移除，并按合法状态矩阵原子释放可选 `Reserved | Occupied` parking binding；parking
  release 由 typed record 回显，不能在 handle stale 后反查拼装。
- Adapter despawn 先预检映射/清理容量，再提交 Runtime removal，并以不可失败路径恰好
  一次清除映射和销毁/回收宿主对象；预检或 Runtime 失败时两侧均不变。
- virtual Parked 无 pose 不是 despawn；只有 typed removal outcome 可以触发上述映射清理。

当前 parking typed mapping 保留完整 caller-selected payload：reserve 回显 bound
route/entry occurrence/virtual entry selector，leave 回显恢复 route/exit occurrence/virtual
exit selector，rebind 回显 old/new route 与 current/entry occurrence/selector。Adapter 不从
facility、LaneEdge 或无 pose 状态反推被省略的 route/anchor，也不把不同 payload 的调用
合并成 `NoChange`。

当前 Bevy 生命周期边界是 `LaneFlowFixedSet::Lifecycle`。原子替换只走 typed
`replace_completed_vehicle`，已绑定车辆移除只走 typed `despawn_vehicle`。Adapter 不复制
跟车、信号或停车规则。

Population 的 seed、portal/lane 抽样、pending/retry queue 仍是 engine-neutral caller-owned authority，不进入 Adapter 或 Bevy ECS；初始人口在 Session 创建前完成。

## 9. 修订绑定生命周期与维护暂停式切换（#534）

#534 交付 Adapter 侧的修订绑定生命周期闭合：Session 配对、消费资格与维护暂停式
切换。Runtime / Spatial 公开 API 与世界绑定语义零变更。规范实现是
`laneflow-bevy` 的 `LaneFlowSession`；端到端验收矩阵见
`crates/laneflow-bevy/tests/revision_cutover.rs`。

```rust
LaneFlowSession::cross_revision_cutover(
    target_revision: Arc<SharedNetworkRevision>,
    target_source: CommittedNetworkSource,
    semantic_diff: &[u8],
    diff_binding: SemanticDiffOriginBinding,
    target_spatial: LaneFlowTargetSpatial,
    preflight_limits: &CutoverPreflightLimits,
    transaction_limits: &CutoverTransactionLimits,
) -> Result<LaneFlowCutoverRecord, LaneFlowAdapterError>

LaneFlowSession::cross_revision_cutover_with_sources(
    target_revision: Arc<SharedNetworkRevision>,
    target_source: CommittedNetworkSource,
    semantic_diff: &[u8],
    diff_binding: SemanticDiffOriginBinding,
    target_spatial: LaneFlowTargetSpatial,
    preflight_limits: &CutoverPreflightLimits,
    transaction_limits: &CutoverTransactionLimits,
    handoff_sources: Option<(&HandoffSourceEvidence, &HandoffSourceEvidence)>,
) -> Result<LaneFlowCutoverRecord, LaneFlowAdapterError>

LaneFlowSession::same_revision_restore(
    target_revision: Arc<SharedNetworkRevision>,
    target_source: CommittedNetworkSource,
    target_spatial: LaneFlowTargetSpatial,
    preflight_limits: &CutoverPreflightLimits,
) -> Result<LaneFlowCutoverRecord, LaneFlowAdapterError>

LaneFlowSession::extract_committed_pose_batch(
    placement_token: FramePlacementToken,
    output: &mut LaneFlowCommittedPoseBatch,
) -> Result<(), LaneFlowAdapterError>

LaneFlowSession::{consumption_context, consumption_context_is_current}
```

有已登记横移窗口时，跨修订直移须按旧根、目标根的顺序借入两端的来源。
适配器只在本次同步调用中将来源转交运行时，不复制或保留来源，也不替代运行时核对。
无来源的调用等价于向同一实现传入 `None`。缺失必要来源、来源不对应或仍在横移时拒绝，
保留原世界、空间配对、待用申请和消费上下文。借道几何文件本身不能替代横移来源。
道路只读的宿主可直接使用已绑定来源的世界，位姿提取不需要访问编译器。

失效与消费资格语义（切换合同 §7 的 Adapter 承载面）：

- `SpatialSession` 仅绑定不可变共享路网修订，不持有世界身份或世界世代。Adapter 的当前
  Spatial 配对必须与活动 `TrafficWorld` 使用同一根 `Arc`；封闭提取路径每批做一次
  固定 O(1) 配对检查（与车辆数无关），失配失败关闭。Adapter 不提供绕过配对检查的
  裸可变 Spatial 访问。
- 成功修订切换后，先前的 Adapter 消费上下文过期；当前消费资格由世界身份、世界
  世代、路网修订、策略选择、配置集标识与根配对检查共同保证。
  `LaneFlowConsumptionContext` 在采集时记录这些绑定，初始空批次没有有效绑定。
  世界身份和世代使用 Runtime 的 `(world_id, WorldGeneration)`，
  不建立第二套切换计数器，也不挪用含双基线游标的完整切换描述符作长期位姿绑定
  令牌。
- 旧根对象借用可以继续完成（Arc 存活语义；换出的旧 `SpatialSession` 由
  `LaneFlowCutoverRecord::retired_spatial` 交还宿主），但其输入或结果不得未经当前
  消费上下文验证进入新世界的表现提交。
- 世界相关有效性检查由 Adapter 承担，不下沉到 Spatial。

维护暂停式切换（v1 同步形态）：

- 切换在单次 `&mut self` 内完成 Runtime `prepare` → `commit`，无步进交错。这是
  「维护暂停」，不是低停顿在线热切换——单帧停顿量由 cutover scale 证据单独计量。
- 目标 Spatial 的全部可失败验证（根配对、显式 headless 选择）前置于 Runtime
  `prepare`；Runtime `commit` 成功后只剩不可失败的配对替换——成功返回时已完成
  新配对，不存在生产可见的「新世界 + 旧 Spatial」中间态。切换事务由入口独占
  持有，任一失败路径都不遗留在途事务，合法重试可成功。
- `LaneFlowTargetSpatial::Headless` 是宿主对「切换后无表现」的显式选择；枚举形态
  保证不存在把 `Some(Spatial)` 静默降级为 `None` 的路径。headless Session 的提取
  请求失败关闭。
- v1 同步封闭路径：采集 committed pose sources、生成输入、配对校验与提取处于同一
  次调用内，宿主不得缓存位姿输入跨过切换边界重放。`LaneFlowCommittedPoseBatch`
  携带采集时的消费上下文；跨区间持有结果的宿主在应用前用
  `consumption_context_is_current` 复核，过期整批拒绝。
- 稳定容量复用（§6 合同在封闭路径上的落点）：`output` 由调用方持有并跨帧复用，
  Session 持输入 scratch，成功提取原地重填、失败时 `output` 原样保持；稳态除下述
  已知成本外零新增分配。
- **成本登记（现状）**：`TrafficWorld::committed_pose_sources()` 已由 #712 迁移为
  借用世界的惰性迭代器，不物化来源 Vec；Adapter 在一次消费中重填 Session 的输入
  与候选车辆缓冲，成功后只做缓冲交换。#545/#681 登记的按值来源 Vec 成本已消除；
  历史按值实现的容量增长细节见 #681 研究记录。
- **`#[must_use]` 继承规则**：包装携带交付义务的类型时，包装层继承
  `#[must_use]`——`LaneFlowCutoverRecord` 标记 must_use，语句位丢弃记录即丢弃
  恰一次事件交付（与 Runtime 对 `CutoverCommit` / `CutoverEventBatch` 的登记
  同义）。
- **公开 set 无 Session 安全不变量**：`LaneFlowOuterFrameSet` 的所有公开阶段在
  `LaneFlowSession` 未插入或暂时移除时安全跳过（`Administration` 以
  `resource_exists` 条件门控），不得 panic；核心循环的守卫只保护自身，公开 set
  的安全性由 schedule 配置保证。

[committed-pose-extraction]: committed-pose-extraction.md
[pose-source]: committed-pose-extraction.md#pose-source-ownership
[junction-observation]: junction-observation-and-validation.md
[issue-473]: https://github.com/illusion-tech/laneflow/issues/473
[issue-1904]: https://github.com/illusion-tech/laneflow/issues/1904
[adr-0036]: ../adr/0036-participant-profile-set-and-road-design-vehicle.md
[participant-profile-set]: participant-profile-set.md
