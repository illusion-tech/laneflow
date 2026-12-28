//! 腾让义务随预约保存（联合设计 §6.11，#1898）。
//!
//! 除另行说明外，里程与 `stacking.rs` 相同：停止线在 60 m，冲突段止于 70 m，出口从 80 m 开始。

use super::*;
use crate::admin::snapshot::CapturedClearingDuty;
use crate::kernel::conflict::ClearingDuty;
use crate::{
    CapturedSnapshot, CutoverTransactionLimits, LeaveParkingTarget, ParkingTarget,
    SnapshotRestoreError, VirtualExitAnchorSelector,
};

/// 由测试自己记下的全部腾让义务。每一步都与运行时保存的逐项比较。
struct Books {
    clear_mm: u32,
    open: Vec<(usize, Granted)>,
}

impl Books {
    fn new(clear_mm: u32) -> Self {
        Self {
            clear_mm,
            open: Vec::new(),
        }
    }

    /// 走一步，记下本拍过门的预约各计入了哪些车辆，再删去已结束的各项。返回本拍新记下的预约。
    fn step(&mut self, scene: &mut Bench) -> Vec<usize> {
        let cars = 0..scene.cars.len();
        let lanes: Vec<_> = cars.clone().map(|car| scene.on_lane(car)).collect();
        let held: Vec<_> = cars.clone().map(|car| scene.holds(car)).collect();
        scene.step();
        let new: Vec<usize> = cars.filter(|&car| !held[car] && scene.holds(car)).collect();
        for &car in &new {
            self.open
                .push((car, scene.counts(car, self.clear_mm, &lanes)));
        }
        self.check(scene);
        new
    }

    /// 移除一辆车，它自己的预约和各项义务同时结束。
    fn remove(&mut self, scene: &mut Bench, car: usize) {
        let vehicle = scene.cars[car].vehicle;
        scene.world.despawn_vehicle(vehicle).unwrap();
        self.open.retain(|(owner, _)| *owner != car);
        for (_, granted) in &mut self.open {
            granted.members.retain(|&(member, _)| member != car);
        }
        self.check(scene);
    }

    fn check(&mut self, scene: &Bench) {
        self.open.retain(|(owner, _)| scene.holds(*owner));
        let mut total = 0;
        for (owner, granted) in &mut self.open {
            granted.settle(scene);
            assert_eq!(scene.owed_to(*owner), granted.members[1..], "{owner}");
            total += granted.members.len() - 1;
        }
        // 没有过门的授权、已释放的预约和测试没有记下的车辆，都不留下义务。
        assert_eq!(scene.duties().len(), total);
    }

    /// 仍须为多少份预约腾让。
    fn owes(&self, car: usize) -> usize {
        let owes = |(_, granted): &&(usize, Granted)| {
            granted.members[1..]
                .iter()
                .any(|&(member, _)| member == car)
        };
        self.open.iter().filter(owes).count()
    }
}

impl Bench {
    fn duties(&self) -> &[ClearingDuty] {
        self.world.state.conflict_read().duties()
    }

    /// 保存并恢复，再各走一步，状态、决定和事件相同。
    fn survives_restore(&mut self, name: &str) {
        let snapshot = self.world.capture_snapshot().expect(name);
        let mut restored = restore(self, &snapshot).expect(name);
        assert_eq!(self.digest(), restored.digest(), "{name}");
        self.step();
        restored.step();
        assert_eq!(self.digest(), restored.digest(), "{name}");
        let [left, right] = [&self.world, &restored.world];
        assert_eq!(
            left.latest_conflict_decisions(),
            right.latest_conflict_decisions(),
            "{name}"
        );
        assert_eq!(
            left.latest_transition_events(),
            right.latest_transition_events(),
            "{name}"
        );
    }

    /// 所有车辆的速度改为 `speed`。
    fn cruise(&mut self, speed: u32) {
        for car in 0..self.cars.len() {
            self.edit(car, |row| row.speed_mm_s = speed);
        }
    }

    /// 驶到已预约的停车入口并停好。
    fn parks(&mut self, car: usize) {
        let vehicle = self.cars[car].vehicle;
        let target = ParkingTarget::VirtualPool(FACILITY);
        let arrived = |scene: &mut Bench| scene.world.parking_arrived(vehicle, target);
        assert!(self.until(20_000, arrived).is_some());
        self.world.park_vehicle(vehicle, target).unwrap();
    }

    /// 改走 `route`，车辆所在的边是新路线的第 `cursor` 条，在 `road` 的第一个入口停车。里程仍从原路线起点算起。
    fn rebinds_at(
        &mut self,
        car: usize,
        route: Route,
        cursor: u32,
        (road, hop): (&str, u32),
    ) -> Result<(), ParkingError> {
        let state = self.state(car);
        let new_route = self.route(route);
        let edge = self.edge(road);
        let revision = self.world.revision();
        let facility = revision
            .traffic()
            .relations()
            .parking_facility(FACILITY)
            .unwrap();
        let entries = facility.virtual_entries();
        let at = entries
            .iter()
            .position(|entry| entry.lane_edge() == edge)
            .unwrap();
        let target = RebindParkingTarget::VirtualPool {
            facility: FACILITY,
            new_route: new_route.0,
            new_current_route_occurrence: cursor,
            new_entry_anchor: VirtualEntryAnchorSelector::from_raw(at as u32),
            new_entry_route_occurrence: hop,
        };
        let vehicle = self.cars[car].vehicle;
        self.world.rebind_parking_route(vehicle, target)?;
        let old_mm = self.cars[car].stations[state.route_edge_index as usize];
        let new_mm = new_route.1[cursor as usize];
        self.cars[car].stations = new_route
            .1
            .iter()
            .map(|at| (at + old_mm).saturating_sub(new_mm))
            .collect();
        Ok(())
    }
}

/// 候选停在停止线，前方两辆车都计入：各自的所需位置是 `near_mm` 和 `far_mm`。
struct Three {
    near_mm: u32,
    far_mm: u32,
}

impl Three {
    fn new(delta_ms: u64) -> Self {
        let near_mm = stacked_mm(gap(delta_ms));
        Self {
            near_mm,
            far_mm: near_mm + gap(delta_ms) + CAR_MM,
        }
    }

    fn cars(&self) -> [Run; 3] {
        [
            (OWN, 0, STOP_MM, 0),
            (OWN, 0, self.near_mm - 1_500, 1_000),
            (OWN, 0, self.far_mm - 800, 1_000),
        ]
    }

    fn scene(&self, network: Network, delta_ms: u64) -> Bench {
        let mut scene = bench(network, delta_ms, 1, &self.cars());
        scene.step_gently();
        self.check(&scene);
        scene
    }

    fn check(&self, scene: &Bench) {
        assert_eq!(scene.endpoint_mm(0), Some(self.far_mm));
        assert_eq!(scene.owed_to(0), [(1, self.near_mm), (2, self.far_mm)]);
    }
}

#[test]
fn the_duties_of_every_reservation_match_the_vehicles_counted_when_it_was_granted() {
    // 两条来路上随机的车队：跟入链、已释放预约的前车、从侧路驶入的前车和中途移除的车辆。
    let lengths_m = [4.5, 4.0, 8.0];
    let mut draw = super::super::super::diverging::Draw(1_898);
    // 计入两辆以上；计入了跟入链成员、不持有预约的本路前车、侧路来车；移除了仍有义务的车。
    let mut seen = [0_usize; 5];
    for clear_mm in [70_000, 75_500, 79_500] {
        let profiles = lengths_m.map(|length_m| Profile { length_m, ..CAR });
        let network = compile_module(module(joining(clear_mm, &profiles)));
        for round in 0..24 {
            let mut scene = Scene::install_profiles(Arc::clone(&network), (), 100, 1, &profiles);
            let mut books = Books::new(clear_mm);
            // 由前向后放入。
            let mut front_mm = 100_000 + draw.next(5_000);
            while front_mm > 20_000 {
                let profile = draw.next(3);
                let length_mm = (lengths_m[profile as usize] * 1_000.0) as u32;
                // 车身在通行段内的车辆须已持有预约，不能直接放入。
                if (STOP_MM + 1..clear_mm + length_mm).contains(&front_mm) {
                    front_mm = STOP_MM;
                }
                let side = front_mm > EXIT_MM && draw.next(3) == 0;
                let route = if side { SIDE } else { OWN };
                scene.place((route, profile, front_mm, 1_000 + draw.next(4_000)));
                front_mm = front_mm.saturating_sub(length_mm + MIN_GAP_MM + draw.next(1_500));
            }
            for tick in 0..250 {
                if (0..scene.cars.len())
                    .any(|car| !scene.completed(car) && scene.front_mm(car) > 130_000)
                {
                    break;
                }
                let held: Vec<_> = (0..scene.cars.len()).map(|car| scene.holds(car)).collect();
                for car in books.step(&mut scene) {
                    let owed = scene.owed_to(car);
                    seen[0] += usize::from(owed.len() > 1);
                    for (member, _) in owed {
                        let edges = scene.world.state.route_edges(scene.state(member).route);
                        let own = edges.unwrap()[0] == scene.edge("own-in");
                        let kind = match (own, held[member]) {
                            (false, _) => 3,
                            (true, false) => 2,
                            (true, true) => 1,
                        };
                        seen[kind] += 1;
                    }
                }
                let duties = scene.duties();
                if !duties.is_empty() && draw.next(12) == 0 {
                    let vehicle = duties[draw.next(duties.len() as u32) as usize].vehicle;
                    let car = scene
                        .cars
                        .iter()
                        .position(|car| car.vehicle == vehicle)
                        .unwrap();
                    // 其余车辆由 0 号车所走的车道辨认。
                    if car != 0 {
                        books.remove(&mut scene, car);
                        seen[4] += 1;
                    }
                }
                if tick % 5 == 0 && !scene.duties().is_empty() {
                    let snapshot = scene.world.capture_snapshot().unwrap();
                    let restored = restore(&scene, &snapshot).unwrap();
                    assert_eq!(
                        scene.digest(),
                        restored.digest(),
                        "{clear_mm} {round} {tick}"
                    );
                }
            }
        }
    }
    assert!(seen.iter().all(|count| *count > 15), "{seen:?}");
}

