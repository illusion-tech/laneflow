+++
schema_version = 1
id = "design-traffic-runtime-revision-cutover"
kind = "design"
status = "accepted"
revised_date = "2026-12-30"
summary = "定义在线路网修订切换事务与失败原子性。"
scope = "在线路网修订切换的设计原则、切换描述符、迁移策略、失败关闭语义与 G1 预算"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/302", "https://github.com/illusion-tech/laneflow/issues/1512", "https://github.com/illusion-tech/laneflow/issues/1526", "https://github.com/illusion-tech/laneflow/issues/1898", "https://github.com/illusion-tech/laneflow/issues/1903", "https://github.com/illusion-tech/laneflow/issues/1904"]
related = ["adr-0020", "adr-0021", "adr-0025", "adr-0029", "adr-0036", "design-borrowed-lane-turns", "design-parking-system", "design-participant-profile-set", "design-retire-precompiled-static-route", "design-shared-static-network", "design-traffic-observation-and-routing-integration", "design-traffic-runtime-snapshot"]
+++

# 修订切换事务

<a id="applicability"></a>
## 适用边界与依据

按 [#1904][issue-1904] 与 [ADR 0036][adr-0036]，切换保留世界绑定的参与者配置集。
每款车型的类别都须在目标路网中解析，含闲置车型。按目标修订和原步长重建并核对世界绑定，
对存量车辆逐车复查，含停放和已完成但未移除的车辆。仍受尺寸约束的机动路径须按出现位置对应，
包括增量追赶期间发生停车路线重绑的情形，见[参与者配置集与设计车辆][participant-profile-set] §5.5。

安装或冷恢复时，管理分区独立留存宿主给出的固定步长、配置集标识与受检配置集引用。
同修订换根前按目标修订核对当前绑定。跨修订准备时先核对源绑定，再用目标修订复算候选绑定。
静默提交时在排空日志尾前再次核对两侧，均以安装记录为准。失配时拒绝切换，不发布事件。
共享对象本身的来源认证和失真处置仍按[参与者配置集与设计车辆][participant-profile-set] §4.5 执行。

[借道转弯设计][borrowed-lane-turns] §4.2、§4.3、§5.3 和 §5.4 已接入隔离验收，生产仍拒绝借道。须在目标修订
上重查跟车条件和配时。共用出口按目标修订的出口边及实际占用重算普通后车的局部净距，
不依赖前车来路。未清空预约的原窗口保持不变，有效期限只取更早者。这是 §3 额外
允许的规范化。准备、增量追赶与静默提交均须处理这些记录，按最终源状态独立核对目标期限
和摘要，计入日志及预留预算。失配时放弃候选，源世界不变。
连续切换后按原越门拍核对各方案对应的绝对期限。例如 14、16、15 秒与 16、14、15 秒
两种顺序都须保留 14 秒。中途冷恢复不能丢掉第二种顺序中收紧期限的窗口。
隔离验收以相邻两次编制的实际 LFCA 为差异两端。追赶期间越门要保留原授权窗口，
追赶期间已清尾的预约和窗口不得随接管重现。横移尚未清尾时拒绝接管，清尾后仍须
独立核对登记窗口在两版来源中的对应关系。

关联文档：
[`../adr/0020-compiler-owned-static-network-and-static-image.md`][adr-0020]、
[`../adr/0021-traffic-infrastructure-and-host-boundary.md`][adr-0021]、
[`../adr/0025-checked-canonical-network-and-shared-static-network.md`][adr-0025]、
[`../adr/0029-retire-precompiled-static-route.md`][adr-0029]、
[`shared-static-network.md`][shared-static-network]、
[`traffic-runtime-snapshot.md`][runtime-snapshot]、
[`traffic-observation-and-routing-integration.md`][routing-integration]、
[`retire-precompiled-static-route.md`][retire-precompiled-static-route]、
[`parking-system.md`][parking-system]

本文是 ADR 0020 §6（经 ADR 0025/#300 G1 部分修订）与 ADR 0025 的 #302 G1 设计。
为什么在线切换必须是失败关闭事务见 ADR；Runtime Snapshot 制品见
`traffic-runtime-snapshot.md`。Rust 拼写、二进制编码与测试构造由 G2 落定。

本文 §4.1 及 §7 的观测/Routing 接缝已由 #303 G1 接受，与 #302 合同共同构成当前
唯一实现正本。

> 实现状态：当前切换实现已把停车迁移纳入 tagged
> `ExplicitSpace | VirtualPool` binding，并严格服从本文整事务、失败关闭和 zero-publish
> 原则。capacity 增减、stable identity、virtual semantic entry、状态矩阵与增量追赶均在
> 候选内重建/复验，失败只丢弃候选。规则见下节与 `parking-system.md` §7。

## 1. 问题与设计立场

#284 的策略及冲突历史迁移、目标规范化与描述符 v2 见
[`traffic-runtime-right-of-way-policy.md`][right-of-way] §6.2、§8
（Accepted）。当前描述符版本为 2，字段形状不新增自由 policy JSON。
同修订保持显式策略选择；跨修订要求所选 policy StableId、法域、法规版本完全一致。
目标修订可修改该策略的规则与参数，候选重建步长派生间隙，并在晋升时与共享路网修订一起
原子交换。独立摘要期望值保留旧世界选择，不能从候选读取另一份选择。
更换策略身份必须显式创建新世界；冲突 authority/history 迁移已由 W5 接入本事务。

路网修订不可变（ADR 0025），而宿主应用的改路与制品重发布要求运行中世界换绑
新根对象。本文冻结该换绑的事务设计，立场有三：

- **一切经过事务**：不存在绕过事务的修订替换；候选在提交前对外不可见，放弃
  是正常路径而非错误。
- **失败关闭**：任何不一致、超限或无法证明等价，旧世界原样继续，零切换事件。
- **职责分离**：迁移权限与"哪些实体可牺牲"的裁决在宿主/上层（ADR 0021）；
  Runtime 只验证、不授予、不提供迁移回调——回调会把游戏规则复制进迁移路径，
  破坏封闭契约与失败关闭审计。

## 2. 切换描述符（`NetworkRevisionCutoverDescriptor`）

描述符是宿主在对象外可信提供的封闭契约输入（随存档清单或发布信任链交付），
冻结字段如下：

| 字段                  | 契约                                                                                                                                                      |
| --------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `formatVersion`       | 描述符封闭契约版本；未知值拒绝                                                                                                                            |
| `baseLfcaOrigin`      | base 侧 LFCA origin 四联：digest / byte length / `NetworkRevisionId` / `networkRevisionDerivationVersion`；与 LFSD base/target binding 同构，逐项交叉验证 |
| `targetLfcaOrigin`    | target 侧 LFCA origin：同上四联                                                                                                                           |
| `semanticDiffOrigin`  | LFSD origin：format version / digest / byte length；同修订恢复可缺失                                                                                      |
| `migrationPolicyKind` | 封闭种类选择器（术语表：封闭种类选择器；§3）；不是协议版本，兼容拒绝由 `formatVersion` 承担                                                               |
| `worldBinding`        | 目标世界身份、活动世界世代与**基线**命令/事件游标；事务启动时逐项比对，双游标作为迁移增量日志应用起点，静默期由等价证明复核最终值                         |

Runtime 的一致性验证只回答「这份输入与两侧已认证制品、活动聚合当前值是否精确
一致」，不回答「这次迁移是否该发生」。仅凭 `StableId128`、LFSD 或调用方自报
revision 不构成迁移权限；#299 历史验证收据与镜像外描述符不复活（ADR 0024/0025 已取消）；描述符
不可扩展，未知字段、未知版本、附加载荷一律拒绝。验证先于解析：
`semanticDiffOrigin` 的 byte length 在任何解析、分配或哈希之前与宿主声明的上限
做 O(1) 比较，超限即拒绝——认证只证明对象真实，不证明对象可承受
（`network-compiler.md` §9.6 同一原则）。

两侧 `SharedIdentityIndex` 各随所属修订提供：base 侧来自活动聚合，target 侧随
候选；等价证明中共同复核稳定引用映射，不进入任何制品。

## 3. 迁移策略（封闭种类选择器）

| kind                    | 语义                                                                                                                                                                                                                    |
| ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `same_revision_restore` | 同修订换根：两侧 `NetworkRevisionId`、`networkRevisionDerivationVersion` 与 identity / constraint / execution-contract versions 精确相等；动态状态原样重绑。origin 字节差异仅承担来源审计（ADR 0020 §12 / ADR 0025 §8） |
| `cross_revision_direct` | 跨修订直移：经 LFSD 把每个动态实体的稳定引用直移到 target                                                                                                                                                               |

三条闭合原则：

1. **逻辑恒等**：直移保留稳定引用键控的既有逻辑状态；唯一初始化例外是 §3.3
   首次 Waiting 覆盖的零历史 `PreGate`，不得补造已发生的 crossing。当期
   `RouteHandle` / `VehicleHandle` 跨切换保持有效（ADR 0029 §6 原地更新语义，
   Adapter 持有的引用继续寻址同一逻辑实体）；等价证明的摘要期望值 = 旧世界
   在静默点捕获、按目标 origin 与 §3.3 独立规范化后的确定性状态摘要，不取自
   候选动态状态或候选编译路线（§5）。
2. **重绑即重验证**：每个动态实体重绑后必须在 target 修订上重新满足其全部
   注册/准入不变量（等价于重执行 `register_route` / `spawn` 检查）。引用不存在，
   或实体仍在但原样重绑会违反 target 不变量，都视为不可映射。路线在 target 修订上
   重编译并累计 exact edge/conflict occurrence；每个 `Active` 车辆还须以保存的
   `progress_mm/carry_um` 和世界绑定的车型参数核验冲突门。已越过但车尾尚未清空的门必须有可重建的
   既有预约。每道未通过的门仍须通过空下游净空检查，包括授权目标和前车查询末端的有限距离。
   净空不足时，`CutoverError::ConflictDownstreamClearance` 保留车辆槽位和目标修订上的门跳、
   门序数、最紧边界与缺少的毫米数（#1903，见 `waiting-zone-conflict-right-of-way.md` §6.6）。
   新出现或改变的旁支前车关系还须在提交点通过 `vehicle-following.md` §6.6 的检查（#1790）。
3. **不可映射即整体失败**：任一实体不可映射，整个事务失败关闭，旧根对象、旧
   动态状态、旧 source、旧 diff base 原样生效，零事件。「删路前清场/劝阻」的
   游戏体验由宿主在发起前用 LFSD 预检与生命周期命令编排；声明式逐类丢弃或
   自动改道是未来独立 G1 的设计空间，不在本契约。

**联合版的横向交接。** 对已登记窗口，Prepare 从源路线的出现下标识别源边与紧邻的目标边，
包括尚无车辆使用的路线。跨修订须由来源证据或已验证的站位对应关系证明原有效窗口
指向同一组物理截面，再按目标修订核对有向结构边界、左右成员、两边的切点归属及跨越许可。
以远处路口变更作成功对照。重切后仍能唯一绑定同一交接机会且覆盖原范围时可直移；
范围缩短、添设护栏导致原窗口不可跨越、两次经过同一对边无法区分时，整次拒绝。

同修订换根按快照 §2.1 复核原候选行程、游标、两侧占用和已获预约。跨修订时，只要有
车辆正在横移，或仍持有该次横移的任何预约，就拒绝整次接管。前保险杠已交接
而车尾仍在源侧时也须拒绝。Prepare、增量追赶与静默提交均执行此条件。[路线交接合同 §4.1][lateral-handoff]

### 3.1 停车 target 的重绑合同

- 显式 binding 按 `ParkingSpace StableId128`，虚拟 binding 按
  `ParkingFacility StableId128` 重绑；target kind 不得改变。
- 目标虚拟容量增大允许；减小仅当目标容量仍容纳全部 Reserved+Occupied binding 时
  允许，否则整个 cutover 失败。
- Reserved binding 的 route 是同一 vehicle 当前 route；entry occurrence 必须在重绑后的
  route 上解析到目标 entry edge，并从 vehicle committed cursor 前向可达。前向可达按
  occurrence 优先、同 occurrence 再比较 `progress_mm/carry_um`：同一整数毫米但
  `carry_um > 0` 已越过 anchor，不能接受。
- Reserved explicit binding 不重复保存旧静态 entry。target `ParkingSpace` 重绑后从目标
  修订重新解析当前 entry；entry 向前移动且仍前向可达可以继续，移到 committed cursor
  后方则整个 cutover 失败，不倒车、不 teleport、不自动改派。
- Reserved virtual binding 的 selected entry 以
  `(LaneEdge StableId128, progress_mm)` 精确重绑；anchor 缺失或位移即失败。
- Occupied virtual binding 不保留旧 entry，但目标 facility 必须仍通过非空 exit 的
  静态验证；离场使用目标修订当前 exit 集。
- 删除 bound space/facility、移除仍有 binding 的 virtual pool 或形成重复显式占用均
  失败。不得自动改派到另一泊位、另一设施或另一入口。
- 设施拆除前，宿主可以在 cutover 事务外先按确定顺序调用原子 `despawn_vehicle` 清理
  带 Reserved/Occupied binding 的 Active/Parked 车辆，或用已冻结迁移策略把车辆移出；
  despawn 同一提交释放
  parking binding/count/route 引用。切换本身仍不隐式删除车辆，清场未闭合就整体失败。
- staging 只接受 `Active + None/Reserved`、`Parked + Occupied`、`Completed + None`；
  所有 parking counts/ranges 从 aggregate 重建并闭合。任一错误发生在 commit 前，旧根对象、
  旧 binding、双游标和 Adapter 表现均不变。

### 3.2 路线冲突出现记录

冲突出现记录不是迁移载荷。same/cross-revision 都从目标共享路网修订和路线稳定边序列进入唯一
路线编译器，重建 `ConflictPassageOccurrence`、Gate ranges 与最终 clearance。候选按
全部存活路线累计 `route_conflict_occurrence_capacity`；目标新增、删除或改变 passage
时以重建后的 exact 总数为准，不沿用旧计数。任一容量、分配或 Active 3A 失败都在
晋升前丢弃整个候选；迁移增量日志的路线注册、删除与槽位复用必须同步更新候选计数。

### 3.3 首次 Waiting 覆盖的零历史初始化

跨修订给既有同一稳定身份的 ManeuverPath 首次增加 WaitingZone 时，允许为当前
`Active` 车辆建立 `None → PreGate`，但须同时满足：源 path 没有 WaitingZone、源车辆
没有 traversal/membership，且车辆尚未越过目标 maneuver 的第一个 Gate（包括仍在
Gate 上游边末端的 boundary）。路线与当前 maneuver occurrence 锚点保持不变；这不是
目标 Waiting entry 之前任意位置都可补状态的许可，若已有更早的 Gate，仍以首个 Gate
为界。Prepare 与窗口内增量追赶应用同一规则。

初始化只设置 `PreGate`，不移动车辆，不创建 claim、membership、admission sequence
或 occupancy；首次真实 admission 仍由提交后的固定步进产生。已越过首个 Gate 且仍在
该 maneuver 内、缺失既有 Waiting authority，或需要补造 `Committed/Waiting` 历史时
均失败关闭。`Parked/Completed` 不初始化；普通快照恢复与同修订切换不使用此例外。

静默提交的期望状态从源世界捕获，使用源车辆/源 occurrence 和目标静态 Gate 独立
推导上述 `PreGate`，不得复制候选的 traversal、快照或编译路线充当期望值。除 target
origin 与此可证明的零历史初始化外，捕获字段保持源值；traversal 仍完整进入摘要，
membership/counter、运动、停车与路线逻辑仍须通过全量对拍。此规则不改变快照 wire、
runtime state 或 digest 版本，也不放宽目标 Conflict authority 不变量。

### 3.4 Conflict authority 的增量追赶

Prepare 从来源完整正本迁移 reservation、eligibility 与 lag 一次，并保存需要在最终时刻
写 `CutoverFloor` 的目标 cell address 列表，以及被目标删除的 history 按
`reference_time + retention` 计算出的最晚到期时刻。删除历史允许在 Prepare 时尚未到期；
Quiescent Commit 必须先按最终 `T_commit` 校验到期时刻，再以零部分写最终化 floor。
生产 tick 的 grant、crossing、tail-clear 与 lag history 以一条完整 tick frame 写入日志，
不会出现无法独立解释的半份 `Clearing`；
eligibility 在候选与独立期望投影中都复用完整 committed authority 谓词，除稳定
occurrence/车辆 Gate 位置外还要求目标所选 policy 当前决策为 `Candidate`；
Prepare 对 committed downstream ledger 只做一次线性分组与闭合校验，随后按 vehicle
slot 直接读取各 reservation 的 claim slice，不能在逐车迁移中反复扫描全 ledger；
只改变 binding 的 parking 更新以 `ManeuverPath + entry route edge occurrence + Gate`
重建 exact maneuver 锚点；`Clearing` 不从可能已越过 maneuver exit 的当前车头 cursor
反推 occurrence，并保留候选已有 authority。持有冲突预约的车辆转为 Parked 时，候选拒绝
该转换。重放停车路线重绑时，按下文验证原预约终点和仍受尺寸约束的机动路径出现记录。
despawn 记录在候选同步释放 authority、清 eligibility，并以候选当前模拟时间
写 `ActualClear`。静默提交只排空这些增量并最终化 address 列表，
禁止再次调用全量 Conflict 迁移。grant/tail-clear/eligibility 的 tick 变化已纳入同一
migration journal，不能退回静默点全量重算。

任意位置换道与路口跟入预约入档以后，冲突预约的新增或替换增量随同一完整帧携带授权
终点，移除增量只指定已释放的预约。日志编码、长度预留、重放、候选和独立期望
投影在同次切换中更新。同修订重放按日志顺序在预约当时绑定的路线与锚点上重建区间。
跨修订时先验证源
热账本，再以目标机动入口或等价的已验证重绑锚点解析相对 hop，对照所经边的
StableId 序列、边长和终点坐标。随后依次验证目标单车净空下界与 Gate 上界、
两侧派生物理并集、各车尚未兑现的腾让义务。仅凭相同物理并集不能替代精确出现
的映射。路线重绑增量按路权实施合同 §6.2 在候选中原子迁移原预约，使用与源命令
相同的逐车义务与锚点校验。

受配时约束的预约还随整条替换增量携带原窗口和可选的最紧窗口。33 字节的固定头中，
存在标志取 0 表示移除，1 表示无窗口，2 表示原窗口，3 表示原窗口及最紧窗口。窗口排在
固定头后、通行段前。每份按路网修订 32 字节、控制器、信号组及相位各 16 字节、黄灯起止
相对授权拍初的两个有符号毫秒差及绝对清空期限各 8 字节编码，共 104 字节。按实际数量
加收 0、104 或 208 字节，在写入任何字段前连同通行段和义务预留，超界放弃切换。

准备和追赶都用原预约获得刻度定位目标授权相位。只收紧期限，取等保留既有记录。移除预约
同步移除窗口。追赶期间新增的预约即使后来已清空，也须在处理新增记录时对应到目标相位。
静默点先按交付的目标来源、配置集、策略和步长重新绑定，核对候选使用的派生表，再从源预约
重新推导目标窗口，与候选按车逐项比较后校验规范状态摘要。准备或追赶时窗口表扩容失败按
`StagingAllocFailed` 报告，旧世界保留。
同修订换根也要重新核对目标配时依据、跟车条件和剩余预算，不重置历史期限。
未释放预约的最晚清空时刻不得早于下一拍拍末。目标修订降低前方限速时，车尾清空借道机动前
的每一处降速都必须在紧急制动档可行，否则保留旧世界。

腾让义务随预约保存（#1898，见[快照 §2.2][runtime-snapshot]），冲突预约的
新增或替换增量同时携带它的各项义务。候选原样采用，不按目标修订重算：

- 兑现不写日志。候选应用同一拍的车辆位置以后，按同一规则结束已到达所需位置的义务；
- 预约增量被替换或移除时，只处理以该预约为受益者的义务。负有义务的车辆自己的预约发生变化，不影响它对其他预约的
  义务；只有车辆被移除时，两类义务才都结束；
- 各车到位后能否为后车留足间距，按联合设计 §6.11 用世界绑定的车长和叠放间距核对。其他车辆是否造成新的妨碍，按
  同节的规则分别在源、目标修订中判定。Prepare 和静默点使用同一规则，各以当时的源世界为准。
  [限时清空][timed-clearance]涉及的门另按新旧路线各自的单车
  间距或叠放间距核对，保留原授权时刻，并按最早绝对期限验证所有未到位成员的剩余预算。
  拒绝以后旧世界不变，义务兑现、车辆驶离后可以再次尝试；
- 每份增量的长度按它实际携带的项数受检累加，计入日志的字节上界。超出时按日志溢出放弃候选，源世界不变；
- 静默点从源世界独立推导的期望状态包含各项义务，与候选的摘要对拍。

普通路口冲突预约通过上述证明后可直移。任一步失败，旧世界、命令与事件游标原样保留，
切换事件为零。

路线登记增量携带有序边与每个交接窗口，移除增量按路线身份撤销相应窗口。重放使用同一
注册与重绑检查。步进日志以同一完整帧记录活动候选的推进、前保险杠交接和预约取得或释放。
同修订重放从该候选重建两侧实际占用，核对已提交的路线游标和所持资源。跨修订追赶若遇到活动横移或其
未释放预约就放弃候选。静默点从源世界独立推导目标状态及摘要，再与候选对拍。
验收包含 Prepare 后新登记的无人路线、窗口移除及车辆开始横移，也覆盖不同车辆各持
路口冲突预约和换道预约时整次拒绝，源端两类预约均保持原有归属。[快照 §2.1][runtime-snapshot]

## 4. 状态机

```text
Prepare → Delta Catch-up → Quiescent Commit → Retire
```

- **Prepare**：在固定步进安全边界**原子完成基准捕获并开启迁移增量日志**，随后
  旧世界恢复步进、从该不可变基准构造候选。基线与日志记录之间不存在窗口——
  边界之后旧世界的每次提交都必然落入日志，否则该提交既不属于基线也不属于
  日志，追赶永远无法到达。构造失败即丢弃候选，旧世界无感知。跨修订目标
  修订在构造前按本世界执行合同复验——信号相位不短于固定步长且为步长整数倍
  （与 `install` 路径对等；候选不经 install 构造，此校验必须显式发生），
  不兼容即整体失败关闭。
- **Delta Catch-up**：候选在后台按规范顺序应用迁移增量，逐步追近旧世界提交
  点；不模拟未来、不重执行输入命令。追不上、日志溢出、迁移失败或预算超限
  即放弃候选，旧世界继续。日志消费按字节偏移续读，泵送摊还线性于记录数。
- **Quiescent Commit**：在固定步进安全边界暂停旧世界步进（含输入），排空
  日志尾，完成等价证明与摘要复核，原子换绑。证明失败即放弃候选，旧世界从
  暂停点恢复步进。
- **Retire**：新聚合与切换事件批次同界只发布一次；旧根对象在最后一个借用
  视图/令牌退出后回收，不为提前回收撤销有效借用。事务形态下提交消耗事务
  对象：换出的旧世界动态状态随事务析构同步释放，不依赖宿主后续丢弃。

三条提交前置约束：

- **在途唯一**：每世界同时至多一个在途切换；静默期原子复核活动聚合
  origin / 世界世代，base 已前移则候选过期失败关闭。事务丢失（宿主静默
  丢弃、或消耗形 `commit`/`abandon` 以错世界结算后丢弃事务对象）时来源
  世界保持在途锁定（`InFlightTransaction`）；宿主以世界级恢复入口
  `abandon_in_flight_cutover` 显式放弃在途候选——旧世界从当前状态继续、
  零事件，无在途时该入口失败关闭。
- **target 来源绑定**：候选携带目标 `CommittedNetworkSource`，晋升前与
  `targetLfcaOrigin` 完成对应验证（editable：重编译产物一致；published：引用
  一致）；未经绑定验证的 source 不晋升。
- **目标绑定执行计划**：执行计划是每世界可重建对象；提交边界前按 target
  重建/失效旧计划，激活与晋升同界——首个新修订 tick 不经旧计划执行。

[执行配置与资源设计][execution-config]进一步区分活动世界的执行
资源和候选计划，覆盖两条切换路径的准备/失败/发布寿命。该文已 Accepted，
切换继承活动世界的 `ExecutionConfig`，不改变本文的公开切换签名；执行资源与候选
计划的生命周期在实际后端接入时实施，不能把配置字段复制当作资源所有权证明。

维护暂停模式仅宿主显式声明、整个准备期停表、单独预算；不作为在线改路的
隐式语义。

### 4.1 观测与 Routing 交互（#303 G1 已接受）

准备期对外只导出活动旧聚合的观测，候选世界不可见。在旧世界成功执行的 Routing
候选注册已经成为普通路线生命周期变更，必须进入迁移增量日志并在 target 修订上按
§3 重绑/重验证，并分别消费 `route_edge_occurrence_capacity` 与
`route_conflict_occurrence_capacity`；target 任一 exact 路线出现记录总数超限时整个切换
失败关闭。候选聚合重复持有的路线热表属于 #302
峰值 retained memory，不把同一逻辑路线重复计入活动聚合的语义容量。成功提交与聚合
换绑同界递增世界世代，使旧观测导出/admission session、未注册候选和旧修订成本绑定
全部 stale；调用方在新修订先取 full，已经注册的路线句柄仍按逻辑恒等保持。切换放弃
不递增世代、不改变旧观测 stream 身份。精确合同见
`traffic-observation-and-routing-integration.md` §5。

## 5. 迁移增量日志与等价证明

- 日志是已提交变更流（术语表）的有界物化：规范排序的动态状态/生命周期变化
  与命令/事件游标。不记录未提交中间态，不重复旧世界事件。
- **覆盖区间为半开区间** [基线游标, 静默点提交游标)：区间内的提交变更进入
  候选；静默边界上已接受未提交的命令，其归属由最终游标在同一原子边界的取样
  唯一决定。不存在既不在基线也不在日志、也不由最终游标定归属的提交。
- **有界性**：字节上界（默认值由容量合同登记）；溢出即放弃候选，不截断、
  不丢弃尾记录、不降级为全量重放。放弃后宿主可显式改用维护暂停模式重试，
  除此之外不存在第二种在线降级路径。
- **等价证明**：候选状态 + 事件批次 ≡ 迁移函数作用于旧世界暂停点已提交状态。
  采用结构性增量论证（迁移增量重放与迁移函数作用等价），不在窗口内对全量
  状态重算迁移函数；叠加确定性状态摘要比对（期望值来源见 §3 逻辑恒等）作为
  独立于候选路径的损坏检测。

## 6. 切换事件批次

迁移函数生成、准备期不可见、只与新修订/状态绑定**原子提交恰一次**的规范排序
事件集合；放弃零发布，无部分可见中间态。v1 事件枚举在 §3 整体失败关闭下不含
实体消失类生命周期事件，允许空集起步；不得扩展为通用事件通道。

事件游标是世界状态的实轴（捕获/恢复如实落盘，与命令游标同构）。快照恢复把
事件游标一并回滚到快照点：恢复点之后已交付的批次按回滚语义视为未发生，宿主
消费端必须随恢复回卷自身副作用（与命令重放同界）。事件轴不提供独立于快照轴
的去重通道；批次身份由世界身份与事件游标复合构成，恢复即新流边界。游标推进
量在换绑前预检，耗尽以 `EventCursorExhausted` 先于任何突变失败关闭。

## 7. 原子晋升与共存

跨修订晋升同时清空 `latest_waiting_decisions`、`latest_transition_events` 与
`latest_conflict_decisions`，保留缓冲容量。批次中的 route/zone/stream ordinal 属于源
修订，不迁移为目标引用；历史输出须由调用方在 commit 前消费。同修订切换及失败、
放弃的跨修订事务保留原批次。

同一安全边界原子替换（全或全不）：

1. 活动聚合指向的新 `Arc<SharedNetworkRevision>`；
2. 迁移后的每世界动态状态；
3. 新 `CommittedNetworkSource`；
4. editable 聚合的 `EditableDiffBase`——「target LFCA 成为下一次 LFSD 的
   diff base」仅适用 editable 聚合；runtime-only 发布聚合没有 diff base、
   不发射 LFSD；
5. 修订绑定的 Spatial facade / 只读快照（若存在绑定）；
6. 规范排序切换事件批次。

#303 G1 已接受合同要求同一原子边界还包括：

7. 活动世界世代递增；
8. 由新 `(world_id, WorldGeneration)` 自然形成新的 `ObservationStreamBinding`，并把
   `ObservationStateSequence` 同界重置为初值 `0`；不维护第三套 stream 计数器。

以上两项不能在聚合晋升前后另行修改；成功提交后调用方不可能观察到“新根对象 +
旧世代/stream”或“旧根对象 + 新世代/stream”。放弃保持两项原值。

Spatial / Adapter 绑定失效-重绑已随 #534 交付并验证。`SpatialSession` 仅绑定
不可变共享路网修订，不持有世界身份或世界世代；Adapter 的当前 Spatial 配对必须与活动
`TrafficWorld` 使用同一根 `Arc`。成功修订切换后，此前 Adapter 消费上下文过期——
当前消费资格由世界身份、世界世代与根配对检查共同保证（世代复用 Runtime 签发的
`(world_id, WorldGeneration)`，不建立第二套切换计数器）。调用方按新根对象重新
bind，首个切换后位姿提取不落在旧根对象上（端到端以几何真值断言入 CI，非仅修订号
stamp）；旧根对象借用可以继续完成（Arc 存活语义），但其输入或结果不得未经当前消费
上下文验证进入新世界的表现提交。世界相关有效性检查由 Adapter 承担，不下沉到
Spatial。

迁移期共存内存：current 共享静态路网、retained base LFCA、target LFCA/LFSM/LFSD、
candidate 共享静态路网、scratch、旧/候选动态双份、迁移增量日志与未提交事件批次；峰值
按 §9 预算。

## 8. 失败关闭故障映射

| 故障                        | 行为                                                                                                     |
| --------------------------- | -------------------------------------------------------------------------------------------------------- |
| 描述符不一致 / 不可信       | 事务拒绝启动；旧聚合原样生效                                                                             |
| 候选构造失败（Prepare）     | 丢弃候选，旧世界无感知；零事件                                                                           |
| 世界世代耗尽                | 在任何候选暂存前失败关闭；旧聚合/世代原样生效；零事件                                                    |
| 日志溢出                    | 放弃候选；旧世界继续；零事件                                                                             |
| 追赶失败 / 预算超限         | 放弃候选；旧世界继续；零事件                                                                             |
| 语义证据缺失                | 等价证明或摘要比对失败 → 放弃候选；零事件                                                                |
| 静默期捕获/摘要预留失败     | 提交失败关闭（`QuiescentCapture` / `QuiescentDigest`）；旧世界原样继续；零事件；事务随 `commit` 消耗析构 |
| 不可映射实体（§3）          | 整体失败关闭；旧根对象/状态/source/diff base 全保留；零事件                                              |
| 保存发生在候选准备期        | 只捕获旧 `CommittedNetworkSource` 与对应 Runtime Snapshot；事务不受影响（快照文档 §5）                   |
| 事务丢失（丢弃/错世界结算） | 来源世界保持 `InFlightTransaction` 锁定；宿主以 `abandon_in_flight_cutover` 显式放弃，旧世界继续；零事件 |

「候选准备期」= 自 Prepare 起至 Quiescent Commit 原子提交或放弃之前的候选存活
全程。

## 9. G1 预算

度量协议：同机描述性基线（沿 `LF-P100-REF-01` 先例），量化部分登记初值。1.0 前
预算可依据可复现的实现、工作负载和产品证据收紧、放宽或重构；每次变化必须说明
原判据为何不再成立、更新同一事实来源，并在影响实现合同或验收结论时返回 G1，不能
在 G2 静默改口径。

| 维度               | 上限/口径                                                                                                                                                                                                                                                                                         |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 静默提交窗口       | v1 ≤ 2 个固定步进边界（调度约束），且窗口内全部工作受墙钟/主线程停顿上限约束（ADR 0021 §5 在线静默提交停顿预算）。库内可确定性判定的超限轴为追赶滞后与日志字节溢出，两者即时放弃候选；墙钟上限不在提交路径内读时钟，由本节证据与规模投影验收（跨修订二次项优化归 #531），排空量受日志字节上界约束 |
| 在线准备干扰       | 不改变旧世界已提交状态与事件语义；稳态 tick 不因准备新增分配；资源干扰描述性报告                                                                                                                                                                                                                  |
| 追赶滞后与后台资源 | 最大追赶滞后（tick 距离）与后台 CPU / 内存上限，超限即放弃候选——日志字节上限不限制滞后，候选不得无限存活、后台不得无限占用                                                                                                                                                                        |
| 迁移增量日志       | 字节上界 + 文档化默认值；溢出失败关闭                                                                                                                                                                                                                                                             |
| 候选共存峰值       | §7 共存清单全部对象的峰值按基线登记                                                                                                                                                                                                                                                               |
| 候选规范制品字节   | LFCA/LFSM/LFSD 候选 exact bytes 分别量化                                                                                                                                                                                                                                                          |
| save/load 停顿     | 见快照文档 §8                                                                                                                                                                                                                                                                                     |
| 维护暂停完整停顿   | 单独预算；只在宿主显式停表时发生                                                                                                                                                                                                                                                                  |
| 旧根对象回收延迟   | 最后借用退出后的回收延迟描述性量化                                                                                                                                                                                                                                                                |

### A 部分 初值（同修订换根，v1 同步形态）

同机描述性基线：`LF-P100-REF-01`（2026-08-28）。fixture = corridor
（`v0.2-signalized-corridor.lfca`，28 条 catalog 路线 + 双车跟车队列，
`4 ms` 固定步进）。证据分两个二进制（沿 #441 先例，计数分配器的原子
记账会污染墙钟）：`cutover_budget_evidence.rs` 出分配账本（跨样本与
跨轮确定性、切换前后稳态 tick 账本相等为硬断言，随 CI 运行）；
`cutover_wall_clock_evidence.rs`（未插桩，`#[ignore]`）出墙钟中位，
复现命令
`cargo test --release --locked -p laneflow-runtime --test cutover_wall_clock_evidence -- --ignored --nocapture`
——墙钟初值为 release profile 手动运行值（rustc 1.96.0 测得；复现命令
钉版随 #495 升为 1.98.0，数值重测属再登记），dev profile 计时不得登记。
中位数对偶数样本取中间两值平均。本表初值只覆盖同修订换根路径；跨修订
行（追赶滞后、日志、维护暂停、候选制品字节）已随C 部分（#513）在下方
登记小 fixture 投影；事件批次初值仍为空缺（随 §7 完整共存清单按规模再登记，
不视为已满足）；save/load 停顿的 editable 侧初值见快照合同 §8（#529）。

| 维度             | A 部分 初值（release，LF-P100-REF-01）                                                                                                                                                                                                                                                                                                              |
| ---------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 静默提交窗口     | v1 同步形态整次调用墙钟中位（含全部 Prepare）：外部借用保持 `0.049 ms`；世界持有最后强引用、调用内同步回收旧根对象 `0.077 ms`（上界口径）。Quiescent Commit 段为无分配原地换绑（定长灯色切片 + 槽位写）                                                                                                                                             |
| 在线准备干扰     | 切换前后稳态 tick（各 32 步）分配账本均 `0` 次分配 / `0` 字节；调用自身 349 次分配 + 75 次重分配 / 18,824 字节、净 `−25` 字节（调用内释放被替换来源 String）                                                                                                                                                                                        |
| 候选共存峰值     | 同修订 v1 共存**增量**口径：双根对象 retained 逻辑字节 `176,220` + 调用内暂存（受 allocated_bytes `18,824` 上界）。世界动态状态单份原位保持（同修订无动态双份），其常驻内存属世界规模预算、不属切换新增；§7 完整共存清单（retained LFCA/候选修订/动态双份/日志/事件批次）已随C 部分 登记小 fixture 投影（见下表）；scratch/事件批次余量随规模再登记 |
| 候选规范制品字节 | 同修订换根不产生候选制品；fixture LFCA exact bytes `420,332`                                                                                                                                                                                                                                                                                        |
| 旧根对象回收延迟 | 最后借用退出后同构根析构墙钟中位 `0.020 ms`（孤立析构；含在调用内回收的混合形态见静默提交窗口行上界口径）                                                                                                                                                                                                                                           |

### 历史C 部分 初值（跨修订直移，宿主泵式在线形态）

同机描述性基线（与A 部分 同机，`LF-P100-REF-01` 系列；2026-08-29 复测）。
fixture = `lfsd-migration` oracle 对（2 边 + 1 车位 + 1 profile 的 8 车队，
`100 ms` 固定步进；交通语义与 base 逐字节相等，恒等 oracle 前提）。证据
两分体沿 #441/#511 纪律：`cutover_cross_budget_evidence.rs` 出分配账本
（随 CI 运行，日志开启期间的干扰不变量与日志字节算术为硬断言）；
`cutover_cross_wall_clock_evidence.rs`（未插桩 `#[ignore]`）出墙钟中位，
复现命令
`cargo test --release --locked -p laneflow-runtime --test cutover_cross_wall_clock_evidence -- --ignored --nocapture`
（rustc 1.98.0 测得；dev profile 计时不得登记）。初值只覆盖小 fixture 投影：
绝对值随世界规模线性/二次伸缩，结构性口径（字节算术、日志开启期间零新增分配）
与规模无关。

| 维度               | C 部分 初值（release，lfsd-migration oracle 对，8 车队）                                                                                                                                                                                                                                                |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 追赶滞后与后台资源 | 文档化默认：滞后上限 `600` tick、每泵 `4,096` 条（`CutoverTransactionLimits::default`）；宿主经 `migration_journal_stats()` 观测滞后（tick 距离）、字节与溢出，超限由事务失败关闭放弃                                                                                                                   |
| 迁移增量日志       | 默认字节上界 `8 MiB`（`DEFAULT_MIGRATION_DELTA_JOURNAL_BYTES`，Prepare 一次预留 arena）；每 tick 恰为 `21 B 头 + 48 B × 变化车辆`（硬断言；8 车 = `405 B/tick`，千车量级 ≈ `48 KB/tick`，上界与滞后上限共同约束可追窗口）                                                                               |
| 静默提交窗口       | 两种形态分计（64 tick 窗口）：尾已泵空（在线每步泵送节奏）= 占用重建 + 终态全量重验证 + 摘要复核 + 原地晋升整段墙钟中位 `0.064 ms`；整本日志尾一次排空（全程不泵的最坏排空）中位 `0.072 ms`。账本 `57` 次分配 / `13,402 B`（arena 与旧动态同段释放，净 `−8,388,296 B`；泵送侧排空 16 记录由 pump 承担） |
| 在线准备干扰       | 日志开启期间稳态 tick 分配账本与未开启时严格相等（硬断言：日志只写预留 arena）；Prepare 自身 `154` 次分配 + `8,397,066 B`（`8 MiB` arena 预留 + 候选动态克隆 ≈ `8.5 KB`），墙钟中位 `0.041 ms`                                                                                                          |
| 候选共存峰值       | Prepare 净增 live ≈ arena（默认 `8 MiB`，按更紧滞后/字节预算可缩）+ 候选动态克隆（本 fixture ≈ `8.5 KB`）+ target 共享静态路网 retained `2,852 B` + LFSD exact bytes `1,673 B`；窗口内日志写入另计（`405 B/tick`）；§7 完整清单中 scratch/事件批次随规模再登记                                          |
| 候选规范制品字节   | LFSD exact bytes：oracle 对 `1,673 B`、迁移对 `2,142 B`；target LFCA：oracle `4,622 B`、迁移对 `3,885 B`（同目录 fixture 落盘）                                                                                                                                                                         |
| 维护暂停完整停顿   | Prepare + 排空 + 静默提交整段墙钟中位 `0.165 ms`（零步进形态；v1 无独立运行时入口，停表由宿主使用模式显式声明）                                                                                                                                                                                         |

上述表格是早期八车 fixture 记录，含历史日志布局和格式大小，不是当前规模预算。
当前普通 tick 增量为 `37 B` 头加每辆发生变化的车 `78 B`，另加实际 Waiting/Conflict
增量；默认 arena 仍为 `8 MiB`，不能直接把历史 64 tick 窗口扩成万车 fixture。

### 当前重验证与规模证据（#531）

重叠复核沿用道路准入的车身截断和零进度入口点唯一性判据（`vehicle-following.md`
§7.4），从相关物理边桶查询并排除自身，保留 live 序的实体校验与首错。候选首次
需要时可失败重建；同一轮批量复核复用它。车辆 tick 增量使其失效，生命周期增量
维护旧/新登记，晋升一并交换候选索引。预留失败返回 `StagingAllocFailed`，旧世界与
事件不受影响。跟车占用索引不登记退化入口点，不能直接替代准入索引。

摘要按路线实例预分组，源侧期望仍独立捕获和规范化；保留两份摘要比较及全部既有
失败原子性。现行摘要版本为 12（`RUNTIME_STATE_DIGEST_VERSION`，BLAKE3-256；
snapshot_digest 合同）；#531 当时的证据产生于摘要版本 7（SHA-256 时代），历史
测量保持 v7 身份，不改贴现行版本。该优化消除每条路线全扫车辆的分组成本，不改变摘要
原像。

规模证据使用同机 Rust 1.98 release、单世界千车/四千车/万车、256 条八公里物理边，
其中使用 16 或 256 条边，4.5 米车辆按十米间距分布；target 仅把限速从 15 提高到
16 米每秒，路线、profile 和当前状态均可直移。准备时不步进，在线窗口只推进两拍；
万车普通日志为 `1,560,074 B`。路线数另取万条验证分组成本，不展开全部组合。

- `cutover_scale_evidence`：未插桩墙钟，三个样本中位；区分准备、泵入、尾已泵空／
  有界尾排空的静默提交和零步进维护暂停。
- `cutover_scale_allocation`：独立计数分配器二进制，分别报告准备、摘要和提交分配。
- `kernel::spawn_overlap_tests::cutover_overlap_scale_evidence`：候选访问计数与索引
  retained-memory；普通回归另验证批量复核只冷建一次以及生命周期维护。

同机对照的基线为 `d5bc2b64f277294f532844df5fa04ae4194b6b29`。每轮万车重叠候选从
`99,990,000` 次降为 16 边的 `6,240,000` 次、256 边的 `380,640` 次；该 fixture 候选索引
保留 `137,216 B`，纳入 Derived owner 账本。完整耗时与分配记录由交付 PR 关联。

不再使用旧秒数推算或「仅有两个超线性项」概括当前实现。密集单边仍可二次退化，
日志重放中的活动序／Waiting 聚合重建、快照捕获、规范字节构造和回收仍计入真实停顿。
这些规模 fixture 不证明代表性城市工作负载或在线停顿预算已满足；分段提交、墙钟中止与
其他聚合优化属于独立范围，后续整体画像由 #583 承担。

### 2026-10-19 再登记（#537，exact head `6cf9056365dcf106bedeba85035863c4fda5a8c1`）

同机 LF-P100-REF-01、rustc 1.98.0、Windows build 29683（OS 已更新，与上表不作墙钟回归比较）。
本节为该 fixture 的当前基线；不替代上方各初值表。小 fixture 墙钟（未插桩，中位）：A 部分 口径
整次调用外部借用保持 `0.023 ms`、调用内同步回收 `0.039 ms`、旧根对象孤立析构 `0.008 ms`；
C 部分 口径 Prepare `0.025 ms`、尾泵空提交 `0.032 ms`、整本排空 `0.060 ms`、维护暂停
整段 `0.082 ms`（维护暂停窗实况含目标修订构建与二次规范校验，且 paused 形态泵为空转，
窗口构成披露与规模档差异见 [#537 研究报告][target-path-baseline] §2.4/§2.5）。跨修订日志算术
`37 B 头 + 78 B/变化车` 硬断言随 CI 保持。#531 规模 fixture 3 样本中位（µs）：

| 车辆/边/路线（模式） |   准备 |  泵入 |                  提交 | 独立摘要 |
| -------------------- | -----: | ----: | --------------------: | -------: |
| 1k/16                |    745 |   107 |                 1,408 |      263 |
| 1k/256               |    530 |   106 |                 1,266 |      295 |
| 4k/16                |  6,558 |   459 |                 9,223 |    1,241 |
| 4k/256               |  1,689 |   431 |                 4,528 |    1,199 |
| 10k/16               | 36,797 | 1,114 |                43,816 |    2,837 |
| 10k/256              |  5,128 | 1,091 |                11,840 |    2,930 |
| 10k/256/万路线       | 11,270 | 1,197 |                19,991 |    4,896 |
| 10k/256（drain）     |  5,387 |     0 |                13,626 |    3,130 |
| 10k/256（paused）    |  5,386 |     0 | 11,805（整段 17,112） |    2,839 |

万车 256 边提交的仓内对照锚点为 #583 证据的三样本中位 `99.266 ms`（298da8a8）；
当前值与之及 `18c64ced`/`dada8b4a` 等占用重建/重叠索引改动的方向一致，但未做受控
A/B 归因。以上仍是同机描述性口径；3 样本中位不构成正式预算判定（本文未定义多轮
静默窗口认证协议），事件批次余量与 scratch 随规模的登记义务不变。完整记录、原始
输出与复现命令见固定提交中的 [#537 研究报告][target-path-baseline]（结果表为数值正本）。

## 10. G2 边界与必测义务

G2 回写（A 部分 落定，#511）：

- `WorldBinding` 的世界身份由宿主指定，同一宿主进程内一个身份只属于一个逻辑世界。
  Rust 构造参数与 `world_id()` 访问器均使用
  `laneflow_runtime::WorldId`，见[具名安装设计][named-world-install]。活动世代为字段私有的
  `WorldGeneration(u64)`，`install` 从 `0` 开始，成功切换 checked `+1`，耗尽在
  暂存前以 `WorldGenerationExhausted` 失败关闭。Runtime 通过
  `TrafficWorld::world_binding()` 签发当前身份/世代；事务启动时两者逐项比对，
  因而同 origin 的旧描述符也不能发生 ABA 复用。命令基线游标已随B 部分（#512）
  落地为真实已应用输入命令计数，事务启动逐项比对（失配即
  `BaselineCommandCursorMismatch`）；事件基线游标已随C 部分（#513）成为
  真实轴：`world_binding()` 签发已提交切换事件计数，事务启动逐项比对
  （失配即 `BaselineEventCursorMismatch`），快照 wire 同轴贯通。
- 同修订等价证明精确形式（v1）：结构不变量（边/车位计数相等 + 逐路线对
  target 修订重编译成功）加逻辑恒等 oracle（切换与未切换世界在切换边界与
  每一步之后比对完整规范化已提交状态：tick/时间、全部车辆整值状态、
  位姿来源、信号灯色组、停车占用）。等修订号 ⇒ 语义载荷相等 ⇒ 重编译
  确定性同构，因此 Prepare 段路线内容/计数失败在合法输入下结构性不可达，
  作为防御性闭合保留。#303 将 compiled-route 热表改为可失败预留后，v1
  可注入 Prepare 失败包括候选表或路线编译缓冲预留失败
  （`StagingAllocFailed`）与占用重建容量预留失败
  （`OccupancyRebuild(OccupancyAllocFailed)`）；两者都在提交前返回并保持旧聚合不变。
- 同步形态边界：Prepare 与 Quiescent Commit 在同一次 `&mut self` 调用内
  完成，无 tick 交错、无并发候选；「稳态 tick 不因准备新增分配」的 v1
  可测形式 = 切换前后稳态 tick 分配账本相等（实测均为零，§9 初值表）。
- C 部分（#513）回写：迁移增量日志字节默认值 `8 MiB`（Prepare 一次预留
  arena、溢出粘性失败关闭）、追赶滞后上限默认 `600` tick 与每泵 `4,096`
  条（`CutoverTransactionLimits::default`）、切换事件批次枚举 v1 仅
  `RevisionCutoverCommitted`（恰一次交付；事件游标成为真实轴，在
  `world_binding()` 签发入口按 `BaselineEventCursorMismatch` 收紧）、
  维护暂停 v1 形态 = 宿主停表使用模式（Prepare 与静默提交之间零步进，
  停顿单独计量，无独立运行时入口）。save/load 停顿已随B 部分（#512）按
  快照文档 §8 登记 published 初值（editable load 空缺不视为已满足）；
  Spatial 重绑义务已覆盖（#534）：Adapter 维护暂停式切换 + 消费上下文
  失效-重绑端到端必测入 CI（`laneflow-bevy/tests/revision_cutover.rs`，
  含同修订换根与 ABA 回旧根对象），空缺行就此回写。
- Prepare 的 v1 形态（C 部分 登记）：候选构造（结构克隆 + 直移 + 全量
  重验证）在 `prepare_cross_revision_cutover` 调用内同步完成——宿主泵式
  单线程下其阻塞量与「首个泵内构造」等价，仅支付时点不同；失败关闭
  语义与合同 §4 一致（构造失败即关闭日志、旧世界无感知）。分段构造与
  线程化后台属未来形态，引入时回写本节。
- 跨修订直移精确形式（v1，C 部分 落定）：候选 = Prepare 边界的结构克隆
  （槽位布局与旧世界一致，当期句柄恒等保持）+ LFSD 认证（O(1) 长度、
  SHA-256、注册表校验、绑定行与两侧 origin 逐项交叉验证）+ 两侧
  `SharedIdentityIndex` 序数重绑（`None` 即引用不存在）；追赶只应用迁移
  增量，生命周期增量写入即重验证；静默期摘要复核期望值 = 旧世界捕获 +
  target origin 头部替换 + §3.3 首次 Waiting 覆盖的独立零历史初始化；最终命令游标由
  静默边界原子取样写入候选后参与摘要与晋升。
- 正式审阅轮回写（C 部分）：Prepare 对目标修订执行信号程序 × 本世界步长的
  install 对等校验（不兼容即 `TargetSignalProgramInvalid`，先于 LFSD 认证与
  开启日志）；泵送按记录边界字节偏移续读（`records_from`），消费摊还线性；事件
  游标推进量在两入口换绑前 checked 预检（`EventCursorExhausted`）；
  `commit` 消耗事务对象，换出的旧世界随事务析构同步释放（§4 Retire）；
  重绑表四张稠密映射走同一可失败预留（首个C 部分 审阅补轮），事务丢失的
  世界级恢复入口 `abandon_in_flight_cutover` 登记 §4/§8，事件批次与提交
  记录 `#[must_use]` 防语句位静默丢弃交付。每次安装或冷恢复创建独立的安装记录，
  与该实例的切换候选共享。同一实例每次成功开启日志都递增 `migration_epoch`。
  `pump`、`abandon` 和 `commit` 接触日志前核对实例、世界身份、世代和开启轮次。
  失配时返回 `TransactionWorldMismatch`，不得消费或关闭新日志。安装记录的实例身份与
  开启轮次仅用于进程内配对，不进入快照和状态摘要。失败结算
  显式释放候选动态表与重绑表；候选信号灯色切片同走可失败预留。重验证
  全状态闭合（第七轮）：速度上限与后缀准入对 Parked/Completed 同样生效
  （快照恢复经 spawn_vehicle 全状态重建，迁移存量必须同判据），Completed
  须恰在末边末端（与恢复侧 `InvalidCompletedState` 同判据——目标加长
  末边时旧端点属不可映射）；事件批次构造改可失败预留；候选五张动态表
  （routes/free_routes→`route_capacity`、vehicles/free_vehicles/
  live_order→`vehicle_capacity`）补齐 install 同构容量余量。边界登记
  （第八轮，已随 #532 落地）：静默窗口的摘要构造（`capture_snapshot` 与
  `deterministic_state_digest`）继承快照轴的分配画像（save 路径同形态），
  现已按轴失败关闭化——capture 与摘要的全部预留（含句柄查表与 source 克隆）
  可失败，失败映射 `QuiescentCapture` / `QuiescentDigest`（语义准确，不冒充
  `StagingAllocFailed`），旧世界原样、零事件、清点后重开事务可提交；`LFRS`
  wire 编码（FlatBufferBuilder 内部分配）不属失败关闭可达面，保存路径的失败
  关闭由捕获侧承载（快照文档 §5）。第九轮：
  失败结算后事务不滞留目标根对象的任何 Arc——事件与摘要只捕获 origin 小值，
  候选骨架换绑回旧世界根共享（旧世界存活期间零边际内存）。第十轮终态：
  候选字段 Option 化，失败结算整体置 `None`——已结算事务只剩 Copy 字段，
  新旧根对象的任何 Arc 与动态表都不滞留（观测入口对已结算事务按内部不变量
  panic）。

必测义务：§8 每类故障的注入测试（保全旧值 + 零事件）；静默提交窗口两类超限
放弃；维护暂停重试端到端；不可映射整体失败与宿主清场重试（引用不存在与重绑
非法各至少一类）；事件批次恰一次（含空批次零重复）；晋升无中间态；句柄跨
切换有效；在途唯一（过期候选失败）；摘要比对捕获候选侧损坏；策略种类与派生
版本不匹配拒绝；target 来源绑定验证；旧根对象借用回收与 Spatial 重绑；在线准备
干扰不变量（准备期稳态 tick 零新增分配、旧世界事件语义不变的确定性断言）；
追赶滞后超限放弃；信号程序不兼容拒绝与放行对照（对齐程序推进到 LFSD 认证）；
事件游标耗尽两入口失败关闭；事务消耗后旧世界释放的弱引用断言；日志偏移
续读的预算断点不丢记录（泵分段等价）；重绑预留失败即关闭日志；错世界消耗
结算后的世界级恢复路径与无在途失败关闭；恢复后旧事务对新日志失败关闭；
失败结算释放候选（动态表与重绑表清空的 test-only 断言）；信号灯色预留
失败注入；Parked 车辆拒绝后缀的 Prepare 端到端；Completed 末端不变量
直测（拒绝与放行两侧）；候选容量余量断言；失败结算释放目标根对象与旧根对象的
弱引用断言（后者含丢弃世界后的端到端形态）；静默期捕获/摘要预留失败注入
（预期与候选两侧共四个消费点，失败关闭零事件、清点后重开事务恰一次提交；
capture 失败的世界无感知与可重试——save 侧同承载）。#303 接缝还必须覆盖世界世代/观测 stream/
`observationStateSequence` 与 root 同界原子变化、target 路线 edge/conflict occurrence
容量 max/max+1 与超限零提交，以及 abort 三者完全不变。冲突接缝还必须覆盖 target
计数增减、same-revision 安全态恒等、cross-revision 新增或延长 clearance 的 Active 3A
拒绝，以及窗口内路线注册/删除/槽位复用后候选计数与晋升世界一致。
当前 parking 接缝证据覆盖：状态矩阵与 Reserved route ownership；virtual selected
entry exact 重绑；capacity increase/safe decrease/unsafe decrease；target missing/wrong-kind；
同 `progress_mm` 非零 carry 的越界反例；parking reserve/park/leave 与 parked
spawn/despawn 的增量追赶；任一失败保全旧 world/snapshot 且零发布。explicit entry 前移且
仍前向可达的放行、移到 cursor 后方的拒绝继续属于完整回归矩阵。

[timed-clearance]: borrowed-turn-timed-clearance.md#restore
[adr-0020]: ../adr/0020-compiler-owned-static-network-and-static-image.md
[adr-0021]: ../adr/0021-traffic-infrastructure-and-host-boundary.md
[adr-0025]: ../adr/0025-checked-canonical-network-and-shared-static-network.md
[adr-0029]: ../adr/0029-retire-precompiled-static-route.md
[shared-static-network]: shared-static-network.md
[runtime-snapshot]: traffic-runtime-snapshot.md
[routing-integration]: traffic-observation-and-routing-integration.md
[retire-precompiled-static-route]: retire-precompiled-static-route.md
[parking-system]: parking-system.md
[right-of-way]: traffic-runtime-right-of-way-policy.md
[lateral-handoff]: cross-section-stationing-and-lateral-geometry.md#41-从换道意图到一次路线交接
[execution-config]: traffic-runtime-execution-config.md
[named-world-install]: traffic-runtime-execution-config.md#named-world-install
[target-path-baseline]: https://github.com/illusion-tech/laneflow/blob/e267d4c9eead22d14f7111555a70c70637cd9f04/research/issue-537-target-path-baseline/README.md
[issue-1904]: https://github.com/illusion-tech/laneflow/issues/1904
[adr-0036]: ../adr/0036-participant-profile-set-and-road-design-vehicle.md
[participant-profile-set]: participant-profile-set.md
[borrowed-lane-turns]: borrowed-lane-turns.md
