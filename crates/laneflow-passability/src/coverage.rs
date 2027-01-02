//! 从受检候选清点有向边与真实连接。覆盖只回答工况是否在清单里，几何裁决另算。
use std::num::NonZeroU64;

use laneflow_static_contract::{
    LaneEdgeOrdinal as Edge, ManeuverPathOrdinal, NetworkRevisionId, RoadCorridorOrdinal,
};
use laneflow_static_network::{RouteStep, SharedNetworkRevision, vehicle::RearAxleTrace};

use crate::{
    Cancellation, Error, Key, Trial,
    budget::Reservation,
    scope::{check, storage},
};

/// 全网试验的适用车型和载荷。清单独立于已提交的工况，防止遗漏整款车型。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Target {
    pub model: u64,
    pub load: u64,
    pub source: NonZeroU64,
}

/// 路口路径中的第几次跳转从零计，同一对端点可对应多条不同路径。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Via {
    Direct,
    Maneuver {
        path: ManeuverPathOrdinal,
        step: u32,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Link {
    pub from: Edge,
    pub to: Edge,
    pub via: Via,
}

/// 原始连续行程的一次经过。闭区间沿后轴查询参数递增，不能重置到局部起点。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Visit {
    pub edge: Edge,
    pub travel_mm: [u64; 2],
    pub incoming: Option<Via>,
}

/// 首次不能在工况指定路面上求高的经过。保留原行程区间，不将路口内部边投影到邻近道路。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SurfaceIssue {
    pub visit: usize,
    pub edge: Edge,
    pub travel_mm: [u64; 2],
    /// 边在其他走廊有路面时给出该走廊。没有受检路面映射时为空。
    pub other_corridor: Option<RoadCorridorOrdinal>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Binding {
    pub unbound: Option<usize>,
    pub surface: Option<SurfaceIssue>,
}

/// 只标注同一条原始轨迹上的经过次序。不能在接缝处另给一套姿态或时间律。
#[derive(Clone, Copy, Debug)]
pub struct Journey<'a> {
    pub key: Key,
    pub visits: &'a [Visit],
}

/// 超出基本相邻关系的额外贯通要求，按相接的连接顺序给出。
#[derive(Clone, Copy, Debug)]
pub struct RequiredSequence<'a> {
    pub target: Target,
    pub links: &'a [Link],
}

/// 全网清单中每个目标均核对候选的全部有向边和连接，不按某次试算的结果缩减范围。
/// journeys 与 trials 逐项同键。行程前后允许保留不计作覆盖的必要延续。
#[derive(Debug)]
pub struct FullNetwork<'a> {
    pub revision: NetworkRevisionId,
    pub fleet: &'a [Target],
    pub trials: &'a [Trial<'a>],
    pub journeys: &'a [Journey<'a>],
    pub required: &'a [RequiredSequence<'a>],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Requirement {
    Vehicle,
    Edge(Edge),
    Connection(Link),
    Sequence(usize),
}

