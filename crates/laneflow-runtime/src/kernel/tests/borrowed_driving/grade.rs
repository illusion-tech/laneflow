//! 二次坡面上的拍间对照，逐一覆盖读回弦、来源连续曲线和折点两侧。
//! 使用最终成品的站位对应与误差界，另算轮心外包，不复用编制器的占用结论。
use super::*;

struct Wheel {
    x: [f64; 2],
    y: [f64; 2],
    z: [f64; 2],
}

impl Wheel {
    fn new(a: Point, b: Point, error: f64, h: f64) -> Self {
        let interval = |u: f64, v: f64| [u.min(v) - error, u.max(v) + error];
        let x = interval(a[0], b[0]);
        let z = interval(a[1], b[1]);
        // 横坐标可能在端点之间过零，不能只取两端高程。
        let y = |v: f64| 0.5 * h * v * v;
        let mut height = [y(x[0]), y(x[1]), y(0.0_f64.clamp(x[0], x[1]))];
        height.sort_by(f64::total_cmp);
        Self {
            x,
            z,
            y: [height[0] - 1e-9, height[2] + 1e-9],
        }
    }
    fn inside(&self, road: Rectangle) -> bool {
        [self.x, self.z].iter().enumerate().all(|(i, v)| {
            v[0] * 1_000. > f64::from(road.min[i]) && v[1] * 1_000. < f64::from(road.max[i])
        })
    }
    fn misses(&self, hole: Rectangle) -> bool {
        [self.x, self.z].iter().enumerate().any(|(i, v)| {
            v[1] * 1_000. < f64::from(hole.min[i]) || v[0] * 1_000. > f64::from(hole.max[i])
        })
    }
}

