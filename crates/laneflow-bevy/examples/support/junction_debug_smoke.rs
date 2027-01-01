//! `junction_debug` 的无窗口测试（#285 阶段二 §4 硬不变量）：安装示例真正的宿主、
//! 诊断和标记几何，不另写一套镜像。

#[path = "junction_cli.rs"]
mod junction_cli;
#[path = "junction_debug_scene.rs"]
#[allow(dead_code)]
mod junction_debug_scene;
#[path = "junction_diagnosis.rs"]
mod junction_diagnosis;
#[path = "junction_host.rs"]
mod junction_host;
#[path = "junction_marks.rs"]
mod junction_marks;
#[path = "options.rs"]
mod options;
#[path = "pose.rs"]
mod pose;
#[path = "random.rs"]
#[allow(dead_code)]
mod random;
#[path = "street/mod.rs"]
mod street;
#[path = "vehicle_body.rs"]
mod vehicle_body;

use std::{collections::BTreeSet, time::Duration};

use bevy_app::App;
use bevy_ecs::{
    resource::Resource,
    schedule::IntoScheduleConfigs,
    system::{Res, ResMut},
};
use bevy_time::{TimePlugin, TimeUpdateStrategy};
use bevy_transform::{TransformPlugin, components::Transform};
use junction_debug_scene::VehicleRole;
use junction_diagnosis::Claim;
use junction_host::{Fleet, OnRoad, Overlay, observe};
use junction_marks::Marks;
use laneflow_bevy::{LaneFlowFixed, LaneFlowFixedSet, LaneFlowPlugin, LaneFlowSession};
use laneflow_runtime::{
    ConflictDecisionOutcome, VehicleHandle, VehicleSpawnInput, VehicleStatus, WorldPolicySelection,
    deterministic_state_digest,
};

/// 每拍观测摘要：两跑对拍的 transition/决策证据。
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

#[derive(Resource, Default)]
struct Record {
    observations: Vec<TickObservation>,
    /// 有诊断的拍数，以及出现过的原因。
    diagnosed: u64,
    headlines: BTreeSet<String>,
    /// 指出了谁占着冲突区的拍数。
    holders: u64,
}

fn app(overlay: bool, delta_ms: u64) -> App {
    let mut app = App::new();
    app.add_plugins((TimePlugin, TransformPlugin));
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
        delta_ms,
    )));
    let scene = junction_debug_scene::build().expect("native example initialization");
    junction_host::install(&mut app, scene, overlay).expect("junction host");
    app.init_resource::<Record>().add_systems(
        LaneFlowFixed,
        record.in_set(LaneFlowFixedSet::Observe).after(observe),
    );
    app
}