/// 清单证据指向整份报告中的工况及本次经过在行程中的位置。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Coverage {
    Missing,
    Partial,
    /// 声明的经过无法由同一走廊、同一方向和真实车道位置证实。
    Unbound,
    Present {
        trial: usize,
        first_visit: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CoverageRow {
    pub target: Target,
    pub requirement: Requirement,
    pub coverage: Coverage,
}

impl CoverageRow {
    /// 有对应行程仍须核对其所选策略的整程裁决。
    #[must_use]
    pub fn is_gap(&self) -> bool {
        !matches!(self.coverage, Coverage::Present { .. })
    }

    fn observe(&mut self, result: Coverage) {
        if self.is_gap()
            && (matches!(result, Coverage::Present { .. })
                || self.coverage == Coverage::Missing
                || result == Coverage::Partial)
        {
            self.coverage = result;
        }
    }
}

/// 按当前受检修订的规范顺序展开单个车型载荷的基本要求。也可在编制行程前单独清点。
/// 全网分析会独立重新展开此清单，不采信外部提供的清点结果。
///
/// # Errors
/// 枚举不完整、资源超限或执行取消时不交付部分清单。
pub fn basic_requirements(
    network: &SharedNetworkRevision,
    stop: &Cancellation,
) -> Result<Vec<Requirement>, Error> {
    check(stop)?;
    let mut reservation = Reservation::default();
    let mut count = 0;
    topology(network, stop, |_| {
        reservation.public::<Requirement>(1)?;
        count += 1;
        Ok(())
    })?;
    let mut result = storage(count)?;
    topology(network, stop, |item| {
        result.push(item);
        Ok(())
    })?;
    check(stop)?;
    Ok(result)
}

fn edge(i: usize) -> Result<Edge, Error> {
    Edge::try_from_usize(i).map_err(|_| Error::InvalidManifest)
}

// 普通后继通过路由的一步查询取得，不能把机动首跳再当作普通直连。
// 每条机动的内部跳转按路径和下标独立列出，包含零内部边机动和重复端点。
fn topology(
    network: &SharedNetworkRevision,
    stop: &Cancellation,
    mut emit: impl FnMut(Requirement) -> Result<(), Error>,
) -> Result<(), Error> {
    let traffic = network.traffic();
    emit(Requirement::Vehicle)?;
    let n = traffic.lane_edge_count() as usize;
    if n == 0 {
        return Err(Error::InvalidManifest);
    }
    for i in 0..n {
        check(stop)?;
        emit(Requirement::Edge(edge(i)?))?;
    }
    for i in 0..n {
        check(stop)?;
        let from = edge(i)?;
        if traffic.relations().lane_edge_junction(from).is_none() {
            for step in traffic
                .route_steps(from, None, None)
                .map_err(|_| Error::InvalidManifest)?
            {
                check(stop)?;
                if let RouteStep::Ordinary(to) = step {
                    emit(Requirement::Connection(Link {
                        from,
                        to,
                        via: Via::Direct,
                    }))?;
                }
            }
        }
        for candidate in traffic
            .maneuvers()
            .transition_candidates(from)
            .ok_or(Error::InvalidManifest)?
        {
            check(stop)?;
            let path = candidate.maneuver_path();
            let step = candidate.transition_index();
            let to = candidate.successor();
            let edges = traffic
                .maneuvers()
                .maneuver_path(path)
                .ok_or(Error::InvalidManifest)?
                .edges();
            if edges.get(step as usize..).and_then(|s| s.get(..2)) != Some(&[from, to][..]) {
                return Err(Error::InvalidManifest);
            }
            emit(Requirement::Connection(Link {
                from,
                to,
                via: Via::Maneuver { path, step },
            }))?;
        }
    }
    Ok(())
}

// 工况不能自己指定“已覆盖”。先核实后轴轨迹在整段经过中确实位于该车道。
// 两条线性偏移的五次混合是凸组合。用全车道最窄内包判定，无法证明时保留缺口。
fn bind_visit(
    network: &SharedNetworkRevision,
    t: &Trial<'_>,
    v: Visit,
    present: Coverage,
    index: usize,
    binding: &mut Binding,
    stop: &Cancellation,
) -> Result<Coverage, Error> {
    let q = &t.track;
    let map = network.station_mapping();
    let relations = network.traffic().relations();
    let surface = || {
        let lane = relations.lane_edge_authoring_lane(v.edge)?;
        let corridor = relations.section_corridor(relations.authoring_section(lane)?)?;
        if map.surface_spans(corridor).is_empty() {
            return None;
        }
        Some((
            corridor,
            lane,
            map.edge_stations_mm(v.edge)?,
            map.lane_footprint(lane)?,
        ))
    };
    let owner = surface();
    let Some((_, lane, [a, b], footprint)) = owner.filter(|o| o.0 == q.corridor) else {
        binding.surface.get_or_insert(SurfaceIssue {
            visit: index,
            edge: v.edge,
            travel_mm: v.travel_mm,
            other_corridor: owner.map(|o| o.0),
        });
        return Ok(Coverage::Unbound);
    };
    let RearAxleTrace::Corridor(trace) = q.trace else {
        return Ok(Coverage::Unbound);
    };
    let [s, e] = trace.stations_mm;
    let mut included = false;
    for &traversable in q.traversable_lanes {
        check(stop)?;
        if traversable == lane {
            included = true;
            break;
        }
    }
    if !included || (s < e) != (a < b) {
        return Ok(Coverage::Unbound);
    }
    for [left, right] in footprint.ends_mm {
        let margin = f64::from(footprint.error_mm);
        let lo = ((f64::from(right) + margin) / 1_000.).next_up();
        let hi = ((f64::from(left) - margin) / 1_000.).next_down();
        if !trace
            .from_m
            .into_iter()
            .chain(trace.to_m)
            .all(|x| lo <= x && x <= hi)
        {
            return Ok(Coverage::Unbound);
        }
    }
    let at = v.travel_mm.map(|p| if s < e { s + p } else { s - p });
    Ok(if at == [a, b] {
        present
    } else if at.iter().all(|x| (a.min(b)..=a.max(b)).contains(x)) {
        Coverage::Partial
    } else {
        Coverage::Unbound
    })
}

fn same_vehicle(a: &Trial<'_>, b: &Trial<'_>, stop: &Cancellation) -> Result<bool, Error> {
    use crate::{ActiveBody, Modes, Strategy};
    Ok(a.source == b.source
        && a.body == b.body
        && a.track.axles == b.track.axles
        && a.underside_m == b.underside_m
        && a.coupling == b.coupling
        && a.wheels == b.wheels
        && a.steering.max_angle_rad == b.steering.max_angle_rad
        && a.steering.max_rate_rad_s == b.steering.max_rate_rad_s
        && a.limits == b.limits
        && match (a.strategy, b.strategy) {
            (Strategy::FixedReference, Strategy::FixedReference) => true,
            // 行程约束可以不同，但不能借此更换同一车型载荷的能力、模式或保护声明。
            (Strategy::VariableBody(x), Strategy::VariableBody(y)) => {
                match (x.modes, y.modes) {
                    (Modes::Single, Modes::Single) => (),
                    (Modes::Alternatives(left), Modes::Alternatives(right))
                        if left.len() == right.len() =>
                    {
                        for (a, b) in left.iter().zip(right) {
                            check(stop)?;
                            if a != b {
                                return Ok(false);
                            }
                        }
                    }
                    _ => return Ok(false),
                }
                ActiveBody {
                    modes: Modes::Single,
                    ..*x
                } == ActiveBody {
                    entry: x.entry,
                    exit: x.exit,
                    modes: Modes::Single,
                    ..*y
                }
            }
            _ => false,
        })
}

pub(crate) fn target_of(t: &Trial<'_>) -> Target {
    Target {
        model: t.key.model,
        load: t.key.load,
        source: t.source,
    }
}

fn link(prev: Visit, next: Visit) -> Result<Link, Error> {
    Ok(Link {
        from: prev.edge,
        to: next.edge,
        via: next.incoming.ok_or(Error::InvalidManifest)?,
    })
}

// 完整行程、指定的连续子序列都不允许在路口内部跳到另一条路径。
fn following_hop(network: &SharedNetworkRevision, via: Via) -> Result<Option<Via>, Error> {
    let Via::Maneuver { path, step } = via else {
        return Ok(None);
    };
    let len = network
        .traffic()
        .maneuvers()
        .maneuver_path(path)
        .ok_or(Error::InvalidManifest)?
        .edges()
        .len();
    Ok(((step as usize) + 2 < len).then(|| Via::Maneuver {
        path,
        step: step + 1,
    }))
}

fn links_match(visits: &[Visit], links: &[Link], stop: &Cancellation) -> Result<bool, Error> {
    if visits.len() != links.len() + 1 {
        return Ok(false);
    }
    for (pair, &expected) in visits.windows(2).zip(links) {
        check(stop)?;
        if link(pair[0], pair[1])? != expected {
            return Ok(false);
        }
    }
    Ok(true)
}

struct Template {
    requirement: Requirement,
    position: Option<usize>,
}
struct Inventory<'a> {
    targets: &'a [Target],
    template: Vec<Template>,
    sequences: Vec<Option<usize>>,
    rows: Vec<CoverageRow>,
    // 按有向连接及其在单车型模板中的位置索引，允许同端点的不同路径。
    links: Vec<std::ops::Range<usize>>,
    stride: usize,
    first: Vec<Option<usize>>,
}

