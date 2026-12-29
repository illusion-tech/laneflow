//! 切换事务对象（#302 切换合同 §4/§5；#513 C-3 部分）。
//!
//! Prepare →（宿主泵式 Delta Catch-up）→ Quiescent Commit / 放弃。候选由
//! Prepare 时的结构克隆直移构造（C-2 部分），此后只应用迁移增量（C-1 部分
//! 日志）：不模拟未来、不重执行输入命令。静默提交在同一原子边界排空日志
//! 尾 → 最终命令游标原子取样并写入候选 → 占用重建 + 全量重验证 →
//! 确定性摘要复核（期望值 = 旧世界静默点捕获的头部替换形式：`origin`
//! 换为 target，仅首次 Waiting 覆盖的零历史 PreGate 按目标静态定义初始化；取样必须先于
//! 摘要——双游标是摘要输入）→ 不可失败原地晋升（世代 checked+1、观测
//! 序号同界重置）。任一失败整体放弃：旧根对象、旧动态状态、旧来源原样
//! 生效、零事件。

use std::sync::Arc;

use laneflow_static_contract::{ConflictZoneOrdinal, LaneEdgeOrdinal, ParticipantStreamOrdinal};
use laneflow_static_network::{CanonicalNetworkOrigin, SharedNetworkRevision};

#[cfg(test)]
use crate::WorldInstallInput;
use crate::admin::cutover::{
    CutoverError, CutoverEventBatch, CutoverPreflightLimits, MigrationPolicyKind,
    NetworkRevisionCutoverDescriptor,
};
use crate::admin::cutover_migration::{
    ConflictCutoverFinalizationPlan, CrossRevisionRebinding, conflict_passage_semantics_continuous,
    finalize_conflict_cutover_floors, migrate_structural_clone_with_conflict_plan,
    prepare_source_occupancy, project_expected_conflict, revalidate_branch_relations,
    revalidate_migrated_vehicles, revalidate_vehicle_on, revalidate_waiting_routes,
    vehicle_state_from_delta,
};
use crate::admin::migration_journal::{
    DEFAULT_MIGRATION_DELTA_JOURNAL_BYTES, JournalRecord, ParkingBindingDelta, VEHICLE_DELTA_BYTES,
    VehicleDelta, clearing_duty_delta_stream, conflict_authority_cell_delta_stream,
    conflict_authority_delta_stream, conflict_eligibility_delta_stream, conflict_lag_delta_stream,
    raw_u32_stream, waiting_zone_delta_stream,
};
use crate::admin::snapshot_digest::deterministic_state_digest;
use crate::{
    CommittedNetworkSource, ObservationStateSequence, ParkingBinding, ParkingReservation,
    ParkingSpaceState, ParkingTarget, RouteHandle, TrafficWorld, VehicleHandle,
    VirtualEntryAnchorSelector, WorldGeneration, WorldId,
};

#[cfg(test)]
thread_local! {
    // 只在单元测试记录 Tick active-order / journal Waiting 重建次数，不进入生产布局。
    static REPLAY_REBUILD_COUNTS: core::cell::Cell<(usize, usize)> = const { core::cell::Cell::new((0, 0)) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: REPLAY_REBUILD_COUNTS);

/// 最大追赶滞后的文档化默认值（tick 距离；切换合同 §9）。
///
/// v1 取 600 tick：4 ms 固定步进下约 2.4 s 的可追窗口上限；实际可追
/// 窗口由日志字节上界与滞后上限共同约束——千车量级先撞字节上界
/// （8 MiB / 约 78 KB 每 tick，另加发生变化的 WaitingZone counter，约 107 tick），
/// 更紧的宿主预算可显式配置
/// 更小值。初值随C 部分 证据登记。
pub const DEFAULT_MAX_CATCH_UP_LAG_TICKS: u64 = 600;

/// 每泵记录数预算的文档化默认值（后台工作上限；切换合同 §9）。
pub const DEFAULT_MAX_RECORDS_PER_PUMP: u64 = 4_096;

/// 切换事务资源上限（切换合同 §9 追赶滞后与后台资源行）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CutoverTransactionLimits {
    /// 迁移增量日志字节上界（溢出失败关闭）。
    pub max_journal_bytes: u64,
    /// 最大追赶滞后（tick 距离，超限放弃候选）。
    pub max_catch_up_lag_ticks: u64,
    /// 每泵最多应用的日志记录数（后台工作预算）。
    pub max_records_per_pump: u64,
}

impl Default for CutoverTransactionLimits {
    fn default() -> Self {
        Self {
            max_journal_bytes: DEFAULT_MIGRATION_DELTA_JOURNAL_BYTES,
            max_catch_up_lag_ticks: DEFAULT_MAX_CATCH_UP_LAG_TICKS,
            max_records_per_pump: DEFAULT_MAX_RECORDS_PER_PUMP,
        }
    }
}

/// 单次泵的结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PumpOutcome {
    /// 本次泵应用的记录数。
    pub applied_records: u64,
    /// 是否已追平当前日志尾。
    pub caught_up: bool,
}

/// 静默提交成功记录。
///
/// `#[must_use]`：内含 [`CutoverEventBatch`]（恰一次交付物），语句位置丢弃
/// 属交付丢失。
#[must_use = "提交记录内含事件批次，丢弃即丢失交付"]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CutoverCommit {
    /// 晋升后的世界世代。
    pub world_generation: WorldGeneration,
    /// 静默点原子取样的最终命令游标（半开覆盖区间的上界）。
    pub final_command_cursor: u64,
    /// 恰一次交付的切换事件批次（#302 切换合同 §6）。
    pub events: CutoverEventBatch,
}

/// 跨修订直移切换事务（切换合同 §4 状态机的进程内形态）。
///
/// 生命周期：`prepare_cross_revision_cutover` 构造 → 宿主在步进间隙反复
/// [`Self::pump`] → [`Self::commit`] 在固定步进安全边界（旧世界已停表）
/// 静默提交。事务绑定构造它的实例、世界身份、世代和日志开启轮次。
/// `pump`、`commit`、`abandon` 传入其它实例或轮次时按
/// [`CutoverError::TransactionWorldMismatch`] 失败关闭，防止误关闭他世界
/// 的在途日志。事务必须以 `commit` 或 `abandon` 结算——静默丢弃会使其
/// 来源世界保持在途锁定（`InFlightTransaction`）；不实现 `Drop` 副作用，
/// 关闭日志始终显式发生在结算路径内。事务丢失后的世界级恢复入口为
/// [`TrafficWorld::abandon_in_flight_cutover`]。
#[must_use = "未以 commit 或 abandon 结算的切换事务会使其来源世界保持在途锁定"]
pub struct CutoverTransaction<'e> {
    /// 直移候选：`None` ⟺ 已结算（失败收尾整体丢弃，成功提交随事务
    /// 消耗析构）——已结算事务不滞留新旧根对象的任何 Arc 与动态表。
    candidate: Option<crate::kernel::execution::PreparedWorldState>,
    rebinding: CrossRevisionRebinding<'e>,
    /// 目标根对象 origin 小值捕获：事件与摘要只需修订号与 origin，失败结算
    /// 后事务不滞留目标根对象的任何 Arc（骨架换绑回旧世界根共享）。
    target_origin: CanonicalNetworkOrigin,
    limits: CutoverTransactionLimits,
    next_world_generation: WorldGeneration,
    world_id: WorldId,
    prepare_world_generation: WorldGeneration,
    /// prepare 时的日志开启轮次：世界级恢复后重新开启的新日志按配对
    /// 失配失败关闭，旧事务不得认领后继日志。
    armed_epoch: u64,
    applied_records: u64,
    /// 日志消费的字节偏移（记录边界）：泵送从此处续读，避免每次泵从头
    /// 重扫已消费记录（总量二次方）。
    consumed_offset: usize,
    /// Prepare 已精确登记的新/不连续 Conflict cell 与删除历史到期边界；
    /// 静默点只验证/最终化该计划，不再全量重迁移 Conflict。
    conflict_finalization: ConflictCutoverFinalizationPlan,
    settled: bool,
}

impl TrafficWorld {
    /// 跨修订直移切换事务的 Prepare（切换合同 §4）。
    ///
    /// 在固定步进安全边界原子完成基准捕获并开启迁移增量日志（同一调用、
    /// 无窗口），随后从该基准构造候选并返回事务对象；旧世界恢复步进。
    /// 构造失败即丢弃候选、关闭日志，旧世界无感知。在途唯一：本世界已
    /// 有已开启的日志（在途事务）时失败关闭。
    ///
    /// # Errors
    ///
    /// 已存在在途事务（[`CutoverError::InFlightTransaction`]）、base 世界绑定/基线
    /// 游标/策略选择与当前世界不一致、target 来源修订或编辑来源差异基线不匹配、信号程序无效、
    /// 描述符一致性预检失败（缺语义差异、修订相等、派生版本不受支持或 origin 与
    /// 实际制品不符，[`CutoverError::Descriptor`]，先于 LFSD 读取）、目标修订策略
    /// 连续性失败（目标缺当前固定策略或其法规身份变化，`PolicyInstall` /
    /// `PolicyRegulationMismatch`，先于 LFSD 认证）、LFSD 字节认证
    /// 失败（长度/摘要/结构或 base/target 绑定不符，同为 `Descriptor`）、世界世代
    /// 耗尽、暂存分配失败、必需执行计划准备失败（[`CutoverError::ExecutionPlan`]），或候选构造
    /// （含路线重验证）失败时返回相应 [`CutoverError`]。已存在在途事务时
    /// （`InFlightTransaction`）立即返回，既有在途事务保持不变；其余构造失败即
    /// 丢弃候选并关闭本次开启的日志，旧世界无感知。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_cross_revision_cutover(
        &mut self,
        target_revision: Arc<SharedNetworkRevision>,
        target_source: CommittedNetworkSource,
        descriptor: &NetworkRevisionCutoverDescriptor,
        lfsd_bytes: &[u8],
        limits: &CutoverPreflightLimits,
        transaction_limits: &CutoverTransactionLimits,
    ) -> Result<CutoverTransaction<'static>, CutoverError> {
        self.prepare_cross_revision_cutover_with_sources(
            target_revision,
            target_source,
            descriptor,
            lfsd_bytes,
            limits,
            transaction_limits,
            None,
        )
    }

    /// 准备跨修订切换。含已登记交接窗口的基线或增量须提供两端 LFRE 与 LFSM/LFCA 对应证据。
    /// 证据与事务一起借用，覆盖准备后新登记、随后又移除的窗口。
    ///
    /// # Errors
    ///
    /// 沿用普通跨修订准备的错误。窗口缺少来源证明或无法在目标修订重绑定时返回路线重验证错误。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic。
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_cross_revision_cutover_with_sources<'e>(
        &mut self,
        target_revision: Arc<SharedNetworkRevision>,
        target_source: CommittedNetworkSource,
        descriptor: &NetworkRevisionCutoverDescriptor,
        lfsd_bytes: &[u8],
        limits: &CutoverPreflightLimits,
        transaction_limits: &CutoverTransactionLimits,
        handoff_sources: Option<(
            &'e laneflow_static_network::vehicle::HandoffSourceEvidence<'e>,
            &'e laneflow_static_network::vehicle::HandoffSourceEvidence<'e>,
        )>,
    ) -> Result<CutoverTransaction<'e>, CutoverError> {
        self.execution.assert_usable();
        if self.state.admin.migration_journal.is_some() {
            return Err(CutoverError::InFlightTransaction);
        }
        // 认证先于策略：描述符一致性（含 O(1) 预检）与 LFSD 字节级认证。
        let base_origin = *self.state.binding.revision.canonical_origin();
        let target_origin = *target_revision.canonical_origin();
        descriptor.validate(base_origin, target_origin, limits)?;
        if descriptor.world_binding().world_id() != self.state.binding.world_id
            || descriptor.world_binding().world_generation() != self.state.binding.world_generation
        {
            return Err(CutoverError::WorldBindingMismatch);
        }
        if descriptor.world_binding().baseline_command_cursor()
            != self.state.committed.command_cursor
        {
            return Err(CutoverError::BaselineCommandCursorMismatch {
                descriptor: descriptor.world_binding().baseline_command_cursor(),
                world: self.state.committed.command_cursor,
            });
        }
        if descriptor.world_binding().baseline_event_cursor() != self.state.committed.event_cursor {
            return Err(CutoverError::BaselineEventCursorMismatch {
                descriptor: descriptor.world_binding().baseline_event_cursor(),
                world: self.state.committed.event_cursor,
            });
        }
        if descriptor.policy_kind() != MigrationPolicyKind::CrossRevisionDirect {
            return Err(CutoverError::PolicyMismatch);
        }
        self.state.validate_cutover_policy(&target_revision)?;
        if target_source.network_revision() != target_origin.network_revision() {
            return Err(CutoverError::TargetSourceRevisionMismatch);
        }
        if !target_source.diff_base_corresponds_to(target_origin) {
            return Err(CutoverError::TargetEditableDiffBaseMismatch);
        }
        self.state
            .admin
            .check_binding(&self.state.binding, &self.state.binding.revision)?;
        // 目标信号程序按本世界步长复验（install 路径的对等校验）：候选不经
        // `TrafficWorld::install` 构造，相位与步长的合同约束必须在此显式把关。
        crate::kernel::world::validate_signal_programs(
            target_revision.as_ref(),
            self.state.binding.config.fixed_delta_time_ms(),
        )
        .map_err(|_| CutoverError::TargetSignalProgramInvalid)?;
        descriptor.verify_semantic_diff(lfsd_bytes, base_origin, target_origin)?;
        // 世代耗尽必须在任何候选暂存/分配之前失败关闭。
        let next_world_generation = self
            .state
            .binding
            .world_generation
            .checked_next()
            .ok_or(CutoverError::WorldGenerationExhausted)?;
        prepare_source_occupancy(&mut self.state)?;
        // 开启日志：以当前命令游标为半开覆盖区间下界，字节上界一次预留。
        self.state
            .arm_migration_journal(transaction_limits.max_journal_bytes)
            .map_err(|_| CutoverError::StagingAllocFailed)?;
        let armed_epoch = self.state.admin.migration_epoch;
        // 基准捕获（结构克隆）+ 直移构造候选；失败即关闭日志。
        let mut rebinding = match CrossRevisionRebinding::build(
            self.state.binding.revision.identity(),
            target_revision.identity(),
        ) {
            Ok(rebinding) => rebinding,
            Err(error) => {
                self.state.disarm_migration_journal();
                return Err(error);
            }
        };
        rebinding.handoff_sources = handoff_sources;
        let (candidate, conflict_finalization) = match migrate_structural_clone_with_conflict_plan(
            &self.state,
            Arc::clone(&target_revision),
            target_source,
            &rebinding,
        ) {
            Ok(candidate) => candidate,
            Err(error) => {
                self.state.disarm_migration_journal();
                return Err(error);
            }
        };
        let plan = match crate::kernel::execution::ExecutionPlan::prepare(
            &candidate,
            self.execution_config(),
            next_world_generation,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                self.state.disarm_migration_journal();
                return Err(CutoverError::ExecutionPlan(error));
            }
        };
        let candidate = crate::kernel::execution::PreparedWorldState {
            state: candidate,
            plan,
        };
        Ok(CutoverTransaction {
            candidate: Some(candidate),
            rebinding,
            target_origin,
            limits: *transaction_limits,
            next_world_generation,
            world_id: self.state.binding.world_id,
            prepare_world_generation: self.state.binding.world_generation,
            armed_epoch,
            applied_records: 0,
            consumed_offset: 0,
            conflict_finalization,
            settled: false,
        })
    }
}

