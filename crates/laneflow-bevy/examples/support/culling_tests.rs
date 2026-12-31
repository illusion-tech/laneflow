use std::{
    num::NonZeroU32,
    sync::{Arc, LazyLock},
    time::Duration,
};

use bevy_app::App;
use bevy_math::{Mat4, Vec3};
use bevy_time::{Time, TimePlugin, TimeUpdateStrategy, Virtual};
use bevy_transform::{TransformPlugin, components::Transform};
use laneflow_bevy::{
    LaneFlowCommittedPoseBatch, LaneFlowConsumptionContext, LaneFlowSession, LaneFlowSessionConfig,
};
use laneflow_runtime::{
    CommittedNetworkSource, ExecutionConfig, PublishedLfcaReference, TrafficWorld, VehicleHandle,
    VehicleState, VehicleStatus, WorldConfig, WorldConfigInput, WorldId, WorldInstallInput,
};
use laneflow_spatial::{CanonicalPoseF32, FramePlacementToken};
use laneflow_static_contract::LaneEdgeOrdinal;

use super::{
    culling_cli::{self, CameraPreset, Cli},
    culling_host as host,
    culling_scene::{self as scene, SceneConfig},
    culling_view::{Eye, Held, LaneChunks, ViewVolume},
    district::{self, District, Size},
    options::{Key, Options},
    orbit::Shot,
    pose,
};

const DELTA: Duration = Duration::from_millis(16);

/// 生成一次，各项测试共用；世界各自安装。
static DISTRICT: LazyLock<District> = LazyLock::new(|| district::network(Size::Small).unwrap());

fn few(vehicles: usize) -> SceneConfig {
    SceneConfig { legs: 4, vehicles }
}

fn app(config: SceneConfig, view: ViewVolume) -> App {
    let mut app = App::new();
    app.add_plugins((TimePlugin, TransformPlugin));
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO));
    app.world_mut()
        .resource_mut::<Time<Virtual>>()
        .set_max_delta(Duration::from_secs(60));
    let scene = scene::build(&DISTRICT, config).unwrap();
    host::install(&mut app, scene, view).unwrap();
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

fn frame(app: &mut App, delta: Duration) {
    app.insert_resource(TimeUpdateStrategy::ManualDuration(delta));
    app.update();
    healthy(app);
}

fn run(app: &mut App, frames: usize) {
    for _ in 0..frames {
        frame(app, DELTA);
    }
}

/// 俯视一个以 `center` 为中心的正方形范围；比透视更容易写出可判定的边界。
fn top_down(center: Vec3, half_width: f32) -> ViewVolume {
    let world_from_view = Transform::from_translation(center + Vec3::Y * 500.0)
        .looking_to(Vec3::NEG_Y, Vec3::NEG_Z)
        .to_matrix();
    // 观察方向是 -Z：把 z 从 -1000..=0 映射到裁剪空间的 1..=0。
    let clip_from_view = Mat4::from_scale(Vec3::new(
        1.0 / half_width,
        1.0 / half_width,
        -1.0 / 1_000.0,
    ));
    ViewVolume::from_clip_from_world(clip_from_view * world_from_view.inverse())
}

fn nowhere() -> ViewVolume {
    top_down(Vec3::new(1.0e6, 0.0, 1.0e6), 1.0)
}

fn full_poses(app: &mut App) -> LaneFlowCommittedPoseBatch {
    let token = app.world().resource::<host::Fleet>().token;
    let mut poses = LaneFlowCommittedPoseBatch::new();
    app.world_mut()
        .resource_mut::<LaneFlowSession>()
        .extract_committed_pose_batch(token, &mut poses)
        .unwrap();
    poses
}

fn states(app: &App) -> Vec<Option<VehicleState>> {
    let world = app.world();
    let session = world.resource::<LaneFlowSession>();
    world
        .resource::<host::Fleet>()
        .vehicles
        .iter()
        .map(|vehicle| session.world().vehicle(*vehicle))
        .collect()
}

fn visible_count(app: &App) -> usize {
    let culling = app.world().resource::<host::Culling>();
    culling.visible.iter().filter(|visible| **visible).count()
}

fn slot(app: &App, vehicle: VehicleHandle) -> usize {
    app.world()
        .resource::<host::Fleet>()
        .vehicles
        .iter()
        .position(|candidate| *candidate == vehicle)
        .unwrap()
}

