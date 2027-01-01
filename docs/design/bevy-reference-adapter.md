+++
schema_version = 1
id = "design-bevy-reference-adapter"
kind = "design"
status = "accepted"
revised_date = "2026-12-31"
summary = "定义 Bevy 参考适配器的接入与生命周期。"
scope = "Bevy 0.20 Reference Adapter、headless 集成验证、可选调试可视化与最小 native example"
applicability = "#applicability"
related = ["adr-0001", "adr-0013", "adr-0015", "adr-0016", "architecture", "design-adapter-api", "design-example-scenarios", "design-parking-system", "design-spatial-geometry", "design-traffic-runtime-revision-cutover", "design-traffic-runtime-shared-consumption", "reference-validation-matrix", "roadmap"]
+++

# Bevy Reference Adapter

<a id="applicability"></a>
## 适用边界与依据

本文包含 `revision_cutover` 的运行中修订切换设计；适用条件见对应章节，依据见 #929。

关联文档：

- `../architecture.md`
- `../roadmap.md`
- `../adr/0001-project-scope.md`
- `../adr/0013-engine-neutral-spatial-geometry-and-length-authority.md`
- `../adr/0015-bounded-f32-canonical-spatial-frames.md`
- `../adr/0016-scenario-population-and-recycle-lifecycle-authority.md`
- `adapter-api.md`
- `parking-system.md`
- `spatial-geometry.md`
- `example-scenarios.md`
- `traffic-runtime-shared-consumption.md`
- `traffic-runtime-revision-cutover.md`
- `../reference/validation-matrix.md`

## 1. 目标

`laneflow-bevy` 是 LaneFlow 的首个 Reference Adapter。它用一个真实 Rust 游戏引擎验证 fixed tick 调度、车辆与实体生命周期、批量位姿到宿主 Transform 的转换、调试可视化和最小可运行示例，但不改变 Runtime 或 Spatial 的最终裁决职责。Session 安装 `TrafficWorld` 与可选 `SpatialSession`。

v0.7 的完成目标是提供一条可构建、可测试、可演示且默认依赖面受控的 Bevy 集成路径。Bevy 不是跨 ABI、跨语言兼容性的唯一证明。

## 2. 版本、工具链与依赖边界

- 当前只支持 Bevy `0.20.x`；实际 patch 由仓库 `Cargo.lock` 固定。Bevy 伞形 crate 与
  子 crate 版本严格绑定，所有 Bevy 系依赖必须整体升级，同一依赖图不得出现两条 Bevy
  版本线。
- #912 迁移审计：Adapter 与 example 源码无需改动即在 0.20 编译、通过 clippy 与全部
  headless 测试；`junction_debug` 的 `persp` / `close` / `signals` 预设出图人工核对
  路面、标线、灯具自发光、大气与阴影无回归。项目未使用屏幕空间透射，0.20 改为
  opt-in 不改变画面。生产 modular feature graph 与 `native-example` 的十个伞形
  feature 名均未变化。
- LaneFlow workspace MSRV 以 `rust-toolchain.toml` 钉住的版本为准（提升历史见 ADR 0013 第 8 节；不跟随开发机静默变化）。Bevy 0.20.0 的 MSRV 为 Rust 1.97.1，不构成 LaneFlow 的工具链下限约束。
- Bevy 0.20.0 使用 `MIT OR Apache-2.0`；#912 以实际 lock graph 运行 cargo-deny
  `--all-features`，advisories、bans、licenses、sources 全部通过，并删除迁移后不再
  出现的 render 路径许可证例外。
- #171 的 Adapter 性能 Gate 数字是 Bevy 0.19 campus 路径的历史证据；#912 未在固定
  机重测，不把它当作 0.20 的性能结论。
- production `laneflow-bevy` 直接依赖最小 modular crates：`bevy_app`、`bevy_ecs`、`bevy_time` 与 `bevy_transform`。LaneFlow 生产依赖只有 `laneflow-runtime` 与 `laneflow-spatial`；parking target/record 由 Runtime 再导出，不把 `laneflow-static-contract` 写入 Adapter 生产 graph。
- production manifest 对四个 modular crates 关闭 default features；`bevy_app`、`bevy_ecs`、`bevy_time` 只启用 `std`，`bevy_transform` 启用 `std + bevy-support`。默认 graph 不激活 Bevy reflect、async executor 或 backtrace。
- 默认 production feature graph 不包含 umbrella `bevy`、renderer、window、audio、asset、scene、UI、Gizmos，以及没有被实现证明必要的 reflect/state/input。
- 完整 `DefaultPlugins`、render/window、mesh/material 和 Gizmos 只能进入显式 opt-in feature 或 example 边界。

## 3. 最终裁决职责与 Session 边界

v0.7 每个 Bevy `App` 只支持一个活动 `LaneFlowSession`。Session 可以组合或持有：

- `TrafficWorld`；
- 可选 `SpatialSession`；
- 已提交的 pose batch；
- 可复用的 extraction、validation 与 Transform staging scratch；
- 当前 canonical frame placement 与 token；
- Adapter-owned Vehicle/Entity 映射。

组合不改变最终裁决职责：

- Runtime 决定 fixed quantum、tick index、simulation time、车辆、路线、信号与停车状态。
- Spatial 决定 canonical frame、中心线、弧长、绑定和 canonical pose。
- Bevy Adapter 决定 schedule 集成、Entity、local Transform 与 frame placement。
- Presentation 决定模型、材质、动画、可见性、LOD、pooling、debug draw 与示例 UI。

宿主 Transform、插值结果、可见性或 LOD 不得反写 Traffic Runtime progress、status、occupancy、route、事件或 Spatial geometry。

## 4. Fixed schedule

Bevy 拥有 outer frame 与宿主 schedule。LaneFlow 不修改宿主全局 `Time<Fixed>`，而是提供 LaneFlow 专用 fixed schedule：

1. 每个 outer frame 读取宿主提供的 frame delta。
2. 使用整数毫秒 `Duration` accumulator 累加时间。
3. 当 accumulator 足够一个 LaneFlow fixed quantum 时，运行一次 LaneFlow fixed schedule。
4. 单个 outer frame 的 catch-up step 数有可配置上限。
5. 达到上限后保留 backlog；不得静默丢弃 simulation time。
6. 每次 Runtime step 成功提交后，才允许读取 snapshot/events 并构造 presentation 输入。

相同初始状态、输入和总 elapsed time 在不同 outer-frame 分块下必须产生相同 Runtime tick/state。
同一 outer frame 至多一次提交 Transform；若固定表现选择跨多个 canonical frame，
宿主可逐 frame 执行按需提取并共同暂存，全部校验后只执行一次 ECS apply。提取分组
不得按 frame 重选 logical rank，也不承诺公共 placement 跨 frame 迁移协议。

#169 的具体 Bevy 映射为：

- `LaneFlowPlugin` 安装 `LaneFlowOuterFrame` 与 `LaneFlowFixed` 两个单线程 schedule。
- `LaneFlowFixedSet::{Lifecycle, Step, Observe}` 在每个 fixed step 内按该顺序执行；同一 outer frame 的每个 catch-up step 都重复完整链。调用方把 replacement policy system 放入 `Lifecycle`，把 committed result/event 消费放入 `Observe`。
- `LaneFlowOuterFrameSet::{Administration, Drive}` 在每个 outer frame 内按该顺序执行（#534）。`Administration` 每 outer frame 必运行、与 accumulator/fixed step 无关：维护暂停式切换等行政操作放在这里在结构上零步进可达——`LaneFlowFixed` 整个 schedule 受 `can_step()` 门控，零步进帧连 `Lifecycle` 都不运行，行政操作不得依赖 fixed step 的存在。
- **公开 set 无 Session 安全不变量**：`Administration` 以 `resource_exists::<LaneFlowSession>` 条件门控；Session 未插入或暂时移除的帧，宿主行政系统被跳过而非 panic。今后任何加入 `LaneFlowOuterFrame` 的公开 set 都必须维持该不变量（配套回归测试见 `revision_cutover.rs`）。
- `LaneFlowOuterFrame` 插入宿主 `First` 之后，因此读取的是本帧已经由 `TimePlugin` 更新的 `Time::delta()`；调用方负责安装 `TimePlugin` 或包含它的宿主 plugin group。
- `LaneFlowPlugin` 不重复安装 `TimePlugin` 或 `TransformPlugin`。缺少 Session 时 schedule 无操作；存在 Session 但缺少 `Time` resource 时记录结构化错误。
- `LaneFlowSessionConfig` 要求调用方显式提供非零 `max_catch_up_steps`，不定义隐藏默认值。
- accumulator 保存完整 `Duration`，不按 outer frame 截断亚毫秒余量；只有 Runtime step 成功后才扣除一个 quantum。达到上限或 step 失败时，当帧停止并保留全部 backlog。
- `LaneFlowFrameReport` 公开 frame delta、成功 step 数、backlog 与 catch-up-limit 状态；Session 保留当帧全部成功 `StepResult` 和最近 `LaneFlowAdapterError`。
- #285 阶段一新增 `LaneFlowSession::junction_observation` 只读借用视图（设计见 `junction-observation-and-validation.md` §3）：在 `Observe` 阶段逐拍读取复杂路口领域的边界上下文（世界身份/世代/修订/三游标）、live 车辆行、Waiting 计数/member/决策、Conflict 决策/预约与 transition event，并转调 `TrafficWorld::route_gate` 机动门定位。视图创建为 O(1)、无堆分配，headless Session 同样可读；信号组仍经 `committed_signal_groups()` 取得并单独计账。

## 5. Vehicle 与 Entity 映射

Adapter 维护 `VehicleHandle <-> Entity` 的部分双射：

- 已绑定记录必须严格一一对应；同一 Vehicle 绑定多个 Entity、同一 Entity 绑定多个 Vehicle 或重复 bind 都是结构化错误。
- 映射可以只覆盖 Traffic Runtime 车辆子集。未绑定车辆用于 LOD、streaming、pooling 或尚未实例化状态，是正常情况。
- 已登记但 Entity 已失效的 stale mapping 是错误；不得把它当作未绑定静默跳过。
- Adapter 提供 bind/unbind/rebind 边界，但不冻结宿主 bundle、prefab、model spawn、pool 或 despawn 类型。
- stable pose/input order 由 committed Traffic Runtime snapshot 和 Spatial batch 提供，不依赖 ECS query、HashMap 或 Entity iteration order。

Presentation 可以自行创建或回收模型 Entity。用于接收 LaneFlow pose 的 proxy Entity 与模型 Entity 可以分层，模型轴向、尺寸与 pivot 修正只放在 proxy 下的 presentation child。

#170 冻结并实现的公开边界为：

