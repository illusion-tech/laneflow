mod limits;

use super::*;
use laneflow_compiler::road_editing::*;
use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, GeometryAccuracyProfile, GeometryDirectionProfile,
};
use laneflow_static_contract::{RoadCorridorId, RoadCorridorOrdinal};
use laneflow_static_network::{
    SharedNetworkRevision,
    vehicle::{CorridorTrace, RearAxleTrace},
};
use std::sync::Arc;

/// 两条受试道路和一条可移入、移出的带双车道道路，完全走生产编译和受检建网。
fn city(x: f64, y: f64, rail: bool) -> Arc<SharedNetworkRevision> {
    parallel_roads(x, y, if rail { &[20.] } else { &[] }, 0., 60., false)
}

fn parallel_roads(
    x: f64,
    y: f64,
    rail_starts: &[f64],
    angle: f64,
    length: f64,
    incomplete: bool,
) -> Arc<SharedNetworkRevision> {
    let profile = CompileProfile::single_network_1m_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        NetworkVehicleDesign::PASSENGER,
        "city",
        "native",
        vec![],
        RoadEditingProvenance::direct("passability").unwrap(),
    )
    .unwrap();
    let mut module = RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        &profile,
    )
    .unwrap();
    use RoadEditingDeclaration as D;
    module
        .add_declaration(D::CanonicalFrame(
            CanonicalFrameInput::try_new("frame").unwrap(),
        ))
        .unwrap();
    for (road, lateral, height) in [("a", 0., 0.), ("b", 100., 0.), ("c", x, y)] {
        let (sin, cos) = libm::sincos(angle.to_radians());
        let p = |z: f64| {
            RoadEditingPoint3::try_new(lateral * cos + z * sin, height, z * cos - lateral * sin)
                .unwrap()
        };
        let missing = incomplete && road == "c";
        let support = (!missing).then_some(true);
        let curve = RoadEditingCurveProgram::try_new(
            p(-30.),
            vec![RoadEditingCurveSegment::line(p(length - 30.))],
        )
        .unwrap();
        module
            .add_alignment(
                RoadAlignmentInput::try_new(
                    road,
                    CanonicalFrameReference::local("frame").unwrap(),
                    curve,
                )
                .unwrap(),
            )
            .unwrap();
        let section = RoadSectionReference::owner_scoped(vec![road.into()], "section").unwrap();
        let lane = |key: &str| {
            AuthoringLaneReference::owner_scoped(vec![road.into(), "section".into()], key).unwrap()
        };
        let mut lanes = vec![lane("through")];
        let mut extents = vec![];
        if road == "c" {
            lanes.push(lane("beside"));
            module
                .add_declaration(D::LaneEdge(
                    LaneEdgeInput::try_new("second", 10., vec![], None).unwrap(),
                ))
                .unwrap();
            module
                .add_declaration(D::AuthoringLane(
                    AuthoringLaneInput::try_new(
                        "beside",
                        LaneEdgeReference::local("second").unwrap(),
                        RoadEditingLaneDirection::Forward,
                        LinearWidthProfile::try_new(8., 8.).unwrap(),
                        None,
                        section.clone(),
                    )
                    .unwrap()
                    .with_wheel_support(support),
                ))
                .unwrap();
            for (i, &start) in rail_starts.iter().enumerate() {
                extents.push(BoundaryExtentInput {
                    left: BoundaryMemberInput::AuthoringLane(lane("through")),
                    right: BoundaryMemberInput::AuthoringLane(lane("beside")),
                    kind: BoundaryExtentKind::Obstacle,
                    local_key: if i == 0 {
                        "rail".into()
                    } else {
                        format!("other{i}").into()
                    },
                    low: BoundaryStation::Fixed(start),
                    high: BoundaryStation::Fixed(start + 2.),
                    payload: Some(BoundaryPayloadInput::Guardrail {
                        anchor_role: 2,
                        lateral_offset_meters: 0.,
                        horizontal_length_meters: 2.,
                        radius_meters: 0.15,
                        bottom_height_meters: 0.30,
                        top_height_meters: 0.85,
                        parameter_error_meters: 0.0005,
                    }),
                    canvas_selection: None,
                });
            }
        }
        let corridor = RoadCorridorInput::try_new(
            road,
            RoadAlignmentReference::try_new(road).unwrap(),
            0.,
            RoadEditingStationEnd::AlignmentEnd,
            section.clone(),
            lane("through"),
            vec![RoadEditingCorridorElement::RoadSection(section.clone())],
        )
        .unwrap()
        .with_cross_section(
            if missing {
                CrossSectionCoverage::None
            } else {
                CrossSectionCoverage::Complete
            },
            vec![],
        );
        module.add_declaration(D::RoadCorridor(corridor)).unwrap();
        module
            .add_declaration(D::RoadSection(
                RoadSectionInput::try_new(
                    "section",
                    "motorLane",
                    lanes,
                    RoadCorridorReference::local(road).unwrap(),
                )
                .unwrap()
                .with_boundary_extents(extents),
            ))
            .unwrap();
        let mut chain = Vec::new();
        for k in 0..3 {
            let name = format!("{road}-{k}");
            let next = if k == 2 {
                vec![]
            } else {
                vec![LaneEdgeReference::local(format!("{road}-{}", k + 1)).unwrap()]
            };
            module
                .add_declaration(D::LaneEdge(
                    LaneEdgeInput::try_new(&name, 10., next, None).unwrap(),
                ))
                .unwrap();
            chain.push(LaneEdgeReference::local(&name).unwrap());
        }
        module
            .add_declaration(D::AuthoringLane(
                AuthoringLaneInput::try_new(
                    "through",
                    chain[0].clone(),
                    RoadEditingLaneDirection::Forward,
                    LinearWidthProfile::try_new(8., 8.).unwrap(),
                    None,
                    section,
                )
                .unwrap()
                .with_edge_chain(chain, vec![10., 50.])
                .unwrap()
                .with_wheel_support(support),
            ))
            .unwrap();
    }
    let source = RoadEditingSourceWriter::new(&profile)
        .write(module.finish().unwrap())
        .unwrap();
    let mut unit = CompilationUnitBuilder::new(profile);
    unit.add_road_editing_module(
        RoadEditingModuleInput::try_new("native", source.as_bytes(), None).unwrap(),
    )
    .unwrap();
    support::build(unit, SpatialBuildOption::Omit)
}

