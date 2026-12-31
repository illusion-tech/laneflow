//! 只对读回的几何做镜像对照。左转不经过借道编制入口，也不生成左转制品。
use super::*;
use crate::road_editing::{
    geometry::Point3,
    native_bounds,
    native_curve::{HorizontalHeading, Law, NativeCurve, Scalar},
};
use RoadEditingCurveSegmentGeometry::Line;

fn budget() -> Budget {
    Budget {
        limit: 20_000_000,
        counts: Counts::default(),
    }
}

// 由来源的有符号曲率重新积分。关于 z 轴反射时，x 和曲率同时反号，坡面保持不变。
fn curves(program: &RoadEditingCurveProgram, mirror: bool) -> [NativeCurve; 3] {
    let segments = program.segments();
    assert_eq!(segments.len(), 5);
    assert!(segments[1..].iter().all(|s| s.smooth_entry()));
    let Line { end } = segments[0].geometry() else {
        unreachable!()
    };
    let sign = if mirror { -1. } else { 1. };
    let point = |p: RoadEditingPoint3| [sign * p.x(), p.y(), p.z()].map(Scalar::exact);
    let start = point(program.start());
    let mut at = point(end);
    // 入口导数来自整条直线的端点差，保留减法和归一化的区间误差。
    let mut heading =
        HorizontalHeading::from_derivative(std::array::from_fn(|d| at[d] - start[d])).unwrap();
    std::array::from_fn(|n| {
        let mut law = Law::from_input(segments[n + 1].geometry());
        if mirror {
            law.k0 = -law.k0;
            law.k1 = -law.k1;
        }
        let count = law.walk(|_, _| Ok(())).unwrap();
        let curve = NativeCurve::new(law, at, heading, count).unwrap();
        (at, heading) = curve.frame_at(1.).unwrap();
        curve
    })
}

fn check_joins(curves: &[NativeCurve; 3], chords: &[readback::Chord], k: f64, g: f64) {
    // 两段直线、两段回旋线和中间圆弧共四个接缝。每侧独立取切向和单侧曲率导数。
    let rates = [0., g, 0., -g, 0.];
    let joins = [0., k, k, 0.];
    let mut count = 0;
    for pair in chords.windows(2) {
        if pair[0].native.map(|v| v.0) == pair[1].native.map(|v| v.0) {
            continue;
        }
        assert_eq!(pair[0].endpoints[1], pair[1].endpoints[0]);
        assert_eq!(pair[0].along[1], pair[1].along[0]);
        let tangents = std::array::from_fn::<_, 2, _>(|side| {
            let chord = &pair[side];
            let index = count + side;
            let Some((segment, interval, bounds)) = chord.native else {
                assert!(index == 0 || index == 4);
                assert_eq!((joins[count], rates[index]), (0., 0.));
                return chord.direction;
            };
            assert_eq!(segment as usize, index);
            let curve = &curves[index - 1];
            let t = interval[1 - side];
            assert_eq!(t, (1 - side) as f64);
            let law = curve.law;
            assert_eq!(law.curvature(t).value, joins[count]);
            assert_eq!(
                (law.k1.value - law.k0.value) / law.length.value,
                rates[index]
            );
            let (p, h) = curve.vectors(t).unwrap();
            let [x, z] = chord.endpoints[1 - side];
            assert!(libm::hypot(p[0].value - x, p[2].value - z) <= bounds.position_error);
            let [a, b] = chord.direction;
            let dx = h[0].value - a;
            let dz = h[2].value - b;
            // LFCA 切向另经 f32 量化。按外包中实际采用的弦方向复核原生段的界。
            let [[x0, z0], [x1, z1]] = chord.endpoints;
            let length = libm::hypot(x1 - x0, z1 - z0);
            let drift = (a - (x1 - x0) / length).abs() + (b - (z1 - z0) / length).abs();
            assert!(libm::hypot(dx, dz) <= bounds.heading_error + drift);
            [h[0].value, h[2].value]
        });
        for d in 0..2 {
            assert!((tangents[0][d] - tangents[1][d]).abs() < 1e-6);
        }
        count += 1;
    }
    assert_eq!(count, 4);
}

