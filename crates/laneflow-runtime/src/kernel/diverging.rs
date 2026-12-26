//! 旁支前车：两辆车从同一分流点驶入不同分支后，前车让开之前仍是后车的前车。
//!
//! 合同见 `docs/design/vehicle-following.md` §6.6（#1790）。让开位置和投影提前量由编译器求出，
//! 这里只读取整数结果。固定步进、授权、准入、停车路线重绑和修订切换共用本模块的取法。

use laneflow_static_contract::LaneEdgeOrdinal;
use laneflow_static_network::{SharedTrafficNetwork, vehicle::HandoffBinding};

use super::occupancy::{LeaderContact, LeaderQueryHorizon};
use super::phase::StepReadView;
use super::tables::{CompiledRoute, occupancy_front_contact, occupancy_front_gap, try_route_vec};
use super::vehicle_store::MotionPosition;
use crate::{RouteError, RouteHandle, StepError, VehicleHandle, VehicleState};

/// 放入车辆、停车路线重绑和修订切换时的检查。
mod admission;
/// 授权时可以略过的旁支前车。
mod passing;

pub(crate) use admission::FirstRefused;

/// 路线经过的一处分流点。里程都从路线起点量起。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RouteDiverge {
    /// 共用边在路线上的下标；分流点是它的末端。
    pub(crate) hop: u32,
    pub(crate) edge: LaneEdgeOrdinal,
    /// 同一条边在路线上下一次出现的下标，没有时为 `u32::MAX`。
    next_pass: u32,
    masks: u32,
    words: u32,
    pub(crate) point_mm: u64,
    /// 车尾到达这里之后，对其他各条分支都已让开。
    release_mm: u64,
    /// 路线起点到本处为止，各处 `release_mm` 的最大值。
    released_mm: u64,
}

/// 编译路线持有的分流点表。没有分流邻接关系时不分配。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RouteDiverges {
    points: Box<[RouteDiverge]>,
    /// 每处分流点两段位图，每位对应共用边的一行关系：先是本路线作后车时相容的行，再是作前车时
    /// 相容的行。
    masks: Box<[u64]>,
}

