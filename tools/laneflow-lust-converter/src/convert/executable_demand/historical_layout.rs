//! 从固定 LuST 输入核对原线、完整路口机动、目录登记和实际车辆交接。

use super::{STEP, VTYPES, install_world};
use crate::{
    convert::{
        profiles::{convert_vehicle_profiles, select_passenger_vtypes},
        routes::compiled::{edge_ordinal, profile_class},
        topology::{TopologyConvertOptions, convert_network_topology_with_tll_and_profiles},
    },
    output::{emit::LUST_NAMESPACE, geom::ReportSource},
    source::verify::prepare_verified_lust_inputs,
    sumo::{SumoNetwork, parse_sumo_network_xml, parse_vtypes_xml},
};
use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_runtime::{
    RouteHandoffOccurrence, RouteHandoffRequest, RouteHandoffTrial, RouteRegisterInput, TickInput,
    TrafficWorld, VehicleHandle, VehicleSpawnInput, VehicleStatus, WorldPolicySelection,
};
use laneflow_static_contract::{
    EntityKind, LaneEdgeOrdinal, SPATIAL_JOIN_POSITION_TOLERANCE_METERS, VehicleProfileId,
    VehicleProfileOrdinal,
};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
    vehicle::{GeometryWorkLimits, HandoffOutcome, HandoffTargetsError},
};
use std::{ops::Bound::Included, path::PathBuf, sync::Arc};

mod travel_budget;

const ROAD: &str = "--30528#28";
const THROUGH: [&str; 5] = [
    "--30528#29_1",
    ":-5548_3_1",
    "--30528#28_1",
    ":-27500_1_1",
    "--30528#27_1",
];

fn pinned_network() -> (SumoNetwork, ReportSource) {
    let root = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("LUST_SOURCE_DIR"));
    let source = prepare_verified_lust_inputs(&root).unwrap();
    (
        parse_sumo_network_xml(source.net_xml()).unwrap(),
        source.report_source().clone(),
    )
}

fn compile_slice(net: &SumoNetwork, source: &ReportSource) -> Arc<SharedNetworkRevision> {
    let vtypes = parse_vtypes_xml(VTYPES).unwrap();
    let profiles = convert_vehicle_profiles(&select_passenger_vtypes(&vtypes).unwrap()).unwrap();
    let built = convert_network_topology_with_tll_and_profiles(
        net,
        &[],
        &profiles,
        &TopologyConvertOptions::default(),
        source.clone(),
    )
    .unwrap();
    let lfca =
        check_canonical_network_input(built.network_lfca.as_slice(), FormatLimits::HARD).unwrap();
    build_shared_network_revision(
        lfca,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::RetainAvailable,
            SharedNetworkBuildLimits::new(2 << 30, 512 << 20),
        ),
    )
    .unwrap()
}

fn passenger(revision: &SharedNetworkRevision) -> VehicleProfileOrdinal {
    let id = laneflow_compiler::derive_canonical_stable_id_v1(
        EntityKind::VehicleProfile,
        LUST_NAMESPACE,
        "passenger1",
    )
    .unwrap();
    revision
        .identity()
        .ordinal(VehicleProfileId::from_untyped(id))
        .unwrap()
}

fn assert_no_target(revision: &SharedNetworkRevision, edge: LaneEdgeOrdinal) {
    let class = profile_class(revision, "sumo:passenger1").unwrap();
    match revision.handoff_targets(edge, Some(class)) {
        Ok(mut targets) => assert!(targets.next().is_none()),
        Err(error) => assert_eq!(error, HandoffTargetsError::Unavailable),
    }
}