impl CutoverTransaction<'_> {
    #[cfg(test)]
    pub(crate) fn replace_limits_for_test(&mut self, alternate: &crate::CommittedNetworkSource) {
        let binding = &mut self.candidate.as_mut().unwrap().binding;
        let turns = crate::kernel::clearance::TurnBinding::bind(
            &binding.revision,
            alternate,
            &binding.profiles,
            &binding.policy_binding,
            binding.config.fixed_delta_time_ms(),
        )
        .unwrap();
        assert!(turns.same_paths(&binding.turns));
        binding.turns = turns;
    }

    #[cfg(test)]
    pub(crate) fn forget_tightest_for_test(&mut self, owner: crate::VehicleHandle) {
        let candidate = self.candidate.as_mut().unwrap();
        let mut windows = candidate.clearance_windows(owner).unwrap();
        assert!(windows.tightest.take().is_some());
        let table = &mut candidate.committed.conflict.windows;
        table.remove(owner);
        table.insert_reserved(owner, windows);
    }
    /// 候选当前已追到的 tick（滞后观测）。仅对在途事务有意义。
    ///
    /// # Panics
    ///
    /// 事务已结算（无候选）时按内部不变量 panic；调用方只应在事务存活期内读取。
    #[must_use]
    pub fn candidate_tick(&self) -> u64 {
        self.candidate
            .as_ref()
            .expect("live transaction owns a candidate")
            .tick_index()
    }

    /// 已应用的迁移增量记录数。
    #[must_use]
    pub const fn applied_records(&self) -> u64 {
        self.applied_records
    }

    fn ensure_live(&self) -> Result<(), CutoverError> {
        if self.settled {
            Err(CutoverError::TransactionSettled)
        } else {
            Ok(())
        }
    }

    /// 先配对再读写日志。同实例重开日志由轮次区分，冷恢复后即使所有逻辑
    /// 标识和轮次重合，旧候选仍持有原实例的安装记录。
    fn ensure_origin_world(&self, world: &TrafficWorld) -> Result<(), CutoverError> {
        world.execution.assert_usable();
        if world.state.binding.world_id != self.world_id
            || world.state.binding.world_generation != self.prepare_world_generation
            || world.state.admin.migration_epoch != self.armed_epoch
            || !self
                .candidate
                .as_ref()
                .is_some_and(|candidate| world.state.admin.same_instance(&candidate.admin))
        {
            return Err(CutoverError::TransactionWorldMismatch {
                expected_world: self.world_id,
            });
        }
        Ok(())
    }

    /// 失败路径的统一收尾：关闭世界的迁移增量日志、标记结算并**整体丢弃候选**
    /// （新旧根对象的任何 Arc、动态表与重绑表全部归还；已结算事务只剩
    /// Copy 字段，宿主保留事务变量不滞留净新增内存）。旧世界原样继续。
    fn settle_failure(&mut self, world: &mut TrafficWorld) {
        self.settled = true;
        self.candidate = None;
        self.conflict_finalization = ConflictCutoverFinalizationPlan::default();
        self.rebinding.release();
        world.state.disarm_migration_journal();
    }

    /// 检查粘性溢出与追赶滞后；超限即整体放弃。
    fn check_health(&mut self, world: &mut TrafficWorld) -> Result<(), CutoverError> {
        if !world.state.committed.handoffs.is_empty() {
            self.settle_failure(world);
            return Err(CutoverError::ActiveHandoff);
        }
        let Some(journal) = world.state.migration_journal() else {
            self.settle_failure(world);
            return Err(CutoverError::JournalMissing);
        };
        if journal.active_handoff() {
            self.settle_failure(world);
            return Err(CutoverError::ActiveHandoff);
        }
        if journal.overflowed() {
            self.settle_failure(world);
            return Err(CutoverError::JournalOverflow);
        }
        if let Some(vehicle) = journal.invalid_vehicle() {
            self.settle_failure(world);
            return Err(CutoverError::VehicleRevalidationFailed { vehicle });
        }
        let lag = world.tick_index().saturating_sub(
            self.candidate
                .as_ref()
                .expect("live transaction owns a candidate")
                .tick_index(),
        );
        if lag > self.limits.max_catch_up_lag_ticks {
            self.settle_failure(world);
            return Err(CutoverError::CatchUpLagExceeded {
                lag,
                limit: self.limits.max_catch_up_lag_ticks,
            });
        }
        Ok(())
    }

    /// Delta Catch-up 泵：按规范顺序应用至多 `max_records_per_pump` 条
    /// 迁移增量。宿主在旧世界步进间隙调用；不模拟未来、不重执行输入。
    ///
    /// # Errors
    ///
    /// 事务已结算、世界不匹配时直接返回；健康检查失败（日志溢出
    /// `JournalOverflow` 或候选落后超过 `max_catch_up_lag_ticks`）与日志缺失（
    /// [`CutoverError::JournalMissing`]）、迁移记录应用失败一样先按失败结算事务
    /// （丢弃候选、关闭日志）再返回相应 [`CutoverError`]。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn pump(&mut self, world: &mut TrafficWorld) -> Result<PumpOutcome, CutoverError> {
        self.ensure_live()?;
        self.ensure_origin_world(world)?;
        self.check_health(world)?;
        let outcome = self.apply_up_to(world, self.limits.max_records_per_pump);
        match outcome {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                self.settle_failure(world);
                Err(error)
            }
        }
    }

    /// 从未消费处应用至多 `max_records` 条记录；`u64::MAX` 即无预算排空
    /// （静默提交的日志尾排空形态，排空量受日志字节上界约束）。
    fn apply_up_to(
        &mut self,
        world: &mut TrafficWorld,
        max_records: u64,
    ) -> Result<PumpOutcome, CutoverError> {
        let Some(journal) = world.state.migration_journal() else {
            return Err(CutoverError::JournalMissing);
        };
        let mut records = journal.records_from(self.consumed_offset);
        // 偏移只前进到已应用记录的边界：预算断点处预取的下一条不计入。
        let mut offset = self.consumed_offset;
        let mut applied: u64 = 0;
        let mut caught_up = true;
        while let Some(record) = records.next() {
            if applied >= max_records {
                caught_up = false;
                break;
            }
            apply_record(
                &world.state.binding.revision,
                self.candidate
                    .as_mut()
                    .expect("live transaction owns a candidate"),
                &self.rebinding,
                &record,
            )?;
            applied += 1;
            offset = records.offset();
        }
        self.consumed_offset = offset;
        self.applied_records += applied;
        let candidate = self
            .candidate
            .as_mut()
            .expect("live transaction owns a candidate");
        candidate
            .plan
            .refresh_workset(candidate.state.derived.active_order.len());
        Ok(PumpOutcome {
            applied_records: applied,
            caught_up,
        })
    }

    /// Quiescent Commit（切换合同 §4/§5）：在固定步进安全边界调用——
    /// 旧世界已停表、含输入。排空日志尾后依次完成最终游标原子取样（写入
    /// 候选）、占用重建、全量重验证与确定性摘要复核；全部通过后只剩
    /// 不可失败的原地晋升。任一失败整体放弃，旧世界从暂停点恢复步进。
    ///
    /// 消耗事务：换出的旧世界（候选槽内）随事务析构同步释放，Retire
    /// 不依赖宿主后续丢弃；结算态在类型层不可重入。
    ///
    /// # Errors
    ///
    /// 事务已结算、世界不匹配或健康检查失败、日志尾排空或重放不一致（
    /// [`CutoverError::ReplayInconsistent`]）、等待区/冲突重验证失败、占用索引重建
    /// 失败、迁移车辆重验证失败、快照捕获或摘要预留失败、确定性摘要不匹配（
    /// [`CutoverError::DigestMismatch`]）、事件批次分配失败、事件游标耗尽或必需执行
    /// 计划准备失败（[`CutoverError::ExecutionPlan`]）时返回相应
    /// [`CutoverError`]；任一失败整体放弃，旧世界从暂停点恢复步进。事务已结算或
    /// 传入错误世界时按值消耗事务提前返回、不关闭任何日志（源世界由
    /// `abandon_in_flight_cutover` 恢复）；其余任一路径在返回前无条件关闭日志。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn commit(mut self, world: &mut TrafficWorld) -> Result<CutoverCommit, CutoverError> {
        self.ensure_live()?;
        self.ensure_origin_world(world)?;
        let outcome = self.commit_internal(world);
        world.state.disarm_migration_journal();
        outcome
    }

    fn commit_internal(&mut self, world: &mut TrafficWorld) -> Result<CutoverCommit, CutoverError> {
        self.check_health(world)?;
        // 准备后两边仍可能独立失真。先复核，再让候选按绑定解释日志尾。
        world
            .state
            .admin
            .check_binding(&world.state.binding, &world.state.binding.revision)?;
        let candidate = self
            .candidate
            .as_ref()
            .expect("live transaction owns a candidate");
        world
            .state
            .admin
            .check_binding(&candidate.binding, &candidate.binding.revision)?;
        // 源侧投影与候选都会读取目标的派生表。先以最终交付的受信输入独立
        // 重建它，避免两边同时使用一份与冷恢复不同的清空上界。
        let binding = &candidate.binding;
        let verified = crate::kernel::clearance::TurnBinding::bind(
            &binding.revision,
            &binding.source,
            &binding.profiles,
            &binding.policy_binding,
            binding.config.fixed_delta_time_ms(),
        )
        .map_err(CutoverError::from_clearance_check)?;
        if verified != binding.turns {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        drop(verified);
        // 排空日志尾（静默期不再有新提交；排空量受日志字节上界约束，
        // 不受每泵预算限制——预算只约束后台追赶）。
        self.apply_up_to(world, u64::MAX)?;
        let candidate = self
            .candidate
            .as_mut()
            .expect("live transaction owns a candidate");
        if candidate.tick_index() != world.tick_index() {
            // 日志记录了全部已提交 step；tick 不一致即重放路径损坏。
            return Err(CutoverError::ReplayInconsistent);
        }
        revalidate_waiting_routes(&world.state, candidate, &self.rebinding)?;
        finalize_conflict_cutover_floors(
            candidate,
            &self.conflict_finalization,
            world.state.committed.time_ms,
        )?;
        // 最终游标在同一原子边界取样（半开覆盖区间上界；幂等重占等无记录
        // 提交的归属由取样而非重放决定），先写入候选供摘要复核与晋升共用。
        let final_command_cursor = world.state.committed.command_cursor;
        candidate.committed.command_cursor = final_command_cursor;
        // 可失败步骤全部前置：占用索引重建 + 终态全量重验证。
        candidate
            .rebuild_occupancy_index()
            .map_err(CutoverError::OccupancyRebuild)?;
        revalidate_migrated_vehicles(candidate)?;
        super::cutover_migration::preserve_active_paths(&world.state, candidate)?;
        prepare_source_occupancy(&mut world.state)?;
        revalidate_branch_relations(&world.state, candidate)?;
        // 确定性摘要复核：期望值 = 旧世界静默点捕获 + target origin 头部
        // 替换 + 首次 Waiting 覆盖的零历史 PreGate 初始化；期望值不读取候选动态状态。
        // 捕获与摘要的预留失败按快照轴错误族失败关闭（#532），不冒充
        // `StagingAllocFailed`（那是切换暂存预留的错误面）。
        let mut expected = world.capture_snapshot()?;
        expected.origin = self.target_origin;
        initialize_expected_waiting_pre_gate(world, &candidate.binding.revision, &mut expected)?;
        project_expected_conflict(
            &world.state,
            candidate,
            &self.rebinding,
            &mut expected,
            world.state.committed.time_ms,
        )?;
        let expected_digest = deterministic_state_digest(&expected)?;
        let captured = candidate.capture_snapshot()?;
        // 独立核对源世界推导的每条历史，目标方案本身不能检测被遗忘的旧期限。
        let windows = |vehicle: &crate::admin::snapshot::CapturedVehicle| {
            vehicle
                .conflict_reservation
                .as_ref()
                .and_then(|r| r.clearance_windows())
        };
        if !expected
            .vehicles
            .iter()
            .map(windows)
            .eq(captured.vehicles.iter().map(windows))
        {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let candidate_digest = deterministic_state_digest(&captured)?;
        if expected_digest != candidate_digest {
            return Err(CutoverError::DigestMismatch);
        }
        // 事件批次在可失败区构建（分配可失败），晋升区只做游标递增；
        // 游标推进量在此预检，耗尽先于任何换绑失败关闭。
        let events = CutoverEventBatch::revision_cutover_committed(
            self.next_world_generation,
            self.target_origin.network_revision(),
        )?;
        let event_advance = events.len();
        world
            .state
            .committed
            .event_cursor
            .checked_add(event_advance)
            .ok_or(CutoverError::EventCursorExhausted)?;
        // pump 可以改变活动顺序；最终计划必须描述实际晋升世代与最终工作集。
        let final_plan = crate::kernel::execution::ExecutionPlan::prepare(
            &candidate.state,
            world.execution_config(),
            self.next_world_generation,
        )
        .map_err(CutoverError::ExecutionPlan)?;
        candidate.plan = final_plan;
        // 不可失败原地晋升：逐字段交换（零分配），世代与观测序号同界写入。
        std::mem::swap(&mut world.execution.active_plan, &mut candidate.plan);
        // 逐项列出，增加随修订推导的绑定时不会漏换；世界身份、世代与配置不随修订改变。
        let crate::kernel::state::WorldBindingState {
            turns,
            profiles,
            revision,
            source,
            policy_binding,
            stack_gaps_mm,
            profile_bounds,
            world_id: _,
            world_generation: _,
            config: _,
        } = &mut candidate.binding;
        std::mem::swap(&mut world.state.binding.turns, turns);
        std::mem::swap(&mut world.state.binding.revision, revision);
        std::mem::swap(&mut world.state.binding.profiles, profiles);
        std::mem::swap(&mut world.state.binding.policy_binding, policy_binding);
        std::mem::swap(&mut world.state.binding.source, source);
        std::mem::swap(&mut world.state.binding.stack_gaps_mm, stack_gaps_mm);
        std::mem::swap(&mut world.state.binding.profile_bounds, profile_bounds);
        std::mem::swap(
            &mut world.state.committed.conflict,
            &mut candidate.committed.conflict,
        );
        std::mem::swap(
            &mut world.state.derived.conflict,
            &mut candidate.derived.conflict,
        );
        std::mem::swap(
            &mut world.state.workspace.conflict,
            &mut candidate.workspace.conflict,
        );
        std::mem::swap(
            &mut world.state.committed.conflict_eligibility,
            &mut candidate.committed.conflict_eligibility,
        );
        std::mem::swap(
            &mut world.state.committed.routes,
            &mut candidate.committed.routes,
        );
        std::mem::swap(
            &mut world.state.committed.free_routes,
            &mut candidate.committed.free_routes,
        );
        std::mem::swap(
            &mut world.state.committed.vehicles,
            &mut candidate.committed.vehicles,
        );
        std::mem::swap(
            &mut world.state.committed.free_vehicles,
            &mut candidate.committed.free_vehicles,
        );
        std::mem::swap(
            &mut world.state.committed.live_order,
            &mut candidate.committed.live_order,
        );
        std::mem::swap(
            &mut world.state.derived.active_order,
            &mut candidate.derived.active_order,
        );
        std::mem::swap(
            &mut world.state.derived.live_order_index,
            &mut candidate.derived.live_order_index,
        );
        std::mem::swap(
            &mut world.state.committed.parking,
            &mut candidate.committed.parking,
        );
        std::mem::swap(
            &mut world.state.committed.waiting_zones,
            &mut candidate.committed.waiting_zones,
        );
        std::mem::swap(
            &mut world.state.derived.waiting_queue_ends,
            &mut candidate.derived.waiting_queue_ends,
        );
        std::mem::swap(
            &mut world.state.derived.waiting_links,
            &mut candidate.derived.waiting_links,
        );
        std::mem::swap(
            &mut world.state.derived.waiting_occupied_storage_mm,
            &mut candidate.derived.waiting_occupied_storage_mm,
        );
        std::mem::swap(
            &mut world.state.derived.waiting_member_rows,
            &mut candidate.derived.waiting_member_rows,
        );
        std::mem::swap(
            &mut world.state.workspace.waiting_claims,
            &mut candidate.workspace.waiting_claims,
        );
        std::mem::swap(
            &mut world.state.workspace.waiting_plans,
            &mut candidate.workspace.waiting_plans,
        );
        std::mem::swap(
            &mut world.state.workspace.waiting_plan_by_vehicle,
            &mut candidate.workspace.waiting_plan_by_vehicle,
        );
        std::mem::swap(
            &mut world.state.workspace.next_state_by_vehicle,
            &mut candidate.workspace.next_state_by_vehicle,
        );
        std::mem::swap(
            &mut world.state.workspace.waiting_staged_decisions,
            &mut candidate.workspace.waiting_staged_decisions,
        );
        std::mem::swap(
            &mut world.state.workspace.waiting_non_entry_anchors,
            &mut candidate.workspace.waiting_non_entry_anchors,
        );
        std::mem::swap(
            &mut world.state.workspace.staged_transition_events,
            &mut candidate.workspace.staged_transition_events,
        );
        std::mem::swap(
            &mut world.state.workspace.waiting_next_counters,
            &mut candidate.workspace.waiting_next_counters,
        );
        std::mem::swap(
            &mut world.state.workspace.waiting_staged_occupancy,
            &mut candidate.workspace.waiting_staged_occupancy,
        );
        std::mem::swap(
            &mut world.state.workspace.waiting_staged_storage_mm,
            &mut candidate.workspace.waiting_staged_storage_mm,
        );
        // 跨修订提交使旧 route/zone anchors 失效。历史 tick 输出不参与迁移，
        // 调用方在 commit 前消费；此处处于不可失败的原子发布段。
        world.state.committed.latest_waiting_decisions.clear();
        world.state.committed.latest_transition_events.clear();
        world.state.committed.latest_conflict_decisions.clear();
        std::mem::swap(
            &mut world.state.committed.signal_aspects,
            &mut candidate.committed.signal_aspects,
        );
        std::mem::swap(
            &mut world.state.workspace.next_signal_aspects,
            &mut candidate.workspace.next_signal_aspects,
        );
        std::mem::swap(
            &mut world.state.workspace.motion_next,
            &mut candidate.workspace.motion_next,
        );
        std::mem::swap(
            &mut world.state.workspace.next_states,
            &mut candidate.workspace.next_states,
        );
        std::mem::swap(
            &mut world.state.derived.occupancy,
            &mut candidate.derived.occupancy,
        );
        std::mem::swap(
            &mut world.state.derived.spawn_overlap,
            &mut candidate.derived.spawn_overlap,
        );
        std::mem::swap(
            &mut world.state.workspace.occupancy_scratch,
            &mut candidate.workspace.occupancy_scratch,
        );
        world.state.committed.live_route_count = candidate.committed.live_route_count;
        world.state.committed.live_route_edge_occurrence_count =
            candidate.committed.live_route_edge_occurrence_count;
        world.state.committed.live_route_conflict_occurrence_count =
            candidate.committed.live_route_conflict_occurrence_count;
        world.state.committed.tick_index = candidate.committed.tick_index;
        world.state.committed.time_ms = candidate.committed.time_ms;
        world.state.committed.command_cursor = final_command_cursor;
        world.state.binding.world_generation = self.next_world_generation;
        world.state.committed.observation_state_sequence = ObservationStateSequence::INITIAL;
        world.state.derived.spawn_contenders.invalidate();
        world.state.committed.event_cursor += event_advance;
        Ok(CutoverCommit {
            world_generation: self.next_world_generation,
            final_command_cursor,
            events,
        })
    }

    /// 显式放弃：丢弃候选并关闭日志；旧世界从暂停点恢复步进。
    /// 已结算事务或错误世界按失败关闭返回，不关闭任何日志。
    ///
    /// # Errors
    ///
    /// 事务已结算（[`CutoverError::TransactionSettled`]）或世界不匹配时返回，且
    /// 不关闭任何日志。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn abandon(self, world: &mut TrafficWorld) -> Result<(), CutoverError> {
        if self.settled {
            return Err(CutoverError::TransactionSettled);
        }
        self.ensure_origin_world(world)?;
        world.state.disarm_migration_journal();
        Ok(())
    }
}

fn rebind_parking_target(
    rebinding: &CrossRevisionRebinding,
    target: ParkingTarget,
) -> Result<ParkingTarget, CutoverError> {
    match target {
        ParkingTarget::ExplicitSpace(base_space) => Ok(ParkingTarget::ExplicitSpace(
            rebinding
                .parking_space(base_space)
                .ok_or(CutoverError::UnmappableParkingSpace {
                    base_space: base_space.raw(),
                })?,
        )),
        ParkingTarget::VirtualPool(base_facility) => Ok(ParkingTarget::VirtualPool(
            rebinding.parking_facility(base_facility).ok_or(
                CutoverError::UnmappableParkingFacility {
                    base_facility: base_facility.raw(),
                },
            )?,
        )),
    }
}

fn rebind_parking_delta(
    candidate: &crate::kernel::state::WorldState,
    rebinding: &CrossRevisionRebinding,
    vehicle: VehicleHandle,
    delta: ParkingBindingDelta,
) -> Result<Option<ParkingBinding>, CutoverError> {
    let invalid = || CutoverError::ParkingRevalidationFailed {
        vehicle: vehicle.index(),
    };
    match delta.binding {
        None => {
            if delta.semantic_entry_edge.is_some() {
                return Err(invalid());
            }
            Ok(None)
        }
        Some(ParkingBinding::Occupied(base_target)) => {
            if delta.semantic_entry_edge.is_some() {
                return Err(invalid());
            }
            Ok(Some(ParkingBinding::Occupied(rebind_parking_target(
                rebinding,
                base_target,
            )?)))
        }
        Some(ParkingBinding::Reserved(base_reservation)) => {
            let target = rebind_parking_target(rebinding, base_reservation.target())?;
            let selector = match (base_reservation.target(), target) {
                (ParkingTarget::ExplicitSpace(_), ParkingTarget::ExplicitSpace(_)) => {
                    if delta.semantic_entry_edge.is_some() {
                        return Err(invalid());
                    }
                    None
                }
                (ParkingTarget::VirtualPool(_), ParkingTarget::VirtualPool(facility)) => {
                    let base_edge = delta.semantic_entry_edge.ok_or_else(invalid)?;
                    let target_edge =
                        rebinding
                            .lane_edge(base_edge)
                            .ok_or(CutoverError::UnmappableLaneEdge {
                                base_edge: base_edge.raw(),
                            })?;
                    let facility_view = candidate
                        .binding
                        .revision
                        .traffic()
                        .relations()
                        .parking_facility(facility)
                        .ok_or_else(invalid)?;
                    let selector = facility_view
                        .virtual_entries()
                        .iter()
                        .position(|anchor| {
                            anchor.lane_edge() == target_edge
                                && anchor.progress_mm() == delta.semantic_entry_progress_mm
                        })
                        .ok_or_else(invalid)?;
                    Some(VirtualEntryAnchorSelector::from_raw(
                        u32::try_from(selector).expect("virtual entry selector fits u32"),
                    ))
                }
                _ => return Err(invalid()),
            };
            Ok(Some(ParkingBinding::Reserved(ParkingReservation::new(
                target,
                base_reservation.route(),
                base_reservation.entry_route_occurrence(),
                selector,
            ))))
        }
    }
}

fn remove_candidate_parking_binding(
    candidate: &mut crate::kernel::state::WorldState,
    vehicle: VehicleHandle,
    binding: Option<ParkingBinding>,
) {
    match binding {
        Some(ParkingBinding::Reserved(_)) => {
            candidate.committed.parking.cancel_reserved(vehicle);
        }
        Some(ParkingBinding::Occupied(_)) => {
            candidate.committed.parking.release_occupied(vehicle);
        }
        None => {}
    }
}

fn insert_candidate_parking_binding(
    candidate: &mut crate::kernel::state::WorldState,
    vehicle: VehicleHandle,
    binding: Option<ParkingBinding>,
) -> Result<(), CutoverError> {
    let Some(binding) = binding else {
        return Ok(());
    };
    let slot_index = usize::try_from(vehicle.index()).expect("vehicle index fits usize");
    candidate
        .committed
        .parking
        .try_reserve_binding_slot(slot_index)
        .map_err(|()| CutoverError::StagingAllocFailed)?;
    let target = binding.target();
    match target {
        ParkingTarget::ExplicitSpace(space) => {
            if candidate.committed.parking.explicit_state(space) != Some(ParkingSpaceState::Vacant)
            {
                return Err(CutoverError::ParkingRevalidationFailed {
                    vehicle: vehicle.index(),
                });
            }
        }
        ParkingTarget::VirtualPool(facility) => {
            let state = candidate.committed.parking.virtual_state(facility).ok_or(
                CutoverError::ParkingRevalidationFailed {
                    vehicle: vehicle.index(),
                },
            )?;
            let used = state
                .reserved_count
                .checked_add(state.occupied_count)
                .ok_or(CutoverError::ParkingRevalidationFailed {
                    vehicle: vehicle.index(),
                })?;
            let capacity = candidate
                .binding
                .revision
                .traffic()
                .relations()
                .parking_facility(facility)
                .ok_or(CutoverError::ParkingRevalidationFailed {
                    vehicle: vehicle.index(),
                })?
                .virtual_capacity();
            if used >= capacity {
                return Err(CutoverError::ParkingRevalidationFailed {
                    vehicle: vehicle.index(),
                });
            }
        }
    }
    match binding {
        ParkingBinding::Reserved(reservation) => {
            candidate
                .committed
                .parking
                .insert_reserved(vehicle, reservation);
        }
        ParkingBinding::Occupied(target) => {
            candidate.committed.parking.insert_occupied(vehicle, target);
        }
    }
    Ok(())
}

fn checked_candidate_route_ref(
    candidate: &crate::kernel::state::WorldState,
    route: RouteHandle,
) -> Result<u32, CutoverError> {
    let route_index =
        usize::try_from(route.index()).map_err(|_| CutoverError::ReplayInconsistent)?;
    let slot = candidate
        .committed
        .routes
        .get(route_index)
        .ok_or(CutoverError::ReplayInconsistent)?;
    if slot.generation != route.generation() || slot.compiled.is_none() {
        return Err(CutoverError::ReplayInconsistent);
    }
    slot.live_vehicles
        .checked_add(1)
        .ok_or(CutoverError::ReplayInconsistent)
}

fn commit_candidate_route_ref(
    candidate: &mut crate::kernel::state::WorldState,
    route: RouteHandle,
    value: u32,
) {
    let route_index = usize::try_from(route.index()).expect("validated route index fits usize");
    candidate.committed.routes[route_index].live_vehicles = value;
}

fn waiting_release_matches(
    candidate: &crate::kernel::state::WorldState,
    rebinding: &CrossRevisionRebinding,
    state: crate::VehicleState,
    release: crate::admin::migration_journal::WaitingMembershipReleaseDelta,
) -> bool {
    if !release.present {
        return state.waiting_membership.is_none();
    }
    let (
        Some(membership),
        Some(traversal),
        Some(target_zone),
        Some(target_path),
        Some(target_gate),
    ) = (
        state.waiting_membership,
        state.maneuver_traversal,
        rebinding.waiting_zone(release.waiting_zone()),
        rebinding.maneuver_path(release.maneuver_path()),
        rebinding.maneuver_gate(release.release_gate()),
    )
    else {
        return false;
    };
    let Some(compiled) = candidate.compiled_route(state.route) else {
        return false;
    };
    membership.waiting_zone == target_zone
        && membership.admission_sequence == release.admission_sequence
        && compiled
            .maneuvers
            .get(traversal.maneuver_occurrence_index as usize)
            .is_some_and(|maneuver| maneuver.path == target_path)
        && compiled
            .hop_gate
            .get(membership.release_hop as usize)
            .copied()
            .flatten()
            == Some(target_gate)
}

/// 唯一期望状态例外：从源车辆/源 occurrence 和目标静态 Gate 独立推导零历史 PreGate。
/// 不读取候选车辆、候选快照或候选编译路线；其余捕获字段保持源值，仍由完整摘要验证。
fn initialize_expected_waiting_pre_gate(
    world: &TrafficWorld,
    target: &SharedNetworkRevision,
    expected: &mut crate::CapturedSnapshot,
) -> Result<(), CutoverError> {
    // capture_snapshot 按 live 槽位序分配局部车辆 ID，非 live_order 序。
    let source_states = world
        .state
        .committed
        .vehicles
        .iter()
        .filter_map(|slot| slot.state);
    for (state, captured) in source_states.zip(&mut expected.vehicles) {
        if state.status != crate::VehicleStatus::Active
            || state.maneuver_traversal.is_some()
            || state.waiting_membership.is_some()
        {
            continue;
        }
        let invalid = || CutoverError::VehicleRevalidationFailed {
            vehicle: state.handle.index(),
        };
        let compiled = world
            .state
            .compiled_route(state.route)
            .ok_or_else(invalid)?;
        let index = compiled.maneuvers.partition_point(|occurrence| {
            occurrence.exit_route_edge_index <= state.route_edge_index
        });
        let Some(occurrence) = compiled
            .maneuvers
            .get(index)
            .filter(|occurrence| occurrence.entry_route_edge_index <= state.route_edge_index)
        else {
            continue;
        };
        let base_path = world
            .traffic()
            .maneuvers()
            .maneuver_path(occurrence.path)
            .ok_or_else(invalid)?;
        if !base_path.waiting_zones().is_empty() {
            continue;
        }
        let stable_path = world
            .state
            .binding
            .revision
            .identity()
            .stable_id(occurrence.path)
            .ok_or_else(invalid)?;
        let Some(target_path) = target.identity().ordinal(stable_path) else {
            // 无 Waiting authority 的旧 maneuver 被移除时，没有新 PreGate 需要初始化。
            continue;
        };
        let path = target
            .traffic()
            .maneuvers()
            .maneuver_path(target_path)
            .ok_or_else(invalid)?;
        if path.waiting_zones().is_empty() {
            continue;
        }
        let gate = *path.maneuver_gates().first().ok_or_else(invalid)?;
        let transition = target
            .traffic()
            .relations()
            .maneuver_gate(gate)
            .ok_or_else(invalid)?
            .transition_index();
        let hop = occurrence
            .entry_route_edge_index
            .checked_add(transition)
            .ok_or_else(invalid)?;
        if state.route_edge_index > hop {
            return Err(invalid());
        }
        captured.maneuver_traversal = Some(crate::admin::snapshot::CapturedManeuverTraversal {
            maneuver_occurrence_index: u32::try_from(index).map_err(|_| invalid())?,
            maneuver_path: *stable_path.as_untyped(),
            phase: crate::admin::snapshot::CapturedManeuverTraversalPhase::PreGate,
            phase_gate: *target
                .identity()
                .stable_id(gate)
                .ok_or_else(invalid)?
                .as_untyped(),
        });
    }
    Ok(())
}

