//! 旁支前车（跟车设计 §6.6、联合设计 §6.6，#1790）。
//!
//! 里程都从入口道路起点算起，入口道路长 60 m，分流点就是它的末端。

use super::cross_edge_gap::{Bench, Route, Run, bench, reload};
use super::*;
use crate::kernel::diverging::{Body, link};
use crate::{
    LeaveParkingTarget, ParkedVehicleSpawnInput, ParkingError, ParkingTarget, ReserveParkingTarget,
    SpawnError, VirtualEntryAnchorSelector, VirtualExitAnchorSelector,
};
use laneflow_static_contract::ParkingFacilityOrdinal;

#[path = "diverging/admission.rs"]
mod admission;
#[path = "diverging/granted.rs"]
mod granted;
#[path = "diverging/passing.rs"]
mod passing;

const FORK_MM: u32 = 60_000;
const FACILITY: ParkingFacilityOrdinal = ParkingFacilityOrdinal::from_raw(0);

const MID: Route = &["in", "mid"];
const LEFT: Route = &["in", "left"];
const RIGHT: Route = &["in", "right"];

/// 不经过路口内路段、没有 Gate 的各条连接。
fn joined(paths: Vec<Path>) -> (Vec<(&'static str, &'static str)>, Vec<Path>) {
    let links = paths
        .iter()
        .map(|path| (path.edges[0], path.edges[1]))
        .collect();
    (links, paths)
}

/// 一条道路直接分成三条，左右两条互为镜像；中间和左侧两条在 80 m 之后再次分流。停车入口在左侧一条上。
fn fan(profiles: Vec<Profile>) -> Network {
    let quarter_m = TURN_M * std::f64::consts::FRAC_PI_2;
    let (links, paths) = joined(vec![
        path("mid-path", MID, &[]),
        path("left-path", LEFT, &[]),
        path("right-path", RIGHT, &[]),
        path("mid-on-path", &["mid", "mid-on"], &[]),
        path("mid-off-path", &["mid", "mid-off"], &[]),
        path("left-on-path", &["left", "left-on"], &[]),
        path("left-off-path", &["left", "left-off"], &[]),
    ]);
    Network {
        roads: vec![
            ("in", -60.0, 0.0),
            ("mid", 0.0, 80.0),
            ("left", 0.0, 80.0),
            ("right", 0.0, 80.0),
            ("mid-on", 80.0, 120.0),
            ("mid-off", 80.0, 120.0),
            ("left-on", 80.0, 120.0),
            ("left-off", 80.0, 120.0),
        ],
        links,
        turns: Vec::new(),
        paths,
        streams: Vec::new(),
        gap_ms: (8_000, 500),
        profiles,
        parking: [5.0, 6.5, 9.0, 12.0].map(|at| ("left", at)).to_vec(),
        curves: vec![
            ("mid-off", Curve::turn(80.0, TURN_M)),
            ("left", Curve::turn(0.0, TURN_M)),
            ("left-on", Curve::turn(0.0, TURN_M)),
            (
                "left-off",
                Curve {
                    arcs: vec![(quarter_m, TURN_M), (80.0 - quarter_m, 1e9), (15.0, TURN_M)],
                    ..Curve::straight([0.0, 0.0])
                },
            ),
            ("right", Curve::turn(0.0, -TURN_M)),
        ],
    }
}

const DIRECT: Route = &["in", "direct", "joined"];
const DETOUR: Route = &["in", "detour", "joined"];
const AWAY: Route = &["in", "away", "away-on"];
const AWAY_LEFT: Route = &["in", "away", "away-left"];

/// 三条分支：两条经不同里程重新汇合，绕行的一条每段圆弧转过 `degrees`；另一条在 3 m 之后再次分流。
/// 返回绕行多出的里程（毫米）。
fn rejoining(degrees: f64) -> (Network, u32) {
    let arc_m = TURN_M * degrees.to_radians();
    let join_m = 4.0 * TURN_M * libm::sin(degrees.to_radians());
    let (links, paths) = joined(vec![
        path("direct-path", &["in", "direct"], &[]),
        path("detour-path", &["in", "detour"], &[]),
        path("away-path", &["in", "away"], &[]),
        path("direct-join-path", &["direct", "joined"], &[]),
        path("detour-join-path", &["detour", "joined"], &[]),
        path("away-on-path", &["away", "away-on"], &[]),
        path("away-left-path", &["away", "away-left"], &[]),
    ]);
    let network = Network {
        roads: vec![
            ("in", -60.0, 0.0),
            ("direct", 0.0, join_m),
            ("detour", 0.0, 4.0 * arc_m),
            ("joined", join_m, join_m + 60.0),
            ("away", 0.0, 3.0),
            ("away-on", 3.0, 60.0),
            ("away-left", 3.0, 60.0),
        ],
        links,
        turns: Vec::new(),
        paths,
        streams: Vec::new(),
        gap_ms: (8_000, 500),
        profiles: vec![CAR],
        parking: Vec::new(),
        curves: vec![
            (
                "detour",
                Curve {
                    arcs: vec![(arc_m, TURN_M), (2.0 * arc_m, -TURN_M), (arc_m, TURN_M)],
                    ..Curve::straight([0.0, 0.0])
                },
            ),
            ("away", Curve::turn(0.0, -TURN_M)),
            ("away-on", Curve::turn(0.0, -TURN_M)),
            (
                "away-left",
                Curve {
                    arcs: vec![(3.0, -TURN_M), (15.0, TURN_M)],
                    ..Curve::straight([0.0, 0.0])
                },
            ),
        ],
    };
    (network, ((4.0 * arc_m - join_m) * 1_000.0) as u32)
}

