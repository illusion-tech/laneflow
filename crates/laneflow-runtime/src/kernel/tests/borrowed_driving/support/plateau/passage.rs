//! 同一已重放路口，从进口后轴 −22 米至出口后轴 +22 米。平行偏移仅用作几何探针。
//! 直接查两臂的完整横断面。内部边没有车道，按作者定义的等高区与两臂的并集求证。
use super::*;
use laneflow_static_network::{
    attestation_fixtures::parallel_geometry,
    vehicle::{
        AxleDimensions, BodyEnvelope, CorridorTrace, Failure, GeometryWorkLimits, RearAxleTrace,
        SteeringLimits, SweepOutcome, TrackOutcome, TrackQuery,
    },
};

#[derive(Debug, PartialEq, Clone, Copy)]
enum Gap {
    Tracks,
    Sweep,
    Support,
    Envelope,
    Join,
}

type Result<T> = std::result::Result<T, Gap>;

// 试验的几何常数只对这份来源成立。生成器已重放，在这里从 LFRE 单独检查曲率律。
fn check_source(j: &Junction, t: &Trial) {
    use RoadEditingCurveSegmentGeometry::{CircularArc, Clothoid, Line};
    assert_eq!(j.plateau.unwrap().half_extent_mm, 55_000);
    assert_eq!(j.plateau.unwrap().rise_mm.unsigned_abs(), 60);
    assert_eq!(t.paths()[0].steering.unwrap().verified_speed_mm_s, 8_000);
    assert!(t.paths()[1].steering.is_none());
    assert!(j.obstacles.is_empty() && j.grade_rate == 0.);
    assert!(
        j.pavement.min.into_iter().all(|x| x <= -91_000)
            && j.pavement.max.into_iter().all(|x| x >= 91_000)
    );
    let mut reader = t.source_curves().unwrap();
    let route = reader
        .read(RoadEditingCurveOwner::ExplicitEdge("connector-0"))
        .unwrap()
        .unwrap();
    let [before, a, b, c, after] = route.segments() else {
        panic!("来源段数改变")
    };
    assert!([a, b, c, after].into_iter().all(|s| s.smooth_entry()));
    let k = -1. / 24.;
    for (s, l, r) in [(a, 0., k), (c, k, 0.)] {
        assert_eq!(
            s.geometry(),
            Clothoid {
                length_meters: 10.,
                start_curvature_per_meter: l,
                end_curvature_per_meter: r,
                grade: 0.
            }
        );
    }
    assert_eq!(
        b.geometry(),
        CircularArc {
            length_meters: 12. * std::f64::consts::PI - 10.,
            signed_radius_meters: -24.,
            grade: 0.
        }
    );
    let Line { end: lead } = before.geometry() else {
        panic!("缺少进口直线")
    };
    let Line { end: tail } = after.geometry() else {
        panic!("缺少出口直线")
    };
    assert_eq!([lead.x(), lead.y()], [0., 0.]);
    assert!((-30. ..-29.).contains(&lead.z()));
    assert_eq!([tail.x(), tail.y(), tail.z()], [-53., 0., 0.]);
    let through = reader
        .read(RoadEditingCurveOwner::ExplicitEdge("connector-1"))
        .unwrap()
        .unwrap();
    assert_eq!(through.segments().len(), 1);
    assert!(matches!(through.segments()[0].geometry(), Line { .. }));
}

