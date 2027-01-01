use super::*;
use laneflow_static_contract::LaneEdgeOrdinal as Edge;
use laneflow_static_network::{
    SharedNetworkRevision,
    vehicle::{CorridorTrace, RearAxleTrace},
};

fn journey(net: &SharedNetworkRevision, id: u64, start: u64, end: u64) -> Trial<'_> {
    let mut t = trial(net);
    t.key.journey = id;
    let x = if start > end { 8. } else { 0. };
    t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
        stations_mm: [start, end],
        from_m: [x; 2],
        to_m: [x; 2],
    });
    t.limits.work = 12_000;
    t
}

fn visit(edge: Edge, a: u64, b: u64) -> Visit {
    Visit {
        edge,
        travel_mm: [a, b],
        incoming: (a > 0).then_some(Via::Direct),
    }
}

fn connection(pair: &[Edge]) -> Link {
    Link {
        from: pair[0],
        to: pair[1],
        via: Via::Direct,
    }
}

fn chain(net: &SharedNetworkRevision) -> &[Edge] {
    let lane = trial(net).track.traversable_lanes[0];
    net.traffic()
        .relations()
        .authoring_edge_chain(lane)
        .unwrap()
}

#[test]
fn full_network_uses_each_directed_cut_and_keeps_missing_loads() {
    for reverse in [false, true] {
        let net = support::road_with_cuts(0., 0., SpatialBuildOption::Omit, &[20., 40.], reverse);
        let edges = chain(&net);
        let (a, b) = if reverse { (60_000, 0) } else { (0, 60_000) };
        let trials = [journey(&net, 1, a, b)];
        let visits = [
            visit(edges[0], 0, 20_000),
            visit(edges[1], 20_000, 40_000),
            visit(edges[2], 40_000, 60_000),
        ];
        let journeys = [Journey {
            key: trials[0].key,
            visits: &visits,
        }];
        let target = Target {
            model: 1,
            load: 1,
            source: trials[0].source,
        };
        let fleet = [target, Target { load: 2, ..target }];
        let links = [connection(&edges[..2]), connection(&edges[1..])];
        let required = [RequiredSequence {
            target,
            links: &links,
        }];
        let plan = FullNetwork {
            revision: net.network_revision(),
            trials: &trials,
            journeys: &journeys,
            fleet: &fleet,
            required: &required,
        };
        let request = Request::Full(&plan);
        let report = analyze(&net, request, &Cancellation::default()).unwrap();
        assert_eq!(report.coverage().len(), if reverse { 15 } else { 13 });
        for row in report.coverage() {
            assert_eq!(
                row.is_gap(),
                row.target.load == 2
                    || matches!(row.requirement,Requirement::Edge(e) if !edges.contains(&e)),
                "{row:?}"
            );
        }
        // 边的经过完整，但走廊末端车头没有延续，清单不能替几何判通过。
        assert_ne!(report.entries()[0].selected, Verdict::Pass);
        assert_eq!(
            report.assess(&net, request, Condition::RequirePass),
            Ok(Decision::Block)
        );
        let copy = FullNetwork { ..plan };
        assert_eq!(
            report.assess(&net, Request::Full(&copy), Condition::ReportOnly),
            Err(Error::Stale)
        );
    }
}

#[test]
fn two_trials_never_fill_one_edge_and_touching_trials_do_not_cross_a_seam() {
    let net = support::road_with_cuts(
        0.,
        0.,
        SpatialBuildOption::Omit,
        &[10., 20., 40., 50.],
        false,
    );
    let edges = chain(&net);
    let trials = [
        journey(&net, 1, 10_000, 20_000),
        journey(&net, 2, 20_000, 34_000),
        journey(&net, 3, 30_000, 40_000),
        journey(&net, 4, 40_000, 50_000),
    ];
    let parts = [
        [visit(edges[1], 0, 10_000)],
        [visit(edges[2], 0, 14_000)],
        [visit(edges[2], 0, 10_000)],
        [visit(edges[3], 0, 10_000)],
    ];
    let journeys: [_; 4] = std::array::from_fn(|i| Journey {
        key: trials[i].key,
        visits: &parts[i],
    });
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
    let request = Request::Full(&plan);
    let report = analyze(&net, request, &Cancellation::default()).unwrap();
    assert!(report.entries().iter().all(|t| t.selected == Verdict::Pass));
    let covered = |r| {
        report
            .coverage()
            .iter()
            .find(|x| x.requirement == r)
            .unwrap()
            .coverage
    };
    assert_eq!(covered(Requirement::Edge(edges[2])), Coverage::Partial);
    assert_eq!(
        covered(Requirement::Connection(connection(&edges[1..3]))),
        Coverage::Missing
    );
    assert_eq!(
        report.assess(&net, request, Condition::BlockOnFailure),
        Ok(Decision::Warn)
    );
    assert_eq!(
        report.assess(&net, request, Condition::RequirePass),
        Ok(Decision::Block)
    );
}

