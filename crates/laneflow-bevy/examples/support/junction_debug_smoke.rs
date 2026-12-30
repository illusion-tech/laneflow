//! `junction_debug` 示例的无窗口 smoke（#285 阶段二 §4 硬不变量）。
//!
//! headless App + ManualDuration；overlay 开/关两跑同输入，对拍
//! `deterministic_state_digest` 与每拍观测摘要（transition 事件 kind 序列 +
//! 决策批次计数）。测试 target 不能依赖 optional bevy facade，因此以最小镜像
//! 系统复现 overlay 的 Session 访问面：只读 `junction_observation` /
//! `committed_signal_groups` / 封闭 pose 提取 + 写独立 ECS 实体。

#[path = "junction_debug_scene.rs"]
mod junction_debug_scene;
#[path = "random.rs"]
#[allow(dead_code)]
mod random;
#[path = "street/mod.rs"]
mod street;

use std::{collections::BTreeSet, time::Duration};

use bevy_app::App;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    query::With,
    resource::Resource,
    schedule::IntoScheduleConfigs,
    system::{Commands, Local, Query, Res, ResMut},
};
use bevy_time::{TimePlugin, TimeUpdateStrategy};
use bevy_transform::{TransformPlugin, components::Transform};
use laneflow_bevy::{
    LaneFlowCommittedPoseBatch, LaneFlowFixed, LaneFlowFixedSet, LaneFlowPlugin, LaneFlowSession,
};
use laneflow_runtime::{VehicleHandle, WorldPolicySelection, deterministic_state_digest};
use laneflow_spatial::FramePlacementToken;

/// 跨帧复用的提取缓冲（adapter-api §6 稳定容量合同）。
#[derive(Resource, Default)]
struct PoseBuffer(LaneFlowCommittedPoseBatch);

#[derive(Resource)]
struct SpawnedPlan(Box<[junction_debug_scene::SpawnedVehicle]>);

#[derive(Resource)]
struct ProxyMap(std::collections::HashMap<VehicleHandle, Entity>);

/// overlay 开/关开关；两跑唯一差异输入。
#[derive(Resource)]
struct OverlaySwitch(bool);

#[derive(Component)]
struct OverlayMarker;

/// 镜像 overlay 面板的数据源（每拍决策聚合 + 信号状态）。
#[derive(Resource, Default)]
struct MirrorPanel {
    content: String,
    decision_ticks: u64,
}

/// 每拍观测摘要：两跑对拍的 transition/决策证据。
#[derive(Resource, Default)]
struct TickObservations(Vec<TickObservation>);

#[derive(Clone, Debug, Eq, PartialEq)]
struct TickObservation {
    tick: u64,
    waiting_decisions: usize,
    conflict_decisions: usize,
    /// (车辆身份, outcome) 行；保留身份以便按 spawn 角色限定断言。
    waiting_rows: Vec<(String, String)>,
    conflict_rows: Vec<(String, String)>,
    transitions: Vec<String>,
}

fn setup_proxies(
    mut commands: Commands,
    plan: Res<SpawnedPlan>,
    mut session: ResMut<LaneFlowSession>,
) {
    let mut map = std::collections::HashMap::with_capacity(plan.0.len());
    for spawned in plan.0.iter() {
        let entity = commands.spawn(Transform::IDENTITY).id();
        session
            .bind_vehicle_entity(spawned.vehicle, entity)
            .expect("bind spawned vehicle");
        map.insert(spawned.vehicle, entity);
    }
    commands.insert_resource(ProxyMap(map));
}

fn sync_proxies(
    mut session: ResMut<LaneFlowSession>,
    mut poses: ResMut<PoseBuffer>,
    proxies: Res<ProxyMap>,
    mut transforms: Query<&mut Transform>,
) {
    session
        .extract_committed_pose_batch(FramePlacementToken::new(1), &mut poses.0)
        .expect("extract");
    for (vehicle, entity) in proxies.0.iter() {
        let Some(index) = poses.0.vehicles().iter().position(|v| v == vehicle) else {
            continue;
        };
        let Some(record) = poses.0.batch().records().get(index) else {
            continue;
        };
        if let Ok(mut transform) = transforms.get_mut(*entity) {
            let position = record.pose().position();
            *transform = Transform::from_xyz(position.x(), position.y(), position.z());
        }
    }
}

