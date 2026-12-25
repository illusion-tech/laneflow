//! 将已编译平面机动上的连续车身接触范围转换为冲突通道站位。

use std::collections::HashSet;

use crate::{CheckFault, Error, Result};
use laneflow_compiler::road_editing as re;
use laneflow_static_contract::{LaneEdgeOrdinal, RoadVehicleGeometry};
use laneflow_static_network::{CanonicalPoint, SegmentGeometry};

use super::junction_yield::{ConflictPassages, ConflictSide, ConflictStage};

type Point = [f64; 2];

/// 一条弦的全部参数范围。
const WHOLE_CHORD: [f64; 2] = [0.0, 1.0];

pub(super) struct PassageEdge<'a> {
    pub ordinal: Option<LaneEdgeOrdinal>,
    pub points: &'a [CanonicalPoint],
    pub segments: &'a [SegmentGeometry],
    pub length_mm: u32,
}

pub(super) struct PassageVehicle {
    pub geometry: RoadVehicleGeometry,
    pub length_mm: u32,
}

pub(super) struct PassagePath<'a, 'geometry> {
    pub id: &'a str,
    pub edges: &'geometry [PassageEdge<'geometry>],
    /// 作为通道准入依据的机动门，位于此边界的上游侧边末尾。
    pub gate_boundary: u32,
    /// 此边界之后只提供真实续行的扫掠证据，机动本身不拥有这些片段。
    pub maneuver_end_boundary: usize,
    /// 路口内连接的首末边界，即入口车道末端和出口车道起点。
    pub connector: [usize; 2],
    pub vehicles: &'geometry [PassageVehicle],
}

pub(super) struct PassageGeometry<'a, 'geometry> {
    pub id: &'a str,
    pub edges: &'geometry [PassageEdge<'geometry>],
    /// 路口内连接的首末边界，即入口车道末端和出口车道起点。
    pub connector: [usize; 2],
    pub vehicles: &'geometry [PassageVehicle],
}

impl<'a, 'geometry> PassagePath<'a, 'geometry> {
    pub(super) fn geometry(&self) -> PassageGeometry<'a, 'geometry> {
        PassageGeometry {
            id: self.id,
            edges: self.edges,
            connector: self.connector,
            vehicles: self.vehicles,
        }
    }

    /// 出口车道的首个片段。
    fn exit_ordinal(&self) -> Option<LaneEdgeOrdinal> {
        self.edges.get(self.connector[1])?.ordinal
    }
}

/// 两条机动的车身扫掠关系。车头已越过入口车道末端、车尾还没有到达出口车道起点的车算在
/// 路口内。
#[derive(Debug)]
pub(super) enum Contact<'a> {
    /// 至少一辆车还在路口内时可能接触。
    InsideJunction(Box<ContactProof<'a>>),
    /// 只有两辆车都在路口外时可能接触。
    OutsideOnly,
    /// 沿给出的全部车道都不接触。
    Separated {
        /// 两侧各自核对的全长。
        swept_mm: [u64; 2],
    },
}

/// 只证明可能接触的站位范围与区域。出具冲突通道前还须核验准入门。
#[derive(Debug)]
pub(super) struct ContactProof<'a> {
    stations: [PathStations<'a>; 2],
    bumpers: [BumperStations; 2],
    witnesses: [PassageWitnesses; 2],
    region: Bounds,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct BumperStations {
    pub first_front_mm: u64,
    pub last_rear_mm: u64,
}

impl<'a> ContactProof<'a> {
    /// 车头首次接触下界与车尾清空上界各自向外取整。两者来自独立的车身投影。
    pub(super) fn bumper_stations_mm(&self) -> [BumperStations; 2] {
        self.bumpers
    }

    /// 核验两侧准入时的车头均在首次可能接触之前，以同一次证明出具冲突通道。
    fn certify(
        &self,
        stages: [&PassagePath<'a, '_>; 2],
        next_gate_boundaries: [Option<u32>; 2],
    ) -> Result<ConflictPassages<'a>> {
        let paths = self.stations.each_ref().map(|path| path.id);
        let [yielding, priority] = &self.stations;
        let shared_exit = stages[0].exit_ordinal().is_some()
            && stages[0].exit_ordinal() == stages[1].exit_ordinal();
        let [left_bumpers, right_bumpers] = self.bumper_stations_mm();
        Ok(ConflictPassages {
            first: yielding.side(
                stages[0],
                shared_exit,
                next_gate_boundaries[0],
                left_bumpers,
                &self.witnesses[0],
                paths,
            )?,
            second: priority.side(
                stages[1],
                shared_exit,
                next_gate_boundaries[1],
                right_bumpers,
                &self.witnesses[1],
                paths,
            )?,
            region: self.region.ring()?,
        })
    }
}

#[cfg(test)]
fn plan_conflict<'a>(
    yielding: PassagePath<'a, '_>,
    priority: PassagePath<'a, '_>,
    remaining: &mut usize,
) -> Result<ConflictPassages<'a>> {
    plan_staged_conflict(yielding, priority, [None; 2], remaining)
}

/// 在全路径上计算接触，再证明各侧通行段归属于所选门，且能在下一门前清空。
pub(super) fn plan_staged_conflict<'a>(
    yielding: PassagePath<'a, '_>,
    priority: PassagePath<'a, '_>,
    next_gate_boundaries: [Option<u32>; 2],
    remaining: &mut usize,
) -> Result<ConflictPassages<'a>> {
    for path in [&yielding, &priority] {
        gate_boundary_index(path.id, path.maneuver_end_boundary, path.gate_boundary)?;
        if path.maneuver_end_boundary > path.edges.len() {
            return Err(invalid(
                CheckFault::PassageInputIncomplete,
                path.id,
                "missing swept geometry inside the maneuver",
            ));
        }
    }
    prove_contact(yielding.geometry(), priority.geometry(), remaining)?
        .certify([&yielding, &priority], next_gate_boundaries)
}

/// 查找停止线后移距离的步长。接触一直延续到停止线时，按它逐步越过这一段，再收紧最后一步。
const SETBACK_STEP_MM: u64 = 50;

/// 最早可能的接触离停止线不超过这一距离时，按接触一直延续到停止线处理：扫掠只到停止线为止，
/// 站位向外取整。
const CLIPPED_CONTACT_MM: u64 = 5;

