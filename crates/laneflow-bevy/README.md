# laneflow-bevy

LaneFlow 的 Bevy 0.20 Reference Adapter。它负责窗口、实体和变换，不重写交通规则。

## 职责与边界

当前入口消费 `TrafficWorld` 与可选 `SpatialSession`。提供 Spatial 时，`LaneFlowSession::new` 要求两者是同一根 `Arc`。

宿主在第一次 `App::update` 之前安装 Bevy `TimePlugin`（或包含它的 plugin group），并插入一个 `LaneFlowSession`。本 crate 不修改 Bevy `Time<Fixed>`，也不替宿主重复安装时间插件。固定步进仍由交通运行时执行；Adapter 按自己的 accumulator 决定一次外帧里步进几次，再提取已经提交的位姿。

交通需求、路线选择和引擎生命周期属于宿主。无窗口接入不需要本 crate，见[从源码接入无窗口交通运行时][source-integration]。

## 最小使用入口

```rust
use std::num::NonZeroU32;

use bevy_app::App;
use bevy_time::TimePlugin;
use laneflow_bevy::{LaneFlowPlugin, LaneFlowSession, LaneFlowSessionConfig};
use laneflow_runtime::TrafficWorld;
use laneflow_spatial::SpatialSession;

fn install(app: &mut App, world: TrafficWorld, spatial: Option<SpatialSession>) {
    let config = LaneFlowSessionConfig::new(NonZeroU32::new(8).expect("non-zero"));
    app.add_plugins((TimePlugin, LaneFlowPlugin));
    app.insert_resource(LaneFlowSession::new(world, spatial, config).expect("paired session"));
}
```

可视示例从 `quickstart` 开始。无窗口交通从 `laneflow-runtime` 的 `headless` 示例开始。

要按横断面画自己的路面，用 `LaneFlowRoadSurface::bind` 绑定一条走廊和它的规范框架，按局部毫米站位取样；
输出点在规范框架内以米表示，没有 Spatial 折线的修订也可以用。做法见 `road_cross_section` 示例。

借道资产由宿主按发布或重编来源绑定到世界，适配器直接接收已安装的世界。
迁移带横移窗口的路线时，使用 `LaneFlowSession::cross_revision_cutover_with_sources`
交付两版重编来源。仍在横移或来源不匹配时保留原会话。完整示例见
`tests/borrowed_turns.rs`，可运行 `cargo test -p laneflow-bevy --test borrowed_turns`。

## 主要约束与限制

- `LaneFlowFixed` 按 session 的累积时间运行零次或多次 `TrafficWorld::step`。`LaneFlowFixedSet::{Lifecycle, Step, Observe}` 是每个固定步里的公共阶段。
- `extract_committed_pose_batch` 在同一次调用里采集来源、核对根配对并提取。失败时输出保持原样。批次消费时核对世界身份、世代、路网修订、策略和配置集标识。成功切换会使先前批次的消费上下文过期。
- `extract_selected_committed_pose_batch` 只提取调用方选中的句柄。`Completed` 和虚拟停泊被省略。重复、失效或过期上下文会整批拒绝。
- `replace_completed_vehicle` 在生命周期边界原子替换，已绑定车辆复用同一个 Entity。暂时不能接纳时不写 `last_error`，映射和变换保持不变。
- 停车命令经 `LaneFlowWorldMut` 转发到运行时。虚拟停泊没有位姿，但映射仍然活着。只有 `despawn_vehicle` 成功才移除映射。
- `LaneFlowSession::{cross_revision_cutover, same_revision_restore}` 是同步的维护暂停式切换，不是低停顿在线切换。`LaneFlowTargetSpatial::Headless` 是显式改成无 Spatial 的唯一形态。
- 走廊示例的 `toml` 和 smoke 用的 `bevy_math` 是 dev-dependency，不进入 `laneflow-bevy` 的生产依赖图。

