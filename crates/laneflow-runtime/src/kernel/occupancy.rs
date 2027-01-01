use laneflow_static_contract::{LaneEdgeOrdinal, MAX_VEHICLE_LENGTH_MM, MIN_LANE_EDGE_LENGTH_MM};
use laneflow_static_network::SharedNetworkRevision;

use crate::kernel::diverging::{
    BranchIndex, BranchRecord, for_each_record as for_each_branch_record,
};
use crate::kernel::tables::{
    CompiledRoute, RouteSlot, compiled_route_for_handle, for_each_admission_interval,
};
use crate::{
    ObservationStateSequence, StepError, VehicleHandle, VehicleState, VehicleStatus,
    WorldGeneration,
};

#[cfg(test)]
use crate::TrafficWorld;
#[cfg(test)]
use std::cell::Cell;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
thread_local! {
    static OCCUPANCY_REBUILD_EVENTS: Cell<u64> = const { Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_occupancy_rebuild_events() {
    OCCUPANCY_REBUILD_EVENTS.set(0);
}

#[cfg(test)]
pub(crate) fn occupancy_rebuild_events() -> u64 {
    OCCUPANCY_REBUILD_EVENTS.with(Cell::get)
}

#[cfg(test)]
thread_local! {
    static MANEUVER_UPSTREAM_EDGE_VISITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    /// 并行重建注入：`Some(false)` 返回分配失败，`Some(true)` panic。
    static PARALLEL_OCCUPANCY_FAULT: Cell<Option<bool>> = const { Cell::new(None) };
    static PARALLEL_OCCUPANCY_REBUILDS: Cell<u64> = const { Cell::new(0) };
    static SKIP_BUCKET_GROUP: Cell<Option<usize>> = const {Cell::new(None)};
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(
    carry_test_hooks: OCCUPANCY_REBUILD_EVENTS,
    MANEUVER_UPSTREAM_EDGE_VISITS,
    PARALLEL_OCCUPANCY_FAULT,
    PARALLEL_OCCUPANCY_REBUILDS,
);

#[cfg(test)]
pub(crate) fn set_parallel_occupancy_fault(fault: Option<bool>) {
    PARALLEL_OCCUPANCY_FAULT.set(fault);
}

#[cfg(test)]
pub(crate) fn take_parallel_occupancy_rebuilds() -> u64 {
    PARALLEL_OCCUPANCY_REBUILDS.replace(0)
}

/// 命令走到占用索引重建点时怎么做（`traffic-runtime-vehicle-placement.md` 第 8 节）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum CommandOccupancy {
    /// 在命令里按现行规则串行重建。
    #[default]
    Rebuild,
    /// 来源过期时让出，由活动世界借执行资源并行重建后重新执行命令。
    Yield,
    /// 本次命令已经让出。
    Yielded,
}

#[cfg(test)]
pub(crate) fn reset_maneuver_upstream_edge_visits() {
    MANEUVER_UPSTREAM_EDGE_VISITS.with(|visits| visits.set(0));
}

#[cfg(test)]
pub(crate) fn maneuver_upstream_edge_visits() -> u64 {
    MANEUVER_UPSTREAM_EDGE_VISITS.with(core::cell::Cell::get)
}

/// 占用桶键：物理边序号。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct OccupancyBucketOrdinal(u32);

impl OccupancyBucketOrdinal {
    const fn from_edge(edge: LaneEdgeOrdinal) -> Self {
        Self(edge.raw())
    }

    fn index(self) -> usize {
        usize::try_from(self.0).expect("occupancy bucket fits usize")
    }
}

/// 一条物理边上的占用片段，含已进入该边的零进度前杠；不是资源声明。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OccupancyRecord {
    vehicle: VehicleHandle,
    bucket: OccupancyBucketOrdinal,
    lo_mm: u32,
    hi_mm: u32,
    update_sequence: u32,
    /// 拍初已提交速度；只供跟车 IDM 的接近速度项读取前车速度。
    speed_mm_s: u32,
}

impl OccupancyRecord {
    const PLACEHOLDER: Self = Self {
        vehicle: VehicleHandle::new(0, 0),
        bucket: OccupancyBucketOrdinal(0),
        lo_mm: 0,
        hi_mm: 0,
        update_sequence: 0,
        speed_mm_s: 0,
    };
}

/// 一辆车在合法最短边上最多覆盖的占用记录数。
///
/// 车身长度 `L`、边长 `E`、前杠不在格点时两端各有残段，最多触达 `L/E + 1` 条边。
/// 当前上界 `L=128_000`、`E=100`；零进度车身最多 1_280 条，加入入口点仍在此上界内。
const fn max_records_per_vehicle() -> usize {
    (MAX_VEHICLE_LENGTH_MM / MIN_LANE_EDGE_LENGTH_MM) as usize + 1
}

/// 后缀表用 `u32` 下标，并保留 `u32::MAX` 作空哨兵，因此占用记录数不得超过该值。
const SUFFIX_INDEX_LIMIT: usize = u32::MAX as usize;

pub(crate) fn occupancy_record_limit(vehicle_capacity: u32) -> usize {
    usize::try_from(vehicle_capacity)
        .unwrap_or(0)
        .saturating_mul(max_records_per_vehicle())
        .min(SUFFIX_INDEX_LIMIT)
}

const SUFFIX_NONE: u32 = u32::MAX;

/// 跟车查询的两个毫米窗：行走用 `front_query_mm`，接纳用 `bumper_gap_mm`。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LeaderQueryHorizon {
    /// §10.1 `bumper_gap_horizon`：后杠间隙大于此窗则本拍不接纳。
    pub bumper_gap_mm: u32,
    /// §10.1 `front_query_horizon`：后续出现记录入口大于此窗则早停。
    pub front_query_mm: u32,
}

impl LeaderQueryHorizon {
    #[cfg(test)]
    pub(crate) const UNBOUNDED: Self = Self {
        bumper_gap_mm: u32::MAX,
        front_query_mm: u32::MAX,
    };

    pub(crate) const fn new(bumper_gap_mm: u32, front_query_mm: u32) -> Self {
        Self {
            bumper_gap_mm,
            front_query_mm,
        }
    }
}

fn try_reserve_len<T>(vec: &mut Vec<T>, needed: usize) -> Result<(), StepError> {
    vec.try_reserve(needed.saturating_sub(vec.len()))
        .map_err(|_| StepError::OccupancyAllocFailed)?;
    if vec.capacity() < needed {
        return Err(StepError::OccupancyAllocFailed);
    }
    Ok(())
}

fn occupancy_lo_key(record: &OccupancyRecord) -> (u32, u32, u32, u32) {
    (
        record.lo_mm,
        record.hi_mm,
        record.update_sequence,
        record.vehicle.index(),
    )
}

fn record_slot(index: usize) -> u32 {
    debug_assert!(
        index < SUFFIX_INDEX_LIMIT,
        "occupancy record index must stay below SUFFIX_NONE"
    );
    u32::try_from(index).expect("occupancy record index fits u32 below SUFFIX_NONE")
}

fn suffix_slot(slot: u32) -> Option<usize> {
    (slot != SUFFIX_NONE).then(|| usize::try_from(slot).expect("suffix slot fits usize"))
}

fn merge_suffix_pair(
    records: &[OccupancyRecord],
    current: usize,
    later_min: usize,
    later_second: Option<usize>,
) -> (usize, Option<usize>) {
    let current_rec = &records[current];
    let later_rec = &records[later_min];
    if occupancy_lo_key(current_rec) <= occupancy_lo_key(later_rec) {
        let second = if current_rec.vehicle != later_rec.vehicle {
            Some(later_min)
        } else {
            later_second
        };
        (current, second)
    } else {
        let second = match later_second {
            Some(idx)
                if occupancy_lo_key(&records[idx]) <= occupancy_lo_key(current_rec)
                    && records[idx].vehicle != later_rec.vehicle =>
            {
                Some(idx)
            }
            _ if current_rec.vehicle != later_rec.vehicle => Some(current),
            other => other.filter(|idx| records[*idx].vehicle != later_rec.vehicle),
        };
        (later_min, second)
    }
}

/// 一条边在连续列中的区间。后缀下标是桶内下标，区间整体搬动不改写它们。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct BucketSpan {
    start: u32,
    len: u32,
}

impl BucketSpan {
    fn range(self) -> std::ops::Range<usize> {
        let start = self.start as usize;
        start..start + self.len as usize
    }
}

/// 后缀链接：`min_lo` 是本桶 `[i, len)` 中 `lo_mm` 最小记录的桶内下标；`second_lo` 是同后缀中
/// 车辆不同于最小值的次小 `lo_mm`，供 O(1) 排除 self。两者总是一起读，放在同一列。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SuffixLinks {
    min_lo: u32,
    second_lo: u32,
}

impl SuffixLinks {
    const EMPTY: Self = Self {
        min_lo: 0,
        second_lo: SUFFIX_NONE,
    };
}

/// 全部边的占用记录按边序存放在两条连续列里（CSR）。重建时按边序紧密铺放；
/// 生成插入只把被插入的边搬到列尾，旧区间留空到下一次重建。
#[derive(Debug, Default)]
struct BucketStore {
    spans: Vec<BucketSpan>,
    records: Vec<OccupancyRecord>,
    suffix: Vec<SuffixLinks>,
}

impl BucketStore {
    fn len(&self) -> usize {
        self.spans.len()
    }

    fn get(&self, index: usize) -> Option<OccupancyBucket<'_>> {
        let range = self.spans.get(index)?.range();
        Some(OccupancyBucket {
            records: &self.records[range.clone()],
            suffix: &self.suffix[range],
        })
    }

    fn get_mut(&mut self, index: usize) -> Option<OccupancyBucketMut<'_>> {
        let range = self.spans.get(index)?.range();
        Some(OccupancyBucketMut {
            records: &mut self.records[range.clone()],
            suffix: &mut self.suffix[range],
        })
    }

    fn iter(&self) -> impl Iterator<Item = OccupancyBucket<'_>> + '_ {
        (0..self.spans.len()).filter_map(|index| self.get(index))
    }

    /// 边数变化时调整区间表；新边为空区间。
    fn try_resize(&mut self, bucket_count: usize) -> Result<(), StepError> {
        if self.spans.len() < bucket_count {
            try_reserve_len(&mut self.spans, bucket_count)?;
        }
        self.spans.resize(bucket_count, BucketSpan::default());
        Ok(())
    }

    /// 两列取 `total` 长度。重建会按区间写满每个位置，旧内容不必清掉；
    /// 只有新增长的部分写占位。容量不缩小。
    fn try_size(&mut self, total: usize) -> Result<(), StepError> {
        try_reserve_len(&mut self.records, total)?;
        try_reserve_len(&mut self.suffix, total)?;
        self.records.truncate(total);
        self.records.resize(total, OccupancyRecord::PLACEHOLDER);
        self.suffix.truncate(total);
        self.suffix.resize(total, SuffixLinks::EMPTY);
        Ok(())
    }

    /// 按每条边的条数紧密铺放区间。
    fn try_layout(&mut self, counts: &[usize]) -> Result<usize, StepError> {
        let total: usize = counts.iter().sum();
        self.try_size(total)?;
        let mut start = 0usize;
        for (span, &count) in self.spans.iter_mut().zip(counts) {
            *span = BucketSpan {
                start: record_slot(start),
                len: record_slot(count),
            };
            start += count;
        }
        Ok(total)
    }

    /// 紧密铺放后，连续一段边 `[first, first + len)` 的可变视图。
    fn group_mut(&mut self, first: usize, len: usize) -> BucketGroupMut<'_> {
        let spans = &self.spans[first..first + len];
        let lo = spans.first().map_or(0, |span| span.start as usize);
        let hi = spans.last().map_or(lo, |span| span.range().end);
        BucketGroupMut {
            spans,
            base: lo,
            records: &mut self.records[lo..hi],
            suffix: &mut self.suffix[lo..hi],
        }
    }
}

/// 一条边的只读视图。
#[derive(Clone, Copy, Debug)]
struct OccupancyBucket<'a> {
    records: &'a [OccupancyRecord],
    suffix: &'a [SuffixLinks],
}

/// 一条边的可变视图。
struct OccupancyBucketMut<'a> {
    records: &'a mut [OccupancyRecord],
    suffix: &'a mut [SuffixLinks],
}

impl OccupancyBucketMut<'_> {
    fn sort(&mut self) {
        self.records.sort_unstable_by_key(|record| {
            (
                record.hi_mm,
                record.lo_mm,
                record.update_sequence,
                record.vehicle.index(),
            )
        });
        self.fill_suffix();
    }

    fn fill_suffix(&mut self) {
        let end = self.records.len();
        if end == 0 {
            return;
        }
        let last = end - 1;
        self.suffix[last] = SuffixLinks {
            min_lo: record_slot(last),
            second_lo: SUFFIX_NONE,
        };
        for index in (0..last).rev() {
            let later = self.suffix[index + 1];
            let later_min = usize::try_from(later.min_lo).expect("suffix min index fits usize");
            let later_second = suffix_slot(later.second_lo);
            let (best, second) = merge_suffix_pair(self.records, index, later_min, later_second);
            self.suffix[index] = SuffixLinks {
                min_lo: record_slot(best),
                second_lo: second.map_or(SUFFIX_NONE, record_slot),
            };
        }
    }
}

/// 紧密铺放后连续一段边的可变视图；区间相对 `base` 偏移。
struct BucketGroupMut<'a> {
    spans: &'a [BucketSpan],
    base: usize,
    records: &'a mut [OccupancyRecord],
    suffix: &'a mut [SuffixLinks],
}

impl BucketGroupMut<'_> {
    fn local(&self, index: usize) -> std::ops::Range<usize> {
        let range = self.spans[index].range();
        range.start - self.base..range.end - self.base
    }

    fn bucket(&self, index: usize) -> OccupancyBucket<'_> {
        let range = self.local(index);
        OccupancyBucket {
            records: &self.records[range.clone()],
            suffix: &self.suffix[range],
        }
    }

    fn bucket_mut(&mut self, index: usize) -> OccupancyBucketMut<'_> {
        let range = self.local(index);
        OccupancyBucketMut {
            records: &mut self.records[range.clone()],
            suffix: &mut self.suffix[range],
        }
    }

    fn sort_all(&mut self) {
        for index in 0..self.spans.len() {
            self.bucket_mut(index).sort();
        }
    }

    /// 按区间切成前后两段，供并行分组。
    fn split_at(self, len: usize) -> (Self, Self) {
        let (left_spans, right_spans) = self.spans.split_at(len);
        let cut = right_spans
            .first()
            .map_or(self.records.len(), |span| span.start as usize - self.base);
        let (lr, rr) = self.records.split_at_mut(cut);
        let (ls, rs) = self.suffix.split_at_mut(cut);
        (
            Self {
                spans: left_spans,
                base: self.base,
                records: lr,
                suffix: ls,
            },
            Self {
                spans: right_spans,
                base: self.base + cut,
                records: rr,
                suffix: rs,
            },
        )
    }
}

/// 一辆车在当前边上的前车结果，按车辆槽位存放，重建排序后倒扫各桶一次写入。
///
/// 只是逐车二分加后缀最小的加速：查询核对代次、句柄世代、所在边与前杠全部一致才使用，
/// 否则回到逐车查询。各桶可能并行写，字段用 Relaxed 原子；读发生在重建 join 之后。
#[derive(Debug, Default)]
struct AheadEntry {
    /// 高 32 位为建表代次，低 32 位为车辆世代。
    key: std::sync::atomic::AtomicU64,
    /// 高 32 位为所在边序号，低 32 位为前杠毫米。
    place: std::sync::atomic::AtomicU64,
    /// 第 32 位置位表示前方有记录，低 32 位为其后杠毫米。
    ahead: std::sync::atomic::AtomicU64,
}

const AHEAD_PRESENT: u64 = 1 << 32;
/// 批量前车表在后杠与存在位之上存前车速度（`u32` mm/s 只用低 31 位以内：
/// 产品上界 100 m/s）。
const AHEAD_SPEED_SHIFT: u32 = 33;

const fn ahead_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// 一条边上排除任意一辆车后的最前记录（后杠、车辆），与 `min_lo_from(桶, 0, 排除)`
/// 相同：最小后杠记录与车辆不同的次小后杠记录。随前车表在重建后整表写入。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct EdgeFront {
    min: Option<(u32, VehicleHandle, u32)>,
    second: Option<(u32, VehicleHandle, u32)>,
}

impl EdgeFront {
    fn of(bucket: &OccupancyBucket) -> Self {
        let records = &bucket.records;
        let at = |index: usize| {
            records
                .get(index)
                .map(|record| (record.lo_mm, record.vehicle, record.speed_mm_s))
        };
        if records.is_empty() {
            return Self::default();
        }
        Self {
            min: bucket
                .suffix
                .first()
                .and_then(|links| usize::try_from(links.min_lo).ok())
                .filter(|&index| index < records.len())
                .and_then(at),
            second: bucket
                .suffix
                .first()
                .and_then(|links| suffix_slot(links.second_lo))
                .and_then(at),
        }
    }

    fn excluding(self, skip: VehicleHandle) -> Option<(u32, VehicleHandle, u32)> {
        match self.min {
            Some(min) if min.1 != skip => Some(min),
            Some(_) => self.second,
            None => None,
        }
    }
}

/// 一次建表的只读参数；`table` 已按槽位铺好。
#[derive(Clone, Copy)]
struct AheadFill<'a> {
    lengths: &'a [u32],
    epoch: u32,
    table: &'a [AheadEntry],
}

#[derive(Debug)]
pub(crate) struct OccupancyIndex {
    /// 仅在当前世界重建成功后记录来源；事务纯构造的索引尚未绑定活动世代。
    source: Option<(WorldGeneration, ObservationStateSequence)>,
    buckets: BucketStore,
    /// 全部车道的记录条数。生成时直接改它，不把每条车道再加一遍。
    record_len: usize,
    /// 按车辆槽位存放的当前边前车；只在重建成功后整表写入。
    ahead: Vec<AheadEntry>,
    /// 表内有效条目的代次；0 表示不可用（重建中、增量插入后或从未建表）。
    ahead_epoch: u32,
    /// 上一次建表用的代次；回绕到 0 时整表清零。
    ahead_last: u32,
    /// 按边存放的最前记录，与前车表同时写入；`ahead_epoch` 为 0 时不可用。
    fronts: Vec<EdgeFront>,
    /// 已经驶过分流点、还没有全部让开的车辆，按共用边列出（#1790）。
    pub(super) branches: BranchIndex,
    #[cfg(test)]
    inspections: AtomicU64,
    #[cfg(test)]
    occurrence_walks: AtomicU64,
}

/// 每次重建的桶计数/写游标；成功查询不借用它。
///
/// 机动 transition 的反向表按静态路网只建一次，供新生成找上游后车。
#[derive(Debug)]
pub(crate) struct OccupancyScratch {
    positions: Vec<usize>,
    maneuver_upstream_offsets: Vec<u32>,
    maneuver_upstream_sources: Vec<u32>,
    /// 上游最短距离的代次。同一条边用下标读取，不在松弛时线性查找。
    upstream_generation: u32,
    upstream_seen: Vec<u32>,
    upstream_distance: Vec<u32>,
    /// 已提交横移的占用，按车辆槽位排列；每次重建覆盖。
    handoffs: Vec<HandoffOccupancy>,
}

/// 一段连续 live 序号的占用记录与该段首错；段间按序号先后合并。
/// 由执行池持有（只在多线程分发时存在），跨拍保留容量。
#[derive(Debug, Default)]
pub(crate) struct OccupancyPart {
    records: Vec<OccupancyRecord>,
    /// 本段记录按桶组分组（组内保持 live 序）后的副本，供各组并行放入自己的桶。
    grouped: Vec<OccupancyRecord>,
    /// `grouped` 中每组的结束下标；第 g 组从第 g−1 组的结束处开始。
    group_ends: Vec<u32>,
    branches: Vec<BranchRecord>,
    error: Option<StepError>,
}

#[cfg(feature = "execution-evidence")]
impl OccupancyPart {
    pub(crate) fn retained_bytes(&self) -> u64 {
        use crate::kernel::state::vec_bytes;
        vec_bytes(&self.records)
            + vec_bytes(&self.grouped)
            + vec_bytes(&self.group_ends)
            + vec_bytes(&self.branches)
    }
}

#[cfg(any(test, feature = "execution-evidence"))]
impl OccupancyScratch {
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            positions,
            maneuver_upstream_offsets,
            maneuver_upstream_sources,
            upstream_generation: _,
            upstream_seen,
            upstream_distance,
            handoffs,
        } = self;
        crate::kernel::state::vec_bytes(handoffs)
            + crate::kernel::state::vec_bytes(positions)
            + crate::kernel::state::vec_bytes(maneuver_upstream_offsets)
            + crate::kernel::state::vec_bytes(maneuver_upstream_sources)
            + crate::kernel::state::vec_bytes(upstream_seen)
            + crate::kernel::state::vec_bytes(upstream_distance)
    }
}

