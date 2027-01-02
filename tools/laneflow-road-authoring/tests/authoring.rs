mod calibration;
mod conditions;
mod host;
mod live_world;
mod support;

use host::install;
use laneflow_compiler::PortableEmissionProvenance;
use laneflow_format::{ExpectedSemanticDiffBase, FormatLimits, preflight_object_values};
use laneflow_passability::{
    Action, Condition, ConfirmationReason, Decision, Error as AnalysisError, Fallback, ReportLimit,
    Request, Selection, Strategy, Update, Verdict,
};
use laneflow_road_authoring::{Authoring, Consent, Error, Scope, Validation};
use laneflow_static_contract::PortableObjectKind;
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
};
use support::*;

#[test]
fn one_authoring_slot_can_publish_loop_local_edits_and_keep_the_diff_base() {
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let mut previous = None;
    for speed in [10., 11., 12.] {
        let input = source(speed);
        let inputs = modules(input.as_bytes());
        let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
        let review = tool
            .start(&candidate, Validation::default())
            .unwrap()
            .run()
            .unwrap();
        let publication = tool
            .publish(&review, Consent::default(), &publisher())
            .unwrap();
        if let Some(id) = previous {
            assert!(
                matches!(publication.publication().objects().expected_semantic_diff_base(),
                ExpectedSemanticDiffBase::Artifact {network_revision, ..} if network_revision == id)
            );
        }
        previous = Some(publication.publication().network().network_revision());
    }
    assert_eq!(
        previous,
        Some(tool.published().unwrap().network().network_revision())
    );
}

#[test]
fn an_affected_review_outlives_the_previous_sources_and_receipt() {
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let input = source(11.);
    let inputs = modules(input.as_bytes());
    let candidate;
    let cases;
    let journeys;
    let plan;
    let review = {
        let old = source(10.);
        let old_inputs = modules(old.as_bytes());
        let base = tool.prepare(&old_inputs, options(&compiler)).unwrap();
        let previous = Plan::new(base.network(), vec![trial(base.network())]);
        let visits = previous.journeys();
        let full = previous.full(&visits);
        let r = tool
            .start(
                &base,
                Validation {
                    scope: Scope::Full(&full),
                    condition: Condition::ReportOnly,
                },
            )
            .unwrap()
            .run()
            .unwrap();
        let gaps = exclusions(r.report());
        let receipt = tool
            .publish(
                &r,
                Consent {
                    exclusions: &gaps,
                    ..Consent::default()
                },
                &publisher(),
            )
            .unwrap();

        candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
        cases = Plan::new(candidate.network(), vec![trial(candidate.network())]);
        journeys = cases.journeys();
        plan = cases.full(&journeys);
        tool.start(
            &candidate,
            Validation {
                scope: Scope::Affected {
                    plan: &plan,
                    previous: Some(&receipt),
                },
                condition: Condition::ReportOnly,
            },
        )
        .unwrap()
        .run()
        .unwrap()
    };
    assert_eq!(
        review.report().execution()[0].action,
        Action::Reused { previous: 0 }
    );
    let receipt = tool
        .publish(&review, Consent::default(), &publisher())
        .unwrap();
    assert!(receipt.consent().exclusions.is_empty());
    assert_eq!(receipt.modules()[0].source_bytes(), input.as_bytes());
}

