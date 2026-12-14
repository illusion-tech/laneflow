use super::*;

const SOURCE: [Vec3; 5] = [
    [1128.28, 0., -737.84],
    [1132.23, 0., -735.82],
    [1134.98, 0., -734.15],
    [1136.54, 0., -732.82],
    [1136.91, 0., -731.83],
];
const CLAMPS: [Option<Vec3>; 2] = [
    Some([0.9135743760274214, 0., 0.40667168510496016]),
    Some([-0.11855560102594553, 0., 0.9929474152569092]),
];
fn original() -> (Vec<Candidate>, EndpointRetry) {
    let mut retries = None;
    let pool = internal_candidates(
        &SOURCE,
        CLAMPS,
        GeometryDirectionProfile::Compact5Deg,
        Some([false; 2]),
        || true,
        &mut retries,
    )
    .unwrap();
    assert!(
        pool.iter()
            .all(|c| matches!(c.observation.method, Some(RecoveryMethod::HeadingChain(_))))
    );
    (pool, retries.unwrap())
}
#[test]
fn split_can_retain_side_order_without_moving_fixed_sibling() {
    let (pool, retries) = original();
    let (items, stop) = retries.candidates(&SOURCE, CLAMPS, [true, false], &pool);
    assert!(stop.is_none());
    assert_eq!(items.len(), 1);
    assert!(pool.len() + items.len() <= POOL);
    let extra = &items[0];
    assert!(extra.observation.source_deviation.is_some());
    let Some(RecoveryMethod::HeadingEndpoint {
        seed,
        side: 0,
        degrees,
    }) = extra.observation.method
    else {
        panic!()
    };
    assert!(degrees > 0.89 && degrees < END_CLAMP_DEGREES);
    let prev = pool
        .iter()
        .find(|c| c.observation.method == Some(RecoveryMethod::HeadingChain(seed)))
        .unwrap();
    let points = |c: &Candidate| {
        line_points(&c.repaired.program)
            .unwrap()
            .into_iter()
            .map(|p| quantize_vec3(p).map(f64::from))
            .collect::<Vec<_>>()
    };
    let (before, after) = (points(prev), points(extra));
    assert_eq!(before[0], after[0]);
    assert_eq!(before[2..], after[2..]);
    let sibling = [1128.6397705078125, 0., -737.6732788085938];
    let at = |v: Vec3| bearing(sub(v, after[0]));
    assert!(at(before[1]) < at(sibling) && at(sibling) < at(after[1]));

    assert_eq!(
        extra.observation.shape_budget_stop,
        prev.observation.shape_budget_stop
    );
}

#[test]
fn disabled_or_exhausted_endpoint_does_not_gain_fresh_credit() {
    let (pool, mut retry) = original();
    retry.search.partitions = Units(0);
    let (items, stop) = retry.candidates(&SOURCE, CLAMPS, [true, false], &pool);
    assert!(items.is_empty());
    assert_eq!(
        stop.unwrap().model_fault().map(|(fault, _)| fault),
        Some(crate::ModelFault::BudgetPartitions)
    );

    let (pool, mut retry) = original();
    retry.search.sampling = Units(0);
    let (items, stop) = retry.candidates(&SOURCE, CLAMPS, [false; 2], &pool);
    assert!(items.is_empty() && stop.is_none());
}

#[test]
fn limit_applies_before_and_after_rounding() {
    let p = |x| [x, 0., 0.];
    assert!(within_shift(p(4096.), p(4096.0049)));
    assert!(!within_shift(p(4096.), p(4096.00501)));
    assert!(!within_shift(p(4096.00023), p(4096.00517)));
    assert!(!within_shift(p(4096.), p(4096.00001)));
}

#[test]
fn last_review_slot_preserves_candidate_and_both_stop_reasons() {
    let (pool, mut retry) = original();
    retry.balance.remaining = 1;
    let (items, stop) = retry.candidates(&SOURCE, CLAMPS, [true, true], &pool);
    assert_eq!(items.len(), 1);
    let stop = stop.unwrap();
    assert_eq!(
        stop.model_fault().map(|(fault, _)| fault),
        Some(crate::ModelFault::ReviewBudgetCandidateSlots)
    );
    let Some(RecoveryMethod::HeadingEndpoint { seed, .. }) = items[0].observation.method else {
        panic!()
    };
    let before = pool
        .iter()
        .find(|c| c.observation.method == Some(RecoveryMethod::HeadingChain(seed)))
        .and_then(|c| c.observation.shape_budget_stop.as_ref())
        .expect("the seed already carries a stop reason");
    assert_eq!(
        items[0].observation.shape_budget_stop,
        Some(format!("{before} / {stop}"))
    );
}