impl RouteDiverges {
    /// 求路线在每处分流点与哪些行相容。登记横移的源边末端之后不再属于原来的分支。
    pub(super) fn compile(
        traffic: &SharedTrafficNetwork,
        edges: &[LaneEdgeOrdinal],
        edge_lengths: &[u32],
        occurrences: &[(LaneEdgeOrdinal, u32)],
        windows: &[(u32, HandoffBinding)],
    ) -> Result<Self, RouteError> {
        let table = traffic.diverging_branches();
        if table.row_count() == 0 {
            return Ok(Self::default());
        }
        // 分支在下一次登记横移的源边或路线终点结束。
        let branch_after = |hop: usize| {
            let next = windows.partition_point(|(source, _)| (*source as usize) < hop);
            let end = windows
                .get(next)
                .map_or(edges.len() - 1, |(source, _)| *source as usize);
            &edges[hop + 1..=end.max(hop)]
        };
        let rows_at = |hop: usize| {
            let rows = table.branches(edges[hop]);
            (rows.len() != 0 && !branch_after(hop).is_empty()).then_some(rows)
        };
        let (mut count, mut word_count) = (0, 0);
        for rows in (0..edges.len()).filter_map(rows_at) {
            count += 1;
            word_count += 2 * rows.len().div_ceil(64);
        }
        let mut points: Vec<RouteDiverge> = try_route_vec(count)?;
        let mut masks = try_route_vec(word_count)?;
        let mut point_mm = 0;
        for (hop, &edge) in edges.iter().enumerate() {
            point_mm += u64::from(edge_lengths[hop]);
            let Some(rows) = rows_at(hop) else {
                continue;
            };
            let branch = branch_after(hop);
            let words = rows.len().div_ceil(64);
            let first = masks.len();
            masks.resize(first + 2 * words, 0_u64);
            let mut release_mm = point_mm;
            for (row, relation) in rows.enumerate() {
                let bit = 1 << (row % 64);
                if comparable(relation.follower_branch(), branch) {
                    masks[first + row / 64] |= bit;
                }
                if comparable(relation.leader_branch(), branch) {
                    masks[first + words + row / 64] |= bit;
                    release_mm =
                        release_mm.max(point_mm + u64::from(relation.clearance_millimetres()));
                }
            }
            let hop = u32::try_from(hop).expect("route index fits u32");
            let next = occurrences.partition_point(|entry| *entry <= (edge, hop));
            points.push(RouteDiverge {
                hop,
                edge,
                next_pass: occurrences
                    .get(next)
                    .filter(|(other, _)| *other == edge)
                    .map_or(u32::MAX, |(_, hop)| *hop),
                masks: u32::try_from(first).map_err(|_| RouteError::AllocationFailed)?,
                words: u32::try_from(words).map_err(|_| RouteError::AllocationFailed)?,
                point_mm,
                release_mm,
                released_mm: points
                    .last()
                    .map_or(release_mm, |last| last.released_mm.max(release_mm)),
            });
        }
        Ok(Self {
            points: points.into_boxed_slice(),
            masks: masks.into_boxed_slice(),
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub(crate) fn point(&self, index: u32) -> &RouteDiverge {
        &self.points[index as usize]
    }

    fn rows(&self, point: &RouteDiverge, as_leader: bool) -> &[u64] {
        let words = point.words as usize;
        let start = point.masks as usize + usize::from(as_leader) * words;
        &self.masks[start..start + words]
    }

    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        crate::kernel::state::slice_bytes(&self.points)
            + crate::kernel::state::slice_bytes(&self.masks)
    }
}

/// 一条是另一条的开头，或两者相同。
fn comparable(left: &[LaneEdgeOrdinal], right: &[LaneEdgeOrdinal]) -> bool {
    left.iter().zip(right).all(|(left, right)| left == right)
}

/// 车身在路线上的位置。
#[derive(Clone, Copy)]
pub(crate) struct Body<'a> {
    pub(crate) route: &'a CompiledRoute,
    pub(crate) cursor: usize,
    pub(crate) progress_mm: u32,
    /// 车头的路线里程。
    pub(crate) front_mm: i64,
    pub(crate) length_mm: u32,
}

impl<'a> Body<'a> {
    pub(crate) fn new(
        route: &'a CompiledRoute,
        cursor: u32,
        progress_mm: u32,
        length_mm: u32,
    ) -> Option<Self> {
        Some(Self {
            route,
            cursor: usize::try_from(cursor).ok()?,
            progress_mm,
            front_mm: route.mileage_mm(cursor, progress_mm)?,
            length_mm,
        })
    }

    fn rear_mm(self) -> i64 {
        self.front_mm - i64::from(self.length_mm)
    }

    /// 当前路段上的车身长度。路线从车身中段开始时，更靠后的车身不在路线上，前车间隙也只算到路线起点。
    pub(crate) fn covered_mm(self) -> Option<i64> {
        let leg = u32::try_from(self.route.ordinary_leg_start(self.cursor)).ok()?;
        let start_mm = self.route.mileage_mm(leg, 0)?;
        Some(i64::from(self.length_mm).min(self.front_mm - start_mm))
    }

    /// 同一路径上的前车 `leader`，从它在本车路线上的车尾到车头的长度。
    ///
    /// 前车从其他来路驶入、车尾还在原来的边上时，前车间隙只算到汇入点，这里也从汇入点算起。正在换道、
    /// 路线还没有进入本车前方的前车没有共同的边，按 [`Self::covered_mm`]。
    pub(crate) fn leader_covered_mm(self, leader: Body<'_>, lengths: &[u32]) -> Option<i64> {
        let contact = occupancy_front_contact(
            lengths,
            &self.route.edges,
            self.cursor,
            self.progress_mm,
            &leader.route.edges,
            leader.cursor,
            leader.progress_mm,
            leader.length_mm,
        );
        contact.map_or_else(|| leader.covered_mm(), |(_, body_mm)| Some(body_mm))
    }

    /// 从车头所在边起，前方 `ahead_mm` 以内的各条边；路线更早结束时到终点为止。
    pub(crate) fn edges_within(self, ahead_mm: i64) -> &'a [LaneEdgeOrdinal] {
        &self.route.edges[self.cursor..=self.route.cursor_before(self.front_mm + ahead_mm)]
    }

