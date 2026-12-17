use super::*;
use crate::output::model::Centerline;

#[test]
fn half_depth_corner_can_pass_strict_station_fit_at_a_sharp_turn() {
    let points = vec![
        [0.; 3],
        [-17.25, 0., -19.12],
        [-21.06, 0., -20.67],
        [-25.55, 0., -18.70],
        [-49.26, 0., 1.50],
    ];
    let clamps = [
        Some(normalized([-0.67639, 0., -0.73654])),
        Some(normalized([-0.76491, 0., 0.64413])),
    ];
    let edge = SpatialEdge {
        traffic_edge_id: "sharp bend".into(),
        centerline: Centerline { points },
        source_end_before_weld: None,
    };
    let pool = candidates_for_profile(
        &edge,
        clamps,
        GeometryDirectionProfile::Compact5Deg,
        std::iter::empty(),
        Placement::ANYWHERE,
    )
    .unwrap();
    let candidate = &pool.candidates[0];
    let Some(RecoveryMethod::ExternalSourceCorners(p)) = candidate.observation.method else {
        panic!("expected source corners")
    };
    assert!(p.centered_steps);
    assert_eq!(p.chord_m, 0.10055);
    let knots = line_points(&candidate.repaired.program).unwrap();
    let error = station::error(&knots, &edge.centerline.points, &mut Budget::default())
        .unwrap()
        .unwrap();
    assert!(error <= 0.05);
}

#[test]
fn compact_centered_steps_fit_two_opposing_corners_with_a_clamped_approach() {
    let direction = |degrees: f64| rotated([1., 0., 0.], degrees.to_radians());
    let first = [1., 0., 0.];
    let second = add(first, direction(32.));
    let end = add(second, [3., 0., 0.]);
    let edge = SpatialEdge {
        traffic_edge_id: "opposing corners".into(),
        centerline: Centerline {
            points: vec![[0.; 3], first, second, end],
        },
        source_end_before_weld: None,
    };
    let clamps = [Some(direction(-7.)), Some(direction(0.))];
    let search = |profile| {
        candidates_for_profile(
            &edge,
            clamps,
            profile,
            std::iter::empty(),
            Placement::ANYWHERE,
        )
        .unwrap()
        .candidates
    };
    assert!(search(GeometryDirectionProfile::Balanced2Deg).is_empty());
    let pool = search(GeometryDirectionProfile::Compact5Deg);
    assert!(!pool.is_empty() && pool.len() <= POOL);
    for candidate in pool {
        let obs = candidate.observation;
        let Some(RecoveryMethod::ExternalSourceCorners(params)) = obs.method else {
            panic!("expected a source corner program")
        };
        assert!(params.centered_steps);
        assert!(obs.authored_fit_m.unwrap().within(obs.reference_fit_m));
        assert!(obs.candidate_fit_m.within(obs.reference_fit_m));
        let points = line_points(&candidate.repaired.program).unwrap();
        assert_eq!(points.first(), Some(&[0.; 3]));
        assert_eq!(points.last(), Some(&end));
    }
}

