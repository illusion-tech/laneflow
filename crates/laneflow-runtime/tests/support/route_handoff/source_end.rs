//! 登记横移的源边末端是下游空间的硬边界：车辆获准时，清空冲突段所需的位置须在它以内（联合设计 §6.6）。

use super::stop_line::{SourceStop, road_lanes};
use super::*;
use laneflow_runtime::{
    ConflictDownstreamClearanceError, DownstreamClearanceLimit, RouteHandle, RouteHandoffRequest,
    SnapshotRestoreError, SnapshotRestoreLimits, SpawnError, TickInput, TrafficWorld,
    VehicleHandle, VehicleSpawnInput, encode_lfrs, restore_lfrs,
};
use laneflow_static_contract::VehicleProfileOrdinal;
use laneflow_static_network::SharedNetworkRevision;

/// 停止线在 14 m 处，之前的一条边长 4 m；之后的一条边是横移的源边。
const STOP_MM: u32 = 14_000;
const APPROACH_MM: u32 = 4_000;
/// 源边在路线中的下标。
const SOURCE: u32 = 2;
/// 冲突段的长度（米），以及单车清空所需的距离：冲突段加车长 4.15 m。
const SHORT: (f64, u32) = (0.4, 4_550);
/// 前车离开冲突区之前，后车已经到达停止线。所需距离再加一个车长与 2.005 m 叠放间距。
const LONG: (f64, u32) = (10., 20_305);

struct Scene {
    world: TrafficWorld,
    route: RouteHandle,
    car: VehicleProfileOrdinal,
}

fn road(clear_m: f64, source_mm: u32) -> RoadEditingSourceModule {
    let cuts = [STOP_MM - APPROACH_MM, STOP_MM, STOP_MM + source_mm]
        .map(|station_mm| f64::from(station_mm) / 1_000.);
    road_module_with_splits(
        0.,
        None,
        RoadEditingLaneDirection::Forward,
        Some(SourceStop::TargetFork {
            stop_m: f64::from(STOP_MM) / 1_000.,
            clear_m,
        }),
        3.5,
        &cuts,
    )
}

/// 路线经过停止线，再从长 `source_mm` 的源边横移到另一条车道。
fn scene(clear_m: f64, source_mm: u32) -> Scene {
    install(
        compile_road_editing_revision(road(clear_m, source_mm)),
        source_mm,
    )
}

fn install(revision: Arc<SharedNetworkRevision>, source_mm: u32) -> Scene {
    let config = WorldConfig::try_new(WorldConfigInput {
        vehicle_capacity: 4,
        route_capacity: 2,
        route_edge_occurrence_capacity: 32,
        route_conflict_occurrence_capacity: 16,
        fixed_delta_time_ms: 100,
    })
    .unwrap()
    .with_handoff_driving(registration::driving());
    let mut world = install_fixture(Arc::clone(&revision), config).unwrap();
    let (section, other, own) = road_lanes(&revision);
    let car = conflict_profile(&revision, "car");
    // 另一条车道在 10、22、26 m 处分段。
    let (first, stations_mm) = if source_mm < 12_000 {
        (1, [14_500, 15_500])
    } else {
        (3, [26_500, 30_000])
    };
    let route = world
        .register_route(
            RouteRegisterInput::new([&own[..=SOURCE as usize], &other[first..]].concat())
                .with_handoffs(vec![RouteHandoffOccurrence {
                    revision: revision.network_revision(),
                    source_index: SOURCE,
                    owner: BoundaryOwner::Section(section),
                    left_index: 0,
                    stations_mm,
                }]),
        )
        .unwrap();
    Scene { world, route, car }
}

impl Scene {
    /// 车头所在的路线出现与里程，以及车速。
    fn place(&mut self, at: (u32, u32), speed_mm_s: u32) -> Result<VehicleHandle, SpawnError> {
        self.world.spawn_vehicle(VehicleSpawnInput::new(
            self.car, self.route, at.0, at.1, speed_mm_s,
        ))
    }

    fn front(&self, vehicle: VehicleHandle) -> (u32, u32) {
        let state = self.world.vehicle(vehicle).unwrap();
        (state.route_edge_index(), state.progress_mm())
    }