#[test]
fn a_vehicle_may_owe_room_to_several_reservations_at_once() {
    // 同一通行段内的车队，每辆后车获准时都计入全部前车；各项义务分别兑现。
    let tight = Profile {
        min_gap_m: 0.5,
        ..CAR
    };
    let clear_mm = 79_500;
    let mut scene = bench(street(clear_mm, FAR_MM, &[], &[tight]), 100, 1, &[]);
    let mut books = Books::new(clear_mm);
    let (mut most, mut counted) = (0, 0);
    for car in 0..8 {
        // 前车让出位置以后，下一辆以相同的速度驶到停止线。
        while car > 0 && scene.front_mm(car - 1) < STOP_MM + CAR_MM + 520 {
            scene.cruise(8_000);
            books.step(&mut scene);
        }
        scene.cruise(8_000);
        scene.place((OWN, 0, STOP_MM, 8_000));
        assert_eq!(books.step(&mut scene), [car]);
        assert_eq!(scene.owed_to(car).len(), car);
        counted += car;
        most = most.max(books.owes(0));
        let snapshot = scene.world.capture_snapshot().unwrap();
        reload(&scene, &snapshot).unwrap();
    }
    assert!(most >= 4 && counted == 28, "{most} {counted}");
    while !scene.duties().is_empty() {
        books.step(&mut scene);
    }
    assert!(scene.until(60_000, |scene| scene.all_completed()).is_some());
}

#[test]
fn a_farther_vehicle_may_arrive_in_the_tick_that_grants() {
    // 最远一辆在过门当拍到位，只有它的义务结束，授权终点不变。
    let three = Three::new(100);
    let mut cars = three.cars();
    cars[2].2 = three.far_mm - 50;
    let mut scene = bench(street(CLEAR_MM, FAR_MM, &[], &[CAR]), 100, 1, &cars);
    scene.step_gently();
    assert!(scene.front_mm(2) >= three.far_mm);
    assert_eq!(scene.endpoint_mm(0), Some(three.far_mm));
    assert_eq!(scene.owed_to(0), [(1, three.near_mm)]);
    scene.survives_restore("最远一辆已到位");
}

#[test]
fn a_duty_ends_with_arrival_or_removal_or_the_release_of_the_reservation() {
    let three = Three::new(100);
    let Three { near_mm, far_mm } = three;
    let stops_mm = [near_mm - 1, far_mm - 1, far_mm];
    let install = || three.scene(street(CLEAR_MM, FAR_MM, &stops_mm, &[CAR]), 100);
    // 较近的一辆到位，更远的义务同时结束。
    let mut scene = install();
    scene.stand(2, far_mm - 3);
    scene.stand(1, near_mm);
    assert!(scene.owed_to(0).is_empty() && scene.holds(0));
    // 较远的一辆到位，较近的仍在。
    let mut scene = install();
    scene.stand(2, far_mm);
    assert_eq!(scene.owed_to(0), [(1, near_mm)]);
    // 中间的一辆被移除，更远的所需位置不变。
    let mut scene = install();
    scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
    assert_eq!(scene.owed_to(0), [(2, far_mm)]);
    assert!(!scene.reserves(2, 2, far_mm - 1 - EXIT_MM));
    assert!(scene.reserves(2, 2, far_mm - EXIT_MM));
    scene.survives_restore("中间的一辆被移除");
    // 受益的预约释放以后，停在哪里都可以。
    let mut scene = install();
    assert!(!scene.reserves(1, 2, near_mm - 1 - EXIT_MM));
    scene.world.despawn_vehicle(scene.cars[0].vehicle).unwrap();
    assert!(scene.duties().is_empty());
    assert!(scene.reserves(1, 2, near_mm - 1 - EXIT_MM));
    scene.survives_restore("受益的预约释放");
}

#[test]
fn a_member_that_released_its_own_reservation_still_owes_room_to_others() {
    let gap_mm = gap(100);
    let required_mm = stacked_mm(gap_mm);
    let stops_mm = [required_mm - 1, required_mm];
    let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, STOP_MM - CAR_MM - 3_000, 0)];
    let mut scene = bench(street(CLEAR_MM, FAR_MM, &stops_mm, &[CAR]), 100, 1, &cars);
    let released = |scene: &mut Bench| scene.holds(1) && !scene.holds(0);
    assert!(scene.until(20_000, released).is_some());
    assert!((SINGLE_MM..required_mm).contains(&scene.front_mm(0)));
    assert_eq!(scene.owed_to(1), [(0, required_mm)]);
    assert!(!scene.reserves(0, 2, required_mm - 1 - EXIT_MM));
    assert!(scene.reserves(0, 2, required_mm - EXIT_MM));
    // 停好以后义务已经兑现，后车仍能清空。
    scene.parks(0);
    assert!(scene.duties().is_empty());
    assert!(scene.until(20_000, |scene| !scene.holds(1)).is_some());
}

#[test]
fn a_vehicle_that_parked_and_left_or_finished_and_was_replaced_owes_nothing() {
    // 前车在候选清空以前到位停好，再驶离；或者路线恰好止于所需位置，走完后槽位交给另一辆车。
    let required_mm = Late::TARGET_MM;
    let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, required_mm - 1_800, 2_000)];
    let mut scene = bench(
        street(Late::CLEAR_MM, FAR_MM, &[required_mm], &[CAR]),
        100,
        1,
        &cars,
    );
    scene.step_gently();
    assert_eq!(scene.owed_to(0), [(1, required_mm)]);
    assert!(scene.reserves(1, 2, required_mm - EXIT_MM));
    let vehicle = scene.cars[1].vehicle;
    scene.parks(1);
    assert!(scene.holds(0));
    assert!(scene.duties().is_empty());
    let leave = LeaveParkingTarget::VirtualPool {
        facility: FACILITY,
        route: scene.route(OWN).0,
        exit_anchor: VirtualExitAnchorSelector::from_raw(0),
        exit_route_occurrence: 2,
    };
    scene.world.leave_parking(vehicle, leave).unwrap();
    assert_eq!(scene.front_mm(1), required_mm);
    assert!(scene.duties().is_empty() && scene.holds(0));
    scene.survives_restore("停好后驶离");
    assert!(scene.finishes());

    let network = Fork {
        own: (1, metres(STOP_MM, Late::CLEAR_MM)),
        exit_m: metres(EXIT_MM, required_mm),
        left_m: 37.5,
        side: false,
        min_gaps_m: vec![2.0],
    };
    let mut network = network.network();
    network
        .paths
        .retain(|path| !["left-path", "right-path"].contains(&path.key));
    let cars = cars.map(|(_, profile, front_mm, speed)| (TO_EXIT, profile, front_mm, speed));
    let mut scene = bench(network, 100, 1, &cars);
    scene.step_gently();
    assert_eq!(scene.owed_to(0), [(1, required_mm)]);
    let finished = |scene: &mut Bench| scene.completed(1);
    assert!(scene.until(20_000, finished).is_some() && scene.holds(0));
    assert!(scene.duties().is_empty());
    let (input, stations) = scene.input_on(TO_EXIT, 0, 20_000, 0);
    let vehicle = scene.cars[1].vehicle;
    scene
        .world
        .replace_completed_vehicle(vehicle, input)
        .unwrap();
    let vehicle = *scene
        .world
        .live_vehicles()
        .iter()
        .find(|&&handle| handle != scene.cars[0].vehicle)
        .unwrap();
    scene.cars[1] = Placed { vehicle, stations };
    assert!(scene.duties().is_empty() && scene.holds(0));
    scene.survives_restore("走完后被替换");
    assert!(scene.finishes());
}

