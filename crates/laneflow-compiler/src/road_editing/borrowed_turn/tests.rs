use super::*;
use laneflow_static_contract::VehicleMinimums;
mod adjustments;
mod boundaries;
mod connected;
mod delivery;
mod geometry;

fn profile() -> CompileProfile {
    CompileProfile::single_network_1m_stable_entities()
}
fn road(corridor: u32, boundary_mm: [i32; 2], heading: Heading) -> Road {
    Road {
        corridor,
        junction: 1,
        boundary_mm,
        heading,
        outside_mm: 20_000,
        internal_mm: 2_000,
        speed_mm_s: 5_000,
        reserve_mm: 1_000,
        fixed: false,
    }
}
fn junction() -> Junction {
    use Heading::*;
    let design = NetworkVehicleDesign {
        minimums: VehicleMinimums {
            front_mm: 3_000,
            rear_mm: 500,
        },
        ..NetworkVehicleDesign::PASSENGER
    };
    let straight = Movement {
        entry: 2,
        exit: 3,
        shape: Shape::Straight,
        vehicle: design.default_vehicle,
        speed_mm_s: 5_000,
    };
    Junction {
        id: 1,
        connections: vec![],
        design,
        roads: vec![
            road(1, [0, -30_000], North),
            road(2, [-30_000, 0], West),
            road(1, [-10_000, -30_000], North),
            road(3, [-10_000, 30_000], North),
        ],
        paths: vec![
            Movement {
                entry: 0,
                exit: 1,
                shape: Shape::Right {
                    radius_mm: 12_000,
                    transition_mm: 4_000,
                    straightening_mm: 0,
                    verified_mm_s: 8_000,
                },
                ..straight
            },
            straight,
        ],
        pavement: Rectangle {
            min: [-100_000; 2],
            max: [100_000; 2],
        },
        obstacles: vec![],
        authored_curves: Default::default(),
        grade_rate: 0.,
        plateau: None,
        corridor_rise_mm: 0,
        accesses: vec![],
        parking: None,
        crossing: None,
        corridor_crossing: None,
        signal: None,
        ordinary_streams: vec![],
        gap_overrides: Default::default(),
        gaps_ms: [1_000, 1_000, 100],
        speed_margin_mm_s: 200,
    }
}
fn solve(j: &Junction) -> Result<Trial> {
    verify(std::slice::from_ref(j), &profile(), u64::MAX)
}

#[test]
fn ordinary_groups_cover_real_zones_and_cannot_override_borrowing() {
    let mut j = junction();
    j.ordinary_streams.push(OrdinaryStream {
        path: 1,
        partners: vec![0],
        yield_to: vec![],
        priority: 2,
    });
    j.gap_overrides.insert(0, [5_000, 1_000, 100]);
    let t = solve(&j).unwrap();
    assert_eq!(t.proof.flows[0].targets, [1]);
    for f in [
        (|j: &mut Junction| j.ordinary_streams[0].path = 0) as fn(&mut Junction),
        |j| j.ordinary_streams[0].partners[0] = 1,
        |j| j.ordinary_streams[0].yield_to.push(0),
        |j| j.ordinary_streams.push(j.ordinary_streams[0].clone()),
        |j| {
            j.gap_overrides.insert(1, j.gaps_ms);
        },
    ] {
        let mut bad = j.clone();
        f(&mut bad);
        assert!(matches!(solve(&bad), Err(Failure::Missing(_))));
    }
    for f in [
        (|j: &mut Junction| j.ordinary_streams[0].priority += 1) as fn(&mut Junction),
        |j| j.gap_overrides.get_mut(&0).unwrap()[0] += 1,
    ] {
        let mut changed = j.clone();
        f(&mut changed);
        assert_ne!(changed.digest(), j.digest());
        assert!(replay(&changed, t.objects(), &profile(), u64::MAX).is_err());
    }
}

#[test]
fn complete_borrowed_turn_replay() {
    let j = junction();
    let proof = solve(&j).unwrap();
    assert_eq!(proof.zones().len(), 1);
    assert_eq!(proof.paths().len(), 2);
    assert!(proof.paths()[0].steering.is_some());
    assert!(proof.paths()[1].steering.is_none());
    let again = replay(&j, proof.objects(), &profile(), proof.counts().work).unwrap();
    assert_eq!(again.counts(), proof.counts());
}

#[test]
fn closed_gate_clearance_and_exact_budget() {
    let j = junction();
    let trial = solve(&j).unwrap();
    let counts = trial.counts();
    assert_eq!(
        (counts.candidates, counts.pairs, counts.iterations),
        (1, 4, 1)
    );
    let c = trial.paths()[0].clear_mm;
    assert!(c > 0);
    trial.check_unreserved(0, 0, 5_000).unwrap();
    trial.check_unreserved(0, c + 5_000, 5_000).unwrap();
    for head in [1, c + 4_999] {
        assert!(matches!(
            trial.check_unreserved(0, head, 5_000),
            Err(Failure::Unreserved(0, _))
        ));
    }
    assert!(matches!(
        verify(&[j], &profile(), counts.work - 1),
        Err(Failure::Budget(..))
    ));
}