/// 路网各路段的曲线与车型尺寸，用来核对车身是否重叠。
struct Shapes {
    roads: Vec<(&'static str, f64, Curve)>,
    profiles: Vec<Profile>,
}

impl Shapes {
    fn of(network: &Network) -> Self {
        let curve = |key: &str| {
            let found = network.curves.iter().find(|(curved, _)| *curved == key);
            found.map_or(Curve::straight([0.0, 0.0]), |(_, curve)| curve.clone())
        };
        Self {
            roads: network
                .roads
                .iter()
                .chain(&network.turns)
                .map(|&(key, start, _)| (key, start, curve(key)))
                .collect(),
            profiles: network.profiles.clone(),
        }
    }

    /// 车头中点、朝向的单位向量、车长和半宽。
    fn body(&self, scene: &Bench, runs: &[Run], car: usize) -> ([f64; 2], [f64; 2], Profile) {
        let state = scene.world.vehicle(scene.cars[car].vehicle).unwrap();
        let (route, profile, ..) = runs[car];
        let key = route[state.route_edge_index() as usize];
        let (_, start, curve) = self.roads.iter().find(|(road, ..)| *road == key).unwrap();
        let (front, heading) = curve.at(start + f64::from(state.progress_mm()) / 1_000.0);
        let (sin, cos) = libm::sincos(heading);
        (front, [cos, sin], self.profiles[profile as usize])
    }

    /// 两辆车的矩形车身在四条边的法向上都没有分开时重叠。
    fn overlap(&self, scene: &Bench, runs: &[Run], cars: [usize; 2]) -> bool {
        let bodies = cars.map(|car| self.body(scene, runs, car));
        let corners = bodies.map(|(front, [cos, sin], shape)| {
            [0.0, shape.length_m]
                .into_iter()
                .flat_map(|back| [-0.5, 0.5].map(|side| (back, side * shape.width_m)))
                .map(|(back, side)| {
                    [
                        front[0] - back * cos - side * sin,
                        front[1] - back * sin + side * cos,
                    ]
                })
                .collect::<Vec<_>>()
        });
        bodies
            .iter()
            .flat_map(|(_, [cos, sin], _)| [[*cos, *sin], [-sin, *cos]])
            .all(|axis| {
                let [left, right] = corners.each_ref().map(|corners| {
                    let along = corners.iter().map(|at| at[0] * axis[0] + at[1] * axis[1]);
                    along.fold((f64::MAX, f64::MIN), |(low, high), at| {
                        (low.min(at), high.max(at))
                    })
                });
                left.0 < right.1 && right.0 < left.1
            })
    }

    fn check(&self, scene: &Bench, runs: &[Run], name: &str) {
        for right in 0..runs.len() {
            for left in 0..right {
                assert!(
                    scene.completed(left)
                        || scene.completed(right)
                        || !self.overlap(scene, runs, [left, right]),
                    "{name}: {left} 与 {right} 重叠，车头在 {} 与 {}",
                    scene.front_mm(left),
                    scene.front_mm(right)
                );
            }
        }
    }
}

impl Bench {
    /// 从 `shared` 末端分开的两条分支：后车驶入 `follower`、前车驶入 `leader` 时的让开位置和投影提前量。
    fn relation(&self, shared: &str, follower: &str, leader: &str) -> [u32; 2] {
        let [shared, follower, leader] = [shared, follower, leader].map(|key| self.edge(key));
        self.world
            .revision()
            .traffic()
            .diverging_branches()
            .branches(shared)
            .filter(|row| row.follower_branch()[0] == follower && row.leader_branch()[0] == leader)
            .map(|row| {
                [
                    row.clearance_millimetres(),
                    row.projection_advance_millimetres(),
                ]
            })
            .reduce(|left, right| [left[0].max(right[0]), left[1].max(right[1])])
            .unwrap()
    }

    pub(super) fn state(&self, car: usize) -> VehicleState {
        let vehicle = self.cars[car].vehicle;
        self.world.state.vehicle_state(vehicle).unwrap()
    }

