//! 从一条边枚举可登记的横向交接。候选成员对按结构枚举，再逐项交给
//! [`SharedNetworkRevision::bind_handoff_window`] 验证，使结果与绑定规则保持一致。
use super::binding::owned_stations;
use super::rebind::boundary_rows;
use super::{HandoffBinding, HandoffWindow, NM_PER_MM};
use crate::station::CrossingPermit;
use crate::station::vehicle::sweep::window_permission;
use crate::{
    AccessCell, BoundaryExtent, BoundaryOwner, BoundaryPayload, CorridorElement,
    SharedNetworkRevision, SharedRelationClosure,
};
use core::ops::Bound::{self, Excluded, Included};
use laneflow_static_contract::{
    AccessEffect, AuthoringLaneOrdinal, LaneEdgeOrdinal, ParticipantClassOrdinal,
};

/// 交接目标相对源车道行驶方向所在的一侧。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffTargetSide {
    /// 行驶方向左侧。
    Left,
    /// 行驶方向右侧。
    Right,
}

/// [`SharedNetworkRevision::handoff_targets`] 无法给出结果的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffTargetsError {
    /// 边序号不属于本修订。
    InvalidEdge,
    /// 参与者类别序号不属于本修订。
    InvalidClass,
    /// 该类别在源边禁行。
    SourceDenied,
    /// 源车道所在走廊没有完整开放的站位映射，或没有发布动态横移所需的路面区间。
    Unavailable,
}

/// 一条可登记的横向交接：源边、目标边、结构边界和两边的共同站位。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandoffTarget<'a> {
    binding: HandoffBinding,
    side: HandoffTargetSide,
    direction: u8,
    support: Option<&'a [[u64; 2]]>,
    rows: &'a [BoundaryExtent],
    // 该边界上两个跨越方向的规范允许区间。
    permits: &'a [CrossingPermit],
}

impl<'a> HandoffTarget<'a> {
    /// 源边与目标边，顺序同 [`HandoffWindow::edges`]。
    #[must_use]
    pub const fn edges(&self) -> [LaneEdgeOrdinal; 2] {
        self.binding.window().edges
    }

    /// 结构边界的所有者，取值同 [`HandoffWindow::owner`]。
    #[must_use]
    pub const fn owner(&self) -> BoundaryOwner {
        self.binding.window().owner
    }

    /// 结构边界左成员在所有者有序成员表中的下标，取值同 [`HandoffWindow::left_index`]。
    #[must_use]
    pub const fn left_index(&self) -> u32 {
        self.binding.window().left_index
    }

    /// 目标车道相对源车道行驶方向所在的一侧。
    #[must_use]
    pub const fn side(&self) -> HandoffTargetSide {
        self.side
    }

    /// 两边的共同站位，端点与开端点语义同 [`HandoffBinding::common_stations_mm`]。
    #[must_use]
    pub const fn common_stations_mm(&self) -> [Bound<u64>; 2] {
        self.binding.common_stations_mm()
    }

    /// 静态允许跨越的毫米闭区间，按递增站位逐段求出。
    ///
    /// 允许子区间是该边界在跨越方向上的规范允许区间（设计 §3.3），减去方向相符、按误差
    /// 外扩的禁止行，再与共同站位相交。规范允许区间与命名区间的存储顺序无关，共用锚点的
    /// 允许行在该截面相接。每段原样作为 [`HandoffWindow::stations_mm`] 时都能通过绑定和
    /// 跨修订重绑使用的许可判定。只剩共同站位开端点一个毫米的段不返回。迭代不做堆分配；
    /// 设该边界上的规则行数为 `k`，求出每一段的工作量至多按 `k²` 增长。
    ///
    /// 结果只反映前保险杠交接处的静态跨越规则，不构成申请准入的承诺。
    #[must_use]
    pub fn allowed_stations_mm(&self) -> HandoffAllowedStations<'a> {
        let [lo, hi] = self.common_stations_mm();
        let (low, open_low) = endpoint(lo);
        let (high, open_high) = endpoint(hi);
        let direction = self.direction;
        let start = self.permits.partition_point(|p| p.direction < direction);
        let own = &self.permits[start..];
        HandoffAllowedStations {
            rows: self.rows,
            support: self.support,
            permits: self.permits,
            own: &own[..own.partition_point(|p| p.direction == direction)],
            direction,
            common_mm: [low, high],
            open: [open_low, open_high],
            next_nm: low * NM_PER_MM,
        }
    }

    /// 以给定站位闭区间构造该交接的窗口。
    #[must_use]
    pub const fn window(&self, stations_mm: [u64; 2]) -> HandoffWindow {
        HandoffWindow {
            stations_mm,
            ..self.binding.window()
        }
    }
}

