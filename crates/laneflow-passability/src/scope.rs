//! 指定范围先对照当前候选，再保留有可能进入该范围的整条行程。
use crate::{
    Cancellation, Error, FullNetwork, Link, Requirement, Strategy, Target, Trial, Via,
    budget::Reservation,
};
use laneflow_static_contract::{
    CanonicalFrameId, LaneEdgeOrdinal, ManeuverPathOrdinal, RoadCorridorId, RoadCorridorKind,
    RoadCorridorOrdinal,
};
use laneflow_static_network::{
    SharedNetworkRevision,
    vehicle::{self, BodyEnvelope, MeasurementBudget, RearAxleTrace, RoadRegion},
};

/// 道路按走廊稳定身份，车型载荷按清单中的目标严格递增。两个集合都不能为空。
#[derive(Debug)]
pub struct Selection<'a> {
    pub plan: &'a FullNetwork<'a>,
    pub roads: &'a [RoadCorridorId],
    pub targets: &'a [Target],
}

/// 该工况所有可能运动、辅助点和保护范围的保守闭盒，包含前后延续。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Envelope {
    pub frame: CanonicalFrameId,
    pub bounds_m: [[f64; 2]; 3],
}

impl Envelope {
    /// 尚无跨框架变换证据时不能推断分离。相切仍算相交。
    pub(crate) fn touches(self, frame: CanonicalFrameId, bounds: [[f64; 2]; 3]) -> bool {
        self.frame != frame
            || self
                .bounds_m
                .into_iter()
                .zip(bounds)
                .all(|([a, b], [x, y])| a <= y && x <= b)
    }
}