    /// 车头已经驶过、对其他分支还没有全部让开的分流点，由近及远。
    ///
    /// 横移到别的车道之后不再属于原来的分支；再次经过同一条共用边之后，以最近一次为准。
    pub(crate) fn open_points(self) -> impl Iterator<Item = (u32, &'a RouteDiverge)> {
        let points = &self.route.diverges.points;
        let passed = points.partition_point(|point| (point.hop as usize) < self.cursor);
        let leg_start = self.route.ordinary_leg_start(self.cursor);
        let rear_mm = self.rear_mm();
        points[..passed]
            .iter()
            .enumerate()
            .rev()
            .take_while(move |(_, point)| {
                point.hop as usize >= leg_start && rear_mm < point.released_mm as i64
            })
            .filter(move |(_, point)| {
                rear_mm < point.release_mm as i64 && point.next_pass as usize >= self.cursor
            })
            .map(|(index, point)| (index as u32, point))
    }

    /// 车头驶过 `edge` 末端之后又走了 `past_mm` 的分流点；`past_mm` 为负表示还没有到达。
    fn point_at(self, edge: LaneEdgeOrdinal, past_mm: i64) -> Option<&'a RouteDiverge> {
        let point_mm = u64::try_from(self.front_mm - past_mm).ok()?;
        let points = &self.route.diverges.points;
        let point = points.get(points.partition_point(|point| point.point_mm < point_mm))?;
        let current = (point.hop as usize) >= self.cursor
            || (point.hop as usize >= self.route.ordinary_leg_start(self.cursor)
                && point.next_pass as usize >= self.cursor);
        (point.point_mm == point_mm && point.edge == edge && current).then_some(point)
    }

    /// 车头还没有到达的分流点，由近及远。
    fn points_ahead(self) -> impl Iterator<Item = (u32, &'a RouteDiverge)> {
        let points = &self.route.diverges.points;
        let passed = points.partition_point(|point| (point.hop as usize) < self.cursor);
        points[passed..]
            .iter()
            .enumerate()
            .map(move |(index, point)| ((passed + index) as u32, point))
    }
}

/// 后车与一辆旁支前车的关系。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BranchLink {
    /// 前车路线上的分流点。
    pub(crate) leader_point: u32,
    /// 后车车头到前车投影车尾的距离。
    pub(crate) gap_mm: i64,
    /// 后车车头到分流点的距离；已经驶过时为负。
    pub(crate) to_point_mm: i64,
    /// 后车车尾再前进多少就对前车让开。
    pub(crate) follower_release_mm: i64,
    /// 前车车尾从分流点量起的里程；还在共用边上时为负。
    pub(crate) rear_mm: i64,
    /// 让开位置。
    pub(crate) clearance_mm: i64,
    /// 投影提前量。
    pub(crate) advance_mm: i64,
}

/// 两辆都没有让开的车从分流点量起的先后。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Standing {
    /// 前车的车头更远。
    Leads(BranchLink),
    /// 车头离分流点等距，两车必然重叠。
    Level,
}

impl Standing {
    /// 除前车路线上的下标外都相同。
    fn same_as(self, other: Self) -> bool {
        match (self, other) {
            (Self::Leads(left), Self::Leads(right)) => {
                left == BranchLink {
                    leader_point: left.leader_point,
                    ..right
                }
            }
            (left, right) => left == right,
        }
    }
}

/// 两车相容的各行中，让开位置和投影提前量各自的最大值。
fn clearance(
    traffic: &SharedTrafficNetwork,
    (follower, follower_point): (&CompiledRoute, &RouteDiverge),
    (leader, leader_point): (&CompiledRoute, &RouteDiverge),
) -> Option<(i64, i64)> {
    let follower_rows = follower.diverges.rows(follower_point, false);
    let leader_rows = leader.diverges.rows(leader_point, true);
    let mut found: Option<(u32, u32)> = None;
    for (word, (left, right)) in follower_rows.iter().zip(leader_rows).enumerate() {
        let mut rows = left & right;
        while rows != 0 {
            let row = word * 64 + rows.trailing_zeros() as usize;
            rows &= rows - 1;
            let relation = traffic
                .diverging_branches()
                .branch(follower_point.edge, row)?;
            let (clearance, advance) = found.unwrap_or_default();
            found = Some((
                clearance.max(relation.clearance_millimetres()),
                advance.max(relation.projection_advance_millimetres()),
            ));
        }
    }
    found.map(|(clearance, advance)| (i64::from(clearance), i64::from(advance)))
}