fn road_at(net: &SharedNetworkRevision, x: f32) -> RoadCorridorOrdinal {
    (0..3)
        .map(|i| RoadCorridorOrdinal::try_from_usize(i).unwrap())
        .find(|&c| {
            net.station_mapping()
                .surface_spans(c)
                .first()
                .is_some_and(|span| span.jets[0][0] == x)
        })
        .unwrap()
}
fn road_id(net: &SharedNetworkRevision, x: f32) -> RoadCorridorId {
    net.identity().stable_id(road_at(net, x)).unwrap()
}

struct Cases<'n> {
    net: &'n SharedNetworkRevision,
    trials: Vec<Trial<'n>>,
    fleet: Vec<Target>,
    visits: Vec<Vec<Visit>>,
}
impl<'n> Cases<'n> {
    fn from_trials(net: &'n SharedNetworkRevision, trials: Vec<Trial<'n>>) -> Self {
        let mut fleet: Vec<_> = trials
            .iter()
            .map(|t| Target {
                model: t.key.model,
                load: t.key.load,
                source: t.source,
            })
            .collect();
        fleet.sort();
        fleet.dedup();
        let visits = trials
            .iter()
            .map(|t| {
                let chain = net
                    .traffic()
                    .relations()
                    .authoring_edge_chain(t.track.traversable_lanes[0])
                    .unwrap();
                vec![Visit {
                    edge: chain[chain.len() / 2],
                    travel_mm: [0, t.track.trace.length_mm()],
                    incoming: None,
                }]
            })
            .collect();
        Self {
            net,
            trials,
            fleet,
            visits,
        }
    }

    fn new(net: &'n SharedNetworkRevision, roads: &[f32]) -> Self {
        let trials = roads
            .iter()
            .enumerate()
            .map(|(i, &x)| {
                let mut t = support::on_corridor(net, road_at(net, x));
                t.key.journey = (i + 1) as u64;
                t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
                    stations_mm: [10_000, 50_000],
                    from_m: [0.; 2],
                    to_m: [0.; 2],
                });
                t.surroundings.as_mut().unwrap().interior_m = [[-1000., 1000.]; 3];
                t
            })
            .collect();
        Self::from_trials(net, trials)
    }
    fn journeys(&self) -> Vec<Journey<'_>> {
        self.trials
            .iter()
            .zip(&self.visits)
            .map(|(t, v)| Journey {
                key: t.key,
                visits: v,
            })
            .collect()
    }
    fn plan<'a>(&'a self, journeys: &'a [Journey<'a>]) -> FullNetwork<'a> {
        FullNetwork {
            revision: self.net.network_revision(),
            fleet: &self.fleet,
            trials: &self.trials,
            journeys,
            required: &[],
        }
    }
}

fn compare(a: &Cases<'_>, b: &Cases<'_>) -> (Update, Vec<Execution>, Vec<Verdict>) {
    let stop = Cancellation::default();
    let ja = a.journeys();
    let jb = b.journeys();
    let pa = a.plan(&ja);
    let pb = b.plan(&jb);
    let old = analyze(a.net, Request::Full(&pa), &stop).unwrap();
    let req = Request::Full(&pb);
    let warm = analyze_affected(
        b.net,
        &pb,
        Some(Baseline {
            network: a.net,
            report: &old,
        }),
        &stop,
    )
    .unwrap();
    let cold = analyze(b.net, req, &stop).unwrap();
    assert_eq!(warm.coverage(), cold.coverage());
    assert_eq!(warm.entries(), cold.entries());
    for (i, item) in warm.execution().iter().enumerate() {
        assert_eq!(warm.motions(i), cold.motions(i));
        assert_eq!(item.foreign_obstacle, cold.execution()[i].foreign_obstacle);
        assert_eq!(item.envelope, cold.execution()[i].envelope);
        assert_eq!(
            item.executed_work,
            if matches!(item.action, Action::Reused { .. }) {
                0
            } else {
                cold.entries()[i].work
            }
        );
    }
    for c in [
        Condition::ReportOnly,
        Condition::BlockOnFailure,
        Condition::RequirePass,
    ] {
        assert_eq!(warm.assess(b.net, req, c), cold.assess(b.net, req, c));
    }
    (
        warm.update(),
        warm.execution().to_vec(),
        warm.entries().iter().map(|x| x.selected).collect(),
    )
}

fn guardrail_trial(
    net: &SharedNetworkRevision,
    id: RoadCorridorId,
    stations_mm: [u64; 2],
) -> Trial<'_> {
    let mut t = support::on_corridor(net, net.identity().ordinal(id).unwrap());
    t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
        stations_mm,
        from_m: [0.; 2],
        to_m: [0.; 2],
    });
    t.surroundings.as_mut().unwrap().interior_m = [[-1000., 1000.]; 3];
    t
}

#[test]
fn short_travel_is_separate_from_a_foreign_guardrail_in_all_three_orientations() {
    let reference = city(30., 0., true);
    let id = road_id(&reference, 0.);
    for (length, distance) in [(60., 30.), (200., 30.), (200., 60.), (60., 4.)] {
        for angle in [0., 15., 45.] {
            let net = parallel_roads(distance, 0., &[20.], angle, length, false);
            let inputs = [guardrail_trial(&net, id, [15_000, 25_000])];
            let report = analyze(&net, Request::Trials(&inputs), &Cancellation::default()).unwrap();
            let near = distance == 4.;
            assert_eq!(
                report.execution()[0].foreign_obstacle.is_some(),
                near,
                "{length} {distance} {angle}"
            );
            assert_eq!(
                report.entries()[0].selected,
                if near {
                    Verdict::Unproven
                } else {
                    Verdict::Pass
                },
                "{length} {distance} {angle}"
            );
        }
    }
}

#[test]
fn long_travel_is_separate_from_a_foreign_guardrail_at_each_orientation() {
    let id = road_id(&city(30., 0., true), 0.);
    for angle in [0., 15., 45.] {
        let net = parallel_roads(30., 0., &[20.], angle, 200., false);
        for metres in [
            10, 15, 20, 25, 30, 40, 60, 70, 80, 90, 100, 110, 120, 140, 160, 170,
        ] {
            let inputs = [guardrail_trial(&net, id, [15_000, 15_000 + metres * 1_000])];
            let r = analyze(&net, Request::Trials(&inputs), &Cancellation::default()).unwrap();
            assert_eq!(
                r.execution()[0].foreign_obstacle,
                None,
                "{angle}° {metres} m"
            );
            assert_eq!(
                r.entries()[0].selected,
                Verdict::Pass,
                "{angle}° {metres} m"
            );
        }
    }
}