#[test]
fn topology_and_access_fail_closed_before_compilation() {
    let mut j = junction();
    j.roads[2].junction = 2;
    assert!(matches!(solve(&j), Err(Failure::Topology(2))));
    j.roads[2].junction = 1;
    let trace = Rectangle {
        min: [-10_000, -48_000],
        max: [0, -30_000],
    };
    j.accesses.push(Access {
        sides: vec![(0, 6_000, 10_000), (2, 4_999, 9_000)],
        trace,
        parking: false,
    });
    assert!(matches!(solve(&j), Err(Failure::Space(2, 1))));
    j.accesses[0].parking = true;
    j.accesses[0].sides = vec![(0, -1, 2_000)];
    assert!(matches!(solve(&j), Err(Failure::Topology(0))));
    j.accesses[0].sides = vec![(0, 7_000, 9_000)];
    assert!(matches!(solve(&j), Err(Failure::Intrusion(..))));
}

#[test]
fn inspection_and_comparison_cannot_promote_identical_borrowed_artifacts() {
    use laneflow_artifact_inspect::{
        diff::diff_bytes,
        inspect::{InspectError, InspectOptions, inspect},
        session::{DisplayPolicy, SessionConfig},
    };
    use laneflow_static_contract::PortableObjectKind;

    let trial = solve(&junction()).unwrap();
    let [network, map, diff] = trial.objects().artifacts;
    let config = SessionConfig::hardened();
    let policy = DisplayPolicy::default();
    let read = |bytes: &[u8]| inspect(bytes, &InspectOptions::default(), &policy, &config);
    // 单独的映射和差异可以检视，不能替代 LFCA 的值域检查。
    read(map).unwrap();
    read(diff).unwrap();
    let Err(error) = laneflow_format::preflight_object_values(
        network,
        PortableObjectKind::CanonicalArtifact,
        config.format,
    ) else {
        panic!("生产预检不能接受借道声明");
    };
    assert!(matches!(read(network), Err(InspectError::Preflight(reason)) if reason == error));
    let report = diff_bytes(network, network, &policy, &config);
    assert!(report.bytes_equal);
    assert_eq!(report.expected.check, Err(error));
    assert_eq!(report.actual.check, Err(error));
}

#[test]
fn editing_and_publication_stay_closed() {
    check_closed(junction());
    let mut graded = junction();
    graded.plateau = Some(Plateau {
        half_extent_mm: 30_000,
        rise_mm: -60,
    });
    for road in &mut graded.roads {
        road.outside_mm = 36_000;
    }
    check_closed(graded);
}

fn check_closed(j: Junction) {
    use laneflow_format::FormatLimits;
    use laneflow_static_contract::PortableObjectKind;
    let proof = solve(&j).unwrap();
    let TrialObjects {
        main: source,
        artifacts: [network, map, diff],
        ..
    } = proof.objects();
    let input = RoadEditingModuleInput::try_new(DOCUMENT, source, None).unwrap();
    assert!(RoadEditingCurveReader::try_new(input, &profile()).is_err());
    let mut builder = crate::CompilationUnitBuilder::new(profile());
    assert!(builder.add_road_editing_module(input).is_err());
    assert!(
        laneflow_format::preflight_object_values(
            network,
            PortableObjectKind::CanonicalArtifact,
            FormatLimits::HARD
        )
        .is_err()
    );
    assert!(laneflow_format::check_canonical_network_input(network, FormatLimits::HARD).is_err());
    assert!(
        laneflow_format::check_post_emission_bundle(
            network,
            map,
            diff,
            laneflow_format::ExpectedSemanticDiffBase::Genesis,
            FormatLimits::HARD,
        )
        .is_err()
    );
    for n in 0..4 {
        let mut objects = proof.objects();
        let field = if n == 0 {
            &mut objects.main
        } else {
            &mut objects.artifacts[n - 1]
        };
        let mut edited = field.to_vec();
        let middle = edited.len() / 2;
        edited[middle] ^= 1;
        *field = &edited;
        assert!(matches!(
            replay(&j, objects, &profile(), u64::MAX),
            Err(Failure::Stale)
        ));
    }
}

#[test]
fn approach_height_direction_and_support_are_not_inferred_from_endpoints() {
    let mut j = junction();
    j.roads[0].outside_mm = 36_000;
    let p = Plateau {
        half_extent_mm: 30_000,
        rise_mm: 60,
    };
    let ramp = p.ramp(&j, 0, true, 2).unwrap();
    let start = [0., f64::from(-0.06_f32), -66.];
    let mid = [0., -0.007_5, -48.];
    let end = [0., 0., -30.];
    assert!(ramp.matches(start, mid) && ramp.matches(mid, end));
    assert!(!ramp.matches(mid, start));
    assert!(!ramp.matches(mid, mid));
    assert!(!ramp.matches(start, [0., -0.03, -48.]));
    assert!(!ramp.matches([0.001, mid[1], -48.], end));
    assert!(!ramp.matches(mid, [0., 1e-9, -30.]));
    assert!(p.ramp(&j, 0, false, 2).is_err());
    assert!(p.ramp(&j, 0, true, 3).is_err());
}

#[test]
fn strict_setback_and_author_rounds() {
    let final_junction = junction();
    let mut before = final_junction.clone();
    before.roads[0].boundary_mm[1] = -10_000;
    let Err(Failure::Adjust(missing)) = solve(&before) else {
        panic!("应报告道路长度不足")
    };
    assert_eq!(missing[0].road, 0);
    assert!(missing[0].need_mm > 0);
    assert!(matches!(
        verify(&[before.clone(), before.clone()], &profile(), u64::MAX),
        Err(Failure::Cycle(1))
    ));
    let result = verify(
        &[before.clone(), final_junction.clone()],
        &profile(),
        u64::MAX,
    )
    .unwrap();
    assert_eq!(result.counts().iterations, 2);
    assert_eq!(result.counts().candidates, 2);
    assert_eq!(result.objects(), solve(&final_junction).unwrap().objects());
    before.roads[0].fixed = true;
    assert!(matches!(
        verify(&[before, final_junction], &profile(), u64::MAX),
        Err(Failure::Fixed(0))
    ));
}

