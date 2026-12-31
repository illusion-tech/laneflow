//! 物理列批量求值；完整 join 后按规范逻辑与检查位置消费错误和真实资源预留。

#[cfg(test)]
use super::MotionBasis;
use super::motion::MotionQuery;
use super::{
    BoundedDistance, MOTION_DISPATCH_MIN_ACTIVE, MotionInputs, MotionTaskView,
    ParkingArrivalObservation, ParkingArrivals, ParkingBinding, StepError, VehicleState,
    VehicleStatus, committed_speed_limit, distance_to_occurrence_start, finite_meters,
    leader_gap_m, motion_dispatch_fuse_forced, push_parking_arrival, remaining_to_route_end,
    si_meters, si_speed, speed_drop_within_window,
};
#[cfg(test)]
use super::{
    LAST_MOTION_DISPATCH_STATS, MOTION_CALCULATIONS, MOTION_DIAGNOSTICS, MOTION_SLOT_GAP,
    MotionWorkChunkRecord, aggregate_motion_tls, count_motion_path, motion_dispatch_forced,
    motion_injection, motion_tls_snapshot, note_columnar_work, note_motion_cache_use,
};
use crate::kernel::motion_updates::{
    MotionCheckpoint, MotionRowError, MotionRowReport, MotionUpdates,
};
use crate::kernel::tables::CompiledRoute;
use crate::kernel::vehicle_store::BLOCK_ROWS;
use crate::kernel::vehicle_store::MotionPosition;

use super::MotionCursorRow;

pub(super) struct Chunk<'a> {
    cursor: &'a mut [u32],
    progress: &'a mut [u32],
    speed: &'a mut [u32],
    carry: &'a mut [u16],
    reports: &'a mut [MotionRowReport],
    /// 本块物理行的（路线, 游标）派生量缓存；缓存不可用时为 `None`。
    cursor_rows: Option<&'a mut [Option<MotionCursorRow>]>,
}

fn chunks<'a>(
    updates: &'a mut MotionUpdates,
    current: &'a crate::kernel::vehicle_store::VehicleStore,
    extent: usize,
    rows: usize,
    cursor_rows: Option<&'a mut [Option<MotionCursorRow>]>,
) -> impl Iterator<Item = (usize, Chunk<'a>)> + Send {
    let mut cursor_blocks = cursor_rows.map(|cursor_rows| cursor_rows.chunks_mut(BLOCK_ROWS));
    updates
        .motion
        .iter_mut()
        .zip(updates.reports.chunks_mut(BLOCK_ROWS))
        .enumerate()
        .take(extent.div_ceil(BLOCK_ROWS))
        .map(move |(block, pair)| {
            let cursor_block = cursor_blocks.as_mut().and_then(Iterator::next);
            (block, pair, cursor_block)
        })
        .filter(|(block, _, _)| current.motion[*block].valid.iter().any(|&bits| bits != 0))
        .flat_map(move |(block, (motion, reports), cursor_block)| {
            let len = extent.saturating_sub(block * BLOCK_ROWS).min(BLOCK_ROWS);
            let cursor_chunks = cursor_block
                .into_iter()
                .flat_map(move |cursor_block| cursor_block.chunks_mut(rows))
                .map(Some)
                .chain(std::iter::repeat_with(|| None));
            motion.route_cursor[..len]
                .chunks_mut(rows)
                .zip(motion.progress_mm[..len].chunks_mut(rows))
                .zip(motion.speed_mm_s[..len].chunks_mut(rows))
                .zip(motion.carry_um[..len].chunks_mut(rows))
                .zip(reports[..len].chunks_mut(rows))
                .zip(cursor_chunks)
                .enumerate()
                .take(
                    extent
                        .saturating_sub(block * BLOCK_ROWS)
                        .min(BLOCK_ROWS)
                        .div_ceil(rows),
                )
                .map(
                    move |(
                        chunk,
                        (((((cursor, progress), speed), carry), reports), cursor_rows),
                    )| {
                        (
                            block * BLOCK_ROWS + chunk * rows,
                            Chunk {
                                cursor,
                                progress,
                                speed,
                                carry,
                                reports,
                                cursor_rows,
                            },
                        )
                    },
                )
        })
}

// 只保存本数值批次真正消费的列；没有 VehicleState/PreparedVehicleMotion 输入表。
macro_rules! batch_columns {
    ($($name:ident: $ty:ty = $value:expr),+ $(,)?) => {
        struct Batch { $($name: [$ty; BLOCK_ROWS]),+ }
        impl Batch { fn new() -> Self { Self { $($name: [$value; BLOCK_ROWS]),+ } } }
    };
}
batch_columns! {
    enabled: bool = false, complex: bool = false, reserved_parking: bool = false,
    desired: u32 = 0, min_gap: f32 = 0.0,
    headway: f32 = 0.0, accel: f32 = 1.0, comfort: f32 = 1.0, emergency: f32 = 1.0,
    leader: f32 = f32::INFINITY, has_leader: bool = false,
    leader_speed: f32 = 0.0, safe_room: f32 = f32::INFINITY,
    feasible_follower_room_um: u64 = laneflow_motion_kernel::NO_FOLLOWER_ROOM,
    stop: f32 = f32::INFINITY,
    route_end: f32 = f32::INFINITY,
    stop_mm: u32 = laneflow_motion_kernel::NO_HOLD_TARGET,
    route_end_mm: u32 = laneflow_motion_kernel::NO_HOLD_TARGET,
    limit_hold: laneflow_motion_kernel::LimitHold = laneflow_motion_kernel::LimitHold::None,
    envelope: f32 = 0.0, hard_room: u32 = 0, limit: u32 = 0,
    edge_length: u32 = 0, exhausted_speed_cap: u32 = 0,
    waiting_hop: Option<u32> = None,
    conflict_hop: Option<u32> = None,
    has_proposal: bool = false, proposal_speed: f32 = 0.0, proposal_travel: f32 = 0.0,
    out_proposal_speed: f32 = 0.0, out_proposal_travel: f32 = 0.0,
    travel_mm: u32 = 0, travel_m: f32 = 0.0, exhausted: bool = false, valid: bool = false,
    drop_first: usize = 0, drop_index: usize = 0, drop_active: bool = false,
    drop_distance: u32 = 0, drop_limit: u32 = 0,
    walk_active: bool = false, walk_length: u32 = 0, can_hop: bool = false, has_next: bool = false,
}

impl Batch {
    fn store(&mut self, row: usize, basis: &MotionInputs) {
        self.enabled[row] = true;
        self.desired[row] = basis.desired_mm_s;
        self.min_gap[row] = si_meters(basis.min_gap_mm);
        self.headway[row] = basis.time_headway;
        self.accel[row] = basis.max_accel;
        self.comfort[row] = basis.comfort_decel;
        self.emergency[row] = basis.emergency_decel;
        self.has_leader[row] = basis.leader_gap.is_some();
        self.leader[row] = leader_gap_m(basis.leader_gap).unwrap_or(f32::INFINITY);
        self.leader_speed[row] = si_speed(basis.leader_speed_mm_s);
        self.safe_room[row] = basis.safe_room_m();
        self.feasible_follower_room_um[row] = basis.follower_room_um;
        self.route_end[row] = finite_meters(basis.route_end).unwrap_or(f32::INFINITY);
        self.route_end_mm[row] = super::hold_target_mm(Some(basis.route_end));
        self.envelope[row] = basis.envelope_m;
        self.edge_length[row] = basis.edge_length_mm;
        self.drop_first[row] = basis.speed_drop_first;
        self.limit[row] = basis.current_limit_mm_s;
        if let Some((travel, speed)) = basis.proposal {
            self.has_proposal[row] = true;
            self.proposal_travel[row] = travel;
            self.proposal_speed[row] = speed;
        }
    }
}

/// 同 [`speed_drop_may_constrain`]；`cursor_row` 键已核对且与 `inputs` 同一游标行时，
/// 下降点距离取自物理行缓存，结果相同。
fn speed_drop_may_constrain_at(
    cursor_row: Option<&MotionCursorRow>,
    compiled: &CompiledRoute,
    inputs: &MotionInputs,
    cursor: usize,
    progress_mm: u32,
    delta_s: f32,
) -> bool {
    let Some(distance) = cursor_row
        .filter(|row| {
            row.cursor() as usize == cursor
                && row.hop().speed_drop_first as usize == inputs.speed_drop_first
        })
        .and_then(|row| row.speed_drop_distance(progress_mm))
    else {
        return speed_drop_may_constrain(compiled, inputs, cursor, progress_mm, delta_s);
    };
    let Some(mm) = distance else {
        return false;
    };
    #[cfg(test)]
    note_columnar_work(11, 1);
    speed_drop_within_window(inputs, mm, delta_s)
}

