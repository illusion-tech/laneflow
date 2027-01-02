use super::*;
use laneflow_compiler::road_editing::{
    RoadEditingCurveProgram, RoadEditingCurveSegment, RoadEditingPoint3,
};
use laneflow_static_network::{SharedNetworkRevision, vehicle::*};
use std::sync::Arc;

fn point(z: f64) -> RoadEditingPoint3 {
    RoadEditingPoint3::try_new(0., 0., z).unwrap()
}

fn arc(radius: f64, length: f64, ends: f64, two_lanes: bool) -> Arc<SharedNetworkRevision> {
    let curve = RoadEditingCurveProgram::try_new_with_tangent(
        point(0.),
        vec![RoadEditingCurveSegment::circular_arc(length + 2. * ends, radius, 0.).unwrap()],
        Some([0., 1.]),
    )
    .unwrap();
    support::curve_road(curve, SpatialBuildOption::Omit, &[], false, two_lanes)
}

fn along(net: &SharedNetworkRevision, stations_mm: [u64; 2], axle: f64) -> Trial<'_> {
    let mut t = trial(net);
    t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
        stations_mm,
        from_m: [0.; 2],
        to_m: [0.; 2],
    });
    t.track.axles.wheelbase_m = axle;
    t.body.front_from_rear_m = axle + 0.8;
    t.body.half_width_m = 0.95;
    t.surroundings.as_mut().unwrap().interior_m = [[-300., 300.]; 3];
    t
}

fn verify_costs(t: &Trial<'_>, m: &MotionReport<'_>) {
    let w = m.windows.as_ref().unwrap();
    assert_eq!(w.expected, w.steps.len() as u64);
    let mut total =
        w.initial.tracks.work + w.initial.sweep.work + m.initial_projection.outside_work;
    let mut track = w.initial.tracks.work;
    let mut sweep = w.initial.sweep.work;
    for step in &w.steps {
        assert!(
            step.geometry.tracks.work <= TRACK_WORK_LIMIT
                && step.geometry.sweep.work <= SWEEP_WORK_LIMIT
        );
        assert!(step.work > step.geometry.tracks.work + step.geometry.sweep.work);
        assert!(step.projection.outside_work <= step.work);
        let [lo, hi] = step.window.travel_mm.map(|x| x * 1_000_000);
        for gap in step.gaps.iter().flatten() {
            assert!(lo <= gap.at.travel_nm[0] && gap.at.travel_nm[1] <= hi);
        }
        total += step.work;
        track += step.geometry.tracks.work;
        sweep += step.geometry.sweep.work;
    }
    for (i, gap) in m.gaps.iter().enumerate() {
        assert_eq!(*gap, w.steps.iter().find_map(|s| s.gaps[i]));
    }
    assert_eq!(m.work, total);
    assert_eq!(m.geometry.tracks.work, track);
    assert_eq!(m.geometry.sweep.work, sweep);
    assert!(total <= t.limits.work);
    println!(
        "axle={} travel_mm={} reverse={:?} windows={} initial_geometry={} total_geometry={} work={} verdict={:?}",
        t.track.axles.wheelbase_m,
        t.track.trace.length_mm(),
        w.decreasing,
        w.steps.len(),
        w.initial.tracks.work + w.initial.sweep.work,
        track + sweep,
        total,
        m.verdict
    );
}

fn slanted(angle: f64, metres: u64) -> Arc<SharedNetworkRevision> {
    let (sin, cos) = libm::sincos(angle.to_radians());
    let end = metres as f64 + 20.;
    let curve = RoadEditingCurveProgram::try_new(
        point(0.),
        vec![RoadEditingCurveSegment::line(
            RoadEditingPoint3::try_new(end * sin, 0., end * cos).unwrap(),
        )],
    )
    .unwrap();
    support::curve_road(curve, SpatialBuildOption::Omit, &[], false, false)
}

fn long_trial(net: &SharedNetworkRevision, metres: u64) -> Trial<'_> {
    let mut t = along(net, [10_000, 10_000 + metres * 1_000], 2.8);
    t.surroundings.as_mut().unwrap().interior_m = [[-2000., 2000.]; 3];
    t
}

