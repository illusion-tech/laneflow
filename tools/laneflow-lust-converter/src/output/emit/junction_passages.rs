//! 将已编译平面机动上的连续车身接触范围转换为冲突通道站位。

use std::collections::HashSet;

use crate::{CheckFault, Error, Result};
use laneflow_compiler::road_editing as re;
use laneflow_static_contract::{LaneEdgeOrdinal, RoadVehicleGeometry};
use laneflow_static_network::{CanonicalPoint, SegmentGeometry};

use super::junction_yield::{ConflictPassages, ConflictSide, ConflictStage};

type Point = [f64; 2];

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
    pub vehicles: &'geometry [PassageVehicle],
}

pub(super) struct PassageGeometry<'a, 'geometry> {
    pub id: &'a str,
    pub edges: &'geometry [PassageEdge<'geometry>],
    pub vehicles: &'geometry [PassageVehicle],
}

impl<'a, 'geometry> PassagePath<'a, 'geometry> {
    fn geometry(&self) -> PassageGeometry<'a, 'geometry> {
        PassageGeometry {
            id: self.id,
            edges: self.edges,
            vehicles: self.vehicles,
        }
    }
}

/// 只证明可能接触的站位范围与区域。出具冲突通道前还须核验准入门。
#[derive(Debug)]
pub(super) struct ContactProof<'a> {
    stations: [PathStations<'a>; 2],
    windows: [[u64; 2]; 2],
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
    /// 按传入路径顺序返回从各自起点累计、向外取整的保守站位范围，单位毫米。
    pub(super) fn windows_mm(&self) -> [[u64; 2]; 2] {
        self.windows
    }

    /// 车头首次接触下界与车尾清空上界各自向外取整。两者来自独立的车身投影。
    pub(super) fn bumper_stations_mm(&self) -> [BumperStations; 2] {
        self.bumpers
    }

    /// 核验两侧准入时的车头均在首次可能接触之前，以同一次证明出具冲突通道。
    /// 车尾投影仅用于端点包络和清空，门和通道入口按车头站位比较。
    fn certify(
        &self,
        stages: [&PassagePath<'a, '_>; 2],
        next_gate_boundaries: [Option<u32>; 2],
        release_at_rear: bool,
    ) -> Result<ConflictPassages<'a>> {
        let paths = self.stations.each_ref().map(|path| path.id);
        let [yielding, priority] = &self.stations;
        let [mut left, mut right] = self.windows_mm();
        let [left_bumpers, right_bumpers] = self.bumper_stations_mm();
        if release_at_rear {
            left[1] = left_bumpers.last_rear_mm;
            right[1] = right_bumpers.last_rear_mm;
        }
        Ok(ConflictPassages {
            first: yielding.side(
                left,
                stages[0],
                next_gate_boundaries[0],
                left_bumpers,
                &self.witnesses[0],
                paths,
            )?,
            second: priority.side(
                right,
                stages[1],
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
    plan_conflict_for_stages(yielding, priority, next_gate_boundaries, false, remaining)
}

pub(super) fn plan_fork_conflict<'a>(
    a: PassagePath<'a, '_>,
    b: PassagePath<'a, '_>,
    next_gate_boundaries: [Option<u32>; 2],
    remaining: &mut usize,
) -> Result<ConflictPassages<'a>> {
    plan_conflict_for_stages(a, b, next_gate_boundaries, true, remaining)
}

fn plan_conflict_for_stages<'a>(
    yielding: PassagePath<'a, '_>,
    priority: PassagePath<'a, '_>,
    next_gate_boundaries: [Option<u32>; 2],
    shared_approach: bool,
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
    let proof = if shared_approach {
        prove_fork_contact(yielding.geometry(), priority.geometry(), remaining)?
    } else {
        prove_contact(yielding.geometry(), priority.geometry(), remaining)?
    };
    proof.certify(
        [&yielding, &priority],
        next_gate_boundaries,
        shared_approach,
    )
}

/// 在规范折线的逐弦恒定姿态下，用全部适用车身证明接触范围。
pub(super) fn prove_contact<'a>(
    yielding: PassageGeometry<'a, '_>,
    priority: PassageGeometry<'a, '_>,
    remaining: &mut usize,
) -> Result<ContactProof<'a>> {
    let id = yielding.id;
    require_contact(id, classify_contact(yielding, priority, remaining)?)
}

