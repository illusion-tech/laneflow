# laneflow-static-network

`laneflow-static-network` 把受检 LFCA 建成进程内、不可变、可由多个世界共享的 `SharedNetworkRevision`。

## 职责与边界

`CheckedParticipantProfileSet::read` 独立读取 LFPS，按规范顺序保留连续车型表，与路网修订分别共享。
宿主通过 `attest` 传入可信字节与独立的长度、摘要及标识，重建配置集并逐行核对，含闲置车型。
`ResolvedVehicleProfiles::bind` 逐车型解析目标修订中的参与者类别。每次绑定独立持有类别序号表，
共享同一份车型参数。缺失类别时返回车型和类别的稳定标识。绑定时按实际路线核对尺寸，也可以先做[车型尺寸试算][vehicle-fit]。

路网修订的构建输入只有 `CheckedCanonicalNetworkInput`。成功后的修订拥有 Traffic、Identity、Planning Hints、Conflict、Policy，以及按调用选项保留的 Spatial。调用方保存 `Arc<SharedNetworkRevision>`。修订不借用 LFCA 字节。

本 crate 不定义静态镜像文件、ABI、缓存或存档，不依赖编译器、交通运行时、Adapter 或文件系统。最终 worker 数、世界种子和运行时快照都不写入共享修订。

只读试算可以用 `vehicle::MeasurementBudget` 统筹轮迹、扫过和分段求高。
`initial_geometry` 先按整程核对，投影未证时尝试定位可区分的两个根。`in_window`
限定原行程的参数范围，并可限定求根站位。每次局部投影仍检查原同层域内被裁去的区间。
窗口共用总工作额度和取消信号。运行时的 `vehicle_geometry` 仍查完整候选。
`ReferenceSection::surface_gap` 在原同层投影域内核对实际车身点，返回竖直高差的整段界与中点界。
`ReferenceSection::controlled` 在同一轨迹参数上重建线性调姿后的刚体，核对轮迹、转向与速率。
`adjustment_box` 只在一个位置包围整组调整，供核对必经点使用。车道边的有向起讫切点由
`SharedStationMapping::edge_stations_mm` 读取。车型约束、整程衔接和报告由下游的[车辆通过性分析包][passability]处理。

编制分析还可用 `vehicle::road_region` 取得完整走廊及其实体的三维外包，用
`vehicle::compare_road` 核对稳定身份、同层投影域、路幅、支承、边界和查找布局。
`vehicle::travel_region` 接收从原起点量起的行程毫米闭区间和共用的 `MeasurementBudget`，
与 `vehicle::guardrail_region` 的结果核对水平分离。反向行驶按原站位递减，横移保留整程界。
`GeometryReport::resolve_names` 只把具名边界的字符串改借自目标修订。
整程输入、受影响范围和复用决定由分析包独立核对。

## 最小使用入口

```text
check_canonical_network_input → build_shared_network_revision → Arc<SharedNetworkRevision>
```

无窗口示例使用 `SpatialBuildOption::Omit`，用 `attest_published_shared_network_revision` 认证得到的修订，只有 `Pass` 才交给 `TrafficWorld::install`。完整命令和实跑输出见[从源码接入无窗口交通运行时][source-integration]。

借道右转的只读资产用 `borrowed_network::build_published`，由宿主按资产键提供 LFCA 和
LFBG 各自独立的预期长度与摘要。可编辑世界从完整生成输入重编后调用
`borrowed_network::build_recompiled`，核对模块、三件套和几何结果。保留返回的
`BorrowedNetwork` 供世界绑定。单独读回 LFCA 不能创建可行驶的借道路网。

## 主要约束与限制

