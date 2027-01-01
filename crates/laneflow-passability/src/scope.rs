//! 指定范围先对照当前候选，再保留有可能进入该范围的整条行程。
use crate::{
    Cancellation, Error, FullNetwork, Link, Requirement, Strategy, Target, Trial, Via,
    budget::Reservation,
};
use laneflow_static_contract::{
    CanonicalFrameId, LaneEdgeOrdinal, RoadCorridorId, RoadCorridorKind, RoadCorridorOrdinal,
};
use laneflow_static_network::{
    SharedNetworkRevision,
    vehicle::{self, BodyEnvelope, RearAxleTrace, RoadRegion},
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
    solid: bool,
}

#[derive(Default)]
pub(crate) struct Catalog {
    pub roads: Vec<Road>,
    solids: Vec<usize>,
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
                solid: false,
            });
        }
        let mut count = 0;
        for extent in net.station_mapping().boundary_extents() {
            check(stop)?;
            if extent.kind == 2 && !roads[extent.corridor.index()].solid {
                roads[extent.corridor.index()].solid = true;
                count += 1;
            }
        }
        res.public::<usize>(count)?;
        let mut solids = storage(count)?;
        for (i, road) in roads.iter().enumerate() {
            check(stop)?;
            if road.solid {
                solids.push(i);
            }
        }
        Ok(Self { roads, solids })
    }

    /// 其他走廊上的物理实体不能靠同层求高或空查询排除。只有证明分离才不影响通过。
    pub fn foreign(
        &self,
        t: &Trial<'_>,
        area: Option<Envelope>,
        stop: &Cancellation,
    ) -> Result<Option<RoadCorridorId>, Error> {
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
            return Ok(Some(r.id));
        }
        Ok(None)
    }

    pub fn envelope(&self, t: &Trial<'_>) -> Option<Envelope> {
        let r = self.roads[t.track.corridor.index()].region?;
        let mut bounds = r.bounds_m;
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
        let mut margin = sum(size, sum(stroke, t.track.axles.reference_height_m));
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

impl Selection<'_> {
    pub(crate) fn validate(
        &self,
        net: &SharedNetworkRevision,
        stop: &Cancellation,
        res: &mut Reservation,
    ) -> Result<(), Error> {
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
        Ok(())
    }

    fn edge(&self, net: &SharedNetworkRevision, e: LaneEdgeOrdinal) -> bool {
        let rel = net.traffic().relations();
        rel.lane_edge_authoring_lane(e)
            .and_then(|l| rel.authoring_section(l))
            .and_then(|s| rel.section_corridor(s))
            .and_then(|c| net.identity().stable_id(c))
            .is_none_or(|id| self.roads.binary_search(&id).is_ok())
    }

    fn link(
        &self,
        net: &SharedNetworkRevision,
        l: Link,
        stop: &Cancellation,
    ) -> Result<bool, Error> {
        if let Via::Maneuver { path, .. } = l.via {
            for &e in net
                .traffic()
                .maneuvers()
                .maneuver_path(path)
                .ok_or(Error::InvalidManifest)?
                .edges()
            {
                check(stop)?;
                if self.edge(net, e) {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        Ok(self.edge(net, l.from) || self.edge(net, l.to))
    }

    pub(crate) fn required(
        &self,
        net: &SharedNetworkRevision,
        r: Requirement,
        stop: &Cancellation,
    ) -> Result<bool, Error> {
        match r {
            Requirement::Vehicle => Ok(true),
            Requirement::Edge(e) => Ok(self.edge(net, e)),
            Requirement::Connection(l) => self.link(net, l, stop),
            Requirement::Sequence(i) => {
                for &l in self.plan.required[i].links {
                    check(stop)?;
                    if self.link(net, l, stop)? {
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
        let t = &self.plan.trials[i];
        if self
            .targets
            .binary_search(&crate::coverage::target_of(t))
            .is_err()
        {
            return Ok(false);
        }
        let visits = self
            .plan
            .journeys
            .get(i)
            .ok_or(Error::InvalidManifest)?
            .visits;
        for (k, v) in visits.iter().enumerate() {
            check(stop)?;
            if self.edge(net, v.edge) {
                return Ok(true);
            }
            if k > 0
                && let Some(via) = v.incoming
                && self.link(
                    net,
                    Link {
                        from: visits[k - 1].edge,
                        to: v.edge,
                        via,
                    },
                    stop,
                )?
            {
                return Ok(true);
            }
        }
        let Some(area) = roads.envelope(t) else {
            return Ok(true);
        };
        for &id in self.roads {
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