/// 逐拍收集观测，并核对诊断只转述本拍事实。
fn record(session: Res<LaneFlowSession>, overlay: Res<Overlay>, mut record: ResMut<Record>) {
    let view = session.junction_observation();
    let rows = |vehicle: VehicleHandle, outcome: String| (format!("{vehicle:?}"), outcome);
    let waiting = view.latest_waiting_decisions().iter();
    let conflict = view.latest_conflict_decisions().iter();
    let transitions = view.latest_transition_events().iter();
    record.observations.push(TickObservation {
        tick: view.context().tick_index(),
        waiting_decisions: waiting.len(),
        conflict_decisions: conflict.len(),
        waiting_rows: waiting
            .map(|one| rows(one.vehicle(), format!("{:?}", one.outcome())))
            .collect(),
        conflict_rows: conflict
            .map(|one| rows(one.vehicle(), format!("{:?}", one.outcome())))
            .collect(),
        transitions: transitions
            .map(|event| format!("{:?}", event.kind()))
            .collect(),
    });
    let Some(diagnosis) = &overlay.diagnosis else {
        return;
    };
    record.diagnosed += 1;
    record.headlines.insert(diagnosis.headline.clone());
    assert!(diagnosis.headline.is_ascii());

    let world = session.world();
    let state = world.vehicle(diagnosis.vehicle).expect("diagnosed vehicle");
    assert_eq!(state.status(), VehicleStatus::Active);
    let motion = ["Driving", "Stopped"][usize::from(state.speed_mm_s() == 0)];
    assert!(diagnosis.headline.starts_with(motion));
    let own = view.latest_conflict_decisions().iter();
    let own: Vec<_> = own
        .filter(|one| one.vehicle() == diagnosis.vehicle)
        .collect();
    // 被拒才说没有放行；没有求值时才报灯色；没有决定就只说停着或在走。
    let is_refused = own
        .iter()
        .any(|one| matches!(one.outcome(), ConflictDecisionOutcome::NoGrant(_)));
    assert_eq!(diagnosis.headline.contains("not cleared"), is_refused);
    if diagnosis.headline.contains("signal") {
        let mut held = own.iter();
        assert!(held.any(|one| one.outcome() == ConflictDecisionOutcome::NotEvaluated));
    }
    // 没有放行的门总在画出来的范围内，屏幕上的理由才指得到路面上的位置。
    let mut refused = own
        .iter()
        .filter(|one| one.outcome() != ConflictDecisionOutcome::Granted);
    assert!(refused.all(|one| {
        let mut gates = diagnosis.gates.iter();
        gates.any(|gate| gate.hop == one.anchor().hop())
    }));
    // 「持有」只来自当前预约，不来自本拍的 `Granted`。
    let is_reserved = world.conflict_reservation(diagnosis.vehicle).is_some();
    let mut claims = diagnosis.zones.iter().map(|(_, claim)| *claim);
    assert_eq!(claims.any(|claim| claim == Claim::Reserved), is_reserved);
    assert!(is_reserved || !diagnosis.headline.contains("holds"));

    // 占着冲突区的另一辆车确实持有预约。
    if let Some(holder) = diagnosis.holder {
        assert!(is_refused && holder != diagnosis.vehicle);
        assert!(world.conflict_reservation(holder).is_some());
        record.holders += 1;
    }

    // 标记只在有放行问题时出现强调色，并且都贴着路面。
    let revision = world.revision();
    let marks = Marks::draw(&revision, diagnosis, junction_debug_scene::LANE_WIDTH)
        .expect("the junction network has geometry");
    let is_holding = diagnosis.gates.iter().any(|gate| gate.is_holding);
    assert_eq!(!marks.accent.positions.is_empty(), is_holding);
    assert!(!marks.ink.positions.is_empty());
    let points = marks.ink.positions.iter().chain(&marks.accent.positions);
    assert!(points.into_iter().all(|at| (0.0..0.2).contains(&at.y)));
}

struct RunOutcome {
    digest: String,
    observations: Vec<TickObservation>,
    diagnosed: u64,
    headlines: BTreeSet<String>,
    holders: u64,
    first_transform: Transform,
    last_transform: Transform,
    /// 许可左转 spawn 车的句柄文本（观测行按此限定车辆身份）。
    permissive_handle: String,
}

/// 每帧 8 个 fixed step（8 × 16 ms）；约 3_300 tick 后车辆到达机动门，
/// 决策批次与 transition 事件积累完成。
const FRAME_DELTA_MS: u64 = 128;
const FRAMES: usize = 700;

