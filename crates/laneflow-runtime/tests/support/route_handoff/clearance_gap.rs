//! 横移进入目标车道时，须在已获准车辆清空冲突段所需的位置之后留出它的最小间距。目标车道在这段
//! 距离内有没有分段，结论都相同（联合设计 §6.6）。

use super::stop_line::{SourceStop, road_lanes};
use super::*;
use laneflow_runtime::{
    RouteHandoffRequest, SpawnError, TickInput, TrafficWorld, VehicleHandle, VehicleSpawnInput,
};

/// 停止线之后，直行车清空冲突段所需的距离：冲突段 0.4 m 与车长 4.15 m。
const REQUIRED_MM: u32 = 4_550;
/// 停止线之前的一条边长 4 m，直行车都放在这条边上。
const APPROACH_MM: u32 = 4_000;
/// 目标车道有没有分段，以及横移获准后直行车仍能获准、须等候的停止线位置。分段时保护的起点不变，两处只差
/// 1 mm：所需位置之后恰好留出最小间距，和少 1 mm。不分段时起点随横移车辆前进，取明显足够和不足的两处。
const STOP_LINES: [(bool, [u32; 2]); 2] = [(false, [10_500, 14_800]), (true, [14_464, 14_465])];

struct Scene {
    world: TrafficWorld,
    /// 目标车道上的直行车，停在冲突段前。
    subject: VehicleSpawnInput,
    /// 源车道上的横移车辆。
    changer: VehicleSpawnInput,
}

/// 停止线在目标车道 `stop_mm` 处。`seam` 时，目标车道在直行车所需位置之后 1 m 处再分段。
fn scene(stop_mm: u32, seam: bool) -> Scene {
    let metres = |mm: u32| f64::from(mm) / 1_000.;
    let mut cuts = vec![metres(stop_mm - APPROACH_MM), metres(stop_mm)];
    if seam {
        cuts.push(metres(stop_mm + REQUIRED_MM + 1_000));
    }
    let revision = compile_road_editing_revision(road_module_with_splits(
        0.,
        None,
        RoadEditingLaneDirection::Forward,
        Some(SourceStop::TargetConflict),
        3.5,
        &cuts,
    ));
    let config = WorldConfig::try_new(WorldConfigInput {
        vehicle_capacity: 2,
        route_capacity: 2,
        route_edge_occurrence_capacity: 32,
        route_conflict_occurrence_capacity: 16,
        fixed_delta_time_ms: 100,
    })
    .unwrap()
    .with_handoff_driving(registration::driving());
    let mut world = install_fixture(Arc::clone(&revision), config).unwrap();
    let (section, source, target) = road_lanes(&revision);
    let car = conflict_profile(&revision, "car");
    let straight = world
        .register_route(RouteRegisterInput::new(target.to_vec()))
        .unwrap();
    let changing = world
        .register_route(
            RouteRegisterInput::new([source, &target[cuts.len()..]].concat()).with_handoffs(vec![
                RouteHandoffOccurrence {
                    revision: revision.network_revision(),
                    source_index: 3,
                    owner: BoundaryOwner::Section(section),
                    left_index: 0,
                    stations_mm: [26_500, 30_000],
                },
            ]),
        )
        .unwrap();
    Scene {
        world,
        subject: VehicleSpawnInput::new(car, straight, 1, 3_900, 0),
        changer: VehicleSpawnInput::new(car, changing, 1, 9_400, 1_000),
    }
}

impl Scene {
    fn step(&mut self, requests: &[RouteHandoffRequest]) {
        self.world
            .step_with_route_handoffs(TickInput::new(100), requests)
            .unwrap();
        self.world.capture_snapshot().unwrap();
    }

    /// 放置直行车并推进到它获准，返回拍数。
    fn grant(&mut self) -> usize {
        let subject = self.world.spawn_vehicle(self.subject).unwrap();
        (1..400)
            .find(|_| {
                self.step(&[]);
                self.world.conflict_reservation(subject).is_some()
            })
            .unwrap()
    }

