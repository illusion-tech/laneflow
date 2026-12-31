//! G1-C 与固定偏移对照。原查询保留，隔离入口和正式入口都只给一次完整候选一份预算。
use super::*;

#[test]
fn parallel_trace_keeps_the_entire_turn_and_independent_body_budget() {
    use laneflow_static_network::{
        attestation_fixtures::parallel_geometry,
        vehicle::{BodyEnvelope, GeometryWorkLimits, SweepOutcome},
    };
    let body = BodyEnvelope {
        rear_overhang_m: 1.5,
        front_from_rear_m: 9.5,
        half_width_m: 1.275,
        heights_m: [-0.35, 3.],
    };
    let mut count = 0;
    for grade in [0., 0.02, -0.02] {
        let saved = save_road(bend(grade, -24., 6), &[5.], &[]);
        let [control, n] = paired(&saved);
        for offset in [-0.4, 0.4] {
            for stations in [[15_137, 65_137], [65_137, 15_137]] {
                for network in [&control, &n] {
                    let mut q = query(network, MODELS[1], stations);
                    q.trace = RearAxleTrace::Corridor(CorridorTrace {
                        stations_mm: stations,
                        from_m: [offset; 2],
                        to_m: [offset; 2],
                    });
                    let result = prove(network, &q, LIMITS, TRACK_WORK_LIMIT);
                    if network.network_revision() != n.network_revision() {
                        assert!(
                            matches!(
                                result.outcome,
                                TrackOutcome::Unproven {
                                    reason: Failure::SteeringSeam,
                                    ..
                                }
                            ),
                            "{result:?}"
                        );
                        continue;
                    }
                    let run = |limits| parallel_geometry(network, &q, LIMITS, body, limits);
                    let r = run(GeometryWorkLimits::STANDARD);
                    assert_eq!(r.tracks, result);
                    assert!(
                        r.feasible(),
                        "grade={grade} offset={offset} stations={stations:?} {r:?}"
                    );
                    assert_eq!(
                        r.sweep,
                        network
                            .vehicle_geometry(&q, LIMITS, body, GeometryWorkLimits::STANDARD)
                            .sweep
                    );
                    let tracks = covered(r.tracks, 50_000);
                    let sweep = r.sweep.work;
                    assert_eq!(r.sweep.covered_prefix_mm, 50_000);
                    assert_eq!(r.sweep.unchecked_mm, None);
                    assert_eq!(run(GeometryWorkLimits { tracks, sweep }), r);
                    let t = run(GeometryWorkLimits {
                        tracks: tracks - 1,
                        sweep,
                    });
                    assert_eq!(t.sweep, r.sweep);
                    assert!(!t.feasible() && t.tracks.unchecked_mm.is_some());
                    let s = run(GeometryWorkLimits {
                        tracks,
                        sweep: sweep - 1,
                    });
                    assert_eq!(s.tracks, r.tracks);
                    assert!(!s.feasible() && s.sweep.unchecked_mm.is_some());
                    assert!(matches!(
                        s.sweep.outcome,
                        SweepOutcome::Unproven {
                            reason: Failure::WorkLimit,
                            ..
                        }
                    ));
                    eprintln!(
                        "parallel grade={grade} offset={offset} stations={stations:?} tracks={tracks} sweep={sweep}"
                    );
                }
                count += 1;
            }
        }
    }
    assert_eq!(count, 12);
}

#[test]
fn outward_offset_of_a_wide_front_axle_is_not_hidden_by_the_bound() {
    use laneflow_static_network::vehicle::Wheel;
    let saved = save_road(bend(0., -24., 6), &[3.5], &[]);
    let n = load(&compile(&saved, true).unwrap(), SpatialBuildOption::Omit);
    for (stations, wheel) in [
        ([34_000, 34_001], Wheel::FrontLeft),
        ([34_001, 34_000], Wheel::FrontRight),
    ] {
        let mut q = query(&n, MODELS[1], stations);
        q.trace = RearAxleTrace::Corridor(CorridorTrace {
            stations_mm: stations,
            from_m: [0.1; 2],
            to_m: [0.1; 2],
        });
        let r = prove(&n, &q, LIMITS, TRACK_WORK_LIMIT);
        assert_eq!(
            r.outcome,
            n.wheel_tracks(&q, LIMITS, TRACK_WORK_LIMIT).outcome
        );
        assert!(
            matches!(r.outcome, TrackOutcome::Outside { wheel: w, .. } if w == wheel),
            "{r:?}"
        );
    }
}

