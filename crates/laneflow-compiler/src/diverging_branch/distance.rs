//! 前车分支上的点到后车分支中心线的最近距离。
//!
//! 两条中心线都是折线。前车折线的一段上，到后车每一段的距离平方是分段二次式，最近点里程是
//! 分段线性式，因此可以在分界点处切开，每一片只对应后车的一个线段内部或一个端点。全部计算
//! 只用四则运算与 `sqrt`，各平台结果相同。

use core::ops::ControlFlow;

use crate::ledger::BoundedVec;

use super::{Interruption, Storage};

type Vector = [f64; 3];

fn sub(left: Vector, right: Vector) -> Vector {
    [left[0] - right[0], left[1] - right[1], left[2] - right[2]]
}

fn scaled(vector: Vector, factor: f64) -> Vector {
    [vector[0] * factor, vector[1] * factor, vector[2] * factor]
}

fn dot(left: Vector, right: Vector) -> f64 {
    left[0] * right[0] + left[1] * right[1] + left[2] * right[2]
}

/// 中心线的一段：两端坐标（米）与从分流点量起的里程（毫米）。
#[derive(Clone, Copy, Debug)]
pub(super) struct Segment {
    pub(super) from: Vector,
    pub(super) to: Vector,
    pub(super) start_mm: f64,
    pub(super) end_mm: f64,
    /// 本段长度（米），已舍入到 `f32`。
    pub(super) length_meters: f64,
    /// 本段所在边在分支中的位置。
    pub(super) edge_index: usize,
}

impl Segment {
    /// 参数 `t`（0 至 1）处的里程。
    pub(super) fn mileage(&self, t: f64) -> f64 {
        if t >= 1.0 {
            self.end_mm
        } else {
            self.start_mm + t * (self.end_mm - self.start_mm)
        }
    }

    fn direction(&self) -> Vector {
        sub(self.to, self.from)
    }
}

/// `squared · t² + linear · t + constant`。
#[derive(Clone, Copy, Debug, Default)]
struct Quadratic {
    squared: f64,
    linear: f64,
    constant: f64,
}

impl Quadratic {
    /// 向量 `origin + t · slope` 长度的平方。
    fn squared_length(origin: Vector, slope: Vector) -> Self {
        Self {
            squared: dot(slope, slope),
            linear: 2.0 * dot(origin, slope),
            constant: dot(origin, origin),
        }
    }

    fn at(self, t: f64) -> f64 {
        (self.squared * t + self.linear) * t + self.constant
    }

    /// `[from, to]` 上的最小值；二次项系数不为负。
    fn minimum(self, from: f64, to: f64) -> f64 {
        let ends = self.at(from).min(self.at(to));
        if self.squared <= 0.0 {
            return ends;
        }
        let vertex = -self.linear / (2.0 * self.squared);
        if vertex > from && vertex < to {
            ends.min(self.at(vertex))
        } else {
            ends
        }
    }

    /// `self(t) = value` 的两个实根，按升序。
    fn roots(self, value: f64) -> Option<[f64; 2]> {
        let constant = self.constant - value;
        if self.squared == 0.0 {
            if self.linear == 0.0 {
                return None;
            }
            let root = -constant / self.linear;
            return Some([root, root]);
        }
        let discriminant = self.linear * self.linear - 4.0 * self.squared * constant;
        if discriminant < 0.0 {
            return None;
        }
        // 先求绝对值较大的根，避免相近的数相减。
        let sum = if self.linear >= 0.0 {
            -self.linear - discriminant.sqrt()
        } else {
            -self.linear + discriminant.sqrt()
        };
        if sum == 0.0 {
            return Some([0.0, 0.0]);
        }
        let first = sum / (2.0 * self.squared);
        let second = 2.0 * constant / sum;
        Some(if first <= second {
            [first, second]
        } else {
            [second, first]
        })
    }