/// 反查交付 LFCA，与 XML 的首末坐标在已知 LuST 规范坐标系中独立比较。
fn check_endpoints(revision: &SharedNetworkRevision, net: &SumoNetwork) {
    assert!(net.location.matches_lust_anchors());
    let poses = revision.spatial().unwrap().lane_pose().unwrap();
    for lane in &net.lanes {
        let edge = edge_ordinal(revision, &lane.laneflow_id()).unwrap();
        let head = edge_ordinal(
            revision,
            &crate::output::emit::layout_key(&lane.laneflow_id(), 0),
        )
        .unwrap_or(edge);
        let line = poses.lane_geometry(edge).unwrap();
        for (actual, raw) in [
            poses.lane_geometry(head).unwrap().points().first().unwrap(),
            line.points().last().unwrap(),
        ]
        .into_iter()
        .zip([lane.shape.first().unwrap(), lane.shape.last().unwrap()])
        {
            let dx = f64::from(actual.x) - (raw.0.to_f64().unwrap() - 6806.88);
            let dz = f64::from(actual.z) - (raw.1.to_f64().unwrap() - 5727.52);
            assert!(
                dx.hypot(dz) <= f64::from(SPATIAL_JOIN_POSITION_TOLERANCE_METERS),
                "{} endpoint error: {} m",
                lane.id,
                dx.hypot(dz)
            );
        }
    }
}

#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn historical_layout_original_maneuvers() {
    let (mut net, source) = pinned_network();
    // SUMO 在终到道路的 0 号车道上派生人口到达站位，即便直行机动通往 1 号车道。
    let arrival_reference = net.lane("--30528#27_0").unwrap().clone();
    // 选中两次直行的完整来源链，同时保留中间道路的全部车道。
    net.lanes
        .retain(|lane| lane.edge_id == ROAD || THROUGH.contains(&lane.id.as_str()));
    net.edges
        .retain(|edge| net.lanes.iter().any(|l| l.edge_id == edge.id));
    net.connections.retain(|c| {
        c.from_lane == 1
            && c.to_lane == 1
            && [
                ("--30528#29", ROAD),
                (":-5548_3", ROAD),
                (ROAD, "--30528#27"),
                (":-27500_1", "--30528#27"),
            ]
            .contains(&(c.from_edge_id.as_str(), c.to_edge_id.as_str()))
    });
    net.junctions
        .retain(|j| ["-5548", "-27500"].contains(&j.id.as_str()));
    for junction in &mut net.junctions {
        junction
            .int_lane_ids
            .retain(|id| THROUGH.contains(&id.as_str()));
    }
    net.tl_logics.clear();
    assert_eq!((net.connections.len(), net.junctions.len()), (4, 2));
    let mut catalog_net = net.clone();
    catalog_net.lanes.push(arrival_reference);
    check_source_catalog(&catalog_net, &source);
    let (revision, observation) =
        crate::output::emit::observe::capture_source(|| compile_slice(&net, &source));
    let stripped = crate::output::emit::registration_fixture::withdraw_gap_support(
        observation.source_module.unwrap(),
    )
    .unwrap();
    let unsupported = super::checked_revision(&stripped).unwrap();
    assert_ne!(revision.network_revision(), unsupported.network_revision());
    check_endpoints(&revision, &net);
    let edges = THROUGH.map(|lane| edge_ordinal(&revision, &format!("sumo:{lane}")).unwrap());
    let middle = [0, 1, 2].map(|i| {
        edge_ordinal(
            &revision,
            &crate::output::emit::layout_key(&format!("sumo:{ROAD}_{i}"), 1),
        )
        .expect("shared straight interior")
    });
    let approach = edge_ordinal(
        &revision,
        &crate::output::emit::layout_key(&format!("sumo:{ROAD}_1"), 0),
    )
    .unwrap();
    for [a, b] in [[0, 1], [1, 0], [1, 2], [2, 1]] {
        let target = revision
            .handoff_targets(middle[a], None)
            .unwrap()
            .find(|t| t.edges()[1] == middle[b])
            .unwrap();
        let stations = target.allowed_stations_mm().next().unwrap();
        let other = unsupported
            .handoff_targets(middle[a], None)
            .unwrap()
            .find(|t| t.edges()[1] == middle[b])
            .unwrap();
        let (gap, support) = unsupported
            .lane_gap(other.owner(), other.left_index())
            .unwrap()
            .unwrap();
        assert_eq!(gap.widths_mm, [100; 2]);
        assert_eq!(support.len(), 1);
        let remaining = other.allowed_stations_mm().collect::<Vec<_>>();
        assert_eq!(remaining.len(), 1);
        assert!(
            unsupported
                .bind_route_handoff_window(
                    unsupported.network_revision(),
                    other.window(remaining[0])
                )
                .is_ok()
        );
        let affected = a.min(b) == 0;
        if affected {
            assert_eq!(remaining[0][0], stations[0]);
            assert!((19_990..=20_000).contains(&remaining[0][1]));
        } else {
            assert_eq!(remaining[0], stations);
        }
        assert_eq!(
            unsupported
                .bind_route_handoff_window(unsupported.network_revision(), other.window(stations))
                .is_err(),
            affected
        );
    }
    let edges = [
        edges[0], edges[1], approach, middle[1], edges[2], edges[3], edges[4],
    ];
    for cap in [approach, edges[4]] {
        assert_no_target(&revision, cap);
    }
    for direction in [[middle[0], middle[1]], [middle[1], middle[0]]] {
        check_control_motion(&revision, direction, Frame::Lust);
    }
    let lines = revision.spatial().unwrap().lane_pose().unwrap();
    for pair in edges.windows(2) {
        let from = lines.lane_geometry(pair[0]).unwrap();
        let to = lines.lane_geometry(pair[1]).unwrap();
        let p = from.points().last().unwrap();
        let q = to.points().first().unwrap();
        assert!((p.x - q.x).hypot(p.z - q.z) <= SPATIAL_JOIN_POSITION_TOLERANCE_METERS);
        let a = from.segments().last().unwrap().tangent;
        let b = to.segments().first().unwrap().tangent;
        let turn = (a[0] * b[2] - a[2] * b[0]).atan2(a[0] * b[0] + a[2] * b[2]);
        assert!(turn.to_degrees().abs() <= 2.0);
    }
    let mut world = install_world(&revision, WorldPolicySelection::NotRequired, STEP);
    let route = world
        .register_route(RouteRegisterInput::new(edges))
        .unwrap();
    let vehicle = world
        .spawn_vehicle(VehicleSpawnInput::new(
            passenger(&revision),
            route,
            0,
            5_000,
            0,
        ))
        .unwrap();
    let mut seen = [false; 7];
    for _ in 0..4_000 {
        world.step(TickInput::new(STEP)).unwrap();
        let state = world.vehicle(vehicle).unwrap();
        seen[state.route_edge_index() as usize] = true;
        if state.status() == VehicleStatus::Completed {
            break;
        }
    }
    assert!(seen.into_iter().all(|v| v));
    assert_eq!(
        world.vehicle(vehicle).unwrap().status(),
        VehicleStatus::Completed
    );
}

