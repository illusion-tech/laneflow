use super::*;

fn budget(partitions: u64) -> SearchBudget {
    SearchBudget {
        partitions: Units(partitions),
        sampling: Units(32_000_000),
        fit: Units(32_000_000),
    }
}

#[test]
fn both_grids_recover_fixed_welds_under_the_original_bidirectional_fit() {
    let examples = [
        (
            [
                [-2456.22, 2451.49],
                [-2455.75, 2452.74],
                [-2454.92, 2453.58],
                [-2453.72, 2454.01],
                [-2452.15, 2454.03],
            ],
            [
                [0.2317468979195366, 0., 0.9727761177705133],
                [0.993937202049494, 0., -0.109949253667423],
            ],
            Grid::Fixed,
        ),
        (
            [
                [-5359.87, 922.62],
                [-5359.41, 922.88],
                [-5359.12, 923.09],
                [-5358.86, 923.34],
                [-5358.52, 923.73],
            ],
            [
                [0.8716103010695151, 0., 0.490199431935115],
                [0.6513205691945101, 0., 0.7588026859099402],
            ],
            Grid::Adaptive,
        ),
    ];
    for (points, ends, grid) in examples {
        let source = points.map(|[x, z]| [x, 2., z]);
        let clamps = ends.map(Some);
        assert!(short_candidates(&source, clamps, true).unwrap().is_empty());
        let pool = candidates(&source, clamps).unwrap();
        let winner = pool.first().unwrap();
        let Some(RecoveryMethod::RankedTurn(parameters)) = winner.observation.method else {
            panic!("预期按规范弦约束排序的支撑线候选");
        };
        assert_eq!(parameters.grid, grid);
        assert!(parameters.metric_coordinates);
        let actual = line_points(&winner.repaired.program).unwrap();
        assert_eq!(actual.first(), source.first());
        assert_eq!(actual.last(), source.last());
        let reference = winner.observation.reference_fit_m;
        assert!(winner.observation.candidate_fit_m.within(reference));
        assert!(winner.observation.authored_fit_m.unwrap().within(reference));
    }
}

#[test]
fn depleted_enumeration_still_qualifies_retained_programs_in_remaining_domains() {
    let source = [[0., 0., 0.], [4., 0., 0.], [4., 0., 4.]];
    let ends = [Some([1., 0., 0.]), Some([0., 0., 1.])];
    let fit = quality::Fit {
        curve_to_source_estimate_m: 1.5,
        source_to_curve_estimate_m: 1.5,
    };
    let mut zero = budget(0);
    let mut pool = ProposalPool::default();
    let stop = search(&source, ends, 8., fit, &mut zero, &mut pool).unwrap();
    assert_eq!(
        stop.model_fault().map(|(fault, _)| fault),
        Some(crate::ModelFault::BudgetPartitions),
        "{stop}"
    );
    assert_eq!(zero.sampling.0, 32_000_000);
    assert_eq!(zero.fit.0, 32_000_000);
    assert!(pool.programs.is_empty());
    let mut first = budget(Grid::Fixed.size() as u64);
    let stop = search(&source, ends, 8., fit, &mut first, &mut pool).unwrap();
    assert_eq!(
        stop.model_fault().map(|(fault, _)| fault),
        Some(crate::ModelFault::BudgetPartitions),
        "{stop}"
    );
    assert!(!pool.programs.is_empty());
    assert_eq!(first.partitions.0, 0);
}

#[test]
fn a_closed_turn_requires_both_source_fit_and_work_for_qualification() {
    let source = [[0., 0., 0.], [4., 0., 0.], [4., 0., 4.]];
    let ends = [Some([1., 0., 0.]), Some([0., 0., 1.])];
    let generous = quality::Fit {
        curve_to_source_estimate_m: 1.5,
        source_to_curve_estimate_m: 1.5,
    };
    let mut pool = ProposalPool::default();
    for (samples, distances, domain) in [
        (0, 32_000_000, crate::ModelFault::BudgetSampling),
        (32_000_000, 0, crate::ModelFault::BudgetSourceFit),
    ] {
        let mut work = budget(320);
        work.sampling.0 = samples;
        work.fit.0 = distances;
        let stop = search(&source, ends, 8., generous, &mut work, &mut pool).unwrap();
        assert_eq!(
            stop.model_fault().map(|(fault, _)| fault),
            Some(domain),
            "{stop}"
        );
        assert!(pool.programs.is_empty());
    }
    let mut work = budget(320);
    let tight = quality::Fit {
        curve_to_source_estimate_m: 0.001,
        source_to_curve_estimate_m: 0.001,
    };
    search(&source, ends, 8., tight, &mut work, &mut pool);
    assert_eq!(work.partitions.0, 0);
    assert!(pool.programs.is_empty());
}