    /// `follower` 与旁支前车 `leader` 的投影间隙；没有这一关系时为空。
    fn branch_gap(&self, follower: usize, leader: usize) -> Option<i64> {
        let read = self.world.state.read_view();
        let [follower, leader] =
            [follower, leader].map(|car| read.body_of(&self.state(car)).unwrap());
        link(read.binding.revision.traffic(), follower, leader).map(|link| link.gap_mm)
    }

    pub(super) fn spawn(
        &mut self,
        (route, profile, front_mm, speed): Run,
    ) -> Result<usize, SpawnError> {
        let (input, stations) = self.input_on(route, profile, front_mm, speed);
        let vehicle = self.world.spawn_vehicle(input)?;
        self.cars.push(Placed { vehicle, stations });
        Ok(self.cars.len() - 1)
    }

    /// 从停车设施驶离，走 `route`，驶离后车头里程为 `front_mm`。
    pub(super) fn leaves_parking(
        &mut self,
        route: Route,
        front_mm: u32,
    ) -> Result<(), ParkingError> {
        let (input, stations) = self.input_on(route, 0, front_mm, 0);
        let parked = ParkedVehicleSpawnInput::new(
            VehicleProfileOrdinal::from_raw(0),
            input.route(),
            input.route_edge_index(),
            input.progress_mm(),
        );
        let vehicle = self
            .world
            .spawn_parked_vehicle(parked, ParkingTarget::VirtualPool(FACILITY))
            .unwrap()
            .vehicle;
        let revision = self.world.revision();
        let edge = self.edge(route[input.route_edge_index() as usize]);
        let at = revision
            .traffic()
            .relations()
            .parking_facility(FACILITY)
            .unwrap()
            .virtual_exits()
            .iter()
            .position(|exit| (exit.lane_edge(), exit.progress_mm()) == (edge, input.progress_mm()))
            .unwrap();
        let before = self.world.capture_snapshot().unwrap();
        let result = self.world.leave_parking(
            vehicle,
            LeaveParkingTarget::VirtualPool {
                facility: FACILITY,
                route: input.route(),
                exit_anchor: VirtualExitAnchorSelector::from_raw(at as u32),
                exit_route_occurrence: input.route_edge_index(),
            },
        );
        if result.is_err() {
            assert_eq!(self.world.capture_snapshot().unwrap(), before);
        } else {
            self.cars.push(Placed { vehicle, stations });
        }
        result.map(|_| ())
    }

    /// 让车辆停在它当前道路的里程 `station_mm` 处。
    fn stop_at(&mut self, car: usize, station_mm: u32) {
        self.stop_at_on(car, self.state(car).route_edge_index, station_mm);
    }

