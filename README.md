<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/laneflow-mark-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/laneflow-mark.svg">
    <img src="assets/brand/laneflow-mark.svg" width="112" alt="LaneFlow 标记">
  </picture>
</p>

<h1 align="center">LaneFlow</h1>

<p align="center">
  可嵌入、引擎无关、确定性的道路交通运行时与工具链
</p>

<p align="center">
  <code>确定性固定步进</code> · <code>共享静态路网</code> · <code>引擎适配</code>
</p>

LaneFlow 把受检静态路网转换为可共享修订，并在宿主控制下推进道路机动车交通。

想先看效果，可以打开 [laneflow.dev][website]，首页有一个直接在浏览器中运行的路口。

> [!IMPORTANT]
> **LaneFlow 仍处于 1.0 前。** 当前工作区 crate 均为 `0.0.0` 且
> `publish = false`，仅支持从源码集成；API 与格式可能直接调整。

## 快速开始

需要 Git 与 [rustup][rustup]。Rust 工具链版本由仓库根的 `rust-toolchain.toml` 钉住，进入仓库后 rustup 自动选用：

```powershell
git clone https://github.com/illusion-tech/laneflow.git
cd laneflow
cargo run --locked -p laneflow-bevy --example quickstart --features native-example
```

窗口里是一个带信号灯的小路口和两个街区，10 辆车绕着街区行驶，红灯停、绿灯走；关闭窗口结束。
路网在启动时现编，车辆通过 Session 绑定到各自的 Entity，每帧同步完整位姿。

其他示例各回答一个问题，画面用同一套画法：

| 示例                 | 适合场景                     | 行为                                                          |
| -------------------- | ---------------------------- | ------------------------------------------------------------- |
| `quickstart`         | 最小接入、车辆绑定与位姿同步 | 10 辆车绕小路口行驶，接入的三步都在一个 150 行以内的文件里    |
| `corridor_traffic`   | 持续车流与宿主生命周期       | 默认 100 车，支持 50–200，镜头跟着其中一辆，完成后回流        |
| `junction_debug`     | 复杂路口领域观测与可视诊断   | 四辆车，按 F2 看一辆车为什么停下，诊断只读                    |
| `culling_extraction` | 只提取并表现视野内的车辆     | 连通城区，默认约 500 车，最多约 3,900 车，跑完路线后不回流    |
| `parking_lifecycle`  | 预留、停入、离场与隐藏表现   | 一段街道，两个路边泊位和一座车库，6 辆车按固定脚本停入和离开  |
| `revision_cutover`   | 运行中切换路网修订           | 按 `C` 修通或拆除一条支路，路上的车保持身份，含切换被拒和重试 |
| `road_cross_section` | 读取车道、设施带和护栏的边界 | 一段弯道，用左右方向键移动剖线，看每条边界在哪里              |

参数与完整命令见 [`laneflow-bevy` 示例][laneflow-bevy-readme-examples]。

<details>
<summary>无窗口验证</summary>

不打开窗口，从源码推进一辆车。步骤和实跑输出见
[从源码接入无窗口交通运行时][source-integration]。

```powershell
cargo run --locked -p laneflow-runtime --example headless
cargo test --locked -p laneflow-runtime --test headless_smoke
```

不打开窗口，确认最小 Bevy 示例的装配、绑定与位姿同步链路：

```powershell
cargo test --locked -p laneflow-bevy --test quickstart_smoke
```

参与开发时的完整工作区检查见[贡献指南 · 测试与验证][contributing-tests]。

</details>

## 能力与职责边界

| 能力           | 当前支持                                                           |
| -------------- | ------------------------------------------------------------------ |
| 静态路网       | 编译与检查静态制品，构建可跨世界共享的路网修订                     |
| 交通推进       | 跟驰、信号遵守、等待区与冲突区联合裁决、显式路权策略和停车生命周期 |
| 世界管理       | 快照保存与恢复、路网修订切换                                       |
| 宿主接口       | 已提交交通观测、候选路线接入，以及由宿主控制的生命周期操作         |
| 空间与表现接入 | 可选位姿采样、按需位姿提取和引擎适配                               |
| 执行方式       | 确定性固定步进，支持单世界多 worker 执行                           |
| 参考集成       | Bevy 0.20 适配，以及最小入门、持续车流、复杂路口诊断和视野选择示例 |

使用条件、拒绝情形与证据范围见[当前能力与限制][capabilities]。

宿主负责交通需求、出发计划、路线选择策略与 Routing 算法，以及引擎生命周期与最终
表现；LaneFlow 不内置专业交通工程分析。