pub(super) fn speed_drop_may_constrain(
    compiled: &CompiledRoute,
    inputs: &MotionInputs,
    cursor: usize,
    progress_mm: u32,
    delta_s: f32,
) -> bool {
    let Some(drop) = compiled.speed_limit_drop.get(inputs.speed_drop_first) else {
        return false;
    };
    #[cfg(test)]
    note_columnar_work(11, 1);
    let distance = (drop.from_route_edge_index as usize)
        .checked_add(1)
        .and_then(|to| {
            distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                cursor,
                progress_mm,
                to,
            )
        });
    match distance {
        Some(BoundedDistance::Finite(mm)) => speed_drop_within_window(inputs, mm, delta_s),
        Some(BoundedDistance::BeyondFinite) => false,
        None => true,
    }
}

fn arrival(
    view: MotionTaskView<'_>,
    old: VehicleState,
    next: VehicleState,
) -> Result<bool, MotionRowError> {
    let Some(ParkingBinding::Reserved(reservation)) =
        view.read.committed.parking.binding(old.handle)
    else {
        return Ok(false);
    };
    if next.status != VehicleStatus::Active {
        return Err(MotionRowError::ParkingInvariantViolation);
    }
    Ok(!view.read.parking_arrived_for(old, reservation)
        && view.read.parking_arrived_for(next, reservation))
}

fn write_value(chunk: &mut Chunk<'_>, row: usize, next: VehicleState) {
    chunk.cursor[row] = next.route_edge_index;
    chunk.progress[row] = next.progress_mm;
    chunk.speed[row] = next.speed_mm_s;
    chunk.carry[row] = next.carry_um;
}

#[derive(Clone, Copy)]
enum NumericPhase {
    Fused,
    Proposal,
    Project,
    Quantize,
}

const NUMERIC_ROWS: usize = 16;

/// 只把复杂行所在的数值子批分段；相邻同路径子批合并，不重复准备物理块。
struct NumericSpans {
    complex: [bool; BLOCK_ROWS / NUMERIC_ROWS],
    cursor: usize,
    rows: usize,
}

impl NumericSpans {
    fn new(complex: &[bool]) -> Self {
        assert!(complex.len() <= BLOCK_ROWS, "numeric storage block");
        Self {
            complex: std::array::from_fn(|group| {
                let start = group * NUMERIC_ROWS;
                start < complex.len()
                    && complex[start..(start + NUMERIC_ROWS).min(complex.len())]
                        .iter()
                        .any(|&complex| complex)
            }),
            cursor: 0,
            rows: complex.len(),
        }
    }
}

impl Iterator for NumericSpans {
    type Item = (std::ops::Range<usize>, bool);

    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor == self.rows {
            return None;
        }
        let start = self.cursor;
        let complex = self.complex[start / NUMERIC_ROWS];
        let mut end = (start + NUMERIC_ROWS).min(self.rows);
        while end < self.rows && self.complex[end / NUMERIC_ROWS] == complex {
            end = (end + NUMERIC_ROWS).min(self.rows);
        }
        self.cursor = end;
        Some((start..end, complex))
    }
}

#[cfg(test)]
mod span_tests {
    use super::*;

    #[test]
    fn a_single_complex_row_does_not_promote_the_whole_storage_block() {
        for (row, expected) in [
            (0, vec![(0..16, true), (16..128, false)]),
            (63, vec![(0..48, false), (48..64, true), (64..128, false)]),
            (127, vec![(0..112, false), (112..128, true)]),
        ] {
            let mut complex = [false; BLOCK_ROWS];
            complex[row] = true;
            assert_eq!(NumericSpans::new(&complex).collect::<Vec<_>>(), expected);
        }
        assert_eq!(
            NumericSpans::new(&[true; BLOCK_ROWS]).collect::<Vec<_>>(),
            vec![(0..128, true)]
        );
        assert_eq!(
            NumericSpans::new(&[false; 17]).collect::<Vec<_>>(),
            vec![(0..17, false)]
        );
        assert!(NumericSpans::new(&[]).next().is_none());
    }
}

/// 诊断构建收集整数几何 §5.1、§5.2 的改写（#1505）；常规构建不分配、不传入。
#[cfg(feature = "motion-trace")]
type HoldColumn = [Option<laneflow_motion_kernel::HoldCommit>; BLOCK_ROWS];
#[cfg(not(feature = "motion-trace"))]
type HoldColumn = ();

#[cfg(feature = "motion-trace")]
fn hold_slice(
    column: &mut HoldColumn,
    range: std::ops::Range<usize>,
) -> Option<&mut [Option<laneflow_motion_kernel::HoldCommit>]> {
    Some(&mut column[range])
}

#[cfg(not(feature = "motion-trace"))]
fn hold_slice(
    _: &mut HoldColumn,
    _: std::ops::Range<usize>,
) -> Option<&mut [Option<laneflow_motion_kernel::HoldCommit>]> {
    None
}

/// 一个运动块在本拍各数值阶段共用的输入：来源块、块内起始行、运动内核与步长。
#[derive(Clone, Copy)]
struct NumericBlock<'a> {
    source: &'a crate::kernel::vehicle_store::MotionBlock,
    offset: usize,
    kernel: laneflow_motion_kernel::Kernel,
    delta_s: f32,
}

fn numerical(
    batch: &mut Batch,
    chunk: &mut Chunk<'_>,
    block: NumericBlock<'_>,
    phase: NumericPhase,
    range: std::ops::Range<usize>,
    held: &mut HoldColumn,
) -> laneflow_motion_kernel::Stats {
    let NumericBlock {
        source,
        offset,
        kernel,
        delta_s,
    } = block;
    let n = range.len();
    let offset = offset + range.start;
    let (proposal_speed, proposal_travel, out_speed, out_travel) = match phase {
        NumericPhase::Fused | NumericPhase::Proposal => (
            &batch.proposal_speed[range.clone()],
            &batch.proposal_travel[range.clone()],
            &mut batch.out_proposal_speed[range.clone()],
            &mut batch.out_proposal_travel[range.clone()],
        ),
        NumericPhase::Project | NumericPhase::Quantize => (
            &batch.out_proposal_speed[range.clone()],
            &batch.out_proposal_travel[range.clone()],
            &mut batch.proposal_speed[range.clone()],
            &mut batch.proposal_travel[range.clone()],
        ),
    };
    let input = laneflow_motion_kernel::Input {
        enabled: &batch.enabled[range.clone()],
        speed_mm_s: &source.speed_mm_s[offset..offset + n],
        desired_mm_s: &batch.desired[range.clone()],
        progress_mm: &source.progress_mm[offset..offset + n],
        carry_um: &source.carry_um[offset..offset + n],
        hard_room_mm: &batch.hard_room[range.clone()],
        exhausted_speed_cap_mm_s: &batch.exhausted_speed_cap[range.clone()],
        committed_limit_mm_s: &[u32::MAX; BLOCK_ROWS][range.clone()],
        leader_m: &batch.leader[range.clone()],
        has_leader: &batch.has_leader[range.clone()],
        leader_speed_m_s: &batch.leader_speed[range.clone()],
        safe_room_m: &batch.safe_room[range.clone()],
        feasible_follower_room_um: &batch.feasible_follower_room_um[range.clone()],
        min_gap_m: &batch.min_gap[range.clone()],
        time_headway: &batch.headway[range.clone()],
        max_accel: &batch.accel[range.clone()],
        comfort_decel: &batch.comfort[range.clone()],
        emergency_decel: &batch.emergency[range.clone()],
        stop_m: &batch.stop[range.clone()],
        route_end_m: &batch.route_end[range.clone()],
        stop_mm: &batch.stop_mm[range.clone()],
        route_end_mm: &batch.route_end_mm[range.clone()],
        limit_hold: &batch.limit_hold[range.clone()],
        envelope_m: &batch.envelope[range.clone()],
        has_proposal: &batch.has_proposal[range.clone()],
        proposal_speed_m_s: proposal_speed,
        proposal_travel_m: proposal_travel,
    };
    let stats = if matches!(phase, NumericPhase::Fused) {
        let mut output = laneflow_motion_kernel::DirectOutput {
            speed_mm_s: &mut chunk.speed[range.clone()],
            progress_mm: &mut chunk.progress[range.clone()],
            carry_um: &mut chunk.carry[range.clone()],
            travel_mm: &mut batch.travel_mm[range.clone()],
            exhausted: &mut batch.exhausted[range.clone()],
            valid: &mut batch.valid[range.clone()],
            hold: hold_slice(held, range.clone()),
        };
        #[cfg(test)]
        let stats = kernel
            .run_direct_with_stats(&input, &mut output, delta_s)
            .expect("physical motion columns have identical ranges");
        #[cfg(not(test))]
        let stats = {
            kernel
                .run_direct(&input, &mut output, delta_s)
                .expect("physical motion columns have identical ranges");
            laneflow_motion_kernel::Stats::default()
        };
        stats
    } else {
        let mut output = laneflow_motion_kernel::Output {
            speed_mm_s: &mut chunk.speed[range.clone()],
            progress_mm: &mut chunk.progress[range.clone()],
            carry_um: &mut chunk.carry[range.clone()],
            travel_mm: &mut batch.travel_mm[range.clone()],
            travel_m: &mut batch.travel_m[range.clone()],
            proposal_speed_m_s: out_speed,
            proposal_travel_m: out_travel,
            exhausted: &mut batch.exhausted[range.clone()],
            valid: &mut batch.valid[range.clone()],
            hold: hold_slice(held, range.clone()),
        };
        match phase {
            NumericPhase::Fused => unreachable!("direct output handled above"),
            NumericPhase::Proposal => kernel.proposal(&input, &mut output, delta_s),
            NumericPhase::Project => kernel.float_projection(&input, &mut output, delta_s),
            NumericPhase::Quantize => kernel.quantize(&input, &mut output, delta_s),
        }
        .expect("physical motion columns have identical ranges")
    };
    #[cfg(test)]
    {
        if matches!(phase, NumericPhase::Fused | NumericPhase::Proposal) {
            note_columnar_work(4, stats.proposal_lanes_computed);
            note_columnar_work(5, stats.proposal_lanes_reused);
        }
        if matches!(phase, NumericPhase::Fused | NumericPhase::Project) {
            note_columnar_work(6, stats.active_lanes);
        }
        note_columnar_work(
            7,
            input.enabled[..stats.vector_lanes]
                .iter()
                .filter(|&&v| v)
                .count(),
        );
        note_columnar_work(8, stats.vector_lanes);
        note_columnar_work(9, stats.integer_vector_lanes);
        note_columnar_work(10, stats.scalar_tail_lanes);
        note_columnar_work(13, 1);
        note_columnar_work(15, stats.active_lanes);
    }
    stats
}