- `LaneFlowSession::{bind_vehicle_entity, unbind_vehicle, vehicle_entity}` 是映射的写/查入口；bind 只接受当前 `TrafficWorld` 中存在的 vehicle。重复 bind（含完全相同的 Vehicle/Entity）是结构化错误。
- #475 的 `replace_completed_vehicle(&mut World, old, VehicleSpawnInput)` 是 replacement 唯一公共组合事务；成功时已绑定 vehicle 复用同一 Entity 并原子轮换到 new handle，未绑定 vehicle 继续保持未绑定。`Blocked` 时映射与 Transform 不变。不得经 `world_mut()` 直接调用 `TrafficWorld::replace_completed_vehicle`。

## 6. Canonical frame 与 Bevy Transform

每个活动 canonical frame 使用一个 Bevy frame-root Entity，所有 LaneFlow vehicle proxy 是该 root 的 child：

- frame-root local/global Transform 表达 canonical frame 在宿主场景中的刚性 placement。
- vehicle proxy 的 local Transform 直接表达 LaneFlow canonical pose。
- root scale 必须为 `Vec3::ONE`；非单位缩放会改变 LaneFlow meter 语义，因此拒绝。
- `1 LaneFlow meter = 1 Bevy unit`。
- LaneFlow 与 Bevy 均使用右手、Y-up；位置不需要交换手性或上轴。
- LaneFlow tangent 映射为 Bevy forward，即 `Transform::forward()` 的 `-local_z`；canonical up 映射为 Bevy up。
- 模型自身的 forward/pivot/尺寸差异只能由 presentation child 修正。

同一 frame 被重新放置、切 tile、rebase 或替换 root 时，Adapter 必须颁发新的 `FramePlacementToken`。旧 token 的 batch 不得在新 placement 下提交。

具体 API 使用 `LaneFlowFramePlacement::new(root, token)` 与 `LaneFlowSession::set_frame_placement`。完全相同的 placement 可幂等重设；token 不变但 root 变化会被拒绝。`clear_frame_placement` 只清除 placement，不隐式清空 Vehicle/Entity 映射；存在映射而没有 placement 时，presentation 返回结构化错误。

> **实现状态（#534 核对）**：本段的 placement 管理 API 与下节的 presentation
> 提交系统是 v0.7 历史冻结的规范目标，不是当前 baseline 的已交付能力——
> `LaneFlowFramePlacement` / `set_frame_placement` / `clear_frame_placement`
> 与 exclusive `PostUpdate` 提交系统均不在当前导出面。现行已交付的位姿消费路径
> 是 §16 的 `extract_committed_pose_batch` 受控提取（宿主自持
> `FramePlacementToken`）。恢复完整 placement/presentation 系统需要独立 Issue，
> 不由 #534 承载。

frame-root 和 proxy 的 local `Transform` 必须有限，frame-root 必须为单位缩放，proxy 必须是当前 root 的直接 `ChildOf`。root 可以通过自身 local/global transform 放置到宿主世界，proxy local transform 始终保留 canonical meter 语义。

v0.7 不支持一个 `App` 中的多活动 Session、多活动 canonical frame 或车辆跨 frame 迁移。这些能力需要独立设计和生命周期协议。

## 7. 批量提取与原子 Transform 提交

`quickstart` / `corridor_traffic` 在 `Observe` 之后调用
[§16][bevy-sealed-extraction] 的 `LaneFlowSession::extract_committed_pose_batch`，
再由宿主写入 Transform。提取失败时不发布部分 Transform。无 pose 不能被解释为移除。
虚拟泊位与已完成车辆不进入表现批次。默认同步路径不对每辆车做单记录查询。

## 8. 可选调试可视化