/// `Ok(None)` 表示已检查全路径与全部适用车身，未发现可能接触。
/// 无法完成证明时返回错误，包括几何证据不足和工作额度耗尽。
pub(super) fn classify_contact<'a>(
    a: PassageGeometry<'a, '_>,
    b: PassageGeometry<'a, '_>,
    remaining: &mut usize,
) -> Result<Option<ContactProof<'a>>> {
    let paths = [Prepared::new(a, remaining)?, Prepared::new(b, remaining)?];
    prove_prepared(paths, 0, remaining)
}

/// 共用入口上的纵向占用仍由跟车保护。比较中保留入口与另一支路的所有接触。
pub(super) fn prove_fork_contact<'a>(
    a: PassageGeometry<'a, '_>,
    b: PassageGeometry<'a, '_>,
    remaining: &mut usize,
) -> Result<ContactProof<'a>> {
    spend(remaining, a.edges.len().min(b.edges.len()))?;
    let shared = a
        .edges
        .iter()
        .zip(b.edges)
        .take_while(|(a, b)| {
            a.ordinal.is_some()
                && a.ordinal == b.ordinal
                && a.length_mm == b.length_mm
                && a.points == b.points
                && a.segments == b.segments
        })
        .count();
    if shared == 0 || shared == a.edges.len().min(b.edges.len()) {
        return Err(invalid(
            CheckFault::PassageInputIncomplete,
            a.id,
            "missing common approach or distinct branches",
        ));
    }
    let id = a.id;
    let paths = [Prepared::new(a, remaining)?, Prepared::new(b, remaining)?];
    require_contact(id, prove_prepared(paths, shared, remaining)?)
}

fn require_contact<'a>(id: &str, proof: Option<ContactProof<'a>>) -> Result<ContactProof<'a>> {
    proof.ok_or_else(|| {
        invalid(
            CheckFault::ContactMissing,
            id,
            "no contact for the source yield relation",
        )
    })
}