    /// 让车辆停在路线第 `hop` 条边的里程 `station_mm` 处。
    pub(super) fn stop_at_on(&mut self, car: usize, hop: u32, station_mm: u32) {
        let revision = self.world.revision();
        let route = self.world.state.route_edges(self.state(car).route).unwrap();
        let edge = route[hop as usize];
        let at = revision
            .traffic()
            .relations()
            .parking_facility(FACILITY)
            .unwrap()
            .virtual_entries()
            .iter()
            .position(|entry| (entry.lane_edge(), entry.progress_mm()) == (edge, station_mm))
            .unwrap();
        self.world
            .reserve_parking(
                self.cars[car].vehicle,
                ReserveParkingTarget::VirtualPool {
                    facility: FACILITY,
                    entry_anchor: VirtualEntryAnchorSelector::from_raw(at as u32),
                    entry_route_occurrence: hop,
                },
            )
            .unwrap();
    }
}

#[test]
fn bodies_stay_apart_while_the_leader_moves_away_or_stops() {
    for delta_ms in [4, 100, 1_000] {
        for (follower, stop) in [MID, RIGHT]
            .into_iter()
            .flat_map(|route| [None, Some(5_000), Some(6_500), Some(9_000)].map(|at| (route, at)))
        {
            let name = format!("{delta_ms} ms, {follower:?}, {stop:?}");
            let network = fan(vec![CAR]);
            let shapes = Shapes::of(&network);
            let runs = [
                (LEFT, 0, FORK_MM + 500, 3_000),
                (follower, 0, 40_000, 10_000),
            ];
            let mut scene = bench(network, delta_ms, 1, &runs);
            if let Some(station_mm) = stop {
                scene.stop_at(0, station_mm);
            }
            for _ in 0..30_000 / delta_ms {
                scene.step_gently();
                shapes.check(&scene, &runs, &name);
            }
            let Some(station_mm) = stop else {
                assert!(scene.all_completed(), "{name}");
                continue;
            };
            assert_eq!(scene.front_mm(0), FORK_MM + station_mm, "{name}");
            let gap_mm = scene.branch_gap(1, 0).unwrap();
            assert_eq!(scene.speed_mm_s(1), 0, "{name}");
            assert!((2_000..2_010).contains(&gap_mm), "{name}: {gap_mm}");
        }
    }
}

#[test]
fn the_leader_is_followed_until_its_rear_reaches_the_clearance() {
    let network = compile_module(module(fan(vec![CAR])));
    for (follower, leader) in [(MID, LEFT), (LEFT, MID), (LEFT, RIGHT), (RIGHT, LEFT)] {
        let scene = Scene::install(Arc::clone(&network), (), 100, 1);
        let [clearance_mm, advance_mm] = scene.relation("in", follower[1], leader[1]);
        for (rear_mm, gap_mm) in [
            (-1_000, Some(9_000)),
            (0, Some(10_000)),
            (i64::from(advance_mm), Some(10_000)),
            (i64::from(advance_mm) + 1, Some(10_001)),
            (
                i64::from(clearance_mm) - 1,
                Some(9_999 + i64::from(clearance_mm - advance_mm)),
            ),
            (i64::from(clearance_mm), None),
        ] {
            let front_mm = i64::from(FORK_MM + CAR_MM) + rear_mm;
            let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
            scene.place((leader, 0, front_mm as u32, 0));
            scene.place((follower, 0, FORK_MM - 10_000, 0));
            let state = &mut scene.world.state;
            state.ensure_current_occupancy().unwrap();
            let read = state.read_view();
            let car = read.vehicle_state(scene.cars[1].vehicle).unwrap();
            let nearest = read.nearest_leader(car.handle, read.body_of(&car).unwrap(), 60_000);
            assert_eq!(
                nearest.map(|leader| leader.gap_mm),
                gap_mm,
                "{follower:?} {leader:?} {rear_mm}"
            );
        }
    }
}

#[test]
fn the_projected_rear_never_moves_back() {
    let scene = bench(rejoining(45.0).0, 100, 1, &[]);
    let revision = scene.world.revision();
    let mut scene = Scene::install(Arc::clone(&revision), (), 100, 1);
    let mut place = |route: Route| {
        let (input, _) = scene.input_on(route, 0, 1_000, 0);
        input.route()
    };
    let routes = [DIRECT, DETOUR, AWAY, AWAY_LEFT].map(&mut place);
    let read = scene.world.state.read_view();
    for (follower, leader) in routes
        .iter()
        .flat_map(|left| routes.iter().map(move |right| (*left, *right)))
        .filter(|(left, right)| left != right)
    {
        let route = read.compiled_route(leader).unwrap();
        let behind = Body::new(read.compiled_route(follower).unwrap(), 0, 50_000, CAR_MM).unwrap();
        let (mut last_mm, mut released) = (None, false);
        for front_mm in i64::from(FORK_MM) + 1..route.end_mm() {
            let hop = route.cursor_before(front_mm);
            let progress_mm = front_mm - route.mileage_mm(hop as u32, 0).unwrap();
            let ahead = Body::new(route, hop as u32, progress_mm as u32, CAR_MM).unwrap();
            let gap_mm = link(revision.traffic(), behind, ahead).map(|link| link.gap_mm);
            // 从共用边末端再次分流的两条分支，在第二处分流点才开始有关系。
            released |= gap_mm.is_none() && last_mm.is_some();
            assert!(!(released && gap_mm.is_some()), "{front_mm}");
            assert!(gap_mm.is_none() || gap_mm >= last_mm, "{front_mm}");
            last_mm = gap_mm.or(last_mm);
        }
        assert!(released && last_mm >= Some(10_000));
    }
}

impl Bench {
    /// 逐辆与全扫描核对最近前车，并确认没有两辆车的投影间隙为负。
    fn agrees_with_scan(&mut self, name: &str) {
        self.world.state.ensure_current_occupancy().unwrap();
        let state = &self.world.state;
        let revision = self.world.revision();
        let lengths = revision.traffic().lane_lengths_millimetres();
        let moving: Vec<usize> = (0..self.cars.len())
            .filter(|car| !self.completed(*car))
            .collect();
        for &car in &moving {
            let vehicle = self.state(car);
            let edges = state.route_edges(vehicle.route).unwrap();
            let gap_mm = state.leader_bumper_gap(&vehicle, edges, lengths);
            assert_eq!(
                gap_mm,
                state.leader_bumper_gap_scan(&vehicle, edges, lengths),
                "{name}: {car}"
            );
            for &other in moving.iter().filter(|other| **other != car) {
                assert!(
                    self.branch_gap(car, other).is_none_or(|gap_mm| gap_mm >= 0),
                    "{name}: {car} 与 {other}"
                );
            }
        }
    }
}

/// 按固定次序给出 0 到 `below` 之间的数。
pub(super) struct Draw(pub(super) u64);

impl Draw {
    pub(super) fn next(&mut self, below: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % u64::from(below)) as u32
    }
}

