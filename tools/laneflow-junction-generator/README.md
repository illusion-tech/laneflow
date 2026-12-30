# LaneFlow Complex Junction Generator

本工具提供复杂路口参考场景（#285 阶段二）的可复现离线生成路径。它读取仓库内部 TOML
配置，经 RoadEditing 编制单四岔信号路口，写出 scenario-local catalog 0.2 TOML、
LFCA（含 Spatial）和独立的 LFPS。不写出 current JSON。

## 使用

`generate_grid` 示例在新目录中保存 `network.lfca`、`profiles.lfps`、`grid.catalog.toml`
和 `source-config.toml`。所有网格单元共用同一份配置集，绑定前须核对各单元的配置集标识。

从仓库根目录生成 checked-in 默认制品：

```powershell
cargo run --locked -p laneflow-junction-generator -- generate --config examples/config/v0.1-complex-junction.toml
```

只检查当前制品是否与配置逐字节一致：

```powershell
cargo run --locked -p laneflow-junction-generator -- check --config examples/config/v0.1-complex-junction.toml
```

`check` 不写文件。两个命令比较 catalog、LFCA 和 LFPS 字节，核对目录引用和配置集标识。

示例中的 `frame_id = "complex-junction-local"` 是道路编辑模块
`laneflow/complex-junction` 的框架局部键。它接受 1–53 个 ASCII 字节，区分大小写。
首字节为字母或数字，后续还允许 `._:/-`，其中 `::` 为保留分隔符。
道路参考线和冲突区在该模块内引用这个框架，非法键在配置入口报告 `frame_id` 及原因。
见[框架身份与配置规则][frame-identity]。

## 道路的车体尺寸范围

全部车道边和机动路径按普通小客车道路设置上限：后轴到车头 4,700 mm，后悬 1,400 mm，总长
6,100 mm。配置中的车型超过某一项时，该项取车型的值。车宽上限取配置中的车型，默认 2,000 mm。

生成时按总长和车宽上限的车体查找冲突，更短更窄的车体都包含在内。同相位的保护路径若会让这样的
车体接触，拒绝该配置。冲突通行段从准入门覆盖到出口边界或出口之后的最小间距处，起止位置与车体
前后尺寸无关。两项全网下限取合同允许的最小值，后轴到车头 1 mm，后悬 0 mm。字段含义见
[车体尺寸范围][dimension-range]。

## 场景合同

- 单四岔信号路口：主路东西向 2+2 车道，次路南北向 1+1 车道；路口中心至道路外端距离、路口半径、车道
  宽度等几何参数全部来自配置文件。
- 中心信号路口有 7 条 Movement / 9 条 ManeuverPath：主路东西双向直行（每车道一条车道级路径）、
  两条对向主路保护左转（西进口带沿左转弧线的 12 m 待转区，三门 admission /
  waiting-entry / release；东进口单 admission 门，二者同相位且几何不交叉）、
  次路北进口许可左转、次路南进口直行、次路北进口右转。
- 固定时制信号程序 9 相位 5 组：主路直行（进入待转区）→主路保护左转（清空
  待转区）→次路直行，各放行段间含黄灯与全红。主路直行与次路许可左转同相位
  （许可左转必须在主路直行车流中找间隙）。第五组 `main-waiting-entry` 约束待转
  路径的 admission / waiting-entry，在主路直行或主路左转绿灯均允许准入；release
  只受 `main-left` 控制。容量与下游净空仍由 Runtime 判定，不因绿灯绕过。
  待转区停车线位于南北车行道边缘之外至少 0.5 m，迟到而跨周期等候的车辆也
  不占用南北车道。五个逻辑信号组不表示五根实体灯杆。相位时长来自配置。
- 西进口左转的连接、储车、驶出取自同一条相切直线与四分之一圆弧。圆弧采用
  确定性的三次 Bé塞尔逼近后 128 等分，按沿程距离分段，不通过横移再拉直形成
  S 弯。`pocket_length_meters` 是弧形储车段的沿程长度；`pocket_offset_meters`
  限制前端横向偏移，前端还受南北车行道净空约束。空间不足时拒绝配置。
- 中心路口冲突区为「许可门路径 × 同相位并发直行路径」的几何交叉对编制：同入口边跳过，
  同出口边取许可路径末点作合流区；信号分离的方向对不占冲突区。默认配置产出 3 个
  ConflictZone（许可左转 × 两条东→西直行车道的交叉区、许可左转 × 西→东 lane0 的
  合流区）与 4 条 ParticipantStream（许可流 priority 0 + 三条直行流 priority 100）。
- 1 个 WaitingZone（西进口的一条保护左转路径）。名义容量按同一配置车型与整数毫米
  储车长度计算：`floor((pocket_length + min_gap) / (vehicle_length + min_gap))`。
  默认沿弧线 12 m 储车段容纳两辆 4.5 m 车，中间留 2 m，总占长 11 m；第三辆需等释放
  空间后再入区。转入连接段不计入储车长度，Runtime 的实际车长、间距与占用检查
  仍是准入约束。每条采用待转组织的左转路径独立拥有待转区，不为直行车道施画。
