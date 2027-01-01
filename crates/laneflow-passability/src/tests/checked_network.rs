mod active_motion;
mod analytic;
mod network_coverage;
mod resources;
mod revisions;
mod support;
mod windows;

use laneflow_passability::*;
use laneflow_static_network::SpatialBuildOption;
use support::{road, trial};

#[test]
fn crest_checks_internal_contact_at_the_same_pose() {
    let network = road(-1., 0., SpatialBuildOption::Omit);
    // 用整数微米按 y = -z²/2000 独立复算，避免沿用待测的浮点求高和余量函数。
    let half_um = 3_000_000_i64;
    let rise_um = half_um.pow(2) / (2_000 * 1_000_000);
    assert_eq!(rise_um, 4_500);
    for (flat_um, verdict) in [(5_000, Verdict::Pass), (4_000, Verdict::Fail)] {
        let expected = (flat_um - rise_um) as f64 * 1e-6;
        let mut t = trial(&network);
        t.underside_m[1] = [flat_um as f64 * 1e-6 - 0.55; 2];
        let cases = [t];
        let report = analyze(&network, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let motion = &report.motions(0).unwrap()[0];
        let m = motion.minima[11].unwrap();
        assert_eq!(m.constraint, Constraint::Ground(Part::BetweenAxles));
        assert!(m.metres[0] <= expected && expected <= m.metres[1], "{m:?}");
        assert_eq!(m.upper_at.patch_m, Some([[3.; 2], [0.; 2]]));
        assert_eq!(motion.verdict, verdict, "{motion:?}");
        assert_eq!(report.entries()[0].selected, verdict);
    }
}

#[test]
fn collective_lift_uses_one_complete_motion_and_rechecks_protection() {
    let network = road(-1., 0., SpatialBuildOption::Omit);
    let mut t = trial(&network);
    t.underside_m[1] = [-0.546; 2];
    let mut no_protection = support::active();
    no_protection.protected = None;
    let mut disconnected = support::active();
    disconnected.entry[0] = [0.; 2];
    disconnected.exit[0] = [0.01; 2];
    let mut locked = support::active();
    locked.domain[0] = [0.; 2];
    locked.entry[0] = [0.; 2];
    locked.exit[0] = [0.; 2];
    for (config, expected, attempts) in [
        (support::active(), Verdict::Pass, 2),
        (no_protection, Verdict::Unproven, 2),
        (disconnected, Verdict::Unproven, 1),
        (locked, Verdict::Fail, 1),
    ] {
        let mut controlled = t;
        controlled.strategy = Strategy::VariableBody(&config);
        let cases = [controlled];
        let request = Request::Trials(&cases);
        let report = analyze(&network, request, &Cancellation::default()).unwrap();
        let row = report.entries()[0];
        assert_eq!(row.reference, Verdict::Fail);
        assert_eq!(row.selected, expected, "{report:?}");
        let motions = report.motions(0).unwrap();
        assert_eq!(motions.len(), attempts);
        if attempts == 2 {
            assert_eq!(motions[1].witness.knots()[0].state[0], 0.01);
            assert!(motions[1].minima[11].unwrap().metres[0] > 0.);
            assert_eq!(row.work, motions[0].work + row.control.work);
            assert!(row.control.work > motions[1].work);
            assert!(motions[1].geometry.tracks.work > 0 && motions[1].geometry.sweep.work > 0);
        }
        let action = match expected {
            Verdict::Pass => Decision::Warn,
            Verdict::Fail => Decision::Block,
            Verdict::Unproven => Decision::Confirm,
        };
        assert_eq!(
            report.assess(&network, request, Condition::BlockOnFailure),
            Ok(action)
        );
    }
}

#[test]
fn actual_wheel_positions_and_full_width_panels_on_grades_crests_and_valleys() {
    use laneflow_static_network::vehicle::{RearAxleLine, RearAxleTrace};
    for (curve, grade) in [(0., 0.10), (-1., 0.), (1., 0.)] {
        let net = road(curve, grade, SpatialBuildOption::RetainAvailable);
        for (length, width) in [(2.6, 1.6), (6., 1.6), (6., 2.)] {
            for direction in [-1., 1.] {
                for skew in [-0.2, 0., 0.2] {
                    let mut t = trial(&net);
                    t.track.axles.wheelbase_m = length;
                    t.track.axles.half_track_m = width / 2.;
                    t.body.front_from_rear_m = length + 0.8;
                    t.track.trace = RearAxleTrace::Line(RearAxleLine {
                        start_xz_m: [-0.5 * direction, -4. * direction],
                        heading_xz: [direction * skew, direction],
                        length_mm: 2_000,
                    });
                    let cases = [t];
                    let report =
                        analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
                    let m = &report.motions(0).unwrap()[0];
                    assert_eq!(
                        m.verdict,
                        Verdict::Pass,
                        "{curve} {grade} {length} {width} {direction} {skew}: {m:?}"
                    );
                    assert!(m.minima.iter().all(Option::is_some));
                    // 固定行程中点。独立核算同一站位的 13 项余量，另保留上面的整段检查。
                    analytic::check_midpoint(&net, t, curve, grade);
                    if grade > 0. && skew == 0. {
                        // 竖直零位不投影到坡面法向。直过共同斜平面时没有轮端位移。
                        for limit in m.minima[..8].iter().flatten() {
                            assert!(
                                limit.metres[0] <= 0.1 && 0.1 <= limit.metres[1],
                                "{limit:?}"
                            );
                            assert!(limit.metres[0] > 0.099, "{limit:?}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn wheel_and_axle_violations_do_not_require_ground_contact_or_overhead_evidence() {
    use laneflow_static_network::vehicle::Wheel;
    let net = road(0., 0., SpatialBuildOption::Omit);
    for (difference, expected) in [
        (false, Constraint::Compression(Wheel::FrontRight)),
        (true, Constraint::FrontDifference),
    ] {
        let mut t = trial(&net);
        t.surroundings = None;
        t.wheels[1].zero_m = [0.57; 2];
        if difference {
            t.coupling = Coupling::IndependentAxles {
                front_m: 0.01,
                rear_m: 0.1,
            };
        } else {
            t.wheels[1].compression_m = 0.01;
        }
        let cases = [t];
        let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let m = &r.motions(0).unwrap()[0];
        assert!(!m.surroundings_checked);
        assert_eq!(m.verdict, Verdict::Fail);
        let bad: Vec<_> = m
            .minima
            .iter()
            .flatten()
            .filter(|m| m.constraint.classify(m.metres) == Verdict::Fail)
            .map(|m| m.constraint)
            .collect();
        assert_eq!(bad, [expected]);
    }
}

#[test]
fn no_implicit_clearance_and_missing_surface_never_borrows_another_height() {
    use laneflow_static_network::vehicle::{RearAxleLine, RearAxleTrace};
    let net = road(0., 0., SpatialBuildOption::Omit);
    let mut t = trial(&net);
    t.surroundings = None;
    let cases = [t];
    let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    assert_eq!(report.entries()[0].selected, Verdict::Unproven);
    assert!(!report.motions(0).unwrap()[0].surroundings_checked);
    t.track.trace = RearAxleTrace::Line(RearAxleLine {
        start_xz_m: [0., 29.],
        heading_xz: [0., 1.],
        length_mm: 0,
    });
    t.limits.work = 5_000;
    let cases = [t];
    let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let m = &report.motions(0).unwrap()[0];
    assert_eq!(m.verdict, Verdict::Unproven);
    assert!(m.gaps[0].is_some());
    assert!(m.minima.iter().all(Option::is_none));
}

#[test]
fn cancellation_disabled_mode_and_stale_inputs_cannot_release_a_candidate() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let stop = Cancellation::default();
    let off = analyze(&net, Request::default(), &stop).unwrap();
    assert!(off.entries().is_empty());
    assert_eq!(
        off.assess(&net, Request::Disabled, Condition::ReportOnly),
        Ok(Decision::Continue)
    );
    for condition in [Condition::BlockOnFailure, Condition::RequirePass] {
        assert_eq!(
            off.assess(&net, Request::Disabled, condition),
            Err(Error::DisabledCondition)
        );
    }
    let original = [trial(&net)];
    let current = Request::Trials(&original);
    let report = analyze(&net, current, &stop).unwrap();
    assert_eq!(
        report.assess(&net, current, Condition::RequirePass),
        Ok(Decision::Block)
    );
    let mut changed = original;
    changed[0].key.load += 1;
    assert_eq!(
        report.assess(&net, Request::Trials(&changed), Condition::ReportOnly),
        Err(Error::Stale)
    );
    let rebuilt = road(0., 0., SpatialBuildOption::Omit);
    assert_eq!(
        report.assess(&rebuilt, current, Condition::ReportOnly),
        Err(Error::Stale)
    );
    stop.cancel();
    assert_eq!(analyze(&net, current, &stop).unwrap_err(), Error::Cancelled);
}

#[test]
fn report_limits_are_isolated_and_failures_dominate_missing_evidence() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let mut cases = [trial(&net); 4];
    for (i, t) in cases.iter_mut().enumerate() {
        t.key.journey = i as u64;
        t.limits = Limits {
            work: 10_000,
            rows: 17,
            bytes: 4_608,
            ..Limits::MAX
        };
    }
    cases[1].limits.rows -= 1;
    cases[2].limits.bytes -= 1;
    cases[3].wheels[0].zero_m = [0.8; 2];
    let request = Request::Trials(&cases);
    let report = analyze(&net, request, &Cancellation::default()).unwrap();
    let rows = report.entries();
    assert_eq!(rows[0].selected, Verdict::Pass);
    assert_eq!(rows[1].report_limit, Some(ReportLimit::Rows));
    assert_eq!(rows[2].report_limit, Some(ReportLimit::Bytes));
    for i in [1, 2] {
        assert!(report.motions(i).unwrap().is_empty());
    }
    assert_eq!(rows[3].selected, Verdict::Fail);
    assert_eq!(
        report.assess(&net, request, Condition::ReportOnly),
        Ok(Decision::Continue)
    );
    assert_eq!(
        report.assess(&net, request, Condition::BlockOnFailure),
        Ok(Decision::Block)
    );
    let subset = Request::Trials(&cases[..3]);
    let limited = analyze(&net, subset, &Cancellation::default()).unwrap();
    assert_eq!(
        limited.assess(&net, subset, Condition::BlockOnFailure),
        Ok(Decision::Confirm)
    );
}

#[test]
fn total_budget_is_exact_deterministic_and_never_refilled() {
    use laneflow_static_network::vehicle::Failure;
    let net = road(-1., 0., SpatialBuildOption::Omit);
    let mut t = trial(&net);
    t.underside_m[1] = [-0.545; 2];
    let cases = [t];
    let run = || {
        let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        (report.entries()[0], report.motions(0).unwrap()[0].clone())
    };
    let (row, first) = run();
    assert_eq!(row.selected, Verdict::Pass);
    assert!(row.work > first.geometry.tracks.work + first.geometry.sweep.work);
    std::thread::scope(|s| {
        let other = s.spawn(run);
        assert_eq!(other.join().unwrap(), run());
    });
    for (work, expected) in [
        (row.work, Verdict::Pass),
        (row.work - 1, Verdict::Unproven),
        (0, Verdict::Unproven),
    ] {
        let mut bounded = cases;
        bounded[0].limits.work = work;
        let r = analyze(&net, Request::Trials(&bounded), &Cancellation::default()).unwrap();
        let motion = &r.motions(0).unwrap()[0];
        assert_eq!(motion.verdict, expected);
        assert_eq!(motion.work, work);
        if work == row.work {
            assert_eq!(motion, &first);
        } else {
            assert!(motion.stopped.is_some());
            assert!(
                motion
                    .gaps
                    .iter()
                    .flatten()
                    .any(|gap| gap.reason == Failure::WorkLimit)
            );
        }
    }
    let other = road(-1., 0., SpatialBuildOption::RetainAvailable);
    let mut rerun = trial(&other);
    rerun.underside_m = t.underside_m;
    let trials = [rerun];
    let report = analyze(&other, Request::Trials(&trials), &Cancellation::default()).unwrap();
    assert_eq!(report.motions(0).unwrap()[0], first);
}

#[test]
fn entire_manifest_and_model_binding_are_checked_even_without_work() {
    use laneflow_static_contract::CanonicalFrameOrdinal;
    let network = road(0., 0., SpatialBuildOption::Omit);
    let mut t = trial(&network);
    t.limits.work = 0;
    let mut next = t;
    next.key.journey += 1;
    let key = next.key;
    let reject = |trials: &[Trial<'_>]| {
        analyze(&network, Request::Trials(trials), &Cancellation::default()).unwrap_err()
    };
    assert_eq!(reject(&[]), Error::InvalidManifest);
    assert_eq!(reject(&[t, t]), Error::InvalidManifest);
    assert_eq!(reject(&[next, t]), Error::InvalidManifest);
    let mut modified = next;
    modified.track.frame = CanonicalFrameOrdinal::try_from_usize(1).unwrap();
    assert_eq!(reject(&[t, modified]), Error::Binding(key));
    let mut modified = next;
    modified.track.station_window_mm[0] += 1;
    assert_eq!(reject(&[t, modified]), Error::Binding(key));
    let mut modified = next;
    modified.wheels[0].zero_m = [0.6, 0.5];
    assert_eq!(reject(&[t, modified]), Error::InvalidInput(key));
    for bad in [
        ActiveBody {
            rates: [f64::NAN, 0., 0.],
            ..support::active()
        },
        ActiveBody {
            load: 2,
            ..support::active()
        },
        ActiveBody {
            speed_m_s: [0., 9.],
            ..support::active()
        },
        ActiveBody {
            entry: [[0.04; 2], [0.; 2], [0.; 2]],
            ..support::active()
        },
    ] {
        let mut modified = next;
        modified.strategy = Strategy::VariableBody(&bad);
        assert_eq!(reject(&[t, modified]), Error::Capability(key));
    }
    next.limits.bytes = 511;
    assert_eq!(reject(&[t, next]), Error::Budget(Resource::Bytes));
}

#[test]
fn zero_adjustment_reuses_the_witness_and_a_second_motion_cannot_borrow_space() {
    let net = road(-1., 0., SpatialBuildOption::Omit);
    let mut t = trial(&net);
    let active = support::active();
    t.strategy = Strategy::VariableBody(&active);
    t.limits.rows = 17;
    let mut second = t;
    second.key.journey += 1;
    second.underside_m[1] = [-0.546; 2];
    let trials = [t, second];
    let r = analyze(&net, Request::Trials(&trials), &Cancellation::default()).unwrap();
    assert_eq!(r.entries()[0].selected, Verdict::Pass);
    assert_eq!(r.motions(0).unwrap().len(), 1);
    assert_eq!(r.entries()[1].selected, Verdict::Unproven);
    assert_eq!(r.entries()[1].report_limit, Some(ReportLimit::Rows));
    assert!(r.motions(1).unwrap().is_empty());
    assert!(r.entries()[1].work > 0);
}

#[test]
fn corridor_direction_preserves_the_original_geometry_caps() {
    use laneflow_static_network::vehicle::{
        CorridorTrace, GeometryWorkLimits, RearAxleTrace, SWEEP_WORK_LIMIT, TRACK_WORK_LIMIT,
    };
    let net = road(-1., 0., SpatialBuildOption::Omit);
    for stations in [[24_000, 34_000], [34_000, 24_000]] {
        let mut t = trial(&net);
        t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
            stations_mm: stations,
            from_m: [0.; 2],
            to_m: [0.; 2],
        });
        let ordinary =
            net.vehicle_geometry(&t.track, t.steering, t.body, GeometryWorkLimits::STANDARD);
        let cases = [t];
        let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let m = &r.motions(0).unwrap()[0];
        assert_eq!(m.geometry, ordinary);
        assert!(
            ordinary.tracks.work <= TRACK_WORK_LIMIT && ordinary.sweep.work <= SWEEP_WORK_LIMIT
        );
        assert_eq!(m.verdict, Verdict::Pass, "{m:?}");
        let seam = net
            .station_mapping()
            .surface_spans(t.track.corridor)
            .iter()
            .map(|span| span.stations_mm[1].0)
            .find(|&s| 24_000 < s && s < 34_000)
            .unwrap();
        let cut = stations[0].abs_diff(seam) * 1_000_000;
        let end = stations[0].abs_diff(stations[1]) * 1_000_000;
        let critical = m.minima[0].unwrap().lower_at.travel_nm;
        assert!([[0, cut], [cut, end]].contains(&critical), "{critical:?}");
        assert!(m.gaps.iter().all(Option::is_none));
        assert_eq!(m.geometry.tracks.covered_prefix_mm, end / 1_000_000);
    }
}

#[test]
fn contour_uncertainty_is_never_rounded_to_clearance_or_contact() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    for (index, part) in [Part::Front, Part::BetweenAxles, Part::Rear]
        .into_iter()
        .enumerate()
    {
        for (range, expected) in [
            ([-0.549_999; 2], Verdict::Pass),
            ([-0.550_001; 2], Verdict::Fail),
            ([-0.550_001, -0.549_999], Verdict::Unproven),
        ] {
            let mut t = trial(&net);
            t.body.heights_m[0] = -0.6;
            t.underside_m[index] = range;
            t.limits.work = 8_000;
            let cases = [t];
            let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
            let m = &r.motions(0).unwrap()[0];
            assert_eq!(m.verdict, expected, "{part:?} {range:?}");
            let gap = m.minima[10 + index].unwrap();
            assert_eq!(gap.constraint, Constraint::Ground(part));
            assert_eq!(gap.constraint.classify(gap.metres), expected);
            let [x, _] = gap.upper_at.patch_m.unwrap();
            let [lo, hi] = [[6., 6.8], [0., 6.], [-0.75, 0.]][index];
            assert!(lo <= x[0] && x[1] <= hi, "{gap:?}");
        }
    }
}

#[test]
fn one_micrometre_either_side_of_wheel_travel_and_axle_difference() {
    use laneflow_static_network::vehicle::Wheel;
    let net = road(0., 0., SpatialBuildOption::Omit);
    for (index, constraint) in [
        (0, Constraint::Compression(Wheel::FrontLeft)),
        (1, Constraint::Droop(Wheel::FrontLeft)),
        (8, Constraint::FrontDifference),
    ] {
        for (delta, expected) in [(-1e-6, Verdict::Pass), (1e-6, Verdict::Fail)] {
            let mut t = trial(&net);
            let sign = if index == 1 { -1. } else { 1. };
            let limit = if index == 8 { 0.05 } else { 0.01 };
            t.wheels[0].zero_m = [0.55 + sign * (limit + delta); 2];
            if index != 8 {
                t.wheels[0].compression_m = limit;
                t.wheels[0].droop_m = limit;
            }
            let cases = [t];
            let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
            let m = &r.motions(0).unwrap()[0];
            let margin = m.minima[index].unwrap();
            assert_eq!(margin.constraint, constraint);
            assert_eq!(
                margin.constraint.classify(margin.metres),
                expected,
                "{margin:?}"
            );
            assert_eq!(m.verdict, expected);
        }
    }
}