#[test]
fn guardrail_in_the_last_partial_window_is_not_lost_in_either_direction() {
    let net0 = city(4., 0., true);
    let id = road_id(&net0, 0.);
    let obstacle = road_id(&net0, 4.);
    let stop = Cancellation::default();
    // 走完 32 个整窗时可以证明分离。再走 4.5 米后，最后一个闭段无法排除。
    for (rail, start, cut, end) in [
        (192., 15_000, 175_000, 179_500),
        (4., 185_000, 25_000, 20_500),
    ] {
        let net = parallel_roads(4., 0., &[rail], 45., 200., false);
        for (last, expected) in [(cut, None), (end, Some(obstacle))] {
            let t = guardrail_trial(&net, id, [start, last]);
            let direction = if start < last { 1. } else { -1. };
            let (sin, cos) = libm::sincos(45_f64.to_radians());
            let z = start as f64 / 1_000. - 30.;
            let mut line = t;
            line.track.trace =
                RearAxleTrace::Line(laneflow_static_network::vehicle::RearAxleLine {
                    start_xz_m: [z * sin, z * cos],
                    heading_xz: [direction * sin, direction * cos],
                    length_mm: start.abs_diff(last),
                });
            for trial in [t, line] {
                let inputs = [trial];
                let r = analyze(&net, Request::Trials(&inputs), &stop).unwrap();
                assert_eq!(
                    r.execution()[0].foreign_obstacle,
                    expected,
                    "{start} {last}"
                );
                assert_eq!(
                    r.entries()[0].selected,
                    if expected.is_some() {
                        Verdict::Unproven
                    } else {
                        Verdict::Pass
                    },
                    "{start} {last}"
                );
            }
        }
    }
}

#[test]
fn guardrail_between_clear_endpoints_is_kept_at_rest_and_on_a_cut() {
    let net = parallel_roads(4., 0., &[100.], 0., 200., false);
    let id = road_id(&net, 0.);
    let obstacle = road_id(&net, 4.);
    // 锚点在站位 102 米，恰为从 12 米出发的第 18 个切口。
    for (station, length, expected) in [
        (12, 0, None),
        (182, 0, None),
        (102, 0, Some(obstacle)),
        (97, 5_000, Some(obstacle)),
        (12, 170_000, Some(obstacle)),
    ] {
        let mut t = support::on_corridor(&net, net.identity().ordinal(id).unwrap());
        t.track.trace = RearAxleTrace::Line(laneflow_static_network::vehicle::RearAxleLine {
            start_xz_m: [0., f64::from(station) - 30.],
            heading_xz: [0., 1.],
            length_mm: length,
        });
        t.surroundings.as_mut().unwrap().interior_m = [[-1000., 1000.]; 3];
        let inputs = [t];
        let r = analyze(&net, Request::Trials(&inputs), &Cancellation::default()).unwrap();
        assert_eq!(
            r.execution()[0].foreign_obstacle,
            expected,
            "{station} {length}"
        );
        assert_eq!(
            r.entries()[0].selected,
            if expected.is_some() {
                Verdict::Unproven
            } else {
                Verdict::Pass
            }
        );
    }
}

#[test]
fn guardrail_windows_share_the_trial_budget_and_reuse_the_whole_result() {
    let id = road_id(&city(30., 0., true), 0.);
    let far = parallel_roads(30., 0., &[20.], 45., 200., false);
    let near = parallel_roads(4., 0., &[20.], 45., 200., false);
    let travel = [15_000, 185_000];
    let trial = guardrail_trial(&far, id, travel);
    let stop = Cancellation::default();
    let inputs = [trial];
    let r = analyze(&far, Request::Trials(&inputs), &stop).unwrap();
    let total = r.entries()[0].work;
    let separation = total - r.motions(0).unwrap()[0].work;
    // 逐段核对 34 个窗，每窗至少一次行程求界和一次分离判断。
    assert!(separation > 1 && separation < 34 * 2, "{separation}");
    println!("guardrail 170 m: separation={separation} total={total}");
    for work in [0, separation - 1, separation, total - 1, total] {
        let mut limited = trial;
        limited.limits.work = work;
        let inputs = [limited];
        let r = analyze(&far, Request::Trials(&inputs), &stop).unwrap();
        assert_eq!(
            r.execution()[0].foreign_obstacle.is_some(),
            work < separation,
            "{work}"
        );
        assert_eq!(r.entries()[0].work, work);
        assert_eq!(
            r.entries()[0].selected,
            if work == total {
                Verdict::Pass
            } else {
                Verdict::Unproven
            }
        );
    }
    let mut a = Cases::from_trials(&far, vec![trial]);
    let mut b = Cases::from_trials(&near, vec![guardrail_trial(&near, id, travel)]);
    // 行程从站位 15 米出发，在 50 米处跨入末条边。
    for plan in [&mut a, &mut b] {
        let chain = plan
            .net
            .traffic()
            .relations()
            .authoring_edge_chain(plan.trials[0].track.traversable_lanes[0])
            .unwrap();
        plan.visits[0][0].travel_mm = [0, 35_000];
        plan.visits[0].push(Visit {
            edge: chain[2],
            travel_mm: [35_000, 170_000],
            incoming: Some(Via::Direct),
        });
    }
    for (before, after, reuse, expected) in [
        (&a, &a, true, Verdict::Pass),
        (&b, &b, true, Verdict::Unproven),
        (&a, &b, false, Verdict::Unproven),
        (&b, &a, false, Verdict::Pass),
    ] {
        let (_, items, verdicts) = compare(before, after);
        assert_eq!(verdicts, [expected]);
        assert_eq!(matches!(items[0].action, Action::Reused { .. }), reuse);
    }
}

