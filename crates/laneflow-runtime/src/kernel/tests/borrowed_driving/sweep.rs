//! 以 LFCA 弦为单位，从后轴一拍的站位闭区间构造矩形扫掠。
//! 沿一根轴的极值只会出现在某端的角点。两车独立取区间，允许不同步到达。

use super::*;

#[path = "grade.rs"]
pub(super) mod grade;

#[derive(Clone, Copy)]
pub(super) struct Body {
    pub front: f64,
    pub rear: f64,
    pub width: f64,
    pub wheelbase: f64,
    pub track: f64,
}

pub(super) const SMALL: Body = Body {
    front: 3.75,
    rear: 0.75,
    width: 1.9,
    wheelbase: 2.6,
    track: 1.6,
};
pub(super) const BUS: Body = Body {
    front: 9.5,
    rear: 0.4,
    width: 2.55,
    wheelbase: 6.,
    track: 2.,
};

type Point = [f64; 2];

fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}
fn side([x, z]: Point) -> Point {
    [-z, x]
}
fn shift(p: Point, d: Point, s: f64) -> Point {
    [p[0] + d[0] * s, p[1] + d[1] * s]
}

pub(super) struct Chord {
    pub(super) start: Point,
    pub(super) end: Point,
    pub(super) direction: Point,
    pub(super) from: f64,
    pub(super) to: f64,
    pub(super) error: f64,
}

pub(super) struct Track(Vec<Chord>);

impl Chord {
    pub(super) fn point(&self, mm: f64) -> Point {
        let t = ((mm - self.from) / (self.to - self.from)).clamp(0., 1.);
        std::array::from_fn(|d| self.start[d] + t * (self.end[d] - self.start[d]))
    }
}

impl Track {
    pub(super) fn chords(&self) -> &[Chord] {
        &self.0
    }

    pub(super) fn straight_point(&self, mm: f64, heading: Point) -> Point {
        let c = &self.0[self.0.partition_point(|c| c.to < mm)];
        let drift = libm::hypot(c.direction[0] - heading[0], c.direction[1] - heading[1]);
        assert!(
            c.from <= mm && drift < 1e-12,
            "station {mm} interval {}..{} heading {:?} expected {heading:?}",
            c.from,
            c.to,
            c.direction
        );
        c.point(mm)
    }

    pub(super) fn read(root: &SharedNetworkRevision, p: &turn::PathProof, body: Body) -> Self {
        let pose = root.spatial().unwrap().lane_pose().unwrap();
        let mut chords = Vec::new();
        for (i, &id) in p.route_edges().iter().enumerate() {
            let lane = pose
                .lane_geometry(root.identity().ordinal(id).unwrap())
                .unwrap();
            let mut last = 0.;
            let station = |m: f64| {
                p.stations_mm[i] as f64
                    + m / f64::from(lane.arc_length_meters())
                        * (p.stations_mm[i + 1] - p.stations_mm[i]) as f64
            };
            for (points, segment) in lane.points().windows(2).zip(lane.segments()) {
                let a = points[0];
                let b = points[1];
                let end = f64::from(segment.cumulative_end_meters);
                let from = station(last);
                let to = station(end);
                assert!(to > from);
                let dx = f64::from(b.x) - f64::from(a.x);
                let dz = f64::from(b.z) - f64::from(a.z);
                let len = libm::hypot(dx, dz);
                let direction = [dx / len, dz / len];
                let mut error = 0.;
                for c in p
                    .correspondence
                    .iter()
                    .filter(|c| c.progress_mm[0] < to && c.progress_mm[1] > from)
                {
                    // 传播相同参数处的连续曲线偏差；不借用编制器的车身外包或路径对结论。
                    let radius = libm::hypot(body.width / 2., body.front.max(body.rear));
                    let extent = c.bounds.position_error + radius * c.bounds.heading_error;
                    assert!(extent.is_finite());
                    error = f64::max(error, extent);
                }
                chords.push(Chord {
                    start: [f64::from(a.x), f64::from(a.z)],
                    end: [f64::from(b.x), f64::from(b.z)],
                    direction,
                    from,
                    to,
                    error,
                });
                last = end;
            }
        }
        // 在折点处纳入两侧切向之间的整个转角。
        for i in 1..chords.len() {
            let a = chords[i - 1].direction;
            let b = chords[i].direction;
            let turn = libm::hypot(a[0] - b[0], a[1] - b[1])
                * libm::hypot(body.front.max(body.rear), body.width / 2.);
            chords[i - 1].error = chords[i - 1].error.max(turn);
            chords[i].error = chords[i].error.max(turn);
        }
        Self(chords)
    }

