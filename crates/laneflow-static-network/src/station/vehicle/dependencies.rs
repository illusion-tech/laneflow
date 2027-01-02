//! 编制分析沿原路面域保守取界。按同一走廊的完整读取范围比较，不依赖命中点或摘要。
use super::{
    Cancellation, MeasurementBudget, Path, RearAxleTrace, TrackQuery,
    interval::Interval as I,
    surface::{Horizontal, Patch, shifted},
};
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

/// 同框架内的水平闭盒及向任意方向扩展的半径。仅用于排除相交。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HorizontalRegion {
    frame: CanonicalFrameId,
    center: Horizontal,
    radius: I,
}

impl HorizontalRegion {
    /// 两盒最短距离的下界须严格超过两侧半径之和。未能排除不表示确实接触。
    #[must_use]
    pub fn separate(self, other: Self) -> bool {
        let [x, z] = std::array::from_fn(|i| self.center[i] - other.center[i]);
        let distance = (x.square() + z.square()).sqrt();
        let radii = self.radius + other.radius;
        self.frame == other.frame && distance.finite() && radii.finite() && distance.lo > radii.hi
    }
}

// 用与扫过查询相同的路面多项式和锚点误差，跨行时包含两侧的接缝。
fn section_bounds(
    net: &SharedNetworkRevision,
    road: Road,
    [lo, hi]: [u64; 2],
    budget: &mut MeasurementBudget<'_>,
) -> Option<Horizontal> {
    let rows = net.station_mapping().surface_spans(road);
    if lo > hi || lo < rows.first()?.stations_nm()[0].0 || hi > rows.last()?.stations_nm()[1].0 {
        return None;
    }
    let frame = rows.first()?.frame;
    let first = super::partition(rows, |r| r.stations_nm()[1].0 < lo, &mut budget.0).ok()?;
    let mut bounds: Option<Horizontal> = None;
    let mut end = lo;
    for row in &rows[first..] {
        budget.charge().ok()?;
        if row.frame != frame {
            return None;
        }
        let [(a, _), (b, _)] = row.stations_nm();
        if a > hi {
            break;
        }
        if a > end {
            return None;
        }
        let patch = Patch::new(row);
        let span = patch.parameter(lo.max(a)).hull(patch.parameter(hi.min(b)));
        let [x, _, z] = patch.derivative(span, 0);
        bounds = Some(match bounds {
            None => [x, z],
            Some([u, v]) => [u.hull(x), v.hull(z)],
        });
        end = b;
    }
    bounds.filter(|p| end >= hi && p.iter().all(|v| v.finite()))
}

/// 求原后轴轨迹指定闭区间的水平外包。行程毫米从原起点量起，横移仍取原整程的保守界。
/// 额外半径须包含全部允许姿态和保护范围。额度不足、取消、绑定或求界失败时不给出分离依据。
#[must_use]
pub fn travel_region(
    net: &SharedNetworkRevision,
    query: &TrackQuery<'_>,
    [lo, hi]: [u64; 2],
    radius_m: f64,
    budget: &mut MeasurementBudget<'_>,
) -> Option<HorizontalRegion> {
    budget.charge().ok()?;
    if lo > hi
        || hi > query.trace.length_mm()
        || query.revision != net.network_revision()
        || !radius_m.is_finite()
        || radius_m < 0.
    {
        return None;
    }
    let first = net
        .station_mapping()
        .surface_spans(query.corridor)
        .first()?;
    if first.frame != query.frame {
        return None;
    }
    let frame = net.identity().stable_id(first.frame)?;
    let mut radius = I::point(radius_m);
    let center = match query.trace {
        RearAxleTrace::Corridor(t) => {
            let [start, end] = t.stations_mm;
            // hi 已受起止站位之差限制，反向行驶时交换两端。
            let [a, b] = if start <= end {
                [start + lo, start + hi]
            } else {
                [start - hi, start - lo]
            };
            // 两条线性偏移由 [0,1] 内的权重混合，任意位置都被四个端值包住。
            let mut lateral = 0_f64;
            for d in t.from_m.into_iter().chain(t.to_m) {
                if !d.is_finite() {
                    return None;
                }
                lateral = lateral.max(d.abs());
            }
            radius = radius + I::point(lateral);
            section_bounds(
                net,
                query.corridor,
                [
                    a.checked_mul(super::NM_PER_MM)?,
                    b.checked_mul(super::NM_PER_MM)?,
                ],
                budget,
            )?
        }
        RearAxleTrace::Line(_) => {
            let Path::Line { origin, heading } = Path::bind(query.trace, [0, 0]).ok()? else {
                return None;
            };
            shifted(
                origin,
                heading,
                I::meters(lo.checked_mul(super::NM_PER_MM)?)
                    .hull(I::meters(hi.checked_mul(super::NM_PER_MM)?)),
            )
        }
    };
    Some(HorizontalRegion {
        frame,
        center,
        radius,
    })
}