/// 两跑都运行的每拍观测收集（测试 oracle，只读 Session）。
fn collect_tick_observations(
    session: Res<LaneFlowSession>,
    mut observed: ResMut<TickObservations>,
) {
    let view = session.junction_observation();
    let waiting_rows: Vec<(String, String)> = view
        .latest_waiting_decisions()
        .iter()
        .map(|decision| {
            (
                format!("{:?}", decision.vehicle()),
                format!("{:?}", decision.outcome()),
            )
        })
        .collect();
    let conflict_rows: Vec<(String, String)> = view
        .latest_conflict_decisions()
        .iter()
        .map(|decision| {
            (
                format!("{:?}", decision.vehicle()),
                format!("{:?}", decision.outcome()),
            )
        })
        .collect();
    let transitions: Vec<String> = view
        .latest_transition_events()
        .iter()
        .map(|event| format!("{:?}", event.kind()))
        .collect();
    observed.0.push(TickObservation {
        tick: view.context().tick_index(),
        waiting_decisions: waiting_rows.len(),
        conflict_decisions: conflict_rows.len(),
        waiting_rows,
        conflict_rows,
        transitions,
    });
}

/// overlay 打开的镜像：每拍消费 junction_observation 写面板资源。
fn mirror_overlay_observe(
    switch: Res<OverlaySwitch>,
    session: Res<LaneFlowSession>,
    plan: Res<SpawnedPlan>,
    mut panel: ResMut<MirrorPanel>,
) {
    if !switch.0 {
        panel.content.clear();
        return;
    }
    let view = session.junction_observation();
    // 按车聚合：每拍对整个决策批次建一次索引（观测合同 §3）。
    let mut by_vehicle: std::collections::HashMap<VehicleHandle, usize> =
        std::collections::HashMap::new();
    for decision in view.latest_waiting_decisions() {
        *by_vehicle.entry(decision.vehicle()).or_default() += 1;
    }
    for decision in view.latest_conflict_decisions() {
        *by_vehicle.entry(decision.vehicle()).or_default() += 1;
    }
    if !by_vehicle.is_empty() {
        panel.decision_ticks += 1;
    }
    let selected = session.world().live_vehicles().first().copied();
    let role = selected.and_then(|vehicle| {
        plan.0
            .iter()
            .find(|spawned| spawned.vehicle == vehicle)
            .map(|spawned| spawned.role.tag())
    });
    panel.content = format!(
        "tick={} selected={selected:?} role={} signals={}",
        view.context().tick_index(),
        role.unwrap_or("none"),
        session.world().committed_signal_groups().as_slice().len()
    );
}

/// overlay 打开的镜像：静态标记实体按世代维护（写独立 ECS 实体）。
fn mirror_overlay_static(
    switch: Res<OverlaySwitch>,
    session: Res<LaneFlowSession>,
    mut commands: Commands,
    mut cache: Local<Option<u64>>,
    markers: Query<Entity, With<OverlayMarker>>,
) {
    let generation = session.world().world_generation().get();
    if !switch.0 {
        if cache.is_some() {
            for entity in &markers {
                commands.entity(entity).despawn();
            }
            *cache = None;
        }
        return;
    }
    if *cache == Some(generation) {
        return;
    }
    for entity in &markers {
        commands.entity(entity).despawn();
    }
    *cache = Some(generation);
    let zone_count = session.junction_observation().waiting_zones().count();
    for _ in 0..zone_count {
        commands.spawn((Transform::IDENTITY, OverlayMarker));
    }
}

struct RunOutcome {
    digest: String,
    observations: Vec<TickObservation>,
    decision_ticks: u64,
    panel_content: String,
    first_transform: [f32; 3],
    last_transform: [f32; 3],
    steps: u32,
    marker_count: usize,
    /// 许可左转 spawn 车的句柄文本（观测行按此限定车辆身份）。
    permissive_handle: String,
}