fn position(pose: CanonicalPoseF32) -> Vec3 {
    let point = pose.position();
    Vec3::new(point.x(), point.y(), point.z())
}

fn summary(app: &App) -> host::FrameSummary {
    app.world()
        .resource::<host::Summary>()
        .current
        .clone()
        .unwrap()
}

#[test]
fn e01_cli_accepts_bounds_and_rejects_invalid_arguments() {
    let parse = |args: &[&str]| culling_cli::parse(args.iter().map(ToString::to_string));
    let Cli::Run(default) = parse(&[]).unwrap() else {
        panic!("default must run");
    };
    assert_eq!(default.size, Size::Small);
    assert_eq!(default.camera, CameraPreset::Junction);
    assert_eq!(default.options, Options::default());
    let Cli::Run(large) = parse(&["--size", "large", "--look", "dark"]).unwrap() else {
        panic!("large must run");
    };
    assert_eq!(large.size, Size::Large);
    assert!(large.options.is_dark);
    assert_eq!(parse(&["--help"]).unwrap(), Cli::Help);
    assert!(!culling_cli::HELP.is_empty());
    let Cli::Run(capture) = parse(&["--screenshot", "a.png", "--camera", "frozen"]).unwrap() else {
        panic!("capture must run");
    };
    assert_eq!(capture.camera, CameraPreset::Frozen);
    let request = capture.options.capture.unwrap();
    assert_eq!(request.path.to_str(), Some("a.png"));
    assert_eq!(request.tick, 1_500);
    for bad in [
        &["--size", "huge"][..],
        &["--size"],
        &["--size", "small", "--size", "large"],
        &["--camera", "top"],
        &["--look", "blue"],
        &["--screenshot", "a.jpg"],
        &["--at-tick", "10"],
        &["--screenshot", "a.png", "--at-tick", "+10"],
        &["--screenshot", "a.png", "--at-tick", "50001"],
        &["--unknown"],
    ] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn e01_a_recording_takes_a_range_of_ticks_and_the_keys_pressed_in_it() {
    let parse = |line: &str| culling_cli::parse(line.split_whitespace().map(str::to_owned));
    let Cli::Run(run) =
        parse("--record frames --ticks 100..200 --press 150:2 --press 120:F").unwrap()
    else {
        panic!("recording must run");
    };
    let request = run.options.record.unwrap();
    assert_eq!(request.directory.to_str(), Some("frames"));
    assert_eq!(request.ticks, 100..200);
    assert_eq!(request.presses, [(120, Key::F), (150, Key::Two)]);
    for bad in [
        "--record frames",
        "--ticks 100..200",
        "--record frames --ticks 200..100",
        "--record frames --ticks 100",
        "--record frames --ticks 0..50001",
        "--record frames --ticks 100..200 --press 200:F",
        "--record frames --ticks 100..200 --press 150:Q",
        "--record frames --ticks 100..200 --press 150",
        "--press 150:F",
        "--record frames --ticks 100..200 --screenshot a.png",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn e01_a_key_is_only_accepted_on_a_tick_that_is_saved() {
    let presses = |ticks: &str, tick: u64| {
        let line = format!("--record frames --ticks {ticks} --press {tick}:F");
        culling_cli::parse(line.split_whitespace().map(str::to_owned)).is_ok()
    };
    // 100、102、104……198 存图，最后一张之后的 199 没有画面。
    for (tick, is_saved) in [
        (100, true),
        (125, false),
        (126, true),
        (198, true),
        (199, false),
    ] {
        assert_eq!(presses("100..200", tick), is_saved, "{tick}");
    }
    // 从起点数起，起点是奇数时存的就是奇数拍。
    for (tick, is_saved) in [(101, true), (102, false), (103, true), (104, false)] {
        assert_eq!(presses("101..105", tick), is_saved, "{tick}");
    }
}

#[test]
fn e01_a_recording_does_not_mix_with_the_frames_of_an_earlier_one() {
    let directory = std::env::temp_dir().join(format!("laneflow-record-{}", std::process::id()));
    let record = || {
        let path = directory.to_str().unwrap();
        let args = ["--record", path, "--ticks", "100..106"];
        culling_cli::parse(args.map(str::to_owned))
    };
    assert!(record().is_ok(), "目录还不存在");
    std::fs::create_dir(&directory).unwrap();
    assert!(record().is_ok(), "目录是空的");
    // 上一次录了五张，这一次只有三张。
    let frames = [0, 1, 2, 3, 4].map(|index| directory.join(format!("{index:05}.png")));
    for frame in &frames {
        std::fs::write(frame, "earlier").unwrap();
    }
    let refused = record().is_err();
    let is_kept = frames
        .iter()
        .all(|frame| std::fs::read_to_string(frame).is_ok_and(|text| text == "earlier"));
    std::fs::remove_dir_all(&directory).unwrap();
    assert!(refused && is_kept, "拒绝：{refused}，旧文件还在：{is_kept}");
}

#[test]
fn e01_startup_binds_every_vehicle_and_repeats_the_same_plan() {
    let first = app(few(32), ViewVolume::ALL);
    let second = app(few(32), ViewVolume::ALL);
    assert_eq!(states(&first), states(&second));
    let fleet = first.world().resource::<host::Fleet>();
    assert_eq!(fleet.vehicles.len(), 32);
    let session = first.world().resource::<LaneFlowSession>();
    for (vehicle, entity) in fleet.vehicles.iter().zip(&fleet.entities) {
        assert_eq!(session.vehicle_entity(*vehicle), Some(*entity));
    }
    assert_eq!(visible_count(&first), 32);
}

#[test]
fn e01_default_traffic_fits_both_sizes() {
    let small = scene::build(&DISTRICT, SceneConfig::default()).unwrap();
    let large = district::network(Size::Large).unwrap();
    let large = scene::build(&large, SceneConfig::default()).unwrap();
    assert!(small.vehicles.len() > 400, "{}", small.vehicles.len());
    assert!(large.vehicles.len() > small.vehicles.len() * 4);
}

#[test]
fn e02_selection_is_conservative_and_a_local_view_selects_fewer() {
    let mut app = app(few(64), ViewVolume::ALL);
    run(&mut app, 30);
    let total = app.world().resource::<host::Fleet>().vehicles.len();
    let anchor = position(full_poses(&mut app).batch().records()[0].pose());
    for half_width in [30.0, 120.0, 260.0] {
        let view = top_down(anchor, half_width);
        app.insert_resource(view.clone());
        run(&mut app, 3);
        let poses = full_poses(&mut app);
        let length = app.world().resource::<host::Fleet>().vehicle_length;
        let selected = app.world().resource::<host::Culling>().selected.clone();
        for (vehicle, record) in poses.vehicles().iter().zip(poses.batch().records()) {
            let point = position(record.pose());
            // 车身从前保险杠向后延伸，车长范围内都可能在视域中。
            if view.intersects(point - length, point + length) {
                assert!(selected.contains(vehicle), "漏选 {vehicle:?} at {point:?}");
            }
        }
        assert!(
            selected.len() < total,
            "half_width={half_width}: {} of {total}",
            selected.len()
        );
        assert!(!selected.is_empty());
    }
}

#[test]
fn e03_periodic_audit_matches_full_extraction_and_output_keeps_selection_order() {
    let mut app = app(few(32), ViewVolume::ALL);
    run(&mut app, 2);
    let anchor = position(full_poses(&mut app).batch().records()[0].pose());
    app.insert_resource(top_down(anchor, 120.0));
    run(&mut app, 200);
    let culling = app.world().resource::<host::Culling>();
    assert!(culling.audits >= 3, "audits={}", culling.audits);
    assert_eq!(culling.poses.vehicles(), culling.selected);
    let selected = culling.poses.vehicles().to_vec();
    let output: Vec<_> = culling
        .poses
        .batch()
        .records()
        .iter()
        .map(|record| record.pose())
        .collect();
    let full = full_poses(&mut app);
    for (vehicle, pose) in selected.iter().zip(output) {
        let row = full
            .vehicles()
            .iter()
            .position(|candidate| candidate == vehicle)
            .unwrap();
        assert_eq!(full.batch().records()[row].pose(), pose);
    }
    let summary = summary(&app);
    assert!(summary.full_time.is_some());
    assert!(summary.frame >= 180);
    assert!(summary.steps <= 8);
    assert!(summary.backlog < DELTA);
    assert!(summary.log().contains("not performance evidence"));
}

#[test]
fn hud_reports_whether_the_selection_view_is_frozen_in_the_same_frame() {
    let mut app = app(few(16), ViewVolume::ALL);
    assert_eq!(summary(&app).hud(), "16 of 16 vehicles extracted");
    app.world_mut().resource_mut::<host::ViewControl>().frozen = true;
    frame(&mut app, Duration::ZERO);
    assert!(summary(&app).hud().ends_with("\nview frozen"));
    app.world_mut().resource_mut::<host::ViewControl>().frozen = false;
    frame(&mut app, Duration::ZERO);
    assert!(!summary(&app).hud().contains("frozen"));
}

#[test]
fn e04_leaving_and_returning_keeps_identity_and_shows_the_latest_pose() {
    let mut app = app(few(32), ViewVolume::ALL);
    run(&mut app, 5);
    let binding: Vec<_> = {
        let world = app.world();
        let session = world.resource::<LaneFlowSession>();
        world
            .resource::<host::Fleet>()
            .vehicles
            .iter()
            .map(|vehicle| session.vehicle_entity(*vehicle))
            .collect()
    };
    app.insert_resource(nowhere());
    frame(&mut app, DELTA);
    assert_eq!(visible_count(&app), 0);
    let hidden = committed_view(&app).1;
    run(&mut app, 300);
    // 隐藏期间不写 Transform，也不改变绑定。
    assert_eq!(committed_view(&app).1, hidden);
    {
        let world = app.world();
        let session = world.resource::<LaneFlowSession>();
        let fleet = world.resource::<host::Fleet>();
        for (index, vehicle) in fleet.vehicles.iter().enumerate() {
            assert_eq!(session.vehicle_entity(*vehicle), binding[index]);
        }
    }
    app.insert_resource(ViewVolume::ALL);
    frame(&mut app, Duration::ZERO);
    assert_eq!(visible_count(&app), 32);
    let poses = full_poses(&mut app);
    let mut moved = 0;
    for (vehicle, record) in poses.vehicles().iter().zip(poses.batch().records()) {
        let index = slot(&app, *vehicle);
        let entity = app.world().resource::<host::Fleet>().entities[index];
        let transform = app.world().get::<Transform>(entity).unwrap();
        assert_eq!(
            *transform,
            pose::transform_from_pose(record.pose()).unwrap()
        );
        moved += usize::from(*transform != hidden[index]);
    }
    assert!(moved > 0, "车辆在隐藏期间应继续推进");
}

#[test]
fn e05_empty_selection_succeeds_hides_everything_and_traffic_continues() {
    let mut app = app(few(16), nowhere());
    run(&mut app, 20);
    let summary = summary(&app);
    assert_eq!((summary.selected, summary.output), (0, 0));
    assert_eq!(summary.total, 16);
    assert!(summary.tick > 0);
    assert_eq!(visible_count(&app), 0);
    let culling = app.world().resource::<host::Culling>();
    assert!(culling.poses.batch().records().is_empty());
    app.insert_resource(ViewVolume::ALL);
    frame(&mut app, Duration::ZERO);
    assert_eq!(visible_count(&app), 16);
}

#[test]
fn e06_completed_vehicles_hide_keep_binding_and_leave_the_selection() {
    let mut app = app(
        SceneConfig {
            legs: 1,
            vehicles: 16,
        },
        ViewVolume::ALL,
    );
    let mut completed = None;
    for _ in 0..30_000 {
        frame(&mut app, DELTA * 4);
        let world = app.world();
        let session = world.resource::<LaneFlowSession>();
        completed = world
            .resource::<host::Fleet>()
            .vehicles
            .iter()
            .copied()
            .find(|vehicle| {
                session
                    .world()
                    .vehicle(*vehicle)
                    .is_some_and(|state| state.status() == VehicleStatus::Completed)
            });
        if completed.is_some() {
            break;
        }
    }
    let completed = completed.expect("有界窗口内应有车辆完成路线");
    let index = slot(&app, completed);
    frame(&mut app, Duration::ZERO);
    let world = app.world();
    let culling = world.resource::<host::Culling>();
    assert!(!culling.visible[index]);
    assert!(!culling.selected.contains(&completed));
    assert_eq!(
        world
            .resource::<LaneFlowSession>()
            .vehicle_entity(completed),
        Some(world.resource::<host::Fleet>().entities[index])
    );
    assert!(culling.visible.iter().any(|visible| *visible));
}

fn committed_view(app: &App) -> (Vec<bool>, Vec<Transform>) {
    let world = app.world();
    let fleet = world.resource::<host::Fleet>();
    (
        world.resource::<host::Culling>().visible.clone(),
        fleet
            .entities
            .iter()
            .map(|entity| *world.get::<Transform>(*entity).unwrap())
            .collect(),
    )
}

/// 车辆已隐藏且世界继续推进的基线：此后一旦恢复全量视域，任何部分写入都能被看出来。
fn rejection_rig() -> (App, (Vec<bool>, Vec<Transform>)) {
    let mut app = app(few(16), ViewVolume::ALL);
    run(&mut app, 5);
    app.insert_resource(nowhere());
    run(&mut app, 120);
    let before = committed_view(&app);
    assert!(before.0.iter().all(|visible| !visible));
    app.insert_resource(ViewVolume::ALL);
    (app, before)
}

/// 触发失败后断言表现零写入、记录首错，并请求非零退出。
fn assert_rejected(mut app: App, before: &(Vec<bool>, Vec<Transform>), expected: &str) {
    assert_eq!(&committed_view(&app), before);
    let detail = app
        .world()
        .resource::<host::Health>()
        .failure
        .as_ref()
        .expect("必须记录失败")
        .detail
        .clone();
    assert!(detail.contains(expected), "{detail}");
    assert!(
        app.world()
            .resource::<host::Health>()
            .failure
            .as_ref()
            .is_some_and(|failure| failure.tick > 0)
    );
    assert!(app.world().resource::<host::Summary>().current.is_none());
    host::exit_on_failure(app.world_mut());
    assert!(app.should_exit().is_some_and(|exit| exit.is_error()));
}

/// 另一世界的消费上下文：同修订、同策略，只有 `world_id` 不同。
fn foreign_context(app: &App) -> LaneFlowConsumptionContext {
    let session = app.world().resource::<LaneFlowSession>();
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
                "scenario://culling-foreign",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .unwrap(),
        },
        world_id: WorldId::new(930),
        policy_selection: session.world().policy_selection(),
    })
    .unwrap();
    LaneFlowSession::new(world, None, LaneFlowSessionConfig::new(NonZeroU32::MIN))
        .unwrap()
        .consumption_context()
}