impl OccupancyScratch {
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.positions.capacity()
    }

    fn record_total(&self, bucket_count: usize) -> usize {
        self.positions.iter().take(bucket_count).copied().sum()
    }

    /// 开始一次上游搜索。边数不变时复用距离表，只推进代次。
    pub(crate) fn begin_upstream_search(&mut self, edge_count: usize) -> Result<u32, ()> {
        if self.upstream_seen.len() < edge_count {
            self.upstream_seen
                .try_reserve(edge_count - self.upstream_seen.len())
                .map_err(|_| ())?;
            self.upstream_distance
                .try_reserve(edge_count - self.upstream_distance.len())
                .map_err(|_| ())?;
            self.upstream_seen.resize(edge_count, 0);
            self.upstream_distance.resize(edge_count, 0);
        }
        self.upstream_generation = self.upstream_generation.wrapping_add(1);
        if self.upstream_generation == 0 {
            self.upstream_seen.fill(0);
            self.upstream_generation = 1;
        }
        Ok(self.upstream_generation)
    }

    /// 借出这一代的距离表。调用方搜索时改表，结束时必须 [`Self::restore_upstream_tables`]。
    pub(crate) fn take_upstream_tables(&mut self) -> (Vec<u32>, Vec<u32>) {
        (
            std::mem::take(&mut self.upstream_seen),
            std::mem::take(&mut self.upstream_distance),
        )
    }

    /// 把 [`Self::take_upstream_tables`] 借出的表放回。下一次搜索继续复用容量。
    pub(crate) fn restore_upstream_tables(&mut self, seen: Vec<u32>, distance: Vec<u32>) {
        self.upstream_seen = seen;
        self.upstream_distance = distance;
    }

    /// 按目标边列出通过机动 transition 进入该边的前驱。静态路网不变就复用。
    pub(crate) fn ensure_maneuver_upstream(
        &mut self,
        traffic: &laneflow_static_network::SharedTrafficNetwork,
    ) -> Result<(), StepError> {
        let edge_count = usize::try_from(traffic.lane_edge_count()).unwrap_or(0);
        if self.maneuver_upstream_offsets.len() == edge_count.saturating_add(1)
            && !self.maneuver_upstream_offsets.is_empty()
        {
            return Ok(());
        }
        let mut counts = Vec::new();
        counts
            .try_reserve(edge_count)
            .map_err(|_| StepError::OccupancyAllocFailed)?;
        counts.resize(edge_count, 0u32);
        for raw in 0..edge_count {
            #[cfg(test)]
            MANEUVER_UPSTREAM_EDGE_VISITS.with(|visits| visits.set(visits.get() + 1));
            let from = laneflow_static_contract::LaneEdgeOrdinal::from_raw(
                u32::try_from(raw).map_err(|_| StepError::OccupancyIntervalIncomplete)?,
            );
            let Some(candidates) = traffic.maneuvers().transition_candidates(from) else {
                continue;
            };
            for candidate in candidates {
                let to = candidate.successor().index();
                if let Some(count) = counts.get_mut(to) {
                    *count = count.saturating_add(1);
                }
            }
        }
        let mut offsets = Vec::new();
        offsets
            .try_reserve(edge_count.saturating_add(1))
            .map_err(|_| StepError::OccupancyAllocFailed)?;
        offsets.resize(edge_count.saturating_add(1), 0u32);
        for index in 0..edge_count {
            offsets[index + 1] = offsets[index].saturating_add(counts[index]);
        }
        let total = usize::try_from(*offsets.last().unwrap_or(&0)).unwrap_or(0);
        let mut sources = Vec::new();
        sources
            .try_reserve(total)
            .map_err(|_| StepError::OccupancyAllocFailed)?;
        sources.resize(total, 0u32);
        let mut cursor = Vec::new();
        cursor
            .try_reserve(offsets.len())
            .map_err(|_| StepError::OccupancyAllocFailed)?;
        cursor.extend_from_slice(&offsets);
        for raw in 0..edge_count {
            let from = u32::try_from(raw).map_err(|_| StepError::OccupancyIntervalIncomplete)?;
            let from_edge = laneflow_static_contract::LaneEdgeOrdinal::from_raw(from);
            let Some(candidates) = traffic.maneuvers().transition_candidates(from_edge) else {
                continue;
            };
            for candidate in candidates {
                let to = candidate.successor().index();
                let Some(slot) = cursor.get_mut(to) else {
                    continue;
                };
                let index = usize::try_from(*slot).unwrap_or(0);
                if let Some(source) = sources.get_mut(index) {
                    *source = from;
                    *slot = slot.saturating_add(1);
                }
            }
        }
        self.maneuver_upstream_offsets = offsets;
        self.maneuver_upstream_sources = sources;
        Ok(())
    }

    pub(crate) fn maneuver_upstream(
        &self,
        edge: laneflow_static_contract::LaneEdgeOrdinal,
    ) -> &[u32] {
        let index = edge.index();
        let Some(start) = self.maneuver_upstream_offsets.get(index).copied() else {
            return &[];
        };
        let Some(end) = self.maneuver_upstream_offsets.get(index + 1).copied() else {
            return &[];
        };
        let start = usize::try_from(start).unwrap_or(0);
        let end = usize::try_from(end).unwrap_or(start);
        self.maneuver_upstream_sources
            .get(start..end.min(self.maneuver_upstream_sources.len()))
            .unwrap_or(&[])
    }
}

#[cfg(any(test, feature = "execution-evidence"))]
impl OccupancyIndex {
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            source: _,
            buckets:
                BucketStore {
                    spans,
                    records,
                    suffix,
                },
            record_len: _,
            ahead,
            ahead_epoch: _,
            ahead_last: _,
            fronts,
            branches,
            #[cfg(test)]
                inspections: _,
            #[cfg(test)]
                occurrence_walks: _,
        } = self;
        crate::kernel::state::vec_bytes(spans)
            + crate::kernel::state::vec_bytes(records)
            + crate::kernel::state::vec_bytes(suffix)
            + crate::kernel::state::vec_bytes(ahead)
            + crate::kernel::state::vec_bytes(fronts)
            + branches.retained_logical_bytes()
    }
}

/// 路线窗内最近前车。间隙是前保险杠到该车后保险杠，可负。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LeaderContact {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) gap_mm: i64,
}

impl OccupancyIndex {
    /// 空构造（不预分配边级表）；全部增长走 try 路径，分配失败映射为
    /// `OccupancyAllocFailed` 而非中止进程。供切换事务暂存构造使用。
    pub(crate) fn try_empty() -> Result<(Self, OccupancyScratch), StepError> {
        let mut index = Self {
            source: None,
            buckets: BucketStore::default(),
            record_len: 0,
            ahead: Vec::new(),
            ahead_epoch: 0,
            ahead_last: 0,
            fronts: Vec::new(),
            branches: BranchIndex::default(),
            #[cfg(test)]
            inspections: AtomicU64::new(0),
            #[cfg(test)]
            occurrence_walks: AtomicU64::new(0),
        };
        let mut scratch = OccupancyScratch {
            positions: Vec::new(),
            maneuver_upstream_offsets: Vec::new(),
            maneuver_upstream_sources: Vec::new(),
            upstream_generation: 0,
            upstream_seen: Vec::new(),
            upstream_distance: Vec::new(),
            handoffs: Vec::new(),
        };
        index.try_prepare_scratch(&mut scratch, 0)?;
        Ok((index, scratch))
    }

    pub(crate) fn with_capacity(
        bucket_count: usize,
        _record_capacity: usize,
    ) -> (Self, OccupancyScratch) {
        let buckets = BucketStore {
            spans: vec![BucketSpan::default(); bucket_count],
            ..BucketStore::default()
        };
        let scratch = OccupancyScratch {
            positions: vec![0; bucket_count],
            maneuver_upstream_offsets: Vec::new(),
            maneuver_upstream_sources: Vec::new(),
            upstream_generation: 0,
            upstream_seen: Vec::new(),
            upstream_distance: Vec::new(),
            handoffs: Vec::new(),
        };
        let index = Self {
            source: None,
            buckets,
            record_len: 0,
            ahead: Vec::new(),
            ahead_epoch: 0,
            ahead_last: 0,
            fronts: Vec::new(),
            branches: BranchIndex::default(),
            #[cfg(test)]
            inspections: AtomicU64::new(0),
            #[cfg(test)]
            occurrence_walks: AtomicU64::new(0),
        };
        (index, scratch)
    }

