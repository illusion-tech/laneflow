# laneflow-static-network

`laneflow-static-network` 把受检 LFCA 建成进程内、不可变、可由多个世界共享的 `SharedNetworkRevision`。

## 职责与边界

`CheckedParticipantProfileSet::read` 独立读取 LFPS，按规范顺序保留连续车型表，与路网修订分别共享。
宿主通过 `attest` 传入可信字节与独立的长度、摘要及标识，重建配置集并逐行核对，含闲置车型。
`ResolvedVehicleProfiles::bind` 逐车型解析目标修订中的参与者类别。每次绑定独立持有类别序号表，
共享同一份车型参数。缺失类别时返回车型和类别的稳定标识。尺寸检查在确定路线后执行。

路网修订的构建输入只有 `CheckedCanonicalNetworkInput`。成功后的修订拥有 Traffic、Identity、Planning Hints、Conflict、Policy，以及按调用选项保留的 Spatial。调用方保存 `Arc<SharedNetworkRevision>`。修订不借用 LFCA 字节。

本 crate 不定义静态镜像文件、ABI、缓存或存档，不依赖编译器、交通运行时、Adapter 或文件系统。最终 worker 数、世界种子和运行时快照都不写入共享修订。

## 最小使用入口

```text
check_canonical_network_input → build_shared_network_revision → Arc<SharedNetworkRevision>
```

无窗口示例使用 `SpatialBuildOption::Omit`，用 `attest_published_shared_network_revision` 认证得到的修订，只有 `Pass` 才交给 `TrafficWorld::install`。完整命令和实跑输出见[从源码接入无窗口交通运行时][source-integration]。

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
[shared-static-network]: ../../docs/design/shared-static-network.md
[shared-consumption]: ../../docs/design/traffic-runtime-shared-consumption.md
[capabilities-compile]: ../../docs/reference/capabilities.md#编译与加载
