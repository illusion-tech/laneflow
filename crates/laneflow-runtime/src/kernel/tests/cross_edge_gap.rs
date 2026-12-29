//! 授权终点之后的最小间距跨到下一条边时，由谁声明、谁等待（联合设计 §6.6 与 §6.11，#1859）。
//!
//! 里程都从入口道路起点算起：停止线在 60 m，路口内路段到 80 m，出口从 80 m 开始。车长 4.5 m。

use super::*;
use crate::kernel::handoff::execution::{ActiveRouteHandoff, HandoffProtection};
use crate::{DownstreamInterval, DownstreamRoutePoint};
use laneflow_static_contract::LaneEdgeOrdinal;

#[path = "cross_edge_gap/borrowed.rs"]
mod borrowed;
#[path = "cross_edge_gap/lifecycle.rs"]
pub(super) mod lifecycle;
#[path = "cross_edge_gap/stacking.rs"]
mod stacking;

pub(super) type Route = &'static [&'static str];
/// 一辆车：路线、车型、车头里程和速度。
pub(super) type Run = (Route, u32, u32, u32);
pub(super) type Bench = Scene<()>;

const EXIT_MM: u32 = 80_000;
/// 换道车的句柄，不对应场景中的车辆。
const CHANGER: VehicleHandle = VehicleHandle::new(31, 0);
const CROSS: Route = &["cross-in", "cross-turn", "cross-out"];

#[test]
fn clearance_follows_a_direct_maneuver_but_keeps_an_ordinary_branch() {
    let compile = |millimetres: u32, branch: bool| {
        let mut network = Network {
            roads: vec![
                ("a", -20., 0.),
                ("b", 0., 3.),
                ("c", 3., 3. + f64::from(millimetres) / 1000.),
                ("exit", 3. + f64::from(millimetres) / 1000., 30.),
                ("x", -20., 0.),
                ("y", 0., 30.),
            ],
            links: vec![("a", "b"), ("b", "c"), ("c", "exit"), ("x", "y")],
            turns: vec![],
            paths: vec![
                path("g-path", &["a", "b"], &[0]),
                Path {
                    length_mm: Some(3000),
                    ..path("p-path", &["b", "c"], &[])
                },
                path("h-path", &["c", "exit"], &[0]),
                path("x-path", &["x", "y"], &[0]),
            ],
            streams: vec![
                stream("g", "g-path", "joint", ((1, 0.5), (1, 1.)), &[]),
                stream("x", "x-path", "joint", ((1, 0.5), (1, 1.)), &["g"]),
            ],
            gap_ms: (8000, 500),
            profiles: vec![Profile {
                length_m: 5.,
                ..CAR
            }],
            parking: vec![],
            curves: vec![],
        };
        if branch {
            network.roads.push(("d", 3., 4.));
            network.links.extend([("b", "d"), ("d", "exit")]);
            network.paths.push(path("d-path", &["d", "exit"], &[0]));
        }
        let limits = CompileProfile::single_network_10k_stable_entities();
        let source = lfre::RoadEditingSourceWriter::new(&limits)
            .write(module(network))
            .unwrap();
        let input =
            lfre::RoadEditingModuleInput::try_new("held-approach.lfre", source.as_bytes(), None)
                .unwrap();
        let mut unit = CompilationUnitBuilder::new(limits);
        unit.add_road_editing_module(input).unwrap();
        Compiler::new().compile(unit.build().unwrap()).map(|_| ())
    };
    // G 到 H 净距 4000 = 清空 1000 + P 限长 3000。普通分支仍允许 5000。
    compile(1000, false).unwrap();
    for (mm, branch, missing) in [(999, false, 1), (1000, true, 2000)] {
        let error = compile(mm, branch).unwrap_err();
        assert!(
            format!("{error:?}").contains(&format!("missing={missing} mm")),
            "{error:?}"
        );
    }
}

pub(super) fn bench(network: Network, delta_ms: u64, workers: u32, cars: &[Run]) -> Bench {
    let profiles = network.profiles.clone();
    let mut scene = Scene::install_profiles(
        compile_module(module(network)),
        (),
        delta_ms,
        workers,
        &profiles,
    );
    for &car in cars {
        scene.place(car);
    }
    scene
}

impl Bench {
    pub(super) fn place(&mut self, (route, profile, front_mm, speed): Run) {
        let (input, stations) = self.input_on(route, profile, front_mm, speed);
        let vehicle = self
            .world
            .state
            .place_existing_active_vehicle(input)
            .unwrap();
        self.cars.push(Placed { vehicle, stations });
    }

    /// 车辆是否持有第一道 Gate 的预约。
    pub(super) fn holds(&self, car: usize) -> bool {
        self.world
            .conflict_reservation(self.cars[car].vehicle)
            .is_some_and(|held| held.admission_gate_hop() == 0)
    }

    pub(super) fn edge(&self, key: &str) -> LaneEdgeOrdinal {
        let stable = derive_canonical_stable_id_v1(EntityKind::LaneEdge, NAMESPACE, key).unwrap();
        self.world
            .revision()
            .identity()
            .ordinal(LaneEdgeId::from_untyped(stable))
            .unwrap()
    }

