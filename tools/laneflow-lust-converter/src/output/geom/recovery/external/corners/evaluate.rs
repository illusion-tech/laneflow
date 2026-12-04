use super::*;

fn sample(points: &[Vec3], times: &[f64], index: &mut usize, t: f64) -> Vec3 {
    while *index + 1 < times.len() - 1 && times[*index + 1] < t {
        *index += 1;
    }
    let i = *index;
    add(
        points[i],
        scale(
            sub(points[i + 1], points[i]),
            (t - times[i]) / (times[i + 1] - times[i]),
        ),
    )
}

pub(super) struct Reference<'a> {
    points: &'a [Vec3],
    times: Vec<f64>,
}
impl<'a> Reference<'a> {
    pub fn new(points: &'a [Vec3]) -> Option<Self> {
        let mut times = Vec::with_capacity(points.len());
        station::stations(points, &mut times)?;
        Some(Self { points, times })
    }
}

pub(super) struct Score {
    pub objective: f64,
    pub penalty: f64,
    pub station_m: f64,
    pub eligible: bool,
    pub shape_only: bool,
}

pub(super) fn score(
    points: &[Vec3],
    times: &mut Vec<f64>,
    source: &Reference<'_>,
    clamps: [Option<Vec3>; 2],
    limits: Limits,
) -> Option<Score> {
    station::stations(points, times)?;
    let (mut i, mut j, mut a, mut b) = (0, 0, 0, 0);
    let mut max = 0.0_f64;
    let mut squares = 0.;
    let mut count = 0.;
    let mut previous = None;
    let mut forward = true;
    // 相邻归并站位之间的差是仿射的，最大偏差在折点；RMS 只用于优化顺序。
    while a < times.len() || b < source.times.len() {
        let t = times
            .get(a)
            .copied()
            .unwrap_or(2.)
            .min(source.times.get(b).copied().unwrap_or(2.));
        if times.get(a).is_some_and(|x| *x <= t) {
            a += 1;
        }
        if source.times.get(b).is_some_and(|x| *x <= t) {
            b += 1;
        }
        let p = sample(points, times, &mut i, t);
        let s = sample(source.points, &source.times, &mut j, t);
        if let Some((last, old)) = previous {
            forward &= dot(sub(p, last), sub(s, old)) >= 0.;
        }
        previous = Some((p, s));
        let delta = norm(sub(p, s));
        max = max.max(delta);
        squares += delta * delta;
        count += 1.;
    }
    let mut prior = None;
    let mut first = None;
    let mut shortest = f64::INFINITY;
    let mut worst_turn = 0.0_f64;
    let mut excess = 0.;
    let threshold = limits.direction_degrees() - 0.055;
    for w in points.windows(2) {
        let chord = sub(shapes::quant(w[1]), shapes::quant(w[0]));
        shortest = shortest.min(f64::from(quantized_chord_meters(
            quantize_vec3(w[0]),
            quantize_vec3(w[1]),
        )));
        if let Some(last) = prior {
            let turn = angle(last, chord).abs() / shapes::RAD;
            worst_turn = worst_turn.max(turn);
            excess += (turn - threshold).max(0.);
        } else {
            first = Some(chord);
        }
        prior = Some(chord);
    }
    let end_error = [first, prior]
        .into_iter()
        .zip(clamps)
        .filter_map(|(chord, clamp)| chord.zip(clamp))
        .map(|(chord, clamp)| angle(chord, clamp).abs() / shapes::RAD)
        .fold(0., f64::max);
    let penalty = (worst_turn - threshold).max(0.) * 0.075
        + excess * 0.007
        + (end_error - 0.945).max(0.) * 0.12
        + (limits.min_chord_m + 0.00035 - shortest).max(0.) * 3.;
    let station_m = station::with_rounding_bound(max, points);
    let objective = max + 0.12 * (squares / count).sqrt() + penalty + if forward { 0. } else { 1. };
    let geometry_ok = forward
        && worst_turn <= limits.direction_degrees() - 0.05
        && shortest > limits.min_chord_m
        && end_error <= END_CLAMP_DEGREES;
    let strict = station_m <= GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters();
    objective.is_finite().then_some(Score {
        objective,
        penalty,
        station_m,
        eligible: geometry_ok && strict,
        shape_only: geometry_ok && !strict && station_m <= source_shape::MAX_DEVIATION_M,
    })
}
