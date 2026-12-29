+++
schema_version = 1
id = "design-traffic-runtime-right-of-way-policy"
kind = "design"
status = "accepted"
revised_date = "2026-12-28"
summary = "定义路权策略编译与正式冲突仲裁合同。"
scope = "官方编制来源、LFCA、共享静态路网、策略绑定、信号解释、冲突资源、 运行时快照与修订切换"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/1272", "https://github.com/illusion-tech/laneflow/issues/284", "https://github.com/illusion-tech/laneflow/issues/1509", "https://github.com/illusion-tech/laneflow/issues/1512", "https://github.com/illusion-tech/laneflow/issues/1723", "https://github.com/illusion-tech/laneflow/issues/1859", "https://github.com/illusion-tech/laneflow/issues/1898", "https://github.com/illusion-tech/laneflow/issues/1903", "https://github.com/illusion-tech/laneflow/issues/1904"]
related = ["adr-0036", "design-borrowed-lane-turns", "design-participant-profile-set", "design-waiting-zone-conflict-right-of-way"]
+++

# 路权策略编译与 ConflictArbiter 实施合同

<a id="applicability"></a>
## 适用边界与依据

本文定义路权策略与正式冲突仲裁。§3.3 的本拍有效法规决定已随 #1272 实现交付。
§3.4 的按相位解释已随 #1723 实现交付。