#[test]
fn affected_requires_the_exact_publication_even_after_an_identical_rebuild() {
    let input = source(10.);
    let inputs = modules(input.as_bytes());
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let first = tool.prepare(&inputs, options(&compiler)).unwrap();
    let r1 = tool
        .start(&first, Validation::default())
        .unwrap()
        .run()
        .unwrap();
    let previous = tool.publish(&r1, Consent::default(), &publisher()).unwrap();
    let second = tool.prepare(&inputs, options(&compiler)).unwrap();
    let r2 = tool
        .start(&second, Validation::default())
        .unwrap()
        .run()
        .unwrap();
    let current = tool.publish(&r2, Consent::default(), &publisher()).unwrap();
    let next = tool.prepare(&inputs, options(&compiler)).unwrap();
    let cases = Plan::new(next.network(), vec![trial(next.network())]);
    let journeys = cases.journeys();
    let plan = cases.full(&journeys);
    let affected = |previous| Validation {
        scope: Scope::Affected {
            plan: &plan,
            previous,
        },
        condition: Condition::ReportOnly,
    };
    assert_eq!(
        previous.publication().network().network_revision(),
        plan.revision
    );
    assert!(matches!(
        tool.start(&next, affected(Some(&previous))),
        Err(Error::Analysis(AnalysisError::WrongBaseline))
    ));
    let review = tool.start(&next, affected(None)).unwrap().run().unwrap();
    assert_eq!(review.report().update(), Update::Full(Fallback::NoBaseline));
    let review = tool
        .start(&next, affected(Some(&current)))
        .unwrap()
        .run()
        .unwrap();
    assert_eq!(
        review.report().update(),
        Update::Full(Fallback::IncompleteBaseline)
    );
    assert!(std::ptr::eq(
        tool.published().unwrap(),
        current.publication()
    ));
}

#[test]
fn disabled_and_mixed_strategies_publish_identical_objects_and_install_the_checked_network() {
    let input = source(10.);
    let inputs = modules(input.as_bytes());
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
    let disabled = tool
        .start(&candidate, Validation::default())
        .unwrap()
        .run()
        .unwrap();
    assert!(matches!(disabled.report().request(), Request::Disabled));
    assert!(disabled.report().entries().is_empty());
    assert!(disabled.report().coverage().is_empty());
    assert!(disabled.report().execution().is_empty());
    let first = tool
        .publish(&disabled, Consent::default(), &publisher())
        .unwrap();
    assert_eq!(
        first.publication().objects().expected_semantic_diff_base(),
        ExpectedSemanticDiffBase::Genesis
    );
    assert!(std::ptr::eq(
        first.publication().network().as_ref(),
        candidate.network()
    ));
    preflight_object_values(
        first.publication().descriptor().bytes(),
        PortableObjectKind::CanonicalPublicationDescriptor,
        FormatLimits::HARD,
    )
    .unwrap();
    install(&first);
    let original = first.publication().objects().clone();
    let descriptor = first.publication().descriptor().clone();

    for (fixed, variable) in [(true, false), (false, true), (true, true)] {
        let mut tool = Authoring::default();
        let candidate = tool.prepare(&inputs, options(&compiler)).unwrap();
        let network = candidate.network();
        let mut trials = Vec::new();
        let mut body = active();
        if fixed {
            trials.push(trial(network));
        }
        if variable {
            let mut t = trial(network);
            t.key.load = 2;
            body.load = 2;
            t.strategy = Strategy::VariableBody(&body);
            trials.push(t);
        }
        let cases = Plan::new(network, trials);
        let journeys = cases.journeys();
        let plan = cases.full(&journeys);
        let review = tool
            .start(
                &candidate,
                Validation {
                    scope: Scope::Full(&plan),
                    condition: Condition::RequirePass,
                },
            )
            .unwrap()
            .run()
            .unwrap();
        let report = review.report();
        assert!(
            report.entries().iter().all(|r| r.selected == Verdict::Pass),
            "{:?}",
            report.entries()
        );
        let excluded = exclusions(report);
        assert_eq!(excluded.len(), 4 * cases.trials.len());
        assert_eq!(tool.assess(&review, &[]).unwrap(), Decision::Block);
        assert_eq!(
            tool.assess(&review, &excluded[1..]).unwrap(),
            Decision::Block
        );
        let consent = Consent {
            exclusions: &excluded,
            ..Consent::default()
        };
        let checked = tool.publish(&review, consent, &publisher()).unwrap();
        assert_eq!(checked.publication().condition(), Condition::RequirePass);
        assert_eq!(checked.publication().decision(), Decision::Continue);
        assert_eq!(checked.consent().exclusions.len(), excluded.len());
        assert_eq!(
            checked.publication().network().network_revision(),
            original.network_revision()
        );
        assert_eq!(checked.publication().objects(), &original);
        assert_eq!(checked.publication().descriptor(), &descriptor);
        install(&checked);
    }
}