    /// 推进一步；任何车辆单拍降速都不得超过紧急减速度。
    pub(super) fn step_gently(&mut self) {
        let before: Vec<_> = (0..self.cars.len())
            .map(|car| (!self.completed(car)).then(|| self.speed_mm_s(car)))
            .collect();
        self.step();
        let delta_ms = self.world.config().fixed_delta_time_ms();
        let limit = u64::from(EMERGENCY_MM_S2) * delta_ms / 1_000 + 1;
        for (car, before) in before.into_iter().enumerate() {
            if let Some(before) = before
                && !self.completed(car)
            {
                let drop = u64::from(before.saturating_sub(self.speed_mm_s(car)));
                assert!(drop <= limit, "{car}: 单拍降速 {drop} mm/s");
            }
        }
    }

    /// 推进一步；车辆的行程还不得少于紧急制动的行程。它被截停在门前时，末速仍可能在减速度限值以内。
    fn step_in_time(&mut self, car: usize) {
        let delta_s = self.world.config().fixed_delta_time_ms() as f64 / 1_000.0;
        let decel = f64::from(EMERGENCY_MM_S2);
        let (from, speed) = (self.front_mm(car), f64::from(self.speed_mm_s(car)));
        self.step_gently();
        let braking_s = delta_s.min(speed / decel);
        let least = (speed - decel * braking_s / 2.0) * braking_s;
        let travel = f64::from(self.front_mm(car) - from);
        assert!(travel >= least - 2.0, "{from}: {travel} mm，少于 {least}");
    }

    /// 推进到车辆在停止线前停住。
    fn stops_in_time(&mut self, car: usize) {
        while self.speed_mm_s(car) > 0 {
            self.step_in_time(car);
        }
        assert!((STOP_MM - 2..=STOP_MM).contains(&self.front_mm(car)));
    }

    /// 推进到条件成立，返回经过的拍数。
    pub(super) fn until(
        &mut self,
        limit_ms: u64,
        mut done: impl FnMut(&mut Self) -> bool,
    ) -> Option<u64> {
        let ticks = limit_ms / self.world.config().fixed_delta_time_ms();
        (0..ticks).find(|_| {
            self.step_gently();
            done(self)
        })
    }

    pub(super) fn finishes(&mut self) -> bool {
        self.until(240_000, |scene| scene.all_completed()).is_some()
    }

    /// 从 `start_mm` 开始的换道保护是否会妨碍已获准的车辆。
    fn blocks(&mut self, edge: &str, start_mm: u32) -> bool {
        let protection = HandoffProtection {
            role: 2,
            edge: self.edge(edge),
            start_mm,
            end_mm: start_mm + 500,
        };
        let state = &mut self.world.state;
        state.ensure_current_occupancy().unwrap();
        state
            .step_workspace()
            .handoff_blocks_clearance(CHANGER, &[protection])
            .unwrap()
    }

    /// 车主已提交的下游声明：道路、起点、终点。
    fn claims(&self, car: usize) -> Vec<(LaneEdgeOrdinal, u32, u32)> {
        let mut rows = Vec::new();
        self.world
            .state
            .conflict_read()
            .for_each_committed_downstream(|owner, span, _| {
                if owner == self.cars[car].vehicle {
                    rows.push((span.edge(), span.start_mm(), span.end_mm()));
                }
            });
        rows
    }
}

/// 两条来路在路口出口汇入。S 走 own，来车走 side，出口通向下一道 Gate；cross 与 S 共用冲突区。
struct Merge {
    /// S 与来车的冲突段在路口内的结束里程（米）。
    own_m: f64,
    side_m: f64,
    /// 汇入点由 S 的后一道 Gate 管理时，它的冲突段在出口上的结束里程。
    later_m: Option<f64>,
    exit_m: f64,
    side: bool,
}

const OWN: Route = &["own-in", "own-turn", "exit", "far-turn", "far-out"];
const SIDE: Route = &["side-in", "side-turn", "exit", "far-turn", "far-out"];