/// 首尾相接的环路，一圈 `lap_mm`：入口道路、路口、出口和回程依次相连。
fn circuit(lap_mm: u32) -> Network {
    let lap_m = metres(0, lap_mm);
    let mut network = street(CLEAR_MM, 110_000, &[], &[CAR]);
    network.roads = vec![
        ("own-in", -60.0, 0.0),
        ("exit", 20.0, 50.0),
        ("back", 50.0, lap_m - 60.0),
        ("cross-in", -60.0, 0.0),
        ("cross-out", 20.0, 60.0),
    ];
    network.turns.retain(|turn| turn.0 != "far-turn");
    network.paths.retain(|path| path.key != "far-path");
    network
        .streams
        .retain(|stream| !["far", "cross-far"].contains(&stream.key));
    network.links = vec![("exit", "back"), ("back", "own-in")];
    let ring = Curve {
        pivot: -60.0,
        origin: [0.0, 0.0],
        heading: 0.0,
        arcs: vec![(lap_m, lap_m / std::f64::consts::TAU)],
    };
    network.curves = ["own-in", "own-turn", "exit", "back"]
        .map(|key| (key, ring.clone()))
        .to_vec();
    network
}

const LAP_MM: u32 = 160_000;
const LAPS: Route = &[
    "own-in", "own-turn", "exit", "back", "own-in", "own-turn", "exit", "back", "own-in",
    "own-turn", "exit", "back",
];

#[test]
fn a_duty_refers_to_the_pass_counted_at_the_grant() {
    // 候选和前车各在自己路线的第几圈都可以。所需位置定位到前车授权时的那一圈；改到另一圈的同一位置，存档被拒绝。
    let network = compile_module(module(circuit(LAP_MM)));
    // 环上各边的实际长度由几何得出，与名义值相差几毫米。
    let stations = Scene::install(Arc::clone(&network), (), 100, 1)
        .route(LAPS)
        .1;
    let stop_mm = |lap: u32| stations[4 * lap as usize + 1];
    let target_mm = |lap: u32| stop_mm(lap) + stacked_mm(gap(100)) - STOP_MM;
    for (own, ahead) in (0..3).flat_map(|own| (0..3).map(move |ahead| (own, ahead))) {
        let name = format!("{own} {ahead}");
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        scene.place((LAPS, 0, stop_mm(own), 0));
        scene.place((LAPS, 0, target_mm(ahead) - 3_000, 2_000));
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(target_mm(own)));
        let required_mm = target_mm(ahead);
        assert_eq!(scene.owed_to(0), [(1, required_mm)], "{name}");
        refuses_another_pass(&scene, ahead < 2, &name);
        scene.survives_restore(&name);
        let arrived = |scene: &mut Bench| scene.duties().is_empty();
        assert!(scene.until(20_000, arrived).is_some());
        assert!(
            scene.front_mm(1) >= required_mm && scene.holds_any(0),
            "{name}"
        );

        // 两车都还持有同一通行段的预约。
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        scene.place((LAPS, 0, stop_mm(own) - CAR_MM - 3_000, 0));
        scene.place((LAPS, 0, stop_mm(ahead), 0));
        let both = |scene: &mut Bench| scene.holds_any(0) && scene.holds_any(1);
        assert!(scene.until(20_000, both).is_some(), "{name}");
        assert_eq!(scene.owed_to(0), [(1, required_mm)], "{name}");
        refuses_another_pass(&scene, ahead < 2, &name);
        scene.survives_restore(&name);
        let released = |scene: &mut Bench| !scene.holds_any(0);
        assert!(scene.until(60_000, released).is_some(), "{name}");
    }
}

/// 原样恢复成功；只把所需位置改到同一条边的下一次经过，则拒绝。
fn refuses_another_pass(scene: &Bench, has_next: bool, name: &str) {
    let mut snapshot = scene.world.capture_snapshot().unwrap();
    reload(scene, &snapshot).expect(name);
    if has_next {
        owed(&mut snapshot)[0].occurrence_offset += 4;
        assert_eq!(
            reload(scene, &snapshot).err(),
            Some(SnapshotRestoreError::InvalidConflictPlatoon),
            "{name}"
        );
    }
}

impl Bench {
    /// 是否持有任何一道 Gate 的预约。
    fn holds_any(&self, car: usize) -> bool {
        self.world
            .conflict_reservation(self.cars[car].vehicle)
            .is_some()
    }
}

/// 快照中第一份仍有前车须腾让的预约，它的各项义务。
fn owed(snapshot: &mut CapturedSnapshot) -> &mut Vec<CapturedClearingDuty> {
    let held = snapshot.vehicles.iter_mut();
    held.filter_map(|row| row.conflict_reservation.as_mut())
        .map(|held| &mut held.clearing_duties)
        .find(|duties| !duties.is_empty())
        .unwrap()
}

/// 路口之后接一个没有 Gate 的小环，环由 `ring-a` 和 `ring-b` 组成，从 `turn_mm` 处开始。
fn roundabout(turn_mm: u32, ring_m: [f64; 2], clear_m: f64) -> Network {
    let start_m = metres(STOP_MM, turn_mm);
    let [a_m, b_m] = ring_m;
    let mut network = circuit(LAP_MM);
    network.roads = vec![
        ("own-in", -60.0, 0.0),
        ("ring-a", start_m, start_m + a_m),
        ("ring-b", start_m + a_m, start_m + a_m + b_m),
        ("cross-in", -60.0, 0.0),
        ("cross-out", 20.0, 60.0),
    ];
    network.turns = vec![("own-turn", 0.0, start_m), ("cross-turn", 0.0, 20.0)];
    network.links = vec![("ring-a", "ring-b"), ("ring-b", "ring-a")];
    network.paths[0].edges = &["own-in", "own-turn", "ring-a"];
    network.streams[0].entry = (1, 1.0);
    network.streams[0].exit = (2, clear_m);
    let lap_m = a_m + b_m;
    let ring = Curve {
        pivot: start_m,
        origin: [start_m, 0.0],
        heading: 0.0,
        arcs: vec![(lap_m, lap_m / std::f64::consts::TAU)],
    };
    network.curves = ["ring-a", "ring-b"].map(|key| (key, ring.clone())).to_vec();
    network
}

const ROUND: Route = &[
    "own-in", "own-turn", "ring-a", "ring-b", "ring-a", "ring-b", "ring-a", "ring-b", "ring-a",
];

const RING: Route = &["ring-a", "ring-b", "ring-a", "ring-b", "ring-a", "ring-b"];

#[test]
fn a_vehicle_is_never_counted_twice() {
    // 环长约 24 m，两辆前车围成一圈。第二辆让出空间以后，第一辆下一圈的车尾仍须在间距以外；差 1 mm 时不授权。
    let (turn_mm, clear_mm) = (62_000, 76_000);
    let network = roundabout(turn_mm, [16.0, 8.0], metres(turn_mm, clear_mm));
    let network = compile_module(module(network));
    let space_mm = gap(100) + CAR_MM;
    let near_mm = clear_mm + CAR_MM + space_mm;
    let far_mm = near_mm + space_mm;
    let stations = Scene::install(Arc::clone(&network), (), 100, 1)
        .route(ROUND)
        .1;
    let first_mm = far_mm + space_mm - (stations[4] - stations[2]);
    for (front_mm, granted) in [(first_mm, true), (first_mm - 1, false)] {
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        scene.place((ROUND, 0, STOP_MM, 0));
        // 前车从环上驶来，没有经过这道 Gate。
        for (car, front_mm) in [(1, front_mm), (2, clear_mm + 8_000)] {
            scene.place((RING, 0, front_mm - turn_mm, 6_000));
            let stations = scene.cars[car].stations.iter_mut();
            stations.for_each(|at| *at += turn_mm);
        }
        scene.step();
        assert_eq!(scene.holds(0), granted, "{front_mm}");
        let duties = [(1, near_mm), (2, far_mm)];
        assert_eq!(scene.owed_to(0), duties[..if granted { 2 } else { 0 }]);
        scene.survives_restore(&format!("{front_mm}"));
    }
}

