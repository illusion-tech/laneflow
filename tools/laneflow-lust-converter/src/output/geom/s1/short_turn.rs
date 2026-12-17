//! #790 固定端点平面折线的必要条件。几何推导见真实路网设计 §3.2。

use super::*;
use reshape::quality::Fit;

// 对 100 mm 的 f32 弦长检查下放 0.1 mm，对横向距离另留 1 mm 余量。
const CHORD_SLACK_M: f64 = 0.0001;
const DISTANCE_SLACK_M: f64 = 0.001;

struct ChordFrame {
    start: Vec3,
    axis: Vec3,
    normal: Vec3,
    span: f64,
}

impl ChordFrame {
    fn new(source: &[Vec3]) -> Option<Self> {
        let first = *source.first()?;
        if !source.iter().all(|p| p[1] == first[1]) {
            return None;
        }
        let canonical = |p| quantize_vec3(p).map(f64::from);
        let start = canonical(first);
        let delta = sub(canonical(*source.last()?), start);
        let axis = unit(delta)?;
        Some(Self {
            start,
            axis,
            normal: [-axis[2], 0.0, axis[0]],
            span: norm(delta),
        })
    }

    fn heights(&self, source: &[Vec3]) -> [f64; 2] {
        source.iter().fold([0.0, 0.0], |[low, high], &p| {
            let height = dot(sub(p, self.start), self.normal);
            [low.min(height), high.max(height)]
        })
    }
}

#[derive(Debug)]
pub(in crate::output) struct TurnBound {
    pub source_height_m: f64,
    pub reverse_lower_m: f64,
}

/// 仅对原平面上的规范折线计算。无法排除纵向回折时不出具下界。
pub(in crate::output) fn reverse_bound(
    source: &[Vec3],
    entry: Vec3,
    forward_limit_m: f64,
) -> Option<TurnBound> {
    let frame = ChordFrame::new(source)?;
    if entry[1] != 0.0 {
        return None;
    }
    let [low, high] = frame.heights(source);
    let source_height_m = high.max(-low);
    let half_turn = WELD_MAX_TURN_RAD.max(2_f64.to_radians()) / 2.0;
    let radius =
        (f64::from(QUANTIZED_MIN_SEGMENT_METERS) - CHORD_SLACK_M) / (2.0 * libm::tan(half_turn));
    let fillet_gap = radius * (1.0 / libm::cos(half_turn) - 1.0);
    let strip = high - low + 2.0 * (forward_limit_m + fillet_gap + DISTANCE_SLACK_M);
    let entry_angle = angle_rad(frame.axis, unit(entry)?) + END_DEGREES.to_radians();
    if entry_angle >= std::f64::consts::FRAC_PI_2
        || strip >= radius * libm::cos(entry_angle)
        || frame.span >= 2.0 * radius
    {
        return None;
    }
    let half_span = frame.span / 2.0;
    let half_span_squared = half_span * half_span;
    let sagitta = half_span_squared / (radius + (radius * radius - half_span_squared).sqrt());
    Some(TurnBound {
        source_height_m,
        reverse_lower_m: (source_height_m - sagitta - fillet_gap - DISTANCE_SLACK_M).max(0.0),
    })
}

fn arc(frame: &ChordFrame, height: f64, pieces: usize) -> Vec<Vec3> {
    let half_span = frame.span / 2.0;
    let radius = (half_span * half_span + height * height) / (2.0 * height.abs());
    let half_angle = 2.0 * libm::atan(height.abs() / half_span);
    (0..=pieces)
        .map(|i| {
            let angle = half_angle * (2.0 * i as f64 / pieces as f64 - 1.0);
            let along = half_span + radius * libm::sin(angle);
            let across = height.signum() * radius * (libm::cos(angle) - libm::cos(half_angle));
            add(
                frame.start,
                add(scale(frame.axis, along), scale(frame.normal, across)),
            )
        })
        .collect()
}

fn vertex_distance(from: &[Vec3], to: &[Vec3]) -> f64 {
    from.iter()
        .map(|&p| {
            to.windows(2)
                .map(|w| distance_to_chord(p, w[0], w[1]))
                .fold(f64::INFINITY, f64::min)
        })
        .fold(0.0, f64::max)
}