#[test]
fn e07_stale_context_rejects_the_whole_batch() {
    let (mut app, before) = rejection_rig();
    let foreign = foreign_context(&app);
    host::present_with(app.world_mut(), foreign);
    assert_rejected(app, &before, "StalePoseSelectionContext");
}

#[test]
fn e07_stale_placement_token_rejects_the_whole_batch() {
    let (mut app, before) = rejection_rig();
    let root = app.world().resource::<host::Fleet>().root;
    app.world_mut()
        .entity_mut(root)
        .insert(host::Placement(FramePlacementToken::new(99)));
    let context = app
        .world()
        .resource::<LaneFlowSession>()
        .consumption_context();
    host::present_with(app.world_mut(), context);
    assert_rejected(app, &before, "placement token");
}

#[test]
fn e07_lost_binding_rejects_the_whole_batch_even_for_later_vehicles() {
    let (mut app, before) = rejection_rig();
    let vehicle = *app
        .world()
        .resource::<host::Fleet>()
        .vehicles
        .last()
        .unwrap();
    app.world_mut()
        .resource_mut::<LaneFlowSession>()
        .unbind_vehicle(vehicle)
        .unwrap();
    let context = app
        .world()
        .resource::<LaneFlowSession>()
        .consumption_context();
    host::present_with(app.world_mut(), context);
    assert_rejected(app, &before, "位姿缺少绑定");
}

