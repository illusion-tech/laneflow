use std::num::NonZeroU64;

use super::*;
use laneflow_static_network::{
    SharedNetworkRevision,
    vehicle::{RearAxleLine, RearAxleTrace},
};

fn moving<'a>(net: &'a SharedNetworkRevision, active: &'a ActiveBody<'a>) -> Trial<'a> {
    let mut t = trial(net);
    t.track.trace = RearAxleTrace::Line(RearAxleLine {
        start_xz_m: [0., -4.],
        heading_xz: [0., 1.],
        length_mm: 8_000,
    });
    t.strategy = Strategy::VariableBody(active);
    t
}

fn held(state: State) -> Domain {
    state.map(|x| [x; 2])
}

#[test]
fn tilt_is_rechecked_at_all_four_actual_wheel_positions() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let state = [0.001, 0.002, 0.003];
    let domain = held(state);
    let active = ActiveBody {
        domain,
        entry: domain,
        exit: domain,
        rates: [0.; 3],
        ..support::active()
    };
    let cases = [moving(&net, &active)];
    let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let row = report.entries()[0];
    assert_eq!(row.selected, Verdict::Pass, "{report:?}");
    assert_eq!(row.search, Search::ControlledWitness);
    let m = &report.motions(0).unwrap()[1];
    let [h, g, b] = state;
    // 在水平路面上独立求正交刚体的竖直分量。
    let forward = g / (1. + g * g).sqrt();
    let left = b / ((1. + g * g) * (1. + g * g + b * b)).sqrt();
    for (i, (a, j)) in [(6., 0.8), (6., -0.8), (0., 0.8), (0., -0.8)]
        .into_iter()
        .enumerate()
    {
        let drop = h + a * forward + j * left;
        let [lo, hi] = m.minima[2 * i + 1].unwrap().metres;
        assert!(
            lo <= 0.1 - drop && 0.1 - drop <= hi && hi - lo < 1e-5,
            "{i} {drop} [{lo},{hi}]"
        );
    }
}

#[test]
fn moving_endpoints_require_a_rate_feasible_witness_and_one_shared_budget() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    for (rate, expected) in [(0.02, Verdict::Pass), (0.001, Verdict::Fail)] {
        let active = ActiveBody {
            entry: held([0.; 3]),
            exit: held([0.004, 0., 0.]),
            rates: [rate, 0., 0.],
            ..support::active()
        };
        let cases = [moving(&net, &active)];
        let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let row = report.entries()[0];
        assert_eq!(row.selected, expected, "{report:?}");
        if expected == Verdict::Fail {
            assert!(matches!(
                row.control.exclusions[0],
                Some(Exclusion::Rate { .. })
            ));
            continue;
        }
        let motion = &report.motions(0).unwrap()[1];
        let knots = motion.witness.knots();
        assert_eq!(knots[0].state, [0.; 3]);
        assert_eq!(knots.last().unwrap().state, [0.004, 0., 0.]);
        for pair in knots.windows(2) {
            let elapsed = (pair[1].at_mm - pair[0].at_mm) as f64 / 10_000.;
            assert!((pair[1].state[0] - pair[0].state[0]).abs() <= elapsed * rate);
        }
        let mut reduced = cases;
        reduced[0].limits.work = row.work - 1;
        let incomplete =
            analyze(&net, Request::Trials(&reduced), &Cancellation::default()).unwrap();
        assert_eq!(incomplete.entries()[0].selected, Verdict::Unproven);
        assert_eq!(incomplete.entries()[0].work, row.work - 1);
    }
}

#[test]
fn individually_possible_locked_heights_must_agree_at_the_join() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let low = held([0.; 3]);
    let high = held([0.01, 0., 0.]);
    for (entry, exit) in [(low, low), (high, high), (low, high), (high, low)] {
        let phases = [
            Phase {
                end_mm: 4_000,
                domain: entry,
            },
            Phase {
                end_mm: 8_000,
                domain: exit,
            },
        ];
        let schedules = [Schedule {
            id: NonZeroU64::MIN,
            phases: &phases,
        }];
        let active = ActiveBody {
            modes: Modes::Alternatives(&schedules),
            rates: [0.; 3],
            ..support::active()
        };
        let cases = [moving(&net, &active)];
        let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let row = report.entries()[0];
        assert_eq!(row.reference, Verdict::Pass);
        if entry == exit {
            assert_eq!(row.selected, Verdict::Pass);
        } else {
            assert_eq!(row.selected, Verdict::Fail);
            // 每一阶段另有中点，4 米接缝是从零计数的第二个节点。
            assert_eq!(
                row.control.exclusions[0],
                Some(Exclusion::Boundary { knot: 2 })
            );
        }
    }
}

