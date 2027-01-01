+++
schema_version = 1
id = "design-traffic-runtime-phase-protocol"
kind = "design"
status = "active"
revised_date = "2027-01-01"
summary = "定义串行阶段协议、状态分区与借用边界。"
scope = "laneflow-runtime 的道路机动车固定步进、内部状态所有权与后续等价重构"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/196", "https://github.com/illusion-tech/laneflow/issues/580", "https://github.com/illusion-tech/laneflow/issues/581", "https://github.com/illusion-tech/laneflow/issues/1509", "https://github.com/illusion-tech/laneflow/issues/1874", "https://github.com/illusion-tech/laneflow/issues/1898", "https://github.com/illusion-tech/laneflow/issues/1925"]
related = ["adr-0003", "adr-0020", "adr-0021", "adr-0025"]
+++

# TrafficWorld 串行阶段协议与内部状态分区

<a id="applicability"></a>
## 适用边界与依据

本文定义五分区、嵌套聚合拆分与串行阶段借用边界。

[#1925][issue-1925] 补充 P2 与 P3 的求值顺序、P5 停车到达的增长时机和错误转换
边界。选定实现按序消费局部错误、每份预览求值一次，首条停车到达内联。
[#1946][pr-1946] 在本机观察到密集多门首拍和集中首次授权的局部收益。
普通万车未见稳定整拍加速，未覆盖 #707 城市认证。#1925 继续跟踪等待计划
最慢段耗时和评审改动后的整拍复测。

设计入口： [#580][issue-580]
关联决策： [ADR 0003][adr-0003]、
[ADR 0020][adr-0020]、
[ADR 0021][adr-0021]、
[ADR 0025][adr-0025]

## 1. 决策与裁决边界

保留一个公开 `TrafficWorld`，在其内部区分世界绑定、已提交状态、派生索引、步进工作区
和管理状态。领域计算通过窄借用视图读取拍初状态，在工作区中准备结果；只有一个提交
入口能把完整结果变成新的已提交世界。串行阶段协议（Serial Phase Protocol）使用
P0～P8 表达逻辑依赖和访问权限，不要求九次遍历、九个模块或九份中间数组。

本设计明确现行暂存、校验和无可恢复错误提交段的组合与所有权边界，不改变公开行为。以下文档继续唯一
规定领域算法，本文只定义它们的组合和所有权边界：

- [共享消费合同][shared-consumption]：世界安装、固定步长、拍初读取与公开查询。
- [Waiting 本地合同][traffic-runtime-waiting-zone]：membership、队列、物理顺序与观察。
- [Waiting/Conflict 联合合同][waiting-zone]：§6.3～6.9 的候选总序、
  组合资源账本、间隙、实际 crossing、车尾净空、事件和首错；其组合规则约束本协议。
- [路权策略合同][right-of-way]：策略绑定与完整资格谓词。
- [停车合同][parking-system]、[快照合同][runtime-snapshot]、
  [修订切换合同][revision-cutover]及
  [观测与 Routing 合同][routing-integration]：各自的命令、
  序号、发布和生命周期边界。

内部五分区和阶段视图由 `kernel/state.rs`、`admin/state.rs`、`kernel/phase.rs` 及各领域
模块实现，五分区聚合由私有 `WorldState` 持有；私有目录和格式入口见
[模块边界][traffic-runtime-module-boundary]。本协议定义串行交通语义，执行资源
由[执行配置与资源][execution-config]另行管理；状态聚合本身不含
线程池或调度器。不增加第二交通执行域或通用事务框架。运行时内部只保留这一套实现，不得再留
第二条或可切换的遗留路径。对照使用固定提交上的 `TrafficWorld`。

### 1.1 等价范围

[单世界并行设计][parallel-execution]以本协议为串行语义基线，
细化首版独立计算任务、P4 规范串行、逻辑首错与完整 join。串行与并行共用 §6 的
首错规则。生产 worker 范围以该文与
[执行配置][execution-config]为准。

比较同一共享路网修订、配置、初始状态和命令/tick 序列，在同一运行环境中的已提交状态、
事件、最新决策、公开错误和重试/重新回放结果。内部结构地址、容器容量、grant 私有
序号和可重建索引的字节布局不属于状态等价判据；它们仍必须保持原有有效性、错误
条件和资源约束。不得扩展为跨 CPU、跨浮点实现的位级承诺。

实现 PR 必须在 GitHub 记录用于对照的完整基线提交，基线须包含正式 Conflict 集成。
分支趋势评估与持续移动的 `main` 名称都不能替代这个预言机。对照基线必须是固定提交上的 `TrafficWorld`。
已确认的行为缺陷按独立修复处理，再明确更新对照基线，不能夹在内部重构中静默改变。

## 2. 五分区所有权

```text
TrafficWorld
  state: WorldState
    binding:   WorldBindingState
    committed: CommittedWorldState
      stores + clocks/cursors + resource authorities + published batches
    derived:   DerivedIndexes
    workspace: TickWorkspace
    admin:     AdministrativeState
  execution: WorldExecution
```

| 分区                  | 所有权和寿命                                                       | 固定步进的写权限                                                |
| --------------------- | ------------------------------------------------------------------ | --------------------------------------------------------------- |
| `WorldBindingState`   | 活动修订/source/world identity/generation/config/policy 的一致绑定 | P0～P8 只读；恢复、切换和来源 rebase 由各自事务更新             |
| `CommittedWorldState` | 路线和车辆登记、资源裁决权、时钟游标、成功提交后可查询的发布结果   | 只有 P7；生命周期命令在两次 step 之间按原有原子边界写入         |
| `DerivedIndexes`      | 对同一已提交基线的 occupancy、队列定位、owner 查询和活动顺序等缓存 | 构建或失效可以写，但不能修改交通正本或提前暴露候选状态          |
| `TickWorkspace`       | 预览、候选、claim、裁决、转移、下一状态、待发布结果及复用存储      | P1～P6 准备；P7 消费/交换；失败丢弃本次逻辑结果并保留可复用容量 |
| `AdministrativeState` | 安装记录、有界迁移日志及其配对轮次                                 | 本拍只通过受限日志视图参与 P7，不授予 phase 任意管理操作能力    |

“已提交”不等于“必须持久化”。发布批次属于已提交可观察结果，但既有快照不保存这些
批次；槽位世代和空闲表属于当前实例的登记状态，也不因此加入快照。反之，迁移日志
位于管理分区，却必须反映成功提交，不能当作可随意丢弃的索引。

五分区只整理世界自身拥有的数据。外部 `CutoverTransaction` 的候选及 scratch、
`ObservationExportSession` 的导出状态继续由各自对象拥有，不为填满 Admin 而移入
`TrafficWorld`，也不把候选世界混入拍初读取视图。

### 2.1 世界字段归属

下表按现行字段说明迁移边界。允许把同一责任的字段组成私有聚合；不得通过字段改名
隐藏权限，或在两个分区维护可独立修改的同一份正本。分区不改变既有稀疏、稠密和
容量策略，也不要求把与路线条目共寿命的只读编译结果再复制到一张全局表。

| 现行字段                                                                                                                | 归属                                     | 约束                                                                                                                                                                                                                               |
| ----------------------------------------------------------------------------------------------------------------------- | ---------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `revision`, `source`, `world_id`, `world_generation`, `config`, `policy_binding`                                        | Binding                                  | 同一活动绑定；step 不替换根、策略或世界世代                                                                                                                                                                                        |
| `tick_index`, `time_ms`, `command_cursor`, `event_cursor`, `observation_state_sequence`                                 | Committed                                | 逐操作沿用原有递增规则，见 §5.3                                                                                                                                                                                                    |
| `routes`, `free_routes`, `live_route_count`, `live_route_edge_occurrence_count`, `live_route_conflict_occurrence_count` | Committed route store                    | 登记、槽位世代、空闲顺序与准入计数一起维护；条目内编译出现记录是只读执行表示，不是共享静态路网的一部分                                                                                                                             |
| `vehicles`, `free_vehicles`, `live_order`                                                                               | Committed vehicle store                  | `live_order` 决定正式更新序号，不能由槽位顺序重新生成；空闲表顺序不能任意改变后续 handle                                                                                                                                           |
| `active_order`                                                                                                          | Derived                                  | 从 `live_order` 保序投影；成功提交后移除非 Active，失败不改变公开遍历和后续业务顺序                                                                                                                                                |
| `live_order_index`                                                                                                      | Derived                                  | `live_order` 已登记前缀的 slot 到位置缓存，按完整句柄复核；只追加时补齐，删除/替换/重建时失效；停车命令预留失败回退全量投影，不进入快照或日志                                                                                      |
| `spawn_overlap`                                                                                                         | Derived                                  | 道路准入/切换重验证候选缓存；命令与生命周期增量维护，车辆 tick/候选整值改写后失效，查询时重建（多 worker 命令可由当前占用记录并行填出）；晋升随候选交换，不进入快照与摘要                                                          |
| `parking`                                                                                                               | Committed resources                      | 显式/虚拟占用和 binding 的唯一停车聚合。binding 按车辆槽位下标存放并核对句柄代际；安装时按 `vehicle_capacity` 建槽，更高下标只在写入预检或迁移暂存受检扩容，查询不分配。step 只检查预约和产生到达观察，不暗中执行 park/unpark 命令 |
| `waiting_zones`                                                                                                         | Committed resources + Derived queue view | `next_admission_sequence` 是历史正本；occupancy 是随 membership 原子维护的已提交计数；`head`/`tail` 与 queue link 是可重建定位表示                                                                                                 |
| `waiting_links`, `waiting_member_rows`                                                                                  | Derived                                  | 由已提交 membership、admission sequence 和 zone 得到；缓存公开查询结果时仍受同一提交边界保护                                                                                                                                       |
| `conflict_eligibility`                                                                                                  | Committed resources                      | 保存首次资格时钟；用拍后状态和下一时刻信号规范化后提交                                                                                                                                                                             |
| `conflict_arbiter`                                                                                                      | 按 §2.2 拆开                             | 禁止把整个混合聚合直接放入 Committed 后继续在 prepare 中修改                                                                                                                                                                       |
| `signal_aspects`                                                                                                        | Committed resources 的信号只读表示       | 可从绑定和已提交时钟导出，但成功 step 返回前必须与该时钟一致；不是独立于时钟的第二正本                                                                                                                                             |
| `latest_waiting_decisions`, `latest_conflict_decisions`, `latest_transition_events`                                     | Committed published batches              | 保留上次成功结果；失败不清空，生命周期命令不把自己的 record 塞入历史 tick 批次                                                                                                                                                     |
| `occupancy`                                                                                                             | Derived，构建暂存属 Workspace            | step 按拍初车辆状态重建；命令间复用须匹配世界世代和状态序号，失败重建清除来源；构建 scratch 与查询分开借用                                                                                                                         |
| `next_states`, `next_state_by_vehicle`, `next_signal_aspects`                                                           | Workspace                                | 预览可复用 `next_states`，正式 next state 仍从拍初状态计算；槽位索引只定位，不排序                                                                                                                                                 |
| `motion_cache`                                                                                                          | Workspace                                | 同拍前视窗和 Waiting/Conflict 运动预览，按 live order 的 Active 投影顺序保存并核对完整句柄；P4/P5 核对约束后消费，成功/失败清空逻辑结果，容量只计入 Workspace 一次                                                                 |
| `frontier_maintenance`                                                                                                  | Workspace                                | #740 近门名单、冲突距离缓存和生命周期增量。待发布名单由本拍运动结果分类。已发布名单只在 P7 替换；失败不丢弃上一份已发布名单。不是已提交正本，不进快照。合同见 `traffic-runtime-near-gate-frontier.md`                              |
| `waiting_claims`, `waiting_plans`, `waiting_plan_by_vehicle`                                                            | Workspace                                | Waiting 预选、组合 claim 与车辆定位；本地可行不等于完整 grant                                                                                                                                                                      |
| `waiting_staged_decisions`, `staged_transition_events`                                                                  | Workspace                                | 输出暂存；实际 crossing 和最终 traversal 明确后才形成完整批次                                                                                                                                                                      |
| `waiting_next_counters`, `waiting_staged_occupancy`, `waiting_staged_storage_mm`, `waiting_dependencies`                | Workspace                                | 本拍计数、存储与候选依赖图事务；失败撤销暂存，不修改已提交 admission sequence                                                                                                                                                      |
| `conflict_candidates`, `conflict_schedule`, `conflict_candidate_cells`, `conflict_candidate_downstream`                 | Workspace                                | 候选、顺序和候选资源输入                                                                                                                                                                                                           |
| `conflict_cell_work`, `conflict_downstream_work`, `conflict_grants`, `conflict_motion_by_vehicle`                       | Workspace                                | 组合 reducer 工作集、grant 与 motion 定位                                                                                                                                                                                          |
| `conflict_next_eligibility`, `conflict_passage_transitions`, `conflict_changed_owners`, `conflict_staged_decisions`     | Workspace                                | 拍后资格、实际资源转移、日志 owner 变化集与决策暂存                                                                                                                                                                                |
| `installation`, `migration_journal`, `migration_epoch`                                                                  | Admin                                    | 安装记录保留固定步长、配置集标识和受检配置集引用，冷恢复创建新实例。日志内容随成功提交推进，开启轮次只在开启日志时变化                                                                                                             |

原任务描述中的 `waiting_staged_events` 对应的现行统一字段是
`staged_transition_events`；不恢复独立 Waiting 事件缓冲或兼容别名。

资源行经横移插删和等待补行后固定顺序。收尾按完整句柄核实正式更新序号，
与更新下标一同交付。只有成功收尾的同一批行可供非入口门决定和转移事件读取。
运动缓存可因横移授权清空，两处输出都无需再找序号。按尝试复用行表容量，
回滚、冷恢复或修订切换均不得沿用旧序号。

### 2.2 Conflict 和其他嵌套聚合

资源规则仍只有一个规范归约裁决方；拆分状态不制造多个独立 arbiter。后续实现应让
Conflict 的规则函数显式借用下列不同部分，而不是取得含全部部分的 `&mut` 聚合：

| 现行内部内容                                                                                                                                                  | 逻辑归属与处理                                                                                                        |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `committed_cells`, `committed_downstream`，owner 的 `reservation`、已提交 cell/downstream 范围，cell 的 committed owner、occupant、clear/lag history          | Committed Conflict authority；实际资源集合只保留一个可变 owner                                                        |
| `addresses`、`owner_lookup` 的 committed 查询部分、committed owner 范围的定位和统计、committed downstream 查询索引                                            | Derived；地址由 Binding 派生，其他部分按已提交 authority 重建；内部存储顺序不进入业务总序                             |
| `staged_cells`, `staged_downstream`, `staged_grants`, `scratch_cell_indices`，cell 的 `frontier`/staged owner，owner 的 staged serial/count/start/grant index | Workspace；只能描述当前候选和已成功暂存的较早 bundle                                                                  |
| `owner_lookup` 与 `downstream_index` 的 staged 查询部分                                                                                                       | Workspace；若物理索引融合 committed 与 staged，必须分别借用只读基线和暂存 overlay，不能在失败后留下 staged 查询可见性 |
| `pending_commit` 与 crossing 的延迟整理                                                                                                                       | P7 的已验证执行记录；提交前不能把 pending crossing 当成 committed reservation；提交返回时不得遗留待完成的资源裁决权   |
| `next_serial`, `reservation_serial` 及其配对                                                                                                                  | 私有 capability 防陈旧 bookkeeping；保留现行生成、存活配对和耗尽语义，不参与赢家、事件或摘要排序，不加入快照          |
| `conflict_capacity`, `vehicle_capacity`                                                                                                                       | Binding 的容量约束及派生分配尺寸；不新增可独立漂移的配置来源                                                          |

具体嵌套字段也必须有明确归属：

- Conflict 的规范 `addresses` 按 zone/stream/local 顺序对应本世界 cell 存储；冷安装
  从当前修订的密集 stream 与连续局部 passage 建立 `cell_lookup`。它用一条 `u32`
  stream 偏移表和一条 `u32` cell 槽位置换直接定位，不改变规范地址或 cell 顺序。
  查询先检查 local 下标位于本流范围，再核验完整地址（包括 zone），不能越入相邻流。
  两条 backing 属于 Derived，非空修订按 `4 × (streamCount + 1 + passageCount)`
  字节计账；空修订不保留 backing。共享静态路网已经要求每流 passage 非空、全部 passage
  可由 `u32` range 表达，安装仍以 checked 计数和可失败分配构造索引；它不依据查询
  中的最大键扩张，也不改变世界的语义容量。普通恢复和跨修订候选为目标修订重新安装
  此索引；同修订同步换根在认证修订相同、校验路线出现记录等价后，依照实体集合与
  规范排序不变的约束保留现有索引，不额外重建。索引不持久化；不得跨修订或在未经
  上述等价认证时直接复用旧槽位，不在每辆车或每条路线复制表，也不新增 passage 身份。
- `cells` 中的 `zone_committed_owner`、`reservation`、`occupant`、`cleared` 和 `lag`
  属于 committed 资源表示；`zone_staged_owner` 与 `frontier` 属于 Workspace。
  `reservation_serial` 是已提交 reservation 的私有配对信息，不可作为新的正本副本。
- `owner_authorities` 按是否已有 committed reservation 区分已提交 owner 与暂存 owner。
  `owner` 和 `reservation` 的逻辑关系只有一份；`committed_cell_count`、
  `committed_downstream_claim_count`、`committed_cell_start`、
  `committed_downstream_start`、`uncleared_cell_count` 是其可重建定位/统计，随该
  owner 的提交一致更新；`staged_serial`、`staged_cell_count`、
  `staged_downstream_claim_count`、`staged_cell_start`、`staged_downstream_start`、
  `staged_grant_index` 属于 Workspace。
- `owner_lookup` 的 committed 查询部分属于 Derived，staged 查询覆盖层属于 Workspace。
  P4 只新增暂存映射；grant 校验和 crossing 提交定位 owner 时显式读取包含暂存映射的
  查询视图，不得把它暴露为 committed 查询。P7 随 reservation 的提交/释放更新
  committed 映射，并清除本拍暂存映射；失败清理撤销本拍暂存映射，保持 committed
  查询对应原基线。物理融合时分别约束只读基线与覆盖层的借用和清理；owner 行移动
  须修正对应定位，不要求复制整表或采用两张物理表。
- 腾让义务（联合设计 §6.11，#1898）在授权时产生，属于 Committed Conflict authority，
  与受益者的 reservation 由同一写者提交、释放。P4 产生的义务先属于 Workspace，本拍稍后的换道判断读取包含
  暂存义务的视图；没有过门的授权，义务随暂存一起丢弃。
- `downstream_index_dirty` 跟随它标记的索引部分；不能用一次 staged index rebuild
  冒充 committed 查询已更新。`next_serial` 由工作区的私有 capability bookkeeping
  持有，保留跨调用的现行生成规则；`pending_commit` 只在 P7 消费。

`ConflictCellAuthority` 和 `ConflictOwnerAuthority` 按这些职责拆解，不能只拆外层
字段。持久 reservation 的逻辑身份仍是现行 stable occurrence/owner 含义；私有 serial
不是新的交通身份。bookkeeping 可以保留复用寿命，但不得借机重置原有耗尽条件，
也不要求失败后恢复全部暂存内存的逐字节内容。

Waiting 的 `head`/`tail`、link 和 member rows 虽然可重建，也不能在错误检查前静默
修复本来应拒绝的不一致输入。P1/P2 保留既有校验位置与首错；成功提交后提供当前状态
的完整只读查询。Parking 的现行三部分聚合保留一个 writer，不因引入五分区增加
车辆槽位中的第二份可变 parking binding。

## 3. P0～P8 阶段与读写集

记 `B` 为 Binding、`C(T)` 为拍初 Committed、`D(T)` 为由该基线建立的索引、`W` 为
Workspace、`A` 为 Admin。对外命令不能插入一次 step；世界的独占借用一直保持到返回。

| 阶段                  | 读取                                                | 允许写入及产出                                                                                                           | 失败边界                                                                           |
| --------------------- | --------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------- |
| P0 输入和不变量预检   | 输入、B、C(T)                                       | W 中的下一 tick/time/观测序号等标量                                                                                      | 沿用 delta mismatch、Conflict invariant、tick/time、观测序号的现有先后；失败零提交 |
| P1 拍初视图与基础索引 | B、C(T)                                             | 分段收集占用、填充互斥桶组，协调器发布 occupancy/leader 查询并创建 `StepReadView`                                        | 必需桶组含零记录组，未交付不发布                                                   |
| P2 局部意图           | B、C(T)、D(T)                                       | `LocalIntentBatch` 中的有限 horizon、Waiting 求值前沿与局部运动预览                                                      | 预览错误在计划错误之前，预览没有提交权                                             |
| P3 资源请求           | 同上及局部意图                                      | 分段等待计划、前沿目标收集与复用计算、候选字段，协调器归约前沿和组装请求                                                 | 本地预选先于 Conflict 请求，拒绝候选与 step 错误分开                               |
| P4 确定性联合裁决     | C(T) 的资源基线、D(T)、请求及较早成功 staged 的资源 | `ResolutionBatch`：all-or-nothing bundles、grant/no-grant 和资源 stop；只写 W                                            | 正常 no-grant 不失败 step；结构/数值/分配等错误丢弃本拍全部结果                    |
| P5 最终运动与转移     | C(T)、D(T)、裁决及拍初信号                          | 运动接纳与按需填充、资源行规划、非入口决定和转移事件生成，协调器形成最终更新、停车到达、转移、信号、资格、决策与日志输入 | 独占输出完整交付后才消费，所有可恢复失败均在提交前                                 |
| P6 完整计划校验       | B、C(T)、W，A 的只读日志需求                        | 消费暂存视图形成 `CommitPlan`，完成提交所需验证和容量证明                                                                | 保留原有首错；不得延迟预留到 P7/P8，也不强制重复扫描整个世界                       |
| P7 单次原子提交       | 绑定同一基线的计划                                  | C(T+Δ)、必要 D 更新/失效、A 的本次日志效果及输出缓冲交换                                                                 | 仅执行已预留、已验证的操作，无可恢复错误出口；见 §5                                |
| P8 只读结果交付       | C(T+Δ) 与已提交发布结果                             | 返回已有 `StepOutcome` / 借用批次的访问能力，回收已消费的暂存                                                            | 无新的领域计算、分配失败、回调或第二次提交                                         |

P0 的 Conflict 不变量与 Waiting 成员行完整校验移到入口：runtime 记下最近一次已知
有效的（世界世代, 观测序号）。其后已提交状态只经由本 runtime 的步进提交与单车命令
（生成、替换、删除、停车、离开停车）改变时，下一拍只核对上一拍写过 Conflict 资格的
车位与这些命令改过的车位；安装、恢复、切换及其他管理路径改变世代或序号后的第一拍
照常完整校验。校验失败仍按原错误先后零提交。绕过入口直接改写已提交或派生状态不属
于受支持路径，不保证在下一拍被检出。

索引可在首个消费者之前延迟建立；例如 approach frontier 依赖当前 Conflict 求值，
不因名字叫 Derived 就必须提前到 P1。阶段归属不授予移动检查的权限。现有函数往往
跨多个逻辑阶段；重构可先分离借用，再逐步提取函数，不需要改动合法输入的执行顺序。

已提交下游预约的区间索引在 P2 首批制动前视之前按需准备，P5 复用同一份索引。P3
丢弃暂存授予只清空暂存索引；已提交区间增删后才需要重新准备已提交索引。

### 3.1 联合裁决与转移依赖

```text
拍初 committed state + occupancy
  -> Waiting 局部预览/预选与请求
  -> approach frontier + Gate candidate
  -> 规范顺序的组合资源取得
  -> 最终 motion（所有 hard constraints 只收紧）
  -> Waiting leave/enter 及 admission sequence 暂存
  -> 下一时刻信号 + Conflict crossing/clear/release 暂存
  -> 唯一 traversal 推导 + 下一资格规范化
  -> 完整决策/事件/日志效果校验
  -> 原子提交
```

依赖图中的顺序是语义约束，不要求每个箭头都分配一份记录。特别保留：

1. P2 的预览只确定候选和有限 horizon；P5 从 C(T) 计算正式运动，不能在预览位置上
   再推进一次，也不能用前一辆车未提交位移作为后一辆车的前车正本。同拍从 C(T)
   计算的完整运动预览可按下述约束证明复用，不省略停车状态校验和资源裁决。
2. P2 全部预览成功后，P3 才消费初始等待计划并按业务键排序。可在同一遍计算
   预览和计划，计划失败不得截断其后的预览。晚车预览错误仍先于早车计划错误。
   计划只在本次尝试有效。冻结输入的生产者保序生成命中项，保证位置、更新序号与
   完整句柄一致。各段独占预留计划表中的连续区间，按序压紧实际命中的前缀，再
   处理该段错误。零命中也要交付。段内无需申请空间或续算。每拍只消费本次有效切片。
   停止屏障的冲突错误保留原归因。详见[单世界并行设计 §4.1.2][waiting-plan-segments]。
   Waiting 本地可行只产生预选。
   P4 以 C(T) 加较早成功 staged bundle 仲裁全部 Waiting、Conflict、downstream
   资源。未完整取得资源就不能发布 `Granted`。
3. 本拍释放不返还 Waiting capacity 给后续候选；Waiting cycle 预防和依赖图事务
   沿用联合合同。资源 slot、HashMap 遍历或执行完成顺序均不能选赢家。
4. grant 只解除其精确 Gate，不能覆盖 leader、safe speed、RouteEnd、ParkingStop
   或后续未授权 Gate。没有实际 crossing，整份 bundle 到期，不能建立 membership
   或 reservation。正式输出不能从无完整约束的预览推断 crossing。
5. Waiting 和 Conflict 先暂存真实资源变化，再唯一推导 traversal 与事件。拍初有
   reservation 的车辆可在同拍车尾净空后完成路线；同拍 enter/leave 仍消耗正确的
   admission sequence，同拍 acquire/release 即使终态为空也保留两种事件。
6. P2～P5 的运动与法规判定使用 `signal_aspects(T)`；下一信号在复用缓冲中每拍
   计算一次，拍后资格按 C(T+Δ) 的候选状态及 `signal_aspects(T+Δ)` 规范化。
   最新决策保存本拍历史判断，不按拍末信号重写；成功返回时快照已经合法。

同拍缓存保留 P2 已计算的前视窗，以及 Waiting/Conflict 求值已经完整计算的结果、
当时的 Waiting 约束和共同运动内核产生的位移证明。P4/P5 以活动车辆序号定位，
核对完整车辆句柄后才可读取。前视窗的速度、配置与步长均来自同一 C(T)，可直接
复用；未缓存时仍在原求值位置计算。Waiting 约束相同时可复用预览；从无约束新增
Waiting 约束时，必须通过下述位移证明。移除或替换既有 Waiting 约束必须完整重算。
新增 Conflict 约束为空或与已有 Waiting 约束完全相同时可以复用。原 `hard_room`
为零时，新增停止约束仍走相同的零位移提前返回，也可以复用；不能仅从整数位置
相同推断这个条件。
其余车辆保留内核已算出的最终 SI 位移与归约速度，以及加入输入 carry、按微米舍入后、尚未
截到整数硬边界的 `u64` 毫米提案。有限屏障的整数毫米须严格大于该提案，且按现有
SI 转换后的值不小于缓存的 SI 位移，才能证明新约束不改变 SI clamp、整数
exhausted、余量与位移。#1272 起停止目标参与速度归约（integer-geometry §5），
旧前提「停止距离不参与下一速度求解」废止：完整预览仅当新停止目标不在制动
前视窗内，或可证明不改变速度归约、制动分支、位移、量化、耗尽结果与归因时
才可复用——「本拍位移够不到、但处于制动前视窗内」的目标不再被位移比较
忽略，速度侧须同样证明（新目标的最严速度上界不低于已归约速度，且不改变
停稳分支选择）。#196 起，速度侧证明还须覆盖停车可行性保持（integer-geometry
§5.1）：新停止目标不得触发差带余数清除，也不得改变保持档位、提交判据结论或候选
选择；不能证明时完整重算。预览按拍初余数计算时，P5 交付前须核对其有效余数与
完整求值一致。raw IIDM 提案可继续复用。`BeyondFinite` 不缩短本拍
有限位移。缓存结果还不能已经越过该屏障 hop。SI 比较覆盖大距离的浮点舍入，
整数提案保持 `u64`，不因缩窄或饱和而错误证明有限屏障可忽略。
任何条件不满足均调用原完整运动内核，未改变运动公式或引入新的运动容差。

P2 还可在缓存容量覆盖的 Active 前缀内计算并携带 P3 保守 Gate 可达性结果。
它与 P3 缺失时的回退共享同一原语，读取同一 C(T)，不提前制造失败；跨边零点
回看、未知运动域与不可证明距离均维持原义。P3 在完整 Active 紧凑位上同时核对
完整句柄、代次及逻辑更新位置后才消费该结果，不能使用候选紧凑位或旧拍条目。
缓存没有结果或身份不符时原位重算；reservation 过滤和资源生命周期保持不变。
路线在 P2/P3 间不可改写，公开路线修改只能进入下一次 C(T)。该布尔结果不授权
P4/P5 接受运动预览，预览仍遵守上述完整约束证明。

P2 在原 state/route/profile/horizon 检查及距离过滤之后，可用现有 `Some(false)`
结果排除没有 Waiting membership 的本拍入口运动预览；保留 horizon 与可达性，
不额外维护名单或重新做筛选查询。没有结果、不可证明、缓存前缀之外及已有
membership 均保持完整预览。省略的运动仍由 P5 在 C(T) 与最终裁决上完整求值，
不省略资源持有/释放或停车校验，也不把布尔结果当成运动复用证明。
完整运动内核的错误可随省略预览后移到 P5；P2 既有必需读取/前视窗错误保持原位，
规范消费首错按新阶段义务兑现。任何失败仍不得提交部分世界或跨尝试复用条目。

该缓存容量在 P2 按本拍 Active 数量尝试预留，扩容失败只缓存已有容量可容纳的
活动顺序前缀，其余车辆照常计算，不新增领域错误。容量退化可能恢复 P2 完整
运动预览，错误位置按上述阶段义务确定，不承诺不同缓存覆盖下的旧首错轨迹。
逻辑条目在本拍消费后、
失败清理以及每次公开 step 入口和下一次候选准备时清空；恢复/迁移新世界从空
缓存构造。保留容量归 `TickWorkspace`，不进入快照或
摘要；资源授予、完整计划校验、实际 crossing 与输出发布仍走共同流程。

### 3.1.1 停止查询的两类判据（#1272）

活动车辆仍每拍计算运动。停止查询分两类判据：

- **停止目标的速度归约**使用制动前视窗（`vehicle-following.md` §10.3；
  距离比较前向上取整到整数毫米）。已确定必须停止的目标——denied 信号/
  策略门（黄灯困境区许可的除外）、已知持续阻塞（Waiting/Conflict 资源被
  占用或持有、满载，且是对本车、精确 route occurrence 的真实不可用；本车
  已有 ownership 或 membership 不计；本车可按 `waiting-zone-conflict-right-of-way.md`
  §6.11 跟入的同链持有不计，跟入截断计入；门后空间不满足同节的空间条件或限时驶离条件时计入，不论
  冲突区是否空闲（#1874））、横移保护、停车入口、有限路终——在窗内即参与归约，与本拍位移无关。尚未申请且无
  已知阻塞的入口不因「没有 grant」自行制造停止目标；前视停止目标随其源事实失效（资源释放、授权
  变化后不得作为承诺保留）。[清空与排队][timed-clearance]涉及的门在
  P2、P4、P5 使用同一单车间距与叠放判定。正式申请和运动还须计入当拍已获准的声明。
- **位置截断类裁剪**仍用本拍位移上界：`hard_room` 的许可读取、够不着即
  不影响本拍位移的屏障跳过。

P2 共享拍初可知的停止目标、基础输入与 raw proposal；P4 确定的动态停止
（授权拒绝等）在 P5 最终运动阶段合并并重新归约，P2 结果不代表最终停止上界。
Waiting/Conflict 候选的到达判定用**申请预览**：仅排除本次待申请资源自身
产生的停止目标造成的循环依赖，其他纵向与法规约束在预览中仍有效；P3 请求
资格与范围不因前视扩大。

跟车前视窗不使用这两条判据：远处前车仍可能改变本拍加速度。

上界取拍初速度、profile 最大加速度和本拍固定步长：

```text
reach_mm = speed_mm_s × Δt + 500 × max_accel × Δt² + 50
```

`500` 是 `0.5 × 1_000`，把米制加速度项换成毫米。末尾 50 mm 覆盖积分误差、微米舍入和 `carry_um`（`0..=999`），车辆仍停在屏障前。比较使用浮点上界对整数毫米的严格大于；等于上界时仍查询。

已证明范围是速度 `0..=100_000` mm/s、最大加速度 `0.5..=50` m/s²、步长 4–1_000 ms。上界非有限或超出该范围时，本拍做完整查询。

路线编译在 `conflicts` 与 `waiting` 完成之后，为每个路线 occurrence 保存最近冲突准入和最近等待入口。距离从该 occurrence 起点量到准入门或等待入口的后继 occurrence 起点，不加车长，也不使用 passage 入口或车尾净空。`None` 表示后面没有该类屏障。有限距离和 `BeyondFinite` 分开表示。`BeyondFinite` 只提供 `u32::MAX - progress` 这个保守下界，用来回答“是否肯定够不着”；它不是停止距离，也不能充当“没有屏障”的哨兵。索引缺行同样不是“没有屏障”，本拍改做完整查询。循环路线里重复出现的边各有一行。这列只活在编译路线的内存热表里，不进入快照、公开 API 或 Adapter。

`progress_mm` 和 `carry_um` 同时为 0 时，冲突查询保持原路径，包括它里面的等待入口搜索。这个条件处理的是正好站在 occurrence 边界上的车，不是所有速度为 0 的车。

三类查询独立：

- 冲突准入远于上界时，跳过冲突出现记录搜索；等待入口仍按自己的距离决定。
- 等待入口远于上界时，跳过 `compiled.waiting` 里的未授权入口搜索。这不跳过 `waiting_stop_for`：本拍 Waiting 计划的校验和停止约束仍执行。
- 信号沿 `next_controlled` 推进。解释一扇门之前，先看从当前进度到该门的距离。#1272 起信号停止目标在制动前视窗内形成（距离比较前毫米外取整）；窗口外的门不参与本拍速度归约，也不解释更远的门。近处绿灯、远处红灯时，只解释窗口内的门。`hard_room` 的位置截断与许可读取仍按本拍上界。
- `hard_room` 仅在当前边剩余长度远于上界时，不再为这一次包络调用 `hop_permitted`。`apply_travel_mm` 真正跨 hop 时的 `hop_permitted` 保留。

最近几何门已经获准，不能据此跳过后面的未授权门。只要最近几何位置仍在上界内，就继续原来的授权搜索；下一扇未授权门在上界内时仍然停车。两类都远于上界时，可以不读取本拍 grant、已有 reservation 和 Waiting membership。

上界读取失败不得抢在 Parking、Waiting 计划或 Conflict 不变量错误之前制造新的 `NonFiniteMotion`。MotionPreview 的复用证明保持原条件：P2 里某次“够不着”不能让 P5 无条件接受缓存。P2 与 P5 的运动内核使用同一个上界计算来裁剪信号门和 `hard_room` 许可读取。冲突准入与等待入口的裁剪在 P5 的生产查询里完成。

判断只使用本拍初始状态。本拍够不着，不记录到下一拍。不改 frontier 名单、跟车公式、红灯到达下界、公开 API、数据格式或 Adapter。产品不保留研究开关。

### 3.2 现行函数到逻辑阶段

| 现行接缝                                                                                                                 | 逻辑职责                                                |
| ------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------- |
| `step_vehicles` 的输入/时钟检查、`rebuild_occupancy_index`                                                               | P0～P1                                                  |
| `prepare_waiting_step`                                                                                                   | P2 预览及 P3 Waiting 本地预选；其工作区不能越权提交     |
| `prepare_conflict_step`、candidate 构造与 acquire                                                                        | P3～P4，包含较早 staged bundle 的规范读取               |
| `stage_vehicle_transitions` 中的 active vehicle 遍历                                                                     | P5 正式 motion 和停车到达观察；没有停车生命周期隐式提交 |
| `finalize_waiting_step`、下一信号计算、`finalize_conflict_step`、`finalize_waiting_outputs`                              | P5 转移和输出形成，交织 P6 已有校验；保留首错先后       |
| `commit_conflict_transitions`、Waiting removals、车辆/日志写回、Waiting additions、`commit_conflict_step`、时钟/信号交换 | 同一个 P7 内部提交段，允许按既有依赖有序写多个数组      |
| `StepOutcome` 返回及既有 latest batch 查询                                                                               | P8                                                      |

## 4. 窄视图和计划寿命

以下是职责示意，不是新增公开签名，也不要求把 Rust borrowing 实现冻结成唯一布局：

```rust,ignore
fn build_local_intents(
    read: &StepReadView<'_>,
    output: &mut LocalIntentBatch,
) -> Result<(), StepError>;

fn resolve_resources(
    read: &StepReadView<'_>,
    intents: &LocalIntentBatch,
    output: &mut ResolutionBatch,
) -> Result<(), StepError>;

fn prepare_commit<'w>(
    read: &StepReadView<'_>,
    workspace: &'w mut TickWorkspace,
) -> Result<CommitPlan<'w>, StepError>;
```

`StepReadView` 只借用 B、C(T) 中当前阶段需要的部分及 D(T) 的只读查询；局部函数
再缩窄为车辆、路线、signal、Waiting 或 Conflict 的视图。它不能包含 `&TrafficWorld`
作为绕过边界的后门，也不提供内部可变的 committed resource accessor。需要读取
earlier-staged claims 时显式增加 W 的资源视图，不把它伪装成拍初已提交状态。

当前 `StepWorkspace` 通过只实现 `Deref` 的 `StepCommitted` / `StepDerived`
借用守卫读取基线。唯一的受限准备操作产生 `ConflictResolution`，只提供 frontier、
组合取得和丢弃暂存的方法，不提供 reservation 提交或释放方法。Conflict 的原有
预留顺序同时准备 committed 容器容量及默认空 cell，因此允许这一不改变业务裁决的
存储准备；这不授予阶段任意 `&mut CommittedWorldState`，也不把可失败预留移入 P7。
`StepReadView` 的 Conflict 查询省略 W；组合裁决的查询显式包含 W overlay。

冲突接近前沿准备可以同时借用经过完整路线句柄检查的 `&CompiledRoute` 和
`ConflictResolution`：只读路线来自登记表，后者只借用 Conflict 相关的受限存储。
二者不授予路线或其他已提交业务状态的写权限。Gate 求值与无资源 Gate 定稿也只借用
路线登记表，在同一循环内复用已验证引用；检查仍在原有逻辑位置发生，不跨 step 保留
引用或新增缓存，领域规则、候选顺序及首错不变。

Waiting 的 occupancy/历史计数留在 C，队列首尾、link 和 member rows 位于 D；
Occupancy 完成的查询索引位于 D，桶计数及构建游标位于 W。切换与恢复同步维护两者，
保留原有不一致输入检查位置。

局部意图批次（`LocalIntentBatch`）、裁决批次（`ResolutionBatch`）与确定性提交计划
（`CommitPlan`）可以是复用数组的私有分段借用、索引范围或类型化 wrapper。逻辑阶段
允许融合：无须全世界快照、每车堆对象、复制 request 或建立通用任务图。不能让多个
可变视图别名同一份 authority；也不能只把全部 `&mut TrafficWorld` 改名成另一大视图。

`CommitPlan` 只在本次 step 的独占借用中创建和消费，绑定同一世界、世代、修订、
拍初 tick/time 和观测序号。Rust 生命周期与私有构造保证它不能被宿主持有、复制、
重复提交，不能在生命周期命令、restore 或 cutover 之后复用；不为这种内部借用
再新增公共 token、全世界哈希或持久化身份。若实现使用不带借用的私有计划，也必须
在同一未释放的 step 借用中消费，不能新增跨 step 缓存入口。

协调函数在逻辑上按阶段分借用字段。进入 P7 前结束只读阶段借用，再将所需的
committed stores、resources、published batches、derived maintenance 和 journal sink
交给唯一私有提交函数。Waiting、Conflict、Parking 计算函数都不能取得整个世界的
可变引用；公开 facade 可以保留 `step(&mut self, ...)`。

## 5. 完整 CommitPlan 与提交

### 5.1 完整性的含义

完整表示每个成功提交效果都有已验证输入和明确 writer，不表示复制整个世界。

| 计划覆盖项                        | 提交前必须证明                                                                                                             |
| --------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| 车辆 next states 与最终 traversal | 原 handle/slot/route 有效，motion 有限且符合 hard constraints，Completed 不遗留资源裁决权                                  |
| Waiting 变化                      | 实际 leave/enter、membership、物理队列顺序、计数与 admission sequence 一致；同拍空终态仍保留应消耗计数                     |
| Conflict 变化                     | 精确 grant 的 crossing、passage enter/clear、reservation/downstream owner 与腾让义务的 acquire/release 和 lag history 闭合 |
| 拍后资格与信号                    | 共用完整资格谓词；运动依据拍初信号，资格依据拍末信号，信号缓冲与下一时钟配对                                               |
| 观察与输出                        | Waiting/Conflict latest decisions、统一 transition events 和停车到达 observations 已形成且容量已足够；事件顺序来自真实转移 |
| 时间和序号                        | 下一 tick/time/observation sequence 已 checked；其他游标按 §5.3 保持原值                                                   |
| 派生维护                          | active order、Waiting member 查询和 owner 查询能在返回前更新或按合同失效；不能把重建失败留到已提交之后                     |
| 迁移日志效果                      | 捕获相同成功转移及规范化资格所需的旧值/新值；需要的稀疏 owner 变化集已预留；有界日志溢出按 §5.3 处理                       |

验证可以嵌入现有转移遍历，在 P6 形成完整证明。P5 已核实拍初活动上下文与
有效位一致、接纳行一一对应，且横移与控制更新保持行绑定及有效位时，直接沿用
该结果。其他生产者须补足验证。无需重做 `capture_snapshot`、全量恢复校验、
全世界 digest 或二次资源仲裁。后续确需新增全量扫描时，须单独说明原因和成本。

零输出只省去已证明无结果的生成和追加。首错与共享容量按 §6 判定，序号核对归
资源收尾。已有有效长度时直接使用，串行流式生成不为确认零条另做计数遍历。

- 未产生转移事件也要完成该批必需的行检查、游标衔接和交付。成功提交以空批次
  替换上一拍事件，失败仍保留上一成功批次。
- 非入口门决定为零时保留入口决定，完成规范排序及后续转移事件暂存。不得据此
  提前结束输出收尾。

### 5.2 P7 与 P8

P7 内允许按现行依赖先提交 Conflict 转移、移除 Waiting 旧 membership，再写车辆与
日志、增加 Waiting 新 membership、更新资格/索引/批次以及时钟和信号。这里的
“单次原子提交”是一次对外不可分割且无可恢复错误的逻辑提交，不是一次 CPU 原子写，
也不要求换掉整份 world。

提交前必须完成所有实际容量计数、checked 算术、可能失败的预留、资源引用验证与
输出准备。P7 不返回新的 `StepError`，不调用用户 callback，不做 I/O 或需要回滚的
控制面操作。内部 `expect`/断言只表达已经验证的实现不变量，不构成把可恢复失败
推迟到提交的许可，也不新增 panic 后仍可继续使用半提交世界的保证。

已兑现的腾让义务在 P7 写回车辆位置以后结束（#1898）。这一步只比较拍末位置与保存的所需位置，
不分配内存，也没有错误出口。

新的 latest decisions/events、时钟与信号在 P7 作为一个结果切换。P8 只交付该结果，
不能再排序、分配、校验、重新计算事件或推进游标。P5 按规范顺序收集停车到达，
普通收集通过后才处理横移，必要时按最终运动重建。两次收集各自首条内联，
其余记录的真实增长与失败均在 P5 处理完毕，
见[停车系统 §6][parking-system]。P8 将已备妥的序列随 `StepOutcome` 移交给宿主。
宿主另行请求的 full/delta observation export 仍由原有 session 管理，不自动每拍导出。

### 5.3 游标和管理数据

- 普通 successful step 增加 `tick_index`、`time_ms` 和
  `observation_state_sequence`；`command_cursor`、`event_cursor`、world generation
  和 migration epoch 不因一次 tick 统一加一。`event_cursor` 仍只计切换事件批次，
  transition event batch 继续按 tick 标记。生命周期命令和观测导出各守原有合同。
- `migration_journal` 开启后，每次成功 step 都记录已提交变化，零车辆变化仍有
  TICK 时钟帧。日志编码可在 P7 按预验证输入流式写入；不强制再保存一份全量 delta。
- 迁移日志未开启时，可以省略日志专用的状态比较、路线定位和 delta 物化；车辆
  状态写回、资源提交及 tick/time 推进不依赖日志是否开启，不得一并跳过。
- 固定容量日志溢出保持粘性标记，使切换候选失败关闭，旧世界继续成功步进。
  “日志参与提交”不等于日志容量不足就回滚交通世界。日志结束前不允许候选消费半帧；
  原有 step 之间的 catch-up 调用边界保持。
- step 失败不追加日志、不改变事务配对世代或发布切换事件。snapshot/cutover 的
  prepare、catch-up、commit/retire 不成为本协议中的并行 phase，也不复用 tick plan
  代替它们各自的迁移计划。

## 6. 失败、首错和重试

P0～P6 任一 `StepError` 都保留拍初车辆/路线/资源裁决权、时钟、游标、绑定、迁移日志
和上一成功发布批次。本拍的 claim、grant、依赖图暂存、转移和下一状态失效。
清理必须没有可恢复错误，并恢复各工作区的可复用条件；可以留下容量、无裁决权的
暂存字节或标为待重建的索引，不用世界副本、snapshot 或通用 undo log 回滚正本。

分配失败后的重试可复用已增长容量，不承诺 allocator 再现同一个失败点；清除一次性
故障后，重试结果必须等于从原提交状态重新执行该输入的无故障结果。取消/故障不能
留下可被下一拍复用的 grant，也不能依赖下一次 step 才修复公开状态。

完整 step 在进入可授权的准备阶段前保存 Conflict 私有序号基线；失败时先撤销本次
暂存并销毁全部 grant，再恢复基线，避免失败 attempt 消耗临界序号额度。成功提交
保留序号推进。普通资源 discard / expire 不承担序号回退，因为它们也用于正常提交
和恢复；序号恢复仅属于已回收全部本次凭证的 step 失败出口。

fresh replay 比较相同命令流产生的成功结果；经 snapshot 恢复的对照应先按既有规则
映射逻辑身份，再比较后续结果。latest batches 原本不入档，不能要求 restore 凭空
恢复历史批次；失败原子性检查则必须比较失败前后仍在同一世界中的已发布批次。

正常法规拒绝、容量/存储不足、Waiting cycle、gap 不足、优先级落选及未 crossing
的 grant 保留为 normal outcome，不改成 `StepError`。联合合同定义资源拒绝归因的
总序；它与使整个 step 失败的首错顺序不是同一排序。

首错按串行路径上实际发生的检查和稳定车辆、路线、实体键确定。不得把所有不变量
检查前移到 P0，或按阶段编号、错误枚举、任务完成顺序重排。

- 前沿目标将近门名单和本拍增量合为一批。遍历与交付错误先于共享容量错误。
  串行允许提前增长。提前申请被拒时停写，继续计数和检查。整批通过后按去重前
  总数减去当前长度精确尝试。失败只清逻辑长度。填满后才排序去重，复用计算
  结果按选择顺序插入。
- 普通停车到达的实际增长先于较晚车辆的运动错误。已有横移的证明检查先于到达
  重建的增长。后一次收集不能撤销前一次收集已经触发的失败。
- 资源行收尾先完成通行转移与启用日志所需的共享预留。逐车核对并填入正式更新
  序号，核对失败在对应行报告冲突不变量。收尾新增的无资源门决定为一批。
  串行随生成追加，并行按已有段长度合并准备。摊还增长可能超额而被拒时，
  按实际追加数精确尝试。合并失败不逐车申请。该批决定表的容量错误晚于所有
  资源行的交付、序号、门决定生成、转移、等待及控制检查，早于清空期限检查。
  已写入的资格、转移与控制不得因补写决定而重放。
- 在入口决定之后直接追加非入口决定，不建串行锚点表。段表或段内空间不足时，
  保留入口决定，只重算非入口批次。交付缺失先在原段入口报等待不变量。成功后
  统一排序，再生成转移事件。运动缓存的覆盖范围不触发这两处回退。
- 步进占用收集、前沿目标、资源行规划、非入口决定和转移事件整批回退时，只能在本次计算
  首次共享预留或写入前切换。收齐任务后可以检查交付状态选择路径。通常在最早
  失效的必需段入口报告交付错误，先执行更早的检查。前沿目标整批失效时，较早的
  遍历也只能报告同一冲突错误，不重扫前缀。资源行的段统计不可信时，从冻结输入
  重算全量预约需求，行前预留仍先于段入口检查。已写入的前缀只消费一次。
- 运动行接纳分别证明顺序、统计和需要填充的稀疏输出。没有资源行和特殊行要写时
  跳过填充。有效位随块复制，不另行分发。串行核验也保留此前的真实义务。
  桶组在布局后失效则禁止发布索引并在重试时完整重建。具体次序见
  [单世界并行设计 §4、§5][parallel-execution]。

逐车函数返回局部原因，阶段接口仍可返回 `StepError`。在规范消费处补齐更早的
检查，收齐已分发任务并核实本次尝试和车辆身份，随后在清理前生成公开错误。
清空期限按预约检查，`ClearanceDeadline(owner)` 必须保留该预约的完整所有者句柄。
已有横移的证明失败与新申请未启动分别处理，不能把正常拒绝提升为步进失败。

等待计划暂存归步进工作区所有，按实际容量计入保留内存。高峰后只复用存储，
不能保留第二份有效计划表。准备直接失败时也须逻辑失效全部段，允许一次失效
整个批次，避免重复扫过闲置容量。停车到达序列移交后由宿主持有，单独计入
同帧多拍的结果成本。两者都不改变已提交状态、摘要编码或恢复输入。

## 7. 后续实现的验收

验收观察逻辑结果，不要求 struct 内存或所有缓存字节一致。以下矩阵约束实现 PR，
不表示仅新增本设计文档就完成了运行时改造：

| 维度               | 必须比较的结果与代表场景                                                                                                                     |
| ------------------ | -------------------------------------------------------------------------------------------------------------------------------------------- |
| 普通成功路径       | 相同输入下的车辆状态、资源 ownership、tick/time/观测序号、信号、snapshot 和 deterministic digest；同一路线、跨边与 route end                 |
| 联合资源           | Waiting 满/可用、pure Waiting、Conflict grant/no-grant、cycle/间隙/下游拒绝、取得 grant 但 motion 未 crossing                                |
| 同拍转移           | enter+leave 的 counter、acquire+release 的两种事件、车尾净空后完成、后续未授权 Gate 的停止边界                                               |
| 信号边界           | 拍初决策与 motion 不被拍末信号重写；拍后资格可立即 snapshot/restore；失败保留已发布信号和批次                                                |
| 原子失败           | 现有分配故障点、grants 后和转移后故障、时间/计数耗尽及非法引用；对比所有 committed state、latest batches、日志和公开查询                     |
| 首错               | 代表性的双错误组合，覆盖输入/时钟、Waiting/Conflict 准备和转移校验的跨阶段先后；不要求构造所有错误的笛卡尔积                                 |
| 重试与回放         | 一次失败后重试 vs 同一拍初状态无故障执行；相同命令流的 fresh replay；snapshot/restore 后比较按现行映射归一化的逻辑身份                       |
| 管理事务           | 日志未开启/已开启/溢出、空变化 tick、Waiting/Conflict 变化的 catch-up；旧世界继续和候选失败的边界不变                                        |
| 生命周期与公开视图 | route/vehicle register、replace/despawn、park/unpark、restore/cutover、观测 session 失效；free list 与 live order 不因结构调整改变实例内结果 |
| 资源成本           | 现有 Waiting/Conflict 暖机后零分配场景继续通过；其他路径无新增稳态分配/重分配或 retained 全量副本；停车到达等既有输出分配不被冒称原已零分配  |

复用现有的 `tick::transaction_tests`、信号发布失败重试、日志溢出后继续 step、
Waiting/Conflict allocation evidence，以及正式 compiled-network 行为覆盖。只补
分区和借用改造实际新增的覆盖缺口；不建立镜像实现或只验证字段搬家的测试。
保留内存账本必须随嵌套字段迁移更新，不能因更换外层结构漏记 buffer 或重复计量。

#581 的固定对照提交为 `e011745e94986a17049c66e730d54ac9fccc59f9`。
`tick::phase_equivalence` 在相同 fixture 上比较每拍状态摘要、实例句柄/顺序、决策、
事件、信号、观测序号/世代/游标及迁移日志，并检查故障重试和恢复后的继续步进。
六组对照结果保存于 `tests/fixtures/phase-protocol-e011745e.txt`；期望值来自上述
提交，同一测试输入在两边执行，不能从待测实现生成期望值。

`state::tests::complete_retained_memory_covers_warm_partitions_and_armed_journal`
检查五分区的 owner-local 穷尽计账及唯一实例总账。共享静态路网和共享参与者配置集
分别列出，跨世界汇总时按各自的共享实例去重。世界绑定的类别序号和步长派生量仍按
世界计入。Conflict 分离 committed/staged 查询后，需要额外的暂存 owner lookup 和
downstream 索引容量，Waiting 首尾数组在安装/切换准备时独立分配。既有
`conflict_budget_evidence`、`waiting_budget_evidence` 继续验证暖机后的分配与重分配；
不新增领域遍历或 retained 全世界副本。

性能比较在相同构建配置和具名工作负载上进行，报告本次新增遍历、字节和分配；
已有耗时阈值及硬件角色沿用原合同。本文不预设新的百分比门槛，不以结构拆分宣称
一万/十万产品预算已经通过，也不把已知二次复杂度优化作为本设计的开工条件。

## 8. 实施和演进边界

- #581 承接状态分区、嵌套聚合与借用边界的实现，按本协议证明外部行为等价。
  如需将阶段提取拆成独立实现 Issue，应显式列出剩余验收，不能把字段包装完成
  当成整个协议实现完成。
- 仿真与管理的私有目录、format/wire 唯一入口和架构检查见
  [模块边界][traffic-runtime-module-boundary]；phase 不获得解析文件、切换根或其他
  管理权限，不拆 crate。
- #583 的[有限性能画像][runtime-profile-readme]把研究输入
  重绑定到正式 `TrafficWorld`；测试计时边界不另定义 P0～P8。#220 消费本协议，
  在其性能/工作负载输入就绪后设计 physical partition、halo、per-worker scratch、
  确定性合并与取消；本设计不是该并行设计的验收替代。
- 当前仅冻结道路机动车的内部边界。将来其他交通执行域可以使用不同局部状态和
  求解器；本次不创建通用 participant 基类或域调度框架。

阶段融合、缓存或存储布局可以随证据调整，已提交正本、完整组合资源、首错、输出
顺序与失败边界必须保持。1.0 前只保留一套当前合同；确需变更语义时直接修订对应
领域设计并单独验证，不增加旧/新协议选择开关。

[timed-clearance]: borrowed-turn-timed-clearance.md#grant
[issue-580]: https://github.com/illusion-tech/laneflow/issues/580
[issue-1925]: https://github.com/illusion-tech/laneflow/issues/1925
[pr-1946]: https://github.com/illusion-tech/laneflow/pull/1946
[adr-0003]: ../adr/0003-runtime-tick-and-determinism.md
[adr-0020]: ../adr/0020-compiler-owned-static-network-and-static-image.md
[adr-0021]: ../adr/0021-traffic-infrastructure-and-host-boundary.md
[adr-0025]: ../adr/0025-checked-canonical-network-and-shared-static-network.md
[shared-consumption]: traffic-runtime-shared-consumption.md
[traffic-runtime-waiting-zone]: traffic-runtime-waiting-zone.md
[waiting-zone]: waiting-zone-conflict-right-of-way.md
[right-of-way]: traffic-runtime-right-of-way-policy.md
[parking-system]: parking-system.md
[runtime-snapshot]: traffic-runtime-snapshot.md
[revision-cutover]: traffic-runtime-revision-cutover.md
[routing-integration]: traffic-observation-and-routing-integration.md
[traffic-runtime-module-boundary]: traffic-runtime-module-boundary.md
[execution-config]: traffic-runtime-execution-config.md
[parallel-execution]: traffic-runtime-parallel-execution.md
[waiting-plan-segments]: traffic-runtime-parallel-execution.md#waiting-plan-segments
[runtime-profile-readme]: https://github.com/illusion-tech/laneflow/blob/e267d4c9eead22d14f7111555a70c70637cd9f04/research/issue-583-runtime-profile/README.md