const fn endpoint(bound: Bound<u64>) -> (u64, bool) {
    match bound {
        Included(v) => (v, false),
        Excluded(v) => (v, true),
        // 绑定只给出有界端点。
        Bound::Unbounded => (0, true),
    }
}

/// [`HandoffTarget::allowed_stations_mm`] 返回的惰性迭代器。
#[derive(Clone, Debug)]
pub struct HandoffAllowedStations<'a> {
    support: Option<&'a [[u64; 2]]>,
    rows: &'a [BoundaryExtent],
    // 该边界两个跨越方向的规范允许区间；核验与跨修订重绑传入同一切片，计数一致。
    permits: &'a [CrossingPermit],
    // 跨越方向上的规范允许区间，按低端站位排列，只用于枚举候选段。
    own: &'a [CrossingPermit],
    direction: u8,
    common_mm: [u64; 2],
    open: [bool; 2],
    next_nm: u64,
}

impl HandoffAllowedStations<'_> {
    // 方向相符的禁止行按两端误差向外扩，半开，单位纳米。
    fn deny_rows(&self) -> impl Iterator<Item = [u64; 2]> + '_ {
        let direction = self.direction;
        self.rows
            .iter()
            .filter(move |e| {
                matches!(e.payload, Some(BoundaryPayload::Rule { directions, effect: 2 })
                    if directions & direction != 0)
            })
            .map(|e| {
                let [lo, hi] = e.stations_nm();
                let [a, b] = e.errors_nm();
                [lo.saturating_sub(a), hi.saturating_add(b)]
            })
    }

    /// 与登记该窗口后跨修订重绑检查的站位相同：共同站位的开端点按 1 纳米排除。
    fn permitted(&self, [lo, hi]: [u64; 2]) -> bool {
        if lo > hi {
            return false;
        }
        let [low, high] = self.common_mm;
        let lo_nm = lo * NM_PER_MM + u64::from(lo == low && self.open[0]);
        let hi_nm = (hi * NM_PER_MM).saturating_sub(u64::from(hi == high && self.open[1]));
        lo_nm <= hi_nm
            && window_permission(self.rows, self.permits, [lo_nm, hi_nm], self.direction).is_ok()
    }
}

// 规范允许区间以米记，取其内的整纳米范围。
fn permit_nm(p: &CrossingPermit) -> [u64; 2] {
    let [lo, hi] = p.stations_m.map(|m| (m * 1e9).max(0.));
    [lo.ceil() as u64, hi.floor() as u64]
}

