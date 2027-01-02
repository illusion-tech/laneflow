//! 解析对照只读来源中的抛物线参数，独立求解轴距和轮廓极值。
//! 不调用产品的区间运算、姿态、投影、下轮廓细分或单轮余量函数。
use super::*;
use laneflow_static_network::{SharedNetworkRevision, vehicle::RearAxleTrace};

pub(super) fn check_midpoint(
    net: &SharedNetworkRevision,
    mut t: Trial<'_>,
    curve: f64,
    grade: f64,
) {
    let RearAxleTrace::Line(mut line) = t.track.trace else {
        unreachable!()
    };
    let [dx, dz] = line.heading_xz;
    let norm = (dx * dx + dz * dz).sqrt();
    let (u, v) = (dz / norm, -dx / norm);
    line.start_xz_m[0] += dx / norm;
    line.start_xz_m[1] += u;
    line.length_mm = 0;
    t.track.trace = RearAxleTrace::Line(line);
    let z = line.start_xz_m[1];
    let l = t.track.axles.wheelbase_m;
    let w = t.track.axles.half_track_m;
    // y(z)=cz²+gz。左右辅助点平均比中心高 c(wv)²，两轴等量抵消。
    // 以轴距的水平投影 d 为未知量，由三维长度约束二分求根。
    let c = curve / 2_000.;
    let slope = |d: f64| grade + c * (2. * z + u * d);
    let (mut lo, mut hi) = (0_f64, l);
    for _ in 0..60 {
        let d = lo.midpoint(hi);
        let rise = d * u * slope(d);
        if d * d + rise * rise < l * l {
            lo = d;
        } else {
            hi = d;
        }
    }
    let d = lo.midpoint(hi);
    let p = slope(d);
    let n = (1. + p * p).sqrt();
    // 两轴间割平面法向 (0,1,-p)/n。刚体点的竖直间隙只依赖其 z 偏移和局部高度。
    let delta = |a: f64, b: f64, h: f64| (a * u + b * v / n) * d / l - h * p / n;
    let offset = w * v;
    let gap = |delta: f64, h: f64| {
        t.track.axles.reference_height_m + c * offset * offset + h * n + c * delta * (u * d - delta)
    };
    let mut expected = [0.; 13];
    let mut compression = [0.; 4];
    for (i, (a, b)) in [(l, w), (l, -w), (0., w), (0., -w)].into_iter().enumerate() {
        compression[i] = t.wheels[i].zero_m[0] - gap(delta(a, b, 0.), 0.);
        expected[2 * i] = t.wheels[i].compression_m - compression[i];
        expected[2 * i + 1] = t.wheels[i].droop_m + compression[i];
    }
    let Coupling::IndependentAxles { front_m, rear_m } = t.coupling;
    expected[8] = front_m - (compression[0] - compression[1]).abs();
    expected[9] = rear_m - (compression[2] - compression[3]).abs();
    let width = t.body.half_width_m;
    for (i, [a, b]) in [
        [l, t.body.front_from_rear_m],
        [0., l],
        [-t.body.rear_overhang_m, 0.],
    ]
    .into_iter()
    .enumerate()
    {
        let h = t.underside_m[i][0];
        let ends = [
            delta(a, -width, h),
            delta(a, width, h),
            delta(b, -width, h),
            delta(b, width, h),
        ];
        let left = ends.into_iter().fold(f64::INFINITY, f64::min);
        let right = ends.into_iter().fold(f64::NEG_INFINITY, f64::max);
        // 矩形在线性映射下覆盖闭区间。二次式最小值只需检查两端及区间内的驻点。
        let critical = (0.5 * u * d).clamp(left, right);
        expected[10 + i] = gap(left, h).min(gap(right, h)).min(gap(critical, h));
    }
    let cases = [t];
    let r = analyze(net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    assert_eq!(r.entries()[0].selected, Verdict::Pass);
    for (m, exact) in r.motions(0).unwrap()[0].minima.into_iter().zip(expected) {
        let m = m.unwrap();
        let [a, b] = m.metres;
        assert!(
            a <= exact && exact <= b,
            "{curve} {grade} {l} {w} {dx} {dz} {m:?} {exact}"
        );
        assert_eq!(m.upper_at.travel_nm, [0; 2]);
        assert_eq!(m.lower_at.travel_nm, [0; 2]);
    }
}

#[test]
fn exact_micrometre_fixture_and_outward_enclosures_keep_distinct_boundary_rules() {
    use laneflow_static_network::vehicle::Wheel;
    // 精确平路，轴间平底在零位刚好接触，其余部位净空均为正。
    // 直接按整数微米的垂向位移计算，独立于建网后的连续几何误差。
    let ground = Constraint::Ground(Part::BetweenAxles);
    let droop = Constraint::Droop(Wheel::FrontLeft);
    for (um, under, wheel) in [
        (0, Verdict::Fail, Verdict::Pass),
        (500, Verdict::Pass, Verdict::Pass),
        (1_000, Verdict::Pass, Verdict::Pass),
        (1_001, Verdict::Pass, Verdict::Fail),
    ] {
        let exact = |v: i32| [f64::from(v) / 1e6; 2];
        assert_eq!(ground.classify(exact(um)), under);
        assert_eq!(droop.classify(exact(1_000 - um)), wheel);
    }
    // 原路面含量化和插值误差，取等时不能宣称精确接触或合格。
    let net = road(0., 0., SpatialBuildOption::Omit);
    let mut t = trial(&net);
    t.underside_m[1] = [-0.55; 2];
    for wheel in &mut t.wheels {
        wheel.droop_m = 0.001;
    }
    for (lift, expected) in [
        (0., Verdict::Unproven),
        (0.0005, Verdict::Pass),
        (0.001, Verdict::Unproven),
    ] {
        let state = [[lift; 2], [0.; 2], [0.; 2]];
        let active = ActiveBody {
            domain: state,
            entry: state,
            exit: state,
            rates: [0.; 3],
            ..support::active()
        };
        let mut variable = t;
        variable.strategy = Strategy::VariableBody(&active);
        variable.limits.work = 12_000;
        let cases = [variable];
        let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let row = r.entries()[0];
        let motions = r.motions(0).unwrap();
        assert_eq!(row.reference, Verdict::Unproven, "{lift} {row:?}");
        assert!(motions[0].stopped.is_none());
        assert_eq!(motions[0].minima.iter().flatten().count(), 13);
        let touch = motions[0].minima[11].unwrap();
        assert!(touch.metres[0] <= 0. && touch.metres[1] >= 0.);
        assert_eq!(row.selected, expected, "{lift} {row:?}");
        if lift > 0. {
            let m = &motions[1];
            assert_eq!(m.minima[11].unwrap().constraint, ground);
            assert!(m.minima[11].unwrap().metres[0] > 0.);
            for i in [1, 3, 5, 7] {
                let wheel = m.minima[i].unwrap();
                assert_eq!(wheel.constraint.classify(wheel.metres), expected);
            }
        }
    }
    // 同一份工作额度内，参考运动触地取等、最高位伸张取等都未核清，仍可找到内部解。
    let domain = [[0., 0.001], [0.; 2], [0.; 2]];
    let active = ActiveBody {
        domain,
        entry: domain,
        exit: domain,
        ..support::active()
    };
    t.strategy = Strategy::VariableBody(&active);
    t.limits.work = 12_000;
    let cases = [t];
    let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
    let row = r.entries()[0];
    assert_eq!(row.reference, Verdict::Unproven);
    assert_eq!(row.selected, Verdict::Pass, "{row:?}");
    assert_eq!(row.search, Search::ControlledWitness);
    assert!(row.control.attempts >= 2);
    let m = &r.motions(0).unwrap()[1];
    for knot in m.witness.knots() {
        assert_eq!(knot.state, [0.0005, 0., 0.]);
    }
    assert!(
        m.minima
            .iter()
            .flatten()
            .all(|v| v.constraint.classify(v.metres) == Verdict::Pass)
    );
    println!(
        "flat contact work={} reference={} control={} attempts={}",
        row.work,
        r.motions(0).unwrap()[0].work,
        row.control.work,
        row.control.attempts
    );
}

#[test]
fn lifting_over_a_crest_must_not_invent_overhead_clearance() {
    let net = road(-1., 0., SpatialBuildOption::Omit);
    let domain = [[0.001; 2], [0.; 2], [0.; 2]];
    let active = ActiveBody {
        domain,
        entry: domain,
        exit: domain,
        ..support::active()
    };
    for (roof, expected) in [(2.04575, Verdict::Unproven), (2.047, Verdict::Pass)] {
        let mut t = trial(&net);
        t.underside_m[1] = [-0.546; 2];
        t.surroundings.as_mut().unwrap().interior_m[1][1] = roof;
        t.strategy = Strategy::VariableBody(&active);
        let cases = [t];
        let r = analyze(&net, Request::Trials(&cases), &Cancellation::default()).unwrap();
        let row = r.entries()[0];
        let m = r.motions(0).unwrap();
        assert_eq!(row.reference, Verdict::Fail);
        assert!(m[0].surroundings_checked);
        assert!(m[1].minima[11].unwrap().metres[0] > 0.);
        assert_eq!(m[1].surroundings_checked, expected == Verdict::Pass);
        assert!(m[0].volume_gap.is_none());
        assert_eq!(
            m[1].volume_gap.map(|gap| gap.axis),
            (expected == Verdict::Unproven).then_some(Axis::Y)
        );
        assert_eq!(row.selected, expected, "{roof} {row:?}");
    }
}
