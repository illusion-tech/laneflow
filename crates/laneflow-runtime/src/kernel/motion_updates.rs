//! P5 直接写下一运动列，P6 按需组装逻辑值，P7 发布同一份列载荷（ADR 0031）。

use super::vehicle_store::{ActiveRow, BLOCK_ROWS, MotionBlock, MotionPosition, VehicleStore};
use crate::{RouteHandle, StepError, VehicleHandle, VehicleState, VehicleStatus};

#[derive(Clone, Copy, Debug)]
struct UpdateRow {
    slot: usize,
    physical: usize,
}

/// 下一拍 frontier 只需身份、游标与可达性字段，不读取控制成员或组装整车。
#[derive(Clone, Copy)]
pub(crate) struct FrontierMotionInput {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) route: RouteHandle,
    pub(crate) cursor: u32,
    pub(crate) progress_mm: u32,
    pub(crate) speed_mm_s: u32,
    pub(crate) status: VehicleStatus,
}

impl From<&VehicleState> for FrontierMotionInput {
    fn from(state: &VehicleState) -> Self {
        Self {
            vehicle: state.handle,
            route: state.route,
            cursor: state.route_edge_index,
            progress_mm: state.progress_mm,
            speed_mm_s: state.speed_mm_s,
            status: state.status,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_validation_checks_identity_before_error_and_completion_after_it() {
        use MotionRowError as Row;
        for (error, expected) in [
            (Row::NonFiniteMotion, StepError::NonFiniteMotion),
            (
                Row::ParkingInvariantViolation,
                StepError::ParkingInvariantViolation,
            ),
            (
                Row::WaitingInvariantViolation,
                StepError::WaitingInvariantViolation,
            ),
            (
                Row::ConflictInvariantViolation,
                StepError::ConflictInvariantViolation,
            ),
        ] {
            let mut report = MotionRowReport {
                error: Some(error),
                ..MotionRowReport::default()
            };
            assert_eq!(report.validate(1), Err(Row::ConflictInvariantViolation));
            report.canonical_rank = 2;
            assert_eq!(report.validate(0), Err(Row::ConflictInvariantViolation));
            assert_eq!(report.validate(1), Err(error));
            assert_eq!(StepError::from(error), expected);
            report.error = None;
            assert_eq!(report.validate(1), Err(Row::ConflictInvariantViolation));
            for (arrived, completed) in [(false, false), (false, true), (true, false), (true, true)]
            {
                report.finish(arrived, completed);
                assert_eq!(report.validate(1), Ok(()));
                assert_eq!(report.arrived(), arrived);
                assert_eq!(report.completed(), completed);
                assert_eq!(report.has_effects(), arrived || completed);
            }
        }
    }

    #[test]
    fn adoption_carries_only_local_motion_failures() {
        let failure = (9, MotionRowError::WaitingInvariantViolation);
        let stats = AdoptStats {
            first_bad: Some(failure),
            ..AdoptStats::default()
        };
        let result = ParallelAdopt::Adopted {
            first_bad: stats.first_bad,
        };
        let ParallelAdopt::Adopted { first_bad } = result else {
            unreachable!()
        };
        assert_eq!(first_bad, Some(failure));
        assert!(size_of::<MotionRowReport>() <= 8);
        assert!(size_of::<AdoptStats>() <= 5 * size_of::<usize>());
        assert!(size_of::<ParallelAdopt>() <= 2 * size_of::<usize>());
    }

    #[test]
    fn resource_rows_are_scratch_owned_and_keep_capacity_after_discard() {
        let mut updates = MotionUpdates::default();
        updates.try_prepare_rows(0, 0).unwrap();
        assert_eq!(updates.retained_logical_bytes(), 0);
        updates.try_prepare_rows(0, 17).unwrap();
        assert_eq!(
            updates.retained_logical_bytes(),
            super::super::state::vec_bytes(&updates.order)
                + super::super::state::vec_bytes(&updates.resource_rows)
        );
        assert!(updates.resource_rows.capacity() >= 17);
        let reserved = updates.retained_logical_bytes();
        updates
            .resource_rows
            .extend([0, 2, 4].map(super::ResourceRow::new));
        updates.clear();
        assert!(updates.resource_rows.is_empty());
        assert_eq!(updates.retained_logical_bytes(), reserved);
    }

    /// #814 验收：提交裁决只有一份运动列。发布交换 Current/Next 两套列缓冲，
    /// 不整表复制，也不经过逻辑值数组写回。
    #[test]
    fn publish_exchanges_column_buffers_without_copying_committed_motion() {
        type Columns = Vec<(*const u32, *const u32, *const u32, *const u16)>;
        fn columns(blocks: &[MotionBlock]) -> Columns {
            blocks
                .iter()
                .map(|block| {
                    (
                        block.route_cursor.as_ptr(),
                        block.progress_mm.as_ptr(),
                        block.speed_mm_s.as_ptr(),
                        block.carry_um.as_ptr(),
                    )
                })
                .collect()
        }
        let mut world = crate::kernel::waiting::tests::multi_gate_world(300);
        world.step(crate::TickInput::new(100)).unwrap();
        for tick in 0..4 {
            let committed = columns(&world.state.committed.vehicles.motion);
            let staged = columns(&world.state.workspace.motion_next.motion);
            assert_eq!(committed.len(), 300_usize.div_ceil(BLOCK_ROWS));
            world.step(crate::TickInput::new(100)).unwrap();
            assert_eq!(
                columns(&world.state.committed.vehicles.motion),
                staged,
                "tick {tick}: published columns must be the staged buffers"
            );
            assert_eq!(
                columns(&world.state.workspace.motion_next.motion),
                committed,
                "tick {tick}: previous committed buffers become the next staging area"
            );
        }
    }

    /// 一整块物理行全部离开后，P5 跳过该块、不重写其回报；并行消费不能凭上一拍
    /// 残留的完成标记与 rank 给空块重新置有效位。
    #[test]
    fn parallel_adopt_ignores_stale_reports_of_an_emptied_block() {
        let _guard = crate::kernel::execution::RESOURCE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _dispatch = crate::kernel::tick::force_motion_dispatch();
        let mut world = crate::kernel::waiting::tests::multi_gate_world(300);
        world.execution = crate::kernel::execution::WorldExecution::start_private(
            crate::ExecutionConfig::new(std::num::NonZeroU32::new(8).unwrap()),
            &world.state,
        );
        world.step(crate::TickInput::new(100)).unwrap();
        let first_block: Vec<_> = world
            .live_vehicles()
            .iter()
            .copied()
            .filter(|&handle| {
                world
                    .state
                    .committed
                    .vehicles
                    .active_row(handle)
                    .is_some_and(|row| row < BLOCK_ROWS)
            })
            .collect();
        assert_eq!(first_block.len(), BLOCK_ROWS, "fixture fills block 0");
        for handle in first_block {
            world.despawn_vehicle(handle).unwrap();
        }
        assert!(
            world.state.committed.vehicles.motion[0]
                .valid
                .iter()
                .all(|&bits| bits == 0)
        );
        for tick in 0..3 {
            world
                .step(crate::TickInput::new(100))
                .unwrap_or_else(|error| panic!("tick {tick} after emptying block 0: {error:?}"));
            assert!(
                world.state.committed.vehicles.motion[0]
                    .valid
                    .iter()
                    .all(|&bits| bits == 0),
                "tick {tick}: emptied block stays empty"
            );
        }
    }

    #[test]
    fn sparse_fill_uses_only_nonempty_spans_and_cuts_off_before_a_missing_span() {
        let world = crate::kernel::waiting::tests::multi_gate_world(8);
        let current = &world.state.committed.vehicles;
        let order: Vec<_> = world.live_vehicles()[..8].iter().copied().rev().collect();
        let mut updates = MotionUpdates::with_capacity(current.capacity());
        updates
            .try_prepare_rows(current.active_extent(), order.len())
            .unwrap();
        let pool = &crate::kernel::execution::ExecutionResources::Caller;
        let mut special = vec![u32::MAX; 12];
        for (rank, &handle) in order.iter().enumerate() {
            let report = &mut updates.reports[current.active_row(handle).unwrap()];
            *report = MotionRowReport::for_rank(rank as u32 + 1);
            report.finish(false, false);
        }
        SKIP_SPARSE.set(Some(0));
        let empty = updates
            .adopt_parallel(pool, &order, current, &mut special)
            .unwrap();
        SKIP_SPARSE.set(None);
        assert!(matches!(empty, ParallelAdopt::Adopted { first_bad: None }));
        assert!(special.is_empty() && updates.resource_rows.is_empty());
        for rank in [1, 5, 7] {
            let report = &mut updates.reports[current.active_row(order[rank]).unwrap()];
            report.finish(rank == 1, rank != 1);
            report.finalize_hints = super::super::resource_rows::FinalizeHints::frozen(true);
        }
        // 每两行一段。第二个有命中的段从 rank 4 开始，保留更早的到达。
        SKIP_SPARSE.set(Some(1));
        let broken = updates
            .adopt_parallel(pool, &order, current, &mut special)
            .unwrap();
        SKIP_SPARSE.set(None);
        assert!(matches!(
            broken,
            ParallelAdopt::Adopted {
                first_bad: Some((4, MotionRowError::ConflictInvariantViolation))
            }
        ));
        assert_eq!(special, [1]);
        assert_eq!(updates.len(), 4);
        assert_eq!(updates.resource_rows.len(), 1);
        assert_eq!(updates.resource_rows[0].index(), 1);
        let ok = updates
            .adopt_parallel(pool, &order, current, &mut special)
            .unwrap();
        assert!(matches!(ok, ParallelAdopt::Adopted { first_bad: None }));
        assert_eq!(special, [1, 5, 7]);
        assert_eq!(
            updates
                .resource_rows
                .iter()
                .map(|r| r.index())
                .collect::<Vec<_>>(),
            [1, 5, 7]
        );
        updates.reports[current.active_row(order[6]).unwrap()].error =
            Some(MotionRowError::NonFiniteMotion);
        let failed = updates
            .adopt_parallel(pool, &order, current, &mut special)
            .unwrap();
        assert!(matches!(
            failed,
            ParallelAdopt::Adopted {
                first_bad: Some((6, MotionRowError::NonFiniteMotion))
            }
        ));
        assert_eq!(special, [1, 5]);
    }

    #[test]
    fn equal_population_cannot_validate_a_hole_with_a_stale_success_report() {
        let world = crate::kernel::waiting::tests::multi_gate_world(3);
        let mut current = world.state.committed.vehicles.clone();
        let order = world.live_vehicles();
        let physical = current.active_row(order[0]).unwrap();
        let hole = current.active_row(order[1]).unwrap();
        current.slot_mut(order[1].index() as usize).state = None;
        current.motion[physical / BLOCK_ROWS].valid[physical % BLOCK_ROWS / 64] &=
            !(1 << (physical % 64));
        current.motion[hole / BLOCK_ROWS].valid[hole % BLOCK_ROWS / 64] |= 1 << (hole % 64);
        assert_eq!(accepted_row(&current, order[0]), None);
        assert_eq!(accepted_row(&current, order[1]), None);
        let mut updates = MotionUpdates::with_capacity(current.capacity());
        updates.try_prepare_rows(3, 1).unwrap();
        let report = &mut updates.reports[physical];
        *report = MotionRowReport::for_rank(1);
        report.finish(false, false);
        let result = updates
            .adopt_parallel(
                &crate::kernel::execution::ExecutionResources::Caller,
                &order[..1],
                &current,
                &mut Vec::new(),
            )
            .unwrap();
        assert!(matches!(
            result,
            ParallelAdopt::Adopted {
                first_bad: Some((0, MotionRowError::ConflictInvariantViolation))
            }
        ));
        assert_eq!(updates.len(), 0);
    }

    #[test]
    fn bound_updates_read_next_columns_and_controls_with_a_physical_hole() {
        let world = crate::kernel::waiting::tests::multi_gate_world(3);
        let mut current = world.state.committed.vehicles.clone();
        let first = world.vehicle(world.live_vehicles()[0]).unwrap();
        let last = world.vehicle(world.live_vehicles()[2]).unwrap();
        current
            .slot_mut(world.live_vehicles()[1].index() as usize)
            .state = None;
        let mut completed = first;
        completed.status = VehicleStatus::Completed;
        completed.maneuver_traversal = None;
        completed.waiting_membership = None;
        let mut moved = last;
        moved.progress_mm += 1;
        moved.speed_mm_s += 1;
        moved.carry_um = 999;
        let mut updates = MotionUpdates::from_states(
            &[
                (first.handle.index() as usize, completed),
                (last.handle.index() as usize, moved),
            ],
            &current,
        );
        assert_eq!(updates.validate(&current), Ok(()));
        let row = updates.row(0, &current);
        assert_eq!(row.source.handle(), first.handle);
        assert_eq!(row.source.position(), (&first).into());
        assert_eq!(row.status(), VehicleStatus::Completed);
        assert_eq!(row.control().waiting, None);
        assert_eq!(row.control().maneuver, None);
        assert_eq!(row.state(), completed);
        let row = updates.row(1, &current);
        assert_eq!(row.source.position(), (&last).into());
        assert_eq!(row.position(), (&moved).into());
        assert_eq!(row.state(), moved);
        assert_eq!(current.state(first.handle), Some(first));
        assert_eq!(current.state(last.handle), Some(last));
        assert_eq!(updates.active_len(), 1);
        let inputs: Vec<_> = (0..updates.len())
            .map(|index| updates.frontier_input(index, &current))
            .collect();
        assert_eq!(inputs[0].vehicle, completed.handle);
        assert_eq!(inputs[0].status, VehicleStatus::Completed);
        assert_eq!(inputs[1].route, moved.route);
        assert_eq!(inputs[1].cursor, moved.route_edge_index);
        assert_eq!(inputs[1].progress_mm, moved.progress_mm);
        assert_eq!(inputs[1].speed_mm_s, moved.speed_mm_s);
        // 同一行多次变化仍仅保留一个覆盖；恢复 Active 不重复扣数。
        for status in [VehicleStatus::Parked, VehicleStatus::Active] {
            updates
                .set_control(0, status, None, None, &current)
                .unwrap();
            assert_eq!(updates.control.len(), 1);
            assert_eq!(
                updates.active_len(),
                updates
                    .iter(&current)
                    .filter(|(_, state)| state.status == VehicleStatus::Active)
                    .count()
            );
        }
        updates.freeze_controls();
        assert_eq!(updates.active_len(), 2);
        updates.order[0].slot = last.handle.index() as usize;
        assert_eq!(
            updates.validate(&current),
            Err(StepError::ConflictInvariantViolation)
        );
    }
}

#[derive(Clone, Copy, Debug)]
struct ControlUpdate {
    logical_index: usize,
    status: VehicleStatus,
    maneuver: Option<crate::ManeuverTraversalState>,
    waiting: Option<crate::WaitingMembership>,
}

/// Current 身份绑定与 Next 数值借用；只在稀疏复杂消费者要求时组装完整逻辑值。
pub(crate) struct UpdateView<'a> {
    pub(crate) source: ActiveRow<'a>,
    next: &'a MotionBlock,
    control: Option<&'a ControlUpdate>,
}

impl UpdateView<'_> {
    pub(crate) fn position(&self) -> MotionPosition {
        self.source.position_in(self.next)
    }