#[test]
fn e07_non_finite_axes_are_rejected_before_any_write() {
    for (position, tangent, up) in [
        (Vec3::NAN, Vec3::X, Vec3::Y),
        (Vec3::ZERO, Vec3::INFINITY, Vec3::Y),
        (Vec3::ZERO, Vec3::ZERO, Vec3::Y),
        (Vec3::ZERO, Vec3::Y, Vec3::Y),
    ] {
        assert!(pose::transform_from_axes(position, tangent, up).is_err());
    }
    assert!(pose::transform_from_axes(Vec3::ZERO, Vec3::X, Vec3::Y).is_ok());
}

#[test]
fn e08_selection_does_not_change_traffic() {
    let mut full = app(few(32), ViewVolume::ALL);
    let mut hidden = app(few(32), nowhere());
    let mut moving = app(few(32), ViewVolume::ALL);
    let anchor = position(full_poses(&mut moving).batch().records()[0].pose());
    let signals = |app: &App| {
        app.world()
            .resource::<LaneFlowSession>()
            .world()
            .committed_signal_groups()
            .as_slice()
            .to_vec()
    };
    for index in 0..600_usize {
        moving.insert_resource(if index % 90 < 45 {
            top_down(anchor, 40.0 + index as f32 * 0.2)
        } else {
            nowhere()
        });
        let delta = DELTA * [1, 0, 2, 4, 1][index % 5];
        frame(&mut full, delta);
        frame(&mut hidden, delta);
        frame(&mut moving, delta);
        let expected = states(&full);
        assert_eq!(states(&hidden), expected, "frame {index}");
        assert_eq!(states(&moving), expected, "frame {index}");
        assert_eq!(signals(&hidden), signals(&full));
        assert_eq!(signals(&moving), signals(&full));
    }
    assert!(
        full.world()
            .resource::<LaneFlowSession>()
            .world()
            .tick_index()
            > 0
    );
}

