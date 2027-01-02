use super::*;

#[derive(Clone, Copy, Debug)]
enum Case {
    Failure,
    ReferenceViolation,
    ReferenceUnproven,
    Limited,
    Unproven,
    Gap,
    Pass,
}

#[test]
fn every_enabled_decision_is_enforced_for_full_selected_and_affected_requests() {
    use Case::*;
    use Decision::*;
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let input = source(10.);
    let inputs = modules(input.as_bytes());
    for (case, verdict, expected) in [
        (Failure, Verdict::Fail, [Continue, Block, Block]),
        (
            ReferenceViolation,
            Verdict::Unproven,
            [Continue, Confirm, Block],
        ),
        (
            ReferenceUnproven,
            Verdict::Unproven,
            [Continue, Confirm, Block],
        ),
        (Limited, Verdict::Unproven, [Continue, Confirm, Block]),
        (Unproven, Verdict::Unproven, [Continue, Warn, Block]),
        (Gap, Verdict::Pass, [Continue, Warn, Block]),
        (Pass, Verdict::Pass, [Continue, Continue, Continue]),
    ] {
        for (condition, expected) in [
            Condition::ReportOnly,
            Condition::BlockOnFailure,
            Condition::RequirePass,
        ]
        .into_iter()
        .zip(expected)
        {
            for mode in 0..3 {
                let mut tool = Authoring::default();
                let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
                let network = candidate.network();
                let mut t = trial(network);
                let mut body = active();
                match case {
                    Failure => t.wheels[0].zero_m = [0.8; 2],
                    ReferenceViolation => {
                        body.protected = None;
                        t.body.heights_m[0] = -0.552;
                        t.underside_m[1] = [-0.552; 2];
                        t.strategy = Strategy::VariableBody(&body);
                    }
                    ReferenceUnproven => {
                        t.strategy = Strategy::VariableBody(&body);
                        t.limits.work = 0;
                    }
                    Limited => t.limits.rows = 16,
                    Unproven => t.surroundings = None,
                    Gap | Pass => {}
                }
                let roads = [network.identity().stable_id(t.track.corridor).unwrap()];
                let cases = Plan::new(network, vec![t]);
                let journeys = cases.journeys();
                let plan = cases.full(&journeys);
                let selection = Selection {
                    plan: &plan,
                    roads: &roads,
                    targets: &cases.fleet,
                };
                let scope = [
                    Scope::Full(&plan),
                    Scope::Selected(&selection),
                    Scope::Affected {
                        plan: &plan,
                        previous: None,
                    },
                ][mode];
                let review = tool
                    .start(&candidate, Validation { scope, condition })
                    .unwrap()
                    .run()
                    .unwrap();
                let report = review.report();
                assert_eq!(report.entries()[0].selected, verdict, "{case:?} {mode}");
                if matches!(scope, Scope::Affected { .. }) {
                    assert_eq!(report.update(), Update::Full(Fallback::NoBaseline));
                }
                let exclusions = if matches!(case, Gap) {
                    vec![]
                } else {
                    exclusions(report)
                };
                let confirmations: Vec<_> = report.confirmations().collect();
                let reason = match case {
                    ReferenceViolation => Some(ConfirmationReason::ReferenceViolation),
                    ReferenceUnproven => Some(ConfirmationReason::ReferenceUnproven),
                    Limited => Some(ConfirmationReason::ReportLimit(ReportLimit::Rows)),
                    _ => None,
                };
                assert_eq!(confirmations.first().map(|c| c.reason), reason, "{case:?}");
                assert_eq!(
                    tool.assess(&review, &exclusions).unwrap(),
                    expected,
                    "{case:?} {mode}"
                );
                let mut consent = Consent {
                    exclusions: &exclusions,
                    ..Consent::default()
                };
                if matches!(expected, Block | Confirm) {
                    let rejected = tool.publish(&review, consent, &publisher()).err().unwrap();
                    assert!(matches!(
                        (expected, rejected),
                        (Block, Error::Blocked) | (Confirm, Error::ConfirmationRequired)
                    ));
                    assert!(tool.published().is_none());
                    consent.confirmations = &confirmations;
                    if expected == Block {
                        assert!(matches!(
                            tool.publish(&review, consent, &publisher()),
                            Err(Error::Blocked)
                        ));
                        continue;
                    }
                }
                let published = tool.publish(&review, consent, &publisher()).unwrap();
                assert_eq!(published.publication().decision(), expected);
                assert_eq!(published.report().entries()[0].selected, verdict);
                assert_eq!(
                    published.consent().confirmations.len(),
                    usize::from(expected == Confirm)
                );
            }
        }
    }
}

#[test]
fn disabled_never_inherits_a_blocking_condition_or_an_earlier_approval() {
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let input = source(10.);
    let inputs = modules(input.as_bytes());
    let mut tool = Authoring::default();
    let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
    for condition in [Condition::BlockOnFailure, Condition::RequirePass] {
        let disabled = Validation {
            scope: Scope::Disabled,
            condition,
        };
        let report = tool
            .start(&candidate, Validation::default())
            .unwrap()
            .run()
            .unwrap();
        assert!(matches!(
            tool.set_condition(&report, condition),
            Err(Error::Analysis(AnalysisError::DisabledCondition))
        ));
        assert!(matches!(tool.assess(&report, &[]), Err(Error::Stale)));
        let previous = tool.start(&candidate, Validation::default()).unwrap();
        assert!(matches!(
            tool.start(&candidate, disabled),
            Err(Error::Analysis(AnalysisError::DisabledCondition))
        ));
        assert!(matches!(
            previous.run(),
            Err(Error::Analysis(AnalysisError::Cancelled))
        ));
    }
    assert!(tool.published().is_none());
}