/// 最前一辆刚驶上环路，仍持有同一通行段的预约，它在候选路线上的位置由 Gate 确定。所需位置改早一圈时，不能把
/// 车头看作在后一圈来补足。
fn keeps_the_lap_fixed_by_the_gate(scene: &Bench, turn_mm: u32) {
    let mut scene = {
        let mut later = reload(scene, &scene.world.capture_snapshot().unwrap()).unwrap();
        later.cars = scene.cars.iter().map(Placed::again).collect();
        later
    };
    while scene.front_mm(0) <= turn_mm {
        scene.step();
    }
    assert!(scene.holds(0) && scene.holds(2));
    let mut snapshot = scene.world.capture_snapshot().unwrap();
    reload(&scene, &snapshot).unwrap();
    let held = snapshot.vehicles[2].conflict_reservation.as_mut().unwrap();
    held.clearing_duties[1].occurrence_offset -= 2;
    assert_eq!(
        reload(&scene, &snapshot).err(),
        Some(SnapshotRestoreError::InvalidConflictPlatoon)
    );
}

#[test]
fn two_histories_that_differ_by_a_lap_keep_their_own_positions() {
    // 候选获准时计入两辆前车，最前一辆或者还在路口内，或者已经驶入环路；较近的一辆此后移除。最前一辆此后停在环
    // 上同一处，走同一条路线，授权终点也相同，所需位置却相差一圈。
    let (turn_mm, clear_mm, long_mm) = (90_000, 90_500, 18_000);
    let mut network = roundabout(turn_mm, [13.0, 13.0], metres(turn_mm, clear_mm));
    network.parking = vec![("ring-b", 4.0)];
    let long = Profile {
        length_m: metres(0, long_mm),
        ..CAR
    };
    network.profiles.push(long);
    let network = compile_module(module(network));
    let near_mm = clear_mm + CAR_MM + gap(100) + long_mm;
    let end_mm = near_mm + gap(100) + CAR_MM;
    let histories = [2, 4].map(|cursor| {
        let mut scene = Scene::install_profiles(Arc::clone(&network), (), 100, 1, &[CAR, long]);
        // 依次驶到停止线：最前一辆、长车、候选。
        for (car, profile, room_mm) in [(0, 0, 0), (1, 1, CAR_MM), (2, 0, long_mm)] {
            while car > 0 && scene.front_mm(car - 1) < STOP_MM + room_mm + 2_300 {
                scene.cruise(8_000);
                scene.step();
            }
            if car == 2 {
                assert!(scene.front_mm(0) < turn_mm);
                if cursor == 4 {
                    let station_mm = scene.cars[0].stations[3] + 1_000;
                    scene.stand(0, station_mm);
                }
            }
            scene.cruise(8_000);
            scene.place((ROUND, profile, STOP_MM, 8_000));
            scene.step();
            assert!(scene.holds(car), "{cursor} {car}");
        }
        assert_eq!(scene.endpoint_mm(2), Some(end_mm), "{cursor}");
        assert_eq!(scene.owed_to(2), [(1, near_mm), (0, end_mm)], "{cursor}");
        if cursor == 2 {
            keeps_the_lap_fixed_by_the_gate(&scene, turn_mm);
        }
        scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
        let station_mm = scene.cars[0].stations[cursor] + 5_000;
        scene.stand(0, station_mm);
        scene.step();
        assert!(!scene.holds(0));
        let vehicle = scene.cars[0].vehicle;
        let target = ReserveParkingTarget::VirtualPool {
            facility: FACILITY,
            entry_anchor: VirtualEntryAnchorSelector::from_raw(0),
            entry_route_occurrence: 7,
        };
        scene.world.reserve_parking(vehicle, target).unwrap();
        scene.rebinds_at(0, RING, 0, ("ring-b", 5)).unwrap();
        assert_eq!(scene.owed_to(2), [(0, end_mm)]);
        scene
    });
    let digests = histories.each_ref().map(Bench::digest);
    assert_ne!(digests[0], digests[1]);
    let mut snapshots = histories.each_ref().map(|scene| {
        let snapshot = scene.world.capture_snapshot().unwrap();
        assert_eq!(restore(scene, &snapshot).unwrap().digest(), scene.digest());
        snapshot
    });
    let offsets = snapshots
        .each_mut()
        .map(|snapshot| std::mem::take(&mut owed(snapshot)[0].occurrence_offset));
    assert_eq!(offsets[0], offsets[1] + 2);
    assert_eq!(snapshots[0].vehicles, snapshots[1].vehicles);
    // 各自驶到自己的所需位置时兑现。
    for mut scene in histories {
        while scene.front_mm(0) < end_mm {
            assert_eq!(scene.owed_to(2), [(0, end_mm)]);
            scene.edit(2, |row| row.speed_mm_s = 0);
            scene.step();
        }
        assert!(scene.duties().is_empty() && scene.holds(2));
    }
}

#[test]
fn trimming_a_route_keeps_the_duties() {
    // 持有者和负有义务的车辆分别裁去已经驶过的路段，所需位置和授权终点仍在原处。
    let three = Three::new(100);
    let park_mm = 110_000;
    let mut network = street(CLEAR_MM, FAR_MM, &[park_mm], &[CAR]);
    network.roads.push(("before", -100.0, -60.0));
    network.links.push(("before", "own-in"));
    let before: Route = &[
        "before", "own-in", "own-turn", "exit", "far-turn", "far-out",
    ];
    let mut scene = bench(network, 100, 1, &[]);
    for (car, (_, profile, front_mm, speed)) in three.cars().into_iter().enumerate() {
        scene.place((before, profile, front_mm + 40_000, speed));
        scene.cars[car]
            .stations
            .iter_mut()
            .for_each(|at| *at = at.saturating_sub(40_000));
    }
    scene.step_gently();
    three.check(&scene);
    // 远车的车身已全部在出口上，近车的还没有。
    for (car, route, cursor, hop) in [(0, OWN, 1, 2), (1, OWN, 1, 2), (2, FROM_EXIT, 0, 0)] {
        assert!(scene.reserves(car, 3, park_mm - EXIT_MM));
        scene.rebinds_at(car, route, cursor, ("exit", hop)).unwrap();
        three.check(&scene);
        scene.survives_restore(&format!("{car}"));
    }
    assert!(scene.until(60_000, |scene| !scene.holds(0)).is_some());
}

#[test]
fn a_branch_within_the_gap_beyond_the_required_position_is_part_of_the_route() {
    // 出口在前车的所需位置之后分叉，两条支路又汇合到同一停车入口，都没有其他来路。分叉处离所需位置恰好一个
    // 叠放间距时可以改走另一条。
    const LEFT_ROUND: Route = &["own-in", "own-turn", "exit", "left", "join"];
    const RIGHT_ROUND: Route = &["own-in", "own-turn", "exit", "right", "join"];
    let target_mm = stacked_mm(gap(100));
    for (seam_mm, allowed) in [
        (target_mm + gap(100), true),
        (target_mm + gap(100) - 1, false),
        (target_mm + 200, false),
    ] {
        let fork_m = metres(STOP_MM, seam_mm);
        let (radius, turned) = (20.0, 0.3_f64);
        let straight_m = 4.0 * radius * libm::sin(turned);
        let mut network = street(CLEAR_MM, seam_mm, &[], &[CAR]);
        network.roads.retain(|road| road.0 != "far-out");
        network.roads.extend([
            ("left", fork_m, fork_m + straight_m),
            ("right", fork_m, fork_m + 4.0 * radius * turned),
            ("join", fork_m + straight_m, fork_m + straight_m + 40.0),
        ]);
        network.links = vec![
            ("exit", "left"),
            ("exit", "right"),
            ("left", "join"),
            ("right", "join"),
        ];
        network.turns.retain(|turn| turn.0 != "far-turn");
        network.paths.retain(|path| path.key != "far-path");
        network
            .streams
            .retain(|stream| !["far", "cross-far"].contains(&stream.key));
        network.parking = vec![("join", 20.0)];
        let around = Curve {
            arcs: [(1.0, radius), (2.0, -radius), (1.0, radius)]
                .map(|(part, radius)| (part * radius.abs() * turned, radius))
                .to_vec(),
            ..Curve::straight([fork_m, 0.0])
        };
        network.curves = vec![("right", around)];
        let network = compile_module(module(network));
        for (from, to) in [(LEFT_ROUND, RIGHT_ROUND), (RIGHT_ROUND, LEFT_ROUND)] {
            let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
            scene.place((from, 0, STOP_MM, 0));
            scene.place((from, 0, target_mm - 3_000, 2_000));
            scene.step_gently();
            assert_eq!(scene.owed_to(0), [(1, target_mm)]);
            scene.reserve(1, from, "join");
            let result = scene.rebind(1, to, "join");
            assert_eq!(result.is_ok(), allowed, "{seam_mm}: {result:?}");
            assert_eq!(scene.owed_to(0), [(1, target_mm)]);
            assert!(scene.until(60_000, |scene| !scene.holds(0)).is_some());
        }
    }
}