fn check_long_windows(t: &Trial<'_>, motions: &[MotionReport<'_>]) {
    let count = motions.len() as u64;
    let length = t.track.trace.length_mm();
    let mut steps = 0_u64;
    for m in motions {
        let Some(w) = &m.windows else { continue };
        verify_costs(t, m);
        let span = w.main_span_mm;
        let n = length.div_ceil(span);
        assert!(span >= 5_000);
        assert_eq!(w.expected, 2 * n - 1);
        steps += w.expected;
        let mut covered = 0;
        for (i, s) in w.steps.iter().enumerate() {
            if i % 2 == 0 {
                let end = (covered + span).min(length);
                assert_eq!(s.kind, WindowKind::Main);
                assert_eq!(s.window.travel_mm, [covered, end]);
                covered = end;
            } else {
                let radius = if w.mode == WindowMode::Projection {
                    1_000
                } else {
                    1
                };
                assert_eq!(s.kind, WindowKind::Seam(covered));
                assert_eq!(
                    s.window.travel_mm,
                    [covered - radius, (covered + radius).min(length)]
                );
            }
        }
        assert_eq!(covered, length);
        if span > 5_000 {
            // 独立按报告的固定部分、两种容量和每个切口计费。再多一个主体窗就会超限。
            assert_eq!(span, length.div_ceil(n));
            let more = count * (2 * n + 1);
            assert!(
                1 + count * 16 + more > u64::from(Limits::MAX.rows)
                    || 512 + count * 4096 + more * size_of::<WindowStep<'_>>() as u64
                        > u64::from(Limits::MAX.bytes)
            );
        }
    }
    assert!(count * 16 + steps < u64::from(t.limits.rows));
    assert!(
        512 + count * 4096 + steps * size_of::<WindowStep<'_>>() as u64
            <= u64::from(t.limits.bytes)
    );
}

#[test]
fn long_straights_and_arcs_keep_every_cut_within_the_report() {
    let stop = Cancellation::default();
    let active = ActiveBody {
        entry: [[0.; 2]; 3],
        exit: [[0.005; 2], [0.; 2], [0.; 2]],
        ..support::active()
    };
    for angle in [0, 5, 15, 45] {
        for metres in [90, 91, 100, 150, 195, 196, 200, 250, 400, 1_000] {
            if angle != 45 && metres < 195 {
                continue;
            }
            let net = slanted(f64::from(angle), metres);
            let mut t = long_trial(&net, metres);
            for strategy in [Strategy::FixedReference, Strategy::VariableBody(&active)] {
                if angle != 45 && matches!(strategy, Strategy::VariableBody(_)) {
                    continue;
                }
                t.strategy = strategy;
                let cases = [t];
                let r = analyze(&net, Request::Trials(&cases), &stop).unwrap();
                let row = &r.entries()[0];
                assert_eq!(row.selected, Verdict::Pass, "{angle}° {metres} m {row:?}");
                assert_eq!(row.report_limit, None);
                let motions = r.motions(0).unwrap();
                assert_eq!(
                    motions.len(),
                    1 + usize::from(matches!(strategy, Strategy::VariableBody(_)))
                );
                if angle == 45 && metres >= 150 {
                    assert!(motions.iter().all(|m| m.windows.is_some()));
                }
                check_long_windows(&t, motions);
            }
        }
    }
    for metres in [195, 196, 200, 250, 400] {
        let net = arc(1_000., metres as f64, 10., false);
        let cases = [long_trial(&net, metres)];
        let r = analyze(&net, Request::Trials(&cases), &stop).unwrap();
        assert_eq!(r.entries()[0].selected, Verdict::Pass, "{metres} m");
        check_long_windows(&cases[0], r.motions(0).unwrap());
    }
}

#[test]
fn a_long_reverse_journey_keeps_the_plan_when_the_caller_lowers_limits() {
    let net = slanted(45., 400);
    let stop = Cancellation::default();
    let active = ActiveBody {
        entry: [[0.; 2]; 3],
        exit: [[0.005; 2], [0.; 2], [0.; 2]],
        ..support::active()
    };
    for strategy in [Strategy::FixedReference, Strategy::VariableBody(&active)] {
        let mut t = long_trial(&net, 400);
        let RearAxleTrace::Corridor(mut trace) = t.track.trace else {
            unreachable!()
        };
        trace.stations_mm.reverse();
        t.track.trace = RearAxleTrace::Corridor(trace);
        t.strategy = strategy;
        let cases = [t];
        let baseline = analyze(&net, Request::Trials(&cases), &stop).unwrap();
        let motions = baseline.motions(0).unwrap();
        assert_eq!(baseline.entries()[0].selected, Verdict::Pass);
        check_long_windows(&t, motions);
        let mut steps = 0;
        for m in motions {
            let w = m.windows.as_ref().unwrap();
            assert_eq!(w.decreasing, Some(true));
            steps += w.steps.len() as u32;
        }
        let rows = 1 + motions.len() as u32 * 16 + steps;
        let bytes = 512 + motions.len() as u32 * 4096 + steps * size_of::<WindowStep<'_>>() as u32;
        for (rows, bytes, limit) in [
            (rows, bytes, None),
            (rows - 1, bytes, Some(ReportLimit::Rows)),
            (rows, bytes - 1, Some(ReportLimit::Bytes)),
        ] {
            let inputs = [Trial {
                limits: Limits {
                    rows,
                    bytes,
                    ..Limits::MAX
                },
                ..t
            }];
            let r = analyze(&net, Request::Trials(&inputs), &stop).unwrap();
            assert_eq!(r.entries()[0].report_limit, limit);
            if limit.is_none() {
                assert_eq!(r.motions(0).unwrap(), motions);
            } else {
                assert_eq!(r.entries()[0].selected, Verdict::Unproven);
                assert!(r.motions(0).unwrap().is_empty());
            }
        }
    }
}