    /// 在停止线前放置直行车：车头在这条边上的里程与初速。
    fn place(&mut self, front_mm: u32, speed_mm_s: u32) -> Result<VehicleHandle, SpawnError> {
        let (profile, route) = (self.subject.profile(), self.subject.route());
        self.world.spawn_vehicle(VehicleSpawnInput::new(
            profile, route, 1, front_mm, speed_mm_s,
        ))
    }

    /// 推进到直行车获准，返回拍数。到那时为止，每拍的降速不超过 `decel`（m/s²），前进的距离也不少于
    /// 以它制动时的行程；只核对末速看不出车辆被截停在门前。
    fn grant_gently(&mut self, subject: VehicleHandle, decel: f64) -> usize {
        let at = |scene: &Self| {
            let state = scene.world.vehicle(subject).unwrap();
            assert!(state.progress_mm() <= APPROACH_MM || state.route_edge_index() > 1);
            let edge_mm = [0, APPROACH_MM][usize::from(state.route_edge_index() > 1)];
            (
                f64::from(edge_mm + state.progress_mm()),
                f64::from(state.speed_mm_s()),
            )
        };
        let drop = decel * 100.;
        for tick in 1..400 {
            let (from, speed) = at(self);
            self.step(&[]);
            let (to, next) = at(self);
            let least = if speed > drop {
                (speed - drop / 2.) / 10.
            } else {
                speed * speed / (2_000. * decel)
            };
            assert!(next >= speed - drop - 1., "{tick}: {speed} -> {next} mm/s");
            assert!(
                to - from >= least - 2.,
                "{tick}: {} mm < {least}",
                to - from
            );
            if self.world.conflict_reservation(subject).is_some() {
                return tick;
            }
        }
        panic!("直行车没有获准")
    }

    /// 放置横移车辆并申请一次，返回是否获准。后轴从 16 m 处开始横移。
    fn change(&mut self) -> bool {
        let vehicle = self.world.spawn_vehicle(self.changer).unwrap();
        self.step(&[RouteHandoffRequest {
            vehicle,
            route: self.changer.route(),
            revision: self.world.revision().network_revision(),
            source_index: 3,
            station_window_mm: [0, 50_000],
            rear_stations_mm: [16_000, 40_000],
            speed_m_s: 1.,
            limits: GeometryWorkLimits::STANDARD,
        }]);
        self.world.vehicle_route_handoffs(vehicle).next().is_some()
    }
}

#[test]
fn a_change_after_the_grant_leaves_the_gap_whether_or_not_a_seam_lies_in_it() {
    let allowed = |stop_mm, seam| {
        let mut scene = scene(stop_mm, seam);
        scene.grant();
        scene.change()
    };
    // 横移范围的起点不随停止线移动，因此停止线越靠前，剩下的间距越短。
    let [mut last_allowed, mut first_refused] = [8_000, 9_500];
    assert!(allowed(last_allowed, false) && !allowed(first_refused, false));
    while first_refused - last_allowed > 1 {
        let middle = last_allowed.midpoint(first_refused);
        if allowed(middle, false) {
            last_allowed = middle;
        } else {
            first_refused = middle;
        }
    }
    assert!(allowed(last_allowed, true));
    assert!(!allowed(first_refused, true));
}

#[test]
fn a_grant_after_the_change_waits_until_the_gap_is_free() {
    for seam in [false, true] {
        let alone = scene(14_800, seam).grant();
        let mut scene = scene(14_800, seam);
        assert!(scene.change(), "分段: {seam}");
        assert!(scene.grant() > alone, "分段: {seam}");
    }
}

/// 各车型相同的减速度：常规制动与紧急制动（m/s²）。
fn decels(scene: &Scene) -> [f64; 2] {
    let revision = scene.world.revision();
    let car = revision
        .traffic()
        .relations()
        .vehicle_profile(scene.subject.profile())
        .unwrap();
    [car.comfort_decel(), car.emergency_decel()].map(f64::from)
}

/// 每种分段方式先给出直行车不受横移影响的场景，再给出须等候的场景。
fn scenes() -> impl Iterator<Item = (Scene, bool, String)> {
    STOP_LINES.into_iter().flat_map(|(seam, [free, held])| {
        [(free, true), (held, false)].map(|(stop_mm, free)| {
            let name = format!("停止线 {stop_mm}，分段 {seam}");
            (scene(stop_mm, seam), free, name)
        })
    })
}