    fn minus(self, other: Self) -> Self {
        Self {
            squared: self.squared - other.squared,
            linear: self.linear - other.linear,
            constant: self.constant - other.constant,
        }
    }
}

/// 后车分支上可能含有最近点的一段。
#[derive(Clone, Copy, Debug)]
pub(super) struct Candidate {
    segment: Segment,
    /// 两端点距离的下界（米）；前车线段上任一点的距离都不小于它。
    lower: f64,
    /// 垂足在本段上的参数，随 `t` 线性变化。
    foot_origin: f64,
    foot_slope: f64,
    /// 以下距离式与最近点里程式适用到这个参数为止。
    valid_until: f64,
    distance_squared: Quadratic,
    /// 最近点里程，随 `t` 线性变化。
    nearest_origin: f64,
    nearest_slope: f64,
    active: bool,
}

impl Candidate {
    fn new(leader: &Segment, segment: Segment) -> (Self, f64) {
        let direction = segment.direction();
        let length_squared = dot(direction, direction);
        let foot = |point: Vector| dot(sub(point, segment.from), direction) / length_squared;
        let foot_origin = foot(leader.from);
        let foot_end = foot(leader.to);
        let distance = |point: Vector, foot: f64| {
            let clamped = foot.clamp(0.0, 1.0);
            let offset = sub(sub(point, segment.from), scaled(direction, clamped));
            dot(offset, offset).sqrt()
        };
        let from = distance(leader.from, foot_origin);
        let to = distance(leader.to, foot_end);
        let along = leader.direction();
        let travelled = dot(along, along).sqrt();
        // 点到线段的距离是凸函数，变化率不超过 1：上界取两端较大者，下界取两端所限的最小值。
        let candidate = Self {
            segment,
            lower: (from + to - travelled) * 0.5,
            foot_origin,
            foot_slope: foot_end - foot_origin,
            valid_until: 0.0,
            distance_squared: Quadratic::default(),
            nearest_origin: 0.0,
            nearest_slope: 0.0,
            active: false,
        };
        (candidate, from.max(to))
    }

    /// 垂足经过本段端点的参数中，`after` 之后最小的一个；没有时为线段末端。
    fn next_region_break(&self, after: f64) -> f64 {
        if self.foot_slope == 0.0 {
            return 1.0;
        }
        [0.0, 1.0]
            .into_iter()
            .map(|end| (end - self.foot_origin) / self.foot_slope)
            .filter(|t| *t > after)
            .fold(1.0, f64::min)
    }

    /// 取从 `from` 起到下一处分界为止的距离式与最近点里程式。
    fn select_region(&mut self, leader: &Segment, from: f64) {
        self.valid_until = self.next_region_break(from);
        let middle = from + (self.valid_until - from) * 0.5;
        let along = leader.direction();
        let segment = &self.segment;
        let foot = self.foot_origin + middle * self.foot_slope;
        if foot > 0.0 && foot < 1.0 {
            let direction = segment.direction();
            let span = segment.end_mm - segment.start_mm;
            let origin = sub(
                sub(leader.from, segment.from),
                scaled(direction, self.foot_origin),
            );
            let slope = sub(along, scaled(direction, self.foot_slope));
            self.distance_squared = Quadratic::squared_length(origin, slope);
            self.nearest_origin = segment.start_mm + self.foot_origin * span;
            self.nearest_slope = self.foot_slope * span;
        } else {
            let (vertex, mileage) = if foot >= 1.0 {
                (segment.to, segment.end_mm)
            } else {
                (segment.from, segment.start_mm)
            };
            self.distance_squared = Quadratic::squared_length(sub(leader.from, vertex), along);
            self.nearest_origin = mileage;
            self.nearest_slope = 0.0;
        }
    }
}

/// 前车线段上的一片：最近点始终在后车分支的同一处线段内部，或同一个端点。
#[derive(Clone, Copy, Debug)]
pub(super) struct Piece {
    start: f64,
    end: f64,
    distance_squared: Quadratic,
    nearest_origin: f64,
    nearest_slope: f64,
    /// 最近点所在边在后车分支中的位置。
    pub(super) follower_edge: usize,
}

