# LaneFlow Signalized Corridor Generator

本工具提供受保护左转、直行和右转走廊的可复现离线生成路径。它读取仓库内部 TOML 配置，从几何
建造填充 compiler 合成来源模块，写出 scenario-local catalog 0.5 TOML、
LFCA（含 Spatial）和独立的 LFPS。不写出 current JSON。50–200 确定性回流见
[#475][issue-475]。

## 使用

从仓库根目录生成 checked-in 默认制品：

```powershell
cargo run --locked -p laneflow-corridor-generator -- generate --config examples/config/v0.10-signalized-corridor.toml
```

只检查当前制品是否与配置逐字节一致：

```powershell
cargo run --locked -p laneflow-corridor-generator -- check --config examples/config/v0.10-signalized-corridor.toml
```

`check` 不写文件。两个命令比较 catalog、LFCA 和 LFPS 字节，核对目录引用和配置集标识。

示例中的 `frame_id = "signalized-corridor-local"` 是合成编制模块
`laneflow/signalized-corridor` 的框架局部键。它接受 1–53 个 ASCII 字节，区分大小写。
首字节为字母或数字，后续还允许 `._:/-`，其中 `::` 为保留分隔符。
车道边几何在该框架声明下编制，非法键在配置入口报告 `frame_id` 及原因。
见[框架身份与配置规则][frame-identity]。

## 道路的车体尺寸范围

全部车道边和机动路径采用同一组上限，取小客车与十二米公交车的包络：车宽 2,500 mm，后轴到车头
9,500 mm，后悬 2,500 mm，总长 12,000 mm。走廊没有冲突通行段，车体再短也不会改变占用范围，
两项全网下限取合同允许的最小值，后轴到车头 1 mm，后悬 0 mm。字段含义见
[车体尺寸范围][dimension-range]。

## 依赖与分发

- `toml 1.1.4+spec-1.1.0` 只解析/序列化仓库内部配置与 catalog，许可证为 MIT OR Apache-2.0，MSRV 低于 workspace MSRV。
- 工具离线运行，不进入 Runtime fixed-step 或 Adapter 热路径，不引入网络、引擎或 copyleft 依赖。

## 边界

- lane count 固定为主路双向六车道、两条次路各双向四车道。
- 显式生成共享 road edge、32 条 ManeuverPath/internal edge/Gate；28 条路线写入
  catalog 边键，不写进 LFCA。不从 connector 名称或 geometry 反推 owner。
- catalog 0.5 由 Portal 拥有 ordered PortalLane，PortalLane 拥有共享 entry
  SpawnSlot 与 weighted RouteChoice。
- `vehicles`、`seed`、回流策略、Bevy Entity 和展示资源不属于本工具配置。
- 工具不进入 Runtime fixed-step 热路径。调用方分别读取检入的 LFCA 和 LFPS，在 `prepare` 时
  核对目录中的 `profile_set_id` 并按稳定标识绑定引用。安装世界时显式传入共享路网修订、
  受检参与者配置集和目录指定的路权策略选择。

`policy_selection` 是 catalog 顶层必填的闭合选择。`pinned` 仅携带规范 policy StableId
文本，`not_required` 不带其他字段。绑定阶段拒绝未知身份以及带 Gate 的共享静态路网上
`not_required`。生成器明确编制 `protected-entry`，工程法域 `engineering`、
版本 `protected-entry-1`、依据 `repository:corridor/protected-entry-1`；
示例声明只表示受保护信号组准入，不宣称覆盖现实道路法规全集。
调用方把 bind 结果的 `policy_selection` 传入唯一世界安装入口。

[issue-475]: https://github.com/illusion-tech/laneflow/issues/475
[frame-identity]: ../../docs/design/spatial-geometry.md#canonical-frame-identity
[dimension-range]: ../../docs/design/participant-profile-set.md#dimension-range