#[test]
fn two_compatible_seams_cannot_switch_a_locked_state_and_other_modes_still_count() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let high = held([0.01, 0., 0.]);
    let low = held([0.; 3]);
    let stages = [
        Phase {
            end_mm: 2_000,
            domain: high,
        },
        Phase {
            end_mm: 6_000,
            domain: support::active().domain,
        },
        Phase {
            end_mm: 8_000,
            domain: low,
        },
    ];
    let other = [Phase {
        end_mm: 8_000,
        domain: high,
    }];
    let schedules = [
        Schedule {
            id: NonZeroU64::MIN,
            phases: &stages,
        },
        Schedule {
            id: NonZeroU64::new(2).unwrap(),
            phases: &other,
        },
    ];
    for count in [1, 2] {
        let active = ActiveBody {
            modes: Modes::Alternatives(&schedules[..count]),
            rates: [0.; 3],
            ..support::active()
        };
        let cases = [moving(&net, &active)];
        let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let row = report.entries()[0];
        assert!(matches!(
            row.control.exclusions[0],
            Some(Exclusion::Rate { .. })
        ));
        if count == 1 {
            assert_eq!(row.selected, Verdict::Fail);
        } else {
            assert_eq!(row.selected, Verdict::Pass);
            assert_eq!(row.control.selected_schedule, Some(1));
            assert!(
                report.motions(0).unwrap()[1]
                    .witness
                    .knots()
                    .iter()
                    .all(|k| k.state[0] == 0.01)
            );
        }
    }
}

#[test]
fn control_domains_cover_interior_feasibility_and_prove_exclusion_separately() {
    let net = road(-1., 0., SpatialBuildOption::Omit);
    for (height, droop, expected) in [
        (0.0003, 0.1, Verdict::Fail),
        (0.001, 0.0009, Verdict::Pass),
        (0.01, 0.0009, Verdict::Pass),
    ] {
        let domain = [[0., height], [0.; 2], [0.; 2]];
        let mut t = trial(&net);
        for wheel in &mut t.wheels {
            wheel.droop_m = droop;
        }
        t.underside_m[1] = [-0.546; 2];
        let active = ActiveBody {
            domain,
            entry: domain,
            exit: domain,
            ..support::active()
        };
        t.strategy = Strategy::VariableBody(&active);
        let trials = [t];
        let report = analyze(&net, Request::Trials(&trials), &Cancellation::default()).unwrap();
        let row = report.entries()[0];
        assert_eq!(row.reference, Verdict::Fail);
        assert_eq!(row.selected, expected, "{height} {row:?}");
        if expected == Verdict::Pass {
            let h = report.motions(0).unwrap()[1].witness.knots()[0].state[0];
            assert!(0.0005 < h && h <= droop);
        } else {
            assert!(matches!(
                row.control.exclusions[0],
                Some(Exclusion::Domain { .. })
            ));
        }
    }
}

#[test]
fn truncated_or_duplicate_mode_declarations_do_not_reach_search() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let end = [Phase {
        end_mm: 8_000,
        domain: support::active().domain,
    }];
    let short = [Phase {
        end_mm: 7_999,
        ..end[0]
    }];
    let single = Schedule {
        id: NonZeroU64::MIN,
        phases: &end,
    };
    for list in [
        &[][..],
        &[single, single][..],
        &[Schedule {
            phases: &short,
            ..single
        }][..],
    ] {
        let active = ActiveBody {
            modes: Modes::Alternatives(list),
            ..support::active()
        };
        let t = moving(&net, &active);
        let trials = [t];
        assert_eq!(
            analyze(&net, Request::Trials(&trials), &Cancellation::default()).unwrap_err(),
            Error::Capability(t.key)
        );
    }
}