impl Piece {
    /// 本片两端在前车分支上的里程。
    pub(super) fn mileages(&self, leader: &Segment) -> (f64, f64) {
        (leader.mileage(self.start), leader.mileage(self.end))
    }

    /// 从片首到前车里程 `until_mm` 为止，前车里程与最近点里程之差的最大值。
    pub(super) fn maximum_advance(&self, leader: &Segment, until_mm: f64) -> f64 {
        self.maximum_until(leader, until_mm, |leader_mm, nearest_mm| {
            leader_mm - nearest_mm
        })
    }

    /// 从片首到前车里程 `until_mm` 为止，最近点里程的最大值。
    pub(super) fn maximum_nearest(&self, leader: &Segment, until_mm: f64) -> f64 {
        self.maximum_until(leader, until_mm, |_, nearest_mm| nearest_mm)
    }

    /// 从片首到前车里程 `until_mm` 为止，`value` 的最大值。
    ///
    /// `value` 由前车里程与最近点里程求出，须是二者的线性式，最大值因此在两端取得。
    fn maximum_until(
        &self,
        leader: &Segment,
        until_mm: f64,
        value: impl Fn(f64, f64) -> f64,
    ) -> f64 {
        let (start_mm, end_mm) = self.mileages(leader);
        let nearest = |t: f64| self.nearest_origin + t * self.nearest_slope;
        let at_start = value(start_mm, nearest(self.start));
        let at_end = value(end_mm, nearest(self.end));
        if until_mm >= end_mm || end_mm <= start_mm {
            return at_start.max(at_end);
        }
        let ratio = ((until_mm - start_mm) / (end_mm - start_mm)).clamp(0.0, 1.0);
        at_start.max(at_start + ratio * (at_end - at_start))
    }

    /// 前车里程 `from_mm` 起，本片上距离的最大值（米）。
    pub(super) fn maximum_distance_from(&self, leader: &Segment, from_mm: f64) -> f64 {
        let (start_mm, end_mm) = self.mileages(leader);
        let start = if from_mm <= start_mm || end_mm <= start_mm {
            self.start
        } else {
            let ratio = ((from_mm - start_mm) / (end_mm - start_mm)).clamp(0.0, 1.0);
            self.start + ratio * (self.end - self.start)
        };
        // 距离平方是凸函数，最大值在端点取得。
        self.distance_squared
            .at(start)
            .max(self.distance_squared.at(self.end))
            .max(0.0)
            .sqrt()
    }

    /// 本片首次达到 `threshold` 米处的前车里程。
    pub(super) fn first_reaching(&self, leader: &Segment, threshold: f64) -> Option<f64> {
        if threshold <= 0.0 {
            return Some(leader.mileage(self.start));
        }
        let target = threshold * threshold;
        if self.distance_squared.at(self.start) >= target {
            return Some(leader.mileage(self.start));
        }
        self.rises_to(target).map(|reached| leader.mileage(reached))
    }

    /// 片首的距离平方小于 `target` 时，片内达到它的参数。
    ///
    /// 距离平方是凸函数，因此只看片末即可判断，并且只达到一次。根可能因舍入落在片外或求不出，
    /// 此时取片内最近的一处。
    fn rises_to(&self, target: f64) -> Option<f64> {
        if self.distance_squared.at(self.end) < target {
            return None;
        }
        let root = self.distance_squared.roots(target);
        Some(root.map_or(self.end, |[_, root]| root.clamp(self.start, self.end)))
    }

    /// 本片末端的距离是否不小于 `threshold` 米。
    ///
    /// 距离平方是凸函数，因此片内小于 `threshold` 的部分是一个区间：末端不小于它时，片内最后
    /// 一次达到处见 [`Self::last_reaching`]。
    pub(super) fn ends_at_least(&self, threshold: f64) -> bool {
        self.distance_squared.at(self.end) >= threshold * threshold
    }

