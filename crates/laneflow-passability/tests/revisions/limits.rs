use super::*;
use std::num::{NonZeroU64, NonZeroUsize};

#[test]
fn parallel_reuse_rechecks_missing_evidence_and_a_changed_scratch_limit() {
    let first = city(200., 2., true);
    let second = city(260., 2., true);
    let setup = |network, changed| {
        let mut trials = Cases::new(network, &[0., 100., 0., 100., 0., 100., 0.]).trials;
        trials[1].key.load = 2;
        trials[1].limits.scratch_bytes = 0;
        trials[3].key.load = 3;
        if changed {
            trials[3].limits.scratch_bytes = trials[3].strategy.scratch_bytes();
        }
        trials[5].key.load = 4;
        trials[5].limits.rows = 1;
        Cases::from_trials(network, trials)
    };
    let a = setup(&first, false);
    let b = setup(&second, true);
    let ja = a.journeys();
    let jb = b.journeys();
    let pa = a.plan(&ja);
    let pb = b.plan(&jb);
    let stop = Cancellation::default();
    let old = prepare(&first, Request::Full(&pa), RequestLimits::MAX, &stop)
        .unwrap()
        .run(NonZeroUsize::new(4).unwrap())
        .unwrap();
    let base = Some(Baseline {
        network: &first,
        report: &old,
    });
    let req = Request::Full(&pb);
    let cold = analyze(&second, req, &stop).unwrap();
    let expected = analyze_affected(&second, &pb, base, &stop).unwrap();
    let parallel = prepare(&second, req, RequestLimits::MAX, &stop)
        .unwrap()
        .run_affected(base, NonZeroUsize::new(3).unwrap())
        .unwrap();
    assert_eq!(parallel.workers(), 3);
    assert_eq!(parallel.execution(), expected.execution());
    assert_eq!(parallel.entries(), cold.entries());
    assert_eq!(parallel.coverage(), cold.coverage());
    for (i, item) in parallel.execution().iter().enumerate() {
        assert_eq!(parallel.motions(i), cold.motions(i));
        let action = match i {
            1 | 5 => Action::IncompleteEvidence,
            3 => Action::InputChanged,
            _ => Action::Reused { previous: i },
        };
        assert_eq!(item.action, action);
        assert_eq!(
            item.executed_work,
            if i == 3 { cold.entries()[i].work } else { 0 }
        );
    }
    assert!(parallel.execution()[3].executed_work > 0);
    let actual = |r: &Report<'_>| r.execution().iter().map(|x| x.executed_work).sum::<u32>();
    let logical = parallel.entries().iter().map(|x| x.work).sum::<u32>();
    assert_eq!(logical, actual(&cold));
    assert!(actual(&parallel) < logical);
    println!(
        "affected logical={logical} cold={} actual={} reused=4",
        actual(&cold),
        actual(&parallel)
    );
    assert_eq!(
        parallel.assess(&second, req, Condition::BlockOnFailure),
        Ok(Decision::Confirm)
    );

    // 正好能交付报告但没有余量再建比对表时，退回冷算。
    let tight = prepare(&second, req, cold.reservation(), &stop)
        .unwrap()
        .run_affected(base, NonZeroUsize::MAX)
        .unwrap();
    assert_eq!(tight.update(), Update::Full(Fallback::ComparisonLimit));
    assert_eq!(tight.entries(), cold.entries());
    assert_eq!(tight.execution(), cold.execution());
}

#[test]
fn a_filtered_trial_is_validated_without_reserving_its_work_or_scratch() {
    let net = city(200., 2., false);
    let mut trials = Cases::new(&net, &[0., 100.]).trials;
    trials[0].limits.scratch_bytes = trials[0].strategy.scratch_bytes();
    trials[1].key.load = 2;
    let limits = RequestLimits {
        work: u64::from(trials[0].limits.work),
        scratch_bytes: trials[0].limits.scratch_bytes,
        ..RequestLimits::MAX
    };
    let roads = [road_id(&net, 0.)];
    let stop = Cancellation::default();
    for invalid in [false, true] {
        trials[1].limits.scratch_bytes = Limits::MAX.scratch_bytes + u32::from(invalid);
        let c = Cases::from_trials(&net, trials.clone());
        let journeys = c.journeys();
        let plan = c.plan(&journeys);
        let sel = Selection {
            plan: &plan,
            roads: &roads,
            targets: &plan.fleet[..1],
        };
        let prepared = prepare(&net, Request::Selected(&sel), limits, &stop);
        if invalid {
            assert!(matches!(prepared, Err(Error::Budget(Resource::Scratch))));
        } else {
            let r = prepared.unwrap().run(NonZeroUsize::MAX).unwrap();
            assert_eq!(r.workers(), 1);
            assert_eq!(r.reservation().trials, 2);
            assert_eq!(r.reservation().work, limits.work);
            assert_eq!(r.reservation().scratch_bytes, limits.scratch_bytes);
            assert_eq!(r.entries()[0].selected, Verdict::Pass);
        }
    }
}

#[test]
fn exclusions_charge_their_own_rows_and_utf8_bytes_on_the_bound_report() {
    let net = city(200., 2., false);
    let c = Cases::new(&net, &[0.]);
    let journeys = c.journeys();
    let plan = c.plan(&journeys);
    let req = Request::Full(&plan);
    let stop = Cancellation::default();
    let base = prepare(&net, req, RequestLimits::MAX, &stop)
        .unwrap()
        .reservation();
    let reason = "延续段";
    let exact = RequestLimits {
        rows: base.rows + 1,
        bytes: base.bytes + (size_of::<GapExclusion<'_>>() + reason.len()) as u64,
        ..base
    };
    for (limits, expected) in [
        (exact, Ok(Decision::Warn)),
        (
            RequestLimits {
                rows: exact.rows - 1,
                ..exact
            },
            Err(Error::Budget(Resource::Rows)),
        ),
        (
            RequestLimits {
                bytes: exact.bytes - 1,
                ..exact
            },
            Err(Error::Budget(Resource::Bytes)),
        ),
    ] {
        let report = prepare(&net, req, limits, &stop)
            .unwrap()
            .run(NonZeroUsize::MIN)
            .unwrap();
        let row = report.coverage().iter().find(|row| row.is_gap()).unwrap();
        let excluded = [GapExclusion {
            row,
            rule_version: NonZeroU64::MIN,
            reason,
        }];
        for _ in 0..2 {
            let result = report.assess_excluding(&net, req, Condition::BlockOnFailure, &excluded);
            assert_eq!(result.map(|r| r.decision()), expected);
            assert_eq!(report.reservation(), base);
        }
    }
}
