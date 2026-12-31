//! 从保存的三维走向和完整横断面恢复轮迹。不得从借道工具另取坡度或用演示折线代替路面。
use super::*;
use laneflow_static_network::vehicle::{HandoffSourceEvidence, HandoffSourceModule};

const FLEET: [AxleDimensions; 3] = [
    AXLES,
    AxleDimensions {
        wheelbase_m: 6.,
        half_track_m: 1.,
        ..AXLES
    },
    AxleDimensions {
        wheelbase_m: 6.,
        ..AXLES
    },
];

fn saved(curve: Program) -> OwnedRoadEditingSourceBuffer {
    save_lanes(
        curve,
        &[],
        (
            GeometryAccuracyProfile::Fine2Cm,
            GeometryDirectionProfile::Smooth1Deg,
        ),
        false,
        CrossSectionCoverage::Complete,
        0,
        [[8.; 2], [3.5; 2]],
    )
}

fn matches_source(
    network: &SharedNetworkRevision,
    bundle: &PortablePublicationCandidate,
    bytes: &OwnedRoadEditingSourceBuffer,
) -> bool {
    let checked = handoff_binding::checked_bundle(bundle);
    HandoffSourceEvidence::check(
        network,
        &checked,
        &[HandoffSourceModule {
            namespace: "city",
            document_key: "native",
            source_bytes: bytes.as_bytes(),
        }],
    )
    .is_ok()
}

// 两次编译均只接收保存的 LFRE 字节。读回时改变表现几何选项。
fn replay(bytes: &OwnedRoadEditingSourceBuffer) -> [std::sync::Arc<SharedNetworkRevision>; 2] {
    let [a, b] = std::array::from_fn(|_| publish(&compile_saved(bytes).unwrap(), "wheel-replay"));
    assert_eq!(
        a.canonical_artifact().bytes(),
        b.canonical_artifact().bytes()
    );
    assert_eq!(a.source_map().bytes(), b.source_map().bytes());
    assert_eq!(a.semantic_diff().bytes(), b.semantic_diff().bytes());
    let first = load_network(&a, SpatialBuildOption::Omit);
    let other = load_network(&b, SpatialBuildOption::RetainAvailable);
    assert!(matches_source(&first, &a, bytes));
    assert!(matches_source(&other, &b, bytes));
    [first, other]
}

// 横向水平，沿 z 线性参数化。直接从保存的四个控制点求高，不读制品中的拟合曲面。
fn elevation(bytes: &OwnedRoadEditingSourceBuffer) -> impl Fn(f64) -> f64 {
    let curve = read(bytes);
    assert_eq!(curve.segments().len(), 1);
    let RoadEditingCurveSegmentGeometry::CubicBezier {
        control_1,
        control_2,
        end,
    } = curve.segments()[0].geometry()
    else {
        unreachable!()
    };
    let pts = [curve.start(), control_1, control_2, end];
    assert_eq!(pts.map(|p| p.x()), [0.; 4]);
    assert_eq!(pts.map(|p| p.z()), [-30., -10., 10., 30.]);
    let [a, b, c, d] = pts.map(|p| p.y());
    move |z| {
        let t = (z + 30.) / 60.;
        assert!((0. ..=1.).contains(&t));
        let u = 1. - t;
        u * u * u * a + 3. * t * u * u * b + 3. * t * t * u * c + t * t * t * d
    }
}

fn crest_bytes(sign: f64) -> OwnedRoadEditingSourceBuffer {
    saved(
        Program::try_new(
            p(0., -0.45 * sign, -30.),
            vec![Segment::cubic_bezier(
                p(0., 0.15 * sign, -10.),
                p(0., 0.15 * sign, 10.),
                p(0., -0.45 * sign, 30.),
            )],
        )
        .unwrap(),
    )
}