#[test]
fn arrival_adjustment_keeps_both_welds_and_clears_all_requested_stations() {
    let points: Vec<Vec3> = [0., 4.94, 5.041, 5.142, 10.].map(|x| [x, 0., 0.]).to_vec();
    let limits = Limits::new(GeometryDirectionProfile::Compact5Deg);
    let source = [points[0], points[4]];
    let reference = evaluate::Reference::new(&source).unwrap();
    let ctx = Context {
        source: &source,
        reference: &reference,
        clamps: [Some([1., 0., 0.]); 2],
    };
    let seeds = [seed(points.clone())];
    let arrivals = [0.3, 0.5];
    let mut budget = Budget::default();
    let mut allowance = budget.corner_allowance();
    assert!(arrival::all_blocked(
        &seeds,
        &arrivals,
        limits,
        &mut budget,
        &mut allowance
    ));
    for clear in [vec![0.3], vec![0.494], vec![]] {
        assert!(!arrival::all_blocked(
            &seeds,
            &clear,
            limits,
            &mut budget,
            &mut allowance
        ));
    }
    assert!(!arrival::all_blocked(
        &[seed(points.clone()), seed(source.to_vec())],
        &arrivals,
        limits,
        &mut budget,
        &mut allowance
    ));
    assert!(
        arrival::proposals(
            &seeds,
            &[0.5, 0.51],
            &ctx,
            limits,
            &mut budget,
            &mut allowance
        )
        .is_empty()
    );
    let adjusted = arrival::proposals(&seeds, &arrivals, &ctx, limits, &mut budget, &mut allowance);
    assert!(!adjusted.is_empty() && adjusted.len() <= POOL);
    for trial in adjusted {
        assert_eq!(trial.points.first(), source.first());
        assert_eq!(trial.points.last(), source.last());
        let stops = trial.points.iter().map(|p| p[0]).collect::<Vec<_>>();
        for position in [3., 5.] {
            let chord = stops
                .windows(2)
                .find(|v| v[0] <= position && position < v[1])
                .unwrap();
            assert!(
                position - chord[0] > limits.min_chord_m
                    && chord[1] - position > limits.min_chord_m
            );
        }
        assert!(trial.station_error_m <= 0.05);
        let method = serde_json::to_value(trial.method).unwrap();
        assert_eq!(
            method["externalSourceCorners"]["arrivalAdjustment"]["sourceStationFraction"],
            0.5
        );
    }
}

#[test]
fn arrival_search_leaves_overflow_requests_and_unaffordable_work_to_original_search() {
    let mut budget = Budget::default();
    let mode = SearchMode::with_arrivals((1..=17).map(|v| f64::from(v) / 20.), &mut budget);
    assert!(mode.arrivals.is_empty());
    budget
        .take(Resource::Sampling, Resource::Sampling.limit() - 64 - 2)
        .unwrap();
    let mode = SearchMode::with_arrivals(std::iter::once(0.5), &mut budget);
    assert!(mode.arrivals.is_empty());
    assert!(budget.stopped.is_none());
    assert!(budget.take(Resource::Sampling, 2).is_some());
}

#[test]
fn corner_candidate_requires_both_authored_and_canonical_turns() {
    use GeometryDirectionProfile::{Balanced2Deg, Compact5Deg};
    for (profile, degrees, chord, z_shift, authored, canonical) in [
        (Balanced2Deg, 2.03_f64, 0.101, 0., false, true),
        (Balanced2Deg, 1.97, 0.101, 0.00023, true, false),
        (Balanced2Deg, 1.94, 0.101, 0., true, true),
        (Compact5Deg, 5.03, 0.103, 0., false, true),
        (Compact5Deg, 4.89, 0.101, 0., true, false),
        (Compact5Deg, 4.89, 0.101, 0.00025, true, true),
    ] {
        let limits = Limits::new(profile);
        let start = [4_096., 0., 4_096. + z_shift];
        let join = add(start, [chord, 0., 0.]);
        let end = add(join, rotated([chord, 0., 0.], degrees.to_radians()));
        let points = [start, join, end];
        let reference = evaluate::Reference::new(&points).unwrap();
        let mut budget = Budget::default();
        let mut local = budget.corner_allowance();
        assert_eq!(
            authored_joins_fit(&points, limits.direction, &mut budget, &mut local),
            Some(authored)
        );
        assert_eq!(
            evaluate::score(&points, &mut vec![], &reference, [None; 2], limits)
                .unwrap()
                .eligible,
            canonical
        );
    }
}

#[test]
fn authored_join_screen_charges_only_visited_joins_before_testing() {
    let start = [0.; 3];
    let join = [1., 0., 0.];
    for (next, expected) in [([2., 0., 0.], None), ([1., 0., 1.], Some(false))] {
        let mut budget = Budget::default();
        let sampling = Resource::Sampling;
        // 全边余两次采样，折角搜索的局部额度仅能检查第一个接缝。
        budget.take(sampling, sampling.limit() - 2).unwrap();
        let mut local = budget.corner_allowance();
        assert_eq!(
            authored_joins_fit(
                &[start, join, next, [3., 0., 0.]],
                GeometryDirectionProfile::Balanced2Deg,
                &mut budget,
                &mut local
            ),
            expected
        );
        assert_eq!(budget.reported_stop().is_some(), expected.is_none());
        assert!(budget.take(sampling, 1).is_some());
        assert!(budget.take(sampling, 1).is_none());
    }
}

