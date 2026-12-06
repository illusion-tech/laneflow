//! 将已编译平面机动上的连续车身接触范围转换为冲突通道站位。

use std::collections::HashSet;

use crate::{Error, Result};
use laneflow_compiler::road_editing as re;
use laneflow_static_contract::RoadVehicleGeometry;
use laneflow_static_network::{CanonicalPoint, SegmentGeometry};

use super::junction_yield::{ConflictSide, YieldConflict};

type Point = [f64; 2];

pub(super) struct PassageEdge<'a> {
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
    pub vehicles: &'geometry [PassageVehicle],
}

/// 在规范折线的逐弦恒定姿态下，用所有适用车型计算候让和优先机动的可能接触。
/// 通道入口用车头站位下界，清空用车尾站位上界，均向外取整到毫米。
/// 两条路径均须在候让边界之后才可能接触。源码路权由调用方核验。
pub(super) fn plan_conflict<'a>(
    yielding: PassagePath<'a, '_>,
    priority: PassagePath<'a, '_>,
    remaining: &mut usize,
) -> Result<YieldConflict<'a>> {
    let paths = [
        Prepared::new(yielding, remaining)?,
        Prepared::new(priority, remaining)?,
    ];
    let mut windows = [[f64::INFINITY, f64::NEG_INFINITY]; 2];
    let mut zone: Option<Bounds> = None;
    let vehicle_pairs = paths[0]
        .bodies
        .len()
        .checked_mul(paths[1].bodies.len())
        .ok_or_else(budget)?;
    for a in &paths[0].chords {
        for b in &paths[1].chords {
            spend(remaining, 1)?;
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
                    for (i, sweep) in [left, right].into_iter().enumerate() {
                        let [first, last] = domains[i];
                        let start = sweep.chord.station(first) + sweep.body.front_mm
                            - sweep.chord.station_pad_mm;
                        let end = sweep.chord.station(last) - sweep.body.rear_mm
                            + sweep.chord.station_pad_mm;
                        // 当短小或擦边的接触投影小于车长时，也保留正长的通道。
                        windows[i][0] = windows[i][0].min(start.min(end));
                        windows[i][1] = windows[i][1].max(start.max(end));
                    }
                    let overlap = left
                        .bounds(domains[0])
                        .intersection(right.bounds(domains[1]))
                        .ok_or_else(|| {
                            invalid(paths[0].id, "contact region did not bound the projection")
                        })?;
                    zone = Some(zone.map_or(overlap, |bounds| bounds.union(overlap)));
                }
            }
        }
    }
    let zone =
        zone.ok_or_else(|| invalid(paths[0].id, "no contact for the source yield relation"))?;
    let [yielding, priority] = paths;
    Ok(YieldConflict {
        yielding: yielding.side(windows[0])?,
        priority: priority.side(windows[1])?,
        region: zone.ring()?,
    })
}

fn invalid(id: &str, reason: &str) -> Error {
    Error::Validation {
        stage: "junction conflict passage",
        message: format!("maneuver {id:?}: {reason}"),
    }
}

fn budget() -> Error {
    Error::Validation {
        stage: "junction conflict passage",
        message: "swept contact work limit reached".to_owned(),
    }
}

fn spend(remaining: &mut usize, work: usize) -> Result<()> {
    *remaining = remaining.checked_sub(work).ok_or_else(budget)?;
    Ok(())
}

struct Prepared<'a> {
    id: &'a str,
    boundaries: Vec<u64>,
    gate_mm: u64,
    chords: Vec<SweptChord>,
    bodies: Vec<Body>,
}

