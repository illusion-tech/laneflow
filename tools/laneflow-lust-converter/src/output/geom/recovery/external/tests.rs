use super::*;
use crate::output::model::Centerline;

fn road(y: f64) -> (SpatialEdge, [Option<Vec3>; 2]) {
    let points = vec![
        [-403.68, y, 1225.67],
        [-412.03, y, 1244.66],
        [-420.81, y, 1272.72],
        [-420.81, y, 1274.99],
    ];
    (
        SpatialEdge {
            traffic_edge_id: "example".into(),
            centerline: Centerline { points },
            source_end_before_weld: None,
        },
        [
            Some([-0.39327161562407614, 0., 0.9194223383975555]),
            Some([0.002447530454750493, 0., 0.999997004792851]),
        ],
    )
}

#[test]
fn fillet_keeps_fixed_endpoints_source_fit_and_stations() {
    let (edge, clamps) = road(0.);
    assert!(repair_curve(&edge.centerline.points, clamps[0], clamps[1], None, None).is_err());
    let pool = candidates(&edge, clamps, |_| true).unwrap();
    assert_eq!(pool.candidates.len(), 2);
    assert!(pool.stopped.is_none());
    let best = &pool.candidates[0];
    let points = line_points(&best.repaired.program).unwrap();
    assert_eq!(points.len(), 18);
    assert_eq!(points.first(), edge.centerline.points.first());
    assert_eq!(points.last(), edge.centerline.points.last());
    let o = &best.observation;
    assert!(o.authored_fit_m.unwrap().within(o.reference_fit_m));
    assert!(o.candidate_fit_m.within(o.reference_fit_m));
    assert!((o.canonical_arc_m - 52.40785577148199).abs() < 1e-9);
    assert!(
        candidates(&edge, clamps, |_| false)
            .unwrap()
            .candidates
            .is_empty()
    );
    let (elevated, clamps) = road(120.);
    assert!(
        candidates(&elevated, clamps, |_| true)
            .unwrap()
            .candidates
            .iter()
            .any(|c| line_points(&c.repaired.program)
                .unwrap()
                .iter()
                .all(|p| p[1] == 120.))
    );
    assert!(
        candidates(&edge, [Some([0., 1., 0.]), clamps[1]], |_| true)
            .unwrap()
            .candidates
            .is_empty()
    );
}

#[test]
fn exhausted_fit_retains_only_the_fully_checked_prefix() {
    let (edge, clamps) = road(0.);
    let mut budget = Budget::default();
    budget
        .take(Resource::Distance, Resource::Distance.limit() - 320_000)
        .unwrap();
    let mut pool = vec![];
    fill(&edge, clamps, &mut budget, &mut pool, &|_| true);
    assert_eq!(pool.len(), 1);
    let stopped = budget.stopped.unwrap();
    assert!(stopped.to_string().contains("Distance"));
    assert!(budget.take(Resource::Sampling, 1).is_none());
}

#[test]
fn indexed_fit_matches_exhaustive_bidirectional_distance() {
    let source = [[0., 0., 0.], [10., 0., 2.], [12., 0., 9.]];
    let controls = line_controls(&[[0., 0., 0.], [4., 0., 1.], [8., 0., 2.], [11., 0., 8.]]);
    assert_eq!(
        fit::indexed_fit(&controls, &source, &mut Budget::default()),
        quality::fit(&controls, &source, &mut Units(u64::MAX))
    );
}
