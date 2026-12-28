use std::{num::NonZeroU32, sync::Arc, time::Duration};

use bevy_app::App;
use bevy_ecs::{
    resource::Resource,
    schedule::IntoScheduleConfigs,
    system::{Res, ResMut},
};
use bevy_time::{Time, TimePlugin, TimeUpdateStrategy, Virtual};
use bevy_transform::{TransformPlugin, components::Transform};
use laneflow_bevy::{
    LaneFlowConsumptionContext, LaneFlowFixed, LaneFlowFixedSet, LaneFlowSession,
    LaneFlowSessionConfig,
};
use laneflow_runtime::{
    CommittedNetworkSource, ExecutionConfig, ParkingBinding, ParkingError, ParkingTarget,
    PoseSource, PublishedLfcaReference, TrafficWorld, VehicleHandle, VehicleStatus, WorldConfig,
    WorldConfigInput, WorldId, WorldInstallInput,
};
use laneflow_spatial::{
    CanonicalPoseBatch, FramePlacementToken, PoseInput, PoseRecordId, SpatialSession,
};
use laneflow_static_contract::{LaneEdgeOrdinal, ParkingSpaceOrdinal};

use super::{
    authoring, options,
    parking_host::{self as host, classify},
    parking_scene::{self as scene, Role, Scene, SceneConfig},
    parking_script::{Phase, Script},
    pose::transform_from_pose,
};

const DELTA: Duration = Duration::from_millis(16);
const ENTRY_A_MM: u32 = 40_000;
const EXIT_A_MM: u32 = 55_000;

fn short() -> SceneConfig {
    SceneConfig {
        laps: 3,
        dwell_ticks: 60,
    }
}

fn app(config: SceneConfig) -> App {
    let mut app = App::new();
    app.add_plugins((TimePlugin, TransformPlugin));
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO));
    app.world_mut()
        .resource_mut::<Time<Virtual>>()
        .set_max_delta(Duration::from_secs(60));
    host::install(&mut app, scene::build(config).unwrap()).unwrap();
    app.update();
    healthy(&app);
    app
}

fn healthy(app: &App) {
    assert!(
        app.world().resource::<host::Health>().failure.is_none(),
        "{:?}",
        app.world().resource::<host::Health>().failure
    );
}

fn frame(app: &mut App) {
    app.insert_resource(TimeUpdateStrategy::ManualDuration(DELTA));
    app.update();
    healthy(app);
}

/// 逐帧推进到条件成立；每帧恰好一拍，超限说明脚本卡死。
fn until(app: &mut App, limit: u32, label: &str, mut done: impl FnMut(&App) -> bool) {
    for _ in 0..limit {
        if done(app) {
            return;
        }
        frame(app);
    }
    panic!("{label}：{limit} 拍内未发生");
}

fn slot(app: &App, role: Role) -> usize {
    app.world()
        .resource::<Script>()
        .actors
        .iter()
        .position(|actor| actor.role == role)
        .unwrap()
}

fn vehicle(app: &App, role: Role) -> VehicleHandle {
    app.world().resource::<Script>().actors[slot(app, role)].vehicle
}

fn phase(app: &App, role: Role) -> Phase {
    app.world().resource::<Script>().actors[slot(app, role)].phase
}

fn session(app: &App) -> &LaneFlowSession {
    app.world().resource::<LaneFlowSession>()
}

fn status(app: &App, role: Role) -> VehicleStatus {
    session(app)
        .world()
        .vehicle(vehicle(app, role))
        .unwrap()
        .status()
}

fn binding(app: &App, role: Role) -> Option<ParkingBinding> {
    session(app).world().parking_binding(vehicle(app, role))
}

fn source(app: &App, role: Role) -> Option<PoseSource> {
    session(app)
        .world()
        .committed_pose_source(vehicle(app, role))
        .unwrap()
}

fn visible(app: &App, role: Role) -> bool {
    app.world().resource::<host::Presentation>().visible[slot(app, role)]
}