/// 每帧 8 个 fixed step（8 × 16 ms）；约 3_300 tick 后车辆到达机动门，
/// 决策批次与 transition 事件积累完成。
const FRAME_DELTA_MS: u64 = 128;
const FRAMES: usize = 700;

fn proxy_translation(app: &App, proxy: Entity) -> [f32; 3] {
    let transform = app.world().get::<Transform>(proxy).expect("transform");
    [
        transform.translation.x,
        transform.translation.y,
        transform.translation.z,
    ]
}

fn run(overlay: bool) -> RunOutcome {
    let scene = junction_debug_scene::build().expect("native example initialization");
    let permissive_handle = scene
        .spawned
        .iter()
        .find(|spawned| spawned.role == junction_debug_scene::VehicleRole::PermissiveLeft)
        .map(|spawned| format!("{:?}", spawned.vehicle))
        .expect("permissive-left in spawn plan");
    let mut app = App::new();
    app.add_plugins((TimePlugin, TransformPlugin, LaneFlowPlugin));
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
        FRAME_DELTA_MS,
    )));
    app.insert_resource(SpawnedPlan(scene.spawned));
    app.insert_resource(OverlaySwitch(overlay));
    app.insert_resource(scene.session);
    app.init_resource::<PoseBuffer>();
    app.init_resource::<TickObservations>();
    app.init_resource::<MirrorPanel>();
    app.add_systems(bevy_app::Startup, setup_proxies);
    app.add_systems(bevy_app::Update, (sync_proxies, mirror_overlay_static));
    app.add_systems(
        LaneFlowFixed,
        (
            collect_tick_observations.in_set(LaneFlowFixedSet::Observe),
            mirror_overlay_observe.in_set(LaneFlowFixedSet::Observe),
        ),
    );

    app.update();
    let proxy = {
        let map = app.world().resource::<ProxyMap>();
        *map.0.values().next().expect("one proxy")
    };
    let first_transform = proxy_translation(&app, proxy);
    for _ in 0..FRAMES {
        app.update();
    }
    let last_transform = proxy_translation(&app, proxy);
    let digest = {
        let session = app.world().resource::<LaneFlowSession>();
        let snapshot = session.world().capture_snapshot().expect("snapshot");
        format!(
            "{:x}",
            deterministic_state_digest(&snapshot).expect("digest")
        )
    };
    let steps = app
        .world()
        .resource::<LaneFlowSession>()
        .frame_report()
        .steps_run();
    let marker_count = {
        let mut query = app.world_mut().query::<&OverlayMarker>();
        query.iter(app.world()).count()
    };
    RunOutcome {
        digest,
        observations: app.world().resource::<TickObservations>().0.clone(),
        decision_ticks: app.world().resource::<MirrorPanel>().decision_ticks,
        panel_content: app.world().resource::<MirrorPanel>().content.clone(),
        first_transform,
        last_transform,
        steps,
        marker_count,
        permissive_handle,
    }
}

#[test]
fn scene_spawns_fixed_plan_on_pinned_policy() {
    let scene = junction_debug_scene::build().expect("native example initialization");
    assert!(matches!(
        scene.session.world().policy_selection(),
        WorldPolicySelection::Pinned(_)
    ));
    assert_eq!(scene.session.world().live_vehicles().len(), 4);
    assert_eq!(scene.spawned.len(), 4);
    let mut slots = BTreeSet::new();
    for spawned in scene.spawned.iter() {
        assert!(slots.insert((spawned.route_id, spawned.slot_id)));
    }
    // 边名映射覆盖 catalog 路线的全部 39 条边（含外环准入与锥形边）。
    let ordinals = junction_debug_scene::edge_ordinals(&scene.session.world().revision());
    assert_eq!(ordinals.len(), 39);
    assert!(ordinals.contains_key("loop-es-i0"));
    assert!(ordinals.contains_key("e-in-i0"));
    assert!(ordinals.contains_key("s-out"));
}

