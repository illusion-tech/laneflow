//! 编制分析沿原路面域保守取界。按同一走廊的完整读取范围比较，不依赖命中点或摘要。
use super::{Cancellation, interval::Interval as I, surface::Patch};
use crate::{
    BoundaryExtent, BoundaryOwner, BoundaryPayload, CorridorElement, SharedNetworkRevision,
    SharedStationMapping,
};
use laneflow_static_contract::{CanonicalFrameId, RoadCorridorOrdinal as Road};

/// 规范坐标中覆盖整条走廊及其具名实体的闭盒。坐标按 x、y、z 排列，单位米。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoadRegion {
    /// 所属规范框架的稳定身份。
    pub frame: CanonicalFrameId,
    /// 含路面、路幅和实体。未声明实体时仍覆盖全部可查询路面。
    pub bounds_m: [[f64; 2]; 3],
    /// 仅实体可能占据的空间。没有实体时为空。
    pub obstacles_m: Option<[[f64; 2]; 3]>,
}

/// 比较局部内容与查找代价。序号或索引布局变化时不能直接转用计数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoadMatch {
    /// 读取内容和访问次序都相同。
    Exact,
    /// 读取对象相同，访问索引时的逻辑用量可能变化。
    IndexChanged,
    /// 内容、绑定有变化或缺少依据。
    Changed,
}

fn extents(map: &SharedStationMapping, owner: BoundaryOwner) -> (usize, &[BoundaryExtent]) {
    let a = map.extents.partition_point(|e| e.owner < owner);
    let b = map.extents[a..].partition_point(|e| e.owner == owner);
    (a, &map.extents[a..a + b])
}

#[derive(Default)]
struct Widths {
    road: u64,
    solid: Option<(u64, i64, i64)>,
}

impl Widths {
    fn horizontal(&mut self, mm: i32, error: u32) {
        self.road = self
            .road
            .max(u64::from(mm.unsigned_abs()) + u64::from(error));
    }

    fn owner(
        &mut self,
        map: &SharedStationMapping,
        owner: BoundaryOwner,
        stop: &Cancellation,
    ) -> Option<()> {
        for e in extents(map, owner).1 {
            if stop.is_cancelled() {
                return None;
            }
            let (width, lo, hi) = match e.payload? {
                BoundaryPayload::Rule { .. } => continue,
                BoundaryPayload::Guardrail {
                    lateral_mm,
                    length_mm,
                    radius_mm,
                    heights_mm,
                    error_mm,
                    ..
                } => (
                    u64::from(lateral_mm.unsigned_abs())
                        + u64::from(length_mm)
                        + u64::from(radius_mm)
                        + 3 * u64::from(error_mm),
                    i64::from(heights_mm[0]) - i64::from(error_mm),
                    i64::from(heights_mm[1]) + i64::from(error_mm),
                ),
                BoundaryPayload::Curb { ends_mm, error_mm } => (
                    u64::from(
                        ends_mm
                            .iter()
                            .flat_map(|v| &v[..2])
                            .map(|x| x.unsigned_abs())
                            .max()?,
                    ) + u64::from(error_mm),
                    i64::from(ends_mm[0][2].min(ends_mm[1][2])) - i64::from(error_mm),
                    i64::from(ends_mm[0][3].max(ends_mm[1][3])) + i64::from(error_mm),
                ),
            };
            let (w, a, b) = self.solid.unwrap_or((width, lo, hi));
            self.solid = Some((w.max(width), a.min(lo), b.max(hi)));
        }
        Some(())
    }
}