/// 原道路同车道的接缝切分和人口到达切分须能同时从目录读回。
fn check_source_catalog(network: &SumoNetwork, source: &ReportSource) {
    use crate::convert::topology::convert_static_with_due;
    let due = r#"<routes><vehicle id="cross-both" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="--30528#29 --30528#28 --30528#27"/></vehicle>
        <vehicle id="finish-inside" type="passenger1" depart="28801" departPos="random" arrivalPos="random"><route edges="--30528#29 --30528#28"/></vehicle></routes>"#;
    let vehicles = crate::sumo::parse_due_routes_xml_filtered(due, 0, |_, _| true).unwrap();
    let profiles = super::VehicleProfiles::explicit_xml(VTYPES).unwrap();
    let convert = |vehicles: &[crate::sumo::DueVehicle]| {
        convert_static_with_due(
            network,
            &[],
            &profiles,
            vehicles,
            &TopologyConvertOptions::default(),
            source.clone(),
        )
    };
    // #27 上的路口修复曲线没有通过来源到达站位证明。完整机动可行驶，人口到达点另行核验。
    let failure = convert(&vehicles[..1]).unwrap_err();
    assert_eq!(
        failure.check_fault(),
        Some((
            crate::CheckFault::ArrivalStationUnmapped,
            vec!["cross-both"]
        )),
        "{failure}"
    );
    assert!(failure.to_string().contains("--30528#27"), "{failure}");
    let artifacts = convert(&vehicles[1..]).unwrap();
    let revision = super::checked_revision(&artifacts.topology.network_lfca).unwrap();
    let manifest = super::build_manifest_toml(&artifacts, false).unwrap();
    let routes = super::read_route_catalog(
        &revision,
        &manifest,
        artifacts.routes_toml.as_deref().unwrap(),
    )
    .unwrap();
    assert_eq!(routes.len(), 1);
    let incoming = edge_ordinal(&revision, &format!("sumo:{}", THROUGH[1])).unwrap();
    let mut world = install_world(&revision, WorldPolicySelection::NotRequired, STEP);
    let input = routes.into_values().next().unwrap();
    assert!(input.edges().contains(&incoming));
    let terminal = *input.edges().last().unwrap();
    let route = world.register_route(input).unwrap();
    let vehicle = world
        .spawn_vehicle(VehicleSpawnInput::new(
            passenger(&revision),
            route,
            0,
            5_000,
            0,
        ))
        .unwrap();
    for _ in 0..4_000 {
        world.step(TickInput::new(STEP)).unwrap();
        if world.vehicle(vehicle).unwrap().status() == VehicleStatus::Completed {
            break;
        }
    }
    let state = world.vehicle(vehicle).unwrap();
    assert_eq!(
        (state.status(), state.progress_mm()),
        (
            VehicleStatus::Completed,
            revision.traffic().lane_lengths_millimetres()[terminal.index()]
        )
    );
}