#[test]
fn overlay_toggle_preserves_runtime_digest_and_event_summary() {
    let with_overlay = run(true);
    let without_overlay = run(false);
    assert!(
        with_overlay.steps > 0 && without_overlay.steps > 0,
        "LaneFlowFixed schedule must step TrafficWorld"
    );
    assert_eq!(
        with_overlay.observations.len(),
        without_overlay.observations.len(),
        "两跑步进拍数必须一致"
    );
    assert!(
        with_overlay.observations.len() > 1_000,
        "积累拍数不足：{}",
        with_overlay.observations.len()
    );
    // 硬不变量（§4）：相同命令输入下 overlay 开/关的 Runtime 状态与事件摘要一致。
    assert_eq!(
        with_overlay.digest, without_overlay.digest,
        "overlay 开/关两跑 deterministic_state_digest 必须一致"
    );
    assert_eq!(
        with_overlay.observations, without_overlay.observations,
        "overlay 开/关两跑每拍 transition/决策摘要必须一致"
    );
    // overlay 镜像真正运行并写入了独立实体与面板。
    assert!(with_overlay.marker_count > 0, "overlay 静态标记实体缺失");
    assert!(
        !with_overlay.panel_content.is_empty(),
        "overlay 面板数据源必须非空"
    );
    // 车辆 Transform 随推进移动。
    assert_ne!(
        with_overlay.first_transform, with_overlay.last_transform,
        "proxy Transform must change after runtime steps"
    );
    // 足够拍数后决策批次非空（面板数据源）。
    assert!(
        with_overlay.decision_ticks > 0,
        "决策批次在 {} 拍内必须至少一拍非空",
        with_overlay.observations.len()
    );
    let transitions: usize = with_overlay
        .observations
        .iter()
        .map(|observation| observation.transitions.len())
        .sum();
    assert!(transitions > 0, "transition 事件摘要必须至少一条");
}

#[test]
fn fixed_plan_vehicles_reach_gates_and_evaluate_decisions() {
    // 许可左转车是 spawn 计划第三辆：其许可门对向的东→西直行车与它在观察窗内
    // 相遇，先 NoGrant 后通过；保护左转车进待转区等待放行。
    let outcome = run(true);
    let gate_crossed = outcome
        .observations
        .iter()
        .flat_map(|observation| observation.transitions.iter())
        .filter(|kind| kind.starts_with("GateCrossed"))
        .count();
    let conflict_decisions: usize = outcome
        .observations
        .iter()
        .map(|observation| observation.conflict_decisions)
        .sum();
    let waiting_decisions: usize = outcome
        .observations
        .iter()
        .map(|observation| observation.waiting_decisions)
        .sum();
    // 先 NoGrant 后通过：同一辆 PermissiveLeft spawn 车（按句柄身份限定，不接受
    // 任意车辆凑出的顺序）先收到 NoGrant，之后收到 Granted。
    let permissive = &outcome.permissive_handle;
    let no_grant_ticks: Vec<u64> = outcome
        .observations
        .iter()
        .filter(|observation| {
            observation
                .conflict_rows
                .iter()
                .any(|(vehicle, outcome)| vehicle == permissive && outcome.starts_with("NoGrant"))
        })
        .map(|observation| observation.tick)
        .collect();
    let granted_ticks: Vec<u64> = outcome
        .observations
        .iter()
        .filter(|observation| {
            observation
                .conflict_rows
                .iter()
                .any(|(vehicle, outcome)| vehicle == permissive && outcome == "Granted")
        })
        .map(|observation| observation.tick)
        .collect();
    assert!(
        gate_crossed > 0,
        "车辆必须在观察窗内跨过至少一道机动门（GateCrossed）"
    );
    assert!(
        conflict_decisions > 0,
        "许可左转车必须在其许可门处产生冲突决策评估"
    );
    assert!(
        waiting_decisions > 0,
        "保护左转车必须在待转区门处产生 Waiting 决策评估"
    );
    assert!(
        !no_grant_ticks.is_empty() && !granted_ticks.is_empty(),
        "许可左转必须同时经历 NoGrant 评估与 Granted（no_grant={no_grant_ticks:?} granted={granted_ticks:?}）"
    );
    assert!(
        no_grant_ticks
            .iter()
            .any(|no_grant| granted_ticks.iter().any(|granted| no_grant < granted)),
        "NoGrant 评估必须先于 Granted 出现（no_grant={no_grant_ticks:?} granted={granted_ticks:?}）"
    );
}