#[test]
fn real_outer_wheel_and_steering_violations_keep_their_witnesses() {
    use laneflow_static_network::vehicle::Wheel;
    for (radius, outer) in [(-24., Wheel::FrontLeft), (24., Wheel::FrontRight)] {
        let saved = save_road(bend(0., radius, 6), &[3.3], &[]);
        let n = load(&compile(&saved, true).unwrap(), SpatialBuildOption::Omit);
        // 平圆弧上，外前轮离参考线 sqrt(25²+6²)−24 米，超出半宽 1.65 米。
        let q = query(&n, MODELS[1], [34_000, 34_001]);
        let r = prove(&n, &q, LIMITS, TRACK_WORK_LIMIT);
        assert_eq!(
            r.outcome,
            n.wheel_tracks(&q, LIMITS, TRACK_WORK_LIMIT).outcome
        );
        assert!(
            matches!(r.outcome, TrackOutcome::Outside { wheel, .. } if wheel == outer),
            "{r:?}"
        );
    }
    let saved = save_road(bend(0., -24., 6), &[3.5], &[]);
    let n = load(&compile(&saved, true).unwrap(), SpatialBuildOption::Omit);
    for (limits, constraint) in [
        (
            SteeringLimits {
                max_angle_rad: 0.1,
                ..LIMITS
            },
            SteeringConstraint::Angle,
        ),
        (
            SteeringLimits {
                max_rate_rad_s: 0.01,
                ..LIMITS
            },
            SteeringConstraint::Rate,
        ),
    ] {
        let q = query(&n, MODELS[1], [24_000, 24_001]);
        let r = prove(&n, &q, limits, TRACK_WORK_LIMIT);
        assert_eq!(
            r.outcome,
            n.wheel_tracks(&q, limits, TRACK_WORK_LIMIT).outcome
        );
        assert!(
            matches!(r.outcome, TrackOutcome::Infeasible { constraint: c, .. } if c == constraint),
            "{r:?}"
        );
    }
}

#[test]
fn a_marginal_nominal_fit_keeps_the_source_uncertainty() {
    // 外前轮名义横距比半宽小不到 0.08 毫米，不能以名义间隙推定覆盖。
    let outer = 661_f64.sqrt() - 24.;
    assert!((0.0..0.000_08).contains(&(1.71 - outer)));
    let saved = save_road(bend(0., -24., 6), &[3.42], &[]);
    let n = load(&compile(&saved, true).unwrap(), SpatialBuildOption::Omit);
    let q = query(&n, MODELS[1], [34_000, 34_001]);
    for r in [
        n.wheel_tracks(&q, LIMITS, TRACK_WORK_LIMIT),
        prove(&n, &q, LIMITS, TRACK_WORK_LIMIT),
    ] {
        assert!(matches!(r.outcome, TrackOutcome::Unproven { .. }), "{r:?}");
    }
}

#[test]
fn offsets_binding_window_and_lane_eligibility_are_still_checked() {
    let saved = save_road(bend(0., -24., 6), &[3.5], &[]);
    let [a, b] = paired(&saved);
    let q = query(&b, MODELS[1], [25_000, 26_000]);
    let check = |q: &TrackQuery<'_>| prove(&b, q, LIMITS, TRACK_WORK_LIMIT);
    let stale = TrackQuery {
        revision: a.network_revision(),
        ..q
    };
    assert!(matches!(
        check(&stale).outcome,
        TrackOutcome::Unproven {
            reason: Failure::Binding,
            ..
        }
    ));
    let no_lanes = TrackQuery {
        traversable_lanes: &[],
        ..q
    };
    assert!(matches!(
        check(&no_lanes).outcome,
        TrackOutcome::Outside { .. }
    ));
    let cut = TrackQuery {
        station_window_mm: [24_000, 27_000],
        ..q
    };
    assert!(matches!(check(&cut).outcome, TrackOutcome::Unproven { .. }));
    for (from_m, to_m) in [
        ([0.; 2], [0.1; 2]),
        ([0.1, 0.2], [0.1, 0.2]),
        ([0., 0.1], [0.; 2]),
    ] {
        let offset = TrackQuery {
            trace: RearAxleTrace::Corridor(CorridorTrace {
                stations_mm: [25_000, 26_000],
                from_m,
                to_m,
            }),
            ..q
        };
        assert_eq!(
            check(&offset),
            b.wheel_tracks(&offset, LIMITS, TRACK_WORK_LIMIT)
        );
    }
}

fn covered(r: TrackReport, length: u64) -> u32 {
    assert!(matches!(r.outcome, TrackOutcome::Covered(_)), "{r:?}");
    assert_eq!(r.unchecked_mm, None);
    assert_eq!(r.covered_prefix_mm, length);
    assert!((1..=TRACK_WORK_LIMIT).contains(&r.work));
    r.work
}