#[test]
fn adjacent_pairs_are_not_a_three_edge_journey_and_wrong_links_are_rejected() {
    let net = support::road_with_cuts(
        0.,
        0.,
        SpatialBuildOption::Omit,
        &[10., 20., 40., 50.],
        false,
    );
    let edges = &chain(&net)[1..4];
    let trials = [
        journey(&net, 1, 10_000, 40_000),
        journey(&net, 2, 20_000, 50_000),
    ];
    let a = [visit(edges[0], 0, 10_000), visit(edges[1], 10_000, 30_000)];
    let b = [visit(edges[1], 0, 20_000), visit(edges[2], 20_000, 30_000)];
    let journeys = [
        Journey {
            key: trials[0].key,
            visits: &a,
        },
        Journey {
            key: trials[1].key,
            visits: &b,
        },
    ];
    let target = Target {
        model: 1,
        load: 1,
        source: trials[0].source,
    };
    let links = [connection(&edges[..2]), connection(&edges[1..])];
    let required = [RequiredSequence {
        target,
        links: &links,
    }];
    let plan = FullNetwork {
        revision: net.network_revision(),
        trials: &trials,
        journeys: &journeys,
        fleet: &[target],
        required: &required,
    };
    let report = analyze(&net, Request::Full(&plan), &Cancellation::default()).unwrap();
    assert!(report.coverage().last().unwrap().is_gap());
    for l in links {
        assert!(
            report
                .coverage()
                .iter()
                .any(|row| row.requirement == Requirement::Connection(l) && !row.is_gap())
        );
    }
    for bad in [
        Visit {
            edge: edges[2],
            ..a[1]
        },
        Visit {
            travel_mm: [10_001, 30_000],
            ..a[1]
        },
        Visit {
            incoming: None,
            ..a[1]
        },
    ] {
        let broken = [a[0], bad];
        let changed = [
            Journey {
                visits: &broken,
                ..journeys[0]
            },
            journeys[1],
        ];
        let other = FullNetwork {
            journeys: &changed,
            ..plan
        };
        assert_eq!(
            analyze(&net, Request::Full(&other), &Cancellation::default()).unwrap_err(),
            Error::InvalidManifest
        );
    }
}