#[test]
fn approvals_bind_every_original_row_and_reason_even_on_an_identical_restart() {
    let input = source(10.);
    let inputs = modules(input.as_bytes());
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
    let network = candidate.network();
    let mut rows = trial(network);
    rows.limits.rows = 16;
    let mut bytes = trial(network);
    bytes.key.load = 2;
    bytes.limits.bytes = 512;
    let cases = Plan::new(network, vec![rows, bytes]);
    let journeys = cases.journeys();
    let plan = cases.full(&journeys);
    let validation = Validation {
        scope: Scope::Full(&plan),
        condition: Condition::BlockOnFailure,
    };
    let old = tool.start(&candidate, validation).unwrap().run().unwrap();
    let old_rows: Vec<_> = old.report().confirmations().collect();
    let old_gaps = exclusions(old.report());
    let current = tool.start(&candidate, validation).unwrap().run().unwrap();
    assert!(matches!(
        tool.publish(&old, Consent::default(), &publisher()),
        Err(Error::Stale)
    ));
    assert!(matches!(
        tool.set_condition(&old, Condition::ReportOnly),
        Err(Error::Stale)
    ));
    assert_eq!(tool.assess(&current, &[]).unwrap(), Decision::Confirm);
    assert!(matches!(
        tool.assess(&current, &old_gaps),
        Err(Error::Analysis(AnalysisError::InvalidExclusion))
    ));
    let gaps = exclusions(current.report());
    let valid: Vec<_> = current.report().confirmations().collect();
    let [a, b] = valid[..] else {
        panic!("expected two confirmations")
    };
    assert_eq!(a.reason, ConfirmationReason::ReportLimit(ReportLimit::Rows));
    assert_eq!(
        b.reason,
        ConfirmationReason::ReportLimit(ReportLimit::Bytes)
    );
    assert_eq!((a.index, b.index), (0, 1));
    assert_eq!(old_rows[0].row, a.row);
    assert_ne!(old_rows[0], a);
    let wrong_index = [laneflow_passability::Confirmation { index: 1, ..a }, b];
    let mut wrong = a;
    wrong.reason = b.reason;
    let duplicate = [a, a];
    let reverse = [b, a];
    let changed = [wrong, b];
    for confirmations in [
        &valid[..1],
        &duplicate,
        &reverse,
        &changed,
        &wrong_index,
        &old_rows,
    ] {
        let consent = Consent {
            confirmations,
            exclusions: &gaps,
        };
        assert!(matches!(
            tool.publish(&current, consent, &publisher()),
            Err(Error::InvalidConfirmation)
        ));
    }
    assert!(tool.published().is_none());
    let consent = Consent {
        confirmations: &valid,
        exclusions: &gaps,
    };
    tool.set_condition(&current, Condition::RequirePass)
        .unwrap();
    assert!(matches!(
        tool.publish(&current, consent, &publisher()),
        Err(Error::Blocked)
    ));
    tool.set_condition(&current, Condition::BlockOnFailure)
        .unwrap();
    let published = tool.publish(&current, consent, &publisher()).unwrap();
    assert_eq!(published.publication().decision(), Decision::Confirm);
    assert!(std::ptr::eq(
        published.consent().confirmations[0].row,
        &published.report().entries()[0]
    ));
}

#[test]
fn an_unproven_row_needing_consent_cannot_hide_a_failure_or_be_erased_by_exclusions() {
    let input = source(10.);
    let inputs = modules(input.as_bytes());
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
    let network = candidate.network();
    let mut limited = trial(network);
    limited.limits.rows = 1;
    let mut fail = trial(network);
    fail.key.load = 2;
    fail.wheels[1].zero_m = [0.8; 2];
    let cases = Plan::new(network, vec![limited, fail]);
    let journeys = cases.journeys();
    let plan = cases.full(&journeys);
    let review = tool
        .start(
            &candidate,
            Validation {
                scope: Scope::Full(&plan),
                condition: Condition::BlockOnFailure,
            },
        )
        .unwrap()
        .run()
        .unwrap();
    let report = review.report();
    let gaps = exclusions(report);
    let confirmations: Vec<_> = report.confirmations().collect();
    assert_eq!(confirmations.len(), 1);
    let consent = Consent {
        exclusions: &gaps,
        confirmations: &confirmations,
    };
    assert!(matches!(
        tool.publish(&review, consent, &publisher()),
        Err(Error::Blocked)
    ));
    assert!(tool.published().is_none());
    let direct = host::direct_install(inputs[0], options(&compiler));
    assert_eq!(direct.network_revision(), network.network_revision());
    tool.set_condition(&review, Condition::ReportOnly).unwrap();
    let published = tool
        .publish(&review, Consent::default(), &publisher())
        .unwrap();
    assert!(std::ptr::eq(published.report(), report));
    assert_eq!(report.entries()[0].selected, Verdict::Unproven);
    assert_eq!(report.entries()[1].selected, Verdict::Fail);
    assert_eq!(
        report.coverage().iter().filter(|r| r.is_gap()).count(),
        gaps.len()
    );
    assert_eq!(published.publication().objects(), &direct);
    install(&published);
}