    fn speed(&self, vehicle: VehicleHandle) -> f64 {
        f64::from(self.world.vehicle(vehicle).unwrap().speed_mm_s())
    }

    fn holds(&self, vehicle: VehicleHandle) -> bool {
        self.world.conflict_reservation(vehicle).is_some()
    }

    /// 沿路线行驶的里程。
    fn travelled(&self, vehicle: VehicleHandle) -> f64 {
        let (index, progress_mm) = self.front(vehicle);
        let lengths = self.world.traffic().lane_lengths_millimetres();
        let edges = self.world.route_edges(self.route).unwrap();
        let before: u32 = edges[..index as usize]
            .iter()
            .map(|edge| lengths[edge.index()])
            .sum();
        f64::from(before + progress_mm)
    }

    /// 推进一拍。车速的降幅不超过常规制动，行程也不少于以它制动时的行程；只核对末速看不出车辆被截停。
    fn step_gently(&mut self, vehicle: VehicleHandle) {
        let decel = f64::from(
            self.world
                .traffic()
                .relations()
                .vehicle_profile(self.car)
                .unwrap()
                .comfort_decel(),
        );
        let (from, speed) = (self.travelled(vehicle), self.speed(vehicle));
        self.step(&[]);
        let (to, next) = (self.travelled(vehicle), self.speed(vehicle));
        let braking_s = (speed / 1_000. / decel).min(0.1);
        let least = (speed - decel * 1_000. * braking_s / 2.) * braking_s;
        assert!(
            next >= speed - decel * 100. - 1.,
            "{from}: {speed} -> {next}"
        );
        assert!(
            to - from >= least - 2.,
            "{from}: {} mm < {least}",
            to - from
        );
    }

    fn step(&mut self, requests: &[RouteHandoffRequest]) {
        self.world
            .step_with_route_handoffs(TickInput::new(100), requests)
            .unwrap();
        self.world.capture_snapshot().unwrap();
    }

    /// 推进到条件成立。
    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        for _ in 0..400 {
            if done(self) {
                return;
            }
            self.step(&[]);
        }
        panic!("条件一直没有成立");
    }

    fn restore(&self, bytes: &[u8]) -> Result<TrafficWorld, SnapshotRestoreError> {
        restore_lfrs(
            bytes,
            self.world.revision(),
            self.world.committed_source().clone(),
            self.world.config(),
            self.world.execution_config(),
            SnapshotRestoreLimits::new(16 << 20, 4_096),
        )
        .map(|restored| restored.into_world())
    }

    fn bytes(&self) -> Vec<u8> {
        encode_lfrs(&self.world.capture_snapshot().unwrap())
    }
}

#[test]
fn a_car_is_granted_only_if_it_can_clear_before_the_change() {
    let (clear_m, required_mm) = SHORT;
    for (source_mm, granted) in [(required_mm, true), (required_mm - 1, false)] {
        let mut scene = scene(clear_m, source_mm);
        let gate = scene
            .world
            .route_gate(scene.route, 1)
            .expect("conflict gate")
            .gate();
        let placed = scene.place((0, 9_000), 3_000);
        if !granted {
            assert_eq!(
                placed,
                Err(SpawnError::ConflictDownstreamClearance(
                    ConflictDownstreamClearanceError {
                        gate_hop: 1,
                        gate,
                        limit: DownstreamClearanceLimit::Handoff { source_hop: SOURCE },
                        deficit_mm: 1,
                    },
                )),
                "源边 {source_mm} 差 1 mm 时绑定即拒绝"
            );
            assert!(scene.world.live_vehicles().is_empty());
            continue;
        }
        let car = placed.unwrap();
        let mut held = false;
        for _ in 0..100 {
            scene.step_gently(car);
            held |= scene.holds(car);
        }
        assert!(held, "源边 {source_mm}");
        assert!(!scene.holds(car), "源边 {source_mm}");
        // 获准的车清空冲突段后停在源边末端。
        let (at, progress_mm) = scene.front(car);
        assert_eq!((at, scene.speed(car)), (SOURCE, 0.), "源边 {source_mm}");
        assert!((source_mm - 2..=source_mm).contains(&progress_mm));
    }
}