    #[cfg(test)]
    pub(crate) fn inspections(&self) -> u64 {
        self.inspections.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn occurrence_walks(&self) -> u64 {
        self.occurrence_walks.load(Ordering::Relaxed)
    }

    fn record_count(&self) -> usize {
        self.record_len
    }

    #[cfg(test)]
    pub(crate) fn records_capacity(&self) -> usize {
        self.buckets.records.capacity()
    }

    #[cfg(test)]
    pub(crate) fn records_len(&self) -> usize {
        self.record_count()
    }

    #[cfg(test)]
    pub(crate) fn offsets_capacity(&self) -> usize {
        self.buckets.spans.capacity()
    }

    #[cfg(test)]
    pub(crate) fn suffix_capacity(&self) -> usize {
        self.buckets.suffix.capacity()
    }

    #[cfg(test)]
    pub(crate) fn same_layout(&self, other: &Self) -> bool {
        self.buckets.len() == other.buckets.len()
            && self
                .buckets
                .iter()
                .zip(other.buckets.iter())
                .all(|(left, right)| left.records == right.records && left.suffix == right.suffix)
    }

    fn note_inspection(&self) {
        #[cfg(test)]
        self.inspections
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                Some(value.saturating_add(1))
            })
            .expect("counter update");
    }

    fn note_occurrence_walk(&self) {
        #[cfg(test)]
        self.occurrence_walks
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                Some(value.saturating_add(1))
            })
            .expect("counter update");
    }

    #[cfg(test)]
    fn reset_inspections(&self) {
        self.inspections.store(0, Ordering::Relaxed);
        self.occurrence_walks.store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn rebuild_from_pending(
        &mut self,
        scratch: &mut OccupancyScratch,
        pending: &[OccupancyRecord],
        bucket_count: usize,
    ) {
        self.reset_inspections();
        self.try_prepare_scratch(scratch, bucket_count)
            .expect("test occupancy scratch");
        for record in pending {
            if let Some(count) = scratch.positions.get_mut(record.bucket.index()) {
                *count += 1;
            }
        }
        self.try_reserve_records(scratch, bucket_count)
            .expect("test occupancy records");
        self.finish_layout(scratch, bucket_count);
        for record in pending {
            self.write_record(scratch, *record);
        }
        self.sort_buckets(bucket_count);
    }

    fn try_prepare_scratch(
        &mut self,
        scratch: &mut OccupancyScratch,
        bucket_count: usize,
    ) -> Result<(), StepError> {
        self.buckets.try_resize(bucket_count)?;
        try_reserve_len(&mut scratch.positions, bucket_count)?;
        scratch.positions.clear();
        scratch.positions.resize(bucket_count, 0);
        Ok(())
    }

    /// 按每条边已经数好的条数预留。不缩小已有容量，下一拍同一条边不再重新分配。
    fn try_reserve_records(
        &mut self,
        scratch: &OccupancyScratch,
        bucket_count: usize,
    ) -> Result<(), StepError> {
        if self.buckets.len() < bucket_count || scratch.positions.len() < bucket_count {
            return Err(StepError::OccupancyIntervalIncomplete);
        }
        self.record_len = self
            .buckets
            .try_layout(&scratch.positions[..bucket_count])?;
        Ok(())
    }

    fn finish_layout(&mut self, scratch: &mut OccupancyScratch, bucket_count: usize) {
        // 区间已在预留时紧密铺好；这里只清写入头。
        scratch.positions.clear();
        scratch.positions.resize(bucket_count, 0);
    }

    fn write_record(&mut self, scratch: &mut OccupancyScratch, record: OccupancyRecord) {
        let bucket_index = record.bucket.index();
        let Some(head) = scratch.positions.get_mut(bucket_index) else {
            return;
        };
        let slot = *head;
        if let Some(target) = self
            .buckets
            .get_mut(bucket_index)
            .and_then(|OccupancyBucketMut { records, .. }| records.get_mut(slot))
        {
            *target = record;
            *head = slot.saturating_add(1);
        }
    }

    fn sort_buckets(&mut self, bucket_count: usize) {
        self.sort_buckets_with(bucket_count, None);
    }

    /// 完整键排序与写入顺序无关，可按桶分块并行；结果与串行逐桶排序一致。
    fn sort_buckets_with(
        &mut self,
        bucket_count: usize,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) {
        let count = bucket_count.min(self.buckets.len());
        let mut all = self.buckets.group_mut(0, count);
        match execution {
            Some(resources) if resources.coordinator_parallel() && count > 0 => {
                let chunk = count
                    .div_ceil(resources.dispatch_threads().saturating_mul(8))
                    .max(1);
                let mut groups = Vec::new();
                // 分组表分配失败就串行排序：结果与分组无关，不让分配失败中止进程。
                if groups.try_reserve_exact(count.div_ceil(chunk)).is_err() {
                    all.sort_all();
                    return;
                }
                while all.spans.len() > chunk {
                    let (head, rest) = all.split_at(chunk);
                    groups.push(head);
                    all = rest;
                }
                groups.push(all);
                resources.for_each_part(&mut groups, 1, |_, groups| {
                    for group in groups {
                        group.sort_all();
                    }
                });
            }
            _ => all.sort_all(),
        }
    }

    /// 第 `edge` 条边上有记录的车辆，一条记录一项；越界为空。
    pub(crate) fn edge_vehicles(&self, edge: usize) -> impl Iterator<Item = VehicleHandle> + '_ {
        self.buckets
            .get(edge)
            .into_iter()
            .flat_map(|bucket| bucket.records.iter().map(|record| record.vehicle))
    }

    /// 核对刚重建的恢复占用。桶按区间终点升序，后缀保留排除本车后的最小起点。
    pub(crate) fn overlapping_vehicle(&self) -> Option<VehicleHandle> {
        use crate::kernel::tables::admission_intervals_overlap;
        for bucket in self.buckets.iter() {
            for (index, adjacent) in bucket.records.windows(2).enumerate() {
                let (here, next) = (&adjacent[0], &adjacent[1]);
                // 同一毫米点的退化区间在桶内相邻。与非空区间仅端点相接仍合法。
                if here.vehicle != next.vehicle
                    && admission_intervals_overlap(here.lo_mm, here.hi_mm, next.lo_mm, next.hi_mm)
                {
                    return Some(next.vehicle);
                }
                if let Some(other) = self.min_lo_from(&bucket, index + 1, here.vehicle)
                    && admission_intervals_overlap(here.lo_mm, here.hi_mm, other.lo_mm, other.hi_mm)
                {
                    return Some(other.vehicle);
                }
            }
        }
        None
    }

    fn bucket(&self, edge: LaneEdgeOrdinal) -> Option<OccupancyBucket<'_>> {
        self.buckets.get(edge.index())
    }

    /// 与普通重叠索引使用相同的区间及 live 序破平，车身直接取本边的已提交片段。
    pub(super) fn admission_blocker(
        &self,
        edge: LaneEdgeOrdinal,
        lo: u32,
        hi: u32,
    ) -> Option<VehicleHandle> {
        let records = self.bucket(edge)?.records;
        let first = records.partition_point(|r| r.hi_mm < lo);
        records[first..]
            .iter()
            .filter(|r| {
                crate::kernel::tables::admission_intervals_overlap(lo, hi, r.lo_mm, r.hi_mm)
            })
            .max_by_key(|r| (r.hi_mm, r.lo_mm, std::cmp::Reverse(r.update_sequence)))
            .map(|r| r.vehicle)
    }

    /// 与毫米闭区间相交的一个已提交车体片段，包含零进度入口。以片段起点、
    /// 终点、更新序依次破平。前杠低于查询下界的记录在有序桶前缀中一次跳过。
    pub(super) fn touching_vehicle(
        &self,
        edge: LaneEdgeOrdinal,
        [low, high]: [u32; 2],
    ) -> Option<VehicleHandle> {
        let bucket = self.bucket(edge)?;
        let start = bucket.records.partition_point(|record| record.hi_mm < low);
        let index = bucket.suffix.get(start)?.min_lo as usize;
        let nearest = &bucket.records[index];
        (nearest.lo_mm <= high).then_some(nearest.vehicle)
    }

    fn min_lo_from(
        &self,
        bucket: &OccupancyBucket,
        start: usize,
        skip: VehicleHandle,
    ) -> Option<OccupancyRecord> {
        if start >= bucket.records.len() {
            return None;
        }
        self.note_inspection();
        let links = *bucket.suffix.get(start)?;
        let pick = usize::try_from(links.min_lo)
            .ok()
            .filter(|index| *index < bucket.records.len())?;
        let record = *bucket.records.get(pick)?;
        if record.vehicle != skip {
            return Some(record);
        }
        self.note_inspection();
        let second = suffix_slot(links.second_lo)?;
        bucket.records.get(second).copied()
    }

    fn nearest_ahead(
        &self,
        edge: LaneEdgeOrdinal,
        self_vehicle: VehicleHandle,
        front_mm: u32,
    ) -> Option<OccupancyRecord> {
        let bucket = self.bucket(edge)?;
        let skip = bucket
            .records
            .partition_point(|record| record.hi_mm <= front_mm);
        self.min_lo_from(&bucket, skip, self_vehicle)
    }

    fn front_most(
        &self,
        edge: LaneEdgeOrdinal,
        self_vehicle: VehicleHandle,
    ) -> Option<OccupancyRecord> {
        let bucket = self.bucket(edge)?;
        self.min_lo_from(&bucket, 0, self_vehicle)
    }

    /// [`Self::front_most`] 的（后杠, 车辆）。建表后直接读按边的最前记录表，
    /// 不再访问桶；测试构建逐次与逐桶查询比对（检查计数口径也相同）。
    fn edge_front(
        &self,
        edge: LaneEdgeOrdinal,
        self_vehicle: VehicleHandle,
    ) -> Option<(u32, VehicleHandle, u32)> {
        if self.ahead_epoch != 0
            && let Some(front) = self.fronts.get(edge.index())
        {
            let front = front.excluding(self_vehicle);
            #[cfg(test)]
            assert_eq!(
                front,
                self.front_most(edge, self_vehicle).map(|record| (
                    record.lo_mm,
                    record.vehicle,
                    record.speed_mm_s
                )),
                "edge front table differs from the bucket query"
            );
            return front;
        }
        self.front_most(edge, self_vehicle)
            .map(|record| (record.lo_mm, record.vehicle, record.speed_mm_s))
    }

    /// 前保险杠到后杠间隙窗内最近前车后保险杠的 `i64` 毫米间隙；可负。
    ///
    /// 当前边取后缀最小 `lo_mm`。后续出现记录按入口距离走到 `front_query_mm`（含端点）；
    /// 接纳只看 `bumper_gap_mm`。后杠间隙窗外本拍无 leader。
    pub(crate) fn leader_gap(
        &self,
        self_vehicle: VehicleHandle,
        follower_edges: &[LaneEdgeOrdinal],
        follower_index: usize,
        follower_progress: u32,
        lengths: &[u32],
        horizon: LeaderQueryHorizon,
    ) -> Option<i64> {
        self.leader_observation(
            self_vehicle,
            follower_edges,
            follower_index,
            follower_progress,
            lengths,
            horizon,
        )
        .map(|(gap, _)| gap)
    }

    /// 与 [`Self::leader_gap`] 同一行走，并带出最近前车的拍初已提交速度（mm/s）。
    pub(crate) fn leader_observation(
        &self,
        self_vehicle: VehicleHandle,
        follower_edges: &[LaneEdgeOrdinal],
        follower_index: usize,
        follower_progress: u32,
        lengths: &[u32],
        horizon: LeaderQueryHorizon,
    ) -> Option<(i64, u32)> {
        let current = *follower_edges.get(follower_index)?;
        // 当前边先查批量表；未命中再逐车二分。表只存后杠位置，不存前车身份。
        let ahead = match self.ahead_lo(current, self_vehicle, follower_progress) {
            Some(lo) => {
                // 测试构建逐次与逐车查询比对，检查计数口径也与逐车路径相同。
                #[cfg(test)]
                assert_eq!(
                    lo,
                    self.nearest_ahead(current, self_vehicle, follower_progress)
                        .map(|record| (record.lo_mm, record.speed_mm_s)),
                    "batched leader differs from per-vehicle query"
                );
                lo
            }
            None => self
                .nearest_ahead(current, self_vehicle, follower_progress)
                .map(|record| (record.lo_mm, record.speed_mm_s)),
        };
        self.walk_leader(
            ahead,
            self_vehicle,
            follower_edges,
            follower_index,
            follower_progress,
            lengths,
            horizon,
            false,
            |_, speed| speed,
        )
    }

    /// 与 [`Self::leader_gap`] 同一行走，并保留最近前车的身份。
    ///
    /// `non_negative` 时跳过后杠已经落在跟随者前杠之后的片段，供新生成使用。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn nearest_leader(
        &self,
        self_vehicle: VehicleHandle,
        follower_edges: &[LaneEdgeOrdinal],
        follower_index: usize,
        follower_progress: u32,
        lengths: &[u32],
        horizon: LeaderQueryHorizon,
        non_negative: bool,
    ) -> Option<LeaderContact> {
        let current = *follower_edges.get(follower_index)?;
        let ahead = self
            .nearest_ahead(current, self_vehicle, follower_progress)
            .map(|record| (record.lo_mm, record.vehicle));
        self.walk_leader(
            ahead,
            self_vehicle,
            follower_edges,
            follower_index,
            follower_progress,
            lengths,
            horizon,
            non_negative,
            |vehicle, _| vehicle,
        )
        .map(|(gap_mm, vehicle)| LeaderContact { vehicle, gap_mm })
    }

    /// 当前边最近前方记录（后杠、身份）已求出后，接纳过滤并沿后续出现记录行走。
    #[allow(clippy::too_many_arguments)]
    fn walk_leader<T: Copy>(
        &self,
        ahead: Option<(u32, T)>,
        self_vehicle: VehicleHandle,
        follower_edges: &[LaneEdgeOrdinal],
        follower_index: usize,
        follower_progress: u32,
        lengths: &[u32],
        horizon: LeaderQueryHorizon,
        non_negative: bool,
        identity: impl Fn(VehicleHandle, u32) -> T,
    ) -> Option<(i64, T)> {
        let walk = i64::from(horizon.front_query_mm);
        let accept = i64::from(horizon.bumper_gap_mm);
        let current = *follower_edges.get(follower_index)?;
        let mut best = ahead
            .map(|(lo_mm, who)| (i64::from(lo_mm) - i64::from(follower_progress), who))
            .filter(|(gap, _)| *gap <= accept && (!non_negative || *gap >= 0));
        let Some(current_length) = lengths.get(current.index()).copied() else {
            return best;
        };
        let mut base_mm = i64::from(current_length) - i64::from(follower_progress);
        for edge in follower_edges
            .iter()
            .copied()
            .skip(follower_index.saturating_add(1))
        {
            if base_mm > walk {
                break;
            }
            if best.is_some_and(|(gap, _)| base_mm > gap) {
                break;
            }
            self.note_occurrence_walk();
            if let Some((lo_mm, vehicle, speed)) = self.edge_front(edge, self_vehicle)
                && let Some(gap) = base_mm
                    .checked_add(i64::from(lo_mm))
                    .filter(|gap| *gap <= accept && (!non_negative || *gap >= 0))
                && best.is_none_or(|(current, _)| gap < current)
            {
                best = Some((gap, identity(vehicle, speed)));
            }
            let Some(edge_length) = lengths.get(edge.index()).copied() else {
                return best;
            };
            let Some(next_base) = base_mm.checked_add(i64::from(edge_length)) else {
                return best;
            };
            base_mm = next_base;
        }
        best
    }

    /// 批量表命中时返回当前边前方最近记录的后杠（`None` 为前方无记录）；
    /// 未建表或任一核对不符返回 `None`，由调用方逐车查询。
    fn ahead_lo(
        &self,
        edge: LaneEdgeOrdinal,
        vehicle: VehicleHandle,
        front_mm: u32,
    ) -> Option<Option<(u32, u32)>> {
        use std::sync::atomic::Ordering;
        if self.ahead_epoch == 0 {
            return None;
        }
        let entry = self.ahead.get(usize::try_from(vehicle.index()).ok()?)?;
        if entry.key.load(Ordering::Relaxed) != ahead_pair(self.ahead_epoch, vehicle.generation())
            || entry.place.load(Ordering::Relaxed) != ahead_pair(edge.raw(), front_mm)
        {
            return None;
        }
        let ahead = entry.ahead.load(Ordering::Relaxed);
        Some(
            (ahead & AHEAD_PRESENT != 0)
                .then_some((ahead as u32, (ahead >> AHEAD_SPEED_SHIFT) as u32)),
        )
    }

    /// 倒扫一组已排序的桶，为每辆前杠落在本边内的车写入当前边前车。
    ///
    /// 倒扫时维护「第一个前杠更大的下标」，即逐车查询的 `partition_point(hi <= front)`；
    /// 再从该下标取排除本车的后缀最小后杠，与 `min_lo_from` 相同。前杠恰在边末的记录
    /// 与车身跨过的上游边记录不写，查询回到逐车路径。
    fn fill_ahead(buckets: &BucketGroupMut<'_>, first_edge: usize, fill: AheadFill<'_>) {
        use std::sync::atomic::Ordering;
        for offset in 0..buckets.spans.len() {
            let bucket = &buckets.bucket(offset);
            let edge = first_edge + offset;
            let (Some(&length), Ok(edge_raw)) = (fill.lengths.get(edge), u32::try_from(edge))
            else {
                continue;
            };
            let records = bucket.records;
            let mut upper = records.len();
            for index in (0..records.len()).rev() {
                let record = records[index];
                if index + 1 < records.len() && records[index + 1].hi_mm > record.hi_mm {
                    upper = index + 1;
                }
                if record.hi_mm >= length {
                    continue;
                }
                let Some(entry) = usize::try_from(record.vehicle.index())
                    .ok()
                    .and_then(|slot| fill.table.get(slot))
                else {
                    continue;
                };
                let ahead = Self::pick_from(bucket, upper, record.vehicle).map_or(0, |pick| {
                    AHEAD_PRESENT
                        | u64::from(records[pick].lo_mm)
                        | (u64::from(records[pick].speed_mm_s) << AHEAD_SPEED_SHIFT)
                });
                entry.ahead.store(ahead, Ordering::Relaxed);
                entry
                    .place
                    .store(ahead_pair(edge_raw, record.hi_mm), Ordering::Relaxed);
                entry.key.store(
                    ahead_pair(fill.epoch, record.vehicle.generation()),
                    Ordering::Relaxed,
                );
            }
        }
    }

    /// `min_lo_from` 的无计数版本，返回桶内下标。
    fn pick_from(bucket: &OccupancyBucket, start: usize, skip: VehicleHandle) -> Option<usize> {
        let links = *bucket.suffix.get(start)?;
        let pick = usize::try_from(links.min_lo)
            .ok()
            .filter(|index| *index < bucket.records.len())?;
        if bucket.records.get(pick)?.vehicle != skip {
            return Some(pick);
        }
        suffix_slot(links.second_lo)
    }

    /// 换根时沿用旧索引的批量表缓冲（不再分配），新索引在下一次重建时才建表。
    pub(crate) fn adopt_ahead_buffer(&mut self, previous: &mut Self) {
        self.ahead = std::mem::take(&mut previous.ahead);
        self.fronts = std::mem::take(&mut previous.fronts);
        self.ahead_last = previous.ahead_last;
        self.ahead_epoch = 0;
    }

    /// 为本次建表铺好按槽位的表并取新代次；分配失败时不建表，查询全部走逐车路径。
    fn prepare_ahead(&mut self, slots: usize, edges: usize) -> Option<u32> {
        use std::sync::atomic::Ordering;
        self.ahead_epoch = 0;
        if self.ahead.len() < slots {
            self.ahead.try_reserve(slots - self.ahead.len()).ok()?;
            self.ahead.resize_with(slots, AheadEntry::default);
        }
        // 与桶数等长：换根沿用的旧表更长时截短，越界边与逐桶查询一样没有记录。
        if self.fronts.len() < edges {
            self.fronts.try_reserve(edges - self.fronts.len()).ok()?;
        }
        self.fronts.resize(edges, EdgeFront::default());
        self.ahead_last = self.ahead_last.wrapping_add(1);
        if self.ahead_last == 0 {
            for entry in &self.ahead {
                entry.key.store(0, Ordering::Relaxed);
            }
            self.ahead_last = 1;
        }
        Some(self.ahead_last)
    }

    /// `hi_mm` 落在闭区间内的记录。桶按前杠排序，窗外的车不访问。
    pub(crate) fn for_each_record_in_hi_window(
        &self,
        edge: LaneEdgeOrdinal,
        min_hi: u32,
        max_hi: u32,
        mut visit: impl FnMut(VehicleHandle, u32),
    ) {
        if min_hi > max_hi {
            return;
        }
        let Some(records) = self.bucket(edge).map(|bucket| bucket.records) else {
            return;
        };
        let from = records.partition_point(|record| record.hi_mm < min_hi);
        let to = records.partition_point(|record| record.hi_mm <= max_hi);
        for record in &records[from..to] {
            visit(record.vehicle, record.update_sequence);
        }
    }

    /// 车辆在这条边上的记录所带的更新次序。
    pub(crate) fn update_sequence_on(
        &self,
        edge: LaneEdgeOrdinal,
        vehicle: VehicleHandle,
    ) -> Option<u32> {
        let record = self.bucket(edge)?.records.iter();
        record
            .filter(|record| record.vehicle == vehicle)
            .map(|record| record.update_sequence)
            .next()
    }

    /// 一条边上除 `except` 以外，车头不超过 `max_hi` 的最靠前一条记录。
    pub(crate) fn last_record_up_to(
        &self,
        edge: LaneEdgeOrdinal,
        max_hi: u32,
        except: VehicleHandle,
    ) -> Option<(VehicleHandle, u32)> {
        let records = self.bucket(edge)?.records;
        let end = records.partition_point(|record| record.hi_mm <= max_hi);
        records[..end]
            .iter()
            .rfind(|record| record.vehicle != except)
            .map(|record| (record.vehicle, record.update_sequence))
    }

    /// 按将要插入的边预留空位。只增长被插入的边，不移动其他边的记录。
    ///
    /// 搬动留下的旧区间累计超过活记录数与边数中较大者时返回 `false`，不再增量维护：
    /// 调用方作废索引，由下一次重建紧密铺放。重建代价因此摊到已发生的搬动上，
    /// 两次重建之间列长度不超过活记录的常数倍。
    fn reserve_insert_slots(&mut self, extra: &[OccupancyRecord]) -> Result<bool, StepError> {
        let mut buckets = Vec::new();
        buckets
            .try_reserve(extra.len())
            .map_err(|_| StepError::OccupancyAllocFailed)?;
        for record in extra {
            buckets.push(record.bucket.index());
        }
        buckets.sort_unstable();
        let mut extra_len = 0usize;
        let mut cursor = 0;
        while cursor < buckets.len() {
            let bucket_index = buckets[cursor];
            let mut count = 1usize;
            cursor += 1;
            while cursor < buckets.len() && buckets[cursor] == bucket_index {
                count += 1;
                cursor += 1;
            }
            let span = *self
                .buckets
                .spans
                .get(bucket_index)
                .ok_or(StepError::OccupancyIntervalIncomplete)?;
            // 最坏情况整条边搬到列尾再插入。
            extra_len = extra_len
                .checked_add(span.len as usize + count)
                .ok_or(StepError::OccupancyAllocFailed)?;
        }
        let Some(needed) = self.buckets.records.len().checked_add(extra_len) else {
            return Ok(false);
        };
        let live = self.record_len.saturating_add(extra.len());
        if needed.saturating_sub(live) > live.max(self.buckets.spans.len()) {
            return Ok(false);
        }
        if needed >= SUFFIX_INDEX_LIMIT {
            return Err(StepError::OccupancyAllocFailed);
        }
        try_reserve_len(&mut self.buckets.records, needed)?;
        try_reserve_len(&mut self.buckets.suffix, needed)?;
        Ok(true)
    }

    /// 把新记录插进各自的桶。调用前容量必须已经够，这里不再分配。
    ///
    /// 先按边原地分组：同一条边的记录连续插入，每条边最多搬到列尾一次，
    /// 与 [`Self::reserve_insert_slots`] 的上界一致。桶内顺序由排序键决定，与插入次序无关。
    pub(crate) fn insert_reserved_records(&mut self, extra: &mut [OccupancyRecord]) {
        // 插入会改变同桶其它车的前车，批量表整体作废，留到下一次重建。
        self.ahead_epoch = 0;
        extra.sort_unstable_by_key(|record| record.bucket.index());
        for record in extra.iter() {
            self.insert_reserved_record(*record);
        }
    }

    fn insert_reserved_record(&mut self, record: OccupancyRecord) {
        let bucket_index = record.bucket.index();
        let Some(mut span) = self.buckets.spans.get(bucket_index).copied() else {
            debug_assert!(false, "spawn occupancy bucket was reserved");
            return;
        };
        let store = &mut self.buckets;
        if span.range().end != store.records.len() {
            // 不在列尾：整条边搬到列尾，旧区间留空到下一次重建。后缀下标是桶内下标，不变。
            let range = span.range();
            let start = store.records.len();
            debug_assert!(start + range.len() < store.records.capacity());
            store.records.extend_from_within(range.clone());
            store.suffix.extend_from_within(range);
            span.start = record_slot(start);
        }
        let key = (
            record.hi_mm,
            record.lo_mm,
            record.update_sequence,
            record.vehicle.index(),
        );
        let at = store.records[span.range()].partition_point(|existing| {
            (
                existing.hi_mm,
                existing.lo_mm,
                existing.update_sequence,
                existing.vehicle.index(),
            ) < key
        });
        debug_assert!(store.records.len() < store.records.capacity());
        debug_assert!(store.suffix.len() < store.suffix.capacity());
        let position = span.start as usize + at;
        store.records.insert(position, record);
        store.suffix.insert(position, SuffixLinks::EMPTY);
        span.len += 1;
        store.spans[bucket_index] = span;
        if let Some(mut bucket) = store.get_mut(bucket_index) {
            bucket.fill_suffix();
        }
        self.record_len = self.record_len.saturating_add(1);
    }

    #[cfg(test)]
    pub(crate) fn record_keys(&self) -> Vec<(u32, u32, u32, u32, u32)> {
        self.buckets
            .iter()
            .flat_map(|bucket| bucket.records.iter())
            .map(|record| {
                (
                    record.bucket.0,
                    record.lo_mm,
                    record.hi_mm,
                    record.vehicle.index(),
                    record.update_sequence,
                )
            })
            .collect()
    }
}

#[inline(always)]
fn vehicle_state_in(
    vehicles: &crate::kernel::vehicle_store::VehicleStore,
    handle: VehicleHandle,
) -> Option<VehicleState> {
    let slot = vehicles.get(usize::try_from(handle.index()).ok()?)?;
    if slot.generation != handle.generation() {
        return None;
    }
    slot.state
}

type HandoffOccupancy = (
    VehicleHandle,
    laneflow_static_network::vehicle::HandoffFootprint,
);

fn handoff_occupancy(
    binding: &crate::kernel::state::WorldBindingState,
    committed: &crate::kernel::state::CommittedWorldState,
    plans: &[std::sync::Arc<crate::kernel::handoff::execution::PreparedRouteHandoff>],
) -> Result<Vec<HandoffOccupancy>, StepError> {
    let mut handoffs = Vec::new();
    fill_handoff_occupancy(binding, committed, plans, &mut handoffs)?;
    Ok(handoffs)
}

/// 把已提交横移的占用写入 `handoffs`，复用其容量。
fn fill_handoff_occupancy(
    binding: &crate::kernel::state::WorldBindingState,
    committed: &crate::kernel::state::CommittedWorldState,
    plans: &[std::sync::Arc<crate::kernel::handoff::execution::PreparedRouteHandoff>],
    handoffs: &mut Vec<HandoffOccupancy>,
) -> Result<(), StepError> {
    handoffs.clear();
    handoffs
        .try_reserve_exact(committed.handoffs.len())
        .map_err(|_| StepError::OccupancyAllocFailed)?;
    for active in &committed.handoffs {
        let state = vehicle_state_in(&committed.vehicles, active.vehicle)
            .ok_or(StepError::OccupancyIntervalIncomplete)?;
        let route =
            crate::kernel::tables::compiled_route_for_handle(&committed.routes, state.route)
                .ok_or(StepError::OccupancyIntervalIncomplete)?;
        let sample = active
            .sample(binding, route, state, plans)
            .ok_or(StepError::OccupancyIntervalIncomplete)?;
        handoffs.push((active.vehicle, sample.footprint));
    }
    Ok(())
}