#[test]
fn a_tight_clear_volume_on_an_arc_requires_continuous_refinement() {
    let net = arc(100., 40., 10., false);
    let mut t = along(&net, [10_000, 50_000], 6.);
    // 弯内侧前角的横向坐标在此段单调增大。按解析圆弧给端点多留 10 毫米。
    let theta = 0.5_f64;
    let end = 100. - (100. - t.body.half_width_m) * libm::cos(theta)
        + t.body.front_from_rear_m * libm::sin(theta);
    for (extra, expected) in [(0.010, Verdict::Pass), (-0.10, Verdict::Unproven)] {
        let x = end + extra;
        t.surroundings.as_mut().unwrap().interior_m[0] = [-x, x];
        let cases = [t];
        let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let m = &r.motions(0).unwrap()[0];
        println!("arc x={x:.6} work={} verdict={:?}", m.work, m.verdict);
        assert_eq!(m.verdict, expected, "{x:.6} {}", m.work);
        assert!(m.stopped.is_none());
        assert!(m.volume_splits > 0 && m.volume_splits <= 64);
        if expected == Verdict::Pass {
            assert!(m.surroundings_checked && m.volume_gap.is_none());
            let mut limited = t;
            limited.limits.work = m.work - 1;
            let short = [limited];
            let r = analyze(&net, Request::Trials(&short), &Cancellation::default()).unwrap();
            assert_eq!(r.entries()[0].selected, Verdict::Unproven);
            assert_eq!(r.entries()[0].work, limited.limits.work);
        } else {
            let gap = m.volume_gap.unwrap();
            assert_eq!(gap.axis, Axis::X);
            assert_eq!(gap.interior_m, [-x, x]);
            assert!(gap.body_m[0] < -x || gap.body_m[1] > x);
            assert!(gap.travel_nm[0] > 0 && gap.travel_nm[1] <= 40_000_000_000);
        }
    }
}

#[test]
fn an_insufficient_roof_stops_at_the_middle_of_a_straight_section() {
    let net = road(0., 0., SpatialBuildOption::Omit);
    let mut t = along(&net, [10_000, 50_000], 6.);
    t.surroundings.as_mut().unwrap().interior_m[1][1] = 1.5;
    let cases = [t];
    let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let m = &r.motions(0).unwrap()[0];
    assert_eq!(m.verdict, Verdict::Unproven);
    let gap = m.volume_gap.unwrap();
    assert_eq!(gap.axis, Axis::Y);
    assert_eq!(gap.travel_nm, [20_000_000_000; 2]);
    assert_eq!(m.volume_splits, 0);
    assert!(m.stopped.is_none() && m.work < 1_024, "{}", m.work);
    println!("roof work={} splits={}", m.work, m.volume_splits);
}

#[test]
fn published_curve_limits_keep_geometric_reasons() {
    let point = |x, y, z| RoadEditingPoint3::try_new(x, y, z).unwrap();
    let graded = |g: f64, d: f64| {
        RoadEditingCurveProgram::try_new(
            point(0., 0., 0.),
            vec![
                RoadEditingCurveSegment::line(point(0., d * g, d)),
                RoadEditingCurveSegment::clothoid(40. - d, 0., 1. / 300., g).unwrap(),
                RoadEditingCurveSegment::circular_arc(40., 300., g).unwrap(),
            ],
        )
        .unwrap()
    };
    let crest = |d: f64| {
        RoadEditingCurveProgram::try_new(
            point(0., 0., 0.),
            vec![RoadEditingCurveSegment::cubic_bezier(
                point(0., 0.03 * d, d),
                point(0., 0.03 * d, 80. - d),
                point(0., 0., 80.),
            )],
        )
        .unwrap()
    };
    let bend = RoadEditingCurveProgram::try_new(
        point(0., 0., 0.),
        vec![RoadEditingCurveSegment::cubic_bezier(
            point(0., 0., 80. / 3.),
            point(3.55, 0., 160. / 3.),
            point(10.67, 0., 80.),
        )],
    )
    .unwrap();
    // 同样的坡度和半径，直线与缓和段各自的长度不同，接缝证据也可能不同。
    for (curve, reason) in [
        (graded(0., 10.), None),
        (graded(0.03, 10.), Some(Failure::SteeringSeam)),
        (graded(0.03, 20.), None),
        (bend, Some(Failure::SteeringSeam)),
        (crest(80. / 3.), None),
        (crest(20.), Some(Failure::Projection)),
    ] {
        let net = support::curve_road(curve, SpatialBuildOption::Omit, &[], false, false);
        let t = along(&net, [15_000, 65_000], 2.8);
        let cases = [t];
        let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let m = &r.motions(0).unwrap()[0];
        assert_eq!(m.gaps[0].map(|gap| gap.reason), reason);
        assert_eq!(
            m.verdict,
            if reason.is_some() {
                Verdict::Unproven
            } else {
                Verdict::Pass
            }
        );
    }
}