// 把前轴放在端面另一侧，直接由各轮所在带求高。两轴到端面均有严格余量。
fn inspect_join(road: &Pavement, index: usize, shift: f64) {
    let model = [BUS, SMALL][index];
    let half = model.wheelbase * 0.5;
    let x = if index == 0 { 0. } else { -22. };
    for entry in [true, false] {
        let (p, h) = if entry {
            ([x + shift, -55. - half], [0., 1.])
        } else if index == 0 {
            ([-55. + half, shift], [-1., 0.])
        } else {
            ([x + shift, 55. - half], [0., 1.])
        };
        let pose = pose_on(model, p, h, 0., |u, v| road.height(u, v));
        let [a, b, c, d] = pose.wheels;
        assert_eq!([a[1], c[1]], [b[1], d[1]]);
        assert_eq!(a[1] == 0., !entry);
        assert_eq!(c[1] == 0., entry);
        assert_ne!(pose.forward[1], 0.);
        for [u, y, v] in pose.wheels {
            assert!((road.height(u, v) - y).abs() < 1e-12);
        }
    }
}

#[derive(Clone, Copy)]
struct Arm {
    lane: laneflow_static_contract::AuthoringLaneOrdinal,
    corridor: laneflow_static_contract::RoadCorridorOrdinal,
    frame: laneflow_static_contract::CanonicalFrameOrdinal,
    half: f64,
}

