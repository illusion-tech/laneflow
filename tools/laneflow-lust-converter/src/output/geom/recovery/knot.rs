//! 真实到达点过于接近既有折点时，改变折线，保留声明站位与映射公式。
use super::*;
mod cap;
pub(in crate::output) use cap::align_cap;

pub(super) const MAX_CUTS: usize = 64;
const MINIMUM: f64 = laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS as f64;
const SHORT: f64 = 3. * MINIMUM + 0.001;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Action {
    Remove,
    AlignKnot,
    AlignRun,
    AlignTerminalRun,
    ClearKnot,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Edit {
    fraction: f64,
    action: Action,
    first: usize,
    last: usize,
    knot: usize,
}

// LaneCuts 使用 hypot 全长。编译器使用 sqrt(dot) 逐弦累加，只在精确相等时复用折点。
struct Arcs {
    prefix: Vec<f64>,
    mapped: f64,
}

fn mapped_length(delta: Vec3) -> f64 {
    libm::hypot(libm::hypot(delta[0], delta[1]), delta[2])
}

impl Arcs {
    fn of(points: &[Vec3]) -> Self {
        let mut prefix = Vec::with_capacity(points.len());
        let (mut compiled, mut mapped) = (0., 0.);
        prefix.push(0.);
        for pair in points.windows(2) {
            let delta = sub(pair[1], pair[0]);
            compiled += norm(delta);
            mapped += mapped_length(delta);
            prefix.push(compiled);
        }
        Self { prefix, mapped }
    }

    fn gap(&self, u: f64, k: usize) -> f64 {
        self.prefix[k] - u * self.mapped
    }

    fn closest(&self, u: f64) -> (usize, f64) {
        let k = self
            .prefix
            .partition_point(|&x| x < u * self.mapped)
            .clamp(1, self.prefix.len() - 1);
        let before = self.gap(u, k - 1).abs();
        let after = self.gap(u, k).abs();
        if after < before {
            (k, after)
        } else {
            (k - 1, before)
        }
    }
}

pub(super) fn blocked(points: &[Vec3], cuts: &[f64]) -> bool {
    matches!(estimate(points, cuts), Gap::Blocked)
}

pub(super) enum Gap {
    Blocked,
    Borderline,
    Clear,
}

fn rounding_margin(radius: f64) -> f64 {
    4. * radius * f64::from(f32::EPSILON) + 0.001
}

pub(super) fn estimate(points: &[Vec3], cuts: &[f64]) -> Gap {
    let arc = Arcs::of(points);
    // 切点即使量化到同一个 f32 位置，只要 binary64 站位不同也会产生短段。
    // 上界扣除与原圆角查询相同的坐标和毫米站位余量。
    let radius = points.iter().copied().map(norm).fold(0., f64::max);
    let margin = rounding_margin(radius);
    let mut result = Gap::Clear;
    for &u in cuts {
        let (_, gap) = arc.closest(u);
        if gap > 0. && gap < MINIMUM - margin {
            return Gap::Blocked;
        }
        if gap > 0. && gap <= MINIMUM + margin {
            result = Gap::Borderline;
        }
    }
    result
}

pub(super) enum Clearance {
    Clear,
    /// 编译器必拒的量化短弦，且一端为切点，另一端为可定位折点。
    Short(f64, usize),
    Rejected,
}

/// 独立零偏移 Line。按 LaneCuts 的全长定位，再按编译器的逐弦站位
/// 插值并量化。原池仅凭 Short 启动调整，调整结果必须为 Clear。
pub(super) fn clearance(points: &[Vec3], cuts: &[f64]) -> Clearance {
    split_lines(points, cuts, |_| {})
}

pub(super) fn split_lines(
    points: &[Vec3],
    cuts: &[f64],
    mut publish: impl FnMut(Vec3),
) -> Clearance {
    if points.len() < 2 {
        return Clearance::Rejected;
    }
    let arc = Arcs::of(points);
    let mut cuts = cuts.iter().map(|&u| (u, u * arc.mapped)).peekable();
    let mut previous = points[0];
    publish(quantize_vec3(previous).map(f64::from));
    let mut incoming = None;
    let mut valid = true;
    let mut emit = |point, adjacent: Option<(f64, usize)>| {
        let from = quantize_vec3(previous);
        let to = quantize_vec3(point);
        let chord = sub(to.map(f64::from), from.map(f64::from));
        let length = quantized_chord_meters(from, to);
        if length <= QUANTIZED_MIN_SEGMENT_METERS
            && let Some((u, k)) = adjacent
        {
            return Some(Clearance::Short(u, k));
        }
        valid &= norm(sub(point, previous)) > MINIMUM
            && length > QUANTIZED_MIN_SEGMENT_METERS
            && incoming.is_none_or(|d| {
                re::accepts_line_join(GeometryDirectionProfile::Compact5Deg, d, chord)
            });
        previous = point;
        publish(to.map(f64::from));
        incoming = Some(chord);
        None
    };
    for (i, (w, s)) in points.windows(2).zip(arc.prefix.windows(2)).enumerate() {
        let delta = sub(w[1], w[0]);
        let mut start = s[0];
        let mut last = None;
        while let Some((u, cut)) = cuts.next_if(|&(_, x)| x <= s[1]) {
            if cut <= start {
                return Clearance::Rejected;
            }
            start = cut;
            if cut < s[1] {
                let t = (cut - s[0]) / (s[1] - s[0]);
                if let Some(short) =
                    emit(add(w[0], scale(delta, t)), last.is_none().then_some((u, i)))
                {
                    return short;
                }
                last = Some((u, i + 1));
            }
        }
        // 只有站位完全相等才复用折点。Line 求值在 t=1 时也先作差再相加。
        if let Some(short) = emit(add(w[0], delta), last) {
            return short;
        }
    }
    if valid && cuts.next().is_none() {
        Clearance::Clear
    } else {
        Clearance::Rejected
    }
}

#[test]
fn fragments_between_two_interior_cuts_need_clearance_in_both_precisions() {
    let points = [10000.0004, 10001.0004].map(|x| [x, 0., 0.]);
    let legal = |cuts: &[f64]| matches!(clearance(&points, cuts), Clearance::Clear);
    assert!(legal(&[0.25]));
    assert!(legal(&[0.34999]));
    // 两切口量化后相距 100.586 mm，但原始弦长仅 99.990 mm。
    assert!(!legal(&[0.25, 0.34999]));
    assert!(legal(&[0.25, 0.351]));
}

#[test]
fn repeated_canonical_short_fragments_obey_edit_and_work_limits() {
    let length = 1696. / 128.;
    let cuts: Vec<_> = (0..13)
        .map(|i| (512. + 4096. * f64::from(i)) / 65536.)
        .collect();
    let point = |x| {
        let x = x - length * 112. / 65536.;
        [10000. + 3. * x, 0., 10000. + 4. * x]
    };
    let mut points = vec![point(0.)];
    points.extend(cuts.iter().map(|u| point(length * u - 1321. / 65536.)));
    points.push(point(length));
    let run = |count| adjust(&points, &cuts[..count], Action::Remove, 1, |_, _| Some(()));
    assert_eq!(run(12).unwrap().1.len(), 12);
    assert!(run(13).is_none());

    // 第二轮的真实切分不获额度时，不可返回只完成一次编辑的结果。
    let mut calls = 0;
    let stopped = adjust(&points, &cuts[..2], Action::Remove, 1, |_, _| {
        calls += 1;
        (calls < 4).then_some(())
    });
    assert!(stopped.is_none());
    assert_eq!(calls, 4);
}

fn gradient(p: &[Vec3], k: usize, u: f64) -> Option<Vec3> {
    let before = unit(sub(p[k], p[k - 1]))?;
    let after = unit(sub(p[k + 1], p[k]))?;
    Some(add(scale(before, 1. - u), scale(after, u)))
}

#[test]
fn exact_cut_preserves_endpoint_chords_and_checks_every_station() {
    let points = [
        [0., 0., 0.],
        [1., 0., 0.],
        [2., 0., 0.],
        [3., 0., 0.],
        [4., 0., 0.],
    ];
    let fraction = 2.037 / 4.;
    let run = |cuts: &[f64]| adjust(&points, cuts, Action::AlignKnot, 2, |_, _| Some(()));
    let (aligned, edits) = run(&[fraction]).unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(aligned[..2], points[..2]);
    assert_eq!(aligned[3..], points[3..]);
    assert_eq!(Arcs::of(&aligned).gap(fraction, 2), 0.);
    assert!(!blocked(&aligned, &[fraction]));
    assert!(run(&[fraction, 1.02 / 4.]).is_none());
}

#[test]
fn terminal_run_can_move_from_either_end_with_both_end_chords_fixed() {
    let mut points = [0., 0.1875, 0.375, 0.5625, 1.75, 2.].map(|x| [x, 0., 0.]);
    for (fraction, knot) in [(0.59375 / 2., 3), (1. - 0.59375 / 2., 2)] {
        let (aligned, edits) = adjust(&points, &[fraction], Action::AlignTerminalRun, 1, |_, _| {
            Some(())
        })
        .unwrap();
        assert_eq!(aligned[..2], points[..2]);
        assert_eq!(aligned[4..], points[4..]);
        assert_eq!(edits.len(), 1);
        assert_eq!(Arcs::of(&aligned).gap(fraction, knot), 0.);
        points.reverse();
    }
}

fn align(
    points: &mut [Vec3],
    edit: Edit,
    charge: &mut impl FnMut(usize, usize) -> Option<()>,
) -> Option<()> {
    let (u, k) = (edit.fraction, edit.knot);
    let axis = if edit.action == Action::AlignTerminalRun {
        // 仅单侧紧接端弦时沿支撑弦移动。两端首尾弦固定，修正后仍须复核方向与双向拟合。
        let before = sub(points[edit.first], points[edit.first - 1]);
        let after = sub(points[edit.last + 1], points[edit.last]);
        let start = edit.first == 2 && norm(before) < SHORT;
        let finish = edit.last + 3 == points.len() && norm(after) < SHORT;
        match (start, finish) {
            (true, false) => unit(before)?,
            (false, true) => unit(after)?,
            _ => return None,
        }
    } else {
        gradient(points, k, 0.5)?
    };
    let mut gap_at = |points: &[Vec3]| {
        charge(16 * points.len() + 32, 5 * points.len() + 12)?;
        Some(Arcs::of(points).gap(u, k))
    };
    // 双车道复原时，精确对齐未通过原拟合可尝试向外让出最小弦长及 2 毫米余量。
    let clearance = if edit.action == Action::ClearKnot {
        gap_at(points)?.signum() * (MINIMUM + 0.002)
    } else {
        0.
    };
    for _ in 0..12 {
        let gap = gap_at(points)? - clearance;
        if gap.abs() < 1e-11 {
            break;
        }
        for p in &mut points[edit.first..=edit.last] {
            *p = sub(*p, scale(axis, gap));
        }
    }
    if clearance != 0. {
        return ((gap_at(points)? - clearance).abs() < 1e-8).then_some(());
    }
    // 世界坐标的一步舍入可能大于累计站位的一步。交替取次轴的邻值，并在主轴补偿残差。
    let g = gradient(points, k, u)?;
    let major = if g[0].abs() > g[2].abs() { 0 } else { 2 };
    let minor = 2 - major;
    let base = points[k];
    if gap_at(points)?.abs() > 1e-8 || g[major].abs() < 0.5 {
        return None;
    }
    // 微调只影响相邻两弦。缓存未动的弦长，并严格按原次序累加尾部。
    charge(16 * points.len() + 32, 5 * points.len() + 12)?;
    let head = Arcs::of(&points[..k]);
    let tail = points[k + 1..]
        .windows(2)
        .map(|w| mapped_length(sub(w[1], w[0])))
        .collect::<Vec<_>>();
    let (mut lower, mut upper) = (base[minor], base[minor]);
    for step in 0..=256 {
        points[k] = base;
        if step % 2 == 1 {
            lower = lower.next_down();
            points[k][minor] = lower;
        } else if step != 0 {
            upper = upper.next_up();
            points[k][minor] = upper;
        }
        for _ in 0..3 {
            charge(64 + tail.len(), 5)?;
            let before = sub(points[k], points[k - 1]);
            let after = sub(points[k + 1], points[k]);
            let prefix = head.prefix[k - 1] + norm(before);
            let mapped = head.mapped + mapped_length(before) + mapped_length(after);
            let gap = prefix - u * tail.iter().fold(mapped, |s, d| s + d);
            if gap == 0. {
                return Some(());
            }
            let next = points[k][major] - gap / g[major];
            if next == points[k][major] {
                break;
            }
            points[k][major] = next;
        }
    }
    None
}

pub(super) fn adjust(
    points: &[Vec3],
    cuts: &[f64],
    action: Action,
    fixed: usize,
    mut charge: impl FnMut(usize, usize) -> Option<()>,
) -> Option<(Vec<Vec3>, Vec<Edit>)> {
    let missing_edge = fixed == 1;
    let fixed = if action == Action::AlignTerminalRun {
        2
    } else {
        fixed
    };
    if cuts.len() > MAX_CUTS
        || points.len() <= 2 * fixed
        || points.iter().any(|p| p[1] != points[0][1])
    {
        return None;
    }
    let mut points = points.to_vec();
    let mut edits = Vec::<Edit>::new();
    for _ in 0..=12 {
        charge(
            16 * points.len() + 22 * cuts.len() + 32,
            5 * points.len() + 12,
        )?;
        let arc = Arcs::of(&points);
        // 任一折点距原点不超过首点半径加总弧长。逐轮更新这个保守界，
        // 仅在其他切点可能量化为短弦时额外计费重放真实切分。
        let margin = rounding_margin(norm(points[0]) + arc.mapped);
        let previous = edits.last().map(|e| e.fraction);
        let mut recheck = previous.is_none();
        let nearest = cuts
            .iter()
            .filter_map(|&fraction| {
                let (k, gap) = arc.closest(fraction);
                recheck |= gap > 0. && gap <= MINIMUM + margin && Some(fraction) != previous;
                (gap > 0. && gap < MINIMUM + 0.0007).then_some((fraction, k, gap))
            })
            .max_by(|a, b| a.2.total_cmp(&b.2));
        let (fraction, k) = if let Some((u, k, _)) = nearest {
            (u, k)
        } else if missing_edge && recheck {
            // 始终优先处理原始净距。若刚编辑的切点仍有量化短弦，
            // 该动作没有解开它，交由调用方尝试下一种动作。
            charge(
                16 * points.len() + 22 * cuts.len(),
                4 * points.len() + 2 * cuts.len(),
            )?;
            match clearance(&points, cuts) {
                Clearance::Short(u, k) if Some(u) != previous => (u, k),
                Clearance::Clear => return (!edits.is_empty()).then_some((points, edits)),
                _ => return None,
            }
        } else {
            return (!edits.is_empty()).then_some((points, edits));
        };
        if k < fixed || k + fixed >= points.len() || edits.len() == 12 {
            return None;
        }
        let (mut first, mut last) = (k, k);
        if matches!(action, Action::AlignRun | Action::AlignTerminalRun) {
            while first > fixed && norm(sub(points[first], points[first - 1])) < SHORT {
                first -= 1;
            }
            while last + 1 + fixed < points.len()
                && norm(sub(points[last + 1], points[last])) < SHORT
            {
                last += 1;
            }
        }
        let edit = Edit {
            fraction,
            action,
            first,
            last,
            knot: k,
        };
        if action == Action::Remove {
            points.remove(k);
        } else {
            align(&mut points, edit, &mut charge)?;
        }
        edits.push(edit);
    }
    None
}