#[test]
fn dense_guardrails_on_an_adjacent_road_can_be_excluded_in_groups() {
    let id = road_id(&city(30., 0., true), 0.);
    let starts: Vec<_> = (0..120).map(|i| 10. + 4. * f64::from(i)).collect();
    for (distance, expected) in [(30., Verdict::Pass), (4., Verdict::Unproven)] {
        let net = parallel_roads(distance, 0., &starts, 45., 500., false);
        let inputs = [guardrail_trial(&net, id, [15_000, 485_000])];
        let r = analyze(&net, Request::Trials(&inputs), &Cancellation::default()).unwrap();
        let row = r.entries()[0];
        let separation = row.work - r.motions(0).unwrap()[0].work;
        println!(
            "dense {distance} m separation={separation} total={}",
            row.work
        );
        // 即使按每对只计一次比较，逐条逐段检查也需要 120 × 94 项。
        assert!(separation < 120 * 94, "{separation}");
        assert_eq!(row.selected, expected);
        assert_eq!(r.execution()[0].foreign_obstacle.is_some(), distance == 4.);
    }
}

#[test]
fn adding_a_second_guardrail_cannot_hide_a_nearby_segment() {
    let far = parallel_roads(4., 0., &[120.], 0., 200., false);
    let both = parallel_roads(4., 0., &[20., 120.], 0., 200., false);
    let old = Cases::new(&far, &[0.]);
    let new = Cases::new(&both, &[0.]);
    for (a, b, expected) in [(&old, &new, Verdict::Unproven), (&new, &old, Verdict::Pass)] {
        let (_, execution, verdicts) = compare(a, b);
        assert_eq!(verdicts, [expected]);
        assert_eq!(
            execution[0].foreign_obstacle.is_some(),
            expected == Verdict::Unproven
        );
        assert!(!matches!(execution[0].action, Action::Reused { .. }));
    }
    // 反向直线不用走廊轨迹，源坐标仍须包含整段。
    for (net, expected) in [(&far, Verdict::Pass), (&both, Verdict::Unproven)] {
        let mut t = support::on_corridor(net, road_at(net, 0.));
        t.track.trace = RearAxleTrace::Line(laneflow_static_network::vehicle::RearAxleLine {
            start_xz_m: [0., -4.],
            heading_xz: [0., -1.],
            length_mm: 10_000,
        });
        let inputs = [t];
        let r = analyze(net, Request::Trials(&inputs), &Cancellation::default()).unwrap();
        assert_eq!(
            r.execution()[0].foreign_obstacle.is_some(),
            expected == Verdict::Unproven
        );
        assert_eq!(r.entries()[0].selected, expected);
    }
}

#[test]
fn far_edits_reuse_exact_rows_and_cross_layer_rails_invalidate_both_sides() {
    let far = city(200., 2., true);
    let moved = city(220., 3., true);
    let near = city(4., 1., true);
    let a = Cases::new(&far, &[0., 100.]);
    let b = Cases::new(&moved, &[0., 100.]);
    let c = Cases::new(&near, &[0., 100.]);
    assert_ne!(far.network_revision(), near.network_revision());
    let (update, items, rows) = compare(&a, &b);
    assert!(
        matches!(update, Update::Affected { removed: 0, .. }),
        "{update:?}"
    );
    assert_eq!(rows, [Verdict::Pass; 2]);
    assert!(
        items
            .iter()
            .all(|i| matches!(i.action, Action::Reused { .. })),
        "{items:?}"
    );
    let (_, items, rows) = compare(&a, &c);
    assert_eq!(items[0].action, Action::NewIntersection(road_id(&near, 4.)));
    assert_eq!(items[0].foreign_obstacle, Some(road_id(&near, 4.)));
    assert_eq!(rows, [Verdict::Unproven, Verdict::Pass]);
    assert_eq!(items[1].action, Action::Reused { previous: 1 });
    let (_, items, rows) = compare(&c, &a);
    assert_eq!(items[0].action, Action::OldIntersection(road_id(&near, 4.)));
    assert_eq!(items[1].action, Action::Reused { previous: 1 });
    assert_eq!(rows, [Verdict::Pass; 2]);
}
#[test]
fn selection_uses_stable_roads_targets_full_travel_and_fresh_coverage() {
    let net = city(200., 2., false);
    let mut c = Cases::new(&net, &[100., 0., 0.]);
    let mut second = c.fleet[0];
    second.load = 2;
    c.fleet.push(second);
    c.trials[2].key.load = 2;
    let journeys = c.journeys();
    let p = c.plan(&journeys);
    let roads = [road_id(&net, 0.)];
    let sel = Selection {
        plan: &p,
        roads: &roads,
        targets: &p.fleet[..1],
    };
    let stop = Cancellation::default();
    let req = Request::Selected(&sel);
    let r = analyze(&net, req, &stop).unwrap();
    let full = analyze(&net, Request::Full(&p), &stop).unwrap();
    assert_eq!(r.execution().len(), 1);
    assert_eq!(r.execution()[0].input_index, 1);
    assert_eq!(r.entries()[0].key, c.trials[1].key);
    assert_eq!(r.motions(0), full.motions(1));
    assert_eq!(r.coverage().len(), 6);
    assert!(r.coverage().iter().all(|row| row.target == p.fleet[0]));
    assert_eq!(r.coverage().iter().filter(|x| !x.is_gap()).count(), 2);
    assert!(
        r.coverage()
            .iter()
            .any(|x| matches!(x.requirement, Requirement::Edge(_))
                && matches!(x.coverage, Coverage::Present { trial: 0, .. }))
    );
    assert_eq!(
        r.assess(&net, Request::Full(&p), Condition::RequirePass),
        Err(Error::Stale)
    );
    assert_eq!(
        r.assess(&net, req, Condition::RequirePass),
        Ok(Decision::Block)
    );
    let exclusions: Vec<_> = r
        .coverage()
        .iter()
        .filter(|row| row.is_gap())
        .map(|row| GapExclusion {
            row,
            rule_version: std::num::NonZeroU64::MIN,
            reason: "仅验中段",
        })
        .collect();
    assert_eq!(
        r.assess_excluding(&net, req, Condition::RequirePass, &exclusions)
            .unwrap()
            .decision(),
        Decision::Continue
    );
    let none = [road_id(&net, 200.)];
    let dup = [roads[0], roads[0]];
    let duplicated = [second, second];
    for bad in [
        Selection { roads: &[], ..sel },
        Selection { roads: &dup, ..sel },
        Selection {
            roads: &none,
            ..sel
        },
        Selection {
            targets: &[],
            ..sel
        },
        Selection {
            targets: &duplicated,
            ..sel
        },
        Selection {
            targets: &[Target {
                model: 42,
                ..second
            }],
            ..sel
        },
    ] {
        assert_eq!(
            analyze(&net, Request::Selected(&bad), &stop).unwrap_err(),
            Error::InvalidSelection
        );
    }
}