impl Arm {
    // 与弦表一起绑定稳定身份。查询持有本修订的稠密序号，避免在每个探针内做额外的二分。
    fn read(root: &SharedNetworkRevision, path: &turn::PathProof, entry: bool) -> Self {
        let edges = path.route_edges();
        let id = if entry {
            edges[0]
        } else {
            *edges.last().unwrap()
        };
        let r = root.traffic().relations();
        let map = root.station_mapping();
        let edge = root.identity().ordinal(id).unwrap();
        let lane = r.lane_edge_authoring_lane(edge).unwrap();
        let corridor = r
            .section_corridor(r.authoring_section(lane).unwrap())
            .unwrap();
        let row = map.lane_footprint(lane).unwrap();
        assert!(row.supports_wheel && row.ends_mm == [[1750, -1750]; 2] && row.error_mm <= 1);
        assert_eq!(map.corridor_domain(corridor).unwrap().length_mm(), 36_000);
        let frame = map.surface_spans(corridor)[0].frame;
        Self {
            lane,
            corridor,
            frame,
            half: f64::from(1750 - row.error_mm) / 1_000.,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Cost {
    tracks: u32,
    sweep: u32,
}

struct Budget {
    left: GeometryWorkLimits,
    used: Cost,
}

impl Budget {
    fn charge(&mut self, tracks: u32, sweep: u32) -> Result<()> {
        self.left.tracks = self.left.tracks.checked_sub(tracks).ok_or(Gap::Tracks)?;
        self.left.sweep = self.left.sweep.checked_sub(sweep).ok_or(Gap::Sweep)?;
        self.used.tracks += tracks;
        self.used.sweep += sweep;
        Ok(())
    }
}

// 每个闭区间覆盖该弦和对应原线，另含折点处转向经过的中间方向。
#[derive(Clone, Copy)]
struct Cell {
    range: [f64; 2],
    ends: [[f64; 2]; 2],
    direction: [f64; 2],
    error: f64,
    curved: bool,
}

impl Cell {
    // 直线带取俯仰后全部可能的轴间水平距离。等高弯道上的编制体也在此矩形内。
    fn sweep(&self, along: [f64; 2], across: [f64; 2]) -> [[f64; 2]; 2] {
        let [x, z] = self.direction;
        std::array::from_fn(|i| {
            let [a, b] = self.ends.map(|p| p[i]);
            let [u, v] = along.map(|d| d * self.direction[i]);
            let [l, r] = across.map(|d| d * [z, -x][i]);
            [
                a.min(b) + u.min(v) + l.min(r) - self.error,
                a.max(b) + u.max(v) + l.max(r) + self.error,
            ]
        })
    }

    // §6.2 的正根改用整数毫米反查。弯道来源的曲率上界取 1/23999 mm。
    // 最近法截面在后轴前后 12 米内。把这个范围、横距和弦误差同时包在等高区。
    fn inside_turn(&self, a: i64, b: i64, d: i64) -> bool {
        if !self.curved {
            return true;
        }
        let radius = 23_999;
        a * a + b * b < 10_000_i64.pow(2)
            && 2 * radius * (d - b) >= a * a + b * b - d * d
            && self
                .ends
                .into_iter()
                .flatten()
                .all(|x| x.abs() + self.error + 12. + d as f64 / 1_000. < 55.)
    }
}

struct Passage<'a> {
    root: &'a SharedNetworkRevision,
    path: &'a turn::PathProof,
    arms: [Arm; 2],
    index: usize,
    model: Body,
    // 宽、前伸、后悬均取该走法的编制上限，不只用样车矩形。
    extent: [i64; 3],
    cells: Vec<Cell>,
}

impl<'a> Passage<'a> {
    // 路面预处理只做一次，与生成器重放、建立静态索引一样在查询之外。
    fn read(j: &Junction, t: &'a Trial, root: &'a SharedNetworkRevision, index: usize) -> Self {
        let path = &t.paths()[index];
        let model = [BUS, SMALL][index];
        let v = j.paths[index].vehicle;
        assert_eq!(v.width_mm % 2, 0);
        let extent = [v.front_mm, v.rear_mm, v.width_mm / 2].map(i64::from);
        assert!(extent[0] < 22_000 && path.exit_mm + 22_000 - extent[1] >= path.clear_mm);
        let [f, r, b] = extent.map(|mm| mm as f64 / 1_000.);
        assert!(f >= model.front && r >= model.rear && b >= model.width / 2.);
        // 最大探针 0.8 米。一并扩张位置和转向误差的力臂。
        let track = Track::read(
            root,
            path,
            Body {
                front: f,
                rear: r,
                width: 2. * (b + 0.8),
                ..model
            },
        );
        let mut next = path.correspondence.iter().peekable();
        let mut cells = Vec::new();
        for c in track.chords() {
            let lo = c.from.max(-22_000.);
            let hi = c.to.min(path.exit_mm as f64 + 22_000.);
            if lo >= hi {
                continue;
            }
            let curved = next
                .peek()
                .is_some_and(|a| a.progress_mm[0] < c.from.midpoint(c.to));
            let mut drift = 0.;
            if curved {
                let proof = next.next().unwrap();
                for (x, y) in [c.from, c.to].into_iter().zip(proof.progress_mm) {
                    assert!((x - y).abs() < 1e-6);
                }
                assert!(c.error >= proof.bounds.position_error);
            } else {
                let expected = if index == 0 && c.from.midpoint(c.to) > path.unwind_mm as f64 {
                    [-1., 0.]
                } else {
                    [0., 1.]
                };
                // LFCA 的直线弦也可能有横向分量。保留弦向，把与外接带的方向差传到最远车角。
                drift = ((c.direction[0] - expected[0]).abs()
                    + (c.direction[1] - expected[1]).abs())
                    * (f.max(r) + b + 0.8);
                assert!(drift < 1e-6);
            }
            // 编制直段的位置余量 0.3 毫米，再加 1 微米覆盖局部坐标运算。
            cells.push(Cell {
                range: [lo, hi],
                ends: [
                    if lo == c.from { c.start } else { c.point(lo) },
                    if hi == c.to { c.end } else { c.point(hi) },
                ],
                direction: c.direction,
                error: c.error + drift + 0.000_301,
                curved,
            });
        }
        assert!(next.next().is_none());
        assert_eq!(cells.iter().any(|c| c.curved), index == 0);
        Self {
            root,
            path,
            arms: [true, false].map(|entry| Arm::read(root, path, entry)),
            index,
            model,
            extent,
            cells,
        }
    }

    fn arm(&self, entry: bool, shift: f64, budget: &mut Budget) -> Result<()> {
        let root = self.root;
        budget.charge(1, 1)?;
        let Arm {
            lane,
            corridor,
            frame,
            ..
        } = self.arms[usize::from(!entry)];
        let q = TrackQuery {
            revision: root.network_revision(),
            corridor,
            frame,
            station_window_mm: [0, 36_000],
            traversable_lanes: &[lane],
            axles: AxleDimensions {
                wheelbase_m: self.model.wheelbase,
                half_track_m: self.model.track / 2.,
                reference_height_m: 0.35,
            },
            trace: RearAxleTrace::Corridor(CorridorTrace {
                stations_mm: if entry {
                    [13_000, 24_000]
                } else {
                    [2_000, 23_000]
                },
                from_m: [shift; 2],
                to_m: [shift; 2],
            }),
        };
        let [front, rear, half_width] = self.extent.map(|v| v as f64 / 1_000.);
        let shape = BodyEnvelope {
            front_from_rear_m: front,
            rear_overhang_m: rear,
            half_width_m: half_width,
            heights_m: [-0.35, 3.],
        };
        let limits = SteeringLimits {
            speed_m_s: 5.,
            max_angle_rad: 0.6,
            max_rate_rad_s: 0.7,
        };
        let result = parallel_geometry(root, &q, limits, shape, budget.left);
        budget.charge(result.tracks.work, result.sweep.work)?;
        if matches!(
            result.tracks.outcome,
            TrackOutcome::Unproven {
                reason: Failure::WorkLimit,
                ..
            }
        ) {
            return Err(Gap::Tracks);
        }
        if matches!(
            result.sweep.outcome,
            SweepOutcome::Unproven {
                reason: Failure::WorkLimit,
                ..
            }
        ) {
            return Err(Gap::Sweep);
        }
        if !matches!(result.tracks.outcome, TrackOutcome::Covered(_)) {
            return Err(Gap::Support);
        }
        if !result.feasible() {
            return Err(Gap::Envelope);
        }
        Ok(())
    }

    // 端面以外只能落入本走法的那一条外接带。普通直行同一根弦可同时跨过两端。
    fn supports(&self, [[x0, x1], [z0, z1]]: [[f64; 2]; 2], width: [f64; 2]) -> bool {
        let [entry, exit] = width;
        let x = if self.index == 0 { 0. } else { -22. };
        if z0 < -91. || (z0 < -55. && (x0 < x - entry || x1 > x + entry)) {
            return false;
        }
        if self.index == 0 {
            x0 >= -91. && x1 <= 55. && z1 <= 55. && (x0 >= -55. || (z0 >= -exit && z1 <= exit))
        } else {
            x0 >= -55.
                && x1 <= 55.
                && z1 <= 91.
                && (z1 <= 55. || (x0 >= x - exit && x1 <= x + exit))
        }
    }

    fn check(&self, offset_mm: i32, limits: GeometryWorkLimits) -> Result<Cost> {
        assert!(offset_mm.unsigned_abs() <= 800);
        let mut budget = Budget {
            left: GeometryWorkLimits {
                tracks: limits.tracks.min(GeometryWorkLimits::STANDARD.tracks),
                sweep: limits.sweep.min(GeometryWorkLimits::STANDARD.sweep),
            },
            used: Cost::default(),
        };
        let shift = f64::from(offset_mm) / 1_000.;
        budget.charge(2, 2)?;
        let width = self.arms.map(|arm| arm.half);
        self.arm(true, shift, &mut budget)?;
        let [f, r, b] = self.extent;
        budget.charge(1, 0)?;
        // 等距曲线单侧曲率、变化率分别为 κ/(1−eκ)、κ′/(1−eκ)³。
        // 同一等高区内按最大轴距 F、最大半轮距 b 代入，覆盖小于这两个上限的组合。
        // 外接纵坡及两轴跨面时走法为直线，俯仰不要求转向。
        if self.index == 0 {
            let factor = 1. - shift.abs() / 23.999;
            let k = 1. / (23.999 * factor);
            let rate = 1. / (239.99 * factor * factor * factor);
            let forward = 1. - b as f64 / 1_000. * k;
            let base = f as f64 / 1_000.;
            assert!(factor > 0. && forward > 0.);
            assert!(base * k < 0.6 * forward);
            assert!(base * rate * 8. < 0.7 * forward * forward);
        }
        let body = [-r, f].map(|d| d as f64 / 1_000.);
        let sides = [-b, b].map(|d| shift + d as f64 / 1_000.);
        let [wheelbase, half] = [self.model.wheelbase, self.model.track / 2.].map(|x| {
            let mm = (x * 1_000.).round() as i64;
            assert_eq!(mm as f64 / 1_000., x);
            mm
        });
        let mut end = -22_000.;
        let mut previous = None;
        let mut outside = false;
        for c in &self.cells {
            budget.charge(1, 1)?;
            if end != c.range[0] || c.range[1] <= end || previous.is_some_and(|p| p != c.ends[0]) {
                return Err(Gap::Join);
            }
            end = c.range[1];
            previous = Some(c.ends[1]);
            // 同一对外接带及等高区。两轴分处端面两侧时仍是前向唯一根，
            // 这里用整个 [0,轴距]，不靠逐点求出的前轴代替连续范围。
            for a in [wheelbase, 0] {
                for y in [i64::from(offset_mm) + half, i64::from(offset_mm) - half] {
                    budget.charge(1, 0)?;
                    let bb = c.sweep([0., a as f64 / 1_000.], [y as f64 / 1_000.; 2]);
                    if !self.supports(bb, width) || !c.inside_turn(a, y.abs(), 2_600) {
                        return Err(Gap::Support);
                    }
                }
            }
            budget.charge(0, 1)?;
            outside |= !self.supports(c.sweep(body, sides), width)
                || !c.inside_turn(f.max(r), b + i64::from(offset_mm).abs(), 4_000);
        }
        if end != self.path.exit_mm as f64 + 22_000. {
            return Err(Gap::Join);
        }
        self.arm(false, shift, &mut budget)?;
        if outside {
            return Err(Gap::Envelope);
        }
        Ok(budget.used)
    }
}

#[test]
fn parallel_passage_on_replayed_junction() {
    for rise in [60, -60] {
        let j = junction_on_grade(rise);
        let t = compile(&j);
        let w = TrafficWorld::install(input(&t, fleet(), 1)).unwrap();
        let root = w.revision();
        check_source(&j, &t);
        let road = Pavement::read(&t, f64::from(rise) / 1_000.);
        for index in [0, 1] {
            let mut route = Passage::read(&j, &t, &root, index);
            for shift in [-400, 0, 400] {
                inspect_join(&road, index, f64::from(shift) / 1_000.);
                let check = |budget| route.check(shift, budget);
                let cost = check(GeometryWorkLimits::STANDARD).unwrap();
                let Cost { tracks, sweep } = cost;
                assert_eq!(check(GeometryWorkLimits { tracks, sweep }), Ok(cost));
                assert_eq!(
                    check(GeometryWorkLimits {
                        tracks: tracks - 1,
                        sweep
                    }),
                    Err(Gap::Tracks)
                );
                assert_eq!(
                    check(GeometryWorkLimits {
                        tracks,
                        sweep: sweep - 1
                    }),
                    Err(Gap::Sweep)
                );
                eprintln!(
                    "passage rise={rise} path={index} shift={shift} cells={} exit={} tracks={tracks} sweep={sweep}",
                    route.cells.len(),
                    route.path.exit_mm
                );
            }
            if index == 0 {
                for shift in [-500_i32, 500] {
                    inspect_join(&road, index, f64::from(shift) / 1_000.);
                    // 在进口直段，车轮最外 1.5 米，水平车角已到 1.775 米。
                    let outer = i64::from(shift.abs());
                    assert!(outer + ((route.model.track * 500.).round() as i64) < 1_749);
                    assert!(outer + route.extent[2] > 1_751);
                    assert_eq!(
                        route.check(shift, GeometryWorkLimits::STANDARD),
                        Err(Gap::Envelope)
                    );
                }
                for shift in [-800, 800] {
                    assert_eq!(
                        route.check(shift, GeometryWorkLimits::STANDARD),
                        Err(Gap::Support)
                    );
                }
            }
            let join = route.cells.iter().position(|c| c.range[0] >= 0.).unwrap();
            route.cells[join].ends[0][0] += 0.001;
            assert_eq!(route.check(0, GeometryWorkLimits::STANDARD), Err(Gap::Join));
            route.cells[join].ends[0] = route.cells[join - 1].ends[1];
            route.cells[join].range[0] += 1.;
            assert_eq!(route.check(0, GeometryWorkLimits::STANDARD), Err(Gap::Join));
        }
    }
}

// 取 LFCA 圆弧中段的一根实际弦。障碍中心在车头后 0.1 米、外侧面内 0.075 米。
// 先核对四轮完整扫过均与障碍分离，再把同一矩形交回编制器。
#[test]
fn corner_contact_missed_by_all_four_wheels() {
    let mut j = junction_on_grade(60);
    let t = compile(&j);
    check_source(&j, &t);
    let root = rebuild(&t).0;
    let p = Passage::read(&j, &t, &root, 0);
    p.check(0, GeometryWorkLimits::STANDARD).unwrap();
    let s = p.path.start_mm.midpoint(p.path.unwind_mm) as f64;
    let hit = p
        .cells
        .iter()
        .find(|c| c.range[0] <= s && s < c.range[1])
        .unwrap();
    assert!(hit.curved);
    let [u, v] = hit.direction;
    let [x, z] = std::array::from_fn(|i| hit.ends[0][i].midpoint(hit.ends[1][i]));
    let center =
        [x + 9.4 * u + 1.2 * v, z + 9.4 * v - 1.2 * u].map(|w| (w * 1_000.).round() as i32);
    let [dx, dz] = [
        f64::from(center[0]) / 1_000. - x,
        f64::from(center[1]) / 1_000. - z,
    ];
    assert!((9.39..9.41).contains(&(dx * u + dz * v)));
    assert!((1.19..1.21).contains(&(dx * v - dz * u)));
    let barrier = Rectangle {
        min: center.map(|n| n - 20),
        max: center.map(|n| n + 20),
    };
    let disjoint = |rect: [[f64; 2]; 2]| {
        (0..2).any(|i| {
            rect[i][0] > f64::from(barrier.max[i]) / 1_000.
                || rect[i][1] < f64::from(barrier.min[i]) / 1_000.
        })
    };
    assert!(!disjoint(hit.sweep([-0.4, 9.5], [-1.275, 1.275])));
    for c in &p.cells {
        for a in [BUS.wheelbase, 0.] {
            for b in [-BUS.track / 2., BUS.track / 2.] {
                // 只有外接直段可能俯仰。弯道四轮均在已证明的等高区内。
                let longitudinal = if c.curved { [a; 2] } else { [0., a] };
                assert!(
                    disjoint(c.sweep(longitudinal, [b; 2])),
                    "wheel intersects at {:?}",
                    c.range
                );
            }
        }
    }
    let limits = CompileProfile::single_network_1m_stable_entities();
    j.obstacles.push(barrier);
    let Err(turn::Failure::Intrusion(0, range, _)) =
        turn::verify(std::slice::from_ref(&j), &limits, u64::MAX)
    else {
        panic!("缺少借道前角的扫掠拒绝")
    };
    assert!(range[0] >= p.path.start_mm && range[1] <= p.path.unwind_mm);
    assert!(turn::replay(&j, t.objects(), &limits, u64::MAX).is_err());
    eprintln!("corner center_mm={center:?} rejection_range_mm={range:?}");
}