// 与扫过查询相同，共边用左成员右缘，显式间隔用两缘中线。
// 两种情形均被相邻边缘最大绝对偏移（含各自误差）包住。
fn seam_radius_mm(net: &SharedNetworkRevision, e: &BoundaryExtent) -> Option<u64> {
    let rel = net.traffic().relations();
    let map = net.station_mapping();
    let i = e.left_index as usize;
    let lane_radius = |lane, side: usize| {
        let f = map.lane_footprint(lane)?;
        Some(
            u64::from(
                f.ends_mm
                    .map(|v| v[side].unsigned_abs())
                    .into_iter()
                    .max()?,
            ) + u64::from(f.error_mm),
        )
    };
    match e.owner {
        BoundaryOwner::Section(s) => {
            let lanes = rel.section_lanes(s)?;
            Some(lane_radius(*lanes.get(i)?, 1)?.max(lane_radius(*lanes.get(i + 1)?, 0)?))
        }
        BoundaryOwner::Corridor(road) => {
            let elements = rel.corridor_elements(road)?;
            match *elements.get(i)? {
                CorridorElement::RoadSection(s) => {
                    let left = lane_radius(*rel.section_lanes(s)?.last()?, 1)?;
                    match *elements.get(i + 1)? {
                        CorridorElement::RoadSection(next) => {
                            Some(left.max(lane_radius(*rel.section_lanes(next)?.first()?, 0)?))
                        }
                        CorridorElement::FacilityBand(_) => Some(left),
                    }
                }
                CorridorElement::FacilityBand(b) => {
                    let pos = map.bands.binary_search_by_key(&b, |v| v.ordinal).ok()?;
                    let band = &map.bands[pos];
                    Some(
                        u64::from(band.right_mm.map(i32::unsigned_abs).into_iter().max()?)
                            + u64::from(band.error_mm),
                    )
                }
            }
        }
    }
}

/// 按本修订边界区间表的下标求单条护栏的水平外包。段长和端帽向任意朝向扩张。
/// 非护栏、缺面或锚点范围不完整时不提供分离依据。
#[must_use]
pub fn guardrail_region(
    net: &SharedNetworkRevision,
    index: usize,
    stop: &Cancellation,
) -> Option<HorizontalRegion> {
    let e = net.station_mapping().boundary_extents().get(index)?;
    let first = net.station_mapping().surface_spans(e.corridor).first()?;
    let frame = net.identity().stable_id(first.frame)?;
    let BoundaryPayload::Guardrail {
        anchor_role,
        lateral_mm,
        length_mm,
        radius_mm,
        error_mm,
        ..
    } = e.payload?
    else {
        return None;
    };
    let side = usize::from(anchor_role == 2);
    let anchor = e.stations_nm()[side];
    let error = e.errors_nm()[side];
    // 每条护栏在公共清单中只建一次锚点外包。实际行程另用工况自己的计数器。
    let center = section_bounds(
        net,
        e.corridor,
        [anchor.checked_sub(error)?, anchor.checked_add(error)?],
        &mut MeasurementBudget::new(u32::MAX, stop),
    )?;
    let reach = seam_radius_mm(net, e)?
        + u64::from(lateral_mm.unsigned_abs())
        + u64::from(length_mm)
        + u64::from(radius_mm)
        + 3 * u64::from(error_mm);
    let radius = I::point(reach as f64) / I::point(1000.);
    Some(HorizontalRegion {
        frame,
        center,
        radius,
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