#[test]
fn real_maneuvers_keep_repeated_hops_and_do_not_create_spurious_direct_links() {
    use laneflow_compiler::{
        CompilationUnitBuilder, CompileProfile, JunctionInput, JunctionReference, LaneEdgeInput,
        LaneEdgeReference, ManeuverPathInput, MovementInput, MovementReference,
        ParticipantClassInput, SourceModuleHeader, SourceModuleHeaderInput, SyntheticModuleBuilder,
    };
    use laneflow_static_contract::{ManeuverPathOrdinal, NetworkVehicleDesign};
    let limits = CompileProfile::single_network_10k_stable_entities();
    let header = SourceModuleHeader::new(
        SourceModuleHeaderInput {
            vehicle_design: NetworkVehicleDesign::PASSENGER,
            authoring_namespace_id: "city/coverage",
            source_document_key: "route.document",
            generator_build_id: "git:0123456789abcdef",
            parameters_and_inputs_digest: [1; 32],
            frontend_options_digest: [2; 32],
            random_seed: Some(1),
            provenance: "repository:laneflow",
        },
        &limits,
    )
    .unwrap();
    let mut module = SyntheticModuleBuilder::new(header, &limits).unwrap();
    module
        .add_participant_class(ParticipantClassInput {
            participant_class_key: "road-user",
            extends: None,
        })
        .unwrap();
    let edges: [(&str, &[&str]); 7] = [
        ("in", &["bend", "bypass", "plain"]),
        ("bend", &["left", "loop"]),
        ("left", &["out"]),
        ("loop", &["bend", "out"]),
        ("out", &[]),
        ("plain", &[]),
        ("bypass", &[]),
    ];
    for (lane_edge_key, next) in edges {
        let successors: Vec<_> = next.iter().copied().map(LaneEdgeReference::local).collect();
        module
            .add_lane_edge_with_design(
                LaneEdgeInput {
                    lane_edge_key,
                    length_meters: 25.,
                    speed_limit_meters_per_second: 10.,
                    successors: &successors,
                },
                None,
            )
            .unwrap();
    }
    module
        .add_junction(JunctionInput {
            junction_key: "meeting",
        })
        .unwrap();
    module
        .add_movement(MovementInput {
            movement_key: "cross",
            junction: JunctionReference::local("meeting"),
            directed_entry_approach_key: "north",
            directed_exit_approach_key: "south",
            turn_direction: None,
        })
        .unwrap();
    let paths: [(&str, &[&str], &str); 3] = [
        ("short", &["bend", "left"], "out"),
        ("twice", &["bend", "loop", "bend", "loop"], "out"),
        ("bypass", &[], "bypass"),
    ];
    for (maneuver_path_key, inside, exit) in paths {
        let internals: Vec<_> = inside
            .iter()
            .copied()
            .map(LaneEdgeReference::local)
            .collect();
        module
            .add_maneuver_path_with_design(
                ManeuverPathInput {
                    maneuver_path_key,
                    movement: MovementReference::local("cross"),
                    entry_edge: LaneEdgeReference::local("in"),
                    internal_edges: &internals,
                    exit_edge: LaneEdgeReference::local(exit),
                },
                None,
            )
            .unwrap();
    }
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_synthetic_module(module.finish().unwrap()).unwrap();
    let network = support::build(unit, SpatialBuildOption::Omit);
    let required = basic_requirements(&network, &Cancellation::default()).unwrap();
    let maneuvers = network.traffic().maneuvers();
    assert_eq!(maneuvers.maneuver_path_count(), 3);
    let mut hops = 0;
    for i in 0..3 {
        let path = ManeuverPathOrdinal::from_raw(i);
        for (step, pair) in maneuvers
            .maneuver_path(path)
            .unwrap()
            .edges()
            .windows(2)
            .enumerate()
        {
            let mut l = connection(pair);
            assert!(!required.contains(&Requirement::Connection(l)));
            l.via = Via::Maneuver {
                path,
                step: step as u32,
            };
            assert!(required.contains(&Requirement::Connection(l)));
            hops += 1;
        }
    }
    assert_eq!(hops, 9);
    assert_eq!(
        required
            .iter()
            .filter(|r| matches!(
                r,
                Requirement::Connection(Link {
                    via: Via::Direct,
                    ..
                })
            ))
            .count(),
        1
    );
    assert_eq!(required.len(), 1 + edges.len() + hops + 1);
}