impl Merge {
    fn network(self) -> Network {
        let Self {
            own_m,
            side_m,
            later_m,
            exit_m,
            side,
        } = self;
        let end = 20.0 + exit_m;
        let own: &[u32] = if later_m.is_some() { &[0, 1] } else { &[0] };
        let mut network = Network {
            roads: vec![
                ("own-in", -60.0, 0.0),
                ("exit", 20.0, end),
                ("cross-in", -60.0, 0.0),
                ("cross-out", 20.0, 60.0),
                ("far-out", end + 20.0, end + 60.0),
            ],
            links: Vec::new(),
            turns: vec![
                ("own-turn", 0.0, 20.0),
                ("cross-turn", 0.0, 20.0),
                ("far-turn", end, end + 20.0),
            ],
            paths: vec![
                path("own-path", &["own-in", "own-turn", "exit"], own),
                path("cross-path", CROSS, &[0]),
                path("far-path", &["exit", "far-turn", "far-out"], &[0]),
            ],
            streams: vec![
                stream("own", "own-path", "cross-zone", ((1, 8.0), (1, own_m)), &[]),
                stream(
                    "cross",
                    "cross-path",
                    "cross-zone",
                    ((1, 8.0), (1, 12.0)),
                    &[],
                ),
                stream(
                    "far",
                    "far-path",
                    "far-zone",
                    ((1, 8.0), (1, 12.0)),
                    &["cross-far"],
                ),
                stream(
                    "cross-far",
                    "cross-path",
                    "far-zone",
                    ((1, 13.0), (1, 16.0)),
                    &[],
                ),
            ],
            gap_ms: (8_000, 500),
            profiles: vec![CAR],
            parking: Vec::new(),
            curves: Vec::new(),
        };
        if side {
            network.roads.push(("side-in", -60.0, 0.0));
            network.turns.push(("side-turn", 0.0, 20.0));
            network
                .paths
                .push(path("side-path", &["side-in", "side-turn", "exit"], &[0]));
            network.streams.extend([
                stream(
                    "side-a",
                    "side-path",
                    "side-zone",
                    ((1, 2.0), (1, 6.0)),
                    &[],
                ),
                stream(
                    "side-b",
                    "side-path",
                    "side-zone",
                    ((1, 2.4), (1, side_m)),
                    &[],
                ),
            ]);
        }
        if let Some(later_m) = later_m {
            network.streams.extend([
                stream(
                    "own-merge",
                    "own-path",
                    "merge-zone",
                    ((2, 0.1), (2, later_m)),
                    &[],
                ),
                stream(
                    "side-merge",
                    "side-path",
                    "merge-zone",
                    ((1, 17.0), (2, later_m)),
                    &[],
                ),
            ]);
        }
        network
    }
}

/// S 的授权终点在出口之前 1 m；出口上的车队使来车的车尾停在出口起点之后 0.7 m。
fn held_by_a_queue() -> Network {
    Merge {
        own_m: 14.5,
        side_m: 16.4,
        later_m: Some(0.5),
        exit_m: 37.7,
        side: true,
    }
    .network()
}

/// 车队从出口末端的 Gate 前依次排开，队首让 cross 上的车辆。
fn queue(route: Route, exit_mm: u32) -> impl Iterator<Item = Run> {
    (0..)
        .map(move |at| EXIT_MM + exit_mm - at * (CAR_MM + MIN_GAP_MM))
        .take_while(move |front| *front > EXIT_MM + CAR_MM + MIN_GAP_MM + 1_000)
        .map(move |front| (route, 0, front, 0))
}