fn apply_speed_limits(
    routes: &[Option<&CompiledRoute>],
    batch: &mut Batch,
    chunk: &mut Chunk<'_>,
    block: NumericBlock<'_>,
    range: std::ops::Range<usize>,
) {
    let NumericBlock {
        source,
        offset,
        kernel,
        delta_s,
    } = block;
    for row in range.clone() {
        batch.drop_index[row] = batch.drop_first[row];
        batch.drop_active[row] = batch.enabled[row] && batch.valid[row] && batch.complex[row];
    }
    while batch.drop_active[range.clone()]
        .iter()
        .any(|&active| active)
    {
        for (row, &compiled) in routes.iter().enumerate().take(range.end).skip(range.start) {
            if !batch.drop_active[row] {
                continue;
            }
            let gathered = (|| {
                let compiled = compiled?;
                let Some(drop) = compiled.speed_limit_drop.get(batch.drop_index[row]) else {
                    return Some(None);
                };
                batch.drop_index[row] += 1;
                #[cfg(test)]
                note_columnar_work(11, 1);
                let distance = distance_to_occurrence_start(
                    &compiled.occurrence_segments,
                    &compiled.occurrence_offsets,
                    &compiled.segment_totals,
                    source.route_cursor[offset + row] as usize,
                    source.progress_mm[offset + row],
                    (drop.from_route_edge_index as usize).checked_add(1)?,
                )?;
                let BoundedDistance::Finite(distance) = distance else {
                    return Some(None);
                };
                Some(Some((distance, drop.target_mm_s)))
            })();
            match gathered {
                Some(Some((distance, limit))) => {
                    batch.drop_distance[row] = distance;
                    batch.drop_limit[row] = limit;
                }
                Some(None) => batch.drop_active[row] = false,
                None => {
                    batch.drop_active[row] = false;
                    batch.enabled[row] = false;
                    chunk.reports[row].error = Some(MotionRowError::NonFiniteMotion);
                }
            }
        }
        kernel
            .limit(
                &laneflow_motion_kernel::LimitInput {
                    speed_mm_s: &source.speed_mm_s[offset + range.start..offset + range.end],
                    distance_mm: &batch.drop_distance[range.clone()],
                    limit_mm_s: &batch.drop_limit[range.clone()],
                    carry_um: &source.carry_um[offset + range.start..offset + range.end],
                    comfort_decel: &batch.comfort[range.clone()],
                    emergency_decel: &batch.emergency[range.clone()],
                },
                &mut laneflow_motion_kernel::LimitOutput {
                    next_speed_m_s: &mut batch.out_proposal_speed[range.clone()],
                    hold: &mut batch.limit_hold[range.clone()],
                    active: &mut batch.drop_active[range.clone()],
                },
                delta_s,
            )
            .expect("speed projection columns have identical ranges");
    }
}