/// 从完整发布曲线和误差计算三维外包。取消、缺面、框架或尺寸不可核清时返回空。
#[must_use]
pub fn road_region(
    net: &SharedNetworkRevision,
    road: Road,
    stop: &Cancellation,
) -> Option<RoadRegion> {
    let map = net.station_mapping();
    let rows = map.surface_spans(road);
    let first = rows.first()?;
    let frame = net.identity().stable_id(first.frame)?;
    let mut center = Patch::new(first).derivative(I::UNIT, 0);
    for row in rows {
        if stop.is_cancelled() || row.frame != first.frame {
            return None;
        }
        let p = Patch::new(row).derivative(I::UNIT, 0);
        center = std::array::from_fn(|i| center[i].hull(p[i]));
    }
    let rel = net.traffic().relations();
    let mut widths = Widths::default();
    widths.owner(map, BoundaryOwner::Corridor(road), stop)?;
    for &element in rel.corridor_elements(road)? {
        if stop.is_cancelled() {
            return None;
        }
        match element {
            CorridorElement::RoadSection(s) => {
                widths.owner(map, BoundaryOwner::Section(s), stop)?;
                for &lane in rel.section_lanes(s)? {
                    if stop.is_cancelled() {
                        return None;
                    }
                    let f = map.lane_footprint(lane)?;
                    for x in f.ends_mm.into_iter().flatten() {
                        widths.horizontal(x, f.error_mm);
                    }
                }
            }
            CorridorElement::FacilityBand(b) => {
                let pos = map.bands.binary_search_by_key(&b, |v| v.ordinal).ok()?;
                let band = &map.bands[pos];
                for x in band.left_mm.into_iter().chain(band.right_mm) {
                    widths.horizontal(x, band.error_mm);
                }
            }
        }
    }
    // 所有长度均由有限个 32 位毫米量相加，转为 f64 无损。平面内不假设车道法向。
    let meters = |mm: i64| I::point(mm as f64) / I::point(1000.);
    let widen = |w: u64, height: I| {
        let r = meters(w as i64).hi;
        [
            center[0].with_error(r),
            center[1] + height,
            center[2].with_error(r),
        ]
    };
    let mut bounds = widen(widths.road, I::ZERO);
    let obstacles_m = widths.solid.map(|(w, a, b)| {
        let solid = widen(widths.road + w, meters(a).hull(meters(b)));
        bounds = std::array::from_fn(|i| bounds[i].hull(solid[i]));
        solid.map(I::bounds)
    });
    bounds.into_iter().all(I::finite).then_some(RoadRegion {
        frame,
        bounds_m: bounds.map(I::bounds),
        obstacles_m,
    })
}

// 分区查找每探测一行扣一项。总长度和相应键的插入位置相同，所有比较的分支才相同。
// 另查整个所有者的内容和顺序，包含空查询、未命中的实体与未走到的控制分支。
struct Comparison<'a> {
    old: &'a SharedStationMapping,
    new: &'a SharedStationMapping,
    stop: &'a Cancellation,
    layout: bool,
}

impl Comparison<'_> {
    fn owner(&mut self, owner: BoundaryOwner, members: usize) -> bool {
        if members < 2 {
            return true;
        }
        let (a, b) = (self.old, self.new);
        let (i, left) = extents(a, owner);
        let (j, right) = extents(b, owner);
        self.layout &= i == j
            && a.extents.len() == b.extents.len()
            && a.permits.len() == b.permits.len()
            && a.gaps.len() == b.gaps.len();
        if left.len() != right.len() {
            return false;
        }
        for (x, y) in left.iter().zip(right) {
            if self.stop.is_cancelled() || x != y {
                return false;
            }
        }
        let first_permit =
            |m: &SharedStationMapping| m.permits.partition_point(|v| v.owner < owner);
        let first_gap = |m: &SharedStationMapping| m.gaps.partition_point(|v| v.owner < owner);
        self.layout &= first_permit(a) == first_permit(b) && first_gap(a) == first_gap(b);
        for index in 0..members - 1 {
            if self.stop.is_cancelled() {
                return false;
            }
            let k = index as u32;
            let x = a.crossing_permits(owner, k);
            let y = b.crossing_permits(owner, k);
            if x.len() != y.len() {
                return false;
            }
            for (u, v) in x.iter().zip(y) {
                if self.stop.is_cancelled()
                    || u != v
                    || u.stations_m.map(f64::to_bits) != v.stations_m.map(f64::to_bits)
                {
                    return false;
                }
            }
            match (a.gap_at(owner, k), b.gap_at(owner, k)) {
                (None, None) => (),
                (Some(u), Some(v)) if u == v => {
                    for (x, y) in a.named_support(u).iter().zip(b.named_support(v)) {
                        if self.stop.is_cancelled() || x != y {
                            return false;
                        }
                    }
                    for (x, y) in u
                        .covered
                        .slice(&a.covered)
                        .iter()
                        .zip(v.covered.slice(&b.covered))
                    {
                        if self.stop.is_cancelled() || x != y {
                            return false;
                        }
                    }
                }
                _ => return false,
            }
        }
        true
    }
}