fn mapped_journal_conflict_occurrence(
    base_revision: &SharedNetworkRevision,
    candidate: &crate::kernel::state::WorldState,
    rebinding: &CrossRevisionRebinding,
    locator: crate::admin::migration_journal::ConflictOccurrenceJournalLocator,
) -> Result<(u32, crate::ConflictPassageAddress), CutoverError> {
    let source_stream_ordinal = ParticipantStreamOrdinal::from_raw(locator.stream);
    let source_zone_ordinal = ConflictZoneOrdinal::from_raw(locator.zone);
    let source_stream = base_revision
        .conflict()
        .participant_stream(source_stream_ordinal)
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
    let source_passage = source_stream
        .passages()
        .get(locator.passage_local_index as usize)
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
    if source_passage.conflict_zone() != source_zone_ordinal {
        return Err(CutoverError::ConflictRevalidationFailed);
    }
    let target_stream = rebinding
        .participant_stream(source_stream_ordinal)
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
    let target_zone = rebinding
        .conflict_zone(source_zone_ordinal)
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
    let target_address = candidate
        .conflict_read()
        .unique_address(target_zone, target_stream)
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
    let source_address = crate::ConflictPassageAddress::new(
        source_zone_ordinal,
        source_stream_ordinal,
        locator.passage_local_index,
    );
    if !conflict_passage_semantics_continuous(
        base_revision,
        &candidate.binding.revision,
        rebinding,
        source_address,
        target_address,
    ) {
        return Err(CutoverError::ConflictRevalidationFailed);
    }
    let compiled = candidate
        .compiled_route(locator.route)
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
    let mut matches = compiled
        .conflicts
        .iter()
        .enumerate()
        .filter(|(_, occurrence)| {
            occurrence.address() == target_address
                && occurrence.entry.route_edge_index == locator.entry_route_edge_index
                && occurrence.entry.progress_mm == locator.entry_progress_mm
                && occurrence.clearance.route_edge_index == locator.clearance_route_edge_index
                && occurrence.clearance.progress_mm == locator.clearance_progress_mm
        });
    let (index, _) = matches
        .next()
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
    if matches.next().is_some() {
        return Err(CutoverError::ConflictRevalidationFailed);
    }
    Ok((
        u32::try_from(index).map_err(|_| CutoverError::ConflictRevalidationFailed)?,
        target_address,
    ))
}