#[test]
fn every_main_window_and_overlap_has_its_own_proof_in_original_coordinates() {
    let net = arc(100., 79., 10., false);
    for (stations, axle, nose, front, rear) in [
        ([10_000, 89_000], 6., 6.8, 6_800, 750),
        ([89_000, 10_000], 6., 6.8, 6_800, 750),
        ([10_000, 89_000], 4.2, 5., 5_000, 750),
        ([89_000, 10_000], 4.2, 5., 5_000, 750),
        ([10_000, 89_000], 2.6, 3.4, 3_400, 3_000),
        ([89_000, 10_000], 2.6, 3.4, 3_400, 3_000),
    ] {
        let mut t = along(&net, stations, axle);
        t.body.front_from_rear_m = nose;
        t.body.rear_overhang_m = rear as f64 / 1_000.;
        let original =
            net.vehicle_geometry(&t.track, t.steering, t.body, GeometryWorkLimits::STANDARD);
        let cases = [t];
        let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let m = &report.motions(0).unwrap()[0];
        let w = m.windows.as_ref().unwrap();
        assert_eq!(w.mode, WindowMode::Projection);
        assert_eq!(w.initial, original);
        assert!(!original.feasible());
        assert_eq!(w.steps.len(), 31);
        assert_eq!(w.extents_mm, Some([rear, front]));
        let reverse = stations[1] < stations[0];
        assert_eq!(w.decreasing, Some(reverse));
        assert_eq!(w.margin_mm, 5_000);
        assert_eq!(w.domain_mm, [0, 99_000]);
        for (i, step) in w.steps.iter().enumerate() {
            let a = i as u64 / 2 * 5_000;
            let travel = if i % 2 == 0 {
                assert_eq!(step.kind, WindowKind::Main);
                [a, (a + 5_000).min(79_000)]
            } else {
                assert_eq!(step.kind, WindowKind::Seam(a + 5_000));
                [a + 4_000, a + 6_000]
            };
            let [l, h] = travel;
            let roots = if reverse {
                [
                    (84_000 - h).saturating_sub(front),
                    99_000.min(94_000 - l + rear),
                ]
            } else {
                [
                    (5_000 + l).saturating_sub(rear),
                    99_000.min(15_000 + h + front),
                ]
            };
            assert_eq!(
                step.window,
                GeometryWindow {
                    travel_mm: travel,
                    projection_mm: roots
                }
            );
            assert!(step.projection.verified > 0 && step.projection.discarded > 0);
            assert_eq!(step.projection.conflict, None);
        }
        verify_costs(&t, m);
        println!(
            "radius=100 wheelbase={axle} rear={rear} stations={stations:?} first_geometry={} verified_geometry={} total={} verdict={:?}",
            original.tracks.work + original.sweep.work,
            m.geometry.tracks.work + m.geometry.sweep.work,
            m.work,
            m.verdict
        );
        assert_eq!(
            m.verdict,
            Verdict::Pass,
            "{stations:?} {axle} {:?} {:?}",
            m.geometry,
            m.gaps
        );
        assert_eq!(m.geometry.tracks.covered_prefix_mm, 79_000);
        assert_eq!(m.geometry.sweep.covered_prefix_mm, 79_000);
        assert!(m.minima.iter().all(Option::is_some));
        assert_eq!(
            net.vehicle_geometry(&t.track, t.steering, t.body, GeometryWorkLimits::STANDARD),
            original
        );
    }
}

#[test]
fn projection_does_not_release_an_unchecked_sweep_or_missing_extension() {
    for (radius, length, pad) in [
        (100., 79., 10.),
        (35., 24., 10.),
        (35., 24., 5.),
        (100., 79., 5.),
    ] {
        let net = arc(radius, length, pad, true);
        let t = along(
            &net,
            [(pad * 1000.) as u64, ((pad + length) * 1000.) as u64],
            6.,
        );
        let cases = [t];
        let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let m = &report.motions(0).unwrap()[0];
        verify_costs(&t, m);
        let w = m.windows.as_ref().unwrap();
        println!(
            "radius={radius} extension={pad} first_geometry={} verified_geometry={} total={} verdict={:?} tracks_mm={} sweep_mm={}",
            w.initial.tracks.work + w.initial.sweep.work,
            m.geometry.tracks.work + m.geometry.sweep.work,
            m.work,
            m.verdict,
            m.geometry.tracks.covered_prefix_mm,
            m.geometry.sweep.covered_prefix_mm
        );
        assert_eq!(m.verdict, Verdict::Unproven);
        assert_eq!(w.mode, WindowMode::Projection);
        assert!(w.steps.iter().all(|s| s.projection.conflict.is_none()));
        assert!(matches!(
            m.geometry.sweep.outcome,
            SweepOutcome::Unproven { .. }
        ));
        if radius == 35. {
            assert_eq!(w.steps.len(), 9);
            assert!(matches!(
                m.geometry.tracks.outcome,
                TrackOutcome::Unproven { .. }
            ));
        } else if pad == 5. {
            let last = w.steps.last().unwrap();
            assert_eq!(last.window.projection_mm[1], 89_000);
            assert!(
                last.gaps
                    .iter()
                    .flatten()
                    .any(|g| g.reason == Failure::Projection)
            );
            assert!(
                m.gaps
                    .iter()
                    .flatten()
                    .any(|g| g.reason == Failure::Projection)
            );
        } else {
            assert_eq!(m.geometry.tracks.covered_prefix_mm, 79_000);
            assert!(m.geometry.sweep.covered_prefix_mm < 79_000);
        }
    }
}