fn compare(
    old: &SharedNetworkRevision,
    new: &SharedNetworkRevision,
    c: Road,
    stop: &Cancellation,
) -> Option<RoadMatch> {
    let (a, b) = (old.station_mapping(), new.station_mapping());
    let (p, q) = (old.traffic().relations(), new.traffic().relations());
    let (x, y) = (old.identity(), new.identity());
    if x.stable_id(c)? != y.stable_id(c)?
        || a.corridor_domain(c)? != b.corridor_domain(c)?
        || p.corridor_reference_section(c) != q.corridor_reference_section(c)
    {
        return None;
    }
    let (l, r) = (a.surface_spans(c), b.surface_spans(c));
    if l.len() != r.len() || l.is_empty() {
        return None;
    }
    for (u, v) in l.iter().zip(r) {
        if stop.is_cancelled()
            || u.frame != v.frame
            || x.stable_id(u.frame)? != y.stable_id(v.frame)?
            || u.stations_mm != v.stations_mm
            || u.jets.map(|jet| jet.map(f32::to_bits)) != v.jets.map(|jet| jet.map(f32::to_bits))
            || u.derivative_errors.map(f32::to_bits) != v.derivative_errors.map(f32::to_bits)
        {
            return None;
        }
    }
    let mut cmp = Comparison {
        old: a,
        new: b,
        stop,
        layout: a.surface.len() == b.surface.len()
            && a.surface.partition_point(|v| v.corridor < c)
                == b.surface.partition_point(|v| v.corridor < c)
            && a.footprints.len() == b.footprints.len(),
    };
    let (l, r) = (p.corridor_elements(c)?, q.corridor_elements(c)?);
    if l.len() != r.len() || !cmp.owner(BoundaryOwner::Corridor(c), l.len()) {
        return None;
    }
    for (&u, &v) in l.iter().zip(r) {
        if stop.is_cancelled() || u != v {
            return None;
        }
        match u {
            CorridorElement::RoadSection(s) => {
                let (left, right) = (p.section_lanes(s)?, q.section_lanes(s)?);
                if x.stable_id(s)? != y.stable_id(s)?
                    || p.section_kind(s) != q.section_kind(s)
                    || left.len() != right.len()
                    || !cmp.owner(BoundaryOwner::Section(s), left.len())
                {
                    return None;
                }
                for (&lane, &other) in left.iter().zip(right) {
                    if stop.is_cancelled()
                        || lane != other
                        || x.stable_id(lane)? != y.stable_id(lane)?
                        || a.lane_footprint(lane)? != b.lane_footprint(lane)?
                    {
                        return None;
                    }
                    cmp.layout &= a.footprints.partition_point(|f| f.lane < lane)
                        == b.footprints.partition_point(|f| f.lane < lane);
                    let (from, to) = (p.authoring_edge_chain(lane)?, q.authoring_edge_chain(lane)?);
                    if from.len() != to.len() {
                        return None;
                    }
                    for (&e, &f) in from.iter().zip(to) {
                        if stop.is_cancelled()
                            || e != f
                            || x.stable_id(e)? != y.stable_id(f)?
                            || a.edge_stations_mm(e) != b.edge_stations_mm(f)
                        {
                            return None;
                        }
                    }
                }
            }
            CorridorElement::FacilityBand(id) => {
                let i = a.bands.binary_search_by_key(&id, |v| v.ordinal).ok()?;
                let j = b.bands.binary_search_by_key(&id, |v| v.ordinal).ok()?;
                cmp.layout &= a.bands.len() == b.bands.len() && i == j;
                let (u, v) = (&a.bands[i], &b.bands[j]);
                if x.stable_id(id)? != y.stable_id(id)?
                    || u.corridor != v.corridor
                    || u.left_mm != v.left_mm
                    || u.right_mm != v.right_mm
                    || u.error_mm != v.error_mm
                {
                    return None;
                }
            }
        }
    }
    Some(if cmp.layout {
        RoadMatch::Exact
    } else {
        RoadMatch::IndexChanged
    })
}

/// 在相同序号下同时核实稳定身份、字段、归属、顺序及查找成本。不能证明相同时返回变化。
/// 取消后调用方须丢弃整批结果。
#[must_use]
pub fn compare_road(
    old: &SharedNetworkRevision,
    new: &SharedNetworkRevision,
    road: Road,
    stop: &Cancellation,
) -> RoadMatch {
    compare(old, new, road, stop).unwrap_or(RoadMatch::Changed)
}