#[test]
fn vehicles_whose_branches_join_again_all_finish_in_any_order() {
    // 绕行多出的里程分别小于和大于车长。12 度时直到汇合都没有让开；其余在汇合之前就已让开，汇合处没有
    // 编制冲突区，只核对车辆都能走完。
    let mut finished = 0;
    for degrees in [12.0, 30.0, 45.0, 75.0] {
        let (network, extra_mm) = rejoining(degrees);
        assert_eq!(extra_mm > CAR_MM, degrees > 50.0, "{extra_mm}");
        let shapes = Shapes::of(&network);
        let network = compile_module(module(network));
        for seed in 0..12 {
            let name = format!("{degrees} 度，第 {seed} 组");
            let scene = Scene::install(Arc::clone(&network), (), 100, 1);
            let [clearance_mm, _] = scene.relation("in", "direct", "detour");
            let detour_mm = 4_000.0 * TURN_M * degrees.to_radians();
            assert_eq!(f64::from(clearance_mm) + 2.0 > detour_mm, degrees < 20.0);
            let mut draw = Draw(seed);
            let mut runs: Vec<Run> = Vec::new();
            let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
            for _ in 0..24 {
                let route = [DIRECT, DETOUR, AWAY, AWAY_LEFT][draw.next(4) as usize];
                let run = (route, 0, 30_000 + draw.next(50_000), draw.next(9_000));
                let (input, stations) = scene.input_on(run.0, 0, run.2, run.3);
                if let Ok(vehicle) = scene.world.spawn_vehicle(input) {
                    scene.cars.push(Placed { vehicle, stations });
                    runs.push(run);
                }
            }
            assert!(runs.len() >= 4, "{name}");
            let mut ticks = 0;
            while !scene.all_completed() {
                scene.agrees_with_scan(&name);
                if degrees < 20.0 {
                    shapes.check(&scene, &runs, &name);
                }
                scene.step();
                ticks += 1;
                assert!(ticks < 600, "{name}");
            }
            finished += runs.len();
        }
    }
    assert!(finished > 200, "{finished}");
}

#[test]
fn workers_and_restore_do_not_change_who_is_followed() {
    let runs = [
        (DETOUR, 0, 66_000, 3_000),
        (AWAY, 0, 61_000, 0),
        (DIRECT, 0, 55_500, 5_000),
        (AWAY_LEFT, 0, 48_000, 8_000),
        (DETOUR, 0, 41_000, 8_000),
        (DIRECT, 0, 33_000, 8_000),
    ];
    let network = compile_module(module(rejoining(30.0).0));
    let [mut serial, mut pooled] = [1, 4].map(|workers| {
        let mut scene = Scene::install(Arc::clone(&network), (), 100, workers);
        for run in runs {
            scene.place(run);
        }
        scene
    });
    let mut restored: Vec<Bench> = Vec::new();
    while !serial.all_completed() {
        if serial.world.tick_index() % 10 == 0 {
            restored.push(reload(&serial, &serial.world.capture_snapshot().unwrap()).unwrap());
        }
        for scene in [&mut serial, &mut pooled].into_iter().chain(&mut restored) {
            scene.step();
        }
        for scene in std::iter::once(&pooled).chain(&restored) {
            assert_eq!(serial.digest(), scene.digest());
        }
    }
}

#[test]
fn vehicles_that_cleared_each_other_never_follow_again() {
    // 左转车让开后停住，直行车超过它。两条路线前方都还有分流点。
    let network = fan(vec![CAR]);
    let shapes = Shapes::of(&network);
    let runs = [
        (&["in", "left", "left-on"][..], 0, FORK_MM + 6_000, 0),
        (&["in", "mid", "mid-on"][..], 0, 45_000, 8_000),
    ];
    let mut scene = bench(network, 100, 1, &runs);
    scene.stop_at(0, 12_000);
    let (mut followed, mut passed) = (false, false);
    while !scene.completed(1) {
        shapes.check(&scene, &runs, "交换先后");
        let related = [scene.branch_gap(1, 0), scene.branch_gap(0, 1)];
        followed |= related[0].is_some();
        passed |= scene.front_mm(1) > scene.front_mm(0);
        assert!(!passed || related == [None, None]);
        scene.step_gently();
    }
    assert!(followed && passed);
}