    pub(super) fn sweep(&self, body: Body, a: i64, b: i64) -> Vec<Swept> {
        let axle = |um: i64| um as f64 / 1_000. - body.front * 1_000.;
        let lo = axle(a.min(b));
        let hi = axle(a.max(b));
        let mut rows = Vec::new();
        let first = self.0.partition_point(|c| c.to < lo);
        for c in self.0[first..].iter().take_while(|c| c.from <= hi) {
            let tail = shift(c.point(lo), c.direction, -body.rear);
            let head = shift(c.point(hi), c.direction, body.front);
            let axis = side(c.direction);
            let corners = [tail, head]
                .map(|v| {
                    [
                        shift(v, axis, -body.width / 2.),
                        shift(v, axis, body.width / 2.),
                    ]
                })
                .as_flattened()
                .to_vec();
            let swept = Swept {
                corners,
                direction: c.direction,
                error: c.error,
            };
            for at in [c.point(lo), c.point(hi)] {
                for wheel in [0., body.wheelbase] {
                    for offset in [-body.track / 2., body.track / 2.] {
                        let contact = shift(shift(at, c.direction, wheel), axis, offset);
                        for d in [axis, c.direction] {
                            let (min, max) = swept.project(d);
                            assert!((min..=max).contains(&dot(contact, d)));
                        }
                    }
                }
            }
            rows.push(swept);
        }
        assert!(!rows.is_empty(), "missing rear-axle trace at {lo}..{hi}");
        rows
    }
}

pub(super) struct Swept {
    corners: Vec<Point>,
    direction: Point,
    error: f64,
}

impl Swept {
    pub(super) fn expand(&mut self, margin: f64) {
        assert!(margin.is_finite() && margin >= 0.);
        self.error += margin;
    }

    pub(super) fn bounds([x, z]: Point, [right, top]: Point) -> Self {
        Self {
            corners: vec![[x, z], [x, top], [right, z], [right, top]],
            direction: [1., 0.],
            error: 0.,
        }
    }

    fn project(&self, d: Point) -> (f64, f64) {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &p in &self.corners {
            let v = dot(p, d);
            lo = lo.min(v);
            hi = hi.max(v);
        }
        // 数值余量只向外加，不去除浅接触。
        (lo - self.error - 1e-8, hi + self.error + 1e-8)
    }
    fn apart(&self, b: &Self) -> bool {
        [
            self.direction,
            side(self.direction),
            b.direction,
            side(b.direction),
        ]
        .into_iter()
        .any(|d| {
            let (lo, hi) = self.project(d);
            let (l, r) = b.project(d);
            hi < l || r < lo
        })
    }
}

pub(super) fn separated(a: &[Swept], b: &[Swept]) -> bool {
    a.iter().all(|x| b.iter().all(|y| x.apart(y)))
}

fn strict_overlap(a: &Swept, b: &Swept) -> bool {
    [
        a.direction,
        b.direction,
        side(a.direction),
        side(b.direction),
    ]
    .into_iter()
    .all(|axis| {
        let (lo, hi) = a.project(axis);
        let (l, h) = b.project(axis);
        hi.min(h) - lo.max(l) > 2. * (a.error + b.error) + 1e-6
    })
}