fn entity(app: &App, role: Role) -> bevy_ecs::entity::Entity {
    app.world().resource::<host::Fleet>().entities[slot(app, role)]
}

fn transform(app: &App, role: Role) -> Transform {
    *app.world().get::<Transform>(entity(app, role)).unwrap()
}

fn in_batch(app: &App, role: Role) -> bool {
    app.world()
        .resource::<host::Presentation>()
        .poses
        .vehicles()
        .contains(&vehicle(app, role))
}

fn counts(app: &App) -> laneflow_runtime::ParkingFacilityCounts {
    let facility = app.world().resource::<host::Fleet>().facility;
    session(app)
        .world()
        .parking_facility_counts(facility)
        .unwrap()
}

fn parked_virtual(app: &App) -> bool {
    status(app, Role::Virtual) == VehicleStatus::Parked
}

#[test]
fn p01_cli_accepts_bounds_and_rejects_invalid_arguments() {
    let parse = |args: &[&str]| options::parse(args.iter().map(|arg| (*arg).to_owned()), 1_500);
    let plain = parse(&[]).unwrap().unwrap();
    assert!(!plain.is_dark && plain.capture.is_none());
    assert_eq!(parse(&["--help"]).unwrap(), None);
    assert!(parse(&["--look", "dark"]).unwrap().unwrap().is_dark);
    let capture = |args: &[&str]| parse(args).unwrap().unwrap().capture.unwrap();
    assert_eq!(capture(&["--screenshot", "a.png"]).tick, 1_500);
    let last = capture(&["--screenshot", "a.png", "--at-tick", "50000"]);
    assert_eq!(last.tick, 50_000);
    for invalid in [
        &["--at-tick", "1"][..],
        &["--screenshot", "a.jpg"],
        &["--screenshot"],
        &["--screenshot", "a.png", "--at-tick", "50001"],
        &["--screenshot", "a.png", "--at-tick", "-1"],
        &["--look", "dim"],
        &["--cells", "1"],
        &["--help", "--help"],
    ] {
        assert!(parse(invalid).is_err(), "{invalid:?}");
    }
}

#[test]
fn p01_startup_binds_every_vehicle_and_repeats_the_same_plan() {
    let first = app(short());
    let second = app(short());
    let world = first.world();
    let actors = &world.resource::<Script>().actors;
    assert_eq!(actors.len(), 6);
    for (slot, actor) in actors.iter().enumerate() {
        assert_eq!(
            session(&first).vehicle_entity(actor.vehicle),
            Some(world.resource::<host::Fleet>().entities[slot])
        );
        assert_eq!(
            actor.vehicle,
            second.world().resource::<Script>().actors[slot].vehicle
        );
    }
    for role in [Role::Explicit, Role::Virtual, Role::Blocker, Role::Removal] {
        assert_eq!(transform(&first, role), transform(&second, role));
        assert!(visible(&first, role));
    }
    let vehicle_length = world.resource::<host::Fleet>().vehicle_length;
    assert_eq!(
        scene::build(short()).unwrap().vehicle_length,
        vehicle_length
    );
}