/// S 与来车的三种先后次序。cross 上的车辆离停止线 30 m，队首从第一拍起就不能获准。
fn orders(exit_mm: u32) -> [(&'static str, Vec<Run>); 3] {
    [
        ("S 先获准", (STOP_MM, 0), (48_000, 8_000)),
        ("来车先获准", (57_000, 3_000), (58_900, 8_000)),
        ("同一拍申请", (STOP_MM, 0), (59_800, 5_000)),
    ]
    .map(|(name, own, side)| {
        let cars = [
            (OWN, 0, own.0, own.1),
            (SIDE, 0, side.0, side.1),
            (CROSS, 0, 30_000, 0),
        ];
        (name, cars.into_iter().chain(queue(SIDE, exit_mm)).collect())
    })
}

#[test]
fn vehicles_from_both_approaches_clear_a_merge_behind_a_later_gate() {
    for (name, cars) in orders(37_700) {
        for delta_ms in [4, 100, 1_000] {
            let mut scene = bench(held_by_a_queue(), delta_ms, 1, &cars);
            let mut together = false;
            let done = scene.until(240_000, |scene| {
                together |= scene.holds(0) && scene.holds(1);
                scene.all_completed()
            });
            assert!(done.is_some(), "{name}，步长 {delta_ms} ms: 有车辆没有走完");
            assert!(!together, "{name}，步长 {delta_ms} ms: 两车同时持有预约");
        }
    }
}

#[test]
fn workers_restore_and_placement_order_do_not_change_the_outcome() {
    for (name, cars) in orders(37_700) {
        // 同一拍申请、名次又相同时按更新次序决定，不属于枚举次序无关的情形。
        compare_runs(name, held_by_a_queue, &cars, name != "同一拍申请");
    }
    let cars: Vec<Run> = [
        (LEFT, 1, STOP_MM, 0),
        (RIGHT, 0, STOP_MM - CAR_MM - 3_000, 0),
        (TO_LEFT, 1, 40_000, 5_000),
        (CROSS, 0, 25_000, 0),
    ]
    .into_iter()
    .chain(queue(TO_LEFT, 37_500))
    .collect();
    compare_runs("混合车型的跟入链", || chain(true, 6.5), &cars, true);
}

fn compare_runs(name: &str, network: impl Fn() -> Network, cars: &[Run], permute: bool) {
    let mut serial = bench(network(), 100, 1, cars);
    let mut pooled = bench(network(), 100, 4, cars);
    let mut reversed = permute.then(|| {
        let cars: Vec<Run> = cars.iter().rev().copied().collect();
        bench(network(), 100, 1, &cars)
    });
    let mut restored: Option<Bench> = None;
    for tick in 0..900 {
        serial.step();
        pooled.step();
        assert_eq!(serial.digest(), pooled.digest(), "{name}: {tick}");
        assert_eq!(
            serial.world.latest_conflict_decisions(),
            pooled.world.latest_conflict_decisions(),
            "{name}: {tick}"
        );
        assert_eq!(
            serial.world.latest_transition_events(),
            pooled.world.latest_transition_events(),
            "{name}: {tick}"
        );
        if let Some(other) = reversed.as_mut() {
            other.step();
            for car in 0..cars.len() {
                let twin = cars.len() - 1 - car;
                assert_eq!(serial.completed(car), other.completed(twin));
                if !serial.completed(car) {
                    assert_eq!(serial.holds(car), other.holds(twin), "{name}: {tick}");
                    assert_eq!(serial.front_mm(car), other.front_mm(twin), "{name}: {tick}");
                }
            }
        }
        if let Some(other) = restored.as_mut() {
            other.step();
            assert_eq!(serial.digest(), other.digest(), "{name}: {tick}");
        } else if serial.holds(0) {
            restored = Some(reload(&serial, &serial.world.capture_snapshot().unwrap()).unwrap());
        }
    }
    assert!(restored.is_some() && serial.all_completed(), "{name}");
}

/// 从快照恢复；恢复后再次保存的内容须与原快照相同。
pub(super) fn reload(
    scene: &Bench,
    snapshot: &crate::CapturedSnapshot,
) -> Result<Bench, crate::SnapshotRestoreError> {
    let restored = restore(scene, snapshot)?;
    assert_eq!(&restored.world.capture_snapshot().unwrap(), snapshot);
    Ok(restored)
}

/// 从快照恢复。有车辆走完或停好时，恢复会重排快照中的车辆编号，只能比较摘要。
fn restore(
    scene: &Bench,
    snapshot: &crate::CapturedSnapshot,
) -> Result<Bench, crate::SnapshotRestoreError> {
    let image = crate::restore_lfrs(
        &crate::encode_lfrs(snapshot),
        scene.world.revision(),
        scene.world.profiles().profile_set().clone(),
        scene.world.committed_source().clone(),
        scene.world.config(),
        ExecutionConfig::new(std::num::NonZeroU32::MIN),
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    )?;
    Ok(Scene {
        world: image.into_world(),
        layout: (),
        cars: Vec::new(),
    })
}

#[test]
fn an_approach_without_traffic_does_not_change_when_the_subject_runs() {
    let trace = |side| {
        let network = Merge {
            own_m: 14.5,
            side_m: 16.4,
            later_m: None,
            exit_m: 40.0,
            side,
        };
        let mut scene = bench(network.network(), 100, 1, &[(OWN, 0, 40_000, 5_000)]);
        let mut trace = Vec::new();
        while !scene.completed(0) {
            trace.push((scene.front_mm(0), scene.speed_mm_s(0), scene.holds(0)));
            scene.step();
        }
        assert!(trace.iter().any(|(.., held)| *held));
        trace
    };
    assert_eq!(trace(true), trace(false));
}

/// 间距段沿路线经过两条短边，只有第二条另有来路。
fn short_edges() -> Network {
    let mut network = Merge {
        own_m: 14.5,
        side_m: 16.4,
        later_m: None,
        exit_m: 40.0,
        side: true,
    }
    .network();
    // 两条短边接在 own-turn 之后，side 从第二条短边的起点进入。
    let shift = 1.5;
    for (key, start, end) in network.roads.iter_mut().chain(&mut network.turns) {
        match *key {
            "exit" | "far-turn" | "far-out" => {
                *start += shift;
                *end += shift;
            }
            "side-in" | "side-turn" => {
                *start += 0.8;
                *end += 0.8;
            }
            _ => {}
        }
    }
    network
        .turns
        .extend([("short-a", 20.0, 20.8), ("short-b", 20.8, 21.5)]);
    for path in &mut network.paths {
        match path.key {
            "own-path" => path.edges = &["own-in", "own-turn", "short-a", "short-b", "exit"],
            "side-path" => path.edges = &["side-in", "side-turn", "short-b", "exit"],
            _ => {}
        }
    }
    network
}

/// 从路线上一点起，间距段中须并入声明的部分：道路与长度。
fn spans(scene: &mut Bench, route: Route, from: (u32, u32), gap_mm: u32) -> Vec<(usize, u32)> {
    let (input, _) = scene.input_on(route, 0, 1_000, 0);
    let world = &scene.world.state;
    let mut found = Vec::new();
    world.compiled_route(input.route()).unwrap().visit_gap_span(
        world.binding.revision.traffic(),
        DownstreamRoutePoint::new(from.0, from.1, 0).unwrap(),
        gap_mm,
        |span| {
            assert_eq!(span.start_mm(), 0);
            let at = route.iter().position(|key| scene.edge(key) == span.edge());
            found.push((at.unwrap(), span.end_mm()));
        },
    );
    found
}

#[test]
fn only_the_part_on_later_edges_with_another_approach_is_claimed() {
    let merge = |side| Merge {
        own_m: 14.5,
        side_m: 16.4,
        later_m: None,
        exit_m: 40.0,
        side,
    };
    let mut scene = bench(merge(true).network(), 100, 1, &[]);
    let gap = MIN_GAP_MM;
    // 到边末恰为最小间距时不并入，少 1 mm 时并入 1 mm；恰在接缝时后一条边全部计入。
    assert_eq!(spans(&mut scene, OWN, (1, 18_000), gap), []);
    assert_eq!(spans(&mut scene, OWN, (1, 18_001), gap), [(2, 1)]);
    assert_eq!(spans(&mut scene, OWN, (1, 19_999), gap), [(2, 1_999)]);
    assert_eq!(spans(&mut scene, OWN, (2, 0), gap), [(2, 2_000)]);
    // 终点已在汇入边上时，留在该边上的间距由同边比较计入。
    assert_eq!(spans(&mut scene, OWN, (2, 1), gap), []);
    // 下一条边没有其他来路，或路线在此终止。
    assert_eq!(spans(&mut scene, OWN, (2, 39_000), gap), []);
    assert_eq!(spans(&mut scene, OWN, (4, 39_000), gap), []);
    let mut alone = bench(merge(false).network(), 100, 1, &[]);
    assert_eq!(spans(&mut alone, OWN, (1, 19_000), gap), []);

    let route: Route = &[
        "own-in", "own-turn", "short-a", "short-b", "exit", "far-turn", "far-out",
    ];
    let mut short = bench(short_edges(), 100, 1, &[]);
    assert_eq!(spans(&mut short, route, (1, 18_800), gap), []);
    assert_eq!(spans(&mut short, route, (1, 18_801), gap), [(3, 1)]);
    // 越过第二条短边后进入出口，出口只有这一条来路。
    assert_eq!(spans(&mut short, route, (1, 19_900), gap), [(3, 700)]);
    assert_eq!(spans(&mut short, route, (2, 0), gap), [(3, 700)]);
    assert_eq!(spans(&mut short, route, (3, 0), gap), [(3, 700)]);
    assert_eq!(spans(&mut short, route, (3, 1), gap), []);
}

#[test]
fn the_claimed_gap_is_not_extended_again() {
    let mut scene = bench(held_by_a_queue(), 100, 1, &[(OWN, 0, STOP_MM, 0)]);
    assert!(scene.until(10_000, |scene| scene.holds(0)).is_some());
    let (turn, exit) = (scene.edge("own-turn"), scene.edge("exit"));
    let mut expected = vec![(turn, 0, 19_000), (exit, 0, 1_000)];
    expected.sort_unstable();
    assert_eq!(scene.claims(0), expected);
    let read = scene.world.state.conflict_read();
    let blocked = |edge, start| {
        let other = VehicleHandle::new(31, 0);
        let interval = DownstreamInterval::new(edge, start, start + 500).unwrap();
        read.committed_downstream_conflicts(interval, other, 0)
    };
    assert!(blocked(exit, 999) && !blocked(exit, 1_000));
}

#[test]
fn a_vehicle_that_stops_short_of_the_merge_still_waits_for_the_other() {
    let network = Merge {
        own_m: 14.5,
        side_m: 14.5,
        later_m: None,
        exit_m: 40.0,
        side: true,
    };
    let cars = [(OWN, 0, STOP_MM, 0), (SIDE, 0, STOP_MM, 0)];
    let mut scene = bench(network.network(), 100, 1, &cars);
    let mut waited = false;
    let done = scene.until(120_000, |scene| {
        assert!(!(scene.holds(0) && scene.holds(1)));
        waited |= scene.holds(0) != scene.holds(1);
        scene.all_completed()
    });
    assert!(done.is_some() && waited);
}

#[test]
fn a_follower_waits_for_the_claim_its_leader_holds_behind_the_later_gate() {
    let network = Merge {
        own_m: 14.5,
        side_m: 16.4,
        later_m: Some(8.0),
        exit_m: 40.0,
        side: true,
    };
    let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, behind(STOP_MM), 0)];
    let mut scene = bench(network.network(), 100, 1, &cars);
    let done = scene.until(120_000, |scene| {
        let leader = scene
            .world
            .conflict_reservation(scene.cars[0].vehicle)
            .map(|held| held.admission_gate_hop());
        assert!(!(leader == Some(1) && scene.granted(1)));
        scene.all_completed()
    });
    assert!(done.is_some());
}

