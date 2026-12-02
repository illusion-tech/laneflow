//! #1652：原始机动与孤立直段的对照分开编译。每次由固定 checkout 读取 LuST 坐标。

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
    RouteHandoffOccurrence, RouteHandoffRequest, RouteHandoffSpeedPlanError, RouteHandoffTrial,
    RouteRegisterInput, TickInput, VehicleSpawnInput, VehicleStatus, WorldPolicySelection,
};
use laneflow_static_contract::{
    EntityKind, LaneEdgeOrdinal, SPATIAL_JOIN_POSITION_TOLERANCE_METERS, VehicleProfileId,
    VehicleProfileOrdinal,
};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
    vehicle::{Failure, GeometryWorkLimits, HandoffOutcome, HandoffTargetsError},
};
use std::{ops::Bound::Included, path::PathBuf, sync::Arc};

const ROAD: &str = "--30528#28";
const THROUGH: [&str; 5] = [
    "--30528#29_1",
    ":-5548_3_1",
    "--30528#28_1",
    ":-27500_1_1",
    "--30528#27_1",
];

fn pinned_network() -> SumoNetwork {
    let root = PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("LUST_SOURCE_DIR"));
    let source = prepare_verified_lust_inputs(&root).unwrap();
    parse_sumo_network_xml(source.net_xml()).unwrap()
}