#[test]
fn selecting_a_neighbor_keeps_a_possible_overlap_and_excludes_a_proven_separation() {
    let net = city(4., 1., true);
    let c = Cases::new(&net, &[100., 0.]);
    let j = c.journeys();
    let p = c.plan(&j);
    let sel = Selection {
        plan: &p,
        roads: &[road_id(&net, 4.)],
        targets: p.fleet,
    };
    let r = analyze(&net, Request::Selected(&sel), &Cancellation::default()).unwrap();
    assert_eq!(r.entries().len(), 1);
    assert_eq!(r.entries()[0].key, c.trials[1].key);
    assert_eq!(r.entries()[0].selected, Verdict::Unproven);
    assert_eq!(r.execution()[0].foreign_obstacle, Some(sel.roads[0]));
    assert_eq!(
        r.motions(0).unwrap()[0].geometry.tracks.covered_prefix_mm,
        40_000
    );
}
#[test]
fn an_extra_anchor_on_a_remote_road_changes_lookup_work_even_when_geometry_is_disjoint() {
    let bare = city(200., 2., false);
    let rail = city(200., 2., true);
    let a = Cases::new(&bare, &[0., 100.]);
    let b = Cases::new(&rail, &[0., 100.]);
    let (_, items, rows) = compare(&a, &b);
    let j = a.journeys();
    let p = a.plan(&j);
    let previous = analyze(&bare, Request::Full(&p), &Cancellation::default()).unwrap();
    for (old, item) in previous.entries().iter().zip(items) {
        assert_eq!(item.action, Action::IndexChanged);
        assert_ne!(item.executed_work, old.work);
    }
    assert_eq!(rows, [Verdict::Pass; 2]);
    let near = city(4., 1., true);
    let (_, items, rows) = compare(&a, &Cases::new(&near, &[0., 100.]));
    assert_eq!(items[0].action, Action::NewIntersection(road_id(&near, 4.)));
    assert_eq!(items[1].action, Action::IndexChanged);
    assert_eq!(rows, [Verdict::Unproven, Verdict::Pass]);
}
#[test]
fn baseline_is_the_actual_old_network_and_a_partial_scope_always_falls_back() {
    let net = city(200., 2., false);
    let other = city(200., 2., false);
    assert_eq!(net.network_revision(), other.network_revision());
    let c = Cases::new(&net, &[0., 100.]);
    let j = c.journeys();
    let p = c.plan(&j);
    let stop = Cancellation::default();
    let req = Request::Full(&p);
    let full = analyze(&net, req, &stop).unwrap();
    let filter = Selection {
        plan: &p,
        roads: &[road_id(&net, 0.)],
        targets: p.fleet,
    };
    let selected = analyze(&net, Request::Selected(&filter), &stop).unwrap();
    for (previous, cause) in [
        (None, Fallback::NoBaseline),
        (
            Some(Baseline {
                network: &net,
                report: &selected,
            }),
            Fallback::IncompleteBaseline,
        ),
    ] {
        let r = analyze_affected(&net, &p, previous, &stop).unwrap();
        assert_eq!(r.update(), Update::Full(cause));
        assert_eq!(r.entries(), full.entries());
        assert_eq!(r.coverage(), full.coverage());
        assert!(
            r.execution()
                .iter()
                .all(|e| e.action == Action::Cold && e.executed_work > 0)
        );
    }
    assert_eq!(
        analyze_affected(
            &net,
            &p,
            Some(Baseline {
                network: &other,
                report: &full
            }),
            &stop
        )
        .unwrap_err(),
        Error::WrongBaseline
    );
    let baseline = Some(Baseline {
        network: &net,
        report: &full,
    });
    stop.cancel();
    assert_eq!(
        analyze_affected(&net, &p, baseline, &stop).unwrap_err(),
        Error::Cancelled
    );
    assert_eq!(
        full.assess(&net, req, Condition::BlockOnFailure),
        Ok(Decision::Warn)
    );
}

#[test]
fn reused_failures_and_uncertainties_still_govern_the_entire_new_manifest() {
    let before = city(200., 2., true);
    let after = city(260., 2., true);
    let stop = Cancellation::default();
    fn make(net: &SharedNetworkRevision) -> Cases<'_> {
        let mut t = Cases::new(net, &[0., 100., 100.]).trials;
        t[0].wheels[1].zero_m = [0.8; 2];
        t[1].key.load = 2;
        t[1].surroundings = None;
        t[2].key.load = 3;
        t[2].limits.rows = 16;
        Cases::from_trials(net, t)
    }
    let a = make(&before);
    let b = make(&after);
    let (_, items, rows) = compare(&a, &b);
    assert_eq!(rows, [Verdict::Fail, Verdict::Unproven, Verdict::Unproven]);
    assert_eq!(items[0].action, Action::Reused { previous: 0 });
    assert_eq!(items[1].action, Action::Reused { previous: 1 });
    assert_eq!(items[2].action, Action::IncompleteEvidence);
    let ja = a.journeys();
    let jb = b.journeys();
    let pa = a.plan(&ja);
    let pb = b.plan(&jb);
    let old = analyze(&before, Request::Full(&pa), &stop).unwrap();
    let r = analyze_affected(
        &after,
        &pb,
        Some(Baseline {
            network: &before,
            report: &old,
        }),
        &stop,
    )
    .unwrap();
    assert_eq!(
        r.assess(&after, Request::Full(&pb), Condition::BlockOnFailure),
        Ok(Decision::Block)
    );
    assert_eq!(
        r.assess(&before, Request::Full(&pa), Condition::ReportOnly),
        Err(Error::Stale)
    );
    assert_eq!(r.entries()[2].report_limit, Some(ReportLimit::Rows));
}