fn road(turn: f64, shift: Vec3) -> SpatialEdge {
    let end = add(
        [12., 0., 0.],
        scale(rotated([1., 0., 0.], turn.to_radians()), 14.),
    );
    let points = [[0.; 3], [12., 0., 0.], end]
        .into_iter()
        .map(|p| add(p, shift))
        .collect();
    SpatialEdge {
        traffic_edge_id: "test".into(),
        centerline: Centerline { points },
        source_end_before_weld: None,
    }
}

#[test]
fn shifted_and_reversed_source_bends_keep_both_welds_and_station_fit() {
    for (turn, shift, reverse) in [(14., [0.; 3], false), (-17., [125., 2., -83.], true)] {
        let mut edge = road(turn, shift);
        if reverse {
            edge.centerline.points.reverse();
        }
        let p = &edge.centerline.points;
        let clamps = [
            Some(normalized(sub(p[1], p[0]))),
            Some(normalized(sub(p[2], p[1]))),
        ];
        let run = || {
            let mut budget = Budget::default();
            let mut pool = Vec::new();
            let direction = GeometryDirectionProfile::Balanced2Deg;
            let mode = SearchMode::original(direction, &budget);
            let placed = (Placement::ANYWHERE, direction);
            fill(&edge, clamps, p, &mut budget, &mut pool, placed, mode);
            finish(pool)
                .into_iter()
                .map(|c| {
                    let vertices = line_points(&c.repaired.program).unwrap();
                    assert_eq!(vertices.first(), p.first());
                    assert_eq!(vertices.last(), p.last());
                    assert!(
                        c.observation
                            .candidate_fit_m
                            .within(c.observation.reference_fit_m)
                    );
                    assert!(
                        c.observation
                            .authored_fit_m
                            .unwrap()
                            .within(c.observation.reference_fit_m)
                    );
                    assert!(matches!(
                        c.observation.method,
                        Some(RecoveryMethod::ExternalSourceCorners(_))
                    ));
                    let error = station::error(&vertices, p, &mut Budget::default())
                        .unwrap()
                        .unwrap();
                    assert!(error <= 0.05);
                    vertices
                })
                .collect::<Vec<_>>()
        };
        let first = run();
        assert!(!first.is_empty());
        assert!(first.len() <= POOL);
        assert_eq!(first, run());
    }
}

#[test]
fn stopped_search_reserves_qualification_and_rejects_an_infeasible_reversal() {
    let mut budget = Budget::default();
    budget
        .take(Resource::Sampling, Resource::Sampling.limit() - 10)
        .unwrap();
    let mut local = budget.corner_allowance();
    local.take(&mut budget, "corner test", [1, 7, 2]).unwrap();
    assert!(local.take(&mut budget, "corner test", [1, 1, 2]).is_none());
    assert!(budget.stopped.is_none());
    assert!(budget.reported_stop().is_some());
    assert!(budget.take(Resource::Sampling, 3).is_some());
    let edge = road(179., [0.; 3]);
    let mut pool = vec![];
    let mut budget = Budget::default();
    let mode = SearchMode::original(GeometryDirectionProfile::Balanced2Deg, &budget);
    fill(
        &edge,
        [None, None],
        &edge.centerline.points,
        &mut budget,
        &mut pool,
        (Placement::ANYWHERE, GeometryDirectionProfile::Balanced2Deg),
        mode,
    );
    assert!(pool.is_empty());
}