/// 停止线设在入口车道末端的各侧须后移多少，才能使门早于最早可能的接触。后移以后，停止线与原入口
/// 车道末端之间也算在路口内，这一段上的接触一并计入。
///
/// `limits_mm` 是各侧最多能后移的距离，不能移动的一侧为 0。一侧停止线之前的接触只能靠移动这一侧
/// 避开：移动对方只会扩大路口内的范围。因此有一侧移到上限仍不够时返回 `None`。
///
/// 按现有的连接估算，连接随停止线重选以后须重新核对。`sweep_work` 是每次扫掠的工作额度，扫掠的
/// 次数以 `limits_mm` 为限。
///
/// # Errors
/// 几何证据不足或工作额度耗尽，无法完成证明时返回错误。
pub(super) fn stop_line_setbacks(
    paths: [PassageGeometry<'_, '_>; 2],
    limits_mm: [u64; 2],
    sweep_work: usize,
) -> Result<Option<[u64; 2]>> {
    let ids = paths.each_ref().map(|path| path.id);
    let mut remaining = sweep_work;
    let mut work = Work {
        remaining: &mut remaining,
        paths: ids,
    };
    let [a, b] = paths;
    let mut paths = [Prepared::new(a, &mut work)?, Prepared::new(b, &mut work)?];
    // 门在最早可能的接触之后的一侧，和两者的距离。
    let mut first_short = |paths: &[Prepared<'_>; 2]| -> Result<Option<(usize, u64)>> {
        *work.remaining = sweep_work;
        let range = sweep_contact(paths, ContactScope::InsideJunction, &mut work)?;
        Ok(range.and_then(|range| {
            (0..2).find_map(|side| {
                let front_mm = range.bumpers[side].first_front_mm;
                let short_mm = paths[side].stations.entry_mm().checked_sub(front_mm)?;
                Some((side, short_mm))
            })
        }))
    };
    // 最后一步是逐步试探时，这一步之前的距离。
    let mut stepped_from = [None; 2];
    // 一次只移一侧。对方的缺口可能因此变大，下一轮按移动以后的范围重算。
    while let Some((side, short_mm)) = first_short(&paths)? {
        let limit_mm = limits_mm[side];
        let moved_mm = paths[side].stations.setback_mm;
        let steps = short_mm <= CLIPPED_CONTACT_MM;
        let setback_mm = if steps {
            (moved_mm + SETBACK_STEP_MM).min(limit_mm)
        } else {
            moved_mm + short_mm + 1
        };
        stepped_from[side] = steps.then_some(moved_mm);
        if moved_mm >= limit_mm || setback_mm > limit_mm || !paths[side].set_back(setback_mm) {
            return Ok(None);
        }
    }
    for side in 0..2 {
        let Some(mut short_at) = stepped_from[side] else {
            continue;
        };
        let mut clear_at = paths[side].stations.setback_mm;
        while clear_at - short_at > 1 {
            let middle = short_at.midpoint(clear_at);
            paths[side].set_back(middle);
            if first_short(&paths)?.is_some() {
                short_at = middle;
            } else {
                clear_at = middle;
            }
        }
        paths[side].set_back(clear_at);
    }
    Ok(Some(paths.map(|path| path.stations.setback_mm)))
}

/// 在规范折线的逐弦恒定姿态下，用全部适用车身证明接触范围。
fn prove_contact<'a>(
    yielding: PassageGeometry<'a, '_>,
    priority: PassageGeometry<'a, '_>,
    remaining: &mut usize,
) -> Result<ContactProof<'a>> {
    let paths = [yielding.id, priority.id];
    match classify_contact(yielding, priority, remaining)? {
        Contact::InsideJunction(proof) => Ok(*proof),
        Contact::OutsideOnly => Err(contact_outside(paths)),
        Contact::Separated { .. } => Err(contact_missing(paths)),
    }
}

pub(super) fn contact_outside([a, b]: [&str; 2]) -> Error {
    CheckFault::ContactOutsideJunction.at(
        [a, b],
        format!(
            "maneuvers {a:?} / {b:?}: contact is possible only while both vehicles are outside the junction"
        ),
    )
}

pub(super) fn contact_missing([a, b]: [&str; 2]) -> Error {
    CheckFault::ContactMissing.at(
        [a, b],
        format!("maneuvers {a:?} / {b:?}: no contact for the source conflict relation"),
    )
}

pub(super) fn removed_yield_contact([a, b]: [&str; 2]) -> Error {
    CheckFault::RemovedYieldContact.at(
        [a, b],
        format!(
            "maneuvers {a:?} / {b:?}: separation no longer holds on the published connectors after the interior gate was placed"
        ),
    )
}