#[test]
fn reflected_curve_recomputes_both_sides_of_every_join_and_the_sweep() {
    for (radius, transition, grade) in [(12, 4, 0.0005), (80, 32, 0.)] {
        let mut j = junction();
        j.grade_rate = grade;
        if radius == 80 {
            j.paths[0].shape = Shape::Right {
                radius_mm: 80_000,
                transition_mm: 32_000,
                straightening_mm: 0,
                verified_mm_s: 19_000,
            };
            for road in &mut j.roads {
                road.boundary_mm = road.boundary_mm.map(|v| v * 5);
            }
            j.pavement = Rectangle {
                min: [-200_000; 2],
                max: [200_000; 2],
            };
        }
        let mut work = budget();
        let surface = curve::Surface::new(&j).unwrap();
        let layout = source::Layout::build(&j, surface, &mut work).unwrap();
        let limits = layout.profile(profile());
        let trial = solve(&j).unwrap();
        let lfca = trial.objects().artifacts[0];
        let (output, native) =
            readback::compile(&layout, &limits, &trial.source, &mut work).unwrap();
        assert_eq!(output.canonical_artifact().bytes(), lfca);
        let mut routes =
            readback::read(&j, &layout, lfca, &native, Some(&trial.proof), &mut work).unwrap();
        let program = layout.connectors[0].curve.as_ref().unwrap();
        let right = curves(program, false);
        let left = curves(program, true);
        let k = 1. / f64::from(radius);
        let g = k / f64::from(transition);
        let steering = trial.paths()[0].steering.unwrap();
        assert!(steering.minimum_rear_radius_m <= f64::from(radius));
        assert!(steering.maximum_curvature_rate_per_m2 >= g);
        if radius == 80 {
            assert!((steering.maximum_curvature_rate_per_m2 - 1. / 2_560.).abs() < 1e-16);
        }
        for r in &mut j.roads {
            r.boundary_mm[0] *= -1;
            if r.heading == Heading::West {
                r.heading = Heading::East;
            }
        }
        assert!(matches!(solve(&j), Err(Failure::Geometry(0))));
        for edge in routes.iter_mut().flat_map(|r| &mut r.edges) {
            let is_turn = edge.id == layout.connectors[0].id;
            if is_turn {
                check_joins(&right, &edge.chords, -k, -g);
            }
            for chord in &mut edge.chords {
                chord.direction[0] *= -1.;
                for p in &mut chord.endpoints {
                    p[0] *= -1.;
                }
                if let Some((segment, [a, b], bounds)) = &mut chord.native {
                    let pts = chord
                        .endpoints
                        .map(|[x, z]| Point3::try_new(x, 0., z).unwrap());
                    let reflected =
                        native_bounds::measure(&left[*segment as usize - 1], None, *a, *b, pts)
                            .unwrap()
                            .unwrap();
                    bounds.midpoint[0] *= -1.;
                    assert_eq!(*bounds, reflected);
                    *bounds = reflected;
                }
            }
            if is_turn {
                check_joins(&left, &edge.chords, k, g);
            }
        }
        let mirrored = sweep::prove(
            &j,
            curve::Surface::new(&j).unwrap(),
            &layout,
            &routes,
            &mut work,
        )
        .unwrap();
        let mut expected = trial.proof;
        for c in &mut expected.paths[0].correspondence {
            c.bounds.midpoint[0] *= -1.;
        }
        assert_eq!(mirrored, expected);
    }
}

#[test]
fn discontinuity_on_either_side_of_the_arc_is_rejected_by_the_source_compiler() {
    let j = junction();
    let mut work = budget();
    for index in [1, 3] {
        let mut layout =
            source::Layout::build(&j, curve::Surface::new(&j).unwrap(), &mut work).unwrap();
        let limits = layout.profile(profile());
        let curve = layout.connectors[0].curve.as_mut().unwrap();
        let mut segments = curve.segments().to_vec();
        let [a, b] = if index == 1 { [0., -0.1] } else { [-0.1, 0.] };
        segments[index] = RoadEditingCurveSegment::clothoid(4., a, b, 0.)
            .unwrap()
            .with_smooth_entry(true);
        *curve = RoadEditingCurveProgram::try_new(curve.start(), segments).unwrap();
        let source = layout.write(&j, None, &limits).unwrap();
        assert!(matches!(
            readback::compile(&layout, &limits, &source, &mut work),
            Err(Failure::Compile(_))
        ));
    }
}

