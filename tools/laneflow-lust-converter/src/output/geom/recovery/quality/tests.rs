use super::*;

fn minimum_upper(lines: &[[Vec3; 2]], upper: impl Fn(Vec3, Vec3) -> f64) -> f64 {
    lines
        .iter()
        .map(|&[a, b]| upper(a, b))
        .fold(f64::INFINITY, f64::min)
}

fn exhaustive_fit(curves: &[Control], source: &[Vec3]) -> Fit {
    let source_lines: Vec<[_; 2]> = source.windows(2).map(|w| [w[0], w[1]]).collect();
    let parts: Vec<_> = curves
        .iter()
        .flat_map(|c| {
            (0..STEPS).map(move |k| {
                restricted(
                    [c[0], c[1], c[2], c[3]],
                    k as f64 / STEPS as f64,
                    (k + 1) as f64 / STEPS as f64,
                )
            })
        })
        .collect();
    let chords: Vec<_> = parts.iter().map(|p| [p[0], p[3]]).collect();

    let distance = |point, a, b| {
        if a == b {
            norm(sub(point, a))
        } else {
            distance_to_chord(point, a, b)
        }
    };
    let mut reverse = 0.0_f64;
    for [a, b] in &source_lines {
        for k in 0..STEPS {
            let at = |j| add(*a, scale(sub(*b, *a), j as f64 / STEPS as f64));
            let (left, right) = (at(k), at(k + 1));
            reverse = reverse.max(minimum_upper(&chords, |a, b| {
                distance(left, a, b).max(distance(right, a, b))
            }));
        }
    }
    let error = parts.iter().fold(0.0_f64, |max, &part| {
        max.max(chord_error(part, part[0], part[3]))
    });
    Fit {
        curve_to_source_estimate_m: parts.iter().fold(0.0_f64, |max, part| {
            max.max(minimum_upper(&source_lines, |a, b| {
                part.iter()
                    .fold(0.0_f64, |worst, &p| worst.max(distance(p, a, b)))
            }))
        }),
        source_to_curve_estimate_m: reverse + error,
    }
}

#[test]
fn both_fit_directions_match_exhaustive_reduction_bit_for_bit() {
    for n in 0..16 {
        let t = f64::from(n) * 0.37;
        let source = [
            [0.0; 3],
            [1.1, libm::sin(t), 0.6],
            [2.2, 0.0, libm::cos(t + 0.3)],
        ];
        let mut curves = line_controls(&source);
        curves[0][1][1] += libm::sin(t);
        curves[1][2][2] -= libm::cos(t);
        // 同点控制段也参与反向距离的全枚举。
        curves.push([source[2]; 6]);
        let expected = exhaustive_fit(&curves, &source);
        for actual in [
            fit(&curves, &source, &mut Units(u64::MAX)).unwrap(),
            review_fit(&curves, &source, &mut Units(u64::MAX)).unwrap(),
        ] {
            assert_eq!(
                actual.curve_to_source_estimate_m.to_bits(),
                expected.curve_to_source_estimate_m.to_bits(),
                "curve to source, case {n}"
            );
            assert_eq!(
                actual.source_to_curve_estimate_m.to_bits(),
                expected.source_to_curve_estimate_m.to_bits(),
                "source to curve, case {n}"
            );
        }
    }
}

/// 直线的两个方向都是零、长度精确；端点在来源上的弯曲段须计入弦内部的偏离。
#[test]
fn fit_and_length_have_known_values_for_a_straight_and_a_bowed_curve() {
    let ends = [[0.0; 3], [3.0, 0.0, 0.0]];
    let straight = line_controls(&ends);
    let zero = Fit {
        curve_to_source_estimate_m: 0.0,
        source_to_curve_estimate_m: 0.0,
    };
    let review = |curves: &[Control], source: &[Vec3]| {
        review_fit(curves, source, &mut Units(u64::MAX)).unwrap()
    };
    assert_eq!(review(&straight, &ends), zero);
    assert_eq!(length_estimates(&straight), [3.0; 2]);

    let bowed: Control = [
        [0.0; 3],
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 1.0],
        [1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
    ];
    // 曲线中点离弦 0.75 m。
    let fit = review(&[bowed], &[bowed[0], bowed[3]]);
    assert!(fit.curve_to_source_estimate_m >= 0.75, "{fit:?}");
    assert!(fit.source_to_curve_estimate_m > 0.1, "{fit:?}");

    // 来源折点落在一条弦的内部，两条折线重合。
    let chord = [[0.0; 3], [2.0, 0.0, 0.0]];
    let source = [chord[0], [1.0, 0.0, 0.0], chord[1]];
    assert_eq!(
        polyline_fit(&chord, &source, &mut Units(u64::MAX)),
        Some(zero)
    );
}