§3.2 按 [#1904][issue-1904] 与 [ADR 0036][adr-0036] 覆盖路网声明的全部参与者类别。
世界安装时建立车型到类别的对应表的设计见[参与者配置集与设计车辆][participant-profile-set] §3.6。

[借道转弯设计][borrowed-lane-turns] §6 的门规则、让行目标与间隙参数已接入隔离验收。
世界绑定复核借道路径每道门和每个通行段对应的全部有效类别。借道流向同区所有普通流让行，
优先级严格较低。共用冲突区的借道流同级，互不设置让行边。生产入口仍拒绝借道输入。

设计依据： ADR 0009、0019、0025、0028、0029；
[`waiting-zone-conflict-right-of-way.md`][waiting-zone] §6

## 1. 决策与适用关系

本文把 #235 已接受的算法合同落实到当前 compiler → LFCA → `SharedNetworkRevision`
→ `TrafficWorld` 路径。Waiting 本地状态仍由 #282 拥有，路线冲突出现记录仍由 #559
合同定义。本文不复制 directed ETA、gap、组合资源账本或循环等待算法；其唯一算法
依据仍是联合设计 §6.3–§6.10。

已确认的产品范围是：中国机动车普通红灯条件右转，以及一套具名、显式选择的参考
间隙参数。法规依据和机动车支持边界见联合设计 §6.2.1–§6.2.2。本文新增的输入形状、
版本矩阵和迁移细节与正式生产路径共同实现；§8 的完整版本组合必须原子交付，不能
拆分发布其中一部分。合并与发布状态以 GitHub 为准。

本次选择：

- 两个官方前端都进入共同有类型模块；不新增法规文件加载器、脚本表达式或 Runtime 回调。
- 路权策略集（`RightOfWayPolicySet`）是新增的唯一独立静态实体；规则、间隙参数和依据
  是策略集的局部成员，不为每个组合派生稳定实体。
- 每个世界只显式选择一份策略集；策略内容由所安装的路网修订固定。
- 信号解释产生候选，`ConflictArbiter` 决定车辆实际放行。Controller 继续只推进灯态。
- 编译器和共享静态路网持有只读解析表；world 持有时钟相关阈值、车辆意图和可变资源。
- 新能力、存档与切换闭环、旧保护移除一次性交付；不会单独发布提前放开保护的中间态。

## 2. 来源、身份与值域

### 2.1 正式输入

合成有类型 DSL 的 `SyntheticModuleBuilder` 与道路编辑来源的 builder/reader/writer
新增同构 `RightOfWayPolicySetInput`。道路编辑 FlatBuffers 跟随 §8 原子升级，保持
`LFRE` 根版本的前置拒绝；新增来源字段与 LFSM 编码登记见 §4.4。
两条前端均按现行 import、module namespace、来源位置、
预算和失败原子性规则接入；不从 LFSM、外部 URL 或 Runtime 对象回填缺失声明。

同一策略集及其局部成员由一个来源模块拥有；成员可引用已导入模块中的 stream、Gate
和 class。不能把一份策略集拆成无显式所有者的跨模块补丁，也不新增第三条 merge API。
引用旧 Identity 种类时复用现有 typed reference；新增策略实体使用同样的 module/key
寻址机制。

### 2.2 身份与法规来源

Identity registry revision 从 3 升为 4：新增 `EntityKind::RightOfWayPolicySet = 24`，
slug 为 `right-of-way-policy-set`；新增 `FieldTag::RightOfWayPolicySetKey = 35`。
身份字段顺序为 `(AuthoringNamespaceId, RightOfWayPolicySetKey)`。既有种类、字段代码与
Identity v1 编码不变；registry revision 不进入身份原像。未改变身份字段的既有实体
保持原 StableId；增加新种类的独立 known vectors，保留既有向量作为回归证据。

法规身份（`RegulationIdentity`）是值，不是第二个稳定实体：

```text
RegulationIdentity { jurisdiction, version, source? }
RightOfWayPolicySet {
  policySetKey,
  regulation,
  evidence[], gapProfiles[], streamRules[], gateRules[]
}
```

`jurisdiction/version/source` 复用现有准入法规来源的字符串验证和值语义；实现时将
`AccessRegulationInput` 的共同值定义收敛到一处，不保留两个分别解释法域的模型。
这不让 AccessRule 的来源信息获得路权裁决能力。既有准入来源的一致性检查继续执行；
被选策略与已声明 Access regulation 的法域、法规版本必须一致，source URL 不代替版本。

每条门合规规则与通行流规则必须具有可追溯依据：要么继承策略级非空
`regulation.source`，要么有非空 `evidenceKeys`，且每个 key 都解析到该策略的非空
locator；两者同时缺失即编译失败。仅在策略中存在未被规则引用的 evidence 不满足
要求。策略级来源须适用于继承它的规则，特定标志或局部限制可另附规则依据。
法规解释引用对应版本的法规或条款；工程参考与合成测试策略可以引用项目版本化设计
或 fixture 说明，并如实标识其工程性质，不伪称法规。此检查验证来源存在和引用闭合，
不声称自动证明法义正确，也不联网抓取或验证页面存活。

业务时间、历法和规则启用时机由宿主产品拥有，适用于游戏、数字孪生、仿真等接入场景。
宿主可以依据真实日期、历史回放时间或自定义历法选择策略；LaneFlow 按显式选择的
策略身份与版本执行规则，不要求真实公历、不读取宿主墙钟，也不按日期筛选策略。
法规版本及来源用于固定规则含义和审计追溯。外部业务时间与数据的接入由宿主转换为
既有正式编制输入、策略选择和运行时命令；核心不内置特定产品的业务日历或数据服务。
固定步进的模拟时长仍用于运动、信号相位与间隙计算，不能替代业务日期或由墙钟隐式推进。

局部 key 使用现行编制 key 值域、不做 Unicode 归一化；各成员种类内 key 唯一。
`(policy StableId, member kind, member key)` 是持久归因地址，dense ordinal 只在当前修订内
有效。参考间隙参数另有必填 `parameterVersion`，与法规版本分开。

### 2.3 成员输入

| 成员       | 字段                                                                                                                       | 约束                                                                                      |
| ---------- | -------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| 依据       | `evidenceKey, locator, description?`                                                                                       | 只读来源；非空 locator 不触发网络抓取                                                     |
| 间隙参数   | `profileKey, parameterVersion, minimumLeadGapMs, minimumLagGapMs, clearanceBufferMs`                                       | 三项均为 `u64` 毫秒，允许零；无隐式数值默认                                               |
| 通行流规则 | `ruleKey, stream, participantClasses?, priority:i32, yieldToStreams[], gapProfileKey?, evidenceKeys[]`                     | class 省略为 fallback、显式空集拒绝；yield 有项时必须绑定局部 gap profile，空时必须省略   |
| 门合规规则 | `ruleKey, gate, participantClasses?, interpretation, prohibition, evidenceKeys[], protectedPhases[]?, permissivePhases[]?` | class 同上；interpretation 与 prohibition 是 §3 的封闭枚举；两组相位只用于代码 6，见 §3.4 |

所有集合拒绝重复引用；canonicalization 对集合按稳定身份或局部 key 排序。顺序不
承载让行优先级。引用不存在、非法值、重复 key、来源未导入均按现行 compiler
错误前缀之后的 policy 阶段报告，不留下半份模块。

## 3. 灯态解释与禁令

### 3.1 封闭解释类型

门合规规则不接受用户脚本、自由条件字符串或“直接 grant”。`interpretation:u8`
采用以下闭合登记；表中 `P` 为 Protected 候选，`Y` 为 Permissive 候选，`U` 为
Uncontrolled 候选，`D` 为 DenyAndStop。

| 代码 | 类型                         | 必需 signal binding     | 红  | 黄  | 绿  |
| ---- | ---------------------------- | ----------------------- | --- | --- | --- |
| 0    | `Uncontrolled`               | 无                      | U   | U   | U   |
| 1    | `ProtectedGroup`             | Group                   | D   | D   | P   |
| 2    | `PermissiveGroup`            | Group                   | D   | D   | Y   |
| 3    | `CnCircularRightTurn`        | Group，适用的普通圆形灯 | Y   | D   | Y   |
| 4    | `DirectionalRightProtected`  | Group，适用的右转方向灯 | D   | D   | P   |
| 5    | `DirectionalRightPermissive` | Group，适用的右转方向灯 | D   | D   | Y   |
| 6    | `PhasedGroup`                | Group                   | D   | D   | P/Y |

代码 6 的绿灯结果按 §3.4 逐相位取 P 或 Y，黄灯困境区沿用的保护等级同样按该节导出。

当前 `MovementInput` 只有引道身份，没有转向分类。本次在两个正式来源及共同模块中
增加可选机动方向（`ManeuverDirection`），闭合值为 `Straight=0, Left=1, Right=2,
UTurn=3`；缺字段表示未声明，不能推断为直行或右转。方向是 Movement 的非身份属性，
不参与 StableId；对应 LFCA 3/6 既有 Movement 表新增可选 tag 7 `turnDirection:U8`。

无信号绑定时不读取虚构灯色，表中三个 U 只表示结果与灯色无关。代码 3、4、5 必须
绑定显式 `Right` 的 Movement，代码 6 与代码 1、2 一样不限转向；编译器核对机动元数据
和规则输入，不从空间角度猜测。圆形灯与方向灯是该 Gate 的受检解释声明，SignalGroup
仍只提供 indication；引用同一 group 不等于可以把不适用该方向的箭头灯指定为右转解释。

灯型声明在同一共享静态路网的整个 Gate 范围内必须一致，不能按 policy 或车型改变物理事实。
编译器汇总所有策略中指向该 Gate 的门规则，代码 3 声明圆形灯，代码 4/5 声明右转
方向灯；两类声明并存即拒绝，即使分属不同 class、策略或被 specificity 遮蔽。
代码 1/2/6 不声明灯型，也不能覆盖已有声明；代码 0 与 Group 绑定不相容，仍按绑定
检查拒绝。Protected/Permissive 与车型禁令可以不同，均不改变 Gate 的物理灯型。
该校验独立于 protected coherence，在共同编译管线及受检 LFCA 的共享静态路网构建中执行；
不新增灯具实体或另一份可与规则矛盾的持久化灯型表。

`CnCircularRightTurn` 是本轮已核实红灯右转规则的有限解释类型，不声称完整中国
交通法行为。黄灯仍采用已接受的限制性 PreGate 策略；已 crossing 的车辆按 reservation
继续清空，不倒退或重新施加入口停止线。熄灭、闪烁、故障信号与现场交警指挥未进入
当前三灯态合同，不能用 None、未知 enum 或缺失 group 冒充这些状态。

`prohibition:u8` 为 `None=0 | Always=1 | OnRed=2`。None 是显式输入；缺字段不能
补 None。Always 拒绝所有入口候选，OnRed 只在绑定 group 为红时拒绝，Uncontrolled
不得使用 OnRed。永久 Access deny 继续按其原有优先级和 specificity 求值，不能被
门合规规则覆盖。实际标志条件由官方编制来源明确给出，不运行文本识别器。

### 3.2 解析与候选合成

对每份 policy 分别解析：静态 Access 允许到达的 `(Gate, ParticipantClass)` 恰好选择
一条门合规规则，可能进入 Conflict passage 的 `(stream, ParticipantClass)` 恰好选择
一条通行流规则。按序号遍历路网声明的全部类别，包含尚无车型使用和仅作为继承祖先的类别。
不能用另一份策略的规则补齐缺项。
两类规则先执行 nearest-ancestor specificity；通行流规则随后按 priority 选择，最高
优先级仍有多重匹配则拒绝。门规则没有 priority，同 specificity 多重匹配即拒绝。
不按声明顺序挑选；其余规则合法性、coverage-min 和 protected coherence 继续执行
联合设计 §6.2。

编译得到 `ResolvedGatePolicyCell` 与 `ResolvedStreamRule`：每个 cell 回指稳定规则
地址，并只含 typed ordinal、封闭枚举、整数和 flat ranges。pure Waiting 的门合规
求值仍有效，但没有 Conflict stream row 就没有法规 priority，不能伪造 0 priority。

准入和路权选择只依赖参与者类别。同类别的不同车辆配置共享解析结果，但各配置的
身份、车长、速度、加减速度和跟车安全参数仍独立保留，供运动、占用、ETA 与清空判断
使用。不同类别分别解析，不能仅因继承同一父类或当前结果相同就合并。外观差异由宿主
表现层处理，不增加路权解析维度。

运行时先用解释类型和 committed aspect 产生 signal/regulatory result，再组合 Access
及其他有效 deny。原有 `group_is_restrictive` 的红灯布尔结果不能先成为无法撤销的停止
约束，否则圆形红灯右转永远无法进入候选。这个修改只替换法规解释入口，不取消 leader、
Waiting、ParkingStop、RouteEnd 或 no-overlap 约束。

参考中国策略必须覆盖：普通圆形红灯右转有条件候选、右转箭头红灯拒绝、禁令拒绝、
同车道前车等候、被放行冲突车流优先、没有方向灯时转弯让直行及相对方向右转让左转。
规则配置的 priority/yield 集必须满足这一受测拓扑的相容性；provenance 标签不是法律
正确性的自动证明。没有建模的行人、非机动车仍是支持边界，不能伪造为零冲突输入。

### 3.3 本拍有效法规决定与黄灯困境区（#1272）

运行时对每个（车辆, route gate occurrence）组合求值**本拍有效法规决定**：输入为
拍初快照中的灯态、profile、本车速度与到该门停止线的路线距离；纯 aspect→decision
解释表保留为输入件。规则只有一条：限制性黄灯下，若按紧急减速度的完整停车可行性
不成立（能力判据，独立于 raw proposal），该门对该车当拍为许可。许可的边界：

- **候选保护等级维持原判级**：保护型解释保留 Protected；许可型、让行型解释保留
  Permissive 及其让行义务（Protected 在候选排序与让行间隙求值中的既有差异不得被
  豁免改变）；独立禁止通行规则继续拒绝。
- 豁免仅在黄灯生效，不解除任何既有策略在红灯下作出的 DenyAndStop；红灯仍按
  §3.1 解释表及独立禁令求值（`CnCircularRightTurn` 红灯 Permissive 不变），
  不增加任何黄转红宽限。
- 许可只解除该黄灯造成的拒绝；资源授权、下游空间与 no-overlap 继续独立生效。
- 停止目标查询、冲突候选生成、实际 traversal、事件与校验一致消费同一决定，
  不得各读各的灯色。

回归必须覆盖：原本红灯拒绝的门即使车辆不可停也不因困境区规则取得许可；既有
圆形红灯条件右转继续产生 Permissive 候选并继续履行让行与资源义务；原为
Permissive 的黄灯困境区车辆面对具有优先权、尚未占用冲突格的接近车辆时仍受
让行间隙判定。清空与准入边界见 `signal-system.md` §6 与
`traffic-runtime-vehicle-placement.md`。

### 3.4 按相位解释（#1723）

**问题。** 同一信号组在一个周期的不同绿灯相位，可以分别给出保护放行和许可放行，
而可见灯色始终为绿。SUMO 来源以同一 link 在不同相位的 `G` 与 `g` 记录这种差别，
不记录灯面形状。代码 1、2 对整个 Gate 固定一种保护等级，写成任一种都会改变来源
语义：全写保护会让 `g` 时段跳过让行间隙求值，并被保护一致性检验拒绝；全写许可会丢失
`G` 时段的保护等级。固定 LuST 的 2,341 条受控机动中有 411 条属于这种情况，均包含
一段 6 s 保护绿，其中一条另有一段 31 s 保护绿；各控制器的相位数最多为 14。来源统计与
统一写许可的差异见[#1723 核实记录][issue-1723-verification]。

**声明。** 代码 6 `PhasedGroup` 在门合规规则上携带两组信号相位引用：
`protectedPhases` 与 `permissivePhases`。代码 6 必须同时携带两组且均非空；代码 0–5
必须两组都省略。两组按 SignalPhase 稳定身份引用，必须满足：

1. 每个相位都属于本 Gate 所绑定信号组的所属控制器；
2. 该信号组在每个被引用相位中的灯态为绿；
3. 两组之间无交集，组内无重复；
4. 两组的并集恰为该信号组在其控制器中全部为绿的相位。

全部绿灯相位同为保护或同为许可时，只能写代码 1 或 2，不接受只有一组的代码 6；
同一语义因此只有一种规范表达。规则按策略集、Gate 与参与者类别作用，与代码 1、2
相同；不同策略或类别可以给出不同的相位划分。代码 6 不声明灯型，灯型一致性检验
按代码 1、2 处理；不新增灯具实体，SignalGroup 仍只提供灯色，SignalAspect 不增加
保护等级。来源未记录灯面形状时，不以箭头灯推断保护时段。

相位以稳定身份引用。重排控制器的相位不改变规则含义；删除、拆分或新增绿灯相位后，
未同步更新的规则在编译时拒绝，不自动补齐或沿用旧划分。共同编译管线和受检 LFCA 的
共享静态路网构建分别执行上述检查。

**相位保护等级表。** 共享静态路网构建为每条代码 6 的解析规则派生一张按控制器相位
位置索引的保护等级表，不写入 LFCA：

- 绿灯相位取所在集合的等级；
- 黄灯相位沿周期向前跳过连续黄灯，取最近一个绿灯相位的等级，作为 §3.3 困境区沿用的
  保护等级；向前先遇到红灯的黄灯相位使该规则拒绝；
- 红灯相位为 DenyAndStop，独立禁令照常生效。

**运行时决定。** 代码 6 的门决定输入为解释类型、灯色，以及信号组所属控制器在求值
时刻的相位位置。灯色与相位位置取自同一时刻；拍初与拍末决定、放行时刻预估、困境区
判定、生成与恢复都遵守这一点。相位位置由已提交的时钟与静态时制重建，不新增每世界
状态，运行时快照与存档内容不变。“灯色不变、保护等级改变”的相位切换必须得到与灯色
变化同等的处理，任何按灯色变化失效的缓存或提前返回，都须同时以相位边界失效。

**保护一致性。** 现行检验以“门 × 相位”为粒度：代码 1、4 的门在其信号组全部绿灯
相位受保护，代码 6 的门只在 `protectedPhases` 中的相位受保护。同一冲突区内受保护的
门须属同一控制器，且任一相位不得同时保护两个门；其余规则不变。

**不改变的内容。** 通行流规则的让行关系仍是静态的；保护候选仍只跳过让行间隙求值，
冲突占用、预约、下游空间与 no-overlap 照常生效。内部等候点的义务和已入场车辆的占用
不随入口相位变化。来源在同相均为 `G` 时仍声明让行的机动（固定 LuST 中为 `-30132`
请求 13 与 `-25286` 请求 15）不由本节处理；转换器不得为通过检验而静默改写这类关系，
按[信号路口的编制][lust-signal-yield]处理并逐条报告。

**线格式与版本。** 本节冻结以下增量，规范制品格式已同步回写：

| 位置                                     | 增量                                                                                                                                                 |
| ---------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| LFCA `PolicyGateRule(0x0005)`            | `8:protectedPhases:OrdinalVectorU32:O, 9:permissivePhases:OrdinalVectorU32:O`；按 SignalPhase 稳定身份严格递增；`interpretation` 闭合值 `0..=6`      |
| LFSD `GateRule` 成员值                   | `8:protectedPhases:Bytes?, 9:permissivePhases:Bytes?`，编码为 `count:u32_le \|\| StableRefV1[count]`，只允许 SignalPhase，按 StableId 字节序严格递增 |
| LFRE `PolicyGateRule`                    | `6 protected_phases:[string]?, 7 permissive_phases:[string]?`，为 SignalPhase 引用；`GateInterpretation` 增加 `PhasedGroup = 6`                      |
| LFSM container 44 `PolicyGateRule[0..7]` | 新增单步字段路径 `(0,44,6)`、`(0,44,7)`；不新增 container，成员内路径仍止于完整字段                                                                  |

版本轴：`canonicalFormatVersion` 9→10、`constraintContractVersion` 3→4、
`staticExecutionContractVersion` 5→6、LFSM 10→11、LFSD 8→9、LFRE 与道路编辑前端
9→10、合成前端 6→7。Identity、NetworkRevision 派生和 LFCP 不变；不新增运行时状态，
快照相关版本不因本节升级，实施时按[快照合同][runtime-snapshot]核对。旧读取器同批次
替换，不写转换器、不双写，按 1.0 前规则重新生成参考制品。

**已否决的表示。**

- 在信号相位状态上携带保护等级：违反“信号组只提供灯色”的分层，并形成一份可与门
  合规规则矛盾的持久化表。
- 按左转箭头灯与圆形灯拆分信号组：来源没有灯面事实，会改变原信号程序与可见灯色的
  对照关系。
- 统一按许可表达混合机动：核实显示，389 条在保护时段起步时会受残留对手的间隙检查
  推迟，`-30132` 请求 13 的让行位置改变，不是等价改写。

**验收。**

- 两前端对代码 6 输出同一规范结果；字段存在性、覆盖缺失、非绿相位、其他控制器的
  相位、重复、交集、只有一组、黄灯前无绿灯均在编译和受检读回两处拒绝。
- 同一冲突区的两个门在同一相位都受保护时拒绝，保护相位不重叠时通过。
- 运行时用一个在保护与许可之间切换的入口门，覆盖同一接近对手在两种绿灯下的不同结果、
  相位边界、灯色不变而保护等级改变的切换、黄灯可停与不可停时沿用的保护等级、红灯、
  存档恢复和同修订回放。
- LFSD 覆盖只改相位划分的 Modify 与相位重排后投影不变；LFSM 覆盖两条新增字段路径。
- 正式编译入口出具并读回同时含保护绿与许可绿的 LFCA，按同一机动与来源相位核对
  `joinedS_0` 相位 4→5、`joinedS_1` 相位 0→1 的同灯色换资格直行样本。`-10130`
  请求 12 在重新生成的路口几何上核对。沿用来源路口几何时，它的内部车道 `:-10130_12_0` 及
  上述两处的转弯内部车道在几何修复预算内不可发射，转换器无法为其出具 LFCA；几何修复能力
  覆盖这些车道后补核。

## 4. LFCA 与共享静态路网

本节按路权策略引入时的版本说明字段增量。现行对象、节表计数与前端版本见
[规范制品格式][portable-artifact]。路权策略仍属于路网，独立 LFPS 只为每个车型指定参与者类别。

### 4.1 唯一线格式增量

沿用 LFCA 的 FieldV1/TableV1 与分块 section；不新增对象 magic、嵌套对象编码或
第二套发布载体。LFCA 5 仍为八个 section，逻辑表总数从 33 变为 38；既有 Movement
表仅按 §3.1 扩展字段，新增五表如下。

| section/table | 名称                  | 顺序字段（从 tag 1 起连续）                                                                                                                                                                      |
| ------------- | --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 3/24          | `RightOfWayPolicySet` | `typedOrdinal:U32, stableId:StableId128, jurisdiction:Utf8, regulationVersion:Utf8, regulationSource?:Utf8`                                                                                      |
| 4/2           | `PolicyEvidence`      | `policy:U32, key:Utf8, locator:Utf8, description?:Utf8`                                                                                                                                          |
| 4/3           | `PolicyGapProfile`    | `policy:U32, key:Utf8, parameterVersion:Utf8, minimumLeadGapMs:U64, minimumLagGapMs:U64, clearanceBufferMs:U64`                                                                                  |
| 4/4           | `PolicyStreamRule`    | `policy:U32, key:Utf8, stream:U32, classes?:OrdinalVectorU32, priority:I32, yieldToStreams:OrdinalVectorU32, gapProfileKey?:Utf8, evidenceKeys:RecordVector`                                     |
| 4/5           | `PolicyGateRule`      | `policy:U32, key:Utf8, gate:U32, classes?:OrdinalVectorU32, interpretation:U8, prohibition:U8, evidenceKeys:RecordVector, protectedPhases?:OrdinalVectorU32, permissivePhases?:OrdinalVectorU32` |

`evidenceKeys` 的唯一 child row 为 `{tag1 key:Utf8}`，不嵌套 RecordVector。空 yield /
evidence 集必须编码为空向量，不能用缺字段代替；evidence 为空仅在满足 §2.2 策略级
来源继承时合法。gap 的条件存在性按 §2.3 额外验证。共同编译管线与受检 LFCA 的共享静态路网
构建均检查这些跨表约束，不因线格式允许空向量而跳过规则来源验证。
实体表按 typed ordinal，局部表按 `(policy ordinal, key 的 UTF-8 字节序)` 排序。
跨 chunk 延续同一全局顺序和唯一性，引用可以跨 chunk，不能以 chunk 为语义边界。

LFSM 增加 owner-local role `PolicyEvidence=33`、`PolicyGapProfile=34`、
`PolicyStreamRule=35`、`PolicyGateRule=36`：owner 是 policy StableId，member index
是该 owner 同类局部成员按 key 排序后的下标；完整来源编码与投影见 §4.4。
来源路径保留实际字段位置；它不是
持久规则身份。局部引用由完整成员 payload 检查，不向既有只容纳稳定实体的 relation
tuple 填入假 StableId。LFSD 4 的局部成员变更使用 §4.3 的专用表、稳定值投影与
两端闭合规则；不得把局部成员伪装成 EntityChange 的稳定 subject 或关系 target。

新的语义表位于 section 3/4，进入现行 NetworkRevisionId 对前六个 section 的规范
字节覆盖；Movement 字段同样被覆盖，派生算法不变。发布 provenance 的排除
规则不扩张成“法规规则不入摘要”。LFCA origin 继续绑定 exact bytes，LFSM/LFSD 继续
绑定相应两端的完整版本组合。LFCP 只绑定新的受检 LFCA/LFSM，不承载第二份策略正文。

### 4.2 编译阶段与共享数据

1. 来源准入：检查 closed shape、局部 key、值域与声明预算，失败不修改 builder。
2. HIR：绑定跨模块静态引用、法规来源和 class 层次，闭合所有局部引用。
3. MIR：遍历全部声明类别并计算可准入集合，选择门规则/stream 规则；验证 totality、specificity、
   yield、priority cycle、protected coherence 和法规来源相容性。
4. LIR：冻结规范表、稳定排序和来源映射；发射 LFCA/LFSM/LFSD，并执行完整后发射检查。
5. 共享静态路网构建：从受检 LFCA 重建只读解析表和 exact passage target ranges，完成当前
   builder 的语义闭合后一次 seal。Runtime 不读 compiler IR 或源码。

解析结果以 `(policy ordinal, owner ordinal, class ordinal)` 唯一定位，owner 在门表
中是 Gate、在流表中是 stream；规则 payload 先按 policy 划分，再按 owner 划分 class 行。
各策略的 owner/class 排列相同，因此共享静态路网对门、流各保存一份策略内相对定位，
不复制每策略 owner 范围表。密集/适度稀疏域使用直接 CSR 偏移，极稀疏域使用排序
范围；按实际 backing 字节成本选择，详见共享静态路网设计 §3。此表示不增加未准入
类别的规则单元，不改变 `PolicyView` 的类别查询与借用边界。
每个流规则的 exact yield-target-cell ranges 归属同一 policy/stream/class 行，目标
类别的 effective priority 也只取该 policy 的解析结果。世界安装时绑定所选 policy 的
只读范围；规则归因和派生阈值使用同一 policy，不存在跨策略 fallback。

仅保存各策略下 Access 允许的所有者与声明类别组合；不能预分配全局 policy × owner × class ×
route 数组。循环生成、内存预留、来源和派生计数均 checked，按实际解析行、CSR 和
target ranges 计入既有 CompileProfile/BuildLimits，超限失败，不随意提高一百万静态
实体基线的格式上限。不同世界不复制这些静态表。LFCA 保存声明语义，builder 只派生
当前修订的执行表，不存在同时持久化一份可与声明不一致的 resolved 副本。

共享静态路网的 `PolicyView` 查询、规则归因及让行目标查询接受 `ParticipantClassOrdinal`；
`gate_classes` / `stream_classes` 返回按类别排序的解析行，行的 `class()` 返回所属
类别。Runtime 安装、恢复和切换时按绑定配置集中的类别稳定标识解析类别序号，
每个世界保存一张车型到类别的对应表。各策略的静态解析表仍按修订共享。

编译器对临时行/索引分配继续按实际大小预检；候选查询、类别匹配、目标区查询和
实际关系遍历另以 `RelationOccurrenceCount` 的现有上限累计工作量，未命中的查询也
计入，达到上限后失败。不得只按输出行计数来约束笛卡尔查询。原始 LFRE 的策略键
无分配查重同样先检查比较次数上界。目标 passage 按流/冲突区索引，保护一致性按
每区/相位的绿灯成员求交，不要求枚举所有门对。

类别枚举只遍历一次声明表，按类别序号输出。枚举工作及临时存储计入既有预算。
门/流准入与规则匹配不按车辆配置展开。增加同类别配置不增加对应门/流的解析行。
验收用有限的同类多配置、不同类别及未使用
类别 fixture 验证这一边界，并复跑已发现问题的容量样本，不新增任意输入组合穷举。

coverage-min 是后续候选仲裁的排序值，不是与 Gate 声明作优先级比较的静态合法性
规则。编译器证明各实际准入流的规则唯一、让行优先级合法，并发射声明；共享静态路网
与候选消费负责按实际 coverage 聚合最小值，纯 Waiting 保持 absent。

| 持有者                  | 持有内容                                                                                                           |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------ |
| `SharedNetworkRevision` | policy 身份与版本、不可变门/流解析表、gap 值、稳定规则归因、exact target ranges                                    |
| 每世界 route table      | #559 occurrence、Gate coverage、分段距离和后继边界、Waiting dependency operands                                    |
| `TrafficWorld`          | 选定策略、依 fixedDelta 派生的阈值、firstEligibleTick、reservation、occupancy、last-clear、ledger、frontier 和输出 |

同一根可被不同 fixedDelta 的 world 共享。`requiredLeadMs` 和 proof horizon 必须在
world 安装时 checked 派生，不能把某个世界的步长写进共享静态路网。world 只保留选中策略的
派生阈值，不复制静态规则表。

### 4.3 LFSD 4 策略局部成员变更

本节是 LFSD 4 的封闭增量，复用[规范制品格式][portable-artifact] §2、
§5 的 framing、两端绑定及既有六节；仅本节列出的登记和字段分类改变。
`magic="LFSD"`、`semanticDiffFormatVersion=4`，七节按 kind `1..7` 排列，逻辑表总数为 7。
新增 section `0x0007 PolicyLocalChanges`，其中唯一 table 为
`0x0001 PolicyLocalChange`（策略局部成员变更）；`sectionFormatVersion=2`、
`tableSchemaVersion=1`。首节偏移为 `32 + 7 * 24 = 200 (0x00c8)`，沿用分块目录、
chunk digest、RowV1/FieldV1 及零 flags。无成员变化时第七节仍存在，表以零 chunk
表示；不能省略该节或写空 TableV1。

#### 4.3.1 行字段、身份与操作

以下为外层变更行的完整字段集合，未登记 tag、类型或 enum 一律拒绝。R 为必需，
O 的存在性由后表唯一决定，不接受额外 local index、fieldTag 或 subjectStableId。

| tag | 字段                  | 类型        | 存在性                                                  |
| --- | --------------------- | ----------- | ------------------------------------------------------- |
| 1   | `changeKind`          | U8          | R；`0=Add, 1=Remove, 2=Modify`                          |
| 2   | `ownerPolicyStableId` | StableId128 | R；对应侧必须解析为 EntityKind 24                       |
| 3   | `memberKind`          | U8          | R；`0=Evidence, 1=GapProfile, 2=StreamRule, 3=GateRule` |
| 4   | `memberKey`           | Utf8        | R；复用 §2.2 编制 key 值域及上限                        |
| 5   | `beforeValue`         | Bytes       | O；完整规范成员值 RowV1                                 |
| 6   | `afterValue`          | Bytes       | O；完整规范成员值 RowV1                                 |

成员键 `K = (ownerPolicyStableId, memberKind, memberKey)` 不包含内容摘要、来源位置或
修订内 ordinal。key 使用原始 UTF-8 字节，不做大小写折叠或 Unicode 归一化；编码为
普通 Utf8 FieldV1，其 byte length 来自字段头，不增加第二个字符串长度前缀。
memberKind 是本节自有封闭代码，不能拿 LFSM role 33–36 当它的 wire 值。

| base 中 K | target 中 K      | 唯一操作 | beforeValue | afterValue |
| --------- | ---------------- | -------- | ----------- | ---------- |
| 不存在    | 存在             | Add      | 禁止        | 必需       |
| 存在      | 不存在           | Remove   | 必需        | 禁止       |
| 存在      | 存在且规范值不同 | Modify   | 必需        | 必需       |
| 存在      | 存在且规范值相同 | 无行     | —           | —          |
| 不存在    | 不存在           | 无行     | —           | —          |

以 K 配对后才按 `(changeKind, ownerPolicyStableId, memberKind, memberKey)` 严格排序。
整数按数值序，StableId 和 key 按无符号字节字典序；顺序和唯一性跨 chunk 延续。
同一 K 在整个表中最多一行，不能用 Remove+Add 代替同键 Modify。改 key 或换 owner
意味着旧 K Remove、新 K Add；无 Move/Reconnect，插入其他成员造成的局部下标变化
不产生变更。空 Bytes、同值 Modify、缺侧/错侧载荷和重复 K 均拒绝。

#### 4.3.2 四种完整规范成员值

每个 before/after Bytes 精确包含一个 RowV1，包括标准 rowByteLength、fieldCount
及零 reserved，不包含 TableV1 或其他外层编码结构，无尾随字节。使用下表唯一 schema；
tag 沿用 LFCA 局部行的 `3..`，省略原 tag 1 的 policy ordinal 和 tag 2 的 key，
二者由外层 K 表达。类型名称均为现有 FieldV1 登记，`?` 表示可选，其余必需。

| memberKind   | 唯一字段（`tag:name:type`）                                                                                                                               |
| ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0 Evidence   | `3:locator:Utf8, 4:description:Utf8?`                                                                                                                     |
| 1 GapProfile | `3:parameterVersion:Utf8, 4:minimumLeadGapMs:U64, 5:minimumLagGapMs:U64, 6:clearanceBufferMs:U64`                                                         |
| 2 StreamRule | `3:stream:Bytes, 4:classes:Bytes?, 5:priority:I32, 6:yieldToStreams:Bytes, 7:gapProfileKey:Utf8?, 8:evidenceKeys:RecordVector`                            |
| 3 GateRule   | `3:gate:Bytes, 4:classes:Bytes?, 5:interpretation:U8, 6:prohibition:U8, 7:evidenceKeys:RecordVector, 8:protectedPhases:Bytes?, 9:permissivePhases:Bytes?` |

有类型稳定引用的 Bytes 精确复用 `StableRefV1 = entityKind:u16_le || stableId[16]`，
共 18 bytes：stream 必须为 ParticipantStream，gate 必须为 ManeuverGate。
classes、yieldToStreams 与两组相位的 Bytes 为 `count:u32_le || StableRefV1[count]`；
classes 只允许 ParticipantClass，yieldToStreams 只允许 ParticipantStream，两组相位只
允许 SignalPhase，均按 StableId 字节序严格递增、无重复。必须先用对应侧 LFCA 的 Identity 表解析 ordinal，再编码和排序；
不把两侧相同数字的 ordinal 当成同一引用。

evidenceKeys 复用唯一 child row `{tag1 key:Utf8}`，按 key 原字节严格排序、无重复。
gapProfileKey、evidence key 都是同一 ownerPolicy 下的局部引用，须在对应侧完整
LFCA 中存在。classes 缺失表达 fallback，显式空集拒绝；空 yield/evidence 仍编码
count=0 的向量，gap 的条件存在性及来源继承按 §2.2–§2.3 检查。未知 enum、空的
必填 token 和整数值域等约束沿用声明合同，不能因处于 Bytes 中而放宽。

所有整数小端，字段 tag 严格递增；字符串、向量和引用均只采用以上规范形式。
字节投影包含证据描述、参数版本及规则全部语义字段；只改变 locator、gap 数值或
prohibition 也必须能观察到。语义引用相同但两份修订 ordinal 排列不同，投影字节必须相同。

#### 4.3.3 与既有变更表的排他分工

| LFCA 所有者/字段                           | 唯一 LFSD 表与操作                                                      |
| ------------------------------------------ | ----------------------------------------------------------------------- |
| RightOfWayPolicySet 实体新增/删除          | 既有 EntityChange Add/Remove，保存所在侧完整实体 RowV1；不内嵌局部成员  |
| 保留 policy 的 tag 3–5（法域、版本、来源） | 既有 StaticRuleChange Modify；按实际字段存在性保存 SemanticFieldValueV1 |
| policy tag 1/2（typed ordinal/StableId）   | Identity/derived；不产生字段 Modify                                     |
| 四类局部表全部成员及字段                   | 仅 PolicyLocalChange；每个变化 K 恰好一行完整前后值                     |
| Movement 实体新增/删除                     | 既有 EntityChange Add/Remove；所在侧完整 RowV1，含实际存在的 tag 7      |
| 保留 Movement 的可选 tag 7 turnDirection   | 既有 EntityChange Modify；按实际字段存在性保存 U8 SemanticFieldValueV1  |

policy 内不虚构成员数组字段或成员 StableId，也不为局部行的 stream/gate/classes/
yield/evidence 引用再发射 RelationChange。LFSM role 33–36 仅用于来源定位，不因此
进入 LFSD 的稳定实体关系 tuple。既有其他字段和 relation role 的分类保持不变。

Genesis 必须为每个 policy 实体发射 Entity Add，并为其全部局部成员发射独立的
PolicyLocal Add；Artifact 中整个 policy 新增/删除也必须逐项发射其成员 Add/Remove。
父实体记录不能代替局部成员记录；跨表按两端完整事实验证，不把表顺序当逐步应用命令。
Movement 的 Genesis、新增和删除同样逐字节比较所在侧完整实体行；不能只检查保留
Movement 的方向 Modify。方向缺失、显式零和其他合法值不能彼此替代。
同键规则引用发生变化是一次完整 Modify，不再重复记成员内部字段变化。policy 身份
改变时沿用旧实体及成员 Remove、新实体及成员 Add，不猜测 lineage。

#### 4.3.4 两端闭合与资源约束

1. 先按现行绑定合同验证 base/target exact digest、length、NetworkRevisionId 和共有
   Identity 原像。LFSD 4 的目标及非 Genesis 基线均为 LFCA 5，身份/约束/执行合同
   使用 §8 同一组合；不支持 LFCA 4→5 的跨格式 diff。Genesis 保留原四项零 base 值。
2. emitter 与独立 checker 分别从两侧 LFCA 5 的 section 4、table 2–5 局部表和
   Identity 表重建 K、稳定成员值及必需操作；Genesis 将 base 成员集视为空。
   不以 LFSD 自报的键、载荷或来源位置决定哪一侧应当存在成员。
3. 实际记录必须与独立重算结果逐键、逐操作、逐字节相等。完整检查所有 owner 和成员，
   包括未被当前世界选择的 policy；漏一行、多一行、换 kind/owner、载荷篡改或漏掉
   整个第七节都拒绝。其他表的排他分类同时复核，不能以在另一表重复表达来补缺项。
4. 外层行与每个完整载荷必须受现有单 chunk 16,777,216 bytes、65,536 行、字段和
   向量上限约束。内层 UTF-8、RecordVector 及 Bytes 中的稳定引用向量分别计入对应
   字符串/向量累计预算；before/after 都收费，Bytes 封装不绕过语义预检。checked
   长度、count×18、来源和派生计数在分配前验证；超限按现行失败原子性处理。
5. 局部载荷逐成员发射，不把整份 policy 拼成一个巨型 Bytes 或新增全量历史。
   独立投影与扫描 scratch 计入既有编译/后发射预算，包括同时存活的 base/target
   Identity/实体索引与局部引用索引；各步骤共用累计预算，在分配前计量并允许分配失败。
   索引借用原始身份载荷，不逐条复制原像。Runtime tick 不读取 LFSD 表。
   未完成本节闭合的差异制品不得用于发布候选或跨修订认证；目标修订仍由完整 LFCA
   重建，差异表本身不授予迁移权限。

### 4.4 LFSM 来源编码与闭合

本节登记路权策略的来源代码和投影。完整的现行对象版本与属性路径由
[规范制品格式][portable-artifact] §1、§4 统一登记。
`magic="LFSM"`、`sourceMapFormatVersion=5`，仍为五节、八张逻辑表，首节偏移
`0x0098`；section format 2、table schema 1、SourceLocation tag 1–21 不变。
SourceMapBindings tag 3 固定为 LFCA 5，先验证其 exact length、digest、revision 及
现行格式组合，再暴露来源行。SourceModule 的 Synthetic/RoadEditing frontendVersion
均为 5，sourceLanguage 分别为 1/2；文档集合与来源集合摘要算法均保持版本 1。
读取时按现行登记核对 LFSM、道路编辑来源与前端版本。

#### 4.4.1 道路编辑来源的策略 container/member 登记

LFRE `format_version=5`。路权策略占用 LFSM table container code 40–44，
其字段及关联表扩展如下。`id` 为 FlatBuffers field id，同时是 TableField 的
`memberCode`，不是 LFCA field tag。字符串、引用、集合与数值语义服从 §2–§3。

| containerCode | table               | 新增 field id、名称及来源类型                                                                                                                                                                                          |
| ------------- | ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0             | RoadEditingSource   | `29 right_of_way_policy_sets:[RightOfWayPolicySet]`，required，允许空                                                                                                                                                  |
| 14            | Movement            | `5 turn_direction:ManeuverDirection?`                                                                                                                                                                                  |
| 40            | RightOfWayPolicySet | `0 policy_set_key:string, 1 regulation:AccessRegulation, 2 evidence:[PolicyEvidence], 3 gap_profiles:[PolicyGapProfile], 4 stream_rules:[PolicyStreamRule], 5 gate_rules:[PolicyGateRule], 6 canvas_selection:string?` |
| 41            | PolicyEvidence      | `0 evidence_key:string, 1 locator:string, 2 description:string?`                                                                                                                                                       |
| 42            | PolicyGapProfile    | `0 profile_key:string, 1 parameter_version:string, 2 minimum_lead_gap_ms:ulong, 3 minimum_lag_gap_ms:ulong, 4 clearance_buffer_ms:ulong`                                                                               |
| 43            | PolicyStreamRule    | `0 rule_key:string, 1 stream:string, 2 participant_classes:[string]?, 3 priority:int, 4 yield_to_streams:[string], 5 gap_profile_key:string?, 6 evidence_keys:[string]`                                                |
| 44            | PolicyGateRule      | `0 rule_key:string, 1 gate:string, 2 participant_classes:[string]?, 3 interpretation:GateInterpretation, 4 prohibition:GateProhibition, 5 evidence_keys:[string]`                                                      |

除 `?` 外，全部字段必须有值；新增 FlatBuffers 标量采用 `= null` 的 optional-scalar
物理编码以保留存在性，语义预检拒绝缺失的必需数值/枚举，不能把缺失补成零。
三个枚举的来源底层类型均为 `ubyte`。Movement 方向允许 null；存在时精确使用
§3.1 的 `0..3`。门解释 `0..5` 与禁令 `0..2` 同 §3.1；不新增隐式 Unspecified 值。
`AccessRegulation` 复用已有 container 30 的
`0 jurisdiction, 1 version, 2 source?`，作为共同法规值编码；不新增同形 container，
也不把 source locator 变成 SourceDocument。

新增合法 table→table 边仅为 `40.1→30`、`40.2→41`、`40.3→42`、`40.4→43`、
`40.5→44`；每一步都是 `stepKind=0 TableField`。struct/union 登记保持原样，
路径上限仍为四步。policy Declaration 的 root 为 container 40；指向成员向量内部的路径
必须使用下节对应 OwnerLocal subject，不能靠 Declaration 加路径猜出第几个成员。
四类新增 OwnerLocal 的第一步必须是对应的 `40.{2,3,4,5}`，可以止于该步表示完整成员，
或再接对应成员 table 的一个合法字段；拒绝跨成员种类、向量下标或额外第三步。
成员内的引用向量以完整字段定位，不在 propertySteps 里嵌入第二层 occurrence。

例如间隙数值路径是两步 `(0,40,3),(0,42,2)`；机动方向是一步 `(0,14,5)`。
`RoadEditingSource.29` 登记顶层来源向量，但不能替代具体 policy Declaration 地址。
这些 wire 数字必须显式映射，不能取 Rust enum 的声明顺序或把 LFCA tag 强转过去。

#### 4.4.2 OwnerLocal 来源关系及位置字段

新增 `roadEditingRelationKind` 如下；现有 0–15 不变。四者均要求 Address owner
指向 RightOfWayPolicySet，以及 `CanonicalSetOrdinal`；不新增 subject/owner/occurrence
变体，也不把 LFSM sourceRelationRole 的 33–36 当作来源关系 wire 值。

| roadEditingRelationKind | 名称             | sourceRelationRole | 唯一 LFCA 5 投影                    | primary propertySteps |
| ----------------------- | ---------------- | ------------------ | ----------------------------------- | --------------------- |
| 16                      | PolicyEvidence   | 33                 | section 4 / table 2，按 policy 过滤 | `(0,40,2)`            |
| 17                      | PolicyGapProfile | 34                 | section 4 / table 3，按 policy 过滤 | `(0,40,3)`            |
| 18                      | PolicyStreamRule | 35                 | section 4 / table 4，按 policy 过滤 | `(0,40,4)`            |
| 19                      | PolicyGateRule   | 36                 | section 4 / table 5，按 policy 过滤 | `(0,40,5)`            |

新增位置必须满足 SourceLocation 的以下精确形状；共同 tag 1–4 与 Text/RoadEditing
互斥矩阵仍服从现行合同，RoadEditing 的 tag 5–8 禁止：

- policy 主位置为 `RoadEditing(1)`、`Declaration(2)`；tag 10 为所属模块 namespace，
  tag 11 为 EntityKind 24，tag 15 为 `policy_set_key`，tag 12–14/16–20 全部禁止。
  policy 无 parent key chain，其 key 必须等于 Identity tag 35，namespace 等于 tag 1。
- 成员主位置为 `RoadEditing(1)`、`OwnerLocal(3)`；tag 10/11/15 仍标识 owner policy，
  tag 12–14 禁止，tag 16=`Address(1)`，tag 17 为上表 16–19，tag 18=
  `CanonicalSetOrdinal(1)`，tag 19 为该 policy 内同种成员按原始 key 字节严格排序后
  的零基序号；tag 20 必须为上表的一步路径。tag 15 不能替换成成员 key。
- 成员字段位置使用同一 OwnerLocal 地址，只将 tag 20 扩展为 §4.4.1 的两步路径；
  policy 自身字段位置使用同一 Declaration 地址并携带对应合法 tag 20。
  tag 21 均逐值继承该 policy 的 optional `canvas_selection`，保留缺失/空值差异。

关系 occurrence 按局部 key 排序，是现有 CanonicalSetOrdinal 对 owner-local 具名
成员的扩展；不按 stream/gate 目标引用、来源物理 vector 下标或 StableId 摘要排序。
同 policy 同种 key 重复拒绝，不同成员种类可同名。四张 LFCA 局部表按同一 key 序
过滤，因此上述 occurrenceOrdinal 必须恰等于 OwnerLocalSource.localIndex。
这个相等关系从两个受检输入重算，不以 LFSM 自报序号建立；跨 chunk 连续，重排来源
声明不改变成员定位。持久变更身份仍是 §4.3 的 K，来源序号不是成员 StableId。

#### 4.4.3 主来源、贡献来源及完整双射

每个 policy 实体恰有一行既有 StableEntitySource，entityKind=24；StableId 与
typedOrdinal 来自绑定 LFCA 的 Identity/实体行，RoadEditing primary 为上述 Declaration。
每个四类局部成员恰有一行既有 OwnerLocalSource，ownerEntityKind=24、ownerStableId
为所属 policy，role/localIndex 严格按上表投影，RoadEditing primary 使用上表路径。
Synthetic primary 使用下文的 Text 投影。新增行不需要 subject
StableId，不产生 DerivedRelationSource 或 SpatialGeometrySourceRange，也不向
LFSD RelationChange 发射假实体关系；LFSD 局部成员变化仅走 §4.3。

两个官方前端都必须向同一 ValidatedSourceMapInput 提供上述实体与成员 source view：

- RoadEditing policy 的贡献来源为 Declaration 字段 `40.0`、`40.1→30.{0,1}`，
  以及存在时的 `40.1→30.2`。成员贡献来源为其两步属性路径，
  覆盖本成员全部实际存在的字段，包括 key、显式零和空向量；可选字段缺失时无对应位置。
  不把其他成员、被引用目标的 Declaration 或法规 URL 添加到该成员的贡献来源。
  canvas 仅编码为 tag 21；成员来源不再重复汇入 policy 自身的贡献集合。
- Synthetic frontend 5 继续使用调用方显式提供并受检的 Text SourceSpan：policy 与
  每个成员的 primary 分别投影其声明主位置，字段贡献来源投影同一 source view 实际
  保存的位置，按现行 `C(view)` 排序去重。共同输入允许复用同一真实 span，但不从
  canonical ordinal 生成行列号，也不把 RoadEditing 路径转成虚构 Text 位置。

emitter 与独立 checker 先验证 LFCA、来源记录及同一编译输出的完整绑定，再分别重建
policy 实体和 `(ownerStableId, role, key)` 成员全集；根据 key 排序计算 localIndex，
从正式来源中定位所属声明/成员，独立产生 primary、贡献集合及位置池。所有投影必须
逐值等于 source view 的 `primary_source()`/`C(view)`，并与 LFSM 逐行、逐位置闭合。
仅凭 LFCA 不能恢复 Text span 或 canvas；这些事实必须来自同一个受检来源输入，不能
由 LFSM 自报地址证明自身正确。结构读取不等于完成这种来源闭合检查。

来源模块的 `primaryLocation` 同样逐值对应受检模块的 `primary_source()`；仅证明位置
被引用或属于同一模块不足以证明该主来源正确。模块/文档匹配与位置文档键查询使用
一次建立并计入预算的索引或有序合并，不能为每份文档/每个位置重新线性扫描全集。
仅在策略来源、策略实体、四张局部成员表及 Movement 方向均为空时采用空策略路径。

位置引用的同一次顺序扫描核对 StableEntitySource 的 `(entityKind, stableId)` 严格递增，
并累计策略、Movement 和策略局部成员的来源行数，与绑定 LFCA 的对应表行数一致。
空策略路径也执行计数与唯一性检查，且拒绝 Movement 的非空贡献来源。计数和前一行身份
跨物理 chunk 延续，仅增加常量状态；不为此新增索引、堆分配或单独的全表扫描。

策略成员的 owner 使用按 LFCA 全局 typedOrdinal 一次建立的 StableId 索引，索引先按
实际策略数计入同一累计 scratch 预算，成员投影完成后释放。Identity 只顺序扫描一次，
根据各实体表行数定位策略区间，逐行核对 kind、ordinal、StableId 和完整数量；不按
每个策略或成员重启块内行扫描。策略表与 Identity 表跨 chunk 边界不必对齐。

必须覆盖未被世界选中的 policy 及空成员集合；漏行、多行、重复 role/index、错 owner、
错种类路径、同形另一成员的位置、伪造贡献集合均拒绝。空集合恰无对应 OwnerLocalSource，
不得放占位行。SourceLocation 池仍精确等于全部被引用位置的集合，按完整位置语义值
排序去重，全局 ordinal、行键和唯一性跨 chunk 延续。现有 role 1–32 的投影保持不变；
Movement 的新方向属性存在时，RoadEditing 的贡献来源增加同一 Declaration 的
`(0,14,5)` 路径；缺失时无此位置，Synthetic 则投影实际提供的 Text 字段来源。
两者均不新增 owner-local role，也不改变 Movement 的 primary。
发射方向贡献来源时复用既有稳定实体的有序索引或合并扫描，不为每个方向重新线性
查找全部稳定来源；追加 policy 来源不能破坏既有实体的查找边界。
新增行、属性路径、来源 context、intern 字符串与向量全部计入既有编译及后发射预算，
先计量后分配；所有绑定与投影成功后才返回完整候选，失败不留下部分来源映射。

## 5. 世界和场景绑定

`WorldInstallInput` 将 `policy_selection` 列为安装时必填的字段。
`TrafficWorld::install` 核对 `CommittedNetworkSource` 与共享路网修订的一致性。

```text
install(WorldInstallInput { revision, profiles, config, execution, source, world_id, policy_selection })
WorldPolicySelection = NotRequired | Pinned(PolicyPin)
PolicyPin { policy: RightOfWayPolicySetId }
```

`RightOfWayPolicySetId` 是 policy StableId 的有类型包装，不是修订内 dense handle。
`PolicyPin` 构造器不接受未经验证的 ordinal 或可执行 closure。install 用给定修订解析
StableId，验证版本、法规来源相容性、完整解析表和依 fixedDelta 的 gap 加法。
所有检查在 world 发布前完成，失败不返回半安装世界。现有唯一 install 签名直接修改，
不保留旧签名或隐式 protected-only 默认。

`NotRequired` 仅当整个根没有 ManeuverGate、ConflictZone、ParticipantStream 时合法；
存在 Waiting 必然有 Gate，因此也需要显式策略。这使无门自由道路仍有明确的无策略
表示，又避免只检查当前已注册路线而在后来注册时悄悄启用另一套语义。

走廊目录 0.5 和路口目录 0.2 须同时指定 `policy_selection` 和 `profile_set_id`。
`not_required` 不带其他字段，`pinned` 只带策略的规范稳定标识。`bind` 核对受检配置集的标识，
在共享路网修订中解析策略。走廊固定选用 `protected-entry`，复杂路口固定选用 `complex-junction-1`。
生成器在目录中显式指定策略，策略内容仍来自 LFCA。场景库和适配器不复制绿色放行算法。
外部宿主可直接传有类型的策略选择和受检配置集，无需采用目录。Runtime 不因此依赖 TOML 或 JSON。

场景初始计划与人口控制器持续绑定路网修订、策略选择和配置集标识。
`spawn_input`、`consume_world`、`pending_spawn_input` 在使用世界前校验这三项。
`apply_pending(network_revision, policy_selection, profile_set_id, callback)` 在修改队列或调用回调前
校验宿主传入的目标上下文。可复制上下文不表示世界实例身份，宿主仍负责将局部句柄、
controller 和 callback 绑定到同一个世界；完整顺序见
[`signalized-corridor-population.md`][corridor-population]。

## 6. 仲裁、持久状态与生命周期

固定步进仍按联合设计的阶段执行：tick-start committed state → route/leader/frontier
→ 门候选 → zone-local entitlement → stable single-writer 原子 bundle → motion →
crossing 与 tail-clear → 一次提交。policy priority 只排序已取得本地 entitlement 的
bundle；frontier 使用静态 passage cell 的 top-two distinct owners，不随动态 Route
复制。normal denial 与 tick error 的边界、first-error 和事件总序继续沿用联合设计。

生成、替换、离场、停车路线重绑、恢复和修订切换须检查实际车型在每道未通过冲突门的空下游净空。
最远清空点加车长不能越过下一道门、登记横移源边末端或路线终点。从门线看，授权目标和按车型
最小跟车间距计算的前车查询末端都须在有限距离内。不足时以 `ConflictDownstreamClearanceError`
报告门、最紧限制来源与长度差（#1903，见 `waiting-zone-conflict-right-of-way.md` §6.6）。

没有已提交 reservation 的 Active 候选必须在相关 coverage 的准入 Gate 之前，或全车身已经清空该 coverage。
位于两者之间而需要补造 crossing/claim 历史时拒绝。正常 step crossing 是新 reservation
的唯一创建路径；restore/rebind 只迁移可验证的既有 authority。

运行时仍使用 #559 的 `(ParticipantStreamOrdinal, passageLocalIndex)` 地址；该地址
仅在当前修订有效，不写入存档或原样用于跨修订匹配。冲突通行段持久定位值
（`ConflictPassageLocator`）固定为两个 `StableId128`：

```text
ConflictPassageLocator { participantStreamStableId, conflictZoneStableId }
```

LFCA 已保证同一 `(ParticipantStream, ConflictZone)` 至多一条 passage，因此 locator
能在绑定根中唯一找到既有局部关系；它不是新增实体或第二个运行时地址。快照的 LFCA
origin 固定其完整 entry/exit 与所属路径。restore 先解析两种 StableId 并验证关系
确实存在，再派生当前修订的 local index，不从几何或局部下标猜测另一条 passage。
eligibility 的恢复还必须复算 exact admission Gate 在已恢复时刻、所选 policy 与车辆
profile 下的决策；只有 `Candidate` 可提交，`DenyAndStop` 即使 locator 与位置仍成立也
必须以 `InvalidConflictAuthority` 失败关闭。aggregate 校验、restore、cross-revision
migration 与独立 expected projection 复用同一完整谓词。
正常 fixed step 在提交前也以拍后位置和下一时刻信号调用该谓词，先规范化暂存资格，
再生成迁移增量并发布状态；信号切换不能在成功 step 返回后留下尚待清理的旧资格。

live reservation 还保存 `snapshot_vehicle_id`、`snapshot_route_id`、本次 maneuver
的 entry route edge index 和 Gate StableId，再携带所持有 passages 的 locator；
结合重编译路线核验该次 occurrence、entry/clearance 和车辆位置。只按 stream/zone
不能区分循环路线中的重复出现。运行时把仲裁求出的逐车路线终点随过门提交到本车
reservation，并在各 passage 持有行记录占用阶段。下游账本仍按物理边合并重叠区间。
LFRS 写入相对本次机动入口的出现偏移及边内进度，两项均为 `u32`。恢复与迁移日志从同一入口还原每辆车的授权终点。捕获与直接摘要核对热账本的物理并集，跨修订直移还核对稳定边映射后的路线出现与物理区间。字段见快照合同 §2.1。物理并集服务于
空间互斥；单车、两车和更多车辆可能得到同一并集。仲裁提交、生命周期和恢复均从
预约读取路线终点，按联合设计 §6.11 与单车终点比较，再验证逐车义务。
本节各处由终点派生的区间都包括并入声明的间距段（#1859），取法见联合设计 §6.6。
wire owner 由所属车辆记录给出；恢复后 reservation 只由 `ConflictArbiter` 持有，车辆
`Clearing` 只保存 Gate route anchor。跟车最小间隙由该车 profile 派生，不在每个区间重复持久化。
grant 未发生 crossing 时不提交任何成员或 reservation；whole-vehicle lifecycle 释放
必须同事务清理 Waiting、Conflict、downstream owner 与 route 引用。

### 6.1 快照分类

| 类别     | LFRS 11 / runtime state 9 合同                                                                                              |
| -------- | --------------------------------------------------------------------------------------------------------------------------- |
| 策略绑定 | selection tag；Pinned 保存 policy StableId；exact 内容仍由快照的 LFCA origin 绑定                                           |
| 排序历史 | 每车当前 Gate occurrence 的 firstEligibleTick；None 与 tick 0 明确区分                                                      |
| 通行状态 | Clearing、reservation owner、acquired tick、Gate/passages 的稳定 occurrence 证明、逐车授权终点 `E_f`、尚未兑现的腾让义务    |
| 冲突历史 | 以 ConflictPassageLocator 键控的 ConflictLagReference；包含历史类别及时间，无历史与时间 0 区分                              |
| Waiting  | 继续保存既有 membership、occupancy、counter 与 traversal；queue link 由历史重建                                             |
| 派生状态 | 不保存 tick-local grant、entitlement、top-two frontier、dense handles、target ranges、graph、scratch 或 latest output batch |

冲突滞后基准（`ConflictLagReference`）是每个 cell 的单份 tagged value：
`NoHistory | ActualClear(timeMs:u64) | CutoverFloor(timeMs:u64)`，tag 分别为 0/1/2，
仅后两项带时间。前者不检查滞后间隙；后两者均以 timeMs 作为联合设计 §6.5 的
referenceTimeMs，按同一 checked 比较判定。`ActualClear` 保存实际 `lastClearTimeMs`；
`CutoverFloor` 是 §6.2 的保守约束起点，不宣称发生过实际清空，也不生成 crossing/
clear 事件或增加计数。其后的真实 tail-clear 用 `ActualClear(postStepTimeMs)` 替换
旧基准，不维护第二份全量历史。类别和时间均参与 snapshot、digest 与 journal；
restore 拒绝 future timestamp，并保留 CutoverFloor，不能把它降级为 NoHistory。
新建且没有既往运行历史的世界使用 NoHistory；迁移不适用这个初始化理由。
快照只写非 NoHistory 行，按 locator 的 stream StableId、zone StableId 字节序严格
排序并拒绝重复；单根热表仍按静态 cell 保存一个基准，不另存稳定标识副本或历史轨迹。

冲突 occupancy 从 reservation、车辆位置和 passages 重建。持久字段记录精确路线终点。capture 核验当前
热账本，restore 自终点前向生成物理区间；同一 cell 的多个持有者须属于同一跟入键。
成员陆续清空或移除后，每个存活预约仍保有各自的授权终点。逐车可达性、同链重叠
和未兑现腾让义务的校验均采用联合设计 §6.11。腾让义务由历史决定，不能从上述状态还原，因此
随预约保存（#1898），字段见快照合同 §2.2。
reservation passages 必须精确覆盖重编译所得 Gate range，vehicle front 必须已在 Gate
crossed side。已清 cell 必须同时有 `ActualClear` 且时间不早于
`acquiredTick × fixedDeltaTimeMs`；缺行、过早时间或 `CutoverFloor` 都不能证明真实 tail-clear。
确定性状态摘要 12 纳入在用车型表，不纳入配置集标识、车型序号或派生内容。
普通 restore 重建规则/route/ledger，核对每个 owner、时间、full-body footprint 和 wait-for
graph；存在两 owner 以上的 committed cycle、悬空 owner 或不合法历史即整体失败。

恢复后的 latest decision/event batch 为空，标识为没有新成功 tick；下一成功 tick 按
同一输入重建。无状态 batch 不能伪装为从档中复活的 grant；回放比较从一致 checkpoint
继续，必须比较每个后续成功 tick 的 decision/event/state。

生产 crossing/tail-clear tick 与 authority 保存、恢复和迁移共同实现。`step`
先建立 approach frontier 与 Gate candidate，再由 single-writer 组合 Waiting、gap、
Conflict 和 downstream 资源；只有实际 crossing 才提交 reservation/Clearing，车尾清空
全部 coverage 后释放并写 `ActualClear`。tick journal 同拍记录 eligibility、reservation、
downstream claim 与 lag history 变化，在线切换不需要重新执行全量 Conflict 迁移。

### 6.2 修订切换

same-revision 保持 pin 及全部逻辑历史。cross-revision 仍以 LFSD 和现有完整修订
事务切换；目标必须保留同一个被选 policy StableId 和法域/法规版本。
若需更换 policy identity，首版通过新建世界显式完成，
不增加独立 policy hot-swap 命令。

同一 policy 在目标路网中的 Gate/stream 规则可随道路编辑改变，内容由目标
NetworkRevisionId 绑定。未 crossing 的车辆从提交后的下一 tick 使用新解析表；既有
firstEligibleTick 只在同一 arrival occurrence 和 predicate 仍成立时保留，否则按联合
设计清除。任何这类目标相关规范化必须同时进入静默点的独立期望值构造和迁移增量追赶，
不能只修改候选状态并宣称 digest 一致。

跨修订先绑定 LFSD 的完整 base/target LFCA，按 locator 中 stream 与 zone 的 StableId
定位两侧关系，再核对 role 31 及 `ParticipantStream.passages` tag 5 的完整 before/
after 投影（见[规范制品格式 §5.3][portable-artifact-fields]）。
仅 local index 重排不影响匹配；entry/exit 的解释必须使用各自根的 ManeuverPath
edge occurrence 序列，不能只比较仍可能相同的 boundaryIndex/pathEdgeIndex 数字。
相同 locator 不足以证明语义连续，还须核验路径、派生 admission Gate、物理区间及
本次 route occurrence。live reservation 无法保持原 physical claims 与完整清空条件
时拒绝直移，不能把同键的新范围自动变成既有 authority。
与车辆当前路径无关的 zone/stream/passage 插入不得因 dense ordinal 或表顺序变化丢失
已有 reservation；迁移按 stream/zone StableId 找回 locator。相同 locator 的路径或
entry/exit anchor 改变则原子拒绝，失败的 Prepare 必须保持旧 world、reservation 与日志
开启状态不变且可重试。

已有 reservation 保留其既有 owner 和 acquired tick，不能按新规则重新授予。联合升版
后还须保留授权终点的精确经过次数。以目标机动入口定位相对 hop，核验源与目标对应
边序列的稳定身份及边长，按目标重编译的 Gate、最远 clearance 与车长推导
`E_single`，核对 `E_single ≤ E_f`，且 `E_f` 不越过下一未获准 Gate、登记横移的源边末端
和路线终点（联合设计 §6.11），再应用同节的逐车谓词。腾让义务与授权终点一样原样带过，不按目标修订重算（#1898）。
源、目标各自从终点派生并集，再按稳定物理边逐项对照。现行直移还须将
原 physical claims、passages/clearance、车辆全长和 Waiting 依赖精确映射到目标，验证
源端 committed physical union 等于源 reservation 重建值，再将该 union 按稳定 edge
identity 映射，并要求它逐项等于目标 reservation 重建值；世界绑定的车型派生的最小跟车
间隙也必须与源 authority 相同。任一边长、route occurrence、clearance、车长或间隙变化
导致集合或语义不等，就整次失败。还须验证无新增未持有的 incompatible coverage、
空间不足或 committed cycle。没有 authority 的车辆若被目标新增冲突覆盖包在内部，
同样拒绝，不补 grant。
来源 reservation 与 downstream ledger 必须先由 `ConflictArbiter` 一次建立按 vehicle
slot 寻址的 committed 批量视图，逐车迁移只读取对应的连续 claim slice；禁止为每个
reservation 重扫完整 ledger。视图还须在线性扫描中核验 owner、内部 serial、连续性与
claim count，故来源读取为
`O(vehicleCapacity + liveReservations + downstreamClaims)`，且不增加正常 tick 的常驻索引
或维护成本。这一上界只指上述账本视图；逐项核对和迁移腾让义务另按实际项数 `D` 与所经路段计算，`D` 不受前三项的
线性约束（#1898）。
删掉仍影响 lag check 的基准会丢失 gap 语义。无 live 引用的 cell 只有在 NoHistory，
或从 ActualClear/CutoverFloor 到静默点的 elapsed 已不小于源/目标所选策略所有 gap profile 的
`minimumLagGapMs + clearanceBufferMs` 最大值时才可删除；空 profile 集的最大值为 0，
加法溢出或 future timestamp 拒绝。这样不要求永久保留已经失效的历史。该删除判定同样
进入独立期望值与增量追赶。语义连续的 cell 原样迁移 ConflictLagReference，不能因
仅下标重排或再次切换而重置计时；同键但物理范围等语义不连续、且已通过无 live
authority 校验的 cell 与新增 cell 一样处理。

目标新增或无法继承可信基准的 cell，在已验证无 occupant/reservation 后，必须以
最终静默提交的模拟时刻 `T_commit` 设置 `CutoverFloor(T_commit)`。不能用 Prepare
时刻、后台追赶时刻或宿主墙钟提前开始计时。仅这些 cell 施加保守间隙，其他 cell
继续使用原基准；间隙为零自然无需额外等待。候选准备/追赶只记录哪些 cell 需初始化，
在静默点取同一源世界时间，分别用于候选最终化和从源状态构造的独立期望值；完成
digest 复核后才一次发布。快照/恢复保留该基准，失败丢弃候选，不给旧世界增加历史
或事件。此规则不补造真实清空历史，不要求保存或回放全路网旧轨迹。

在线事务在 Prepare 只全量迁移一次 Conflict，并把新增/不连续 cell 的目标 address
保存为有界最终化计划。追赶期的生产 tick 将 grant、crossing、tail-clear 与 lag history
变化写入增量日志。只改变 binding 的 reserve/cancel 增量保留候选既有 authority。
车辆仍持有冲突预约时，park 转换在源命令与候选重放均拒绝。联合升版后的路线重绑
增量按[联合设计][waiting-zone] §6.11 与源命令使用相同的判据：在目标路线上验证
原机动入口与 Gate、passages、车身、到 `E_f` 的有序路径与派生并集，以及未兑现的
逐车义务。通过后候选原子更新车辆路线、停车绑定与预约出现锚点，保留既有 owner、
获得刻度与授权范围。重放验证失败则放弃候选，源世界已提交的重绑仍然有效。
despawn 增量在候选以该记录时刻同步释放
reservation、清 eligibility 并写真实 clear history。静默提交只排空日志尾并把计划中
的 floor 更新时间改为 `T_commit`，工作量与本次新增/不连续 cell 数成正比；禁止再次按
全部车辆和全部 Conflict cell 调用全量迁移。

以上目标规范化扩展现有描述符的迁移语义，因此描述符版本升级为 2，kind 名称仍为
`same_revision_restore` 和 `cross_revision_direct`；字段形状不新增暗含 policy 选择的
自由 JSON。晋升之前旧修订、旧 pin、world/tick/time、命令游标和输出保持不变。

## 7. 参考参数与实测口径

参考 profile 的 key/parameterVersion 与三个整数值通过普通策略局部成员发射，不是
隐藏在 Runtime 的默认常量。首版工程参考为：

| profileKey           | parameterVersion        | minimumLeadGapMs | minimumLagGapMs | clearanceBufferMs |
| -------------------- | ----------------------- | ---------------: | --------------: | ----------------: |
| `urban-conservative` | `urban-conservative-v1` |             5000 |            2000 |               500 |

在 100 ms 固定步长下，world 安装派生 `requiredLeadMs=5600` 与
`requiredLagMs=2500`。该 profile 通过普通 Road Editing policy source builder 编制并经
compiler → LFCA → shared static network → 正式 Runtime solver 使用；Runtime 没有同名常量、fallback
或安装后 setter。算法单测继续使用显式人工 profile 覆盖 equality、+1 ms 等边界，不把
测试参数冒充推荐参数。

必须报告每个场景的实际车长/间距、需求、固定步长、观察长度、通过车辆数、等待分布、
拒绝原因和稳定排队情况。保护性算法可能导致次要车流长等，不能为了通过通行量用例
引入等待提权、同 tick release 复用或不可证明时放行。

受控校准每个场景执行 8 次确定性到达，结果如下；观察长度是单次 trial 的最大窗口：

| 场景               | 车长/最小间距 | 主路需求                       | fixed dt | 观察长度 | 通过 | wait p50/p95 | 拒绝归因与排队                                               |
| ------------------ | ------------- | ------------------------------ | -------- | -------- | ---- | ------------ | ------------------------------------------------------------ |
| 短车空冲突区       | 4.5 m / 2 m   | 无                             | 100 ms   | 100 ms   | 8/8  | 100/100 ms   | 无排队                                                       |
| 长车空冲突区       | 12 m / 3 m    | 无                             | 100 ms   | 100 ms   | 8/8  | 100/100 ms   | 无排队；全车身 claim 通过                                    |
| 让行汇入开放间隙   | 4.5 m / 2 m   | 无逼近车                       | 100 ms   | 100 ms   | 8/8  | 100/100 ms   | 无排队                                                       |
| 无保护转向单车逼近 | 4.5 m / 2 m   | 每 trial 1 辆                  | 100 ms   | 3.4 s    | 8/8  | 3.4/3.4 s    | occupied 64、lag 200、lead 0；Gate 队列有界                  |
| 饱和主路脉冲       | 4.5 m / 2 m   | 每 trial 3 辆、500 ms 车头间隔 | 100 ms   | 12 s     | 8/8  | 12/12 s      | occupied 512、lag 440、lead 0；Gate 队列有界且脉冲结束后放行 |
| 下游堵塞           | 4.5 m / 2 m   | 静止下游 owner                 | 100 ms   | 100 ms   | 0/8  | 100/100 ms   | downstream-storage 8；全部稳定停在 Gate                      |

保护性算法没有等待提权、同 tick release 复用或不可证明时放行。数值是当前受控机动车
工程参考，不是法规数值、真实城市通行能力或专业交通工程校准结论；宿主可通过另一份
具名版本化 policy source 显式选择不同参数。

性能取证沿用当前产品基线的 workload/hardware 分类。2026-09-05 的代码证据为
`3db0d39906fb6937d61ea64f8ab14b484167d5ea`：Windows、AMD Ryzen 9 9955HX
（16 核 / 32 线程）、约 64 GiB 内存、Rust 1.98.0 release。下表耗时为三轮串行运行
的各轮 p50/p95 中位数；每轮 3 次暖机、21 个样本，不含世界构建与重置。
retained 是 Conflict 组件逻辑容量账本，不是 whole-world 内存：

| 档位 | full tick p50/p95 | Conflict 仲裁 p50/p95 | retained logical bytes | 结构计数                                                                                                                                                    |
| ---- | ----------------- | --------------------- | ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 10k  | 6.1798/6.2743 ms  | 2.2794/2.3381 ms      | 6,721,472 B            | 暖机后 16 tick allocation/reallocation/bytes 均为 0                                                                                                         |
| 100k | 描述性正确性 tick | —                     | 67,201,472 B           | visited passages 100,001；frontier updates 1；top-two 2 cells/128 B；candidate/yield/cell/downstream query 各 1；collision 0；wait-for node/edge/visit 均 0 |

上述稀疏 fixture 只有一个 Conflict 候选，不能代表大量同时请求。相同环境与采样方法下，
将 `58c57dd596b12b4cd3a7df270bc12add072e6921` 从原始归档独立构建，与该代码版本
按旧/新、新/旧、旧/新交替比较，100 ms fixed-step 的独立 Waiting Gate 请求结果为：

| 同时请求数 | 旧 full tick p50/p95 (ms) | 新 full tick p50/p95 (ms) | 旧 Waiting + Conflict retained (B) | 新 Waiting + Conflict retained (B) |
| ---------- | ------------------------- | ------------------------- | ---------------------------------- | ---------------------------------- |
| 64         | 0.3821/0.4173             | 0.1030/0.1105             | 91,340                             | 132,288                            |
| 256        | 6.9559/7.4488             | 0.5257/0.6167             | 365,132                            | 528,576                            |
| 1024       | 120.7760/141.5329         | 2.5019/2.6985             | 1,460,300                          | 2,113,728                          |

该 workload 每车 4.5 m、最小间距 2 m、初速 10 m/s；每轮入门后在测量窗外逐车
despawn/spawn 回同一路线 Gate 前 1 mm。新增统一事件负载和图/调度索引使此组件
合计 retained 增加约 44.7%，换取移除重复构图和扫描；不是总进程内存。
同轮稀疏 10k 基线为 full tick 6.2202/6.3057 ms、仲裁 2.3124/2.3528 ms，范围重叠，
只认为基本持平。重复入门/取得授权与持续持有两类正式 workload 均在暖机后连续
16 tick 验证 allocation/reallocation/allocated bytes 为 0；重复请求的重置不计入测量窗。
Waiting 独立 100k 组件账本仍为 19,200,060 B。

复现入口：`multi_gate_comparison_evidence`、`conflict_10k_100k_scale_evidence` 与
`waiting_10k_100k_scale_evidence` 使用 Runtime lib 的 release ignored 测试，
`--test-threads=1 --nocapture`；零分配分别使用 `waiting_budget_evidence` 和
`conflict_budget_evidence` integration binaries。实际同时请求 fixture 的依赖图为
2N 个节点、N 条边、至多 2N 次访问；含容量阈值变化的图另用完整 SCC 差分验证。
增量拓扑调整仍可能访问较大的受影响区域，不把整个 solver 或任意依赖图宣称为 O(N)。

开发机墙钟只作本次实现证据，不替代尚待具名硬件执行的 P10 认证，也不在共享 CI 上硬编码
4 ms 阈值。10k/100k 的近线性 retained、访问计数、正确性与零分配是可复现约束。最终
跨层场景和 Adapter 验收仍由 #285 承担。

## 8. 原子版本矩阵

下表记录 #284 实施前后的版本。后续 #1516 将 LFSM 和道路编辑来源／前端升至 5；
现行对象组合见[规范制品格式 §1][portable-artifact]。
共享静态路网完整校验和解析策略实体、局部成员表与 Movement 方向属性，正式世界
安装、固定步进、快照和切换共同消费这些输入。不得拆分版本组合或恢复分阶段能力
保护；普通生命周期命令仍须证明 interior authority，不能凭位置伪造 reservation。

| 轴                             | 实施前 | #284  | 原因                                              |
| ------------------------------ | ------ | ----- | ------------------------------------------------- |
| Identity encoding              | 1      | 1     | 编码算法不变                                      |
| Identity registry              | 3      | 4     | 新 policy 实体和 key 标签                         |
| LFCA / canonical format        | 4      | 5     | 一实体、四局部表、机动方向和策略语义              |
| constraint contract            | 2      | 3     | 门解释与组合资源约束                              |
| static execution contract      | 4      | 5     | policy 解析与 conflict 执行输入                   |
| LFSM                           | 3      | 4     | §4.4 来源编码、角色登记与逐值投影闭合             |
| LFSD                           | 3      | 4     | 七节/七表，PolicyLocalChange 完整增删改与两端闭合 |
| LFCP                           | 2      | 2     | descriptor 形状不变，精确绑定新版 LFCA/LFSM       |
| NetworkRevision derivation     | 1      | 1     | 现有规范静态覆盖算法；新表和契约值进入现有输入    |
| chunked / singleton section    | 2 / 1  | 2 / 1 | 不改 framing、chunk 或 field 编码                 |
| Road Editing schema / frontend | 3 / 3  | 4 / 4 | 正式来源新增 policy 声明                          |
| Synthetic frontend             | 4      | 5     | 同构 policy 声明与机动方向                        |
| LFRS / runtime state           | 4 / 4  | 5 / 5 | pin、reservation、Clearing 和历史                 |
| deterministic digest           | 6      | 7     | 新增语义字段与目标规范化                          |
| cutover descriptor             | 1      | 2     | 新策略、冲突历史和规范化语义                      |
| corridor catalog               | 0.3    | 0.4   | 必填 policy selection                             |

本表记录路权部分的版本选择。后继 ADR 0030 的执行配置分离仅将 LFRS 容器推进至 6，
runtime state 5、digest 7 和上表其余轴保持；现行快照字段与拒绝面以
[`traffic-runtime-snapshot.md`][runtime-snapshot] 为准。

跟入预约与任意位置换道在 8/6/9（LFRS / runtime state / deterministic digest）一同入档。
§6 的冲突预约终点、路线登记的横向交接窗口、已提交横移及其组合预约须能一起写入、
读回和同修订回放。两项分别验收，联合用例核对联用状态、旧版本拒绝及失败零发布。
字段、摘要原像与跨修订边界见[快照合同 §2.1][runtime-snapshot]。腾让义务由 9/7/10
引入（#1898），见同文 §2.2。现行组合为 11/9/12，配置集标识与在用车型表见同文 §2.3，清空窗口见同文 §2.4。

#284 沿用了当时的几何语义。#1516 的原生曲线求值使用几何语义版本 2。

旧 LFRS、LFCA、LFSM、LFSD、Road Editing 与 catalog reader 同批次删除或替换；
不写转换器、不双写、不用 feature flag 选择旧路径。重新生成参考制品与 codegen，
补齐新 Identity known vectors；不会把 LFCP 版本未变误解成允许其绑定旧 LFCA。

## 9. 实施验收与变更面

| 验收组           | 必须证明的结果                                                                                                                     |
| ---------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| 编制与正式发布   | 两前端同语义同 canonical 输出；未知字段/枚举、重复/悬空成员、预算、版本和失败后重试闭合；LFCA/LFSM/LFSD/LFCP exact binding         |
| 策略解析         | totality/specificity、所有准入类别（含仅作祖先的类别）、exact target ranges、coverage-min、protected coherence；声明排列不改变解析 |
| 中国右转         | 圆形红灯候选且仍让行；方向红灯/禁令拒绝；同车道排队与下游阻塞；错误 signal binding 不被默认为无控制                                |
| 仲裁与运动       | entitlement、repeated occurrence 自排除、ETA/lead/lag 边界、物理 span 和 SCC；最终 crossing 与 grant/reservation 对应              |
| 持久化与生命周期 | 所有 owner 原子释放；restore/replay；same/cross revision；新增覆盖仅初始化保守基准；policy drift 和错误历史拒绝                    |
| 确定性与资源     | stable permutations 下 state/decision/event 相同；checked 失败零提交；无暖机后稳态分配；一万/十万实测                              |
| 原子接管         | 全部正式路径已接通并删除临时 `ConflictRuntimeUnavailable`；生命周期内部位置只接受可证明 authority，没有测试特权                    |

核心变更面为 static-contract 登记和值、compiler 两前端与 HIR/MIR/LIR/emitter、format
校验与语义差异、static-network builder/共享表、runtime 安装/route/tick/Waiting/
生命周期/snapshot/cutover，以及 scenario/generator 的显式 pin。Spatial 不获得行为
职责；Adapter 只接入新 install 参数和读取结果，不新增法规执行副本。

必须补以下定向验收，不扩展成全字段穷举矩阵：

- 同 Gate 的不同车型、不同策略声明圆形/方向灯冲突时，两前端及共享静态路网构建均拒绝；
  相同灯型下的车型禁令差异合法。
- 同修订两个世界选择不同策略，对相同 Gate/stream/profile 得到各自门结果、priority、
  yield targets 和 gap；颠倒声明或安装顺序不改变结果，缺项不从另一策略补齐。
- passage 插入导致的局部下标重排可保持原 reservation；同键锚点/路径改变不能误绑；
  同一路线重复 occurrence 不合并，悬空 locator 拒绝。
- 新增空 cell 的滞后约束从最终切换时刻起算：假设测试间隙为 500 ms，切换前 100 ms
  才离开的旧车不能使其立刻放行；499 ms 拒绝、500 ms 仅通过 lag 检查。覆盖 Prepare
  后继续步进、基准为 tick 0、存档恢复、再次切换保持连续 cell 基准，以及失败零发布；
  不生成虚构 clear 事件。
- 策略级来源继承、规则级依据分别可满足来源要求；两者皆无或引用悬空失败，孤立
  evidence 不代替规则引用；工程 fixture 的版本化依据按同一正式入口验证。
- LFSD 4 四类成员各自的固定字节向量及 Add/Remove/Modify，包含只改 gap 数值、
  证据 locator、规则目标/禁令、可选字段存在性；同键修改不得记成 Remove+Add。
  覆盖改名、policy 整体增删、Genesis、纯 ordinal 重排不变、仅 policy 自身字段改变
  不伪造成员变化，以及 Movement tag 7 的分类。
- 独立 checker 拒绝漏掉成员/整节、错 owner/kind、错侧/同值载荷、重复 K（包括跨
  chunk）、错误稳定引用与格式轴；覆盖 Bytes 内层计数超限和失败后重试。验证声明
  顺序置换产生同一 canonical LFSD；不把两端摘要匹配当成变化清单完整的证明。
- LFSM 5 为 policy Declaration、四类 OwnerLocal 主位置及每类字段路径建立固定
  wire 向量；包含法规嵌套属性、Movement 方向和 optional canvas。覆盖两个正式
  前端、相同 key 跨种类、来源成员重排、空集合、多 policy 和跨 chunk 定位。
- LFSM 独立 checker 拒绝角色与来源关系代码混用、错误 container/member/路径边、
  错 owner/key/occurrence、漏行、额外行、伪造 primary/contributing、悬空位置及
  LFCA/frontend 版本不匹配；覆盖新增计数超限和失败后重试。验证 source-only 改动
  可改变 LFSM 及来源摘要而不改变 LFCA 语义部分与 NetworkRevisionId，不伪造 LFSD 语义变化。

文档验证运行 Markdown 表格与本地链接检查；生产实现还须满足仓库对应 Rust、codegen、
制品和场景测试。文档检查不能替代正式路径的实现验收；Issue 完成与主干交付事实以
GitHub 中对应的验收及合并证据为准。

[waiting-zone]: waiting-zone-conflict-right-of-way.md
[portable-artifact]: portable-canonical-artifact.md
[corridor-population]: signalized-corridor-population.md
[portable-artifact-fields]: portable-canonical-artifact.md#53-字段变化分类
[runtime-snapshot]: traffic-runtime-snapshot.md
[lust-signal-yield]: real-road-workloads.md#lust-signal-yield
[issue-1723-verification]: https://github.com/illusion-tech/laneflow/issues/1723#issuecomment-7565983873
[issue-1904]: https://github.com/illusion-tech/laneflow/issues/1904
[adr-0036]: ../adr/0036-participant-profile-set-and-road-design-vehicle.md
[participant-profile-set]: participant-profile-set.md
[borrowed-lane-turns]: borrowed-lane-turns.md