/// 两条路线分别在 `hop` 之后驶入同一条共用边的不同分支时，前车和后车各自的让开位置。
pub(crate) fn clearances(
    traffic: &SharedTrafficNetwork,
    (follower, follower_hop): (&CompiledRoute, usize),
    (leader, leader_hop): (&CompiledRoute, usize),
) -> Option<[i64; 2]> {
    let point = |route: &'_ CompiledRoute, hop: usize| {
        let points = &route.diverges.points;
        let index = points
            .binary_search_by_key(&hop, |point| point.hop as usize)
            .ok()?;
        Some(points[index])
    };
    let follower_point = point(follower, follower_hop)?;
    let leader_point = point(leader, leader_hop)?;
    if follower_point.edge != leader_point.edge {
        return None;
    }
    let (follower, leader) = ((follower, &follower_point), (leader, &leader_point));
    let (leader_mm, _) = clearance(traffic, follower, leader)?;
    let (follower_mm, _) = clearance(traffic, leader, follower)?;
    Some([leader_mm, follower_mm])
}

/// 两车在同一条共用边末端分开时的先后。`leader` 的车头已经驶过分流点；任何一辆已经让开时没有关系。
fn relate(
    traffic: &SharedTrafficNetwork,
    (follower, follower_point): (Body<'_>, &RouteDiverge),
    (leader, leader_index): (Body<'_>, u32),
) -> Option<Standing> {
    let leader_point = leader.route.diverges.point(leader_index);
    let to_point_mm = follower_point.point_mm as i64 - follower.front_mm;
    let front_mm = leader.front_mm - leader_point.point_mm as i64;
    if front_mm < -to_point_mm {
        return None;
    }
    let (clearance_mm, advance_mm) = clearance(
        traffic,
        (follower.route, follower_point),
        (leader.route, leader_point),
    )?;
    let rear_mm = front_mm - i64::from(leader.length_mm);
    if rear_mm >= clearance_mm {
        return None;
    }
    let (release_mm, _) = clearance(
        traffic,
        (leader.route, leader_point),
        (follower.route, follower_point),
    )?;
    let follower_release_mm = release_mm + to_point_mm + i64::from(follower.length_mm);
    if follower_release_mm <= 0 {
        return None;
    }
    Some(if front_mm == -to_point_mm {
        Standing::Level
    } else {
        Standing::Leads(BranchLink {
            leader_point: leader_index,
            gap_mm: to_point_mm + (rear_mm - advance_mm).max(0),
            to_point_mm,
            follower_release_mm,
            rear_mm,
            clearance_mm,
            advance_mm,
        })
    })
}

/// 不经索引求两车的关系，取间隙最小的一处分流点。
pub(crate) fn stands(
    traffic: &SharedTrafficNetwork,
    follower: Body<'_>,
    leader: Body<'_>,
) -> Option<Standing> {
    let mut nearest: Option<BranchLink> = None;
    for (leader_index, leader_point) in leader.open_points() {
        for (_, point) in follower
            .open_points()
            .chain(follower.points_ahead())
            .filter(|(_, point)| point.edge == leader_point.edge)
        {
            match relate(traffic, (follower, point), (leader, leader_index)) {
                Some(Standing::Leads(link)) => {
                    if nearest.is_none_or(|current| link.gap_mm < current.gap_mm) {
                        nearest = Some(link);
                    }
                }
                Some(Standing::Level) => return Some(Standing::Level),
                None => {}
            }
        }
    }
    nearest.map(Standing::Leads)
}

/// `leader` 是 `follower` 的旁支前车时的关系。
pub(crate) fn link(
    traffic: &SharedTrafficNetwork,
    follower: Body<'_>,
    leader: Body<'_>,
) -> Option<BranchLink> {
    match stands(traffic, follower, leader)? {
        Standing::Leads(link) => Some(link),
        Standing::Level => None,
    }
}

const NONE: u32 = u32::MAX;

/// 一辆车驶过一处分流点、还没有全部让开的记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BranchRecord {
    pub(crate) vehicle: VehicleHandle,
    route: RouteHandle,
    edge: LaneEdgeOrdinal,
    point: u32,
    cursor: u32,
    progress_mm: u32,
    length_mm: u32,
    pub(crate) speed_mm_s: u32,
    pub(crate) update_sequence: u32,
    next: u32,
}

/// 由已提交位置派生的索引：按共用边列出已经驶入分支、还没有全部让开的车辆。
///
/// 与占用索引同时重建和失效。同一条边上的次序没有含义，查询按 §6.6 的次序取舍。
#[derive(Debug, Default)]
pub(crate) struct BranchIndex {
    heads: Vec<u32>,
    records: Vec<BranchRecord>,
}

impl BranchIndex {
    /// 清空并按边数准备表头。没有分流邻接关系的路网不占内存。
    pub(crate) fn begin(&mut self, traffic: &SharedTrafficNetwork) -> Result<(), StepError> {
        let edges = if traffic.diverging_branches().row_count() == 0 {
            0
        } else {
            traffic.lane_lengths_millimetres().len()
        };
        if self.heads.len() == edges {
            for record in &self.records {
                self.heads[record.edge.index()] = NONE;
            }
        } else {
            self.heads.clear();
            self.heads
                .try_reserve_exact(edges)
                .map_err(|_| StepError::OccupancyAllocFailed)?;
            self.heads.resize(edges, NONE);
        }
        self.records.clear();
        Ok(())
    }

    pub(crate) fn reserve(&mut self, count: usize) -> Result<(), StepError> {
        self.records
            .try_reserve(count)
            .map_err(|_| StepError::OccupancyAllocFailed)
    }

    /// 写入一条记录；容量须先由 [`Self::reserve`] 备好。
    pub(crate) fn insert(&mut self, mut record: BranchRecord) {
        let head = &mut self.heads[record.edge.index()];
        record.next = *head;
        *head = u32::try_from(self.records.len()).expect("branch record index fits u32");
        self.records.push(record);
    }

    /// 登记一辆已提交车辆；分配失败写入 `outcome`，此后不再写入。
    pub(crate) fn place(
        &mut self,
        route: &CompiledRoute,
        state: &VehicleState,
        update_sequence: u32,
        outcome: &mut Result<(), StepError>,
    ) {
        for_each_record(route, state, update_sequence, |record| {
            if outcome.is_ok() {
                *outcome = self.reserve(1);
            }
            if outcome.is_ok() {
                self.insert(record);
            }
        });
    }

    /// 停车路线重绑：去掉这辆车按原路线 `old` 登记的记录，按新路线重新登记。位置和次序不变。
    pub(crate) fn rebind(
        &mut self,
        old: Body<'_>,
        (vehicle, route, new): (VehicleHandle, RouteHandle, Body<'_>),
    ) {
        let mut kept = None;
        for (_, point) in old.open_points() {
            kept = self.take(point.edge, vehicle).or(kept);
        }
        let Some(record) = kept else {
            return;
        };
        for (index, point) in new.open_points() {
            self.insert(BranchRecord {
                route,
                edge: point.edge,
                point: index,
                cursor: u32::try_from(new.cursor).expect("route cursor fits u32"),
                ..record
            });
        }
    }

    /// 去掉 `vehicle` 在 `edge` 上的记录。空出的位置由最后一条记录补上，不留下失效的记录。
    fn take(&mut self, edge: LaneEdgeOrdinal, vehicle: VehicleHandle) -> Option<BranchRecord> {
        let mut at = self.heads[edge.index()];
        while self.records.get(at as usize)?.vehicle != vehicle {
            at = self.records[at as usize].next;
        }
        self.relink(edge, at, self.records[at as usize].next);
        let last = u32::try_from(self.records.len() - 1).expect("branch record index fits u32");
        if at != last {
            self.relink(self.records[last as usize].edge, last, at);
        }
        Some(self.records.swap_remove(at as usize))
    }

    /// `edge` 的链表中原来指向 `from` 的一处改为指向 `to`。
    fn relink(&mut self, edge: LaneEdgeOrdinal, from: u32, to: u32) {
        let mut link = &mut self.heads[edge.index()];
        while *link != from {
            let next = *link as usize;
            link = &mut self.records[next].next;
        }
        *link = to;
    }

    /// 已经驶入 `edge` 末端某条分支、还没有全部让开的车辆。
    pub(crate) fn past(&self, edge: LaneEdgeOrdinal) -> impl Iterator<Item = &BranchRecord> {
        let mut next = self.heads.get(edge.index()).copied().unwrap_or(NONE);
        std::iter::from_fn(move || {
            let record = self.records.get(next as usize)?;
            next = record.next;
            Some(record)
        })
    }

    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        crate::kernel::state::vec_bytes(&self.heads)
            + crate::kernel::state::vec_bytes(&self.records)
    }

    #[cfg(test)]
    pub(crate) fn record_len(&self) -> usize {
        self.records.len()
    }

    /// 全部记录，按共用边、车辆和分流点排列。
    #[cfg(test)]
    pub(crate) fn fingerprint(&self) -> Vec<BranchRecord> {
        let edges = (0..self.heads.len() as u32).map(LaneEdgeOrdinal::from_raw);
        let mut records: Vec<_> = edges
            .flat_map(|edge| self.past(edge))
            .map(|record| BranchRecord { next: 0, ..*record })
            .collect();
        records.sort_unstable_by_key(|record| (record.edge, record.vehicle.index(), record.point));
        records
    }
}

impl BranchRecord {
    /// 逐条给出一辆车的记录；`self` 提供除共用边和分流点以外的各字段。
    fn each(self, route: &CompiledRoute, mut visit: impl FnMut(Self)) {
        if route.diverges.is_empty() {
            return;
        }
        let Some(body) = Body::new(route, self.cursor, self.progress_mm, self.length_mm) else {
            return;
        };
        for (point, diverge) in body.open_points() {
            visit(Self {
                edge: diverge.edge,
                point,
                ..self
            });
        }
    }

    /// 新车提交后的记录；句柄在提交时填入。
    pub(crate) fn of_spawn(
        route: &CompiledRoute,
        input: crate::VehicleSpawnInput,
        length_mm: u32,
        update_sequence: u32,
    ) -> Result<Vec<Self>, StepError> {
        let mut records = Vec::new();
        let mut failed = false;
        Self {
            vehicle: VehicleHandle::new(0, 0),
            route: input.route(),
            edge: LaneEdgeOrdinal::from_raw(0),
            point: 0,
            cursor: input.route_edge_index(),
            progress_mm: input.progress_mm(),
            length_mm,
            speed_mm_s: input.initial_speed_mm_s(),
            update_sequence,
            next: NONE,
        }
        .each(route, |record| {
            if records.try_reserve(1).is_ok() {
                records.push(record);
            } else {
                failed = true;
            }
        });
        if failed {
            return Err(StepError::OccupancyAllocFailed);
        }
        Ok(records)
    }
}

/// 逐条给出一辆已提交车辆的旁支记录。
pub(crate) fn for_each_record(
    route: &CompiledRoute,
    state: &VehicleState,
    update_sequence: u32,
    visit: impl FnMut(BranchRecord),
) {
    BranchRecord {
        vehicle: state.handle,
        route: state.route,
        edge: LaneEdgeOrdinal::from_raw(0),
        point: 0,
        cursor: state.route_edge_index,
        progress_mm: state.progress_mm,
        length_mm: state.length_mm,
        speed_mm_s: state.speed_mm_s,
        update_sequence,
        next: NONE,
    }
    .each(route, visit);
}

/// 一条旁支记录，与同一条共用边上的另一辆车配对。
struct BranchPair<'a, 'r> {
    /// 那辆车路线上的分流点及其下标。
    point: (u32, &'a RouteDiverge),
    record: &'r BranchRecord,
    /// 记录的车辆。
    other: Body<'a>,
}

/// 一辆旁支前车。
#[derive(Clone, Copy, Debug)]
pub(crate) struct BranchLeader {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) speed_mm_s: u32,
    update_sequence: u32,
    pub(crate) link: BranchLink,
}

impl BranchLeader {
    /// 间隙、拍初速度、更新次序，依次取较小者（§6.6）。
    fn rank(&self) -> (i64, u32, u32) {
        (self.link.gap_mm, self.speed_mm_s, self.update_sequence)
    }
}

/// 最近的前车，不论它在同一路径上还是旁支上。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Leader {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) gap_mm: i64,
    /// 旁支前车时给出两车的关系。
    pub(crate) branch: Option<BranchLink>,
}