阶段顺序、批量提取和切换的完整合同见[Bevy 设计][bevy-adapter]。历史 debug gizmo 占位 API 已删除（[#473][issue-473]）。

## 示例与验证

七个示例的输入来源并不相同：

- `corridor_traffic` 与 `junction_debug` 消费检入的 LFCA、LFPS 和各自的 catalog。
- `quickstart`、`parking_lifecycle`、`revision_cutover` 和 `road_cross_section` 启动时在进程内编译自带的
  小路网，前三个另编一份参与者配置集；`road_cross_section` 也可以读入 LFCA。
- `culling_extraction` 在启动时生成一片连通的城区和配套的参与者配置集。

| 示例                 | 作用                         | 行为边界                                                                            |
| -------------------- | ---------------------------- | ----------------------------------------------------------------------------------- |
| `quickstart`         | 最小接入、车辆绑定与位姿同步 | 10 辆车绕一个信号路口行驶，接入的三步都在一个 150 行以内的文件里                    |
| `corridor_traffic`   | 持续车流与宿主生命周期       | 默认 `100` 车，支持 `50..=200`，完成后在同一 Entity 回流                            |
| `junction_debug`     | 复杂路口领域观测与可视诊断   | 四车确定性场景，走完后从头再来；F2 看一辆车为什么停下，诊断只读                     |
| `culling_extraction` | 按视野选择提取与隐藏         | 启动时生成连通城区，默认约 500 车，`--size large` 约 3,900 车，车辆跑完路线后不回流 |
| `parking_lifecycle`  | 预留、停入、离场与隐藏表现   | 两个路边泊位和一座车库，6 辆车按固定脚本运行，含过早停入、离场失败和真正移除        |
| `revision_cutover`   | 运行中切换路网修订           | 按 `C` 修通或拆除一条支路，环路车保持身份，含未清场回切被拒、清场和重试             |
| `road_cross_section` | 读取车道、设施带和护栏的边界 | 一段弯道，左右方向键移动剖线；没有交通                                              |

各示例用同一套代码画街景，按 `N` 切换深浅外观，滚轮缩放、左键平移、右键绕焦点旋转；加
`--screenshot 文件.png` 在指定 Tick 存图后退出，见 [Bevy 设计 §20][bevy-shared-drawing]。

`quickstart.rs` 只有三步：装好路网、登记路线并放上车；给每辆车绑定 Entity 并装上插件；每帧把整批位姿写进
`Transform`。路网在 `support/quickstart_network.rs`，画面在 `support/quickstart_window.rs`，接入自己的项目时
都换成你自己的；检查和安装路网的固定写法在 `support/scene_loader.rs`。整批检查失败时保留旧变换并记录原因。
`quickstart_smoke` 直接编译同一个主文件，验证全部车辆的位姿、红灯停绿灯走，以及缺失 Transform、无 Spatial 的失败路径。

`corridor_traffic` 默认 `100` 车、seed `0`，支持 `--vehicles 50..=200` 与十进制 `u64` 的
`--seed`。全部车辆与独立 proxy 绑定，完成后按每拍 Lifecycle → Step → Observe 在同一 Entity
回流。灯色读取运行时已提交信号组，屏幕数字读取同帧人口摘要，步进与积压写在日志里。镜头跟着一辆有标记的车，按 `2` 看整条走廊，按 `1` 回到这辆车。

`junction_debug` 使用检入 catalog 0.2、LFCA 和 LFPS 的四车确定性场景。按 F2 标出一辆车前方的路径、机动门、
冲突区和待转区，并写出它没有放行的理由；按 Tab 换一辆车。诊断只读 `LaneFlowSession`，写入独立 ECS 实体，
开关诊断时的运行时摘要一致性由无窗口 smoke 对拍。

`culling_extraction` 在提取前用运行时来源和车道分块判断视野，只提取并写入选中车辆，缺席车辆隐藏但保留绑定；每 60 帧与全量提取逐值对照。按 `F` 冻结选择视域，再按 `2` 俯瞰城区，可以看到范围外的车辆没有显示。日志里的耗时只供观察，不是性能证据。

`parking_lifecycle` 的可见性由车辆状态、停车绑定和位姿来源决定。虚拟停车的车辆隐藏但保留映射，只有 `despawn_vehicle` 成功才销毁 Entity。按 `2`、`3` 分别跟着停路边和停车库的车。屏幕上是车库、路边和路上各有几辆车，命令被拒绝时换成原因；每个角色的阶段写在日志里。

`revision_cutover` 在 `LaneFlowOuterFrameSet::Administration` 中切换。成功时复核旧批次、交付事件、交还旧 Spatial 并重建路面。路线还引用支路时回切会被拒绝，宿主先移除车辆再删除路线，下一帧重试。有车越过目标边长时，等它驶离后重试。屏幕上是当前修订、车数和切换次数，切换被拒绝时换成原因。

`road_cross_section` 的路面、路缘、护栏和标线全部按已发布的横断面画，不看车道中心线。屏幕上是剖线的位置，和这一处车道与设施带各自的总宽；每条带两端的边界和每段命名边界写在日志里。`-- --network 文件.lfca` 换成你自己的路网，`--corridor N` 指定走廊，不指定时取第一条有完整横断面的。

```powershell
cargo run --locked -p laneflow-bevy --example quickstart --features native-example
cargo test --locked -p laneflow-bevy --test quickstart_smoke
cargo run --locked -p laneflow-bevy --example corridor_traffic --features native-example -- --vehicles 100 --seed 0
cargo test --locked -p laneflow-bevy --test corridor_traffic_smoke --jobs 2 -- --test-threads=2
cargo test --locked -p laneflow-bevy --example corridor_traffic --features native-example --jobs 2 -- --test-threads=2
cargo check --locked -p laneflow-bevy --example quickstart --example corridor_traffic --features native-example
cargo run --locked -p laneflow-bevy --example junction_debug --features native-example
cargo test --locked -p laneflow-bevy --test junction_debug_smoke
cargo run --locked -p laneflow-bevy --example culling_extraction --features native-example
cargo test --locked -p laneflow-bevy --test culling_extraction_smoke
cargo test --locked -p laneflow-bevy --test street_drawing
cargo run --locked -p laneflow-bevy --example parking_lifecycle --features native-example
cargo test --locked -p laneflow-bevy --test parking_lifecycle_smoke
cargo test --locked -p laneflow-bevy --features native-example --example parking_lifecycle
cargo run --locked -p laneflow-bevy --example revision_cutover --features native-example
cargo test --locked -p laneflow-bevy --test revision_cutover_smoke
cargo test --locked -p laneflow-bevy --features native-example --example revision_cutover
cargo run --locked -p laneflow-bevy --example road_cross_section --features native-example
cargo test --locked -p laneflow-bevy --test road_cross_section
```

完整 C01–C13 验收、确定性出图与独立无窗口摘要对照见
[Bevy 设计 §15][bevy-adapter-acceptance]。

## 深入阅读

- [从源码接入无窗口交通运行时][source-integration]
- [Bevy 设计][bevy-adapter]
- [当前能力与限制 · Bevy 接入][capabilities-bevy]
- [`laneflow-runtime`][laneflow-runtime-readme]
- [`laneflow-spatial`][laneflow-spatial-readme]

[source-integration]: ../../docs/guides/source-integration.md
[bevy-adapter]: ../../docs/design/bevy-reference-adapter.md
[issue-473]: https://github.com/illusion-tech/laneflow/issues/473
[bevy-shared-drawing]: ../../docs/design/bevy-reference-adapter.md#20-示例共用的画法
[bevy-adapter-acceptance]: ../../docs/design/bevy-reference-adapter.md#15-corridor_traffic-验收矩阵
[capabilities-bevy]: ../../docs/reference/capabilities.md#bevy-接入
[laneflow-runtime-readme]: ../laneflow-runtime/README.md
[laneflow-spatial-readme]: ../laneflow-spatial/README.md