fn budget(n: &SharedNetworkRevision, q: &TrackQuery<'_>, length: u64) -> u32 {
    let run = |limit| prove(n, q, LIMITS, limit);
    let r = run(TRACK_WORK_LIMIT);
    let needed = covered(r, length);
    assert_eq!(run(needed), r);
    assert_eq!(run(needed + 1), r);
    assert_eq!(run(u32::MAX), r);
    for available in [0, needed - 1] {
        let short = run(available);
        assert_eq!(short.work, available);
        assert!(
            matches!(
                short.outcome,
                TrackOutcome::Unproven {
                    reason: Failure::WorkLimit,
                    ..
                }
            ),
            "{short:?}"
        );
        let [start, end] = short.unchecked_mm.unwrap();
        assert!(start < end && end == length);
        assert_eq!(short.covered_prefix_mm, start);
    }
    needed
}

#[test]
fn one_metre_in_front_of_the_first_arc() {
    let saved = save_road(bend(0., -24., 6), &[3.5], &[]);
    for n in paired(&saved) {
        let q = query(&n, MODELS[1], [25_000, 26_000]);
        let r = n.wheel_tracks(&q, LIMITS, TRACK_WORK_LIMIT);
        assert_eq!(r.work, TRACK_WORK_LIMIT);
        assert_eq!(r.covered_prefix_mm, 312);
        assert_eq!(r.unchecked_mm, Some([312, 1000]));
        let used = budget(&n, &q, 1_000);
        eprintln!("single metre work={used} prefix_mm=1000");
    }
}

#[test]
fn narrow_lane_covers_both_sides_in_both_directions() {
    let mut total = 0;
    let mut peak = 0;
    for grade in [0., 0.02, -0.02] {
        let saved = save_road(bend(grade, -24., 6), &[3.5], &[]);
        let [a, b] = paired(&saved);
        for s in different(&a) {
            for range in [[s - 1_000, s], [s, s + 1_000]] {
                for model in MODELS {
                    for stations in [range, [range[1], range[0]]] {
                        for n in [&a, &b] {
                            let r = prove(n, &query(n, model, stations), LIMITS, TRACK_WORK_LIMIT);
                            peak = peak.max(covered(r, 1_000));
                            total += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(total, 2 * 228);
    eprintln!("single side checks={total} peak={peak}");
}

#[test]
fn full_interval_observes_every_seam_and_one_budget() {
    for width in [3.5, 5.] {
        let mut count = 0;
        let mut peak = 0;
        for grade in [0., 0.02, -0.02] {
            let saved = save_road(bend(grade, -24., 6), &[width], &[]);
            let [a, b] = paired(&saved);
            let other = load(&compile(&saved, true).unwrap(), SpatialBuildOption::Omit);
            let sites = different(&a);
            for model in MODELS {
                for stations in [[15_137, 65_137], [65_137, 15_137]] {
                    // 两个独立对照。只改端点仍耗尽预算，只改轮迹上界仍有转向接缝。
                    let before = check_full(&b, model, stations[0] > stations[1], &[]);
                    let r = prove(&a, &query(&a, model, stations), LIMITS, TRACK_WORK_LIMIT);
                    let first = sites.iter().map(|s| s.abs_diff(stations[0])).min().unwrap();
                    assert_eq!(
                        r.outcome,
                        TrackOutcome::Unproven {
                            reason: Failure::SteeringSeam,
                            range_mm: [first; 2]
                        }
                    );
                    assert_eq!(r.covered_prefix_mm, first);
                    assert_eq!(r.unchecked_mm, None);
                    let short = prove(&a, &query(&a, model, stations), LIMITS, r.work - 1);
                    assert_eq!(short.outcome, r.outcome);
                    assert_eq!(short.covered_prefix_mm, first);
                    assert!(short.unchecked_mm.is_some_and(|[start, end]| start >= first
                        && start < end
                        && end == 50_000));
                    let q = query(&b, model, stations);
                    let r = prove(&b, &q, LIMITS, TRACK_WORK_LIMIT);
                    assert_eq!(r, prove(&other, &q, LIMITS, TRACK_WORK_LIMIT));
                    let used = budget(&b, &q, 50_000);
                    eprintln!(
                        "full width={width} grade={grade} model={model:?} stations={stations:?} previous_stop_mm={before} work={used}"
                    );
                    peak = peak.max(used);
                    count += 1;
                }
            }
        }
        assert_eq!(count, 18);
        eprintln!("full width={width} covered={count} peak={peak}");
    }
}