fn offset_grade() -> Junction {
    let mut j = junction();
    j.design.minimums.rear_mm = 400;
    j.design.default_vehicle = laneflow_static_contract::DesignVehicle {
        front_mm: 9_500,
        rear_mm: 1_500,
        width_mm: 2_550,
        length_mm: 10_000,
    };
    j.grade_rate = 0.0005;
    j.pavement = Rectangle {
        min: [-150_000; 2],
        max: [150_000; 2],
    };
    for (road, [x, z]) in j.roads.iter_mut().zip([
        [0, -55_000],
        [-55_000, 0],
        [-22_000, -55_000],
        [-22_000, 55_000],
    ]) {
        road.boundary_mm = [x - 42_600, z];
        road.outside_mm = 36_000;
    }
    j.paths[0].vehicle = j.design.default_vehicle;
    j.paths[0].shape = Shape::Right {
        radius_mm: 24_000,
        transition_mm: 10_000,
        straightening_mm: 0,
        verified_mm_s: 8_000,
    };
    j.speed_margin_mm_s = 600;
    j
}

#[test]
fn a_passenger_only_radius_cannot_replace_the_family_at_the_same_join() {
    let j = offset_grade();
    let good = solve(&j).unwrap();
    let mut work = budget();
    let mut layout =
        source::Layout::build(&j, curve::Surface::new(&j).unwrap(), &mut work).unwrap();
    let family = layout.connectors[0].turn().unwrap();
    assert_eq!(good.paths()[0].steering, Some(family));
    // 同路网运行时四点求高对照在第一处回旋线接圆弧时得到 23995 和 23994 mm。
    // 只动半径，重编 LFCA、LFSM、LFSD，提供完整且自洽的错误制品。
    assert!(family.minimum_rear_radius_m < 23.995);
    layout.connectors[0]
        .bend
        .as_mut()
        .unwrap()
        .minimum_rear_radius_m = 23.995;
    let limits = layout.profile(profile());
    assert!(matches!(
        readback::compile(&layout, &limits, &good.source, &mut work),
        Err(Failure::Compile(_))
    ));
    let source = layout.write(&j, Some(&good.proof), &limits).unwrap();
    let (changed, native) = readback::compile(&layout, &limits, &source, &mut work).unwrap();
    let objects = TrialObjects {
        artifacts: [
            changed.canonical_artifact().bytes(),
            changed.source_map().bytes(),
            changed.semantic_diff().bytes(),
        ],
        main: source.main.as_bytes(),
        corridor: None,
    };
    assert_ne!(objects.artifacts[0], good.objects().artifacts[0]);
    readback::read(
        &j,
        &layout,
        objects.artifacts[0],
        &native,
        Some(&good.proof),
        &mut work,
    )
    .unwrap();
    layout.connectors[0].bend = Some(family);
    assert!(matches!(
        readback::read(
            &j,
            &layout,
            objects.artifacts[0],
            &native,
            Some(&good.proof),
            &mut work
        ),
        Err(Failure::Stale)
    ));
    assert!(matches!(
        replay(&j, objects, &profile(), u64::MAX),
        Err(Failure::Stale)
    ));
    replay(&j, good.objects(), &profile(), u64::MAX).unwrap();
}

#[test]
fn front_root_needs_a_positive_derivative_bound_for_the_whole_design() {
    let mut j = offset_grade();
    // 只按小车外包估计坡度时 p < 1。车族的同一充分条件 1-p² 已不能证正。
    // 检查发生在开始构造曲线之前，不据此判定长车没有实际前向根。
    j.grade_rate = 1. / 160.;
    let mut small = j.clone();
    small.design.default_vehicle = NetworkVehicleDesign::PASSENGER.default_vehicle;
    small.paths[0].vehicle = small.design.default_vehicle;
    assert!(curve::Surface::new(&small).unwrap().slope < 1.);
    assert!(matches!(
        solve(&j),
        Err(Failure::Missing("支承面投影或前向根"))
    ));
}