#[test]
fn either_vehicle_that_has_cleared_ends_the_relation() {
    // 12 m 长的车从已经让开的 4.5 m 长的车旁边驶过：车头超过它以后，它不因此停下。
    let long = Profile {
        length_m: 12.0,
        ..CAR
    };
    let scene = bench(fan(vec![CAR, long]), 100, 1, &[]);
    let [mid_mm, _] = scene.relation("in", "left", "mid");
    let [left_mm, _] = scene.relation("in", "mid", "left");
    for (short_rear_mm, related) in [(left_mm, false), (left_mm - 1, true)] {
        // 长车的车头恰好更远，车尾还没有让开。
        let short_front_mm = FORK_MM + short_rear_mm + CAR_MM;
        let long_front_mm = short_front_mm + 100;
        assert!(long_front_mm - 12_000 < FORK_MM + mid_mm);
        let runs = [(LEFT, 0, short_front_mm, 0), (MID, 1, long_front_mm, 0)];
        let scene = bench(fan(vec![CAR, long]), 100, 1, &runs);
        assert_eq!(scene.branch_gap(0, 1).is_some(), related);
        assert_eq!(scene.branch_gap(1, 0), None);
    }
}

#[test]
fn leaders_side_by_side_are_ranked_by_speed_and_then_by_order() {
    // 左右两条互为镜像，投影位置相同。
    let front_mm = FORK_MM + CAR_MM + 2_000;
    for (speeds, first) in [([3_000, 1_000], 1), ([1_000, 3_000], 0), ([2_000; 2], 0)] {
        for reversed in [false, true] {
            let mut sides = [
                (LEFT, 0, front_mm, speeds[0]),
                (RIGHT, 0, front_mm, speeds[1]),
            ];
            if reversed {
                sides.reverse();
            }
            let expected = if speeds[0] == speeds[1] {
                0
            } else {
                usize::from(reversed) ^ first
            };
            let runs = [sides[0], sides[1], (MID, 0, 50_000, 5_000)];
            let mut scene = bench(fan(vec![CAR]), 100, 1, &runs);
            assert_eq!(scene.branch_gap(2, 0), scene.branch_gap(2, 1));
            scene.agrees_with_scan("并列");
            let read = scene.world.state.read_view();
            let car = scene.state(2);
            let body = read.body_of(&car).unwrap();
            let leader = read.nearest_leader(car.handle, body, 60_000).unwrap();
            assert_eq!(
                leader.vehicle, scene.cars[expected].vehicle,
                "{speeds:?} {reversed}"
            );
            let view = read
                .with_branch_leader(
                    car.handle,
                    (body.route, (&car).into(), car.length_mm),
                    60_000,
                    None,
                )
                .unwrap();
            assert_eq!(view, (leader.gap_mm, speeds[0].min(speeds[1])));
        }
    }
}

#[test]
fn vehicles_from_different_entrances_are_not_related() {
    // 两条入口各自分流，分支交叉汇入相邻两条边。
    let crossed = || {
        let routes: [Route; 4] = [
            &["a-in", "a-x", "x"],
            &["a-in", "a-y", "y"],
            &["b-in", "b-x", "x"],
            &["b-in", "b-y", "y"],
        ];
        let paths = routes.iter().flat_map(|route| {
            let key: &'static str = route[1];
            let names = match key {
                "a-x" => ["a-x-path", "a-x-join-path"],
                "a-y" => ["a-y-path", "a-y-join-path"],
                "b-x" => ["b-x-path", "b-x-join-path"],
                _ => ["b-y-path", "b-y-join-path"],
            };
            [
                path(names[0], &route[..2], &[]),
                path(names[1], &route[1..], &[]),
            ]
        });
        let (links, paths) = joined(paths.collect());
        // 相邻两条平行车道，换到另一条的弯道转过 `degrees` 再转回。
        let degrees = 40.0_f64;
        let arc_m = TURN_M * degrees.to_radians();
        let along_m = 2.0 * TURN_M * libm::sin(degrees.to_radians());
        let aside_m = 2.0 * TURN_M * (1.0 - libm::cos(degrees.to_radians()));
        let shift = |origin: [f64; 2], radius: f64| Curve {
            arcs: vec![(arc_m, radius), (arc_m, -radius)],
            ..Curve::straight(origin)
        };
        let lane = |origin: [f64; 2]| Curve::straight(origin);
        Network {
            roads: vec![
                ("a-in", -60.0, 0.0),
                ("b-in", -60.0, 0.0),
                ("a-x", 0.0, along_m),
                ("b-y", 0.0, along_m),
                ("a-y", 0.0, 2.0 * arc_m),
                ("b-x", 0.0, 2.0 * arc_m),
                ("x", along_m, along_m + 60.0),
                ("y", along_m, along_m + 60.0),
            ],
            links,
            turns: Vec::new(),
            paths,
            streams: Vec::new(),
            gap_ms: (8_000, 500),
            profiles: vec![CAR],
            parking: Vec::new(),
            curves: vec![
                ("a-y", shift([0.0, 0.0], TURN_M)),
                ("b-in", lane([0.0, aside_m])),
                ("b-y", lane([0.0, aside_m])),
                ("b-x", shift([0.0, aside_m], -TURN_M)),
                ("y", lane([along_m, aside_m])),
            ],
        }
    };
    let ax: Route = &["a-in", "a-x", "x"];
    let ay: Route = &["a-in", "a-y", "y"];
    let bx: Route = &["b-in", "b-x", "x"];
    let by: Route = &["b-in", "b-y", "y"];
    // 两条入口各一辆并排驶入；同一入口的两辆只有一种先后。
    for others in [
        [(ax, 0), (by, 0)],
        [(ay, 0), (ax, 5_000)],
        [(by, 4_000), (bx, 0)],
    ] {
        let mut finished = Vec::new();
        for reversed in [false, true] {
            let mut runs = others.map(|(route, ahead)| (route, 0, FORK_MM + 1_000 + ahead, 0));
            if reversed {
                runs.reverse();
            }
            let mut scene = bench(crossed(), 100, 1, &runs);
            let related = [scene.branch_gap(0, 1), scene.branch_gap(1, 0)];
            let same_entrance = others[0].0[0] == others[1].0[0];
            assert_eq!(
                related.iter().flatten().count(),
                usize::from(same_entrance),
                "{others:?}"
            );
            let mut order = Vec::new();
            for tick in 0..600 {
                for (car, run) in runs.iter().enumerate().take(2) {
                    if scene.completed(car) && !order.iter().any(|(other, _)| other == run) {
                        order.push((*run, tick));
                    }
                }
                scene.step_gently();
            }
            assert!(scene.all_completed(), "{others:?}");
            order.sort_unstable();
            finished.push(order);
        }
        assert_eq!(finished[0], finished[1], "{others:?}");
    }
}