/// 曲线多、离来源有远有近时，复核按块跳过大部分弦，数值仍与全枚举逐位相同。
#[test]
fn review_fit_skips_distant_curves_without_changing_either_direction() {
    for n in 0..24 {
        let phase = f64::from(n) * 0.61;
        // 路网坐标约在 14 km 以内；来源来回折返，使相距较远的曲线段也可能成为最近目标。
        let origin = [f64::from(n % 3) * 7_000.0, f64::from(n % 2) * -40.0, 900.0];
        let path = |steps: u32, wobble: f64| -> Vec<Vec3> {
            (0..=steps)
                .map(|i| {
                    let s = f64::from(i) / f64::from(steps);
                    let turn = libm::sin(s * 9.0 + phase);
                    add(
                        origin,
                        [
                            30.0 * turn,
                            0.2 * s,
                            6.0 * s + wobble * libm::cos(s * 53.0 + phase),
                        ],
                    )
                })
                .collect()
        };
        let source = path(5 + n % 4, 0.0);
        let mut curves = line_controls(&path(37, 0.15 * f64::from(n % 5)));
        curves[7][1][2] += libm::cos(phase);
        curves.push([source[2]; 6]);
        let actual = review_fit(&curves, &source, &mut Units(u64::MAX)).unwrap();
        let expected = exhaustive_fit(&curves, &source);
        assert_eq!(
            actual.score().map(f64::to_bits),
            expected.score().map(f64::to_bits),
            "case {n}"
        );
        assert_eq!(actual, expected, "case {n}");
    }
}

#[test]
fn underflowing_nonzero_chords_preserve_one_and_two_nan_endpoint_distances() {
    let tiny = line_controls(&[[0.0; 3], [1e-200, 0.0, 0.0]]);
    for (end, expected_reverse) in [([1.0, 0.0, 0.0], 1.0), ([0.0, 1.0, 0.0], f64::INFINITY)] {
        let source = [[0.0; 3], end];
        let expected = exhaustive_fit(&tiny, &source);
        assert_eq!(expected.source_to_curve_estimate_m, expected_reverse);
        assert_eq!(fit(&tiny, &source, &mut Units(u64::MAX)), Some(expected));
        assert_eq!(
            review_fit(&tiny, &source, &mut Units(u64::MAX)),
            Some(expected)
        );
    }
}

#[test]
fn fit_charges_each_evaluated_distance_and_stops_at_the_limit() {
    let source = [[0.0; 3], [1.0, 0.5, 1.0], [3.0, 0.0, 1.5]];
    let curves = line_controls(&source);
    let mut unlimited = Units(u64::MAX);
    let expected = fit(&curves, &source, &mut unlimited).unwrap();
    let used = u64::MAX - unlimited.0;
    let exhaustive = curves.len() * (source.len() - 1) * STEPS * (4 + STEPS * 2);
    assert!(used > 0 && used < exhaustive as u64);

    let mut exact = Units(used);
    assert_eq!(fit(&curves, &source, &mut exact), Some(expected));
    assert_eq!(exact.0, 0);
    let mut short = Units(used - 1);
    assert_eq!(fit(&curves, &source, &mut short), None);
    assert_eq!(short.0, 0);

    let mut review = Units(exhaustive as u64);
    assert_eq!(review_fit(&curves, &source, &mut review), Some(expected));
    assert_eq!(review.0, 0);
    let mut short = Units(exhaustive as u64 - 1);
    assert_eq!(review_fit(&curves, &source, &mut short), None);
    assert_eq!(short.0, 0);
}