#[test]
fn a_premature_release_on_the_final_curve_really_admits_contact() {
    let t = compile(&slow_bus_crossing());
    let [zone] = t.zones() else { unreachable!() };
    let set = fleet_at_speed(Some(0.15));
    let bus = set
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9_900)
        .unwrap() as u32;
    let mut w = TrafficWorld::install(input(&t, set, 1)).unwrap();
    let routes = register(&mut w, &t);
    let p = &t.paths()[0];
    let tracks = [0, 1].map(|i| Track::read(&w.revision(), &t.paths()[i], [BUS, SMALL][i]));
    // 仅在此负例中破坏 W 在登记路线上的清空位置。保留实际 LFCA、几何、S 的通行段、
    // 门和两车的到达输入。不能把这份损坏的派生表作为依据交给安装或恢复。
    let cut = (zone.first[0] + zone.last[0] - 9_900) / 2 - 800;
    let n = p.stations_mm.partition_point(|&m| m <= cut) - 1;
    let point = crate::kernel::tables::RoutePosition {
        route_edge_index: n as u32,
        progress_mm: (cut - p.stations_mm[n]) as u32,
    };
    let plan = w.state.committed.routes[routes[0].index() as usize]
        .compiled
        .as_mut()
        .unwrap();
    let [passage] = plan.conflicts.as_mut_slice() else {
        unreachable!()
    };
    assert!(passage.entry < point && point < passage.clearance);
    passage.clearance = point;
    plan.final_conflict_clearance = Some((point, 0));
    let cars = [
        spawn(&mut w, routes[0], bus, 35_990, 150),
        spawn(&mut w, routes[1], 1 - bus, 14_000, 10_000),
    ];
    let (mut release, mut entry) = (None, None);
    for tick in 1..=10_000 {
        w.step(TickInput::new(STEP)).unwrap();
        let now = [0, 1].map(|i| {
            let v = w.vehicle(cars[i]).unwrap();
            front(&t, i, v) * 1000 + i64::from(v.carry_um())
        });
        let tail = now[0] / 1000 - 9_900;
        if tail >= p.clear_mm {
            break;
        }
        let held = cars.map(|h| w.conflict_reservation(h).is_some());
        assert_eq!(held[0], tail < cut);
        if !held[0] {
            release.get_or_insert(tick);
        }
        if held[1] {
            entry.get_or_insert(tick);
        }
        if entry.is_none() {
            continue;
        }
        let [x, y] = [0, 1].map(|i| tracks[i].sweep([BUS, SMALL][i], now[i], now[i]));
        if x.iter().any(|a| y.iter().any(|b| strict_overlap(a, b))) {
            assert!(release.unwrap() < entry.unwrap() && entry.unwrap() <= tick);
            assert!(tail > cut && tail <= zone.last[0]);
            eprintln!(
                "B1 early cut={cut} protected={} release={release:?} grant={entry:?} overlap={tick} tail={tail}",
                p.clear_mm
            );
            return;
        }
    }
    panic!(
        "no collision after shortened release {cut} in {zone:?}, release={release:?} entry={entry:?}"
    );
}

#[test]
fn diverging_traffic_needs_exclusion_after_leaving_the_common_edge() {
    let j = matrix::shared(true);
    let t = compile(&j);
    let [a, b] = t.paths() else { unreachable!() };
    assert_eq!(a.maneuver_edges()[..2], b.maneuver_edges()[..2]);
    assert_ne!(a.maneuver_edges()[2], b.maneuver_edges()[2]);
    assert_ne!(a.maneuver_edges().last(), b.maneuver_edges().last());
    let common = i64::from(j.roads[0].internal_mm);
    let start = a.start_mm.max(b.start_mm) + 3750;
    let end = a.clear_mm.min(b.clear_mm);
    for order in [[0, 1], [1, 0]] {
        let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
        let routes = register(&mut w, &t);
        let tracks = order.map(|i| Track::read(&w.revision(), &t.paths()[i], SMALL));
        // 反事实只去掉互斥，允许不同出口的车在已分流的两条边上独立前进。
        let contact = (start..end)
            .step_by(50)
            .find(|&s| {
                let [leader, follower] = [s + 500, s].map(|m| m * 1000);
                let x = tracks[0].sweep(SMALL, leader, leader);
                let y = tracks[1].sweep(SMALL, follower, follower);
                x.iter().any(|a| y.iter().any(|b| strict_overlap(a, b)))
            })
            .unwrap();
        assert!(contact - 4500 > common);
        let lead = spawn(&mut w, routes[order[0]], 0, 35_990, 4_000);
        for _ in 0..100 {
            w.step(TickInput::new(STEP)).unwrap();
            if front(&t, order[0], w.vehicle(lead).unwrap()) >= contact {
                break;
            }
        }
        assert!(front(&t, order[0], w.vehicle(lead).unwrap()) - 4500 > common);
        let follow = spawn(&mut w, routes[order[1]], 0, 36_000, 0);
        let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
        for world in [&mut w, &mut cold] {
            world.step(TickInput::new(STEP)).unwrap();
            assert!(world.conflict_reservation(lead).is_some());
            assert!(world.conflict_reservation(follow).is_none());
            assert!(
                world
                    .latest_conflict_decisions()
                    .iter()
                    .any(|d| d.vehicle() == follow
                        && d.outcome()
                            == crate::ConflictDecisionOutcome::NoGrant(
                                crate::ConflictNoGrantReason::ConflictOccupied
                            )),
                "{:?}",
                world.latest_conflict_decisions()
            );
        }
        matrix::equal(&w, &cold);
    }
}

