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
use laneflow_spatial::{
    CanonicalPoseBatch, FramePlacementToken, PoseInput, PoseRecordId, SpatialSession,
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
    let mut build = options(&compiler);
    build.network = SharedNetworkBuildOptions::new(
        SpatialBuildOption::RetainAvailable,
        SharedNetworkBuildLimits::new(128 << 20, 64 << 20),
    );
    let candidate = tool.prepare(&inputs, build).unwrap();
    let disabled = tool
        .start(&candidate, Validation::default())
        .unwrap()
        .run()
        .unwrap();
    let publication = tool
        .publish(&disabled, Consent::default(), &publisher())
        .unwrap();
    let net = publication.publication().network();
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
            host::editable(&publication),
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

    // 只在第一个世界提取本拍实际位姿。保留表现会话，再复算两种策略的全部证据。
    let mut session = SpatialSession::bind(Arc::clone(net)).unwrap().unwrap();
    let sources = world.committed_pose_sources().collect::<Vec<_>>();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].0, vehicle);
    let input = PoseInput::from_source(PoseRecordId::new(1), sources[0].1);
    let mut batch = CanonicalPoseBatch::new();
    session
        .extract_pose_batch(FramePlacementToken::new(1), &[input], &mut batch)
        .unwrap();
    assert_eq!(batch.records().len(), 1);
    assert_eq!(batch.records()[0].record(), input.record());
    let with_poses = analyze(net, Request::Trials(&trials), &stop).unwrap();
    assert_eq!(with_poses.entries(), checked.entries());
    assert_eq!(with_poses.execution(), checked.execution());
    for i in 0..trials.len() {
        assert_eq!(with_poses.motions(i), checked.motions(i));
    }
    assert_eq!(world.committed_pose_sources().collect::<Vec<_>>(), sources);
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
        tool.published().unwrap(),
        publication.publication()
    ));
    assert!(std::ptr::eq(publication.report(), disabled.report()));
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

#[test]
fn selecting_one_road_keeps_only_related_maneuvers_and_their_whole_journeys() {
    use laneflow_passability::{Link, RequiredSequence, Requirement};
    use laneflow_static_contract::RoadCorridorOrdinal;
    let input = source_with(10., crossing::add);
    let inputs = modules(input.as_bytes());
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
    let net = candidate.network();
    let rel = net.traffic().relations();
    let straight = (0..5)
        .map(|i| RoadCorridorOrdinal::try_from_usize(i).unwrap())
        .find(|&r| net.station_mapping().surface_spans(r)[0].jets[0][0] == 0.)
        .unwrap();
    let path = net
        .conflict()
        .participant_stream(ParticipantStreamOrdinal::from_raw(0))
        .unwrap()
        .maneuver_path();
    let edges = net
        .traffic()
        .maneuvers()
        .maneuver_path(path)
        .unwrap()
        .edges();
    let approach = rel
        .section_corridor(
            rel.authoring_section(rel.lane_edge_authoring_lane(edges[0]).unwrap())
                .unwrap(),
        )
        .unwrap();
    let local = on_road(net, straight);
    let mut remote = on_road(net, approach);
    remote.key.journey = 2;
    let cases = Plan::new(net, vec![local]);
    let trials = [local, remote];
    let links = [0, 1].map(|i| Link {
        from: edges[i],
        to: edges[i + 1],
        via: Via::Maneuver {
            path,
            step: i as u32,
        },
    });
    let visits = [0, 1, 2].map(|i| Visit {
        edge: edges[i],
        travel_mm: [[0, 13_000], [13_000, 26_000], [26_000, 40_000]][i],
        incoming: i.checked_sub(1).map(|n| links[n].via),
    });
    let journeys = [
        cases.journeys()[0],
        Journey {
            key: remote.key,
            visits: &visits,
        },
    ];
    let fleet = &cases.fleet;
    let plan = FullNetwork {
        revision: net.network_revision(),
        trials: &trials,
        journeys: &journeys,
        fleet,
        required: &[RequiredSequence {
            target: fleet[0],
            links: &links,
        }],
    };
    for (road, index, expected) in [
        (straight, 0, Decision::Continue),
        (approach, 1, Decision::Block),
    ] {
        let selection = Selection {
            plan: &plan,
            targets: fleet,
            roads: &[net.identity().stable_id(road).unwrap()],
        };
        let review = tool
            .start(
                &candidate,
                Validation {
                    scope: Scope::Selected(&selection),
                    condition: Condition::RequirePass,
                },
            )
            .unwrap()
            .run()
            .unwrap();
        let report = review.report();
        assert_eq!(report.entries().len(), 1);
        assert_eq!(report.execution()[0].input_index, index);
        let contains = |r| report.coverage().iter().any(|row| row.requirement == r);
        assert_eq!(contains(Requirement::Edge(edges[1])), index == 1);
        assert_eq!(contains(Requirement::Sequence(0)), index == 1);
        for link in links {
            assert_eq!(contains(Requirement::Connection(link)), index == 1);
        }
        let hops = report
            .coverage()
            .iter()
            .filter(|row| {
                matches!(
                    row.requirement,
                    Requirement::Connection(Link {
                        via: Via::Maneuver { .. },
                        ..
                    })
                )
            })
            .count();
        assert_eq!(hops, 2 * index);
        if index == 1 {
            assert_eq!(report.entries()[0].search, Search::SurfaceUnavailable);
        }
        assert_eq!(tool.assess(&review, &exclusions(report)).unwrap(), expected);
    }
}