impl Iterator for HandoffAllowedStations<'_> {
    type Item = [u64; 2];

    fn next(&mut self) -> Option<[u64; 2]> {
        let [low, high] = self.common_mm;
        let end_nm = high * NM_PER_MM;
        loop {
            let from = self.next_nm;
            // 首个高端越过当前位置的规范允许区间。
            let i = self.own.partition_point(|p| permit_nm(p)[1] <= from);
            let [plo, phi] = permit_nm(self.own.get(i)?);
            let mut start = plo.max(from);
            // 车轮支撑物理端面闭合，允许规则仍按半开区间。仅访问当前相交的支撑。
            let mut limit = phi;
            if let Some(support) = self.support {
                let i = support.partition_point(|s| s[1] * NM_PER_MM < start);
                let &[lo, hi] = support.get(i)?;
                start = start.max(lo * NM_PER_MM);
                limit = limit.min((hi * NM_PER_MM).saturating_add(1));
            }
            if start > end_nm {
                self.next_nm = u64::MAX;
                return None;
            }
            // 越过覆盖该位置的禁止行。
            while let Some(skip) = self
                .deny_rows()
                .filter(|[lo, hi]| *lo <= start && start < *hi)
                .map(|[_, hi]| hi)
                .max()
            {
                start = skip;
            }
            if start >= limit {
                self.next_nm = start.max(limit);
                continue;
            }
            let stop = self
                .deny_rows()
                .map(|[lo, _]| lo)
                .filter(|lo| *lo > start)
                .fold(limit, u64::min);
            self.next_nm = stop;
            let lo = start.div_ceil(NM_PER_MM).max(low);
            let hi = ((stop - 1) / NM_PER_MM).min(high);
            if lo > hi {
                continue;
            }
            // 区间端点恰在锚点时，许可判定的外向舍入可能不接受该毫米，向内收一毫米。
            let inner = hi.saturating_sub(1);
            for (a, b) in [(lo, hi), (lo, inner), (lo + 1, hi), (lo + 1, inner)] {
                if self.permitted([a, b]) {
                    return Some([a, b]);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Neighbor {
    owner: BoundaryOwner,
    left_index: u32,
    lane: AuthoringLaneOrdinal,
    // 参考方向上的跨越方向：1 向右、2 向左。
    direction: u8,
    side: HandoffTargetSide,
}

/// [`SharedNetworkRevision::handoff_targets`] 返回的惰性迭代器。
#[derive(Clone)]
pub struct HandoffTargets<'a> {
    network: &'a SharedNetworkRevision,
    from: LaneEdgeOrdinal,
    class: Option<ParticipantClassOrdinal>,
    source_mm: [u64; 2],
    increasing: bool,
    length_mm: u64,
    neighbors: [Option<Neighbor>; 2],
    side: usize,
    cursor: Option<(usize, usize)>,
    last: Option<LaneEdgeOrdinal>,
}

fn passable(cell: Option<AccessCell>) -> Option<bool> {
    Some(match cell? {
        AccessCell::Unconstrained => true,
        AccessCell::Decided { effect, .. } => effect == AccessEffect::Allow,
    })
}

impl HandoffTargets<'_> {
    /// 目标车道在源边站位域内的分段，按行驶方向。
    fn segments(&self, lane: AuthoringLaneOrdinal) -> Option<(usize, usize)> {
        let m = self.network.station_mapping();
        let row = m.lanes.get(lane.index()).copied().flatten()?;
        let start = row.spans.start() as usize;
        let segments = row.spans.slice(&m.segments);
        let [lo, hi] = self.source_mm;
        let range = |s: &crate::station::Segment| {
            let [a, b] = s.map.stations_mm();
            [a.min(b), a.max(b)]
        };
        let first = if self.increasing {
            segments.partition_point(|s| range(s)[1] < lo)
        } else {
            segments.partition_point(|s| range(s)[0] > hi)
        };
        let end = first
            + segments[first..]
                .iter()
                .take_while(|s| range(s)[0] <= hi && range(s)[1] >= lo)
                .count();
        Some((start + first, start + end))
    }
}

impl<'a> Iterator for HandoffTargets<'a> {
    type Item = HandoffTarget<'a>;

    fn next(&mut self) -> Option<HandoffTarget<'a>> {
        let network = self.network;
        let m = network.station_mapping();
        let relations = network.traffic().relations();
        while self.side < 2 {
            let Some(neighbor) = self.neighbors[self.side] else {
                self.side += 1;
                continue;
            };
            let (index, end) = match self.cursor {
                Some(c) => c,
                None => self.segments(neighbor.lane).unwrap_or((0, 0)),
            };
            if index >= end {
                self.side += 1;
                self.cursor = None;
                self.last = None;
                continue;
            }
            self.cursor = Some((index + 1, end));
            let edge = m.segments[index].edge;
            if self.last == Some(edge) {
                continue;
            }
            self.last = Some(edge);
            if let Some(class) = self.class
                && passable(relations.edge_access(edge, class)) != Some(true)
            {
                continue;
            }
            let window = HandoffWindow {
                edges: [self.from, edge],
                owner: neighbor.owner,
                left_index: neighbor.left_index,
                stations_mm: [0, self.length_mm],
            };
            if let Ok(binding) = network.bind_handoff_window(network.network_revision(), window) {
                return Some(HandoffTarget {
                    binding,
                    support: m.traversable_gap_support(window.owner, window.left_index),
                    side: neighbor.side,
                    direction: neighbor.direction,
                    rows: boundary_rows(network, window),
                    permits: m.crossing_permits(window.owner, window.left_index),
                });
            }
        }
        None
    }
}

/// 源车道在参考方向左、右两侧的相邻成员。
fn neighbors(
    r: &SharedRelationClosure,
    lane: AuthoringLaneOrdinal,
) -> Option<[Option<Neighbor>; 2]> {
    let section = r.authoring_section(lane)?;
    let corridor = r.section_corridor(section)?;
    let lanes = r.section_lanes(section)?;
    let i = lanes.iter().position(|&l| l == lane)?;
    let seam = |offset: isize| {
        let elements = r.corridor_elements(corridor)?;
        let p = elements
            .iter()
            .position(|&e| e == CorridorElement::RoadSection(section))?;
        let q = p.checked_add_signed(offset)?;
        let CorridorElement::RoadSection(other) = *elements.get(q)? else {
            return None;
        };
        let members = r.section_lanes(other)?;
        let lane = *if offset < 0 {
            members.last()
        } else {
            members.first()
        }?;
        Some((BoundaryOwner::Corridor(corridor), p.min(q), lane))
    };
    let left = if i > 0 {
        Some((BoundaryOwner::Section(section), i - 1, lanes[i - 1]))
    } else {
        seam(-1)
    };
    let right = if i + 1 < lanes.len() {
        Some((BoundaryOwner::Section(section), i, lanes[i + 1]))
    } else {
        seam(1)
    };
    let build = |found: Option<(BoundaryOwner, usize, AuthoringLaneOrdinal)>, direction| {
        let (owner, left_index, lane) = found?;
        Some(Neighbor {
            owner,
            left_index: u32::try_from(left_index).ok()?,
            lane,
            direction,
            side: HandoffTargetSide::Left,
        })
    };
    // 源车道是边界右成员时向左跨越，否则向右，与行驶方向无关。
    Some([build(left, 2), build(right, 1)])
}

impl SharedNetworkRevision {
    /// 从一条车道边枚举可登记的横向交接。
    ///
    /// 候选为同一区段内左右相邻的车道；源车道是区段最外侧成员时，再取走廊元素表中紧邻
    /// 区段面向接缝的最外侧车道。隔着设施带等非区段元素的区段不配对。两车道须同属一个
    /// 走廊、行驶方向相同。目标车道在源边站位域内切成多条边时按目标边逐项返回。共同站位
    /// 为空或只剩行驶下游开端点的目标边不返回。
    ///
    /// 结果先列行驶方向左侧、再列右侧；同侧按目标边沿行驶方向的先后排列。每一项按其共同
    /// 站位构造的窗口都能通过 [`Self::bind_handoff_window`]；`class` 为 `None` 时，源边与
    /// 任一目标边能通过绑定的每个成员对都出现在结果中。
    ///
    /// `Some(class)` 先检查源边的通行资格，再省去该类别禁行的目标边；仅
    /// [`AccessCell::Unconstrained`] 或明确放行才保留。跨越规则不区分车型。
    ///
    /// 查询只读取源车道所在区段、必要时相邻一个区段、目标车道在源边站位域内的分段，以及
    /// 结构边界上的命名区间，不扫描全图，迭代不做堆分配。不属于区段编制车道的边，包括
    /// 路口内部边，成功返回空迭代器。
    ///
    /// # Errors
    ///
    /// 边或类别序号越界分别返回 [`HandoffTargetsError::InvalidEdge`]、
    /// [`HandoffTargetsError::InvalidClass`]；该类别在源边禁行时返回
    /// [`HandoffTargetsError::SourceDenied`]；源车道所在走廊没有完整开放站位映射或
    /// 没有发布路面区间时返回 [`HandoffTargetsError::Unavailable`]。
    pub fn handoff_targets(
        &self,
        from: LaneEdgeOrdinal,
        class: Option<ParticipantClassOrdinal>,
    ) -> Result<HandoffTargets<'_>, HandoffTargetsError> {
        let traffic = self.traffic();
        if from.index() >= traffic.lane_edge_count() as usize {
            return Err(HandoffTargetsError::InvalidEdge);
        }
        let r = traffic.relations();
        if let Some(class) = class {
            if r.participant_class(class).is_none() {
                return Err(HandoffTargetsError::InvalidClass);
            }
            match passable(r.edge_access(from, class)) {
                None => return Err(HandoffTargetsError::InvalidClass),
                Some(false) => return Err(HandoffTargetsError::SourceDenied),
                Some(true) => {}
            }
        }
        let mut targets = HandoffTargets {
            network: self,
            from,
            class,
            source_mm: [0, 0],
            increasing: true,
            length_mm: 0,
            neighbors: [None; 2],
            side: 2,
            cursor: None,
            last: None,
        };
        let Some(found) = r
            .lane_edge_authoring_lane(from)
            .and_then(|lane| Some((r.section_corridor(r.authoring_section(lane)?)?, lane)))
        else {
            return Ok(targets);
        };
        let (corridor, lane) = found;
        let Some([left, right]) = neighbors(r, lane) else {
            return Ok(targets);
        };
        let m = self.station_mapping();
        let Some(domain) = m.corridor_domain(corridor) else {
            return Err(HandoffTargetsError::Unavailable);
        };
        if m.surface_spans(corridor).is_empty() {
            return Err(HandoffTargetsError::Unavailable);
        }
        let source = owned_stations(m, from).map_err(|_| HandoffTargetsError::Unavailable)?;
        if source.corridor != corridor {
            return Err(HandoffTargetsError::Unavailable);
        }
        let side = |n: Option<Neighbor>, side| n.map(|n| Neighbor { side, ..n });
        // 逆参考方向行驶时，参考方向右侧是行驶方向左侧。
        let [travel_left, travel_right] = if source.increasing {
            [left, right]
        } else {
            [right, left]
        };
        targets.neighbors = [
            side(travel_left, HandoffTargetSide::Left),
            side(travel_right, HandoffTargetSide::Right),
        ];
        targets.source_mm = source.stations_mm;
        targets.increasing = source.increasing;
        targets.length_mm = domain.length_mm();
        targets.side = 0;
        Ok(targets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::station::vehicle::{Failure, PermitScratch, push_crossing_permits};
    use laneflow_static_contract::{RoadCorridorOrdinal, RoadSectionOrdinal};

    #[test]
    fn returned_windows_pass_the_check_rebind_runs_at_the_work_limit() {
        // 16,380 条覆盖全段的双向允许规则：只传单方向切片时核验恰好用满 16,384 次，
        // 而重绑传入两个方向的完整切片，需要 16,386 次。查询不得返回重绑会拒绝的窗口。
        let rows: Vec<_> = (0..16_380u32)
            .map(|i| {
                let key = format!("r{i:05}");
                let mut name = [0; 53];
                name[..key.len()].copy_from_slice(key.as_bytes());
                BoundaryExtent {
                    owner: BoundaryOwner::Section(RoadSectionOrdinal::from_raw(0)),
                    corridor: RoadCorridorOrdinal::from_raw(0),
                    left_index: 0,
                    kind: 1,
                    stations_mm: [0, 60_000],
                    errors_mm: [1, 1],
                    payload: Some(BoundaryPayload::Rule {
                        directions: 3,
                        effect: 1,
                    }),
                    name,
                    name_len: key.len() as u8,
                }
            })
            .collect();
        let mut scratch = PermitScratch::new(
            Vec::with_capacity(rows.len()),
            Vec::with_capacity(rows.len()),
            Vec::with_capacity(2 * rows.len()),
        );
        let mut permits = Vec::new();
        push_crossing_permits(&rows, &mut scratch, &mut |p| permits.push(p));
        assert_eq!(permits.len(), 2);
        let own = &permits[..1];
        let stations = HandoffAllowedStations {
            support: None,
            rows: &rows,
            permits: &permits,
            own,
            direction: 1,
            common_mm: [0, 60_000],
            open: [false, false],
            next_nm: 0,
        };
        let rebind = |[lo, hi]: [u64; 2]| {
            window_permission(&rows, &permits, [lo * NM_PER_MM, hi * NM_PER_MM], 1)
        };
        // 同一窗口只用单方向切片核验时通过，重绑的完整切片耗尽预算。
        assert_eq!(
            window_permission(&rows, own, [2 * NM_PER_MM, 59_998 * NM_PER_MM], 1),
            Ok(())
        );
        assert_eq!(rebind([2, 59_998]), Err(Failure::WorkLimit));
        for window in stations {
            assert_eq!(rebind(window), Ok(()), "{window:?}");
        }
    }
}
