mod crossing;

use super::*;
use laneflow_compiler::{
    IidmVehicleProfileInput, ParticipantClassReference, RigidTwoAxleGeometryInput,
    RoadVehicleGeometryInput, VehicleProfileInput, derive_canonical_stable_id_v1,
    profile_set::compile_profile_set,
};
use laneflow_passability::{
    Cancellation, FullNetwork, Journey, RequestLimits, Search, Target, Via, Visit, analyze, prepare,
};
use laneflow_runtime::{
    PolicyPin, RouteRegisterInput, TickInput, TrafficTransitionKind, VehicleSpawnInput,
    WorldPolicySelection, encode_lfrs,
};
use laneflow_static_contract::{
    EntityKind, ParticipantStreamOrdinal, RightOfWayPolicySetId, VehicleProfileOrdinal,
};
use laneflow_static_network::CheckedParticipantProfileSet;
use std::{num::NonZeroUsize, sync::Arc};

fn profiles() -> Arc<CheckedParticipantProfileSet> {
    let vehicle = VehicleProfileInput {
        vehicle_profile_key: "car",
        participant_class: ParticipantClassReference::local("road-user"),
        geometry: RoadVehicleGeometryInput::RigidTwoAxle(RigidTwoAxleGeometryInput {
            wheelbase_m: 2.6,
            track_width_m: 1.6,
            reference_height_m: 0.35,
            rear_overhang_m: 0.75,
            width_m: 1.9,
            bottom_height_m: -0.15,
            top_height_m: 1.15,
            max_steering_angle_rad: 0.6,
            max_steering_rate_rad_s: 0.7,
        }),
        iidm: IidmVehicleProfileInput {
            length_meters: 4.5,
            desired_speed_meters_per_second: 13.,
            min_gap_meters: 2.,
            time_headway_seconds: 1.5,
            max_acceleration_meters_per_second_squared: 1.5,
            comfortable_deceleration_meters_per_second_squared: 2.,
            emergency_deceleration_meters_per_second_squared: 4.,
        },
    };
    let data = compile_profile_set("city", &[vehicle], FormatLimits::HARD).unwrap();
    Arc::new(CheckedParticipantProfileSet::read(data.bytes(), FormatLimits::HARD).unwrap())
}