#[test]
fn p02_explicit_vehicle_parks_on_its_space_and_returns_to_the_lane_with_the_same_entity() {
    let mut app = app(short());
    let body = entity(&app, Role::Explicit);
    let space = parked_poses(&scene::build(short()).unwrap())[0];
    until(&mut app, 2_000, "显式车到达", |app| {
        let binding = binding(app, Role::Explicit);
        binding.is_some_and(|binding| {
            session(app)
                .world()
                .parking_arrived(vehicle(app, Role::Explicit), binding.target())
        })
    });
    let state = session(&app)
        .world()
        .vehicle(vehicle(&app, Role::Explicit))
        .unwrap();
    assert_eq!(state.progress_mm(), ENTRY_A_MM);
    assert_eq!(state.speed_mm_s(), 0);
    assert!(visible(&app, Role::Explicit));
    frame(&mut app);
    assert_eq!(status(&app, Role::Explicit), VehicleStatus::Parked);
    assert!(matches!(
        source(&app, Role::Explicit),
        Some(PoseSource::Parking { .. })
    ));
    assert!(visible(&app, Role::Explicit));
    assert_eq!(transform(&app, Role::Explicit), space);
    assert_eq!(
        session(&app).vehicle_entity(vehicle(&app, Role::Explicit)),
        Some(body)
    );
    until(&mut app, 2_000, "显式车离场", |app| {
        status(app, Role::Explicit) == VehicleStatus::Active
    });
    let state = session(&app)
        .world()
        .vehicle(vehicle(&app, Role::Explicit))
        .unwrap();
    assert!(state.progress_mm() >= EXIT_A_MM);
    assert_eq!(state.route_edge_index(), 0);
    assert!(matches!(
        source(&app, Role::Explicit),
        Some(PoseSource::Lane { .. })
    ));
    assert!(visible(&app, Role::Explicit));
    assert_eq!(
        session(&app).vehicle_entity(vehicle(&app, Role::Explicit)),
        Some(body)
    );
}

#[test]
fn p03_parked_vehicle_releases_the_lane_for_following_traffic() {
    let mut app = app(SceneConfig {
        laps: 3,
        dwell_ticks: 600,
    });
    until(&mut app, 2_000, "显式车停入", |app| {
        status(app, Role::Explicit) == VehicleStatus::Parked
    });
    let through = vehicle(&app, Role::Through);
    let start = session(&app).world().vehicle(through).unwrap();
    assert_eq!(start.route_edge_index(), 0);
    assert!(start.progress_mm() < ENTRY_A_MM);
    until(&mut app, 500, "过路车通过", |app| {
        session(app).world().vehicle(through).unwrap().progress_mm() > ENTRY_A_MM + 5_000
    });
    assert_eq!(status(&app, Role::Explicit), VehicleStatus::Parked);
}

#[test]
fn p04_p08_virtual_parking_hides_without_touching_identity_or_transform() {
    let mut app = app(short());
    let body = entity(&app, Role::Virtual);
    let handle = vehicle(&app, Role::Virtual);
    until(&mut app, 2_000, "虚拟车停入", parked_virtual);
    assert_eq!(
        binding(&app, Role::Virtual),
        Some(ParkingBinding::Occupied(ParkingTarget::VirtualPool(
            app.world().resource::<host::Fleet>().facility
        )))
    );
    assert!(counts(&app).virtual_pool.occupied >= 1);
    let frozen = transform(&app, Role::Virtual);
    // 车辆已隐藏，连续多帧缺席批次也不等于移除。
    for _ in 0..40 {
        assert!(parked_virtual(&app));
        assert!(source(&app, Role::Virtual).is_none());
        assert!(!in_batch(&app, Role::Virtual));
        assert!(!visible(&app, Role::Virtual));
        assert_eq!(session(&app).vehicle_entity(handle), Some(body));
        assert_eq!(transform(&app, Role::Virtual), frozen);
        frame(&mut app);
    }
}

#[test]
fn p05_early_park_is_rejected_and_changes_nothing() {
    let mut app = app(short());
    until(&mut app, 20, "过早停入", |app| {
        app.world().resource::<Script>().last_rejection.is_some()
    });
    let rejection = app.world().resource::<Script>().last_rejection.unwrap();
    assert_eq!(rejection.role, Role::Virtual);
    assert_eq!(rejection.command, "Park");
    assert_eq!(rejection.error, ParkingError::NotArrived);
    assert_eq!(status(&app, Role::Virtual), VehicleStatus::Active);
    assert!(matches!(
        binding(&app, Role::Virtual),
        Some(ParkingBinding::Reserved(_))
    ));
    assert!(matches!(
        source(&app, Role::Virtual),
        Some(PoseSource::Lane { .. })
    ));
    assert!(visible(&app, Role::Virtual));
}

