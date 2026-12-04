use super::*;

const POINTS: [Vec3; 5] = [
    [-241.69, 0., 3343.35],
    [-240.68, 0., 3340.68],
    [-240.83, 0., 3339.38],
    [-242.15, 0., 3339.42],
    [-244.63, 0., 3340.82],
];

fn clamps() -> [Option<Vec3>; 2] {
    [
        unit([0.404852841, 0., -0.914381855]),
        unit([-0.841185896, 0., 0.540746049]),
    ]
}

#[test]
fn a_disproved_last_slot_can_qualify_one_strict_arc() {
    let profile = GeometryDirectionProfile::Compact5Deg;
    let pick = |shape| {
        internal_candidates(&POINTS, clamps(), profile, shape, || Some(3.2))
            .unwrap()
            .remove(0)
    };
    let selected = pick(false);
    assert_eq!(pick(true).observation, selected.observation);
    let obs = &selected.observation;
    assert!(matches!(obs.method, Some(RecoveryMethod::ApexTurn(_))));
    assert!(obs.source_deviation.is_none());
    assert!(
        obs.shape_budget_stop
            .as_deref()
            .unwrap()
            .contains("shared-turn window")
    );
    assert!(obs.authored_fit_m.unwrap().within(obs.reference_fit_m));
    assert!(obs.candidate_fit_m.within(obs.reference_fit_m));
    // 同一预算中途停止时，已经发射的最佳弧线仍可进入最后一次复核。
    let mut work = SearchBudget {
        partitions: Units(80),
        sampling: Units(100_000_000),
        fit: Units(100_000_000),
    };
    let mut best = None;
    let apex = Apex::new(&POINTS, clamps(), || Some(3.2)).unwrap();
    let stop = apex
        .search(&POINTS, obs.reference_fit_m, &mut work, &mut best)
        .unwrap_err();
    assert!(stop.to_string().contains("partitions"));
    assert!(best.is_some());
    let path = line_points(&selected.repaired.program).unwrap();
    assert_eq!(path.first(), POINTS.first());
    assert_eq!(path.last(), POINTS.last());
}

#[test]
fn an_eligible_source_keeps_all_original_candidates() {
    assert!(Apex::new(&POINTS, clamps(), || None).is_none());
    assert!(Apex::new(&POINTS, clamps(), || Some(0.5)).is_none());
    let pick = |width| {
        internal_candidates(
            &POINTS,
            clamps(),
            GeometryDirectionProfile::Compact5Deg,
            true,
            || width,
        )
        .unwrap()
        .into_iter()
        .map(|c| c.observation)
        .collect::<Vec<_>>()
    };
    let old = pick(None);
    assert_eq!(old.len(), POOL);
    assert!(old.iter().all(|o| o.source_deviation.is_some()));
    assert_eq!(pick(Some(0.5)), old);
}

#[test]
fn exact_boundaries_and_budget_do_not_disprove_the_last_slot() {
    let axis = [0., 1., 2., 3., 4.].map(|x| [x, 0., 0.]);
    let mut tipped = axis;
    tipped[2][2] = 0.25;
    let fit = quality::Fit {
        curve_to_source_estimate_m: 0.25,
        source_to_curve_estimate_m: 0.25,
    };
    for (points, source) in [(axis, tipped), (tipped, axis)] {
        assert_eq!(excludes(&points, &source, fit, &mut Units(0)), None);
        assert_eq!(
            excludes(&points, &source, fit, &mut Units(300)),
            Some(false)
        );
        let tighter = quality::Fit {
            curve_to_source_estimate_m: 0.25_f64.next_down(),
            source_to_curve_estimate_m: 0.25_f64.next_down(),
        };
        assert_eq!(
            excludes(&points, &source, tighter, &mut Units(300)),
            Some(true)
        );
        let dense =
            quality::review_fit(&line_controls(&points), &source, &mut Units(8_448 * 16)).unwrap();
        assert!(!dense.within(tighter));
    }
}