#[test]
fn confirmations_only_reduce_this_reports_scope_and_never_erase_an_actual_trial() {
    use std::num::NonZeroU64;
    let net = support::road_with_cuts(
        0.,
        0.,
        SpatialBuildOption::Omit,
        &[10., 20., 40., 50.],
        false,
    );
    let edges = &chain(&net)[1..4];
    let visits = [
        visit(edges[0], 0, 10_000),
        visit(edges[1], 10_000, 30_000),
        visit(edges[2], 30_000, 40_000),
    ];
    let t = journey(&net, 1, 10_000, 50_000);
    let journeys = [Journey {
        key: t.key,
        visits: &visits,
    }];
    let target = Target {
        model: 1,
        load: 1,
        source: t.source,
    };
    let links = [connection(&edges[..2]), connection(&edges[1..])];
    let required = [RequiredSequence {
        target,
        links: &links,
    }];
    let mut touching = t;
    touching.body.heights_m[0] = -0.56;
    touching.underside_m[1] = [-0.56; 2];
    let mut unknown = t;
    unknown.surroundings = None;
    let mut misplaced = t;
    misplaced.track.trace = journey(&net, 1, 11_000, 51_000).track.trace;
    for (trial, expected) in [
        (t, Verdict::Pass),
        (touching, Verdict::Fail),
        (unknown, Verdict::Unproven),
        (misplaced, Verdict::Unproven),
    ] {
        let trials = [trial];
        let plan = FullNetwork {
            revision: net.network_revision(),
            trials: &trials,
            journeys: &journeys,
            fleet: &[target],
            required: &required,
        };
        let request = Request::Full(&plan);
        let analyze_once = || analyze(&net, request, &Cancellation::default()).unwrap();
        let report = analyze_once();
        let strict = Condition::RequirePass;
        assert_eq!(
            report.entries()[0].selected,
            expected,
            "{:?}",
            report.entries()
        );
        let mut exclusions: Vec<_> = report
            .coverage()
            .iter()
            .filter(|r| r.is_gap())
            .map(|row| GapExclusion {
                row,
                rule_version: NonZeroU64::MIN,
                reason: "试验范围只取中间三条边",
            })
            .collect();
        if report.entries()[0].unbound_visit.is_some() {
            assert_eq!(report.motions(0).unwrap()[0].verdict, Verdict::Pass);
        } else {
            assert_eq!(exclusions.len(), 4);
            assert_eq!(
                report.coverage().last().unwrap().coverage,
                Coverage::Present {
                    trial: 0,
                    first_visit: 0
                }
            );
        }
        assert_eq!(
            report
                .assess_excluding(&net, request, strict, &exclusions[1..])
                .unwrap()
                .decision(),
            Decision::Block
        );
        let reduced = report
            .assess_excluding(&net, request, strict, &exclusions)
            .unwrap();
        assert_eq!(
            reduced.decision(),
            if expected == Verdict::Pass {
                Decision::Continue
            } else {
                Decision::Block
            }
        );
        assert_eq!(reduced.exclusions().len(), exclusions.len());
        assert_eq!(report.assess(&net, request, strict), Ok(Decision::Block));
        assert_eq!(
            analyze_once()
                .assess_excluding(&net, request, strict, &exclusions)
                .unwrap_err(),
            Error::InvalidExclusion
        );
        let first = exclusions[0];
        for invalid in [
            &[][..],
            &[first, first][..],
            &[exclusions[1], first][..],
            &[GapExclusion {
                row: &report.coverage()[0],
                ..first
            }][..],
        ] {
            assert_eq!(
                report
                    .assess_excluding(&net, request, strict, invalid)
                    .unwrap_err(),
                Error::InvalidExclusion
            );
        }
        exclusions[0].reason = "  ";
        assert_eq!(
            report
                .assess_excluding(&net, request, strict, &exclusions)
                .unwrap_err(),
            Error::InvalidExclusion
        );
    }
}