#[test]
fn edits_compare_bits_control_domains_work_limits_targets_and_visit_positions() {
    let net = city(200., 2., false);
    let one = Cases::new(&net, &[0.]);
    let base = one.trials[0];
    let active = support::active();
    let mut t = base;
    if let RearAxleTrace::Corridor(ref mut c) = t.track.trace {
        c.from_m[0] = -0.;
    }
    for changed in [
        t,
        Trial {
            strategy: Strategy::VariableBody(&active),
            ..base
        },
        Trial {
            limits: Limits {
                work: base.limits.work - 1,
                ..base.limits
            },
            ..base
        },
        Trial {
            limits: Limits {
                work: 0,
                ..base.limits
            },
            ..base
        },
        Trial {
            source: std::num::NonZeroU64::new(17).unwrap(),
            ..base
        },
        Trial {
            surroundings: None,
            ..base
        },
    ] {
        let two = Cases::from_trials(&net, vec![changed]);
        assert_eq!(compare(&one, &two).1[0].action, Action::InputChanged);
        assert_eq!(compare(&two, &one).1[0].action, Action::InputChanged);
    }
    let new_active = ActiveBody {
        rates: [0.02, 0., 0.],
        ..active
    };
    let first = Cases::from_trials(
        &net,
        vec![Trial {
            strategy: Strategy::VariableBody(&active),
            ..base
        }],
    );
    let second = Cases::from_trials(
        &net,
        vec![Trial {
            strategy: Strategy::VariableBody(&new_active),
            ..base
        }],
    );
    assert_eq!(compare(&first, &second).1[0].action, Action::InputChanged);
    let mut visits = Cases::new(&net, &[0.]);
    visits.visits[0][0].travel_mm[0] = 1;
    assert_eq!(compare(&one, &visits).1[0].action, Action::InputChanged);
    let mut new = Cases::new(&net, &[0., 100.]).trials;
    new[1].key.load = 3;
    let new = Cases::from_trials(&net, new);
    let (_, items, _) = compare(&one, &new);
    assert_eq!(items[0].action, Action::Reused { previous: 0 });
    assert_eq!(items[1].action, Action::Added);
    let (update, items, _) = compare(&new, &one);
    assert!(matches!(update, Update::Affected { removed: 1, .. }));
    assert_eq!(items.len(), 1);
    let only = Cases::from_trials(&net, vec![new.trials[1]]);
    assert_eq!(
        compare(&new, &only).1[0].action,
        Action::Reused { previous: 1 }
    );
}

#[test]
fn repeated_random_edits_match_cold_analysis_and_keep_unrelated_rows() {
    let start = city(200., 1., true);
    let a = Cases::new(&start, &[0., 100.]);
    let mut seed = 1937_u32;
    let mut reused = 0;
    let mut computed = 0;
    for _ in 0..24 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let x = f64::from((seed >> 8) % 225) + 0.5;
        let y = if seed & 3 == 0 { 80. } else { 1. };
        let next = city(x, y, true);
        let (_, rows, _) = compare(&a, &Cases::new(&next, &[0., 100.]));
        for item in rows {
            match item.action {
                Action::Reused { .. } => reused += 1,
                Action::NewIntersection(_) => computed += 1,
                other => panic!("unexpected {other:?} at {x}, {y}"),
            }
        }
    }
    assert!(reused > 0 && computed > 0);
}
#[test]
fn a_new_report_owns_its_evidence_and_looks_up_named_boundaries_on_the_new_network() {
    use laneflow_static_network::vehicle::SweepOutcome;
    let new = city(200., 2., true);
    let b = Cases::new(&new, &[200.]);
    let j = b.journeys();
    let p = b.plan(&j);
    let stop = Cancellation::default();
    let warm = {
        let old = city(200., 2., true);
        let a = Cases::new(&old, &[200.]);
        let old_j = a.journeys();
        let old_plan = a.plan(&old_j);
        let prev = analyze(&old, Request::Full(&old_plan), &stop).unwrap();
        analyze_affected(
            &new,
            &p,
            Some(Baseline {
                network: &old,
                report: &prev,
            }),
            &stop,
        )
        .unwrap()
    };
    assert_eq!(warm.execution()[0].action, Action::Reused { previous: 0 });
    let expected = new
        .station_mapping()
        .boundary_extents()
        .iter()
        .find(|e| e.local_key() == "rail")
        .unwrap();
    let result = warm.motions(0).unwrap()[0].geometry.sweep.outcome;
    let SweepOutcome::Clear(Some(gap)) = result else {
        panic!("{result:?}");
    };
    assert!(std::ptr::eq(
        gap.boundary.key.unwrap(),
        expected.local_key()
    ));
    let r = analyze(&new, Request::Full(&p), &stop).unwrap();
    assert_eq!(warm.motions(0), r.motions(0));
}

#[test]
fn every_window_and_static_gap_is_rebound_after_a_second_build() {
    fn bend() -> Arc<SharedNetworkRevision> {
        let point = RoadEditingPoint3::try_new(0., 0., 0.).unwrap();
        let curve = RoadEditingCurveProgram::try_new_with_tangent(
            point,
            vec![RoadEditingCurveSegment::circular_arc(99., 100., 0.).unwrap()],
            Some([0., 1.]),
        )
        .unwrap();
        support::curve_road(curve, SpatialBuildOption::Omit, &[], false, false)
    }
    fn along(net: &SharedNetworkRevision) -> Cases<'_> {
        let mut t = trial(net);
        t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
            stations_mm: [10_000, 89_000],
            from_m: [0.; 2],
            to_m: [0.; 2],
        });
        t.body.half_width_m = 0.95;
        t.surroundings.as_mut().unwrap().interior_m = [[-300., 300.]; 3];
        Cases::from_trials(net, vec![t])
    }
    let a = bend();
    let b = bend();
    let (before, after) = (along(&a), along(&b));
    let (_, items, rows) = compare(&before, &after);
    assert_eq!(rows, [Verdict::Pass]);
    assert_eq!(items[0].action, Action::Reused { previous: 0 });
    let j = after.journeys();
    let plan = after.plan(&j);
    let r = analyze(&b, Request::Full(&plan), &Cancellation::default()).unwrap();
    assert_eq!(
        r.motions(0).unwrap()[0]
            .windows
            .as_ref()
            .unwrap()
            .steps
            .len(),
        31
    );
    // 轨迹和修订保持不变。缩短轴距并延长后悬，旧的投影窗口不能继续使用。
    let mut short = after.trials[0];
    short.track.axles.wheelbase_m = 2.6;
    short.body.front_from_rear_m = 3.4;
    short.body.rear_overhang_m = 3.;
    let updated = Cases::from_trials(&b, vec![short]);
    let (_, items, rows) = compare(&before, &updated);
    assert_eq!(rows, [Verdict::Pass]);
    assert_eq!(items[0].action, Action::InputChanged);
    assert!(items[0].executed_work > 0);
}