#[test]
fn p06_p07_blocked_leave_stays_hidden_then_retries_and_reappears_in_the_same_frame() {
    let mut app = app(short());
    let body = entity(&app, Role::Virtual);
    until(&mut app, 2_000, "虚拟离场被拒", |app| {
        app.world()
            .resource::<Script>()
            .last_rejection
            .is_some_and(|rejection| rejection.command == "Leave")
    });
    let rejection = app.world().resource::<Script>().last_rejection.unwrap();
    assert_eq!(rejection.role, Role::Virtual);
    assert_eq!(
        rejection.error,
        ParkingError::LeavePhysicalOverlap {
            blocker: vehicle(&app, Role::Blocker)
        }
    );
    assert!(parked_virtual(&app));
    assert!(!visible(&app, Role::Virtual));
    // 阻挡车在同一拍收到放行并停入，虚拟车下一拍重试。
    assert_eq!(status(&app, Role::Blocker), VehicleStatus::Parked);
    let hidden_at = transform(&app, Role::Virtual);
    until(&mut app, 200, "虚拟车重试成功", |app| {
        if parked_virtual(app) {
            assert!(!visible(app, Role::Virtual));
            assert_eq!(transform(app, Role::Virtual), hidden_at);
        }
        !parked_virtual(app)
    });
    // 离场成功的这一帧：同一 Entity 已可见，Transform 就是本批位姿。
    assert!(visible(&app, Role::Virtual));
    assert_eq!(
        session(&app).vehicle_entity(vehicle(&app, Role::Virtual)),
        Some(body)
    );
    let presentation = app.world().resource::<host::Presentation>();
    let row = presentation
        .poses
        .vehicles()
        .iter()
        .position(|candidate| *candidate == vehicle(&app, Role::Virtual))
        .unwrap();
    let pose = presentation.poses.batch().records()[row].pose();
    assert_eq!(
        transform(&app, Role::Virtual),
        transform_from_pose(pose).unwrap()
    );
    assert_ne!(transform(&app, Role::Virtual), hidden_at);
}

#[test]
fn p09_only_typed_removal_clears_the_mapping_and_destroys_the_entity() {
    let mut app = app(short());
    let handle = vehicle(&app, Role::Removal);
    let body = entity(&app, Role::Removal);
    until(&mut app, 2_000, "移除车停入", |app| {
        status(app, Role::Removal) == VehicleStatus::Parked
    });
    let before = counts(&app).virtual_pool;
    // 停留期间车辆缺席批次，映射和实体都还在。
    assert_eq!(session(&app).vehicle_entity(handle), Some(body));
    assert!(app.world().get_entity(body).is_ok());
    until(&mut app, 200, "移除", |app| {
        phase(app, Role::Removal) == Phase::Removed
    });
    assert_eq!(session(&app).vehicle_entity(handle), None);
    assert!(session(&app).world().vehicle(handle).is_none());
    assert!(app.world().get_entity(body).is_err());
    assert!(!visible(&app, Role::Removal));
    // 虚拟车可能在同一窗口离场，只断言移除车释放了它占用的容量。
    assert!(counts(&app).virtual_pool.occupied < before.occupied);
    for role in [Role::Explicit, Role::Virtual, Role::Blocker, Role::Through] {
        assert!(session(&app).vehicle_entity(vehicle(&app, role)).is_some());
    }
    for _ in 0..30 {
        frame(&mut app);
    }
    let summary = app
        .world()
        .resource::<host::Summary>()
        .current
        .clone()
        .unwrap();
    assert_eq!(summary.rows[slot(&app, Role::Removal)].stage, "removed");
}