fn compute(
    view: MotionTaskView<'_>,
    rank: &[u32],
    kernel: laneflow_motion_kernel::Kernel,
    start: usize,
    mut chunk: Chunk<'_>,
    delta_s: f32,
) {
    let mut batch = Batch::new();
    #[cfg(feature = "motion-trace")]
    let mut held: HoldColumn = [None; BLOCK_ROWS];
    #[cfg(not(feature = "motion-trace"))]
    let mut held: HoldColumn = ();
    // 游标缓存与输出列分开借用；读取整行不需搬入临时值。
    let mut cursor_rows = chunk.cursor_rows.take();
    let n = chunk.cursor.len();
    let current = view
        .read
        .committed
        .vehicles
        .active_block(start, n)
        .expect("physical motion chunk stays within one validated storage block");
    let source = current.motion;
    let offset = start % BLOCK_ROWS;
    // 只在本块计算的借用期保留已验证路线，两个约束扫描共用；不跨拍保存引用。
    let mut routes = [None; BLOCK_ROWS];
    let mut profiles = [None; BLOCK_ROWS];
    #[cfg(feature = "motion-trace")]
    let mut traced = [None; BLOCK_ROWS];
    #[cfg(test)]
    note_columnar_work(14, n);
    // 块首可能是空槽。只在本次计算内复用首辆有效车的车型，序号仅对当前绑定有效。
    let first_profile = (0..n).find_map(|row| {
        let ordinal = current.row(row)?.profile();
        Some((ordinal, view.read.binding.profiles.get(ordinal)?))
    });
    for (row, route) in routes.iter_mut().enumerate().take(n) {
        let Some(state) = current.row(row) else {
            // 绑定失效不能沿用上一拍同位置的成功回报。
            chunk.reports[row] = MotionRowReport::default();
            continue;
        };
        let handle = state.handle();
        let position = state.position_in(source);
        #[cfg(feature = "motion-trace")]
        {
            traced[row] = Some(handle);
        }
        let canonical_rank = rank[handle.index() as usize];
        let Some(active_index) = canonical_rank.checked_sub(1).map(|index| index as usize) else {
            chunk.reports[row] = MotionRowReport::default();
            continue;
        };
        let mut report = MotionRowReport::for_rank(canonical_rank);
        let prepared = (|| {
            #[cfg(test)]
            if motion_injection::nonfinite_injected(view.read.binding.world_id, active_index) {
                return Err(MotionRowError::NonFiniteMotion);
            }
            report.checkpoint = MotionCheckpoint::Parking;
            let parking_binding = view.read.committed.parking.binding(handle);
            // 行借用已证明 Active；无 binding 时原语只检查该状态，不读取其它字段。
            if parking_binding.is_some()
                && (!view.read.parking_state_valid_with_binding(
                    handle,
                    &state.state(),
                    parking_binding,
                ) || matches!(parking_binding, Some(ParkingBinding::Occupied(_))))
            {
                return Err(MotionRowError::ParkingInvariantViolation);
            }
            batch.reserved_parking[row] =
                matches!(parking_binding, Some(ParkingBinding::Reserved(_)));
            report.checkpoint = MotionCheckpoint::Waiting;
            let compiled = view.read.compiled_route(state.route());
            let waiting = view.waiting_stop_for(state, compiled).map_err(
                |super::motion::WaitingStopError| MotionRowError::WaitingInvariantViolation,
            )?;
            report.checkpoint = MotionCheckpoint::Conflict;
            let compiled = compiled.ok_or(MotionRowError::ConflictInvariantViolation)?;
            let cursor_row = cursor_rows
                .as_deref_mut()
                .and_then(|rows| rows.get_mut(row))
                .and_then(|slot| cursor_row_for(view, slot, state.route(), compiled, position));
            let ordinal = state.profile();
            let profile = match first_profile {
                Some((first, profile)) if ordinal == first => Some(profile),
                _ => view.read.binding.profiles.get(ordinal),
            };
            let conflict = view
                .conflict_stop_at(state, delta_s, compiled, profile, cursor_row)
                .map_err(|crate::kernel::conflict_tick::ConflictInvariant| {
                    MotionRowError::ConflictInvariantViolation
                })?;
            report.checkpoint = MotionCheckpoint::Calculation;
            let old_control = state.control();
            let slot = handle.index() as usize;
            report.finalize_hints = crate::kernel::resource_rows::FinalizeHints::frozen(
                old_control.waiting.is_some()
                    || old_control.maneuver.is_some()
                    || view.waiting_plan_by_vehicle[slot].is_some()
                    || view.conflict_motion_by_vehicle[slot].is_some()
                    || view.conflict_next_eligibility[slot].is_some()
                    || view.read.conflict_read().reservation(handle).is_some(),
            );
            let cached = view
                .motion_cache
                .get(active_index)
                .filter(|entry| entry.vehicle == handle);
            if let Some(next) = cached
                .and_then(|entry| entry.preview(view.motion_previews))
                .and_then(|preview| preview.reuse(waiting, conflict))
            {
                let old = state.state();
                let next = next.apply(old);
                #[cfg(feature = "motion-trace")]
                crate::kernel::motion_trace::record(handle, |tick| {
                    crate::kernel::motion_trace::TraceEvent::Motion {
                        tick,
                        vehicle: handle,
                        path: crate::kernel::motion_trace::MotionPath::PreviewReused,
                        motion: None,
                    }
                });
                #[cfg(test)]
                note_motion_cache_use(true);
                #[cfg(test)]
                note_columnar_work(3, 1);
                report.checkpoint = MotionCheckpoint::Arrival;
                let arrived = arrival(view, old, next)?;
                let completed = next.status == VehicleStatus::Completed;
                write_value(&mut chunk, row, next);
                let hints = report.finalize_hints;
                report.finalize_hints = match cursor_row {
                    Some(cursor_row) => hints.with_cursor_row_motion(
                        cursor_row,
                        position,
                        (&next).into(),
                        completed,
                    ),
                    None => hints.with_motion(
                        Some(compiled),
                        view.read
                            .binding
                            .revision
                            .traffic()
                            .lane_lengths_millimetres(),
                        position,
                        (&next).into(),
                        completed,
                    ),
                };
                report.finish(arrived, completed);
                return Ok(());
            }
            let reused_basis = cached
                .and_then(|entry| entry.basis_index)
                .and_then(|index| view.motion_bases.get(index.get() as usize - 1))
                .filter(|basis| basis.matches(state, delta_s, parking_binding));
            #[cfg(test)]
            note_columnar_work(2, usize::from(reused_basis.is_some()));
            let basis = reused_basis
                .map(|basis| basis.inputs)
                .or_else(|| {
                    view.read.prepare_motion_inputs_at(
                        state,
                        compiled,
                        profile?,
                        delta_s,
                        MotionQuery {
                            parking_binding,
                            horizon: cached.and_then(|entry| entry.horizon),
                            ..MotionQuery::default()
                        },
                        cursor_row,
                    )
                })
                .ok_or(MotionRowError::NonFiniteMotion)?;
            *route = Some(compiled);
            profiles[row] = Some(ordinal);
            batch.complex[row] = speed_drop_may_constrain_at(
                cursor_row,
                compiled,
                &basis,
                position.route_edge_index as usize,
                position.progress_mm,
                delta_s,
            );
            #[cfg(test)]
            MOTION_CALCULATIONS.set(MOTION_CALCULATIONS.get() + 1);
            batch.store(row, &basis);
            batch.waiting_hop[row] = waiting.map(|stop| stop.hop);
            batch.conflict_hop[row] = conflict.map(|barrier| barrier.constraint.hop);
            let limits = basis.limits(position.progress_mm, waiting, conflict, false);
            #[cfg(feature = "motion-trace")]
            super::trace_motion(
                handle,
                crate::kernel::motion_trace::MotionPath::Columnar,
                crate::kernel::motion_trace::TraceStart {
                    route_edge_index: position.route_edge_index,
                    progress_mm: position.progress_mm,
                    speed_mm_s: state.speed_mm_s(),
                    carry_um: position.carry_um,
                },
                &basis,
                limits.stop,
                limits.hard_room_mm,
                delta_s,
            );
            batch.stop[row] = limits.stop.and_then(finite_meters).unwrap_or(f32::INFINITY);
            batch.stop_mm[row] = super::hold_target_mm(limits.stop);
            batch.hard_room[row] = limits.hard_room_mm;
            batch.exhausted_speed_cap[row] = limits.exhausted_speed_cap(&basis, delta_s);
            chunk.cursor[row] = position.route_edge_index;
            Ok(())
        })();
        if let Err(error) = prepared {
            batch.enabled[row] = false;
            report.error = Some(error);
        }
        chunk.reports[row] = report;
    }
    if !batch.enabled[..n].iter().any(|&enabled| enabled) {
        return;
    }
    let block = NumericBlock {
        source,
        offset,
        kernel,
        delta_s,
    };
    for (range, complex) in NumericSpans::new(&batch.complex[..n]) {
        if !batch.enabled[range.clone()].iter().any(|&enabled| enabled) {
            continue;
        }
        if complex {
            numerical(
                &mut batch,
                &mut chunk,
                block,
                NumericPhase::Proposal,
                range.clone(),
                &mut held,
            );
            for row in range.clone() {
                if batch.enabled[row] && !batch.valid[row] {
                    chunk.reports[row].error = Some(MotionRowError::NonFiniteMotion);
                    batch.enabled[row] = false;
                }
            }
            apply_speed_limits(&routes[..n], &mut batch, &mut chunk, block, range.clone());
            #[cfg(feature = "motion-trace")]
            for row in range.clone() {
                if let Some(vehicle) = traced[row].filter(|_| batch.enabled[row]) {
                    let speed_m_s = batch.out_proposal_speed[row];
                    crate::kernel::motion_trace::record(vehicle, |tick| {
                        crate::kernel::motion_trace::TraceEvent::SpeedDrop {
                            tick,
                            vehicle,
                            path: crate::kernel::motion_trace::MotionPath::Columnar,
                            speed_m_s,
                        }
                    });
                }
            }
            numerical(
                &mut batch,
                &mut chunk,
                block,
                NumericPhase::Project,
                range.clone(),
                &mut held,
            );
            numerical(
                &mut batch,
                &mut chunk,
                block,
                NumericPhase::Quantize,
                range.clone(),
                &mut held,
            );
        } else {
            numerical(
                &mut batch,
                &mut chunk,
                block,
                NumericPhase::Fused,
                range.clone(),
                &mut held,
            );
        }
    }
    #[cfg(feature = "motion-trace")]
    for row in 0..n {
        if let (Some(vehicle), Some(commit)) = (traced[row], held[row]) {
            crate::kernel::motion_trace::record(vehicle, |tick| {
                crate::kernel::motion_trace::TraceEvent::Hold {
                    tick,
                    vehicle,
                    path: crate::kernel::motion_trace::MotionPath::Columnar,
                    commit,
                }
            });
        }
    }
    // 工作掩码驱动真实多跳行走；静态 occurrence/过门读取仅发生在仍行走的行。
    // 非跨边的 next.progress 已由数值内核写好，不再重放或回拷整个世界。
    for row in 0..n {
        let left = batch.edge_length[row].saturating_sub(source.progress_mm[offset + row]);
        batch.walk_active[row] = batch.enabled[row]
            && batch.valid[row]
            && batch.travel_mm[row] >= left
            && (batch.travel_mm[row] > 0 || chunk.carry[row] > 0);
        if batch.walk_active[row] {
            chunk.progress[row] = source.progress_mm[offset + row];
        }
    }
    while batch.walk_active[..n].iter().any(|&active| active) {
        for row in 0..n {
            if !batch.walk_active[row] {
                continue;
            }
            let gathered = (|| {
                let compiled = routes[row]?;
                let profile = profiles[row]?;
                let index = chunk.cursor[row] as usize;
                let edge = *compiled.edges.get(index)?;
                let length = *view
                    .read
                    .binding
                    .revision
                    .traffic()
                    .lane_lengths_millimetres()
                    .get(edge.index())?;
                let boundary = batch.travel_mm[row] >= length.saturating_sub(chunk.progress[row]);
                // F1：拍初到该门停止线的距离（困境区豁免的判定距离）。
                let gate_distance = index.checked_add(1).and_then(|to| {
                    match crate::kernel::tables::distance_to_occurrence_start(
                        &compiled.occurrence_segments,
                        &compiled.occurrence_offsets,
                        &compiled.segment_totals,
                        source.route_cursor[offset + row] as usize,
                        source.progress_mm[offset + row],
                        to,
                    )? {
                        laneflow_static_network::BoundedDistance::Finite(mm) => Some(mm),
                        laneflow_static_network::BoundedDistance::BeyondFinite => None,
                    }
                });
                batch.can_hop[row] = !boundary
                    || (view.read.hop_gate_permitted_with_dilemma(
                        compiled,
                        index,
                        profile,
                        source.speed_mm_s[offset + row],
                        gate_distance,
                    ) && batch.waiting_hop[row].is_none_or(|hop| hop as usize != index)
                        && batch.conflict_hop[row].is_none_or(|hop| hop as usize != index));
                batch.has_next[row] = index + 1 < compiled.edges.len();
                batch.walk_length[row] = length;
                Some(())
            })();
            if gathered.is_none() {
                batch.walk_active[row] = false;
                chunk.reports[row].error = Some(MotionRowError::NonFiniteMotion);
            }
        }
        let edge = laneflow_motion_kernel::EdgeInput {
            edge_length_mm: &batch.walk_length[..n],
            can_hop: &batch.can_hop[..n],
            has_next: &batch.has_next[..n],
            carry_um: chunk.carry,
        };
        let mut next = laneflow_motion_kernel::EdgeOutput {
            route_cursor: chunk.cursor,
            progress_mm: chunk.progress,
            remaining_mm: &mut batch.travel_mm[..n],
            active: &mut batch.walk_active[..n],
            valid: &mut batch.valid[..n],
        };
        let stats = kernel
            .advance(&edge, &mut next)
            .expect("physical route-walk columns have identical ranges");
        #[cfg(test)]
        note_columnar_work(12, stats.active_lanes);
        #[cfg(not(test))]
        let _ = stats;
    }
    for (row, route) in routes.iter().enumerate().take(n) {
        if !batch.enabled[row] || chunk.reports[row].error.is_some() {
            continue;
        }
        let completed = (|| {
            if !batch.valid[row] {
                return Err(MotionRowError::NonFiniteMotion);
            }
            let compiled = route.ok_or(MotionRowError::NonFiniteMotion)?;
            let cursor = chunk.cursor[row];
            let progress = chunk.progress[row];
            let traffic = view.read.binding.revision.traffic();
            // 游标未变时物理行缓存就是本游标的行（本拍准备时已按本车路线核对）。
            let cursor_row = cursor_rows
                .as_deref()
                .and_then(|rows| rows.get(row))
                .and_then(Option::as_ref)
                .filter(|cursor_row| {
                    cursor_row.cursor() == cursor && cursor == source.route_cursor[offset + row]
                });
            let hop = match cursor_row {
                Some(cursor_row) => cursor_row.hop(),
                None => crate::kernel::tables::route_hop(
                    compiled,
                    cursor as usize,
                    traffic.lane_lengths_millimetres(),
                    traffic.lane_speed_limits_millimetres_per_second(),
                )
                .ok_or(MotionRowError::NonFiniteMotion)?,
            };
            let limit = if cursor == source.route_cursor[offset + row] {
                batch.limit[row]
            } else {
                committed_speed_limit(
                    &compiled.edges,
                    traffic.lane_speed_limits_millimetres_per_second(),
                    source.route_cursor[offset + row] as usize,
                    cursor as usize,
                )
                .ok_or(MotionRowError::NonFiniteMotion)?
            };
            chunk.speed[row] = chunk.speed[row].min(limit);
            let remaining = remaining_to_route_end(
                hop.remaining_to_end
                    .ok_or(MotionRowError::NonFiniteMotion)?,
                progress,
            );
            let mut route_completed = matches!(remaining, BoundedDistance::Finite(0));
            if route_completed {
                chunk.speed[row] = 0;
                chunk.carry[row] = 0;
            }
            #[cfg(test)]
            note_motion_cache_use(false);
            chunk.reports[row].checkpoint = MotionCheckpoint::Arrival;
            // 普通行的数值已在 Next 列中；仅真实停车义务需要逻辑值做到达检查。
            let arrived = if batch.reserved_parking[row] {
                let state = view
                    .read
                    .committed
                    .vehicles
                    .active_at(start + row)
                    .expect("frozen active physical row");
                let mut next = state;
                next.route_edge_index = cursor;
                next.progress_mm = progress;
                next.speed_mm_s = chunk.speed[row];
                next.carry_um = chunk.carry[row];
                let parking_binding = view.read.committed.parking.binding(state.handle);
                let parked_arrival = match parking_binding {
                    Some(ParkingBinding::Reserved(value)) if route_completed => {
                        view.read.parking_arrived_for(next, value)
                    }
                    _ => false,
                };
                route_completed &= !parked_arrival;
                if route_completed {
                    next.status = VehicleStatus::Completed;
                }
                arrival(view, state, next)?
            } else {
                false
            };
            let previous = MotionPosition {
                route_edge_index: source.route_cursor[offset + row],
                progress_mm: source.progress_mm[offset + row],
                carry_um: source.carry_um[offset + row],
            };
            let next = MotionPosition {
                route_edge_index: cursor,
                progress_mm: progress,
                carry_um: chunk.carry[row],
            };
            let hints = chunk.reports[row].finalize_hints;
            chunk.reports[row].finalize_hints = match cursor_row {
                Some(cursor_row) => {
                    hints.with_cursor_row_motion(cursor_row, previous, next, route_completed)
                }
                None => hints.with_motion(
                    Some(compiled),
                    view.read
                        .binding
                        .revision
                        .traffic()
                        .lane_lengths_millimetres(),
                    previous,
                    next,
                    route_completed,
                ),
            };
            chunk.reports[row].finish(arrived, route_completed);
            Ok(())
        })();
        if let Err(error) = completed {
            chunk.reports[row].error = Some(error);
        }
    }
}