fn signal() -> Signal {
    Signal {
        controllers: vec![Controller {
            phases_ms: [20_000, 5_000, 20_000],
            offset_ms: 0,
        }],
        path_groups: vec![(0, 0), (0, 0)],
        step_ms: 100,
        clearance: vec![
            Clearance {
                entry_ms: 5_000,
                clear_ms: 20_000,
                distance_mm: 70_000,
                lost_steps: 25,
                progress_mm: 400,
            };
            2
        ],
    }
}

#[test]
fn staggered_groups_have_independent_all_red_and_non_aligned_offsets() {
    let mut j = junction();
    let mut s = signal();
    s.path_groups = vec![(0, 1), (0, 0)];
    s.controllers[0].offset_ms = 101;
    j.signal = Some(s.clone());
    assert!(matches!(
        solve(&j).unwrap().verify_timing(),
        Err(Failure::Timing(_, 1))
    ));
    for c in &mut s.clearance {
        c.entry_ms += 1;
    }
    j.signal = Some(s.clone());
    assert!(matches!(
        solve(&j).unwrap().verify_timing(),
        Err(Failure::Timing(_, 1))
    ));
    s.controllers[0].phases_ms[2] += 100;
    j.signal = Some(s.clone());
    let proof = solve(&j).unwrap();
    replay(&j, proof.objects(), &profile(), proof.counts().work).unwrap();
    s.path_groups.swap(0, 1);
    j.signal = Some(s.clone());
    assert!(matches!(
        replay(&j, proof.objects(), &profile(), u64::MAX),
        Err(Failure::Stale)
    ));
    for groups in [vec![], vec![1, 1], vec![0, 2], vec![0, 1, 0]] {
        s.path_groups = groups.into_iter().map(|g| (0, g)).collect();
        j.signal = Some(s.clone());
        assert!(matches!(solve(&j), Err(Failure::Missing(_))));
    }
}

#[test]
fn timing_is_an_independent_check_on_the_final_readback() {
    let mut j = junction();
    j.signal = Some(signal());
    let timed = solve(&j).unwrap();
    timed.verify_timing().unwrap();
    j.signal.as_mut().unwrap().clearance.clear();
    let no_bounds = solve(&j).unwrap();
    replay(&j, no_bounds.objects(), &profile(), no_bounds.counts().work).unwrap();
    assert!(matches!(
        no_bounds.verify_timing(),
        Err(Failure::Missing(_))
    ));
    j.signal = Some(signal());
    j.signal.as_mut().unwrap().clearance.pop();
    assert!(matches!(solve(&j), Err(Failure::Missing(_))));
}

#[test]
fn clearance_cannot_skip_the_last_yellow_tick_or_outrun_the_route() {
    for i in 0..2 {
        for (entry_ms, clear_ms, deficit) in
            [(5_000, 1, 19_999), (5_000, 100, 19_900), (4_999, 20_000, 1)]
        {
            let mut j = junction();
            let mut plan = signal();
            plan.clearance[i].entry_ms = entry_ms;
            plan.clearance[i].clear_ms = clear_ms;
            j.signal = Some(plan);
            assert!(
                matches!(solve(&j).unwrap().verify_timing(), Err(Failure::Timing(n, ms)) if (n, ms) == (i, deficit))
            );
        }
    }
}

#[test]
fn signal_checks_both_paths_and_the_final_protected_distance() {
    let mut j = junction();
    j.signal = Some(signal());
    let old = solve(&j).unwrap();
    for i in 0..2 {
        let mut plan = signal();
        plan.clearance[i].clear_ms += 1;
        j.signal = Some(plan);
        assert!(matches!(solve(&j).unwrap().verify_timing(),Err(Failure::Timing(n,1)) if n==i));
        let mut plan = signal();
        plan.clearance[i].distance_mm =
            old.paths()[i].clear_mm as u32 + j.paths[i].vehicle.length_mm - 1;
        j.signal = Some(plan);
        assert!(matches!(
            solve(&j).unwrap().verify_timing(),
            Err(Failure::Missing(_))
        ));
    }
    j.signal = Some(signal());
    j.signal.as_mut().unwrap().controllers[0].phases_ms[0] += 100;
    assert!(matches!(
        replay(&j, old.objects(), &profile(), u64::MAX),
        Err(Failure::Stale)
    ));
}