/// 先在至少一辆车处于路口内的范围求接触，没有时再核对全长，分出只在路口外接触和全程不接触。
///
/// # Errors
/// 几何证据不足或工作额度耗尽，无法完成证明时返回错误。
pub(super) fn classify_contact<'a>(
    a: PassageGeometry<'a, '_>,
    b: PassageGeometry<'a, '_>,
    remaining: &mut usize,
) -> Result<Contact<'a>> {
    let mut work = Work {
        remaining,
        paths: [a.id, b.id],
    };
    let paths = [Prepared::new(a, &mut work)?, Prepared::new(b, &mut work)?];
    if let Some(range) = sweep_contact(&paths, ContactScope::InsideJunction, &mut work)? {
        return Ok(Contact::InsideJunction(Box::new(ContactProof {
            stations: paths.map(|path| path.stations),
            bumpers: range.bumpers,
            witnesses: range.witnesses,
            region: range.region,
        })));
    }
    if sweep_contact(&paths, ContactScope::WholePath, &mut work)?.is_some() {
        return Ok(Contact::OutsideOnly);
    }
    for path in &paths {
        let stations = &path.stations;
        stations.require_front_swept(stations.boundaries[stations.connector[0]])?;
        stations.require_exit_swept()?;
    }
    Ok(Contact::Separated {
        swept_mm: paths.map(|path| path.stations.end_mm()),
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ContactScope {
    /// 至少一辆车在路口内。
    InsideJunction,
    WholePath,
}

struct ContactRange {
    bumpers: [BumperStations; 2],
    witnesses: [PassageWitnesses; 2],
    region: Bounds,
}

fn sweep_contact(
    paths: &[Prepared<'_>; 2],
    scope: ContactScope,
    work: &mut Work<'_>,
) -> Result<Option<ContactRange>> {
    let mut bumpers = [[f64::INFINITY, f64::NEG_INFINITY]; 2];
    let mut first_front = [None; 2];
    let mut last_rear = [None; 2];
    let mut zone: Option<Bounds> = None;
    let vehicle_pairs = paths[0]
        .bodies
        .len()
        .checked_mul(paths[1].bodies.len())
        .ok_or_else(|| budget(&work.paths))?;
    for a in &paths[0].chords {
        for b in &paths[1].chords {
            work.spend(1)?;
            if scope == ContactScope::InsideJunction && !a.inside && !b.inside
                || a.bounds.intersection(b.bounds).is_none()
            {
                continue;
            }
            work.spend(vehicle_pairs)?;
            for body_a in &paths[0].bodies {
                let left = Sweep::new(&a.chord, body_a);
                let left_bounds = left.bounds(WHOLE_CHORD);
                for body_b in &paths[1].bodies {
                    let right = Sweep::new(&b.chord, body_b);
                    if left_bounds
                        .intersection(right.bounds(WHOLE_CHORD))
                        .is_none()
                    {
                        continue;
                    }
                    let sweeps = [left, right];
                    let considered = match scope {
                        ContactScope::WholePath => [Some([WHOLE_CHORD; 2]), None],
                        ContactScope::InsideJunction => paired_domains([
                            paths[0].stations.inside(left),
                            paths[1].stations.inside(right),
                        ]),
                    };
                    for domains in considered
                        .into_iter()
                        .flatten()
                        .filter_map(|within| contact_domains(left, right, within))
                    {
                        for (i, sweep) in sweeps.into_iter().enumerate() {
                            let [first, last] = domains[i];
                            let start = sweep.chord.station(first) + sweep.body.front_mm
                                - sweep.chord.station_pad_mm;
                            let end = sweep.chord.station(last) - sweep.body.rear_mm
                                + sweep.chord.station_pad_mm;
                            let witness = || {
                                [
                                    SweepWitness::new(sweeps[0], domains[0]),
                                    SweepWitness::new(sweeps[1], domains[1]),
                                ]
                            };
                            if start < bumpers[i][0] {
                                first_front[i] = Some(witness());
                                bumpers[i][0] = start;
                            }
                            if end > bumpers[i][1] {
                                last_rear[i] = Some(witness());
                                bumpers[i][1] = end;
                            }
                        }
                        let overlap = left
                            .bounds(domains[0])
                            .intersection(right.bounds(domains[1]))
                            .ok_or_else(|| {
                                invalid(
                                    CheckFault::PassageGeometryInvalid,
                                    paths[0].stations.id,
                                    "contact region did not bound the projection",
                                )
                            })?;
                        zone = Some(zone.map_or(overlap, |bounds| bounds.union(overlap)));
                    }
                }
            }
        }
    }
    let Some(region) = zone else {
        return Ok(None);
    };
    Ok(Some(ContactRange {
        bumpers: bumpers.map(|[front, rear]| BumperStations {
            first_front_mm: lower_station_mm(front),
            last_rear_mm: upper_station_mm(rear),
        }),
        witnesses: std::array::from_fn(|i| PassageWitnesses {
            first_front: first_front[i].expect("bounded contact has two front projections"),
            last_rear: last_rear[i].expect("bounded contact has two rear projections"),
        }),
        region,
    }))
}

/// 至少一辆车在路口内时，两条弦上须核对的参数范围。`inside` 是各侧车辆在路口内的范围，
/// 另一侧不受限制。
fn paired_domains([a, b]: [Option<[f64; 2]>; 2]) -> [Option<[[f64; 2]; 2]>; 2] {
    if a == Some(WHOLE_CHORD) || b == Some(WHOLE_CHORD) {
        return [Some([WHOLE_CHORD; 2]), None];
    }
    [
        a.map(|inside| [inside, WHOLE_CHORD]),
        b.map(|inside| [WHOLE_CHORD, inside]),
    ]
}

fn lower_station_mm(station: f64) -> u64 {
    (station - 1.0).floor() as u64
}

fn upper_station_mm(station: f64) -> u64 {
    (station + 1.0).ceil() as u64
}

fn gate_boundary_index(id: &str, edges: usize, boundary: u32) -> Result<usize> {
    let gate = boundary as usize;
    if gate == 0 || gate >= edges {
        return Err(invalid(
            CheckFault::PassageInputIncomplete,
            id,
            "missing gate, path geometry or vehicle evidence",
        ));
    }
    Ok(gate)
}

fn invalid(fault: CheckFault, id: &str, reason: &str) -> Error {
    fault.at([id], format!("maneuver {id:?}: {reason}"))
}

fn budget(paths: &[&str]) -> Error {
    CheckFault::PassageBudget.at(
        paths,
        format!("maneuvers {paths:?}: swept contact work limit reached"),
    )
}

/// 一对机动的接触证明共用的工作额度。
struct Work<'w> {
    remaining: &'w mut usize,
    paths: [&'w str; 2],
}

impl Work<'_> {
    fn spend(&mut self, work: usize) -> Result<()> {
        *self.remaining = self
            .remaining
            .checked_sub(work)
            .ok_or_else(|| budget(&self.paths))?;
        Ok(())
    }
}

struct Prepared<'a> {
    stations: PathStations<'a>,
    chords: Vec<SweptChord>,
    bodies: Vec<Body>,
}

impl<'a> Prepared<'a> {
    fn new(path: PassageGeometry<'a, '_>, work: &mut Work<'_>) -> Result<Self> {
        let [entry, exit] = path.connector;
        if path.edges.is_empty()
            || path.vehicles.is_empty()
            || entry >= exit
            || exit > path.edges.len()
        {
            return Err(invalid(
                CheckFault::PassageInputIncomplete,
                path.id,
                "missing path geometry or vehicle evidence",
            ));
        }
        work.spend(path.edges.len())?;
        work.spend(path.vehicles.len())?;
        let mut rectangles = HashSet::with_capacity(path.vehicles.len());
        let mut bodies = Vec::new();
        for (profile, vehicle) in path.vehicles.iter().enumerate() {
            let body = Body::new(path.id, profile, vehicle)?;
            // 同样的车长、后悬和车宽给出完全相同的平面支持函数与车头、车尾位置。
            let dimensions = (
                vehicle.length_mm,
                vehicle.geometry.rear_overhang_mm,
                vehicle.geometry.width_mm,
            );
            if rectangles.insert(dimensions) {
                bodies.push(body);
            }
        }
        let mut boundaries = vec![0_u64];
        let mut chords = Vec::new();
        let mut total_mm = 0_u64;
        let mut previous_end: Option<CanonicalPoint> = None;
        for (edge_index, edge) in path.edges.iter().enumerate() {
            work.spend(edge.points.len())?;
            let (Some(first), Some(last), Some(finish)) = (
                edge.points.first(),
                edge.points.last(),
                edge.segments.last(),
            ) else {
                return Err(invalid(
                    CheckFault::PassageGeometryInvalid,
                    path.id,
                    "missing canonical chords",
                ));
            };
            if previous_end.is_some_and(|p| p != *first)
                || edge.points.len() != edge.segments.len() + 1
                || edge.length_mm == 0
                || !finish.cumulative_end_meters.is_finite()
                || finish.cumulative_end_meters <= 0.0
            {
                return Err(invalid(
                    CheckFault::PassageGeometryInvalid,
                    path.id,
                    "disconnected or invalid canonical geometry",
                ));
            }
            let arc_m = f64::from(finish.cumulative_end_meters);
            let scale_mm = f64::from(edge.length_mm) / arc_m;
            let mut previous_m = 0.0;
            for (chord_index, (pair, segment)) in
                edge.points.windows(2).zip(edge.segments).enumerate()
            {
                if pair
                    .iter()
                    .any(|p| p.y != 0.0 || !p.x.is_finite() || !p.z.is_finite())
                    || segment.tangent[1] != 0.0
                    || !segment.length_meters.is_finite()
                    || segment.length_meters <= 0.0
                    || !segment.cumulative_end_meters.is_finite()
                    || f64::from(segment.cumulative_end_meters) <= previous_m
                {
                    return Err(invalid(
                        CheckFault::PassageGeometryInvalid,
                        path.id,
                        "uncertified planar pose geometry",
                    ));
                }
                let start = [f64::from(pair[0].x), f64::from(pair[0].z)];
                let end = [f64::from(pair[1].x), f64::from(pair[1].z)];
                let delta = sub(end, start);
                let tangent = [f64::from(segment.tangent[0]), f64::from(segment.tangent[2])];
                let norm = libm::hypot(tangent[0], tangent[1]);
                if !(0.99..=1.01).contains(&norm) || dot(delta, tangent) <= 0.0 {
                    return Err(invalid(
                        CheckFault::PassageGeometryInvalid,
                        path.id,
                        "invalid canonical chord tangent",
                    ));
                }
                let tangent = tangent.map(|x| x / norm);
                // 包住规范累计站位、线性插值和位姿基的 f32 运算误差。
                let coord_scale = start
                    .into_iter()
                    .chain(end)
                    .map(f64::abs)
                    .fold(arc_m.max(1.0), f64::max);
                let pose_pad_m = 32.0 * f64::from(f32::EPSILON) * coord_scale;
                let station_pad_mm = 32.0 * f64::from(f32::EPSILON) * f64::from(edge.length_mm);
                let chord = Chord {
                    edge_ordinal: edge.ordinal,
                    edge_index,
                    chord_index,
                    start,
                    delta,
                    tangent,
                    normal: [-tangent[1], tangent[0]],
                    begin_mm: total_mm as f64 + previous_m * scale_mm,
                    span_mm: f64::from(segment.length_meters) * scale_mm,
                    pose_pad_m,
                    station_pad_mm,
                };
                work.spend(bodies.len())?;
                let bounds = bodies
                    .iter()
                    .map(|body| Sweep::new(&chord, body).bounds(WHOLE_CHORD))
                    .reduce(Bounds::union)
                    .expect("validated nonempty body set");
                chords.push(SweptChord {
                    chord,
                    bounds,
                    inside: false,
                });
                previous_m = f64::from(segment.cumulative_end_meters);
            }
            previous_end = Some(*last);
            total_mm = total_mm
                .checked_add(u64::from(edge.length_mm))
                .ok_or_else(|| budget(&[path.id]))?;
            boundaries.push(total_mm);
        }
        let stations = PathStations {
            id: path.id,
            boundaries,
            connector: path.connector,
            setback_mm: 0,
            overhang_mm: [|body: &Body| body.front_mm, |body: &Body| body.rear_mm]
                .map(|reach| bodies.iter().map(reach).fold(0.0, f64::max)),
        };
        let mut path = Self {
            stations,
            chords,
            bodies,
        };
        path.mark_inside();
        Ok(path)
    }

    /// 停止线改从入口车道末端向上游后移 `setback_mm`，路口内的范围随之变大。超出车道起点时
    /// 不移动，返回 `false`。
    fn set_back(&mut self, setback_mm: u64) -> bool {
        let stations = &mut self.stations;
        if setback_mm > stations.boundaries[stations.connector[0]] {
            return false;
        }
        stations.setback_mm = setback_mm;
        self.mark_inside();
        true
    }

    fn mark_inside(&mut self) {
        for swept in &mut self.chords {
            swept.inside = (self.bodies.iter())
                .any(|body| (self.stations.inside(Sweep::new(&swept.chord, body))).is_some());
        }
    }
}

#[derive(Debug)]
struct PathStations<'a> {
    id: &'a str,
    boundaries: Vec<u64>,
    connector: [usize; 2],
    /// 停止线从入口车道末端向上游后移的距离。
    setback_mm: u64,
    /// 全部车身从后轴到车头、到车尾的最大距离。
    overhang_mm: [f64; 2],
}