fn finish(app: &mut App, limit: u32) {
    until(app, limit, "全部车辆走完", |app| {
        app.world().resource::<Script>().actors.iter().all(|actor| {
            actor.phase == Phase::Removed
                || session(app)
                    .world()
                    .vehicle(actor.vehicle)
                    .unwrap()
                    .status()
                    == VehicleStatus::Completed
        })
    });
    let world = app.world();
    for (slot, actor) in world.resource::<Script>().actors.iter().enumerate() {
        assert!(!world.resource::<host::Presentation>().visible[slot]);
        if actor.phase != Phase::Removed {
            assert_eq!(actor.phase, Phase::Drive);
            assert_eq!(session(app).world().parking_binding(actor.vehicle), None);
            assert!(session(app).vehicle_entity(actor.vehicle).is_some());
        }
    }
}

#[test]
fn p10_finished_routes_stop_reserving_and_hide_with_the_mapping_kept() {
    let mut app = app(short());
    finish(&mut app, 30_000);
}

#[test]
fn p10_longer_run_with_default_dwell_does_not_deadlock() {
    let mut app = app(SceneConfig {
        laps: 6,
        dwell_ticks: SceneConfig::new().dwell_ticks,
    });
    finish(&mut app, 60_000);
}

#[test]
fn p11_classification_rejects_every_combination_outside_the_table() {
    let space = laneflow_static_contract::ParkingSpaceOrdinal::from_raw(0);
    let other = laneflow_static_contract::ParkingSpaceOrdinal::from_raw(1);
    let facility = laneflow_static_contract::ParkingFacilityOrdinal::from_raw(0);
    let lane = Some(PoseSource::Lane {
        edge: LaneEdgeOrdinal::from_raw(0),
        progress_mm: 0,
    });
    let parking = Some(PoseSource::Parking { space });
    let explicit = Some(ParkingBinding::Occupied(ParkingTarget::ExplicitSpace(
        space,
    )));
    let pool = Some(ParkingBinding::Occupied(ParkingTarget::VirtualPool(
        facility,
    )));
    let elsewhere = Some(ParkingBinding::Occupied(ParkingTarget::ExplicitSpace(
        other,
    )));
    use VehicleStatus::{Active, Completed, Parked};
    for (status, binding, source, in_batch, expected) in [
        (Active, None, lane, true, Ok(true)),
        (Parked, explicit, parking, true, Ok(true)),
        (Parked, pool, None, false, Ok(false)),
        (Completed, None, None, false, Ok(false)),
    ] {
        assert_eq!(
            classify(status, binding, source, in_batch).map_err(|_| ()),
            expected.map_err(|_: ()| ())
        );
    }
    for (status, binding, source, in_batch) in [
        // 缺席不能解释成隐藏。
        (Active, None, None, false),
        (Active, None, lane, false),
        (Parked, explicit, parking, false),
        (Parked, pool, None, true),
        (Parked, pool, parking, true),
        (Parked, explicit, None, false),
        (Parked, elsewhere, parking, true),
        (Parked, None, None, false),
        (Active, explicit, lane, true),
        (Completed, None, None, true),
        (Completed, pool, None, false),
    ] {
        assert!(
            classify(status, binding, source, in_batch).is_err(),
            "{status:?} {binding:?} {source:?} {in_batch}"
        );
    }
}

fn committed_view(app: &App) -> (Vec<bool>, Vec<Transform>) {
    let world = app.world();
    let fleet = world.resource::<host::Fleet>();
    (
        world.resource::<host::Presentation>().visible.clone(),
        fleet
            .entities
            .iter()
            .map(|entity| *world.get::<Transform>(*entity).unwrap())
            .collect(),
    )
}

fn assert_rejected(mut app: App, before: &(Vec<bool>, Vec<Transform>), expected: &str) {
    assert_eq!(&committed_view(&app), before);
    let failure = app.world().resource::<host::Health>();
    let detail = &failure.failure.as_ref().expect("必须记录失败").detail;
    assert!(detail.contains(expected), "{detail}");
    assert!(app.world().resource::<host::Summary>().current.is_none());
    host::exit_on_failure(app.world_mut());
    assert!(app.should_exit().is_some_and(|exit| exit.is_error()));
}