impl Inventory<'_> {
    fn connection(&self, l: Link, stop: &Cancellation) -> Result<usize, Error> {
        let range = self
            .links
            .get(l.from.index())
            .ok_or(Error::InvalidManifest)?;
        for i in range.clone() {
            check(stop)?;
            if self.template[i].requirement == Requirement::Connection(l) {
                return Ok(i);
            }
        }
        Err(Error::InvalidManifest)
    }

    fn observe(
        &mut self,
        network: &SharedNetworkRevision,
        plan: &FullNetwork<'_>,
        trial: usize,
        slot: Option<usize>,
        stop: &Cancellation,
    ) -> Result<Binding, Error> {
        let mut binding = Binding::default();
        let t = &plan.trials[trial];
        let target = target_of(t);
        let owner = plan
            .fleet
            .binary_search(&target)
            .map_err(|_| Error::Binding(t.key))?;
        let offset = if slot.is_some() {
            self.targets
                .binary_search(&target)
                .map_err(|_| Error::InvalidSelection)?
                * self.stride
        } else {
            0
        };
        if let Some(first) = self.first[owner]
            && !same_vehicle(&plan.trials[first], t, stop)?
        {
            return Err(Error::Binding(t.key));
        }
        self.first[owner].get_or_insert(trial);
        let journey = plan.journeys[trial];
        let visits = journey.visits;
        if journey.key != t.key || visits.is_empty() || visits[0].incoming.is_some() {
            return Err(Error::InvalidManifest);
        }
        let present = |i| Coverage::Present {
            trial: slot.unwrap_or(trial),
            first_visit: i,
        };
        if slot.is_some() {
            self.rows[offset].observe(present(0));
        }
        let mut consecutive = 0;
        let mut path_pending = None;
        for (i, &v) in visits.iter().enumerate() {
            check(stop)?;
            let [start, end] = v.travel_mm;
            if start >= end
                || end > t.track.trace.length_mm()
                || (i > 0 && visits[i - 1].travel_mm[1] != start)
                || v.edge.index() >= network.traffic().lane_edge_count() as usize
            {
                return Err(Error::InvalidManifest);
            }
            let bound = bind_visit(network, t, v, present(i), i, &mut binding, stop)?;
            if matches!(bound, Coverage::Present { .. }) {
                consecutive += 1;
            } else {
                consecutive = 0;
            }
            if bound == Coverage::Unbound {
                binding.unbound.get_or_insert(i);
            }
            if slot.is_some()
                && let Some(k) = self.template[1 + v.edge.index()].position
            {
                self.rows[offset + k].observe(bound);
            }
            if i == 0 {
                continue;
            }
            let l = link(visits[i - 1], v)?;
            let row = self.connection(l, stop)?;
            if path_pending.is_some_and(|p| p != l.via) {
                return Err(Error::InvalidManifest);
            }
            if path_pending.is_none() && matches!(l.via,Via::Maneuver{step,..} if step!=0) {
                return Err(Error::InvalidManifest);
            }
            path_pending = following_hop(network, l.via)?;
            if slot.is_none() {
                continue;
            }
            if consecutive >= 2
                && let Some(k) = self.template[row].position
            {
                self.rows[offset + k].observe(present(i - 1));
            }
            if consecutive < 3 {
                continue;
            }
            for (index, seq) in plan.required.iter().enumerate() {
                check(stop)?;
                if seq.target != target || seq.links.len() >= consecutive {
                    continue;
                }
                let begin = i - seq.links.len();
                if let Some(k) = self.sequences[index]
                    && links_match(&visits[begin..=i], seq.links, stop)?
                {
                    self.rows[k].observe(present(begin));
                }
            }
        }
        if path_pending.is_some() {
            return Err(Error::InvalidManifest);
        }
        Ok(binding)
    }
}