fn visit_handoff_occupancy(
    handoffs: &[HandoffOccupancy],
    state: VehicleState,
    update_sequence: u32,
    visit: &mut impl FnMut(OccupancyRecord),
) -> bool {
    let Ok(index) =
        handoffs.binary_search_by_key(&state.handle.index(), |(owner, _)| owner.index())
    else {
        return false;
    };
    let (owner, footprint) = &handoffs[index];
    if *owner != state.handle {
        return false;
    }
    for side in footprint.sides.iter().flatten() {
        for address in side.enclosure.addresses() {
            let [lo_mm, hi_mm] = address.progress_mm;
            visit(OccupancyRecord {
                vehicle: *owner,
                bucket: OccupancyBucketOrdinal::from_edge(address.edge),
                lo_mm,
                hi_mm,
                update_sequence,
                speed_mm_s: state.speed_mm_s,
            });
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn visit_occupancy_records_with(
    live_order: &[VehicleHandle],
    vehicles: &crate::kernel::vehicle_store::VehicleStore,
    revision: &SharedNetworkRevision,
    routes: &[RouteSlot],
    staged_by_slot: &[Option<&CompiledRoute>],
    handoffs: &[HandoffOccupancy],
    mut visit: impl FnMut(OccupancyRecord),
    mut on_road: impl FnMut(&CompiledRoute, &VehicleState, u32),
) -> Result<(), StepError> {
    let lengths = revision.traffic().lane_lengths_millimetres();
    for (sequence, handle) in live_order.iter().copied().enumerate() {
        let Some(state) = vehicle_state_in(vehicles, handle) else {
            continue;
        };
        if state.status != VehicleStatus::Active {
            continue;
        }
        let staged = usize::try_from(state.route.index())
            .ok()
            .and_then(|slot| staged_by_slot.get(slot).copied().flatten());
        let Some(compiled) = staged.or_else(|| compiled_route_for_handle(routes, state.route))
        else {
            continue;
        };
        let Ok(index) = usize::try_from(state.route_edge_index) else {
            return Err(StepError::OccupancyIntervalIncomplete);
        };
        let Ok(update_sequence) = u32::try_from(sequence) else {
            return Err(StepError::OccupancyIntervalIncomplete);
        };
        on_road(compiled, &state, update_sequence);
        if visit_handoff_occupancy(handoffs, state, update_sequence, &mut visit) {
            continue;
        }
        for_each_admission_interval(
            lengths,
            &compiled.edges,
            index,
            state.progress_mm,
            state.length_mm,
            |edge, lo_mm, hi_mm| {
                visit(OccupancyRecord {
                    vehicle: handle,
                    bucket: OccupancyBucketOrdinal::from_edge(edge),
                    lo_mm,
                    hi_mm,
                    update_sequence,
                    speed_mm_s: state.speed_mm_s,
                });
            },
        )
        .ok_or(StepError::OccupancyIntervalIncomplete)?;
    }
    Ok(())
}

fn visit_occupancy_records(
    live_order: &[VehicleHandle],
    vehicles: &crate::kernel::vehicle_store::VehicleStore,
    revision: &SharedNetworkRevision,
    routes: &[RouteSlot],
    handoffs: &[HandoffOccupancy],
    visit: impl FnMut(OccupancyRecord),
    on_road: impl FnMut(&CompiledRoute, &VehicleState, u32),
) -> Result<(), StepError> {
    visit_occupancy_range(
        live_order, 0, vehicles, revision, routes, handoffs, visit, on_road,
    )
}

/// 遍历 `live_order` 的一段；`base` 是该段首项在完整 live 顺序中的序号。
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn visit_occupancy_range(
    live_order: &[VehicleHandle],
    base: usize,
    vehicles: &crate::kernel::vehicle_store::VehicleStore,
    revision: &SharedNetworkRevision,
    routes: &[RouteSlot],
    handoffs: &[HandoffOccupancy],
    mut visit: impl FnMut(OccupancyRecord),
    mut on_road: impl FnMut(&CompiledRoute, &VehicleState, u32),
) -> Result<(), StepError> {
    let lengths = revision.traffic().lane_lengths_millimetres();
    for (offset, handle) in live_order.iter().copied().enumerate() {
        let Some(state) = vehicle_state_in(vehicles, handle) else {
            continue;
        };
        if state.status != VehicleStatus::Active {
            continue;
        }
        let Some(compiled) = compiled_route_for_handle(routes, state.route) else {
            continue;
        };
        let Ok(index) = usize::try_from(state.route_edge_index) else {
            return Err(StepError::OccupancyIntervalIncomplete);
        };
        let Ok(update_sequence) = u32::try_from(base + offset) else {
            return Err(StepError::OccupancyIntervalIncomplete);
        };
        on_road(compiled, &state, update_sequence);
        if visit_handoff_occupancy(handoffs, state, update_sequence, &mut visit) {
            continue;
        }
        for_each_admission_interval(
            lengths,
            &compiled.edges,
            index,
            state.progress_mm,
            state.length_mm,
            |edge, lo_mm, hi_mm| {
                visit(OccupancyRecord {
                    vehicle: handle,
                    bucket: OccupancyBucketOrdinal::from_edge(edge),
                    lo_mm,
                    hi_mm,
                    update_sequence,
                    speed_mm_s: state.speed_mm_s,
                });
            },
        )
        .ok_or(StepError::OccupancyIntervalIncomplete)?;
    }
    Ok(())
}

/// 每个分发线程的收集段数；段越多尾部越均衡，但段间合并是串行的。
const OCCUPANCY_PARTS_PER_THREAD: usize = 4;

/// 把 live 顺序切成连续段，各段只遍历一次并保存记录。段内与段间都保持 live 顺序，
/// 首错按段顺序取第一个，与串行遍历遇到的第一个错误相同。
/// 只把本拍有输入的前缀交给后续阶段。尾槽复用时由收集者覆盖，缩小时不清扫。
fn collect_occupancy_parts(
    live_order: &[VehicleHandle],
    committed: &crate::kernel::state::CommittedWorldState,
    revision: &SharedNetworkRevision,
    handoffs: &[HandoffOccupancy],
    all_parts: &mut Vec<OccupancyPart>,
    resources: &crate::kernel::execution::ExecutionResources,
    groups: OccupancyGroups,
) -> Result<usize, StepError> {
    if live_order.is_empty() {
        return Ok(0);
    }
    let limit = resources
        .dispatch_threads()
        .saturating_mul(OCCUPANCY_PARTS_PER_THREAD)
        .min(live_order.len())
        .max(1);
    let span = live_order.len().div_ceil(limit);
    let wanted = live_order.len().div_ceil(span);
    if all_parts.len() < wanted {
        all_parts
            .try_reserve(wanted - all_parts.len())
            .map_err(|_| StepError::OccupancyAllocFailed)?;
        all_parts.resize_with(wanted, OccupancyPart::default);
    }
    let parts = &mut all_parts[..wanted];
    // 每个独占段的所有出口都写入本次结果，不清空旧错误再标记成功。
    #[cfg(test)]
    let private_failure = PARALLEL_OCCUPANCY_FAULT.get() == Some(false);
    let collect = |index: usize, part: &mut [OccupancyPart]| {
        let part = &mut part[0];
        part.records.clear();
        part.branches.clear();
        let start = index * span;
        let end = (start + span).min(live_order.len());
        let mut alloc_failed = false;
        let mut branch_failed = false;
        let visited = visit_occupancy_range(
            &live_order[start..end],
            start,
            &committed.vehicles,
            revision,
            &committed.routes,
            handoffs,
            |record| {
                if alloc_failed {
                    return;
                }
                if part.records.len() == part.records.capacity()
                    && part
                        .records
                        .try_reserve(part.records.len().max(64))
                        .is_err()
                {
                    alloc_failed = true;
                    return;
                }
                part.records.push(record);
            },
            |route, state, update_sequence| {
                for_each_branch_record(route, state, update_sequence, |record| {
                    if part.branches.try_reserve(1).is_ok() {
                        part.branches.push(record);
                    } else {
                        branch_failed = true;
                    }
                });
            },
        );
        #[cfg(test)]
        if private_failure && index == 0 {
            alloc_failed = true;
        }
        part.error = match visited {
            Err(error) => Some(error),
            Ok(()) if alloc_failed || branch_failed => Some(StepError::OccupancyAllocFailed),
            Ok(()) => group_part(part, groups).err(),
        };
    };
    resources.for_each_part(parts, 1, collect);
    match all_parts[..wanted].iter().find_map(|part| part.error) {
        Some(error) => Err(error),
        None => Ok(wanted),
    }
}

/// 并行放置时的桶分组：第 g 组拥有 `[g × span, (g + 1) × span)` 的桶。
#[derive(Clone, Copy)]
struct OccupancyGroups {
    count: usize,
    span: usize,
    bucket_count: usize,
}

/// 并行放置的组数上限；组工作描述放在栈上。
const OCCUPANCY_MAX_GROUPS: usize = 128;

impl OccupancyGroups {
    fn new(bucket_count: usize, threads: usize) -> Self {
        let limit = threads
            .saturating_mul(OCCUPANCY_PARTS_PER_THREAD)
            .min(OCCUPANCY_MAX_GROUPS)
            .min(bucket_count)
            .max(1);
        let span = bucket_count.div_ceil(limit).max(1);
        Self {
            count: bucket_count.div_ceil(span),
            span,
            bucket_count,
        }
    }

    /// 越界的桶不属于任何组，与串行计数时忽略越界桶一致。
    fn of(self, record: &OccupancyRecord) -> Option<usize> {
        let bucket = record.bucket.index();
        (bucket < self.bucket_count).then_some(bucket / self.span)
    }
}

/// 段内稳定分组：先数各组条数，再按组前缀和写入 `grouped`，组内保持 live 序。
fn group_part(part: &mut OccupancyPart, groups: OccupancyGroups) -> Result<(), StepError> {
    part.group_ends.clear();
    try_reserve_len(&mut part.group_ends, groups.count)?;
    part.group_ends.resize(groups.count, 0);
    for record in &part.records {
        if let Some(group) = groups.of(record) {
            part.group_ends[group] += 1;
        }
    }
    let mut running = 0_u32;
    for end in &mut part.group_ends {
        let count = *end;
        *end = running;
        running += count;
    }
    part.grouped.clear();
    try_reserve_len(&mut part.grouped, running as usize)?;
    part.grouped
        .resize(running as usize, OccupancyRecord::PLACEHOLDER);
    // 此时 group_ends 暂存各组写入头；写完后恰好等于各组结束下标。
    for record in &part.records {
        if let Some(group) = groups.of(record) {
            let head = &mut part.group_ends[group];
            part.grouped[*head as usize] = *record;
            *head += 1;
        }
    }
    Ok(())
}

/// 一组桶的并行放置工作：互斥的桶与写入头切片。
struct OccupancyGroupWork<'a> {
    first_bucket: usize,
    base: usize,
    spans: &'a mut [BucketSpan],
    records: &'a mut [OccupancyRecord],
    suffix: &'a mut [SuffixLinks],
    positions: &'a mut [usize],
    /// 本组桶的最前记录表；只在建前车表时给出。
    fronts: Option<&'a mut [EdgeFront]>,
    error: Option<StepError>,
}

/// 多线程放置：各组只读所有段中属于自己的记录（按段序，即 live 序），
/// 依次计数、预留、铺位、写入并排序自己的桶。每个桶的记录序列与串行
/// 逐段合并完全相同，排序用完整键，结果与串行重建一致。
fn place_occupancy_parallel(
    occupancy: &mut OccupancyIndex,
    scratch: &mut OccupancyScratch,
    parts: &[OccupancyPart],
    groups: OccupancyGroups,
    ceiling: usize,
    resources: &crate::kernel::execution::ExecutionResources,
    ahead: Option<(&[u32], u32)>,
) -> Result<(), StepError> {
    let total: usize = parts.iter().map(|part| part.grouped.len()).sum();
    if total > ceiling {
        return Err(StepError::OccupancyCapacityExceeded);
    }
    let bucket_count = groups.bucket_count;
    // 各组条数可在分发前由各段分组结果求和；先按组定好列内基址再并行铺放。
    let mut group_totals = [0usize; OCCUPANCY_MAX_GROUPS];
    for part in parts {
        let mut previous = 0u32;
        for (group, &end) in part.group_ends.iter().enumerate().take(groups.count) {
            group_totals[group] += (end - previous) as usize;
            previous = end;
        }
    }
    let OccupancyIndex {
        buckets: store,
        ahead: table,
        fronts,
        record_len,
        ..
    } = occupancy;
    store.try_size(total)?;
    let fill = ahead.map(|(lengths, epoch)| AheadFill {
        lengths,
        epoch,
        table: table.as_slice(),
    });
    let mut spans = &mut store.spans[..bucket_count];
    let mut records = store.records.as_mut_slice();
    let mut suffix = store.suffix.as_mut_slice();
    let mut base = 0usize;
    let mut positions = &mut scratch.positions[..bucket_count];
    let mut fronts = fill.and_then(|_| fronts.get_mut(..bucket_count));
    let mut work: [Option<OccupancyGroupWork<'_>>; OCCUPANCY_MAX_GROUPS] =
        std::array::from_fn(|_| None);
    for (group, slot) in work.iter_mut().enumerate().take(groups.count) {
        let first_bucket = group * groups.span;
        let len = groups.span.min(spans.len());
        let (group_spans, rest_spans) = std::mem::take(&mut spans).split_at_mut(len);
        let rows = group_totals[group];
        let (group_records, rest_records) = std::mem::take(&mut records).split_at_mut(rows);
        let (group_suffix, rest_suffix) = std::mem::take(&mut suffix).split_at_mut(rows);
        let (group_positions, rest_positions) = std::mem::take(&mut positions).split_at_mut(len);
        let group_fronts = fronts.take().map(|all| {
            let (group, rest) = all.split_at_mut(len);
            fronts = Some(rest);
            group
        });
        spans = rest_spans;
        records = rest_records;
        suffix = rest_suffix;
        positions = rest_positions;
        *slot = Some(OccupancyGroupWork {
            first_bucket,
            base,
            spans: group_spans,
            records: group_records,
            suffix: group_suffix,
            positions: group_positions,
            fronts: group_fronts,
            error: Some(StepError::OccupancyIntervalIncomplete),
        });
        base += rows;
    }
    let records_of = |group: usize| {
        parts.iter().flat_map(move |part| {
            let start = match group {
                0 => 0,
                _ => part.group_ends.get(group - 1).copied().unwrap_or(0) as usize,
            };
            let end = part.group_ends.get(group).copied().unwrap_or(0) as usize;
            part.grouped.get(start..end).unwrap_or(&[]).iter()
        })
    };
    #[cfg(test)]
    let skip = SKIP_BUCKET_GROUP.get();
    resources.for_each_part(&mut work[..groups.count], 1, |group, work| {
        #[cfg(test)]
        if skip == Some(group) {
            return;
        }
        let work = work[0].as_mut().expect("assigned bucket group");
        work.positions.fill(0);
        for record in records_of(group) {
            work.positions[record.bucket.index() - work.first_bucket] += 1;
        }
        // 组内紧密铺放区间；写入头暂存为组内绝对下标。
        let mut start = 0usize;
        for (span, count) in work.spans.iter_mut().zip(work.positions.iter_mut()) {
            *span = BucketSpan {
                start: record_slot(work.base + start),
                len: record_slot(*count),
            };
            let head = start;
            start += *count;
            *count = head;
        }
        if start != work.records.len() {
            return;
        }
        for record in records_of(group) {
            let local = record.bucket.index() - work.first_bucket;
            let head = &mut work.positions[local];
            work.records[*head] = *record;
            *head += 1;
        }
        let mut view = BucketGroupMut {
            spans: work.spans,
            base: work.base,
            records: work.records,
            suffix: work.suffix,
        };
        view.sort_all();
        if let Some(fill) = fill {
            OccupancyIndex::fill_ahead(&view, work.first_bucket, fill);
            if let Some(fronts) = work.fronts.as_deref_mut() {
                for (offset, front) in fronts.iter_mut().enumerate() {
                    *front = EdgeFront::of(&view.bucket(offset));
                }
            }
        }
        // 计数与填充遍历相同的不可变区间，每项写一次。空组也在排序和前车更新后交付。
        work.error = None;
    });
    if let Some(error) = work[..groups.count]
        .iter()
        .find_map(|work| work.as_ref().expect("assigned bucket group").error)
    {
        return Err(error);
    }
    *record_len = total;
    Ok(())
}

#[derive(Clone, Copy)]
enum Rebuild<'a> {
    Step(Option<&'a crate::kernel::execution::ExecutionResources>),
    Command(&'a crate::kernel::execution::ExecutionResources),
}

/// 横移占用表复用 `scratch` 中的缓冲，跨拍保留容量。
fn rebuild_occupancy_index(
    binding: &crate::kernel::state::WorldBindingState,
    committed: &crate::kernel::state::CommittedWorldState,
    plans: &[std::sync::Arc<crate::kernel::handoff::execution::PreparedRouteHandoff>],
    active_order: &[VehicleHandle],
    occupancy: &mut OccupancyIndex,
    scratch: &mut OccupancyScratch,
    mode: Rebuild<'_>,
) -> Result<(), StepError> {
    let mut handoffs = std::mem::take(&mut scratch.handoffs);
    let result = fill_handoff_occupancy(binding, committed, plans, &mut handoffs).and_then(|()| {
        rebuild_occupancy_index_from(
            binding,
            committed,
            &handoffs,
            active_order,
            occupancy,
            scratch,
            mode,
        )
    });
    scratch.handoffs = handoffs;
    result
}

fn rebuild_occupancy_index_from(
    binding: &crate::kernel::state::WorldBindingState,
    committed: &crate::kernel::state::CommittedWorldState,
    handoffs: &[HandoffOccupancy],
    active_order: &[VehicleHandle],
    occupancy: &mut OccupancyIndex,
    scratch: &mut OccupancyScratch,
    mode: Rebuild<'_>,
) -> Result<(), StepError> {
    occupancy.ahead_epoch = 0;
    #[cfg(test)]
    let count_timer = super::stage_attribution::begin(super::stage_attribution::Stage::Count);
    let bucket_count = usize::try_from(binding.revision.traffic().lane_edge_count())
        .expect("lane edge count fits usize");
    let ceiling = occupancy_record_limit(binding.config.vehicle_capacity());
    #[cfg(test)]
    occupancy.reset_inspections();
    occupancy.try_prepare_scratch(scratch, bucket_count)?;
    occupancy.branches.begin(binding.revision.traffic())?;
    // 多线程时每辆车只遍历一次：分段并行收集记录，随后按段顺序计数、布局与写入。
    // 单线程保留两遍遍历，不为收集段额外保留内存。
    let execution = match mode {
        Rebuild::Step(pool) => pool,
        Rebuild::Command(pool) => Some(pool),
    }
    .filter(|resources| resources.coordinator_parallel());
    'parallel: {
        let Some(resources) = execution else {
            break 'parallel;
        };
        let Some(mut parts) = resources.occupancy_parts() else {
            break 'parallel;
        };
        #[cfg(test)]
        {
            PARALLEL_OCCUPANCY_REBUILDS.set(PARALLEL_OCCUPANCY_REBUILDS.get() + 1);
            if PARALLEL_OCCUPANCY_FAULT.get() == Some(true) {
                panic!("injected parallel occupancy panic");
            }
        }
        // 多线程：每辆车只遍历一次；各段分组后，各桶组并行完成计数到排序。
        let groups = OccupancyGroups::new(bucket_count, resources.dispatch_threads());
        let used = match collect_occupancy_parts(
            active_order,
            committed,
            &binding.revision,
            handoffs,
            &mut parts,
            resources,
            groups,
        ) {
            Ok(used) => used,
            // 只有这一步的分配全属私有。布局未开始，计数头和分支表仍为空。
            Err(StepError::OccupancyAllocFailed) if matches!(mode, Rebuild::Step(_)) => {
                break 'parallel;
            }
            Err(error) => return Err(error),
        };
        let parts = &parts[..used];
        let lengths = binding.revision.traffic().lane_lengths_millimetres();
        let epoch = occupancy.prepare_ahead(committed.vehicles.capacity(), bucket_count);
        resources.install(|| {
            place_occupancy_parallel(
                occupancy,
                scratch,
                parts,
                groups,
                ceiling,
                resources,
                epoch.map(|epoch| (lengths, epoch)),
            )
        })?;
        occupancy
            .branches
            .reserve(parts.iter().map(|part| part.branches.len()).sum())?;
        for record in parts.iter().flat_map(|part| &part.branches) {
            occupancy.branches.insert(*record);
        }
        occupancy.ahead_epoch = epoch.unwrap_or(0);
        return Ok(());
    }
    visit_occupancy_records(
        active_order,
        &committed.vehicles,
        &binding.revision,
        &committed.routes,
        handoffs,
        |record| {
            if let Some(count) = scratch.positions.get_mut(record.bucket.index()) {
                *count += 1;
            }
        },
        |_, _, _| {},
    )?;
    let total = scratch.record_total(bucket_count);
    let reserved = if total > ceiling {
        Err(StepError::OccupancyCapacityExceeded)
    } else {
        occupancy.try_reserve_records(scratch, bucket_count)
    };
    reserved?;
    #[cfg(test)]
    drop(count_timer);
    #[cfg(test)]
    let layout_timer = super::stage_attribution::begin(super::stage_attribution::Stage::Layout);
    occupancy.finish_layout(scratch, bucket_count);
    #[cfg(test)]
    drop(layout_timer);
    #[cfg(test)]
    let fill_timer = super::stage_attribution::begin(super::stage_attribution::Stage::Fill);
    let mut branches = std::mem::take(&mut occupancy.branches);
    let mut placed = Ok(());
    let visited = visit_occupancy_records(
        active_order,
        &committed.vehicles,
        &binding.revision,
        &committed.routes,
        handoffs,
        |record| occupancy.write_record(scratch, record),
        |route, state, update_sequence| branches.place(route, state, update_sequence, &mut placed),
    );
    occupancy.branches = branches;
    visited.and(placed)?;
    #[cfg(test)]
    drop(fill_timer);
    #[cfg(test)]
    let _sort_timer = super::stage_attribution::begin(super::stage_attribution::Stage::SortSuffix);
    occupancy.sort_buckets_with(bucket_count, execution);
    if let Some(epoch) = occupancy.prepare_ahead(committed.vehicles.capacity(), bucket_count) {
        let OccupancyIndex {
            buckets,
            fronts,
            ahead: ahead_table,
            ..
        } = &mut *occupancy;
        let fill = AheadFill {
            lengths: binding.revision.traffic().lane_lengths_millimetres(),
            epoch,
            table: ahead_table,
        };
        let view = buckets.group_mut(0, bucket_count);
        OccupancyIndex::fill_ahead(&view, 0, fill);
        for (offset, front) in fronts.iter_mut().enumerate().take(bucket_count) {
            *front = EdgeFront::of(&view.bucket(offset));
        }
        occupancy.ahead_epoch = epoch;
    }
    Ok(())
}

impl crate::kernel::state::WorldState {
    /// 针对给定修订与 staged 路线纯构造一份占用索引（不触及活动状态）。
    ///
    /// 供切换事务在 Prepare 段完成可失败的重建（#302 切换合同 §4：
    /// 全部可失败步骤先于换绑），commit 段只做不可失败的替换。
    pub(crate) fn build_occupancy_index_for(
        &self,
        revision: &SharedNetworkRevision,
        routes_staged: &[(usize, CompiledRoute)],
    ) -> Result<(OccupancyIndex, OccupancyScratch), StepError> {
        let bucket_count = usize::try_from(revision.traffic().lane_edge_count())
            .expect("lane edge count fits usize");
        let ceiling = occupancy_record_limit(self.binding.config.vehicle_capacity());
        let (mut staged, mut scratch) = OccupancyIndex::try_empty()?;
        staged.try_prepare_scratch(&mut scratch, bucket_count)?;
        let mut staged_by_slot: Vec<Option<&CompiledRoute>> = Vec::new();
        try_reserve_len(&mut staged_by_slot, self.committed.routes.len())?;
        staged_by_slot.resize(self.committed.routes.len(), None);
        for (index, compiled) in routes_staged {
            if let Some(slot) = staged_by_slot.get_mut(*index) {
                *slot = Some(compiled);
            }
        }
        if !self.committed.handoffs.is_empty()
            && revision.network_revision() != self.binding.revision.network_revision()
        {
            return Err(StepError::HandoffUnproven);
        }
        let handoffs =
            handoff_occupancy(&self.binding, &self.committed, &self.derived.handoff_plans)?;
        visit_occupancy_records_with(
            &self.derived.active_order,
            &self.committed.vehicles,
            revision,
            &self.committed.routes,
            &staged_by_slot,
            &handoffs,
            |record| {
                if let Some(count) = scratch.positions.get_mut(record.bucket.index()) {
                    *count += 1;
                }
            },
            |_, _, _| {},
        )?;
        let total = scratch.record_total(bucket_count);
        if total > ceiling {
            return Err(StepError::OccupancyCapacityExceeded);
        }
        staged.try_reserve_records(&scratch, bucket_count)?;
        staged.finish_layout(&mut scratch, bucket_count);
        let mut branches = BranchIndex::default();
        branches.begin(revision.traffic())?;
        let mut placed = Ok(());
        visit_occupancy_records_with(
            &self.derived.active_order,
            &self.committed.vehicles,
            revision,
            &self.committed.routes,
            &staged_by_slot,
            &handoffs,
            |record| staged.write_record(&mut scratch, record),
            |route, state, update_sequence| {
                branches.place(route, state, update_sequence, &mut placed);
            },
        )?;
        placed?;
        staged.branches = branches;
        staged.sort_buckets(bucket_count);
        Ok((staged, scratch))
    }

    pub(crate) fn invalidate_occupancy_source(&mut self) {
        self.derived.occupancy.source = None;
    }

    pub(crate) fn rebuild_occupancy_index(&mut self) -> Result<(), StepError> {
        self.rebuild_occupancy_index_with(None)
    }

    /// 固定步进用：可借执行资源并行收集与排序，结果与串行重建一致。
    pub(crate) fn rebuild_occupancy_index_with(
        &mut self,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), StepError> {
        self.rebuild_index_in(Rebuild::Step(execution))
    }

    fn rebuild_index_in(&mut self, mode: Rebuild<'_>) -> Result<(), StepError> {
        #[cfg(test)]
        super::parking_command_research::note(|counts| {
            counts.occupancy_builds += 1;
            counts.occupancy_inputs += self.derived.active_order.len();
        });
        self.derived.occupancy.source = None;
        rebuild_occupancy_index(
            &self.binding,
            &self.committed,
            &self.derived.handoff_plans,
            &self.committed.live_order,
            &mut self.derived.occupancy,
            &mut self.workspace.occupancy_scratch,
            mode,
        )?;
        self.derived.occupancy.source = Some((
            self.binding.world_generation,
            self.committed.observation_state_sequence,
        ));
        #[cfg(test)]
        OCCUPANCY_REBUILD_EVENTS.with(|events| events.set(events.get().saturating_add(1)));
        #[cfg(test)]
        super::parking_command_research::note(|counts| {
            counts.occupancy_records += self.derived.occupancy.record_count();
        });
        Ok(())
    }

    /// 成功插入后把这一辆车补进派生索引。来源版本对不上时作废索引，留给下一次命令重建。
    ///
    /// 容量和分配在提交车辆之前由 [`Self::reserve_spawn_occupancy`] 预检。
    pub(crate) fn apply_spawn_occupancy(
        &mut self,
        handle: VehicleHandle,
        previous: ObservationStateSequence,
        records: Option<SpawnRecords>,
    ) {
        let Some(SpawnRecords {
            mut records,
            mut branches,
        }) = records
        else {
            self.derived.occupancy.source = None;
            return;
        };
        for record in &mut records {
            record.vehicle = handle;
        }
        for record in &mut branches {
            record.vehicle = handle;
        }
        let generation = self.binding.world_generation;
        if self.derived.occupancy.source != Some((generation, previous)) {
            self.derived.occupancy.source = None;
            return;
        }
        self.derived.occupancy.insert_reserved_records(&mut records);
        for record in branches {
            self.derived.occupancy.branches.insert(record);
        }
        self.derived.occupancy.source =
            Some((generation, self.committed.observation_state_sequence));
    }

    /// 提交前确认增量插入放得下。索引来源不是当前序号、或旧区间过多不宜增量插入时
    /// 返回 `None`，提交后再作废。
    pub(crate) fn reserve_spawn_occupancy(
        &mut self,
        input: crate::VehicleSpawnInput,
        vehicle_length_mm: u32,
        update_sequence: u32,
    ) -> Result<Option<SpawnRecords>, StepError> {
        let generation = self.binding.world_generation;
        if self.derived.occupancy.source
            != Some((generation, self.committed.observation_state_sequence))
        {
            return Ok(None);
        }
        let route = self
            .compiled_route(input.route())
            .ok_or(StepError::OccupancyIntervalIncomplete)?;
        let edges = route.edges.as_slice();
        let cursor = usize::try_from(input.route_edge_index())
            .map_err(|_| StepError::OccupancyIntervalIncomplete)?;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let mut interval_count = 0usize;
        for_each_admission_interval(
            lengths,
            edges,
            cursor,
            input.progress_mm(),
            vehicle_length_mm,
            |_, _, _| {
                interval_count = interval_count.saturating_add(1);
            },
        )
        .ok_or(StepError::OccupancyIntervalIncomplete)?;
        let mut records = Vec::new();
        records
            .try_reserve(interval_count)
            .map_err(|_| StepError::OccupancyAllocFailed)?;
        for_each_admission_interval(
            lengths,
            edges,
            cursor,
            input.progress_mm(),
            vehicle_length_mm,
            |edge, lo_mm, hi_mm| {
                records.push(OccupancyRecord {
                    vehicle: crate::VehicleHandle::new(0, 0),
                    bucket: OccupancyBucketOrdinal::from_edge(edge),
                    lo_mm,
                    hi_mm,
                    update_sequence,
                    speed_mm_s: input.initial_speed_mm_s(),
                });
            },
        )
        .ok_or(StepError::OccupancyIntervalIncomplete)?;
        let branches = BranchRecord::of_spawn(route, input, vehicle_length_mm, update_sequence)?;
        let ceiling = occupancy_record_limit(self.binding.config.vehicle_capacity());
        if self
            .derived
            .occupancy
            .record_count()
            .saturating_add(records.len())
            > ceiling
        {
            return Err(StepError::OccupancyCapacityExceeded);
        }
        if !self.derived.occupancy.reserve_insert_slots(&records)? {
            // 旧区间过多：放弃增量插入，提交后作废索引。
            return Ok(None);
        }
        self.derived.occupancy.branches.reserve(branches.len())?;
        Ok(Some(SpawnRecords { records, branches }))
    }

    /// 两次 step 之间的命令读取当前提交态；重复拒绝可以复用同一份索引。
    /// 命令走到占用索引重建点：允许让出且来源已过期时记下让出，返回 `true`。
    /// 让出的命令立即返回，结果由活动世界丢弃，不提交任何东西。
    pub(crate) fn yield_occupancy_rebuild(&mut self) -> bool {
        if self.workspace.command_occupancy != CommandOccupancy::Yield || self.occupancy_current() {
            return false;
        }
        self.workspace.command_occupancy = CommandOccupancy::Yielded;
        true
    }

    /// 为停车路线重绑后的旁支记录预留容量。
    pub(crate) fn reserve_branch_records(&mut self, count: usize) -> Result<(), StepError> {
        self.derived.occupancy.branches.reserve(count)
    }

    /// 停车路线重绑只改变旁支记录：车辆占用的物理区间和次序都不变。
    pub(crate) fn rebind_branch_records(&mut self, old: VehicleState, new: VehicleState) {
        let body = |state: &VehicleState| {
            super::diverging::Body::new(
                super::tables::compiled_route_for_handle(&self.committed.routes, state.route)?,
                state.route_edge_index,
                state.progress_mm,
                state.length_mm,
            )
        };
        if let (Some(before), Some(after)) = (body(&old), body(&new)) {
            self.derived
                .occupancy
                .branches
                .rebind(before, (new.handle, new.route, after));
        }
    }

    /// 占用索引来源是当前提交序号。
    pub(crate) fn occupancy_current(&self) -> bool {
        self.derived.occupancy.source
            == Some((
                self.binding.world_generation,
                self.committed.observation_state_sequence,
            ))
    }

    /// 命令让出后，在执行作用域里备好命令要用的派生索引
    /// （`traffic-runtime-vehicle-placement.md` 第 8、9 节）：占用索引过期时并行重建，
    /// 重叠索引过期时由当前的占用记录填出。占用索引重建失败时两份索引都保持原状，
    /// 留给命令在原位置串行重建并报告。
    pub(crate) fn rebuild_command_indexes(
        &mut self,
        resources: &crate::kernel::execution::ExecutionResources,
    ) {
        if !self.occupancy_current() && self.rebuild_index_in(Rebuild::Command(resources)).is_err()
        {
            return;
        }
        if self.committed.handoffs.is_empty() && !self.derived.spawn_overlap.is_current() {
            let edge_count = self
                .binding
                .revision
                .traffic()
                .lane_lengths_millimetres()
                .len();
            self.derived.spawn_overlap.fill_from_occupancy(
                edge_count,
                &self.derived.occupancy,
                resources,
            );
        }
    }

    pub(crate) fn ensure_current_occupancy(&mut self) -> Result<(), StepError> {
        let source = (
            self.binding.world_generation,
            self.committed.observation_state_sequence,
        );
        if self.derived.occupancy.source != Some(source) {
            self.rebuild_occupancy_index()?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn occupancy_inspections(&self) -> u64 {
        self.derived.occupancy.inspections()
    }
}

/// 一辆新车要补进派生索引的记录；句柄在提交时填入。
pub(crate) struct SpawnRecords {
    records: Vec<OccupancyRecord>,
    branches: Vec<BranchRecord>,
}

/// 索引的全部内容：来源、每条边的记录与后缀（按存放顺序）、当前代次的前车表与每条边
/// 的最前记录。代次本身不比，只比哪些条目属于当前代次。
#[cfg(test)]
pub(crate) fn occupancy_full_fingerprint(index: &OccupancyIndex) -> String {
    let ready = index.ahead_epoch != 0;
    let ahead: Vec<_> = if ready {
        index
            .ahead
            .iter()
            .map(|entry| {
                let key = entry.key.load(Ordering::Relaxed);
                ((key >> 32) as u32 == index.ahead_epoch).then(|| {
                    (
                        key as u32,
                        entry.place.load(Ordering::Relaxed),
                        entry.ahead.load(Ordering::Relaxed),
                    )
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let fronts: &[EdgeFront] = if ready { &index.fronts } else { &[] };
    format!(
        "{:?}|{}|{ready}|{:?}|{ahead:?}|{fronts:?}|{:?}",
        index.source,
        index.record_len,
        index.buckets.iter().collect::<Vec<_>>(),
        index.branches.fingerprint()
    )
}

#[cfg(test)]
pub(crate) fn occupancy_fingerprint(index: &OccupancyIndex) -> Vec<(u32, u32, u32, u32, u32)> {
    let mut rows = Vec::new();
    for bucket in index.buckets.iter() {
        for record in bucket.records {
            rows.push((
                record.vehicle.index(),
                record.lo_mm,
                record.hi_mm,
                u32::try_from(record.bucket.index()).unwrap_or(u32::MAX),
                record.update_sequence,
            ));
        }
    }
    rows.sort_unstable();
    rows
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;

    use laneflow_compiler::{
        CompilationUnitBuilder, CompileProfile, Compiler, LaneEdgeInput, ParticipantClassInput,
        PortableDiffBase, PortableEmissionProvenance, SourceModuleHeader, SourceModuleHeaderInput,
        SyntheticModuleBuilder, emit_portable_candidate,
    };
    use laneflow_format::{
        FormatLimits, check_canonical_network_input, check_post_emission_bundle,
    };
    use laneflow_static_contract::{ParkingSpaceOrdinal, VehicleProfileOrdinal};
    use laneflow_static_network::{
        SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision,
        SpatialBuildOption, build_shared_network_revision,
    };

    use crate::kernel::tables::{
        occupancy_front_gap, remaining_along_route_i64, with_route_allocation_failure_after,
    };
    use crate::kernel::tick::leader_query_horizon;
    use crate::kernel::units::ceil_mm;
    use crate::{
        ParkedVehicleSpawnInput, ParkingTarget, RouteError, RouteRegisterInput, StepError,
        TickInput, VehicleSpawnInput, WorldConfig,
    };

    #[test]
    fn step_private_pressure_reuses_serial_layout_and_rejects_missing_bucket_groups() {
        let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
        let revision = crate::admin::cutover_migration::tests::conflict_scale_revision();
        let mut world = crate::admin::cutover_migration::tests::conflict_scale_world(revision, 16);
        world.execution = crate::kernel::execution::WorldExecution::start_private(
            crate::ExecutionConfig::new(std::num::NonZeroU32::new(4).unwrap()),
            &world.state,
        );
        let pool = world.execution.resources();
        let state = &mut world.state;
        state.rebuild_occupancy_index().unwrap();
        let reference = occupancy_full_fingerprint(&state.derived.occupancy);
        state.rebuild_occupancy_index_with(Some(pool)).unwrap();
        assert_eq!(
            occupancy_full_fingerprint(&state.derived.occupancy),
            reference
        );
        set_parallel_occupancy_fault(Some(false));
        let command = state.rebuild_index_in(Rebuild::Command(pool));
        let step = state.rebuild_occupancy_index_with(Some(pool));
        set_parallel_occupancy_fault(None);
        assert_eq!(command, Err(StepError::OccupancyAllocFailed));
        step.unwrap();
        assert_eq!(
            occupancy_full_fingerprint(&state.derived.occupancy),
            reference
        );

        // 已经布局，不能串行回退。空记录的桶也有交付义务。
        for empty in [false, true] {
            if empty {
                state.committed.live_order.clear();
                state.rebuild_occupancy_index().unwrap();
            }
            let expected = occupancy_full_fingerprint(&state.derived.occupancy);
            let groups = OccupancyGroups::new(
                state.derived.occupancy.buckets.len(),
                pool.dispatch_threads(),
            );
            assert!(groups.count > 1);
            for missing in [0, groups.count - 1] {
                let failed = pool.install(|| {
                    SKIP_BUCKET_GROUP.set(Some(missing));
                    let result = state.rebuild_occupancy_index_with(Some(pool));
                    SKIP_BUCKET_GROUP.set(None);
                    result
                });
                assert_eq!(failed, Err(StepError::OccupancyIntervalIncomplete));
                assert!(!state.occupancy_current());
                assert_eq!(state.derived.occupancy.ahead_epoch, 0);
                state.rebuild_occupancy_index_with(Some(pool)).unwrap();
                assert_eq!(
                    occupancy_full_fingerprint(&state.derived.occupancy),
                    expected
                );
            }
        }
    }

    #[test]
    fn bucket_partition_omits_empty_tail_slots() {
        for threads in [4, crate::kernel::config::MAX_SUPPORTED_WORKERS as usize] {
            let limit = threads * OCCUPANCY_PARTS_PER_THREAD;
            assert_eq!(OccupancyGroups::new(limit, threads).count, limit);
            for buckets in 0..260 {
                let layout = OccupancyGroups::new(buckets, threads);
                assert_eq!(layout.count, buckets.div_ceil(layout.span));
                assert!(layout.count <= limit);
            }
        }
    }

    fn install_fixture(
        revision: std::sync::Arc<laneflow_static_network::SharedNetworkRevision>,
        config: crate::WorldConfig,
    ) -> Result<crate::TrafficWorld, crate::InstallError> {
        let origin = *revision.canonical_origin();
        crate::TrafficWorld::install(crate::WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: std::sync::Arc::clone(&revision),
            config,
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: crate::CommittedNetworkSource::Published {
                reference: crate::PublishedLfcaReference::new(
                    "fixture://in-process",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .expect("non-empty fixture key"),
            },
            world_id: crate::WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        })
    }

    const FULL_SPATIAL: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
    );

    fn edge_for_length(world: &TrafficWorld, length: u32) -> LaneEdgeOrdinal {
        let index = world
            .traffic()
            .lane_lengths_millimetres()
            .iter()
            .position(|actual| *actual == length)
            .expect("fixture lane length");
        LaneEdgeOrdinal::from_raw(u32::try_from(index).expect("ordinal"))
    }

    fn register_full_spatial_route(world: &mut TrafficWorld) -> crate::RouteHandle {
        world
            .register_route(RouteRegisterInput::new(vec![
                edge_for_length(world, 10_000),
                edge_for_length(world, 8_000),
                edge_for_length(world, 12_000),
            ]))
            .expect("register full-spatial route")
    }

    pub(super) fn compile_revision(
        configure: impl FnOnce(&mut SyntheticModuleBuilder),
    ) -> Arc<SharedNetworkRevision> {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let header = SourceModuleHeader::new(
            SourceModuleHeaderInput {
                vehicle_design: laneflow_compiler::road_editing::NetworkVehicleDesign::PASSENGER,
                authoring_namespace_id: "city/occupancy-index",
                source_document_key: "occupancy-index.document",
                generator_build_id: "git:0123456789abcdef",
                parameters_and_inputs_digest: [0x11; 32],
                frontend_options_digest: [0x22; 32],
                random_seed: Some(42),
                provenance: "repository:laneflow",
            },
            &limits,
        )
        .expect("source header");
        let mut module = SyntheticModuleBuilder::new(header, &limits).expect("synthetic module");
        configure(&mut module);
        let mut unit = CompilationUnitBuilder::new(limits);
        unit.add_synthetic_module(module.finish().expect("finished module"))
            .expect("compilation module");
        let output = Compiler::new()
            .compile(unit.build().expect("compilation unit"))
            .expect("compiled output");
        let provenance = PortableEmissionProvenance::try_new("laneflow-occupancy-index-v1")
            .expect("portable provenance");
        let candidate = emit_portable_candidate(
            &output,
            &provenance,
            FormatLimits::HARD,
            PortableDiffBase::Genesis,
        )
        .expect("portable candidate");
        let checked = check_post_emission_bundle(
            candidate.canonical_artifact().bytes(),
            candidate.source_map().bytes(),
            candidate.semantic_diff().bytes(),
            candidate.expected_semantic_diff_base(),
            FormatLimits::HARD,
        )
        .expect("post-emission checked bundle");
        build_shared_network_revision(
            checked.canonical_network_input(),
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::Omit,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .expect("shared network revision")
    }

    pub(super) fn add_car_profile(module: &mut SyntheticModuleBuilder) {
        module
            .add_participant_class(ParticipantClassInput {
                participant_class_key: "road-user",
                extends: None,
            })
            .expect("class");
    }

    fn two_edge_revision() -> Arc<SharedNetworkRevision> {
        compile_revision(|module| {
            add_car_profile(module);
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "stem",
                    length_meters: 20.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[laneflow_compiler::LaneEdgeReference::local("tail")],
                })
                .expect("stem")
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "tail",
                    length_meters: 20.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[],
                })
                .expect("tail");
        })
    }

    fn loop_revision() -> Arc<SharedNetworkRevision> {
        compile_revision(|module| {
            add_car_profile(module);
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "loop-a",
                    length_meters: 20.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[laneflow_compiler::LaneEdgeReference::local("loop-b")],
                })
                .expect("a")
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "loop-b",
                    length_meters: 20.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[laneflow_compiler::LaneEdgeReference::local("loop-a")],
                })
                .expect("b");
        })
    }

    fn index_gap(world: &TrafficWorld, state: &VehicleState) -> Option<i64> {
        let lengths = world
            .state
            .binding
            .revision
            .traffic()
            .lane_lengths_millimetres();
        let edges = world.route_edges(state.route).unwrap();
        world.state.leader_bumper_gap(state, edges, lengths)
    }

    fn assert_index_matches_scan(world: &TrafficWorld) {
        let lengths = world
            .state
            .binding
            .revision
            .traffic()
            .lane_lengths_millimetres();
        for handle in world.state.committed.live_order.iter().copied() {
            let Some(state) = world.state.vehicle_state(handle) else {
                continue;
            };
            if state.status != VehicleStatus::Active {
                continue;
            }
            let Some(edges) = world.route_edges(state.route) else {
                continue;
            };
            let cursor = usize::try_from(state.route_edge_index).unwrap();
            let horizon = world.state.leader_query_horizon_for(&state);
            let indexed = world.state.derived.occupancy.leader_gap(
                state.handle,
                edges,
                cursor,
                state.progress_mm,
                lengths,
                horizon,
            );
            let scanned = world.state.leader_bumper_gap_scan(&state, edges, lengths);
            let wrapped = world.state.leader_bumper_gap(&state, edges, lengths);
            assert_eq!(
                indexed, scanned,
                "occupancy index gap must match scan-within-horizon for {handle:?}"
            );
            assert_eq!(
                wrapped, indexed,
                "leader_bumper_gap must use the occupancy index for {handle:?}"
            );
        }
    }

    fn active_count(world: &TrafficWorld) -> u64 {
        world
            .state
            .committed
            .live_order
            .iter()
            .copied()
            .filter(|handle| {
                world
                    .state
                    .vehicle_state(*handle)
                    .is_some_and(|state| state.status == VehicleStatus::Active)
            })
            .count() as u64
    }

    pub(crate) fn zero_progress_merge_fixture() -> (TrafficWorld, VehicleHandle, VehicleHandle) {
        let revision = compile_revision(|module| {
            add_car_profile(module);
            for (key, length) in [("left", 10.0), ("right", 11.0)] {
                module
                    .add_lane_edge(LaneEdgeInput {
                        lane_edge_key: key,
                        length_meters: length,
                        speed_limit_meters_per_second: 10.0,
                        successors: &[laneflow_compiler::LaneEdgeReference::local("shared")],
                    })
                    .unwrap();
            }
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "shared",
                    length_meters: 12.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[],
                })
                .unwrap();
        });
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 16,
            })
            .expect("有效的交通配置"),
        )
        .unwrap();
        let left = edge_for_length(&world, 10_000);
        let right = edge_for_length(&world, 11_000);
        let shared = edge_for_length(&world, 12_000);
        let follower_route = world
            .register_route(RouteRegisterInput::new(vec![left, shared]))
            .unwrap();
        let leader_route = world
            .register_route(RouteRegisterInput::new(vec![right, shared]))
            .unwrap();
        let profile = VehicleProfileOrdinal::from_raw(0);
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(profile, follower_route, 0, 9_998, 3_000)
                    .with_open_entrance(),
            )
            .unwrap();
        let leader = world
            .state
            .place_existing_active_vehicle(
                VehicleSpawnInput::new(profile, leader_route, 1, 0, 4_000).with_open_entrance(),
            )
            .unwrap();
        world.state.rebuild_occupancy_index().unwrap();
        (world, follower, leader)
    }

    #[test]
    fn current_occupancy_tracks_step_slot_reuse_generation_and_failed_rebuild() {
        fn matches_fresh(world: &mut TrafficWorld) {
            world.state.ensure_current_occupancy().unwrap();
            let (fresh, _) = world
                .state
                .build_occupancy_index_for(world.state.binding.revision.as_ref(), &[])
                .unwrap();
            assert!(
                world.state.derived.occupancy.same_layout(&fresh),
                "incremental occupancy diverged from a fresh rebuild"
            );
        }
        let (mut world, first, _) = zero_progress_merge_fixture();
        matches_fresh(&mut world);
        world.step(TickInput::new(16)).unwrap();
        matches_fresh(&mut world);
        let old = world.vehicle(first).unwrap();
        world.despawn_vehicle(first).unwrap();
        let new = world
            .spawn_vehicle(
                VehicleSpawnInput::new(old.profile, old.route, 0, 1_000, 0).with_open_entrance(),
            )
            .unwrap();
        assert_eq!(new.index(), first.index());
        assert_ne!(new.generation(), first.generation());
        matches_fresh(&mut world);
        world.state.binding.world_generation =
            world.state.binding.world_generation.checked_next().unwrap();
        matches_fresh(&mut world);
        let valid = world.vehicle(new).unwrap();
        world
            .state
            .committed
            .vehicles
            .slot_mut(new.index() as usize)
            .state
            .as_mut()
            .unwrap()
            .route_edge_index = u32::MAX;
        assert!(world.state.rebuild_occupancy_index().is_err());
        assert!(world.state.derived.occupancy.source.is_none());
        world
            .state
            .committed
            .vehicles
            .slot_mut(new.index() as usize)
            .state = Some(valid);
        matches_fresh(&mut world);
    }

    #[test]
    fn merged_zero_progress_front_is_visible_to_the_other_incoming_branch() {
        let (world, follower, _) = zero_progress_merge_fixture();
        let state = world.state.vehicle_state(follower).unwrap();
        let lengths = world.traffic().lane_lengths_millimetres();
        let edges = world.route_edges(state.route()).unwrap();
        assert_eq!(index_gap(&world, &state), Some(2));
        assert_eq!(
            world.state.leader_bumper_gap_scan(&state, edges, lengths),
            Some(2)
        );
    }

    #[test]
    fn merged_zero_progress_front_prevents_next_tick_shared_edge_overlap() {
        let (mut world, follower, leader) = zero_progress_merge_fixture();
        world.step(TickInput::new(16)).unwrap();
        let follower = world.state.vehicle_state(follower).unwrap();
        let leader = world.state.vehicle_state(leader).unwrap();
        assert_eq!(
            follower.route_edge_index(),
            0,
            "follower entered the occupied shared edge: {follower:?}; leader={leader:?}"
        );
        assert_index_matches_scan(&world);
    }

    #[test]
    fn unaligned_body_span_fits_planned_record_limit() {
        assert_eq!(max_records_per_vehicle(), 1_281);
        assert_eq!(occupancy_record_limit(1), 1_281);
    }

    #[test]
    fn occupancy_record_limit_fits_suffix_u32_slots() {
        let per_vehicle = max_records_per_vehicle();
        let max_uncapped_vehicles = SUFFIX_INDEX_LIMIT / per_vehicle;
        let max_uncapped = u32::try_from(max_uncapped_vehicles).expect("fits u32");
        assert_eq!(
            occupancy_record_limit(max_uncapped),
            max_uncapped_vehicles.saturating_mul(per_vehicle)
        );
        assert_eq!(
            occupancy_record_limit(max_uncapped.saturating_add(1)),
            SUFFIX_INDEX_LIMIT
        );
        assert_eq!(occupancy_record_limit(u32::MAX), SUFFIX_INDEX_LIMIT);
    }

    #[test]
    fn try_reserve_len_grows_from_spare_capacity() {
        let mut values = Vec::<u32>::with_capacity(4);
        values.push(1);
        assert!(values.len() < values.capacity());
        let needed = values.capacity() + 1;
        try_reserve_len(&mut values, needed).expect("reserve relative to len");
        assert!(
            values.capacity() >= needed,
            "capacity={} needed={needed}",
            values.capacity()
        );
        assert_eq!(values.len(), 1);
    }

    #[test]
    fn touching_vehicle_uses_closed_endpoints_and_stable_update_order() {
        let edge = LaneEdgeOrdinal::from_raw(0);
        let record = |slot, update_sequence, lo_mm, hi_mm| OccupancyRecord {
            vehicle: VehicleHandle::new(slot, 0),
            bucket: OccupancyBucketOrdinal::from_edge(edge),
            update_sequence,
            lo_mm,
            hi_mm,
            speed_mm_s: 0,
        };
        let records = [
            record(3, 0, 5, 15),
            record(1, 1, 5, 15),
            record(2, 2, 10, 13),
            record(5, 3, 20, 20),
        ];
        let (mut index, mut scratch) = OccupancyIndex::with_capacity(1, 0);
        index.rebuild_from_pending(&mut scratch, &records, 1);
        for (range, expected) in [
            ([0, 4], None),
            ([0, 5], Some(records[0].vehicle)),
            ([11, 12], Some(records[0].vehicle)),
            ([15, 15], Some(records[0].vehicle)),
            ([16, 19], None),
            ([20, 20], Some(records[3].vehicle)),
        ] {
            assert_eq!(index.touching_vehicle(edge, range), expected);
        }
    }

    #[test]
    fn restored_bucket_overlap_matches_pairwise_admission_for_points_and_repeated_owners() {
        use crate::kernel::tables::admission_intervals_overlap;
        let mut choices = Vec::new();
        for vehicle in 0..2 {
            for lo_mm in 0..=2 {
                for hi_mm in lo_mm..=2 {
                    choices.push(OccupancyRecord {
                        vehicle: VehicleHandle::new(vehicle, 0),
                        update_sequence: vehicle,
                        lo_mm,
                        hi_mm,
                        ..OccupancyRecord::PLACEHOLDER
                    });
                }
            }
        }
        let (mut index, mut scratch) = OccupancyIndex::with_capacity(1, 0);
        for &a in &choices {
            for &b in &choices {
                for &c in &choices {
                    let overlap = [(a, b), (a, c), (b, c)].iter().any(|(left, right)| {
                        left.vehicle != right.vehicle
                            && admission_intervals_overlap(
                                left.lo_mm,
                                left.hi_mm,
                                right.lo_mm,
                                right.hi_mm,
                            )
                    });
                    index.rebuild_from_pending(&mut scratch, &[a, b, c], 1);
                    assert_eq!(
                        index.overlapping_vehicle().is_some(),
                        overlap,
                        "{a:?} {b:?} {c:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn inserting_one_lane_does_not_move_other_lanes() {
        fn record(
            edge: LaneEdgeOrdinal,
            vehicle: u32,
            lo_mm: u32,
            hi_mm: u32,
            update_sequence: u32,
        ) -> OccupancyRecord {
            OccupancyRecord {
                vehicle: VehicleHandle::new(vehicle, 0),
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm,
                hi_mm,
                update_sequence,
                speed_mm_s: 0,
            }
        }

        let early = LaneEdgeOrdinal::from_raw(0);
        let late = LaneEdgeOrdinal::from_raw(5);
        let farther = LaneEdgeOrdinal::from_raw(7);
        let (mut index, mut scratch) = OccupancyIndex::with_capacity(8, 0);
        let mut pending = vec![
            record(late, 1, 1_000, 2_000, 0),
            record(early, 2, 0, 500, 1),
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 8);
        // CSR：插入只搬动被插入的边；其他边的内容不变。
        let lane = |index: &OccupancyIndex, edge: usize| {
            let bucket = index.buckets.get(edge).expect("lane");
            (bucket.records.to_vec(), bucket.suffix.to_vec())
        };
        let late_before = lane(&index, 5);
        let added_early = record(early, 3, 800, 1_200, 2);
        assert!(
            index
                .reserve_insert_slots(&[added_early])
                .expect("reserve the touched lane")
        );
        assert_eq!(lane(&index, 5), late_before);
        index.insert_reserved_record(added_early);
        assert_eq!(lane(&index, 5), late_before);
        let early_before = lane(&index, 0);
        let added_far = record(farther, 4, 100, 400, 3);
        assert!(
            index
                .reserve_insert_slots(&[added_far])
                .expect("reserve the farther lane")
        );
        index.insert_reserved_record(added_far);
        assert_eq!(lane(&index, 0), early_before);
        assert_eq!(lane(&index, 5), late_before);
        let summed = index
            .buckets
            .iter()
            .map(|bucket| bucket.records.len())
            .sum::<usize>();
        assert_eq!(
            index.records_len(),
            summed,
            "cached record total must match the buckets after inserts"
        );
        pending.push(added_early);
        pending.push(added_far);
        let (mut fresh, mut fresh_scratch) = OccupancyIndex::with_capacity(8, 0);
        fresh.rebuild_from_pending(&mut fresh_scratch, &pending, 8);
        assert_eq!(fresh.records_len(), pending.len());
        assert!(
            index.same_layout(&fresh),
            "bucket insert must match a full rebuild"
        );
    }

    #[test]
    fn repeated_inserts_into_one_lane_match_a_full_rebuild() {
        fn record(edge: u32, vehicle: u32, lo_mm: u32, hi_mm: u32) -> OccupancyRecord {
            OccupancyRecord {
                vehicle: VehicleHandle::new(vehicle, 0),
                bucket: OccupancyBucketOrdinal::from_edge(LaneEdgeOrdinal::from_raw(edge)),
                lo_mm,
                hi_mm,
                update_sequence: vehicle,
                speed_mm_s: 0,
            }
        }

        let (mut index, mut scratch) = OccupancyIndex::with_capacity(4, 0);
        let mut pending = vec![
            record(0, 1, 0, 400),
            record(1, 2, 100, 900),
            record(1, 3, 1_000, 1_500),
            record(3, 4, 50, 300),
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 4);
        // 一批里同一条中间边两条、末边一条：中间边搬到列尾一次，第二条直接在列尾插入；
        // 随后末边已不在列尾，再搬一次。
        let mut batch = [
            record(1, 5, 500, 950),
            record(1, 6, 20, 80),
            record(3, 7, 400, 700),
        ];
        assert!(index.reserve_insert_slots(&batch).expect("reserve"));
        let capacity = index.records_capacity();
        index.insert_reserved_records(&mut batch);
        assert_eq!(
            index.records_capacity(),
            capacity,
            "inserts must not reallocate"
        );
        // 再插一条到当前列尾的边，不应再搬动。
        let mut tail = [record(3, 8, 800, 900)];
        assert!(index.reserve_insert_slots(&tail).expect("reserve tail"));
        index.insert_reserved_records(&mut tail);
        pending.extend(batch);
        pending.extend(tail);
        let (mut fresh, mut fresh_scratch) = OccupancyIndex::with_capacity(4, 0);
        fresh.rebuild_from_pending(&mut fresh_scratch, &pending, 4);
        assert_eq!(index.records_len(), pending.len());
        assert!(
            index.same_layout(&fresh),
            "inserts must match a full rebuild"
        );
        // 重建后紧密铺放，不保留搬动留下的空区间。
        index.rebuild_from_pending(&mut scratch, &pending, 4);
        assert_eq!(index.buckets.records.len(), pending.len());
        assert!(index.same_layout(&fresh));
    }

    #[test]
    fn alternating_inserts_stop_before_stale_rows_outgrow_live_rows() {
        fn record(edge: u32, vehicle: u32) -> OccupancyRecord {
            OccupancyRecord {
                vehicle: VehicleHandle::new(vehicle, 0),
                bucket: OccupancyBucketOrdinal::from_edge(LaneEdgeOrdinal::from_raw(edge)),
                lo_mm: vehicle * 10,
                hi_mm: vehicle * 10 + 5,
                update_sequence: vehicle,
                speed_mm_s: 0,
            }
        }

        let (mut index, mut scratch) = OccupancyIndex::with_capacity(2, 0);
        let mut pending = vec![record(0, 0), record(1, 1)];
        index.rebuild_from_pending(&mut scratch, &pending, 2);
        // 两拍之间交替往两条边生成：每次都把整条边搬到列尾。
        let mut vehicle = 2;
        loop {
            let mut one = [record(vehicle % 2, vehicle)];
            if !index.reserve_insert_slots(&one).expect("reserve") {
                break;
            }
            index.insert_reserved_records(&mut one);
            pending.extend(one);
            let live = index.records_len();
            assert!(
                index.buckets.records.len() <= 2 * live.max(2),
                "stale rows stay bounded by live rows"
            );
            vehicle += 1;
            assert!(vehicle < 1_000, "incremental inserts must stop");
        }
        let (mut fresh, mut fresh_scratch) = OccupancyIndex::with_capacity(2, 0);
        fresh.rebuild_from_pending(&mut fresh_scratch, &pending, 2);
        assert!(index.same_layout(&fresh));
        // 重建收回旧区间后增量插入恢复。
        index.rebuild_from_pending(&mut scratch, &pending, 2);
        assert_eq!(index.buckets.records.len(), pending.len());
        assert!(
            index
                .reserve_insert_slots(&[record(vehicle % 2, vehicle)])
                .expect("reserve")
        );
    }

    #[test]
    fn interleaved_inserts_move_each_lane_once() {
        fn record(edge: u32, vehicle: u32, lo_mm: u32, hi_mm: u32) -> OccupancyRecord {
            OccupancyRecord {
                vehicle: VehicleHandle::new(vehicle, 0),
                bucket: OccupancyBucketOrdinal::from_edge(LaneEdgeOrdinal::from_raw(edge)),
                lo_mm,
                hi_mm,
                update_sequence: vehicle,
                speed_mm_s: 0,
            }
        }

        let (mut index, mut scratch) = OccupancyIndex::with_capacity(3, 0);
        let mut pending = vec![
            record(0, 1, 0, 400),
            record(0, 2, 500, 900),
            record(1, 3, 100, 300),
            record(2, 4, 50, 300),
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 3);
        // 短环路线上一辆车按路线顺序覆盖 A、B、A：两条边都不在列尾。
        let mut batch = [
            record(0, 5, 1_000, 1_200),
            record(1, 5, 0, 50),
            record(0, 5, 1_300, 1_400),
        ];
        assert!(index.reserve_insert_slots(&batch).expect("reserve"));
        let before = index.buckets.records.len();
        index.insert_reserved_records(&mut batch);
        // 预留上界：A 搬一次（2）加两条新记录，B 搬一次（1）加一条。
        assert_eq!(index.buckets.records.len() - before, 2 + 2 + 1 + 1);
        pending.extend(batch);
        let (mut fresh, mut fresh_scratch) = OccupancyIndex::with_capacity(3, 0);
        fresh.rebuild_from_pending(&mut fresh_scratch, &pending, 3);
        assert_eq!(index.records_len(), pending.len());
        assert!(
            index.same_layout(&fresh),
            "interleaved inserts must match a full rebuild"
        );
    }

    #[test]
    fn skipping_min_lo_self_stays_constant_time() {
        let current = LaneEdgeOrdinal::from_raw(0);
        let later = LaneEdgeOrdinal::from_raw(1);
        let follower = VehicleHandle::new(0, 0);
        let mut pending = vec![OccupancyRecord {
            vehicle: follower,
            bucket: OccupancyBucketOrdinal::from_edge(current),
            lo_mm: 0,
            hi_mm: 1_000,
            update_sequence: 0,
            speed_mm_s: 0,
        }];
        for index in 1..=32_u32 {
            pending.push(OccupancyRecord {
                vehicle: VehicleHandle::new(index, 0),
                bucket: OccupancyBucketOrdinal::from_edge(current),
                lo_mm: 1_000 * index,
                hi_mm: 1_000 * index + 500,
                update_sequence: index,
                speed_mm_s: 0,
            });
        }
        let (mut occupancy, mut scratch) = OccupancyIndex::with_capacity(2, 40);
        occupancy.rebuild_from_pending(&mut scratch, &pending, 2);
        occupancy.reset_inspections();
        let lengths = [40_000, 10_000];
        let edges = [current, later, current];
        let gap = occupancy.leader_gap(
            follower,
            &edges,
            0,
            1_000,
            &lengths,
            LeaderQueryHorizon::UNBOUNDED,
        );
        assert_eq!(gap, Some(0));
        let inspections = occupancy.inspections();
        assert!(
            inspections <= 8,
            "skipping the min-lo self record must stay O(1), inspections={inspections}"
        );
    }

    #[test]
    fn nearest_ahead_skips_self_and_uses_rear_bumper() {
        let edge = LaneEdgeOrdinal::from_raw(0);
        let follower = VehicleHandle::new(0, 0);
        let leader = VehicleHandle::new(1, 0);
        let (mut index, mut scratch) = OccupancyIndex::with_capacity(1, 2);
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 0,
                hi_mm: 1_000,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: leader,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 6_000,
                hi_mm: 8_000,
                update_sequence: 1,
                speed_mm_s: 0,
            },
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 1);
        let gap = index.leader_gap(
            follower,
            &[edge],
            0,
            1_000,
            &[10_000],
            LeaderQueryHorizon::UNBOUNDED,
        );
        assert_eq!(gap, Some(5_000));
    }

    #[test]
    fn overlapping_records_use_smallest_rear_bumper() {
        let edge = LaneEdgeOrdinal::from_raw(0);
        let follower = VehicleHandle::new(0, 0);
        let short = VehicleHandle::new(1, 0);
        let mid = VehicleHandle::new(2, 0);
        let long = VehicleHandle::new(3, 0);
        let (mut index, mut scratch) = OccupancyIndex::with_capacity(1, 4);
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 0,
                hi_mm: 1_000,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: short,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 5_000,
                hi_mm: 7_000,
                update_sequence: 1,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: mid,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 6_000,
                hi_mm: 7_500,
                update_sequence: 2,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: long,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 2_000,
                hi_mm: 8_000,
                update_sequence: 3,
                speed_mm_s: 0,
            },
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 1);
        let gap = index.leader_gap(
            follower,
            &[edge],
            0,
            1_000,
            &[10_000],
            LeaderQueryHorizon::UNBOUNDED,
        );
        assert_eq!(gap, Some(1_000));
    }

    #[test]
    fn overlapping_downstream_records_use_smallest_rear_bumper() {
        let first = LaneEdgeOrdinal::from_raw(0);
        let second = LaneEdgeOrdinal::from_raw(1);
        let follower = VehicleHandle::new(0, 0);
        let short = VehicleHandle::new(1, 0);
        let long = VehicleHandle::new(2, 0);
        let (mut index, mut scratch) = OccupancyIndex::with_capacity(2, 3);
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(first),
                lo_mm: 8_000,
                hi_mm: 9_000,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: short,
                bucket: OccupancyBucketOrdinal::from_edge(second),
                lo_mm: 5_000,
                hi_mm: 7_000,
                update_sequence: 1,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: long,
                bucket: OccupancyBucketOrdinal::from_edge(second),
                lo_mm: 2_000,
                hi_mm: 8_000,
                update_sequence: 2,
                speed_mm_s: 0,
            },
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 2);
        let lengths = [10_000, 10_000];
        let edges = [first, second];
        let gap = index.leader_gap(
            follower,
            &edges,
            0,
            9_000,
            &lengths,
            LeaderQueryHorizon::UNBOUNDED,
        );
        assert_eq!(
            gap,
            remaining_along_route_i64(&lengths, &edges, 0, 9_000, 1, 2_000)
        );
    }

    #[test]
    fn later_occurrence_uses_front_most_record() {
        let first = LaneEdgeOrdinal::from_raw(0);
        let second = LaneEdgeOrdinal::from_raw(1);
        let follower = VehicleHandle::new(0, 0);
        let leader = VehicleHandle::new(1, 0);
        let (mut index, mut scratch) = OccupancyIndex::with_capacity(2, 2);
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(first),
                lo_mm: 8_000,
                hi_mm: 9_000,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: leader,
                bucket: OccupancyBucketOrdinal::from_edge(second),
                lo_mm: 500,
                hi_mm: 1_500,
                update_sequence: 1,
                speed_mm_s: 0,
            },
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 2);
        let lengths = [10_000, 5_000];
        let edges = [first, second];
        let gap = index.leader_gap(
            follower,
            &edges,
            0,
            9_000,
            &lengths,
            LeaderQueryHorizon::UNBOUNDED,
        );
        assert_eq!(
            gap,
            remaining_along_route_i64(&lengths, &edges, 0, 9_000, 1, 500)
        );
    }

    #[test]
    fn full_spatial_follower_matches_scan_oracle() {
        let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD).unwrap();
        let revision = build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .unwrap();
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .unwrap();
        let route = register_full_spatial_route(&mut world);
        let profile = world
            .state
            .binding
            .profiles
            .get(VehicleProfileOrdinal::from_raw(0))
            .unwrap();
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    1_000 + profile.length_mm() + profile.min_gap_mm() + 2_000,
                    0,
                )
                .with_open_entrance(),
            )
            .unwrap();
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        assert_index_matches_scan(&world);
        world.step(TickInput::new(100)).unwrap();
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        assert_index_matches_scan(&world);
    }

    #[test]
    fn empty_and_solo_vehicle_have_no_leader() {
        let revision = two_edge_revision();
        let stem = LaneEdgeOrdinal::from_raw(0);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        world.step(TickInput::new(100)).unwrap();
        let route = world
            .register_route(RouteRegisterInput::new(vec![stem]))
            .expect("route");
        let solo = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("solo");
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let state = world.state.vehicle_state(solo).unwrap();
        assert_eq!(index_gap(&world, &state), None);
        assert_index_matches_scan(&world);
    }

    #[test]
    fn vehicle_behind_on_current_edge_is_not_leader() {
        let revision = two_edge_revision();
        let stem = LaneEdgeOrdinal::from_raw(0);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let route = world
            .register_route(RouteRegisterInput::new(vec![stem]))
            .expect("route");
        let profile = world
            .state
            .binding
            .profiles
            .get(VehicleProfileOrdinal::from_raw(0))
            .unwrap();
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("behind");
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    1_000 + profile.length_mm() + profile.min_gap_mm() + 2_000,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("ahead");
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let state = world.state.vehicle_state(follower).unwrap();
        assert_eq!(index_gap(&world, &state), None);
        assert_index_matches_scan(&world);
    }

    #[test]
    fn leader_fully_on_next_edge_matches_scan() {
        let revision = two_edge_revision();
        let stem = LaneEdgeOrdinal::from_raw(0);
        let tail = LaneEdgeOrdinal::from_raw(1);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let route = world
            .register_route(RouteRegisterInput::new(vec![stem, tail]))
            .expect("route");
        let profile = world
            .state
            .binding
            .profiles
            .get(VehicleProfileOrdinal::from_raw(0))
            .unwrap();
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    1,
                    profile.length_mm() + 1_000,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("leader on tail");
        let stem_len = world
            .state
            .binding
            .revision
            .traffic()
            .lane_lengths_millimetres()[stem.index()];
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    stem_len.saturating_sub(1_000),
                    0,
                )
                .with_open_entrance(),
            )
            .expect("follower on stem");
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        assert_index_matches_scan(&world);
        let state = world.state.vehicle_state(follower).unwrap();
        let gap = index_gap(&world, &state).expect("next-edge leader inside bumper window");
        assert!(gap > 0, "next-edge rear bumper must be ahead, gap={gap}");
    }

    #[test]
    fn cycle_wrap_uses_later_occurrence_of_vehicle_behind() {
        let revision = loop_revision();
        let a = LaneEdgeOrdinal::from_raw(0);
        let b = LaneEdgeOrdinal::from_raw(1);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let route = world
            .register_route(RouteRegisterInput::new(vec![a, b, a]))
            .expect("route");
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("physically behind");
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 9_000, 0)
                    .with_open_entrance(),
            )
            .expect("near end of first a");
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        assert_index_matches_scan(&world);
        let state = world.state.vehicle_state(follower).unwrap();
        assert_eq!(
            index_gap(&world, &state),
            None,
            "wrap gap is tens of metres, beyond rest bumper_gap_horizon"
        );
        let lengths = world
            .state
            .binding
            .revision
            .traffic()
            .lane_lengths_millimetres();
        let edges = world.route_edges(state.route).unwrap();
        let cursor = usize::try_from(state.route_edge_index).unwrap();
        let unbounded = world.state.derived.occupancy.leader_gap(
            state.handle,
            edges,
            cursor,
            state.progress_mm,
            lengths,
            LeaderQueryHorizon::UNBOUNDED,
        );
        let gap = unbounded.expect("wrap-around leader without bumper filter");
        assert!(
            gap > 20_000,
            "leader behind on the current occurrence must be found via the next a, gap={gap}"
        );
    }

    #[test]
    fn route_edge_occurrence_capacity_counts_repeats_and_releases_only_on_success() {
        let revision = loop_revision();
        let a = LaneEdgeOrdinal::from_raw(0);
        let b = LaneEdgeOrdinal::from_raw(1);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 3,
                route_conflict_occurrence_capacity: 3,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");

        let route = world
            .register_route(RouteRegisterInput::new(vec![a, b, a]))
            .expect("three occurrences exactly fill capacity");
        assert_eq!(world.state.committed.live_route_count, 1);
        assert_eq!(world.state.committed.live_route_edge_occurrence_count, 3);
        let route_slots = world.state.committed.routes.len();

        assert_eq!(
            world
                .register_route(RouteRegisterInput::new(vec![a]))
                .unwrap_err(),
            RouteError::EdgeOccurrenceCapacityExceeded
        );
        assert_eq!(world.state.committed.live_route_count, 1);
        assert_eq!(world.state.committed.live_route_edge_occurrence_count, 3);
        assert_eq!(world.state.committed.routes.len(), route_slots);

        world
            .remove_route(route)
            .expect("unused route releases all occurrences");
        assert_eq!(world.state.committed.live_route_count, 0);
        assert_eq!(world.state.committed.live_route_edge_occurrence_count, 0);

        let route = world
            .register_route(RouteRegisterInput::new(vec![a, b, a]))
            .expect("released capacity can be reused");
        let vehicle = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("spawn");
        assert_eq!(
            world.remove_route(route).unwrap_err(),
            RouteError::InUse { vehicle, route }
        );
        assert_eq!(world.state.committed.live_route_edge_occurrence_count, 3);
        assert_eq!(
            world
                .register_route(RouteRegisterInput::new(vec![a]))
                .unwrap_err(),
            RouteError::EdgeOccurrenceCapacityExceeded
        );
    }

    #[test]
    fn route_compilation_allocation_failure_leaves_world_unchanged() {
        let revision = loop_revision();
        let a = LaneEdgeOrdinal::from_raw(0);
        let b = LaneEdgeOrdinal::from_raw(1);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 3,
                route_conflict_occurrence_capacity: 3,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");

        for successful_reservations in [0, 5] {
            let result = with_route_allocation_failure_after(successful_reservations, || {
                world.register_route(RouteRegisterInput::new(vec![a, b, a]))
            });
            assert_eq!(result.unwrap_err(), RouteError::AllocationFailed);
            assert_eq!(world.state.committed.live_route_count, 0);
            assert_eq!(world.state.committed.live_route_edge_occurrence_count, 0);
            assert!(world.state.committed.routes.is_empty());
            assert!(world.state.committed.free_routes.is_empty());
        }

        let route = world
            .register_route(RouteRegisterInput::new(vec![a, b, a]))
            .expect("failpoint reset leaves world reusable");
        assert_eq!(world.route_edges(route), Some([a, b, a].as_slice()));
        assert_eq!(world.state.committed.live_route_count, 1);
        assert_eq!(world.state.committed.live_route_edge_occurrence_count, 3);
    }

    #[test]
    fn route_registration_preflight_has_stable_error_priority() {
        let revision = loop_revision();
        let a = LaneEdgeOrdinal::from_raw(0);
        let mut no_route_slots = install_fixture(
            Arc::clone(&revision),
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 0,
                route_edge_occurrence_capacity: 0,
                route_conflict_occurrence_capacity: 0,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");

        assert_eq!(
            no_route_slots
                .register_route(RouteRegisterInput::new(Vec::new()))
                .unwrap_err(),
            RouteError::EmptySequence
        );
        assert_eq!(
            no_route_slots
                .register_route(RouteRegisterInput::new(vec![a]))
                .unwrap_err(),
            RouteError::CapacityExceeded
        );

        let mut no_occurrences = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 1,
                route_edge_occurrence_capacity: 0,
                route_conflict_occurrence_capacity: 0,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        assert_eq!(
            no_occurrences
                .register_route(RouteRegisterInput::new(vec![a]))
                .unwrap_err(),
            RouteError::EdgeOccurrenceCapacityExceeded
        );
        assert_eq!(no_occurrences.state.committed.live_route_count, 0);
        assert_eq!(
            no_occurrences
                .state
                .committed
                .live_route_edge_occurrence_count,
            0
        );
        assert!(no_occurrences.state.committed.routes.is_empty());

        let mut overflow = install_fixture(
            loop_revision(),
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 1,
                route_edge_occurrence_capacity: u64::MAX,
                route_conflict_occurrence_capacity: u64::MAX,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        overflow.state.committed.live_route_edge_occurrence_count = u64::MAX;
        assert_eq!(
            overflow
                .register_route(RouteRegisterInput::new(vec![a]))
                .unwrap_err(),
            RouteError::EdgeOccurrenceCapacityExceeded
        );
        assert_eq!(overflow.state.committed.live_route_count, 0);
        assert_eq!(
            overflow.state.committed.live_route_edge_occurrence_count,
            u64::MAX
        );
        assert!(overflow.state.committed.routes.is_empty());
    }

    #[test]
    fn parked_and_completed_are_not_leaders() {
        let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD).unwrap();
        let revision = build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .unwrap();
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .unwrap();
        let route = register_full_spatial_route(&mut world);
        world.state.committed.routes[route.index() as usize]
            .compiled
            .as_mut()
            .expect("route")
            .waiting
            .clear();
        let profile = world
            .state
            .binding
            .profiles
            .get(VehicleProfileOrdinal::from_raw(0))
            .unwrap();
        let _parked = world
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    1_000 + profile.length_mm() + profile.min_gap_mm() + 2_000,
                ),
                ParkingTarget::ExplicitSpace(ParkingSpaceOrdinal::from_raw(0)),
            )
            .unwrap()
            .vehicle;
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let follower_state = world.state.vehicle_state(follower).unwrap();
        assert_eq!(index_gap(&world, &follower_state), None);
        assert_index_matches_scan(&world);

        let revision = two_edge_revision();
        let stem = LaneEdgeOrdinal::from_raw(0);
        let tail = LaneEdgeOrdinal::from_raw(1);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let route = world
            .register_route(RouteRegisterInput::new(vec![stem, tail]))
            .expect("route");
        let tail_len = world
            .state
            .binding
            .revision
            .traffic()
            .lane_lengths_millimetres()[tail.index()];
        let finishing = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 1, tail_len, 0)
                    .with_open_entrance(),
            )
            .expect("at route end");
        world.step(TickInput::new(100)).unwrap();
        assert_eq!(
            world.vehicle(finishing).unwrap().status(),
            VehicleStatus::Completed
        );
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("follower");
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let follower_state = world.state.vehicle_state(follower).unwrap();
        assert_eq!(index_gap(&world, &follower_state), None);
        assert_index_matches_scan(&world);
    }

    #[test]
    fn diverge_overhang_matches_scan_and_occupancy_front_gap() {
        let revision = compile_revision(|module| {
            add_car_profile(module);
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "stem",
                    length_meters: 10.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[
                        laneflow_compiler::LaneEdgeReference::local("left"),
                        laneflow_compiler::LaneEdgeReference::local("right"),
                    ],
                })
                .expect("stem")
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "left",
                    length_meters: 20.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[],
                })
                .expect("left")
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "right",
                    length_meters: 20.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[],
                })
                .expect("right");
        });
        let traffic = revision.traffic();
        let count = traffic.lane_edge_count();
        let stem = (0..count)
            .map(LaneEdgeOrdinal::from_raw)
            .find(|edge| {
                traffic
                    .successors(*edge)
                    .is_some_and(|successors| successors.len() == 2)
            })
            .expect("stem");
        let branches = traffic.successors(stem).expect("branches");
        let left = branches[0];
        let right = branches[1];
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let leader_route = world
            .register_route(RouteRegisterInput::new(vec![stem, left]))
            .expect("left route");
        let follower_route = world
            .register_route(RouteRegisterInput::new(vec![stem, right]))
            .expect("right route");
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), leader_route, 1, 500, 0)
                    .with_open_entrance(),
            )
            .expect("leader");
        let follower = world
            .state
            .restore_unparked_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    follower_route,
                    0,
                    5_000,
                    10_000,
                )
                .with_open_entrance(),
                0,
                crate::VehicleStatus::Active,
                None,
                None,
                Default::default(),
            )
            .expect("follower");
        world
            .state
            .workspace
            .frontier_maintenance
            .note_active_source(follower);
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        assert_index_matches_scan(&world);
        let follower_state = world.state.vehicle_state(follower).unwrap();
        let leader_state = world
            .state
            .committed
            .live_order
            .iter()
            .copied()
            .find_map(|handle| {
                let state = world.state.vehicle_state(handle)?;
                (handle != follower).then_some(state)
            })
            .expect("leader state");
        let lengths = world
            .state
            .binding
            .revision
            .traffic()
            .lane_lengths_millimetres();
        let follower_edges = world.route_edges(follower_state.route).unwrap();
        let leader_edges = world.route_edges(leader_state.route).unwrap();
        let horizon = world.state.leader_query_horizon_for(&follower_state);
        let indexed = world.state.derived.occupancy.leader_gap(
            follower_state.handle,
            follower_edges,
            usize::try_from(follower_state.route_edge_index).unwrap(),
            follower_state.progress_mm,
            lengths,
            horizon,
        );
        let pair = occupancy_front_gap(
            lengths,
            follower_edges,
            usize::try_from(follower_state.route_edge_index).unwrap(),
            follower_state.progress_mm,
            leader_edges,
            usize::try_from(leader_state.route_edge_index).unwrap(),
            leader_state.progress_mm,
            leader_state.length_mm,
        );
        assert_eq!(indexed, pair);
        world.step(TickInput::new(100)).unwrap();
        let follower_after = world.vehicle(follower).unwrap();
        assert!(
            follower_after.progress_mm() < 6_000,
            "follower must not enter leader overhang, progress={}",
            follower_after.progress_mm()
        );
    }

    #[test]
    fn dense_same_edge_inspections_are_not_quadratic() {
        let revision = compile_revision(|module| {
            add_car_profile(module);
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "corridor",
                    length_meters: 400.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[],
                })
                .expect("corridor");
        });
        let edge = LaneEdgeOrdinal::from_raw(0);
        let n = 32_u32;
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: n,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let route = world
            .register_route(RouteRegisterInput::new(vec![edge]))
            .expect("route");
        let profile = world
            .state
            .binding
            .profiles
            .get(VehicleProfileOrdinal::from_raw(0))
            .unwrap();
        let spacing = profile.length_mm() + profile.min_gap_mm() + 1_000;
        for slot in 0..n {
            let progress = 5_000 + slot * spacing;
            world
                .spawn_vehicle(
                    VehicleSpawnInput::new(
                        VehicleProfileOrdinal::from_raw(0),
                        route,
                        0,
                        progress,
                        0,
                    )
                    .with_open_entrance(),
                )
                .expect("spawn");
        }
        world.step(TickInput::new(100)).unwrap();
        let n_active = active_count(&world);
        let inspections = world.state.occupancy_inspections();
        let all_pairs = n_active.saturating_mul(n_active.saturating_sub(1));
        assert_eq!(n_active, u64::from(n));
        assert!(
            inspections >= n_active.saturating_sub(1),
            "index query must inspect at least one claim per follower with a leader, inspections={inspections} n={n_active}"
        );
        assert!(
            inspections < all_pairs,
            "inspections={inspections} must be below all-pairs={all_pairs}"
        );
        assert!(
            inspections <= n_active.saturating_mul(4),
            "single-edge dense query should be near-linear, inspections={inspections} n={n_active}"
        );
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        assert_index_matches_scan(&world);
    }

    #[test]
    fn repeated_edge_prefers_nearer_occurrence() {
        let revision = loop_revision();
        let a = LaneEdgeOrdinal::from_raw(0);
        let b = LaneEdgeOrdinal::from_raw(1);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let lengths = world.traffic().lane_lengths_millimetres();
        let pred = world
            .traffic()
            .predecessors(a)
            .expect("predecessors")
            .iter()
            .copied()
            .find(|edge| lengths[edge.index()] >= 4_500)
            .expect("tail room");
        let route = world
            .register_route(RouteRegisterInput::new(vec![pred, a, b, a]))
            .expect("route");
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 1, 1_000, 0)
                    .with_open_entrance(),
            )
            .expect("rear");
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 3, 6_000, 0)
                    .with_open_entrance(),
            )
            .expect("ahead on repeated");
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        assert_index_matches_scan(&world);
    }

    #[test]
    fn short_edge_chain_does_not_grow_record_capacity_after_warmup() {
        let revision = compile_revision(|module| {
            add_car_profile(module);
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "stem",
                    length_meters: 20.0,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[laneflow_compiler::LaneEdgeReference::local("s0")],
                })
                .expect("stem");
            let keys = ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9"];
            for (index, key) in keys.iter().enumerate() {
                if index + 1 < keys.len() {
                    let next = laneflow_compiler::LaneEdgeReference::local(keys[index + 1]);
                    module
                        .add_lane_edge(LaneEdgeInput {
                            lane_edge_key: key,
                            length_meters: 1.0,
                            speed_limit_meters_per_second: 10.0,
                            successors: std::slice::from_ref(&next),
                        })
                        .expect("short");
                } else {
                    module
                        .add_lane_edge(LaneEdgeInput {
                            lane_edge_key: key,
                            length_meters: 1.0,
                            speed_limit_meters_per_second: 10.0,
                            successors: &[],
                        })
                        .expect("short tail");
                }
            }
        });
        let traffic = revision.traffic();
        let mut edges = Vec::new();
        let mut current = (0..traffic.lane_edge_count())
            .map(LaneEdgeOrdinal::from_raw)
            .find(|edge| {
                traffic
                    .successors(*edge)
                    .is_some_and(|successors| !successors.is_empty())
                    && traffic.lane_lengths_millimetres()[edge.index()] >= 20_000
            })
            .expect("stem");
        loop {
            edges.push(current);
            let Some(successors) = traffic.successors(current) else {
                break;
            };
            let Some(next) = successors.first().copied() else {
                break;
            };
            current = next;
        }
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 1,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 1_000,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let route = world
            .register_route(RouteRegisterInput::new(edges))
            .expect("route");
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 5, 500, 0)
                    .with_open_entrance(),
            )
            .expect("spawn spanning five 1 m edges");
        world.step(TickInput::new(1_000)).unwrap();
        let ceiling = occupancy_record_limit(1);
        let cap = world.state.derived.occupancy.records_capacity();
        let len = world.state.derived.occupancy.records_len();
        assert!(
            len > 4,
            "body on the 1 m chain must emit more than four occupancy records, got {len}"
        );
        assert!(
            cap >= len,
            "retained occupancy capacity must cover actual records, cap={cap} len={len}"
        );
        assert!(
            cap < ceiling,
            "first rebuild must not reserve the global envelope, cap={cap} ceiling={ceiling}"
        );
        let mut high_water = cap;
        for _ in 0..8 {
            world.step(TickInput::new(1_000)).unwrap();
            let next = world.state.derived.occupancy.records_capacity();
            assert!(
                next < ceiling,
                "span growth must stay below the fail-closed ceiling, cap={next} ceiling={ceiling}"
            );
            assert!(
                next >= high_water,
                "occupancy record capacity must be high-water, cap={next} high_water={high_water}"
            );
            high_water = next;
        }
        for _ in 0..8 {
            world.step(TickInput::new(1_000)).unwrap();
            assert_eq!(
                world.state.derived.occupancy.records_capacity(),
                high_water,
                "after body-span high-water, ticks must not grow occupancy record capacity"
            );
        }
    }

    #[test]
    fn large_vehicle_capacity_does_not_reserve_envelope() {
        let revision = two_edge_revision();
        let stem = LaneEdgeOrdinal::from_raw(0);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 10_000,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let route = world
            .register_route(RouteRegisterInput::new(vec![stem]))
            .expect("route");
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("solo");
        world.step(TickInput::new(100)).unwrap();
        let cap = world.state.derived.occupancy.records_capacity();
        let ceiling = occupancy_record_limit(10_000);
        assert!(
            cap < 256,
            "one vehicle must not reserve the capacity envelope, cap={cap}"
        );
        assert!(
            cap < ceiling,
            "retained occupancy capacity must stay below the fail-closed ceiling, cap={cap} ceiling={ceiling}"
        );
        assert!(
            world.state.derived.occupancy.suffix_capacity() < 256,
            "suffix table must follow actual records, cap={}",
            world.state.derived.occupancy.suffix_capacity()
        );
    }

    fn long_corridor_revision(length_meters: f64) -> Arc<SharedNetworkRevision> {
        compile_revision(|module| {
            add_car_profile(module);
            module
                .add_lane_edge(LaneEdgeInput {
                    lane_edge_key: "corridor",
                    length_meters,
                    speed_limit_meters_per_second: 10.0,
                    successors: &[],
                })
                .expect("corridor");
        })
    }

    fn expected_bumper_si(
        speed: f32,
        profile: laneflow_static_network::VehicleProfileView,
        delta_s: f32,
    ) -> f32 {
        let v_upper = speed + profile.max_accel() * delta_s;
        let travel_upper = 0.5 * (speed + v_upper) * delta_s;
        let min_gap = profile.min_gap_mm() as f32 / 1_000.0;
        let hard =
            min_gap + travel_upper + v_upper * v_upper / (2.0 * profile.emergency_decel()) + 0.002;
        let comfort = min_gap + speed * profile.time_headway();
        let minimum_gap = min_gap + travel_upper + 0.001;
        hard.max(comfort).max(minimum_gap)
    }

    #[test]
    fn leader_query_horizon_ceils_bumper_then_adds_max_vehicle_length() {
        let revision = two_edge_revision();
        let profiles = laneflow_static_network::ResolvedVehicleProfiles::bind(
            &revision,
            laneflow_synth_generator::test_profiles::road("city/occupancy-index"),
        )
        .unwrap();
        let profile = profiles.get(VehicleProfileOrdinal::from_raw(0)).unwrap();
        let delta_s = 0.1_f32;
        let horizon = leader_query_horizon(0, profile, delta_s).expect("finite horizon");
        let expected_bumper =
            ceil_mm(f64::from(expected_bumper_si(0.0, profile, delta_s))).expect("ceil bumper");
        assert_eq!(horizon.bumper_gap_mm, expected_bumper);
        assert_eq!(
            horizon.front_query_mm,
            expected_bumper.saturating_add(MAX_VEHICLE_LENGTH_MM)
        );
        assert!(horizon.front_query_mm > horizon.bumper_gap_mm);
        assert_eq!(leader_query_horizon(0, profile, f32::NAN), None);
        assert_eq!(leader_query_horizon(0, profile, 0.0), None);
        assert_eq!(leader_query_horizon(0, profile, -1.0), None);
        assert_eq!(ceil_mm(1.0), Some(1_000));
        assert_eq!(ceil_mm(1.000_1), Some(1_001));
        assert_eq!(ceil_mm(-0.1), None);

        let moving = leader_query_horizon(5_000, profile, delta_s).expect("moving horizon");
        let speed = 5.0_f32;
        let min_gap = profile.min_gap_mm() as f32 / 1_000.0;
        let comfort = min_gap + speed * profile.time_headway();
        let bumper_si = expected_bumper_si(speed, profile, delta_s);
        assert!(
            (comfort - bumper_si).abs() < f32::EPSILON,
            "nonzero-speed case must lock the comfort term, comfort={comfort} bumper={bumper_si}"
        );
        let expected_moving = ceil_mm(f64::from(bumper_si)).expect("ceil bumper");
        assert_eq!(moving.bumper_gap_mm, expected_moving);
        assert_eq!(
            moving.front_query_mm,
            expected_moving.saturating_add(MAX_VEHICLE_LENGTH_MM)
        );
    }

    #[test]
    fn current_edge_accepts_bumper_window_not_front_padding() {
        let edge = LaneEdgeOrdinal::from_raw(0);
        let follower = VehicleHandle::new(0, 0);
        let leader = VehicleHandle::new(1, 0);
        let (mut index, mut scratch) = OccupancyIndex::with_capacity(1, 2);
        let bumper = 20_000_u32;
        let front = 150_000_u32;
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 0,
                hi_mm: 1_000,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: leader,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 1_000 + bumper,
                hi_mm: 1_000 + bumper + 2_000,
                update_sequence: 1,
                speed_mm_s: 0,
            },
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 1);
        let at_bumper = index.leader_gap(
            follower,
            &[edge],
            0,
            1_000,
            &[400_000],
            LeaderQueryHorizon::new(bumper, front),
        );
        assert_eq!(at_bumper, Some(i64::from(bumper)));

        pending_replace_lo(&mut index, &pending, follower, leader, edge, bumper + 1);
        let phantom = index.leader_gap(
            follower,
            &[edge],
            0,
            1_000,
            &[400_000],
            LeaderQueryHorizon::new(bumper, front),
        );
        assert_eq!(
            phantom, None,
            "gap inside front padding must not be a leader"
        );
    }

    fn pending_replace_lo(
        index: &mut OccupancyIndex,
        pending: &[OccupancyRecord],
        follower: VehicleHandle,
        leader: VehicleHandle,
        edge: LaneEdgeOrdinal,
        leader_lo: u32,
    ) {
        let mut scratch = OccupancyScratch {
            positions: Vec::new(),
            maneuver_upstream_offsets: Vec::new(),
            maneuver_upstream_sources: Vec::new(),
            upstream_generation: 0,
            upstream_seen: Vec::new(),
            upstream_distance: Vec::new(),
            handoffs: Vec::new(),
        };
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: pending[0].lo_mm,
                hi_mm: pending[0].hi_mm,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: leader,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 1_000 + leader_lo,
                hi_mm: 1_000 + leader_lo + 2_000,
                update_sequence: 1,
                speed_mm_s: 0,
            },
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 1);
    }

    #[test]
    fn subsequent_entrance_walks_front_and_accepts_bumper() {
        let first = LaneEdgeOrdinal::from_raw(0);
        let second = LaneEdgeOrdinal::from_raw(1);
        let follower = VehicleHandle::new(0, 0);
        let leader = VehicleHandle::new(1, 0);
        let lengths = [10_000_u32, 10_000];
        let edges = [first, second];
        let remaining_on_current = 9_000_u32;
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(first),
                lo_mm: 0,
                hi_mm: 1_000,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: leader,
                bucket: OccupancyBucketOrdinal::from_edge(second),
                lo_mm: 0,
                hi_mm: 1_000,
                update_sequence: 1,
                speed_mm_s: 0,
            },
        ];
        let (mut occupancy, mut scratch) = OccupancyIndex::with_capacity(2, pending.len());
        occupancy.rebuild_from_pending(&mut scratch, &pending, 2);
        occupancy.reset_inspections();
        let accepted = occupancy.leader_gap(
            follower,
            &edges,
            0,
            1_000,
            &lengths,
            LeaderQueryHorizon::new(remaining_on_current, remaining_on_current),
        );
        assert_eq!(accepted, Some(i64::from(remaining_on_current)));
        assert_eq!(occupancy.occurrence_walks(), 1);

        occupancy.reset_inspections();
        let skipped = occupancy.leader_gap(
            follower,
            &edges,
            0,
            1_000,
            &lengths,
            LeaderQueryHorizon::new(
                remaining_on_current.saturating_sub(1),
                remaining_on_current.saturating_sub(1),
            ),
        );
        assert_eq!(skipped, None);
        assert_eq!(occupancy.occurrence_walks(), 0);

        occupancy.reset_inspections();
        let phantom = occupancy.leader_gap(
            follower,
            &edges,
            0,
            1_000,
            &lengths,
            LeaderQueryHorizon::new(remaining_on_current.saturating_sub(1), remaining_on_current),
        );
        assert_eq!(phantom, None);
        assert_eq!(
            occupancy.occurrence_walks(),
            1,
            "front walk must still visit; bumper window rejects"
        );
    }

    #[test]
    fn subsequent_gap_beyond_bumper_is_dropped_after_visit() {
        let first = LaneEdgeOrdinal::from_raw(0);
        let second = LaneEdgeOrdinal::from_raw(1);
        let follower = VehicleHandle::new(0, 0);
        let leader = VehicleHandle::new(1, 0);
        let lengths = [10_000_u32, 10_000];
        let edges = [first, second];
        let bumper = 9_000_u32;
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(first),
                lo_mm: 0,
                hi_mm: 1_000,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: leader,
                bucket: OccupancyBucketOrdinal::from_edge(second),
                lo_mm: 1,
                hi_mm: 1_001,
                update_sequence: 1,
                speed_mm_s: 0,
            },
        ];
        let (mut occupancy, mut scratch) = OccupancyIndex::with_capacity(2, pending.len());
        occupancy.rebuild_from_pending(&mut scratch, &pending, 2);
        occupancy.reset_inspections();
        let gap = occupancy.leader_gap(
            follower,
            &edges,
            0,
            1_000,
            &lengths,
            LeaderQueryHorizon::new(bumper, bumper),
        );
        assert_eq!(gap, None);
        assert_eq!(
            occupancy.occurrence_walks(),
            1,
            "entrance == walk window must still visit the later occurrence"
        );
    }

    #[test]
    fn wrap_occurrence_beyond_walk_window_is_not_leader() {
        let a = LaneEdgeOrdinal::from_raw(0);
        let b = LaneEdgeOrdinal::from_raw(1);
        let follower = VehicleHandle::new(0, 0);
        let behind = VehicleHandle::new(1, 0);
        let lengths = [10_000_u32, 10_000];
        let edges = [a, b, a];
        let window = 5_000_u32;
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(a),
                lo_mm: 8_000,
                hi_mm: 9_000,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: behind,
                bucket: OccupancyBucketOrdinal::from_edge(a),
                lo_mm: 1_000,
                hi_mm: 2_000,
                update_sequence: 1,
                speed_mm_s: 0,
            },
        ];
        let (mut occupancy, mut scratch) = OccupancyIndex::with_capacity(2, pending.len());
        occupancy.rebuild_from_pending(&mut scratch, &pending, 2);
        occupancy.reset_inspections();
        let bounded = occupancy.leader_gap(
            follower,
            &edges,
            0,
            9_000,
            &lengths,
            LeaderQueryHorizon::new(window, window),
        );
        let bounded_walks = occupancy.occurrence_walks();
        occupancy.reset_inspections();
        let unbounded = occupancy.leader_gap(
            follower,
            &edges,
            0,
            9_000,
            &lengths,
            LeaderQueryHorizon::UNBOUNDED,
        );
        let unbounded_walks = occupancy.occurrence_walks();
        assert_eq!(bounded, None);
        assert_eq!(
            unbounded,
            remaining_along_route_i64(&lengths, &edges, 0, 9_000, 2, 1_000)
        );
        assert_eq!(bounded_walks, 1, "must visit empty later b, not wrap to a");
        assert!(
            unbounded_walks > bounded_walks,
            "unbounded wrap must walk the repeated a, bounded={bounded_walks} unbounded={unbounded_walks}"
        );
    }

    #[test]
    fn overlapping_negative_gap_stays_visible_at_zero_bumper_window() {
        let edge = LaneEdgeOrdinal::from_raw(0);
        let follower = VehicleHandle::new(0, 0);
        let leader = VehicleHandle::new(1, 0);
        let (mut index, mut scratch) = OccupancyIndex::with_capacity(1, 2);
        let pending = vec![
            OccupancyRecord {
                vehicle: follower,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 0,
                hi_mm: 5_000,
                update_sequence: 0,
                speed_mm_s: 0,
            },
            OccupancyRecord {
                vehicle: leader,
                bucket: OccupancyBucketOrdinal::from_edge(edge),
                lo_mm: 4_000,
                hi_mm: 8_000,
                update_sequence: 1,
                speed_mm_s: 0,
            },
        ];
        index.rebuild_from_pending(&mut scratch, &pending, 1);
        let gap = index.leader_gap(
            follower,
            &[edge],
            0,
            5_000,
            &[20_000],
            LeaderQueryHorizon::new(0, 150_000),
        );
        assert_eq!(gap, Some(-1_000));
    }

    #[test]
    fn close_current_leader_stops_later_occurrence_walks() {
        let edges: Vec<_> = (0..16_u32).map(LaneEdgeOrdinal::from_raw).collect();
        let lengths = vec![10_000_u32; 16];
        let follower = VehicleHandle::new(0, 0);
        let mut pending = vec![OccupancyRecord {
            vehicle: follower,
            bucket: OccupancyBucketOrdinal::from_edge(edges[0]),
            lo_mm: 0,
            hi_mm: 1_000,
            update_sequence: 0,
            speed_mm_s: 0,
        }];
        pending.push(OccupancyRecord {
            vehicle: VehicleHandle::new(1, 0),
            bucket: OccupancyBucketOrdinal::from_edge(edges[0]),
            lo_mm: 1_000,
            hi_mm: 2_000,
            update_sequence: 1,
            speed_mm_s: 0,
        });
        for index in 2..16_u32 {
            pending.push(OccupancyRecord {
                vehicle: VehicleHandle::new(index, 0),
                bucket: OccupancyBucketOrdinal::from_edge(edges[index as usize]),
                lo_mm: 100,
                hi_mm: 1_000,
                update_sequence: index,
                speed_mm_s: 0,
            });
        }
        let (mut occupancy, mut scratch) = OccupancyIndex::with_capacity(16, pending.len());
        occupancy.rebuild_from_pending(&mut scratch, &pending, 16);
        occupancy.reset_inspections();
        let gap = occupancy.leader_gap(
            follower,
            &edges,
            0,
            1_000,
            &lengths,
            LeaderQueryHorizon::UNBOUNDED,
        );
        assert_eq!(gap, Some(0));
        assert_eq!(occupancy.occurrence_walks(), 0);
    }

    #[test]
    fn formula_horizon_hides_leader_beyond_and_matches_filtered_scan() {
        let revision = long_corridor_revision(400.0);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let edge = LaneEdgeOrdinal::from_raw(0);
        let route = world
            .register_route(RouteRegisterInput::new(vec![edge]))
            .expect("route");
        let profile = world
            .state
            .binding
            .profiles
            .get(VehicleProfileOrdinal::from_raw(0))
            .unwrap();
        let horizon = leader_query_horizon(0, profile, 0.1).expect("finite horizon");
        let follower_progress = 1_000_u32;
        let far_progress = follower_progress
            .saturating_add(horizon.front_query_mm)
            .saturating_add(profile.length_mm())
            .saturating_add(1);
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    far_progress,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("far leader");
        let follower = world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    follower_progress,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("follower");
        world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let state = world.state.vehicle_state(follower).unwrap();
        assert_eq!(index_gap(&world, &state), None);
        assert_index_matches_scan(&world);

        let phantom_progress = follower_progress
            .saturating_add(horizon.bumper_gap_mm)
            .saturating_add(profile.length_mm())
            .saturating_add(1);
        let mut phantom_world = install_fixture(
            long_corridor_revision(400.0),
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let phantom_route = phantom_world
            .register_route(RouteRegisterInput::new(vec![edge]))
            .expect("route");
        phantom_world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    phantom_route,
                    0,
                    phantom_progress,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("phantom leader");
        let phantom_follower = phantom_world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    phantom_route,
                    0,
                    follower_progress,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("follower");
        phantom_world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let phantom_state = phantom_world.state.vehicle_state(phantom_follower).unwrap();
        assert_eq!(index_gap(&phantom_world, &phantom_state), None);
        assert_index_matches_scan(&phantom_world);

        let near_progress = follower_progress
            .saturating_add(horizon.bumper_gap_mm)
            .saturating_add(profile.length_mm());
        let mut near_world = install_fixture(
            long_corridor_revision(400.0),
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let near_route = near_world
            .register_route(RouteRegisterInput::new(vec![edge]))
            .expect("route");
        near_world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    near_route,
                    0,
                    near_progress,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("horizon leader");
        let near_follower = near_world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    near_route,
                    0,
                    follower_progress,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("follower");
        near_world
            .state
            .rebuild_occupancy_index()
            .expect("occupancy rebuild");
        let near_state = near_world.state.vehicle_state(near_follower).unwrap();
        assert_eq!(
            index_gap(&near_world, &near_state),
            Some(i64::from(horizon.bumper_gap_mm))
        );
        assert_index_matches_scan(&near_world);
    }

    #[test]
    fn subsequent_walks_follow_front_query_not_remaining_edge_count() {
        let follower = VehicleHandle::new(0, 0);
        let front = 20_000_u32;
        for edge_count in [8_usize, 16, 32] {
            let edges: Vec<_> = (0..edge_count as u32)
                .map(LaneEdgeOrdinal::from_raw)
                .collect();
            let lengths = vec![10_000_u32; edge_count];
            let last = edge_count as u32 - 1;
            let pending = vec![
                OccupancyRecord {
                    vehicle: follower,
                    bucket: OccupancyBucketOrdinal::from_edge(edges[0]),
                    lo_mm: 0,
                    hi_mm: 1_000,
                    update_sequence: 0,
                    speed_mm_s: 0,
                },
                OccupancyRecord {
                    vehicle: VehicleHandle::new(last, 0),
                    bucket: OccupancyBucketOrdinal::from_edge(edges[last as usize]),
                    lo_mm: 100,
                    hi_mm: 1_000,
                    update_sequence: last,
                    speed_mm_s: 0,
                },
            ];
            let (mut occupancy, mut scratch) =
                OccupancyIndex::with_capacity(edge_count, pending.len());
            occupancy.rebuild_from_pending(&mut scratch, &pending, edge_count);
            occupancy.reset_inspections();
            let gap = occupancy.leader_gap(
                follower,
                &edges,
                0,
                1_000,
                &lengths,
                LeaderQueryHorizon::new(2_000, front),
            );
            let walks = occupancy.occurrence_walks();
            assert_eq!(gap, None, "edge_count={edge_count}");
            assert_eq!(
                walks, 2,
                "subsequent walks must follow front_query, edge_count={edge_count} walks={walks}"
            );
        }

        let formula_front = 130_010_u32;
        for edge_count in [32_usize, 64] {
            let edges: Vec<_> = (0..edge_count as u32)
                .map(LaneEdgeOrdinal::from_raw)
                .collect();
            let lengths = vec![10_000_u32; edge_count];
            let last = edge_count as u32 - 1;
            let pending = vec![
                OccupancyRecord {
                    vehicle: follower,
                    bucket: OccupancyBucketOrdinal::from_edge(edges[0]),
                    lo_mm: 0,
                    hi_mm: 1_000,
                    update_sequence: 0,
                    speed_mm_s: 0,
                },
                OccupancyRecord {
                    vehicle: VehicleHandle::new(last, 0),
                    bucket: OccupancyBucketOrdinal::from_edge(edges[last as usize]),
                    lo_mm: 100,
                    hi_mm: 1_000,
                    update_sequence: last,
                    speed_mm_s: 0,
                },
            ];
            let (mut occupancy, mut scratch) =
                OccupancyIndex::with_capacity(edge_count, pending.len());
            occupancy.rebuild_from_pending(&mut scratch, &pending, edge_count);
            occupancy.reset_inspections();
            let gap = occupancy.leader_gap(
                follower,
                &edges,
                0,
                1_000,
                &lengths,
                LeaderQueryHorizon::new(2_010, formula_front),
            );
            let walks = occupancy.occurrence_walks();
            assert_eq!(gap, None, "formula-scale edge_count={edge_count}");
            assert_eq!(
                walks, 13,
                "walks must follow ~130 m front_query, edge_count={edge_count} walks={walks}"
            );
        }
    }

    #[test]
    fn corrupt_route_index_fails_closed_occupancy_rebuild() {
        let revision = two_edge_revision();
        let stem = LaneEdgeOrdinal::from_raw(0);
        let mut world = install_fixture(
            revision,
            WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
        )
        .expect("install");
        let route = world
            .register_route(RouteRegisterInput::new(vec![stem]))
            .expect("route");
        let handle = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("solo");
        world.step(TickInput::new(100)).unwrap();
        let before_len = world.state.derived.occupancy.records_len();
        let before_time = world.state.committed.time_ms;
        let slot = usize::try_from(handle.index()).expect("vehicle index fits usize");
        world
            .state
            .committed
            .vehicles
            .slot_mut(slot)
            .state
            .as_mut()
            .expect("spawned vehicle")
            .route_edge_index = 10_000;
        assert_eq!(
            world.step(TickInput::new(100)),
            Err(StepError::OccupancyIntervalIncomplete)
        );
        assert_eq!(world.state.committed.time_ms, before_time);
        assert_eq!(
            world.state.derived.occupancy.records_len(),
            before_len,
            "failed rebuild must not replace occupancy records"
        );
    }
}