impl<'a> PathStations<'a> {
    fn end_mm(&self) -> u64 {
        self.boundaries[self.boundaries.len() - 1]
    }

    /// 停止线的位置。
    fn entry_mm(&self) -> u64 {
        self.boundaries[self.connector[0]] - self.setback_mm
    }

    /// 扫掠从后轴位于入口车道起点时开始，此时车头在后轴前方。车头位于 `front_mm` 时后轴若还
    /// 没有进入入口车道，这个位置就没有核对过，不能证明那里没有接触。
    ///
    /// # Errors
    /// 有车身在这个位置没有核对过时拒绝。
    fn require_front_swept(&self, front_mm: u64) -> Result<()> {
        let [reach, _] = self.overhang_mm;
        if front_mm as f64 >= reach {
            return Ok(());
        }
        Err(invalid(
            CheckFault::PassageSweepIncomplete,
            self.id,
            &format!(
                "the front bumper at {front_mm} mm is not swept, because the rear axle {reach} mm behind it is still upstream of the entry lane"
            ),
        ))
    }

    /// 扫掠到后轴位于出口车道末端时为止。出口车道短于后悬时，车尾离开路口前的位置没有
    /// 核对过。
    ///
    /// # Errors
    /// 出口车道过短时拒绝。
    fn require_exit_swept(&self) -> Result<()> {
        let exit = self.end_mm() - self.boundaries[self.connector[1]];
        let [_, rear] = self.overhang_mm;
        if exit as f64 >= rear {
            return Ok(());
        }
        Err(invalid(
            CheckFault::PassageSweepIncomplete,
            self.id,
            &format!(
                "the {exit} mm exit lane is shorter than the {rear} mm rear overhang, so positions leaving the junction are not swept"
            ),
        ))
    }

    /// 车辆在路口内时，参考点在这条弦上的参数范围，向外取整。
    fn inside(&self, sweep: Sweep<'_>) -> Option<[f64; 2]> {
        let [entry, exit] =
            [self.entry_mm(), self.boundaries[self.connector[1]]].map(|station| station as f64);
        let Sweep { chord, body, .. } = sweep;
        let fraction = |station: f64| (station - chord.begin_mm) / chord.span_mm;
        let first = fraction(entry - body.front_mm - chord.station_pad_mm).max(0.0);
        let last = fraction(exit + body.rear_mm + chord.station_pad_mm).min(1.0);
        (first <= last).then_some([first, last])
    }

    /// 通行段从最早可能接触时的车头位置到最晚可能接触时的车尾位置。`shared_exit` 表示两条机动
    /// 驶入同一出口车道。
    #[allow(clippy::too_many_arguments)]
    fn side(
        &self,
        stage: &PassagePath<'a, '_>,
        shared_exit: bool,
        next_gate_boundary: Option<u32>,
        bumpers: BumperStations,
        witnesses: &PassageWitnesses,
        paths: [&str; 2],
    ) -> Result<ConflictSide<'a>> {
        let gate = gate_boundary_index(self.id, stage.maneuver_end_boundary, stage.gate_boundary)?;
        let gate_mm = self.boundaries[gate];
        self.require_front_swept(gate_mm)?;
        if bumpers.first_front_mm <= gate_mm {
            return Err(invalid(
                CheckFault::PassageReachesGate,
                self.id,
                &format!(
                    "first possible front contact at {} mm reaches the admission gate at {gate_mm} mm; {}; latest-rear bound {} mm",
                    bumpers.first_front_mm,
                    describe_sweep_pair(paths, witnesses.first_front),
                    bumpers.last_rear_mm,
                ),
            ));
        }
        let swept_end = self.end_mm();
        let maneuver_end = self.boundaries[stage.maneuver_end_boundary];
        let clearance_evidence = || {
            format!(
                "latest-rear bound {} mm from {}; swept end {swept_end} mm; maneuver end {maneuver_end} mm",
                bumpers.last_rear_mm,
                describe_sweep_pair(paths, witnesses.last_rear)
            )
        };
        let unbounded = || {
            invalid(
                CheckFault::PassageUnbounded,
                self.id,
                &format!(
                    "nonpositive or unbounded contact passage; {}",
                    clearance_evidence()
                ),
            )
        };
        let end = if shared_exit {
            // 前车车尾越过出口车道起点后，两车在同一条车道上前后行驶，按跟车处理。
            self.boundaries[stage.connector[1]]
        } else {
            if bumpers.last_rear_mm >= swept_end {
                return Err(unbounded());
            }
            if bumpers.last_rear_mm > maneuver_end {
                return Err(invalid(
                    CheckFault::PassagePastExit,
                    self.id,
                    &format!(
                        "yield conflict passage extends past the first published exit fragment; {}",
                        clearance_evidence()
                    ),
                ));
            }
            // 擦边接触的行程短于车长时，最晚的车尾位置不晚于最早的车头位置。此时取 1 mm 的
            // 通行段：车头越过它起、车尾驶离它止，仍覆盖全部可能接触的位置。
            bumpers
                .last_rear_mm
                .max((bumpers.first_front_mm + 1).min(maneuver_end))
        };
        let entry = bumpers.first_front_mm.min(end - 1);
        if entry <= gate_mm {
            return Err(unbounded());
        }
        let longest = stage
            .vehicles
            .iter()
            .map(|body| u64::from(body.length_mm))
            .max()
            .ok_or_else(|| {
                invalid(
                    CheckFault::PassageInputIncomplete,
                    self.id,
                    "missing vehicle evidence",
                )
            })?;
        // 驶过通行段的车辆须能在出口车道上完整停下，否则运行时一直不能放行。
        if end.saturating_add(longest) > swept_end {
            return Err(invalid(
                CheckFault::PassageExitRoomShort,
                self.id,
                &format!(
                    "passage at {end} mm and up to {longest} mm of vehicle do not fit before the exit lane end at {swept_end} mm"
                ),
            ));
        }
        if let Some(next) = next_gate_boundary {
            let next = gate_boundary_index(self.id, stage.maneuver_end_boundary, next)?;
            let next_mm = self.boundaries[next];
            // 运行时用车头站位约束下一道门，先前通行段按车尾清空。
            if next <= gate || end.saturating_add(longest) > next_mm {
                return Err(invalid(
                    CheckFault::PassageBlocksNextGate,
                    self.id,
                    &format!(
                        "passage at {end} mm and up to {longest} mm of vehicle stock do not clear before next gate at {next_mm} mm"
                    ),
                ));
            }
        }
        Ok(ConflictSide {
            stage: ConflictStage {
                path: self.id,
                transition: stage.gate_boundary - 1,
            },
            entry: self.anchor(entry)?,
            exit: self.anchor(end)?,
        })
    }

    fn anchor(&self, distance_mm: u64) -> Result<re::PathAnchorInput> {
        let edge = self
            .boundaries
            .partition_point(|&station| station <= distance_mm)
            - 1;
        let position_mm = distance_mm - self.boundaries[edge];
        let index = u32::try_from(edge).map_err(|_| budget(&[self.id]))?;
        if position_mm == 0 {
            Ok(re::PathAnchorInput::edge_boundary(index))
        } else {
            Ok(re::PathAnchorInput::interior(
                index,
                position_mm as f64 / 1_000.0,
            )?)
        }
    }
}