impl<'a> Prepared<'a> {
    fn new(path: PassagePath<'a, '_>, remaining: &mut usize) -> Result<Self> {
        let gate = path.gate_boundary as usize;
        if gate == 0 || gate >= path.edges.len() || path.vehicles.is_empty() {
            return Err(invalid(
                path.id,
                "missing gate, path geometry or vehicle evidence",
            ));
        }
        spend(remaining, path.edges.len())?;
        spend(remaining, path.vehicles.len())?;
        let mut rectangles = HashSet::with_capacity(path.vehicles.len());
        let mut bodies = Vec::new();
        for vehicle in path.vehicles {
            let body = Body::new(path.id, vehicle)?;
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
        for edge in path.edges {
            spend(remaining, edge.points.len())?;
            let (Some(first), Some(last), Some(finish)) = (
                edge.points.first(),
                edge.points.last(),
                edge.segments.last(),
            ) else {
                return Err(invalid(path.id, "missing canonical chords"));
            };
            if previous_end.is_some_and(|p| p != *first)
                || edge.points.len() != edge.segments.len() + 1
                || edge.length_mm == 0
                || !finish.cumulative_end_meters.is_finite()
                || finish.cumulative_end_meters <= 0.0
            {
                return Err(invalid(
                    path.id,
                    "disconnected or invalid canonical geometry",
                ));
            }
            let arc_m = f64::from(finish.cumulative_end_meters);
            let scale_mm = f64::from(edge.length_mm) / arc_m;
            let mut previous_m = 0.0;
            for (pair, segment) in edge.points.windows(2).zip(edge.segments) {
                if pair
                    .iter()
                    .any(|p| p.y != 0.0 || !p.x.is_finite() || !p.z.is_finite())
                    || segment.tangent[1] != 0.0
                    || !segment.length_meters.is_finite()
                    || segment.length_meters <= 0.0
                    || !segment.cumulative_end_meters.is_finite()
                    || f64::from(segment.cumulative_end_meters) <= previous_m
                {
                    return Err(invalid(path.id, "uncertified planar pose geometry"));
                }
                let start = [f64::from(pair[0].x), f64::from(pair[0].z)];
                let end = [f64::from(pair[1].x), f64::from(pair[1].z)];
                let delta = sub(end, start);
                let tangent = [f64::from(segment.tangent[0]), f64::from(segment.tangent[2])];
                let norm = tangent[0].hypot(tangent[1]);
                if !(0.99..=1.01).contains(&norm) || dot(delta, tangent) <= 0.0 {
                    return Err(invalid(path.id, "invalid canonical chord tangent"));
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
            id: path.id,
            gate_mm: boundaries[gate],
            boundaries,
            chords,
            bodies,
        })
    }

    fn side(&self, window: [f64; 2]) -> Result<ConflictSide<'a>> {
        let start = (window[0] - 1.0).floor() as u64;
        let end = (window[1] + 1.0).ceil() as u64;
        if start <= self.gate_mm {
            return Err(invalid(
                self.id,
                &format!(
                    "first possible contact at {start} mm reaches the admission gate at {} mm",
                    self.gate_mm,
                ),
            ));
        }
        if start >= end || end >= self.boundaries[self.boundaries.len() - 1] {
            return Err(invalid(self.id, "nonpositive or unbounded contact passage"));
        }
        Ok(ConflictSide {
            path: self.id,
            entry: self.anchor(start)?,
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
    front_mm: f64,
    rear_mm: f64,
    half_length: f64,
    half_width: f64,
    offset: f64,
}

impl Body {
    fn new(id: &str, vehicle: &PassageVehicle) -> Result<Self> {
        vehicle
            .geometry
            .validate(vehicle.length_mm)
            .map_err(|field| {
                invalid(
                    id,
                    &format!("invalid canonical vehicle evidence: {field:?}"),
                )
            })?;
        let rear_mm = f64::from(vehicle.geometry.rear_overhang_mm);
        let front_mm = f64::from(vehicle.length_mm) - rear_mm;
        Ok(Self {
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

#[derive(Clone, Copy)]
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
            let length = dx.hypot(dz);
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
            vehicles: std::slice::from_ref(&CAR),
        }
    }

    fn crossing_at_gate(gate_x: f32, work: &mut usize) -> Result<YieldConflict<'static>> {
        crossing_with_vehicles(gate_x, std::slice::from_ref(&CAR), work)
    }

    fn crossing_with_vehicles(
        gate_x: f32,
        vehicles: &[PassageVehicle],
        work: &mut usize,
    ) -> Result<YieldConflict<'static>> {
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
        for side in [conflict.yielding, conflict.priority] {
            let progress = |anchor| match anchor {
                re::PathAnchorInput::Interior {
                    path_edge_index: 1,
                    progress_meters,
                } => progress_meters,
                other => panic!("expected an anchor after gate, got {other:?}"),
            };
            assert!(matches!(side.path, "left" | "through"));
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
        assert!(separation.to_string().contains("no contact"));
    }

    #[test]
    fn gate_inside_contact_and_exhausted_work_fail_closed() {
        let Err(unsafe_gate) = crossing_at_gate(-0.5, &mut 64) else {
            panic!("the vehicle at the gate can already contact priority traffic");
        };
        assert!(
            unsafe_gate
                .to_string()
                .contains("reaches the admission gate")
        );
    }

    #[test]
    fn broad_phase_and_surviving_body_pair_use_separate_budget_units() {
        // 两侧准备各 9 次，四对弦均需先验排除，最后一对弦进入车身核查。
        let mut exact = 23;
        crossing_at_gate(-7.0, &mut exact).expect("all charged comparisons fit");
        assert_eq!(exact, 0);
        let error = crossing_at_gate(-7.0, &mut 22).unwrap_err();
        assert!(error.to_string().contains("work limit"));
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
        assert!(
            error
                .to_string()
                .contains("invalid canonical vehicle evidence")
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