#[test]
fn the_same_three_edge_journey_uses_one_control_chain_from_entry_to_exit() {
    let net = support::road_with_cuts(
        0.,
        0.,
        SpatialBuildOption::Omit,
        &[10., 20., 40., 50.],
        false,
    );
    let edges = &chain(&net)[1..4];
    let visits = [
        visit(edges[0], 0, 10_000),
        visit(edges[1], 10_000, 30_000),
        visit(edges[2], 30_000, 40_000),
    ];
    let target = Target {
        model: 1,
        load: 1,
        source: std::num::NonZeroU64::MIN,
    };
    let low = [[0.; 2]; 3];
    let high = [[0.01; 2], [0.; 2], [0.; 2]];
    let links = [connection(&edges[..2]), connection(&edges[1..])];
    let required = [RequiredSequence {
        target,
        links: &links,
    }];
    for (rate, expected) in [(0.005, Verdict::Pass), (0.002, Verdict::Fail)] {
        let ascending = ActiveBody {
            entry: low,
            exit: high,
            rates: [rate, 0., 0.],
            ..support::active()
        };
        let descending = ActiveBody {
            entry: high,
            exit: low,
            ..ascending
        };
        let mut trials = [
            journey(&net, 1, 10_000, 50_000),
            journey(&net, 2, 10_000, 50_000),
        ];
        for (trial, mode) in trials.iter_mut().zip([&ascending, &descending]) {
            trial.strategy = Strategy::VariableBody(mode);
            trial.limits = Limits::MAX;
        }
        let journeys: [_; 2] = std::array::from_fn(|i| Journey {
            key: trials[i].key,
            visits: &visits,
        });
        let plan = FullNetwork {
            revision: net.network_revision(),
            trials: &trials,
            journeys: &journeys,
            fleet: &[target],
            required: &required,
        };
        let report = analyze(&net, Request::Full(&plan), &Cancellation::default()).unwrap();
        assert!(!report.coverage().last().unwrap().is_gap());
        for (i, row) in report.entries().iter().enumerate() {
            assert_eq!(row.selected, expected, "{row:?}");
            if expected == Verdict::Pass {
                let m = &report.motions(i).unwrap()[1];
                let knots = m.witness.knots();
                assert_eq!(knots[0].at_mm, 0);
                assert_eq!(knots.last().unwrap().at_mm, 40_000);
                assert_eq!(knots[0].state[0], if i == 0 { 0. } else { 0.01 });
                assert_eq!(
                    knots.last().unwrap().state[0],
                    if i == 0 { 0.01 } else { 0. }
                );
            } else {
                assert!(matches!(
                    row.control.exclusions[0],
                    Some(Exclusion::Rate { .. })
                ));
            }
        }
        let changed = ActiveBody {
            source: std::num::NonZeroU64::new(2).unwrap(),
            ..descending
        };
        let mut different = trials;
        different[1].strategy = Strategy::VariableBody(&changed);
        let different_plan = FullNetwork {
            trials: &different,
            ..plan
        };
        assert_eq!(
            analyze(
                &net,
                Request::Full(&different_plan),
                &Cancellation::default()
            )
            .unwrap_err(),
            Error::Binding(different[1].key)
        );
    }
}

#[test]
fn two_models_can_choose_different_strategies_but_cannot_share_a_verdict() {
    let net = support::road_with_cuts(
        0.,
        0.,
        SpatialBuildOption::Omit,
        &[10., 20., 40., 50.],
        false,
    );
    let edges = &chain(&net)[1..4];
    let visits = [
        visit(edges[0], 0, 10_000),
        visit(edges[1], 10_000, 30_000),
        visit(edges[2], 30_000, 40_000),
    ];
    let fixed = journey(&net, 1, 10_000, 50_000);
    let mut controlled = fixed;
    controlled.key.model = 2;
    let required_height = [[0.005; 2], [0.; 2], [0.; 2]];
    let active = ActiveBody {
        model: 2,
        entry: required_height,
        exit: required_height,
        domain: required_height,
        ..support::active()
    };
    controlled.strategy = Strategy::VariableBody(&active);
    controlled.limits = Limits::MAX;
    let fleet = [1, 2].map(|model| Target {
        model,
        load: 1,
        source: fixed.source,
    });
    for fails in [false, true] {
        let mut trials = [fixed, controlled];
        if fails {
            trials[0].wheels[0].zero_m = [0.7; 2];
        }
        let journeys: [_; 2] = std::array::from_fn(|i| Journey {
            key: trials[i].key,
            visits: &visits,
        });
        let plan = FullNetwork {
            revision: net.network_revision(),
            trials: &trials,
            journeys: &journeys,
            fleet: &fleet,
            required: &[],
        };
        let request = Request::Full(&plan);
        let report = analyze(&net, request, &Cancellation::default()).unwrap();
        for (trial, row) in report.entries().iter().enumerate() {
            let expected = if fails && trial == 0 {
                Verdict::Fail
            } else {
                Verdict::Pass
            };
            assert_eq!(row.selected, expected);
            assert_eq!(
                row.search,
                if trial == 0 {
                    Search::FixedReference
                } else {
                    Search::ControlledWitness
                }
            );
        }
        for row in report.coverage() {
            if let Coverage::Present { trial, .. } = row.coverage {
                assert_eq!(row.target, fleet[trial]);
            } else {
                assert!(matches!(
                    row.requirement,
                    Requirement::Edge(_) | Requirement::Connection(_)
                ));
            }
        }
        assert_eq!(
            report.assess(&net, request, Condition::BlockOnFailure),
            Ok(if fails {
                Decision::Block
            } else {
                Decision::Warn
            })
        );
    }
}