#[test]
fn station_scoring_uses_the_same_deduplicated_pre_weld_polyline_as_qualification() {
    let mut edge = road(0., [0.; 3]);
    edge.centerline.points = vec![[0., 0., 0.], [8., 0., 0.], [8.015, 0., 0.006]];
    let program = [edge.centerline.points[0], edge.centerline.points[2]];
    for original_end in [[8., 0., 0.], [8.012, 0., 0.004]] {
        edge.source_end_before_weld = Some(original_end);
        let declared = search::station_source(&edge).unwrap();
        assert_eq!(*declared.last().unwrap(), original_end);
        assert_eq!(
            declared.len(),
            if original_end == edge.centerline.points[1] {
                2
            } else {
                3
            }
        );
        let reference = evaluate::Reference::new(&declared).unwrap();
        let score = evaluate::score(
            &program,
            &mut vec![],
            &reference,
            [None; 2],
            Limits::new(GeometryDirectionProfile::Balanced2Deg),
        )
        .unwrap();
        assert!(score.eligible);
        let check = station::error(&program, &declared, &mut Budget::default())
            .unwrap()
            .unwrap();
        assert!((check - score.station_m).abs() < 1e-12);
    }
    edge.centerline.points.truncate(2);
    edge.source_end_before_weld = Some(edge.centerline.points[0]);
    assert!(search::station_source(&edge).is_none());
}

#[test]
fn scoring_matches_the_compiler_arithmetic_on_both_sides_of_the_chord_floor() {
    let cases = [
        (
            [
                [0.042158905416727066, 0., 0.03964537754654884],
                [0.11157378554344177, 0., -0.03233777731657028],
            ],
            true,
        ),
        (
            [
                [0.009431052021682262, 0., -0.004061749204993248],
                [0.09242647886276245, 0., -0.05984489619731903],
            ],
            false,
        ),
    ];
    let limits = Limits::new(GeometryDirectionProfile::Balanced2Deg);
    for (points, expected) in cases {
        let reference = evaluate::Reference::new(&points).unwrap();
        assert_ne!(
            length(sub(points[1], points[0])) > limits.min_chord_m,
            expected
        );
        assert_eq!(
            quantized_chord_meters(quantize_vec3(points[0]), quantize_vec3(points[1]))
                > QUANTIZED_MIN_SEGMENT_METERS,
            expected
        );
        assert_eq!(
            evaluate::score(&points, &mut vec![], &reference, [None; 2], limits)
                .unwrap()
                .eligible,
            expected
        );
    }
}