fn segmented(jump: bool) -> Arc<SharedNetworkRevision> {
    let mut pieces: Vec<_> = (1..=25)
        .map(|i| RoadEditingCurveSegment::line(point(f64::from(i * 2))))
        .collect();
    if jump {
        pieces.push(RoadEditingCurveSegment::circular_arc(25., 100., 0.).unwrap());
    } else {
        pieces.push(RoadEditingCurveSegment::line(point(75.)));
    }
    let curve = RoadEditingCurveProgram::try_new(point(0.), pieces).unwrap();
    support::curve_road(curve, SpatialBuildOption::Omit, &[], false, false)
}

#[test]
fn limit_route_catches_a_steering_jump_only_visible_across_the_cut() {
    for jump in [false, true] {
        let net = segmented(jump);
        let t = along(&net, [10_000, 65_000], 2.6);
        let cases = [t];
        let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let m = &report.motions(0).unwrap()[0];
        verify_costs(&t, m);
        let w = m.windows.as_ref().unwrap();
        assert_eq!(w.mode, WindowMode::WorkLimit);
        assert_eq!(w.initial.tracks.work, TRACK_WORK_LIMIT);
        assert_eq!(w.steps.len(), 21);
        for step in &w.steps {
            assert_eq!(step.window.projection_mm, t.track.station_window_mm);
            assert_eq!(step.projection, ProjectionAudit::default());
            if let WindowKind::Seam(at) = step.kind {
                assert_eq!(step.window.travel_mm, [at - 1, at + 1]);
            }
            if jump && step.kind == WindowKind::Seam(40_000) {
                assert!(matches!(
                    step.geometry.tracks.outcome,
                    TrackOutcome::Infeasible {
                        constraint: SteeringConstraint::Jump,
                        at_mm: [40_000, 40_000],
                        ..
                    }
                ));
            } else {
                assert!(step.geometry.feasible());
            }
        }
        assert_eq!(m.verdict, if jump { Verdict::Fail } else { Verdict::Pass });
        if jump {
            assert_eq!(
                m.geometry.tracks.outcome,
                w.steps[15].geometry.tracks.outcome
            );
            assert_eq!(m.geometry.tracks.covered_prefix_mm, 40_000);
        }
    }
}

#[test]
fn no_retry_for_ordinary_failures_and_only_one_shortened_station_window() {
    let net = arc(100., 79., 10., false);
    let t = along(&net, [40_000, 43_000], 6.);
    let cases = [t];
    let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let m = &report.motions(0).unwrap()[0];
    assert_eq!(m.verdict, Verdict::Pass);
    let w = m.windows.as_ref().unwrap();
    assert_eq!(w.steps.len(), 1);
    assert_eq!(
        w.steps[0].window,
        GeometryWindow {
            travel_mm: [0, 3_000],
            projection_mm: [34_250, 54_800]
        }
    );
    let net = segmented(true);
    let mut t = along(&net, [47_000, 57_000], 2.6);
    // 输入穿过跳变，但整查有足够额度，不能以分窗代替明确的反例。
    t.steering.max_rate_rad_s = 1.;
    let cases = [t];
    let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let m = &report.motions(0).unwrap()[0];
    assert_eq!(m.verdict, Verdict::Fail);
    assert!(m.windows.is_none());
}