#[test]
fn a_rebind_reports_a_failed_allocation_apart_from_an_unmet_duty() {
    let three = Three::new(100);
    let network = street(CLEAR_MM, FAR_MM, &[three.near_mm - 1, 110_000], &[CAR]);
    let mut scene = three.scene(network, 100);
    for car in [0, 1] {
        assert!(scene.reserves(car, 2, 110_000 - EXIT_MM));
    }
    let target = |scene: &Bench, car: usize, stop_mm: u32| RebindParkingTarget::VirtualPool {
        facility: FACILITY,
        new_route: scene.state(car).route,
        new_current_route_occurrence: scene.state(car).route_edge_index,
        new_entry_anchor: scene.anchor(stop_mm - EXIT_MM),
        new_entry_route_occurrence: 2,
    };
    let short = target(&scene, 1, three.near_mm - 1);
    let member = scene.cars[1].vehicle;
    let short = scene.world.rebind_parking_route(member, short).unwrap_err();
    assert_ne!(short, ParkingError::AllocationFailed);
    let holder = scene.state(0);
    let target = target(&scene, 0, 110_000);
    let before = scene.digest();
    crate::kernel::conflict::set_allocation_failpoint(Some(0));
    let failed = scene.world.rebind_parking_route(holder.handle, target);
    crate::kernel::conflict::set_allocation_failpoint(None);
    assert_eq!(failed.err(), Some(ParkingError::AllocationFailed));
    assert_eq!(scene.digest(), before);
    scene
        .world
        .rebind_parking_route(holder.handle, target)
        .unwrap();
    three.check(&scene);
}

impl Placed {
    fn again(&self) -> Self {
        Self {
            vehicle: self.vehicle,
            stations: self.stations.clone(),
        }
    }
}

/// 先准备切换、再执行 `act`，和先执行 `act`、再准备切换，结论相同；成功时提交的世界也相同。
fn switches(
    networks: [Network; 2],
    cars: &[Run],
    act: impl Fn(&mut Bench),
) -> Result<Bench, CutoverError> {
    let [base, target] = networks;
    let target = if target.gap_ms == base.gap_ms {
        retimed(target)
    } else {
        target
    };
    let (mut early, revision) = revise(base, target, cars);
    let mut late = reload(&early, &early.world.capture_snapshot().unwrap()).unwrap();
    late.cars = early.cars.iter().map(Placed::again).collect();
    let transaction = early.prepare(&revision).unwrap();
    for scene in [&mut early, &mut late] {
        act(scene);
    }
    assert_eq!(early.digest(), late.digest());
    let before = late.digest();
    let caught_up = |mut transaction: crate::CutoverTransaction<'static>, scene: &mut Bench| {
        while !transaction.pump(&mut scene.world)?.caught_up {}
        transaction.commit(&mut scene.world).map(|_| ())
    };
    let results = [caught_up(transaction, &mut early), late.switch(&revision)];
    assert_eq!(results[0], results[1]);
    assert_eq!(early.digest(), late.digest());
    if let Err(error) = results[0] {
        assert_eq!(early.digest(), before);
        early.step();
        return Err(error);
    }
    assert_eq!(
        early.world.capture_snapshot().unwrap(),
        late.world.capture_snapshot().unwrap()
    );
    for _ in 0..3 {
        early.step();
        late.step();
        assert_eq!(early.digest(), late.digest());
    }
    Ok(early)
}

const REFUSED: CutoverError = CutoverError::ConflictRevalidationFailed;

#[test]
fn a_revision_needs_only_the_room_of_the_vehicles_that_still_owe_it() {
    // 路网修订保留两项腾让义务。中间车移除后只剩远车的义务。
    let three = Three::new(100);
    let networks = || [CAR, SLOW].map(|car| street(CLEAR_MM, FAR_MM, &[], &[car]));
    let full = switches(networks(), &three.cars(), Bench::step_gently).unwrap();
    assert_eq!(full.duties().len(), 2);
    let scene = switches(networks(), &three.cars(), |scene| {
        scene.step_gently();
        scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
    });
    let scene = scene.unwrap();
    assert_eq!(scene.owed_to(0), [(2, three.far_mm)]);
    assert_eq!(scene.endpoint_mm(0), Some(three.far_mm));
}

#[test]
fn a_vehicle_that_still_owes_room_is_not_a_new_obstruction() {
    // 中间车移除，仍在兑现义务的远车没有新增妨碍。
    let close = Profile {
        min_gap_m: 1.0,
        ..CAR
    };
    let [gap_mm, close_mm] = gaps(100, &[CAR, close])[..] else {
        panic!()
    };
    let near_mm = stacked_mm(gap_mm);
    let far_mm = near_mm + close_mm + CAR_MM;
    let networks = [CAR, SLOW].map(|car| street(CLEAR_MM, FAR_MM, &[], &[car, close]));
    let cars = [
        (OWN, 0, STOP_MM, 0),
        (OWN, 1, SINGLE_MM + 200, 2_200),
        (OWN, 0, near_mm - 220, 2_200),
    ];
    let scene = switches(networks, &cars, |scene| {
        scene.step_gently();
        scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
        assert_eq!(scene.owed_to(0), [(2, far_mm)]);
        let away_mm = scene.front_mm(2) - CAR_MM - SINGLE_MM;
        assert!((gap_mm..gap_mm + 14).contains(&away_mm), "{away_mm}");
    });
    assert_eq!(scene.unwrap().owed_to(0), [(2, far_mm)]);
}

#[test]
fn a_revision_may_not_lengthen_a_vehicle() {
    // 车长改变时，不论有没有义务，切换都被拒绝。
    let longer = Profile {
        length_m: 4.501,
        ..CAR
    };
    let revised = |cars: &[Run]| {
        let [base, target] = [CAR, longer].map(|car| street(CLEAR_MM, FAR_MM, &[], &[car]));
        revise(base, target, cars)
    };
    let cars = Three::new(100).cars();
    let (mut scene, revision) = revised(&cars);
    scene.step_gently();
    assert_eq!(scene.duties().len(), 2);
    assert!(matches!(
        scene.switch(&revision),
        Err(CutoverError::VehicleDesign { .. })
    ));
    let (mut scene, revision) = revised(&cars[2..]);
    assert!(matches!(
        scene.switch(&revision),
        Err(CutoverError::VehicleDesign { .. })
    ));
}

/// 出口之后依次接 `short` 和 `next` 两段；`short` 在两份修订中的长度不同，没有其他来路。
fn shortened(clear_mm: u32, seam_mm: u32, [from_mm, to_mm]: [u32; 2]) -> [Network; 2] {
    [from_mm, to_mm].map(|short_mm| {
        let fork_m = metres(STOP_MM, seam_mm);
        let next_m = fork_m + metres(0, short_mm);
        let mut network = street(clear_mm, seam_mm, &[], &[CAR]);
        network.roads.retain(|road| road.0 != "far-out");
        network.roads.extend([
            ("short", fork_m, next_m),
            ("next", next_m, next_m + 40.0),
            ("right", fork_m, fork_m + 40.0),
        ]);
        network.links = vec![("exit", "short"), ("short", "next"), ("exit", "right")];
        network.turns.retain(|turn| turn.0 != "far-turn");
        network.paths.retain(|path| path.key != "far-path");
        network
            .streams
            .retain(|stream| !["far", "cross-far"].contains(&stream.key));
        network.curves = vec![("right", Curve::turn(fork_m, TURN_M))];
        // 停在 `next` 起点的车辆在这里预约停车，不会自行驶离。
        network.parking = vec![("next", metres(0, CAR_MM))];
        network
    })
}

const NEXT: Route = &["own-in", "own-turn", "exit", "short", "next"];