#[test]
fn clearance_counts_complete_steps_and_checks_every_downstream_limit() {
    let mut j = junction();
    j.signal = Some(signal());
    let exact = solve(&j).unwrap();
    for i in 0..2 {
        let mut plan = signal();
        plan.clearance[i].distance_mm += 1;
        j.signal = Some(plan);
        assert!(
            matches!(solve(&j).unwrap().verify_timing(), Err(Failure::Timing(n, 100)) if n == i)
        );
        let mut plan = signal();
        plan.clearance[i].lost_steps -= 1;
        j.signal = Some(plan);
        assert!(matches!(
            replay(&j, exact.objects(), &profile(), u64::MAX),
            Err(Failure::Stale)
        ));
        let mut plan = signal();
        plan.clearance[i].progress_mm = 0;
        j.signal = Some(plan);
        assert!(matches!(
            solve(&j).unwrap().verify_timing(),
            Err(Failure::Missing(_))
        ));
        let mut plan = signal();
        let c = &mut plan.clearance[i];
        c.clear_ms = plan.step_ms;
        c.lost_steps = 0;
        c.progress_mm = c.distance_mm;
        j.signal = Some(plan);
        assert!(
            matches!(solve(&j).unwrap().verify_timing(), Err(Failure::Progress(n, _, 70_000, 500)) if n == i)
        );
        for road in [None, Some(j.paths[i].entry), Some(j.paths[i].exit)] {
            let mut slow = junction();
            slow.signal = Some(signal());
            if let Some(r) = road {
                slow.roads[r].speed_mm_s = 3_999;
            } else {
                slow.paths[i].speed_mm_s = 3_999;
            }
            assert!(
                matches!(solve(&slow).unwrap().verify_timing(), Err(Failure::Progress(n, _, 400, 399)) if n == i)
            );
        }
    }
    for n in 0..3 {
        let mut plan = signal();
        plan.controllers[0].phases_ms[n] += 1;
        j.signal = Some(plan);
        assert!(matches!(solve(&j), Err(Failure::Missing(_))));
    }
}

#[test]
fn stale_author_inputs_need_a_fresh_proof() {
    let j = junction();
    let old = solve(&j).unwrap();
    let edits: [fn(&mut Junction); 7] = [
        |j| j.paths[0].speed_mm_s -= 100,
        |j| j.roads[0].internal_mm += 1_000,
        |j| j.roads[1].boundary_mm[0] -= 1_000,
        |j| j.roads[0].boundary_mm[1] -= 1_000,
        |j| j.grade_rate = 0.0001,
        |j| j.gaps_ms[0] += 1,
        |j| j.design.minimums.rear_mm -= 100,
    ];
    for (i, edit) in edits.iter().enumerate() {
        let mut changed = j.clone();
        edit(&mut changed);
        assert!(
            matches!(
                replay(&changed, old.objects(), &profile(), u64::MAX),
                Err(Failure::Stale)
            ),
            "edit {i}"
        );
    }
}

#[test]
fn identical_turns_cannot_substitute_for_the_replayed_source() {
    let j = junction();
    let original = solve(&j).unwrap();
    let a = original.objects();
    // 不改变任何道路、最终几何或通行段，分别只改作者的一项约束。
    let edits: [fn(&mut Junction); 3] = [
        |j| j.pavement.max[1] -= 1,
        |j| j.roads[0].fixed = true,
        |j| {
            j.obstacles.push(Rectangle {
                min: [80_000, 90_000],
                max: [81_000, 91_000],
            })
        },
    ];
    for edit in edits {
        let mut changed = j.clone();
        edit(&mut changed);
        let other = solve(&changed).unwrap();
        let b = other.objects();
        assert_eq!(original.paths(), other.paths());
        assert_eq!(original.zones(), other.zones());
        assert_eq!(original.pairs(), other.pairs());
        assert_ne!(a.main, b.main);
        // 来源摘要也进入制品。相同轨迹不能替代对整套来源和制品的核对。
        for (old, new) in a.artifacts.into_iter().zip(b.artifacts) {
            assert_ne!(old, new);
        }
        for (author, objects) in [
            (&j, b),
            (&changed, a),
            (&changed, TrialObjects { main: a.main, ..b }),
        ] {
            assert!(matches!(
                replay(author, objects, &profile(), u64::MAX),
                Err(Failure::Stale)
            ));
        }
    }
}

#[test]
fn no_curve_from_a_kink_or_an_unbounded_surface() {
    let mut j = junction();
    j.paths[0].shape = Shape::Right {
        radius_mm: 12_000,
        transition_mm: 0,
        straightening_mm: 0,
        verified_mm_s: 8_000,
    };
    assert!(matches!(solve(&j), Err(Failure::Geometry(0))));
    j.paths[0].shape = Shape::Straight;
    assert!(matches!(solve(&j), Err(Failure::Geometry(0))));
    j.grade_rate = 1.;
    assert!(matches!(solve(&j), Err(Failure::Missing(_))));
    let mut j = junction();
    j.paths[0].speed_mm_s = 8_000;
    j.speed_margin_mm_s = 0;
    assert!(matches!(solve(&j),Err(Failure::Speed(0,upper,8_000)) if upper>8_000));
}

#[test]
fn wheel_support_is_bounded_for_both_slopes_and_a_half_turn_rotation() {
    let mut j = junction();
    let flat = solve(&j).unwrap();
    let flat_turn = flat.paths()[0].steering.unwrap();
    assert!(flat_turn.minimum_rear_radius_m <= 12.);
    assert!(flat_turn.maximum_curvature_rate_per_m2 >= 1. / 48.);
    j.grade_rate = 0.0005;
    let uphill = solve(&j).unwrap();
    let turn = uphill.paths()[0].steering.unwrap();
    assert!(turn.minimum_rear_radius_m < flat_turn.minimum_rear_radius_m);
    assert!(turn.maximum_curvature_rate_per_m2 > flat_turn.maximum_curvature_rate_per_m2);
    j.grade_rate = -j.grade_rate;
    for r in &mut j.roads {
        r.boundary_mm = r.boundary_mm.map(|x| -x);
        r.heading = match r.heading {
            Heading::North => Heading::South,
            Heading::West => Heading::East,
            _ => unreachable!(),
        };
    }
    let rotated = solve(&j).unwrap();
    assert_eq!(rotated.paths()[0].steering, Some(turn));
    assert_eq!(rotated.zones(), uphill.zones());
}