当前只交付道路机动车特化和 Bevy 0.20 Reference Adapter。交通参与单元与交通执行域
是长期抽象方向，不代表已经支持其他执行域，也不构成交付时间承诺。

## 架构概览

下图展示静态路网的编制、共享消费及宿主集成关系。虚线表示可选的空间与表现路径。

```mermaid
flowchart TD
    Source["道路编制输入"] --> Build["编译与校验"]
    Build -->|由受检 LFCA 构建| Revision["SharedNetworkRevision"]

    Revision -->|交通数据| Runtime["TrafficWorld"]
    Fleet["受检参与者配置集（LFPS）"] -->|车辆配置| Runtime
    Revision -.->|空间几何| Spatial["SpatialSession（可选）"]

    Runtime -->|已提交交通状态| Host["宿主接入 / Adapter"]
    Spatial -.->|规范位姿| Host

    Host -.-> Presentation["引擎表现（可选）"]
```

- 安装 `TrafficWorld` 时，宿主分别指定共享路网修订和受检参与者配置集。不同世界可在同一路网使用不同车型组合。
- `TrafficWorld` 与 `SpatialSession` 绑定同一份共享路网修订；无窗口运行可以只使用
  Runtime。
- 位姿采样由宿主或 Adapter 编排：读取 Runtime 的已提交位姿来源，交给 Spatial 采样，
  再应用到引擎实体。Runtime 与 Spatial 互不依赖，图中省略具体调用与返回过程。
- 路线由宿主提供，在每个世界中通过 `TrafficWorld::register_route` 注册，不写入静态
  路网制品。

详细职责与依赖方向见[架构说明][architecture]和
[Traffic Runtime 共享静态路网消费契约][shared-consumption]。

## 接入与文档

| 我想做什么             | 阅读入口                                                                                                     |
| ---------------------- | ------------------------------------------------------------------------------------------------------------ |
| 运行示例或接入 Bevy    | [`laneflow-bevy`][laneflow-bevy-readme]                                                                      |
| 嵌入无窗口交通运行时   | [从源码接入无窗口交通运行时][source-integration]、[`laneflow-runtime`][laneflow-runtime-readme]              |
| 编制路网、了解静态制品 | [`laneflow-compiler`][laneflow-compiler-readme]、[`laneflow-static-network`][laneflow-static-network-readme] |
| 控制道路编制提交条件   | [`laneflow-road-authoring`][laneflow-road-authoring-readme]                                                  |
| 试算车辆行程与车底净空 | [`laneflow-passability`][laneflow-passability-readme]                                                        |
| 组织参考场景与车辆生成 | [`laneflow-scenario`][laneflow-scenario-readme]                                                              |
| 理解架构和宿主职责     | [架构说明][architecture]、[定位与宿主边界][adr-0021]                                                         |
| 参与开发               | [贡献指南][contributing]、[Agent 说明][agents]                                                               |
| 查找完整资料或反馈问题 | [文档索引][docs-readme]、[Issue Tracker][github-issues]                                                      |

## 许可证

LaneFlow 采用 [Apache License 2.0][license]。品牌名称与标记的使用边界见
[品牌标记使用说明][brand-readme]。

[website]: https://laneflow.dev/zh/
[rustup]: https://rustup.rs/
[laneflow-bevy-readme-examples]: crates/laneflow-bevy/README.md#示例与验证
[source-integration]: docs/guides/source-integration.md
[contributing-tests]: CONTRIBUTING.md#8-测试与验证
[capabilities]: docs/reference/capabilities.md
[architecture]: docs/architecture.md
[shared-consumption]: docs/design/traffic-runtime-shared-consumption.md
[laneflow-bevy-readme]: crates/laneflow-bevy/README.md
[laneflow-runtime-readme]: crates/laneflow-runtime/README.md
[laneflow-compiler-readme]: crates/laneflow-compiler/README.md
[laneflow-static-network-readme]: crates/laneflow-static-network/README.md
[laneflow-road-authoring-readme]: tools/laneflow-road-authoring/README.md
[laneflow-passability-readme]: crates/laneflow-passability/README.md
[laneflow-scenario-readme]: crates/laneflow-scenario/README.md
[adr-0021]: docs/adr/0021-traffic-infrastructure-and-host-boundary.md
[contributing]: CONTRIBUTING.md
[agents]: AGENTS.md
[docs-readme]: docs/README.md
[github-issues]: https://github.com/illusion-tech/laneflow/issues
[license]: LICENSE
[brand-readme]: assets/brand/README.md