#[test]
fn a_car_the_change_holds_back_brakes_in_time_for_the_line() {
    for (front_mm, speed) in [(3_000, 0), (2_000, 1_000)] {
        let mut unhindered = 0;
        for (mut scene, free, name) in scenes() {
            let [comfort, _] = decels(&scene);
            assert!(scene.change(), "{name}");
            let subject = scene.place(front_mm, speed).unwrap();
            let ticks = scene.grant_gently(subject, comfort);
            if free {
                unhindered = ticks;
            } else {
                // 等横移车辆让开。
                assert!(ticks > unhindered + 10, "{name}: {unhindered} {ticks}");
            }
        }
    }
}

#[test]
fn a_new_car_the_change_would_hold_back_must_be_able_to_stop() {
    for (mut scene, free, name) in scenes() {
        let [_, emergency] = decels(&scene);
        assert!(scene.change(), "{name}");
        // 离停止线 10 mm，以 1 m/s 行驶，紧急制动也停不住。
        let placed = scene.place(APPROACH_MM - 10, 1_000);
        if free {
            assert_eq!(scene.grant_gently(placed.unwrap(), emergency), 1, "{name}");
            continue;
        }
        assert_eq!(placed, Err(SpawnError::StopConstraintUnsatisfiable));
        let stopped = scene.place(APPROACH_MM - 10, 0).unwrap();
        assert!(scene.grant_gently(stopped, emergency) > 1, "{name}");
    }
}

#[test]
fn a_new_car_that_moves_freely_for_one_tick_must_still_be_able_to_stop() {
    for (seam, [free, held]) in STOP_LINES {
        // 1.2 m/s 的紧急制动行程超过 102 mm，第一拍走不到停止线。
        for (room_mm, allowed) in [(102, false), (103, true)] {
            let mut scene = scene(held, seam);
            let [_, emergency] = decels(&scene);
            assert!(scene.change());
            let placed = scene.place(APPROACH_MM - room_mm, 1_200);
            assert_eq!(placed.is_ok(), allowed, "分段 {seam}，余 {room_mm} mm");
            if let Ok(subject) = placed {
                scene.grant_gently(subject, emergency);
            }
        }
        let mut scene = scene(free, seam);
        let [_, emergency] = decels(&scene);
        assert!(scene.change());
        let subject = scene.place(APPROACH_MM - 102, 1_200).unwrap();
        scene.grant_gently(subject, emergency);
    }
}

#[test]
fn a_change_is_refused_once_the_approaching_car_can_no_longer_stop() {
    // 保护离直行车还有 9 m 以上，直行车须停在更近的停止线前。
    let [_, (seam, stop_lines)] = STOP_LINES;
    let [comfort, _] = decels(&scene(stop_lines[0], seam));
    // 两拍反应行程 400 mm，再以常规减速度从 2 m/s 停住。
    let stop_mm = 400 + (2_000. * 2_000. / (2_000. * comfort)).ceil() as u32;
    for (short_mm, expected) in [(0, [true, true]), (1, [true, false])] {
        for (line, allowed) in stop_lines.into_iter().zip(expected) {
            let mut scene = scene(line, seam);
            let subject = scene
                .place(APPROACH_MM - stop_mm + short_mm, 2_000)
                .unwrap();
            assert_eq!(scene.change(), allowed, "停止线 {line}，少 {short_mm} mm");
            scene.grant_gently(subject, comfort);
        }
    }
}

#[test]
fn a_car_brakes_from_the_tick_in_which_the_change_is_granted() {
    let [_, (seam, [free, held])] = STOP_LINES;
    let wait = |line| {
        let mut scene = scene(line, seam);
        let [_, emergency] = decels(&scene);
        // 离停止线 22 mm，恰够按服务减速度停住。获准的这一拍仍自由加速，下一拍就停不住。
        let subject = scene.place(APPROACH_MM - 22, 100).unwrap();
        assert!(scene.change());
        scene.grant_gently(subject, emergency)
    };
    assert!(wait(free) + 10 < wait(held));
}