/// 取本物理行的（路线, 游标）缓存：键不符时从编译路线现算并写回。游标处没有运动
/// 输入行时清空并返回 `None`，调用方照常读编译路线。测试构建每次与现算结果比对。
fn cursor_row_for<'a>(
    view: MotionTaskView<'_>,
    slot: &'a mut Option<MotionCursorRow>,
    route: crate::RouteHandle,
    compiled: &CompiledRoute,
    position: MotionPosition,
) -> Option<&'a MotionCursorRow> {
    let traffic = view.read.binding.revision.traffic();
    let derive = || {
        MotionCursorRow::derive(
            route,
            compiled,
            position.route_edge_index,
            traffic.lane_lengths_millimetres(),
            traffic.lane_speed_limits_millimetres_per_second(),
        )
    };
    match slot {
        Some(cached) if cached.matches(route, position.route_edge_index) => {
            #[cfg(test)]
            assert_eq!(
                Some(*cached),
                derive(),
                "motion cursor row diverged from the compiled route"
            );
        }
        _ => *slot = derive(),
    }
    slot.as_ref()
}

/// 并行规范消费；规范顺序里有已离开存储的句柄时返回 `None`，交回串行消费。
/// 单独成函数且不内联，串行路径的代码生成不受影响。
#[inline(never)]
fn consume_parallel(
    resources: &crate::kernel::execution::ExecutionResources,
    read: crate::kernel::phase::StepReadView<'_>,
    arrivals: &mut ParkingArrivals,
    updates: &mut MotionUpdates,
) -> Option<Result<(), StepError>> {
    let mut specials = resources.sparse_indices()?;
    let specials_buffer = &mut *specials;
    let adopted = resources.install(|| {
        updates.adopt_parallel(
            resources,
            &read.derived.active_order,
            &read.committed.vehicles,
            specials_buffer,
        )
    });
    let first_bad = match adopted {
        Err(error) => return Some(Err(error)),
        Ok(crate::kernel::motion_updates::ParallelAdopt::Fallback) => return None,
        Ok(crate::kernel::motion_updates::ParallelAdopt::Adopted { first_bad }) => first_bad,
    };
    let mut consume = || -> Result<(), StepError> {
        for &rank in specials.iter() {
            let rank = rank as usize;
            let handle = read.derived.active_order[rank];
            let physical = read
                .committed
                .vehicles
                .active_row(handle)
                .ok_or(StepError::ConflictInvariantViolation)?;
            let report = updates.reports[physical];
            if report.arrived() {
                let Some(ParkingBinding::Reserved(reservation)) =
                    read.committed.parking.binding(handle)
                else {
                    return Err(StepError::ParkingInvariantViolation);
                };
                push_parking_arrival(
                    arrivals,
                    ParkingArrivalObservation {
                        vehicle: handle,
                        target: reservation.target(),
                    },
                    read.binding.world_id,
                    None,
                )?;
            }
            if report.completed() {
                updates.adopt_completed(rank, &read.committed.vehicles)?;
            }
        }
        match first_bad {
            Some((_, error)) => Err(error.into()),
            None => Ok(()),
        }
    };
    Some(consume())
}