#[test]
fn full_occurrences_and_all_partners_are_recomputed() {
    let mut before = junction();
    let extra = Movement {
        entry: 4,
        exit: 5,
        ..before.paths[1]
    };
    before
        .roads
        .push(road(4, [20_000, -30_000], Heading::North));
    before.roads.push(road(5, [20_000, 30_000], Heading::North));
    before.paths.push(extra);
    let old = solve(&before).unwrap();
    assert!(
        old.pairs()
            .iter()
            .any(|p| p.pair == [0, 2] && p.contacts.is_none() && p.separation_um.is_some())
    );
    assert!(
        old.pairs()
            .iter()
            .any(|p| p.pair == [0, 0] && p.following && p.contacts.is_some())
    );
    let mut after = before.clone();
    after.roads[4].boundary_mm[0] = -20_000;
    after.roads[5].boundary_mm[0] = -20_000;
    let proof = verify(&[before, after], &profile(), u64::MAX).unwrap();
    assert_eq!(proof.counts().pairs, 16);
    assert!(proof.zones().iter().any(|z| z.pair == [0, 2]));
    let mut mixed = proof.paths()[0].maneuver_edges().to_vec();
    assert_eq!(proof.occurrence(&mixed).unwrap(), 0);
    mixed[2] = proof.paths()[1].maneuver_edges()[2];
    assert!(proof.occurrence(&mixed).is_err());
    assert!(proof.occurrence(&mixed[1..]).is_err());
    assert!(
        proof.paths()[0]
            .correspondence
            .windows(2)
            .all(|ab| ab[0].progress_mm[1] == ab[1].progress_mm[0])
    );
}

#[test]
fn opposing_corridor_keeps_the_other_stop_and_reverse_progress() {
    let mut j = junction();
    j.roads[2] = road(3, [-10_000, 30_000], Heading::South);
    j.roads[3] = road(1, [-10_000, -36_000], Heading::South);
    let proof = solve(&j).unwrap();
    assert_eq!(&proof.paths()[0].stations_mm[..3], &[-20_000, -6_000, 0]);
    for (i, path) in proof.paths().iter().enumerate() {
        assert_eq!(path.route_edges().len(), path.ratio_ppm.len());
        assert_eq!(path.route_edges().len() + 1, path.stations_mm.len());
        assert_eq!(proof.occurrence(path.maneuver_edges()).unwrap(), i);
        assert!(proof.occurrence(path.route_edges()).is_err());
    }
    let stations = &proof.paths()[1].stations_mm;
    assert_eq!(
        stations[stations.len() - 1] - stations[stations.len() - 2],
        6_000
    );
    assert_eq!(proof.zones()[0].pair, [0, 1]);
    j.roads[3].boundary_mm[1] = -35_499;
    assert!(matches!(
        solve(&j),
        Err(Failure::ShortSection {
            road: 0,
            cut_by: [3, 0],
            stations_mm: [-35_499, -30_000],
            need_mm: 1
        })
    ));
}

#[test]
fn two_turns_sharing_a_branch_keep_independent_gates_and_coverage() {
    for entry in [true, false] {
        let mut j = junction();
        let second = if entry {
            j.roads[2] = road(2, [-30_000, 6_000], Heading::West);
            Movement {
                exit: 2,
                ..j.paths[0]
            }
        } else {
            j.roads[2] = road(1, [6_000, -30_000], Heading::North);
            Movement {
                entry: 2,
                ..j.paths[0]
            }
        };
        j.roads.pop();
        j.paths[1] = second;
        let proof = solve(&j).unwrap();
        assert_eq!(proof.zones().len(), 1);
        assert_eq!(proof.counts().pairs, 6);
        let [a, b] = [0, 1].map(|i| proof.paths()[i].maneuver_edges());
        let n = if entry { 1 } else { 3 };
        assert_eq!(a[n], b[n]);
        assert_ne!(a[2], b[2]);
        if !entry {
            for p in proof.paths() {
                assert_eq!(p.clear_mm, p.exit_mm);
            }
        }
    }
}

#[test]
fn recompile_the_exit_at_the_last_millimetre_of_straightening() {
    let mut original = junction();
    let Shape::Right {
        ref mut straightening_mm,
        ..
    } = original.paths[0].shape
    else {
        unreachable!()
    };
    *straightening_mm = 17_000;
    let rear = i64::from(original.design.minimums.rear_mm);
    let deficit = |j: &Junction| {
        let Err(Failure::Adjust(needs)) = solve(j) else {
            panic!("回正尚未结束，出口必须继续延伸");
        };
        assert_eq!(needs.len(), 1);
        let d = &needs[0];
        assert_eq!((d.road, d.pair, d.fixed), (1, [0, 0], false));
        assert_eq!(d.bound_mm, rear + d.need_mm as i64);
        u32::try_from(d.need_mm).unwrap()
    };
    let extend = |mm: u32| {
        // 沿同一条直线重划路口内外边，连接线和道路最远端保持不动。
        let mut j = original.clone();
        let exit = &mut j.roads[1];
        exit.boundary_mm[0] -= mm as i32;
        exit.internal_mm += mm;
        exit.outside_mm -= mm;
        j
    };
    let needed = deficit(&original);
    assert!(needed > 1);
    let short = extend(needed - 1);
    assert_eq!(deficit(&short), 1);
    let exact = extend(needed);
    let trial = verify(
        &[original.clone(), short, exact.clone()],
        &profile(),
        u64::MAX,
    )
    .unwrap();
    assert_eq!(
        (trial.counts().iterations, trial.counts().candidates),
        (3, 3)
    );
    let p = &trial.paths()[0];
    let spiral_end = p.correspondence.last().unwrap().progress_mm[1].ceil() as i64;
    assert_eq!(p.unwind_mm, spiral_end + 17_000);
    assert_eq!(p.unwind_mm, p.exit_mm + rear);
    let again = replay(&exact, trial.objects(), &profile(), u64::MAX).unwrap();
    assert_eq!(again.paths(), trial.paths());
    let mut shorter = exact.clone();
    if let Shape::Right {
        straightening_mm, ..
    } = &mut shorter.paths[0].shape
    {
        *straightening_mm -= 1;
    }
    assert_eq!(
        solve(&shorter).unwrap().paths()[0].unwind_mm,
        p.unwind_mm - 1
    );
    assert!(matches!(
        replay(&shorter, trial.objects(), &profile(), u64::MAX),
        Err(Failure::Stale)
    ));
    let farther = extend(needed + 1);
    let next = solve(&farther).unwrap();
    assert_eq!(next.paths()[0].correspondence, p.correspondence);
    assert_eq!(next.paths()[0].exit_mm, p.exit_mm + 1);
    assert!(matches!(
        replay(&farther, trial.objects(), &profile(), u64::MAX),
        Err(Failure::Stale)
    ));
    let mut fast = exact;
    fast.roads[1].speed_mm_s = 8_000;
    assert!(matches!(solve(&fast), Err(Failure::Speed(0, _, 8_000))));
}