#[test]
fn shared_joins_propagate_through_both_plans_and_coverage_is_regenerated_without_rechecks() {
    let n = support::road_with_cuts(
        0.,
        0.,
        SpatialBuildOption::Omit,
        &[10., 20., 30., 40., 50.],
        false,
    );
    let edges = n
        .traffic()
        .relations()
        .authoring_edge_chain(trial(&n).track.traversable_lanes[0])
        .unwrap();
    let make = |first: usize| {
        let mut cases = Cases::from_trials(
            &n,
            (first..=3)
                .map(|i| {
                    let mut t = trial(&n);
                    t.key.journey = i as u64;
                    t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
                        stations_mm: [i as u64 * 10_000, (i as u64 + 2) * 10_000],
                        from_m: [0.; 2],
                        to_m: [0.; 2],
                    });
                    t
                })
                .collect(),
        );
        for (j, list) in cases.visits.iter_mut().enumerate() {
            let i = first + j;
            *list = vec![
                Visit {
                    edge: edges[i],
                    travel_mm: [0, 10_000],
                    incoming: None,
                },
                Visit {
                    edge: edges[i + 1],
                    travel_mm: [10_000, 20_000],
                    incoming: Some(Via::Direct),
                },
            ];
        }
        cases
    };
    let a = make(1);
    let b = make(2);
    let (u, items, _) = compare(&a, &b);
    assert!(matches!(u, Update::Affected { removed: 1, .. }));
    assert!(items.iter().all(|i| i.action == Action::SharedDependency));
    let (_, items, _) = compare(&b, &a);
    assert_eq!(items[0].action, Action::Added);
    assert!(
        items[1..]
            .iter()
            .all(|i| i.action == Action::SharedDependency)
    );
    let ja = a.journeys();
    let pa = a.plan(&ja);
    let stop = Cancellation::default();
    let old = analyze(&n, Request::Full(&pa), &stop).unwrap();
    let links = [
        Link {
            from: edges[1],
            to: edges[2],
            via: Via::Direct,
        },
        Link {
            from: edges[2],
            to: edges[3],
            via: Via::Direct,
        },
    ];
    let required = [RequiredSequence {
        target: pa.fleet[0],
        links: &links,
    }];
    let next = FullNetwork {
        required: &required,
        ..pa
    };
    let warm = analyze_affected(
        &n,
        &next,
        Some(Baseline {
            network: &n,
            report: &old,
        }),
        &stop,
    )
    .unwrap();
    assert!(warm.execution().iter().all(|e| e.executed_work == 0));
    assert!(matches!(
        warm.coverage().last(),
        Some(CoverageRow {
            requirement: Requirement::Sequence(0),
            coverage: Coverage::Missing,
            ..
        })
    ));
    assert_eq!(warm.coverage().len(), old.coverage().len() + 1);
}
#[test]
fn unrelated_trials_do_not_reserve_selected_work_or_let_invalid_input_slip_through() {
    let net = city(200., 2., false);
    let mut roads = vec![100.; 1025];
    roads[917] = 0.;
    let mut c = Cases::new(&net, &roads);
    let stop = Cancellation::default();
    {
        let journeys = c.journeys();
        let plan = c.plan(&journeys);
        assert_eq!(
            analyze(&net, Request::Full(&plan), &stop).unwrap_err(),
            Error::Budget(Resource::Work)
        );
        let filter = Selection {
            plan: &plan,
            roads: &[road_id(&net, 0.)],
            targets: plan.fleet,
        };
        let r = analyze(&net, Request::Selected(&filter), &stop).unwrap();
        assert_eq!(r.entries().len(), 1);
        assert_eq!(r.execution()[0].input_index, 917);
        assert_eq!(r.entries()[0].selected, Verdict::Pass);
    }
    c.trials[0].track.axles.wheelbase_m = 0.;
    let journeys = c.journeys();
    let plan = c.plan(&journeys);
    let filter = Selection {
        plan: &plan,
        roads: &[road_id(&net, 0.)],
        targets: plan.fleet,
    };
    assert_eq!(
        analyze(&net, Request::Selected(&filter), &stop).unwrap_err(),
        Error::InvalidInput(c.trials[0].key)
    );
}

#[test]
fn incomplete_cross_section_identifies_the_missing_road_on_either_side() {
    let full = city(500., 0., false);
    let partial = parallel_roads(500., 0., &[], 0., 60., true);
    let a = Cases::new(&full, &[0.]);
    let b = Cases::new(&partial, &[0.]);
    for (old, new, side) in [
        (&a, &b, BoundsSide::Current),
        (&b, &a, BoundsSide::Previous),
        (&b, &b, BoundsSide::Previous),
    ] {
        let (update, items, rows) = compare(old, new);
        assert_eq!(
            update,
            Update::Full(Fallback::MissingBounds {
                side,
                road: road_id(&full, 500.),
                input_index: None,
            })
        );
        assert_eq!(items[0].action, Action::Cold);
        assert_eq!(rows, [Verdict::Pass]);
    }
}

#[test]
fn unbounded_motion_requires_a_full_recheck_even_when_its_own_budget_is_zero() {
    let net = city(200., 2., false);
    let mut input = Cases::new(&net, &[0., 100.]).trials;
    input[1].key.load = 2;
    input[1].limits.work = 0;
    input[1].body.front_from_rear_m = f64::MAX;
    let cases = Cases::from_trials(&net, input);
    let (u, items, rows) = compare(&cases, &cases);
    assert_eq!(
        u,
        Update::Full(Fallback::MissingBounds {
            side: BoundsSide::Previous,
            road: road_id(&net, 100.),
            input_index: Some(1)
        })
    );
    assert_eq!(items[0].action, Action::Cold);
    assert!(items[0].executed_work > 0);
    assert_eq!(rows, [Verdict::Pass, Verdict::Unproven]);
}