/// 出口在末端的 Gate 之后分叉到 left 与 right；left 可以另有来路，由这道 Gate 管理汇入，并通向
/// 再下一道 Gate。
struct Fork {
    /// 冲突段的终点：路口内路段或出口上的里程（米）。
    own: (u32, f64),
    exit_m: f64,
    left_m: f64,
    side: bool,
    min_gaps_m: Vec<f64>,
}

const LEFT: Route = &["own-in", "own-turn", "exit", "left", "far-turn", "far-out"];
const RIGHT: Route = &["own-in", "own-turn", "exit", "right"];
const TO_LEFT: Route = &["side-in", "side-turn", "left", "far-turn", "far-out"];

impl Fork {
    fn network(self) -> Network {
        let Self {
            own,
            exit_m,
            left_m,
            side,
            min_gaps_m,
        } = self;
        let fork = 20.0 + exit_m;
        let end = fork + left_m;
        let mut network = Network {
            roads: vec![
                ("own-in", -60.0, 0.0),
                ("exit", 20.0, fork),
                ("left", fork, end),
                ("right", fork, fork + 60.0),
                ("cross-in", -60.0, 0.0),
                ("cross-out", 20.0, 60.0),
                ("far-out", end + 20.0, end + 60.0),
            ],
            links: vec![("exit", "left"), ("exit", "right")],
            turns: vec![
                ("own-turn", 0.0, 20.0),
                ("cross-turn", 0.0, 20.0),
                ("far-turn", end, end + 20.0),
            ],
            paths: vec![
                path("own-path", &["own-in", "own-turn", "exit"], &[0]),
                path("cross-path", CROSS, &[0]),
                path("left-path", &["exit", "left"], &[0]),
                path("right-path", &["exit", "right"], &[0]),
                path("far-path", &["left", "far-turn", "far-out"], &[0]),
            ],
            streams: vec![
                stream("own", "own-path", "cross-zone", ((1, 8.0), own), &[]),
                stream(
                    "cross",
                    "cross-path",
                    "cross-zone",
                    ((1, 8.0), (1, 12.0)),
                    &[],
                ),
                stream(
                    "far",
                    "far-path",
                    "far-zone",
                    ((1, 8.0), (1, 12.0)),
                    &["cross-far"],
                ),
                stream(
                    "cross-far",
                    "cross-path",
                    "far-zone",
                    ((1, 13.0), (1, 16.0)),
                    &[],
                ),
            ],
            gap_ms: (8_000, 500),
            profiles: with_gaps(&min_gaps_m),
            parking: vec![("left", 20.0), ("right", 20.0)],
            curves: ["left", "far-turn", "far-out", "side-in", "side-turn"]
                .map(|key| (key, Curve::turn(fork, TURN_M)))
                .to_vec(),
        };
        if side {
            network.roads.push(("side-in", fork - 80.0, fork - 20.0));
            network.turns.push(("side-turn", fork - 20.0, fork));
            network
                .paths
                .push(path("side-path", &["side-in", "side-turn", "left"], &[0]));
            network.streams.extend([
                stream(
                    "side-a",
                    "side-path",
                    "side-zone",
                    ((1, 2.0), (1, 6.0)),
                    &[],
                ),
                stream(
                    "side-b",
                    "side-path",
                    "side-zone",
                    ((1, 2.4), (1, 16.4)),
                    &[],
                ),
                stream(
                    "side-merge",
                    "side-path",
                    "merge-zone",
                    ((1, 17.0), (2, 0.5)),
                    &[],
                ),
                stream(
                    "left-merge",
                    "left-path",
                    "merge-zone",
                    ((1, 0.1), (1, 0.5)),
                    &[],
                ),
            ]);
        }
        network
    }
}