#[test]
fn front_bumper_may_reach_the_fast_exit_before_unwinding() {
    let mut j = junction();
    j.roads[1].boundary_mm[0] = -16_000;
    j.roads[1].internal_mm = 500;
    j.roads[1].speed_mm_s = 8_000;
    j.speed_margin_mm_s = 0;
    // 原出口还不够同路径跟入所需的保护，先报告延伸量。
    assert!(matches!(solve(&j), Err(Failure::Adjust(ref needs))
        if needs.iter().any(|d| d.road == 1 && d.pair == [0, 0] && d.need_mm == 3_501)));
    // 补足出口。去掉共用内部边，只有前杠触及出口才会命中快速边的限速。
    j.roads[1].boundary_mm[0] = -20_000;
    j.roads[1].internal_mm = 0;
    let trial = solve(&j).unwrap();
    let p = &trial.paths()[0];
    let front = i64::from(j.paths[0].vehicle.front_mm);
    let extra = u32::try_from(p.exit_mm - p.unwind_mm - front).unwrap();
    let Shape::Right {
        straightening_mm, ..
    } = &mut j.paths[0].shape
    else {
        unreachable!()
    };
    *straightening_mm = extra;
    assert!(matches!(solve(&j),Err(Failure::Speed(0,upper,8_000)) if upper>8_000));
}

#[test]
fn odd_width_closed_tangency_and_independent_dimensions() {
    let mut j = junction();
    j.design.default_vehicle.width_mm = 2_001;
    j.paths[0].vehicle.width_mm = 2_001;
    j.obstacles.push(Rectangle {
        min: [1_000, -35_000],
        max: [1_001, -34_999],
    });
    assert!(matches!(solve(&j), Err(Failure::Intrusion(0, ..))));
    j.obstacles[0].min[0] += 1;
    j.obstacles[0].max[0] += 1;
    let trial = solve(&j).unwrap();
    assert!(
        trial
            .zones()
            .iter()
            .all(|zone| zone.first.into_iter().all(|s| s > 0)
                && zone.last[0] < zone.end[0]
                && zone.last[1] < zone.end[1])
    );
}

#[test]
fn exterior_contact_is_not_truncated_at_the_exit() {
    let mut j = junction();
    let original = solve(&j).unwrap();
    assert!(original.paths()[0].clear_mm < original.paths()[0].exit_mm);
    for r in &mut j.roads[2..] {
        r.boundary_mm[0] = -30_000;
    }
    let result = solve(&j).unwrap();
    let p = &result.paths()[0];
    assert!(p.clear_mm > p.exit_mm);
    assert!(
        result
            .check_unreserved(0, p.exit_mm + 5_000, 5_000)
            .is_err()
    );
    assert_eq!(result.zones()[0].end[0], p.clear_mm);
}

#[test]
fn shared_ordinary_follower_needs_both_entry_spacing_and_post_gate_protection() {
    let mut j = junction();
    j.paths[1].entry = 0;
    j.roads.remove(2);
    j.roads[2].boundary_mm[0] = 0;
    j.paths[1].exit = 2;
    for _ in 0..2 {
        let t = solve(&j).unwrap();
        let pair = t.pairs().iter().find(|p| p.pair == [0, 1]).unwrap();
        assert!(pair.following);
        let [zone] = t.zones() else {
            panic!("missing exclusion")
        };
        assert_eq!(zone.first, [1; 2]);
        for side in 0..2 {
            assert!(zone.last[side] > 0 && zone.last[side] < zone.end[side]);
        }
        replay(&j, t.objects(), &profile(), t.counts().work).unwrap();
        j.paths.reverse();
    }
}

#[test]
fn a_common_exit_requires_exclusion_until_both_paths_reach_the_merge() {
    let mut j = junction();
    j.roads.pop();
    j.roads[2] = road(3, [30_000, 0], Heading::West);
    j.paths[1].exit = 1;
    for _ in 0..2 {
        let t = solve(&j).unwrap();
        let pair = t.pairs().iter().find(|p| p.pair == [0, 1]).unwrap();
        assert!(pair.following);
        let [zone] = t.zones() else {
            panic!("missing merge protection")
        };
        for (i, path) in t.paths().iter().enumerate() {
            assert!(zone.end[i] >= path.exit_mm);
            assert!(zone.last[i] < zone.end[i]);
        }
        replay(&j, t.objects(), &profile(), t.counts().work).unwrap();
        j.paths.reverse();
    }
}

