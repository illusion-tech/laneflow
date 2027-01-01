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

#[test]
fn hypothetical_input_is_for_independent_queries_only_even_if_filtered_or_cached() {
    let net = city(200., 2., false);
    let stop = Cancellation::default();
    let original = Cases::new(&net, &[0., 100.]);
    let visits = original.journeys();
    let plan = original.plan(&visits);
    let base = analyze(&net, Request::Full(&plan), &stop).unwrap();
    let mut trials = original.trials.clone();
    trials[1].basis = VehicleBasis::Hypothetical;
    let h = Cases::from_trials(&net, trials);
    let job = Request::Trials(&h.trials);
    let independent = analyze(&net, job, &stop).unwrap();
    assert_eq!(independent.entries()[1].selected, Verdict::Pass);
    assert_eq!(
        independent.assess(&net, job, Condition::RequirePass),
        Ok(Decision::Block)
    );
    let visits = h.journeys();
    let plan = h.plan(&visits);
    let roads = [road_id(&net, 0.)];
    let sel = Selection {
        plan: &plan,
        roads: &roads,
        targets: plan.fleet,
    };
    let err = Error::HypotheticalVehicle(h.trials[1].key);
    for req in [Request::Full(&plan), Request::Selected(&sel)] {
        assert_eq!(analyze(&net, req, &stop).unwrap_err(), err);
    }
    let old = Some(Baseline {
        network: &net,
        report: &base,
    });
    assert_eq!(analyze_affected(&net, &plan, old, &stop).unwrap_err(), err);
}

#[test]
fn cancelled_submission_never_reuses_a_prior_confirmation_or_exclusion() {
    let net = city(200., 2., false);
    let stop = Cancellation::default();
    let cases = Cases::new(&net, &[0.]);
    let visits = cases.journeys();
    let plan = cases.plan(&visits);
    let req = Request::Full(&plan);
    let report = analyze(&net, req, &stop).unwrap();
    let gaps: Vec<_> = report
        .coverage()
        .iter()
        .filter(|r| r.is_gap())
        .map(|row| GapExclusion {
            row,
            rule_version: NonZeroU64::MIN,
            reason: "另案验证",
        })
        .collect();
    assert!(!gaps.is_empty());
    assert_eq!(
        report
            .assess_with(&net, req, Condition::RequirePass, &gaps, &stop)
            .unwrap()
            .decision(),
        Decision::Continue
    );
    assert_eq!(report.confirmations_match(&[], &stop), Ok(true));
    stop.cancel();
    assert_eq!(
        report
            .assess_with(&net, req, Condition::ReportOnly, &gaps, &stop)
            .unwrap_err(),
        Error::Cancelled
    );
    assert_eq!(
        report.confirmations_match(&[], &stop),
        Err(Error::Cancelled)
    );
}