struct SweptChord {
    chord: Chord,
    // 取每个不同车身的现有保守区间之并，只用于排除，不参与通过判定。
    bounds: Bounds,
    /// 有车身能在这条弦上处于路口内。
    inside: bool,
}

struct Chord {
    edge_ordinal: Option<LaneEdgeOrdinal>,
    edge_index: usize,
    chord_index: usize,
    start: Point,
    delta: Point,
    tangent: Point,
    normal: Point,
    begin_mm: f64,
    span_mm: f64,
    pose_pad_m: f64,
    station_pad_mm: f64,
}

impl Chord {
    fn station(&self, fraction: f64) -> f64 {
        self.begin_mm + fraction * self.span_mm
    }
}

struct Body {
    profile_index: usize,
    front_mm: f64,
    rear_mm: f64,
    half_length: f64,
    half_width: f64,
    offset: f64,
}

impl Body {
    fn new(id: &str, profile_index: usize, vehicle: &PassageVehicle) -> Result<Self> {
        vehicle
            .geometry
            .validate(vehicle.length_mm)
            .map_err(|field| {
                invalid(
                    CheckFault::PassageVehicleInvalid,
                    id,
                    &format!("invalid canonical vehicle evidence: {field:?}"),
                )
            })?;
        let rear_mm = f64::from(vehicle.geometry.rear_overhang_mm);
        let front_mm = f64::from(vehicle.length_mm) - rear_mm;
        Ok(Self {
            profile_index,
            front_mm,
            rear_mm,
            half_length: f64::from(vehicle.length_mm) / 2_000.0,
            half_width: f64::from(vehicle.geometry.width_mm) / 2_000.0,
            offset: (front_mm - rear_mm) / 2_000.0,
        })
    }
}

#[derive(Clone, Copy)]
struct Sweep<'a> {
    chord: &'a Chord,
    body: &'a Body,
    center: Point,
    pad: f64,
}

impl<'a> Sweep<'a> {
    fn new(chord: &'a Chord, body: &'a Body) -> Self {
        Self {
            chord,
            body,
            center: add(chord.start, scale(chord.tangent, body.offset)),
            pad: chord.pose_pad_m + 32.0 * f64::from(f32::EPSILON) * body.half_length,
        }
    }

    fn support(self, axis: Point) -> f64 {
        dot(self.chord.tangent, axis).abs() * self.body.half_length
            + dot(self.chord.normal, axis).abs() * self.body.half_width
            + self.pad
    }

    fn bounds(self, fractions: [f64; 2]) -> Bounds {
        let [lo, hi] =
            fractions.map(|fraction| add(self.center, scale(self.chord.delta, fraction)));
        let padding = [self.support([1.0, 0.0]), self.support([0.0, 1.0])];
        Bounds {
            lo: std::array::from_fn(|axis| lo[axis].min(hi[axis]) - padding[axis]),
            hi: std::array::from_fn(|axis| lo[axis].max(hi[axis]) + padding[axis]),
        }
    }
}

/// 分离轴在两条弦的四个局部方向上把接触条件写成线性不等式。
/// 从 `within` 给出的参数范围起依次裁剪，求可能接触集合在两轴上的闭区间投影。
fn contact_domains(
    a: Sweep<'_>,
    b: Sweep<'_>,
    [[a0, a1], [b0, b1]]: [[f64; 2]; 2],
) -> Option<[[f64; 2]; 2]> {
    let mut polygon = [[0.0, 0.0]; 12];
    polygon[..4].copy_from_slice(&[[a0, b0], [a1, b0], [a1, b1], [a0, b1]]);
    let mut len = 4;
    for axis in [
        a.chord.tangent,
        a.chord.normal,
        b.chord.tangent,
        b.chord.normal,
    ] {
        let delta = [-dot(a.chord.delta, axis), dot(b.chord.delta, axis)];
        let offset = dot(sub(b.center, a.center), axis);
        let limit = a.support(axis) + b.support(axis);
        for sign in [1.0, -1.0] {
            let line = |p| sign * (dot(p, delta) + offset) - limit;
            let mut next = [[0.0, 0.0]; 12];
            let mut count = 0;
            let mut previous = polygon[len - 1];
            let mut f_previous = line(previous);
            for &point in &polygon[..len] {
                let f = line(point);
                if (f < 0.0 && f_previous > 0.0) || (f > 0.0 && f_previous < 0.0) {
                    let crossing = add(
                        previous,
                        scale(sub(point, previous), f_previous / (f_previous - f)),
                    );
                    next[count] = crossing;
                    count += 1;
                }
                if f <= 0.0 {
                    next[count] = point;
                    count += 1;
                }
                previous = point;
                f_previous = f;
            }
            if count == 0 {
                return None;
            }
            polygon = next;
            len = count;
        }
    }
    let mut spans = [[1.0_f64, 0.0_f64]; 2];
    for point in &polygon[..len] {
        for (span, &value) in spans.iter_mut().zip(point) {
            span[0] = span[0].min(value).clamp(0.0, 1.0);
            span[1] = span[1].max(value).clamp(0.0, 1.0);
        }
    }
    Some(spans)
}

#[derive(Debug)]
struct PassageWitnesses {
    first_front: [SweepWitness; 2],
    last_rear: [SweepWitness; 2],
}

fn describe_sweep_pair([left, right]: [&str; 2], [a, b]: [SweepWitness; 2]) -> String {
    let identity = if a.ordinal.is_some() && a.ordinal == b.ordinal {
        " (same published lane edge)"
    } else {
        ""
    };
    format!(
        "{} versus {}{identity}",
        a.describe(left),
        b.describe(right)
    )
}

#[derive(Clone, Copy, Debug)]
struct SweepWitness {
    ordinal: Option<LaneEdgeOrdinal>,
    edge: usize,
    chord: usize,
    profile: usize,
    length_mm: f64,
    width_mm: f64,
    rear_mm: f64,
    domain: [f64; 2],
}

impl SweepWitness {
    fn new(sweep: Sweep<'_>, domain: [f64; 2]) -> Self {
        Self {
            ordinal: sweep.chord.edge_ordinal,
            edge: sweep.chord.edge_index,
            chord: sweep.chord.chord_index,
            profile: sweep.body.profile_index,
            length_mm: sweep.body.front_mm + sweep.body.rear_mm,
            width_mm: 2_000.0 * sweep.body.half_width,
            rear_mm: sweep.body.rear_mm,
            domain,
        }
    }

    fn describe(self, path: &str) -> String {
        let [first, last] = self.domain;
        let lane_id = self
            .ordinal
            .map(|ordinal| format!(" on LFCA lane {}", ordinal.index()))
            .unwrap_or_default();
        format!(
            "path {path:?} edge {} chord {} profile {} ({:.0} mm long, {:.0} mm wide, {:.0} mm rear overhang) at chord fractions [{first:.6}, {last:.6}]{lane_id}",
            self.edge, self.chord, self.profile, self.length_mm, self.width_mm, self.rear_mm
        )
    }
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    lo: Point,
    hi: Point,
}