#[derive(Debug, Default)]
pub(in crate::output) struct ArcTrials {
    pub tried: usize,
    pub emitted: usize,
    pub clamped: usize,
    pub vertex_fit: usize,
    pub joint: usize,
}

pub(in crate::output) fn emits(points: &[Vec3]) -> bool {
    let mut sink = EmissionSink::new(points[0]);
    points[1..].iter().all(|&p| sink.push(p).is_ok())
}

/// 以同一来源弓高比例和段数网格构造对照。顶点距离仅用作双向拟合的必要筛选。
pub(in crate::output) fn arc_trials(source: &[Vec3], clamps: [Vec3; 2], limits: Fit) -> ArcTrials {
    let frame = ChordFrame::new(source).unwrap();
    let [low, high] = frame.heights(source);
    let peak = if high >= -low { high } else { low };
    assert!(peak.abs() > 0.0 && peak.abs() < frame.span / 2.0);
    let mut trials = ArcTrials::default();
    for numerator in 8..=16 {
        let height = peak * f64::from(numerator) / 16.0;
        for pieces in 2..=96 {
            let mut raw = arc(&frame, height, pieces);
            raw[0] = source[0];
            raw[pieces] = *source.last().unwrap();
            let q = raw
                .iter()
                .map(|&p| quantize_vec3(p).map(f64::from))
                .collect::<Vec<_>>();
            let fit = vertex_distance(&q, source) <= limits.curve_to_source_estimate_m
                && vertex_distance(source, &q) <= limits.source_to_curve_estimate_m;
            trials.tried += 1;
            trials.vertex_fit += usize::from(fit);
            if !emits(&raw) {
                continue;
            }
            trials.emitted += 1;
            let directions = [sub(q[1], q[0]), sub(q[pieces], q[pieces - 1])];
            if directions
                .into_iter()
                .zip(clamps)
                .all(|(v, clamp)| angle_rad(unit(v).unwrap(), clamp) <= END_DEGREES.to_radians())
            {
                trials.clamped += 1;
                trials.joint += usize::from(fit);
            }
        }
    }
    trials
}

#[test]
fn a_gentle_canonical_arc_survives_the_same_screen() {
    let frame = ChordFrame::new(&[[0.0; 3], [4.0, 0.0, 0.0]]).unwrap();
    let source = arc(&frame, 0.45, 32)
        .into_iter()
        .map(|p| quantize_vec3(p).map(f64::from))
        .collect::<Vec<_>>();
    let clamps = [sub(source[1], source[0]), sub(source[32], source[31])].map(|v| unit(v).unwrap());
    let limits = Fit {
        curve_to_source_estimate_m: 0.001,
        source_to_curve_estimate_m: 0.001,
    };
    let bound = reverse_bound(&source, clamps[0], limits.curve_to_source_estimate_m).unwrap();
    assert!(bound.reverse_lower_m <= limits.source_to_curve_estimate_m);
    assert!(arc_trials(&source, clamps, limits).joint > 0);
    assert!(
        reverse_bound(&source, clamps[0], 2.0).is_none(),
        "wide strip"
    );
    assert!(
        reverse_bound(&source, scale(clamps[0], -1.0), 0.001).is_none(),
        "backward entry"
    );
}

#[test]
fn the_lower_bound_allows_a_known_fit_on_either_side_of_the_chord() {
    let frame = ChordFrame::new(&[[0.0; 3], [4.1, 0.0, 0.0]]).unwrap();
    for sign in [-1.0, 1.0] {
        let witness = arc(&frame, sign * 0.76, 44)
            .into_iter()
            .map(|p| quantize_vec3(p).map(f64::from))
            .collect::<Vec<_>>();
        assert!(emits(&witness));
        let entry = sub(witness[1], witness[0]);
        let mut source = witness.clone();
        source[22][2] += sign * 0.15;
        // 同索引点线性配对，整条折线两方向的距离均不大于 150 mm。
        let bound = reverse_bound(&source, entry, 0.15).unwrap();
        assert!(
            bound.reverse_lower_m > 0.0 && bound.reverse_lower_m <= 0.15,
            "{bound:?}"
        );
    }
}
