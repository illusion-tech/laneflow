use super::*;
use crate::output::model::Centerline;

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
            fill(
                &edge,
                clamps,
                p,
                &mut budget,
                &mut pool,
                &|_| true,
                GeometryDirectionProfile::Balanced2Deg,
            );
            pool.into_iter()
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
    fill(
        &edge,
        [None, None],
        &edge.centerline.points,
        &mut Budget::default(),
        &mut pool,
        &|_| true,
        GeometryDirectionProfile::Balanced2Deg,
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