/// 少于此 Active 数时串行消费；两遍分发的固定开销大于收益。
/// 测试构建取 1，让多线程 fixture 都走并行路径并与串行参考比对。
#[cfg(not(test))]
const ADOPT_PARALLEL_ROWS: usize = 4_096;
#[cfg(test)]
const ADOPT_PARALLEL_ROWS: usize = 1;

/// 仅本次列式 P5 成功后返回。P6 前的横移与控制冻结不增删或重排运动行。
pub(super) struct Coverage(usize);

impl Coverage {
    pub(super) fn validate(self, updates: &MotionUpdates) -> Result<(), StepError> {
        if self.0 != updates.len() {
            return Err(StepError::ConflictInvariantViolation);
        }
        Ok(())
    }
}

pub(super) fn prepare(
    workspace: &mut crate::kernel::state::TickWorkspace,
    read: crate::kernel::phase::StepReadView<'_>,
    execution: Option<&crate::kernel::execution::ExecutionResources>,
    delta_s: f32,
    arrivals: &mut ParkingArrivals,
    updates: &mut MotionUpdates,
) -> Result<Coverage, StepError> {
    let workload = read.derived.active_order.len();
    let extent = read.committed.vehicles.active_extent();
    // P4 也读取停车约束，等它完成后再破坏计划，确保测试走到 P5 的逐车错误转换。
    #[cfg(test)]
    if let Some(super::StepFailpoint::InvalidWaitingStop(rank)) = super::STEP_FAILPOINT.get() {
        super::STEP_FAILPOINT.set(None);
        let vehicle = read.derived.active_order[rank];
        let plan = workspace.waiting_plan_by_vehicle[vehicle.index() as usize].unwrap();
        workspace.waiting_plans[plan.get() as usize - 1].stop_hop = Some(u32::MAX);
    }
    updates.try_prepare_rows(extent, workload)?;
    workspace.next_state_by_vehicle.fill(0);
    for (rank, handle) in read.derived.active_order.iter().enumerate() {
        workspace.next_state_by_vehicle[handle.index() as usize] =
            u32::try_from(rank + 1).map_err(|_| StepError::ConflictInvariantViolation)?;
    }
    #[cfg(test)]
    let forced = motion_dispatch_forced();
    #[cfg(not(test))]
    let forced = false;
    let dispatched = execution.is_some_and(|resources| {
        matches!(
            resources,
            crate::kernel::execution::ExecutionResources::Pool(_)
        )
    }) && (workload >= MOTION_DISPATCH_MIN_ACTIVE || forced && workload > 0)
        && !motion_dispatch_fuse_forced();
    #[cfg(test)]
    let fallback = dispatched && motion_injection::slot_reserve_injected(read.binding.world_id);
    #[cfg(not(test))]
    let fallback = false;
    #[cfg(test)]
    count_motion_path(|counts| {
        if fallback {
            counts.slot_fallback += 1;
        } else if dispatched {
            counts.dispatched += 1;
        } else {
            counts.fused += 1;
        }
    });
    #[cfg(feature = "execution-evidence")]
    crate::kernel::execution_evidence::route(
        crate::kernel::execution_evidence::Phase::Motion,
        if fallback {
            crate::kernel::execution_evidence::Route::ScratchFallback
        } else if dispatched {
            crate::kernel::execution_evidence::Route::Dispatched
        } else {
            crate::kernel::execution_evidence::fused(
                matches!(
                    execution,
                    Some(crate::kernel::execution::ExecutionResources::Pool(_))
                ),
                workload,
            )
        },
    );
    let execution = (dispatched && !fallback).then_some(execution).flatten();
    let desired_chunk = extent
        .div_ceil(execution.map_or(1, |resources| {
            resources.dispatch_threads().saturating_mul(2)
        }))
        .max(1);
    // 存储块内保持连续；调度票据可覆盖多个块，尾部和孔洞仍由 work mask 排除。
    let rows = desired_chunk.next_power_of_two().min(BLOCK_ROWS);
    let works_per_ticket = workload
        .div_ceil(execution.map_or(1, |resources| {
            resources.dispatch_threads().saturating_mul(2)
        }))
        .div_ceil(rows)
        .clamp(1, crate::kernel::execution::MAX_WORKS_PER_TICKET);
    #[cfg(test)]
    let chunk_count = extent.div_ceil(rows);
    #[cfg(test)]
    let diagnostics = MOTION_DIAGNOSTICS.with(std::cell::Cell::get);
    #[cfg(test)]
    let records = diagnostics.then(|| {
        (0..chunk_count)
            .map(|_| MotionWorkChunkRecord::default())
            .collect::<Vec<_>>()
    });
    #[cfg(test)]
    let baseline = diagnostics.then(motion_tls_snapshot);
    #[cfg(test)]
    let participation = crate::kernel::motion_participation::current();
    let view = MotionTaskView {
        read,
        waiting_plans: &workspace.waiting_plans,
        waiting_plan_by_vehicle: &workspace.waiting_plan_by_vehicle,
        conflict_motion_by_vehicle: &workspace.conflict_motion_by_vehicle,
        conflict_grants: &workspace.conflict_grants,
        conflict_next_eligibility: &workspace.conflict_next_eligibility,
        conflict_staged: &workspace.conflict,
        motion_cache: &workspace.motion_cache,
        motion_previews: &workspace.motion_previews,
        motion_bases: &workspace.motion_bases,
    };
    let kernel = workspace.motion_kernel;
    let rank = &workspace.next_state_by_vehicle;
    // 物理行缓存跨拍保留；换了世界世代就整表作废。预留失败时本拍不用缓存。
    let identity = (read.binding.world_id, read.binding.world_generation);
    let cursor_rows = &mut workspace.motion_cursor_rows;
    if workspace.motion_cursor_identity != Some(identity) {
        cursor_rows.clear();
        workspace.motion_cursor_identity = Some(identity);
    }
    let cursor_rows = (cursor_rows.len() >= extent
        || cursor_rows.try_reserve(extent - cursor_rows.len()).is_ok())
    .then(|| {
        if cursor_rows.len() < extent {
            cursor_rows.resize(extent, None);
        }
        &mut cursor_rows[..extent]
    });
    // 切分前逐块复制拍初有效位。覆盖空块和物理尾部，顺手算出调度票据数和应接纳行数。
    let current = &read.committed.vehicles;
    if current.motion.len() != updates.motion.len() {
        return Err(StepError::ConflictInvariantViolation);
    }
    let mut live = 0;
    let mut total_works = 0;
    for (block, (source, target)) in current.motion.iter().zip(&mut updates.motion).enumerate() {
        target.valid = source.valid;
        let valid = source
            .valid
            .iter()
            .map(|bits| bits.count_ones() as usize)
            .sum::<usize>();
        if valid != 0 {
            live += valid;
            total_works += (extent - block * BLOCK_ROWS).min(BLOCK_ROWS).div_ceil(rows);
        }
    }
    let work = chunks(updates, &read.committed.vehicles, extent, rows, cursor_rows);
    let calculate = |_: crate::kernel::phase::StepReadView<'_>, start, chunk| {
        #[cfg(test)]
        if let Some(probe) = &participation
            && execution.is_some()
        {
            probe.enter(start);
        }
        #[cfg(test)]
        let before = diagnostics.then(motion_tls_snapshot);
        compute(view, rank, kernel, start, chunk, delta_s);
        #[cfg(test)]
        if let (Some(records), Some(before)) = (&records, before) {
            records[start / rows].store_deltas(before);
        }
    };
    if let Some(execution) = execution {
        let stats = execution.for_each_work(read, work, works_per_ticket, total_works, calculate);
        #[cfg(test)]
        {
            crate::kernel::execution::note_last_dispatch_stats(stats);
            LAST_MOTION_DISPATCH_STATS.with(|cell| cell.set(Some(stats)));
        }
        #[cfg(not(test))]
        let _ = stats;
    } else {
        for (start, chunk) in work {
            calculate(read, start, chunk);
        }
    }
    #[cfg(test)]
    {
        if let (Some(baseline), Some(records)) = (baseline, &records) {
            aggregate_motion_tls(baseline, records);
        }
        if let Some(rank) = MOTION_SLOT_GAP.with(std::cell::Cell::get)
            && let Some(handle) = read.derived.active_order.get(rank)
            && let Some(physical) = read.committed.vehicles.active_row(*handle)
        {
            updates.reports[physical].canonical_rank = 0;
        }
    }
    // 规范首错及每辆车的真实到达 reserve 交错保留，物理块和 ISA 都不改变消费顺序。
    // 多线程时并行归约：worker 写 order、校验回报并收集稀疏行，协调器只按 rank
    // 串行处理早于最小出错 rank 的到达与完成行，再返回首错。
    if let Some(resources) = execution
        .filter(|resources| resources.coordinator_parallel() && workload >= ADOPT_PARALLEL_ROWS)
        && let Some(done) = consume_parallel(resources, read, arrivals, updates)
    {
        return done.map(|()| Coverage(live));
    }
    for (canonical_rank, handle) in read.derived.active_order.iter().copied().enumerate() {
        let Some(physical) = crate::kernel::motion_updates::accepted_row(current, handle) else {
            if current.status(handle).is_none() {
                continue;
            }
            return Err(StepError::ConflictInvariantViolation);
        };
        let report = updates.reports[physical];
        report.validate(canonical_rank)?;
        if report.arrived() {
            let Some(ParkingBinding::Reserved(reservation)) =
                read.committed.parking.binding(handle)
            else {
                return Err(StepError::ParkingInvariantViolation);
            };
            push_parking_arrival(
                arrivals,
                ParkingArrivalObservation {
                    vehicle: handle,
                    target: reservation.target(),
                },
                read.binding.world_id,
                None,
            )?;
        }
        updates.adopt(
            handle,
            physical,
            report.completed(),
            report.finalize_hints,
            &read.committed.vehicles,
        )?;
    }
    Ok(Coverage(live))
}