pub(crate) struct Bindings {
    pub rows: Vec<CoverageRow>,
    pub visits: Vec<Binding>,
}

pub(crate) fn inventory(
    network: &SharedNetworkRevision,
    plan: &FullNetwork<'_>,
    selected: Option<&crate::scope::Filter<'_>>,
    slots: &[Option<usize>],
    stop: &Cancellation,
    reservation: &mut Reservation,
) -> Result<Bindings, Error> {
    if plan.revision != network.network_revision()
        || plan.fleet.is_empty()
        || plan.trials.len() != plan.journeys.len()
    {
        return Err(Error::InvalidManifest);
    }
    reservation.public::<Target>(plan.fleet.len())?;
    reservation.public::<Option<usize>>(plan.fleet.len())?;
    reservation.public::<Binding>(plan.trials.len())?;
    reservation.public::<Journey<'_>>(plan.journeys.len())?;
    reservation.public::<RequiredSequence<'_>>(plan.required.len())?;
    for pair in plan.fleet.windows(2) {
        check(stop)?;
        if (pair[0].model, pair[0].load) >= (pair[1].model, pair[1].load) {
            return Err(Error::InvalidManifest);
        }
    }
    for journey in plan.journeys {
        check(stop)?;
        reservation.public::<Visit>(journey.visits.len())?;
    }
    for seq in plan.required {
        check(stop)?;
        reservation.public::<Link>(seq.links.len())?;
    }

    let targets = selected.map_or(plan.fleet, |s| s.selection.targets);
    let chosen = |r| match selected {
        Some(filter) => filter.required(r, stop),
        None => Ok(true),
    };
    let mut total = 0;
    let mut stride = 0usize;
    let edges = network.traffic().lane_edge_count() as usize;
    reservation.public::<std::ops::Range<usize>>(edges)?;
    // 保留一次全网拓扑供经过核对。只有已选的要求与目标相乘，避免为筛掉的车辆展开全网。
    topology(network, stop, |r| {
        reservation.public::<Template>(1)?;
        total += 1;
        if chosen(r)? {
            reservation.public::<CoverageRow>(targets.len())?;
            stride += 1;
        }
        Ok(())
    })?;
    reservation.public::<Option<usize>>(plan.required.len())?;
    let mut sequences = storage(plan.required.len())?;
    let mut size = stride
        .checked_mul(targets.len())
        .ok_or(Error::Budget(crate::Resource::Rows))?;
    let mut out = Inventory {
        targets,
        template: storage(total)?,
        rows: Vec::new(),
        links: storage(edges)?,
        first: storage(plan.fleet.len())?,
        stride,
        sequences: Vec::new(),
    };
    for _ in plan.fleet {
        check(stop)?;
        out.first.push(None);
    }
    let mut slot = 0;
    topology(network, stop, |requirement| {
        match requirement {
            Requirement::Edge(_) => out.links.push(0..0),
            Requirement::Connection(l) => {
                let range = &mut out.links[l.from.index()];
                if range.start == range.end {
                    range.start = out.template.len();
                }
                range.end = out.template.len() + 1;
            }
            _ => (),
        }
        let position = if chosen(requirement)? {
            slot += 1;
            Some(slot - 1)
        } else {
            None
        };
        out.template.push(Template {
            requirement,
            position,
        });
        Ok(())
    })?;
    for (i, seq) in plan.required.iter().enumerate() {
        check(stop)?;
        if plan.fleet.binary_search(&seq.target).is_err() || seq.links.len() < 2 {
            return Err(Error::InvalidManifest);
        }
        let mut previous = None;
        let mut pending = None;
        for (j, &l) in seq.links.iter().enumerate() {
            check(stop)?;
            out.connection(l, stop)?;
            if previous.is_some_and(|edge| edge != l.from)
                || pending.is_some_and(|via| via != l.via)
                || (j > 0 && pending.is_none() && matches!(l.via,Via::Maneuver{step,..} if step!=0))
            {
                return Err(Error::InvalidManifest);
            }
            previous = Some(l.to);
            pending = following_hop(network, l.via)?;
        }
        if targets.binary_search(&seq.target).is_ok() && chosen(Requirement::Sequence(i))? {
            reservation.public::<CoverageRow>(1)?;
            sequences.push(Some(size));
            size += 1;
        } else {
            sequences.push(None);
        }
    }
    out.sequences = sequences;
    out.rows = storage(size)?;
    for &target in targets {
        // 首个车型遍历模板，其余车型仅复制选中部分，保持候选的规范次序。
        if out.rows.is_empty() {
            for entry in &out.template {
                check(stop)?;
                if entry.position.is_some() {
                    out.rows.push(CoverageRow {
                        target,
                        requirement: entry.requirement,
                        coverage: Coverage::Missing,
                    });
                }
            }
        } else {
            for i in 0..stride {
                check(stop)?;
                out.rows.push(CoverageRow {
                    target,
                    ..out.rows[i]
                });
            }
        }
    }
    for (i, slot) in out.sequences.iter().enumerate() {
        check(stop)?;
        if slot.is_some() {
            out.rows.push(CoverageRow {
                target: plan.required[i].target,
                requirement: Requirement::Sequence(i),
                coverage: Coverage::Missing,
            });
        }
    }
    let mut visits = storage(plan.trials.len())?;
    for (i, &slot) in slots.iter().enumerate() {
        visits.push(out.observe(network, plan, i, slot, stop)?);
    }
    Ok(Bindings {
        rows: out.rows,
        visits,
    })
}
