# laneflow-runtime

LaneFlow 交通运行时。`TrafficWorld` 是当前唯一的可运行交通世界，现只实现道路机动车。

## 职责与边界

世界安装时绑定 `Arc<SharedNetworkRevision>` 和 `Arc<CheckedParticipantProfileSet>`。两份不可变对象分别共享，每个世界单独保存类别对应表、搜索上界及叠放间距。热路径借用共享修订里的静态数据，并读取本世界已经提交的表。路线、车辆、信号遵守、等待区与冲突区裁决、停车和固定步进都在这里。出行需求、出发计划和路线选择策略不在 `step` 里产生。

本 crate 的生产依赖不包括 Spatial、编译器、Serde、文件系统或引擎。位姿采样由宿主另接 `laneflow-spatial`。展示和实体生命周期由 Adapter 负责。

## 最小使用入口

从源码检出仓库后，直接运行无窗口示例：

```powershell
cargo run --locked -p laneflow-runtime --example headless
```

该程序检查检入走廊 LFCA 和 LFPS、省略 Spatial 保留数据、在安装前认证共享修订（只有 `Pass` 才安装）、按 catalog 的 portal 入口注册一条路线并生成一辆车，再以 16 毫秒固定步进，最后导出 Full 观测。它不启动持续人口控制器。步骤、实跑输出和失败分类见[从源码接入无窗口交通运行时][source-integration]。

宿主用 `WorldConfig::try_new(WorldConfigInput { … })` 构造交通配置，再用
`TrafficWorld::install(WorldInstallInput { … })` 按字段指定修订、受检参与者配置集、交通配置、执行配置、
已提交来源、`WorldId` 和路权策略。

`TrafficWorld::profiles` 提供当前绑定的车型和类别，`profile_set_id` 返回配置集标识。
`restore_lfrs` 要求同一修订和内容相同的全部在用车型。精确回放前还要调用
`RestoredSnapshot::check_replay_profiles` 核对整份配置集标识。

借道世界在 `WorldInstallInput` 中选定固定路权策略，以
`with_borrowed_network` 绑定同根的发布或重编结果，然后安装。冷恢复和换根也要交付
该版依据。编制器不进入运行时依赖。跨版时，已登记的横移窗口另需两版重编来源。
运行时会报告信号窗口超时，冲突保护持续到实际清尾。发布和重编入口均不传递清空时间
声明。即使编制侧 `Trial::verify_timing` 通过，只要有适用窗口和可进入的车型，
`TrafficWorld::verify_clearance_timing` 仍返回 `ClearanceError::Missing`。没有适用
窗口时的成功也不提供清空时间保证。需要时由宿主独立核验配时，仿真可照常运行。

## 主要约束与限制

- 发布来源在安装时严格核对 `NetworkRevisionId`。digest / length 不同只用于来源审计，不是拒绝条件。编辑来源的差异基线则必须与 origin 的 LFCA digest / length 对应。
- `WorldPolicySelection::NotRequired` 仅当整个共享修订没有 `ManeuverGate`、`ConflictZone` 和 `ParticipantStream` 时合法。走廊 catalog 必须使用 `Pinned`。没有默认策略，也没有安装后的 setter。
- `fixed_delta_time_ms` 必须落在 `4..=1000`，并且与信号相位对齐。检入走廊使用 16 毫秒。
- 四个容量是车辆、路线、路线边出现记录和路线冲突出现记录。它们进入快照和逻辑摘要。worker 数另由 `ExecutionConfig` 指定，不进入快照。
- 新观测 session 的第一次导出必须是 Full。观测从当前已提交状态计算；失败不推进 session。
- 生命周期命令只在两次 `step` 之间调用。命令失败不留下半条路线或半辆车。
- `TrafficWorld::bind_route_handoffs` 为同一候选路线绑定一个或多个窗口。`preview_route_handoff_at` 按出现下标和车型试算。`sample_after_travel` 定位拍末的前杠和两侧车体，`preview_route_handoff_traffic` 可查询此时两侧的当前占用。`preview_route_handoff_approaches` 按整段后轴行程检查连续扫过范围及其他车辆能否安全停车，已在换道的车辆按已选轨迹核对。[路线试算合同][route-handoff]
- 执行 panic 不是可恢复的 `StepError`。世界因此失效后，只能销毁并重建，不能继续查询或发命令。
- dev-dependencies 已经启用 `laneflow-static-network` 的 `attestation-fixtures`，供其他测试使用。无窗口示例不调用这些测试入口。

登记窗口内的动态换道、停车、快照和修订切换的拒绝条件见能力页与对应合同，不在这里列账。

要预检一次动态横移能以多快的速度通过路侧实体，可在两拍之间调用
`TrafficWorld::preview_route_handoff_speed_plan`。调用方用 `HandoffDrivingConfig`
指定净空与速度控制点、几何分段跨度和行程精度。成功的计划按后轴实际三维行程
列出局部限速。在后续试算中，`preview_braking_step` 读取整数毫米的后轴累计行程、
当前车速和纵向控制提出的拍末车速，给出符合车型服务制动能力的拍末车速与本拍
行程的整数毫米上界。后轴位置只有上下界时用 `preview_braking_step_in`，以靠前的位置检查
来得及制动，以靠后的位置确认车尾已经离开。预检结果的 `motion` 区分整拍梯形运动与
按车型服务减速度拍内停稳。可能越过候选终点时，`NeedsContinuation` 携带受当前候选
限制的整拍提案和向下取整到毫米的最小剩余行程，调用方仍须验证后继上的速度与位移才能提交。
准备计划的几何工作只需执行一次，计划本身可多次查询。正式步进通过 `RouteRegisterInput::with_handoffs` 登记窗口。`WorldConfig::with_handoff_driving` 为世界指定净空驾驶配置，`step_with_route_handoffs` 接收当拍申请；后续普通 `step` 继续执行已提交横移。

## 示例与验证

```powershell
cargo run --locked -p laneflow-runtime --example headless
cargo test --locked -p laneflow-runtime --test headless_smoke
```

`headless_smoke` 与上面的示例是同一个 `examples/headless.rs`，由集成测试目标执行其中的断言。它检查受检构建、安装前修订认证通过且认证失败时不安装、Pinned 策略、来源修订、一条路线与一辆车、64 步后的精确时间、车辆位移，以及错误步长和首次 Delta 都不提交。

## 深入阅读

- [从源码接入无窗口交通运行时][source-integration]
- [当前能力与限制][capabilities]
- [共享静态路网消费][shared-consumption]
- [执行配置][execution-config]
- [并行执行][parallel-execution]
- [观测与 Routing][routing-integration]
- [运行时快照][runtime-snapshot]
- [修订切换][revision-cutover]

[source-integration]: ../../docs/guides/source-integration.md
[capabilities]: ../../docs/reference/capabilities.md
[shared-consumption]: ../../docs/design/traffic-runtime-shared-consumption.md
[execution-config]: ../../docs/design/traffic-runtime-execution-config.md
[parallel-execution]: ../../docs/design/traffic-runtime-parallel-execution.md
[routing-integration]: ../../docs/design/traffic-observation-and-routing-integration.md
[route-handoff]: ../../docs/design/route-system.md#候选路线的横向交接试算
[runtime-snapshot]: ../../docs/design/traffic-runtime-snapshot.md
[revision-cutover]: ../../docs/design/traffic-runtime-revision-cutover.md