#[test]
fn a_new_car_that_cannot_clear_must_be_able_to_stop_at_the_line() {
    let (clear_m, required_mm) = SHORT;
    for (source_mm, granted) in [(required_mm, true), (required_mm - 1, false)] {
        let mut scene = scene(clear_m, source_mm);
        let gate = scene
            .world
            .route_gate(scene.route, 1)
            .expect("conflict gate")
            .gate();
        // 离停止线 10 mm，以 1 m/s 行驶，紧急制动也停不住。
        let placed = scene.place((1, APPROACH_MM - 10), 1_000);
        if granted {
            let car = placed.unwrap();
            scene.step(&[]);
            assert!(scene.holds(car));
        } else {
            let expected = Err(SpawnError::ConflictDownstreamClearance(
                ConflictDownstreamClearanceError {
                    gate_hop: 1,
                    gate,
                    limit: DownstreamClearanceLimit::Handoff { source_hop: SOURCE },
                    deficit_mm: 1,
                },
            ));
            assert_eq!(placed, expected);
            assert_eq!(scene.place((1, APPROACH_MM - 10), 0), expected);
            assert!(scene.world.live_vehicles().is_empty());
        }
    }
}

#[test]
fn a_follower_joins_only_if_the_leader_can_make_room_before_the_change() {
    let (clear_m, required_mm) = LONG;
    // 前车停在源边末端以后不再计入叠放，后车只须留出 2 m 最小间距。
    let single_mm = required_mm - 5;
    for (source_mm, joins, follows) in [
        (required_mm, true, true),
        (required_mm - 1, false, true),
        (single_mm, false, true),
        (single_mm - 1, false, false),
    ] {
        let mut scene = scene(clear_m, source_mm);
        let leader = scene.place((1, 2_000), 4_000).unwrap();
        let follower = scene.place((0, 4_200), 3_000).unwrap();
        scene.until(|scene| scene.holds(leader));
        let mut joined = false;
        for _ in 0..200 {
            if !scene.holds(leader) {
                break;
            }
            scene.step_gently(follower);
            if !joined && scene.holds(leader) && scene.holds(follower) {
                joined = true;
                let bytes = scene.bytes();
                let restored = scene.restore(&bytes).unwrap();
                assert_eq!(encode_lfrs(&restored.capture_snapshot().unwrap()), bytes);
            }
        }
        assert!(!scene.holds(leader));
        assert_eq!(joined, joins, "源边 {source_mm}");
        let mut granted = joins;
        for _ in 0..100 {
            scene.step(&[]);
            granted |= scene.holds(follower);
        }
        assert_eq!(granted, follows, "源边 {source_mm}");
        assert_eq!(scene.front(leader), (SOURCE, source_mm));
        // 前车离开后，后车能够清空。
        scene.world.despawn_vehicle(leader).unwrap();
        for _ in 0..100 {
            scene.step(&[]);
        }
        assert_eq!(scene.front(follower), (SOURCE, source_mm));
        assert!(!scene.holds(follower));
    }
}

#[test]
fn a_leader_without_a_reservation_is_bounded_by_the_change_too() {
    // 前车从未持有过预约。所需距离：冲突段 0.4 m、两个车长 4.15 m 与叠放间距 2.005 m。
    const STACKED_MM: u32 = 10_705;
    for (source_mm, granted) in [(STACKED_MM, true), (STACKED_MM - 1, false)] {
        let mut scene = scene(SHORT.0, source_mm);
        let leader = scene.place((SOURCE, STACKED_MM - 3_000), 2_000).unwrap();
        let car = scene.place((1, APPROACH_MM), 0).unwrap();
        scene.step_gently(car);
        assert_eq!(scene.holds(car), granted, "源边 {source_mm}");
        if granted {
            scene.until(|scene| !scene.holds(car));
        }
        assert_eq!(scene.front(leader).0, SOURCE);
    }
}

/// 存档中第一辆车的预约。
fn reservation(bytes: &[u8]) -> crate::snapshot_wire::ConflictReservationBinding<'_> {
    let root = crate::snapshot_wire::size_prefixed_root_as_runtime_snapshot(bytes).unwrap();
    root.vehicles().get(0).conflict_reservation().unwrap()
}