/// 绕 0 号车道片段起点转正，或将该起点移至规范坐标原点。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Frame {
    Lust,
    Translated,
    Rotated,
    LaneLocal,
}

impl Frame {
    const ALL: [Self; 4] = [Self::Lust, Self::Translated, Self::Rotated, Self::LaneLocal];

    fn transform(self, point: [f64; 2], pivot: [f64; 2], [hx, hz]: [f64; 2]) -> [f64; 2] {
        if self == Self::Lust {
            return point;
        }
        let [x, z] = [point[0] - pivot[0], point[1] - pivot[1]];
        let [x, z] = if self == Self::Translated {
            [x, z]
        } else {
            [x * hx + z * hz, -x * hz + z * hx]
        };
        // 转换器从 SUMO 坐标减去固定来源原点。仅旋转时保留原来的公里级位置。
        let origin = if self == Self::Rotated {
            pivot
        } else {
            [6806.88, 5727.52]
        };
        [origin[0] + x, origin[1] + z]
    }
}

fn interior(source: &SumoNetwork, frame: Frame) -> SumoNetwork {
    let mut net = SumoNetwork {
        location: source.location.clone(),
        edges: vec![source.edge(ROAD).unwrap().clone()],
        lanes: source
            .lanes
            .iter()
            .filter(|l| l.edge_id == ROAD)
            .cloned()
            .collect(),
        junctions: vec![],
        connections: vec![],
        tl_logics: vec![],
    };
    assert_eq!(net.lanes.len(), 3);
    let origin = &net.lanes.iter().find(|lane| lane.index == 0).unwrap().shape;
    let xy = |p: &(crate::sumo::ExactDecimal, crate::sumo::ExactDecimal)| {
        [p.0.to_f64().unwrap(), p.1.to_f64().unwrap()]
    };
    let heading = |start: [f64; 2], end: [f64; 2]| {
        let (x, z) = (end[0] - start[0], end[1] - start[1]);
        let length = x.hypot(z);
        assert!(length > 46.0);
        [x / length, z / length]
    };
    let base = xy(&origin[0]);
    let [hx, hz] = heading(base, xy(&origin[1]));
    let pivot = [base[0] + 5.0 * hx, base[1] + 5.0 * hz];
    for lane in &mut net.lanes {
        assert!(lane.width.is_none());
        let [p, q] = lane.shape[..] else {
            panic!("expected a two-knot source lane")
        };
        let start = xy(&p);
        let [dx, dz] = heading(start, xy(&q));
        lane.shape = [5.0, 46.0]
            .map(|s| {
                let [x, z] =
                    frame.transform([start[0] + s * dx, start[1] + s * dz], pivot, [hx, hz]);
                (
                    format!("{x:.9}").parse().unwrap(),
                    format!("{z:.9}").parse().unwrap(),
                )
            })
            .to_vec();
        lane.length = "41".parse().unwrap();
    }
    net
}