/// 两辆车的跟入链。`exit_m` 为 6.5 m 时，间距都是 2 m 的后车授权终点在分叉之前约 1 m。
fn chain(side: bool, exit_m: f64) -> Network {
    Fork {
        own: (1, 14.5),
        exit_m,
        left_m: 37.5,
        side,
        min_gaps_m: vec![2.0, 3.0],
    }
    .network()
}

/// 后车获准时前车是否仍持有预约，即后车是否跟入。
fn joins(network: Network, head: (Route, u32), tail: (Route, u32)) -> bool {
    let cars = [
        (head.0, head.1, STOP_MM, 0),
        (tail.0, tail.1, STOP_MM - CAR_MM - 3_000, 0),
    ];
    let mut scene = bench(network, 100, 1, &cars);
    let mut joined = false;
    assert!(
        scene
            .until(60_000, |scene| {
                joined |= scene.holds(0) && scene.holds(1);
                scene.world.capture_snapshot().unwrap();
                scene.holds(1)
            })
            .is_some()
    );
    assert!(scene.finishes());
    joined
}

#[test]
fn a_follower_joins_only_when_its_claim_covers_the_gap_of_the_head() {
    // 间距相同，分支不同。
    for (name, side, head, tail, expected) in [
        ("只有链首的分支另有来路", true, LEFT, RIGHT, false),
        ("只有候选的分支另有来路", true, RIGHT, LEFT, true),
        ("两车驶入同一分支", true, LEFT, LEFT, true),
        ("两条分支都没有其他来路", false, LEFT, RIGHT, true),
    ] {
        assert_eq!(
            joins(chain(side, 6.5), (head, 0), (tail, 0)),
            expected,
            "{name}"
        );
    }
    // 分支相同，间距不同。后车的授权终点是冲突段终点加两个车长与后车间距。
    for to_seam_m in [2.5, 1.5] {
        for (head, tail, tail_gap_m, expected) in [(1, 0, 2.0, false), (0, 1, 3.0, true)] {
            let exit_m = 14.5 + 9.0 + tail_gap_m + to_seam_m - 20.0;
            assert_eq!(
                joins(chain(true, exit_m), (LEFT, head), (LEFT, tail)),
                expected,
                "到接缝 {to_seam_m} m，链首车型 {head}"
            );
        }
    }
}