#[test]
fn all_windows_charge_the_same_work_and_report_limits() {
    let net = segmented(false);
    let original = along(&net, [10_000, 65_000], 2.6);
    let cases = [original];
    let result = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let work = result.entries()[0].work;
    let w = result.motions(0).unwrap()[0].windows.as_ref().unwrap();
    let count = w.steps.len() as u32;
    let rows = 17 + count;
    let bytes = 512 + 4096 + count * size_of::<WindowStep<'_>>() as u32;
    let halfway = w.initial.tracks.work + w.initial.sweep.work + w.steps[0].work;
    for (work, rows, bytes, limit, verdict) in [
        (work, rows, bytes, None, Verdict::Pass),
        (work - 1, rows, bytes, None, Verdict::Unproven),
        (halfway, rows, bytes, None, Verdict::Unproven),
        (halfway + 3, rows, bytes, None, Verdict::Unproven),
        (
            work,
            rows - 1,
            bytes,
            Some(ReportLimit::Rows),
            Verdict::Unproven,
        ),
        (
            work,
            rows,
            bytes - 1,
            Some(ReportLimit::Bytes),
            Verdict::Unproven,
        ),
    ] {
        let t = Trial {
            limits: Limits {
                work,
                rows,
                bytes,
                ..Limits::MAX
            },
            ..original
        };
        let cases = [t];
        let request = Request::Trials(&cases);
        let report = analyze(&net, request, &Cancellation::default()).unwrap();
        let row = report.entries()[0];
        assert_eq!(row.selected, verdict);
        assert_eq!(row.report_limit, limit);
        let motions = report.motions(0).unwrap();
        if limit.is_some() {
            assert!(motions.is_empty());
            assert_eq!(
                report.assess(&net, request, Condition::BlockOnFailure),
                Ok(Decision::Confirm)
            );
        } else {
            assert_eq!(row.work, work);
            assert_eq!(motions[0].stopped.is_some(), verdict == Verdict::Unproven);
            if work == halfway || work == halfway + 3 {
                let m = &motions[0];
                let steps = &m.windows.as_ref().unwrap().steps;
                assert_eq!(steps.len(), if work == halfway { 1 } else { 2 });
                assert!(!m.geometry.feasible());
                assert_eq!(m.geometry.tracks.unchecked_mm, Some([4_999, 55_000]));
                assert_eq!(m.geometry.sweep.unchecked_mm, Some([4_999, 55_000]));
                if work > halfway {
                    let seam = &steps[1];
                    assert_eq!(seam.kind, WindowKind::Seam(5_000));
                    assert_eq!(seam.work, 3);
                    assert_eq!(seam.geometry.tracks.covered_prefix_mm, 4_999);
                    assert_eq!(seam.geometry.tracks.unchecked_mm, Some([4_999, 5_001]));
                    assert_eq!(seam.geometry.sweep.unchecked_mm, Some([4_999, 5_001]));
                }
            }
        }
    }
}

#[test]
fn a_lane_change_and_a_moving_body_are_never_restarted_at_the_cut() {
    let net = segmented(false);
    let mut t = along(&net, [10_000, 65_000], 2.6);
    let active = ActiveBody {
        entry: [[0.; 2]; 3],
        exit: [[0.005; 2], [0.; 2], [0.; 2]],
        ..support::active()
    };
    t.strategy = Strategy::VariableBody(&active);
    t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
        stations_mm: [10_000, 65_000],
        from_m: [-1.; 2],
        to_m: [1.; 2],
    });
    let cases = [t];
    let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let row = r.entries()[0];
    assert_eq!(row.selected, Verdict::Pass, "{row:?}");
    let both = r.motions(0).unwrap();
    assert_eq!(both.len(), 2);
    assert_eq!(row.work, both[0].work + row.control.work);
    for m in both {
        verify_costs(&t, m);
        let w = m.windows.as_ref().unwrap();
        assert_eq!(w.steps.len(), 21);
        // 独立计算切口的五次变道进度，包含在同一坐标下的主体和跨缝包络中。
        for i in (1..21).step_by(2) {
            let u = (i + 1) as f64 / 22.;
            let x = -1. + 2. * u * u * u * (10. - 15. * u + 6. * u * u);
            for step in &w.steps[i - 1..=i + 1] {
                let TrackOutcome::Covered(bounds) = step.geometry.tracks.outcome else {
                    panic!("缺少轮迹证明");
                };
                let [lo, hi] = bounds.rear_m[0];
                assert!(lo <= x && x <= hi, "{i} {lo} {x} {hi}");
            }
        }
    }
    let knots = both[1].witness.knots();
    assert_eq!(knots[0].state[0], 0.);
    assert_eq!(knots.last().unwrap().at_mm, 55_000);
    assert_eq!(knots.last().unwrap().state[0], 0.005);
    assert!(both[1].minima[1].unwrap().metres[1] < both[0].minima[1].unwrap().metres[0]);
}

#[test]
fn an_arc_uses_the_original_time_budget_for_control_and_its_independent_review() {
    let net = arc(100., 79., 10., false);
    for (rate, expected) in [(0.01, Verdict::Pass), (0.0005, Verdict::Fail)] {
        let active = ActiveBody {
            entry: [[0.; 2]; 3],
            exit: [[0.005; 2], [0.; 2], [0.; 2]],
            rates: [rate, 0., 0.],
            ..support::active()
        };
        let mut t = along(&net, [10_000, 89_000], 6.);
        t.strategy = Strategy::VariableBody(&active);
        let cases = [t];
        let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let row = r.entries()[0];
        let motions = r.motions(0).unwrap();
        assert_eq!(
            row.selected,
            expected,
            "{row:?} {:?}",
            motions
                .iter()
                .map(|m| (&m.gaps, m.stopped, m.work))
                .collect::<Vec<_>>()
        );
        assert_eq!(row.reference, Verdict::Pass);
        assert_eq!(row.work, motions[0].work + row.control.work);
        if expected == Verdict::Pass {
            let last = &motions[1];
            assert_eq!(last.windows.as_ref().unwrap().steps.len(), 31);
            assert_eq!(last.witness.knots().last().unwrap().state[0], 0.005);
            verify_costs(&t, last);
        } else {
            assert!(matches!(
                row.control.exclusions[0],
                Some(Exclusion::Rate { .. })
            ));
            assert!(row.control.review_work > 0);
        }
    }
}