/// 在原直弦的法向上投影八个车身角点的姿态外包，独立找出最靠源侧的车身位置。
fn body_inside_gap(
    pose: &laneflow_static_network::vehicle::PoseBounds,
    origin: [f64; 2],
    normal: [f64; 2],
    to_right: bool,
    faces: [f64; 2],
) -> bool {
    let mut nearest = if to_right {
        [f64::NEG_INFINITY; 2]
    } else {
        [f64::INFINITY; 2]
    };
    for long in [-0.75, 4.25] {
        for side in [-0.95, 0.95] {
            for height in [-0.15, 1.15] {
                let mut projected = [0.; 2];
                for (axis, k) in [(0, 0), (2, 1)] {
                    let mut xyz = pose.rear_m[axis].map(|v| v - origin[k]);
                    for (bounds, amount) in [
                        (pose.forward[axis], long),
                        (pose.left[axis], side),
                        (pose.up[axis], height),
                    ] {
                        let x = bounds.map(|v| v * amount);
                        xyz[0] += x[0].min(x[1]);
                        xyz[1] += x[0].max(x[1]);
                    }
                    let x = xyz.map(|v| v * normal[k]);
                    projected[0] += x[0].min(x[1]);
                    projected[1] += x[0].max(x[1]);
                }
                nearest = std::array::from_fn(|i| {
                    if to_right {
                        nearest[i].max(projected[i])
                    } else {
                        nearest[i].min(projected[i])
                    }
                });
            }
        }
    }
    // 留出 5 mm 的来源几何误差；该拍车尾已经越过源路幅，尚在两缘之间。
    nearest[0] > faces[1] + 0.005 && nearest[1] < faces[0] - 0.005
}

fn control_trial(
    revision: &SharedNetworkRevision,
    direction: [LaneEdgeOrdinal; 2],
) -> (RouteRegisterInput, RouteHandoffTrial) {
    let class = profile_class(revision, "sumo:passenger1").unwrap();
    let target = revision
        .handoff_targets(direction[0], Some(class))
        .unwrap()
        .find(|t| t.edges() == direction)
        .unwrap();
    assert_eq!(target.common_stations_mm(), [Included(0), Included(41_000)]);
    let windows: Vec<_> = target.allowed_stations_mm().collect();
    let [stations] = windows[..] else {
        panic!("expected one allowed interval: {windows:?}")
    };
    assert!(stations[0] < 3_000 && stations[1] > 33_000);
    let input = RouteRegisterInput::new(direction).with_handoffs(vec![RouteHandoffOccurrence {
        revision: revision.network_revision(),
        source_index: 0,
        owner: target.owner(),
        left_index: target.left_index(),
        stations_mm: stations,
    }]);
    let trial = RouteHandoffTrial {
        profile: revision.identity().stable_id(passenger(revision)).unwrap(),
        station_window_mm: stations,
        rear_stations_mm: [3_000, 28_000],
        speed_m_s: 3.0,
        limits: GeometryWorkLimits::STANDARD,
    };
    (input, trial)
}

fn request_control_handoff(
    world: &mut TrafficWorld,
    revision: &SharedNetworkRevision,
    input: RouteRegisterInput,
    trial: RouteHandoffTrial,
) -> VehicleHandle {
    let route = world.register_route(input).unwrap();
    // 后轴在 3 m 处，夹具 passenger1 前保险杠在后轴前 4.25 m。
    let vehicle = world
        .spawn_vehicle(VehicleSpawnInput::new(
            passenger(revision),
            route,
            0,
            7_250,
            3_000,
        ))
        .unwrap();
    world
        .step_with_route_handoffs(
            TickInput::new(STEP),
            &[RouteHandoffRequest {
                vehicle,
                route,
                revision: revision.network_revision(),
                source_index: 0,
                station_window_mm: trial.station_window_mm,
                rear_stations_mm: trial.rear_stations_mm,
                speed_m_s: trial.speed_m_s,
                limits: trial.limits,
            }],
        )
        .unwrap();
    vehicle
}