#[test]
fn a_revision_may_not_draw_another_vehicle_into_the_gap() {
    // 前车走另一条支路，它前方停着一辆车。候选的声明不含这条支路；支路变短使停着的车进入前车的间距段时拒绝。
    let (gap_mm, target_mm) = (gap(100), stacked_mm(gap(100)));
    let seam_mm = target_mm + 500;
    for (from_mm, to_mm, allowed) in [
        (gap_mm + 100, gap_mm, true),
        (gap_mm + 100, gap_mm - 1, false),
        // 切换以前已在间距段以内。
        (gap_mm - 1, gap_mm - 2, true),
    ] {
        let networks = shortened(CLEAR_MM, seam_mm, [from_mm - 500, to_mm - 500]);
        let blocker = |short_mm: u32| (NEXT, 0, seam_mm + short_mm + CAR_MM, 0);
        let mut cars = vec![(RIGHT, 0, STOP_MM, 0), (NEXT, 0, target_mm - 3_000, 2_000)];
        if from_mm >= gap_mm {
            cars.push(blocker(from_mm - 500));
        }
        let result = switches(networks, &cars, |scene| {
            if from_mm >= gap_mm {
                scene.reserve(2, NEXT, "next");
            }
            scene.step_gently();
            assert_eq!(scene.owed_to(0), [(1, target_mm)]);
            if from_mm < gap_mm {
                // 后来停在那里的车辆。
                scene.place(blocker(from_mm - 500));
            }
        });
        let name = format!("{from_mm} {to_mm}");
        match result {
            Ok(scene) => {
                assert!(allowed, "{name}");
                assert_eq!(scene.owed_to(0), [(1, target_mm)], "{name}");
            }
            Err(error) => assert_eq!((allowed, error), (false, REFUSED), "{name}"),
        }
    }
}

#[test]
fn a_reservation_keeps_the_gap_it_was_granted_with() {
    // 已兑现义务时，单车和叠放预约均保留授权间距。
    let gap_mm = gap(100);
    let clear_mm = 76_500;
    let single_mm = clear_mm + CAR_MM;
    for stacked in [false, true] {
        let end_mm = single_mm + if stacked { gap_mm + CAR_MM } else { 0 };
        for away_mm in [gap_mm + 14, gap_mm + 13, gap_mm, gap_mm - 1, MIN_GAP_MM] {
            let networks = [CAR, SLOW].map(|car| street(clear_mm, FAR_MM, &[], &[car]));
            let mut cars = vec![(OWN, 0, STOP_MM, 0)];
            if stacked {
                cars.push((OWN, 0, end_mm - 3_000, 2_000));
            }
            let result = switches(networks, &cars, |scene| {
                scene.step_gently();
                assert_eq!(scene.endpoint_mm(0), Some(end_mm));
                if stacked {
                    let vehicle = scene.cars[1].vehicle;
                    scene.world.despawn_vehicle(vehicle).unwrap();
                }
                assert!(scene.duties().is_empty());
                scene.place((OWN, 0, single_mm + away_mm + CAR_MM, 0));
            });
            let scene = result.unwrap();
            assert_eq!(scene.endpoint_mm(0), Some(end_mm), "{stacked} {away_mm}");
        }
    }
}

#[test]
fn what_happens_during_a_cutover_is_carried_over() {
    // 准备以后依次授权、兑现、改绑、移除和释放，提交后的世界与停下来切换的相同。
    let three = Three::new(100);
    let networks = || {
        // 两份修订的提前间隙不同，与腾让无关。
        [8_000, 8_100].map(|lead_ms| {
            let mut network = street(CLEAR_MM, FAR_MM, &[110_000], &[CAR]);
            network.gap_ms.0 = lead_ms;
            network
        })
    };
    type Change<'a> = (&'a str, &'a dyn Fn(&mut Bench));
    let changes: [Change<'_>; 5] = [
        ("授权", &|scene| three.check(scene)),
        ("改绑", &|scene| {
            assert!(scene.reserves(2, 2, 110_000 - EXIT_MM));
            let route = scene.route(FROM_EXIT);
            assert!(scene.rebinds(2, &route, 110_000));
            three.check(scene);
        }),
        ("兑现", &|scene| {
            while scene.front_mm(2) < three.far_mm {
                scene.step_gently();
            }
            assert_eq!(scene.owed_to(0), [(1, three.near_mm)]);
        }),
        ("移除", &|scene| {
            let vehicle = scene.cars[1].vehicle;
            scene.world.despawn_vehicle(vehicle).unwrap();
            assert!(scene.duties().is_empty() && scene.holds(0));
        }),
        ("释放", &|scene| {
            while scene.holds(0) {
                scene.step_gently();
            }
        }),
    ];
    for count in 1..=changes.len() {
        let name = changes[count - 1].0;
        let scene = switches(networks(), &three.cars(), |scene| {
            scene.step_gently();
            for (_, change) in &changes[..count] {
                change(scene);
            }
        });
        let mut scene = scene.expect(name);
        assert!(!scene.holds(0) || scene.until(60_000, |scene| !scene.holds(0)).is_some());
    }
    // 移除受益的一辆。
    let scene = switches(networks(), &three.cars(), |scene| {
        scene.step_gently();
        let vehicle = scene.cars[0].vehicle;
        scene.world.despawn_vehicle(vehicle).unwrap();
        assert!(scene.duties().is_empty());
    });
    assert!(scene.unwrap().duties().is_empty());
}

#[test]
fn a_saved_duty_that_contradicts_the_world_is_refused() {
    // 由前向后：已走完的一辆、远车、近车、候选和它身后的一辆。
    let three = Three::new(100);
    let Three { near_mm, far_mm } = three;
    let mut cars = three.cars().to_vec();
    cars.push((OWN, 0, STOP_MM - 7_500, 0));
    cars.push((CROSS, 0, 119_800, 5_000));
    let network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
    let mut scene = bench(network, 100, 1, &cars);
    scene.step_gently();
    three.check(&scene);
    assert!(scene.completed(4));
    let mut saved = scene.world.capture_snapshot().unwrap();
    let id = |at: usize| saved.vehicles[at].snapshot_vehicle_id;
    let [holder, near, far, behind, completed] = [0, 1, 2, 3, 4].map(id);
    let duties = owed(&mut saved).clone();
    assert_eq!(
        duties
            .iter()
            .map(|duty| duty.snapshot_vehicle_id)
            .collect::<Vec<_>>(),
        [near, far]
    );
    let is_valid = |change: &dyn Fn(&mut Vec<CapturedClearingDuty>)| {
        let mut snapshot = saved.clone();
        change(owed(&mut snapshot));
        restore(&scene, &snapshot).map(|_| ())
    };
    is_valid(&|_| {}).unwrap();
    // 少了一项的记录与合法历史没有矛盾：中间的一辆可以已经移除，更远的一辆可以已经到位。
    is_valid(&|duties| duties.truncate(1)).unwrap();
    is_valid(&|duties| *duties = duties.split_off(1)).unwrap();
    let owes = |at: usize, vehicle: u64| {
        let is_valid = &is_valid;
        move || is_valid(&|duties| duties[at].snapshot_vehicle_id = vehicle)
    };
    let moves = |at: usize, by_mm: i32| {
        let is_valid = &is_valid;
        move || {
            is_valid(&|duties| {
                duties[at].progress_mm = duties[at].progress_mm.checked_add_signed(by_mm).unwrap();
            })
        }
    };
    let mut arrived = saved.clone();
    arrived.vehicles[1].route_edge_index = 2;
    arrived.vehicles[1].progress_mm = near_mm - EXIT_MM;
    arrived.vehicles[1].speed_mm_s = 0;
    let arrived = restore(&scene, &arrived).map(|_| ());
    let cases: [(&str, Result<(), SnapshotRestoreError>); 14] = [
        ("不存在的车辆", owes(0, 9_999)()),
        ("已走完的车辆", owes(0, completed)()),
        ("持有者自己", owes(0, holder)()),
        ("身后的车辆", owes(0, behind)()),
        ("同一辆车两次", owes(0, far)()),
        ("重复一项", is_valid(&|duties| duties.insert(0, duties[0]))),
        ("次序颠倒", is_valid(&|duties| duties.reverse())),
        ("车头已到达", arrived),
        ("近车近 1 mm", moves(0, -1)()),
        ("近车远 1 mm", moves(0, 1)()),
        ("远车近 1 mm", moves(1, -1)()),
        ("越过授权终点", moves(1, 1)()),
        ("越过路段末端", moves(1, 60_000)()),
        (
            "不存在的出现",
            is_valid(&|duties| duties[1].occurrence_offset = 9),
        ),
    ];
    for (name, result) in cases {
        let error = result.expect_err(name);
        assert!(
            matches!(
                error,
                SnapshotRestoreError::InvalidConflictPlatoon
                    | SnapshotRestoreError::InvalidConflictAuthority { .. }
            ),
            "{name}: {error:?}"
        );
    }
    // 只有身后那辆的一项，而它所需位置和间距都成立。
    let only_behind = is_valid(&|duties| {
        duties.truncate(1);
        duties[0].snapshot_vehicle_id = behind;
    });
    assert_eq!(
        only_behind,
        Err(SnapshotRestoreError::InvalidConflictPlatoon)
    );
    assert!(far_mm > near_mm);
}