fn interval(row: &mut Swept, body: Body, h: f64) -> [Wheel; 4] {
    let axis = row.direction;
    let lateral = side(axis);
    let midpoint = |a: Point, b: Point| [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
    let [rear, front] = [
        midpoint(row.corners[0], row.corners[1]),
        midpoint(row.corners[2], row.corners[3]),
    ];
    let endpoints = [
        shift(rear, axis, body.rear),
        shift(front, axis, -body.front),
    ];
    // 直线也计入读回量化。中点切平面的坡度 p 取整段后轴区间，再向前包一整轴距。
    let error = row.error + 0.000_31;
    let x = endpoints[0][0].abs().max(endpoints[1][0].abs()) + error + body.wheelbase;
    let p = h.abs() * x;
    assert!(p < 0.1);
    // 水平朝向 (u,v) 提升后，前向水平分量除以 sqrt(1+p²u²)，
    // 横向水平分量变为 ±(v,-(1+p²)u)/sqrt((1+p²)(1+p²u²))。
    // 两个单位方向的水平偏差均小于等于 2p²。这对折点中间的所有角度也成立。
    let drift = |d: f64, b: f64| error + 2. * p * p * (d.abs() + b.abs()) + 1e-8;
    row.error = drift(body.front.max(body.rear), body.width * 0.5);
    std::array::from_fn(|i| {
        let d = if i < 2 { 0. } else { body.wheelbase };
        let b = if i % 2 == 0 {
            -body.track / 2.
        } else {
            body.track / 2.
        };
        let [a, c] = endpoints.map(|old| shift(shift(old, axis, d), lateral, b));
        Wheel::new(a, c, drift(d, b), h)
    })
}

pub(in super::super) fn graded(
    track: &Track,
    body: Body,
    from: i64,
    to: i64,
    j: &Junction,
) -> Vec<Swept> {
    let mut rows = track.sweep(body, from, to);
    for row in &mut rows {
        for wheel in interval(row, body, j.grade_rate) {
            assert!(wheel.inside(j.pavement));
            assert!(j.obstacles.iter().all(|&o| wheel.misses(o)));
            assert!(wheel.y[0] <= wheel.y[1] && wheel.y[0].is_finite() && wheel.y[1].is_finite());
        }
        for (i, d) in [[1., 0.], [0., 1.]].into_iter().enumerate() {
            let (lo, hi) = row.project(d);
            assert!(1_000. * lo > f64::from(j.pavement.min[i]));
            assert!(1_000. * hi < f64::from(j.pavement.max[i]));
        }
        for obstacle in &j.obstacles {
            assert!([[1., 0.], [0., 1.]].into_iter().enumerate().any(|(i, d)| {
                let (lo, hi) = row.project(d);
                1_000. * hi < f64::from(obstacle.min[i]) || 1_000. * lo > f64::from(obstacle.max[i])
            }));
        }
    }
    rows
}

#[test]
fn grade_trace_catches_a_hole_strictly_between_two_ticks() {
    let mut j = bus_junction();
    j.grade_rate = 0.0005;
    let t = compile(&j);
    let root = rebuild(&t).0;
    let track = Track::read(&root, &t.paths()[0], SMALL);
    // 进口直线从 z=-91 m 到 -55 m。后轴从 -61 m 走到 -60.5 m。
    let a = -2_250_000;
    let b = a + 500_000;
    let strip = Rectangle {
        min: [790, -60_755],
        max: [810, -60_745],
    };
    let misses = |from, to| {
        track.sweep(SMALL, from, to).into_iter().all(|mut row| {
            interval(&mut row, SMALL, j.grade_rate)
                .iter()
                .all(|wheel| wheel.misses(strip))
        })
    };
    assert!(misses(a, a) && misses(b, b));
    assert!(!misses(a, b));
    let wheel = Wheel::new([-1., 0.], [1., 0.], 0., j.grade_rate);
    assert!(wheel.y[0] <= 0. && wheel.y[1] >= 0.000_25);
}

// 作者给出完整的五段程序。按两段 10 m 回旋线与半径 24 m 圆弧的对称切线长
// 布置入口。两端各去掉路口内部的 2 m 直线，程序不带任何冲突区间。
fn authored_turn() -> laneflow_compiler::road_editing::RoadEditingCurveProgram {
    use laneflow_compiler::road_editing::{
        RoadEditingCurveProgram, RoadEditingCurveSegment as Segment, RoadEditingPoint3,
    };
    let point = |x, z| RoadEditingPoint3::try_new(x, 0., z).unwrap();
    let k = -1. / 24.;
    RoadEditingCurveProgram::try_new(
        point(0., -53.),
        vec![
            Segment::line(point(0., -29.166_117_163_057_613)),
            Segment::clothoid(10., 0., k, 0.)
                .unwrap()
                .with_smooth_entry(true),
            Segment::circular_arc(12. * std::f64::consts::PI - 10., -24., 0.)
                .unwrap()
                .with_smooth_entry(true),
            Segment::clothoid(10., k, 0., 0.)
                .unwrap()
                .with_smooth_entry(true),
            Segment::line(point(-53., 0.)).with_smooth_entry(true),
        ],
    )
    .unwrap()
}

#[test]
fn both_grades_cover_each_wheel_every_tick_through_completion() {
    for (h, authored) in [
        (0.0005, false),
        (-0.0005, false),
        (0.0005, true),
        (-0.0005, true),
    ] {
        let mut j = bus_junction();
        j.grade_rate = h;
        j.obstacles.push(Rectangle {
            min: [2_000, -61_000],
            max: [2_100, -60_000],
        });
        if authored {
            j.authored_curves.insert(0, authored_turn());
        }
        let t = compile(&j);
        let fleet = fleet();
        let bus = fleet
            .profiles()
            .iter()
            .position(|p| p.length_mm() == 9_900)
            .unwrap() as u32;
        let p = &t.paths()[0];
        let mut w = TrafficWorld::install(input(&t, fleet.clone(), 1)).unwrap();
        let r = register(&mut w, &t)[0];
        let cars = [
            spawn(&mut w, r, bus, 34_000, 3_000),
            spawn(&mut w, r, 1 - bus, 16_000, 3_000),
        ];
        let bodies = [BUS, SMALL];
        let tracks = bodies.map(|b| Track::read(&w.revision(), p, b));
        let mut cold = matrix::resume_with(&t, &w.capture_snapshot().unwrap(), fleet.clone());
        let at = |world: &TrafficWorld, i: usize| {
            let v = world.vehicle(cars[i]).unwrap();
            front(&t, 0, v) * 1_000 + i64::from(v.carry_um())
        };
        let mut visits = vec![[false; 2]; p.correspondence.len()];
        assert!(!visits.is_empty());
        let mut counts = [0; 2];
        for tick in 1..=1_200 {
            let old = [0, 1].map(|i| at(&w, i));
            let active = cars.map(|a| w.vehicle(a).unwrap().status() == VehicleStatus::Active);
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            let saved = matrix::equal(&w, &cold);
            let rows = [0, 1].map(|i| {
                if !active[i] {
                    return vec![];
                }
                let end = at(&w, i);
                assert!(end >= old[i]);
                let axle = |v: i64| v as f64 / 1_000. - bodies[i].front * 1_000.;
                for (v, c) in visits.iter_mut().zip(&p.correspondence) {
                    v[i] |= axle(old[i]) <= c.progress_mm[1] && axle(end) >= c.progress_mm[0];
                }
                let pieces = graded(&tracks[i], bodies[i], old[i], end, &j);
                counts[i] += pieces.len();
                pieces
            });
            assert!(separated(&rows[0], &rows[1]), "grade={h} tick={tick}");
            if tick == 100 {
                cold = matrix::resume_with(&t, &saved, fleet.clone());
            }
            if cars
                .iter()
                .all(|&a| w.vehicle(a).unwrap().status() == VehicleStatus::Completed)
            {
                eprintln!(
                    "grade={h} authored={authored} chords={} pieces={counts:?} completed={tick}",
                    visits.len()
                );
                break;
            }
        }
        assert!(visits.iter().all(|v| *v == [true, true]));
        assert!(
            cars.iter()
                .all(|&a| w.vehicle(a).unwrap().status() == VehicleStatus::Completed)
        );
        assert!(w.state.conflict_read().committed_reservations().is_empty());
        assert!(w.state.conflict_read().duties().is_empty());
    }
}