- 宿主静态选路时调用 `revision.traffic().route_steps(from, class, body)`。先返回普通后继，再返回带路径序号和借用边序列的完整路口机动。类别与车体尺寸可独立过滤，两项均为 `None` 时只看拓扑。宿主决定搜索、成本与横向交接。
- `SpatialBuildOption::Omit` 仍检查几何连通，但不保留 Spatial 载荷。`RetainAvailable` 在 LFCA 带有空间载荷时把它留在修订里。没有 Spatial component 时，`SpatialSession::bind` 返回 `Ok(None)`。
- `station_mapping().in_station_range(...)` 接受走廊、从小到大排列的局部站位闭区间（毫米）和目标车道，按行驶方向给出每条候选边的进度范围（毫米）。精确内切点归下游边，末端归末边。边进度反查先以连续区间确定候选边，随后把显示范围向外取到整毫米。需要比较已知截面时可用 `station_relation` 查询该连续区间与毫米站位的关系。超出 64 个分段或八条候选边的预算时，结果标出尚未检查的范围。
- 对已开放映射的走廊，两种 Spatial 选项均可通过 `station_mapping().facility_band_bounds(...)` 查询设施带。输入走廊局部毫米站位闭区间，单截面使用相同的两个站位。结果给出左右边界各自的有符号毫米范围，端点向外取整并计入发布的横向误差。
- 完整横断面上的 `SharedNetworkRevision::vehicle_geometry` 接受修订、走廊和规范框架、站位窗口、可遍历车道、候选车速和显式提供的转向限制与车体包络。路网不保存车型表。后轴可沿世界水平直线行驶，也可沿走廊站位从一条线性偏移曲线五次过渡到另一条。起止站位递减时按反向行驶检查。
- `GeometryReport::feasible()` 要求四轮路幅、前轮转向、静态跨越规则和全车净空同时通过。`tracks` 给出姿态包络、越界车轮或转向超限的位置。`sweep` 给出带区间的正净空下界、与实体接触的车体点、实际触线的禁跨区间或未证原因。两项分别保留已证前缀、逻辑工作数和预算耗尽时的未检后缀。`GeometryWorkLimits::STANDARD` 的上限分别为 4,096 和 16,384。调用方只查路幅和转向时可以使用 `wheel_tracks`。
- `vehicle_handoff` 按指定的源、目标边和结构边界从路幅生成五次横移。完整几何通过后，查询沿车体参考姿态证明前保险杠中点唯一过缝，将截面投影到两侧的实际边。站位误差跨越允许窗口端点或边归属不唯一时返回未证。该查询与整车扫过共用工作预算；路线出现、车型通行权和当拍交通预约由运行时核对。
- 保留字节、暂存字节和策略工作预算都是调用方上限。超限失败，不产出修订。
- `attestation-fixtures` 默认关闭。`laneflow-runtime` 的 dev-dependencies 为其他测试打开它；普通宿主构建不要启用。该 feature 不改写在用修订。无窗口示例不调用这些测试入口。
- 构建成功不表示宿主已经信任这份发布，也不代替运行时安装时的来源修订核对。

## 车型尺寸试算

从仓库根目录运行示例。第一条命令用走廊的两款车型试算复杂路口，第二条用路口自带车型核对同一路网。

```powershell
cargo run --locked -p laneflow-static-network --example vehicle_fit -- examples/data/v0.2-signalized-corridor.lfps examples/data/v0.1-complex-junction.lfca
cargo run --locked -p laneflow-static-network --example vehicle_fit -- examples/data/v0.1-complex-junction.lfps examples/data/v0.1-complex-junction.lfca
```

第一份报告的末行如下。

```text
汇总 车道边超限组合=39/78 机动路径超限组合=13/26 超限项=208/416 通行段数=10（工具证明=0 作者声明=10）
```

- 两款车型分别核对 39 条车道边和 13 条机动路径。每个组合任一项超限就计一个超限组合。
  每个组合检查四项，分母为 `2 × (39 + 13) × 4 = 416`。第二份报告只有一款车型，208 项均符合。
  两份报告都只列一次路网中的 10 条通行段。分母为零时显示 `0/0`，表示没有可比较的组合。
- 在报告中搜索车型的 `lfid1_vehicle-profile_…`，再按 `lfid1_lane-edge_…` 或 `lfid1_path_…`
  定位目标。按车型、车道边和机动路径各自的稳定标识排序。每行依次给出车宽、后轴到车头、
  后悬和总长的车型值、适用上下限及方向，单位均为毫米。取等符合。
- 试算只回答尺寸问题。例如车型的四项尺寸都符合，但路网没有该车型引用的类别，
  `ResolvedVehicleProfiles::bind` 仍会返回 `UnknownClass`。每条通行段列出的来源和保护范围
  只针对本侧，不重做几何证明。详见[参与者配置集与设计车辆 §5.8][vehicle-fit-design]。

已有两份受检对象时，调用 `vehicle_fit::VehicleFitReport::new(&profiles, &revision)`，
按需遍历 `rows()` 和 `passages()`。只需汇总超限项时，可以直接用
`report.rows().flat_map(|row| row.violations())`。要定位车型和道路目标，请逐行读取
`row.profile`、`row.target` 和 `row.violations()`。

示例用 `FormatLimits::HARD` 读取两份制品，
省略 Spatial 保留数据，建网的保留与暂存预算各为 1 GiB。输入缺失、检查或建网失败时，
示例在输出报告前报错并以非零状态退出。试算发现超限本身不算执行失败。

## 示例与验证

走廊无窗口示例会构建这份检入 LFCA 并确认省略 Spatial 后没有 Spatial component。

```powershell
cargo run --locked -p laneflow-runtime --example headless
cargo test --locked -p laneflow-static-network
```

## 深入阅读

- [从源码接入无窗口交通运行时][source-integration]
- [共享静态路网][shared-static-network]
- [交通运行时共享消费][shared-consumption]
- [当前能力与限制 · 编译与加载][capabilities-compile]

[source-integration]: ../../docs/guides/source-integration.md
[vehicle-fit]: #车型尺寸试算
[passability]: ../laneflow-passability/README.md
[vehicle-fit-design]: ../../docs/design/participant-profile-set.md#vehicle-fit
[shared-static-network]: ../../docs/design/shared-static-network.md
[shared-consumption]: ../../docs/design/traffic-runtime-shared-consumption.md
[capabilities-compile]: ../../docs/reference/capabilities.md#编译与加载