#[test]
fn a_shared_exit_cannot_substitute_for_stop_line_or_continuation_space() {
    let mut j = junction();
    j.roads.pop();
    j.roads[2] = road(3, [-22_000, 0], Heading::West);
    j.paths[1].exit = 1;
    assert!(matches!(solve(&j), Err(Failure::Adjust(ref needs))
        if needs.iter().any(|d| d.road == 2 && d.pair == [0, 1])));
    j.roads[2].boundary_mm[0] = 30_000;
    j.roads[1].outside_mm = j.design.default_vehicle.length_mm;
    let short = solve(&j).err().expect("one more millimetre is needed");
    assert!(
        matches!(
            short,
            Failure::ShortSection {
                road: 1,
                need_mm: 1,
                ..
            }
        ),
        "{short:?}"
    );
    j.roads[1].outside_mm += 1;
    // 1 mm 只解决出口交接。作者单独要求的 1 m 余量仍须保留。
    assert!(matches!(solve(&j), Err(Failure::Space(1, 999))));
    j.roads[1].reserve_mm = 1;
    solve(&j).unwrap();
}

#[test]
fn an_ordinary_bend_is_not_a_borrowing_declaration() {
    let mut j = junction();
    let borrowed = solve(&j).unwrap();
    j.paths[0].shape = Shape::OrdinaryRight {
        radius_mm: 12_000,
        transition_mm: 4_000,
    };
    assert!(matches!(solve(&j), Err(Failure::Missing("借道右转"))));
    assert!(replay(&j, borrowed.objects(), &profile(), u64::MAX).is_err());
}

#[test]
fn two_turns_cross_without_a_yield_cycle() {
    let mut j = junction();
    j.roads[2] = road(4, [-30_000, -10_000], Heading::East);
    j.roads[3] = road(5, [-8_000, 30_000], Heading::North);
    j.paths[1].shape = j.paths[0].shape;
    let proof = solve(&j).unwrap();
    assert_eq!(proof.zones().len(), 1);
    assert!(proof.paths().iter().all(|p| p.steering.is_some()));
}

#[test]
fn a_remote_parking_anchor_and_a_complete_lateral_window_are_allowed() {
    let mut j = junction();
    let trace = Rectangle {
        min: [-10_100, -45_000],
        max: [100, -44_000],
    };
    j.accesses.push(Access {
        sides: vec![(0, 14_000, 15_000), (2, 14_000, 15_000)],
        trace,
        parking: false,
    });
    j.accesses.push(Access {
        sides: vec![(0, 14_000, 15_000)],
        trace,
        parking: true,
    });
    solve(&j).unwrap();
    j.accesses[0].trace.max[1] = -30_500;
    assert!(matches!(solve(&j), Err(Failure::Space(0, 4_500))));
    j.accesses[0].trace = trace;
    j.accesses[1].trace.max[1] = -30_500;
    assert!(matches!(solve(&j), Err(Failure::Intrusion(..))));
}

#[test]
fn both_sides_of_a_passage_must_match_the_proof() {
    let j = junction();
    let mut budget = Budget {
        limit: 20_000_000,
        counts: Counts::default(),
    };
    let surface = curve::Surface::new(&j).unwrap();
    let layout = source::Layout::build(&j, surface, &mut budget).unwrap();
    let limits = layout.profile(profile());
    let good = solve(&j).unwrap();
    for (side, delta) in [(0, -1), (1, -1), (0, 1), (1, 1)] {
        let mut altered = solve(&j).unwrap().proof;
        altered.zones[0].end[side] += delta;
        // 用篡改后的单侧区间产生自洽的新 LFRE 绑定和三件套，旧的几何证明仍然不能复用。
        let source = layout.write(&j, Some(&altered), &limits).unwrap();
        let (output, native) = readback::compile(&layout, &limits, &source, &mut budget).unwrap();
        let network = output.canonical_artifact().bytes();
        assert!(matches!(
            readback::read(
                &j,
                &layout,
                network,
                &native,
                Some(&good.proof),
                &mut budget
            ),
            Err(Failure::Stale)
        ));
        let routes =
            readback::read(&j, &layout, network, &native, Some(&altered), &mut budget).unwrap();
        assert_ne!(
            sweep::prove(&j, surface, &layout, &routes, &mut budget).unwrap(),
            altered
        );
    }
}