#[test]
fn narrow_pitch_solution_is_found_without_an_endpoint_or_middle_witness() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let domain = [[0.; 2], [-0.01, 0.01], [0.; 2]];
    let active = ActiveBody {
        domain,
        entry: domain,
        exit: domain,
        rates: [0.; 3],
        ..support::active()
    };
    let mut t = trial(&net);
    t.strategy = Strategy::VariableBody(&active);
    for w in &mut t.wheels[..2] {
        w.zero_m = [0.567; 2];
        w.compression_m = 0.0001;
        w.droop_m = 0.0001;
    }
    let cases = [t];
    let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let row = report.entries()[0];
    assert_eq!(row.reference, Verdict::Fail);
    assert_eq!(row.selected, Verdict::Pass, "{row:?}");
    assert!(row.control.branches > 1);
    let m = &report.motions(0).unwrap()[1];
    let slope = m.witness.knots()[0].state[1];
    let actual = 6. * slope / (1. + slope * slope).sqrt();
    assert!((actual - 0.017).abs() <= 0.0001);
}

#[test]
fn a_later_zero_mode_fits_even_when_there_is_room_only_for_the_reference() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let high = [Phase {
        end_mm: 8_000,
        domain: held([0.01, 0., 0.]),
    }];
    let zero = [Phase {
        end_mm: 8_000,
        domain: held([0.; 3]),
    }];
    let schedules = [
        Schedule {
            id: NonZeroU64::MIN,
            phases: &high,
        },
        Schedule {
            id: NonZeroU64::new(2).unwrap(),
            phases: &zero,
        },
    ];
    let active = ActiveBody {
        modes: Modes::Alternatives(&schedules),
        ..support::active()
    };
    let mut t = moving(&net, &active);
    t.limits.rows = 17;
    let cases = [t];
    let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let row = report.entries()[0];
    assert_eq!(row.selected, Verdict::Pass);
    assert_eq!(row.control.selected_schedule, Some(1));
    assert_eq!(row.control.attempts, 0);
    assert_eq!(row.search, Search::ReferenceWitness);
    assert_eq!(report.motions(0).unwrap().len(), 1);
}

#[test]
fn all_three_components_can_change_in_the_same_continuous_motion() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let end = [0.003, 0.002, -0.001];
    let active = ActiveBody {
        domain: [[0., 0.003], [0., 0.002], [-0.001, 0.]],
        rates: [0.01; 3],
        entry: held([0.; 3]),
        exit: held(end),
        ..support::active()
    };
    let cases = [moving(&net, &active)];
    let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let row = report.entries()[0];
    assert_eq!(row.selected, Verdict::Pass, "{row:?}");
    let m = &report.motions(0).unwrap()[1];
    assert!(m.witness.knots().first().unwrap().state == [0.; 3]);
    assert_eq!(m.witness.knots().last().unwrap().state, end);
    assert!(m.minima.iter().all(Option::is_some));
    assert!(m.gaps.iter().all(Option::is_none));
}

#[test]
fn lift_bounds_cancel_only_for_a_shared_height_and_no_free_tilt() {
    let net = road(-1., 0., SpatialBuildOption::Omit);
    // 车底须抬高超过 0.5 毫米，伸张行程只允许 0.495 毫米。
    // 单独看每条约束都有可行解。即使只开放极小横坡，也须改为逐支排除。
    for tilt in [0., 1e-9] {
        let domain = [[0., 0.00125], [0.; 2], [0., tilt]];
        let active = ActiveBody {
            domain,
            entry: domain,
            exit: domain,
            ..support::active()
        };
        let mut t = trial(&net);
        t.strategy = Strategy::VariableBody(&active);
        t.underside_m[1] = [-0.546; 2];
        for w in &mut t.wheels {
            w.droop_m = 0.000495;
        }
        let cases = [t];
        let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let row = report.entries()[0];
        assert_eq!(row.selected, Verdict::Fail, "{row:?}");
        if tilt == 0. {
            assert_eq!(
                row.control.exclusions[0],
                Some(Exclusion::Domain { knot: 0, leaves: 1 })
            );
            assert_eq!(row.control.branches, 0);
        } else {
            assert!(
                matches!(row.control.exclusions[0], Some(Exclusion::Disconnected { leaves }) if leaves > 1)
            );
        }
        assert!(row.control.review_work > 0 && row.control.review_work < row.control.work);
        let mut limited = cases;
        limited[0].limits.work = row.work - 1;
        let other = analyze(&net, Request::Trials(&limited), &Cancellation::default()).unwrap();
        assert_eq!(other.entries()[0].selected, Verdict::Unproven);
        assert_eq!(other.entries()[0].control.exclusions[0], None);
        assert_eq!(
            other.entries()[0].control.review_work,
            row.control.review_work - 1
        );
    }
}