fn check_control_motion(
    revision: &Arc<SharedNetworkRevision>,
    direction: [LaneEdgeOrdinal; 2],
    frame: Frame,
) {
    let (input, trial) = control_trial(revision, direction);
    if frame == Frame::Lust {
        assert_eq!(trial.station_window_mm, [2, 40_998]);
    }
    let occurrence = &input.handoffs()[0];
    let (gap, support) = revision
        .lane_gap(occurrence.owner, occurrence.left_index)
        .unwrap()
        .unwrap();
    assert_eq!(gap.widths_mm, [100; 2]);
    assert_eq!(support.len(), 1);
    let rel = revision.traffic().relations();
    let to_right = rel.lane_edge_authoring_lane(direction[0]) == Some(gap.lanes[0]);
    let map = revision.station_mapping();
    let faces = [
        map.lane_footprint(gap.lanes[0]).unwrap().ends_mm[0][1],
        map.lane_footprint(gap.lanes[1]).unwrap().ends_mm[0][0],
    ]
    .map(|x| f64::from(x) / 1000.);
    let frame_id = map.surface_spans(gap.corridor)[0].frame;
    let (base, heading) = map.surface_frame_at(gap.corridor, frame_id, 0).unwrap();
    let origin = [base[0], base[2]];
    let normal = [heading[1], -heading[0]];
    let mut world = install_world(revision, WorldPolicySelection::NotRequired, STEP);
    let bound = world.bind_route_handoffs(&input, input.handoffs()).unwrap();
    let preview = world.preview_route_handoff_at(&bound, 0, &trial).unwrap();
    assert!(
        matches!(preview.report.outcome, HandoffOutcome::Located { .. }),
        "{:?}",
        preview.report
    );
    let plan = world
        .preview_route_handoff_speed_plan(
            &bound,
            0,
            &trial,
            world.config().handoff_driving().unwrap(),
        )
        .unwrap();
    eprintln!(
        "3.20 m {frame:?} {direction:?}: travel_work={}",
        plan.travel_work
    );
    let vehicle = request_control_handoff(&mut world, revision, input, trial);
    assert!(world.vehicle_route_handoffs(vehicle).next().is_some());
    let mut front = false;
    let mut cleared = false;
    use laneflow_runtime::{
        ExecutionConfig, SnapshotRestoreLimits, deterministic_state_digest, encode_lfrs,
        restore_lfrs,
    };
    let digest =
        |w: &TrafficWorld| deterministic_state_digest(&w.capture_snapshot().unwrap()).unwrap();
    let mut cold: Option<(TrafficWorld, VehicleHandle)> = None;
    let mut compared_next = false;
    for _ in 0..3_000 {
        world.step(TickInput::new(STEP)).unwrap();
        if let Some((w, _)) = &mut cold {
            w.step(TickInput::new(STEP)).unwrap();
            if !compared_next {
                assert_eq!(digest(w), digest(&world));
                compared_next = true;
            }
        }
        let state = world.vehicle(vehicle).unwrap();
        let reservation = world.vehicle_route_handoffs(vehicle).next();
        front |= state.route_edge_index() == 1 && reservation.is_some_and(|r| r.front_handed_off);
        if cold.is_none()
            && front
            && reservation.is_some_and(|r| (15_000..24_000).contains(&r.rear_travel_mm))
        {
            let geometry = world.committed_handoff_geometry(vehicle).unwrap().unwrap();
            if body_inside_gap(&geometry.pose, origin, normal, to_right, faces) {
                assert!(geometry.footprint.sides.iter().all(Option::is_some));
                let snapshot = world.capture_snapshot().unwrap();
                let restored = restore_lfrs(
                    &encode_lfrs(&snapshot),
                    revision.clone(),
                    world.committed_source().clone(),
                    world.config(),
                    ExecutionConfig::new(std::num::NonZeroU32::MIN),
                    SnapshotRestoreLimits::new(16 << 20, 4 << 10),
                )
                .unwrap();
                let handle = restored
                    .vehicle_handle(snapshot.vehicles()[0].snapshot_vehicle_id())
                    .unwrap();
                let recovered = restored
                    .world()
                    .committed_handoff_geometry(handle)
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    (recovered.front_handed_off, recovered.footprint),
                    (true, geometry.footprint)
                );
                cold = Some((restored.into_world(), handle));
            }
        }
        cleared |= front && reservation.is_none();
        if state.status() == VehicleStatus::Completed {
            break;
        }
    }
    let state = world.vehicle(vehicle).unwrap();
    assert!(front && cleared && compared_next);
    let (cold, restored_vehicle) = cold.expect("saved while rear was inside the physical gap");
    assert_eq!(digest(&cold), digest(&world));
    assert_eq!(
        cold.vehicle(restored_vehicle).unwrap().status(),
        VehicleStatus::Completed
    );
    assert_eq!(
        (state.status(), state.route_edge_index()),
        (VehicleStatus::Completed, 1)
    );
    assert_eq!(
        state.progress_mm(),
        revision.traffic().lane_lengths_millimetres()[direction[1].index()]
    );
}