- 8 条环路把每条出口车道
  接到顺时针下一条入口车道（三段 90 度圆弧绕角 + 直线段）；双向各一车道的外部道路强制 2↔1
  汇合/分流。首末各保留 45 m 相切直线，共点端在这条直线内平滑收敛，弯道
  全程保持两个平行车道，焊接端口不变。只对固定长度渐变段加密，长直线不按米
  扩张点列。同角第二条环路以
  内侧环路为基准向转弯中心侧平行偏移一个车道宽（三段圆弧等半径收缩 + 直线腿
  横向平移），两轨全段横向分离、任何位置不交叉。11 条 catalog 路线中两条焦点
  路线成环并多次穿过同一机动门（重复 Gate occurrence）。
- ES/WN 外环各有一处正式两支路汇合。保持原曲线段和端点，将门户存储边、独立
  接近边、45 m 锥形边分开，准入 Gate 位于锥形段之前；门户边可作为有限路线终点。
  两支路共用一个 ConflictZone，各声明一条无信号、同优先级的 ParticipantStream，
  复用现有独占仲裁与下游存储检查。passage 从准入门到共享边内 `min_gap` 位置，
  车尾越过后才能释放，保证后车进入时有完整车长和净距。
  两处汇合共增加 4 条 Movement/Path/Gate/Stream 和 2 个 ConflictZone；完整单元为
  39 条边、11 条 Movement、13 条 ManeuverPath、15 条 Gate、5 个 ConflictZone、
  8 条 ParticipantStream。默认 370 个门户槽位支持每单元 312/313 辆的规模计划。
- 北进口右转由相切直线和四分之一圆弧编制，圆弧转换为同一三次 Bé塞尔来源；
  起止切向与外部道路对齐，避免任意控制柄让轨迹斜切街角。其他机动门、Waiting、
  信号相位与冲突关系保持原场景合同。
- catalog 0.2 由 Portal 拥有 ordered PortalLane（每 portal 2 条回连边车道），
  PortalLane 拥有共享 entry SpawnSlot 与 weighted RouteChoice；spawn slot
  只放在环路回连边上。端点净距为发布后的车长加最小间距，两者均取整数毫米。
  同一 portal 内 lane 1 的候选按半 pitch 相位起错。生成器将候选站位取最近偶数毫米，
  在同一站位按折线切向、发布后的车长与车宽放置矩形包络，跳过与已放置槽位的包络
  相交或接触的候选。
  两条环路从同一条边分出时，再去掉车尾还在让开位置之前的槽位：路线从环路边开始，没有写明驶入
  环路所经的边，运行时拒绝在那里生成车辆。让开位置从编译所得的制品读取。
  某条 lane 无存活槽位或槽位总量超过 4_096 时拒绝配置。
- 策略：单一 RightOfWayPolicySet，regulation `engineering` / `complex-junction-1`，
  依据 `repository:tools/laneflow-junction-generator`；示例声明是工程验证场景模板，
  不宣称覆盖现实法域法规全集。

## 确定性约束

- 编制只用 IEEE 精确运算（加减乘除、`sqrt`、硬编码常量），禁止三角函数与
  `hypot`；两次 `generate` 必须产出逐字节相同的 catalog、LFCA、LFPS 与 portable sidecars。
- 编译/发射用 `CompileProfile::single_network_1m_stable_entities()`（场景规模按大型配置档选择）；
  catalog policy pin 与 binder 都使用不接收编译配置档的 Identity v1 派生入口，
  执行相同的固定 token 规则和 53 字节身份键长上限，两侧结果一致。
  来源侧更严格的字符串限额仍由正式前端执行。
- 环路回连边与道路边一样由 alignment → corridor → section → lane 链派生几何
  （canonical frame 来源）；junction internal 边保持裸 LaneEdge + 内联几何，且按
  编译器规则不携带 LaneEdge 后继——路径内的转移只由 ManeuverPath 边序承载。

## 依赖与分发

- `toml 1.1.3+spec-1.1.0` 只解析/序列化仓库内部配置与 catalog，许可证为 MIT OR
  Apache-2.0，MSRV 低于 workspace MSRV。
- 工具离线运行，不进入 Runtime fixed-step 或 Adapter 热路径，不引入网络、引擎或
  copyleft 依赖。

## 边界

- `vehicles`、`seed`、回流策略、Bevy Entity 和展示资源不属于本工具配置。
- 工具不进入 Runtime fixed-step 热路径。调用方分别读取检入的 LFCA 和 LFPS，在 `bind` 时
  核对目录中的 `profile_set_id` 并按稳定标识绑定引用。安装世界时显式传入共享路网修订、
  受检参与者配置集和目录指定的路权策略选择。
- `policy_selection` 是 catalog 顶层必填的闭合选择；本场景带 Gate/ConflictZone/
  ParticipantStream，`not_required` 会被绑定阶段拒绝。调用方把 bind 结果的
  `policy_selection` 传入唯一世界安装入口。

[frame-identity]: ../../docs/design/spatial-geometry.md#canonical-frame-identity
[dimension-range]: ../../docs/design/participant-profile-set.md#dimension-range
