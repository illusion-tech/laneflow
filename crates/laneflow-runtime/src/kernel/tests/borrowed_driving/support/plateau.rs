//! 同一份 LFRE 的四条纵坡和等高路口。独立读取控制点，不使用生成器的求高函数。
use super::*;
use laneflow_compiler::road_editing::{
    RoadEditingCurveOwner, RoadEditingCurveReader, RoadEditingCurveSegmentGeometry,
    RoadEditingModuleInput,
};
use sweep::{Track, separated};

#[path = "plateau/roads.rs"]
mod roads;

#[path = "plateau/passage.rs"]
mod passage;

fn junction_on_grade(rise_mm: i32) -> Junction {
    let mut j = bus_junction();
    j.plateau = Some(turn::Plateau {
        half_extent_mm: 55_000,
        rise_mm,
    });
    j
}

struct Pavement([[f64; 4]; 4]);

impl Pavement {
    fn read(t: &Trial, rise: f64) -> Self {
        let input =
            RoadEditingModuleInput::try_new(turn::DOCUMENT, t.objects().main, None).unwrap();
        let profile = CompileProfile::single_network_1m_stable_entities();
        assert!(RoadEditingCurveReader::try_new(input, &profile).is_err());
        let mut reader = t.source_curves().unwrap();
        Self(std::array::from_fn(|i| {
            let key = format!("road-{i}-0");
            let curve = reader
                .read(RoadEditingCurveOwner::Alignment(&key))
                .unwrap()
                .unwrap();
            let [segment] = curve.segments() else {
                unreachable!()
            };
            let RoadEditingCurveSegmentGeometry::CubicBezier {
                control_1,
                control_2,
                end,
            } = segment.geometry()
            else {
                unreachable!()
            };
            let mut points = [curve.start(), control_1, control_2, end];
            let incoming = i == 0 || i == 2;
            if incoming {
                points.reverse();
            }
            for (k, p) in points.iter().enumerate() {
                let d = 55. + k as f64 * 12.;
                assert_eq!(
                    [p.x(), p.z()],
                    [[0., -d], [-d, 0.], [-22., -d], [-22., d]][i]
                );
            }
            let y = points.map(|p| p.y());
            assert_eq!(y, [0., 0., 0., if incoming { -rise } else { rise }]);
            y
        }))
    }

    fn height(&self, x: f64, z: f64) -> f64 {
        if x.abs().max(z.abs()) <= 55. {
            return 0.;
        }
        let (i, d, offset) = if x < -55. {
            (1, -x, z)
        } else if z > 55. {
            (3, z, x + 22.)
        } else {
            assert!(z < -55.);
            if x < -11. {
                (2, -z, x + 22.)
            } else {
                (0, -z, x)
            }
        };
        assert!(offset.abs() < 1.75 && (55. ..=91.).contains(&d), "{x} {z}");
        let t = (d - 55.) / 36.;
        // 德卡斯特里奥算法，使用实际控制点，在每个车轮位置单独求值。
        let mut y = self.0[i];
        for n in (1..=3).rev() {
            for k in 0..n {
                y[k] += t * (y[k + 1] - y[k]);
            }
        }
        y[0]
    }
}

#[test]
fn level_crossing_rejects_mixed_sources_and_uncovered_approaches() {
    let profile = CompileProfile::single_network_1m_stable_entities();
    let j = junction_on_grade(60);
    let t = compile(&j);
    let other = compile(&junction_on_grade(-60));
    let mut mixed = t.objects();
    assert_ne!(mixed.main, other.objects().main);
    assert_ne!(mixed.artifacts[0], other.objects().artifacts[0]);
    mixed.main = other.objects().main;
    assert!(matches!(
        turn::replay(&j, mixed, &profile, u64::MAX),
        Err(turn::Failure::Stale)
    ));
    assert!(matches!(
        turn::replay(&j, t.objects(), &profile, t.counts().work - 1),
        Err(turn::Failure::Budget(..))
    ));
    for change in [
        (|j: &mut Junction| j.grade_rate = 0.0001) as fn(&mut Junction),
        |j| j.plateau.as_mut().unwrap().rise_mm = 61,
        |j| j.roads[2].boundary_mm[1] += 1_000,
        |j| j.roads[2].boundary_mm[0] = -3_000,
    ] {
        let mut invalid = j.clone();
        change(&mut invalid);
        assert!(matches!(
            turn::verify(&[invalid], &profile, u64::MAX),
            Err(turn::Failure::Geometry(_))
        ));
    }
}