#[test]
fn losing_either_side_of_the_swing_or_the_exterior_part_is_detected() {
    let mut swing = junction();
    swing.roads[2] = road(3, [2_010, -30_000], Heading::North);
    swing.roads[3] = road(4, [2_010, 30_000], Heading::North);
    swing.roads.push(road(5, [12_000, 2_060], Heading::West));
    swing.roads.push(road(6, [-12_000, 2_060], Heading::West));
    swing.paths.push(Movement {
        entry: 4,
        exit: 5,
        ..swing.paths[1]
    });
    let mut exterior = junction();
    for road in &mut exterior.roads[2..] {
        road.boundary_mm[0] = -30_000;
    }
    for (j, removed) in [
        (&swing, Some([0, 1])),
        (&swing, Some([0, 2])),
        (&exterior, None),
    ] {
        let mut budget = Budget {
            limit: u64::MAX,
            counts: Counts::default(),
        };
        let surface = curve::Surface::new(j).unwrap();
        let layout = source::Layout::build(j, surface, &mut budget).unwrap();
        let limits = layout.profile(profile());
        let good = solve(j).unwrap();
        let mut changed = solve(j).unwrap().proof;
        if let Some(pair) = removed {
            assert_eq!(changed.zones.len(), 3);
            changed.zones.retain(|z| z.pair != pair);
            assert_eq!(changed.zones.len(), 2);
            changed.flows = streams::build(j, &changed.zones, &mut budget).unwrap();
        } else {
            let exit = changed.paths[0].exit_mm;
            assert!(changed.zones[0].last[0] > exit);
            changed.zones[0].end[0] = exit;
        }
        // 两侧一同删改、重建引用和优先级，不能只靠悬空引用或旧摘要发现漏保。
        let source = layout.write(j, Some(&changed), &limits).unwrap();
        let (output, native) = readback::compile(&layout, &limits, &source, &mut budget).unwrap();
        let network = output.canonical_artifact().bytes();
        assert!(matches!(
            readback::read(j, &layout, network, &native, Some(&good.proof), &mut budget),
            Err(Failure::Stale)
        ));
        // 同一错误来源再编译也能得到完全相同的制品。必须重做上游的几何检查。
        let (again, _) = readback::compile(&layout, &limits, &source, &mut budget).unwrap();
        assert_eq!(network, again.canonical_artifact().bytes());
        let objects = TrialObjects {
            main: source.main.as_bytes(),
            corridor: None,
            artifacts: [
                network,
                output.source_map().bytes(),
                output.semantic_diff().bytes(),
            ],
        };
        assert!(matches!(
            replay(j, objects, &profile(), good.counts().work),
            Err(Failure::Stale)
        ));
        let routes =
            readback::read(j, &layout, network, &native, Some(&changed), &mut budget).unwrap();
        let replayed = sweep::prove(j, surface, &layout, &routes, &mut budget).unwrap();
        assert_eq!(replayed, good.proof);
        assert_ne!(replayed.zones, changed.zones);
    }
}

#[test]
fn fixed_stop_inside_the_sweep_reports_the_controlling_pair() {
    let mut j = junction();
    j.roads[2].fixed = true;
    j.roads[2].boundary_mm[1] = -2_000;
    let Err(Failure::Adjust(d)) = solve(&j) else {
        panic!("停止线过近必须拒绝")
    };
    let need = d.iter().find(|r| r.road == 2).unwrap();
    assert!(need.fixed && need.pair == [0, 1] && need.bound_mm <= 0);
    assert_eq!(need.need_mm, (1 - need.bound_mm) as u64);
}

#[test]
fn insufficient_queue_or_downstream_space_is_not_a_successful_candidate() {
    for r in [0, 1] {
        let mut j = junction();
        j.roads[r].reserve_mm = 20_000;
        assert!(matches!(solve(&j),Err(Failure::Space(k,n)) if k==r && n>0));
    }
}

#[test]
fn authored_program_is_rebuilt_before_admitting_its_sweep() {
    use RoadEditingCurveSegment as Segment;
    let mut j = junction();
    let automatic = solve(&j).unwrap();
    let point = |x, z| RoadEditingPoint3::try_new(x, 0., z).unwrap();
    // 两段 4 m 回旋线、半径 12 m，切入点由对称缓和曲线的切线长确定。
    let manual = |direct: bool, smooth: bool| {
        let mut segments = vec![Segment::line(point(0., -14.053_650_049_772_372))];
        if direct {
            segments.push(
                Segment::circular_arc(6. * std::f64::consts::PI, -12., 0.)
                    .unwrap()
                    .with_smooth_entry(true),
            );
        } else {
            segments.extend([
                Segment::clothoid(4., 0., -1. / 12., 0.)
                    .unwrap()
                    .with_smooth_entry(smooth),
                Segment::circular_arc(6. * std::f64::consts::PI - 4., -12., 0.)
                    .unwrap()
                    .with_smooth_entry(true),
                Segment::clothoid(4., -1. / 12., 0., 0.)
                    .unwrap()
                    .with_smooth_entry(true),
            ]);
        }
        segments.push(Segment::line(point(-28., 0.)).with_smooth_entry(true));
        RoadEditingCurveProgram::try_new(point(0., -28.), segments).unwrap()
    };
    j.authored_curves.insert(0, manual(false, true));
    let mut work = Budget {
        counts: Counts::default(),
        limit: u64::MAX,
    };
    let c = curve::connect(&j, curve::Surface::new(&j).unwrap(), 0, &mut work).unwrap();
    assert_eq!(c.curve.as_ref(), j.authored_curves.get(&0));
    let authored = solve(&j).unwrap();
    assert_eq!(automatic.paths(), authored.paths());
    assert_eq!(automatic.zones(), authored.zones());
    assert_eq!(automatic.pairs(), authored.pairs());
    assert!(matches!(
        replay(&j, automatic.objects(), &profile(), u64::MAX),
        Err(Failure::Stale)
    ));
    replay(&j, authored.objects(), &profile(), authored.counts().work).unwrap();
    for wrong in [manual(true, true), manual(false, false)] {
        j.authored_curves.insert(0, wrong);
        assert!(matches!(solve(&j), Err(Failure::Geometry(0))));
    }
    j.authored_curves.clear();
    j.authored_curves.insert(2, manual(false, true));
    assert!(matches!(solve(&j), Err(Failure::Geometry(2))));
}
