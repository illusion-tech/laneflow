use std::num::NonZeroUsize;

use super::*;

#[test]
fn the_prepared_manifest_fits_exactly_or_identifies_the_short_dimension() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let mut cases = [trial(&net); 2];
    cases[1].key.journey += 1;
    let req = Request::Trials(&cases);
    let stop = Cancellation::default();
    let exact = prepare(&net, req, RequestLimits::MAX, &stop)
        .unwrap()
        .reservation();
    assert_eq!(exact.trials, 2);
    assert_eq!(exact.work, 2 * u64::from(Limits::MAX.work));
    assert!(exact.rows > 2 * u64::from(Limits::MAX.rows));
    assert!(exact.bytes > 2 * u64::from(Limits::MAX.bytes));
    assert_eq!(exact.scratch_bytes, Limits::MAX.scratch_bytes);
    let r = prepare(&net, req, exact, &stop)
        .unwrap()
        .run(NonZeroUsize::MAX)
        .unwrap();
    assert_eq!(r.workers(), 1);
    assert_eq!(r.reservation(), exact);
    for (limits, expected) in [
        (
            RequestLimits {
                trials: exact.trials - 1,
                ..exact
            },
            Resource::Trials,
        ),
        (
            RequestLimits {
                work: exact.work - 1,
                ..exact
            },
            Resource::Work,
        ),
        (
            RequestLimits {
                rows: exact.rows - 1,
                ..exact
            },
            Resource::Rows,
        ),
        (
            RequestLimits {
                bytes: exact.bytes - 1,
                ..exact
            },
            Resource::Bytes,
        ),
        (
            RequestLimits {
                scratch_bytes: exact.scratch_bytes - 1,
                ..exact
            },
            Resource::Scratch,
        ),
    ] {
        assert!(matches!(prepare(&net,req,limits,&stop), Err(Error::Budget(d)) if d == expected));
    }
    let prepared = prepare(&net, req, exact, &stop).unwrap();
    assert_eq!(
        prepared.run_affected(None, NonZeroUsize::MIN).unwrap_err(),
        Error::InvalidManifest
    );
    let pending = prepare(&net, req, exact, &stop).unwrap();
    stop.cancel();
    assert_eq!(
        pending.run(NonZeroUsize::MAX).unwrap_err(),
        Error::Cancelled
    );
}

#[test]
fn per_trial_scratch_shortage_does_not_use_geometry_or_its_neighbors_reservation() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let body = support::active();
    let mut cases = [trial(&net); 4];
    for (i, t) in cases.iter_mut().enumerate() {
        t.key.journey = i as u64;
        if i >= 2 {
            t.strategy = Strategy::VariableBody(&body);
        }
        t.limits.scratch_bytes = t.strategy.scratch_bytes() - (i % 2) as u32;
    }
    let stop = Cancellation::default();
    let req = Request::Trials(&cases);
    let r = prepare(&net, req, RequestLimits::MAX, &stop)
        .unwrap()
        .run(NonZeroUsize::MAX)
        .unwrap();
    assert_eq!(r.workers(), 4);
    assert_eq!(
        r.reservation().scratch_bytes,
        4 * cases[2].limits.scratch_bytes
    );
    for index in [0, 2] {
        assert_eq!(r.entries()[index].selected, Verdict::Pass);
        assert!(!r.motions(index).unwrap().is_empty());
        let row = r.entries()[index + 1];
        assert_eq!(row.search, Search::ScratchLimit);
        assert_eq!(row.selected, Verdict::Unproven);
        assert_eq!(row.work, 0);
        assert!(r.motions(index + 1).unwrap().is_empty());
    }
    assert_eq!(
        r.confirmations()
            .map(|c| (c.index, c.reason))
            .collect::<Vec<_>>(),
        [(3, ConfirmationReason::ReferenceUnproven)]
    );
    assert_eq!(
        r.assess(&net, req, Condition::BlockOnFailure),
        Ok(Decision::Confirm)
    );
    assert_eq!(
        r.assess(&net, req, Condition::RequirePass),
        Ok(Decision::Block)
    );

    for t in &mut cases {
        t.limits.scratch_bytes = 0;
    }
    let limits = RequestLimits {
        scratch_bytes: 0,
        ..RequestLimits::MAX
    };
    let r = prepare(&net, Request::Trials(&cases), limits, &stop)
        .unwrap()
        .run(NonZeroUsize::MAX)
        .unwrap();
    assert!(
        r.entries()
            .iter()
            .all(|row| row.search == Search::ScratchLimit && row.work == 0)
    );
    assert_eq!(r.reservation().scratch_bytes, 0);
    let off = prepare(&net, Request::Disabled, limits, &stop)
        .unwrap()
        .run(NonZeroUsize::MAX)
        .unwrap();
    assert_eq!(off.workers(), 0);
    assert_eq!(off.reservation().trials, 0);
    assert_eq!(off.reservation().bytes, 0);
}

#[test]
fn queuing_preserves_ragged_evidence_empty_groups_decisions_and_work() {
    let net = road(-1., 0., SpatialBuildOption::Omit);
    let body = support::active();
    let mut cases = [trial(&net); 19];
    for (i, t) in cases.iter_mut().enumerate() {
        t.key.journey = i as u64;
        match i {
            0..=3 | 10..=12 => t.limits.rows = 1,
            7 | 17 => t.limits.scratch_bytes = 0,
            5 | 14 => t.limits.bytes = 4_607,
            6 | 9 | 18 => {
                t.strategy = Strategy::VariableBody(&body);
                t.underside_m[1] = [-0.546; 2];
            }
            16 => t.wheels[0].zero_m = [0.8; 2],
            _ => (),
        }
    }
    let req = Request::Trials(&cases);
    let stop = Cancellation::default();
    let serial = analyze(&net, req, &stop).unwrap();
    assert_eq!(serial.motions(6).unwrap().len(), 2);
    assert_eq!(
        serial.assess(&net, req, Condition::BlockOnFailure),
        Ok(Decision::Block)
    );
    let one = Limits::MAX.scratch_bytes;
    for (requested, scratch_bytes, expected) in [
        (8, 2 * one - 1, 1),
        (8, 2 * one, 2),
        (3, 8 * one, 3),
        (usize::MAX, 8 * one, 8),
    ] {
        let limits = RequestLimits {
            scratch_bytes,
            ..RequestLimits::MAX
        };
        let r = prepare(&net, req, limits, &stop)
            .unwrap()
            .run(NonZeroUsize::new(requested).unwrap())
            .unwrap();
        assert_eq!(r.workers(), expected);
        assert_eq!(
            r.reservation(),
            RequestLimits {
                scratch_bytes: expected as u32 * one,
                ..serial.reservation()
            }
        );
        assert_eq!(r.entries(), serial.entries());
        assert_eq!(r.execution(), serial.execution());
        assert_eq!(
            r.assess(&net, req, Condition::BlockOnFailure),
            Ok(Decision::Block)
        );
        for i in 0..=cases.len() {
            assert_eq!(r.motions(i), serial.motions(i));
        }
    }
}