impl Bounds {
    fn intersection(self, other: Self) -> Option<Self> {
        let overlap = Self {
            lo: std::array::from_fn(|i| self.lo[i].max(other.lo[i])),
            hi: std::array::from_fn(|i| self.hi[i].min(other.hi[i])),
        };
        (0..2)
            .all(|i| overlap.lo[i] <= overlap.hi[i])
            .then_some(overlap)
    }

    fn union(self, other: Self) -> Self {
        Self {
            lo: std::array::from_fn(|i| self.lo[i].min(other.lo[i])),
            hi: std::array::from_fn(|i| self.hi[i].max(other.hi[i])),
        }
    }

    fn ring(self) -> Result<Vec<re::RoadEditingPoint2>> {
        // 数值擦边产生的零面积窗口也必须覆盖规范 f32 区域的可见范围。
        let pad = 32.0
            * f64::from(f32::EPSILON)
            * self
                .lo
                .into_iter()
                .chain(self.hi)
                .map(f64::abs)
                .fold(1.0, f64::max);
        let [min_x, min_z] = self.lo.map(|v| v - pad);
        let [max_x, max_z] = self.hi.map(|v| v + pad);
        [
            [min_x, min_z],
            [max_x, min_z],
            [max_x, max_z],
            [min_x, max_z],
        ]
        .into_iter()
        .map(|[x, z]| Ok(re::RoadEditingPoint2::try_new(x, z)?))
        .collect()
    }
}

fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn add(a: Point, b: Point) -> Point {
    [a[0] + b[0], a[1] + b[1]]
}

fn sub(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}