#[test]
fn scoped_work_preserves_cancellation_and_rejects_invalid_ranges_and_nesting() {
    fn require_send_sync<T: Send + Sync>() {}
    require_send_sync::<MeasurementBudget<'_>>();
    let net = arc(100., 79., 10., false);
    let t = along(&net, [10_000, 89_000], 6.);
    let stop = Cancellation::default();
    let mut budget = MeasurementBudget::new(t.limits.work, &stop);
    let window = GeometryWindow {
        travel_mm: [5_000, 10_000],
        projection_mm: [9_250, 31_800],
    };
    for bad in [
        GeometryWindow {
            travel_mm: [7, 6],
            ..window
        },
        GeometryWindow {
            travel_mm: [0, 79_001],
            ..window
        },
        GeometryWindow {
            projection_mm: [0, 99_001],
            ..window
        },
        GeometryWindow {
            projection_mm: [4_000, 4_000],
            ..window
        },
    ] {
        assert_eq!(
            budget.in_window(&t.track, bad, |_| ()),
            Err(Failure::InvalidInput)
        );
    }
    let (used, audit) = budget
        .in_window(&t.track, window, |child| {
            assert_eq!(
                child.in_window(&t.track, window, |_| ()),
                Err(Failure::InvalidInput)
            );
            assert!(matches!(
                child.section(&net, &t.track, [4_999_999_999, 5_000_000_000]),
                Err(SectionError::Geometry(Failure::InvalidInput))
            ));
            stop.cancel();
            let g = child.geometry(&net, &t.track, t.steering, t.body);
            assert!(!g.feasible());
            assert_eq!(g.tracks.work + g.sweep.work, 0);
            child.used()
        })
        .unwrap();
    assert_eq!(audit, ProjectionAudit::default());
    assert_eq!(budget.used(), 5 + used);
    assert!(stop.is_cancelled());
}