#[test]
fn chunks_report_lanes_outside_the_table_and_clamp_progress_to_the_last_chunk() {
    let lanes = vec![vec![Vec3::ZERO, Vec3::new(60.0, 0.0, 0.0)]];
    let mut chunks = LaneChunks::build(&lanes, &[60_000], 1.0).unwrap();
    let edge = LaneEdgeOrdinal::from_raw(0);
    chunks.refresh(&ViewVolume::ALL);
    assert_eq!(chunks.is_visible(edge, 60_000), Some(true));
    assert_eq!(chunks.is_visible(LaneEdgeOrdinal::from_raw(1), 0), None);
    chunks.refresh(&top_down(Vec3::ZERO, 10.0));
    assert_eq!(chunks.is_visible(edge, 0), Some(true));
    assert_eq!(chunks.is_visible(edge, 59_000), Some(false));
    assert!(LaneChunks::build(&lanes, &[], 1.0).is_err());
}

/// 选车的视域与画出来的轮廓是同一个：轮廓往里一点的地面在视域内，往外一点的在视域外。
fn assert_same_view(view: &ViewVolume, corners: &[Vec3; 4]) {
    let is_inside = |at: Vec3| view.intersects(at, at);
    let middle = corners.iter().sum::<Vec3>() * 0.25;
    for (index, &corner) in corners.iter().enumerate() {
        let edge = corner.midpoint(corners[(index + 1) % 4]);
        for at in [corner, edge] {
            assert!(at.y.abs() < 0.1, "轮廓落在地面上：{at}");
            assert!(is_inside(middle.lerp(at, 0.99)), "{at}");
            assert!(!is_inside(middle.lerp(at, 1.01)), "{at}");
        }
    }
}

/// 镜头移动和窗口变形的同时冻结：视域与轮廓都停在冻结那一帧，解冻后回到当前机位。
#[test]
fn a_view_frozen_while_the_camera_moves_matches_its_outline() {
    let eye = |frame: u8| Eye {
        transform: Shot {
            focus: Vec3::new(f32::from(frame) * 30.0, 0.0, f32::from(frame) * -12.0),
            distance: 200.0 + f32::from(frame) * 9.0,
            yaw: f32::from(frame) * 0.2,
            elevation: 0.8,
        }
        .transform(),
        aspect: 1.0 + f32::from(frame) * 0.1,
    };
    let mut held = Held::default();
    for frame in 0..9 {
        let is_frozen = (3..7).contains(&frame);
        let view = held.follow(eye(frame), is_frozen).volume();
        let expected = eye(if is_frozen { 3 } else { frame });
        assert_eq!(view, expected.volume(), "{frame}");
        assert_eq!(held.0, is_frozen.then_some(expected), "{frame}");
        assert_same_view(&view, &expected.footprint());
    }
}
