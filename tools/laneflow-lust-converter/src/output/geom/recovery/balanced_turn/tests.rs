use super::*;

const SOURCE: [Vec3; 5] = [
    [3932.84, 0., 2286.61],
    [3932.82, 0., 2286.43],
    [3932.79, 0., 2286.31],
    [3932.73, 0., 2286.19],
    [3932.64, 0., 2286.03],
];
fn clamps() -> [Option<Vec3>; 2] {
    [
        unit([-0.123936, 0., -0.992290]),
        unit([-0.495101, 0., -0.868835]),
    ]
}

#[test]
fn six_chords_require_explicit_fit_and_single_edge_eligibility() {
    for (recover, eligible) in [(true, false), (false, true)] {
        assert!(
            internal_candidates(
                &SOURCE,
                clamps(),
                PROFILE,
                recover.then_some([false; 2]),
                || eligible,
                &mut None
            )
            .unwrap()
            .is_empty()
        );
    }
    let result = internal_candidates(
        &SOURCE,
        clamps(),
        PROFILE,
        Some([false; 2]),
        || true,
        &mut None,
    )
    .unwrap();
    let c = result.first().expect("six legal chords");
    assert!(matches!(
        c.observation.method,
        Some(RecoveryMethod::BalancedTurn(_))
    ));
    let deviation = c.observation.source_deviation.as_ref().unwrap();
    assert!(deviation.upper_m < 0.02);
    let authored = line_points(&c.repaired.program).unwrap();
    assert_eq!(authored.len(), 7);
    assert_eq!(authored.first(), SOURCE.first());
    assert_eq!(authored.last(), SOURCE.last());
    let quantized = authored
        .iter()
        .map(|&p| quantize_vec3(p).map(f64::from))
        .collect::<Vec<_>>();
    for path in [&authored, &quantized] {
        assert!(path.windows(2).all(|w| norm(sub(w[1], w[0])) > 0.100));
        assert!(path.windows(3).all(|w| re::accepts_line_join(
            PROFILE,
            sub(w[1], w[0]),
            sub(w[2], w[1])
        )));
        let heads = [sub(path[1], path[0]), sub(path[6], path[5])];
        for (d, c) in heads.into_iter().zip(clamps()) {
            assert!(angle_rad(unit(d).unwrap(), c.unwrap()).to_degrees() <= END_CLAMP_DEGREES);
        }
    }
    let balanced = GeometryDirectionProfile::Balanced2Deg;
    assert!(
        internal_candidates(
            &SOURCE,
            clamps(),
            balanced,
            Some([false; 2]),
            || panic!("compact only"),
            &mut None
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn strict_fit_is_possible_for_a_turn_with_heading_reversals() {
    let points = [
        [765.48, 0., -1580.66],
        [766.12, 0., -1579.4],
        [766.75, 0., -1578.65],
        [767.45, 0., -1577.93],
        [768.3, 0., -1576.78],
    ];
    let ends = [
        unit([0.517465205, 0., 0.855704249]),
        unit([0.530256594, 0., 0.847837216]),
    ];
    let pick = |relaxed: bool| {
        internal_candidates(
            &points,
            ends,
            PROFILE,
            relaxed.then_some([false; 2]),
            || true,
            &mut None,
        )
        .unwrap()
        .remove(0)
    };
    let obs = pick(false).observation;
    assert_eq!(pick(true).observation, obs);
    assert!(matches!(obs.method, Some(RecoveryMethod::BalancedTurn(_))));
    assert!(obs.source_deviation.is_none());
    assert!(obs.authored_fit_m.unwrap().within(obs.reference_fit_m));
    assert!(obs.candidate_fit_m.within(obs.reference_fit_m));
}

#[test]
fn original_winners_bypass_the_new_search() {
    let points = [[0., 1., 0.], [4.4, 1., 0.36], [4.6, 1., 0.45]];
    let ends = [0.9_f64, 25.5].map(|d| {
        let (z, x) = d.to_radians().sin_cos();
        Some([x, 0., z])
    });
    let pool = internal_candidates(
        &points,
        ends,
        PROFILE,
        Some([false; 2]),
        || panic!("old winner"),
        &mut None,
    )
    .unwrap();
    assert!(matches!(
        pool[0].observation.method,
        Some(RecoveryMethod::HeadingChain(_))
    ));
    let points = [
        [1153.69, 0., 3072.14],
        [1152.44, 0., 3071.79],
        [1151.69, 0., 3070.87],
    ];
    let ends = [
        unit([-0.995139935, 0., 0.098470853]),
        unit([-0.636031681, 0., -0.771662945]),
    ];
    let pool = internal_candidates(
        &points,
        ends,
        PROFILE,
        Some([false; 2]),
        || panic!("old opt-in winner"),
        &mut None,
    )
    .unwrap();
    assert!(pool[0].observation.source_deviation.is_some());
}

#[test]
fn extra_length_in_the_middle_closes_an_asymmetric_turn() {
    let points = [
        [1036.07, 0., -840.68],
        [1037.26, 0., -841.09],
        [1038.1, 0., -840.97],
    ];
    let ends = [
        unit([0.644511171, 0., -0.764594893]),
        unit([0.990874492, 0., 0.134787763]),
    ];
    let pool =
        internal_candidates(&points, ends, PROFILE, Some([false; 2]), || true, &mut None).unwrap();
    let obs = &pool.first().unwrap().observation;
    assert!(matches!(
        obs.method,
        Some(RecoveryMethod::BalancedTurn(Parameters {
            placement: Placement::ExtendMiddle(_),
            ..
        }))
    ));
    assert!(obs.source_deviation.as_ref().unwrap().upper_m < 0.20);
}

#[test]
fn balance_spends_only_the_remaining_partition_sample_and_fit_allowances() {
    for (partitions, sampling, fit, reason) in [
        (0, 32000000, 32000000, crate::ModelFault::BudgetPartitions),
        (400, 0, 32000000, crate::ModelFault::BudgetSampling),
        (400, 32000000, 0, crate::ModelFault::BudgetSourceFit),
    ] {
        let mut budget = SearchBudget {
            partitions: Units(partitions),
            sampling: Units(sampling),
            fit: Units(fit),
        };
        let e = search(&SOURCE, clamps(), &mut budget, &mut ProposalPool::default()).unwrap_err();
        assert_eq!(e.model_fault().map(|(fault, _)| fault), Some(reason), "{e}");
    }
}

#[test]
fn partition_stop_preserves_the_retained_pool_and_remaining_review_slots() {
    let points = [
        [765.48, 0., -1580.66],
        [766.12, 0., -1579.4],
        [766.75, 0., -1578.65],
        [767.45, 0., -1577.93],
        [768.3, 0., -1576.78],
    ];
    let ends = [
        unit([0.517465205, 0., 0.855704249]),
        unit([0.530256594, 0., 0.847837216]),
    ];
    let (spans, reference) = short_reference(&points, ends, true).unwrap().unwrap();
    let mut review = review::Review::new(
        &points,
        &reference,
        length_estimates(&reference),
        &spans,
        false,
        POOL,
    );
    let mut budget = SearchBudget {
        partitions: Units(0),
        sampling: Units(32_000_000),
        fit: Units(32_000_000),
    };
    let reason = "budget_stopped: partitions";
    let error = balanced_candidates(&points, ends, &mut budget, &mut review, false).unwrap_err();
    assert_eq!(
        error.model_fault().map(|(fault, _)| fault),
        Some(crate::ModelFault::BudgetPartitions),
        "{error}"
    );
    // 第 300 次划分失败时前八项已有资格。沿用此前未花费的复核名额。
    budget.partitions = Units(299);
    let items = balanced_candidates(&points, ends, &mut budget, &mut review, false).unwrap();
    assert_eq!(budget.partitions.0, 0);
    assert_eq!(items.len(), POOL);
    assert!(!review.has_slots());
    for item in items {
        let obs = item.observation;
        assert!(obs.shape_budget_stop.unwrap().contains(reason));
        assert!(obs.source_deviation.is_none());
        assert!(obs.candidate_fit_m.within(obs.reference_fit_m));
        assert!(obs.authored_fit_m.unwrap().within(obs.reference_fit_m));
    }
}