#[test]
fn rejection_cancellation_or_bad_lfre_never_advances_the_published_baseline() {
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let first = source(10.);
    let initial = modules(first.as_bytes());
    let mut tool = Authoring::default();
    let old = tool.prepare(&initial, options(&compiler)).unwrap();
    let baseline = tool
        .start(&old, Validation::default())
        .unwrap()
        .run()
        .unwrap();
    let receipt = tool
        .publish(&baseline, Consent::default(), &publisher())
        .unwrap();
    let mut world = install(&receipt);
    let old_binding = world.world_binding();

    let second = source(11.);
    let edited = modules(second.as_bytes());
    let candidate = tool.prepare(&edited, options(&compiler)).unwrap();
    let network = candidate.network();
    assert_ne!(network.network_revision(), old.network().network_revision());
    let mut fail = trial(network);
    fail.wheels[0].zero_m = [0.8; 2];
    let cases = Plan::new(network, vec![fail]);
    let journeys = cases.journeys();
    let plan = cases.full(&journeys);
    let rules = Validation {
        scope: Scope::Affected {
            plan: &plan,
            previous: Some(&receipt),
        },
        condition: Condition::BlockOnFailure,
    };
    let short = laneflow_passability::RequestLimits {
        scratch_bytes: fail.limits.scratch_bytes - 1,
        ..laneflow_passability::RequestLimits::MAX
    };
    let rejected = tool
        .start(&candidate, rules)
        .unwrap()
        .run_with(short, std::num::NonZeroUsize::MAX);
    assert!(matches!(
        rejected,
        Err(Error::Analysis(AnalysisError::Budget(
            laneflow_passability::Resource::Scratch
        )))
    ));
    assert!(std::ptr::eq(
        tool.published().unwrap(),
        receipt.publication()
    ));

    let blocked = tool.start(&candidate, rules).unwrap().run().unwrap();
    assert_eq!(blocked.report().entries()[0].selected, Verdict::Fail);
    assert_eq!(
        blocked.report().update(),
        Update::Full(Fallback::IncompleteBaseline)
    );
    assert!(matches!(
        tool.publish(&blocked, Consent::default(), &publisher()),
        Err(Error::Blocked)
    ));
    let task = tool.start(&candidate, Validation::default()).unwrap();
    let stop = task.cancellation();
    let ready = task.run().unwrap();
    assert_eq!(tool.assess(&ready, &[]).unwrap(), Decision::Continue);
    stop.cancel();
    assert!(matches!(
        tool.publish(&ready, Consent::default(), &publisher()),
        Err(Error::Analysis(AnalysisError::Cancelled))
    ));
    let before = tool.start(&candidate, rules).unwrap();
    before.cancellation().cancel();
    assert!(matches!(
        before.run(),
        Err(Error::Analysis(AnalysisError::Cancelled))
    ));
    let late = tool
        .start(&candidate, Validation::default())
        .unwrap()
        .run()
        .unwrap();
    assert!(matches!(
        tool.prepare(&modules(b"bad LFRE"), options(&compiler)),
        Err(Error::Compile(_))
    ));
    assert!(matches!(
        tool.publish(&late, Consent::default(), &publisher()),
        Err(Error::Stale)
    ));
    let mut limited = options(&compiler);
    limited.network = SharedNetworkBuildOptions::new(
        SpatialBuildOption::Omit,
        SharedNetworkBuildLimits::new(1, 1),
    );
    assert!(matches!(
        tool.prepare(&edited, limited),
        Err(Error::Build(_))
    ));

    let still = tool.published().unwrap();
    assert!(std::ptr::eq(still, receipt.publication()));
    assert!(std::ptr::eq(still.network().as_ref(), old.network()));
    assert_eq!(receipt.modules()[0].source_bytes(), first.as_bytes());
    assert_eq!(world.world_binding(), old_binding);
    let mut settings = options(&compiler);
    let config = laneflow_format::FormatLimitConfig {
        max_object_bytes: 1 << 20,
        ..laneflow_format::FormatLimitConfig::HARD
    };
    settings.format = FormatLimits::try_new(config).unwrap();
    let next = tool.prepare(&edited, settings).unwrap();
    let disabled = Validation {
        scope: Scope::Disabled,
        condition: Condition::ReportOnly,
    };
    let fresh = tool.start(&next, disabled).unwrap().run().unwrap();
    assert!(matches!(fresh.report().request(), Request::Disabled));
    assert_eq!(fresh.report().update(), Update::Cold);
    assert!(fresh.report().entries().is_empty());
    let oversized = laneflow_compiler::PortablePublicationProvenance::new(
        laneflow_compiler::PortablePublisherKind::LocalTool,
        "x".repeat(1 << 20),
        None,
        None,
    );
    assert!(matches!(
        tool.publish(&fresh, Consent::default(), &oversized),
        Err(Error::Publication(_))
    ));
    assert!(std::ptr::eq(
        tool.published().unwrap(),
        receipt.publication()
    ));
    let committed = tool
        .publish(&fresh, Consent::default(), &publisher())
        .unwrap();
    assert_eq!(world.world_binding(), old_binding);
    host::cutover(&mut world, &committed);
    assert!(
        matches!(committed.publication().objects().expected_semantic_diff_base(),
        ExpectedSemanticDiffBase::Artifact { network_revision, .. } if network_revision == old.network().network_revision())
    );
    assert!(matches!(
        tool.publish(&fresh, Consent::default(), &publisher()),
        Err(Error::Stale)
    ));
}