fn apply_conflict_tick_deltas(
    base_revision: &SharedNetworkRevision,
    candidate: &mut crate::kernel::state::WorldState,
    rebinding: &CrossRevisionRebinding,
    eligibility_bytes: &[u8],
    authority_bytes: &[u8],
    lag_bytes: &[u8],
) -> Result<(), CutoverError> {
    for delta in conflict_eligibility_delta_stream(eligibility_bytes) {
        let state = candidate
            .vehicle_state(delta.owner)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        if delta.value.is_some() && state.status != crate::VehicleStatus::Active {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let value = match delta.value {
            None => None,
            Some((locator, first_eligible_tick)) => {
                if locator.route != state.route
                    || first_eligible_tick > candidate.committed.tick_index
                {
                    return Err(CutoverError::ConflictRevalidationFailed);
                }
                let (index, _) = mapped_journal_conflict_occurrence(
                    base_revision,
                    candidate,
                    rebinding,
                    locator,
                )?;
                let exact = candidate
                    .conflict_passage_occurrence_locator(state.route, index)
                    .ok_or(CutoverError::ConflictRevalidationFailed)?;
                let value =
                    crate::ConflictEligibilityState::update(None, exact, true, first_eligible_tick)
                        .expect("true Conflict eligibility predicate creates a value");
                if !candidate.conflict_eligibility_authority_valid(&state, value) {
                    return Err(CutoverError::ConflictRevalidationFailed);
                }
                Some(value)
            }
        };
        let index = delta.owner.index() as usize;
        if value.is_some() && index >= candidate.committed.conflict_eligibility.len() {
            let additional = index + 1 - candidate.committed.conflict_eligibility.len();
            candidate
                .committed
                .conflict_eligibility
                .try_reserve(additional)
                .map_err(|_| CutoverError::StagingAllocFailed)?;
            candidate
                .committed
                .conflict_eligibility
                .resize(index + 1, None);
        }
        if let Some(slot) = candidate.committed.conflict_eligibility.get_mut(index) {
            *slot = value;
        }
    }
    candidate.normalize_conflict_eligibility();

    for delta in conflict_authority_delta_stream(authority_bytes) {
        let state = candidate
            .vehicle_state(delta.owner)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        if delta.acquired_tick.is_some() && state.status != crate::VehicleStatus::Active {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let mut mapped = Vec::new();
        let cell_count = conflict_authority_cell_delta_stream(delta.cells).len();
        mapped
            .try_reserve_exact(cell_count)
            .map_err(|_| CutoverError::StagingAllocFailed)?;
        for cell in conflict_authority_cell_delta_stream(delta.cells) {
            if cell.locator.route != state.route {
                return Err(CutoverError::ConflictRevalidationFailed);
            }
            let (index, address) = mapped_journal_conflict_occurrence(
                base_revision,
                candidate,
                rebinding,
                cell.locator,
            )?;
            let stage = crate::kernel::conflict::ConflictPassageStage::from_journal_tag(cell.stage)
                .ok_or(CutoverError::ConflictRevalidationFailed)?;
            mapped.push((
                index,
                crate::kernel::conflict::RestoredConflictCell {
                    address,
                    occupant: stage == crate::kernel::conflict::ConflictPassageStage::Occupied,
                    cleared: stage == crate::kernel::conflict::ConflictPassageStage::Cleared,
                },
            ));
        }
        mapped.sort_unstable_by_key(|(index, _)| *index);
        crate::kernel::conflict::ConflictWrite::new(
            &mut candidate.committed.conflict,
            &mut candidate.derived.conflict,
            &mut candidate.workspace.conflict,
        )
        .remove_authority_for_replay(delta.owner)
        .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
        let Some(acquired_tick) = delta.acquired_tick else {
            if !mapped.is_empty() || delta.downstream_end.is_some() || !delta.duties.is_empty() {
                return Err(CutoverError::ConflictRevalidationFailed);
            }
            continue;
        };
        let first_index = mapped
            .first()
            .map(|(index, _)| *index)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        if acquired_tick > candidate.committed.tick_index
            || mapped
                .iter()
                .enumerate()
                .any(|(offset, (index, _))| first_index.checked_add(offset as u32) != Some(*index))
        {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let first = *candidate
            .compiled_route(state.route)
            .and_then(|compiled| compiled.conflicts.get(first_index as usize))
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        if mapped.iter().any(|(index, _)| {
            candidate
                .compiled_route(state.route)
                .and_then(|compiled| compiled.conflicts.get(*index as usize))
                .is_none_or(|occurrence| {
                    occurrence.maneuver_index != first.maneuver_index
                        || occurrence.admission_hop != first.admission_hop
                })
        }) {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let range = crate::ConflictPassageRange::new(
            state.route,
            first.maneuver_index,
            first.admission_hop,
            first_index,
            u32::try_from(mapped.len()).map_err(|_| CutoverError::ConflictRevalidationFailed)?,
        )
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let entry = candidate
            .compiled_route(state.route)
            .and_then(|route| route.maneuvers.get(first.maneuver_index as usize))
            .ok_or(CutoverError::ConflictRevalidationFailed)?
            .entry_route_edge_index;
        let target = delta
            .downstream_end
            .and_then(|end| end.point(entry))
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let plan = candidate
            .reservation_downstream_claim_plan_to(range, state, target)
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
        if !rebinding.conflict_path_rebinds(
            base_revision,
            &candidate.binding,
            candidate
                .compiled_route(state.route)
                .ok_or(CutoverError::ConflictRevalidationFailed)?,
            range,
            state.profile,
            plan,
        ) {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let mut downstream = Vec::new();
        downstream
            .try_reserve_exact(plan.raw_interval_capacity())
            .map_err(|_| CutoverError::StagingAllocFailed)?;
        candidate
            .derive_reservation_downstream_claims_from_plan(plan, &mut downstream)
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(mapped.len())
            .map_err(|_| CutoverError::StagingAllocFailed)?;
        cells.extend(mapped.into_iter().map(|(_, cell)| cell));
        cells.sort_unstable_by_key(|cell| cell.address);
        let encoded = clearing_duty_delta_stream(delta.owner, delta.duties);
        let mut duties = Vec::new();
        duties
            .try_reserve_exact(encoded.len())
            .map_err(|_| CutoverError::StagingAllocFailed)?;
        for duty in encoded {
            duties.push(duty.ok_or(CutoverError::ConflictRevalidationFailed)?);
        }
        crate::kernel::conflict::ConflictWrite::new(
            &mut candidate.committed.conflict,
            &mut candidate.derived.conflict,
            &mut candidate.workspace.conflict,
        )
        .restore_reservation(
            delta.owner,
            crate::kernel::conflict::RestoredConflictReservation {
                follower_gap_mm: plan.gap_mm(),
                acquired_tick,
                downstream_target: plan.target(),
                passage_range: range,
                cells: &cells,
                downstream: &downstream,
                duties: &duties,
            },
        )
        .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
        let windows = candidate
            .project_clearance(delta.owner, range, acquired_tick, delta.windows)
            .map_err(CutoverError::from_clearance_check)?;
        candidate
            .restore_clearance_windows(delta.owner, windows)
            .map_err(CutoverError::from_clearance_check)?;
    }

    for delta in conflict_lag_delta_stream(lag_bytes) {
        let target_stream = rebinding
            .participant_stream(delta.address.stream())
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let source_zone = delta.address.zone();
        let target_zone = rebinding
            .conflict_zone(source_zone)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let target_address = candidate
            .conflict_read()
            .unique_address(target_zone, target_stream)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        if delta.reference == crate::ConflictLagReference::NoHistory
            || !conflict_passage_semantics_continuous(
                base_revision,
                &candidate.binding.revision,
                rebinding,
                delta.address,
                target_address,
            )
        {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        crate::kernel::conflict::ConflictWrite::new(
            &mut candidate.committed.conflict,
            &mut candidate.derived.conflict,
            &mut candidate.workspace.conflict,
        )
        .restore_lag_reference(target_address, delta.reference)
        .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
    }
    Ok(())
}

/// 应用一条迁移增量到候选。生命周期类增量（生成/替换/停车）在写入后
/// 立即重验证（重绑即重验证覆盖窗口内新建绑定）；tick 增量只搬整值状态，
/// 终态由静默提交的全量重验证与摘要复核闭合。
fn apply_record(
    base_revision: &SharedNetworkRevision,
    candidate: &mut crate::kernel::state::WorldState,
    rebinding: &CrossRevisionRebinding,
    record: &JournalRecord<'_>,
) -> Result<(), CutoverError> {
    // 冷查询会把新状态一并重建；只有重放前已热的索引需要在校验后增量登记。
    let overlap_was_current = candidate.derived.spawn_overlap.is_current();
    match record {
        JournalRecord::Tick {
            tick_index,
            time_ms,
            entries,
            waiting_zones,
            conflict_eligibility,
            conflict_authorities,
            conflict_lags,
        } => {
            if !entries.is_empty() {
                candidate.derived.spawn_overlap.mark_stale();
            }
            candidate.committed.tick_index = *tick_index;
            candidate.committed.time_ms = *time_ms;
            candidate.refresh_signals();
            if entries.is_empty()
                && waiting_zones.is_empty()
                && conflict_eligibility.is_empty()
                && conflict_authorities.is_empty()
                && conflict_lags.is_empty()
            {
                // 时钟与信号仍推进；车辆/Waiting 语义未变，不重建 active order 或 aggregate。
                // 外层照常推进日志游标，静默提交仍进行完整校验和独立摘要比对。
                return Ok(());
            }
            let (chunks, remainder) = entries.as_chunks::<VEHICLE_DELTA_BYTES>();
            debug_assert!(remainder.is_empty());
            for chunk in chunks {
                let delta = VehicleDelta::decode(chunk);
                let next_state =
                    vehicle_state_from_delta(base_revision, candidate, rebinding, &delta)?;
                let slot_index =
                    usize::try_from(delta.slot).map_err(|_| CutoverError::ReplayInconsistent)?;
                let mut slot = candidate
                    .committed
                    .vehicles
                    .get_mut(slot_index)
                    .ok_or(CutoverError::ReplayInconsistent)?;
                let state = slot
                    .state
                    .as_ref()
                    .ok_or(CutoverError::ReplayInconsistent)?;
                if state.handle.index() != delta.slot
                    || state.handle.generation() != delta.generation
                {
                    return Err(CutoverError::ReplayInconsistent);
                }
                slot.state = Some(next_state);
            }
            for (base_zone, next_counter) in waiting_zone_delta_stream(waiting_zones) {
                let target_zone = rebinding
                    .waiting_zone(base_zone)
                    .ok_or(CutoverError::WaitingRevalidationFailed)?;
                let state = candidate
                    .committed
                    .waiting_zones
                    .get_mut(target_zone.index())
                    .ok_or(CutoverError::WaitingRevalidationFailed)?;
                if next_counter <= state.next_admission_sequence {
                    return Err(CutoverError::ReplayInconsistent);
                }
                state.next_admission_sequence = next_counter;
            }
            apply_conflict_tick_deltas(
                base_revision,
                candidate,
                rebinding,
                conflict_eligibility,
                conflict_authorities,
                conflict_lags,
            )?;
            // 预约增量携带结算以前的义务；车辆位置已是拍末的，按同一规则结束已兑现的各项。
            candidate.committed.settle_clearing_duties();
            #[cfg(test)]
            REPLAY_REBUILD_COUNTS.with(|counts| {
                let (active, waiting) = counts.get();
                counts.set((active + 1, waiting));
            });
            if !entries.is_empty() {
                candidate.rebuild_active_order();
            }
        }
        JournalRecord::RouteRegistered {
            slot,
            generation,
            edges,
            windows,
            ..
        } => {
            let mut target_edges = Vec::new();
            target_edges
                .try_reserve_exact(edges.len() / 4)
                .map_err(|_| CutoverError::StagingAllocFailed)?;
            for raw in raw_u32_stream(edges) {
                let base_edge = LaneEdgeOrdinal::from_raw(raw);
                target_edges.push(
                    rebinding
                        .lane_edge(base_edge)
                        .ok_or(CutoverError::UnmappableLaneEdge { base_edge: raw })?,
                );
            }
            let mut bindings = Vec::new();
            let stream = crate::admin::migration_journal::handoff_window_stream(
                windows,
                base_revision.network_revision(),
            );
            if stream.len() > target_edges.len().saturating_sub(1) {
                return Err(CutoverError::RouteRevalidationFailed);
            }
            bindings
                .try_reserve_exact(stream.len())
                .map_err(|_| CutoverError::StagingAllocFailed)?;
            let (edge_rows, _) = edges.as_chunks::<4>();
            for w in stream {
                let index = w.source_index as usize;
                let pair = edge_rows
                    .get(index..)
                    .and_then(|v| v.first_chunk::<2>())
                    .ok_or(CutoverError::RouteRevalidationFailed)?;
                let boundary = base_revision
                    .bind_route_handoff_window(
                        w.revision,
                        laneflow_static_network::vehicle::HandoffWindow {
                            edges: pair.map(|b| LaneEdgeOrdinal::from_raw(u32::from_le_bytes(b))),
                            owner: w.owner,
                            left_index: w.left_index,
                            stations_mm: w.stations_mm,
                        },
                    )
                    .map_err(|_| CutoverError::RouteRevalidationFailed)?;
                bindings.push((w.source_index, boundary));
            }
            let compiled = compile_candidate_route(
                base_revision,
                candidate,
                rebinding,
                &target_edges,
                &bindings,
            )?;
            let slot_index =
                usize::try_from(*slot).map_err(|_| CutoverError::ReplayInconsistent)?;
            // 计数加法在容量约束（u64 容量、注册路径先比容量）下结构性
            // 不可达溢出；按内部不变量处理，不用数据错误变体承载哨兵值。
            let next_count = candidate
                .committed
                .live_route_count
                .checked_add(1)
                .expect("route count preflight guarantees room");
            let next_occurrence = candidate
                .committed
                .live_route_edge_occurrence_count
                .checked_add(u64::try_from(target_edges.len()).expect("edge count fits u64"))
                .expect("occurrence preflight guarantees room");
            if next_occurrence > candidate.binding.config.route_edge_occurrence_capacity() {
                return Err(CutoverError::EdgeOccurrenceCapacityExceeded {
                    total: next_occurrence,
                    capacity: candidate.binding.config.route_edge_occurrence_capacity(),
                });
            }
            let next_conflict_occurrence = candidate
                .committed
                .live_route_conflict_occurrence_count
                .checked_add(
                    u64::try_from(compiled.conflicts.len())
                        .expect("conflict occurrence count fits u64"),
                )
                .expect("conflict occurrence preflight guarantees room");
            let staged = crate::kernel::tables::RouteSlot {
                generation: *generation,
                compiled: Some(compiled),
                live_vehicles: 0,
            };
            if slot_index == candidate.committed.routes.len() {
                candidate
                    .committed
                    .routes
                    .try_reserve_exact(1)
                    .map_err(|_| CutoverError::StagingAllocFailed)?;
                candidate.committed.routes.push(staged);
            } else if slot_index < candidate.committed.routes.len() {
                // 复用槽只能来自空闲表栈顶（镜像 world 注册路径的 LIFO
                // 弹出）；不消费空闲表会让晋升把含占用槽的表换回世界，
                // 后续注册复用同一槽并覆盖存活路线。
                if candidate.committed.free_routes.last().copied() != Some(slot_index) {
                    return Err(CutoverError::ReplayInconsistent);
                }
                candidate.committed.free_routes.pop();
                let existing = &mut candidate.committed.routes[slot_index];
                if existing.compiled.is_some() {
                    return Err(CutoverError::ReplayInconsistent);
                }
                *existing = staged;
            } else {
                return Err(CutoverError::ReplayInconsistent);
            }
            candidate.committed.live_route_count = next_count;
            candidate.committed.live_route_edge_occurrence_count = next_occurrence;
            candidate.committed.live_route_conflict_occurrence_count = next_conflict_occurrence;
        }
        JournalRecord::RouteRemoved {
            slot,
            recyclable,
            generation_after,
            ..
        } => {
            let slot_index =
                usize::try_from(*slot).map_err(|_| CutoverError::ReplayInconsistent)?;
            let existing = candidate
                .committed
                .routes
                .get_mut(slot_index)
                .ok_or(CutoverError::ReplayInconsistent)?;
            let Some(compiled) = existing.compiled.as_ref() else {
                return Err(CutoverError::ReplayInconsistent);
            };
            let removed = u64::try_from(compiled.edges.len()).expect("edge count fits u64");
            let removed_conflicts =
                u64::try_from(compiled.conflicts.len()).expect("conflict count fits u64");
            existing.compiled = None;
            candidate.committed.live_route_count = candidate
                .committed
                .live_route_count
                .checked_sub(1)
                .ok_or(CutoverError::ReplayInconsistent)?;
            candidate.committed.live_route_edge_occurrence_count = candidate
                .committed
                .live_route_edge_occurrence_count
                .checked_sub(removed)
                .ok_or(CutoverError::ReplayInconsistent)?;
            candidate.committed.live_route_conflict_occurrence_count = candidate
                .committed
                .live_route_conflict_occurrence_count
                .checked_sub(removed_conflicts)
                .ok_or(CutoverError::ReplayInconsistent)?;
            if *recyclable {
                existing.generation = *generation_after;
                candidate.committed.free_routes.push(slot_index);
            }
        }
        JournalRecord::VehicleSpawned { vehicle, .. } => {
            let state = vehicle_state_from_delta(base_revision, candidate, rebinding, vehicle)?;
            let handle = state.handle;
            let route = state.route;
            let slot_index =
                usize::try_from(vehicle.slot).map_err(|_| CutoverError::ReplayInconsistent)?;
            let staged = crate::kernel::tables::VehicleSlot {
                generation: vehicle.generation,
                state: Some(state),
            };
            candidate
                .committed
                .vehicles
                .try_prepare_state(slot_index, Some(state))
                .map_err(|_| CutoverError::StagingAllocFailed)?;
            if slot_index == candidate.committed.vehicles.len() {
                candidate
                    .committed
                    .vehicles
                    .try_reserve_exact(1)
                    .map_err(|_| CutoverError::StagingAllocFailed)?;
                candidate.committed.vehicles.push(staged);
            } else if let Some(mut existing) = candidate.committed.vehicles.get_mut(slot_index) {
                if candidate.committed.free_vehicles.last().copied() != Some(slot_index) {
                    return Err(CutoverError::ReplayInconsistent);
                }
                if existing.state.is_some() {
                    return Err(CutoverError::ReplayInconsistent);
                }
                candidate.committed.free_vehicles.pop();
                *existing = staged;
            } else {
                return Err(CutoverError::ReplayInconsistent);
            }
            candidate
                .committed
                .live_order
                .try_reserve_exact(1)
                .map_err(|_| CutoverError::StagingAllocFailed)?;
            candidate.committed.live_order.push(handle);
            candidate.rebuild_active_order();
            let route_index =
                usize::try_from(route.index()).map_err(|_| CutoverError::ReplayInconsistent)?;
            if let Some(slot) = candidate.committed.routes.get_mut(route_index) {
                slot.live_vehicles += 1;
            }
            revalidate_vehicle_on(candidate, handle)?;
            if overlap_was_current {
                candidate
                    .try_register_overlap_vehicle(state)
                    .map_err(|()| CutoverError::StagingAllocFailed)?;
            }
        }
        JournalRecord::VehicleReplaced {
            old_slot,
            old_generation,
            order_index,
            vehicle,
            ..
        } => {
            let state = vehicle_state_from_delta(base_revision, candidate, rebinding, vehicle)?;
            let old_handle = VehicleHandle::new(*old_slot, *old_generation);
            let new_handle = state.handle;
            let new_route = state.route;
            let old_index =
                usize::try_from(*old_slot).map_err(|_| CutoverError::ReplayInconsistent)?;
            let old_state = candidate
                .committed
                .vehicles
                .get(old_index)
                .and_then(|slot| slot.state)
                .ok_or(CutoverError::ReplayInconsistent)?;
            if old_state.handle != old_handle {
                return Err(CutoverError::ReplayInconsistent);
            }
            let released_route = old_state.route;
            let slot_index =
                usize::try_from(vehicle.slot).map_err(|_| CutoverError::ReplayInconsistent)?;
            let order =
                usize::try_from(*order_index).map_err(|_| CutoverError::ReplayInconsistent)?;
            if candidate.committed.live_order.get(order).copied() != Some(old_handle)
                || candidate.committed.parking.binding(old_handle).is_some()
            {
                return Err(CutoverError::ReplayInconsistent);
            }
            let next_route_ref = (released_route != new_route)
                .then(|| checked_candidate_route_ref(candidate, new_route))
                .transpose()?;

            if slot_index == old_index {
                if old_generation.checked_add(1) != Some(vehicle.generation) {
                    return Err(CutoverError::ReplayInconsistent);
                }
            } else {
                if *old_generation != u32::MAX {
                    return Err(CutoverError::ReplayInconsistent);
                }
                if slot_index == candidate.committed.vehicles.len() {
                    if vehicle.generation != 0 {
                        return Err(CutoverError::ReplayInconsistent);
                    }
                    candidate
                        .committed
                        .vehicles
                        .try_reserve_exact(1)
                        .map_err(|_| CutoverError::StagingAllocFailed)?;
                } else {
                    if candidate.committed.free_vehicles.last().copied() != Some(slot_index) {
                        return Err(CutoverError::ReplayInconsistent);
                    }
                    let existing = candidate
                        .committed
                        .vehicles
                        .get(slot_index)
                        .ok_or(CutoverError::ReplayInconsistent)?;
                    if existing.state.is_some() || existing.generation != vehicle.generation {
                        return Err(CutoverError::ReplayInconsistent);
                    }
                }
            }

            candidate
                .committed
                .vehicles
                .try_prepare_state(slot_index, Some(state))
                .map_err(|_| CutoverError::StagingAllocFailed)?;
            candidate.unregister_overlap_vehicle(old_state);
            let staged = crate::kernel::tables::VehicleSlot {
                generation: vehicle.generation,
                state: Some(state),
            };
            if slot_index == old_index {
                *candidate.committed.vehicles.slot_mut(old_index) = staged;
            } else {
                candidate.committed.vehicles.slot_mut(old_index).state = None;
                if slot_index == candidate.committed.vehicles.len() {
                    candidate.committed.vehicles.push(staged);
                } else {
                    let popped = candidate.committed.free_vehicles.pop();
                    debug_assert_eq!(popped, Some(slot_index));
                    *candidate.committed.vehicles.slot_mut(slot_index) = staged;
                }
            }
            if let Some(next_route_ref) = next_route_ref {
                candidate.release_route_ref(released_route);
                commit_candidate_route_ref(candidate, new_route, next_route_ref);
            }
            candidate.committed.live_order[order] = new_handle;
            candidate.rebuild_active_order();
            revalidate_vehicle_on(candidate, new_handle)?;
            if overlap_was_current {
                candidate
                    .try_register_overlap_vehicle(state)
                    .map_err(|()| CutoverError::StagingAllocFailed)?;
            }
        }
        JournalRecord::VehicleParkingUpdated {
            vehicle, parking, ..
        } => {
            let next_state =
                vehicle_state_from_delta(base_revision, candidate, rebinding, vehicle)?;
            let handle = next_state.handle;
            let slot_index =
                usize::try_from(vehicle.slot).map_err(|_| CutoverError::ReplayInconsistent)?;
            let current = candidate
                .committed
                .vehicles
                .get(slot_index)
                .and_then(|slot| slot.state)
                .ok_or(CutoverError::ReplayInconsistent)?;
            if current.handle != handle {
                return Err(CutoverError::ReplayInconsistent);
            }
            let rebound = if vehicle.traversal_phase == 4 {
                candidate
                    .rebound_conflict_reservation(
                        current,
                        next_state.route,
                        next_state.route_edge_index,
                    )
                    .map_err(|error| match error {
                        crate::kernel::conflict::RebindConflictError::Occurrence(source) => {
                            CutoverError::VehicleDesign {
                                vehicle: handle.index(),
                                source,
                            }
                        }
                        crate::kernel::conflict::RebindConflictError::Conflict(_) => {
                            CutoverError::ConflictRevalidationFailed
                        }
                    })?
            } else {
                None
            };
            // 重绑可能在一次追赶内反复发生，不能只比较最终快照。
            if current.status == crate::VehicleStatus::Active
                && next_state.status == crate::VehicleStatus::Active
                && (current.route != next_state.route
                    || current.route_edge_index != next_state.route_edge_index)
            {
                candidate
                    .preserve_active_paths(
                        current,
                        candidate,
                        next_state,
                        rebound.as_ref().map(|r| r.maneuver_occurrence_index()),
                    )
                    .map_err(|source| CutoverError::VehicleDesign {
                        vehicle: handle.index(),
                        source,
                    })?;
            }
            let next_binding = rebind_parking_delta(candidate, rebinding, handle, *parking)?;
            let current_binding = candidate.committed.parking.binding(handle);
            let next_route_ref = (current.route != next_state.route)
                .then(|| checked_candidate_route_ref(candidate, next_state.route))
                .transpose()?;

            candidate
                .committed
                .vehicles
                .try_prepare_state(slot_index, Some(next_state))
                .map_err(|_| CutoverError::StagingAllocFailed)?;
            candidate.unregister_overlap_vehicle(current);
            remove_candidate_parking_binding(candidate, handle, current_binding);
            insert_candidate_parking_binding(candidate, handle, next_binding)?;
            if let Some(next_route_ref) = next_route_ref {
                candidate.release_route_ref(current.route);
                commit_candidate_route_ref(candidate, next_state.route, next_route_ref);
            }
            candidate.committed.vehicles.slot_mut(slot_index).state = Some(next_state);
            if let Some(reservation) = rebound {
                candidate.install_rebound_conflict(reservation);
            }
            candidate.rebase_clearing_duties(current, next_state.route_edge_index);
            candidate.rebuild_active_order();
            revalidate_vehicle_on(candidate, handle)?;
            if overlap_was_current {
                candidate
                    .try_register_overlap_vehicle(next_state)
                    .map_err(|()| CutoverError::StagingAllocFailed)?;
            }
        }
        JournalRecord::VehicleParkingSpawned {
            vehicle, parking, ..
        } => {
            let state = vehicle_state_from_delta(base_revision, candidate, rebinding, vehicle)?;
            let handle = state.handle;
            let binding = rebind_parking_delta(candidate, rebinding, handle, *parking)?;
            if !matches!(binding, Some(ParkingBinding::Occupied(_))) {
                return Err(CutoverError::ParkingRevalidationFailed {
                    vehicle: handle.index(),
                });
            }
            let route_ref = checked_candidate_route_ref(candidate, state.route)?;
            let slot_index =
                usize::try_from(vehicle.slot).map_err(|_| CutoverError::ReplayInconsistent)?;
            let staged = crate::kernel::tables::VehicleSlot {
                generation: vehicle.generation,
                state: Some(state),
            };
            candidate
                .committed
                .vehicles
                .try_prepare_state(slot_index, Some(state))
                .map_err(|_| CutoverError::StagingAllocFailed)?;
            candidate
                .committed
                .live_order
                .try_reserve_exact(1)
                .map_err(|_| CutoverError::StagingAllocFailed)?;
            if slot_index == candidate.committed.vehicles.len() {
                candidate
                    .committed
                    .vehicles
                    .try_reserve_exact(1)
                    .map_err(|_| CutoverError::StagingAllocFailed)?;
                candidate.committed.vehicles.push(staged);
            } else {
                if candidate.committed.free_vehicles.last().copied() != Some(slot_index) {
                    return Err(CutoverError::ReplayInconsistent);
                }
                let mut existing = candidate
                    .committed
                    .vehicles
                    .get_mut(slot_index)
                    .ok_or(CutoverError::ReplayInconsistent)?;
                if existing.state.is_some() || existing.generation != vehicle.generation {
                    return Err(CutoverError::ReplayInconsistent);
                }
                candidate.committed.free_vehicles.pop();
                *existing = staged;
            }
            candidate.committed.live_order.push(handle);
            commit_candidate_route_ref(candidate, state.route, route_ref);
            insert_candidate_parking_binding(candidate, handle, binding)?;
            revalidate_vehicle_on(candidate, handle)?;
        }
        JournalRecord::VehicleDespawned {
            slot,
            generation,
            order_index,
            recyclable,
            generation_after,
            waiting_release,
            ..
        } => {
            let handle = VehicleHandle::new(*slot, *generation);
            let slot_index =
                usize::try_from(*slot).map_err(|_| CutoverError::ReplayInconsistent)?;
            let state = candidate
                .committed
                .vehicles
                .get(slot_index)
                .and_then(|slot| slot.state)
                .ok_or(CutoverError::ReplayInconsistent)?;
            if state.handle != handle {
                return Err(CutoverError::ReplayInconsistent);
            }
            if !waiting_release_matches(candidate, rebinding, state, *waiting_release) {
                return Err(CutoverError::ReplayInconsistent);
            }
            let order_index =
                usize::try_from(*order_index).map_err(|_| CutoverError::ReplayInconsistent)?;
            if candidate.committed.live_order.get(order_index).copied() != Some(handle) {
                return Err(CutoverError::ReplayInconsistent);
            }
            if *recyclable {
                if generation.checked_add(1) != Some(*generation_after) {
                    return Err(CutoverError::ReplayInconsistent);
                }
                candidate
                    .committed
                    .free_vehicles
                    .try_reserve_exact(1)
                    .map_err(|_| CutoverError::StagingAllocFailed)?;
            } else if *generation != u32::MAX || *generation_after != *generation {
                return Err(CutoverError::ReplayInconsistent);
            }

            candidate.unregister_overlap_vehicle(state);
            let binding = candidate.committed.parking.binding(handle);
            remove_candidate_parking_binding(candidate, handle, binding);
            crate::kernel::conflict::ConflictWrite::new(
                &mut candidate.committed.conflict,
                &mut candidate.derived.conflict,
                &mut candidate.workspace.conflict,
            )
            .release_vehicle(handle, candidate.committed.time_ms);
            candidate.clear_conflict_eligibility(handle);
            candidate.release_route_ref(state.route);
            candidate.committed.live_order.remove(order_index);
            let mut slot = candidate.committed.vehicles.slot_mut(slot_index);
            slot.state = None;
            slot.generation = *generation_after;
            drop(slot);
            if *recyclable {
                candidate.committed.free_vehicles.push(slot_index);
            }
            candidate.rebuild_active_order();
        }
    }
    // 纯路线记录不改变车辆 membership、queue 或 counter；无需扫描 live 车辆重建。
    if !matches!(
        record,
        JournalRecord::RouteRegistered { .. } | JournalRecord::RouteRemoved { .. }
    ) {
        #[cfg(test)]
        REPLAY_REBUILD_COUNTS.with(|counts| {
            let (active, waiting) = counts.get();
            counts.set((active, waiting + 1));
        });
        if !candidate.rebuild_waiting_aggregate_from_semantics() {
            return Err(CutoverError::WaitingRevalidationFailed);
        }
    }
    Ok(())
}

fn compile_candidate_route(
    base_revision: &SharedNetworkRevision,
    candidate: &crate::kernel::state::WorldState,
    rebinding: &CrossRevisionRebinding,
    edges: &[LaneEdgeOrdinal],
    windows: &[(u32, laneflow_static_network::vehicle::HandoffBinding)],
) -> Result<crate::kernel::tables::CompiledRoute, CutoverError> {
    rebinding
        .compile_route_with_windows(
            base_revision,
            candidate.binding.revision.as_ref(),
            edges,
            windows,
            candidate.committed.live_route_conflict_occurrence_count,
            candidate
                .binding
                .config
                .route_conflict_occurrence_capacity(),
        )
        .map_err(|error| match error {
            crate::RouteError::AllocationFailed => CutoverError::StagingAllocFailed,
            crate::RouteError::ConflictOccurrenceCapacityExceeded {
                current,
                added,
                capacity,
            } => CutoverError::ConflictOccurrenceCapacityExceeded {
                total: current.saturating_add(added),
                capacity,
            },
            _ => CutoverError::RouteRevalidationFailed,
        })
}

#[cfg(test)]
mod tests {
    mod profile_binding;

    #[test]
    fn execution_plan_prepare_and_commit_fail_closed_then_publish_fresh_workset() {
        use crate::kernel::execution::{
            RESOURCE_TEST_LOCK, WorldExecution, with_plan_failure, worker_starts,
        };
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let mut world = installed_world(ORACLE_BASE, "fixture://execution-source");
        let (entry, exit) = entry_exit(&world);
        let route = world
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .unwrap();
        spawn_on(&mut world, route, 1_000, 0);
        let execution = crate::ExecutionConfig::new(std::num::NonZeroU32::new(3).unwrap());
        world.execution = WorldExecution::start_private(execution, &world.state);
        let ids = world.execution.thread_ids();
        let starts = worker_starts();
        let old_root = world.revision();
        let old_generation = world.world_generation();
        let baseline = deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap();
        let target = revision(ORACLE_TARGET);
        let descriptor = descriptor_for(&world, *target.canonical_origin(), ORACLE_LFSD);
        let error = with_plan_failure(|| {
            world.prepare_cross_revision_cutover(
                Arc::clone(&target),
                source_for(*target.canonical_origin(), "fixture://execution-target"),
                &descriptor,
                ORACLE_LFSD,
                &preflight_limits(),
                &CutoverTransactionLimits::default(),
            )
        })
        .err()
        .unwrap();
        assert_eq!(
            error,
            CutoverError::ExecutionPlan(crate::ExecutionPlanError::ReservationFailed)
        );
        assert!(world.migration_journal_stats().is_none());
        assert_eq!(
            baseline,
            deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap()
        );
        let mut tx = prepare(
            &mut world,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        assert_eq!(tx.candidate.as_ref().unwrap().plan.work_len(), 1);
        spawn_on(&mut world, route, 20_000, 0);
        tx.pump(&mut world).unwrap();
        assert_eq!(tx.candidate.as_ref().unwrap().plan.work_len(), 2);
        let before_commit = deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap();
        let error = with_plan_failure(|| tx.commit(&mut world)).err().unwrap();
        assert_eq!(
            error,
            CutoverError::ExecutionPlan(crate::ExecutionPlanError::ReservationFailed)
        );
        assert!(Arc::ptr_eq(&world.revision(), &old_root));
        assert_eq!(world.world_generation(), old_generation);
        assert_eq!(
            before_commit,
            deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap()
        );
        assert!(world.migration_journal_stats().is_none());
        world.execution.active_plan.assert_binding(&world.state);
        let mut tx = prepare(
            &mut world,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        let active_plan_bytes = world.execution.active_plan.retained_bytes();
        let candidate = tx.candidate.as_mut().unwrap();
        let candidate_plan_bytes = candidate.plan.retained_bytes();
        let candidate_state_bytes = candidate.state.retained_memory().world_owned_bytes();
        candidate.admin.migration_epoch = 999;
        let active_epoch = world.state.admin.migration_epoch;
        let command_cursor = world.command_cursor();
        let event_cursor = world.event_cursor();
        let started = std::time::Instant::now();
        let _commit = tx.commit(&mut world).unwrap();
        let quiet_ns = started.elapsed().as_nanos();
        assert_eq!(world.state.admin.migration_epoch, active_epoch);
        assert_eq!(world.command_cursor(), command_cursor);
        assert_eq!(world.event_cursor(), event_cursor + 1);
        assert_eq!(world.execution.thread_ids(), ids);
        assert_eq!(worker_starts(), starts);
        world.execution.active_plan.assert_binding(&world.state);
        assert_eq!(world.execution.active_plan.work_len(), 2);
        world.step(TickInput::new(100)).unwrap();
        eprintln!(
            "execution-cutover-memory active_plan_bytes={active_plan_bytes} candidate_plan_bytes={candidate_plan_bytes} final_plan_bytes={} retired_plan_bytes={active_plan_bytes} candidate_state_bytes={candidate_state_bytes} diagnostic_quiet_ns={quiet_ns}",
            world.execution.active_plan.retained_bytes()
        );
    }

    /// 跨修订切换（prepare → 在途 tick 追赶 → commit）后首拍（#705 审阅：
    /// 小场景关键组合移入 lib）：多 worker 配置下的运行经强制分发在关键拍真实走
    /// P2 分发（`WaitingPreviewPathCounts` 证明），切换前后逐步 digest/
    /// 决策/事件与 worker=1 参考一致。
    #[test]
    fn dispatch_matches_after_cross_revision_cutover_first_tick() {
        use crate::kernel::execution::RESOURCE_TEST_LOCK;
        use crate::kernel::execution::WorldExecution;
        use crate::kernel::waiting::{
            WaitingPreviewPathCounts, force_preview_dispatch, preview_path_counts,
        };
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let _force = force_preview_dispatch();
        const PRE_TICKS: usize = 2;
        const POST_TICKS: usize = 4;
        let total_ticks = PRE_TICKS + 1 + POST_TICKS;
        let mut reference: Option<Vec<String>> = None;
        for &workers in &[1_u32, 2, 4] {
            let counts_before = preview_path_counts();
            let mut world = installed_world(ORACLE_BASE, "fixture://dispatch-cross-revision");
            let (entry, exit) = entry_exit(&world);
            let route = world
                .register_route(RouteRegisterInput::new(vec![entry, exit]))
                .unwrap();
            spawn_on(&mut world, route, 1_000, 0);
            world.execution = WorldExecution::start_private(
                crate::ExecutionConfig::new(std::num::NonZeroU32::new(workers).unwrap()),
                &world.state,
            );
            let tick_record = |world: &TrafficWorld| {
                let snapshot = world.capture_snapshot().unwrap();
                format!(
                    "{:?}|{:?}|{:?}|{:?}",
                    crate::deterministic_state_digest(&snapshot).unwrap(),
                    world.latest_waiting_decisions(),
                    world.latest_conflict_decisions(),
                    (world.tick_index(), world.time_ms()),
                )
            };
            let mut records = Vec::with_capacity(total_ticks);
            for _ in 0..PRE_TICKS {
                world.step(TickInput::new(100)).unwrap();
                records.push(tick_record(&world));
            }
            let mut tx = prepare(
                &mut world,
                ORACLE_TARGET,
                ORACLE_LFSD,
                &CutoverTransactionLimits::default(),
            );
            tx.pump(&mut world).unwrap();
            // 在途 tick 追赶：候选随世界一起步进，仍在旧根对象上。
            world.step(TickInput::new(100)).unwrap();
            records.push(tick_record(&world));
            let _commit = tx.commit(&mut world).unwrap();
            for _ in 0..POST_TICKS {
                world.step(TickInput::new(100)).unwrap();
                records.push(tick_record(&world));
            }
            let counts = preview_path_counts();
            let delta = WaitingPreviewPathCounts {
                dispatched: counts.dispatched - counts_before.dispatched,
                fused: counts.fused - counts_before.fused,
                slot_fallback: counts.slot_fallback - counts_before.slot_fallback,
            };
            if workers == 1 {
                assert_eq!(
                    delta,
                    WaitingPreviewPathCounts {
                        dispatched: 0,
                        fused: total_ticks,
                        slot_fallback: 0,
                    },
                    "worker=1 必须全融合"
                );
            } else {
                assert_eq!(
                    delta,
                    WaitingPreviewPathCounts {
                        dispatched: total_ticks,
                        fused: 0,
                        slot_fallback: 0,
                    },
                    "workers={workers} 必须每拍真实分发"
                );
            }
            if let Some(reference) = &reference {
                assert_eq!(
                    records, *reference,
                    "workers={workers} 跨修订切换后对拍发散"
                );
            } else {
                reference = Some(records);
            }
        }
    }

    #[test]
    fn absent_deltas_accept_completed_owner() {
        let mut world = installed_world(ORACLE_BASE, "fixture://round2-replay");
        let (entry, exit) = entry_exit(&world);
        let route = world
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .unwrap();
        let length = world.traffic().lane_lengths_millimetres()[exit.index()];
        let owner = world
            .state
            .place_existing_active_vehicle(
                crate::VehicleSpawnInput::new(
                    laneflow_static_contract::VehicleProfileOrdinal::from_raw(0),
                    route,
                    1,
                    length,
                    10_000,
                )
                .with_open_entrance(),
            )
            .unwrap();
        world.step(TickInput::new(100)).unwrap();
        assert_eq!(
            world.vehicle(owner).unwrap().status(),
            crate::VehicleStatus::Completed
        );
        let base = world.revision();
        let rebinding = CrossRevisionRebinding::build(base.identity(), base.identity()).unwrap();
        world.state.arm_migration_journal(4_096).unwrap();
        let journal = world.state.admin.migration_journal.as_mut().unwrap();
        journal.begin_tick(2, 200);
        journal.tick_conflict_eligibility(owner, None);
        journal.tick_conflict_authority_absent(owner);
        journal.finish_tick();
        let JournalRecord::Tick {
            conflict_eligibility,
            conflict_authorities,
            ..
        } = journal.records_from(0).next().unwrap()
        else {
            panic!("tick record");
        };
        let eligibility = conflict_eligibility.to_vec();
        let authority = conflict_authorities.to_vec();
        let eligibility_result =
            apply_conflict_tick_deltas(&base, &mut world.state, &rebinding, &eligibility, &[], &[]);
        let authority_result =
            apply_conflict_tick_deltas(&base, &mut world.state, &rebinding, &[], &authority, &[]);
        assert_eq!((eligibility_result, authority_result), (Ok(()), Ok(())));
    }

    use laneflow_format::{FormatLimits, check_canonical_network_input};
    use laneflow_static_contract::{
        ExactByteLength, ParkingSpaceOrdinal, SEMANTIC_DIFF_FORMAT_VERSION, Sha256Digest,
        VehicleProfileOrdinal,
    };
    use laneflow_static_network::{
        CanonicalNetworkOrigin, SharedNetworkBuildLimits, SharedNetworkBuildOptions,
        SpatialBuildOption, build_shared_network_revision,
    };
    use sha2::Digest as _;

    use super::*;
    use crate::{
        CutoverEvent, LeaveParkingTarget, LfcaOriginBinding, ObservationError,
        ObservationExportMode, ObservationSelection, ParkedVehicleSpawnInput, ParkingTarget,
        ReserveParkingTarget, RouteRegisterInput, SemanticDiffOriginBinding, TickInput,
        VehicleSpawnInput, VehicleStatus, WorldConfig,
    };

    const ORACLE_BASE: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/oracle-base.lfca"
    );
    const ORACLE_TARGET: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/oracle-target.lfca"
    );
    const ORACLE_LFSD: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/oracle-expected.lfsd"
    );
    const BASE: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/base.lfca"
    );
    const TARGET: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/target.lfca"
    );
    const LFSD_BYTES: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/expected.lfsd"
    );

    fn revision(bytes: &[u8]) -> Arc<SharedNetworkRevision> {
        let input = check_canonical_network_input(bytes, FormatLimits::HARD)
            .expect("checked canonical network input");
        build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::Omit,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .expect("shared network revision")
    }

    fn source_for(origin: CanonicalNetworkOrigin, key: &str) -> CommittedNetworkSource {
        CommittedNetworkSource::Published {
            reference: crate::PublishedLfcaReference::new(
                key,
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("non-empty key"),
        }
    }

    fn preflight_limits() -> CutoverPreflightLimits {
        CutoverPreflightLimits::new(1_048_576)
    }

    fn descriptor_for(
        world: &TrafficWorld,
        target_origin: CanonicalNetworkOrigin,
        lfsd: &[u8],
    ) -> NetworkRevisionCutoverDescriptor {
        let digest: [u8; 32] = sha2::Sha256::digest(lfsd).into();
        NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(
                *world.state.binding.revision.canonical_origin(),
            ),
            LfcaOriginBinding::from_canonical_origin(target_origin),
            Some(SemanticDiffOriginBinding::new(
                SEMANTIC_DIFF_FORMAT_VERSION,
                Sha256Digest::from_bytes(digest),
                ExactByteLength::new(u64::try_from(lfsd.len()).expect("fits u64")),
            )),
            MigrationPolicyKind::CrossRevisionDirect,
            world.world_binding(),
        )
    }

    fn installed_world(bytes: &[u8], key: &str) -> TrafficWorld {
        let revision = revision(bytes);
        let origin = *revision.canonical_origin();
        TrafficWorld::install(WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: std::sync::Arc::clone(&revision),
            config: WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: source_for(origin, key),
            world_id: WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        })
        .expect("install")
    }

    fn entry_exit(world: &TrafficWorld) -> (LaneEdgeOrdinal, LaneEdgeOrdinal) {
        let traffic = world.traffic();
        for raw in 0..traffic.lane_edge_count() {
            let edge = LaneEdgeOrdinal::from_raw(raw);
            if let Some(successor) = traffic
                .successors(edge)
                .and_then(|items| items.first().copied())
            {
                return (edge, successor);
            }
        }
        panic!("fixture exposes a connected edge pair");
    }

    fn spawn_on(
        world: &mut TrafficWorld,
        route: RouteHandle,
        progress: u32,
        speed: u32,
    ) -> VehicleHandle {
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    progress,
                    speed,
                )
                .with_open_entrance(),
            )
            .expect("spawn")
    }

    fn prepare(
        world: &mut TrafficWorld,
        target_bytes: &[u8],
        lfsd: &[u8],
        limits: &CutoverTransactionLimits,
    ) -> CutoverTransaction<'static> {
        let target_revision = revision(target_bytes);
        let target_origin = *target_revision.canonical_origin();
        let descriptor = descriptor_for(world, target_origin, lfsd);
        world
            .prepare_cross_revision_cutover(
                target_revision,
                source_for(target_origin, "fixture://cutover-target"),
                &descriptor,
                lfsd,
                &preflight_limits(),
                limits,
            )
            .expect("prepare")
    }

    #[test]
    fn promotion_replaces_source_live_positions_with_candidate_cache() {
        let mut world = installed_world(ORACLE_BASE, "fixture://live-position-source");
        let (entry, exit) = entry_exit(&world);
        let route = world
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .unwrap();
        let vehicle = spawn_on(&mut world, route, 10_000, 0);
        assert!(world.state.prepare_active_insertion(vehicle).is_some());
        assert!(
            world
                .state
                .derived
                .live_order_index
                .retained_logical_bytes()
                > 0
        );
        let transaction = prepare(
            &mut world,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        assert_eq!(
            transaction
                .candidate
                .as_ref()
                .unwrap()
                .derived
                .live_order_index
                .retained_logical_bytes(),
            0
        );
        let _commit = transaction.commit(&mut world).unwrap();
        assert_eq!(
            world
                .state
                .derived
                .live_order_index
                .retained_logical_bytes(),
            0
        );
        assert!(world.state.prepare_active_insertion(vehicle).is_some());
        assert_eq!(world.state.derived.active_order, world.live_vehicles());
    }

    #[test]
    fn quiescent_commit_does_not_rerun_full_conflict_migration() {
        crate::admin::cutover_migration::reset_conflict_migration_calls();
        let mut world = installed_world(ORACLE_BASE, "fixture://conflict-plan-source");
        let transaction = prepare(
            &mut world,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        assert_eq!(
            crate::admin::cutover_migration::conflict_migration_calls(),
            1
        );
        let _commit = transaction
            .commit(&mut world)
            .expect("targeted Conflict floor finalization commits");
        assert_eq!(
            crate::admin::cutover_migration::conflict_migration_calls(),
            1,
            "quiescent commit must not rerun full Conflict migration"
        );
    }

    #[test]
    fn lifecycle_replay_keeps_overlap_index_current_without_per_record_rebuild() {
        use crate::kernel::spawn_overlap::overlap_rebuilds;
        let mut world = installed_world(ORACLE_BASE, "fixture://overlap-replay");
        let (entry, exit) = entry_exit(&world);
        let route = world
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .unwrap();
        spawn_on(&mut world, route, 10_000, 0);
        let mut tx = prepare(
            &mut world,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        let before = overlap_rebuilds();
        let transient = spawn_on(&mut world, route, 20_000, 0);
        spawn_on(&mut world, route, 30_000, 0);
        tx.pump(&mut world).unwrap();
        assert_eq!(overlap_rebuilds(), before);
        world.despawn_vehicle(transient).unwrap();
        let reused = spawn_on(&mut world, route, 20_000, 0);
        tx.pump(&mut world).unwrap();
        assert_eq!(overlap_rebuilds(), before);
        let candidate = tx.candidate.as_ref().unwrap();
        let state = candidate.vehicle_state(reused).unwrap();
        assert_eq!(
            candidate.indexed_overlap_blocker(state.route, 0, 20_000, state.length_mm, None),
            Some(reused)
        );
        // 一批位置变化后只冷重建一次；后续生命周期记录继续增量维护。
        world.step(TickInput::new(100)).unwrap();
        spawn_on(&mut world, route, 40_000, 0);
        spawn_on(&mut world, route, 50_000, 0);
        tx.pump(&mut world).unwrap();
        assert_eq!(overlap_rebuilds(), before + 1);
        world.state.derived.spawn_overlap = Default::default();
        let _commit = tx.commit(&mut world).unwrap();
        assert_eq!(overlap_rebuilds(), before + 1);
        assert!(world.state.derived.spawn_overlap.is_current());
    }

    #[test]
    fn overlap_staging_failure_preserves_source_and_can_retry() {
        use crate::kernel::spawn_overlap::with_overlap_allocation_failure_after;
        let mut world = installed_world(ORACLE_BASE, "fixture://overlap-allocation");
        let (entry, exit) = entry_exit(&world);
        let route = world
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .unwrap();
        spawn_on(&mut world, route, 10_000, 0);
        let before = deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap();
        let target = revision(ORACLE_TARGET);
        let origin = *target.canonical_origin();
        let descriptor = descriptor_for(&world, origin, ORACLE_LFSD);
        let result = with_overlap_allocation_failure_after(0, || {
            world.prepare_cross_revision_cutover(
                target,
                source_for(origin, "fixture://overlap-target"),
                &descriptor,
                ORACLE_LFSD,
                &preflight_limits(),
                &CutoverTransactionLimits::default(),
            )
        });
        assert!(matches!(result, Err(CutoverError::StagingAllocFailed)));
        assert!(world.migration_journal_stats().is_none());
        assert_eq!(
            deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap(),
            before
        );
        let mut tx = prepare(
            &mut world,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        // 静默点也走同一错误结算；丢弃候选冷缓存使实际预留失败可注入。
        tx.candidate.as_mut().unwrap().derived.spawn_overlap = Default::default();
        let result = with_overlap_allocation_failure_after(1, || tx.commit(&mut world));
        assert!(matches!(result, Err(CutoverError::StagingAllocFailed)));
        assert!(world.migration_journal_stats().is_none());
        assert_eq!(
            deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap(),
            before
        );
        let _commit = prepare(
            &mut world,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        )
        .commit(&mut world)
        .unwrap();
    }

    #[test]
    fn conflict_authority_journal_replay_preserves_updates_without_full_remigration() {
        let (mut source, vehicle) =
            crate::admin::format_admission::tests::world_with_conflict_reservation();
        let target_revision = crate::admin::cutover::tests::transaction_tests::revision(true);
        let target_origin = *target_revision.canonical_origin();
        let rebinding = CrossRevisionRebinding::build(
            source.state.binding.revision.identity(),
            target_revision.identity(),
        )
        .expect("same semantics rebind");
        let mut candidate = crate::admin::cutover_migration::migrate_structural_clone(
            &source.state,
            target_revision,
            source_for(target_origin, "fixture://conflict-journal-target"),
            &rebinding,
        )
        .expect("baseline Conflict migration");

        let source_state = source.state.vehicle_state(vehicle).expect("source vehicle");
        let traversal = source_state
            .maneuver_traversal
            .expect("source Clearing traversal");
        let exit_route_edge_index = source
            .state
            .compiled_route(source_state.route)
            .expect("source route")
            .maneuvers[traversal.maneuver_occurrence_index as usize]
            .exit_route_edge_index;
        for world in [&mut source.state, &mut candidate] {
            let mut vehicle_slot = world.committed.vehicles.slot_mut(vehicle.index() as usize);
            let state = vehicle_slot.state.as_mut().expect("Clearing vehicle");
            state.route_edge_index = exit_route_edge_index;
            state.progress_mm = 0;
            state.carry_um = 0;
        }
        let source_state = source
            .state
            .vehicle_state(vehicle)
            .expect("advanced source vehicle");
        let parking_update = JournalRecord::VehicleParkingUpdated {
            command_cursor: source.command_cursor(),
            vehicle: VehicleDelta::from_state(
                &source_state,
                source.state.compiled_route(source_state.route),
            )
            .unwrap(),
            parking: ParkingBindingDelta::new(None, None),
        };
        apply_record(
            &source.state.binding.revision,
            &mut candidate,
            &rebinding,
            &parking_update,
        )
        .expect("parking delta preserves Clearing after the front passes maneuver exit");
        assert!(candidate.conflict_reservation(vehicle).is_some());

        source
            .state
            .arm_migration_journal(4_096)
            .expect("arm journal");
        source
            .despawn_vehicle(vehicle)
            .expect("despawn authority owner");
        let record = source
            .state
            .migration_journal()
            .expect("journal")
            .records_from(0)
            .next()
            .expect("despawn record");
        apply_record(
            &source.state.binding.revision,
            &mut candidate,
            &rebinding,
            &record,
        )
        .expect("despawn delta releases candidate Conflict authority");
        assert!(!candidate.conflict_read().has_authority(vehicle));
        assert!(candidate.committed.conflict_eligibility.is_empty());
        assert!(candidate.conflict_state_valid());
        assert_eq!(
            source
                .capture_snapshot()
                .expect("source snapshot")
                .conflict_lag_states,
            candidate
                .capture_snapshot()
                .expect("candidate snapshot")
                .conflict_lag_states
        );
    }

    #[test]
    fn production_conflict_ticks_replay_acquire_stage_clear_and_lag_without_remigration() {
        let (mut source, vehicle) =
            crate::admin::format_admission::tests::world_with_conflict_eligibility();
        source
            .state
            .committed
            .vehicles
            .slot_mut(vehicle.index() as usize)
            .state
            .as_mut()
            .expect("source vehicle")
            .speed_mm_s = 1_000;
        let target_revision = crate::admin::cutover::tests::transaction_tests::revision(false);
        let target_origin = *target_revision.canonical_origin();
        let rebinding = CrossRevisionRebinding::build(
            source.state.binding.revision.identity(),
            target_revision.identity(),
        )
        .expect("same semantic identities rebind");
        let mut candidate = crate::admin::cutover_migration::migrate_structural_clone(
            &source.state,
            target_revision,
            source_for(
                target_origin,
                "fixture://production-conflict-journal-target",
            ),
            &rebinding,
        )
        .expect("baseline Conflict migration");
        source
            .state
            .arm_migration_journal(64 * 1_024)
            .expect("arm journal");
        let mut offset = 0;
        let mut saw_reservation = false;
        let mut saw_actual_clear = false;
        for _ in 0..2_048 {
            source
                .step(TickInput::new(100))
                .expect("production Conflict tick");
            let journal = source.state.migration_journal().expect("armed journal");
            let mut records = journal.records_from(offset);
            let record = records.next().expect("one Tick record");
            offset = records.offset();
            assert!(
                records.next().is_none(),
                "one source step emits one Tick record"
            );
            apply_record(
                &source.state.binding.revision,
                &mut candidate,
                &rebinding,
                &record,
            )
            .expect("candidate replays production Conflict delta");
            assert_same_committed(&source, &candidate);
            assert!(candidate.conflict_state_valid());
            assert_eq!(
                candidate
                    .conflict_reservation(vehicle)
                    .map(|r| r.downstream_target()),
                source
                    .conflict_reservation(vehicle)
                    .map(|r| r.downstream_target())
            );
            saw_reservation |= source.conflict_reservation(vehicle).is_some();
            saw_actual_clear |=
                source
                    .state
                    .conflict_read()
                    .persisted_lag_rows()
                    .any(|(_, reference)| {
                        matches!(reference, crate::ConflictLagReference::ActualClear(_))
                    });
            if saw_reservation
                && saw_actual_clear
                && source.vehicle(vehicle).unwrap().status() == VehicleStatus::Completed
            {
                break;
            }
        }
        assert!(
            saw_reservation,
            "formal tick acquires a Conflict reservation"
        );
        assert!(
            saw_actual_clear,
            "tail clear publishes an ActualClear lag reference"
        );
        assert!(source.conflict_reservation(vehicle).is_none());
        assert_eq!(
            source.vehicle(vehicle).unwrap().status(),
            VehicleStatus::Completed
        );
        assert_eq!(
            candidate.vehicle(vehicle).unwrap().status(),
            VehicleStatus::Completed
        );
        assert_eq!(
            source
                .capture_snapshot()
                .expect("source snapshot")
                .conflict_lag_states,
            candidate
                .capture_snapshot()
                .expect("candidate snapshot")
                .conflict_lag_states
        );
    }

    fn assert_same_committed(cut: &TrafficWorld, plain: &crate::kernel::state::WorldState) {
        crate::admin::cutover_migration::assert_committed_logical_state_equal(&cut.state, plain);
    }

    fn first_waiting_world(
        base: Arc<SharedNetworkRevision>,
        distance_to_gate_mm: u32,
        speed_mm_s: u32,
    ) -> (TrafficWorld, VehicleHandle) {
        let origin = *base.canonical_origin();
        let mut world = TrafficWorld::install(WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&base),
            revision: std::sync::Arc::clone(&base),
            config: WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 4,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: source_for(origin, "fixture://first-waiting"),
            world_id: WorldId::new(282),
            policy_selection: crate::test_policy::selection(&base),
        })
        .expect("world");
        let edges = world
            .traffic()
            .maneuvers()
            .maneuver_path(laneflow_static_contract::ManeuverPathOrdinal::from_raw(0))
            .expect("path")
            .edges()
            .to_vec();
        let length = world.traffic().lane_lengths_millimetres()[edges[0].index()];
        let route = world
            .register_route(RouteRegisterInput::new(edges))
            .expect("route");
        let vehicle = spawn_on(&mut world, route, length - distance_to_gate_mm, speed_mm_s);
        assert!(
            world
                .state
                .vehicle_state(vehicle)
                .expect("vehicle")
                .maneuver_traversal
                .is_none()
        );
        (world, vehicle)
    }

    fn prepare_first_waiting(
        world: &mut TrafficWorld,
        target: Arc<SharedNetworkRevision>,
        lfsd: &[u8],
    ) -> Result<CutoverTransaction<'static>, CutoverError> {
        let origin = *target.canonical_origin();
        let descriptor = descriptor_for(world, origin, lfsd);
        world.prepare_cross_revision_cutover(
            target,
            source_for(origin, "fixture://first-waiting-target"),
            &descriptor,
            lfsd,
            &preflight_limits(),
            &CutoverTransactionLimits::default(),
        )
    }

    #[test]
    fn migration_rejects_a_maneuver_traversal_with_a_missing_gate() {
        let (base, target, lfsd) = crate::kernel::waiting::tests::first_waiting_cutover_pair();
        let (mut world, vehicle) = first_waiting_world(base, 1, 1_000);
        let before = world.state.vehicle_state(vehicle).unwrap();
        let invalid = crate::ManeuverTraversalState {
            route: before.route,
            maneuver_occurrence_index: 0,
            phase: crate::ManeuverTraversalPhase::PreGate {
                next_gate_hop: u32::MAX,
            },
        };
        let mut state = before;
        state.maneuver_traversal = Some(invalid);
        world
            .state
            .committed
            .vehicles
            .slot_mut(vehicle.index() as usize)
            .state = Some(state);
        assert_eq!(
            prepare_first_waiting(&mut world, target, &lfsd).err(),
            Some(CutoverError::VehicleRevalidationFailed {
                vehicle: vehicle.index()
            }),
        );
        assert!(world.state.migration_journal().is_none());
        assert_eq!(world.state.vehicle_state(vehicle), Some(state));
    }

    #[test]
    fn first_waiting_coverage_initializes_pre_gate_through_prepare_pump_commit() {
        let (base, target, lfsd) = crate::kernel::waiting::tests::first_waiting_cutover_pair();
        // 上游移动和恰好未 crossing 的 Gate boundary 都允许建立零历史 PreGate。
        for (distance, ticks) in [(100_000, 2), (0, 0)] {
            let (mut world, vehicle) = first_waiting_world(Arc::clone(&base), distance, 1_000);
            let before_generation = world.world_generation();
            let mut tx =
                prepare_first_waiting(&mut world, Arc::clone(&target), &lfsd).expect("prepare");
            for _ in 0..ticks {
                world
                    .step(TickInput::new(100))
                    .expect("source step before Gate");
            }
            let source_motion = world.state.vehicle_state(vehicle).expect("source");
            assert!(source_motion.maneuver_traversal.is_none());
            assert!(tx.pump(&mut world).expect("pump").caught_up);
            let _commit = tx
                .commit(&mut world)
                .expect("commit including independent digest");
            let migrated = world.state.vehicle_state(vehicle).expect("migrated");
            assert!(matches!(
                migrated.maneuver_traversal.expect("PreGate").phase,
                crate::ManeuverTraversalPhase::PreGate { next_gate_hop: 0 }
            ));
            assert!(migrated.waiting_membership.is_none());
            let mut motion = migrated;
            motion.maneuver_traversal = None;
            assert_eq!(motion, source_motion);
            assert_ne!(world.world_generation(), before_generation);
            assert_eq!(world.state.committed.waiting_zones[0].occupancy, 0);
            assert_eq!(
                world.state.committed.waiting_zones[0].next_admission_sequence,
                0
            );
            let captured = world.capture_snapshot().expect("capture");
            let bytes = crate::encode_lfrs(&captured);
            let restored = crate::restore_lfrs(
                &bytes,
                world.revision(),
                world.profiles().profile_set().clone(),
                world.committed_source().clone(),
                world.config(),
                crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
                crate::SnapshotRestoreLimits::new(16 * 1_024 * 1_024, 4 * 1_024),
            )
            .expect("new authority roundtrip");
            assert_eq!(
                deterministic_state_digest(&captured).unwrap(),
                deterministic_state_digest(&restored.world().capture_snapshot().unwrap()).unwrap()
            );
            if distance == 0 {
                world
                    .step(TickInput::new(100))
                    .expect("first real admission after cutover");
                assert!(
                    world
                        .state
                        .vehicle_state(vehicle)
                        .unwrap()
                        .waiting_membership
                        .is_some()
                );
                assert_eq!(
                    world.state.committed.waiting_zones[0].next_admission_sequence,
                    1
                );
            }
        }
    }

    #[test]
    fn first_waiting_coverage_rejects_crossed_gate_and_preserves_source() {
        let (base, target, lfsd) = crate::kernel::waiting::tests::first_waiting_cutover_pair();
        for prepare_before_crossing in [false, true] {
            let (mut world, vehicle) = first_waiting_world(Arc::clone(&base), 1, 1_000);
            let mut tx = prepare_before_crossing.then(|| {
                prepare_first_waiting(&mut world, Arc::clone(&target), &lfsd)
                    .expect("prepare upstream")
            });
            world
                .step(TickInput::new(100))
                .expect("source crosses Gate");
            assert_eq!(
                world.state.vehicle_state(vehicle).unwrap().route_edge_index,
                1
            );
            let before = world.capture_snapshot().expect("source before rejection");
            let error = if let Some(tx) = tx.as_mut() {
                tx.pump(&mut world).unwrap_err()
            } else {
                prepare_first_waiting(&mut world, Arc::clone(&target), &lfsd)
                    .err()
                    .expect("reject interior")
            };
            assert_eq!(
                error,
                CutoverError::VehicleRevalidationFailed {
                    vehicle: vehicle.index()
                }
            );
            assert_eq!(world.capture_snapshot().expect("unchanged"), before);
            assert!(world.state.migration_journal().is_none());
            world
                .step(TickInput::new(100))
                .expect("source can continue");
        }
    }

    #[test]
    fn clearing_delta_keeps_conflict_phase_when_target_adds_waiting_coverage() {
        let (base, target, lfsd) = crate::kernel::waiting::tests::first_waiting_cutover_pair();
        let (mut world, vehicle) = first_waiting_world(base, 1, 1_000);
        let tx = prepare_first_waiting(&mut world, target, &lfsd).expect("prepare upstream");
        world
            .step(TickInput::new(100))
            .expect("source crosses the admission Gate");

        let state = world.state.vehicle_state(vehicle).expect("source vehicle");
        let compiled = world
            .state
            .compiled_route(state.route)
            .expect("compiled source route");
        let (_, maneuver) = compiled
            .maneuvers
            .iter()
            .enumerate()
            .find(|(_, maneuver)| {
                state.route_edge_index >= maneuver.entry_route_edge_index
                    && state.route_edge_index < maneuver.exit_route_edge_index
            })
            .expect("covering maneuver");
        let gate_hop = maneuver.entry_route_edge_index;
        let gate = compiled.hop_gate[gate_hop as usize].expect("admission Gate");
        let mut delta = VehicleDelta::from_state(&state, Some(compiled)).unwrap();
        delta.traversal_present = true;
        delta.maneuver_entry_route_edge_index = maneuver.entry_route_edge_index;
        delta.maneuver_path = maneuver.path.raw();
        delta.traversal_phase = 4;
        delta.phase_gate = gate.raw();
        delta.membership_present = false;
        delta.route_edge_index = maneuver.exit_route_edge_index;

        let migrated = vehicle_state_from_delta(
            world.state.binding.revision.as_ref(),
            tx.candidate.as_ref().expect("candidate"),
            &tx.rebinding,
            &delta,
        )
        .expect("Clearing is not reinterpreted as Waiting");
        assert!(matches!(
            migrated.maneuver_traversal.expect("Clearing marker").phase,
            crate::ManeuverTraversalPhase::Clearing {
                admission_gate_hop: 0
            }
        ));
        assert!(migrated.waiting_membership.is_none());
        tx.abandon(&mut world).expect("abandon test transaction");
    }

    #[test]
    fn first_waiting_coverage_rejects_changed_path_identity() {
        for shift_entry in [false, true] {
            let (base, target, lfsd) =
                crate::kernel::waiting::tests::first_waiting_changed_identity_cutover_pair(
                    shift_entry,
                );
            let (mut world, old_vehicle) = first_waiting_world(base, 100_000, 1_000);
            let path = laneflow_static_contract::ManeuverPathOrdinal::from_raw(0);
            assert_ne!(
                world.state.binding.revision.identity().stable_id(path),
                target.identity().stable_id(path),
                "entry/exit edge identity is part of ManeuverPath identity"
            );
            let old_route = world.state.vehicle_state(old_vehicle).unwrap().route;
            let mut edges = world.route_edges(old_route).unwrap().to_vec();
            world.despawn_vehicle(old_vehicle).unwrap();
            world.remove_route(old_route).unwrap();
            if !shift_entry {
                let exit = world.traffic().successors(*edges.last().unwrap()).unwrap()[0];
                edges.push(exit);
            }
            let cursor = u32::from(shift_entry);
            let length = world.traffic().lane_lengths_millimetres()[edges[cursor as usize].index()];
            let route = world
                .register_route(RouteRegisterInput::new(edges))
                .unwrap();
            let vehicle = world
                .spawn_vehicle(
                    VehicleSpawnInput::new(
                        VehicleProfileOrdinal::from_raw(0),
                        route,
                        cursor,
                        length - 100_000,
                        1_000,
                    )
                    .with_open_entrance(),
                )
                .unwrap();
            let before = world.capture_snapshot().unwrap();
            let invalid = CutoverError::VehicleRevalidationFailed {
                vehicle: vehicle.index(),
            };

            // 旧 path 已移除，独立 expected 不补 PreGate；迁移入口拒绝不同身份的新 path。
            let mut expected = before.clone();
            assert_eq!(
                initialize_expected_waiting_pre_gate(&world, &target, &mut expected),
                Ok(())
            );
            assert_eq!(expected, before);
            assert_eq!(
                prepare_first_waiting(&mut world, target, &lfsd).err(),
                Some(invalid)
            );
            assert_eq!(world.capture_snapshot().unwrap(), before);
            assert!(world.state.migration_journal().is_none());
            world
                .step(TickInput::new(100))
                .expect("source remains usable");
        }
    }

    #[test]
    fn first_waiting_journal_uses_record_route_before_slot_reuse() {
        let (base, target, lfsd) = crate::kernel::waiting::tests::first_waiting_cutover_pair();
        let (mut world, vehicle) = first_waiting_world(base, 100_000, 1_000);
        let route = world.state.vehicle_state(vehicle).unwrap().route;
        let edges = world.route_edges(route).unwrap().to_vec();
        let mut tx = prepare_first_waiting(&mut world, target, &lfsd).unwrap();
        world.step(TickInput::new(100)).unwrap();
        world.despawn_vehicle(vehicle).unwrap();
        world.remove_route(route).unwrap();
        // 旧 Tick 仍引用完整 maneuver 路线，而活动世界该槽位已改成出口单边路线。
        let replacement = world
            .register_route(RouteRegisterInput::new(vec![*edges.last().unwrap()]))
            .unwrap();
        assert_eq!(replacement.index(), route.index());
        assert_ne!(replacement, route);
        let next_vehicle = spawn_on(&mut world, replacement, 6_000, 0);
        assert_eq!(next_vehicle.index(), vehicle.index());
        assert_ne!(next_vehicle, vehicle);
        assert!(
            tx.pump(&mut world)
                .expect("old records retain their route context")
                .caught_up
        );
        let before = world.state.vehicle_state(next_vehicle).unwrap();
        let _ = tx
            .commit(&mut world)
            .expect("commit after route and vehicle slot reuse");
        assert_eq!(world.state.vehicle_state(next_vehicle).unwrap(), before);
    }

    #[test]
    fn first_waiting_expected_digest_remains_independent_of_candidate() {
        let (base, target, lfsd) = crate::kernel::waiting::tests::first_waiting_cutover_pair();
        let (mut world, vehicle) = first_waiting_world(base, 100_000, 1_000);
        let mut tx = prepare_first_waiting(&mut world, target, &lfsd).expect("prepare");
        tx.pump(&mut world).expect("pump");
        let before = world.capture_snapshot().expect("source");
        // 该偏移仍满足全部物理/PreGate 不变量，必须由独立期望摘要发现。
        tx.candidate
            .as_mut()
            .unwrap()
            .committed
            .vehicles
            .slot_mut(vehicle.index() as usize)
            .state
            .as_mut()
            .unwrap()
            .progress_mm += 1;
        assert_eq!(
            tx.commit(&mut world).unwrap_err(),
            CutoverError::DigestMismatch
        );
        assert_eq!(world.capture_snapshot().expect("unchanged"), before);
        assert!(world.state.migration_journal().is_none());
    }

    #[test]
    fn first_waiting_coverage_does_not_bootstrap_parked_or_repair_snapshot() {
        let (base, target, lfsd) = crate::kernel::waiting::tests::first_waiting_cutover_pair();
        let (mut world, active) = first_waiting_world(Arc::clone(&base), 100_000, 1_000);
        let route = world.state.vehicle_state(active).unwrap().route;
        world.despawn_vehicle(active).unwrap();
        let parked = world
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 1, 1_000),
                ParkingTarget::VirtualPool(
                    laneflow_static_contract::ParkingFacilityOrdinal::from_raw(0),
                ),
            )
            .expect("parked retained cursor inside future Waiting")
            .vehicle;
        let mut tx =
            prepare_first_waiting(&mut world, Arc::clone(&target), &lfsd).expect("prepare parked");
        tx.pump(&mut world).unwrap();
        let _ = tx.commit(&mut world).expect("commit parked");
        let state = world.state.vehicle_state(parked).unwrap();
        assert_eq!(state.status, crate::VehicleStatus::Parked);
        assert!(state.maneuver_traversal.is_none() && state.waiting_membership.is_none());

        let (mut world, _) = first_waiting_world(base, 100_000, 1_000);
        let tx = prepare_first_waiting(&mut world, target, &lfsd).expect("prepare active");
        let _ = tx.commit(&mut world).unwrap();
        let mut captured = world.capture_snapshot().unwrap();
        captured.vehicles[0].maneuver_traversal = None;
        assert!(matches!(
            crate::restore_lfrs(
                &crate::encode_lfrs(&captured),
                world.revision(),
                world.profiles().profile_set().clone(),
                world.committed_source().clone(),
                world.config(),
                crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
                crate::SnapshotRestoreLimits::new(16 * 1_024 * 1_024, 4 * 1_024)
            ),
            Err(crate::SnapshotRestoreError::InvalidWaitingAuthority { .. })
        ));
    }

    #[test]
    fn clock_only_journal_ticks_skip_rebuilds_and_still_commit() {
        let mut world = installed_world(ORACLE_BASE, "fixture://clock-only");
        let (entry, exit) = entry_exit(&world);
        let route = world
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .unwrap();
        let parked = world
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 1_000),
                ParkingTarget::ExplicitSpace(ParkingSpaceOrdinal::from_raw(0)),
            )
            .unwrap()
            .vehicle;
        let limits = CutoverTransactionLimits {
            max_records_per_pump: 3,
            ..CutoverTransactionLimits::default()
        };
        let mut tx = prepare(&mut world, ORACLE_TARGET, ORACLE_LFSD, &limits);
        for _ in 0..8 {
            world.step(TickInput::new(100)).unwrap();
        }
        assert!(world.state.migration_journal().unwrap().records_from(0).all(|record| {
            matches!(record, JournalRecord::Tick { entries, waiting_zones, .. } if entries.is_empty() && waiting_zones.is_empty())
        }));
        REPLAY_REBUILD_COUNTS.set((0, 0));
        assert_eq!(tx.pump(&mut world).unwrap().applied_records, 3);
        assert_eq!(tx.candidate.as_ref().unwrap().tick_index(), 3);
        assert_eq!(tx.pump(&mut world).unwrap().applied_records, 3);
        let _ = tx
            .commit(&mut world)
            .expect("final two clock records drain during commit");
        assert_eq!(REPLAY_REBUILD_COUNTS.get(), (0, 0));
        assert_eq!(world.tick_index(), 8);
        assert_eq!(world.state.committed.time_ms, 800);
        assert_eq!(
            world.state.vehicle_state(parked).unwrap().status,
            crate::VehicleStatus::Parked
        );
        assert!(world.state.derived.active_order.is_empty());
    }

    #[test]
    fn clock_only_fast_path_keeps_signal_refresh_and_nonempty_validation() {
        let mut world = installed_world(
            include_bytes!(
                "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
            ),
            "fixture://clock-signals",
        );
        let rebinding = CrossRevisionRebinding::build(
            world.state.binding.revision.identity(),
            world.state.binding.revision.identity(),
        )
        .unwrap();
        let base_revision = world.revision();
        let initial_aspects = world.state.committed.signal_aspects.clone();
        assert!(!initial_aspects.is_empty());
        REPLAY_REBUILD_COUNTS.set((0, 0));
        let changed = (1..600).any(|tick| {
            apply_record(
                &base_revision,
                &mut world.state,
                &rebinding,
                &JournalRecord::Tick {
                    tick_index: tick,
                    time_ms: tick * 100,
                    entries: &[],
                    waiting_zones: &[],
                    conflict_eligibility: &[],
                    conflict_authorities: &[],
                    conflict_lags: &[],
                },
            )
            .unwrap();
            world.state.committed.signal_aspects != initial_aspects
        });
        assert!(
            changed,
            "empty Tick must refresh signals across a phase boundary"
        );
        assert_eq!(REPLAY_REBUILD_COUNTS.get(), (0, 0));

        let mut world = installed_world(ORACLE_BASE, "fixture://nonempty-tick");
        let base_revision = world.revision();
        let rebinding = CrossRevisionRebinding::build(
            world.state.binding.revision.identity(),
            world.state.binding.revision.identity(),
        )
        .unwrap();
        let (entry, exit) = entry_exit(&world);
        let route = world
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .unwrap();
        spawn_on(&mut world, route, 10_000, 0);
        world.state.arm_migration_journal(4_096).unwrap();
        world.step(TickInput::new(100)).unwrap();
        let Some(JournalRecord::Tick { entries, .. }) = world
            .state
            .migration_journal()
            .unwrap()
            .records_from(0)
            .next()
        else {
            panic!("step emits Tick");
        };
        let entries = entries.to_vec();
        assert_eq!(entries.len(), VEHICLE_DELTA_BYTES);
        apply_record(
            &base_revision,
            &mut world.state,
            &rebinding,
            &JournalRecord::Tick {
                tick_index: 1,
                time_ms: 100,
                entries: &entries,
                waiting_zones: &[],
                conflict_eligibility: &[],
                conflict_authorities: &[],
                conflict_lags: &[],
            },
        )
        .unwrap();
        assert_eq!(REPLAY_REBUILD_COUNTS.get(), (1, 1));

        // counter-only 也不属于空 Tick；重复 counter 必须照常失败关闭。
        let (base, target, lfsd) = crate::kernel::waiting::tests::first_waiting_cutover_pair();
        let (mut source, _) = first_waiting_world(base, 100_000, 1_000);
        let mut tx = prepare_first_waiting(&mut source, target, &lfsd).unwrap();
        let candidate = tx.candidate.as_mut().unwrap();
        let mut counter = [0_u8; 12];
        counter[4..].copy_from_slice(&1_u64.to_le_bytes());
        let target_rebinding = CrossRevisionRebinding::build(
            candidate.binding.revision.identity(),
            candidate.binding.revision.identity(),
        )
        .unwrap();
        let revision = candidate.revision();
        let record = JournalRecord::Tick {
            tick_index: 1,
            time_ms: 100,
            entries: &[],
            waiting_zones: &counter,
            conflict_eligibility: &[],
            conflict_authorities: &[],
            conflict_lags: &[],
        };
        apply_record(&revision, candidate, &target_rebinding, &record).unwrap();
        assert_eq!(
            candidate.committed.waiting_zones[0].next_admission_sequence,
            1
        );
        assert_eq!(
            apply_record(&revision, candidate, &target_rebinding, &record),
            Err(CutoverError::ReplayInconsistent)
        );
        tx.abandon(&mut source).unwrap();
    }

    #[test]
    fn online_cutover_is_logically_identity_against_unswitched_world() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let mut plain = installed_world(ORACLE_BASE, "fixture://plain");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        plain
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 20_000, 5_000);
        spawn_on(&mut plain, route, 20_000, 5_000);
        spawn_on(&mut cut, route, 2_000, 5_000);
        spawn_on(&mut plain, route, 2_000, 5_000);
        for _ in 0..2 {
            cut.step(TickInput::new(100)).expect("cut step");
            plain.step(TickInput::new(100)).expect("plain step");
        }
        assert_same_committed(&cut, &plain.state);

        // Prepare：窗口内继续步进与生命周期命令（两世界同序列执行）。
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        let space = ParkingSpaceOrdinal::from_raw(0);
        let third = cut
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 10_000),
                ParkingTarget::ExplicitSpace(space),
            )
            .expect("parking")
            .vehicle;
        let plain_third = plain
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 10_000),
                ParkingTarget::ExplicitSpace(space),
            )
            .expect("parking")
            .vehicle;
        assert_eq!(third, plain_third);
        let temp = cut
            .register_route(RouteRegisterInput::new(vec![entry]))
            .expect("temp route");
        plain
            .register_route(RouteRegisterInput::new(vec![entry]))
            .expect("temp route");
        cut.remove_route(temp).expect("remove");
        plain.remove_route(temp).expect("remove");
        for _ in 0..2 {
            cut.step(TickInput::new(100)).expect("cut step");
            plain.step(TickInput::new(100)).expect("plain step");
        }
        let outcome = tx.pump(&mut cut).expect("pump drains window");
        assert!(outcome.caught_up);
        for _ in 0..2 {
            cut.step(TickInput::new(100)).expect("cut step");
            plain.step(TickInput::new(100)).expect("plain step");
        }
        tx.pump(&mut cut).expect("second pump");

        let commit = tx.commit(&mut cut).expect("commit");
        assert_eq!(commit.world_generation.get(), 1);
        assert_eq!(commit.final_command_cursor, cut.command_cursor());
        assert_eq!(
            cut.revision().canonical_origin().network_revision(),
            revision(ORACLE_TARGET)
                .canonical_origin()
                .network_revision()
        );
        assert_eq!(cut.world_generation().get(), 1);
        assert_eq!(
            cut.committed_source(),
            &source_for(
                *revision(ORACLE_TARGET).canonical_origin(),
                "fixture://cutover-target"
            )
        );

        // 提交边界与后续每一步逐点一致（验收标准第二条的端到端形态）。
        assert_same_committed(&cut, &plain.state);
        for _ in 0..4 {
            cut.step(TickInput::new(100)).expect("cut step");
            plain.step(TickInput::new(100)).expect("plain step");
            assert_same_committed(&cut, &plain.state);
        }
    }

    #[test]
    fn journal_overflow_abandons_and_world_continues() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let vehicle = spawn_on(&mut cut, route, 10_000, 5_000);
        let limits = CutoverTransactionLimits {
            max_journal_bytes: 63,
            ..CutoverTransactionLimits::default()
        };
        let mut tx = prepare(&mut cut, ORACLE_TARGET, ORACLE_LFSD, &limits);
        cut.step(TickInput::new(100))
            .expect("step overflows journal");
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::JournalOverflow
        );
        assert!(
            cut.state.migration_journal().is_none(),
            "abandon disarms journal"
        );
        for _ in 0..3 {
            cut.step(TickInput::new(100))
                .expect("old world keeps stepping");
        }
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::TransactionSettled
        );
        assert!(
            cut.state
                .vehicle_state(vehicle)
                .expect("vehicle")
                .progress_mm()
                > 10_000
        );
        // 放弃后可再次发起（在途唯一解除）。
        let limits = CutoverTransactionLimits::default();
        let mut tx = prepare(&mut cut, ORACLE_TARGET, ORACLE_LFSD, &limits);
        tx.pump(&mut cut).expect("pump after retry prepare");
        let _ = tx.commit(&mut cut).expect("retry commit");
    }

    #[test]
    fn lag_exceeded_abandons() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        for _ in 0..2 {
            cut.step(TickInput::new(100)).expect("step");
        }
        let limits = CutoverTransactionLimits {
            max_catch_up_lag_ticks: 2,
            ..CutoverTransactionLimits::default()
        };
        let mut tx = prepare(&mut cut, ORACLE_TARGET, ORACLE_LFSD, &limits);
        for _ in 0..3 {
            cut.step(TickInput::new(100)).expect("host stops pumping");
        }
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::CatchUpLagExceeded { lag: 3, limit: 2 }
        );
        cut.step(TickInput::new(100))
            .expect("old world keeps stepping");
    }

    #[test]
    fn in_flight_uniqueness_blocks_second_transaction_and_sync_cutover() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        let target_revision = revision(ORACLE_TARGET);
        let target_origin = *target_revision.canonical_origin();
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );

        let again = cut.prepare_cross_revision_cutover(
            revision(ORACLE_TARGET),
            source_for(target_origin, "fixture://second"),
            &descriptor_for(&cut, target_origin, ORACLE_LFSD),
            ORACLE_LFSD,
            &preflight_limits(),
            &CutoverTransactionLimits::default(),
        );
        assert_eq!(
            match again {
                Err(error) => error,
                Ok(_) => panic!("second prepare must fail closed"),
            },
            CutoverError::InFlightTransaction
        );

        // 同步同修订入口同样被在途唯一拒绝。
        let same = NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(
                *cut.state.binding.revision.canonical_origin(),
            ),
            LfcaOriginBinding::from_canonical_origin(
                *cut.state.binding.revision.canonical_origin(),
            ),
            None,
            crate::MigrationPolicyKind::SameRevisionRestore,
            cut.world_binding(),
        );
        assert_eq!(
            cut.cutover_same_revision(
                Arc::clone(&target_revision),
                source_for(target_origin, "fixture://sync"),
                &same,
                &preflight_limits(),
            )
            .unwrap_err(),
            CutoverError::InFlightTransaction
        );

        tx.pump(&mut cut).expect("pump");
        let _ = tx.commit(&mut cut).expect("commit");
    }

    #[test]
    fn digest_comparison_catches_candidate_side_corruption() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let vehicle = spawn_on(&mut cut, route, 10_000, 5_000);
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.step(TickInput::new(100)).expect("step");
        tx.pump(&mut cut).expect("pump");
        let before_revision = *cut.state.binding.revision.canonical_origin();
        let before_generation = cut.world_generation();
        let before_state = cut.state.vehicle_state(vehicle).expect("vehicle");

        // 注入候选侧损坏：进度偏移 1 mm，重验证通过但摘要必不相等。
        let index = usize::try_from(vehicle.index()).expect("index");
        let mut vehicle_slot = tx
            .candidate
            .as_mut()
            .expect("live transaction owns a candidate")
            .committed
            .vehicles
            .slot_mut(index);
        let state = vehicle_slot.state.as_mut().expect("candidate vehicle");
        state.progress_mm += 1;
        drop(vehicle_slot);

        assert_eq!(
            tx.commit(&mut cut).unwrap_err(),
            CutoverError::DigestMismatch
        );
        assert_eq!(
            *cut.state.binding.revision.canonical_origin(),
            before_revision
        );
        assert_eq!(cut.world_generation(), before_generation);
        assert_eq!(cut.state.vehicle_state(vehicle), Some(before_state));
        cut.step(TickInput::new(100))
            .expect("old world keeps stepping");
    }

    #[test]
    fn quiescent_digest_reservation_failures_fail_closed() {
        // #532：静默期捕获/摘要的预留失败按快照轴错误族失败关闭
        // （`QuiescentCapture` / `QuiescentDigest`，不冒充 `StagingAllocFailed`）；
        // 旧世界原样继续、零切换事件，清点后重开事务可成功提交。
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let vehicle = spawn_on(&mut cut, route, 10_000, 5_000);
        cut.step(TickInput::new(100)).expect("step");
        let before_state = cut.state.vehicle_state(vehicle).expect("vehicle");
        let before_event_cursor = cut.world_binding().baseline_event_cursor();

        // 覆盖四个消费点：预期捕获、预期摘要、候选捕获、候选摘要。
        for fail_after in [0usize, 10, 20, 30, 40] {
            let mut tx = prepare(
                &mut cut,
                ORACLE_TARGET,
                ORACLE_LFSD,
                &CutoverTransactionLimits::default(),
            );
            cut.step(TickInput::new(100)).expect("step");
            tx.pump(&mut cut).expect("pump");
            let before_revision = *cut.state.binding.revision.canonical_origin();
            let before_generation = cut.world_generation();
            let error =
                crate::admin::snapshot::with_snapshot_allocation_failure_after(fail_after, || {
                    tx.commit(&mut cut)
                })
                .unwrap_err();
            assert!(
                matches!(
                    error,
                    CutoverError::QuiescentCapture(crate::SnapshotCaptureError::ReservationFailed)
                        | CutoverError::QuiescentDigest(
                            crate::SnapshotDigestError::ReservationFailed
                        )
                ),
                "fail_after={fail_after}: {error:?}"
            );
            assert_eq!(
                *cut.state.binding.revision.canonical_origin(),
                before_revision
            );
            assert_eq!(cut.world_generation(), before_generation);
            assert_eq!(
                cut.world_binding().baseline_event_cursor(),
                before_event_cursor
            );
            cut.step(TickInput::new(100))
                .expect("old world keeps stepping");
        }
        assert_ne!(cut.state.vehicle_state(vehicle), Some(before_state));

        // 清点后重开事务：同一世界重试成功，事件恰一次交付。
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        tx.pump(&mut cut).expect("pump");
        let commit = tx.commit(&mut cut).expect("retry commits");
        assert_eq!(commit.events.len(), 1);
        assert_eq!(
            cut.world_binding().baseline_event_cursor(),
            before_event_cursor + 1
        );
    }

    #[test]
    fn unmappable_increment_abandons_and_clearing_retries() {
        let mut cut = installed_world(BASE, "fixture://migration-base");
        let (entry, _exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry]))
            .expect("route");
        spawn_on(&mut cut, route, 1_000, 5_000);
        let mut tx = prepare(
            &mut cut,
            TARGET,
            LFSD_BYTES,
            &CutoverTransactionLimits::default(),
        );
        // 窗口内注册引用 doomed 边的路线（base 合法、target 无对应）。
        let target_probe = revision(TARGET);
        let rebinding_probe = crate::admin::cutover_migration::CrossRevisionRebinding::build(
            cut.state.binding.revision.identity(),
            target_probe.identity(),
        )
        .unwrap();
        let mut doomed = None;
        for raw in 0..cut.traffic().lane_edge_count() {
            let edge = LaneEdgeOrdinal::from_raw(raw);
            if rebinding_probe.lane_edge(edge).is_none() {
                doomed = Some(edge);
            }
        }
        let doomed = doomed.expect("fixture has an unmappable edge");
        let doomed_route = cut
            .register_route(RouteRegisterInput::new(vec![doomed]))
            .expect("doomed route on base");
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::UnmappableLaneEdge {
                base_edge: doomed.raw()
            }
        );
        assert!(cut.state.migration_journal().is_none());
        // 宿主清场：移除不可映射路线后显式重试，成功直移。
        cut.remove_route(doomed_route).expect("clear doomed route");
        let mut tx = prepare(
            &mut cut,
            TARGET,
            LFSD_BYTES,
            &CutoverTransactionLimits::default(),
        );
        tx.pump(&mut cut).expect("pump");
        let _ = tx.commit(&mut cut).expect("commit after clearing");
        assert_eq!(
            cut.revision().canonical_origin().network_revision(),
            target_probe.canonical_origin().network_revision()
        );
        cut.step(TickInput::new(100)).expect("steps on target");
    }

    #[test]
    fn commit_drains_tail_and_samples_final_cursor_atomically() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let space = ParkingSpaceOrdinal::from_raw(0);
        let vehicle = cut
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 10_000),
                ParkingTarget::ExplicitSpace(space),
            )
            .expect("parking")
            .vehicle;
        let tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.step(TickInput::new(100)).expect("step");
        // 幂等重占推进命令游标但不产生日志记录：最终游标必须由静默边界
        // 原子取样，而不是重放计数。
        cut.park_vehicle(vehicle, ParkingTarget::ExplicitSpace(space))
            .expect("idempotent re-occupy");
        cut.park_vehicle(vehicle, ParkingTarget::ExplicitSpace(space))
            .expect("idempotent re-occupy");
        let cursor_before_commit = cut.command_cursor();
        let commit = tx.commit(&mut cut).expect("commit drains without pump");
        assert_eq!(commit.final_command_cursor, cursor_before_commit);
        assert_eq!(cut.command_cursor(), cursor_before_commit);
        assert_eq!(cut.committed_parking_occupant(space), Some(vehicle));
        cut.step(TickInput::new(100)).expect("steps on target");
    }

    #[test]
    fn parking_update_spawn_and_despawn_replay_preserve_active_execution_membership() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://parking-window");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let space = ParkingSpaceOrdinal::from_raw(0);
        let vehicle = cut
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_000, 0)
                    .with_open_entrance(),
            )
            .expect("vehicle at exact entry");
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );

        cut.reserve_parking(
            vehicle,
            ReserveParkingTarget::ExplicitSpace {
                space,
                entry_route_occurrence: 0,
            },
        )
        .expect("window reserve");
        cut.park_vehicle(vehicle, ParkingTarget::ExplicitSpace(space))
            .expect("window park");
        assert!(cut.state.derived.active_order.is_empty());
        cut.leave_parking(
            vehicle,
            LeaveParkingTarget::ExplicitSpace {
                space,
                route,
                exit_route_occurrence: 0,
            },
        )
        .expect("window leave");
        assert_eq!(cut.state.derived.active_order, [vehicle]);

        let transient = cut
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 0),
                ParkingTarget::ExplicitSpace(space),
            )
            .expect("window parked spawn")
            .vehicle;
        assert_eq!(cut.state.derived.active_order, [vehicle]);
        cut.despawn_vehicle(transient)
            .expect("window parked despawn");

        tx.pump(&mut cut).expect("replay parking window");
        let commit = tx.commit(&mut cut).expect("commit parking window");
        assert_eq!(commit.final_command_cursor, cut.command_cursor());
        assert_eq!(cut.state.derived.active_order, [vehicle]);
        let state = cut.vehicle(vehicle).expect("migrated active vehicle");
        assert_eq!(state.status(), VehicleStatus::Active);
        assert_eq!(state.route(), route);
        assert_eq!(state.route_edge_index(), 0);
        assert_eq!(state.progress_mm(), 6_000);
        assert_eq!(cut.parking_binding(vehicle), None);
        assert_eq!(cut.committed_parking_occupant(space), None);
        assert_eq!(cut.vehicle(transient), None);
        cut.step(TickInput::new(100))
            .expect("migrated active set continues stepping");
    }

    #[test]
    fn window_slot_reuse_does_not_publish_the_old_parking_binding() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://parking-reuse");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let space = ParkingSpaceOrdinal::from_raw(0);
        let old = spawn_on(&mut cut, route, 4_000, 0);
        let target = ReserveParkingTarget::ExplicitSpace {
            space,
            entry_route_occurrence: 0,
        };
        cut.reserve_parking(old, target).expect("reserve old");
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.despawn_vehicle(old).expect("despawn old");
        let new = spawn_on(&mut cut, route, 4_000, 0);
        assert_eq!(new.index(), old.index());
        assert_ne!(new.generation(), old.generation());
        cut.reserve_parking(new, target).expect("reserve new");
        tx.pump(&mut cut).expect("replay reused slot");
        let commit = tx.commit(&mut cut).expect("commit reused slot");
        assert!(matches!(
            commit.events.as_slice().first(),
            Some(CutoverEvent::RevisionCutoverCommitted { .. })
        ));
        assert_eq!(cut.parking_binding(old), None);
        assert_eq!(cut.state.committed.parking.binding(old), None);
        assert_eq!(
            cut.parking_binding(new).map(|binding| binding.target()),
            Some(ParkingTarget::ExplicitSpace(space))
        );
        assert_eq!(
            cut.parking_space_state(space),
            Some(ParkingSpaceState::Reserved(new))
        );
    }

    #[test]
    fn high_slot_parked_spawn_survives_cutover() {
        let network = revision(ORACLE_BASE);
        let origin = *network.canonical_origin();
        let mut cut = TrafficWorld::install(WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&network),
            revision: std::sync::Arc::clone(&network),
            config: WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 1,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: source_for(origin, "fixture://high-slot-parking"),
            world_id: WorldId::new(0),
            policy_selection: crate::test_policy::selection(&network),
        })
        .expect("install");
        let (entry, _exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry]))
            .expect("route");
        let old = spawn_on(&mut cut, route, 4_000, 0);
        cut.despawn_vehicle(old).expect("retire the only slot");
        let old_index = usize::try_from(old.index()).expect("old index");
        cut.state.committed.vehicles.slot_mut(old_index).generation = u32::MAX;
        cut.state.committed.free_vehicles.clear();

        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        let space = ParkingSpaceOrdinal::from_raw(0);
        let spawned = cut
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 0),
                ParkingTarget::ExplicitSpace(space),
            )
            .expect("high slot parked spawn");
        assert_eq!(spawned.vehicle.index(), 1);
        assert!(spawned.vehicle.index() >= cut.state.binding.config.vehicle_capacity());
        tx.pump(&mut cut).expect("replay high slot");
        let commit = tx.commit(&mut cut).expect("commit high slot");
        assert!(matches!(
            commit.events.as_slice().first(),
            Some(CutoverEvent::RevisionCutoverCommitted { .. })
        ));
        assert_eq!(cut.parking_binding(old), None);
        assert_eq!(cut.state.committed.parking.binding(old), None);
        assert_eq!(
            cut.parking_binding(spawned.vehicle)
                .map(|binding| binding.target()),
            Some(ParkingTarget::ExplicitSpace(space))
        );
        assert_eq!(cut.committed_parking_occupant(space), Some(spawned.vehicle));
        assert_eq!(
            cut.parking_space_state(space),
            Some(ParkingSpaceState::Occupied(spawned.vehicle))
        );
    }

    #[test]
    fn maintenance_pause_retry_succeeds_after_online_overflow() {
        // 切换合同 §4/§5：溢出放弃后宿主可显式改用维护暂停模式重试——
        // 整个准备期停表（Prepare 与静默提交之间零步进），日志零增长，
        // 同一预算下在线失败的场景成功；暂停停顿单独计量（§9）。
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let vehicle = spawn_on(&mut cut, route, 10_000, 5_000);
        let limits = CutoverTransactionLimits {
            max_journal_bytes: 63,
            ..CutoverTransactionLimits::default()
        };
        // 在线尝试：追赶窗口内一步即溢出，整体放弃、零事件。
        let mut tx = prepare(&mut cut, ORACLE_TARGET, ORACLE_LFSD, &limits);
        cut.step(TickInput::new(100))
            .expect("online step overflows");
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::JournalOverflow
        );
        assert_eq!(cut.event_cursor(), 0);
        assert_eq!(cut.world_generation(), WorldGeneration::INITIAL);
        // 维护暂停重试：停表，零记录泵入 + 静默提交。
        let mut tx = prepare(&mut cut, ORACLE_TARGET, ORACLE_LFSD, &limits);
        let outcome = tx.pump(&mut cut).expect("paused pump drains empty journal");
        assert_eq!(outcome.applied_records, 0);
        assert!(outcome.caught_up);
        let commit = tx.commit(&mut cut).expect("paused commit");
        assert_eq!(commit.events.as_slice().len(), 1);
        assert_eq!(cut.event_cursor(), 1);
        assert_eq!(cut.world_generation(), commit.world_generation);
        assert_eq!(
            cut.revision().canonical_origin().network_revision(),
            revision(ORACLE_TARGET)
                .canonical_origin()
                .network_revision()
        );
        // 恢复运行：句柄保持、继续步进。
        assert_eq!(
            cut.state.vehicle_state(vehicle).expect("vehicle").route(),
            route
        );
        cut.step(TickInput::new(100)).expect("resumes on target");
    }

    #[test]
    fn slot_reuse_replay_consumes_free_list_and_prevents_post_commit_collision() {
        // P1 回归：切换前删除释放槽 → 窗口内注册复用该槽 → 提交。重放
        // 必须按 LIFO 消费候选空闲表，否则晋升把含占用槽的空闲表换回
        // 世界，提交后首次注册会复用同一槽并覆盖存活路线（句柄碰撞）。
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let survivor = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("survivor route");
        let doomed = cut
            .register_route(RouteRegisterInput::new(vec![entry]))
            .expect("doomed route");
        let vehicle = spawn_on(&mut cut, survivor, 10_000, 5_000);
        cut.remove_route(doomed).expect("free the doomed slot");
        let doomed_slot = doomed.index();

        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        // 窗口内注册复用被释放的槽（世界侧经 free_routes.pop()）。
        let reused = cut
            .register_route(RouteRegisterInput::new(vec![exit]))
            .expect("reused route");
        assert_eq!(reused.index(), doomed_slot, "world reuses the freed slot");
        let reused_edges = cut.route_edges(reused).expect("reused route").to_vec();
        tx.pump(&mut cut).expect("pump replays slot reuse");
        let _ = tx.commit(&mut cut).expect("commit");

        // 提交后注册不得与存活路线碰撞：复用路线仍可解析、句柄互异、
        // 存活路线边序列未被覆盖。
        let after = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("post-commit route");
        assert_ne!(after.index(), reused.index());
        assert_ne!(after, reused);
        assert_eq!(cut.route_edges(reused), Some(reused_edges.as_slice()));
        let survivor_edges = cut.route_edges(survivor).expect("survivor route");
        assert_eq!(survivor_edges.len(), 2);
        assert_eq!(
            cut.state.vehicle_state(vehicle).expect("vehicle").route(),
            survivor
        );
        cut.step(TickInput::new(100)).expect("steps on target");
    }

    #[test]
    fn commit_resets_observation_seam_and_invalidates_old_sessions() {
        // #303 接缝（跨修订侧）：世界世代/观测 stream/状态序号与 root
        // 同界原子变化；旧 session 报 StreamBindingMismatch，新 stream
        // 从初始序号起步并绑定 target 修订。
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        cut.step(TickInput::new(100)).expect("step");
        let mut session = cut
            .open_observation_export(ObservationSelection::AllLaneEdges)
            .expect("open");
        cut.export_observation(&mut session, ObservationExportMode::Full)
            .expect("full");

        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.step(TickInput::new(100)).expect("window step");
        tx.pump(&mut cut).expect("pump");
        seed_latest_waiting_output(&mut cut);
        let _ = tx.commit(&mut cut).expect("commit");
        assert!(cut.latest_waiting_decisions().is_empty());
        assert!(cut.latest_transition_events().is_empty());
        assert!(cut.latest_conflict_decisions().is_empty());
        assert_eq!(
            cut.observation_state_sequence(),
            crate::ObservationStateSequence::INITIAL
        );
        assert_eq!(
            cut.export_observation(&mut session, ObservationExportMode::Delta)
                .unwrap_err(),
            ObservationError::StreamBindingMismatch
        );
        let mut replacement = cut
            .open_observation_export(ObservationSelection::AllLaneEdges)
            .expect("replacement session");
        let full = cut
            .export_observation(&mut replacement, ObservationExportMode::Full)
            .expect("replacement full");
        assert_eq!(full.sequence(), 0);
        assert_eq!(
            full.observation_state_sequence(),
            crate::ObservationStateSequence::INITIAL
        );
    }

    // 只测试非持久输出通道的事务寿命；payload 不参与候选 authority/digest。
    fn seed_latest_waiting_output(world: &mut TrafficWorld) {
        let vehicle = world.state.committed.live_order[0];
        let state = world.state.vehicle_state(vehicle).expect("live vehicle");
        let anchor = crate::WaitingRouteAnchor {
            route: state.route,
            maneuver_occurrence_index: 0,
            hop: state.route_edge_index,
        };
        world
            .state
            .committed
            .latest_conflict_decisions
            .push(crate::ConflictDecision {
                vehicle,
                vehicle_update_sequence: 0,
                anchor: crate::ConflictRouteAnchor {
                    route: anchor.route,
                    maneuver_occurrence_index: anchor.maneuver_occurrence_index,
                    hop: anchor.hop,
                },
                passage: None,
                outcome: crate::ConflictDecisionOutcome::NotRequired,
            });
        world
            .state
            .committed
            .latest_waiting_decisions
            .push(crate::WaitingDecision {
                vehicle,
                vehicle_update_sequence: 0,
                zone: None,
                anchor,
                outcome: crate::WaitingDecisionOutcome::NotRequired,
            });
        world
            .state
            .committed
            .latest_transition_events
            .push(crate::TrafficTransitionEvent {
                tick: world.tick_index(),
                vehicle,
                vehicle_update_sequence: 0,
                anchor: crate::TrafficTransitionAnchor::at_gate(anchor),
                kind: crate::TrafficTransitionKind::ManeuverTraversalCompleted {
                    maneuver_occurrence_index: 0,
                },
            });
    }

    #[test]
    fn failures_and_abandon_keep_observation_seam_untouched() {
        // #303 接缝（abort 三者完全不变）：摘要复核失败与显式 abandon
        // 都保持世代/root/观测序号，旧 session 继续 Delta。
        let setup = |key: &str| {
            let mut world = installed_world(ORACLE_BASE, key);
            let (entry, exit) = entry_exit(&world);
            let route = world
                .register_route(RouteRegisterInput::new(vec![entry, exit]))
                .expect("route");
            let vehicle = spawn_on(&mut world, route, 10_000, 5_000);
            world.step(TickInput::new(100)).expect("step");
            let mut session = world
                .open_observation_export(ObservationSelection::AllLaneEdges)
                .expect("open");
            world
                .export_observation(&mut session, ObservationExportMode::Full)
                .expect("full");
            (world, vehicle, session)
        };

        // 摘要复核失败路径。
        let (mut world, vehicle, mut session) = setup("fixture://digest-fail");
        let mut tx = prepare(
            &mut world,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        world.step(TickInput::new(100)).expect("step");
        tx.pump(&mut world).expect("pump");
        let index = usize::try_from(vehicle.index()).expect("index");
        tx.candidate
            .as_mut()
            .expect("live transaction owns a candidate")
            .committed
            .vehicles
            .slot_mut(index)
            .state
            .as_mut()
            .expect("candidate vehicle")
            .progress_mm += 1;
        let generation_before = world.world_generation();
        let sequence_before = world.observation_state_sequence();
        seed_latest_waiting_output(&mut world);
        let decisions_before = world.latest_waiting_decisions().to_vec();
        let events_before = world.latest_transition_events().to_vec();
        let conflict_before = world.latest_conflict_decisions().to_vec();
        assert_eq!(
            tx.commit(&mut world).unwrap_err(),
            CutoverError::DigestMismatch
        );
        assert_eq!(world.latest_waiting_decisions(), decisions_before);
        assert_eq!(world.latest_transition_events(), events_before);
        assert_eq!(world.latest_conflict_decisions(), conflict_before);
        assert_eq!(world.world_generation(), generation_before);
        assert_eq!(world.observation_state_sequence(), sequence_before);
        assert_eq!(world.event_cursor(), 0);
        let delta = world
            .export_observation(&mut session, ObservationExportMode::Delta)
            .expect("old session remains live");
        assert_eq!(delta.sequence(), 1);

        // 显式 abandon 路径。
        let (mut world, _, mut session) = setup("fixture://abandon");
        let tx = prepare(
            &mut world,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        let generation_before = world.world_generation();
        let sequence_before = world.observation_state_sequence();
        seed_latest_waiting_output(&mut world);
        let decisions_before = world.latest_waiting_decisions().to_vec();
        let events_before = world.latest_transition_events().to_vec();
        let conflict_before = world.latest_conflict_decisions().to_vec();
        tx.abandon(&mut world).expect("abandon");
        assert_eq!(world.latest_waiting_decisions(), decisions_before);
        assert_eq!(world.latest_transition_events(), events_before);
        assert_eq!(world.latest_conflict_decisions(), conflict_before);
        assert_eq!(world.world_generation(), generation_before);
        assert_eq!(world.observation_state_sequence(), sequence_before);
        assert!(world.migration_journal_stats().is_none());
        let delta = world
            .export_observation(&mut session, ObservationExportMode::Delta)
            .expect("old session remains live after abandon");
        assert_eq!(delta.sequence(), 1);
    }

    #[test]
    fn transaction_world_mismatch_fails_closed() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        // 另一个世界（不同 world_id）误用本事务：失败关闭且不关闭任何
        // 一方的日志；原世界保持在途。
        let mut other = {
            let revision = revision(ORACLE_BASE);
            let origin = *revision.canonical_origin();
            TrafficWorld::install(WorldInstallInput {
                profiles: laneflow_synth_generator::test_profiles::portable(&revision),
                revision: std::sync::Arc::clone(&revision),
                config: WorldConfig::try_new(crate::WorldConfigInput {
                    vehicle_capacity: 8,
                    route_capacity: 4,
                    route_edge_occurrence_capacity: 1_024,
                    route_conflict_occurrence_capacity: 1_024,
                    fixed_delta_time_ms: 100,
                })
                .expect("有效的交通配置"),
                execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
                source: source_for(origin, "fixture://other-world"),
                world_id: WorldId::new(9),
                policy_selection: crate::test_policy::selection(&revision),
            })
            .expect("install other world")
        };
        assert_eq!(
            tx.pump(&mut other).unwrap_err(),
            CutoverError::TransactionWorldMismatch {
                expected_world: WorldId::new(0)
            }
        );
        assert!(other.migration_journal_stats().is_none());
        assert!(cut.migration_journal_stats().is_some());
        // 正确世界仍可结算。
        tx.pump(&mut cut).expect("pump on origin world");
        let _ = tx.commit(&mut cut).expect("commit");
    }

    #[test]
    fn parked_vehicle_on_denied_suffix_fails_prepare() {
        // Parked 车辆同样过恢复经 spawn_vehicle 的准入面：目标对 exit 加
        // passenger-car 拒绝后，停在 entry（后缀含 exit）的 Parked 车不可
        // 映射，Prepare 整体失败关闭。
        let mut cut = installed_world(BASE, "fixture://parked-deny");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let space = ParkingSpaceOrdinal::from_raw(0);
        let vehicle = cut
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 10_000),
                ParkingTarget::ExplicitSpace(space),
            )
            .expect("parking")
            .vehicle;
        let target_revision = revision(TARGET);
        let target_origin = *target_revision.canonical_origin();
        let descriptor = descriptor_for(&cut, target_origin, LFSD_BYTES);
        assert_eq!(
            match cut.prepare_cross_revision_cutover(
                target_revision,
                source_for(target_origin, "fixture://parked-deny-target"),
                &descriptor,
                LFSD_BYTES,
                &preflight_limits(),
                &CutoverTransactionLimits::default(),
            ) {
                Err(error) => error,
                Ok(_) => panic!("parked vehicle on denied suffix must fail closed"),
            },
            CutoverError::VehicleRevalidationFailed {
                vehicle: vehicle.index()
            }
        );
        assert!(
            cut.migration_journal_stats().is_none(),
            "失败即关闭日志，不留下在途日志"
        );
        cut.step(TickInput::new(100)).expect("world unaffected");
    }

    #[test]
    fn failure_settlement_releases_target_root() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://target-release");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        let target_revision = revision(ORACLE_TARGET);
        let target_weak = Arc::downgrade(&target_revision);
        let target_origin = *target_revision.canonical_origin();
        let descriptor = descriptor_for(&cut, target_origin, ORACLE_LFSD);
        let mut tx = cut
            .prepare_cross_revision_cutover(
                target_revision,
                source_for(target_origin, "fixture://target-release"),
                &descriptor,
                ORACLE_LFSD,
                &preflight_limits(),
                &CutoverTransactionLimits {
                    max_journal_bytes: 63,
                    ..CutoverTransactionLimits::default()
                },
            )
            .expect("prepare");
        cut.step(TickInput::new(100))
            .expect("step overflows journal");
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::JournalOverflow
        );
        // 失败结算后目标根对象的全部 Arc 释放（骨架已换绑回旧世界根共享）。
        assert!(
            target_weak.upgrade().is_none(),
            "settled transaction must not retain the target root"
        );
        assert!(cut.state.migration_journal().is_none());
        cut.step(TickInput::new(100)).expect("world continues");
    }

    #[test]
    fn rebinding_reservation_failure_disarms_and_world_continues() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://rebind-fail");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        cut.step(TickInput::new(100)).expect("step");
        let target_revision = revision(ORACLE_TARGET);
        let target_origin = *target_revision.canonical_origin();
        let descriptor = descriptor_for(&cut, target_origin, ORACLE_LFSD);
        let result =
            crate::admin::cutover_migration::with_staging_allocation_failure_after(0, || {
                cut.prepare_cross_revision_cutover(
                    target_revision,
                    source_for(target_origin, "fixture://rebind-target"),
                    &descriptor,
                    ORACLE_LFSD,
                    &preflight_limits(),
                    &CutoverTransactionLimits::default(),
                )
            });
        assert_eq!(
            match result {
                Err(error) => error,
                Ok(_) => panic!("reservation failure must fail closed"),
            },
            CutoverError::StagingAllocFailed
        );
        assert!(
            cut.migration_journal_stats().is_none(),
            "失败即关闭日志，不留下在途日志"
        );
        cut.step(TickInput::new(100)).expect("world unaffected");
    }

    #[test]
    fn world_mismatch_consuming_settle_recovers_via_world_entry() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        cut.step(TickInput::new(100)).expect("step");
        let mut other = {
            let revision = revision(ORACLE_BASE);
            let origin = *revision.canonical_origin();
            TrafficWorld::install(WorldInstallInput {
                profiles: laneflow_synth_generator::test_profiles::portable(&revision),
                revision: std::sync::Arc::clone(&revision),
                config: WorldConfig::try_new(crate::WorldConfigInput {
                    vehicle_capacity: 8,
                    route_capacity: 4,
                    route_edge_occurrence_capacity: 1_024,
                    route_conflict_occurrence_capacity: 1_024,
                    fixed_delta_time_ms: 100,
                })
                .expect("有效的交通配置"),
                execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
                source: source_for(origin, "fixture://other-world"),
                world_id: WorldId::new(9),
                policy_selection: crate::test_policy::selection(&revision),
            })
            .expect("install other world")
        };
        let tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        // 错世界结算：消耗形 API 丢弃事务对象，来源世界保持在途锁定。
        assert_eq!(
            tx.commit(&mut other).unwrap_err(),
            CutoverError::TransactionWorldMismatch {
                expected_world: WorldId::new(0)
            }
        );
        drop(other);
        assert!(
            cut.migration_journal_stats().is_some(),
            "来源世界的日志仍开启"
        );
        // 世界级恢复入口：显式放弃在途候选，旧世界从当前状态继续。
        cut.abandon_in_flight_cutover().expect("recover in-flight");
        assert!(cut.migration_journal_stats().is_none());
        cut.step(TickInput::new(100)).expect("world continues");
        // 恢复后可重新发起并正常结算。
        let retry = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        retry
            .abandon(&mut cut)
            .expect("clean abandon after recovery");
        assert!(cut.migration_journal_stats().is_none());
    }

    #[test]
    fn stale_transaction_cannot_adopt_recovered_journal() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://stale");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        cut.step(TickInput::new(100)).expect("step");
        let stale = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        // 宿主误用：恢复在途锁定的同时仍持有旧事务，随后重新发起。
        cut.abandon_in_flight_cutover().expect("recover");
        let mut fresh = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.step(TickInput::new(100)).expect("silence step");
        // 旧事务对新轮次日志失败关闭：pump 与 abandon 都不触碰新日志。
        let mut stale = stale;
        assert_eq!(
            stale.pump(&mut cut).unwrap_err(),
            CutoverError::TransactionWorldMismatch {
                expected_world: WorldId::new(0)
            }
        );
        assert!(
            cut.migration_journal_stats().is_some(),
            "新事务日志保持开启"
        );
        assert_eq!(
            stale.abandon(&mut cut).unwrap_err(),
            CutoverError::TransactionWorldMismatch {
                expected_world: WorldId::new(0)
            }
        );
        assert!(cut.migration_journal_stats().is_some());
        // 新事务不受影响，正常结算。
        fresh.pump(&mut cut).expect("fresh pump");
        let _ = fresh.commit(&mut cut).expect("fresh commit");
    }

    #[test]
    fn pump_failure_settlement_releases_candidate_state() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://release");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        let limits = CutoverTransactionLimits {
            max_journal_bytes: 63,
            ..CutoverTransactionLimits::default()
        };
        let mut tx = prepare(&mut cut, ORACLE_TARGET, ORACLE_LFSD, &limits);
        cut.step(TickInput::new(100))
            .expect("step overflows journal");
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::JournalOverflow
        );
        // 宿主保留事务变量：候选被整体丢弃，不滞留任何净新增内存。
        assert!(tx.candidate.is_none());
        assert!(cut.state.migration_journal().is_none());
    }

    #[test]
    fn settled_transaction_dropped_with_world_releases_old_root() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://old-root-release");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        let old_root = Arc::downgrade(&cut.state.binding.revision);
        let target_revision = revision(ORACLE_TARGET);
        let target_origin = *target_revision.canonical_origin();
        let descriptor = descriptor_for(&cut, target_origin, ORACLE_LFSD);
        let mut tx = cut
            .prepare_cross_revision_cutover(
                target_revision,
                source_for(target_origin, "fixture://old-root-release"),
                &descriptor,
                ORACLE_LFSD,
                &preflight_limits(),
                &CutoverTransactionLimits {
                    max_journal_bytes: 63,
                    ..CutoverTransactionLimits::default()
                },
            )
            .expect("prepare");
        cut.step(TickInput::new(100))
            .expect("step overflows journal");
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::JournalOverflow
        );
        // 宿主丢弃世界、只保留已结算事务：旧根对象不得经事务残留。
        drop(cut);
        assert!(
            old_root.upgrade().is_none(),
            "settled transaction must not retain the old root"
        );
    }

    #[test]
    fn abandon_in_flight_cutover_fails_without_in_flight() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://clean");
        assert_eq!(
            cut.abandon_in_flight_cutover().unwrap_err(),
            CutoverError::NoInFlightTransaction
        );
    }

    #[test]
    fn occurrence_capacity_bounds_window_registrations() {
        // max+1 注入：世界侧 occurrence 计数被测试置零（驱动防御闭合——
        // 合法输入下世界预检与重放算术同构，本分支结构性不可达）。
        let mut cut = {
            let revision = revision(ORACLE_BASE);
            let origin = *revision.canonical_origin();
            TrafficWorld::install(WorldInstallInput {
                profiles: laneflow_synth_generator::test_profiles::portable(&revision),
                revision: std::sync::Arc::clone(&revision),
                config: WorldConfig::try_new(crate::WorldConfigInput {
                    vehicle_capacity: 8,
                    route_capacity: 4,
                    route_edge_occurrence_capacity: 2,
                    route_conflict_occurrence_capacity: 2,
                    fixed_delta_time_ms: 100,
                })
                .expect("有效的交通配置"),
                execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
                source: source_for(origin, "fixture://capacity-cut"),
                world_id: WorldId::new(0),
                policy_selection: crate::test_policy::selection(&revision),
            })
            .expect("install")
        };
        let (entry, exit) = entry_exit(&cut);
        cut.register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        cut.state.committed.live_route_edge_occurrence_count = 0;
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.register_route(RouteRegisterInput::new(vec![entry]))
            .expect("window route passes tampered world preflight");
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::EdgeOccurrenceCapacityExceeded {
                total: 3,
                capacity: 2,
            }
        );
        assert!(cut.migration_journal_stats().is_none());
        cut.step(TickInput::new(100)).expect("old world continues");

        // max 形态：恰好等于容量时通过。
        let mut tight = {
            let revision = revision(ORACLE_BASE);
            let origin = *revision.canonical_origin();
            TrafficWorld::install(WorldInstallInput {
                profiles: laneflow_synth_generator::test_profiles::portable(&revision),
                revision: std::sync::Arc::clone(&revision),
                config: WorldConfig::try_new(crate::WorldConfigInput {
                    vehicle_capacity: 8,
                    route_capacity: 4,
                    route_edge_occurrence_capacity: 3,
                    route_conflict_occurrence_capacity: 3,
                    fixed_delta_time_ms: 100,
                })
                .expect("有效的交通配置"),
                execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
                source: source_for(origin, "fixture://capacity-tight"),
                world_id: WorldId::new(0),
                policy_selection: crate::test_policy::selection(&revision),
            })
            .expect("install")
        };
        let (entry, exit) = entry_exit(&tight);
        tight
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let mut tx = prepare(
            &mut tight,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits {
                max_journal_bytes: 64 * 1_024,
                ..CutoverTransactionLimits::default()
            },
        );
        tight
            .register_route(RouteRegisterInput::new(vec![exit]))
            .expect("third edge stays within capacity");
        tx.pump(&mut tight)
            .expect("pump applies to the capacity bound");
        let _ = tx.commit(&mut tight).expect("commit at the capacity bound");
    }

    #[test]
    fn vehicle_replaced_during_window_replays_correctly() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let mut plain = installed_world(ORACLE_BASE, "fixture://plain");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        plain
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let old = spawn_on(&mut cut, route, 20_000, 5_000);
        spawn_on(&mut plain, route, 20_000, 5_000);
        for _ in 0..2 {
            cut.step(TickInput::new(100)).expect("cut step");
            plain.step(TickInput::new(100)).expect("plain step");
        }
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        // 窗口内两世界同序列：强制完成 + 原子替换。
        let force_complete = |world: &mut TrafficWorld, handle: crate::VehicleHandle| {
            let index = usize::try_from(handle.index()).expect("index");
            world
                .state
                .committed
                .vehicles
                .slot_mut(index)
                .state
                .as_mut()
                .expect("vehicle")
                .status = crate::VehicleStatus::Completed;
        };
        force_complete(&mut cut, old);
        force_complete(&mut plain, old);
        let replacement =
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 2_000, 0)
                .with_open_entrance();
        cut.replace_completed_vehicle(old, replacement)
            .expect("cut replace");
        plain
            .replace_completed_vehicle(old, replacement)
            .expect("plain replace");
        for _ in 0..2 {
            cut.step(TickInput::new(100)).expect("cut step");
            plain.step(TickInput::new(100)).expect("plain step");
        }
        tx.pump(&mut cut).expect("pump replays replacement");
        let commit = tx.commit(&mut cut).expect("commit");
        assert_eq!(commit.events.as_slice().len(), 1);
        assert!(!commit.events.is_empty());
        assert!(matches!(
            commit.events.as_slice()[0],
            CutoverEvent::RevisionCutoverCommitted { .. }
        ));
        assert_same_committed(&cut, &plain.state);
        for _ in 0..3 {
            cut.step(TickInput::new(100)).expect("cut step");
            plain.step(TickInput::new(100)).expect("plain step");
            assert_same_committed(&cut, &plain.state);
        }
    }

    #[test]
    fn saturated_vehicle_replacement_replay_consumes_reused_free_slot() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://saturated-replace");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        let old = spawn_on(&mut cut, route, 20_000, 0);
        let free_slot_vehicle = spawn_on(&mut cut, route, 2_000, 0);
        cut.despawn_vehicle(free_slot_vehicle)
            .expect("create a recyclable free slot");
        let free_slot = usize::try_from(free_slot_vehicle.index()).expect("free slot index");
        assert_eq!(
            cut.state.committed.free_vehicles.last().copied(),
            Some(free_slot)
        );

        let old_index = usize::try_from(old.index()).expect("old slot index");
        let saturated_old = VehicleHandle::new(old.index(), u32::MAX);
        let mut vehicle_slot = cut.state.committed.vehicles.slot_mut(old_index);
        let old_state = vehicle_slot
            .state
            .as_mut()
            .expect("old vehicle remains live");
        old_state.handle = saturated_old;
        drop(vehicle_slot);
        cut.state.committed.vehicles.slot_mut(old_index).generation = u32::MAX;
        let order_index = cut
            .state
            .committed
            .live_order
            .iter()
            .position(|handle| *handle == old)
            .expect("old vehicle is in stable live order");
        cut.state.committed.live_order[order_index] = saturated_old;
        cut.state.rebuild_active_order();
        cut.state.derived.spawn_overlap.mark_stale();

        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.state
            .committed
            .vehicles
            .slot_mut(old_index)
            .state
            .as_mut()
            .expect("old vehicle remains live during the journal window")
            .status = VehicleStatus::Completed;
        cut.state.rebuild_active_order();
        cut.state.derived.spawn_overlap.mark_stale();
        let replacement = cut
            .replace_completed_vehicle(
                saturated_old,
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 2_000, 0)
                    .with_open_entrance(),
            )
            .expect("saturated generation replacement reuses the free slot");
        assert_eq!(
            usize::try_from(replacement.new.index()).expect("replacement index"),
            free_slot
        );
        assert!(cut.state.committed.free_vehicles.is_empty());

        tx.pump(&mut cut).expect("replay saturated replacement");
        let _ = tx.commit(&mut cut).expect("commit saturated replacement");
        assert!(cut.state.committed.free_vehicles.is_empty());
        let committed_route = cut
            .vehicle(replacement.new)
            .expect("replacement survives cutover")
            .route();

        let next = spawn_on(&mut cut, committed_route, 20_000, 0);
        assert_ne!(next, replacement.new);
        assert_eq!(
            cut.vehicle(replacement.new).map(|state| state.handle()),
            Some(replacement.new)
        );
        assert_eq!(cut.vehicle(next).map(|state| state.handle()), Some(next));
    }

    #[test]
    fn pump_budget_splits_application_across_pumps() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits {
                max_records_per_pump: 1,
                ..CutoverTransactionLimits::default()
            },
        );
        let candidate = tx.candidate.as_mut().expect("prepared candidate");
        assert_eq!(candidate.overlap_blocker(route, 0, 2_000, 4_500), None);
        cut.step(TickInput::new(100)).expect("step");
        let added = spawn_on(&mut cut, route, 2_000, 0);
        // 两条记录（TICK + SPAWNED）按预算分段应用。
        let first = tx.pump(&mut cut).expect("first pump");
        assert_eq!(first.applied_records, 1);
        assert!(!first.caught_up);
        assert_eq!(tx.applied_records(), 1);
        let second = tx.pump(&mut cut).expect("second pump");
        assert_eq!(second.applied_records, 1);
        assert!(second.caught_up);
        assert_eq!(tx.applied_records(), 2);
        assert_eq!(
            tx.candidate
                .as_mut()
                .unwrap()
                .overlap_blocker(route, 0, 2_000, 4_500),
            Some(added)
        );
        let _ = tx.commit(&mut cut).expect("commit after segmented pumps");
        assert_eq!(
            cut.state.overlap_blocker(route, 0, 2_000, 4_500),
            Some(added)
        );
    }

    #[test]
    fn newly_denied_suffix_increment_fails_and_clearing_retries() {
        // 窗口内「重绑后非法」：base 合法生成于 [entry, exit] 的车辆在
        // target 的 exit 拒绝下按增量重验证失败关闭；宿主清场（完成并
        // 替换到允许路线、移除受限路线）后显式重试成功。
        let mut cut = installed_world(BASE, "fixture://migration-base");
        let (entry, exit) = entry_exit(&cut);
        let allowed = cut
            .register_route(RouteRegisterInput::new(vec![entry]))
            .expect("allowed route");
        spawn_on(&mut cut, allowed, 20_000, 5_000);
        let mut tx = prepare(
            &mut cut,
            TARGET,
            LFSD_BYTES,
            &CutoverTransactionLimits::default(),
        );
        let denied_route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route legal on base");
        let vehicle = spawn_on(&mut cut, denied_route, 1_000, 5_000);
        assert_eq!(
            tx.pump(&mut cut).unwrap_err(),
            CutoverError::VehicleRevalidationFailed {
                vehicle: vehicle.index()
            }
        );
        assert_eq!(cut.event_cursor(), 0);
        // 清场：完成并替换到允许路线，移除受限路线。
        let index = usize::try_from(vehicle.index()).expect("index");
        cut.state
            .committed
            .vehicles
            .slot_mut(index)
            .state
            .as_mut()
            .expect("vehicle")
            .status = crate::VehicleStatus::Completed;
        cut.state.rebuild_active_order();
        cut.state.derived.spawn_overlap.mark_stale();
        cut.replace_completed_vehicle(
            vehicle,
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), allowed, 0, 1_000, 0)
                .with_open_entrance(),
        )
        .expect("clear onto allowed route");
        cut.remove_route(denied_route)
            .expect("clear restricted route");
        let mut tx = prepare(
            &mut cut,
            TARGET,
            LFSD_BYTES,
            &CutoverTransactionLimits::default(),
        );
        tx.pump(&mut cut).expect("pump after clearing");
        let _ = tx.commit(&mut cut).expect("commit after clearing");
        cut.step(TickInput::new(100)).expect("steps on target");
    }

    #[test]
    fn cross_revision_target_source_mismatch_fails_before_armed() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        let target_revision = revision(ORACLE_TARGET);
        let target_origin = *target_revision.canonical_origin();
        let descriptor = descriptor_for(&cut, target_origin, ORACLE_LFSD);
        let wrong_source = source_for(
            *revision(ORACLE_BASE).canonical_origin(),
            "fixture://wrong-target-source",
        );
        assert_eq!(
            match cut.prepare_cross_revision_cutover(
                target_revision,
                wrong_source,
                &descriptor,
                ORACLE_LFSD,
                &preflight_limits(),
                &CutoverTransactionLimits::default(),
            ) {
                Err(error) => error,
                Ok(_) => panic!("wrong target source must fail closed"),
            },
            CutoverError::TargetSourceRevisionMismatch
        );
        assert!(
            cut.migration_journal_stats().is_none(),
            "失败先于开启日志，不留下在途日志"
        );
        cut.step(TickInput::new(100)).expect("world unaffected");
    }

    const FULL_SPATIAL_LFCA: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
    );

    fn installed_world_with_dt(bytes: &[u8], key: &str, dt: u64) -> TrafficWorld {
        let revision = revision(bytes);
        let origin = *revision.canonical_origin();
        TrafficWorld::install(WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: std::sync::Arc::clone(&revision),
            config: WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: dt,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: source_for(origin, key),
            world_id: WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        })
        .expect("install")
    }

    #[test]
    fn prepare_rejects_target_signal_program_misaligned_with_tick() {
        // 源修订无信号控制器（任意步长可安装）；目标 full-spatial 相位
        // 30_000/5_000 ms，dt=600 下 5_000 非步长整数倍。
        let mut cut = installed_world_with_dt(BASE, "fixture://signal-cut", 600);
        let target_revision = revision(FULL_SPATIAL_LFCA);
        let target_origin = *target_revision.canonical_origin();
        let descriptor = descriptor_for(&cut, target_origin, &[]);
        assert_eq!(
            match cut.prepare_cross_revision_cutover(
                target_revision,
                source_for(target_origin, "fixture://signal-target"),
                &descriptor,
                &[],
                &preflight_limits(),
                &CutoverTransactionLimits::default(),
            ) {
                Err(error) => error,
                Ok(_) => panic!("misaligned signal program must fail closed"),
            },
            CutoverError::TargetSignalProgramInvalid
        );
        assert!(
            cut.migration_journal_stats().is_none(),
            "失败先于开启日志，不留下在途日志"
        );
        cut.step(TickInput::new(600)).expect("world unaffected");
    }

    #[test]
    fn prepare_signal_gate_passes_aligned_program_to_diff_auth() {
        // 对照：dt=500 与两相位均整除，信号门放行，失败移交 LFSD 认证。
        let mut cut = installed_world_with_dt(BASE, "fixture://signal-aligned", 500);
        let target_revision = revision(FULL_SPATIAL_LFCA);
        let target_origin = *target_revision.canonical_origin();
        let descriptor = descriptor_for(&cut, target_origin, &[]);
        let error = match cut.prepare_cross_revision_cutover(
            target_revision,
            source_for(target_origin, "fixture://signal-target"),
            &descriptor,
            &[],
            &preflight_limits(),
            &CutoverTransactionLimits::default(),
        ) {
            Err(error) => error,
            Ok(_) => panic!("empty diff bytes must fail LFSD auth"),
        };
        assert!(
            matches!(error, CutoverError::Descriptor(_)),
            "aligned program must pass the signal gate: {error}"
        );
        assert!(
            cut.migration_journal_stats().is_none(),
            "失败先于开启日志，不留下在途日志"
        );
    }

    #[test]
    fn commit_fails_closed_on_event_cursor_exhaustion() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cursor-cut");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        cut.step(TickInput::new(100)).expect("step");
        cut.state.committed.event_cursor = u64::MAX;
        let before_generation = cut.world_generation();
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.step(TickInput::new(100)).expect("silence step");
        tx.pump(&mut cut).expect("pump");
        // 耗尽在任何换绑前失败关闭：旧世界原样、日志关闭、游标不动。
        assert_eq!(
            tx.commit(&mut cut).unwrap_err(),
            CutoverError::EventCursorExhausted
        );
        assert_eq!(cut.state.committed.event_cursor, u64::MAX);
        assert_eq!(cut.world_generation(), before_generation);
        assert!(cut.migration_journal_stats().is_none(), "结算关闭日志");
        cut.step(TickInput::new(100)).expect("world unaffected");
    }

    #[test]
    fn commit_consumes_transaction_and_releases_retired_world() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://retire");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        cut.step(TickInput::new(100)).expect("step");
        let retired = Arc::downgrade(&cut.state.binding.revision);
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.step(TickInput::new(100)).expect("silence step");
        tx.pump(&mut cut).expect("pump");
        let commit = tx.commit(&mut cut).expect("commit");
        assert_eq!(commit.world_generation, cut.world_generation());
        // 事务已消耗：换出的旧世界随事务析构同步释放（§4 Retire）。
        assert!(
            retired.upgrade().is_none(),
            "retired revision must drop with the consumed transaction"
        );
        cut.step(TickInput::new(100)).expect("promoted world steps");
    }

    #[test]
    fn snapshot_during_armed_window_captures_old_state_only() {
        let mut cut = installed_world(ORACLE_BASE, "fixture://cut");
        let mut plain = installed_world(ORACLE_BASE, "fixture://plain");
        let (entry, exit) = entry_exit(&cut);
        let route = cut
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        plain
            .register_route(RouteRegisterInput::new(vec![entry, exit]))
            .expect("route");
        spawn_on(&mut cut, route, 10_000, 5_000);
        spawn_on(&mut plain, route, 10_000, 5_000);
        let mut tx = prepare(
            &mut cut,
            ORACLE_TARGET,
            ORACLE_LFSD,
            &CutoverTransactionLimits::default(),
        );
        cut.step(TickInput::new(100)).expect("step");
        plain.step(TickInput::new(100)).expect("plain step");
        // 准备期保存：只捕获旧根对象与旧动态状态，事务不受影响（§8 行）。
        let captured = cut.capture_snapshot().expect("capture");
        assert_eq!(
            captured.origin.network_revision(),
            cut.revision().canonical_origin().network_revision()
        );
        assert_eq!(
            crate::deterministic_state_digest(&captured).expect("digest"),
            crate::deterministic_state_digest(&plain.capture_snapshot().expect("capture"))
                .expect("digest")
        );
        tx.pump(&mut cut).expect("pump unaffected by capture");
        let _ = tx.commit(&mut cut).expect("commit unaffected by capture");
    }
}