#[test]
fn shared_protection_and_untested_allowed_adjustments_are_in_the_spatial_dependency() {
    let before = city(200., 1., true);
    let after = city(37., 1., true);
    let simple = Cases::new(&before, &[0.]);
    let next = Cases::new(&after, &[0.]);
    assert!(matches!(
        compare(&simple, &next).1[0].action,
        Action::Reused { .. }
    ));
    let mut control = support::active();
    control.protected.as_mut().unwrap().half_width_m = 40.;
    fn make<'n>(mut trials: Vec<Trial<'n>>, active: &'n ActiveBody<'n>) -> Vec<Trial<'n>> {
        for t in &mut trials {
            t.strategy = Strategy::VariableBody(active);
        }
        trials
    }
    let a = Cases::from_trials(&before, make(simple.trials, &control));
    let b = Cases::from_trials(&after, make(next.trials, &control));
    let (_, items, _) = compare(&a, &b);
    assert_eq!(
        items[0].action,
        Action::NewIntersection(road_id(&after, 37.))
    );
    assert_eq!(items[0].foreign_obstacle, Some(road_id(&after, 37.)));
    let initial = Cases::from_trials(
        &before,
        make(Cases::new(&before, &[0., 100.]).trials, &control),
    );
    let mut updated = Cases::from_trials(&before, initial.trials.clone());
    updated.trials[0].surroundings = None;
    let (_, items, _) = compare(&initial, &updated);
    assert_eq!(items[0].action, Action::InputChanged);
    assert_eq!(items[1].action, Action::SharedDependency);
}

#[test]
fn a_changed_vertical_profile_invalidates_the_whole_projection_domain() {
    fn cases(net: &SharedNetworkRevision) -> Cases<'_> {
        let mut t = trial(net);
        t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
            stations_mm: [10_000, 50_000],
            from_m: [0.; 2],
            to_m: [0.; 2],
        });
        Cases::from_trials(net, vec![t])
    }
    let uphill = support::road_with_cuts(0., 0.02, SpatialBuildOption::Omit, &[10., 50.], false);
    let downhill = support::road_with_cuts(0., -0.02, SpatialBuildOption::Omit, &[10., 50.], false);
    let (_, items, _) = compare(&cases(&uphill), &cases(&downhill));
    assert_eq!(items[0].action, Action::RoadChanged);
}

#[test]
fn a_reused_unknown_still_blocks_strict_submission_after_every_coverage_gap_is_excluded() {
    let net = city(200., 2., true);
    let mut c = Cases::new(&net, &[0.]);
    c.trials[0].surroundings = None;
    let journeys = c.journeys();
    let p = c.plan(&journeys);
    let stop = Cancellation::default();
    let req = Request::Full(&p);
    let old = analyze(&net, req, &stop).unwrap();
    let current = analyze_affected(
        &net,
        &p,
        Some(Baseline {
            network: &net,
            report: &old,
        }),
        &stop,
    )
    .unwrap();
    assert_eq!(
        current.execution()[0].action,
        Action::Reused { previous: 0 }
    );
    assert_eq!(current.entries()[0].selected, Verdict::Unproven);
    assert_eq!(current.execution()[0].executed_work, 0);
    assert!(current.entries()[0].work > 0);
    fn exclusions<'a>(r: &'a Report<'_>) -> Vec<GapExclusion<'a>> {
        r.coverage()
            .iter()
            .filter(|x| x.is_gap())
            .map(|row| GapExclusion {
                row,
                rule_version: std::num::NonZeroU64::MIN,
                reason: "只核对指定车型在本次行程的通过性",
            })
            .collect()
    }
    assert_eq!(
        current
            .assess_excluding(&net, req, Condition::RequirePass, &exclusions(&old))
            .unwrap_err(),
        Error::InvalidExclusion
    );
    let confirmed = exclusions(&current);
    for (condition, expected) in [
        (Condition::RequirePass, Decision::Block),
        (Condition::BlockOnFailure, Decision::Warn),
    ] {
        assert_eq!(
            current
                .assess_excluding(&net, req, condition, &confirmed)
                .unwrap()
                .decision(),
            expected
        );
    }
}

#[test]
fn stacked_roads_keep_distinct_heights_and_a_foreign_visit_has_no_motion() {
    use laneflow_static_network::vehicle::MeasurementBudget;
    let net = city(0., 8., false);
    let stop = Cancellation::default();
    let at_height = |y: f32| {
        (0..3)
            .map(|i| RoadCorridorOrdinal::try_from_usize(i).unwrap())
            .find(|&c| {
                let p = net.station_mapping().surface_spans(c)[0].jets[0];
                p[0] == 0. && p[1] == y
            })
            .unwrap()
    };
    let [lower, upper] = [0., 8.].map(at_height);
    let mut cases = Vec::new();
    for (road, height) in [(lower, 0.), (upper, 8.)] {
        let mut t = support::on_corridor(&net, road);
        t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
            stations_mm: [10_000, 50_000],
            from_m: [0.; 2],
            to_m: [0.; 2],
        });
        let mut budget = MeasurementBudget::new(t.limits.work, &stop);
        let pose = budget
            .section(&net, &t.track, [20_000_000_000; 2])
            .unwrap()
            .pose();
        let y = height + t.track.axles.reference_height_m;
        assert!(
            pose.rear_m[1][0] <= y
                && y <= pose.rear_m[1][1]
                && pose.rear_m[1][1] - pose.rear_m[1][0] < 0.001,
            "{pose:?}"
        );
        cases.push(Cases::from_trials(&net, vec![t]));
    }

    for (these, other) in [(0, 1), (1, 0)] {
        let c = &cases[these];
        let visits = c.journeys();
        let p = c.plan(&visits);
        let good = analyze(&net, Request::Full(&p), &stop).unwrap();
        assert_eq!(good.entries()[0].selected, Verdict::Pass);
        let foreign = &cases[other];
        let swapped = foreign.journeys();
        let bad = c.plan(&swapped);
        let req = Request::Full(&bad);
        let warm = analyze_affected(
            &net,
            &bad,
            Some(Baseline {
                network: &net,
                report: &good,
            }),
            &stop,
        )
        .unwrap();
        let cold = analyze(&net, req, &stop).unwrap();
        assert_eq!(warm.entries(), cold.entries());
        assert!(!matches!(warm.execution()[0].action, Action::Reused { .. }));
        let row = warm.entries()[0];
        assert_eq!(row.search, Search::SurfaceUnavailable);
        assert_eq!(row.selected, Verdict::Unproven);
        assert_eq!(
            row.surface_issue,
            Some(SurfaceIssue {
                visit: 0,
                edge: swapped[0].visits[0].edge,
                travel_mm: [0, 40_000],
                other_corridor: Some(foreign.trials[0].track.corridor)
            })
        );
        assert!(warm.motions(0).unwrap().is_empty());
        let mut invalid = c.trials[0];
        invalid.track.traversable_lanes = foreign.trials[0].track.traversable_lanes;
        assert_eq!(
            analyze(&net, Request::Trials(&[invalid]), &stop).unwrap_err(),
            Error::Binding(invalid.key)
        );
    }
}