#[test]
fn a_saved_endpoint_beyond_the_source_end_is_refused() {
    let mut scene = scene(SHORT.0, 6_000);
    let car = scene.place((0, 9_000), 3_000).unwrap();
    scene.until(|scene| scene.holds(car));
    let bytes = scene.bytes();
    let held = reservation(&bytes);
    let offset = crate::wire_table_field_offset(
        held._tab,
        crate::snapshot_wire::ConflictReservationBinding::VT_DOWNSTREAM_END,
    );
    assert_eq!(held.maneuver_entry_route_edge_index(), 1);
    // 源边末端写作目标边起点。
    for (progress_mm, allowed) in [(0_u32, true), (1, false)] {
        let mut changed = bytes.clone();
        changed[offset..offset + 4].copy_from_slice(&SOURCE.to_le_bytes());
        changed[offset + 4..offset + 8].copy_from_slice(&progress_mm.to_le_bytes());
        let restored = scene.restore(&changed);
        if allowed {
            restored.unwrap();
        } else {
            assert!(matches!(
                restored,
                Err(SnapshotRestoreError::InvalidConflictAuthority { .. })
            ));
        }
    }
}

#[test]
fn the_front_transfer_of_the_leader_does_not_change_whether_a_car_is_granted() {
    let mut scene = scene(SHORT.0, LONG.1);
    let leader = scene.place((SOURCE, 5_400), 1_000).unwrap();
    let requests = [RouteHandoffRequest {
        vehicle: leader,
        route: scene.route,
        revision: scene.world.revision().network_revision(),
        source_index: SOURCE,
        station_window_mm: [0, 50_000],
        rear_stations_mm: [16_000, 40_000],
        speed_m_s: 1.,
        limits: GeometryWorkLimits::STANDARD,
    }];
    let mut granted = Vec::new();
    let [mut transferred, mut cleared] = [None; 2];
    // 车尾清空后再核对两拍。
    for tick in 0..400 {
        if cleared.is_some_and(|cleared| tick > cleared + 2) {
            break;
        }
        scene.step(&requests[..usize::from(tick == 0)]);
        let changing = scene.world.vehicle_route_handoffs(leader).next().is_some();
        assert!(changing || tick > 0);
        if scene.front(leader).0 > SOURCE {
            transferred.get_or_insert(tick);
        }
        if !changing {
            cleared.get_or_insert(tick);
        }
        // 停不住的新车只有能获准时才可以放入。
        let mut copy = Scene {
            world: scene.restore(&scene.bytes()).unwrap(),
            ..scene
        };
        let placed = copy.place((1, APPROACH_MM - 10), 1_000);
        granted.push(placed.is_ok());
        if let Ok(car) = placed {
            copy.step(&[]);
            assert!(copy.holds(car), "{tick}");
        }
    }
    let first = granted.iter().position(|granted| *granted).unwrap();
    let [transferred, cleared] = [transferred, cleared].map(Option::unwrap);
    assert!(0 < first && first < transferred && transferred < cleared);
    assert!(granted[first..].iter().all(|granted| *granted));
}

#[test]
fn a_reservation_that_ends_at_the_source_end_survives_a_revision_cutover() {
    let (clear_m, source_mm) = SHORT;
    let edit = rebind::UnrelatedEdit::new(road(clear_m, source_mm));
    let mut scene = install(Arc::clone(&edit.base), source_mm);
    let car = scene.place((0, 9_000), 3_000).unwrap();
    scene.until(|scene| scene.holds(car));
    for cut in [false, true] {
        if cut {
            edit.cut_over(&mut scene.world);
        }
        let bytes = scene.bytes();
        let held = reservation(&bytes);
        let end = held.downstream_end();
        let hop = held.maneuver_entry_route_edge_index() + end.relative_hop_offset();
        assert_eq!((hop, end.progress_mm()), (SOURCE + 1, 0));
    }
    scene.until(|scene| !scene.holds(car));
    assert_eq!(scene.front(car).0, SOURCE);
}