可见诊断由 `junction_debug` native example 提供（[#285][issue-285]）。它回答一个问题：
这辆车为什么停在这里。诊断默认关闭，按 F2 打开；全部用 Bevy mesh 与文本画出，不恢复
Gizmos 公共 API，也不为恢复历史 Gizmos API 增加兼容层。

诊断的内容与纪律（设计 §4，`junction-observation-and-validation.md`）：

- 一次只看一辆车。没有指定时看停在门前、本拍没有得到放行的车，它走了再换下一辆；
  按 Tab 指定下一辆车后一直看着它，直到它走完全程。镜头跟着这辆车。
- 路面上画出它前方 90 米的路径，以及路径上的机动门、冲突区和待转区。停止位置在 90 米以内
  （含恰好 90 米）的门才画，它准入的冲突区和待转区随门一起出现；当前预约和待转区成员身份
  是已经成立的事实，不受这个范围限制。没有放行时，门后的路径画成虚线，这道门和拒绝它的
  冲突区用强调色；有其他车辆正占着这个冲突区时，在那辆车上方另加标记。
- 屏幕上只有一行文字，说明它停着还是在走、本拍没有放行的理由。灯色是同一拍的另一项事实，
  与停止位置并列写出，不写成停车的原因；没有决定就只写停着。「占有冲突区」只来自当前
  `ConflictReservation`，不来自最近一次 `Granted`。
- 完整观测写到日志：机动遍历阶段、待转区成员身份、本拍全部 Waiting / Conflict 决策
  outcome 与 NoGrant 归因、当前预约，以及前方每道门的 route hop 与灯色。同一道门在路线上
  出现多次时逐次列出，不合并各自的决策与预约。Bevy 内嵌字体仅覆盖 ASCII，因此屏幕与日志
  使用英文。
- 决策逐拍读取：在 `LaneFlowFixedSet::Observe` 消费 `junction_observation`，补拍的每一拍都
  处理，不只看最后一拍。
- 几何都来自当前共享路网修订。机动门按停止位置定位；待转区用入口门到放行门之间的规范
  路径表示，不新造 Waiting polygon authority；冲突区用 `ConflictZoneRegion` 的 `ring_xz`
  描边，缺少区域几何时另起一行列出编号，不计算几何相交补冲突事实。
- 标记每帧按最近一拍的诊断重画，不缓存，因此换根或换世代后不会留下旧标记。打开诊断或换车时立即
  诊断，不等下一拍；还没有走过一拍时只有状态与路径，没有决定。
- 诊断只读 `LaneFlowSession`，写入独立的 ECS 实体。开关诊断和改变呈现比例，在相同命令输入下
  不改变 Runtime 状态与事件摘要。无窗口的 `junction_debug_smoke` 安装示例真正的宿主，
  以 `deterministic_state_digest` 和每拍 transition / 决策摘要对拍，并逐拍核对屏幕文字、
  标记与当拍事实一致。

默认 production graph 仍不得包含 Gizmos/render/window；`native-example` 仍是非默认
opt-in。渲染、文本与模型的耗时不得混作 Runtime 性能。

## 9. 最小 native example

现行最小 native example 是 `quickstart`，回答一个问题：接进 Bevy 要写什么。一共三步，都在主文件
`quickstart.rs` 里，全文不超过 150 行：

1. 装好路网和车型，登记路线，放上车；
2. 用 `bind_vehicle_entity` 给每辆车绑定 Entity，装上 `LaneFlowPlugin`；
3. 每帧用 `extract_committed_pose_batch` 取出全部位姿，写进各自的 `Transform`，Bevy forward
   对应切向量。

路网和车型由示例自带：`support/quickstart_network.rs` 在启动时用 `laneflow-compiler` 编出一个信号
路口和两个街区，另编一份只有一种小客车的参与者配置集，不借用编译器的测试夹具；检查 LFCA 与
LFPS、安装世界和绑定 Spatial 的固定写法在各示例共用的 `support/scene_loader.rs`。两条环线方向相反，共 10 辆车，打开窗口后 1 秒之内都在动，
之后遇红灯停、绿灯走。路线各绕 250 圈，本例不演示回流。画面在
`support/quickstart_window.rs`，用 [§20][shared-drawing] 的共用画法；接入自己的项目时整个换掉。

同步在 `PostUpdate`、Transform 传播前运行。提取失败、绑定缺失、Transform 不可用或位姿不是有限值时，
记录原因，并保留整批旧变换。`quickstart_smoke` 直接编译同一个主文件，在无窗口的 `App` 中验证：
全部车辆在 1 秒内移动且与批次一致；四个进口都有车开到红灯前停下，变绿后才开走，开始时从静止起步
不算在内；没有车在红灯时越过停止线，两个方向的车也不同时在路口里；失败时不产生半批更新。窗口部分
另有测试，第一帧就要写出这一帧的数字，并且看得见。本例不扩展 Runtime 或 Adapter API，也不作性能认证。

```powershell
cargo run --locked -p laneflow-bevy --example quickstart --features native-example
cargo check --locked -p laneflow-bevy --example quickstart --features native-example
cargo test --locked -p laneflow-bevy --test quickstart_smoke
cargo test --locked -p laneflow-bevy --example quickstart --features native-example
```

`native-example` 仍是非默认 opt-in，完整 `DefaultPlugins` / window / renderer 留在示例边界。v0.7 `native_reference`、campus JSON 与 `laneflow_data::from_scenario_json_slice` 已删除。现行走廊 native example 使用检入 catalog 0.5 与 LFCA，prepare 绑到已安装共享路网修订并 `register_route`；50–200 回流见 [#475][issue-475]。

复杂路口调试示例是 `junction_debug`（同样 `native-example` opt-in）：检入 catalog 0.2、LFCA
和 LFPS 的固定四车 spawn 计划（直行、保护左转待转、许可左转、环路重复过门），诊断见 §8，
街景见 [§20][shared-drawing]。前三辆走完全程后停两秒，用同一批实体从头再来；换上新世界的
那一帧，车、标记和文字都已经属于新的一轮。环路上的那辆还要绕很久，不等它。

西进口的一条左转路径采用待转区：入区信号允许在主路直行或左转绿灯时进入，出区只在左转
放行时通过，两处各有自己的灯。默认沿弧线 12 m 储车段按 4.5 m 车长和 2 m 间距推导容量为 2 辆，连接段不增加
储车容量；Runtime 仍检查实际车长、车间距与物理占用。固定四车计划中只有一辆待转车；另以
三车排队回归验证两辆整车入区、第三辆区外等候及左转绿灯释放后继续准入。时序与几何编制
详见生成器 README，Adapter 不自行放行车辆。

定时出图在指定的模拟 Tick 暂停交通后捕获，避免不同 GPU 帧率对应不同交通状态；至少等待
150 个渲染帧让管线就绪，并核对屏幕文字与同一帧的诊断一致。`--at-tick` 默认为 1_800，
上限 10_000，在从头再来之前。出图与每帧耗时不属于性能证据。图像转换或保存失败时返回非零
进程退出码；成功退出才表示截图已保存。`--camera` 可选 `junction`、`car`、`network`，其中
`car` 打开诊断，并从第一帧起跟着被诊断的车；`--overlay` 让诊断启动即开启，此后仍可用 F2 切换。

```powershell
cargo run --locked -p laneflow-bevy --example junction_debug --features native-example
cargo run --locked -p laneflow-bevy --example junction_debug --features native-example -- --camera car --screenshot junction-car.png
cargo test --locked -p laneflow-bevy --test junction_debug_smoke
```

## 10. 验证与性能 Gate

默认 headless tests 直接构造 Bevy `App` 并驱动 update，不依赖 window、renderer 或 OS event loop。必须覆盖：

- 0/1/多 fixed step、catch-up 上限和 backlog 保留；
- 相同总 elapsed time 的不同 outer-frame 分块；
- bind/unbind/rebind、partial mapping、duplicate 与 stale entity；
- Y-up、`-Z` forward、frame-root/child placement 与 rebase；
- frame/token/finite/mapping/entity first-error 与整批失败原子性；
- campus artifacts 的 load → Core step → Spatial batch → Bevy apply E2E；
- default feature graph、feature-on compile、MSRV、workspace tests 与 cargo-deny `--all-features`。

固定 Windows 性能机的 production release Gate 计量：

```text
Spatial batch extract
  + Adapter validation/mapping
  + Bevy local Transform write
  + Bevy transform propagation
```

该边界不包含 Traffic Runtime 交通求解和 renderer。下列毫秒门槛是 #171 / v0.7 历史 Gate，不是当前产品认证；数字保持当时记录，认证口径见 [性能基线][performance-baseline]。历史门槛为：

- 稳定容量下，一万/十万 Adapter-owned batch 路径零 allocation/reallocation；
- 一万 p95 不超过 `4 ms`；
- 十万 p95 不超过 `40 ms`；
- 一万到十万的扩展不超过 `12x`。

共享 CI 运行 correctness、determinism、allocation、workspace/MSRV、example/benchmark compile 与 dependency policy。绝对 wall-clock Gate 只在记录了机器、source commit、命令、样本和后台负载的固定环境运行，不作为跨平台 SLA。

#171 已在 source commit `d7e8b1e` 上固化该边界：稳定容量的一万/十万完整 `PostUpdate` 均为零 allocation/reallocation；Rust 1.96 固定机五轮 p95 中位数为 `3.067 ms` / `35.852 ms`，扩展 `11.691x`。逐轮协议见该次测量记录。这组数字不是当前产品认证。

## 11. 执行批次记录

父任务 #121 与子任务 #169–#174（最小 crate 与 Plugin/Session、Vehicle/Entity
映射与批量 Transform、headless E2E 与 CI、debug Gizmos、native reference
example、最终集成文档与独立 closure review）已全部完成并关闭；当时的分批
Delivery PR 流程、逐子任务验收与完成记录见 git 历史，不再是现行流程指令。

#174 的独立审阅没有发现需要回开生产实现、Adapter API 或 CI 契约的缺口。本节的
剩余项继续是明确的后续非目标。

## 12. 兼容性与后续演进

本设计不改变 Traffic Runtime API、current data format 或 Spatial public authority。它新增 Bevy-specific Adapter API；在 v1.0 前仍可按独立 Issue 演进，但以下变化必须重新进入 G1：

- 迁移到 Bevy 0.21 或同时支持第二个 Bevy major/minor line；迁移 Issue 必须重新审计
  API、feature graph、MSRV、许可证、RustSec 与 example 画面；
- 修改 default dependency/feature graph；
- 修改 fixed schedule ownership、time-drop policy 或 authority；
- 放宽为多 Session、多 canonical frame 或跨 frame migration；
- 改变 mapping 一一性、batch 稳定顺序、placement token 或失败原子性；
- 让宿主类型、Transform 或 Gizmos 进入 Runtime/Data/Spatial 公共接口。

插值、LOD/pooling、prefab/glTF、WASM、第二个 Engine Adapter 和 foreign-host boundary proof 保持后续独立范围，不是 v0.7 完成条件。

## 13. corridor_traffic 宿主生命周期

### 13.1 现状、目标与职责

本节至 §15 定义 `corridor_traffic` 的宿主契约与验收边界。该示例由
`examples/support/corridor_scene.rs`、`corridor_host.rs` 与独立 GUI 模块组合；
全部人口使用一对一 proxy、逐拍回流与整批位姿同步。街景、车辆模型、信号灯和镜头使用
[§20][shared-drawing] 的共用画法，本例只决定镜头跟着哪辆车。
最小可见入口仍为 `quickstart`；本节不把该最小示例或历史验证算作持续车流证据。

`laneflow-scenario` 已拥有 catalog 0.5、`50..=200` 人口、seed、PRNG、冻结回流计划与
FIFO retry；其规范仍在[人口设计][corridor-population]。Runtime 拥有
车辆身份和替换事务；Adapter 拥有 Session、固定调度及 Vehicle/Entity 映射。新增宿主
代码只在 `laneflow-bevy` example/support 边界组合这些能力，不能进入 production
依赖或公共 API。公开 API 若出现缺口，另立任务，不在示例里复制 Runtime 规则。

### 13.2 启动与一对一绑定

GUI 和 headless 使用同一个 example-local bootstrap，顺序为：

1. 解析 §14.1 参数。从 LFCA 构建共享路网修订，从 LFPS 独立读取受检参与者配置集，解析 catalog 0.5。
2. 将目录绑定到修订和配置集。`bind` 先核对 `profile_set_id`，再解析车型。
   以配置、已绑定目录、共享修订、受检配置集和车型序号调用 `CorridorPopulationPrepare::prepare`。
3. 使用同一修订、配置集与目录的显式 `policy_selection` 安装唯一 `TrafficWorld`。容量必须
   容纳目标人口与全部目录路线，固定步长为 `16 ms`。
4. `spawn_initial_vehicles` 在同一世界注册路线并生成初始人口，再把返回的车辆和路线
   句柄交给 prepare 的 `bind`。tick 0 必须满足 `Running = target, Pending = 0`。
5. 将此世界与绑定同一根 `Arc` 的 `SpatialSession` 组成 `LaneFlowSession`，显式设置
   `max_catch_up_steps = 8`；建立 target 个 proxy，并逐一 `bind_vehicle_entity`。
6. 完成街景、灯头与停止线的核对、初始位姿预检及宿主资源安装后，才允许首个 fixed step 和
   对外呈现。初始人口错误在启动窗口前返回；ECS/渲染启动错误也不得放行首拍。

任一步失败都结束这次启动，丢弃尚未发布的世界/controller；保留原始错误，不把部分
回滚失败当作空世界重试。controller、世界、Session 与 proxy 集合具有同一宿主生命
周期；可复制的修订、策略和配置集标识不是世界实例令牌，不能拿另一世界的同值上下文代替。
本示例不执行存档恢复、换根或运行时调整人口。

### 13.3 每拍回流顺序与结果转换

`LaneFlowPlugin` 是唯一步进驱动。宿主在每一次 `LaneFlowFixed` 中依次执行：

| 阶段        | 宿主动作                                                                                                                                                         | 成功后的边界                                                                       |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| `Lifecycle` | 从当前 Session 取修订、策略和配置集标识，调用 controller 的 `apply_pending`；回调调用自由函数 `laneflow_bevy::replace_completed_vehicle(&mut World, old, input)` | 每个进入本边界时已 pending 的计划最多尝试一次                                      |
| `Step`      | 由 Adapter 推进一个 `16 ms` Tick                                                                                                                                 | 只有提交成功才扣除 accumulator、记录 `StepResult`                                  |
| `Observe`   | 恰好一次 `consume_world(session.world())`                                                                                                                        | 消费该拍已提交世界，按稳定 live 顺序冻结新完成车辆的回流计划，留给下一 `Lifecycle` |

`Lifecycle` 使用 exclusive system，在取出人口 Resource 的作用域内访问同一个 Bevy
World；不能同时持有 Session 可变借用再调用组合事务。不得直接经 `world_mut()`
调用 Runtime replace，也不得用 despawn + spawn 拼接回流。

Adapter outcome 按原语义转换为 `CorridorReplaceAttemptOutcome`：

- `Replaced(record)`：核对 `old` 和本示例必有的 `entity`，以 `VehicleReplaceRecord`
  的 old/new 轮换 controller logical slot；原 Entity 和最后 Transform
  保留，入口位姿由本帧后续 presentation 提交。
- `Blocked(block)`：入口重叠；原样传递 block，保留 Completed old、映射和 Transform。
- `Retryable(error)`：当前停车或前后车暂不能接纳；对应现有
  `StopConstraintUnsatisfiable`、`UnsafeLeader`、`UnsafeFollower`，转换为 policy 的
  `Retryable`。与 Blocked 一样移到 FIFO 队尾，不重抽、不降速、不改计划，不阻止
  其他 pending 计划。
- Adapter/Runtime 错误及 policy contract 错误：进入 §13.4；不得把
  `DownstreamSpeedUnsatisfiable` 或身份错误改报为可重试。

`consume_world` 接收的是逐拍已提交世界，不是 `frame_step_results().last()`。
它要求 `last_consumed_tick + 1`；同拍重复消费、跳过中间拍均为错误。零步进帧不运行
人口链；多步 catch-up 帧逐拍重复完整链，不能在帧末合并消费。Completed 没有 pose
record 不代表删除：其 Entity 和最后合法 Transform 必须一直保留至成功换绑。

### 13.4 失败停止边界

example-local 健康状态保留首个结构化失败（阶段、Tick、原始错误），不增加公共
`LaneFlowAdapterError` 变体，也不假定存在公开 Session error setter。分别为
`Lifecycle`、`Step`、`Observe` 增加读取该状态的 run condition：每个 set 到达时检查，
不能只在整个 fixed schedule 入口检查一次。

- `Lifecycle` 失败后，本拍 `Step`/`Observe` 和本帧后续 catch-up 不再提交。
- `Step` 的 Adapter 错误由现有 Session 守卫阻止 `Observe` 与后续步进。
- `Observe` 失败时，该拍 Runtime 已提交；不回滚它，也不继续后续 catch-up。
- presentation 失败拒绝本轮 Transform 整批提交，并阻止下一帧步进。

当前 Adapter 的 outer-frame 循环可能在 policy 失败后继续有限次检查空 schedule，
但不得再提交 Tick。仅成功的 Tick 扣时间；剩余 backlog 原样保留，不清 accumulator
或伪造成功报告。帧末统一读取 Session error 和宿主失败，输出诊断并以非零状态退出。
不得依靠异步 `AppExit` 单独阻止同帧 catch-up，也不得清错后继续演示。

事务原子性只覆盖单次 typed replacement。前序成功命令不跨命令回滚；callback 成功
后发现 old/new/entity 不一致时，世界可能已经变化，须停止并报告，不能再次替换同一
old。失败快照标记失败阶段，不作为满足人口不变量的成功 HUD/回放证据。

## 14. corridor_traffic 参数与表现

### 14.1 启动参数

唯一人口参数是 `--vehicles N`（整数 `50..=200`，默认 `100`）和 `--seed S`
（十进制 `u64`，默认 `0`）。`--help` 显示范围和默认值后成功退出；未知、重复、缺值、
溢出或越界参数在创建窗口及首拍之前失败，不静默 clamp。人口在一次运行中固定。

运行命令：

```powershell
cargo run --locked -p laneflow-bevy --example corridor_traffic --features native-example -- --vehicles 100 --seed 0
```

使用检入的 LFCA、LFPS、catalog 0.5 与 authoring config 0.2；不重生成场景或改变 PRNG、
槽位/路线顺序、权重和初始接纳规则。现有信号程序是 `12 phase / 84,064 ms`、offset
`[0, 42000] ms`，灯具必须消费 Runtime 提交状态，不能自己按墙钟模拟相位。

另有三类只影响表现的参数：`--camera car|corridor` 选初始镜头，`--look light|dark` 选外观，
`--screenshot PATH` 与 `--at-tick T` 定时出图（§15.2）。它们不改变人口、命令或时间输入。

### 14.2 位姿、灯具与相机

宿主在 `PostUpdate`、`TransformSystems::Propagate` 之前最多提取/提交一次完整 batch：

1. 用 `extract_committed_pose_batch` 填充复用缓冲；验证消费上下文仍属当前世界，
   以及宿主自持的 `FramePlacementToken` 与当前 root 一致。
2. 对所有记录按车辆句柄找到已绑定 proxy；验证 Entity、父子关系、root 单位缩放、
   有限的 position/tangent/up 及转换后的 Transform，先全部暂存。
3. 整批通过后统一写入 local Transform；任一失败保持所有目标旧值。当前生产插件
   没有 §6–§7 的完整 presentation 系统，本例在 example-local 边界承担该提交，
   不恢复不存在的公共 placement API。

全部人口必须绑定，不接受第一条 pose 代表全部车辆或静默跳过缺失绑定。车头方向为
`Transform::forward()` 的 `-Z`，up 来自 canonical pose；proxy 原点是前保险杠，
车身由舞台画在它的子实体上，长度来自世界绑定的车型。不得从屏幕运动或两帧位置
差反推车辆的规范朝向，也不得把表现 Transform 写回 Runtime。等待回流的车辆已经离开道路：
proxy 保留最后的 Transform，但不显示。

街景来自同一 Spatial centerline，车道宽取场景 authoring 配置的展示参数；不从 mesh 推导
车道长度或占用。启动时由 StopLine → ManeuverGate → SignalGroup 关系核对灯头：一条停止线
上的全部 Gate 必须指向同一信号组，并恰好对应一个灯头，缺失、歧义或多余都使启动失败。
每帧只按 `committed_signal_groups()` 更新灯色，不做字符串查找，也不凭路线或车辆状态猜灯色。

默认镜头跟着一辆有标记的车；它走完全程、从入口重新出发后，镜头飞过去继续跟着同一实体。
按 `2` 俯瞰整条走廊，按 `1` 回到这辆车，拖动平移后不再跟随。镜头的操作、限位和缓动由共用
舞台统一处理。不添加动态人口滑块、FPS/CPU 性能面板或新的 Adapter 调试 API。

### 14.3 HUD 与同帧摘要

在 outer-frame Drive 完成、最后一次 Observe 成功后建立一个只读帧摘要，HUD 和
headless 验证消费同一个摘要构造函数。零步进帧仍建立报告，人口计数沿用上次成功
消费结果。屏幕上只有第一行的三个数字，其余字段约每 10 秒写一行日志，定时出图时必写。
画面内使用 ASCII 标签（内嵌字体边界），窗口标题保持稳定：

| 字段                           | 唯一来源与显示口径                                                                                                    |
| ------------------------------ | --------------------------------------------------------------------------------------------------------------------- |
| `vehicles / running / pending` | controller 的 `counts().target/running/pending`；成功边界始终 `running + pending = target`，不数 mesh 或 pose records |
| `steps`                        | `LaneFlowFrameReport::steps_run()`，只计本 outer frame 成功提交的 Tick                                                |
| `backlog_ms`                   | `LaneFlowFrameReport::backlog()`；显示毫秒小数点后 3 位，比较使用原始 Duration                                        |
| `catch_up_limit`               | Session config 的上限 `8` 和 report 的 `catch_up_limit_reached()`；不能仅凭 `steps == 8` 猜测                         |
| `tick / seed`                  | 当前世界已提交 Tick 与本次启动 seed，辅助截图/回放定位                                                                |

摘要还保留 outer-frame 序号、输入 delta、simulation time 与信号组状态供验收定位；
它不驱动交通决策。HUD 不遍历 `pending_vehicles()` 分配临时列表，不维护第二套计数。
不把画面 FPS、构建耗时或短程运行当作性能结论。

## 15. corridor_traffic 验收矩阵

### 15.1 执行边界

下表是实现必须提供的验收，实际运行结果记录在交付证据中。headless harness 必须复用
§13 bootstrap、生命周期系统、presentation 和摘要构造，在真实 Bevy `App` 中安装
`TimePlugin`、`TransformPlugin`、`LaneFlowPlugin`，但不创建窗口或 renderer。几何/灯具
绑定、proxy Transform 和 HUD 文本可以无 GPU 核对，mesh/material/window 安装留在 GUI
分支；不能另写一套人口或计数系统来充当 headless。仅手写
`apply_pending → TrafficWorld::step → consume_world` 循环不能替代宿主调度验收。

测试以 `TimeUpdateStrategy::ManualDuration` 提供 frame delta；明确处理首帧初始化，
并控制虚拟时间上限，证明传给 LaneFlow 的实际 delta 等于测试输入。比较在相同已
提交 Tick 且 backlog 排空的边界进行；原始 Entity 数值不要求跨 App 相同，要比较
各 App 内 logical slot → Entity 的身份连续性。

| ID               | 输入/操作                                                                                                          | 可判定的通过条件                                                                                                                              |
| ---------------- | ------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------- |
| C01 启动         | `50/100/200`，seed `0`、固定非零值及 `u64::MAX`；同参重建                                                          | tick 0 人口准确、pending 0、无重叠，世界路线/句柄合法，target 个不同 proxy 全部绑定；同参初始计划及 PRNG 状态相同                             |
| C02 拒绝启动     | `49/201`、缺值/重复/未知参数、seed 溢出；错误 catalog/策略/profile、不足槽位及接纳失败                             | 无首拍、非零退出；非法参数不创建窗口；回滚不完整保留原错误并丢弃未发布实例，不以残余世界重试                                                  |
| C03 固定调度     | 零 delta、亚毫秒余量、每帧 `1/4/8` 拍及超出 `8` 拍输入                                                             | 零拍不调用人口链；每个成功 Tick 恰好一次 Lifecycle/Observe；超限保留 backlog，后续零 delta 帧可排空；report 数值与实际提交一致                |
| C04 完成与回流   | 默认 fixture 实际完成路线，观察 completion、pending 和下一边界 replacement                                         | completion 不在同一 Observe 内替换；成功后 old stale/new live，同一 logical slot 始终复用原 proxy；无 despawn + spawn                         |
| C05 可重试       | 构造入口 overlap 与三类 Retryable；同边界另有可成功计划，再解除约束                                                | old/mapping/Transform、冻结输入和 PRNG 不变；每计划每边界一次、其他计划继续；恢复后相同计划成功且人口不减少                                   |
| C06 失败边界     | Lifecycle host/policy 与 Observe 错误时仍有 catch-up 预算；另测 Drive 前的 `MissingTimeResource`                   | 首个错误可诊断且非零退出；Lifecycle/缺失 Time 错误无本拍提交，Observe 错误只保留已提交拍；剩余拍不提交、已有 backlog 不丢；前序成功替换不回滚 |
| C07 错误结果     | 测试替身返回不匹配 old、已跟踪 new 或错误 Entity；跨世界/策略上下文误接                                            | 前置不匹配不调用 callback；提交后不一致立即停止、不重试旧句柄；跳拍或重复 consume 明确失败                                                    |
| C08 分帧回放     | `100` 车 / seed 0、相同输入；真实 App 使用 `1/4/8` 拍、含零帧/余量/超限的分块，至少 `12,000` Tick                  | 每拍比较 logical 句柄/车辆状态、pending FIFO 与输入、PRNG、已消费 Tick、信号和 replacement 顺序；最终 Tick/time/backlog 一致且确有回流        |
| C09 有界持续运行 | `50` 和 `200` 车各运行，目标至少 `50` 次成功 replacement、上限 `50,000` Tick                                       | 每个成功 Observe 后 running + pending = target；pending 不超 target；controller 预留容器容量、车辆 proxy 数不增长；达不到成功次数明确失败     |
| C10 完整位姿     | 全人口、直行/左转/右转、Completed 等待；注入 stale Entity/token、非有限值或坏父子关系                              | 每个有效记录的平移/朝向/up 正确；前保险杠原点正确；Completed 保留旧值；错误时整批零写入，不只验证首车                                         |
| C11 信号         | 默认两个控制器运行至少 `5,254` 个 `16 ms` Tick，覆盖完整 `84,064 ms` 周期、回绕前后状态及各相位边界；缺失/歧义绑定 | 灯头与停止线一一对应，信号组与同 Tick committed group 一致；错误绑定启动失败，外部墙钟与相机不影响信号                                        |
| C12 HUD          | 零拍、正常帧、超限、存在 pending、回流后帧                                                                         | 屏幕文字与日志由同帧摘要格式化；数值与 controller/report 完全一致，Duration 仅在显示时舍入；错误帧不输出成功摘要                              |
| C13 GUI          | Windows 默认 `100 / seed 0` 出图，两种外观各一次；平移/旋转/缩放，观察回流                                         | 两路口、道路、完整车身、灯色和 HUD 可辨；朝向/前保险杠正确，Entity 连续；同帧截图与摘要核对，人工结论注明环境与限制                           |

C06 的 Adapter 故障使用现有公开 schedule 触发：先正常初始化 headless App，并以
超限帧建立非零 backlog；随后移除默认 `Time` resource，直接运行一次真实
`LaneFlowOuterFrame`，再调用同一宿主失败收集/退出路径。移除后不先调用
`App::update`，避免先执行 `TimePlugin` 的系统。断言 Session 报
`MissingTimeResource`、`steps_run = 0`、Tick/世界状态/人口与已有 backlog 不变，且
宿主记录失败并请求非零退出。这是 outer-frame 驱动错误，不是 Runtime `StepFailed`。

§13.4 的真实 Step 失败停止语义仍适用，但 C06 不要求外部 example 强制制造它：
Adapter 的 `step_world` 是私有实现且总是传入世界配置的 delta；Runtime 的
`StepFailpoint` 仅供 crate 内部测试。Step 事务原子性由 Runtime 内部故障测试验证，
不算作本 example 的端到端覆盖。本部分不新增测试钩子或公共 API；若后续要求真实
`StepFailed` 穿过 Adapter 到宿主的注入验收，须另立测试接口设计，不能用缺失 Time
或伪造错误枚举替代该路径的证据。

C07 的故障注入留在 example 测试边界，不增加生产 API。修订、策略和配置集标识不能
区分这三项都相同的两个世界，故此项须同时验证宿主一对一资源装配，不能宣称已有
不透明世界令牌自动拦截。C08 比较完整序列和末端，缺失、截短、失败或无实际回流
均不得以共同前缀相同判为通过。已有 scenario 的短 soak、PRNG golden 和 10,000 次
replacement ignored 测试继续作为底层证据，不冒充新增 Bevy 调度或 GUI 证据；
C09 是有界性验收，不是吞吐、堆峰值或长期稳定性认证。

### 15.2 复现与证据

共享宿主验收同时接入无 GPU 的 `corridor_traffic_smoke` 与 native example 测试，
两者不创建窗口或 renderer。镜头和车身的几何由 `street_drawing` 检验（§20）：

```powershell
cargo test --locked -p laneflow-bevy --test corridor_traffic_smoke --jobs 2 -- --test-threads=2
cargo test --locked -p laneflow-bevy --example corridor_traffic --features native-example --jobs 2 -- --test-threads=2
```

C13 的自动出图使用 example-local `corridor_replay.rs`：先输入 120 个零 delta 帧，
再循环微秒输入 `[0, 500, 15500, 128000, 128000, 160000, 0]`，在目标 Tick 截断总时间，
排空 backlog 后以零步进帧捕获。截图前核对屏幕上的 `Text` 与同帧摘要一致，并写出同名
TOML 摘要。输出目录须已存在，默认目标为 `12000` Tick，上限 `50000`；独立测试用
环境变量 `CORRIDOR_TRAFFIC_CAPTURE_TICK` 指定同一 Tick：

```powershell
cargo run --locked -p laneflow-bevy --example corridor_traffic --features native-example -- --screenshot C:\evidence\corridor.png --at-tick 12000
$env:CORRIDOR_TRAFFIC_CAPTURE_TICK = '12000'
$env:CORRIDOR_TRAFFIC_REFERENCE = 'C:\evidence\headless.toml'
cargo test --locked -p laneflow-bevy --test corridor_traffic_smoke c13_independent_headless_capture_reference -- --test-threads=2
```

默认 `100 / seed 0` 下，GUI 生成的 `corridor.toml` 应与独立测试的 `headless.toml`
逐字节相同；两者含 LFCA/catalog SHA-256、frame/Tick、原始 Duration、信号与 HUD 文本。
catalog 中的 `profile_set_id` 同时钉定参与者配置集。
相机手工操作另行验证，截图不替代逐拍身份或事务断言。

验收记录必须列出实际 commit、工具链/平台、LFCA/catalog 标识、参数、frame-delta
输入和已完成用例。C13 的自动出图核对使用同一确定性 frame-delta 脚本分别驱动 GUI
与独立 headless App，保存截图帧的序号/Tick、摘要与显示文本；不能比较两个任意墙钟
时刻的画面。手工相机操作另记，不改变交通输入。截图只证明可见结果，C04–C10 的
身份/原子性/调度结论必须来自可断言的 headless 证据。

构建和测试串行执行；本地默认 Cargo jobs、测试线程和 Rayon 各限制为 `2`，需要时
继承受限 CPU affinity 与低优先级。设计验收不要求独占 CPU 或整套性能 Gate。

## 16. 修订绑定生命周期与维护暂停式切换（#534）

Session 组合 `TrafficWorld` 与可选 `SpatialSession`，配对不变量（同一根
`Arc`）由 Adapter 承担：构造时校验一次，且封闭提取路径每批复核——公开面不存在
绕过配对检查的裸可变 Spatial 访问（`spatial_mut` 已移除）。

- `LaneFlowSession::{cross_revision_cutover, same_revision_restore}`：同步维护暂停式
  切换。目标 Spatial 的可失败验证前置于 Runtime 事务；`commit` 成功后不可失败地
  换绑——成功返回时已完成新配对，无生产可见「新世界 + 旧 Spatial」中间态；事务
  不外泄，失败路径无在途残留、合法重试可成功。`LaneFlowTargetSpatial::Headless`
  是显式转 headless 的唯一形态。
- `LaneFlowSession::extract_committed_pose_batch`：v1 同步封闭路径——同一调用内
  采集 committed pose sources → 配对校验（每批固定 O(1)）→ 按当前配对 Spatial
  提取，产出原地重填调用方持有的 `LaneFlowCommittedPoseBatch`（稳定容量复用；
  失败时输出原样保持）。批次携带 `LaneFlowConsumptionContext` 和对齐的车辆句柄。
  上下文记录世界身份、世界世代、路网修订、策略选择与配置集标识。未提取过的空批次没有有效绑定。
  任何成功切换使先前上下文过期，宿主持有结果跨区间时用
  `consumption_context_is_current` 复核，过期整批拒绝。稳态完整提取路径零新增分配；Runtime
  来源按值返回的历史成本（#545 登记）已由 #712 的借用迭代器消除。
- `LaneFlowCutoverRecord`（`#[must_use]`）：换出的旧 `SpatialSession`（在途借用
  可完成，结果不得作为当前世界表现提交）、切换后世界绑定与恰一次事件批次——
  语句位丢弃记录即丢弃事件交付。
- 调度边界：切换入口可在任意不处于 fixed step 执行中的宿主系统调用；结构性
  推荐位是 `LaneFlowOuterFrameSet::Administration`（每 outer frame 必运行、先于
  本帧步进与位姿采集、零步进帧可达）。切换是「维护暂停」，不是低停顿在线热
  切换；维护期间墙钟进入 `Time`/accumulator 由宿主停表政策定义，禁止静默清
  backlog。

端到端验收矩阵（存活 Session 跨修订与同修订换根、几何真值、旧输入/旧结果拒绝、
配错根失败关闭、ABA 回旧根对象、失败原子性与重试、旧根对象借用完成与回收、零步进与
catch-up 调度、显式 headless）见 `crates/laneflow-bevy/tests/revision_cutover.rs`；
fixture 为同键同长、中心线平移的两条边，几何真值按平移量精确判别。语义规范见
`adapter-api.md` §9 与切换合同 §7。

## 17. culling_extraction 视锥选择提取（#930）

### 17.1 目标与边界

`culling_extraction` 回答一个问题：宿主只想表现视野内的车辆时，如何在有规模的场景中
正确使用 `extract_selected_committed_pose_batch`，并在车辆离开或回到视野时保持身份不变。
提取语义以[已提交位姿缓冲与按需提取][committed-pose-extraction]为准，本节只冻结
示例如何组合这些能力。

本例不新增 Runtime、Spatial 或 Adapter 公开 API，也不检入新的静态制品。它不是性能
Gate、LOD 系统或表现插值方案；选择结果不影响 fixed tick、交通状态或事件。Bevy 渲染器
自身的视锥裁剪仍然存在，本例减少的是位姿采样和 Transform 写入。

### 17.2 场景

场景是一片连通的城区，由 `laneflow-urban-generator` 按检入配置
`examples/config/cn-urban.toml` 在启动时确定性生成，编译和装载都在进程内完成，不写文件：

- `--size small`（默认）约 1 × 1.25 公里，20 个路口，其中有十字和丁字路口、有信号和无信号
  路口；`--size large` 有 100 个路口。车辆数由路网决定，分别约 500 辆和 3,900 辆。
  大城区建议使用 `--release`。
- 信号周期取 1.5 分钟，比配置里的两分钟短；参与者配置集由同一生成器编出，车型只用其中
  4.5 米的一种。其余参数沿用配置。
- 路线由机动路径首尾相接而成，只走能一直接续下去的车道，并优先选目前用得最少的一条，
  没有信号灯的路口少安排车辆。间距和路线的随机选择都来自固定种子，同参数启动结果相同。
- 车辆跑完路线后不回流、不重新生成。回流由 `corridor_traffic` 演示，本例不复制第二套人口策略。

启动在首帧之前完成生成、检查、安装和绑定，任一步失败都以非零状态退出，不发布部分场景。
画面使用 [§20][shared-drawing] 的街景。初始镜头对准城区中央一个有信号灯的十字路口，
按 `2` 俯瞰城区，按 `1` 回到路口。

### 17.3 选择规则

选择必须在提取之前完成，因此不能依赖本帧位姿。宿主按以下规则构造有序句柄列表：

1. 启动时用同一共享路网修订的 Spatial 中心线，把每条车道按固定 `25 m` 弧长分块，
   为每块预计算包围盒，并向外扩张车长与半个车道宽。这是 example 内部的静态表现数据，
   修订切换不在本例范围内。
2. 每帧按稳定车辆序号升序读取当前句柄的 `committed_pose_source`。`Lane` 来源按
   `progress_mm` 定位分块；`None`（Completed）不进入选择。来源查询错误使示例失败停止，
   不跳过该车。
3. 分块包围盒与宿主视域相交时选中该车。视域是相机当前 Transform 与投影得到的平面集合，
   不依赖渲染器或窗口，GUI 与 headless 走同一判定。

该规则是保守的：车身与视域相交的车辆一定被选中，被选中的车辆不一定真正可见。
不得用实体上一次的 Transform 判断是否选中，否则已隐藏的车辆位置不再更新，就无法
回到视野。也不得先全量提取再筛选，否则示例失去演示意义。场景没有停车位，`Parking`
来源不会出现；出现时按失败处理，停车表现由 #931 负责。

### 17.4 提交与隐藏

宿主在 `PostUpdate`、`TransformSystems::Propagate` 之前，每帧最多提取并提交一次，
零步进帧同样运行，因为相机可能已经移动：

1. 用 `session.consumption_context()` 与复用的选择列表、输出缓冲调用选择提取；空选择合法。
2. 复核消费上下文与 placement token，把全部输出转换并暂存；任一失败时整批不写入，
   不改变任何车辆的可见状态，记录首个结构化错误并以非零状态退出。
3. 全部通过后写入 Transform，再更新可见状态：本批输出的实体显示，上一帧显示而本批
   缺席的实体隐藏。车辆在写入新 Transform 的同一帧显示，不闪现旧位置。

本批缺席只改变表现，不调用 `unbind_vehicle` 或 `despawn_vehicle`，Session 映射和
车辆序号 → Entity 关系保持不变。Completed 车辆同样隐藏并保留绑定，示例不移除它。
可见状态以 example 内部的逐车记录为正本，GUI 在同一帧把它映射到 Bevy `Visibility`，
headless 直接断言该记录。

相机与选择视域重合时，被隐藏的车辆都在画面外，隐藏结果看不出来。GUI 因此提供只影响
表现的冻结：按 `F` 后选择视域不再跟随相机，它落在地面上的范围用一圈线标出，缩小即可看到
只有这一范围里的车辆被显示；`--camera frozen` 启动时就固定在一个路口。屏幕文字在同一帧
显示选择视域是否已冻结。

### 17.5 计数、对照与耗时

屏幕上每帧显示两个数字：输出数（批内实际记录数，也是本帧写入 Transform 的实体数）和
全量车辆数（身份仍有效的车辆）。选择数（选择列表长度）写在日志里：稳态下 Completed 已在
选择阶段排除，选择数等于输出数，但两者仍分开记录，不写成同一个量。

每 `60` 个外层帧，在提交之后、同一封闭区间内额外执行一次全量提取，写入独立的复用
缓冲，且不应用到实体。对照按车辆句柄比较，不使用批内 `PoseRecordId`：选中车辆的位置、
切向量和 up 必须与全量结果逐值相同，不一致时失败停止。这次全量提取同时覆盖未选中车辆的
Spatial 验证，也就是选择路径不承担的部分。

同一帧记录两段耗时：选择路径（从选择开始到提交结束，包含来源查询）和全量提取。
两者每 5 次对照写一行日志，并注明“仅供观察，不是性能证据”；不显示在屏幕上，不进入
验收判定、截图元数据或任何性能结论，也不做逐帧全量提取以追求对照精度。

### 17.6 验收矩阵

headless 按 §15.1 的边界，在真实 `App` 中复用同一启动、选择和提交系统，不创建窗口或
renderer。视域由测试直接给出。测试可以使用较少的车辆和较短的路线，以便在有限 Tick
内覆盖完成路径；这只改变规模，不另写一套选择或提交逻辑。

| ID                 | 输入/操作                                                                | 可判定的通过条件                                                                         |
| ------------------ | ------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------- |
| E01 启动           | 合法与非法 `--size`；同参数重复启动                                      | 车辆数准确且全部绑定，同参数摆放计划相同；非法参数不创建窗口并以非零状态退出             |
| E02 保守选择       | 多个视域，每拍用全量位姿作参照                                           | 车身与视域相交的车辆全部被选中；只看局部时选择数严格小于全量车辆数                       |
| E03 位姿对照       | 运行一段 Tick，触发多次周期对照                                          | 选中车辆的位姿与全量结果逐值相同；输出句柄、记录序号与选择顺序对齐                       |
| E04 离开与回到视野 | 移动视域使车辆离开再返回                                                 | 离开时隐藏，Entity、句柄绑定和映射不变，未调用移除；返回当帧显示且 Transform 为最新值    |
| E05 空选择         | 视域不含任何车辆                                                         | 提取成功且批次为空，全部隐藏，交通继续推进；恢复视域后正常显示                           |
| E06 完成           | 视野内外分别有车辆跑完路线                                               | Completed 隐藏且不进入选择，绑定保留；其他车辆不受影响                                   |
| E07 整批拒绝       | 过期消费上下文、过期 placement token、失效绑定、非有限位姿               | 实体 Transform 与可见状态全部保持旧值，记录首个错误并非零退出                            |
| E08 交通无关       | 同参数运行：全量表现与多种视域轨迹                                       | 每拍比较 Tick、车辆状态和信号，完全一致；选择不改变交通结果                              |
| E09 GUI            | Windows 默认参数，分别在路口与城区镜头定 Tick 出图并平移，两种外观各一次 | 路口镜头只显示视野内车辆，平移时无闪现或残留；屏幕数字与同帧摘要一致；结论注明环境与限制 |
| E10 冻结           | 镜头移动、窗口变形的同一帧按 `F`，之后继续移动，再按一次解冻             | 选择视域与地面上的轮廓都来自冻结那一帧的机位，之后都不变；解冻当帧回到当前机位           |

E07 的上下文失效用另一世界的消费上下文制造，走现有公开路径，不新增测试钩子。
非有限位姿无法经公开路径从 Spatial 产生，因此在 Transform 转换层单独验证。

```powershell
cargo run --locked -p laneflow-bevy --example culling_extraction --features native-example
cargo run --locked --release -p laneflow-bevy --example culling_extraction --features native-example -- --size large
cargo run --locked -p laneflow-bevy --example culling_extraction --features native-example -- --camera frozen --screenshot culling-frozen.png
cargo test --locked -p laneflow-bevy --test culling_extraction_smoke
```

本矩阵不构成性能证据，也不验证修订切换（#929）、回流（#928）或停车表现（#931）。

## 18. parking_lifecycle 停车生命周期表现（#931）

### 18.1 目标与边界

`parking_lifecycle` 回答一个问题：宿主如何正确表现预留、到达、停入和离场，尤其是不把
“本批没有位姿”当作车辆已被移除。停车语义以[停车系统][parking-system]和
[Adapter API][adapter-api] §4、§8 为准，本节只冻结示例如何组合这些能力。

本例使用 `LaneFlowWorldMut` 的 `reserve_parking`、`park_vehicle`、`leave_parking` 和
`laneflow_bevy::despawn_vehicle`，不改变 Runtime、Spatial 或 Adapter 公开 API。
`cancel_parking`、`rebind_parking_route`、`spawn_parked_vehicle`、停车位搜索、快照和
修订切换不在本例范围内。

### 18.2 场景

本例要讲清的是语义，不是规模，因此场景是一条可以在一个视角内看完的环路。路网和参与者配置集
启动时由 `laneflow-compiler` 在进程内分别编译：

- 单一 canonical frame，四条车道首尾相接，约 `120 m × 60 m`，拐角是圆弧，路线沿环路重复多圈。
- 一个停车设施，含两个显式泊位 `space-a`、`space-b` 和容量为 `2` 的虚拟池，虚拟池有一个入口和
  一个出口。画面里它们是两个路边泊位和一座车库：`space-a` 在环路内侧，`space-b` 在外侧，
  不占车库出口的坡道。
- `space-b` 的入口与虚拟池出口位于同一车道且足够接近：车辆停在 `space-b` 入口时，车身与
  虚拟离场的插入位置重叠。§18.4 的离场失败由这个几何关系确定性产生。

不写文件，不新增检入制品，也不依赖 `laneflow-urban-generator`。城市 fixture 虽然带泊位，但范围
约 `1000 m × 1250 m`，单个泊位在画面中难以辨认。边和泊位序号通过稳定身份解析，不假设
插入顺序。任一步失败都以非零状态退出，不发布部分场景。

### 18.3 车辆脚本

车辆编排是一份固定脚本，只读取已提交世界状态和 Tick 计数，不含随机量，同一进程内重复
启动结果相同。脚本运行在 `LaneFlowFixedSet::Lifecycle`，每辆车每拍最多提交一次命令，因此
结果与外层帧率无关。

| 角色   | 目标      | 行为                                                                                 |
| ------ | --------- | ------------------------------------------------------------------------------------ |
| 显式车 | `space-a` | 循环执行预留、到达、停入、停留、离场，下一圈再次预留                                 |
| 虚拟车 | 虚拟池    | 同样循环；首次预留后先发起一次过早停入，首次离场由阻挡车触发失败                     |
| 阻挡车 | `space-b` | 到达后保持 `Active + Reserved`，等虚拟车首次离场被拒后才停入；之后按显式车的方式循环 |
| 移除车 | 虚拟池    | 停入虚拟池并停留后，由 typed `despawn_vehicle` 移除，宿主随后销毁其 Entity           |
| 过路车 | 无        | 两辆，始终沿环路行驶；前车停入后不再占用车道，过路车继续通过                         |

虚拟车的首次离场要等阻挡车到达后才发起，否则这条失败路径不会发生。到达只通过
`parking_arrived` 查询判定，不用距离近似。下一次预留选择路线上仍前向可达的下一个
出现记录；路线走完后不再预留，车辆按正常路径进入 Completed。

命令结果按以下规则处理，其余任何错误或意外的 `NoChange` 都使示例失败停止：

- `NotArrived`：只接受脚本发起的那一次过早停入，之后继续等待到达。
- `LeavePhysicalOverlap`、follower 安全制动拒绝：保持原状态，下一拍重试。

### 18.4 表现规则

宿主在 `PostUpdate`、`TransformSystems::Propagate` 之前，每帧用
`extract_committed_pose_batch` 提取一次全量批次，零步进帧同样运行。可见状态必须在
`VisibilitySystems::VisibilityPropagate` 之前写入，使 Transform 与可见性在同一帧生效。

可见性由 typed 状态决定，批次只提供位姿。每辆尚未移除的车逐帧读取状态、停车绑定和位姿
来源，并按下表分类：

| `VehicleStatus` | 停车绑定               | 位姿来源  | 是否在批次中 | 表现                           |
| --------------- | ---------------------- | --------- | ------------ | ------------------------------ |
| `Active`        | 无或 `Reserved`        | `Lane`    | 是           | 显示在车道上                   |
| `Parked`        | `Occupied`（显式泊位） | `Parking` | 是           | 显示在泊位上                   |
| `Parked`        | `Occupied`（虚拟池）   | 无        | 否           | 隐藏，保留映射，不写 Transform |
| `Completed`     | 无                     | 无        | 否           | 隐藏，保留映射                 |

不符合上表的组合，或来源与批次是否出现不一致，都使本帧整批不写入，记录首个结构化错误并以
非零状态退出。例如 `Active` 车辆缺席批次时不得当作隐藏处理。

各阶段的表现要求：

1. **预留：** 车辆仍由车道位姿表现。
2. **过早停入：** 虚拟车的 `park_vehicle` 返回 `NotArrived`，绑定和位姿来源不变，车辆继续
   显示。
3. **显式停入：** 同一 Entity 改由泊位位姿表现，不换实体、不重新绑定。
4. **虚拟停入：** 成功后车辆从批次缺席，实体隐藏，映射保留。隐藏只因 typed 结果，不因缺席。
5. **离场失败：** 虚拟车的 `leave_parking` 返回 `LeavePhysicalOverlap`，继续隐藏，Runtime
   状态不变。阻挡车停入后，下一拍重试成功。
6. **离场成功：** 只有批次中出现新的 `Lane` 位姿才显示，并在写入该 Transform 的同一帧显示，
   不闪现离场前的旧位置。
7. **真正移除：** 只有 `despawn_vehicle` 成功后才清除宿主记录并销毁 Entity。缺席多少帧都不
   触发移除，本例也不调用 `unbind_vehicle`。

批次提交沿用 §17.4 的整批规则：复核消费上下文与 placement token，全部转换并暂存后才写入。

### 18.5 画面与 HUD

街景用 [§20][shared-drawing] 的共用画法，画成一段街道。路边泊位由泊位的位姿和尺寸推出，路缘在这里
向外让开。虚拟池没有几何，路网里只有它在车道上的入口和出口；示例在两处之后盖一座车库，两个门洞
正对入口和出口。虚拟停入的车在入口处消失，离场时在出口处出现，画面不虚构它在楼里的位置。

已预留、还没有车的泊位填上强调色，数据取自 `parking_space_state`。两个标记分别跟着显式车和虚拟车，
被标记的车隐藏时标记一起隐藏。屏幕上平时是三个计数，例如
`0 of 2 in the garage    1 of 2 at the curb    5 on the road`；命令被拒绝后换成一句原因，停留约 4 秒，
例如 `Leave refused: a car was blocking the exit`。

每个角色的阶段、是否隐藏，和最近一次被拒绝的命令、错误种类与 Tick 写到日志里，由同帧摘要格式化。

命令行只有 §20 的共用参数和 `--help`。不提供人口或路网参数，场景只有一种。

### 18.6 验收矩阵

headless 按 §15.1 的边界，在真实 `App` 中复用同一启动、脚本和提交系统，不创建窗口或
renderer。测试可以缩短路线圈数和停留时长，这只改变规模，不另写一套脚本或提交逻辑。

| ID                   | 输入/操作                                  | 可判定的通过条件                                                                                 |
| -------------------- | ------------------------------------------ | ------------------------------------------------------------------------------------------------ |
| P01 启动             | 正常启动；非法命令行参数                   | 全部车辆绑定，泊位和设施序号解析成功；非法参数不创建窗口并以非零状态退出                         |
| P02 显式停入与离场   | 显式车完整走一轮                           | 到达时精确停在入口且速度为零；停入后 Transform 等于泊位采样位姿；Entity 不变；离场后来源回到车道 |
| P03 车道释放         | 过路车跟随显式车                           | 显式车停入后，过路车继续前进并通过该位置                                                         |
| P04 虚拟停入         | 虚拟车到达并停入                           | 从批次缺席且不可见；映射和 Entity 不变；隐藏期间 Transform 不被写入；设施计数正确                |
| P05 过早停入         | 虚拟车到达前发起 `park_vehicle`            | 返回 `NotArrived`；绑定、来源和可见状态不变                                                      |
| P06 离场失败与重试   | 阻挡车占住虚拟出口                         | 返回带阻挡车句柄的 `LeavePhysicalOverlap`；继续隐藏且状态不变；阻挡车停入后重试成功              |
| P07 离场重现         | 虚拟车离场成功                             | 同一 Entity 在写入新 Lane 位姿的同一帧可见，且 Transform 等于本批位姿                            |
| P08 缺席不等于移除   | 虚拟车连续多帧隐藏                         | 期间映射始终存在，未调用 `unbind_vehicle` 或 `despawn_vehicle`，句柄仍有效                       |
| P09 真正移除         | 移除车在虚拟池内被 `despawn_vehicle`       | 映射清除，句柄失效，Entity 销毁，设施计数释放；其他车辆不受影响                                  |
| P10 完成             | 缩短路线后全部车辆走完                     | 不再发起预留；Completed 隐藏且映射保留                                                           |
| P11 分类失败         | 把不符合 §18.4 的组合直接交给分类函数      | 全部判定失败；不写 Transform 和可见状态                                                          |
| P12 整批拒绝         | 过期消费上下文、过期 placement token       | Transform 与可见状态保持旧值，记录首个错误并非零退出                                             |
| P13 帧率无关         | 同一脚本用不同帧长驱动                     | 按 Tick 比较车辆状态、绑定和设施计数，完全一致                                                   |
| P14 同帧可见性与 HUD | 接入 Bevy 可见性传播；检查调度顺序         | 选择变化在同一帧到达 `InheritedVisibility`；反向约束使调度图成环；HUD 与同帧摘要一致             |
| P15 街景             | 由路网画出街景                             | 画出的泊位与 Spatial 采样的泊位位姿重合；车库的门洞正对虚拟池的入口和出口，坡道不与泊位重叠      |
| P16 GUI              | Windows 默认参数，在各阶段的固定 Tick 出图 | 可辨认车道、泊位状态、车库的入口和出口；车辆停放与隐藏、重现与 HUD 一致；结论注明环境与限制      |

P11 和 P12 无法或不必经过脚本主流程触发：分类失败在纯函数层验证，上下文失效沿用 §17.6 的
做法，用另一世界的消费上下文制造。

P14 的调度检查依赖 `native-example`，测试放在示例目标内。CI 只编译示例，不运行这些测试，因此 P14 由
本地运行并在 PR 中记录结果；其余 headless 用例在无该特性的 smoke 目标中运行。

```powershell
cargo run --locked -p laneflow-bevy --example parking_lifecycle --features native-example
cargo run --locked -p laneflow-bevy --example parking_lifecycle --features native-example -- --screenshot parking-lifecycle.png --at-tick 1500
cargo test --locked -p laneflow-bevy --test parking_lifecycle_smoke
cargo test --locked -p laneflow-bevy --features native-example --example parking_lifecycle
```

本矩阵不构成性能证据，也不验证修订切换（#929）、回流（#928）或选择提取（#930）。

## 19. revision_cutover 运行中修订切换（#929）

### 19.1 目标与边界

`revision_cutover` 回答一个问题：宿主如何在运行中把路网切换到另一个修订，并保持车辆身份、
丢弃旧批次、重建路面表现。切换语义以[修订切换事务][revision-cutover]、
[Adapter API][adapter-api] §9 和本文 §16 为准，本节只冻结示例如何组合这些能力。

本例演示的是同步的维护暂停式切换，不是低停顿在线热切换。不改变 Runtime、Spatial 或 Adapter
公开 API。`same_revision_restore`、在线切换、快照、停车绑定和信号程序迁移不在本例范围内。

### 19.2 场景与修订

两个修订都由 `laneflow-compiler` 在进程内编译，不写文件，不新增检入制品。稳定键相同的实体
在两个修订之间是同一实体，序号可能不同，因此边序号按稳定身份逐修订解析。车型来自安装世界时
绑定的参与者配置集，不随修订切换：

| 修订 | 内容                                                                                      |
| ---- | ----------------------------------------------------------------------------------------- |
| `R1` | 约 `120 m × 60 m` 的四边环路，拐角是圆弧，路线沿环路重复多圈                              |
| `R2` | 在 `R1` 上增加一条从环路分出、通向园区的支路，并把 `north` 边向外绕开，加长到约 `123.9 m` |

支路没有后继，不与环路汇合，避免把汇入规则带进本例。声明长度必须与中心线相符，否则目标修订
无法编译，因此改形必须同时改变长度。启动时生成 `R1 → R2` 和 `R2 → R1` 两个方向的差分制品；
内容相同的修订再次切换时，修订标识和差分字节不变，可以重复使用。任一步失败都以非零状态退出，
不发布部分场景。

### 19.3 车辆策略

- **环路车：** 4 辆，启动时生成并绑定，全程不移除。句柄、路线和 Entity 跨切换保持不变，
  `progress_mm` 也不变。路线是固定的，切换不会让它们改道驶入支路。
- **支路车：** 只存在于 `R2`，切换成功后由宿主注册路线并生成，绑定到启动时预留的代理实体。
  走完支路后进入 Completed，隐藏并保留映射。

改形边上的车辆在切换当帧跳到新几何上。这是 `progress_mm` 保持不变的直接结果，示例如实表现，
不做插值。

### 19.4 切换流程

`C` 键或命令行计划发出切换请求。切换只在 `LaneFlowOuterFrameSet::Administration` 中执行，
每个外层帧最多尝试一次，因此零步进帧也能切换，且先于本帧步进和位姿提取。

成功时，宿主在同一系统内依次完成：

1. **复核旧批次：** 上一帧保留的批次 `consumption_context_is_current` 必须返回 `false`，否则
   失败停止。旧批次只计数，不应用到实体。
2. **交付事件：** 从 `LaneFlowCutoverRecord` 读取事件批次并恰好处理一次，写入摘要。
3. **交还旧 Spatial：** 取走 `retired_spatial` 后释放，结果不进入当前表现。
4. **重建路面：** 用目标修订的 Spatial 中心线重建路面数据，并记录其修订标识。
5. **进入 `R2` 时：** 注册支路路线，生成并绑定支路车。它的起点离分叉处 `20 m`：车尾要越过支路与
   `north` 重叠的一段，否则会因车尾的位置不明确（`BranchOriginMissing`）被拒绝。

失败时，Runtime 状态、映射、路面和当前消费上下文都保持不变，世界继续推进。错误按以下规则
处理，其余任何错误都使示例失败停止：

| 错误                        | 含义                     | 宿主动作                           |
| --------------------------- | ------------------------ | ---------------------------------- |
| `UnmappableLaneEdge`        | 仍有路线引用支路         | 移除支路车和路线，下一帧重试       |
| `VehicleRevalidationFailed` | 有车越过了目标修订的边长 | 不做改动，下一帧重试，直到该车驶离 |

只要支路路线还在，回切就会失败，即使车辆已经 Completed 或已被移除。路线必须在车辆移除之后才能
删除，顺序是先 `despawn_vehicle`，再 `remove_route`。本例有意先发起一次回切，以便演示失败路径；
真实宿主应在发起前用 LFSD 预检并完成清场。移除支路车后实体不销毁，代理解除绑定并隐藏，供下次
进入 `R2` 使用。

### 19.5 停表政策

本例不暂停 `Time`，也不清 accumulator。维护耗时按普通帧时间进入下一帧的 accumulator；超过
catch-up 上限时按 Session 规则保留 backlog，记在同帧摘要里，不写到屏幕上。切换本身不推进 Tick。
这是示例声明的宿主政策，不代表所有宿主都应如此。

### 19.6 表现规则

位姿提交沿用 §17.4 的整批规则，并增加一项检查：批次头的修订标识必须与当前路面数据的修订标识
相同，否则整批不写入并失败停止。车辆可见性按以下规则确定，不符合的组合失败停止：

| `VehicleStatus` | 位姿来源 | 是否在批次中 | 表现           |
| --------------- | -------- | ------------ | -------------- |
| `Active`        | `Lane`   | 是           | 显示           |
| `Completed`     | 无       | 否           | 隐藏，保留映射 |

场景没有停车位，出现 `Parking` 来源或停车绑定都按失败处理。代理实体在没有支路车时隐藏，不参与
上表。可见状态在 `VisibilitySystems::VisibilityPropagate` 之前写入。

### 19.7 画面与 HUD

街景用 [§20][shared-drawing] 的共用画法，画成一段街道。园区的楼从一开始就在，`R1` 时没有路通过去；
切换当帧重画路面，支路和绕开的 `north` 边立即可见，楼和空地上的树不动。初始视角同时覆盖两个修订的
路面。两个标记分别跟着一辆环路车和支路车。

切换结果必须能从 HUD 直接确认。HUD 由同帧摘要格式化，平时是当前修订名、车数和成功切换次数，例如
`Roads R2    5 cars    1 switch`；回切被拒绝后换成一句原因，例如
`The old roads have no side road, so the car on it was removed first`。

修订标识前缀、世界世代、切换状态与目标修订、累计交付的事件数、已拒绝的旧批次数，和最近一次切换错误
及其 Tick 写到日志里。按键提示包括 `C` 切换路网。

除 §20 的共用参数外，命令行支持 `--cutover-at-tick T`（可重复，用于确定性出图）和 `--help`。

### 19.8 验收矩阵

headless 按 §15.1 的边界，在真实 `App` 中复用同一启动、切换和提交系统，不创建窗口或 renderer。
切换请求由测试直接写入，触发时机可以按世界状态判定。

| ID             | 输入/操作                                | 可判定的通过条件                                                                            |
| -------------- | ---------------------------------------- | ------------------------------------------------------------------------------------------- |
| R01 启动       | 正常启动；合法与非法命令行参数           | 环路车全部绑定，两个方向的差分制品有效；非法参数不创建窗口并以非零状态退出                  |
| R02 切换成功   | 行驶中从 `R1` 切到 `R2`                  | 世界修订和路面修订同帧更新；环路车句柄、Entity、路线和 `progress_mm` 不变；事件恰好交付一次 |
| R03 几何真值   | 改形边上有车时切换                       | 同帧 Transform 等于目标修订的采样位姿，且与切换前不同；未改形边上的车位置不变               |
| R04 旧批次     | 持有切换前的批次和上下文                 | 旧上下文不再有效；选择提取返回 `StalePoseSelectionContext`；旧批次未应用；计数增加          |
| R05 旧 Spatial | 切换成功                                 | `retired_spatial` 被取走并释放；此后提取使用目标修订                                        |
| R06 支路车     | 进入 `R2`                                | 支路车绑定到代理实体并驶入支路；走完后 Completed，隐藏且映射保留                            |
| R07 未清场回切 | 支路路线存在时回切                       | 返回 `UnmappableLaneEdge`；状态、路面和上下文不变，世界继续推进                             |
| R08 清场后回切 | 接 R07                                   | 依次移除车辆和路线后重试成功；代理解除绑定并隐藏，实体仍存在                                |
| R09 越长重试   | 有车越过 `120 m` 时回切                  | 返回 `VehicleRevalidationFailed`，不做额外改动；该车驶离后重试成功                          |
| R10 多次往返   | 连续多轮 `R1 → R2 → R1`                  | 每轮结果一致，世代递增，环路车身份不变，没有 Adapter 错误                                   |
| R11 零步进帧   | 帧时间为零时切换                         | 切换成功且 Tick 不变；提交的批次使用目标修订                                                |
| R12 backlog    | catch-up 超限后切换                      | 切换前后 backlog 不被清除；后续帧按规则排空                                                 |
| R13 非预期失败 | 错配目标 Spatial；批次与路面修订不一致   | 记录首个错误并非零退出；Transform、可见状态和路面保持旧值                                   |
| R14 同帧与 HUD | 接入 Bevy 可见性传播；检查调度顺序       | 可见性变化在同一帧到达 `InheritedVisibility`；反向约束使调度图成环；HUD 与同帧摘要一致      |
| R15 GUI        | Windows 默认参数，在切换前后和失败时出图 | 路面重建、支路、改形和车辆位置可辨；HUD 与同帧摘要一致；结论注明环境与限制                  |

R14 依赖 `native-example`，测试放在示例目标内。CI 只编译示例，不运行这些测试，因此 R14 由本地
运行并在 PR 中记录结果；其余 headless 用例在无该特性的 smoke 目标中运行。

```powershell
cargo run --locked -p laneflow-bevy --example revision_cutover --features native-example
cargo run --locked -p laneflow-bevy --example revision_cutover --features native-example -- --cutover-at-tick 300 --screenshot revision-cutover.png --at-tick 600
cargo test --locked -p laneflow-bevy --test revision_cutover_smoke
cargo test --locked -p laneflow-bevy --features native-example --example revision_cutover
```

本矩阵不构成性能证据，单次切换耗时不作为低停顿结论；切换规模证据由切换合同第 9 节和 #539 负责。

## 20. 示例共用的画法

各示例的街景由同一套代码画出，位于 `crates/laneflow-bevy/examples/support/`。它是示例代码，
不是 Adapter 公开 API；真实项目用自己的资产表现道路。七个示例都用它；`road_cross_section` 的路按
已发布的横断面画（§21），只用其中的外观、镜头和屏幕文字。

- `street/` 只做几何计算，输入是共享路网修订和车道宽，不认识任何具体场景。路面、路缘、
  人行道、分隔带、标线、停止线、转向箭头、等待区和信号灯位置都由车道中心线、机动路径、
  停止线和信号组推出；不写死路口形状，也不接受按场景传入的坐标。
- 路口由机动路径的首尾归成几条臂。三条臂以上画成路口，拐角的路缘跟着最外侧的转弯路径；
  后轮走在内侧，车道边线之外不够宽时，按 4.5 米的车扫过的范围让出，驶出后再用 3 米收回原位。
  两条臂的是汇入或分流，按路段画。
- 灯头跟着停止线走：每道停止线与控制它的每个信号组都有灯头显示，灯头装在路口对面，朝向来车。
  同一条路径上相连的几道停止线归同一个信号组时，共用一个灯头：越过第一道线之后，前方看到的仍是它。
  灯头记录自己管的全部停止线。
- 经过等待区的路径要过三道停止线、看两盏灯：进口与等待区入口归准入信号组，共用一盏；等待区尽头归
  放行信号组，另有一盏，两盏可以不同色。从同一条车道出发要看几盏灯时，灯下挂牌写明各管哪里：
  箭头指去向，箭头前有一道横线的只放行到等待区。灯一律是圆灯，不表示放行是否受保护。
- 数据里不是路口、只是一条车道后面接着几条的分岔，也在各条去路彼此分开之前画成路口，中间收成圆头。
  显式泊位由位姿和尺寸推出，路缘在这里让开。
- 示例可以指定地标：楼的位置、大小和门洞。路缘在门洞前断开，铺一条坡道通进去。只有车库和园区
  用到它。
- `stage/` 把街景交给 Bevy：深浅两种外观、镜头、日光、信号灯、车辆模型和屏幕文字。
  灯色每帧读取 `committed_signal_groups()`。车辆实体的 Transform 仍由宿主按批提交，舞台只在
  它的子实体上推算车身朝向：LaneFlow 给出前保险杠的位置与车道方向，车身绕后轴转。
  镜头拉远时车以前保险杠为准画大一些，最多约 1.3 倍，才看得见；拐角为车身让出过位置的路网（信号走廊）
  里始终按原尺寸画，否则车身又会越过路缘。
- 摆放车辆、标记和标线的系统归入同一组，排在宿主提交位姿之后、Bevy 传递位置与可见性和上传网格
  之前，因此画面与屏幕文字说的是同一帧。加上相反的约束，调度图必须成环，由各示例的测试核对。
- 跟车时镜头在车后上方、顺着路看，随车转弯缓慢转过去，路边的楼因此不会长时间挡住这辆车；
  拖动平移后不再跟随。
- 车辆模型与官网首页共用 `site/src/assets/vehicles.bin`。楼和树是陪衬，位置由固定种子算出，
  不来自路网，也不影响交通；画面里有颜色的只有车辆、信号灯和诊断标记。
- 屏幕上最多三个数字或一句话，加一行按键提示；诊断写到日志里。
- 各示例的外观与定时出图参数一致：`--look light|dark`、`--screenshot PATH`、`--at-tick T`。
  `road_cross_section` 没有交通，不接受 `--at-tick`。
  七个示例出图都经过同一步：左上角的文字与这一帧的数据一致才存图；核对不过或图片没有存成，进程都
  以非零状态退出。缺参数、重复或未知参数在创建窗口之前失败。
- `--record DIR` 与 `--ticks A..B` 逐帧存图，供官网的录屏使用：每 2 拍一张，即每秒 31.25 张，时间由录制
  给出，不读时钟；`--press T:KEY` 在指定 Tick 替访客按键，可以重复。画面上没有文字，不能与定时出图同时使用。
  按键的 Tick 须是存图的 Tick，目录须是新的或空的，否则在创建窗口之前失败。录制方法见[官网的站点说明][site-readme]。

`street_drawing` 用各示例的路网检验同一套画法：连通城区、复杂路口、信号走廊、`quickstart` 的
小路口、停车的街道，以及切换前后的两个修订。

- 全部车道中心线两侧各 1 米以内都在路面上，不压路缘和分隔带。
- 一辆 4.5 米的车开过全部机动路径，每走 1 米检查一次车身（不含后视镜），按原尺寸和远看时最大的尺寸
  各查一遍，都在路面上，包括信号走廊半径只有 5.25 米的右转。
- 路缘外面都接着人行道。
- 路口和臂的数量与路网一致；从全部机动门取出停止线与信号组，每一对都恰好由一个灯头管。
- 路面标线都落在路面上；陪衬不占道路，且每次结果相同。

`junction_debug_smoke` 另让四辆车在复杂路口跑 90 秒：车越过停止线时，那道停止线必须有灯，
且至少一盏不是红的；待转车依次越过三道停止线，只看管它的那一盏。

```powershell
cargo test --locked -p laneflow-bevy --test street_drawing
```

## 21. road_cross_section 横断面的边界

`road_cross_section` 回答一个问题：车道、设施带和护栏的边界从哪里读。横断面在源头声明一次，编译后随
路网一起发布；宿主用 `LaneFlowRoadSurface::bind` 绑定一条走廊，按站位取回每条带的左右两边、命名边界的
位置和它的载荷。车道中心线不参与，因此修订可以没有 Spatial。

示例自带一段双向四车道的弯道，启动时用 LFRE 编制接口声明：两侧人行道、宽度沿路变化的中央分隔带、
绿化带、路缘，弯道外侧 18 节护栏，和由允许变道转为禁止变道的标线。路面、路缘、护栏和标线全部按取回的
数据画，允许变道画虚线，禁止变道画实线。一条剖线横切整条路，在每条边界上立一根标杆，用左右方向键
移动；屏幕上是剖线的位置，和这一处车道与设施带各自的总宽。每条带两端的边界和每段命名边界的载荷写到
日志里。

命令行支持 `--network FILE`（带完整横断面的 LFCA）、`--corridor N`、`--frame N`、`--look`、`--screenshot`
和 `--help`。不指定走廊时取第一条有完整横断面的走廊。

同名的无窗口测试验证：相邻的带在每个站位共用同一条边，宽度收到零时也不留缝；护栏的位置、长度和高度
与声明一致；示例自带的路在各站位的剖线都落在边界上；修订、框架不符时拒绝绑定。

```powershell
cargo run --locked -p laneflow-bevy --example road_cross_section --features native-example
cargo test --locked -p laneflow-bevy --test road_cross_section
```

[site-readme]: ../../site/README.md
[issue-285]: https://github.com/illusion-tech/laneflow/issues/285
[issue-475]: https://github.com/illusion-tech/laneflow/issues/475
[corridor-population]: signalized-corridor-population.md
[committed-pose-extraction]: committed-pose-extraction.md
[parking-system]: parking-system.md
[adapter-api]: adapter-api.md
[revision-cutover]: traffic-runtime-revision-cutover.md
[bevy-sealed-extraction]: #16-修订绑定生命周期与维护暂停式切换534
[performance-baseline]: core-runtime-performance-baseline.md
[shared-drawing]: #20-示例共用的画法