/// 另一世界的消费上下文：同修订，只有 `world_id` 不同。
fn foreign_context(app: &App) -> LaneFlowConsumptionContext {
    let session = session(app);
    let revision = session.world().revision();
    let origin = revision.canonical_origin();
    let world = TrafficWorld::install(WorldInstallInput {
        profiles: session.world().profiles().profile_set().clone(),
        revision: Arc::clone(&revision),
        config: WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 1,
            route_capacity: 1,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: 16,
        })
        .expect("有效的交通配置"),
        execution: ExecutionConfig::new(NonZeroU32::MIN),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "scenario://parking-foreign",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .unwrap(),
        },
        world_id: WorldId::new(931),
        policy_selection: session.world().policy_selection(),
    })
    .unwrap();
    LaneFlowSession::new(world, None, LaneFlowSessionConfig::new(NonZeroU32::MIN))
        .unwrap()
        .consumption_context()
}

#[test]
fn p12_stale_context_rejects_the_whole_batch() {
    let mut app = app(short());
    until(&mut app, 2_000, "虚拟车停入", parked_virtual);
    let before = committed_view(&app);
    let context = foreign_context(&app);
    host::present_with(app.world_mut(), context);
    assert_rejected(app, &before, "过期消费上下文");
}

#[test]
fn p12_stale_placement_token_rejects_the_whole_batch_after_the_world_moved() {
    let mut app = app(short());
    until(&mut app, 200, "车辆起步", |app| {
        session(app).world().tick_index() > 100
    });
    let before = committed_view(&app);
    let root = app.world().resource::<host::Fleet>().root;
    app.world_mut().get_mut::<host::Placement>(root).unwrap().0 =
        laneflow_spatial::FramePlacementToken::new(99);
    app.insert_resource(TimeUpdateStrategy::ManualDuration(DELTA));
    app.update();
    assert_rejected(app, &before, "placement token");
}

type TraceRow = Option<(VehicleStatus, u32, Option<ParkingBinding>)>;
type TraceTick = (u64, Vec<TraceRow>);

#[derive(Resource, Default)]
struct Trace(Vec<TraceTick>);

fn record_trace(session: Res<LaneFlowSession>, script: Res<Script>, mut trace: ResMut<Trace>) {
    let rows = script
        .actors
        .iter()
        .map(|actor| {
            session.world().vehicle(actor.vehicle).map(|state| {
                (
                    state.status(),
                    state.progress_mm(),
                    session.world().parking_binding(actor.vehicle),
                )
            })
        })
        .collect();
    trace.0.push((session.world().tick_index(), rows));
}

fn trace_at(delta: Duration, ticks: usize) -> Vec<TraceTick> {
    let mut app = app(short());
    app.init_resource::<Trace>().add_systems(
        LaneFlowFixed,
        record_trace.in_set(LaneFlowFixedSet::Observe),
    );
    app.insert_resource(TimeUpdateStrategy::ManualDuration(delta));
    while app.world().resource::<Trace>().0.len() < ticks {
        app.update();
        healthy(&app);
    }
    let mut trace = app.world_mut().remove_resource::<Trace>().unwrap().0;
    trace.truncate(ticks);
    trace
}

#[test]
fn p13_script_results_do_not_depend_on_the_frame_length() {
    let ticks = 2_500;
    let baseline = trace_at(DELTA, ticks);
    assert_eq!(baseline.len(), ticks);
    assert!(baseline.iter().any(|(_, rows)| {
        rows.iter()
            .any(|row| row.is_some_and(|(status, ..)| status == VehicleStatus::Parked))
    }));
    assert_eq!(baseline, trace_at(Duration::from_millis(33), ticks));
    assert_eq!(baseline, trace_at(Duration::from_millis(64), ticks));
}