#[test]
fn waiting_left_enters_on_through_and_clears_before_secondary_green() {
    use laneflow_static_contract::{ManeuverPathOrdinal, SignalAspect, WaitingZoneOrdinal};
    let scene = junction_debug_scene::build().expect("reference scene");
    let revision = scene.session.world().revision();
    let relations = revision.traffic().relations();
    let zone_id = WaitingZoneOrdinal::from_raw(0);
    let zone = relations.waiting_zone(zone_id).unwrap();
    let entry = relations.maneuver_gate(zone.entry_gate()).unwrap();
    let release = relations.maneuver_gate(zone.release_gate()).unwrap();
    let entry_group = entry.signal_group().unwrap();
    let release_group = release.signal_group().unwrap();
    assert_ne!(entry_group, release_group);
    let edges = junction_debug_scene::edge_ordinals(&revision);
    let secondary_group = (0..revision.traffic().maneuvers().maneuver_path_count())
        .find_map(|raw| {
            let path = revision
                .traffic()
                .maneuvers()
                .maneuver_path(ManeuverPathOrdinal::from_raw(raw))?;
            if path.edges()[0] != edges["s-in"] {
                return None;
            }
            relations
                .maneuver_gate(path.maneuver_gates()[0])?
                .signal_group()
        })
        .unwrap();
    // 待转停车线留在南北车行道外，迟到车辆跨周期等待也不会占住横向车道。
    let pose = revision.spatial().unwrap().lane_pose().unwrap();
    let release_edge = relations.stop_line(release.stop_line()).unwrap().edge();
    let waiting_front_x = pose
        .lane_geometry(release_edge)
        .unwrap()
        .points()
        .last()
        .unwrap()
        .x;
    let north_x = pose.lane_geometry(edges["n-in"]).unwrap().points()[0].x;
    assert!(waiting_front_x <= north_x - 1.75 - 0.49);
    let mut app = App::new();
    app.add_plugins((TimePlugin, LaneFlowPlugin));
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
        16,
    )));
    app.insert_resource(scene.session);
    let mut saw_waiting_on_red = false;
    let mut saw_green_release = false;
    let mut saw_secondary = false;
    let mut previous = 0;
    for _ in 0..5_600 {
        app.update();
        let world = app.world().resource::<LaneFlowSession>().world();
        let signals = world.committed_signal_groups();
        let aspect = |group| {
            signals
                .as_slice()
                .iter()
                .find(|(id, _)| *id == group)
                .unwrap()
                .1
        };
        let occupancy = world.waiting_zone(zone_id).unwrap().occupancy();
        if aspect(release_group) == SignalAspect::Green {
            assert_eq!(
                aspect(entry_group),
                SignalAspect::Green,
                "左转绿灯也必须允许区外车辆进入"
            );
            if previous > 0 && occupancy == 0 {
                saw_green_release = true;
            }
        } else if occupancy > 0 && aspect(entry_group) == SignalAspect::Green {
            saw_waiting_on_red = true;
        }
        if aspect(secondary_group) == SignalAspect::Green {
            assert!(saw_green_release, "次路放行前应先完成保护左转相位");
            assert_eq!(occupancy, 0, "固定四车计划应先清空待转区");
            assert_eq!(aspect(entry_group), SignalAspect::Red);
            saw_secondary = true;
        }
        previous = occupancy;
    }
    assert!(saw_waiting_on_red && saw_green_release && saw_secondary);
}