#[test]
fn the_ordinary_chain_would_enter_while_positive_gap_rectangles_still_overlap() {
    let t = compile(&junction());
    let p = &t.paths()[0];
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let route = register(&mut w, &t)[0];
    let track = Track::read(&w.revision(), p, SMALL);
    // 从同一份成品弦及切向寻找严格相交。把投影上加过的误差反向扣除，排除仅外包相交。
    let mut found = None;
    for s in (p.start_mm + 5_000..p.clear_mm.min(p.exit_mm) - 5_000).step_by(100) {
        let cars = [s, s + 4501].map(|mm| track.sweep(SMALL, mm * 1000, mm * 1000));
        if let ([a], [b]) = (cars[0].as_slice(), cars[1].as_slice())
            && strict_overlap(a, b)
        {
            found = Some(s);
            break;
        }
    }
    let s = found.expect("strict overlap on the emitted bend");
    let leader = spawn(&mut w, route, 0, 35_990, 4_000);
    for _ in 0..150 {
        if front(&t, 0, w.vehicle(leader).unwrap()) >= s {
            break;
        }
        w.step(TickInput::new(STEP)).unwrap();
    }
    assert!(w.conflict_reservation(leader).is_some());
    let follower = spawn(&mut w, route, 0, 36_000, 0);
    let mut old = matrix::resume(&t, &w.capture_snapshot().unwrap());
    // 仅在隔离副本上恢复旧跟入规则。LFCA、车辆、预约、来路和下游空间不变。
    assert!(old.state.binding.turns.gates.is_empty());
    old.state.binding.turns = Default::default();
    for _ in 0..10 {
        let tail = front(&t, 0, w.vehicle(leader).unwrap()) - 4500;
        assert!(tail < p.clear_mm.min(p.exit_mm));
        w.step(TickInput::new(STEP)).unwrap();
        old.step(TickInput::new(STEP)).unwrap();
        assert!(w.conflict_reservation(follower).is_none());
        assert!(front(&t, 0, w.vehicle(follower).unwrap()) <= 0);
        if old.conflict_reservation(follower).is_some() {
            assert!(old.conflict_reservation(leader).is_some());
            assert!(front(&t, 0, old.vehicle(follower).unwrap()) > 0);
            eprintln!("same path gap=1mm contact_head={s} old_grant_tail={tail}mm");
            return;
        }
    }
    panic!("old chain also refused");
}

#[test]
fn a_positive_bumper_gap_alone_allows_side_contact_on_the_same_arc() {
    // 半径 12 m 的圆弧段有足够跨度。后轴相距车长加 1 mm，按真实切向求矩形的投影。
    let radius = 12.;
    let gap = 0.001;
    let delta = (SMALL.front + SMALL.rear + gap) / radius;
    let body = |angle: f64| {
        let direction = [libm::cos(angle), libm::sin(angle)];
        let axle = [radius * direction[1], radius * (1. - direction[0])];
        let corners = [-SMALL.rear, SMALL.front]
            .into_iter()
            .flat_map(|s| {
                [-SMALL.width / 2., SMALL.width / 2.]
                    .map(|d| shift(shift(axle, direction, s), side(direction), d))
            })
            .collect();
        Swept {
            corners,
            direction,
            error: 0.,
        }
    };
    let (a, b) = (body(0.), body(delta));
    for d in [
        a.direction,
        b.direction,
        side(a.direction),
        side(b.direction),
    ] {
        let (lo, hi) = a.project(d);
        let (l, h) = b.project(d);
        assert!(hi.min(h) - lo.max(l) > 0.01);
    }
    assert!(a.apart(&body(delta + 0.2)));
}

#[test]
fn crossing_between_two_separated_endpoints_is_detected() {
    let track = |direction: Point| {
        Track(vec![Chord {
            start: shift([0., 0.], direction, -10.),
            end: shift([0., 0.], direction, 10.),
            direction,
            from: -10_000.,
            to: 10_000.,
            error: 0.,
        }])
    };
    let a = track([1., 0.]);
    let b = track([0., 1.]);
    let cross = b.sweep(SMALL, 3_750_000, 3_750_000);
    for end in [-6_000_000, 13_000_000] {
        assert!(separated(&a.sweep(SMALL, end, end), &cross));
    }
    assert!(!separated(&a.sweep(SMALL, -6_000_000, 13_000_000), &cross));
}