#[test]
fn repeating_an_edge_cannot_fill_it_with_two_partial_visits() {
    use laneflow_passability::{Coverage, Requirement, basic_requirements};
    let input = source_with(10., crossing::loop_roads);
    let inputs = modules(input.as_bytes());
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
    let net = candidate.network();
    let stop = Cancellation::default();
    let required = basic_requirements(net, &stop).unwrap();
    let next = |edge| {
        required.iter().find_map(|r| match r {
            Requirement::Connection(l) if l.from == edge => Some(l.to),
            _ => None,
        })
    };
    let a = required
        .iter()
        .find_map(|r| match r {
            Requirement::Edge(e)
                if next(*e).and_then(next).and_then(next).and_then(next) == Some(*e) =>
            {
                Some(*e)
            }
            _ => None,
        })
        .unwrap();
    let b = next(a).unwrap();
    let c = next(b).unwrap();
    let d = next(c).unwrap();
    let rel = net.traffic().relations();
    let owner = |edge| {
        rel.section_corridor(
            rel.authoring_section(rel.lane_edge_authoring_lane(edge).unwrap())
                .unwrap(),
        )
        .unwrap()
    };
    let trials = [on_road(net, owner(a))];
    // 连接关系真实，但在单走廊轨迹上声称经过一整圈。返回起始边不能补齐覆盖。
    let visits = std::array::from_fn::<_, 5, _>(|i| Visit {
        edge: [a, b, c, d, a][i],
        travel_mm: [i as u64 * 8_000, (i + 1) as u64 * 8_000],
        incoming: (i > 0).then_some(Via::Direct),
    });
    let journeys = [Journey {
        key: trials[0].key,
        visits: &visits,
    }];
    let fleet = [Target {
        model: 1,
        load: 1,
        source: trials[0].source,
    }];
    let plan = FullNetwork {
        revision: net.network_revision(),
        trials: &trials,
        journeys: &journeys,
        fleet: &fleet,
        required: &[],
    };
    let review = tool
        .start(
            &candidate,
            Validation {
                scope: Scope::Full(&plan),
                condition: Condition::RequirePass,
            },
        )
        .unwrap()
        .run()
        .unwrap();
    let r = review.report();
    assert_eq!(r.entries()[0].selected, Verdict::Unproven);
    let issue = r.entries()[0].surface_issue.unwrap();
    assert_eq!(issue.visit, 1);
    assert_eq!(issue.other_corridor, Some(owner(b)));
    assert_eq!(
        r.coverage()
            .iter()
            .find(|r| r.requirement == Requirement::Edge(a))
            .unwrap()
            .coverage,
        Coverage::Partial
    );
    assert!(
        r.coverage()
            .iter()
            .filter(|r| matches!(r.requirement, Requirement::Connection(_)))
            .all(|r| r.is_gap())
    );
    assert_eq!(
        tool.assess(&review, &exclusions(r)).unwrap(),
        Decision::Block
    );
    let warm = laneflow_passability::analyze_affected(
        net,
        &plan,
        Some(laneflow_passability::Baseline {
            network: net,
            report: r,
        }),
        &stop,
    )
    .unwrap();
    assert_eq!(warm.entries(), r.entries());
    assert_eq!(warm.coverage(), r.coverage());
    assert!(warm.motions(0).unwrap().is_empty());
}