#[test]
fn every_rule_for_a_saved_duty_applies_on_its_own() {
    // 三辆前车中间的一辆已移除，近车的所需位置因此前后都有余地。以下记录各只违反一条规则，其余都成立。
    let gap_mm = gap(100);
    let clear_mm = 74_000;
    let near_mm = clear_mm + CAR_MM + gap_mm + CAR_MM;
    let far_mm = near_mm + 2 * (gap_mm + CAR_MM);
    let parked_mm = near_mm - 2_000;
    let row = |vehicle: u64, required_mm: u32| CapturedClearingDuty {
        snapshot_vehicle_id: vehicle,
        occurrence_offset: 0,
        progress_mm: required_mm - EXIT_MM,
    };
    for reserved in [false, true] {
        // 由前向后：先停进车位的一辆、候选、近车、将移除的一辆和远车，最后是候选身后的一辆。
        let network = street(clear_mm, FAR_MM, &[parked_mm, near_mm], &[CAR]);
        let mut scene = bench(network, 100, 1, &[(OWN, 0, parked_mm - 600, 500)]);
        assert!(scene.reserves(0, 2, parked_mm - EXIT_MM));
        scene.parks(0);
        for car in [
            (OWN, 0, STOP_MM, 0),
            (OWN, 0, near_mm - 1_500, 1_000),
            (OWN, 0, far_mm - gap_mm - CAR_MM - 1_000, 1_000),
            (OWN, 0, far_mm - 800, 1_000),
            (OWN, 0, STOP_MM - 7_000, 0),
        ] {
            scene.place(car);
        }
        if reserved {
            assert!(scene.reserves(2, 2, near_mm - EXIT_MM));
        }
        scene.step_gently();
        let removed = scene.cars[3].vehicle;
        scene.world.despawn_vehicle(removed).unwrap();
        assert_eq!(scene.owed_to(1), [(2, near_mm), (4, far_mm)]);

        let restored = |scene: &Bench, change: &dyn Fn(&mut CapturedSnapshot)| {
            let mut snapshot = scene.world.capture_snapshot().unwrap();
            change(&mut snapshot);
            restore(scene, &snapshot).map(|_| ())
        };
        let refused = Err(SnapshotRestoreError::InvalidConflictPlatoon);
        // 已预约停车的车辆，所需位置不能越过停车入口；没有预约的可以。
        let farther = restored(&scene, &|snapshot| owed(snapshot)[0].progress_mm += 1);
        assert_eq!(farther, if reserved { refused } else { Ok(()) });
        // 停在车位中的车辆不负义务，尽管它的路线位置符合其余各款。
        let parked = restored(&scene, &|snapshot| {
            let vehicle = snapshot.vehicles[0].snapshot_vehicle_id;
            owed(snapshot)[0] = row(vehicle, near_mm);
        });
        assert_eq!(parked, refused);

        // 近车到位以后，各项都已结束。把它补回去，车头已到达所需位置。
        while scene.front_mm(2) < near_mm {
            scene.step_gently();
        }
        assert!(scene.holds(1) && scene.duties().is_empty());
        let put = |snapshot: &mut CapturedSnapshot, holder: usize, car: usize| {
            let vehicle = snapshot.vehicles[car].snapshot_vehicle_id;
            let held = snapshot.vehicles[holder].conflict_reservation.as_mut();
            held.unwrap().clearing_duties = vec![row(vehicle, near_mm)];
        };
        assert_eq!(restored(&scene, &|_| {}), Ok(()));
        assert_eq!(restored(&scene, &|saved| put(saved, 1, 2)), refused);
    }
}

#[test]
fn a_follower_on_the_same_edge_is_not_a_vehicle_ahead() {
    // 持有者和跟在它身后的一辆都在路口内，跟入键相同。把后车记成前车时，所需位置和到位间距都成立，次序不成立。
    let three = Three::new(100);
    let mut cars = three.cars().to_vec();
    cars.push((OWN, 0, STOP_MM - 7_000, 0));
    let mut scene = bench(street(CLEAR_MM, FAR_MM, &[], &[CAR]), 100, 1, &cars);
    while !scene.holds(3) {
        scene.step_gently();
    }
    assert!(scene.holds(0) && scene.front_mm(0) < EXIT_MM);
    let mut snapshot = scene.world.capture_snapshot().unwrap();
    restore(&scene, &snapshot).unwrap();
    let vehicle = snapshot.vehicles[3].snapshot_vehicle_id;
    let held = snapshot.vehicles[0].conflict_reservation.as_mut().unwrap();
    held.clearing_duties = vec![CapturedClearingDuty {
        snapshot_vehicle_id: vehicle,
        occurrence_offset: 1,
        progress_mm: three.near_mm - EXIT_MM,
    }];
    let error = restore(&scene, &snapshot).map(|_| ()).unwrap_err();
    assert_eq!(error, SnapshotRestoreError::InvalidConflictPlatoon);
}

#[test]
fn a_single_reservation_has_no_duties() {
    let cars = [
        (OWN, 0, STOP_MM, 0),
        (OWN, 0, SINGLE_MM + gap(100) + CAR_MM, 1_000),
    ];
    let mut scene = bench(street(CLEAR_MM, FAR_MM, &[], &[CAR]), 100, 1, &cars);
    scene.step_gently();
    assert_eq!(scene.endpoint_mm(0), Some(SINGLE_MM));
    let mut snapshot = scene.world.capture_snapshot().unwrap();
    let leader = snapshot.vehicles[1].snapshot_vehicle_id;
    let held = snapshot.vehicles[0].conflict_reservation.as_mut().unwrap();
    assert!(held.clearing_duties.is_empty());
    held.clearing_duties.push(CapturedClearingDuty {
        snapshot_vehicle_id: leader,
        occurrence_offset: 0,
        progress_mm: SINGLE_MM + gap(100) + CAR_MM + 1_000 - EXIT_MM,
    });
    assert!(restore(&scene, &snapshot).is_err());
}

#[test]
fn a_position_at_the_end_of_an_edge_has_one_record() {
    // 近车的所需位置恰在出口末端。
    let three = Three::new(100);
    let seam_mm = three.near_mm;
    let mut network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
    let fork_m = metres(STOP_MM, seam_mm);
    for road in &mut network.roads {
        if road.0 == "exit" {
            *road = ("exit", 20.0, fork_m);
        }
    }
    network.roads.push(("next", fork_m, fork_m + 40.0));
    network.roads.retain(|road| road.0 != "far-out");
    network.links = vec![("exit", "next")];
    network.turns.retain(|turn| turn.0 != "far-turn");
    network.paths.retain(|path| path.key != "far-path");
    network
        .streams
        .retain(|stream| !["far", "cross-far"].contains(&stream.key));
    let ends: Route = &["own-in", "own-turn", "exit", "next"];
    let cars = three
        .cars()
        .map(|(_, profile, front_mm, speed)| (ends, profile, front_mm, speed));
    let mut scene = bench(network, 100, 1, &cars);
    scene.step_gently();
    three.check(&scene);
    let mut snapshot = scene.world.capture_snapshot().unwrap();
    reload(&scene, &snapshot).unwrap();
    let duty = &mut owed(&mut snapshot)[0];
    if duty.progress_mm == 0 {
        duty.occurrence_offset -= 1;
        duty.progress_mm = seam_mm - EXIT_MM;
    } else {
        assert_eq!(duty.progress_mm, seam_mm - EXIT_MM);
        duty.occurrence_offset += 1;
        duty.progress_mm = 0;
    }
    assert!(reload(&scene, &snapshot).is_err());
}

/// 路口内的路段长 `inside_m`，冲突段止于它的末端前 0.5 m；`count` 辆车依次驶入，首尾相距 5 m。
fn convoy(count: usize, lead_ms: u64) -> (Network, u32) {
    let inside_m = 5.0 * count as f64 + 10.0;
    let tight = Profile {
        min_gap_m: 0.4,
        ..CAR
    };
    let end_mm = STOP_MM + (inside_m * 1_000.0) as u32;
    let mut network = street(CLEAR_MM, FAR_MM, &[], &[tight]);
    network.turns.retain(|turn| turn.0 != "far-turn");
    let own = network.turns.iter_mut().find(|turn| turn.0 == "own-turn");
    own.unwrap().2 = inside_m;
    network
        .roads
        .retain(|road| !["exit", "far-out"].contains(&road.0));
    network.roads.push(("exit", inside_m, inside_m + 60.0));
    network.paths.retain(|path| path.key != "far-path");
    network
        .streams
        .retain(|stream| !["far", "cross-far"].contains(&stream.key));
    network.streams[0].exit = (1, inside_m - 0.5);
    network.gap_ms.0 = lead_ms;
    (network, end_mm - 500)
}