#[test]
fn a_follower_refused_for_the_head_and_side_traffic_all_clear() {
    // 来车停在 left 起点之后，车尾离起点 0.5 m，链首到不了后车所需的位置。
    for side in [(STOP_MM, 0), (40_000, 5_000), (55_000, 5_000)] {
        for tail in [(behind(STOP_MM), 0), (30_000, 8_000)] {
            let cars: Vec<Run> = [
                (LEFT, 0, STOP_MM, 0),
                (RIGHT, 0, tail.0, tail.1),
                (TO_LEFT, 0, side.0, side.1),
                (CROSS, 0, 25_000, 0),
            ]
            .into_iter()
            // 来车路线上 left 同样从 80 m 开始。
            .chain(queue(TO_LEFT, 37_500))
            .collect();
            let mut scene = bench(chain(true, 6.5), 100, 1, &cars);
            assert!(
                scene.finishes(),
                "来车 {side:?}，后车 {tail:?}: 有车辆没有走完"
            );
        }
    }
}

/// `vehicle` 正在换道，保护落在 `edge` 上从 `start_mm` 开始的 0.5 m。
fn change_on(vehicle: VehicleHandle, edge: LaneEdgeOrdinal, start_mm: u32) -> ActiveRouteHandoff {
    ActiveRouteHandoff {
        vehicle,
        source_index: 0,
        trajectory_version: 0,
        station_window_mm: [0; 2],
        rear_stations_mm: [0; 2],
        admitted_speed_bits: 0,
        tracks: 0,
        sweep: 0,
        rear_travel_um: 0,
        front_handed_off: false,
        acquired_tick: 1,
        protections: vec![HandoffProtection {
            role: 2,
            edge,
            start_mm,
            end_mm: start_mm + 500,
        }],
    }
}

/// 换道保护恰在所需位置之后须留出的间距处时允许，少 1 mm 时拒绝。先授权后换道与先换道后授权
/// 用同一判断。
fn check_protection(scene: &mut Bench, edge: &str, first_allowed_mm: u32) {
    assert!(scene.world.state.committed.handoffs.is_empty());
    assert_eq!(scene.world.state.conflict_platoons_valid(), Ok(true));
    for (start_mm, blocked) in [(first_allowed_mm, false), (first_allowed_mm - 1, true)] {
        assert_eq!(scene.blocks(edge, start_mm), blocked, "{edge} {start_mm}");
        let change = change_on(CHANGER, scene.edge(edge), start_mm);
        let state = &mut scene.world.state;
        state.committed.handoffs.push(change);
        assert_eq!(
            state.conflict_platoons_valid(),
            Ok(!blocked),
            "{edge} {start_mm}"
        );
        state.committed.handoffs.clear();
    }
}

#[test]
fn a_lane_change_leaves_the_gap_beyond_the_required_position() {
    let single = |own_m, side| {
        let network = Merge {
            own_m,
            side_m: 16.4,
            later_m: None,
            exit_m: 40.0,
            side,
        };
        let mut scene = bench(network.network(), 100, 1, &[(OWN, 0, STOP_MM, 0)]);
        assert!(scene.until(10_000, |scene| scene.holds(0)).is_some());
        scene
    };
    // 所需位置在路口内 14.5 m 与 19 m 处；后一种跨到出口，不论出口有没有其他来路。
    check_protection(&mut single(10.0, true), "own-turn", 16_500);
    check_protection(&mut single(14.5, true), "exit", 1_000);
    check_protection(&mut single(14.5, false), "exit", 1_000);

    // 叠放间距：链首 3.01 m，后车 2.006 m。所需位置在出口末端之前 0.994 m，链首随后驶入 left。
    let cars = [
        (LEFT, 1, STOP_MM, 0),
        (RIGHT, 0, STOP_MM - CAR_MM - 3_000, 0),
    ];
    let mut scene = bench(chain(false, 6.5), 100, 1, &cars);
    assert!(
        scene
            .until(10_000, |scene| scene.holds(0) && scene.holds(1))
            .is_some()
    );
    check_protection(&mut scene, "left", 2_016);
    // 后车只须前进到单车的终点，它自己的间距不到分叉处。
    assert!(!scene.blocks("right", 0));
    // 链首释放自己的预约后，仍为后车负有义务。
    assert!(scene.until(10_000, |scene| !scene.holds(0)).is_some());
    assert!(scene.holds(1) && scene.front_mm(0) < 85_506);
    check_protection(&mut scene, "left", 2_016);
    // 链首越过所需位置后，不再限制 left 上的换道。
    assert!(
        scene
            .until(10_000, |scene| scene.front_mm(0) > 85_506)
            .is_some()
    );
    assert!(scene.holds(1) && !scene.blocks("left", 0));
}

