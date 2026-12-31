+++
schema_version = 1
id = "design-traffic-runtime-columnar-execution"
kind = "design"
status = "accepted"
revised_date = "2026-12-31"
summary = "定义列式批量执行、共享输入和稀疏资源控制。"
scope = "定义列式批量执行、共享输入和稀疏资源控制。"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/196", "https://github.com/illusion-tech/laneflow/issues/1272", "https://github.com/illusion-tech/laneflow/issues/814", "https://github.com/illusion-tech/laneflow/issues/1925"]
related = ["adr-0031", "design-traffic-runtime-integer-geometry", "design-traffic-runtime-parallel-execution", "design-traffic-runtime-phase-protocol"]
+++

# 交通运行时列式批量执行

<a id="applicability"></a>
## 适用边界与依据

§2 共享输入遵循停止目标的拍内输入时序。

[#1925][issue-1925] 补充 §4 的行校验、首错归并及到达增长规则，仍需实施与验收。

设计入口： [#814][issue-814]
关联决策： [ADR 0031][adr-0031]
既有合同： [阶段协议][traffic-runtime-phase-protocol]、[精确并行][parallel-execution]、[整数几何][traffic-runtime-integer-geometry]

本文冻结维护者授权的目标架构和实施边界，不声明已实现或已测得收益。当前车辆特化仍采用整数毫米正本；其它交通执行域未实现。实施进度、测量、未通过项留在 #814 和交付 PR。

## 1. 正本与三种位置

活动运动池（Active Motion Pool）使用分块列式布局（Block SoA）。初始块容量为 128 行；256 行仅作为后续实验参数。每块的热字段是路线游标、毫米进度、毫米每秒速度、微米 carry 和有效位集。身份、路线/profile/class/车长为稳定上下文；Waiting membership 和 maneuver traversal 属于稀疏控制状态。非活动记录保留在独立存储中，不进入活动热块扫描。

稳定上下文按逐车共同消费者组织为紧凑记录，减少组装逻辑值时的分散读取和重复边界检查；它不包含运动数值，不随 Current/Next 交换。只需要状态或身份的消费者直接读取受检目录，不为这些查询物化完整 `VehicleState`。

热消费者使用同一 attempt 内的只读行绑定，先验证完整句柄、generation 和物理位置，
再按需读取 Current/Next 的位置及控制字段；借用存续期间不能迁移目录或发布运动列。
P2 筛选不组装整车，实际预览才取得完整逻辑值。资源收尾的 Gate/Waiting 遍历直接消费
位置、车型和成员字段；完整 passage/eligibility 检查仍可以按需组装复杂行。
非入口 Gate 筛选保留同 occurrence 的边尾情况；事件减量必须同时排除 Waiting 计划、
旧成员、Clearing、grant 回看、reservation 及 passage 暂存，不能仅凭游标未变跳过。

P5 在块内借用稳定上下文和 Current 运动列，按完整目录身份取得行绑定；约束准备、
基础来源证明与标量预览共用字段原语。常规行不为准备输入组装完整逻辑值，完整预览
复用和实际停车义务仍可按需组装。真实多 hop 在同一借用内复用已解析路线与车型，
每轮仍检查实际 occurrence、Gate、Waiting/Conflict stop、边界和余量。

车辆目录（Vehicle Directory）按完整句柄索引保存 generation、存储类别和物理位置。完整句柄决定身份，规范逻辑位置（Canonical Logical Position）决定消费/事件/首错顺序，物理行（Physical Row）决定连续读写及独占执行。三者不可混用。不按车道或 profile 每拍全局重排正本列。

`VehicleState` 是按值组装的逻辑视图、公开读取、快照及测试类型。内部返回 `&VehicleState` 的接口改为值或受限列视图；不维护完整 AoS 影子。登记/恢复/切换可以一次性拆分逻辑值；步进不得依靠全量 AoS→SoA→AoS 转换维持运行。

Active 进入/退出、销毁和替换由准备完毕的生命周期转移更新目录。Active 车辆的物理行固定取其句柄索引：槽位复用与存储类别往返不改变行，活动列存储序与句柄索引序一致，不随进出次序退化。非 Active 槽位在活动列中留下孔洞，只通过有效位跳过，不压紧；失败 attempt 不迁移已提交行。

## 2. 同拍共享输入

绑定期只保存已受检静态/profile 表，不能让 Runtime 获得编译器或共享路网的第二份正本。P2/P5 共用同一 C(T)、完整车辆句柄和 attempt 上的基础查询：路线/context、当前限速、horizon、精确 leader gap、route end、signal/parking stop、拍初可知的停止目标与制动前视窗（#1272；P4 确定的动态停止在 P5 最终归约合并，P2 结果不代表最终停止上界），以及真实需要的未量化提案。窗口每行在准备基础输入时按同一 O(1) 代数式计算并在距离比较前向上取整到整数毫米，不为窗口新增屏障或逐行分配。

只对现有消费者要求的车辆生产基础数据，P2 筛掉的预览不得因批量化重新全算。字段组按消费者生命周期保存，块级有效位与 touched 集合负责失效，不为每字段维护逐车 epoch。基础列每 Active 的初始预算为 128 字节；超过预算必须说明消费者和测量依据，不让各阶段分别复制同一份。

共同缓存项与 P2 结果槽只保存身份、规范位置、可达性、horizon、轻量完整预览和基础载荷索引；基础数值及其完整来源证明单独存入稀疏载荷，不嵌入所有 Active 行的共同结果类型。P2 分发块独占自己的载荷缓冲，完整 join 后协调器按既有规范消费顺序合并并改写索引；融合入口直接写同一稀疏载荷。可选载荷分配失败、索引缺失或来源证明不成立时，保留完整预览、horizon 与可达性，P5 按既有原语重算所缺基础数据。每次 attempt 开始、失败和消费完成时清除有效长度，保留缓冲容量不表示保留旧索引。当前仍只保存实际完整预览生产者的基础输入；提前返回路径的部分事实共享另行实施，不能据此宣布 B 全部完成。

现有 `iidm_step` 只依赖速度、期望速度、leader gap、profile 和步长；停止目标不进入提案输入，在 `si_comfort_travel` 的速度归约与后续投影生效（#1272：级联含速度上界与紧急下界，见整数几何 §5）。P4 新增 Waiting/Conflict stop 时，相同提案输入可以复用未量化 IIDM 结果，但必须重新执行停止目标速度归约、安全限制、积分、量化、carry（含 #196 停车可行性保持的差带余数清除、提交判据与收紧候选，见整数几何 §5.1）、路线行走与到达。其它提案输入改变时重算 IIDM；不能只截短旧位置。现有完整预览 `reuse` 证明成立时可直接交付其结果；证明条件以 `traffic-runtime-phase-protocol.md` §3.1 现行为准（速度侧同样须证明）。

跨屏障仅物化必要列；同块、同消费者、无外部依赖的步骤尽量融合。工作掩码区分 needs_preview、has_base_proposal、full_preview_reusable、needs_final_projection、needs_route_walk、has_resource_obligation 和 has_error。

## 3. 内核和 ISA

独立 `laneflow-motion-kernel` crate 仅拥有纯数值执行，接收长度验证一致的只读/独占可写切片；不接收车辆、路线、资源裁决权或回调。Runtime 继续继承工作区 `unsafe_code = "forbid"`。该 crate 单独允许必要的 unsafe，并设置 `unsafe_op_in_unsafe_fn = "forbid"`，要求所有不安全操作使用显式 unsafe 块，源码中的单项或组级 lint 属性不得降低该约束；所有 ISA 调用、指针 load/store、尾部与别名证明集中在该边界，禁止扩散到 Runtime。

manifest 的 lint 配置统一从正式 TOML 解析后的结构按类型读取，描述、注释和字符串中的配置示例不参与审计判定。源码审计同时拒绝 `unsafe_op_in_unsafe_fn` 与包含它的 `rust_2024_compatibility` 组名；编译器的 forbid 约束保证源码无法通过其他组级 lint 属性降低该项检查。

提供同布局标量、AVX2、AVX-512 后端；初始化执行资源时检测 CPU/OS 支持并选择整块内核。强制后端只用于受检研究与差异测试，不写入交通身份、快照或摘要。每种 ISA 的完整循环位于同一 `target_feature` 边界；尾块不越界，不因单个复杂通道把整块退回标量。

前方存在限速下降不必然要求分段求值。以 IIDM 可达的最高速度计算限速目标的制动前视窗；只有执行子批内所有行都能证明下降点在窗外，才采用融合数值流程。窗内、边界相等或材料不齐时，按`traffic-runtime-integer-geometry.md` §5.2 逐处归约。向量后端只做窗口与约束筛选，须求解的行调用与标量路径相同的整数归约。

复杂路径按 16 行数值子批选择，相邻同路径子批合并成连续区间；基础输入仍只为
整个存储块准备一次。普通区间直接输出整数运动列，子批内提案、投影与 f64 量化
复用同一向量值，不物化供后续屏障使用的浮点列；有效性检查和全 u64 回退保留
有界栈值，不能宣称没有栈搬运。普通入口使用编译期无逐行统计后端，诊断和测试
使用同公式的统计实例。全关闭向量组直接关闭有效位；有效通道全有提案时不重算
IIDM，关闭通道不妨碍复用。复杂区间保持 Proposal、限速、Project
与 Quantize 的原数值次序；全关闭区间不进入数值内核。物理行和规范位置保持，
这项划分不改变调度票据、正本存储大小或每车公式。

诊断中的 `proposal_lanes_computed` 与 `proposal_lanes_reused` 按启用行的提案来源互斥
计数；Full、Direct、Proposal 每行只归入新计算或既有提案之一，Project/FloatProject
每个启用行归入既有提案，Quantize 两项均为零，关闭行不计。涉及提案的单次入口满足
两项之和等于 `active_lanes`。混合缓存的 SIMD 批可能仍执行满宽算术，再选择各行的
既有提案；这种物理运算不能混入提案来源计数，满宽算术成本需要独立指标及测量。
Scalar、AVX2、AVX-512 共用私有来源计数函数；普通 Direct 的无统计实例仍在编译期
去除统计。Runtime 工作量诊断只在 Fused/Proposal 入口消费来源计数，后续投影不再次
计入同一份来源账本。

完整纵向流水线覆盖整数→SI 转换、IIDM、停止点选择、安全速度限制、硬空间、f64 ties-even 量化、carry 和不跨边推进。静态降速边界、跨边权限、停车/Waiting/Conflict 等控制输入仍须精确准备；复杂通道使用精确路线查询和掩码多 hop 行走。没有“本拍最多跨一边”的假设。

保持每车表达式顺序，禁止 FMA、fast-math、近似倒数和半精度。`u32` 不截为 `i32`；跨 hop gap 为 `i64`；瞬时 SI 为 `f32`；受检量化为 `f64`。长路线保留分段坐标和 `BoundedDistance`，Finite/BeyondFinite/unknown/absent 不混为一个 bool。后端不改变舍入模式，不要求跨平台位级承诺。

AMD 官方规格支持 9955HX 的 AVX2/AVX512；实际进程可用性仍以运行时检测为准。Rust 1.89 已稳定相关 AVX-512 target features/intrinsics，使用仓库钉版的 Rust 工具链。资料：[AMD][ryzen-9955hx]、[Rust 发布说明][rust-1-89]、[ISPC 数据布局指南][ispc-soa]。资料支持可行性，不替代本项目性能证据。

## 4. 独占输出、首错与提交

任务按物理块获得独占 Next 列；规范 rank→row 的映射在整个 attempt 固定。输出有效位必须覆盖所有被消费 Active 行，包含完整预览复用、不动、尾部与孔洞。失败/重试不能读到旧 attempt 的残留。禁止每拍先全量复制 Current 到 Next。

存储块与调度票据分开：一次领取最多 16 个互不重叠的块切片，锁外逐块求值并完整
join。领取粒度按本拍 Active 数和参与线程数选择，避免稀疏物理跨度吞并仅有的并行
任务；128 行存储、块内数值公式和复杂路径判定保持独立。暂存票据使用固定数组，
不在求值阶段增加可失败的堆分配。

运动行用 `MotionRowError` 区分非有限运动、停车不变量、等待不变量和冲突不变量。
`MotionRowReport::validate` 先核对完成标记和规范位置，再读取行内首错，只有成功
才要求抵达最终检查点。位置、完成标记或成功检查点不符按冲突不变量处理。
行内较早失败不得被后续数值结果覆盖。`AdoptStats` 和 `ParallelAdopt` 的
`first_bad` 只记录规范位置和同一种局部原因，三个层次都不嵌入 `StepError`。

规范接纳有三个交付边界。优先复用已有分段、借用寿命和归并结果。独占保证没有争写，
任务正常返回还要保证必需输出已完成。可提前退出的任务须用返回值、已有统计或段状态
区分完成与缺失。可取消或复用的存储在分发前逻辑失效。无需逐行附加世代或常规复扫全部列。

1. **逐车运动。** 尚未分发的必需行要补算。已分发却缺失、过期或错位的回报，
   在原规范位置按 `ConflictInvariantViolation` 处理。由本次执行范围证明世代，
   只读旧的完成位不足以证明这一点。优先以活动块的独占写入和返回结果证明覆盖。
   不为标识新拍而逐行清零回报。复用顺序表时，只读已确认写完的前缀。
2. **第一遍接纳。** 按规范区间写顺序表，统计需保留的资源行、到达或完成的特殊行，
   报告首个坏行。统计只覆盖本段已通过的前缀。整段失效在段首截断，已定位的行错
   在该行截断。取最早截断位置，只为此前的有效行分配第二遍输出，最后一段可为空。
   零值统计不能代替完成。若句柄需要串行核验或可选稀疏缓冲不足，可在消费前
   丢弃试算的顺序表和统计，用原回报串行接纳，仍在原失效位置或更早的错误处停止。
3. **第二遍接纳。** 按规范前缀写满有序的资源行与特殊行切片。空片同样确认计数
   为零。缺失或范围、写入数不符时不读占位值，也不重做已落账的操作。

**有效位随成功结果交付。** 全部行已通过且冻结的规范顺序与 Current 的活动物理行
一一对应时，可在已有循环中逐块复制 Current 有效位，覆盖孔洞和空块，省去按物理行
重读回报和独立分发。这里的活动集合取自本拍运动输入，包含本拍刚完成的车辆。
总置位数相同不能单独证明集合相等或本拍回报完整。若已知本拍失败，且前缀中的
到达和完成可由顺序表、原回报和控制列处理，可跳过位图写入，整份 Next 失效。

选择另行分发有效位时，物理块与规范输出片独立证明交付，任务可只负责其中一种。
已清空且无必需行的块可省略。由协调器直接写入有效位时无需另查分段回报。
第二遍实际失效时
才从冻结映射和原回报定位最早受影响的规范行。整段规范输出失效按其输入区间
首行处理，物理块失效按映入该块的最早必需行处理，不能用块号代替行号。
若无对应行但有应清除的残留，按成功前缀末端的交付错误处理。在消费特殊行之前
合并这些边界，必要时仅从可信源重建更早前缀。先按序兑现此前到达和完成义务，
再报冲突不变量。同一边界已有原运动错误且无需该行第二遍输出时，保留原错误。
任一失败均使本次接纳结果失效，不发布部分有效位。

普通停车到达首条内联。前缀中第二条确需增长且失败时，该错误先于后面的运动或
交付错误。所有行通过后才处理横移引起的重建和资源收尾。资源行的门决定按该车
有效前缀成批准备，增长错误可以早于同车的等待穿越错误，详见
[精确并行 §4.2][parallel-execution]。

逐一跳过运动回报、第一遍顺序与统计、第二遍稀疏输出和物理块置位，交换规范顺序与
物理顺序，覆盖合法零输出、尾段为空、空块旧位、跨遍复用和暂存不足。交叉注入较早、
较晚的运动错误和停车增长失败，核对首错、失败零发布及重试。分别计入每行与每段
字节、完成证明的读写和异常定位成本。构造的缺报用来检验交付边界，正常执行能否
产生该状态要由分发与任务代码另证。

P6 完成验证、生命周期及全部必要容量准备后，CommitPlan 接收完整 Next 运动列与稀疏副作用。P7 发布已验证列所有权并更新目录、资源、日志、事件、时钟和游标，无新增可恢复错误/必要增长。稳定上下文不随运动列交换；P7 资源义务仍有成本，不声明整个提交 O(1)。

P5 在已有行绑定和路线借用内生成私有收尾标记：冻结的旧控制、Waiting/Conflict
计划、资格与完整句柄 reservation，以及最终游标、状态、边尾和零进度 Gate 回看。
完整预览复用和数值计算两条路径都必须写标记。完整 join 后，协调器先在原位置
消费首错、到达检查及真实预留，再将成功更新中的候选按规范顺序接入行号。
Waiting 成员暂存完成后，只检查实际稀疏控制覆盖，补入新成员或控制义务；以原有
有序前缀去重后追加并规范排序，容量不超过本拍更新数。不再全量重做资源筛选。
冻结计划和拍初 owner 正本在这道屏障前保持不变；当前灯色不参与该工作资格。

这份资源收尾行号供 Conflict 收尾、Waiting 非入口决定发现和两遍事件访问共用。
仅能排除同一 occurrence
内、仍为 Active、旧/新控制皆空、无 Waiting/Conflict 计划、资格或完整句柄 reservation、
且不在边尾或零进度旧 Gate 回看范围的车辆。即使旧 traversal 为空，当前 Waiting
maneuver 也必须保留。缺失路线或边长仍交回原阶段验证；筛选不提前返回领域错误。
Waiting maneuver 的静态覆盖位在路线登记时按 occurrence 编译，范围为入口至出口
之前，循环路线的重复物理边不合并；只保存布尔位，不保存灯色、grant 或动态 stop。
行号容量在 P5 求值前 fallible 准备，attempt 结束清空并复用；它不复制 owner 正本。
全部 grant 消费证明、passage 转移验证与事件剩余项校验保留，不能由工作集为空跳过。

目录和活动列在安装/恢复/切换边界预留。非活动记录与控制记录按实际使用量增长；
P6 最后准备新冷记录所需容量，失败返回 `StepError::VehicleStorageAllocFailed`，
不能提前覆盖既有逻辑错误或修改已提交正本。生成/替换使用同名错误，停车和切换
分别沿用 `AllocationFailed` / `StagingAllocFailed`。P7 只处理已冻结的规范控制变化。

## 5. 后续阶段

P1 occupancy 保留精确区间、循环 occurrence、跨边车身、零进度点、自排除及 suffix 的两个不同 owner；改变布局不降级为简单下一辆车。P3 候选使用资格掩码、紧凑工作集与有序两个不同 owner 的分段摘要；删除 owner 必须保留贡献或重建。P4 先在同一规范候选内部批量检查资源，owner/generation/配对/容量/序号仍为完整正本。独立组件裁决不是本轮前置。

## 6. 交付与验收

先交付 A（唯一列式正本和目录）+B（共享基础输入）+C（完整纵向内核）的可运行组合；不要求 A 单独胜过旧布局。D 为 P1/P3 批量化，E 为 P4 资源检查及 P6/P7 扩展；所有阶段逐项记录实际完成边界，不把原型或单个内核记为整体完成。

必须覆盖相同输入下同布局三后端、旧基线、worker 1/2/4/8/16 的状态/决策/事件/首错；真实 reserve、无半提交、重试、generation、恢复、切换、尾块/孔洞、溢出/nonfinite、亚毫米和多 hop 均有反例。生产回归、Clippy、格式、依赖及 CI/CodeQL 检查保持。

成本账报告实际基础查询、提案/投影调用、有效通道/密度/回退、列读写/中间物化/栈帧、规范消费/资源/归并/发布；普通 release 以完整矩阵报告 mean/p95/p99、稳定 Active 与资源账本。诊断和普通计时分开；所有争用、波动和失败保留。完整源码、构建身份、原始结果与验封在可下载冻结归档中，Git 只留源码/方案/结论/小型索引。

十万总车辆的短窗不等于持续十万 Active 或 #707 达标。16 ms 是原目标；70% 覆盖/2.5 倍的成本模型是假设，不能写成收益。

[issue-814]: https://github.com/illusion-tech/laneflow/issues/814
[issue-1925]: https://github.com/illusion-tech/laneflow/issues/1925
[adr-0031]: ../adr/0031-columnar-motion-authority.md
[traffic-runtime-phase-protocol]: traffic-runtime-phase-protocol.md
[parallel-execution]: traffic-runtime-parallel-execution.md
[traffic-runtime-integer-geometry]: traffic-runtime-integer-geometry.md
[ryzen-9955hx]: https://www.amd.com/en/products/processors/laptop/ryzen/9000-series/amd-ryzen-9-9955hx.html
[rust-1-89]: https://blog.rust-lang.org/2025/08/07/Rust-1.89.0/
[ispc-soa]: https://ispc.github.io/perfguide.html#use-structure-of-arrays-layout-when-possible