fn run(overlay: bool) -> RunOutcome {
    let mut app = app(overlay, FRAME_DELTA_MS);
    app.update();
    let fleet = app.world().resource::<Fleet>();
    let entity = fleet.entities[0];
    let mut vehicles = fleet.vehicles.iter();
    let permissive_handle = vehicles
        .find(|spawned| spawned.role == VehicleRole::PermissiveLeft)
        .map(|spawned| format!("{:?}", spawned.vehicle))
        .expect("permissive-left in spawn plan");
    let transform = |app: &App| *app.world().get::<Transform>(entity).expect("transform");
    let first_transform = transform(&app);
    for _ in 0..FRAMES {
        app.update();
    }
    let last_transform = transform(&app);
    let session = app.world().resource::<LaneFlowSession>();
    let snapshot = session.world().capture_snapshot().expect("snapshot");
    let digest = format!(
        "{:x}",
        deterministic_state_digest(&snapshot).expect("digest")
    );
    let record = app
        .world_mut()
        .remove_resource::<Record>()
        .expect("recorded ticks");
    RunOutcome {
        digest,
        observations: record.observations,
        diagnosed: record.diagnosed,
        headlines: record.headlines,
        holders: record.holders,
        first_transform,
        last_transform,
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
    // 打开时每拍都有诊断，关闭时一拍也没有。
    assert_eq!(
        with_overlay.diagnosed,
        with_overlay.observations.len() as u64
    );
    assert_eq!(without_overlay.diagnosed, 0);
    assert_ne!(
        with_overlay.first_transform, with_overlay.last_transform,
        "车辆 Transform 必须随推进移动"
    );
    let transitions: usize = with_overlay
        .observations
        .iter()
        .map(|observation| observation.transitions.len())
        .sum();
    assert!(transitions > 0, "transition 事件摘要必须至少一条");
}

#[test]
fn the_diagnosis_shows_each_kind_of_stop_in_the_fixed_plan() {
    let RunOutcome {
        headlines, holders, ..
    } = run(true);
    assert!(holders > 0, "被占用时必须指出另一辆车");
    for expected in [
        "Driving",
        "Driving, holds the conflict zone",
        "Stopped, not cleared: another vehicle has the conflict zone",
        "Stopped in the waiting area, signal red",
        "Stopped at the stop line, signal red",
    ] {
        assert!(headlines.contains(expected), "{expected}: {headlines:#?}");
    }
}

/// 出图停在第 0 拍、或者打开诊断的那一帧没有推进，也要有诊断。
#[test]
fn the_diagnosis_does_not_wait_for_a_tick() {
    let mut app = app(true, 0);
    app.update();
    assert_eq!(
        app.world()
            .resource::<LaneFlowSession>()
            .world()
            .tick_index(),
        0
    );
    let check = |overlay: &Overlay| {
        let diagnosis = overlay.diagnosis.as_ref().expect("路上有车就有诊断");
        assert_eq!(Some(diagnosis.vehicle), overlay.selection.vehicle());
        assert!(!diagnosis.path.is_empty());
        // 还没有走过一拍，不能说成已经被拒或在等灯。
        assert!(["Driving", "Stopped"].contains(&diagnosis.headline.as_str()));
        assert!(diagnosis.holder.is_none());
        diagnosis.vehicle
    };
    app.world_mut()
        .resource_scope(|world, mut overlay: bevy_ecs::world::Mut<Overlay>| {
            let session = world.resource::<LaneFlowSession>();
            let first = check(&overlay);
            overlay.selection.next(session);
            overlay.refresh(session);
            assert_ne!(check(&overlay), first);
            overlay.is_on = false;
            overlay.refresh(session);
            assert!(overlay.diagnosis.is_none());
        });
}

/// 机动门在车道末端。范围只到车道中段时，末端的门、它准入的冲突区和待转区都还不在范围内。
#[test]
fn a_gate_is_marked_once_its_stop_line_is_within_ninety_metres() {
    // 沿路线退到离门 `distance_mm` 的地方放一辆车，看它前方有什么。
    let look = |route_id: &str, gate: u32, distance_mm: u32| {
        let junction_debug_scene::JunctionDebugScene {
            mut session,
            spawned,
            ..
        } = junction_debug_scene::build().expect("junction scene");
        let spawned = spawned.iter().find(|one| one.route_id == route_id).unwrap();
        let world = session.world();
        let lengths = world.traffic().lane_lengths_millimetres();
        let edges = world.route_edges(spawned.route).unwrap();
        let length_mm = |hop: u32| lengths[edges[hop as usize].index()];
        let (mut hop, mut left_mm) = (gate, distance_mm);
        while left_mm > length_mm(hop) {
            left_mm -= length_mm(hop);
            hop -= 1;
        }
        let profile = world.vehicle(spawned.vehicle).unwrap().profile();
        let at_mm = length_mm(hop) - left_mm;
        let input = VehicleSpawnInput::new(profile, spawned.route, hop, at_mm, 0);
        let vehicle = session.world_mut().spawn_vehicle(input);
        let vehicle = vehicle.expect("the approach is empty");
        let diagnosis = junction_diagnosis::diagnose(&session, vehicle).unwrap();
        let path = diagnosis.path.iter().map(|one| one.to_mm - one.from_mm);
        assert_eq!(path.sum::<u32>(), junction_diagnosis::AHEAD_MM);
        let has_gate = diagnosis.gates.iter().any(|one| one.hop == gate);
        (has_gate, diagnosis.zones.len(), diagnosis.waiting.len())
    };
    let (mut has_zones, mut has_waiting) = (false, false);
    for (route_id, slot) in [("route-e-through", 0), ("route-w-left-waiting", 1)] {
        let scene = junction_debug_scene::build().expect("junction scene");
        let route = scene.spawned[slot].route;
        let world = scene.session.world();
        let hops = 0..world.route_edges(route).unwrap().len() as u32;
        let gates: Vec<_> = hops
            .filter(|&hop| world.route_gate(route, hop).is_some())
            .collect();
        assert!(!gates.is_empty());
        for gate in gates {
            let [beyond, at, within] =
                [90_001, 90_000, 89_999].map(|distance| look(route_id, gate, distance));
            assert!(!beyond.0 && at.0 && within.0, "{route_id} gate@{gate}");
            assert_eq!(at, within, "{route_id} gate@{gate}");
            has_zones |= at.1 > beyond.1;
            has_waiting |= at.2 > beyond.2;
        }
    }
    assert!(has_zones && has_waiting, "关联的预告必须随门一起出现");
}

#[test]
fn a_chosen_car_stays_chosen_until_it_leaves_the_road() {
    let mut app = app(true, FRAME_DELTA_MS);
    app.update();
    app.update();
    let mut seen = BTreeSet::new();
    for _ in 0..4 {
        let selected = app
            .world_mut()
            .resource_scope(|world, mut overlay: bevy_ecs::world::Mut<Overlay>| {
                overlay.selection.next(world.resource::<LaneFlowSession>());
                overlay.selection.vehicle()
            })
            .expect("four cars on the road");
        seen.insert(format!("{selected:?}"));
    }
    assert_eq!(seen.len(), 4, "Tab 依次看过每一辆车");
    let chosen = app.world().resource::<Overlay>().selection.vehicle();
    let is_active = |app: &App| {
        let session = app.world().resource::<LaneFlowSession>();
        let state = chosen.and_then(|vehicle| session.world().vehicle(vehicle));
        state.is_some_and(|state| state.status() == VehicleStatus::Active)
    };
    for _ in 0..2_000 {
        app.update();
        if !is_active(&app) {
            assert_ne!(
                app.world().resource::<Overlay>().selection.vehicle(),
                chosen
            );
            return;
        }
        assert_eq!(
            app.world().resource::<Overlay>().selection.vehicle(),
            chosen
        );
    }
    panic!("选中的车必须在观察窗内走完");
}

#[test]
fn the_plan_starts_over_with_the_same_entities_after_every_car_has_left() {
    let mut app = app(true, FRAME_DELTA_MS);
    app.update();
    let tick = |app: &App| {
        app.world()
            .resource::<LaneFlowSession>()
            .world()
            .tick_index()
    };
    let entities = app.world().resource::<Fleet>().entities.clone();
    let mut last = 0;
    for _ in 0..1_500 {
        app.update();
        if tick(&app) < last {
            break;
        }
        last = tick(&app);
    }
    assert!(tick(&app) < last, "走完后必须从头再来：{last}");
    assert!(
        last > junction_cli::LAST_CAPTURE_TICK,
        "出图范围内不能重来：{last}"
    );
    // 换世界的那一帧，车和诊断都已经属于新的一轮，与刚启动时相同。
    let first = self::app(true, 0);
    assert_eq!(tick(&app), 0);
    for &entity in &entities {
        let place = |app: &App| *app.world().get::<Transform>(entity).unwrap();
        assert_eq!(app.world().get::<OnRoad>(entity), Some(&OnRoad(true)));
        assert_ne!(place(&app), Transform::IDENTITY);
        assert_eq!(place(&app), place(&first));
    }
    let diagnosis = |app: &App| app.world().resource::<Overlay>().diagnosis.clone();
    assert!(diagnosis(&app).is_some());
    assert_eq!(diagnosis(&app), diagnosis(&first));
    let fleet = app.world().resource::<Fleet>();
    assert_eq!(fleet.entities, entities);
    assert_eq!(fleet.vehicle_length, 4.5);
    let session = app.world().resource::<LaneFlowSession>();
    for (spawned, &entity) in fleet.vehicles.iter().zip(&entities) {
        assert_eq!(session.vehicle_entity(spawned.vehicle), Some(entity));
    }
}

#[test]
fn the_command_line_rejects_what_it_does_not_know() {
    use junction_cli::{CameraPreset, Cli, HELP, RunConfig};
    let parse = |args: &[&str]| junction_cli::parse(args.iter().map(ToString::to_string));
    assert_eq!(parse(&[]).unwrap(), Cli::Run(RunConfig::default()));
    assert_eq!(parse(&["--help"]).unwrap(), Cli::Help);
    assert!(HELP.is_ascii());
    let Cli::Run(car) = parse(&["--camera", "car", "--screenshot", "a.png"]).unwrap() else {
        panic!("car must run");
    };
    assert!(car.camera == CameraPreset::Car && car.has_overlay);
    assert_eq!(car.options.capture.unwrap().tick, 1_800);
    for bad in [
        &["--camera", "top"][..],
        &["--overlay", "--overlay"],
        &["--screenshot", "a.png", "--at-tick", "10001"],
        &["--at-tick", "10"],
        &["--unknown"],
    ] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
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
