use super::*;
use laneflow_runtime::RouteHandoffSpeedPlanError;
use laneflow_static_network::vehicle::Failure;

#[test]
fn oblique_handoff_plan_at_kilometre_coordinates() {
    // 合成直路朝向 (-5/13, 12/13)，相邻中心距 3.30 m，端点坐标需量化为 f32。
    let net = parse_sumo_network_xml(include_str!(
        "../../../../tests/fixtures/minimal/oblique-lane-change.net.xml"
    ))
    .unwrap();
    let revision = compile_slice(&net, &ReportSource::unverified_unknown());
    let [a, b] =
        ["sumo:oblique_0", "sumo:oblique_1"].map(|id| edge_ordinal(&revision, id).unwrap());
    let world = install_world(
        &revision,
        crate::convert::executable_demand::historical_profiles(),
        WorldPolicySelection::NotRequired,
        STEP,
    );
    for direction in [[a, b], [b, a]] {
        let (input, trial) = control_trial(&revision, direction);
        let bound = world.bind_route_handoffs(&input, input.handoffs()).unwrap();
        world
            .preview_route_handoff_speed_plan(
                &bound,
                0,
                &trial,
                world.config().handoff_driving().unwrap(),
            )
            .unwrap();
    }
}

#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn historical_layout_travel_budget() {
    let (source, _) = pinned_network();
    let [original, translated, rotated, local] = Frame::ALL.map(|frame| {
        let mut net = interior(&source, frame);
        // 复现旧版的共边对照，只加宽中间车道。真实路幅与间隔另验。
        net.lanes.iter_mut().find(|l| l.index == 1).unwrap().width = Some("3.40".parse().unwrap());
        let revision = compile_slice(&net, &ReportSource::unverified_unknown());
        check_endpoints(&revision, &net);
        let [a, b] = [0, 1].map(|i| edge_ordinal(&revision, &format!("sumo:{ROAD}_{i}")).unwrap());
        let poses = revision.spatial().unwrap().lane_pose().unwrap();
        let center = poses.lane_geometry(a).unwrap();
        let p = center.points().first().unwrap();
        let q = center.points().last().unwrap();
        let start = [p.x, p.z].map(f64::from);
        let end = [q.x, q.z].map(f64::from);
        eprintln!("{frame:?} LFCA XZ (m): {start:?} -> {end:?}");
        for direction in [[a, b], [b, a]] {
            check_widened_motion(&revision, direction, frame);
        }
        (start, [end[0] - start[0], end[1] - start[1]])
    });
    let near = |a: [f64; 2], b: [f64; 2]| {
        assert!(
            libm::hypot(a[0] - b[0], a[1] - b[1])
                <= f64::from(SPATIAL_JOIN_POSITION_TOLERANCE_METERS),
            "{a:?} vs {b:?}"
        );
    };
    assert!(libm::hypot(original.0[0], original.0[1]) > 1_000.);
    assert!(original.1[0] < 0. && original.1[1] > 0.);
    near(translated.0, [0.; 2]);
    near(translated.1, original.1);
    near(rotated.0, original.0);
    near(rotated.1, [41., 0.]);
    near(local.0, [0.; 2]);
    near(local.1, [41., 0.]);
}

fn check_widened_motion(
    revision: &Arc<SharedNetworkRevision>,
    direction: [LaneEdgeOrdinal; 2],
    frame: Frame,
) {
    let (input, trial) = control_trial(revision, direction);
    if frame == Frame::Lust {
        assert_eq!(trial.station_window_mm, [2, 40_998]);
    }
    let occurrence = &input.handoffs()[0];
    assert!(
        revision
            .lane_gap(occurrence.owner, occurrence.left_index)
            .unwrap()
            .is_none()
    );
    let mut world = install_world(
        revision,
        crate::convert::executable_demand::historical_profiles(),
        WorldPolicySelection::NotRequired,
        STEP,
    );
    let bound = world.bind_route_handoffs(&input, input.handoffs()).unwrap();
    let world_config = world.config();
    let config = world_config.handoff_driving().unwrap();
    let plan = world
        .preview_route_handoff_speed_plan(&bound, 0, &trial, config)
        .unwrap();
    eprintln!(
        "3.40 m {frame:?} {direction:?}: travel_work={}",
        plan.travel_work
    );
    // 几何准入和行程求界分别使用 tracks。斜向时前者也可能先耗尽。
    let mut limited = trial;
    limited.limits.tracks = plan.travel_work.checked_sub(1).unwrap();
    let error = world
        .preview_route_handoff_speed_plan(&bound, 0, &limited, config)
        .unwrap_err();
    eprintln!("tracks={} {error:?}", limited.limits.tracks);
    if error == RouteHandoffSpeedPlanError::Unlocated(HandoffOutcome::GeometryRejected) {
        assert!(
            matches!(frame, Frame::Lust | Frame::Translated),
            "{frame:?} {direction:?}"
        );
    } else {
        assert_eq!(
            error,
            RouteHandoffSpeedPlanError::Travel {
                reason: Failure::WorkLimit,
                work: limited.limits.tracks,
            },
            "{frame:?} {direction:?}"
        );
    }
    let mut denied = install_world(
        revision,
        crate::convert::executable_demand::historical_profiles(),
        WorldPolicySelection::NotRequired,
        STEP,
    );
    let rejected = request_control_handoff(&mut denied, revision, input.clone(), limited);
    assert!(denied.vehicle_route_handoffs(rejected).next().is_none());
    assert_eq!(denied.vehicle(rejected).unwrap().route_edge_index(), 0);

    let vehicle = request_control_handoff(&mut world, revision, input, trial);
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
    assert!(front && cleared, "{frame:?} {direction:?}");
    assert_eq!(
        (
            state.status(),
            state.route_edge_index(),
            state.progress_mm()
        ),
        (
            VehicleStatus::Completed,
            1,
            revision.traffic().lane_lengths_millimetres()[direction[1].index()]
        )
    );
}
