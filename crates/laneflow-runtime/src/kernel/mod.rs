//! 仿真内核：运行状态、固定步进与交通规则；不消费制品或快照 wire。

/// 停车状态变化后的活动顺序增量维护与可选 live 定位缓存。
pub(crate) mod active_order;
/// 按角色命名的 32 字节值类型（摘要与不透明标识）的公共实现。
pub(crate) mod bytes32;
/// 受影响路口的清空窗口、超时观测和专项时间验证。
pub(crate) mod clearance;
pub(crate) mod config;
/// 冲突区裁决核心：冲突候选、间隙证明与组合资源的单写者语义原语。
pub(crate) mod conflict;
/// 固定步进内的 Conflict 编排：候选求值、组合仲裁与 tick 局部 grant。
pub(crate) mod conflict_tick;
/// 显式出发状态的速度上界。恢复和修订切换不使用。
pub(crate) mod departure;
pub(crate) mod design_vehicle;
/// 从同一条边分出、还没有让开的旁支前车。
pub(crate) mod diverging;
/// 按物理边与实际后车间距索引下游占用的 AVL 区间树。
pub(crate) mod downstream_index;
/// 新生成和替换的开放入口与范围内车身。恢复和修订切换不使用。
pub(crate) mod entrance;
/// 近门车辆的入口 frontier：冲突距离复用与红灯到达下界。
pub(crate) mod entry_frontier;
/// 运行时公开错误类型（安装、路线、生成、替换与步进等失败）。
pub(crate) mod error;
/// 世界独占调度资源、操作作用域与目标执行计划。
pub(crate) mod execution;
/// 代际感知的世界句柄（路线与车辆）。
pub(crate) mod handle;
pub(crate) mod handoff;
/// 被等候车辆挡住、越不过自己 Gate 的来车。
pub(crate) mod held_approach;
/// 宿主输入命令的规范化记录（路线注册、车辆生成等）。
pub(crate) mod input;
pub(crate) mod motion_updates;
/// 固定步进跟车求解使用的车道边占用索引。
pub(crate) mod occupancy;
mod output_batch;
/// 停车预约、绑定与虚拟容量的运行时状态。
pub(crate) mod parking;
/// 串行步进阶段的借用能力视图；准备计算不取得 `&mut TrafficWorld`。
pub(crate) mod phase;
/// 新生成的运动安全准入。恢复和修订切换不使用。
pub(crate) mod placement;
/// 显式世界策略绑定与步长派生表。
pub(crate) mod policy;
pub(crate) mod profile_audit;
pub(crate) mod profile_bounds;
mod resource_rows;
/// 按组序号返回的已提交信号指示。
pub(crate) mod signal;
/// 道路准入（生成）的物理边重叠候选索引。
pub(crate) mod spawn_overlap;
/// 固定步进与管理操作共享的五类私有状态所有者。
pub(crate) mod state;
/// 编译路线、路线/车辆槽位与占用区间行走等运行时表。
pub(crate) mod tables;
/// 固定步进主循环：预检、占用重建、准备与提交。
pub(crate) mod tick;
/// 已验证的 Waiting/Conflict 转移到唯一公开事件批次的投影。
pub(crate) mod transitions;
/// 已提交毫米与 IIDM 瞬时 SI 之间的换算。
pub(crate) mod units;
/// 已提交车辆生命周期状态与替换记录。
pub(crate) mod vehicle;
/// 分块列式车辆正本与完整句柄目录。
pub(crate) mod vehicle_store;
/// 等待区运行时状态与准入裁决。
pub(crate) mod waiting;
/// Waiting 容量视图、反向依赖阈值与候选图事务。
pub(crate) mod waiting_dependencies;
/// 本 tick 实际 Waiting 依赖的增量无环图。
pub(crate) mod waiting_graph;
/// `TrafficWorld` 安装、查询与生命周期命令的实现。
pub(crate) mod world;

#[cfg(test)]
#[path = "tests/spawn_overlap.rs"]
mod spawn_overlap_tests;

#[cfg(test)]
#[path = "tests/placement_admission.rs"]
pub(crate) mod placement_admission_tests;

#[cfg(test)]
#[path = "tests/advance_braking.rs"]
mod advance_braking;

#[cfg(test)]
#[path = "tests/lf_synth_contract.rs"]
mod lf_synth_contract;

/// #814 三个数值后端 × worker 数的整世界逐拍对拍。
#[cfg(test)]
#[path = "tests/motion_backend_equivalence.rs"]
mod motion_backend_equivalence;

/// #1855 接近更低限速的制动档位与路径一致性。
#[cfg(test)]
#[path = "tests/speed_drop_approach.rs"]
mod speed_drop_approach;

/// #972 证据构建的调度统计与资源账；普通构建不编译。
#[cfg(feature = "execution-evidence")]
pub(crate) mod execution_evidence;

/// #1500 只读运动诊断；只在 `motion-trace` feature 下编译。
#[cfg(feature = "motion-trace")]
pub mod motion_trace;

/// 测试构建中的批次阶段墙钟剖析；无生产 feature、API 或状态字段。
#[cfg(test)]
pub(crate) mod performance_profile;

/// 测试构建的批次/查询阶段归因支撑（占用四阶段批次与抽样查询）；不进入生产构建。
#[cfg(test)]
#[path = "tests/stage_attribution.rs"]
pub(crate) mod stage_attribution;

/// #285 使用相同正式输入的内存/候选访问账本；不作为 latency 事实来源。
#[cfg(test)]
#[path = "tests/junction_ledger.rs"]
mod junction_ledger;

/// 命令在占用索引重建点让出、借执行资源并行重建。
#[cfg(test)]
#[path = "tests/command_occupancy.rs"]
mod command_occupancy;

/// #678 命令路径工作量与候选结构研究；不进入生产构建。
#[cfg(test)]
#[path = "tests/parking_commands.rs"]
pub(crate) mod parking_command_research;

/// #682 稀疏工作集研究；计时与账本仅进入单元测试构建。
#[cfg(test)]
#[path = "tests/sparse_cost/diagnostic.rs"]
pub(crate) mod sparse_cost_research;

/// #777 资格表提交归因；仅用于测试构建。
#[cfg(test)]
#[path = "tests/eligibility_commit/diagnostic.rs"]
pub(crate) mod eligibility_commit_research;

/// #679 路线查询诊断；不进入普通库构建。
#[cfg(test)]
#[path = "tests/route_query/diagnostic.rs"]
pub(crate) mod route_query_research;

/// #787 Motion 分发的有界并发参与探针；只进入测试构建。
#[cfg(test)]
#[path = "tests/motion_participation.rs"]
pub(crate) mod motion_participation;