#[test]
fn affected_rebuild_keeps_even_zero_work_failures_and_uncertainty_in_the_decision() {
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let input = source(10.);
    let initial = modules(input.as_bytes());
    let next = source(11.);
    let edited = modules(next.as_bytes());
    for failure in [true, false] {
        let make = |network| {
            let mut t = trial(network);
            if failure {
                t.wheels[1].zero_m = [0.8; 2];
            } else {
                t.surroundings = None;
            }
            Plan::new(network, vec![t])
        };
        let mut tool = Authoring::default();
        let base = tool.prepare(&initial, options(&compiler)).unwrap();
        let old = make(base.network());
        let old_journeys = old.journeys();
        let previous = old.full(&old_journeys);
        let first = tool
            .start(
                &base,
                Validation {
                    scope: Scope::Full(&previous),
                    condition: Condition::ReportOnly,
                },
            )
            .unwrap()
            .run()
            .unwrap();
        let old_gaps = exclusions(first.report());
        let receipt = tool
            .publish(
                &first,
                Consent {
                    exclusions: &old_gaps,
                    ..Consent::default()
                },
                &publisher(),
            )
            .unwrap();

        let current = tool.prepare(&edited, options(&compiler)).unwrap();
        assert_ne!(
            base.network().network_revision(),
            current.network().network_revision()
        );
        let cases = make(current.network());
        let journeys = cases.journeys();
        let plan = cases.full(&journeys);
        let validation = Validation {
            scope: Scope::Affected {
                plan: &plan,
                previous: Some(&receipt),
            },
            condition: Condition::BlockOnFailure,
        };
        let review = tool.start(&current, validation).unwrap().run().unwrap();
        let report = review.report();
        assert!(
            matches!(report.update(),Update::Affected {baseline,removed:0} if baseline == base.network().network_revision())
        );
        assert_eq!(report.execution()[0].action, Action::Reused { previous: 0 });
        assert_eq!(report.execution()[0].executed_work, 0);
        assert!(report.entries()[0].work > 0);
        let cold = laneflow_passability::analyze(
            current.network(),
            Request::Full(&plan),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(report.entries(), cold.entries());
        assert_eq!(report.coverage(), cold.coverage());
        assert!(matches!(
            tool.assess(&review, &old_gaps),
            Err(Error::Analysis(AnalysisError::InvalidExclusion))
        ));
        let gaps = exclusions(report);
        assert_eq!(
            tool.assess(&review, &gaps).unwrap(),
            if failure {
                Decision::Block
            } else {
                Decision::Warn
            }
        );
        tool.set_condition(&review, Condition::RequirePass).unwrap();
        let consent = Consent {
            exclusions: &gaps,
            ..Consent::default()
        };
        assert!(matches!(
            tool.publish(&review, consent, &publisher()),
            Err(Error::Blocked)
        ));
        assert!(std::ptr::eq(
            tool.published().unwrap(),
            receipt.publication()
        ));
        tool.set_condition(&review, Condition::ReportOnly).unwrap();
        let committed = tool.publish(&review, consent, &publisher()).unwrap();
        assert!(std::ptr::eq(committed.report(), report));
        assert_eq!(
            committed.publication().network().network_revision(),
            plan.revision
        );
    }
}

#[test]
fn obsolete_jobs_and_invalid_manifests_cannot_release_an_identical_revision() {
    let input = source(10.);
    let inputs = modules(input.as_bytes());
    let compiler = PortableEmissionProvenance::try_new("authoring").unwrap();
    let mut tool = Authoring::default();
    let original = tool.prepare(&inputs, options(&compiler)).unwrap();
    let cases = Plan::new(original.network(), vec![trial(original.network())]);
    let journeys = cases.journeys();
    let plan = cases.full(&journeys);
    let task = tool
        .start(
            &original,
            Validation {
                scope: Scope::Full(&plan),
                condition: Condition::ReportOnly,
            },
        )
        .unwrap();
    // 确定性地让旧任务先算完，再在相同修订号的新编辑建网后才取回结果。
    let (finished, same) = std::thread::scope(|scope| {
        let (sent, done) = std::sync::mpsc::sync_channel(0);
        let running = scope.spawn(move || {
            let result = task.run().unwrap();
            sent.send(()).unwrap();
            result
        });
        done.recv().unwrap();
        let same = tool.prepare(&inputs, options(&compiler)).unwrap();
        (running.join().unwrap(), same)
    });
    assert_eq!(
        original.network().network_revision(),
        same.network().network_revision()
    );
    assert!(matches!(
        tool.publish(&finished, Consent::default(), &publisher()),
        Err(Error::Stale)
    ));
    let task = tool.start(&same, Validation::default()).unwrap();
    let newer = tool.start(&same, Validation::default()).unwrap();
    assert!(matches!(
        task.run(),
        Err(Error::Analysis(AnalysisError::Cancelled))
    ));
    assert!(matches!(
        tool.start(&original, Validation::default()),
        Err(Error::Stale)
    ));
    let ready = newer.run().unwrap();
    assert_eq!(tool.assess(&ready, &[]).unwrap(), Decision::Continue);

    let network = same.network();
    let t = trial(network);
    let cases = Plan::new(network, vec![t]);
    let journeys = cases.journeys();
    let plan = cases.full(&journeys);
    let repeated = [t, t];
    for invalid in [
        laneflow_passability::FullNetwork {
            trials: &[],
            ..plan
        },
        laneflow_passability::FullNetwork {
            journeys: &[],
            ..plan
        },
        laneflow_passability::FullNetwork {
            trials: &repeated,
            ..plan
        },
    ] {
        let job = tool
            .start(
                &same,
                Validation {
                    scope: Scope::Full(&invalid),
                    condition: Condition::ReportOnly,
                },
            )
            .unwrap();
        assert!(matches!(
            job.run(),
            Err(Error::Analysis(AnalysisError::InvalidManifest))
        ));
    }
    assert!(matches!(
        tool.publish(&ready, Consent::default(), &publisher()),
        Err(Error::Stale)
    ));
    let mut other = Authoring::default();
    let elsewhere = other.prepare(&inputs, options(&compiler)).unwrap();
    assert!(matches!(
        tool.start(&elsewhere, Validation::default()),
        Err(Error::Stale)
    ));
    let valid = tool
        .start(&same, Validation::default())
        .unwrap()
        .run()
        .unwrap();
    assert!(matches!(
        other.publish(&valid, Consent::default(), &publisher()),
        Err(Error::Stale)
    ));
    tool.discard();
    assert!(matches!(
        tool.publish(&valid, Consent::default(), &publisher()),
        Err(Error::Stale)
    ));
    assert!(tool.published().is_none());
}