// 二分的是「从该车尾站位直到终点，是否还可能触碰对方完整行程」。
// 每次检查整个后缀，途中脱离后再接触也不会漏掉。只在求完后与编制结果比较。
fn first_separated_tail(t: &Trial, tracks: &[Track; 2]) -> [i64; 2] {
    let bodies = [BUS, SMALL];
    let lengths = [9_900, 4_500];
    let end = [0, 1].map(|i| *t.paths()[i].stations_mm.last().unwrap());
    let suffix = |i: usize, tail: i64| {
        tracks[i].sweep(bodies[i], (tail + lengths[i]) * 1_000, end[i] * 1_000)
    };
    [0, 1].map(|i| {
        let other = suffix(1 - i, t.paths()[1 - i].stations_mm[0]);
        let clear = |tail| separated(&suffix(i, tail), &other);
        let (mut a, mut b) = (0, end[i] - lengths[i]);
        assert!(!clear(a) && clear(b));
        while b - a > 1 {
            let mid = (a + b) / 2;
            if clear(mid) {
                b = mid;
            } else {
                a = mid;
            }
        }
        // a 仍可能接触，b 是首个能排除整个后缀的整毫米位置。
        b
    })
}

fn steering(j: &Junction, t: &Trial, road: &Pavement) -> f64 {
    let path = &t.paths()[0];
    let limits = path.steering.unwrap();
    let mut max_angle = 0_f64;
    for piece in seams::rebuild_curve(j, path) {
        for at in piece.stations {
            let p = pose_on(BUS, [at.x, at.z], at.tangent(), at.k, |x, z| {
                road.height(x, z)
            });
            for [x, y, z] in p.wheels {
                assert!(x.abs().max(z.abs()) < 55. && y == 0.);
            }
            // 等高区内后轴空间里程等于水平里程，曲率变化率取来源的单侧值。
            assert!((p.curvature + at.k).abs() < 1e-12);
            assert!(p.curvature.abs() * limits.minimum_rear_radius_m <= 1.);
            assert!(at.dk.abs() <= limits.maximum_curvature_rate_per_m2);
            for side in [-BUS.track / 2., BUS.track / 2.] {
                let x = 1. - side * p.curvature;
                let y = BUS.wheelbase * p.curvature;
                let rate = BUS.wheelbase * at.dk.abs() * f64::from(limits.verified_speed_mm_s)
                    / 1_000.
                    / (x * x + y * y);
                assert!(x > 0. && rate <= 0.7);
                max_angle = max_angle.max(libm::atan2(y, x).abs());
            }
        }
    }
    assert!((0.25..=0.6).contains(&max_angle));
    max_angle
}

// 对照三次曲线与 LFCA 弦高。差值极值只会在端点或弦斜率等于来源导数的位置。
fn check_approaches(t: &Trial, root: &SharedNetworkRevision, road: &Pavement) -> f64 {
    let mut deviation = 0_f64;
    // 四条外接带的绝对高差已由控制点逐一核对。
    let derivative = 3. * road.0[0][3].abs() / (36. * 36. * 36.);
    for path in t.paths() {
        let ids = path.route_edges();
        for n in [0, ids.len() - 1] {
            let lane = root
                .spatial()
                .unwrap()
                .lane_pose()
                .unwrap()
                .lane_geometry(root.identity().ordinal(ids[n]).unwrap())
                .unwrap();
            let points = lane.points();
            assert!(points.len() > 2);
            let mut previous = 0.;
            for (chord, segment) in points.windows(2).zip(lane.segments()) {
                let [a, b] = [chord[0], chord[1]].map(|p| [p.x, p.y, p.z].map(f64::from));
                let [u, v] = [a, b].map(|[x, y, z]| {
                    assert!((y - road.height(x, z)).abs() < 25e-9);
                    x.abs().max(z.abs()) - 55.
                });
                let slope = (b[1] - a[1]) / (v - u);
                let peak = libm::sqrt(slope.abs() / derivative);
                let fraction = ((peak - u) / (v - u)).clamp(0., 1.);
                for f in [0., fraction, 1.] {
                    let [x, y, z] = std::array::from_fn(|i| a[i] + f * (b[i] - a[i]));
                    deviation = deviation.max((road.height(x, z) - y).abs());
                }
                // 同一水平站位对应两套几何。独立核对来源最大微分行程与规范进度之比。
                let end = f64::from(segment.cumulative_end_meters);
                let progress = (end - previous) / f64::from(lane.arc_length_meters())
                    * (path.stations_mm[n + 1] - path.stations_mm[n]) as f64
                    / 1_000.;
                let furthest = u.max(v);
                let max_slope = derivative * furthest * furthest;
                let distance = (u - v).abs() * libm::hypot(1., max_slope.max(slope.abs()));
                assert!(distance / progress <= f64::from(path.ratio_ppm[n]) / 1e6);
                previous = end;
            }
        }
    }
    deviation
}