#[test]
fn retaining_spatial_data_and_reusing_a_baseline_preserve_the_whole_evidence() {
    let build = |flag| support::road_with_cuts(0., 0., flag, &[10., 50.], false);
    let first = build(SpatialBuildOption::Omit);
    let second = build(SpatialBuildOption::RetainAvailable);
    assert_eq!(first.network_revision(), second.network_revision());
    assert!(first.spatial().is_none() && second.spatial().is_some());
    let domain = [[0.001; 2], [0.; 2], [0.; 2]];
    let active = ActiveBody {
        model: 2,
        domain,
        entry: domain,
        exit: domain,
        ..support::active()
    };
    fn cases<'a>(net: &'a SharedNetworkRevision, active: &'a ActiveBody<'a>) -> Cases<'a> {
        let mut fixed = trial(net);
        fixed.track.trace = RearAxleTrace::Corridor(CorridorTrace {
            stations_mm: [10_000, 50_000],
            from_m: [0.; 2],
            to_m: [0.; 2],
        });
        let mut moving = fixed;
        moving.key.model = 2;
        moving.strategy = Strategy::VariableBody(active);
        let mut blocked = fixed;
        blocked.key.model = 3;
        blocked.wheels[0].zero_m = [0.75; 2];
        let mut uncertain = fixed;
        uncertain.key.model = 4;
        uncertain.surroundings = None;
        Cases::from_trials(net, vec![fixed, moving, blocked, uncertain])
    }
    let a = cases(&first, &active);
    let b = cases(&second, &active);
    let ja = a.journeys();
    let jb = b.journeys();
    let pa = a.plan(&ja);
    let pb = b.plan(&jb);
    let stop = Cancellation::default();
    let old = analyze(&first, Request::Full(&pa), &stop).unwrap();
    let previous = Some(Baseline {
        network: &first,
        report: &old,
    });
    for workers in [1, 2, 4] {
        let run = || prepare(&second, Request::Full(&pb), RequestLimits::MAX, &stop).unwrap();
        let n = NonZeroUsize::new(workers).unwrap();
        let cold = run().run(n).unwrap();
        let warm = run().run_affected(previous, n).unwrap();
        assert_eq!(old.entries(), cold.entries());
        assert_eq!(cold.entries(), warm.entries());
        assert_eq!(cold.coverage(), warm.coverage());
        assert_eq!(old.coverage(), warm.coverage());
        for (i, expected) in [
            Verdict::Pass,
            Verdict::Pass,
            Verdict::Fail,
            Verdict::Unproven,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(old.entries()[i].selected, expected);
            assert_eq!(old.motions(i), cold.motions(i));
            assert_eq!(old.motions(i), warm.motions(i));
            assert!(cold.execution()[i].executed_work > 0);
            assert_eq!(warm.execution()[i].action, Action::Reused { previous: i });
            assert_eq!(warm.execution()[i].executed_work, 0);
        }
    }
}

#[test]
fn changing_only_the_excluded_end_of_a_surface_forces_reprojection() {
    fn bend(grade: f64) -> Arc<SharedNetworkRevision> {
        let curve = RoadEditingCurveProgram::try_new_with_tangent(
            RoadEditingPoint3::try_new(0., 0., 0.).unwrap(),
            vec![
                RoadEditingCurveSegment::circular_arc(102., 100., 0.).unwrap(),
                RoadEditingCurveSegment::circular_arc(8., 100., grade).unwrap(),
            ],
            Some([0., 1.]),
        )
        .unwrap();
        support::curve_road(curve, SpatialBuildOption::Omit, &[], false, false)
    }
    fn cases(n: &SharedNetworkRevision) -> Cases<'_> {
        let mut t = trial(n);
        t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
            stations_mm: [10_000, 89_000],
            from_m: [0.; 2],
            to_m: [0.; 2],
        });
        t.body.half_width_m = 0.95;
        t.surroundings.as_mut().unwrap().interior_m = [[-300., 300.]; 3];
        Cases::from_trials(n, vec![t])
    }
    let old = bend(0.);
    let new = bend(0.01);
    let a = cases(&old);
    let b = cases(&new);
    let corridor = a.trials[0].track.corridor;
    let before = old.station_mapping().surface_spans(corridor);
    let after = new.station_mapping().surface_spans(corridor);
    assert_eq!(before[0], after[0]);
    assert_ne!(before.last(), after.last());
    let j = a.journeys();
    let plan = a.plan(&j);
    let r = analyze(&old, Request::Full(&plan), &Cancellation::default()).unwrap();
    let windows = r.motions(0).unwrap()[0].windows.as_ref().unwrap();
    assert_eq!(windows.steps.len(), 31);
    assert!(
        windows
            .steps
            .iter()
            .all(|s| s.window.projection_mm[1] < 102_000 && s.projection.discarded > 0)
    );
    for (from, to) in [(&a, &b), (&b, &a)] {
        let (_, items, _) = compare(from, to);
        assert_eq!(items[0].action, Action::RoadChanged);
        assert!(items[0].executed_work > 0);
    }
}