    pub(crate) fn state(&self) -> VehicleState {
        let mut state = self.source.state_in(self.next);
        if let Some(control) = self.control {
            state.status = control.status;
            state.maneuver_traversal = control.maneuver;
            state.waiting_membership = control.waiting;
        }
        state
    }

    pub(crate) fn status(&self) -> VehicleStatus {
        self.control
            .map_or(VehicleStatus::Active, |control| control.status)
    }

    pub(crate) fn control(&self) -> super::vehicle_store::ControlState {
        self.control.map_or_else(
            || self.source.control(),
            |control| super::vehicle_store::ControlState {
                maneuver: control.maneuver,
                waiting: control.waiting,
            },
        )
    }
}

/// P5 回报仅存检查结果和稀疏副作用标志，数值唯一写在 next.motion。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MotionCheckpoint {
    #[default]
    Prelude,
    Parking,
    Waiting,
    Conflict,
    Calculation,
    Arrival,
    Complete,
}

/// P5 逐行计算只产生这四种无载荷错误。回报按物理行常驻，不随公开错误的载荷膨胀。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MotionRowError {
    NonFiniteMotion,
    ParkingInvariantViolation,
    WaitingInvariantViolation,
    ConflictInvariantViolation,
}

impl From<MotionRowError> for StepError {
    fn from(error: MotionRowError) -> Self {
        match error {
            MotionRowError::NonFiniteMotion => Self::NonFiniteMotion,
            MotionRowError::ParkingInvariantViolation => Self::ParkingInvariantViolation,
            MotionRowError::WaitingInvariantViolation => Self::WaitingInvariantViolation,
            MotionRowError::ConflictInvariantViolation => Self::ConflictInvariantViolation,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MotionRowReport {
    /// 独立于物理行的规范位置，零表示没有处理该行。
    pub(crate) canonical_rank: u32,
    /// 同一车辆内已经到达的检查位置；较早失败永不被后续数值结果覆盖。
    pub(crate) checkpoint: MotionCheckpoint,
    pub(super) error: Option<MotionRowError>,
    effects: u8,
    pub(crate) finalize_hints: super::resource_rows::FinalizeHints,
}

impl MotionRowReport {
    const ARRIVED: u8 = 1;
    const COMPLETED: u8 = 2;

    pub(super) fn for_rank(canonical_rank: u32) -> Self {
        Self {
            canonical_rank,
            ..Self::default()
        }
    }

    pub(super) fn finish(&mut self, arrived: bool, completed: bool) {
        self.effects = u8::from(arrived) | (u8::from(completed) << 1);
        self.checkpoint = MotionCheckpoint::Complete;
    }

    pub(super) fn arrived(self) -> bool {
        self.effects & Self::ARRIVED != 0
    }

    pub(super) fn completed(self) -> bool {
        self.effects & Self::COMPLETED != 0
    }

    fn has_effects(self) -> bool {
        self.effects != 0
    }

    /// 串行和分段消费均先核对回报身份，再恢复该车首错，只有成功行必须已完成。
    pub(super) fn validate(&self, rank: usize) -> Result<(), MotionRowError> {
        if self.canonical_rank as usize != rank + 1 {
            return Err(MotionRowError::ConflictInvariantViolation);
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        if self.checkpoint != MotionCheckpoint::Complete {
            return Err(MotionRowError::ConflictInvariantViolation);
        }
        Ok(())
    }
}

/// 资源行在补齐与横移结束后保持有序，序号只由收尾写入，零也是有效值。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ResourceRow {
    index: u32,
    pub(crate) sequence: u32,
}

impl ResourceRow {
    #[inline]
    fn new(index: usize) -> Self {
        // 每车至多一条更新，车辆容量为 u32。插入、查找和排序均只认更新下标。
        debug_assert!(u32::try_from(index).is_ok());
        Self {
            index: index as u32,
            sequence: 0,
        }
    }

    #[inline]
    pub(crate) fn index(self) -> usize {
        self.index as usize
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MotionUpdates {
    pub(crate) motion: Vec<MotionBlock>,
    pub(crate) reports: Vec<MotionRowReport>,
    order: Vec<UpdateRow>,
    control: Vec<ControlUpdate>,
    control_by_row: Vec<u32>,
    /// P6 三个消费者共用的规范有序行号；每拍重建，不持有资源裁决权。
    resource_rows: Vec<ResourceRow>,
    published: bool,
}

/// 并行规范消费的段数上限；每段的统计与输出切片都放在栈上。
const ADOPT_MAX_PARTS: usize = 128;

/// 并行规范消费的结果。
pub(super) enum ParallelAdopt {
    /// 规范顺序中有已不在存储里的句柄，或稀疏缓冲预留失败，交回串行消费。
    Fallback,
    /// `first_bad` 是首个不合格行的 rank 与错误；`specials` 已按 rank 升序写入
    /// 早于它的到达或完成行。失败时整份 Next 失效，只有此前的顺序表和资源行可读。
    Adopted {
        first_bad: Option<(usize, MotionRowError)>,
    },
}

#[derive(Clone, Copy, Default)]
struct AdoptStats {
    first_bad: Option<(usize, MotionRowError)>,
    skipped: bool,
    retain: usize,
    special: usize,
}

#[cfg(test)]
thread_local! {
    static SKIP_SPARSE: std::cell::Cell<Option<usize>> = const {std::cell::Cell::new(None)};
}

struct SparseOutput<'a> {
    start: usize,
    rows: &'a [UpdateRow],
    retain: &'a mut [ResourceRow],
    special: &'a mut [u32],
}

impl SparseOutput<'_> {
    fn fill(&mut self, reports: &[MotionRowReport]) -> bool {
        let mut retain = self.retain.iter_mut();
        let mut special = self.special.iter_mut();
        for (offset, row) in self.rows.iter().enumerate() {
            let rank = self.start + offset;
            let report = reports[row.physical];
            if report.finalize_hints.retain() {
                let Some(slot) = retain.next() else {
                    return false;
                };
                *slot = ResourceRow::new(rank);
            }
            if report.has_effects() {
                let Some(slot) = special.next() else {
                    return false;
                };
                *slot = u32::try_from(rank).expect("rank fits u32");
            }
        }
        retain.len() == 0 && special.len() == 0
    }
}

/// 活动车在生成时已按目录、持有者和代次绑定。接纳时只定位一次，并排除本拍未写的空块和孔洞。
#[inline]
pub(super) fn accepted_row(current: &VehicleStore, handle: VehicleHandle) -> Option<usize> {
    let physical = current.active_row(handle)?;
    let mask = current.motion[physical / BLOCK_ROWS].valid[physical % BLOCK_ROWS / 64];
    (mask & (1 << (physical % 64)) != 0).then_some(physical)
}

impl MotionUpdates {
    /// 按规范 rank 分段并行消费 P5 回报：worker 写本段的 `order` 行、校验回报并数出
    /// 资源保留行和稀疏的到达/完成行；协调器只求最小出错 rank，并按前缀和切开
    /// 互斥输出让第二遍并行写入。结果与串行逐行 `adopt` 完全相同；稀疏行留给
    /// 调用方按 rank 串行处理（到达观测和完成控制），再返回首错。
    pub(super) fn adopt_parallel(
        &mut self,
        resources: &crate::kernel::execution::ExecutionResources,
        active_order: &[VehicleHandle],
        current: &VehicleStore,
        specials: &mut Vec<u32>,
    ) -> Result<ParallelAdopt, StepError> {
        let count = active_order.len();
        self.order.clear();
        self.order
            .try_reserve(count)
            .map_err(|_| StepError::VehicleStorageAllocFailed)?;
        self.order.resize(
            count,
            UpdateRow {
                slot: 0,
                physical: 0,
            },
        );
        let parts = resources
            .dispatch_threads()
            .saturating_mul(4)
            .min(ADOPT_MAX_PARTS)
            .min(count)
            .max(1);
        let span = count.div_ceil(parts).max(1);
        let parts = count.div_ceil(span);
        let reports = &self.reports;
        let mut stats = [AdoptStats::default(); ADOPT_MAX_PARTS];
        {
            let mut rest: &mut [UpdateRow] = &mut self.order;
            let mut work: [Option<(&mut [UpdateRow], &mut AdoptStats)>; ADOPT_MAX_PARTS] =
                std::array::from_fn(|_| None);
            for (slot, stat) in work.iter_mut().zip(stats.iter_mut()).take(parts) {
                let take = span.min(rest.len());
                let (rows, tail) = std::mem::take(&mut rest).split_at_mut(take);
                *slot = Some((rows, stat));
                rest = tail;
            }
            resources.for_each_part(&mut work[..parts], 1, |part, work| {
                let (rows, stat) = work[0].as_mut().expect("assigned order slice");
                let start = part * span;
                for (offset, row) in rows.iter_mut().enumerate() {
                    let rank = start + offset;
                    let handle = active_order[rank];
                    let Some(physical) = accepted_row(current, handle) else {
                        if current.status(handle).is_none() {
                            stat.skipped = true;
                        } else {
                            stat.first_bad =
                                Some((rank, MotionRowError::ConflictInvariantViolation));
                        }
                        return;
                    };
                    let report = reports[physical];
                    if let Err(error) = report.validate(rank) {
                        stat.first_bad = Some((rank, error));
                        return;
                    }
                    *row = UpdateRow {
                        slot: handle.index() as usize,
                        physical,
                    };
                    stat.retain += usize::from(report.finalize_hints.retain());
                    stat.special += usize::from(report.has_effects());
                }
            });
        }
        if stats[..parts].iter().any(|stat| stat.skipped) {
            self.order.clear();
            return Ok(ParallelAdopt::Fallback);
        }
        // 段内遇错即停，段号即 rank 先后：第一个有错的段给出全局最小出错 rank。
        let bad_part = stats[..parts]
            .iter()
            .position(|stat| stat.first_bad.is_some());
        let first_bad = bad_part.and_then(|part| stats[part].first_bad);
        let used = bad_part.map_or(parts, |part| part + 1);
        let limit = first_bad.map_or(count, |(rank, _)| rank);
        let retain_total: usize = stats[..used].iter().map(|stat| stat.retain).sum();
        let special_total: usize = stats[..used].iter().map(|stat| stat.special).sum();
        // 稀疏缓冲是可选暂存：预留失败交回串行消费，不新增领域错误。
        specials.clear();
        if specials.try_reserve(special_total).is_err() {
            self.order.clear();
            return Ok(ParallelAdopt::Fallback);
        }
        specials.resize(special_total, 0);
        // 生产者与本遍读取同一份冻结回报。第一遍无命中就没有第二次分发。
        self.order.truncate(limit);
        self.resource_rows.clear();
        if retain_total | special_total == 0 {
            return Ok(ParallelAdopt::Adopted { first_bad });
        }
        // 必需资源行已按活动车上限准备，特殊行是可选暂存。
        self.resource_rows.resize(retain_total, ResourceRow::new(0));
        let order = &self.order;
        let mut retain_rest = self.resource_rows.as_mut_slice();
        let mut special_rest = specials.as_mut_slice();
        let mut work: [Option<SparseOutput<'_>>; ADOPT_MAX_PARTS] = std::array::from_fn(|_| None);
        let mut assigned = 0;
        for (part, stat) in stats[..used].iter().enumerate() {
            if stat.retain | stat.special == 0 {
                continue;
            }
            let (retain, tail) = retain_rest.split_at_mut(stat.retain);
            retain_rest = tail;
            let (special, tail) = special_rest.split_at_mut(stat.special);
            special_rest = tail;
            let start = part * span;
            work[assigned] = Some(SparseOutput {
                start,
                rows: &order[start..(start + span).min(limit)],
                retain,
                special,
            });
            assigned += 1;
        }
        let work = &mut work[..assigned];
        #[cfg(test)]
        let skip = SKIP_SPARSE.get();
        resources.for_each_part(work, 1, |_index, slot| {
            #[cfg(test)]
            if skip == Some(_index) {
                return;
            }
            let output = slot[0].as_mut().expect("assigned sparse span");
            if output.fill(reports) {
                slot[0] = None;
            }
        });
        if let Some(failed) = work.iter().flatten().next() {
            // 未交付的段入口截断。先让调用方处理更早的到达和完成，绝不读本段占位。
            let start = failed.start;
            let earlier = &stats[..start / span];
            self.resource_rows
                .truncate(earlier.iter().map(|s| s.retain).sum());
            specials.truncate(earlier.iter().map(|s| s.special).sum());
            self.order.truncate(start);
            return Ok(ParallelAdopt::Adopted {
                first_bad: Some((start, MotionRowError::ConflictInvariantViolation)),
            });
        }
        Ok(ParallelAdopt::Adopted { first_bad })
    }

    /// 并行消费后处理一个稀疏完成行：与 `adopt` 中完成分支相同的控制覆盖。
    pub(crate) fn adopt_completed(
        &mut self,
        rank: usize,
        current: &VehicleStore,
    ) -> Result<(), StepError> {
        let slot = self.order[rank].slot;
        let old = current
            .active_control(slot)
            .expect("next state has active predecessor");
        self.set_control(
            rank,
            VehicleStatus::Completed,
            old.maneuver,
            old.waiting,
            current,
        )
    }
}

impl MotionUpdates {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self::try_with_capacity(capacity).expect("next motion storage allocation")
    }

    pub(crate) fn try_with_capacity(
        capacity: usize,
    ) -> Result<Self, std::collections::TryReserveError> {
        let blocks = capacity.div_ceil(BLOCK_ROWS);
        let mut updates = Self::default();
        updates.motion.try_reserve_exact(blocks)?;
        for block in 0..blocks {
            updates.motion.push(MotionBlock::try_with_rows(
                (capacity - block * BLOCK_ROWS).min(BLOCK_ROWS),
            )?);
        }
        Ok(updates)
    }

    /// 回报与规范消费暂存仅为本拍真实物理跨度/活动数准备；空世界不保留整表。
    /// 分配在任何 P5 行求值前完成，失败不会发布下一列或消费真实资源。
    pub(crate) fn try_prepare_rows(
        &mut self,
        extent: usize,
        active: usize,
    ) -> Result<(), StepError> {
        self.reports
            .try_reserve(extent.saturating_sub(self.reports.len()))
            .map_err(|_| StepError::VehicleStorageAllocFailed)?;
        self.control_by_row
            .try_reserve(extent.saturating_sub(self.control_by_row.len()))
            .map_err(|_| StepError::VehicleStorageAllocFailed)?;
        self.order
            .try_reserve(active.saturating_sub(self.order.len()))
            .map_err(|_| StepError::VehicleStorageAllocFailed)?;
        self.resource_rows
            .try_reserve(active.saturating_sub(self.resource_rows.len()))
            .map_err(|_| StepError::VehicleStorageAllocFailed)?;
        self.reports.resize(extent, MotionRowReport::default());
        self.control_by_row.resize(extent, 0);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn from_states(states: &[(usize, VehicleState)], current: &VehicleStore) -> Self {
        let mut updates = Self::with_capacity(current.capacity());
        updates
            .try_prepare_rows(current.active_extent(), states.len())
            .unwrap();
        for &(slot, state) in states {
            assert_eq!(slot, state.handle.index() as usize);
            updates.push(state, current);
        }
        updates
    }

    pub(crate) fn clear(&mut self) {
        for changed in &self.control {
            self.control_by_row[self.order[changed.logical_index].physical] = 0;
        }
        self.order.clear();
        self.control.clear();
        self.resource_rows.clear();
        // 下一次列式求值会覆盖全部有效字。手工构造的测试输入从新缓冲开始。
        self.published = false;
    }

    pub(crate) fn len(&self) -> usize {
        self.order.len()
    }

    /// 每个更新行至多一个控制覆盖；重复写回替换原项，恢复 Active 也保留该项。
    pub(crate) fn active_len(&self) -> usize {
        self.order.len()
            - self
                .control
                .iter()
                .filter(|change| change.status != VehicleStatus::Active)
                .count()
    }

    /// 按更新序号读取一行 Frontier 分类输入；供分段并行分类使用。
    pub(crate) fn frontier_input(
        &self,
        index: usize,
        current: &VehicleStore,
    ) -> FrontierMotionInput {
        let row = self.row(index, current);
        let offset = self.order[index].physical % BLOCK_ROWS;
        FrontierMotionInput {
            vehicle: row.source.handle(),
            route: row.source.route(),
            cursor: row.next.route_cursor[offset],
            progress_mm: row.next.progress_mm[offset],
            speed_mm_s: row.next.speed_mm_s[offset],
            status: row.status(),
        }
    }

    pub(crate) fn resource_rows(&self) -> &[ResourceRow] {
        &self.resource_rows
    }

    #[inline]
    pub(crate) fn set_resource_sequence(&mut self, resource: usize, sequence: u32) {
        self.resource_rows[resource].sequence = sequence;
    }

    #[cfg(test)]
    pub(crate) fn resource_indices(&self) -> Vec<usize> {
        self.resource_rows.iter().map(|row| row.index()).collect()
    }

    /// 容量已在 P5 求值前准备；筛选不分配，也不改变首错或资源消费顺序。
    #[cfg(test)]
    pub(crate) fn select_resource_rows(
        &mut self,
        current: &VehicleStore,
        mut select: impl FnMut(UpdateView<'_>) -> bool,
    ) {
        self.resource_rows.clear();
        for index in 0..self.order.len() {
            if select(self.row(index, current)) {
                self.resource_rows.push(ResourceRow::new(index));
            }
        }
    }

    /// 只补充 Waiting 暂存实际新增的控制义务；旧成员及 P5 完成行已由 hints 保留。
    /// 原候选已规范有序，控制覆盖唯一；追加前查原前缀避免超过已预留的 Active 容量。
    pub(crate) fn supplement_resource_rows(&mut self) {
        let original = self.resource_rows.len();
        for changed in &self.control {
            if (changed.status != VehicleStatus::Active
                || changed.waiting.is_some()
                || changed.maneuver.is_some())
                && self.resource_rows[..original]
                    .binary_search_by_key(&changed.logical_index, |row| row.index())
                    .is_err()
            {
                self.resource_rows
                    .push(ResourceRow::new(changed.logical_index));
            }
        }
        if self.resource_rows.len() != original {
            self.resource_rows.sort_unstable_by_key(|row| row.index);
        }
    }

    #[cfg(test)]
    pub(crate) fn push(&mut self, state: VehicleState, current: &VehicleStore) {
        let physical = current
            .active_row(state.handle)
            .expect("next state has active predecessor");
        let index = self.order.len();
        self.order.push(UpdateRow {
            slot: state.handle.index() as usize,
            physical,
        });
        // 手工逻辑值 fixture 默认保留完整遍历，独立于生产筛选谓词。
        self.resource_rows.push(ResourceRow::new(index));
        self.set(index, state, current)
            .expect("test next control allocation");
    }

    pub(crate) fn adopt(
        &mut self,
        handle: crate::VehicleHandle,
        physical: usize,
        completed: bool,
        hints: super::resource_rows::FinalizeHints,
        current: &VehicleStore,
    ) -> Result<(), StepError> {
        let index = self.order.len();
        self.order.push(UpdateRow {
            slot: handle.index() as usize,
            physical,
        });
        if completed {
            let old = current
                .active_control(handle.index() as usize)
                .expect("next state has active predecessor");
            self.set_control(
                index,
                VehicleStatus::Completed,
                old.maneuver,
                old.waiting,
                current,
            )?;
        }
        if hints.retain() {
            self.resource_rows.push(ResourceRow::new(index));
        }
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn get(&self, index: usize, current: &VehicleStore) -> (usize, VehicleState) {
        let row = self.order[index];
        let state = if self.published {
            current
                .slot(row.slot)
                .state
                .expect("next state has live predecessor")
        } else {
            let block = &self.motion[row.physical / BLOCK_ROWS];
            let offset = row.physical % BLOCK_ROWS;
            assert_ne!(
                block.valid[offset / 64] & (1 << (offset % 64)),
                0,
                "next row initialized"
            );
            let mut state = current
                .active_with_motion(row.slot, row.physical, block)
                .expect("next state has active predecessor");
            if let Some(index) = self.control_by_row[row.physical].checked_sub(1) {
                let control = self.control[index as usize];
                state.status = control.status;
                state.maneuver_traversal = control.maneuver;
                state.waiting_membership = control.waiting;
            }
            state
        };
        (row.slot, state)
    }

    pub(crate) fn try_get(
        &self,
        index: usize,
        current: &VehicleStore,
    ) -> Option<(usize, VehicleState)> {
        (index < self.len()).then(|| self.get(index, current))
    }

    pub(crate) fn row<'a>(&'a self, index: usize, current: &'a VehicleStore) -> UpdateView<'a> {
        assert!(!self.published, "next motion has not been published");
        let row = self.order[index];
        let next = &self.motion[row.physical / BLOCK_ROWS];
        assert_ne!(
            next.valid[row.physical % BLOCK_ROWS / 64] & (1 << (row.physical % 64)),
            0,
            "next row initialized"
        );
        UpdateView {
            source: current
                .active_binding_at(row.slot, row.physical)
                .expect("next state has active predecessor"),
            next,
            control: self.control_by_row[row.physical]
                .checked_sub(1)
                .map(|index| &self.control[index as usize]),
        }
    }

    pub(crate) fn iter<'a>(
        &'a self,
        current: &'a VehicleStore,
    ) -> impl Iterator<Item = (usize, VehicleState)> + 'a {
        (0..self.len()).map(|index| self.get(index, current))
    }

    /// 规范位置映射不读取或物化下一状态列。
    pub(crate) fn slot_index(&self, index: usize) -> usize {
        self.order[index].slot
    }

    pub(crate) fn slot_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.order.iter().map(|row| row.slot)
    }

    pub(crate) fn staged_route_cursor(&self, index: usize) -> u32 {
        assert!(!self.published, "next motion has not been published");
        let row = self.order[index];
        self.motion[row.physical / BLOCK_ROWS].route_cursor[row.physical % BLOCK_ROWS]
    }

    pub(crate) fn changed_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.control.iter().map(|changed| changed.logical_index)
    }

    /// 只排序实际控制变化，保留 P7 稀疏资源变更的规范消费顺序。
    pub(crate) fn freeze_controls(&mut self) {
        self.control
            .sort_unstable_by_key(|changed| changed.logical_index);
        for (index, changed) in self.control.iter().enumerate() {
            self.control_by_row[self.order[changed.logical_index].physical] =
                u32::try_from(index + 1).expect("control capacity fits u32");
        }
    }

    /// 按横移后的实际前杠位置更新 P6 工作集，保留 P5 已冻结的控制和预约义务。
    pub(crate) fn set_handoff_motion(
        &mut self,
        index: usize,
        state: VehicleState,
        current: &VehicleStore,
        compiled: Option<&super::tables::CompiledRoute>,
        lengths: &[u32],
    ) -> Result<(), StepError> {
        let previous = self.row(index, current).source.position();
        self.set(index, state, current)?;
        let hints = &mut self.reports[self.order[index].physical].finalize_hints;
        let retain_before = hints.retain();
        *hints = hints.frozen_obligations().with_motion(
            compiled,
            lengths,
            previous,
            (&state).into(),
            state.status != VehicleStatus::Active,
        );
        if retain_before != hints.retain() {
            match self
                .resource_rows
                .binary_search_by_key(&index, |row| row.index())
            {
                Ok(position) => {
                    self.resource_rows.remove(position);
                }
                Err(position) => self.resource_rows.insert(position, ResourceRow::new(index)),
            }
        }
        Ok(())
    }

    pub(crate) fn set(
        &mut self,
        index: usize,
        state: VehicleState,
        current: &VehicleStore,
    ) -> Result<(), StepError> {
        let row = self.order[index];
        let block = &mut self.motion[row.physical / BLOCK_ROWS];
        let offset = row.physical % BLOCK_ROWS;
        block.route_cursor[offset] = state.route_edge_index;
        block.progress_mm[offset] = state.progress_mm;
        block.speed_mm_s[offset] = state.speed_mm_s;
        block.carry_um[offset] = state.carry_um;
        block.valid[offset / 64] |= 1 << (offset % 64);
        self.set_control(
            index,
            state.status,
            state.maneuver_traversal,
            state.waiting_membership,
            current,
        )
    }

    /// 控制收尾只写稀疏变化，不重写 P5 已完成的四列数值结果。
    pub(crate) fn set_control(
        &mut self,
        index: usize,
        status: VehicleStatus,
        maneuver: Option<crate::ManeuverTraversalState>,
        waiting: Option<crate::WaitingMembership>,
        current: &VehicleStore,
    ) -> Result<(), StepError> {
        let changed = self
            .control_changed(index, status, maneuver, waiting, current)
            .expect("next state has active predecessor");
        self.set_control_changed(index, status, maneuver, waiting, changed)
    }

    /// 控制记录相对拍初是否变化；行没有 Active 前驱时返回 `None`。只读，可在
    /// 并行规划里先算好再交给 [`Self::set_control_changed`]。
    pub(crate) fn control_changed(
        &self,
        index: usize,
        status: VehicleStatus,
        maneuver: Option<crate::ManeuverTraversalState>,
        waiting: Option<crate::WaitingMembership>,
        current: &VehicleStore,
    ) -> Option<bool> {
        let old = current.active_control(self.order.get(index)?.slot)?;
        Some(status != VehicleStatus::Active || waiting != old.waiting || maneuver != old.maneuver)
    }

    /// 同 [`Self::set_control`]，`changed` 由调用方按 [`Self::control_changed`] 算好。
    pub(crate) fn set_control_changed(
        &mut self,
        index: usize,
        status: VehicleStatus,
        maneuver: Option<crate::ManeuverTraversalState>,
        waiting: Option<crate::WaitingMembership>,
        changed: bool,
    ) -> Result<(), StepError> {
        let row = self.order[index];
        let replacement = ControlUpdate {
            logical_index: index,
            status,
            maneuver,
            waiting,
        };
        match self.control_by_row[row.physical].checked_sub(1) {
            Some(index) => self.control[index as usize] = replacement,
            None if changed => {
                self.control
                    .try_reserve(1)
                    .map_err(|_| StepError::VehicleStorageAllocFailed)?;
                self.control_by_row[row.physical] =
                    u32::try_from(self.control.len() + 1).expect("control capacity fits u32");
                self.control.push(replacement);
            }
            None => {}
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn validate(&self, current: &VehicleStore) -> Result<(), StepError> {
        // 测试保留独立的全表校验，与 P5 交付的覆盖范围对照。
        if self.motion.len() != current.motion.len() {
            return Err(StepError::ConflictInvariantViolation);
        }
        for (source, next) in current.motion.iter().zip(&self.motion) {
            for (source, next) in source.valid.iter().zip(next.valid) {
                if *source != next {
                    return Err(StepError::ConflictInvariantViolation);
                }
            }
        }
        let rows: usize = current
            .motion
            .iter()
            .flat_map(|block| block.valid)
            .map(|word| word.count_ones() as usize)
            .sum();
        if rows != self.order.len()
            || self
                .order
                .iter()
                .any(|row| current.active_binding_at(row.slot, row.physical).is_none())
        {
            return Err(StepError::ConflictInvariantViolation);
        }
        Ok(())
    }

    pub(crate) fn publish(&mut self, current: &mut VehicleStore) {
        // 目录/活动列在安装时预留，稀疏冷池在 P6 按实际变化预留；这里不增长容量。
        for control_index in 0..self.control.len() {
            let index = self.control[control_index].logical_index;
            let row = self.order[index];
            let (_, state) = self.get(index, current);
            if state.status == VehicleStatus::Active {
                current.apply_control(state);
            } else {
                let generation = current.slot(row.slot).generation;
                current.set(
                    row.slot,
                    super::tables::VehicleSlot {
                        generation,
                        state: Some(state),
                    },
                );
                self.motion[row.physical / BLOCK_ROWS].valid[row.physical % BLOCK_ROWS / 64] &=
                    !(1 << (row.physical % 64));
            }
        }
        std::mem::swap(&mut current.motion, &mut self.motion);
        self.published = true;
    }

    /// P6 最后准备发布所需的实际冷记录，不把稀疏池按最大车辆容量预留。
    pub(crate) fn prepare_storage(&self, current: &mut VehicleStore) -> Result<(), StepError> {
        let mut inactive = 0;
        let mut control = 0;
        for changed in &self.control {
            if changed.status != VehicleStatus::Active {
                inactive += 1;
            } else if changed.maneuver.is_some() || changed.waiting.is_some() {
                let handle = self.row(changed.logical_index, current).source.handle();
                if !current.has_control(handle) {
                    control += 1;
                }
            }
        }
        current
            .try_prepare_pools(inactive, control)
            .map_err(|_| StepError::VehicleStorageAllocFailed)
    }

    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        use super::state::vec_bytes;
        let Self {
            motion,
            reports,
            order,
            control,
            control_by_row,
            resource_rows,
            published: _,
        } = self;
        vec_bytes(motion)
            + vec_bytes(reports)
            + vec_bytes(order)
            + vec_bytes(control)
            + vec_bytes(control_by_row)
            + vec_bytes(resource_rows)
            + motion
                .iter()
                .map(MotionBlock::retained_columns_bytes)
                .sum::<u64>()
    }
}