impl<'a> StepReadView<'a> {
    pub(crate) fn body_of(self, state: &VehicleState) -> Option<Body<'a>> {
        Body::new(
            self.compiled_route(state.route)?,
            state.route_edge_index,
            state.progress_mm,
            state.length_mm,
        )
    }

    /// 间隙不超过 `within_mm` 的每一辆旁支前车，包括准入预检中的新车。
    pub(crate) fn visit_branch_leaders(
        self,
        vehicle: VehicleHandle,
        follower: Body<'a>,
        within_mm: i64,
        mut visit: impl FnMut(BranchLeader),
    ) {
        if follower.route.diverges.is_empty() {
            return;
        }
        let traffic = self.binding.revision.traffic();
        let mut offer = |vehicle, speed_mm_s, update_sequence, standing| {
            if let Some(Standing::Leads(link)) = standing
                && link.gap_mm <= within_mm
            {
                visit(BranchLeader {
                    vehicle,
                    speed_mm_s,
                    update_sequence,
                    link,
                });
            }
        };
        if let Some(new) = self.new_vehicle
            && new.state.handle != vehicle
            && let Some(leader) = self.body_of(new.state)
        {
            offer(
                new.state.handle,
                new.state.speed_mm_s,
                new.update_sequence,
                stands(traffic, follower, leader),
            );
        }
        self.visit_branch_records(vehicle, follower, within_mm, |pair| {
            let BranchPair {
                point,
                record,
                other,
            } = pair;
            offer(
                record.vehicle,
                record.speed_mm_s,
                record.update_sequence,
                relate(traffic, (follower, point.1), (other, record.point)),
            );
        });
    }

    /// `body` 尚未让开的分流点，以及前方 `within_mm` 以内的分流点上，每一条其他车辆的旁支记录。
    ///
    /// 投影位置不早于分流点，所以更远的分流点不会有更近的前车。
    fn visit_branch_records(
        self,
        vehicle: VehicleHandle,
        body: Body<'a>,
        within_mm: i64,
        mut visit: impl FnMut(BranchPair<'a, '_>),
    ) {
        let index = &self.derived.occupancy.branches;
        if index.records.is_empty() {
            return;
        }
        for point in body.open_points().chain(
            body.points_ahead()
                .take_while(|(_, point)| point.point_mm as i64 - body.front_mm <= within_mm),
        ) {
            for record in index.past(point.1.edge) {
                if record.vehicle == vehicle {
                    continue;
                }
                let Some(other) = self.compiled_route(record.route).and_then(|route| {
                    Body::new(route, record.cursor, record.progress_mm, record.length_mm)
                }) else {
                    continue;
                };
                visit(BranchPair {
                    point,
                    record,
                    other,
                });
            }
        }
    }

    /// 从 `body` 尚未让开的分流点驶入各条分支、还没有全部让开的其他车辆。
    pub(crate) fn visit_branch_vehicles(
        self,
        vehicle: VehicleHandle,
        body: Body<'a>,
        mut visit: impl FnMut(VehicleHandle),
    ) {
        for (_, point) in body.open_points() {
            for record in self.derived.occupancy.branches.past(point.edge) {
                if record.vehicle != vehicle {
                    visit(record.vehicle);
                }
            }
        }
    }

    /// 间隙不超过 `within_mm` 的最近旁支前车。
    fn nearest_branch_leader(
        self,
        vehicle: VehicleHandle,
        follower: Body<'a>,
        within_mm: i64,
    ) -> Option<BranchLeader> {
        let mut nearest: Option<BranchLeader> = None;
        self.visit_branch_leaders(vehicle, follower, within_mm, |leader| {
            if nearest.is_none_or(|current| leader.rank() < current.rank()) {
                nearest = Some(leader);
            }
        });
        nearest
    }

    /// 最近前车的间隙与拍初速度。`ordinary` 是同一路径上的最近前车。
    pub(crate) fn with_branch_leader(
        self,
        vehicle: VehicleHandle,
        (route, position, length_mm): (&'a CompiledRoute, MotionPosition, u32),
        within_mm: u32,
        ordinary: Option<(i64, u32)>,
    ) -> Option<(i64, u32)> {
        if route.diverges.is_empty() {
            return ordinary;
        }
        let within_mm = ordinary.map_or(i64::from(within_mm), |(gap_mm, _)| gap_mm);
        let branch = Body::new(
            route,
            position.route_edge_index,
            position.progress_mm,
            length_mm,
        )
        .and_then(|body| self.nearest_branch_leader(vehicle, body, within_mm))
        .map(|leader| (leader.link.gap_mm, leader.speed_mm_s));
        // 间隙相同时取较慢的一辆；同速时两者对运动没有区别。
        [ordinary, branch].into_iter().flatten().min()
    }

    /// 间隙不超过 `within_mm` 的最近前车；准入预检时把新车一并考虑。
    pub(crate) fn nearest_leader(
        self,
        vehicle: VehicleHandle,
        follower: Body<'a>,
        within_mm: u32,
    ) -> Option<Leader> {
        let ordinary = self
            .nearest_ordinary_leader(vehicle, follower, within_mm)
            .map(|contact| Leader {
                vehicle: contact.vehicle,
                gap_mm: contact.gap_mm,
                branch: None,
            });
        let within_mm = ordinary.map_or(i64::from(within_mm), |leader| leader.gap_mm);
        let branch = self.nearest_branch_leader(vehicle, follower, within_mm);
        let Some(branch) = branch else {
            return ordinary;
        };
        let nearer = ordinary.filter(|leader| {
            leader.gap_mm < branch.link.gap_mm || self.leader_rank(*leader) <= branch.rank()
        });
        Some(nearer.unwrap_or(Leader {
            vehicle: branch.vehicle,
            gap_mm: branch.link.gap_mm,
            branch: Some(branch.link),
        }))
    }

    /// 同一路径上间隙不超过 `within_mm` 的最近前车；准入预检时把新车一并考虑。
    pub(crate) fn nearest_ordinary_leader(
        self,
        vehicle: VehicleHandle,
        follower: Body<'a>,
        within_mm: u32,
    ) -> Option<LeaderContact> {
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let committed = self.derived.occupancy.nearest_leader(
            vehicle,
            &follower.route.edges,
            follower.cursor,
            follower.progress_mm,
            lengths,
            LeaderQueryHorizon::new(within_mm, within_mm),
            false,
        );
        let Some(new) = self.new_vehicle.filter(|new| new.state.handle != vehicle) else {
            return committed;
        };
        let new = new.state;
        let gap_mm = occupancy_front_gap(
            lengths,
            &follower.route.edges,
            follower.cursor,
            follower.progress_mm,
            &self.compiled_route(new.route)?.edges,
            new.route_edge_index as usize,
            new.progress_mm,
            new.length_mm,
        )
        .filter(|gap| *gap <= i64::from(within_mm));
        match (committed, gap_mm) {
            (Some(contact), Some(gap_mm)) if contact.gap_mm <= gap_mm => Some(contact),
            (_, Some(gap_mm)) => Some(LeaderContact {
                vehicle: new.handle,
                gap_mm,
            }),
            (contact, None) => contact,
        }
    }

    /// 同一路径上的前车参与 [`BranchLeader::rank`] 的比较；只在间隙相同时需要。
    fn leader_rank(self, leader: Leader) -> (i64, u32, u32) {
        let new = self
            .new_vehicle
            .filter(|new| new.state.handle == leader.vehicle);
        let (speed_mm_s, update_sequence) = match new {
            Some(new) => (new.state.speed_mm_s, new.update_sequence),
            None => {
                let state = self.vehicle_state(leader.vehicle);
                (
                    state.map_or(u32::MAX, |state| state.speed_mm_s),
                    state
                        .and_then(|state| {
                            let route = self.compiled_route(state.route)?;
                            let edge = *route.edges.get(state.route_edge_index as usize)?;
                            self.derived
                                .occupancy
                                .update_sequence_on(edge, leader.vehicle)
                        })
                        .unwrap_or(u32::MAX),
                )
            }
        };
        (leader.gap_mm, speed_mm_s, update_sequence)
    }
}
