+++
schema_version = 1
id = "design-signalized-corridor-population"
kind = "design"
status = "accepted"
revised_date = "2026-12-31"
summary = "定义信号化走廊人口与车辆回流。"
scope = "信号化走廊目录 0.5 的车型绑定、50 至 200 车人口和回流策略。宿主负责计划与生命周期，遵循 ADR 0016。"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/203", "https://github.com/illusion-tech/laneflow/issues/475", "https://github.com/illusion-tech/laneflow/issues/1904"]
related = ["adr-0016", "adr-0036", "design-bevy-reference-adapter", "design-example-scenarios", "design-participant-profile-set", "design-signalized-corridor-protected-turning", "design-traffic-runtime-right-of-way-policy", "design-traffic-runtime-shared-consumption"]
+++

# Signalized Corridor Population

<a id="applicability"></a>
## 适用边界与依据

本文包含 Runtime 完成路线后的回流设计。

按 [#1904][issue-1904] 与 [ADR 0036][adr-0036]，人口计划保存路网修订标识、策略选择和配置集标识。
三项都与世界一致才可使用，见[参与者配置集与设计车辆][participant-profile-set] §5.6。

关联文档：

- [`example-scenarios.md`][example-scenarios]
- [`signalized-corridor-protected-turning.md`][protected-turning]
- [`../adr/0016-scenario-population-and-recycle-lifecycle-authority.md`][adr-0016]
- [`traffic-runtime-shared-consumption.md`][shared-consumption]
- [`traffic-runtime-right-of-way-policy.md`][right-of-way]
- [`bevy-reference-adapter.md`][bevy-adapter]

## 1. 边界与依赖

`laneflow-scenario` 是可选、引擎无关的 reference policy crate。依赖方向固定为：

```text
laneflow-corridor-generator -> laneflow-scenario
  -> laneflow-compiler（Identity v1 派生）
  -> laneflow-static-network（共享路网修订与受检参与者配置集）
  -> laneflow-runtime（TrafficWorld 生命周期命令）
```

generator 只复用 scenario crate 公开的 catalog wire DTO；scenario crate 不读取文件系统，不依赖 Spatial、Bevy 或其他 Engine Adapter。Runtime、Adapter 和宿主游戏都不反向依赖 scenario crate。城市游戏可以用自己的 policy 完全替代本实现。

本 crate 拥有：

- `50..=200` 目标 logical population 与默认值 `100`；
- caller 提供的 `u64 seed` 与默认值 `0`；
- corridor catalog 的 closed TOML shape、语义校验和规范顺序；
- 初始 slot permutation、completion 顺序消费、portal/lane 抽样和 blocked retry；
- logical slot 到当前 `VehicleHandle` 的 caller-owned 映射。

本 crate 不拥有：

- `TrafficWorld` 占用/跟车实现或 replacement transaction 本体；
- Entity、Transform、模型、UI 或 outer-frame 时间；
- Traffic/Spatial/Manifest 的加载路径和持久化格式；
- 通用人口 controller 或面向任意路网的路径搜索。

## 2. 两阶段启动

启动使用 catalog `bind`、`CorridorPopulationPrepare::prepare` 与 controller `bind`：

1. 宿主从 LFCA 构建共享路网修订，从 LFPS 读取受检参与者配置集，解析 catalog 0.5。
2. `bind(&catalog, &revision, &profiles)` 校验目录、配置集标识和策略选择，
   在修订的身份索引中解析边键，在配置集中解析车型。此时尚未创建世界或路线句柄。
   宿主改用自己的配置集时，先把目录的 `profile_set_id` 改为它的标识，再调用 `bind_with_profiles`
   并列出要使用的车型键；路网与路线不变。
3. `CorridorPopulationPrepare::prepare` 校验配置、目录绑定与车型，执行一次确定性 Fisher–Yates。
   `prepare_mixed` 接受多款车与各自的权重，每款车只能出现一次，其余相同。
   每份 `CorridorVehiclePlan` 都保存 `NetworkRevisionId`、`WorldPolicySelection` 和 `ParticipantProfileSetId`。
4. 宿主将同一修订、受检配置集和目录中的 `policy_selection` 显式传入 `TrafficWorld::install`。
5. caller 在同一个世界调用 `spawn_initial_vehicles`。计划已经取走时，它在注册路线
   之前拒绝。注册成功后，外部传入的计划在第一辆生成前必须与 prepare 的 slot 条数、
   顺序、修订、策略、配置集标识和身份一致，否则整批拒绝，不改速度。计划初速在准备时是
   `min(desiredSpeed, 边限速)`。这个速度若过不了当前停车、前方降速或前后车的这一拍
   检查，就按 1 m/s 往下降，直到放得进。位置和路线不改。降下来的速度同时写回调用方
   交出的计划、prepare 的 slot，以及还没取走的 `initial_vehicles`。`bind` 只比较
   世界里的车速和 slot，不读调用方另外保存的原速副本。预检通过也不表示第一辆一定
   放得进；第一辆失败时世界里还没有这批车；
6. population bind 必须发生在 tick 0，校验世界修订、策略、配置集标识和所有 vehicle、route、
   profile identity；全部一致后，controller 才进入 `Running = target, Pending = 0`。

`RouteHandle` 与 `VehicleHandle` 是世界局部句柄。宿主必须维持 controller 与世界的
一对一绑定；同一修订上的第二个世界仍须独立注册、生成和绑定，不能复用句柄。
修订、策略与配置集标识不表示世界实例身份，当前 API 不提供或校验不透明安装令牌。

`take_initial_vehicles` 是一次性转移。`admit_initial_plans` 在第一辆生成前核对完整计划，以及已注册路线的条数和每条路线的边序列。条数、顺序、修订、策略、配置集标识、身份或路线对不上时直接拒绝，不生成、不改速度。中途有一辆放不进时，按相反顺序撤已经放进去的车。车都撤掉，才把计划、slot 和还拿着的 `initial_vehicles` 改回调用前；还留着车时这三处保持已经写下的降速，错误与“世界已经空了”分开，调用方不能按空世界重试。`admit_initial_plans` 不撤调用方自己注册的路线。`spawn_initial_vehicles` 只撤它这次注册成功的路线，而且要等车都撤掉之后；撤路线没完成时也不假装路线已经没了。`install_routes` 自己注册到一半失败时，由它内部撤，`spawn_initial_vehicles` 不再撤一次。bind 发现任一缺失、stale、route/profile/status/progress 不一致时，启动整体失败，不进入首个 step；bind 不撤已经生成的车，也不改速度、不撤路线。

## 3. Catalog 契约

catalog version 固定为 `0.5`，拒绝其他版本。必须精确包含：

- 顶层 `profile_set_id` 必须是配置集标识的 64 位小写十六进制字符串，与受检 LFPS 重算的标识相同。
  该标识不等同于文件摘要。只增删闲置车型也要重新生成目录、解析序号和准备计划。
- 顶层 `policy_selection` 闭合选择，不能省略、使用未知 kind 或增加未知字段；
- 文档化顺序中的 6 个 portal；
- 每个 portal 的 ordered PortalLane：主干道 portal 各 3 条、次干道 portal 各 2 条；
- 每条 PortalLane 的共享 entry SpawnSlot 与至少一个正权重 RouteChoice；
- 全部 28 条路线：`route_id`、出口 portal、非空有序 `laneEdgeKey` 序列（允许同一
  边多次出现）；bind 经身份索引解析序号后 `register_route`（ADR 0029）；
- 全部 28 条路线到 exit portal 的唯一 cross-reference；
- 至少 200 个 route-independent physical SpawnSlot。

受保护走廊使用生成器显式声明的 `protected-entry` 策略，TOML 形状为：

```toml
catalog_version = "0.5"
profile_set_id = "f71970d646c3ac1e42590ec859f301b699e650b07a153b627830fa496926758f"

[policy_selection]
kind = "pinned"
policy = "lfid1_right-of-way-policy-set_ca2119927067c9918fce95996b8b5792"
```

`pinned` 的 `policy` 必须是规范 `RightOfWayPolicySetId` 字符串，且该策略必须存在于
绑定的共享静态路网中。另一合法形状为 `[policy_selection]` 下仅含
`kind = "not_required"`；只有共享静态路网不含 Gate、ConflictZone、ParticipantStream 时
才可使用，因此不能用于受保护走廊。没有默认策略或安装后的策略 setter。
策略身份不要求真实公历日期，宿主可以是游戏、数字孪生或其他仿真产品。

normalize 必须拒绝未知或重复 portal/route/slot、lane count/index 不一致、空 route
choice、零权重或 weight sum overflow、重复 choice、dangling Traffic route、相同
entry/exit portal、slot portal/lane/edge occurrence 不一致、非有限或越界 progress、
重复物理位置及非法共享 entry slot。

原始 TOML 中 portal、lane、route choice、route cross-reference 和 slot 的排列不是
runtime authority。normalize 后 portal 使用文档顺序，lane 使用 lane index，路线
使用 catalog 文档化的 28 条路线表顺序，route choice 按该路线表顺序规范化，
physical slot 使用
`(portal, lane, route edge occurrence, edge progress, slot ID)`；同一语义 catalog 的
原始重排必须得到相同结果。

## 4. Replay 与初始人口

PRNG 使用 `example-scenarios.md` 冻结的 SplitMix64 和 rejection sampling。初始 permutation 与所有回流 draw 共享一个 controller-owned state；不使用 thread RNG、hash iteration、文件系统顺序或 ECS iteration。

Runtime 没有 external ID 字符串。`prepare` 对完整规范 physical slot catalog 执行从末尾
到开头的 Fisher–Yates 后取前 N 个 slot，再按 logical slot 顺序对其 PortalLane 执行一次
weighted RouteChoice draw。单 choice 也必须使用原始正整数 weight 作为 `uniform` bound，
不能跳过 draw。

混合车流在全部位置与 Route 抽完之后，再按 logical slot 顺序各抽一次车型，因此同一 seed 下的位置与路线不随
车型的组成改变；只有一款车时不抽，PRNG state 与单一车型相同。车型在 logical slot 上固定，回流的新车沿用同一款，
车流的组成因此始终不变。每个 initial slot 与每条 route 的共享 entry slot 都派生
`min(VehicleProfile.desiredSpeed, spawn edge speedLimit)` 作为计划初速，其中车型取该 slot 的车型；没有
speed-limit authority 时启动失败。放进世界时，若这个初速过不了新生成的当前停车、
前方降速或前后车检查，就按 1 m/s 降低到仍能通过的速度。不改的是位置和路线；slot
记下的初速改成放进世界的速度。车都撤掉之后，计划初速才回到调用前的
`min(desiredSpeed, 边限速)`。50、100、200 三种目标人口都必须通过同 seed
整批 golden、初速度上限/正值、no-overlap spawn 和 tick-0 bind 验证。

## 5. Fixed-step lifecycle

controller 只消费 caller 传入的已提交 `TrafficWorld`，不主动驱动 step：

```text
apply pending lifecycle commands
  -> TrafficWorld fixed step
  -> consume ordered Completed vehicles
  -> enqueue frozen plans for next lifecycle boundary
```

`consume_world` 与 `pending_spawn_input` 先校验传入世界的 `NetworkRevisionId`、
`WorldPolicySelection` 和 `ParticipantProfileSetId` 均与目录绑定一致。`apply_pending` 对宿主显式传入的
同一组上下文执行相同校验。同一修订上的不同策略或不同配置集均须拒绝；拒绝发生在
消费 completion、修改队列或调用 host callback 之前。世界实例与局部句柄的对应
关系仍由宿主保证（见两阶段启动）。
`consume_world` 再要求恰好消费上一拍之后的那一拍（`last_consumed_tick + 1`），并以先验证、后提交的方式处理整个 completion batch。跳过中间 tick 或同一拍重复消费都失败。Running 句柄若已从 world 消失，视为「先消失再生成」契约失败。每个 completion 必须满足：

- vehicle 属于一个 `Running` logical slot，状态为 `Completed`，且同一 batch 不重复；world 中未跟踪的 Completed 车辆同样使整个 batch 失败；
- route handle 等于该 logical slot 当前 route；
- route edge occurrence 精确等于该 route 末端。

任一校验失败时，batch 不更新 logical state、PRNG、pending queue 或 last consumed tick。

验证通过后按已提交世界的 `live_vehicles()` 稳定顺序处理；这里不是 Bevy outer-frame
事件聚合。每个完成车辆固定消费三个 logical draw site：
先从排除原出口的 5 个 portal 中均匀抽取目标 portal，再从目标 portal 的 2 或 3 条
PortalLane 中均匀抽取 lane，最后按该 lane 完整、规范化的正整数权重 cumulative
选择 Route。它不对全部 28 条 Route 直接均匀抽样。

pending plan 冻结抽中的 portal lane、目标 route 及其 entry edge 正常行驶初速度。入口 overlap 返回
`Blocked` 时不改 plan、不消耗 PRNG、不降速重试；成功 replacement 后仍由 `TrafficWorld::step`
在首个 fixed tick 合并 leader、SignalStop、speed limit 与 no-overlap 约束。

## 6. Pending 与 host transaction

每个 logical slot 只有两种状态：

```text
Running(vehicle, route)
Pending(old, frozen route plan)
```

`apply_pending(network_revision, policy_selection, profile_set_id, callback)` 的前三个参数
必须取自即将执行替换的世界。三项都与目录匹配后才开始处理 FIFO。
可复制上下文避免借用世界时与可变替换回调冲突，但不能证明回调实际
使用哪个世界；宿主必须把上下文与 callback 绑定到同一个世界。caller 可把同一
`VehicleSpawnInput` 交给 `TrafficWorld` 或 Adapter 的 typed transaction，并将结果映射为：

- `Replaced(old, new)`：controller 以 new handle 原子轮换 logical identity，回到 Running；
- `Blocked(old, blocker, ...)`：保留 old 与 frozen plan，移动到 FIFO 队尾；
- `Retryable`：当前停车约束或前后车暂时不能接纳。保留 old 与 frozen plan，移动到 FIFO 队尾，计入 `blocked`，不 draw、不改 plan、不降速；
- fatal host error：包括降不到前方限速。冻住的计划原样再试不会成功，须降低初速或更换输入。恢复当前 slot 到 FIFO 队首并返回 host error；
- identity 不一致或 new handle 已被跟踪：返回 policy contract error。

一个 lifecycle boundary 只尝试进入 boundary 时已存在的 pending 数量，因此每个 plan 最多尝试一次。`Blocked` 和 `Retryable` 都不 draw、不改 plan，且不会阻止其他 pending plan。

上下文预检失败不会调用 callback；typed replacement 失败不修改该次调用前的世界，
但同一 boundary 中前序成功替换不会回滚。
callback 返回成功后才发现 old/new identity 不一致时，宿主世界可能已经改变；不能
把 policy error 当成整批原子失败，也不能按旧句柄自动重试。具体宿主的失败停止由
调用方负责。`corridor_traffic` 的设计选择是报告并终止，不自动降速或改变冻结计划；
其 Bevy outcome 转换、逐 set 守卫和验收见
[Bevy 设计 §13][bevy-adapter-lifecycle]。

## 7. 有界状态与分配

controller 在 bind 时按目标人口预留所有 steady containers。completion validation 使用复用的 slot-index/seen scratch；pending 使用有界 FIFO；logical state、plan 和 PRNG state 都是定长数据。

下列已预热 steady path 必须保持零分配：

- 无 completion 的 ordered step；
- completion batch 校验与提交；
- blocked retry；
- 成功 logical identity rotation（新 `VehicleHandle`）。

200 车持续运行不得产生无界 queue、history 或 retained capacity 增长。一轮轮换计一次成功 `Replaced`；`Blocked` 不计入。默认 CI 覆盖 50 车与 200 车的短容量 soak，以及独立 headless world 上同一 per-tick 链（`apply_pending` → `step` → `consume_world`）的确定性对拍。这不替代 Bevy outer-frame accumulator / `max_catch_up_steps` 调度测试；把多拍 `step` 叠在一次 `consume_world` 之前必须失败。完整 10,000 次成功 replace 由 `#[ignore]` 测试承担，复现：

```powershell
cargo test --offline -p laneflow-scenario --test signalized_corridor_population soak_50_cars_10000_replacements -- --ignored --exact
```

宿主 HUD 读取 `counts()`，不通过分配式 `pending_vehicles()` 重建人口；后者只用于
测试/诊断明细。新增 Bevy 实例的有界持续运行和回放必须单独取证，不能沿用上述
headless world 结果；目标矩阵见 [Bevy 设计 §15][bevy-adapter-acceptance]。

## 8. Replay 与兼容性

catalog 0.5 的配置集标识、策略选择、规范顺序、每条路线的有序边键、SplitMix64 算法、physical-slot
Fisher–Yates、initial weighted route draw、混合车流的车型 draw、completion 的 portal/lane/route draw
order、raw weights、initial ID 和 batch permutation 共同构成 current replay
contract。blocked retry 不 draw、不改变 frozen plan。修改其中任一项必须通过新的
设计/迁移决策，不能作为无说明的内部重构。

目录只接受现行结构，顶层须同时指定配置集标识和策略选择。增删闲置车型后，
在另一份目录中按稳定标识重建计划。相同逻辑输入应有相同的结果、事件、错误和逐拍状态摘要。
对拍整段精确回放仍须核对配置集标识。控制器通过
`TrafficWorld::replace_completed_vehicle` 与 Adapter typed 换绑交付回流。人口政策不写入 `step`。

## 9. 当时 catalog 0.2 实现（历史；现行契约为 0.5）

#190 在不改变 caller-owned lifecycle、ordered completion、bounded state 与 blocked
retry authority 的前提下，已按 #196 clean-break 实现：

- Portal 拥有 ordered PortalLane；
- PortalLane 引用共享 entry SpawnSlot，并拥有 weighted full RouteChoice；
- completion 固定调用 portal、lane、route 三个 logical bounded draw site；
  每个 site 保留既有 rejection sampling，固定的是调用点与顺序；
- route site 对所有 PortalLane 统一调用 `uniform(totalPositiveWeight)`；单一
  RouteChoice 也以其正整数 raw weight 为 bound，必然选中唯一 Route，但不得改用
  `uniform(1)`、跳过 draw 或预先约分权重；
- 初始化先做 physical-slot Fisher–Yates，再按 logical slot order 为每个 slot
  消费一次 Route draw；
- SpawnSlot 不再拥有单一 Route，多条 Route 可共享同一 PortalLane entry slot；
- 默认 pitch 为 10 m，只在真实 portal approach edges 上生成 physical slots。

完整 28 Route、weights、catalog 0.2 ownership 与 golden draw order 见
[`signalized-corridor-protected-turning.md`][protected-turning]。

[example-scenarios]: example-scenarios.md
[protected-turning]: signalized-corridor-protected-turning.md
[adr-0016]: ../adr/0016-scenario-population-and-recycle-lifecycle-authority.md
[shared-consumption]: traffic-runtime-shared-consumption.md
[right-of-way]: traffic-runtime-right-of-way-policy.md
[bevy-adapter]: bevy-reference-adapter.md
[bevy-adapter-lifecycle]: bevy-reference-adapter.md#13-corridor_traffic-宿主生命周期
[bevy-adapter-acceptance]: bevy-reference-adapter.md#15-corridor_traffic-验收矩阵
[issue-1904]: https://github.com/illusion-tech/laneflow/issues/1904
[adr-0036]: ../adr/0036-participant-profile-set-and-road-design-vehicle.md
[participant-profile-set]: participant-profile-set.md