#[cfg(test)]
mod tests {
    use super::*;
    use laneflow_motion_kernel::{Backend, Kernel};

    fn task_view<'a>(
        read: crate::kernel::phase::StepReadView<'a>,
        workspace: &'a crate::kernel::state::TickWorkspace,
    ) -> MotionTaskView<'a> {
        MotionTaskView {
            read,
            waiting_plans: &workspace.waiting_plans,
            waiting_plan_by_vehicle: &workspace.waiting_plan_by_vehicle,
            conflict_motion_by_vehicle: &workspace.conflict_motion_by_vehicle,
            conflict_staged: &workspace.conflict,
            conflict_grants: &workspace.conflict_grants,
            conflict_next_eligibility: &workspace.conflict_next_eligibility,
            motion_cache: &workspace.motion_cache,
            motion_previews: &workspace.motion_previews,
            motion_bases: &workspace.motion_bases,
        }
    }

    #[test]
    fn waiting_stop_matches_the_workspace_and_only_requires_a_route_for_a_stop() {
        use super::super::motion::WaitingStopError;
        use crate::kernel::waiting::tests::multi_gate_world;

        let mut world = multi_gate_world(1);
        world.state.rebuild_occupancy_index().unwrap();
        world.state.prepare_waiting_step(0.1).unwrap();
        let vehicle = world.state.workspace.waiting_plans[0].vehicle;
        let state = world.vehicle(vehicle).unwrap();
        let entry = world.state.workspace.waiting_plans[0].entry_hop;
        for hop in [None, Some(entry)] {
            world.state.workspace.waiting_plans[0].stop_hop = hop;
            let step = world.state.step_workspace();
            let view = task_view(step.read_view(), step.workspace);
            let compiled = view.read.compiled_route(state.route).unwrap();
            let result: Result<_, WaitingStopError> = view.waiting_stop_for(&state, Some(compiled));
            let stop = result.unwrap();
            assert_eq!(stop.map(|constraint| constraint.hop), hop);
            assert_eq!(stop, step.waiting_stop_for(&state).unwrap());
            if hop.is_none() {
                assert!(matches!(view.waiting_stop_for(&state, None), Ok(None)));
            } else {
                assert!(matches!(
                    view.waiting_stop_for(&state, None),
                    Err(WaitingStopError)
                ));
            }
        }
    }

    #[test]
    fn invalid_waiting_stop_fails_at_the_motion_checkpoint_and_allows_retry() {
        use super::super::{STEP_FAILPOINT, StepFailpoint};
        use crate::kernel::waiting::tests::multi_gate_world;

        let mut world = multi_gate_world(1);
        let before = world.capture_snapshot().unwrap();
        STEP_FAILPOINT.set(Some(StepFailpoint::InvalidWaitingStop(0)));
        let result = world.step(crate::TickInput::new(100));
        assert_eq!(result, Err(StepError::WaitingInvariantViolation));
        let report = world.state.workspace.motion_next.reports[0];
        assert_eq!(report.checkpoint, MotionCheckpoint::Waiting);
        assert_eq!(
            report.error,
            Some(MotionRowError::WaitingInvariantViolation)
        );
        assert_eq!(world.capture_snapshot().unwrap(), before);
        assert!(world.latest_transition_events().is_empty());
        assert!(world.latest_waiting_decisions().is_empty());
        assert!(world.latest_conflict_decisions().is_empty());
        let mut reference = multi_gate_world(1);
        for current in [&mut world, &mut reference] {
            current.step(crate::TickInput::new(100)).unwrap();
        }
        assert_eq!(
            world.capture_snapshot().unwrap(),
            reference.capture_snapshot().unwrap()
        );
        assert_eq!(
            world.latest_transition_events(),
            reference.latest_transition_events()
        );
        assert_eq!(
            world.latest_waiting_decisions(),
            reference.latest_waiting_decisions()
        );
        assert_eq!(
            world.latest_conflict_decisions(),
            reference.latest_conflict_decisions()
        );
    }

    #[test]
    #[ignore = "manual single-process work counters; global diagnostic session excludes parallel tests"]
    fn columnar_work_diagnostic_smoke() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(129);
        super::super::take_columnar_work();
        world.step(crate::TickInput::new(100)).unwrap();
        let work = super::super::take_columnar_work();
        super::super::COLUMNAR_WORK_ENABLED.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(work[0] > 0);
        assert!(work[14] >= 129);
        assert!(work[6] > 0 || work[3] > 0);
        eprintln!(
            "LF814_WORK {work:?}; batch_bytes={}; basis_bytes={}",
            std::mem::size_of::<Batch>(),
            std::mem::size_of::<MotionBasis>()
        );
    }

    #[test]
    fn cursor_rows_persist_across_ticks_and_reset_with_world_generation() {
        let mut world = crate::kernel::waiting::tests::multi_gate_world(129);
        world.step(crate::TickInput::new(100)).unwrap();
        let identity = Some((
            world.state.binding.world_id,
            world.state.binding.world_generation,
        ));
        assert_eq!(world.state.workspace.motion_cursor_identity, identity);
        let filled = world
            .state
            .workspace
            .motion_cursor_rows
            .iter()
            .flatten()
            .count();
        assert!(
            filled >= 100,
            "P2 fills one cursor row per active physical row"
        );
        // 键不变时下一拍沿用（测试构建逐行与编译路线现算比对）。
        world.step(crate::TickInput::new(100)).unwrap();
        // 缓存记的世界世代与当前不同时整表作废：把每行的游标行改坏，下一拍不得沿用。
        for row in world
            .state
            .workspace
            .motion_cursor_rows
            .iter_mut()
            .flatten()
        {
            row.hop.length_mm = Some(1);
            row.gate_stop = super::super::CursorDistance::Finite(u32::MAX);
        }
        world.state.workspace.motion_cursor_identity = Some((
            world.state.binding.world_id,
            crate::WorldGeneration::from_raw_for_test(
                world.state.binding.world_generation.get() + 1,
            ),
        ));
        world.step(crate::TickInput::new(100)).unwrap();
        assert_eq!(
            world.state.workspace.motion_cursor_identity,
            Some((
                world.state.binding.world_id,
                world.state.binding.world_generation,
            ))
        );
        assert!(
            world
                .state
                .workspace
                .motion_cursor_rows
                .iter()
                .flatten()
                .all(|row| row.hop.length_mm != Some(1))
        );
    }

    #[test]
    fn physical_columns_match_exact_vehicle_primitive_with_holes_storage_round_trips_and_cache_prefixes()
     {
        for count in [1, 7, 8, 9, 15, 16, 17, 127, 128, 129] {
            for (cache_prefix, basis_mode) in [0, 5, usize::MAX]
                .into_iter()
                .flat_map(|prefix| (0..4).map(move |mode| (prefix, mode)))
            {
                for backend in [Backend::Scalar, Backend::Avx2, Backend::Avx512] {
                    let Some(kernel) = Kernel::for_backend(backend) else {
                        continue;
                    };
                    let mut world = crate::kernel::waiting::tests::multi_gate_world(count);
                    let handles = world.live_vehicles().to_vec();
                    if count > 2 {
                        world.despawn_vehicle(handles[1]).unwrap();
                        // 两车经非 Active 往返后回到各自槽位号所在的行，逻辑身份/快照值不变。
                        let a = world.vehicle(handles[0]).unwrap();
                        let b = world.vehicle(*handles.last().unwrap()).unwrap();
                        for state in [a, b] {
                            let mut inactive = state;
                            inactive.status = VehicleStatus::Parked;
                            world
                                .state
                                .committed
                                .vehicles
                                .slot_mut(state.handle.index() as usize)
                                .state = Some(inactive);
                        }
                        for state in [a, b] {
                            world
                                .state
                                .committed
                                .vehicles
                                .slot_mut(state.handle.index() as usize)
                                .state = Some(state);
                        }
                        for state in [a, b] {
                            assert_eq!(
                                world.state.committed.vehicles.active_row(state.handle),
                                Some(state.handle.index() as usize)
                            );
                        }
                    }
                    let complex_vehicle = (count >= 16).then(|| handles[count / 2]);
                    if let Some(handle) = complex_vehicle {
                        let state = world.vehicle(handle).unwrap();
                        let traffic = world.traffic();
                        let lengths = traffic.lane_lengths_millimetres().to_vec();
                        let speeds = traffic.lane_speed_limits_millimetres_per_second().to_vec();
                        let route = world.state.committed.routes[state.route.index() as usize]
                            .compiled
                            .as_mut()
                            .unwrap();
                        // 在既有几何上只增加一行近处下降约束，隔离混合子批的范围与偏移。
                        route
                            .speed_limit_drop
                            .push(crate::kernel::tables::SpeedLimitDrop {
                                from_route_edge_index: 0,
                                to_edge: route.edges[1],
                                target_mm_s: 4_000,
                            });
                        route.refresh_hops(&lengths, &speeds).unwrap();
                        // 测试内变更已注册路线后，游标行缓存按（路线, 游标）键
                        // 命中旧「无下降」结论；作废后 _at 回退完整计算。
                        world.state.workspace.motion_cursor_rows.fill(None);
                    }
                    world.state.rebuild_occupancy_index().unwrap();
                    world.state.prepare_waiting_step(0.1).unwrap();
                    world.state.prepare_conflict_step(0.1, 1, None).unwrap();
                    world.state.workspace.motion_cache.truncate(cache_prefix);
                    if let Some(handle) = complex_vehicle {
                        for entry in &mut world.state.workspace.motion_cache {
                            if entry.vehicle == handle {
                                entry.preview_index = None;
                                let basis = world
                                    .state
                                    .workspace
                                    .motion_bases
                                    .get(
                                        entry.basis_index.expect("fixture basis").get() as usize
                                            - 1,
                                    )
                                    .unwrap();
                                let state = world.state.committed.vehicles.state(handle).unwrap();
                                assert!(basis.matches(&state, 0.1, None));
                            }
                        }
                    }
                    match basis_mode {
                        0 => {}
                        1 => {
                            // 同槽旧 generation 即使带有可用索引也不得消费。
                            for basis in &mut world.state.workspace.motion_bases {
                                basis.vehicle = crate::VehicleHandle::new(
                                    basis.vehicle.index(),
                                    basis.vehicle.generation() + 1,
                                );
                                basis.inputs.proposal = Some((f32::NAN, f32::NAN));
                            }
                        }
                        2 => {
                            for entry in &mut world.state.workspace.motion_cache {
                                if entry.basis_index.is_some() {
                                    entry.basis_index = std::num::NonZeroU32::new(u32::MAX);
                                }
                            }
                        }
                        3 => world.state.workspace.motion_bases.clear(),
                        _ => unreachable!(),
                    }
                    world.state.workspace.motion_kernel = kernel;
                    let before: Vec<_> = world
                        .live_vehicles()
                        .iter()
                        .map(|handle| world.vehicle(*handle))
                        .collect();
                    let read = crate::kernel::phase::StepReadView {
                        handoff_grants: None,
                        binding: &world.state.binding,
                        committed: &world.state.committed,
                        derived: &world.state.derived,
                        contender_frontier: None,
                        new_vehicle: None,
                    };
                    let view = task_view(read, &world.state.workspace);
                    if let Some(handle) = complex_vehicle {
                        let state = read.vehicle_state(handle).unwrap();
                        let compiled = read.compiled_route(state.route).unwrap();
                        let profile = read.binding.profiles.get(state.profile).unwrap();
                        let inputs = read
                            .prepare_motion_inputs(
                                &state,
                                compiled,
                                profile,
                                0.1,
                                MotionQuery::default(),
                            )
                            .unwrap();
                        assert!(speed_drop_may_constrain(
                            compiled,
                            &inputs,
                            state.route_edge_index as usize,
                            state.progress_mm,
                            0.1
                        ));
                    }
                    if complex_vehicle.is_some() && cache_prefix == usize::MAX {
                        let mut computed_rows = 0;
                        for (rank, handle) in read.derived.active_order.iter().copied().enumerate()
                        {
                            let state = read.vehicle_state(handle).unwrap();
                            let compiled = read.compiled_route(state.route).unwrap();
                            let profile = read.binding.profiles.get(state.profile);
                            let waiting = view.waiting_stop_for(&state, Some(compiled)).unwrap();
                            let conflict = view
                                .conflict_stop_for(&state, 0.1, compiled, profile)
                                .unwrap();
                            if view.motion_cache[rank]
                                .preview(view.motion_previews)
                                .and_then(|preview| preview.reuse(waiting, conflict))
                                .is_none()
                            {
                                computed_rows += 1;
                            }
                        }
                        assert_eq!(computed_rows, 1, "one Compute row among fully reused rows");
                    }
                    let reference = MotionTaskView {
                        motion_cache: &[],
                        ..view
                    };
                    let expected: Vec<_> = read
                        .derived
                        .active_order
                        .iter()
                        .copied()
                        .enumerate()
                        .map(|(rank, handle)| {
                            let state = read.vehicle_state(handle).unwrap();
                            let outcome =
                                reference.vehicle_motion_outcome(&state, rank, 0.1).unwrap();
                            (handle.index() as usize, outcome.next, outcome.arrival)
                        })
                        .collect();
                    if let Some(handle) = complex_vehicle {
                        let (_, state, _) = expected
                            .iter()
                            .find(|(_, state, _)| state.handle == handle)
                            .unwrap();
                        assert!(read.committed.parking.binding(handle).is_none());
                        assert_eq!(
                            (state.route_edge_index, state.progress_mm, state.speed_mm_s),
                            // 紧急档也不可行，归约只把终速收到紧急下界。上面的下降约束没有
                            // 改变静态路网的边限速，因此越过边界后不再收紧。
                            (1, 976, 9_550),
                            "speed-limit projection"
                        );
                    }
                    let mut next =
                        MotionUpdates::with_capacity(world.state.committed.vehicles.capacity());
                    let mut arrivals = super::ParkingArrivals::Empty;
                    prepare(
                        &mut world.state.workspace,
                        read,
                        None,
                        0.1,
                        &mut arrivals,
                        &mut next,
                    )
                    .unwrap();
                    assert_eq!(
                        next.iter(&world.state.committed.vehicles)
                            .collect::<Vec<_>>(),
                        expected
                            .iter()
                            .map(|&(slot, state, _)| (slot, state))
                            .collect::<Vec<_>>(),
                        "backend={backend:?}, count={count}, cache_prefix={cache_prefix}"
                    );
                    assert_eq!(
                        world
                            .live_vehicles()
                            .iter()
                            .map(|handle| world.vehicle(*handle))
                            .collect::<Vec<_>>(),
                        before,
                        "P5 must not publish partially computed columns"
                    );
                    assert_eq!(
                        arrivals.as_slice(),
                        expected
                            .iter()
                            .filter_map(|&(_, _, arrival)| arrival)
                            .collect::<Vec<_>>()
                    );
                    next.validate(&world.state.committed.vehicles).unwrap();
                }
            }
        }
    }
}