#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn historical_layout_interior_support_control() {
    let (input, source) = pinned_network();
    for frame in Frame::ALL {
        let mut net = interior(&input, frame);
        let unverified = compile_slice(&net, &ReportSource::unverified_unknown());
        for lane in &net.lanes {
            assert_no_target(
                &unverified,
                edge_ordinal(&unverified, &lane.laneflow_id()).unwrap(),
            );
        }
        let revision = compile_slice(&net, &source);
        check_endpoints(&revision, &net);
        let edges =
            [0, 1, 2].map(|i| edge_ordinal(&revision, &format!("sumo:{ROAD}_{i}")).unwrap());
        let pose = revision.spatial().unwrap().lane_pose().unwrap();
        for (i, edge) in edges.iter().enumerate() {
            let line = pose.lane_geometry(*edge).unwrap();
            let p = line.points().first().unwrap();
            let q = line.points().last().unwrap();
            let dx = f64::from(q.x - p.x);
            let dz = f64::from(q.z - p.z);
            let length = dx.hypot(dz);
            assert!((length - 41.0).abs() < 0.005);
            let mut prev = -1.0;
            for knot in line.points() {
                let (x, z) = (f64::from(knot.x - p.x), f64::from(knot.z - p.z));
                let s = (x * dx + z * dz) / length;
                assert!(s > prev && ((z * dx - x * dz) / length).abs() <= 0.005 && knot.y == 0.0);
                prev = s;
            }
            let lane = revision
                .traffic()
                .relations()
                .lane_edge_authoring_lane(*edge)
                .unwrap();
            let footprint = revision.station_mapping().lane_footprint(lane).unwrap();
            let expected = [[1600, -1600], [-1700, -4900], [-5000, -8200]][i];
            assert_eq!(footprint.ends_mm, [expected; 2]);
            assert!(footprint.supports_wheel);
        }
        check_control_motion(&revision, [edges[0], edges[1]], frame);
        check_control_motion(&revision, [edges[1], edges[0]], frame);
        // 改变一个方向的许可后，物理共域及反向的跨越许可仍可从新修订独立读回。
        net.lanes
            .iter_mut()
            .find(|l| l.index == 0)
            .unwrap()
            .passenger
            .change_left = crate::sumo::net::Crossing::PassengerDenied;
        let denied = compile_slice(&net, &source);
        let class = profile_class(&denied, "sumo:passenger1").unwrap();
        for (from, to) in [(0, 1), (1, 0), (1, 2), (2, 1)] {
            let [a, b] =
                [from, to].map(|i| edge_ordinal(&denied, &format!("sumo:{ROAD}_{i}")).unwrap());
            let t = denied
                .handoff_targets(a, Some(class))
                .unwrap()
                .find(|t| t.edges()[1] == b)
                .unwrap();
            assert_eq!(t.common_stations_mm(), [Included(0), Included(41_000)]);
            assert_eq!(
                t.allowed_stations_mm().count(),
                usize::from((from, to) != (0, 1))
            );
        }
    }
}