/// 依次驶入停止线并获准，全部车辆都还在通行段内。
fn fill(scene: &mut Bench, count: usize) {
    for car in 0..count {
        while car > 0 && scene.front_mm(car - 1) < STOP_MM + CAR_MM + 420 {
            scene.cruise(8_000);
            scene.step();
        }
        scene.cruise(8_000);
        scene.place((TO_EXIT, 0, STOP_MM, 8_000));
        scene.step();
        assert_eq!(scene.owed_to(car).len(), car, "{car}");
    }
    assert!((0..count).all(|car| scene.holds(car)));
}

#[test]
fn a_long_convoy_owes_room_to_every_follower() {
    let count = 12;
    let (base, _) = convoy(count, 8_000);
    let (target, _) = convoy(count, 8_100);
    let (mut scene, revision) = revise(base, target, &[]);
    fill(&mut scene, count);
    assert_eq!(scene.duties().len(), count * (count - 1) / 2);
    let owed: Vec<_> = (0..count).map(|car| scene.owed_to(car)).collect();
    let snapshot = scene.world.capture_snapshot().unwrap();
    reload(&scene, &snapshot).unwrap();
    scene.switch(&revision).unwrap();
    let kept: Vec<_> = (0..count).map(|car| scene.owed_to(car)).collect();
    assert_eq!(kept, owed);
    assert!(scene.finishes());
    assert!(scene.duties().is_empty());
}

#[test]
fn a_full_journal_gives_up_only_the_candidate() {
    // 日志恰好写满时切换成功，少一个字节时放弃候选，源世界继续运行。
    let three = Three::new(100);
    let networks = || {
        [8_000, 8_100].map(|lead_ms| {
            let mut network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
            network.gap_ms.0 = lead_ms;
            network
        })
    };
    let run = |max_journal_bytes: u64| {
        let [base, target] = networks();
        let (mut scene, revision) = revise(base, target, &three.cars());
        let limits = CutoverTransactionLimits {
            max_journal_bytes,
            ..CutoverTransactionLimits::default()
        };
        let mut transaction = scene.prepare_within(&revision, &limits).unwrap();
        scene.step_gently();
        three.check(&scene);
        let written = scene.world.migration_journal_stats().unwrap().written_bytes;
        let before = scene.digest();
        let result = transaction
            .pump(&mut scene.world)
            .and_then(|_| transaction.commit(&mut scene.world));
        three.check(&scene);
        if result.is_err() {
            assert_eq!(scene.digest(), before);
        }
        let result = result.map(|_| ());
        assert!(scene.finishes());
        (written, result)
    };
    let (written, result) = run(1 << 20);
    result.unwrap();
    assert_eq!(run(written), (written, Ok(())));
    assert_eq!(run(written - 1).1, Err(CutoverError::JournalOverflow));
}

#[test]
fn a_failed_allocation_leaves_the_world_unchanged() {
    let three = Three::new(100);
    let network = compile_module(module(street(CLEAR_MM, FAR_MM, &[], &[CAR])));
    let install = || {
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        for car in three.cars() {
            scene.place(car);
        }
        scene
    };
    let mut expected = install();
    expected.step();
    let mut failures = 0;
    loop {
        let mut scene = install();
        let before = scene.digest();
        crate::kernel::conflict::set_allocation_failpoint(Some(failures));
        let result = scene.world.step(crate::TickInput::new(100));
        crate::kernel::conflict::set_allocation_failpoint(None);
        if result.is_ok() {
            break;
        }
        assert_eq!(scene.digest(), before, "{failures}");
        assert!(scene.duties().is_empty() && !scene.holds(0));
        scene.step();
        three.check(&scene);
        assert_eq!(scene.digest(), expected.digest(), "{failures}");
        failures += 1;
    }
    assert!(failures >= 3, "{failures}");
}

#[test]
fn a_platoon_can_be_saved_at_every_tick_while_a_vehicle_drives_in() {
    // 两车跟入获准以后，侧路来车以不同时刻和速度驶入两车之间。改为记录义务以前，这些情形大多不能保存。
    let long = Profile {
        length_m: 8.0,
        ..CAR
    };
    let mut entered = 0;
    for clear_mm in [74_500, 77_000, 79_500] {
        let network = compile_module(module(joining(clear_mm, &[CAR, long])));
        for (wait, speed) in (0..40).flat_map(|wait| [2, 5, 8].map(|speed| (wait, speed * 1_000))) {
            let mut scene = Scene::install_profiles(Arc::clone(&network), (), 100, 1, &[CAR, long]);
            scene.place((OWN, 0, 59_000, 5_000));
            scene.place((OWN, 0, 52_000, 5_000));
            assert!(scene.until(20_000, |scene| scene.holds(1)).is_some());
            for _ in 0..wait {
                scene.step();
            }
            if !scene.holds(1) || scene.spawn((SIDE, 1, 79_500, speed)).is_err() {
                continue;
            }
            entered += 1;
            while scene.holds(1) {
                let saved = scene.world.capture_snapshot();
                assert!(saved.is_ok(), "{clear_mm} {wait} {speed}: {saved:?}");
                scene.step();
            }
        }
    }
    assert_eq!(entered, 204);
}

#[test]
fn vehicles_may_drive_in_ahead_of_two_followers_at_any_time() {
    // 两车跟入获准以后，侧路先后驶来一至两辆车，时刻、速度和车长各不相同，部分在汇入后立即转入另一分支。
    let long = Profile {
        length_m: 8.0,
        ..CAR
    };
    let networks = [
        joining(Late::CLEAR_MM, &[CAR, long]),
        joining_fork(Late::CLEAR_MM, &[CAR, long]),
    ]
    .map(|network| compile_module(module(network)));
    let mut seen = 0;
    for (forks, own, sides) in [
        (false, OWN, [SIDE, SIDE]),
        (true, RIGHT, [SIDE_LEFT, SIDE_RIGHT]),
        (true, RIGHT, [SIDE_RIGHT, SIDE_LEFT]),
    ] {
        for (wait, speed, second) in [
            (0, 8_000, None),
            (3, 6_000, Some(4)),
            (8, 3_000, Some(12)),
            (12, 8_000, Some(8)),
            (16, 5_000, None),
        ] {
            for profile in [0, 1] {
                let name = format!("{own:?} {sides:?} {wait} {speed} {second:?} {profile}");
                let network = Arc::clone(&networks[usize::from(forks)]);
                let mut scene = Scene::install_profiles(network, (), 100, 1, &[CAR, long]);
                scene.place((own, 0, STOP_MM, 0));
                scene.place((own, 0, STOP_MM - CAR_MM - 2_100, 0));
                let both = |scene: &mut Bench| scene.holds(1);
                assert!(scene.until(20_000, both).is_some(), "{name}");
                for _ in 0..wait {
                    scene.step_gently();
                }
                let input = (sides[0], profile, EXIT_MM - 500, speed);
                if scene.spawn(input).is_err() {
                    continue;
                }
                let mut late = second;
                for tick in 0..60 {
                    if late == Some(tick) {
                        let input = (sides[1], profile, EXIT_MM - 500, speed);
                        late = scene.spawn(input).err().map(|_| tick + 1);
                    }
                    let drove_in = (2..scene.cars.len())
                        .any(|car| !scene.completed(car) && scene.front_mm(car) > EXIT_MM);
                    if drove_in && scene.holds(1) {
                        seen += 1;
                        let owes = |car: usize| scene.owed_to(1).iter().any(|duty| duty.0 == car);
                        assert!(!(2..scene.cars.len()).any(owes), "{name}");
                        scene.survives_restore(&name);
                    } else {
                        scene.step_gently();
                    }
                }
                assert!(scene.finishes(), "{name}");
            }
        }
    }
    assert!(seen > 100, "{seen}");
}

#[test]
fn a_refused_vehicle_names_the_first_follower_in_update_order() {
    // 两车跟入获准，新车停在它们前方，两车都会清空不了。报告更新次序较小的一辆，不看谁更近。
    let places = [STOP_MM, STOP_MM - CAR_MM - 2_100];
    for order in [[0, 1], [1, 0]] {
        let cars = order.map(|at: usize| (OWN, 0, places[at], 0));
        let mut scene = bench(street(CLEAR_MM, FAR_MM, &[], &[CAR]), 100, 1, &cars);
        let both = |scene: &mut Bench| scene.holds(0) && scene.holds(1);
        assert!(scene.until(20_000, both).is_some());
        scene.cruise(1_000);
        let refused = SpawnError::UnsafeFollower {
            follower: scene.cars[0].vehicle,
        };
        let rear_mm = SINGLE_MM + gap(100) - 1;
        assert_eq!(
            scene.spawn((OWN, 0, rear_mm + CAR_MM, 1_000)).err(),
            Some(refused)
        );
    }
}