fn compile_slice(net: &SumoNetwork) -> Arc<SharedNetworkRevision> {
    let vtypes = parse_vtypes_xml(VTYPES).unwrap();
    let profiles = convert_vehicle_profiles(&select_passenger_vtypes(&vtypes).unwrap()).unwrap();
    let built = convert_network_topology_with_tll_and_profiles(
        net,
        &[],
        &profiles,
        &TopologyConvertOptions::default(),
        ReportSource::unverified_unknown(),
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
        let line = poses.lane_geometry(edge).unwrap();
        for (actual, raw) in [
            line.points().first().unwrap(),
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
    let mut net = pinned_network();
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
    let revision = compile_slice(&net);
    check_endpoints(&revision, &net);
    let edges = THROUGH.map(|lane| edge_ordinal(&revision, &format!("sumo:{lane}")).unwrap());
    assert_no_target(&revision, edges[2]);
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
    let mut seen = [false; 5];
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

/// 真实三车道原始弦的 5..46 m。局部对照对所有点使用同一刚体变换。
/// 原点取 0 号车道片段起点，第一轴沿其原始行驶方向。
#[derive(Clone, Copy, PartialEq)]
enum Frame {
    Lust,
    LaneLocal,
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
    for lane in &mut net.lanes {
        assert!(lane.width.is_none());
        let [p, q] = lane.shape[..] else {
            panic!("expected a two-knot source lane")
        };
        let start = xy(&p);
        let [dx, dz] = heading(start, xy(&q));
        lane.shape = [5.0, 46.0]
            .map(|s| {
                let (x, z) = (start[0] + s * dx, start[1] + s * dz);
                let (x, z) = match frame {
                    Frame::Lust => (x, z),
                    Frame::LaneLocal => {
                        let (x, z) = (x - (base[0] + 5.0 * hx), z - (base[1] + 5.0 * hz));
                        (6806.88 + x * hx + z * hz, 5727.52 - x * hz + z * hx)
                    }
                };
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

fn check_control_motion(
    revision: &Arc<SharedNetworkRevision>,
    direction: [LaneEdgeOrdinal; 2],
    frame: Frame,
) {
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
    if frame == Frame::Lust {
        assert_eq!(stations, [2, 40_998]);
    }
    assert!(stations[0] < 3_000 && stations[1] > 33_000);
    let input = RouteRegisterInput::new(direction).with_handoffs(vec![RouteHandoffOccurrence {
        revision: revision.network_revision(),
        source_index: 0,
        owner: target.owner(),
        left_index: target.left_index(),
        stations_mm: stations,
    }]);
    let mut world = install_world(revision, WorldPolicySelection::NotRequired, STEP);
    let profile = passenger(revision);
    let trial = RouteHandoffTrial {
        profile: revision.identity().stable_id(profile).unwrap(),
        station_window_mm: stations,
        rear_stations_mm: [3_000, 28_000],
        speed_m_s: 3.0,
        limits: GeometryWorkLimits::STANDARD,
    };
    let bound = world.bind_route_handoffs(&input, input.handoffs()).unwrap();
    let preview = world.preview_route_handoff_at(&bound, 0, &trial).unwrap();
    assert!(matches!(
        preview.report.outcome,
        HandoffOutcome::Located { .. }
    ));
    let plan = world.preview_route_handoff_speed_plan(
        &bound,
        0,
        &trial,
        world.config().handoff_driving().unwrap(),
    );
    let route = world.register_route(input).unwrap();
    // 后轴在 3 m 处，夹具 passenger1 前保险杠在后轴前 4.25 m。
    let vehicle = world
        .spawn_vehicle(VehicleSpawnInput::new(profile, route, 0, 7_250, 3_000))
        .unwrap();
    world
        .step_with_route_handoffs(
            TickInput::new(STEP),
            &[RouteHandoffRequest {
                vehicle,
                route,
                revision: revision.network_revision(),
                source_index: 0,
                station_window_mm: stations,
                rear_stations_mm: trial.rear_stations_mm,
                speed_m_s: trial.speed_m_s,
                limits: trial.limits,
            }],
        )
        .unwrap();
    if let Err(problem) = plan {
        assert!(frame == Frame::Lust);
        assert_eq!(
            problem,
            RouteHandoffSpeedPlanError::Travel {
                reason: Failure::WorkLimit,
                work: trial.limits.tracks
            }
        );
        assert!(world.vehicle_route_handoffs(vehicle).next().is_none());
        assert_eq!(world.vehicle(vehicle).unwrap().route_edge_index(), 0);
        return;
    }
    assert!(world.vehicle_route_handoffs(vehicle).next().is_some());
    let mut front = false;
    let mut cleared = false;
    for _ in 0..3_000 {
        world.step(TickInput::new(STEP)).unwrap();
        let state = world.vehicle(vehicle).unwrap();
        let reservation = world.vehicle_route_handoffs(vehicle).next();
        front |= state.route_edge_index() == 1 && reservation.is_some_and(|r| r.front_handed_off);
        cleared |= front && reservation.is_none();
        if state.status() == VehicleStatus::Completed {
            break;
        }
    }
    let state = world.vehicle(vehicle).unwrap();
    assert!(front && cleared);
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
    let source = pinned_network();
    for frame in [Frame::Lust, Frame::LaneLocal] {
        let mut net = interior(&source, frame);
        let original = compile_slice(&net);
        check_endpoints(&original, &net);
        for lane in &net.lanes {
            assert_no_target(
                &original,
                edge_ordinal(&original, &lane.laneflow_id()).unwrap(),
            );
        }
        // 3.20/3.40/3.20 的物理对照能保持中心与外缘。读回的中间路幅清楚标出修改。
        net.lanes.iter_mut().find(|l| l.index == 1).unwrap().width = Some("3.4".parse().unwrap());
        let revision = compile_slice(&net);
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
            let expected = [[1600, -1600], [-1600, -5000], [-5000, -8200]][i];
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
        let denied = compile_slice(&net);
        let class = profile_class(&denied, "sumo:passenger1").unwrap();
        for (from, to) in [(0, 1), (1, 0)] {
            let [a, b] =
                [from, to].map(|i| edge_ordinal(&denied, &format!("sumo:{ROAD}_{i}")).unwrap());
            let t = denied
                .handoff_targets(a, Some(class))
                .unwrap()
                .find(|t| t.edges()[1] == b)
                .unwrap();
            assert_eq!(t.common_stations_mm(), [Included(0), Included(41_000)]);
            assert_eq!(t.allowed_stations_mm().count(), usize::from(from == 1));
        }
    }
}