#[test]
fn vertical_curve_replays_straight_oblique_and_reverse_wheel_tracks() {
    for sign in [1., -1., 0.] {
        let bytes = crest_bytes(sign);
        let networks = replay(&bytes);
        let height = elevation(&bytes);
        for axles in FLEET {
            for sine in [0.0_f64, 0.2, -0.2] {
                for dir in [-1., 1.] {
                    let sin = sine * dir;
                    let cos = (1. - sin * sin).sqrt() * dir;
                    let line = |z: f64, length_mm| RearAxleLine {
                        start_xz_m: [z * sin / cos, z],
                        heading_xz: [sin, cos],
                        length_mm,
                    };
                    let check = |z, mm| {
                        let results = networks.each_ref().map(|n| {
                            let q = TrackQuery {
                                axles,
                                ..query(n, line(z, mm))
                            };
                            n.wheel_tracks(&q, LIMITS, TRACK_WORK_LIMIT)
                        });
                        assert_eq!(results[0], results[1]);
                        assert_eq!(results[0].covered_prefix_mm, mm);
                        let TrackOutcome::Covered(pose) = results[0].outcome else {
                            panic!("{:?}", results[0])
                        };
                        pose
                    };
                    let sweep = check(-4. * dir, (8_000. / cos.abs()).ceil() as u64);
                    for z in [-3.5, 0., 3.5] {
                        let (expected, twist) =
                            line_pose(axles, z * sin / cos, z, sin, cos, &height);
                        check_pose(sweep, expected);
                        check_pose(check(z, 0), expected);
                        // 用闭式高差检查轮距的影响，再把同一姿态下四个轮心竖直投影回路面。
                        let [rear, forward, left, _] = expected;
                        let dz = axles.wheelbase_m * forward[2];
                        let delta = 2. * axles.half_track_m * (sign * dz * sin).abs() / 1_000.;
                        assert!((twist - delta).abs() < 1e-12);
                        for a in [0., axles.wheelbase_m] {
                            for j in [-axles.half_track_m, axles.half_track_m] {
                                let xw = rear[0] + a * forward[0] + j * left[0];
                                let zw = rear[2] + a * forward[2] + j * left[2];
                                assert!(xw.abs() < 4.);
                                assert!((height(zw) + sign * zw * zw / 2_000.).abs() < 1e-12);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn crossing_pose(n: &SharedNetworkRevision, z: f64, length_mm: u64) -> PoseBounds {
    let q = query(
        n,
        RearAxleLine {
            start_xz_m: [0., z],
            heading_xz: [0., -1.],
            length_mm,
        },
    );
    let report = n.wheel_tracks(&q, LIMITS, TRACK_WORK_LIMIT);
    let TrackOutcome::Covered(pose) = report.outcome else {
        panic!("{report:?}")
    };
    assert_eq!(report.covered_prefix_mm, length_mm);
    pose
}

// 两个独立来源沿同一组世界坐标求值。比较把任一走廊延伸为路口支承面时的结果。
#[test]
fn intersecting_centerlines_do_not_determine_a_shared_surface() {
    let [along_z, along_x] = [true, false].map(|along_z| {
        let point = |t| {
            if along_z {
                p(0., t * 0.02, t)
            } else {
                p(t, t * 0.02, 0.)
            }
        };
        let bytes = saved(Program::try_new(point(-30.), vec![Segment::line(point(30.))]).unwrap());
        replay(&bytes)
    });
    for (nz, nx) in along_z.iter().zip(&along_x) {
        let h = AXLES.reference_height_m;
        for n in [nz, nx] {
            enclosed(crossing_pose(n, 0., 0).rear_m[1], h);
        }
        // 两条参考线在原点相交且等高。离开原点 3 米，后轴仍在两条路幅内。
        let a = crossing_pose(nz, 3., 0).rear_m[1];
        let b = crossing_pose(nx, 3., 0).rear_m[1];
        enclosed(a, h + 0.060);
        enclosed(b, h);
        assert!(a[0] > b[1], "{a:?} {b:?}");
    }
}

#[test]
fn grades_outside_the_crossing_can_share_a_level_surface() {
    // 纵坡从 2% 以三次曲线收至零，中间 24 米等高，再平滑过渡至 2%。
    for along_z in [true, false] {
        let point = |t, y| if along_z { p(0., y, t) } else { p(t, y, 0.) };
        let bytes = saved(
            Program::try_new(
                point(-30., -0.12),
                vec![
                    Segment::cubic_bezier(point(-24., 0.), point(-18., 0.), point(-12., 0.)),
                    Segment::line(point(12., 0.)).with_smooth_entry(true),
                    Segment::cubic_bezier(point(18., 0.), point(24., 0.), point(30., 0.12))
                        .with_smooth_entry(true),
                ],
            )
            .unwrap(),
        );
        for n in replay(&bytes) {
            let sweep = crossing_pose(&n, 3., 3000);
            for z in [0., 1.5, 3.] {
                let (expected, _) = line_pose(AXLES, 0., z, 0., -1., |_| 0.);
                check_pose(sweep, expected);
                check_pose(crossing_pose(&n, z, 0), expected);
            }
        }
    }
}

#[test]
fn equal_revision_does_not_identify_the_exact_grade_source() {
    let pair = [2_f64, 2_f64.next_up()].map(|y| {
        let bytes = saved(
            Program::try_new(
                p(0., 0., 0.),
                vec![Segment::line(p(0., 1., 32.)), Segment::line(p(0., y, 64.))],
            )
            .unwrap(),
        );
        let candidate = publish(&compile_saved(&bytes).unwrap(), "wheel-replay");
        let network = load_network(&candidate, SpatialBuildOption::Omit);
        (bytes, candidate, network)
    });
    assert_ne!(read(&pair[0].0), read(&pair[1].0));
    assert_eq!(pair[0].2.network_revision(), pair[1].2.network_revision());
    for (i, (bytes, candidate, network)) in pair.iter().enumerate() {
        assert!(matches_source(network, candidate, bytes));
        assert!(!matches_source(network, candidate, &pair[1 - i].0));
    }
}

// 两次查询恰好在接缝处交接，可能都覆盖到端点。必须再检查跨接缝的转角。
#[test]
fn a_real_steering_jump_survives_grade_replay() {
    for grade in [0.0_f64, 0.02, -0.02] {
        let bytes = saved(
            Program::try_new(
                p(0., -16. * grade, -16.),
                vec![
                    Segment::line(p(0., 0., 0.)),
                    Segment::circular_arc(16., 80., grade).unwrap(),
                ],
            )
            .unwrap(),
        );
        let joint = (16_000. * libm::hypot(1., grade)).round() as u64;
        for n in replay(&bytes) {
            let outcome = |stations| {
                n.wheel_tracks(&corridor_query(&n, stations, 0.), LIMITS, TRACK_WORK_LIMIT)
                    .outcome
            };
            for side in [[joint - 1000, joint], [joint, joint + 1000]] {
                let hit = outcome(side);
                assert!(
                    matches!(hit, TrackOutcome::Covered(_)),
                    "{grade} {side:?} {hit:?}"
                );
            }
            for stations in [[joint - 1, joint + 1], [joint + 1, joint - 1]] {
                let hit = outcome(stations);
                assert!(
                    matches!(
                        hit,
                        TrackOutcome::Infeasible {
                            constraint: SteeringConstraint::Jump,
                            at_mm: [1, 1],
                            ..
                        }
                    ),
                    "{grade} {stations:?} {hit:?}"
                );
            }
        }
    }
}
