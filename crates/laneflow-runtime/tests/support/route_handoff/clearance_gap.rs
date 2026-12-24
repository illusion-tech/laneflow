//! 横移进入目标车道时，须在已获准车辆清空冲突段所需的位置之后留出它的最小间距。目标车道在这段
//! 距离内有没有分段，结论都相同（联合设计 §6.6）。

use super::stop_line::{SourceStop, road_lanes};
use super::*;
use laneflow_runtime::{RouteHandoffRequest, TickInput, TrafficWorld, VehicleSpawnInput};

/// 停止线之后，直行车清空冲突段所需的距离：冲突段 0.4 m 与车长 4.15 m。
const REQUIRED_MM: u32 = 4_550;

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
    let mut cuts = vec![metres(stop_mm - 4_000), metres(stop_mm)];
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