#[test]
fn p14_text_counts_hidden_vehicles_and_explains_a_rejected_command() {
    let mut app = app(short());
    let summary = |app: &App| {
        let summary = &app.world().resource::<host::Summary>().current;
        summary.clone().unwrap()
    };
    let start = summary(&app);
    assert_eq!(
        start.hud(),
        "0 of 2 in the garage    0 of 2 at the curb    6 on the road"
    );
    assert!(start.log().ends_with("last rejected: none"));
    until(&mut app, 2_000, "过早停入被拒", |app| {
        app.world().resource::<Script>().last_rejection.is_some()
    });
    assert_eq!(
        summary(&app).hud(),
        "Park refused: the car had not reached the entrance"
    );
    until(&mut app, 2_000, "虚拟车停入", parked_virtual);
    let log = summary(&app).log();
    assert!(log.contains("virtual: parked (virtual) (hidden)"), "{log}");
    until(&mut app, 2_000, "虚拟离场被拒", |app| {
        app.world()
            .resource::<Script>()
            .last_rejection
            .is_some_and(|rejection| rejection.command == "Leave")
    });
    let refused = summary(&app);
    assert_eq!(refused.hud(), "Leave refused: a car was blocking the exit");
    let log = refused.log();
    assert!(
        log.contains("last rejected: virtual Leave at tick"),
        "{log}"
    );
    // 说明只停留几秒，之后换回数量。
    until(&mut app, 300, "换回数量", |app| {
        summary(app).hud().contains("in the garage")
    });
    until(&mut app, 2_000, "移除", |app| {
        phase(app, Role::Removal) == Phase::Removed
    });
    assert!(summary(&app).log().contains("removal: removed"));
}

/// 停在两个泊位上的车的位姿。
fn parked_poses(scene: &Scene) -> [Transform; 2] {
    let mut spatial = SpatialSession::bind(scene.session.world().revision())
        .unwrap()
        .unwrap();
    let inputs = [0, 1]
        .map(|raw| PoseInput::parking(PoseRecordId::new(raw), ParkingSpaceOrdinal::from_raw(raw)));
    let mut batch = CanonicalPoseBatch::new();
    spatial
        .extract_pose_batch(FramePlacementToken::new(1), &inputs, &mut batch)
        .unwrap();
    [0, 1].map(|index| transform_from_pose(batch.records()[index].pose()).unwrap())
}

/// 画面与数据对得上：停好的车在自己的泊位里，车库的坡道接在数据给出的出入口上。
#[test]
fn p15_street_draws_both_spaces_and_the_garage_where_the_data_puts_them() {
    let scene = scene::build(short()).unwrap();
    let street = scene.street().unwrap();
    assert_eq!(street.plan.bays.len(), 2);
    for (car, bay) in parked_poses(&scene).iter().zip(&street.plan.bays) {
        let [near, far, rear, _] = bay.corners;
        // 位姿在泊位前边的正中，车身向后停在框里。
        assert!((car.translation - (near + far) * 0.5).length() < 0.01);
        assert!((far - near).normalize().dot(*car.forward()).abs() < 1.0e-3);
        assert!((far - rear).normalize().dot(*car.forward()) > 0.999);
        assert!((near.distance(far) - scene::SPACE_WIDTH).abs() < 0.01);
        assert!((far.distance(rear) - scene::SPACE_LENGTH).abs() < 0.01);
    }
    const { assert!(scene::SPACE_LENGTH > authoring::VEHICLE_LENGTH) };
    // 两个泊位和两条坡道处，人行道都让出了地方。
    assert_eq!(street.roads.clearings.len(), 4);
    for pose in [scene.garage_entry, scene.garage_exit] {
        let car = transform_from_pose(pose).unwrap();
        let mut clearings = street.roads.clearings.iter();
        assert!(clearings.any(|(at, radius)| at.distance(car.translation) < radius + 6.0));
    }
}