#[test]
fn an_unsettled_replacement_never_displaces_a_settled_candidate() {
    let direction = GeometryDirectionProfile::Compact5Deg;
    let line = |stops: &[f64]| -> Vec<Vec3> { stops.iter().map(|&x| [x, 0., 0.]).collect() };
    let edge = SpatialEdge {
        traffic_edge_id: "straight".into(),
        centerline: Centerline {
            points: line(&[0., 8.]),
        },
        source_end_before_weld: None,
    };
    let source = &edge.centerline.points;
    let clamps = [Some([1., 0., 0.]); 2];
    // 到达 4 m 的切点离两侧折点都不到 100 mm。原候选把站位设为折点后合格。
    let cut = Placement {
        locate: &|_| Some(vec![4.]),
        stations: &|_| Some(vec![4.]),
    };
    let original = || {
        let mut budget = Budget::default();
        let reference = reference(source, clamps, &mut budget).unwrap();
        let shape = seed(line(&[0., 3.94, 4.041, 4.142, 8.]));
        let placed = (cut, direction);
        qualify(
            &shape,
            source,
            clamps,
            &reference,
            &mut budget,
            placed,
            (direction, None),
        )
        .unwrap()
    };
    let program = |candidate: &Candidate| line_points(&candidate.repaired.program).unwrap();
    let settled = program(original().settled.as_ref().unwrap());
    assert_eq!(settled, line(&[0., 4., 4.142, 8.]));

    // 采样只剩 `left` 时，用避开切点的点列替换原候选。返回替换后的唯一一项、
    // 取得单边资格的替代项数、是否停止和用掉的采样。
    let run = |locate: &dyn Fn(&RepairedCurve) -> Option<Vec<f64>>,
               stations: &dyn Fn(&re::RoadEditingCurveProgram) -> Option<Vec<f64>>,
               left: usize| {
        let located = std::cell::Cell::new(0);
        let counted = |curve: &RepairedCurve| {
            located.set(located.get() + 1);
            locate(curve)
        };
        let placement = Placement {
            locate: &counted,
            stations,
        };
        let mut budget = Budget::default();
        let sampling = Resource::Sampling;
        budget.take(sampling, sampling.limit() - left).unwrap();
        let mode = SearchMode::with_arrivals(std::iter::once(0.5), &mut budget);
        let mut pool = vec![original()];
        fill(
            &edge,
            clamps,
            source,
            &mut budget,
            &mut pool,
            (placement, direction),
            mode,
        );
        let pool = finish(pool);
        assert_eq!(pool.len(), 1, "{left}");
        let used = left - budget.remaining(sampling);
        (
            program(&pool[0]),
            located.get(),
            budget.stopped.is_some(),
            used,
        )
    };

    // 替代项的切点离车道起点 50 mm，不能定稿：逐项试过之后仍是原候选。
    let full = Resource::Sampling.limit();
    let short = || Some(vec![0.05]);
    let (kept, located, stopped, _) = run(&|_| short(), &|_| short(), full);
    assert_eq!((kept, stopped), (settled.clone(), false));
    assert!(located > 1);

    // 替代项也要把站位设为折点：额度足够时替换原候选，停在中途任何一次扣费时保留原候选。
    let target = std::cell::Cell::new(0.);
    let beside_a_knot = |curve: &RepairedCurve| {
        target.set(line_points(&curve.program)?[1][0] + 0.05);
        Some(vec![target.get()])
    };
    let same = |_: &re::RoadEditingCurveProgram| Some(vec![target.get()]);
    let (replaced, _, stopped, mut left) = run(&beside_a_knot, &same, full);
    assert!(replaced != settled && !stopped);
    let mut interrupted = 0;
    while left > 1 {
        let (kept, located, stopped, used) = run(&beside_a_knot, &same, left - 1);
        assert_eq!(kept, settled, "{left}");
        // 替代项已取得单边资格，停在定稿当中。
        interrupted += usize::from(located > 0 && stopped);
        left = used;
    }
    assert!(interrupted > 0);
}

fn seed(points: Path) -> search::Shape {
    search::Shape {
        points,
        method: RecoveryMethod::ExternalSourceCorners(Parameters {
            turn_step_degrees: 4.8,
            chord_m: 0.101,
            ends: Ends::Gradual,
            initial_offset_depth_ratio: 0.,
            evaluation: 1,
            centered_steps: false,
            arrival_adjustment: None,
        }),
        station_error_m: 0.,
    }
}

#[test]
fn expensive_neighbor_probes_leave_screened_shapes_for_review() {
    let edge = road(90., [0.; 3]);
    let source = &edge.centerline.points;
    let clamps = [
        Some(normalized(sub(source[1], source[0]))),
        Some(normalized(sub(source[2], source[1]))),
    ];
    let fixed = SpatialEdge {
        traffic_edge_id: "distant neighbor".into(),
        centerline: Centerline {
            points: vec![[0., 0., -20.], [250., 0., -20.]],
        },
        source_end_before_weld: None,
    };
    let program = re::RoadEditingCurveProgram::try_new(
        point3(fixed.centerline.points[0]).unwrap(),
        (1..=2_000)
            .map(|i| {
                let p = point3([f64::from(i) * 0.125, 0., -20.]).unwrap();
                re::RoadEditingCurveSegment::line(p)
            })
            .collect(),
    )
    .unwrap();
    let neighbor = || Neighbor::new(&fixed, &program, 3.2, std::iter::empty());
    let run = |neighbor: &dyn Fn() -> Option<Neighbor>| {
        let mut budget = Budget::default();
        budget
            .take(Resource::Sampling, Resource::Sampling.limit() - 70_000)
            .unwrap();
        let mut mode = SearchMode::original(GeometryDirectionProfile::Compact5Deg, &budget);
        mode.shape_recovery = Some(ShapeRecovery {
            anchors: &[],
            neighbor,
        });
        let mut pool = Vec::new();
        fill(
            &edge,
            clamps,
            source,
            &mut budget,
            &mut pool,
            (Placement::ANYWHERE, GeometryDirectionProfile::Compact5Deg),
            mode,
        );
        (finish(pool), budget.stopped)
    };

    let (baseline, stop) = run(&|| None);
    assert_eq!(baseline.len(), 1, "{stop:?}");
    let visited = std::cell::Cell::new(false);
    let (pool, stop) = run(&|| {
        visited.set(true);
        neighbor()
    });
    assert!(visited.get());
    assert!(stop.is_none(), "{stop:?}");
    assert_eq!(pool.len(), baseline.len());
    assert_eq!(pool[0].repaired.program, baseline[0].repaired.program);
}