/// 画面上的灯与放行一致：车越过停止线时，那道停止线总有一盏灯不是红的。
/// 等待区的进口与尽头不同时放行，灯接到了别的停止线上，就会看到车闯红灯。
/// 哪些停止线该有灯，直接取自全部机动门；少了灯同样失败。
#[test]
fn no_vehicle_passes_a_stop_line_while_all_its_lamps_are_red() {
    use laneflow_static_contract::{ManeuverPathOrdinal, SignalAspect};
    use laneflow_static_network::PoseSource;
    let scene = junction_debug_scene::build().expect("reference scene");
    let revision = scene.session.world().revision();
    let waiting_left = scene
        .spawned
        .iter()
        .find(|spawned| spawned.role == junction_debug_scene::VehicleRole::WaitingLeft)
        .unwrap()
        .vehicle;
    let street = street::Street::read(&revision, 3.5).unwrap();
    let heads = &street.signals.heads;
    let traffic = revision.traffic();
    let paths = (0..traffic.maneuvers().maneuver_path_count()).map(|raw| {
        let path = ManeuverPathOrdinal::from_raw(raw);
        traffic.maneuvers().maneuver_path(path).unwrap()
    });
    let stops = |path: &laneflow_static_network::ManeuverPathView| -> Vec<(usize, u32)> {
        let relations = traffic.relations();
        let gates = path.maneuver_gates().iter();
        gates
            .filter_map(|&gate| {
                let group = relations.gate_signal_group(gate)?;
                let line = relations.maneuver_gate(gate)?.stop_line();
                Some((relations.stop_line(line)?.edge().index(), group.raw()))
            })
            .collect()
    };
    let controlled: BTreeSet<usize> = paths
        .clone()
        .flat_map(|path| stops(&path))
        .map(|(lane, _)| lane)
        .collect();
    // 待转车依次越过进口、等待区入口和等待区尽头三道停止线。
    let waiting_path = paths
        .clone()
        .find(|path| !path.waiting_zones().is_empty())
        .unwrap();
    let to_cross = stops(&waiting_path);
    assert_eq!(to_cross.len(), 3);
    let release = to_cross[2].1;
    let mut app = App::new();
    app.add_plugins((TimePlugin, LaneFlowPlugin));
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
        16,
    )));
    app.insert_resource(scene.session);
    let observe = |app: &App| {
        let world = app.world().resource::<LaneFlowSession>().world();
        let edges: std::collections::HashMap<_, _> = world
            .committed_pose_sources()
            .filter_map(|(vehicle, source)| match source {
                PoseSource::Lane { edge, .. } => Some((vehicle, edge.index())),
                PoseSource::Parking { .. } => None,
            })
            .collect();
        let signals = world.committed_signal_groups();
        let open: BTreeSet<u32> = signals
            .as_slice()
            .iter()
            .filter(|(_, aspect)| *aspect != SignalAspect::Red)
            .map(|(group, _)| group.raw())
            .collect();
        (edges, open)
    };
    let mut passed = 0;
    let mut entered_before_release = false;
    let mut crossed = Vec::new();
    let (mut edges, mut open) = observe(&app);
    for _ in 0..5_600 {
        app.update();
        let (now, shown) = observe(&app);
        for (vehicle, &from) in &edges {
            if now.get(vehicle) == Some(&from) || !controlled.contains(&from) {
                continue;
            }
            // 进口另有别的灯，待转车只看管它这条路径的那一盏。
            let own = to_cross
                .iter()
                .find(|(lane, _)| *vehicle == waiting_left && *lane == from);
            let mut lamps = heads
                .iter()
                .filter(|head| head.stops.contains(&from))
                .filter(|head| own.is_none_or(|(_, group)| *group == head.group));
            assert!(
                lamps.any(|head| open.contains(&head.group)),
                "车辆越过车道 {from} 的停止线时，这道停止线没有灯，或灯全是红的"
            );
            passed += 1;
            if let Some(&stop) = own {
                entered_before_release |= stop.1 != release && !open.contains(&release);
                crossed.push(stop);
            }
        }
        (edges, open) = (now, shown);
    }
    assert_eq!(crossed, to_cross);
    assert!(passed > crossed.len() && entered_before_release);
}