#[test]
fn a_second_motion_cannot_reuse_the_first_motions_space_or_work() {
    let net = segmented(false);
    let active = ActiveBody {
        entry: [[0.; 2]; 3],
        exit: [[0.005; 2], [0.; 2], [0.; 2]],
        ..support::active()
    };
    let mut t = along(&net, [10_000, 65_000], 2.6);
    t.strategy = Strategy::VariableBody(&active);
    let cases = [t];
    let result = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let work = result.entries()[0].work;
    let pair = result.motions(0).unwrap();
    assert_eq!(pair.len(), 2);
    assert!(
        pair.iter()
            .all(|x| x.windows.as_ref().unwrap().steps.len() == 21)
    );
    let rows = 1 + 2 * (16 + 21);
    let bytes = 512 + 2 * (4096 + 21 * size_of::<WindowStep<'_>>() as u32);
    for (work, rows, bytes, limit, verdict) in [
        (work, rows, bytes, None, Verdict::Pass),
        (work - 1, rows, bytes, None, Verdict::Unproven),
        (
            work,
            rows - 1,
            bytes,
            Some(ReportLimit::Rows),
            Verdict::Unproven,
        ),
        (
            work,
            rows,
            bytes - 1,
            Some(ReportLimit::Bytes),
            Verdict::Unproven,
        ),
    ] {
        let cases = [Trial {
            limits: Limits {
                work,
                rows,
                bytes,
                ..Limits::MAX
            },
            ..t
        }];
        let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let row = report.entries()[0];
        assert_eq!(row.selected, verdict, "{row:?}");
        assert_eq!(row.report_limit, limit);
        if limit.is_some() {
            assert_eq!(row.reference, Verdict::Unproven);
            assert!(report.motions(0).unwrap().is_empty());
        } else {
            assert_eq!(row.work, work);
            assert_eq!(row.reference, Verdict::Pass);
        }
    }
}

#[test]
fn the_final_millimetre_has_a_closed_seam_and_a_separate_main_window() {
    let net = arc(100., 79., 10., false);
    let t = along(&net, [40_000, 45_001], 6.);
    let cases = [t];
    let report = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let m = &report.motions(0).unwrap()[0];
    let w = m.windows.as_ref().unwrap();
    assert_eq!(w.mode, WindowMode::Projection);
    assert_eq!(w.steps.len(), 3);
    assert_eq!(w.steps[1].kind, WindowKind::Seam(5_000));
    assert_eq!(
        w.steps[1].window,
        GeometryWindow {
            travel_mm: [4_000, 5_001],
            projection_mm: [38_250, 56_801]
        }
    );
    assert_eq!(
        w.steps[2].window,
        GeometryWindow {
            travel_mm: [5_000, 5_001],
            projection_mm: [39_250, 56_801]
        }
    );
    assert_eq!(m.verdict, Verdict::Pass);
    verify_costs(&t, m);
}

#[test]
fn equal_work_on_a_long_arc_can_exhaust_one_direction_only() {
    use std::num::NonZeroUsize;

    let net = arc(100., 79., 10., false);
    let mut cases = [
        along(&net, [10_000, 89_000], 6.),
        along(&net, [89_000, 10_000], 6.),
        along(&net, [10_000, 89_000], 4.2),
        along(&net, [89_000, 10_000], 4.2),
        along(&net, [10_000, 89_000], 2.6),
        along(&net, [89_000, 10_000], 2.6),
    ];
    for (i, t) in cases.iter_mut().enumerate() {
        t.key.journey = i as u64;
        t.key.model = (i / 2 + 1) as u64;
        if i >= 4 {
            t.body.rear_overhang_m = 3.;
        }
    }
    let stop = Cancellation::default();
    let mut equal = cases;
    let mut grouped = cases;
    for (i, t) in equal.iter_mut().enumerate() {
        t.limits.work = 198_841;
        grouped[i].limits.work = [400_000, 100_000, 80_000][i / 2];
    }
    let a = analyze(&net, Request::Trials(&equal), &stop).unwrap();
    let b = prepare(&net, Request::Trials(&grouped), RequestLimits::MAX, &stop)
        .unwrap()
        .run(NonZeroUsize::new(3).unwrap())
        .unwrap();
    let cold = analyze(&net, Request::Trials(&cases), &stop).unwrap();
    assert!(b.reservation().work < a.reservation().work);
    assert_eq!(a.entries()[0].work, 198_841);
    assert_eq!(a.entries()[0].selected, Verdict::Unproven);
    assert!(a.motions(0).unwrap()[0].stopped.is_some());
    assert_eq!(a.entries()[1..], cold.entries()[1..]);
    assert_eq!(b.entries(), cold.entries());
    for i in 0..cases.len() {
        assert_eq!(b.motions(i), cold.motions(i));
        assert_eq!(b.entries()[i].selected, Verdict::Pass);
    }
}

#[test]
fn two_roots_on_one_surface_cannot_be_hidden_by_either_local_window() {
    for grade in [0., 0.01] {
        let curve = RoadEditingCurveProgram::try_new(
            point(0.),
            vec![
                RoadEditingCurveSegment::line(point(20.)),
                RoadEditingCurveSegment::circular_arc(30., 50., 0.).unwrap(),
                RoadEditingCurveSegment::circular_arc(40., 300., grade).unwrap(),
            ],
        )
        .unwrap();
        let net = support::curve_road(curve, SpatialBuildOption::Omit, &[], false, false);
        let mut t = trial(&net);
        // 该点远在车道以外。只验证投影歧义，不能用任一局部解产生路面高度。
        t.track.trace = RearAxleTrace::Line(RearAxleLine {
            start_xz_m: [100., 10.],
            heading_xz: [0., 1.],
            length_mm: 0,
        });
        let stop = Cancellation::default();
        let cases = [t];
        let r = analyze(&net, Request::Trials(&cases), &stop).unwrap();
        let m = &r.motions(0).unwrap()[0];
        assert_eq!(r.entries()[0].selected, Verdict::Unproven);
        let conflict = m.initial_projection.conflict.expect("two roots");
        let [first, second] = conflict.stations_m;
        assert!(first[0] <= 10. && 10. <= first[1]);
        assert!(first[1] < 18. && 75. < second[0] && second[1] < 89.);
        // 第一个根位于水平直线，第二个根位于末段，分别覆盖等高和不同高程。
        let rows = net.station_mapping().surface_spans(t.track.corridor);
        assert_eq!(rows[0].jets[0][1], 0.);
        assert_eq!(rows.last().unwrap().jets[1][1], (40. * grade) as f32);
        assert!(m.windows.is_none());
        let mut budget = MeasurementBudget::new(t.limits.work, &stop);
        for projection_mm in [[1_000, 18_000], [75_000, 89_000]] {
            let window = GeometryWindow {
                travel_mm: [0, 0],
                projection_mm,
            };
            let (result, audit) = budget
                .in_window(&t.track, window, |b| {
                    b.section(&net, &t.track, [0; 2]).map(|_| ())
                })
                .unwrap();
            assert_eq!(result, Err(SectionError::Geometry(Failure::Projection)));
            assert_eq!(audit.conflict, Some(conflict));
        }
    }
}