#[test]
fn continuous_proof_pays_for_anchors_without_a_second_station_mapping() {
    let source = [[0., 0., 0.], [12., 0., 0.]];
    let direction = GeometryDirectionProfile::Compact5Deg;
    let clamps = [Some([1., 0., 0.]); 2];
    let mut budget = Budget::default();
    let reference = reference(&source, clamps, &mut budget).unwrap();
    let proof = shape_proof(&source, &source, &[[0.5; 2]], direction, &mut budget).unwrap();
    for (deviation, expected) in [(None, false), (Some(proof), true)] {
        let result = qualify(
            &seed(source.to_vec()),
            &source,
            clamps,
            &reference,
            &mut budget,
            (Placement::NOWHERE, direction),
            (direction, deviation),
        );
        assert_eq!(result.is_some(), expected);
        assert_eq!(budget.stage == stage::STATION_MAPPING, !expected);
    }
}

#[test]
fn separation_requires_every_deferred_shape_to_intrude_and_keeps_ends() {
    let source = [[0., 0., 0.], [24., 0., 0.]];
    let spatial = SpatialEdge {
        traffic_edge_id: "opposite".into(),
        centerline: Centerline {
            points: vec![[24., 0., 3.3], [0., 0., 3.3]],
        },
        source_end_before_weld: None,
    };
    let fixed = &spatial.centerline.points;
    let program = repair_curve(fixed, Corners::Rounded, None, None, None, None).unwrap();
    let at = |u| Neighbor::new(&spatial, &program.program, 3.2, std::iter::once(u)).unwrap();
    let neighbor = || at(0.25);
    let close = vec![source[0], [12., 0., 0.22], source[1]];
    let alternatives = [seed(close.clone()), seed(source.to_vec())];
    assert!(
        lateral::adjust(
            &source,
            &alternatives,
            neighbor(),
            &mut Budget::default(),
            lateral::Reserve::default(),
        )
        .is_none()
    );
    let pool = [seed(close.clone())];
    // 固定邻边切口距起点仅 24 mm，不能用未切分的整边代替。
    assert!(
        lateral::adjust(
            &source,
            &pool,
            at(0.001),
            &mut Budget::default(),
            lateral::Reserve::default(),
        )
        .is_none()
    );
    let mut budget = Budget::default();
    let adjusted = lateral::adjust(
        &source,
        &pool,
        neighbor(),
        &mut budget,
        lateral::Reserve::default(),
    )
    .unwrap();
    let p = &adjusted.points;
    assert_eq!(p[0], source[0]);
    assert_eq!(*p.last().unwrap(), source[1]);
    assert!(matches!(
        adjusted.method,
        RecoveryMethod::ExternalClearance(_)
    ));
    assert!(
        shape_proof(
            p,
            &source,
            &[],
            GeometryDirectionProfile::Compact5Deg,
            &mut budget
        )
        .is_some()
    );

    use crate::output::proximity::{self, Lane};
    let reference = Lane {
        source: fixed,
        published: fixed,
        width_m: 3.2,
    };
    let check = |points: &[Vec3]| {
        let published: Vec<_> = points.iter().copied().map(shapes::quant).collect();
        proximity::pair(
            Lane {
                source: &source,
                published: &published,
                width_m: 3.2,
            },
            reference,
            &mut 10_000,
        )
    };
    assert!(check(&close).is_err());
    assert!(check(p).unwrap().published_clearance_m > 0.);
}