#[test]
fn vehicles_held_back_by_the_claimed_gap_stop_in_time() {
    for delta_ms in [100, 1_000] {
        // 间距段与来车的声明重叠；间距段覆盖不成立，后车不能跟入。没有间距段时，两种情形的后到一方都
        // 不停车。
        let merging = [(OWN, 0, STOP_MM, 0), (SIDE, 0, 45_000, 5_000)];
        let following = [(LEFT, 0, STOP_MM, 0), (RIGHT, 0, 40_000, 6_000)];
        for (network, cars) in [(held_by_a_queue(), merging), (chain(true, 6.5), following)] {
            let mut scene = bench(network, delta_ms, 1, &cars);
            scene.step_gently();
            assert!(scene.holds(0));
            scene.stops_in_time(1);
            assert!(!scene.holds(1));
        }
    }
}

#[test]
fn a_refused_follower_keeps_braking_after_the_cars_ahead_release() {
    // 前车释放预约时仍占着后车所需的空间。后车从不同位置驶来，每拍的行程都不得少于紧急制动的行程。
    let mut waited = 0;
    for front_mm in (20_000..36_000).step_by(1_000) {
        for heads in [&[STOP_MM][..], &[STOP_MM, STOP_MM - CAR_MM - 3_000]] {
            let cars: Vec<Run> = heads
                .iter()
                .map(|&head| (LEFT, 0, head, 0))
                .chain([(RIGHT, 0, front_mm, 8_000)])
                .collect();
            let car = heads.len();
            let mut scene = bench(chain(true, 6.5), 100, 1, &cars);
            let mut released = false;
            for _ in 0..600 {
                if scene.holds(car) {
                    break;
                }
                scene.step_in_time(car);
                released |=
                    (0..car).all(|head| !scene.holds(head)) && scene.front_mm(car) < STOP_MM;
            }
            assert!(scene.holds(car), "{front_mm}: 后车没有获准");
            waited += usize::from(released);
        }
    }
    assert!(waited > 0);
}

#[test]
fn a_follower_brakes_for_the_change_that_blocks_the_head_of_its_chain() {
    // 链首的叠放间距 3.01 m，所需位置在出口末端之前 0.994 m；后车正接近停止线，跟入后驶向另一分支。
    for (front_mm, speed, may_change) in [(STOP_MM - 14_000, 8_000, false), (30_000, 8_000, true)] {
        let cars = [
            (LEFT, 1, STOP_MM, 0),
            (RIGHT, 0, front_mm, speed),
            (CROSS, 0, 20_000, 0),
        ];
        let mut scene = bench(chain(false, 6.5), 100, 1, &cars);
        assert!(scene.until(1_000, |scene| scene.holds(0)).is_some());
        let [follower, changer] = [1, 2].map(|car| scene.cars[car].vehicle);
        let left = scene.edge("left");
        for (start_mm, blocked) in [(2_016, false), (2_015, true)] {
            let change = change_on(changer, left, start_mm);
            let state = &mut scene.world.state;
            state.ensure_current_occupancy().unwrap();
            assert_eq!(
                state
                    .step_workspace()
                    .handoff_cuts_off_approach(changer, &change.protections),
                Ok(blocked && !may_change),
                "{front_mm} {start_mm}"
            );
            state.committed.handoffs.push(change);
            let read = state.read_view();
            assert_eq!(
                read.conflict_storage_blocks_approach(
                    read.vehicle_state(follower).unwrap(),
                    0,
                    read.conflict_read(),
                    true,
                    Default::default(),
                ),
                Ok(blocked),
                "{front_mm} {start_mm}"
            );
            state.committed.handoffs.clear();
        }
    }
}

#[test]
fn a_waiting_vehicle_the_change_holds_back_does_not_count_as_granted() {
    let network = Merge {
        own_m: 14.5,
        side_m: 16.4,
        later_m: None,
        exit_m: 40.0,
        side: false,
    }
    .network();
    let cars = [(OWN, 0, STOP_MM, 0), (CROSS, 0, 20_000, 0)];
    let mut scene = bench(network, 100, 1, &cars);
    let [subject, changer] = [0, 1].map(|car| scene.cars[car].vehicle);
    let exit = scene.edge("exit");
    let state = &mut scene.world.state;
    state.ensure_current_occupancy().unwrap();
    state.ensure_spawn_contenders().unwrap();
    // 新车的准入按同一判断重放已有车辆的申请；占不上的车不挡新车。
    for (start_mm, granted) in [(1_000, true), (999, false)] {
        state
            .committed
            .handoffs
            .push(change_on(changer, exit, start_mm));
        let grants = state
            .read_complete(|state| state.read_view().granted_requests(&[], None))
            .unwrap()
            .unwrap();
        assert_eq!(grants.contains(&(subject, 0)), granted, "{start_mm}");
        state.committed.handoffs.clear();
    }
}