fn prove_prepared<'a>(
    paths: [Prepared<'a>; 2],
    shared: usize,
    remaining: &mut usize,
) -> Result<Option<ContactProof<'a>>> {
    let mut windows = [[f64::INFINITY, f64::NEG_INFINITY]; 2];
    let mut bumpers = windows;
    let mut first_contact = [None; 2];
    let mut first_front = [None; 2];
    let mut last_rear = [None; 2];
    let mut zone: Option<Bounds> = None;
    let vehicle_pairs = paths[0]
        .bodies
        .len()
        .checked_mul(paths[1].bodies.len())
        .ok_or_else(budget)?;
    for a in &paths[0].chords {
        for b in &paths[1].chords {
            spend(remaining, 1)?;
            if a.chord.edge_index < shared && b.chord.edge_index < shared {
                continue;
            }
            if a.bounds.intersection(b.bounds).is_none() {
                continue;
            }
            spend(remaining, vehicle_pairs)?;
            for body_a in &paths[0].bodies {
                let left = Sweep::new(&a.chord, body_a);
                let left_bounds = left.bounds([0.0, 1.0]);
                for body_b in &paths[1].bodies {
                    let right = Sweep::new(&b.chord, body_b);
                    if left_bounds.intersection(right.bounds([0.0, 1.0])).is_none() {
                        continue;
                    }
                    let Some(domains) = contact_domains(left, right) else {
                        continue;
                    };
                    let sweeps = [left, right];
                    for (i, sweep) in sweeps.into_iter().enumerate() {
                        let [first, last] = domains[i];
                        let start = sweep.chord.station(first) + sweep.body.front_mm
                            - sweep.chord.station_pad_mm;
                        let end = sweep.chord.station(last) - sweep.body.rear_mm
                            + sweep.chord.station_pad_mm;
                        // 当短小或擦边的接触投影小于车长时，也保留正长的通道。
                        let lower = start.min(end);
                        let reduces_window = lower < windows[i][0];
                        let reduces_front = start < bumpers[i][0];
                        let raises_rear = end > bumpers[i][1];
                        if reduces_window || reduces_front || raises_rear {
                            let witness = FirstContact {
                                pair: [
                                    SweepWitness::new(sweeps[0], domains[0]),
                                    SweepWitness::new(sweeps[1], domains[1]),
                                ],
                                front_mm: start,
                                rear_mm: end,
                            };
                            if reduces_window {
                                first_contact[i] = Some(witness);
                                windows[i][0] = lower;
                            }
                            if reduces_front {
                                first_front[i] = Some(witness);
                                bumpers[i][0] = start;
                            }
                            if raises_rear {
                                last_rear[i] = Some(witness.pair);
                            }
                        }
                        windows[i][1] = windows[i][1].max(start.max(end));
                        bumpers[i][1] = bumpers[i][1].max(end);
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
    let Some(region) = zone else {
        return Ok(None);
    };
    Ok(Some(ContactProof {
        stations: paths.map(|path| path.stations),
        windows: windows.map(|[lo, hi]| [lower_station_mm(lo), upper_station_mm(hi)]),
        bumpers: bumpers.map(|[front, rear]| BumperStations {
            first_front_mm: lower_station_mm(front),
            last_rear_mm: upper_station_mm(rear),
        }),
        witnesses: std::array::from_fn(|i| PassageWitnesses {
            first: first_contact[i].expect("bounded contact has two station projections"),
            first_front: first_front[i].expect("bounded contact has two front projections"),
            last_rear: last_rear[i].expect("bounded contact has two rear projections"),
        }),
        region,
    }))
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

fn budget() -> Error {
    CheckFault::PassageBudget.because("swept contact work limit reached")
}

fn spend(remaining: &mut usize, work: usize) -> Result<()> {
    *remaining = remaining.checked_sub(work).ok_or_else(budget)?;
    Ok(())
}

struct Prepared<'a> {
    stations: PathStations<'a>,
    chords: Vec<SweptChord>,
    bodies: Vec<Body>,
}

impl<'a> Prepared<'a> {
    fn new(path: PassageGeometry<'a, '_>, remaining: &mut usize) -> Result<Self> {
        if path.edges.is_empty() || path.vehicles.is_empty() {
            return Err(invalid(
                CheckFault::PassageInputIncomplete,
                path.id,
                "missing path geometry or vehicle evidence",
            ));
        }
        spend(remaining, path.edges.len())?;
        spend(remaining, path.vehicles.len())?;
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
            spend(remaining, edge.points.len())?;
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
                spend(remaining, bodies.len())?;
                let bounds = bodies
                    .iter()
                    .map(|body| Sweep::new(&chord, body).bounds([0.0, 1.0]))
                    .reduce(Bounds::union)
                    .expect("validated nonempty body set");
                chords.push(SweptChord { chord, bounds });
                previous_m = f64::from(segment.cumulative_end_meters);
            }
            previous_end = Some(*last);
            total_mm = total_mm
                .checked_add(u64::from(edge.length_mm))
                .ok_or_else(budget)?;
            boundaries.push(total_mm);
        }
        Ok(Self {
            stations: PathStations {
                id: path.id,
                boundaries,
            },
            chords,
            bodies,
        })
    }
}

#[derive(Debug)]
struct PathStations<'a> {
    id: &'a str,
    boundaries: Vec<u64>,
}

impl<'a> PathStations<'a> {
    fn side(
        &self,
        [start, end]: [u64; 2],
        stage: &PassagePath<'a, '_>,
        next_gate_boundary: Option<u32>,
        bumpers: BumperStations,
        witnesses: &PassageWitnesses,
        paths: [&str; 2],
    ) -> Result<ConflictSide<'a>> {
        let gate = gate_boundary_index(self.id, stage.maneuver_end_boundary, stage.gate_boundary)?;
        let gate_mm = self.boundaries[gate];
        if bumpers.first_front_mm <= gate_mm {
            return Err(invalid(
                CheckFault::PassageReachesGate,
                self.id,
                &format!(
                    "first possible front contact at {} mm reaches the admission gate at {gate_mm} mm; {}; passage lower bound {start} mm at {}; latest-rear bound {} mm",
                    bumpers.first_front_mm,
                    witnesses.first_front.describe_pair(paths),
                    witnesses.first.describe(paths),
                    bumpers.last_rear_mm,
                ),
            ));
        }
        // 包络下端可能取自车尾投影。LFCA 以车头进入通道，以车尾清空通道。
        // 仅在全部车头接触下界都在门之后时，将重叠的入口抬到门后的第一毫米。
        let entry = start.max(gate_mm.checked_add(1).ok_or_else(budget)?);
        if entry > bumpers.first_front_mm || end < bumpers.last_rear_mm {
            return Err(invalid(
                CheckFault::PassageUnbounded,
                self.id,
                "nonpositive or unbounded contact passage",
            ));
        }
        let swept_end = self.boundaries[self.boundaries.len() - 1];
        let maneuver_end = self.boundaries[stage.maneuver_end_boundary];
        let clearance_evidence = || {
            format!(
                "passage upper bound {end} mm; latest-rear bound {} mm from {}; swept end {swept_end} mm; maneuver end {maneuver_end} mm",
                bumpers.last_rear_mm,
                describe_sweep_pair(paths, witnesses.last_rear)
            )
        };
        if end >= swept_end {
            return Err(invalid(
                CheckFault::PassageUnbounded,
                self.id,
                &format!(
                    "nonpositive or unbounded contact passage; {}",
                    clearance_evidence()
                ),
            ));
        }
        // 接触包络上端可来自车头。出口切片只能在全程车尾上界严格早于边界时缩短。
        if end > maneuver_end && bumpers.last_rear_mm >= maneuver_end {
            return Err(invalid(
                CheckFault::PassagePastExit,
                self.id,
                &format!(
                    "yield conflict passage extends past the first published exit fragment; {}",
                    clearance_evidence()
                ),
            ));
        }
        let end = end.min(maneuver_end);
        if entry >= end {
            return Err(invalid(
                CheckFault::PassageUnbounded,
                self.id,
                "nonpositive or unbounded contact passage",
            ));
        }
        if let Some(next) = next_gate_boundary {
            let next = gate_boundary_index(self.id, stage.maneuver_end_boundary, next)?;
            let next_mm = self.boundaries[next];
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
        let index = u32::try_from(edge).map_err(|_| budget())?;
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
/// 依次裁剪两条弦的参数方形，求可能接触集合在两轴上的闭区间投影。
fn contact_domains(a: Sweep<'_>, b: Sweep<'_>) -> Option<[[f64; 2]; 2]> {
    let mut polygon = [[0.0, 0.0]; 12];
    polygon[..4].copy_from_slice(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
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
    first: FirstContact,
    first_front: FirstContact,
    last_rear: [SweepWitness; 2],
}

#[derive(Clone, Copy, Debug)]
struct FirstContact {
    pair: [SweepWitness; 2],
    front_mm: f64,
    rear_mm: f64,
}

impl FirstContact {
    fn describe_pair(&self, paths: [&str; 2]) -> String {
        describe_sweep_pair(paths, self.pair)
    }

    fn describe(&self, paths: [&str; 2]) -> String {
        let bound = if self.front_mm <= self.rear_mm {
            "front"
        } else {
            "rear"
        };
        format!(
            "witness {}; {bound} lower projection {:.3} mm (front {:.3} mm, rear {:.3} mm before outward rounding)",
            self.describe_pair(paths),
            self.front_mm.min(self.rear_mm),
            self.front_mm,
            self.rear_mm,
        )
    }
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
            FixtureEdge::new([-10.0, -10.0], [20.0, 20.0]),
        ];
        let eastbound = [
            FixtureEdge::new([22.0, 18.0], [12.0, 8.0]),
            FixtureEdge::new([12.0, 8.0], [-18.0, -22.0]),
        ];
        let a = [westbound[0].view(), westbound[1].view()];
        let b = [eastbound[0].view(), eastbound[1].view()];
        let Err(separation) = plan_conflict(path("a", &a), path("b", &b), &mut 64) else {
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
        let line = |y| [FixtureEdge::new([-15.0, y], [15.0, y])];
        let a = line(0.0);
        let b = line(10.0);
        let a = a.each_ref().map(FixtureEdge::view);
        let b = b.each_ref().map(FixtureEdge::view);
        let a = path("left", &a);
        let b = path("right", &b);
        assert!(
            classify_contact(a.geometry(), b.geometry(), &mut 64)
                .unwrap()
                .is_none()
        );
        let stopped = classify_contact(a.geometry(), b.geometry(), &mut 0).unwrap_err();
        assert_eq!(
            stopped.check_fault(),
            Some((CheckFault::PassageBudget, vec![]))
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
        let [left, right] = proof.windows_mm();
        let [left_bumpers, right_bumpers] = proof.bumper_stations_mm();
        assert!(left[0] < left_bumpers.first_front_mm);
        assert!(right[0] <= right_bumpers.first_front_mm);
        assert!(left[1] >= left_bumpers.last_rear_mm);
        assert!(right[1] >= right_bumpers.last_rear_mm);
        assert!((8_000..14_500).contains(&left[0]));
        assert!((11_000..18_000).contains(&right[0]));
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
                false,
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
        assert!(error.contains("lower projection"), "{error}");
        assert!(error.contains("rear overhang"), "{error}");

        let mut gated_budget = 64;
        let planned =
            plan_conflict(path("left", &a), path("through", &b), &mut gated_budget).unwrap();
        assert_eq!(
            proof
                .certify([&path("left", &a), &path("through", &b)], [None; 2], false)
                .unwrap(),
            planned
        );
        assert_eq!(budget, gated_budget);
    }

    #[test]
    fn tail_projection_does_not_block_a_gate_before_all_front_contact() {
        let horizontal = [
            FixtureEdge::new([-15.0, 0.0], [-7.0, 0.0]),
            FixtureEdge::new([-7.0, 0.0], [-1.5, 0.0]),
            FixtureEdge::new([-1.5, 0.0], [15.0, 0.0]),
        ];
        let vertical = [
            FixtureEdge::new([0.0, -18.0], [0.0, -7.0]),
            FixtureEdge::new([0.0, -7.0], [0.0, 15.0]),
        ];
        let a = horizontal.each_ref().map(FixtureEdge::view);
        let b = vertical.each_ref().map(FixtureEdge::view);
        let proof = prove_contact(
            path("left", &a).geometry(),
            path("through", &b).geometry(),
            &mut 64,
        )
        .unwrap();
        let [hull, _] = proof.windows_mm();
        let [bumpers, _] = proof.bumper_stations_mm();
        let gate = 13_500;
        assert!(hull[0] < gate && gate < bumpers.first_front_mm);
        assert!(hull[1] >= bumpers.last_rear_mm);

        let earlier = proof
            .certify([&path("left", &a), &path("through", &b)], [None; 2], false)
            .unwrap();
        assert_eq!(
            earlier.first.entry,
            re::PathAnchorInput::interior(1, (hull[0] - 8_000) as f64 / 1_000.0).unwrap()
        );
        let clipped = proof
            .certify(
                [
                    &PassagePath {
                        gate_boundary: 2,
                        ..path("left", &a)
                    },
                    &path("through", &b),
                ],
                [None; 2],
                false,
            )
            .unwrap();
        assert_eq!(
            clipped.first.entry,
            re::PathAnchorInput::interior(2, 0.001).unwrap()
        );
        assert_eq!(clipped.first.exit, earlier.first.exit);
        assert_eq!(clipped.second, earlier.second);
        assert_eq!(clipped.region, earlier.region);
    }

    #[test]
    fn exit_fragment_can_end_before_the_front_hull_only_after_rear_clearance() {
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
            assert!(proof.windows_mm()[0][1] > cut_station);
            assert_eq!(
                proof.bumper_stations_mm()[0].last_rear_mm < cut_station,
                clear
            );

            let result = plan_conflict(
                PassagePath {
                    maneuver_end_boundary: 2,
                    ..bounded
                },
                through,
                &mut 128,
            );
            if clear {
                let full = proof
                    .certify(
                        [&path("left", &yielding), &path("through", &priority)],
                        [None; 2],
                        false,
                    )
                    .unwrap();
                let clipped = result.unwrap();
                assert_eq!(clipped.first.entry, full.first.entry);
                assert_eq!(clipped.first.exit, re::PathAnchorInput::edge_boundary(2));
                assert_eq!(clipped.second, full.second);
                assert_eq!(clipped.region, full.region);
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
            Some((CheckFault::PassageBudget, vec![])),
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