/// 四个入口首尾相接：每个入口的直行长 2 m，右转汇入下一个入口的直行所驶入的出口。
fn ring(managed: bool) -> Network {
    const RADIUS_M: f64 = 5.0;
    const THROUGH_M: f64 = 2.0;
    let quarter_m = RADIUS_M * std::f64::consts::FRAC_PI_2;
    let keys: [[&'static str; 4]; 4] = [
        ["in-0", "thru-0", "right-0", "out-0"],
        ["in-1", "thru-1", "right-1", "out-1"],
        ["in-2", "thru-2", "right-2", "out-2"],
        ["in-3", "thru-3", "right-3", "out-3"],
    ];
    let (mut roads, mut turns, mut curves) = (Vec::new(), Vec::new(), Vec::new());
    for (at, [enter, through, right, exit]) in keys.into_iter().enumerate() {
        let heading = -std::f64::consts::FRAC_PI_2 * at as f64;
        let (sin, cos) = libm::sincos(heading);
        // 分流点在入口朝向上后退半个直行长度，右侧偏出使右转恰好接到下一个出口。
        let [back, aside] = [-THROUGH_M / 2.0, RADIUS_M - THROUGH_M / 2.0];
        let origin = [back * cos - aside * sin, back * sin + aside * cos];
        let from_here = |arcs| Curve {
            pivot: 0.0,
            origin,
            heading,
            arcs,
        };
        roads.extend([(enter, -60.0, 0.0), (exit, THROUGH_M, THROUGH_M + 60.0)]);
        turns.extend([(through, 0.0, THROUGH_M), (right, 0.0, quarter_m)]);
        curves.extend([
            (enter, from_here(Vec::new())),
            (through, from_here(Vec::new())),
            (exit, from_here(Vec::new())),
            (right, from_here(vec![(quarter_m, -RADIUS_M)])),
        ]);
    }
    let gates: &'static [u32] = if managed { &[0] } else { &[] };
    let paths: Vec<Path> = THROUGH
        .into_iter()
        .zip(["thru-0-path", "thru-1-path", "thru-2-path", "thru-3-path"])
        .chain(RIGHTS.into_iter().zip([
            "right-0-path",
            "right-1-path",
            "right-2-path",
            "right-3-path",
        ]))
        .map(|(edges, key)| path(key, edges, gates))
        .collect();
    let zones = ["merge-0", "merge-1", "merge-2", "merge-3"];
    let streams = if managed {
        let names = [
            ["thru-a", "right-a"],
            ["thru-b", "right-b"],
            ["thru-c", "right-c"],
            ["thru-d", "right-d"],
        ];
        (0..4)
            .flat_map(|at| {
                [
                    stream(
                        names[at][0],
                        paths[at].key,
                        zones[at],
                        ((1, 1.0), (2, 1.0)),
                        &[],
                    ),
                    stream(
                        names[at][1],
                        paths[4 + at].key,
                        zones[(at + 1) % 4],
                        ((1, 6.0), (2, 1.0)),
                        &[],
                    ),
                ]
            })
            .collect()
    } else {
        Vec::new()
    };
    Network {
        roads,
        links: Vec::new(),
        turns,
        paths,
        streams,
        gap_ms: (8_000, 500),
        profiles: vec![CAR],
        parking: Vec::new(),
        curves,
    }
}

const THROUGH: [Route; 4] = [
    &["in-0", "thru-0", "out-0"],
    &["in-1", "thru-1", "out-1"],
    &["in-2", "thru-2", "out-2"],
    &["in-3", "thru-3", "out-3"],
];
const RIGHTS: [Route; 4] = [
    &["in-0", "right-0", "out-1"],
    &["in-1", "right-1", "out-2"],
    &["in-2", "right-2", "out-3"],
    &["in-3", "right-3", "out-0"],
];

#[test]
fn a_managed_ring_of_merges_clears_and_an_unmanaged_one_may_wait() {
    let on = |routes: [Route; 4], front_mm| routes.map(|route| (route, 0, front_mm, 0));
    // 编制了冲突区：每个入口的右转车停在停止线，直行车紧跟在后。
    let queued: Vec<Run> = on(RIGHTS, STOP_MM)
        .into_iter()
        .chain(on(THROUGH, STOP_MM - CAR_MM - 2_100))
        .collect();
    let mut scene = bench(ring(true), 100, 1, &queued);
    assert!(scene.finishes());

    // 没有编制：右转车停在汇入点前，直行车的车头已经进入出口，各处间隙都为正而小于最小间距。
    let waiting: Vec<Run> = on(RIGHTS, FORK_MM + 7_650)
        .into_iter()
        .chain(on(THROUGH, FORK_MM + 2_100))
        .collect();
    let mut scene = bench(ring(false), 100, 1, &waiting);
    for _ in 0..300 {
        scene.agrees_with_scan("环形汇入");
        scene.step_gently();
    }
    for car in 0..4 {
        assert_eq!(scene.front_mm(car), FORK_MM + 7_650);
        assert_eq!(scene.front_mm(4 + car), FORK_MM + 2_100);
        let gap_mm = scene.branch_gap(4 + car, car).unwrap();
        assert!((1..2_000).contains(&gap_mm), "{gap_mm}");
    }
    let gone = scene.cars.remove(5);
    scene.world.despawn_vehicle(gone.vehicle).unwrap();
    assert!(scene.finishes());
}

#[test]
fn reachable_road_beyond_a_narrow_first_edge_governs_each_tick_in_both_directions() {
    let network = |wide| {
        compile_module(module_for_widths(
            fan(vec![CAR]),
            Some(2100),
            &[("left", 1900), ("left-on", wide)],
        ))
    };
    let normal = network(2100);
    let wide = network(3200);
    let relation = |revision, follower: Route, leader: Route| {
        Scene::install(revision, (), 100, 1).relation("in", follower[1], leader[1])[0]
    };
    for (follower, leader) in [(LEFT, MID), (MID, LEFT)] {
        let clearance = relation(Arc::clone(&wide), follower, leader);
        assert!(clearance > relation(Arc::clone(&normal), follower, leader));
        let at = FORK_MM + CAR_MM + clearance;
        // 首边窄于远处的支路。当前两车的路线都在下一处分叉前结束。
        for start in [FORK_MM - 5_000, at - 1, at, at + 1] {
            let mut scene = Scene::install(Arc::clone(&wide), (), 100, 1);
            scene.place((leader, 0, start, 0));
            scene.place((follower, 0, FORK_MM - 20_000, 0));
            let mut cold = reload(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
            // 快照只保存世界数据。两车都在途，按恢复后的在场顺序重建测试用里程表。
            cold.cars = cold
                .world
                .state
                .committed
                .live_order
                .iter()
                .zip(&scene.cars)
                .map(|(&vehicle, car)| Placed {
                    vehicle,
                    stations: car.stations.clone(),
                })
                .collect();
            assert_eq!(cold.cars.len(), 2);
            for _ in 0..500 {
                for run in [&mut scene, &mut cold] {
                    if run.completed(1) {
                        continue;
                    }
                    let expected =
                        (!run.completed(0) && run.front_mm(0) < at).then_some(run.cars[0].vehicle);
                    let state = &mut run.world.state;
                    state.ensure_current_occupancy().unwrap();
                    let read = state.read_view();
                    let car = read.vehicle_state(run.cars[1].vehicle).unwrap();
                    let nearest =
                        read.nearest_leader(car.handle, read.body_of(&car).unwrap(), 60_000);
                    assert_eq!(
                        nearest.map(|l| l.vehicle),
                        expected,
                        "{leader:?} {start} {}",
                        run.world.tick_index()
                    );
                }
                if scene.all_completed() {
                    break;
                }
                scene.step();
                cold.step();
                assert_eq!(scene.digest(), cold.digest());
            }
            assert!(scene.all_completed());
        }
    }
}