pub(crate) fn check(stop: &Cancellation) -> Result<(), Error> {
    if stop.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

pub(crate) fn storage<T>(count: usize) -> Result<Vec<T>, Error> {
    let mut rows = Vec::new();
    #[cfg(test)]
    let count = crate::allocation_tests::capacity(count);
    rows.try_reserve_exact(count)
        .map_err(|_| Error::Allocation)?;
    Ok(rows)
}

pub(crate) struct Road {
    pub id: RoadCorridorId,
    pub region: Option<RoadRegion>,
    solids: std::ops::Range<usize>,
}

#[derive(Default)]
pub(crate) struct Catalog {
    pub roads: Vec<Road>,
    solids: Vec<usize>,
    rails: Vec<Option<vehicle::HorizontalRegion>>,
}

// 每次只保存尚未访问的右段终点。按 5 米闭段的个数对半分，深度至多为 u64 的位数。
// 分离检查先于车身求证，两者不同时使用暂存。
const RIGHT_ENDS: usize = u64::BITS as usize;
const _: () = assert!(size_of::<[u64; RIGHT_ENDS]>() <= crate::motion::SCRATCH_BYTES);

fn separated(
    net: &SharedNetworkRevision,
    query: &vehicle::TrackQuery<'_>,
    radius: f64,
    mut area: vehicle::HorizontalRegion,
    rail: vehicle::HorizontalRegion,
    budget: &mut MeasurementBudget<'_>,
    stop: &Cancellation,
) -> Result<bool, Error> {
    let mut pending = [0; RIGHT_ENDS];
    let mut depth = 0;
    let mut start = 0;
    let mut end = query.trace.length_mm();
    loop {
        check(stop)?;
        if budget.charge().is_err() {
            return Ok(false);
        }
        if area.separate(rail) {
            if depth == 0 {
                return Ok(true);
            }
            depth -= 1;
            start = end;
            end = pending[depth];
        } else {
            // 包括静止点和不足一段的尾窗。只有严格分离才能跳过整组闭段。
            let step = crate::windows::BASE_LENGTH_MM;
            let cells = (end - start).div_ceil(step);
            if cells <= 1 {
                return Ok(false);
            }
            pending[depth] = end;
            depth += 1;
            end = start + cells / 2 * step;
        }
        let Some(part) = vehicle::travel_region(net, query, [start, end], radius, budget) else {
            return Ok(false);
        };
        area = part;
    }
}

impl Catalog {
    pub fn build(
        net: &SharedNetworkRevision,
        stop: &Cancellation,
        res: &mut Reservation,
    ) -> Result<Self, Error> {
        let n = net
            .traffic()
            .entity_counts()
            .typed_count::<RoadCorridorKind>() as usize;
        res.public::<Road>(n)?;
        let mut roads = storage(n)?;
        for i in 0..n {
            check(stop)?;
            let ordinal =
                RoadCorridorOrdinal::try_from_usize(i).map_err(|_| Error::InvalidManifest)?;
            let id = net
                .identity()
                .stable_id(ordinal)
                .ok_or(Error::InvalidManifest)?;
            let region = vehicle::road_region(net, ordinal, stop);
            roads.push(Road {
                id,
                region,
                solids: 0..0,
            });
        }
        // 按走廊分组。全走廊已分离时，每个工况无需再逐段访问护栏。
        let extents = net.station_mapping().boundary_extents();
        let mut count = 0;
        let mut owners = 0;
        for extent in extents {
            check(stop)?;
            if extent.kind == 2 {
                let road = &mut roads[extent.corridor.index()];
                owners += usize::from(road.solids.is_empty());
                road.solids.end += 1;
                count += 1;
            }
        }
        res.public::<usize>(owners)?;
        res.public::<Option<vehicle::HorizontalRegion>>(count)?;
        let mut solids = storage(owners)?;
        let mut rails = storage(count)?;
        for (i, road) in roads.iter_mut().enumerate() {
            check(stop)?;
            if !road.solids.is_empty() {
                solids.push(i);
                let start = rails.len();
                for _ in 0..road.solids.end {
                    check(stop)?;
                    rails.push(None);
                }
                road.solids = start..start;
            }
        }
        for (index, extent) in extents.iter().enumerate() {
            check(stop)?;
            if extent.kind == 2 {
                let road = &mut roads[extent.corridor.index()];
                rails[road.solids.end] = vehicle::guardrail_region(net, index, stop);
                road.solids.end += 1;
            }
        }
        Ok(Self {
            roads,
            solids,
            rails,
        })
    }

    /// 复用前按走廊核对实际参与筛选和分离的外包及护栏次序。
    pub fn same_bounds(
        &self,
        other: &Self,
        index: usize,
        stop: &Cancellation,
    ) -> Result<bool, Error> {
        let a = &self.roads[index];
        let b = &other.roads[index];
        if a.region != b.region || a.solids.len() != b.solids.len() {
            return Ok(false);
        }
        for (i, j) in a.solids.clone().zip(b.solids.clone()) {
            check(stop)?;
            if self.rails[i] != other.rails[j] {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 其他走廊上的物理实体不能靠同层求高或空查询排除。只有证明分离才不影响通过。
    pub fn foreign(
        &self,
        net: &SharedNetworkRevision,
        t: &Trial<'_>,
        area: Option<Envelope>,
        stop: &Cancellation,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<Option<RoadCorridorId>, Error> {
        if self.solids.is_empty() {
            return Ok(None);
        }
        let mut travel = None;
        let length = t.track.trace.length_mm();
        let radius = Self::radius(t);
        for &i in &self.solids {
            check(stop)?;
            if i == t.track.corridor.index() {
                continue;
            }
            let r = &self.roads[i];
            if let (Some(a), Some(b)) = (area, r.region)
                && let Some(box_m) = b.obstacles_m
                && !a.touches(b.frame, box_m)
            {
                continue;
            }
            // 只有完整外包相交时才做局部分离证明。筛选和变更传播仍用原全走廊范围。
            if area.is_none() || r.region.is_none() {
                return Ok(Some(r.id));
            }
            for &rail in &self.rails[r.solids.clone()] {
                check(stop)?;
                let Some(rail) = rail else {
                    return Ok(Some(r.id));
                };
                let Some(whole) = travel.get_or_insert_with(|| {
                    vehicle::travel_region(net, &t.track, [0, length], radius, budget)
                }) else {
                    return Ok(Some(r.id));
                };
                if !separated(net, &t.track, radius, *whole, rail, budget, stop)? {
                    return Ok(Some(r.id));
                }
            }
        }
        Ok(None)
    }

    fn radius(t: &Trial<'_>) -> f64 {
        let sum = |x: f64, y: f64| (x + y).next_up();
        let max_abs = |[a, b]: [f64; 2]| a.abs().max(b.abs());
        // 任一旋转下各局部轴向量的分量都不超过 1。按整盒取界，不依赖已找到的姿态。
        let radius = |b: BodyEnvelope| {
            sum(
                sum(b.front_from_rear_m.max(b.rear_overhang_m), b.half_width_m),
                max_abs(b.heights_m),
            )
        };
        let mut size = radius(t.body);
        if let Strategy::VariableBody(control) = t.strategy {
            let extra = crate::Witness::state_bound(control.domain.map(max_abs), t.body);
            // 扫过还要查沿三个局部轴分别扩大的保守盒。
            size = sum(size, (3. * extra).next_up());
            if let Some(b) = control.protected {
                size = size.max(radius(b));
            }
        }
        let stroke = t
            .wheels
            .into_iter()
            .map(|w| sum(w.zero_m[1], w.compression_m.max(w.droop_m)))
            .fold(0., f64::max);
        sum(size, sum(stroke, t.track.axles.reference_height_m))
    }

    pub fn envelope(&self, t: &Trial<'_>) -> Option<Envelope> {
        let r = self.roads[t.track.corridor.index()].region?;
        let mut bounds = r.bounds_m;
        let sum = |x: f64, y: f64| (x + y).next_up();
        let max_abs = |[a, b]: [f64; 2]| a.abs().max(b.abs());
        let mut margin = Self::radius(t);
        match t.track.trace {
            RearAxleTrace::Corridor(c) => {
                let lateral = max_abs(c.from_m).max(max_abs(c.to_m));
                margin = sum(margin, lateral);
            }
            RearAxleTrace::Line(line) => {
                let d = ((line.length_mm as f64).next_up() / 1000.).next_up();
                for (i, x) in [0, 2].into_iter().zip(line.start_xz_m) {
                    bounds[i][0] = bounds[i][0].min((x - d).next_down());
                    bounds[i][1] = bounds[i][1].max(sum(x, d));
                }
            }
        }
        let bounds_m = bounds.map(|[a, b]| [(a - margin).next_down(), sum(b, margin)]);
        bounds_m
            .into_iter()
            .flatten()
            .all(f64::is_finite)
            .then_some(Envelope {
                frame: r.frame,
                bounds_m,
            })
    }
}

/// 直接归属与机动经过分开记录。共享一条内部边不会使另一条路径也被选中。
#[derive(Clone, Copy)]
enum Membership {
    Road(bool),
    Internal(Option<bool>),
}

pub(crate) struct Filter<'a> {
    pub selection: &'a Selection<'a>,
    edges: Vec<Membership>,
    paths: Vec<bool>,
}

impl<'a> Selection<'a> {
    pub(crate) fn compile(
        &'a self,
        net: &SharedNetworkRevision,
        stop: &Cancellation,
        res: &mut Reservation,
    ) -> Result<Filter<'a>, Error> {
        res.public::<RoadCorridorId>(self.roads.len())?;
        res.public::<Target>(self.targets.len())?;
        if self.roads.is_empty() || self.targets.is_empty() {
            return Err(Error::InvalidSelection);
        }
        for (i, &id) in self.roads.iter().enumerate() {
            check(stop)?;
            if i > 0 && self.roads[i - 1] >= id || net.identity().ordinal(id).is_none() {
                return Err(Error::InvalidSelection);
            }
        }
        for (i, t) in self.targets.iter().enumerate() {
            check(stop)?;
            if i > 0 && self.targets[i - 1] >= *t || self.plan.fleet.binary_search(t).is_err() {
                return Err(Error::InvalidSelection);
            }
        }
        let traffic = net.traffic();
        let rel = traffic.relations();
        let paths = traffic.maneuvers();
        let n = traffic.lane_edge_count() as usize;
        let m = paths.maneuver_path_count() as usize;
        res.public::<Membership>(n)?;
        res.public::<bool>(m)?;
        let mut edges = storage(n)?;
        let mut chosen = storage(m)?;
        for i in 0..n {
            check(stop)?;
            let e = LaneEdgeOrdinal::try_from_usize(i).map_err(|_| Error::InvalidManifest)?;
            let id = rel
                .lane_edge_authoring_lane(e)
                .and_then(|l| rel.authoring_section(l))
                .and_then(|s| rel.section_corridor(s))
                .and_then(|c| net.identity().stable_id(c));
            edges.push(match id {
                Some(id) => Membership::Road(self.roads.binary_search(&id).is_ok()),
                None => Membership::Internal(None),
            });
        }
        for i in 0..m {
            check(stop)?;
            let path =
                ManeuverPathOrdinal::try_from_usize(i).map_err(|_| Error::InvalidManifest)?;
            let chain = paths
                .maneuver_path(path)
                .ok_or(Error::InvalidManifest)?
                .edges();
            let mut related = None;
            for &edge in chain {
                check(stop)?;
                if let Membership::Road(hit) = edges[edge.index()] {
                    related = Some(related.unwrap_or(false) || hit);
                }
            }
            // 整条路径无走廊映射时无法排除相关性。
            let hit = related.unwrap_or(true);
            chosen.push(hit);
            for &edge in chain {
                check(stop)?;
                if let Membership::Internal(seen) = &mut edges[edge.index()] {
                    *seen = Some(seen.unwrap_or(false) || hit);
                }
            }
        }
        Ok(Filter {
            selection: self,
            edges,
            paths: chosen,
        })
    }
}

impl Filter<'_> {
    fn edge(&self, e: LaneEdgeOrdinal) -> Result<bool, Error> {
        match self.edges.get(e.index()).ok_or(Error::InvalidManifest)? {
            Membership::Road(hit) => Ok(*hit),
            // 没有任何机动经过的无归属边仍须保留。
            Membership::Internal(hit) => Ok(hit.unwrap_or(true)),
        }
    }

    fn link(&self, l: Link) -> Result<bool, Error> {
        match l.via {
            Via::Maneuver { path, .. } => self
                .paths
                .get(path.index())
                .copied()
                .ok_or(Error::InvalidManifest),
            Via::Direct => Ok(self.edge(l.from)? || self.edge(l.to)?),
        }
    }

    pub(crate) fn required(&self, r: Requirement, stop: &Cancellation) -> Result<bool, Error> {
        match r {
            Requirement::Vehicle => Ok(true),
            Requirement::Edge(e) => self.edge(e),
            Requirement::Connection(l) => self.link(l),
            Requirement::Sequence(i) => {
                for &l in self.selection.plan.required[i].links {
                    check(stop)?;
                    if self.link(l)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }

    pub(crate) fn includes(
        &self,
        net: &SharedNetworkRevision,
        roads: &Catalog,
        i: usize,
        stop: &Cancellation,
    ) -> Result<bool, Error> {
        let t = &self.selection.plan.trials[i];
        if self
            .selection
            .targets
            .binary_search(&crate::coverage::target_of(t))
            .is_err()
        {
            return Ok(false);
        }
        let visits = self
            .selection
            .plan
            .journeys
            .get(i)
            .ok_or(Error::InvalidManifest)?
            .visits;
        for (k, v) in visits.iter().enumerate() {
            check(stop)?;
            if self.edge(v.edge)? {
                return Ok(true);
            }
            if k > 0
                && let Some(via) = v.incoming
                && self.link(Link {
                    from: visits[k - 1].edge,
                    to: v.edge,
                    via,
                })?
            {
                return Ok(true);
            }
        }
        let Some(area) = roads.envelope(t) else {
            return Ok(true);
        };
        for &id in self.selection.roads {
            check(stop)?;
            let c = net.identity().ordinal(id).ok_or(Error::InvalidSelection)?;
            if c == t.track.corridor
                || roads.roads[c.index()]
                    .region
                    .is_none_or(|r| area.touches(r.frame, r.bounds_m))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
