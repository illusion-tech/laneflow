+++
schema_version = 1
id = "design-lust-passenger-vehicle-geometry"
kind = "design"
status = "accepted"
revised_date = "2026-12-27"
summary = "定义固定 LuST 六款乘用车型的工程几何、材料绑定与具名机动的通行证据。"
scope = "LuST Scenario v2.0 的六款乘用车型、刚性双轴参数和按车型核验的通行空间。"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/1665", "https://github.com/illusion-tech/laneflow/issues/1676", "https://github.com/illusion-tech/laneflow/issues/1904"]
related = ["adr-0036", "design-participant-profile-set", "design-real-road-workloads"]
+++

# LuST 乘用车型的工程几何

<a id="applicability"></a>
## 适用边界与依据

本文定义[真实路网工作负载设计][workload] §3.4 中六个乘用车型的补充材料和取证方法。
固定 v2.0 原始文件提供车型身份、长度和动力学。工程车型用于可重复的仿真。
生产转换器按 §3 导入材料。#1665、#252 与 #806 跟踪全城固定人口的同修订验收。

六款车型由 [#1904][issue-1904] 接受改为随参与者配置集交付（[ADR 0036][adr-0036]），尚未实现。届时本文的材料编入
配置集，不再进入路网的车型行，见[参与者配置集与设计车辆][participant-profile-set] §4。在此之前，
§3 仍指当前生产合同。

## 1. 来源字段与工程车型

[固定车型文件][lust-vtypes]给出总长、动力学、外观和分布权重。六款均为
`vClass="passenger"`，`decel=4.5` m/s²、`sigma=0.5`、`speedDev=0.1`。
表中形状是原始 `guiShape`，颜色和分布权重供核对来源。DUE 行程已指定具体车型，
工作负载设计 §4 直接保留该身份。两种掀背车的加速度和最小车距各自参与纵向行为。

| 来源 ID       | 形状                  | 总长 m | 加速度 m/s² | 最小车距 m | 最高速度 m/s | 权重 | 颜色 RGB |
| ------------- | --------------------- | -----: | ----------: | ---------: | -----------: | ---: | -------- |
| `passenger1`  | `passenger/sedan`     |    5.0 |         2.6 |        1.5 |           70 |  .40 | .8,.2,.2 |
| `passenger2a` | `passenger/hatchback` |    4.5 |         3.0 |        1.5 |           50 |  .20 | .8,.8,.8 |
| `passenger2b` | `passenger/hatchback` |    4.5 |         2.8 |        1.0 |           50 |  .20 | .2,.2,.8 |
| `passenger3`  | `passenger/wagon`     |    6.0 |         2.7 |        1.5 |           70 |  .10 | .3,.3,.3 |
| `passenger4`  | `passenger/van`       |    5.5 |         2.4 |        1.5 |           30 |  .05 | .9,.9,.9 |
| `passenger5`  | `delivery`            |    7.0 |         2.3 |        2.5 |           30 |  .05 | .8,.8,.0 |

六款都缺少 `laneflow.geometry.*` 全部十个字段。材料 `lust-v2-passenger-geometry-v1`
为这组六个固定身份编制刚性双轴、共轮距、前轮转向的工作负载车型（`configuration=1`）。
下表长度均为**毫米**。轴距为前后轴中心距，轮距为左右轮中心全距。后轴中点的
平面投影是站位参考，参考高相对路面，底、顶相对参考点。后悬从后轴量至车尾，
前悬由来源总长减去后悬与轴距算出。角和角速率限制分别作用于每个前轮。

| 来源 ID       | 轴距 | 轮距 | 后悬 | 推导前悬 | 包络全宽 | 参考高 | 相对底 | 相对顶 | 最大角 rad | 最大角速率 rad/s |
| ------------- | ---: | ---: | ---: | -------: | -------: | -----: | -----: | -----: | ---------: | ---------------: |
| `passenger1`  | 2892 | 1580 | 1141 |      967 |     2090 |    320 |   -220 |   1170 |      0.538 |             0.40 |
| `passenger2a` | 2733 | 1531 |  898 |      869 |     1988 |    320 |   -220 |   1160 |      0.548 |             0.40 |
| `passenger2b` | 2733 | 1531 |  898 |      869 |     1988 |    320 |   -220 |   1160 |      0.548 |             0.40 |
| `passenger3`  | 3477 | 1580 | 1360 |     1163 |     2090 |    320 |   -220 |   1170 |      0.538 |             0.40 |
| `passenger4`  | 3282 | 1743 | 1200 |     1018 |     2474 |    360 |   -260 |   2180 |      0.536 |             0.30 |
| `passenger5`  | 3916 | 1743 | 2015 |     1069 |     2474 |    360 |   -260 |   2420 |      0.537 |             0.30 |

## 2. 参数依据与适用范围

LuST 没有厂牌、具体型号、载荷或车型实测误差。下列参照用来构造
可重建的设计车型。模型结论适用于表中车身和转向限值，不能外推到卢森堡真实车队。

- 轿车、掀背车、旅行车分别取 [Škoda Superb][lust-superb]、[Scala][lust-scala]、
  [Superb Combi][lust-combi] 的尺寸图。对应的（总长、轴距、后悬）为
  (4912, 2841, 1121)、(4362, 2649, 870)、(4902, 2841, 1111) mm。轴距和后悬
  分别乘以「来源总长 / 参照总长」并就近取整毫米。6 m 旅行车的纵向放大约 22.4%，
  是六款中外推最大的一款。保留参照横向尺寸，后轴至车头取 4640 mm。
- 厢式车和配送车取 [Ford Transit 25.5MY][lust-transit] 柴油单后轮 L2 H2 前驱、
  L4 H3 后驱版的长 / 轴距 5531 / 3300、6704 / 3750 mm。两款共用 1024 mm
  参照前悬（同系列[北美尺寸表][lust-transit-track]的 40.3 英寸就近取整）。
  先从参照总长求参照后悬，再按同一比例规则换到 5500、7000 mm。北美同系列前后轮距
  为 68.2、68.6 英寸，取较大值向上取整到 1743 mm。这两项跨市场借值均为工程假设。
- 全宽取展开后视镜的宽度，并将它用于整段矩形车身。乘用车前后共用较大的参照轮距，
  保留两轴差异至多 15 mm 所带来的代表性限制。上述五款参照车高分别为
  1481、1471、1482、至多 2533、至多 2778 mm，模型车顶向上取整厘米。
  参考高 320 / 360 mm 是车体坐标的编制选择。平路车底统一设在路面上方 100 mm，
  低于三款 Škoda 整备质量下的 138–149 mm。两种商用车缺少本工况实测离地间隙。
  净空只对这个矩形包络成立，尤其应保留窄弯、限高、坡折及载荷变化的适用边界。
- 三款乘用车参照的转弯直径依次为 11.1、10.2、11.1 m，两款 Transit 取规格表的
  路缘间直径上界 12.83、14.33 m。工程上把半个外部直径当作参照**后轴**所需的半径，
  使后轴所需半径大于以外侧轮迹反算的半径，从而收紧允许转角。以参照轴距 `B₀`、共用轮距
  `T`、直径 `D`（同单位）计算 `atan(B₀ / (D/2 − T/2))`，向下取整毫弧度，
  作为两侧前轮的绝对角上限。纵向缩放后沿用该角上限。角速率取
  [CommonRoad Drivability Checker 2025.4.0][lust-steering-rate] 中 Ford Escort 和
  BMW 320i 模型的 0.40 rad/s 作为工程标尺，
  厢式和配送车型取其 75%。这是施加于各前轮的仿真限值，真实转向机速率和前轮实测极限未知。

## 3. 材料身份与转换

生产可执行转换先核验工作负载设计 §2 的来源修订及文件，消费时从已复核的字节读取车型。
材料绑定固定的 `scenario/vtypes.add.xml`（1707 字节，SHA-256 见工作负载设计 §2.2）和六个区分
大小写的 ID。转换器持有这一个有版本的编制表，在构造 `VehicleProfile` 时按 ID 精确
连接来源总长与动力学，随后使用现有 LFRE、LFCA 车型行。原文件、排序键、入选记录与
车型稳定标识各沿用其现有正本。独立夹具可提供完整显式参数，使用夹具的验证记录须标明来源。
表中九个编制数值依次对应 `wheelbase_m`、`track_width_m`、`rear_overhang_m`、`width_m`、
`reference_height_m`、`bottom_height_m`、`top_height_m`、`max_steering_angle_rad` 和
`max_steering_rate_rad_s`。推导前悬只用来交叉校验。字段单位和量化遵循
[编译器刚性双轴车型输入][lf-vehicle-input]。

材料缺行、重行、余行、车型类别或来源长度不符、固定行出现另一个显式几何声明，
均在发布前拒绝。错误带来源车型 ID 和失败的字段或规则。来源文件本身校验失败时报告
文件路径及失败的来源检查。每行的距离换算成米后走编译器的规范化入口，并以已量化的
来源总长复核轴距、前后悬、轮距和包络。此材料另要求前后悬、离地高度、转角和角速率
为正。校验以发布的毫米值和向下取整的 `f32` 转向限值为准。任一行失败即拒绝整包，
保留原人口和已有完整交付。禁止按车长、外观、参与者类别或通用夹具补行。

成功消费全部六行的可执行交付在 `lust-conversion-report.json` 的 `normalization` 中
增加 `vehicleGeometryDerivationId`，值为上述材料标识。该字段按现有 0.3 报告的
可选字段编制，只在实际消费该材料时出现。报告的来源修订、语义来源清单中的固定文件
摘要及报告摘要共同绑定这次导入。道路诊断继续只报告来源和道路事实。首个固定源可运行
v3 交付使用本版材料。尺寸、限制、绑定或推导语义变化时须换材料标识，已建立
语义基线的工作负载按工作负载设计 §7 提升标识并重建制品。

## 4. 具名车型通过一条机动的证据

平面定半径转弯以**后轴中点**的半径 `R` 作对照。令 `B` 为轴距、`T` 为全轮距、
`W` 为包络全宽，`A`、`H` 分别为后轴至车头、车尾的距离。
两前轮都要向前滚动，即 `R > T/2`。此时内轮角为 `atan(B / (R − T/2))`，
最小后轴半径为 `T/2 + B / tan(最大角)`。
六款按表序约为 5.64、5.24、5.24、6.62、6.40、7.45 m。半径还未计车身与道路空间。
在匀曲率段中，车身占用的径向范围为 `[R − W/2, hypot(R + W/2, max(A, H))]`。
例如 6 m 弯内，两款掀背车占用约 [5.006, 7.867] m，轿车约 [4.955, 8.033] m。
可用环带若为 [4.90, 7.95] m，两款掀背车有余量，轿车外侧车头越界约 83 mm。
三款长车在这个半径已先超出内轮角限。约 5 m 只供机动几何搜索选初值。

入弯速度另用平路 S 弯复核。在一条宽 16 m 的直车道内，后轴向前走过 8 m 站位，
横向位置从 −1 m 变到 +1 m，进度 `u` 从 0 到 1，横移比例为
`10u³ − 15u⁴ + 6u⁵`。以 0.1 m/s 通过时，轿车和两款掀背车可行，后三款超出
前轮转角上限。保持同一轨迹提到 4 m/s，六款都超出前轮角速率上限。这组对照要求
使用发布的车型值、完整路面及标准查询预算，分别核对轮迹和车身扫掠。

### 在已发布路网上验收

1. 在同一已发布并重新加载的修订上，用车型稳定标识读回车长、几何和转向限值。
   记录路线出现下标、源机动与完整边链、坐标框架、入口到出口的后轴轨迹和实际速度。
   静态网络编译与路线登记分别记录。
2. 以该车型四轮和完整车身沿同一候选连续检查。从入口带入车身，在出口检查到车尾
   离开受检范围。各轮必须有已声明可用的路幅支撑。两侧前轮的前向滚动、转角和按实际
   速度求得的角速率须在限内，并检查入弯、接缝及出弯。车身扫掠须满足跨越许可和
   三维实体净空，并由有来源的道路边界证明车身可用空间，保留坡度、站位与发布误差。
   缺少边界或实体资料时须注明可证范围。平面圆弧的独立复核应与
   [左右前轮检查][lf-wheel-steering]及[整车几何查询][lf-vehicle-sweep]对照。
3. 只有全程轮迹 `Covered` 且扫掠 `Clear` 才可记录该候选的几何可行性。报告越界轮、
   转向限值、接触实体或禁跨边界及所在区间。资料或预算不足记 `Unproven`。没有连续
   检查能力的路口连接也留作未证。声称实际执行时另须用该具名车型登记、发车并见证
   完整机动结束。夹具、单段圆弧和局部路口样本须注明所用车型、修订与受检范围。
4. #252 与 #806 在同一固定源整包上核对 LFCA、路线目录及清单配对，逐条核验一万条
   入选行程的原 ID、车型、出发、道路序列和路线登记。按车型汇总数量，具名实际运行按
   #806 的执行验收单列证据。保留原始坐标、原人口及失败的行程和机动。该同修订复验
   仍待 #790 交付可编译的全城静态几何。

[workload]: real-road-workloads.md
[lf-vehicle-input]: ../../crates/laneflow-compiler/src/vehicle_geometry.rs
[lf-wheel-steering]: ../../crates/laneflow-static-network/src/station/vehicle/steering.rs
[lf-vehicle-sweep]: ../../crates/laneflow-static-network/src/station/vehicle/sweep.rs
[lust-vtypes]: https://github.com/lcodeca/LuSTScenario/blob/c4bd5bd3751d426d42a9a1749c815e47ea188549/scenario/vtypes.add.xml
[lust-superb]: https://cdn.skoda-storyboard.com/2024/05/Superb_Technical_Data_EN_97f2a3f1.pdf
[lust-scala]: https://cdn.skoda-storyboard.com/2024/01/TD-Scala-en_8e7b3fcc.pdf
[lust-combi]: https://cdn.skoda-storyboard.com/2024/05/Superb_Combi_Technical_Data_EN_1d7a5d14.pdf
[lust-transit]: https://www.ford.co.uk/content/dam/guxeu/uk/documents/brochures/cars/BRO-transit_van_25.5MY.pdf
[lust-transit-track]: https://content.fordpro.com/content/dam/fordpro/us/en-us/pdf/fleet-vehicles/police/24_FordPro_Police_guide.pdf#page=47
[lust-steering-rate]: https://cps.pages.gitlab.lrz.de/commonroad-drivability-checker/api_feasibility.html
[issue-1904]: https://github.com/illusion-tech/laneflow/issues/1904
[adr-0036]: ../adr/0036-participant-profile-set-and-road-design-vehicle.md
[participant-profile-set]: participant-profile-set.md