fn scale(a: Point, by: f64) -> Point {
    [a[0] * by, a[1] * by]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixtureEdge {
        points: [CanonicalPoint; 2],
        segments: [SegmentGeometry; 1],
    }

    impl FixtureEdge {
        fn new(start: [f32; 2], finish: [f32; 2]) -> Self {
            let [dx, dz] = [finish[0] - start[0], finish[1] - start[1]];
            let length = laneflow_static_contract::hypot_rte_f32(dx, dz);
            Self {
                points: [start, finish].map(|[x, z]| CanonicalPoint { x, y: 0.0, z }),
                segments: [SegmentGeometry {
                    length_meters: length,
                    cumulative_end_meters: length,
                    tangent: [dx / length, 0.0, dz / length],
                    up: [0.0, 1.0, 0.0],
                }],
            }
        }

        fn view(&self) -> PassageEdge<'_> {
            PassageEdge {
                ordinal: None,
                points: &self.points,
                segments: &self.segments,
                length_mm: (self.segments[0].length_meters * 1_000.0).round() as u32,
            }
        }
    }

    const CAR: PassageVehicle = PassageVehicle {
        length_mm: 5_000,
        geometry: RoadVehicleGeometry {
            wheelbase_mm: 2_700,
            track_width_mm: 1_500,
            reference_height_mm: 550,
            rear_overhang_mm: 1_000,
            width_mm: 1_800,
            bottom_height_mm: -500,
            top_height_mm: 1_000,
            max_steering_angle_rad: 0.6,
            max_steering_rate_rad_s: 1.0,
        },
    };

    fn path<'a>(id: &'static str, edges: &'a [PassageEdge<'a>]) -> PassagePath<'static, 'a> {
        PassagePath {
            id,
            edges,
            gate_boundary: 1,
            maneuver_end_boundary: edges.len(),
            // 首段是入口车道，其余都在路口内。
            connector: [1, edges.len()],
            vehicles: std::slice::from_ref(&CAR),
        }
    }

    fn crossing_at_gate(gate_x: f32, work: &mut usize) -> Result<ConflictPassages<'static>> {
        crossing_with_vehicles(gate_x, std::slice::from_ref(&CAR), work)
    }

    fn crossing_with_vehicles(
        gate_x: f32,
        vehicles: &[PassageVehicle],
        work: &mut usize,
    ) -> Result<ConflictPassages<'static>> {
        let horiz = [
            FixtureEdge::new([-15.0, 0.0], [gate_x, 0.0]),
            FixtureEdge::new([gate_x, 0.0], [15.0, 0.0]),
        ];
        let vert = [
            FixtureEdge::new([0.0, -18.0], [0.0, -7.0]),
            FixtureEdge::new([0.0, -7.0], [0.0, 15.0]),
        ];
        let a = [horiz[0].view(), horiz[1].view()];
        let b = [vert[0].view(), vert[1].view()];
        plan_conflict(
            PassagePath {
                vehicles,
                ..path("left", &a)
            },
            PassagePath {
                vehicles,
                ..path("through", &b)
            },
            work,
        )
    }

    #[test]
    fn crossing_passages_include_front_entry_and_tail_clearance() {
        let conflict = crossing_at_gate(-7.0, &mut 64).expect("contact after both gates");
        for side in [conflict.first, conflict.second] {
            let progress = |anchor| match anchor {
                re::PathAnchorInput::Interior {
                    path_edge_index: 1,
                    progress_meters,
                } => progress_meters,
                other => panic!("expected an anchor after gate, got {other:?}"),
            };
            assert!(matches!(side.stage.path, "left" | "through"));
            assert!((6.09..6.10).contains(&progress(side.entry)));
            assert!((7.90..7.91).contains(&progress(side.exit)));
        }
        assert_eq!(conflict.region.len(), 4);
    }

    #[test]
    fn diagonal_parallel_chassis_are_separated_despite_overlapping_axis_bounds() {
        let westbound = [
            FixtureEdge::new([-20.0, -20.0], [-10.0, -10.0]),
            FixtureEdge::new([-10.0, -10.0], [10.0, 10.0]),
            FixtureEdge::new([10.0, 10.0], [20.0, 20.0]),
        ];
        let eastbound = [
            FixtureEdge::new([22.0, 18.0], [12.0, 8.0]),
            FixtureEdge::new([12.0, 8.0], [-8.0, -12.0]),
            FixtureEdge::new([-8.0, -12.0], [-18.0, -22.0]),
        ];
        let a = westbound.each_ref().map(FixtureEdge::view);
        let b = eastbound.each_ref().map(FixtureEdge::view);
        let [a, b] = [path("a", &a), path("b", &b)].map(|path| PassagePath {
            connector: [1, 2],
            ..path
        });
        let Err(separation) = plan_conflict(a, b, &mut 64) else {
            panic!("parallel chassis are separated by 8.sqrt() metres between axes");
        };
        assert_eq!(
            separation.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::ContactMissing)
        );
    }

    #[test]
    fn latest_rear_witness_reports_lane_identity_past_the_exit_fragment() {
        let merge = |z| {
            [
                FixtureEdge::new([-35., z], [-24., z]),
                FixtureEdge::new([-24., z], [0., 0.]),
                FixtureEdge::new([0., 0.], [20., 0.]),
                FixtureEdge::new([20., 0.], [30., 0.]),
            ]
        };
        let a = merge(-6.);
        let b = merge(6.);
        let mut left = a.each_ref().map(FixtureEdge::view);
        let mut right = b.each_ref().map(FixtureEdge::view);
        left[3].ordinal = Some(LaneEdgeOrdinal::from_raw(12));
        for (right_ordinal, shared) in [(12, true), (13, false)] {
            right[3].ordinal = Some(LaneEdgeOrdinal::from_raw(right_ordinal));
            let (mut yielding, mut priority) = (path("yielding", &left), path("priority", &right));
            yielding.maneuver_end_boundary = 3;
            priority.maneuver_end_boundary = 3;
            let error = plan_conflict(yielding, priority, &mut 128).unwrap_err();
            assert_eq!(
                error.check_fault(),
                Some((CheckFault::PassagePastExit, vec!["yielding"])),
                "{error}"
            );
            let error = error.to_string();
            assert!(error.contains("latest-rear bound"), "{error}");
            assert!(
                error.contains("path \"yielding\" edge 3 chord 0"),
                "{error}"
            );
            assert!(
                error.contains("path \"priority\" edge 3 chord 0"),
                "{error}"
            );
            assert!(
                error.contains(&format!("LFCA lane {right_ordinal}")),
                "{error}"
            );
            assert_eq!(
                error.contains("same published lane edge"),
                shared,
                "{error}"
            );
        }
    }

    #[test]
    fn gate_inside_contact_and_exhausted_work_fail_closed() {
        let Err(unsafe_gate) = crossing_at_gate(-0.5, &mut 64) else {
            panic!("the vehicle at the gate can already contact priority traffic");
        };
        assert_eq!(
            unsafe_gate.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::PassageReachesGate)
        );
    }

    #[test]
    fn contact_classification_distinguishes_proven_separation_from_incomplete_work() {
        let line = |y: f32, entry: f32, exit: f32| {
            [
                FixtureEdge::new([-entry - 5.0, y], [-5.0, y]),
                FixtureEdge::new([-5.0, y], [5.0, y]),
                FixtureEdge::new([5.0, y], [5.0 + exit, y]),
            ]
        };
        let classify = |entry, exit| {
            let [a, b] = [line(0.0, 10.0, 10.0), line(10.0, entry, exit)];
            let a = a.each_ref().map(FixtureEdge::view);
            let b = b.each_ref().map(FixtureEdge::view);
            let [a, b] = [path("left", &a), path("right", &b)].map(|path| PassagePath {
                connector: [1, 2],
                ..path
            });
            classify_contact(a.geometry(), b.geometry(), &mut 64).map(|contact| match contact {
                Contact::Separated { swept_mm } => swept_mm,
                other => panic!("parallel lines 10 m apart: {other:?}"),
            })
        };
        assert_eq!(classify(10.0, 10.0).unwrap(), [30_000, 30_000]);
        // 后轴到车头 4 m，后悬 1 m。进出车道刚好够长时，路口内的位置都已扫掠。
        assert_eq!(classify(4.0, 1.0).unwrap(), [30_000, 15_000]);
        for (entry, exit) in [(3.9, 10.0), (10.0, 0.9)] {
            assert_eq!(
                classify(entry, exit).unwrap_err().check_fault(),
                Some((CheckFault::PassageSweepIncomplete, vec!["right"]))
            );
        }

        let a = line(0.0, 10.0, 10.0);
        let b = line(10.0, 10.0, 10.0);
        let a = a.each_ref().map(FixtureEdge::view);
        let b = b.each_ref().map(FixtureEdge::view);
        let a = path("left", &a);
        let b = path("right", &b);
        let stopped = classify_contact(a.geometry(), b.geometry(), &mut 0).unwrap_err();
        assert_eq!(
            stopped.check_fault(),
            Some((CheckFault::PassageBudget, vec!["left", "right"]))
        );
        let missing = PassageGeometry {
            vehicles: &[],
            ..b.geometry()
        };
        assert!(classify_contact(a.geometry(), missing, &mut 64).is_err());
    }

    #[test]
    fn gate_neutral_proof_is_reusable_and_names_the_limiting_contact() {
        let horizontal = [
            FixtureEdge::new([-15.0, 0.0], [-7.0, 0.0]),
            FixtureEdge::new([-7.0, 0.0], [-0.5, 0.0]),
            FixtureEdge::new([-0.5, 0.0], [15.0, 0.0]),
        ];
        let vertical = [
            FixtureEdge::new([0.0, -18.0], [0.0, -7.0]),
            FixtureEdge::new([0.0, -7.0], [0.0, 15.0]),
        ];
        let a = horizontal.each_ref().map(FixtureEdge::view);
        let b = vertical.each_ref().map(FixtureEdge::view);
        let mut budget = 64;
        let proof = prove_contact(
            path("left", &a).geometry(),
            path("through", &b).geometry(),
            &mut budget,
        )
        .unwrap();
        // 两条路径在各自的 15 m 和 18 m 处垂直相交，车宽 1.8 m。
        for (bumpers, crossing) in proof.bumper_stations_mm().into_iter().zip([15_000, 18_000]) {
            assert!((crossing - 910..crossing - 890).contains(&bumpers.first_front_mm));
            assert!((crossing + 890..crossing + 910).contains(&bumpers.last_rear_mm));
        }
        let error = proof
            .certify(
                [
                    &PassagePath {
                        gate_boundary: 2,
                        ..path("left", &a)
                    },
                    &path("through", &b),
                ],
                [None; 2],
            )
            .unwrap_err();
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::PassageReachesGate, vec!["left"])),
            "{error}"
        );
        let error = error.to_string();
        assert!(error.contains("at 14500 mm"), "{error}");
        assert!(
            error.contains("path \"left\" edge 1 chord 0 profile 0"),
            "{error}"
        );
        assert!(
            error.contains("path \"through\" edge 1 chord 0 profile 0"),
            "{error}"
        );
        assert!(error.contains("rear overhang"), "{error}");

        let mut gated_budget = 64;
        let planned =
            plan_conflict(path("left", &a), path("through", &b), &mut gated_budget).unwrap();
        assert_eq!(
            proof
                .certify([&path("left", &a), &path("through", &b)], [None; 2])
                .unwrap(),
            planned
        );
        assert_eq!(budget, gated_budget);
    }

    #[test]
    fn a_setback_covers_the_contacts_that_the_moved_stop_line_brings_into_the_junction() {
        fn edges(from: [f32; 2], step: [f32; 2], cuts: &[f32]) -> Vec<FixtureEdge> {
            let at = |along: f32| [0, 1].map(|axis| from[axis] + step[axis] * along);
            cuts.windows(2)
                .map(|cut| FixtureEdge::new(at(cut[0]), at(cut[1])))
                .collect()
        }
        // 停止线在 x = 0，车头到 x = -1.9 m 处就会碰到沿 x = -1 横穿的车。车道切成短弦，各弦不会
        // 因为另一处在路口内而一并算入。
        let approach = edges(
            [0.0; 2],
            [1.0, 0.0],
            &[
                -15.0, -8.0, -6.0, -5.0, -4.0, -3.0, -2.0, -1.0, 0.0, 10.0, 20.0,
            ],
        );
        let crossing = edges(
            [-1.0, 0.0],
            [0.0, 1.0],
            &[-50.0, -30.0, -20.0, -10.0, 10.0, 30.0],
        );
        let a: Vec<_> = approach.iter().map(FixtureEdge::view).collect();
        let b: Vec<_> = crossing.iter().map(FixtureEdge::view).collect();
        // `connector` 是对方在路口内的一段。
        let setbacks = |connector, limits_mm| {
            let paths =
                [("left", &a, [8, 9]), ("through", &b, connector)].map(|(id, edges, connector)| {
                    PassageGeometry {
                        id,
                        edges,
                        connector,
                        vehicles: std::slice::from_ref(&CAR),
                    }
                });
            stop_line_setbacks(paths, limits_mm, 4_096).unwrap()
        };
        let inside = [3, 4];
        let outside = [1, 2];
        // 横穿处在对方的路口内：接触的范围一次就能看全。
        let [moved, other] = setbacks(inside, [3_000; 2]).expect("room to move");
        assert!((1_900..=1_905).contains(&moved), "{moved}");
        assert_eq!(other, 0);
        // 横穿处在对方的出口车道上：只有停止线之后的接触计入，移动以后才看到其余的。
        let [moved, other] = setbacks(outside, [3_000; 2]).expect("room to move");
        assert!((1_900..=1_905).contains(&moved), "{moved}");
        assert_eq!(other, 0);

        for connector in [inside, outside] {
            // 上限恰好够时移到上限，再少 1 mm 就避不开。
            let [moved, _] = setbacks(connector, [3_000; 2]).unwrap();
            assert_eq!(setbacks(connector, [moved, 3_000]), Some([moved, 0]));
            assert_eq!(setbacks(connector, [moved - 1, 3_000]), None);
            // 这一侧不能移动时，移动对方也避不开。
            assert_eq!(setbacks(connector, [0, 3_000]), None);
        }
    }

    #[test]
    fn a_passage_does_not_depend_on_where_the_lanes_are_cut() {
        let vertical = [
            FixtureEdge::new([0.0, -18.0], [0.0, -7.0]),
            FixtureEdge::new([0.0, -7.0], [0.0, 15.0]),
        ];
        let b = vertical.each_ref().map(FixtureEdge::view);
        // 同一条直线，后一种切成 0.5 m 一段。
        let run = |cuts: &[f32]| {
            let edges: Vec<_> = cuts
                .windows(2)
                .map(|cut| FixtureEdge::new([cut[0], 0.0], [cut[1], 0.0]))
                .collect();
            let a: Vec<_> = edges.iter().map(FixtureEdge::view).collect();
            let conflict = plan_conflict(path("left", &a), path("through", &b), &mut 4_096)
                .expect("contact after both gates");
            let station = |anchor| match anchor {
                re::PathAnchorInput::Interior {
                    path_edge_index,
                    progress_meters,
                } => 15.0 + f64::from(cuts[path_edge_index as usize]) + progress_meters,
                other => panic!("expected an interior anchor, got {other:?}"),
            };
            (
                [conflict.first.entry, conflict.first.exit].map(station),
                conflict.second,
            )
        };
        let (whole, through) = run(&[-15.0, -7.0, 15.0]);
        let fine: Vec<_> = std::iter::once(-15.0)
            .chain((-14..=30).map(|step| step as f32 * 0.5))
            .collect();
        let (pieces, through_pieces) = run(&fine);
        for (whole, piece) in whole.into_iter().zip(pieces) {
            assert!((whole - piece).abs() < 0.005, "{whole} / {piece}");
        }
        assert!((14.09..14.11).contains(&whole[0]) && (15.89..15.91).contains(&whole[1]));
        assert_eq!(through.stage.path, through_pieces.stage.path);
    }

    #[test]
    fn a_grazing_passage_covers_the_contact_and_stays_in_the_exit_fragment() {
        // 两条近乎平行的路径仅在折角附近擦边。接触站位沿车道的区间短于车身。
        let straight = [
            FixtureEdge::new([-20., 0.], [-7., 0.]),
            FixtureEdge::new([-7., 0.], [20., 0.]),
        ];
        let priority = straight.each_ref().map(FixtureEdge::view);
        for (cut_x, clear) in [(0.0_f32, true), (-2.0, false)] {
            let mut xs = vec![-20., -7., cut_x];
            if cut_x < 0. {
                xs.push(0.);
            }
            xs.push(20.);
            let point = |x: f32| [x, 1.82 + 0.006 * x.abs()];
            let bend = xs
                .windows(2)
                .map(|w| FixtureEdge::new(point(w[0]), point(w[1])))
                .collect::<Vec<_>>();
            let yielding = bend.iter().map(FixtureEdge::view).collect::<Vec<_>>();
            let bounded = path("yielding", &yielding);
            let through = path("priority", &priority);
            let proof = prove_contact(bounded.geometry(), through.geometry(), &mut 128).unwrap();
            let cut_station = u64::from(yielding[0].length_mm) + u64::from(yielding[1].length_mm);
            let bumpers = proof.bumper_stations_mm()[0];
            assert!(bumpers.last_rear_mm < bumpers.first_front_mm);
            assert_eq!(bumpers.last_rear_mm < cut_station, clear);

            let result = plan_conflict(
                PassagePath {
                    maneuver_end_boundary: 2,
                    ..bounded
                },
                through,
                &mut 128,
            );
            if clear {
                let first = result.unwrap().first;
                let station = |anchor| match anchor {
                    re::PathAnchorInput::EdgeBoundary { boundary_index } => yielding
                        [..boundary_index as usize]
                        .iter()
                        .map(|edge| u64::from(edge.length_mm))
                        .sum(),
                    re::PathAnchorInput::Interior {
                        path_edge_index,
                        progress_meters,
                    } => {
                        yielding[..path_edge_index as usize]
                            .iter()
                            .map(|edge| u64::from(edge.length_mm))
                            .sum::<u64>()
                            + (progress_meters * 1_000.0).round() as u64
                    }
                    re::PathAnchorInput::Gate(_) => unreachable!("a passage ends at a station"),
                };
                let (entry, exit): (u64, u64) = (station(first.entry), station(first.exit));
                assert_eq!(exit, entry + 1);
                assert!(entry <= bumpers.first_front_mm && exit >= bumpers.last_rear_mm);
                assert!(exit <= cut_station);
            } else {
                assert_eq!(
                    result.unwrap_err().check_fault().map(|(fault, _)| fault),
                    Some(CheckFault::PassagePastExit)
                );
            }
        }
    }

    #[test]
    fn broad_phase_and_surviving_body_pair_use_separate_budget_units() {
        // 两侧准备各 9 次，四对弦均需先验排除，最后一对弦进入车身核查。
        let mut exact = 23;
        crossing_at_gate(-7.0, &mut exact).expect("all charged comparisons fit");
        assert_eq!(exact, 0);
        let error = crossing_at_gate(-7.0, &mut 22).unwrap_err();
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::PassageBudget, vec!["left", "through"])),
            "{error}"
        );
    }

    #[test]
    fn equal_planar_rectangles_preserve_passages_and_charge_vehicle_validation() {
        let other = PassageVehicle {
            geometry: RoadVehicleGeometry {
                wheelbase_mm: 2_800,
                top_height_mm: 1_100,
                max_steering_angle_rad: 0.5,
                ..CAR.geometry
            },
            ..CAR
        };
        let mut one = 64;
        let expected = crossing_at_gate(-7.0, &mut one).unwrap();
        let mut two = 64;
        let actual = crossing_with_vehicles(-7.0, &[CAR, other], &mut two).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(
            one - two,
            2,
            "each additional profile was validated on both sides"
        );

        let invalid_duplicate = PassageVehicle {
            geometry: RoadVehicleGeometry {
                wheelbase_mm: 0,
                ..CAR.geometry
            },
            ..CAR
        };
        let error = crossing_with_vehicles(-7.0, &[CAR, invalid_duplicate], &mut 64).unwrap_err();
        assert_eq!(
            error.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::PassageVehicleInvalid),
            "{error}"
        );
    }

    #[test]
    fn changes_in_the_planar_support_and_bumper_offsets_remain_distinct() {
        let mut vehicles = [
            CAR,
            PassageVehicle {
                length_mm: 5_500,
                ..CAR
            },
            PassageVehicle {
                geometry: RoadVehicleGeometry {
                    rear_overhang_mm: 800,
                    ..CAR.geometry
                },
                ..CAR
            },
            PassageVehicle {
                geometry: RoadVehicleGeometry {
                    width_mm: 2_000,
                    ..CAR.geometry
                },
                ..CAR
            },
        ];
        let mut expected_work = 256;
        let expected = crossing_with_vehicles(-7.0, &vehicles, &mut expected_work).unwrap();
        assert_eq!(256 - expected_work, 56);
        vehicles.reverse();
        let mut actual_work = 256;
        let actual = crossing_with_vehicles(-7.0, &vehicles, &mut actual_work).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(actual_work, expected_work);
    }
}