    /// 片内最后一次由小于 `threshold` 米变为不小于它的前车里程；整片都不小于它时为 `None`。
    pub(super) fn last_reaching(&self, leader: &Segment, threshold: f64) -> Option<f64> {
        let target = threshold * threshold;
        if self.distance_squared.at(self.start) < target {
            return self.rises_to(target).map(|reached| leader.mileage(reached));
        }
        let [first, second] = self.distance_squared.roots(target)?;
        (first < second && second > self.start && first < self.end)
            .then(|| leader.mileage(second.min(self.end)))
    }
}

#[cfg(test)]
thread_local! {
    /// 当前线程上前车线段与后车线段逐对比较的次数。
    pub(super) static COMPARED_SEGMENTS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

/// 按上界筛选线段时留出的余量，盖过线段长度、平方根与二次式的舍入误差。
///
/// 余量只会多留线段，不改变最近点；没有余量时，与最近一段等距的线段可能因舍入被排除。
const BOUND_SLACK: f64 = 1e-6;

/// 加上余量的上界；距离与距离平方都适用。
fn with_slack(upper: f64) -> f64 {
    upper + BOUND_SLACK * (1.0 + upper)
}

/// 依次给出前车线段 `leader` 上的各片，按里程升序且首尾相接。
///
/// `candidates` 是暂存；容不下同时可能最近的线段时返回 [`Interruption::Shortage`]。调用时须为空，
/// 或是同一条后车分支与上一条前车线段比较后留下的内容：先用它们求出距离上界，便于尽早排除远处
/// 的线段。留下哪些线段与此无关。
pub(super) fn for_each_piece<B>(
    leader: &Segment,
    follower: impl Iterator<Item = Segment>,
    candidates: &mut BoundedVec<Candidate>,
    mut visit: impl FnMut(&Piece) -> ControlFlow<B>,
) -> Result<ControlFlow<B>, Interruption> {
    let mut upper = candidates
        .iter()
        .map(|candidate| Candidate::new(leader, candidate.segment).1)
        .fold(f64::INFINITY, f64::min);
    candidates.clear();
    let along = leader.direction();
    let middle = sub(leader.to, scaled(along, 0.5));
    let half_length = dot(along, along).sqrt() * 0.5;
    for segment in follower {
        #[cfg(test)]
        COMPARED_SEGMENTS.set(COMPARED_SEGMENTS.get() + 1);
        // 前车线段中点到本段的距离减去半长，不大于 `Candidate::lower`；已超过上界的不必细算。
        let reach = with_slack(upper + half_length + segment.length_meters);
        let offset = sub(middle, segment.from);
        if dot(offset, offset) > reach * reach {
            continue;
        }
        let (candidate, candidate_upper) = Candidate::new(leader, segment);
        upper = upper.min(candidate_upper);
        if candidate.lower > with_slack(upper) {
            continue;
        }
        if candidates.len() == candidates.capacity() {
            candidates.retain(|candidate| candidate.lower <= with_slack(upper));
            if candidates.len() == candidates.capacity() {
                return Err(Interruption::Shortage(Storage::Candidates));
            }
        }
        candidates.push(candidate)?;
    }
    candidates.retain(|candidate| candidate.lower <= with_slack(upper));

    let mut from = 0.0_f64;
    while from < 1.0 {
        let mut to = 1.0_f64;
        for candidate in candidates.iter_mut() {
            if candidate.valid_until <= from {
                candidate.select_region(leader, from);
            }
            to = to.min(candidate.valid_until);
        }
        let upper = candidates
            .iter()
            .map(|candidate| {
                let quadratic = candidate.distance_squared;
                quadratic.at(from).max(quadratic.at(to))
            })
            .fold(f64::INFINITY, f64::min);
        for candidate in candidates.iter_mut() {
            candidate.active = candidate.distance_squared.minimum(from, to) <= with_slack(upper);
        }
        let mut start = from;
        while start < to
            && let Some((nearest, end)) = nearest_from(candidates, start, to)
        {
            let piece = Piece {
                start,
                end,
                distance_squared: nearest.distance_squared,
                nearest_origin: nearest.nearest_origin,
                nearest_slope: nearest.nearest_slope,
                follower_edge: nearest.segment.edge_index,
            };
            if let ControlFlow::Break(value) = visit(&piece) {
                return Ok(ControlFlow::Break(value));
            }
            start = end;
        }
        from = to;
    }
    Ok(ControlFlow::Continue(()))
}

/// 从 `start` 起距离最小的一段，以及它保持最小的终点；终点不超过 `to`。
fn nearest_from(candidates: &[Candidate], start: f64, to: f64) -> Option<(&Candidate, f64)> {
    let mut end = to;
    loop {
        // 区间中点处最近的一段若在区间内与其他段等距，就把区间缩短到最早的等距处再判断。
        let nearest = nearest_at(candidates, start + (end - start) * 0.5)?;
        let crossing = next_crossing(nearest, candidates, start, end);
        if crossing >= end {
            return Some((nearest, end));
        }
        end = crossing;
    }
}

/// `nearest` 与其他段等距的参数中，在 `start` 与 `to` 之间的最小值；没有时为 `to`。
fn next_crossing(nearest: &Candidate, candidates: &[Candidate], start: f64, to: f64) -> f64 {
    let mut end = to;
    for other in candidates.iter().filter(|other| other.active) {
        let difference = nearest.distance_squared.minus(other.distance_squared);
        for root in difference.roots(0.0).into_iter().flatten() {
            if root > start && root < end {
                end = root;
            }
        }
    }
    end
}

/// 参数 `t` 处距离最小的一段；距离相同时取最近点里程较小者。
fn nearest_at(candidates: &[Candidate], t: f64) -> Option<&Candidate> {
    candidates
        .iter()
        .filter(|candidate| candidate.active)
        .min_by(|left, right| {
            let key = |candidate: &Candidate| {
                (
                    candidate.distance_squared.at(t),
                    candidate.nearest_origin + t * candidate.nearest_slope,
                )
            };
            let (left, right) = (key(left), key(right));
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.total_cmp(&right.1))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 片末恰好达到阈值时，求根的舍入不能让这一处漏掉。
    #[test]
    fn threshold_reached_at_the_end_of_a_piece_is_found() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1_u64 << 53) as f64
        };
        let mut compared = 0;
        for _ in 0..20_000 {
            let mut vector = || [random() - 0.5, 0.0, random() - 0.5];
            let (origin, slope) = (scaled(vector(), 6.0), scaled(vector(), 9.0));
            let leader = Segment {
                from: origin,
                to: [0.0; 3],
                start_mm: 0.0,
                end_mm: 1_000.0,
                length_meters: 1.0,
                edge_index: 0,
            };
            let start = random() * 0.5;
            let piece = Piece {
                start,
                end: start + random() * 0.5,
                distance_squared: Quadratic::squared_length(origin, slope),
                nearest_origin: 0.0,
                nearest_slope: 0.0,
                follower_edge: 0,
            };
            let threshold = piece.distance_squared.at(piece.end).max(0.0).sqrt();
            let target = threshold * threshold;
            if piece.distance_squared.at(piece.start) >= target || !piece.ends_at_least(threshold) {
                continue;
            }
            compared += 1;
            let end_mm = piece.mileages(&leader).1;
            for reached in [
                piece.first_reaching(&leader, threshold),
                piece.last_reaching(&leader, threshold),
            ] {
                let reached = reached.expect("片末已达到阈值");
                assert!((reached - end_mm).abs() <= 1e-3 && reached <= end_mm);
            }
        }
        assert!(compared > 1_000, "只比较了 {compared} 片");
    }
}