#[test]
fn level_crossing_replays_four_wheels_and_retains_the_gate_until_tail_clearance() {
    for rise in [60, -60] {
        let j = junction_on_grade(rise);
        let t = compile(&j);
        let road = Pavement::read(&t, f64::from(rise) / 1_000.);
        let mut w = TrafficWorld::install(input(&t, fleet(), 1)).unwrap();
        let root = w.revision();
        roads::check(&t, &root, &road);
        let height_error_mm = check_approaches(&t, &root, &road) * 1_000.;
        assert!((8.4..8.5).contains(&height_error_mm));
        let angle = steering(&j, &t, &road);
        let tracks = [0, 1].map(|i| Track::read(&root, &t.paths()[i], [BUS, SMALL][i]));
        let [zone] = t.zones() else { unreachable!() };
        let clear = first_separated_tail(&t, &tracks);
        eprintln!(
            "rise={rise} height_error_mm={height_error_mm} angle={angle} separated={clear:?} protected={zone:?}"
        );
        for (i, &mm) in clear.iter().enumerate() {
            assert!(mm <= zone.last[i] && zone.last[i] < zone.end[i]);
        }
        drive(&mut w, &t, &tracks, &road);
    }
}

// 只在直进、直出时使用读回的弦定位后轴，转弯段由 steering 按来源独立积分。
fn straddling(
    road: &Pavement,
    track: &Track,
    i: usize,
    path: &turn::PathProof,
    head_um: i64,
) -> Option<usize> {
    let body = [BUS, SMALL][i];
    let s = head_um as f64 / 1_000. - body.front * 1_000.;
    let exit = path.exit_mm as f64;
    if s > 1_000. && s < exit - 10_000. {
        return None;
    }
    let west = i == 0 && s >= exit - 10_000.;
    let heading = if west { [-1., 0.] } else { [0., 1.] };
    let [x, z] = track.straight_point(s, heading);
    let lateral = if west {
        z
    } else if i == 0 {
        x
    } else {
        x + 22.
    };
    assert!(lateral.abs() < 1e-10, "station {s} at {x}, {z}");
    let p = pose_on(body, [x, z], heading, 0., |x, z| road.height(x, z));
    assert_eq!(p.curvature, 0.);
    assert!(p.normal[1] > 0.999_98 && p.forward[1].abs() < 0.005);
    let [a, b, c, d] = p.wheels;
    assert_eq!([a[1], c[1]], [b[1], d[1]]);
    for [wx, y, wz] in p.wheels {
        let delta = [wx - x, y - p.rear_y, wz - z];
        assert!(dot(delta, p.normal).abs() < 1e-12);
    }
    if (a[1] == 0.) != (c[1] == 0.) {
        assert_ne!(p.forward[1], 0.);
        return Some(2 * i + usize::from(a[1] == 0.));
    }
    None
}

fn drive(w: &mut TrafficWorld, t: &Trial, tracks: &[Track; 2], road: &Pavement) {
    let bus = fleet()
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9_900)
        .unwrap() as u32;
    let routes = register(w, t);
    let cars = [
        spawn(w, routes[0], bus, 27_000, 3_000),
        spawn(w, routes[1], 1 - bus, 8_000, 3_000),
    ];
    let mut cold = matrix::resume_with(t, &w.capture_snapshot().unwrap(), fleet());
    let position = |world: &TrafficWorld, i: usize| {
        let car = world.vehicle(cars[i]).unwrap();
        front(t, i, car) * 1_000 + i64::from(car.carry_um())
    };
    let mut seams = [0; 4];
    let (mut release, mut entry) = (None, None);
    let mut waited = false;
    for tick in 1..=1_000 {
        let old = [0, 1].map(|i| position(w, i));
        let active = cars.map(|h| w.vehicle(h).unwrap().status() == VehicleStatus::Active);
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        let snapshot = matrix::equal(w, &cold);
        let now = [0, 1].map(|i| position(w, i));
        if active == [true, true] {
            let swept = [0, 1].map(|i| tracks[i].sweep([BUS, SMALL][i], old[i], now[i]));
            assert!(separated(&swept[0], &swept[1]), "tick {tick}");
        }
        let held = cars.map(|h| w.conflict_reservation(h).is_some());
        for i in 0..2 {
            let tail = now[i].div_euclid(1_000) - [9_900, 4_500][i];
            let p = &t.paths()[i];
            assert_eq!(
                held[i],
                now[i] >= 1_000 && tail < p.clear_mm,
                "{i} tick {tick}"
            );
            if active[i]
                && let Some(n) = straddling(road, &tracks[i], i, p, now[i])
            {
                if seams[n] == 0 {
                    cold = matrix::resume_with(t, &snapshot, fleet());
                }
                seams[n] += 1;
            }
        }
        if held[0] {
            assert!(now[1] <= 0);
            waited |= w.vehicle(cars[1]).unwrap().speed_mm_s() == 0;
        } else if now[0] >= 1_000 && release.is_none() {
            release = Some(tick);
            cold = matrix::resume_with(t, &snapshot, fleet());
        }
        if held[1] {
            assert!(release.unwrap() < tick);
            entry.get_or_insert(tick);
        }
        if cars
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            eprintln!("straddling={seams:?} release={release:?} entry={entry:?} done={tick}");
            assert!(seams.iter().all(|&n| n > 0) && waited && entry.is_some());
            assert_eq!(held, [false; 2]);
            assert!(w.state.conflict_read().duties().is_empty());
            return;
        }
    }
    panic!("未清空");
}