#[test]
fn missing_interior_surface_cannot_borrow_an_approach_or_change_a_live_world() {
    let input = source_with(10., crossing::add);
    let inputs = modules(input.as_bytes());
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
    let disabled = tool
        .start(&candidate, Validation::default())
        .unwrap()
        .run()
        .unwrap();
    let publication = tool
        .publish(&disabled, Consent::default(), &publisher())
        .unwrap();
    let net = publication.network();
    let policy = RightOfWayPolicySetId::from_untyped(
        derive_canonical_stable_id_v1(EntityKind::RightOfWayPolicySet, "city", "policy").unwrap(),
    );
    let traffic = net.traffic();
    let path = net
        .conflict()
        .participant_stream(ParticipantStreamOrdinal::from_raw(0))
        .unwrap()
        .maneuver_path();
    let edges = traffic.maneuvers().maneuver_path(path).unwrap().edges();
    let enter = || {
        let mut world = host::install_configured(
            net,
            host::editable(publication),
            profiles(),
            WorldPolicySelection::Pinned(PolicyPin { policy }),
        );
        let route = world
            .register_route(RouteRegisterInput::new(edges.to_vec()))
            .unwrap();
        let gate = traffic.lane_lengths_millimetres()[edges[0].index()];
        let vehicle = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, gate, 10_000)
                    .with_open_entrance(),
            )
            .unwrap();
        world.step(TickInput::new(100)).unwrap();

        (world, vehicle)
    };
    let (mut world, vehicle) = enter();
    let (mut untouched, other) = enter();

    let reservation = world.conflict_reservation(vehicle).unwrap();
    let decisions = world.latest_conflict_decisions().to_vec();
    let events = world.latest_transition_events().to_vec();
    assert!(!decisions.is_empty());
    assert!(
        events
            .iter()
            .any(|e| matches!(e.kind(), TrafficTransitionKind::GateCrossed { .. }))
    );
    let binding = world.world_binding();
    let snapshot = encode_lfrs(&world.capture_snapshot().unwrap());
    assert_eq!(
        encode_lfrs(&untouched.capture_snapshot().unwrap()),
        snapshot
    );
    let rel = traffic.relations();
    let lane = rel.lane_edge_authoring_lane(edges[0]).unwrap();
    let road = rel
        .section_corridor(rel.authoring_section(lane).unwrap())
        .unwrap();
    let surface = net.station_mapping().surface_spans(road).to_vec();
    assert!(!surface.is_empty());
    assert!(rel.lane_edge_authoring_lane(edges[1]).is_none());
    let unchanged = || {
        assert!(Arc::ptr_eq(&world.revision(), net));
        assert_eq!(world.world_binding(), binding);
        assert_eq!(
            world.revision().station_mapping().surface_spans(road),
            surface
        );
        assert_eq!(world.latest_transition_events(), events);
        assert_eq!(world.latest_conflict_decisions(), decisions);
        assert_eq!(world.conflict_reservation(vehicle), Some(reservation));
        assert_eq!(encode_lfrs(&world.capture_snapshot().unwrap()), snapshot);
    };

    // 在完全相同的受检修订上，单独试算可用，清单经过的内部边却没有这张路面。
    let mut fixed = on_road(net, road);
    fixed.surroundings.as_mut().unwrap().interior_m = [[-300., 300.]; 3];
    let mut variable = fixed;
    let mut control = active();
    control.model = 2;
    variable.key.model = 2;
    variable.strategy = Strategy::VariableBody(&control);
    let trials = [fixed, variable];
    let stop = Cancellation::default();
    let workers = NonZeroUsize::new(2).unwrap();
    let checked = prepare(net, Request::Trials(&trials), RequestLimits::MAX, &stop)
        .unwrap()
        .run(workers)
        .unwrap();
    assert!(
        checked
            .entries()
            .iter()
            .all(|row| row.selected == Verdict::Pass && row.work > 0),
        "{:?}",
        checked.entries()
    );
    unchanged();

    let visits = [
        Visit {
            edge: edges[0],
            travel_mm: [0, 13_000],
            incoming: None,
        },
        Visit {
            edge: edges[1],
            travel_mm: [13_000, 26_000],
            incoming: Some(Via::Maneuver { path, step: 0 }),
        },
        Visit {
            edge: edges[2],
            travel_mm: [26_000, 40_000],
            incoming: Some(Via::Maneuver { path, step: 1 }),
        },
    ];
    let journeys = trials.map(|t| Journey {
        key: t.key,
        visits: &visits,
    });
    let fleet = trials.map(|t| Target {
        model: t.key.model,
        load: t.key.load,
        source: t.source,
    });
    let plan = FullNetwork {
        revision: net.network_revision(),
        trials: &trials,
        journeys: &journeys,
        fleet: &fleet,
        required: &[],
    };
    let req = Request::Full(&plan);
    let cold = analyze(net, req, &stop).unwrap();
    for (i, row) in cold.entries().iter().enumerate() {
        let issue = row.surface_issue.unwrap();
        assert_eq!(issue.visit, 1);
        assert_eq!(issue.edge, edges[1]);
        assert_eq!(issue.travel_mm, visits[1].travel_mm);
        assert!(issue.other_corridor.is_none());
        assert_eq!(row.search, Search::SurfaceUnavailable);
        assert_eq!(row.reference, Verdict::Unproven);
        assert_eq!(row.selected, Verdict::Unproven);
        assert!(cold.motions(i).unwrap().is_empty());
        assert_eq!(row.work, 0);
    }
    let excluded = exclusions(&cold);
    assert_eq!(
        cold.assess_excluding(net, req, Condition::RequirePass, &excluded)
            .unwrap()
            .decision(),
        Decision::Block
    );
    assert_eq!(
        cold.assess(net, req, Condition::BlockOnFailure),
        Ok(Decision::Confirm)
    );
    unchanged();
    let parallel = prepare(net, req, RequestLimits::MAX, &stop)
        .unwrap()
        .run_affected(
            Some(laneflow_passability::Baseline {
                network: net,
                report: &cold,
            }),
            workers,
        )
        .unwrap();
    assert_eq!(parallel.entries(), cold.entries());
    assert!(
        parallel
            .execution()
            .iter()
            .all(|e| !matches!(e.action, Action::Reused { .. }))
    );
    unchanged();
    let too_small = RequestLimits {
        bytes: 0,
        ..RequestLimits::MAX
    };
    assert!(matches!(
        prepare(net, req, too_small, &stop),
        Err(AnalysisError::Budget(laneflow_passability::Resource::Bytes))
    ));
    unchanged();
    let pending = prepare(net, req, RequestLimits::MAX, &stop).unwrap();
    stop.cancel();
    assert_eq!(pending.run(workers).unwrap_err(), AnalysisError::Cancelled);
    unchanged();

    // 同一来源重新编制。即使显式排除了清单中的覆盖缺口，未证工况仍阻止严格发布。
    let next = tool.prepare(&inputs, options(&compiler)).unwrap();
    let strict = Validation {
        scope: Scope::Full(&plan),
        condition: Condition::RequirePass,
    };
    let rejected = tool
        .start(&next, strict)
        .unwrap()
        .run_with(too_small, workers);
    assert!(matches!(
        rejected,
        Err(Error::Analysis(AnalysisError::Budget(
            laneflow_passability::Resource::Bytes
        )))
    ));
    let review = tool.start(&next, strict).unwrap().run().unwrap();
    assert_eq!(review.report().entries(), cold.entries());
    let gaps = exclusions(review.report());
    let consent = Consent {
        exclusions: &gaps,
        ..Consent::default()
    };
    assert!(matches!(
        tool.publish(&review, consent, &publisher()),
        Err(Error::Blocked)
    ));
    assert!(std::ptr::eq(
        tool.published().unwrap().report(),
        disabled.report()
    ));
    unchanged();

    // 两个世界从同一入口状态继续运行，逐步核对到车尾离开、原预约释放。
    for _ in 0..100 {
        world.step(TickInput::new(100)).unwrap();
        untouched.step(TickInput::new(100)).unwrap();
        assert_eq!(
            world.latest_transition_events(),
            untouched.latest_transition_events()
        );
        assert_eq!(
            world.latest_conflict_decisions(),
            untouched.latest_conflict_decisions()
        );
        assert_eq!(
            world.conflict_reservation(vehicle),
            untouched.conflict_reservation(other)
        );
        assert_eq!(
            encode_lfrs(&world.capture_snapshot().unwrap()),
            encode_lfrs(&untouched.capture_snapshot().unwrap())
        );
        if world.conflict_reservation(vehicle).is_none() {
            return;
        }
    }
    panic!("车辆未在预期时间内释放冲突预约");
}
