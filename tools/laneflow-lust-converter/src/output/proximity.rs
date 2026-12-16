//! 两条有向折线的连续名义路幅核查。交会的来源授权由持有完整机动的调用方判断。

use std::collections::BTreeMap;

mod bridge;
mod chord;
mod single;
#[cfg(test)]
mod tests;

pub(super) use bridge::through;
use chord::{Chord, Contact, Line};
pub(super) use single::{RetainedDomain, SingleContact, retained_domain, single_contact};

type Point = [f64; 3];
type Cell = [usize; 2];
const MAX_CONTACTS: usize = 32_768;

#[derive(Clone, Copy)]
pub(super) struct Lane<'a> {
    pub source: &'a [Point],
    pub published: &'a [Point],
    /// 旧版比较使用两版共同宽度。`pair_with_widths` 在此读取精确来源宽度。
    pub width_m: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum MeetingKind {
    Crossing,
    Merge,
    Split,
    Join,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Meeting {
    pub kind: MeetingKind,
    /// 按两条车道各自的累计弧长归一化。0 和 1 分别指首、末端。
    pub source: [f64; 2],
    pub published: [f64; 2],
    pub source_error: [f64; 2],
    pub published_error: [f64; 2],
}

#[derive(Debug, PartialEq)]
pub(super) struct Comparison {
    pub source_clearance_m: f64,
    pub published_clearance_m: f64,
    /// 按第一条车道的行驶顺序排列。
    pub meetings: Vec<Meeting>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejection {
    InvalidGeometry,
    Unproven,
    CreatedContact,
    NewOverlap,
    ChangedMeetings,
    ChangedCoverage,
    Budget,
}

fn spend(remaining: &mut usize, work: usize) -> Result<(), Rejection> {
    *remaining = remaining.checked_sub(work).ok_or(Rejection::Budget)?;
    Ok(())
}

#[derive(Clone, Copy)]
struct Encounter {
    kind: MeetingKind,
    direction: bool,
    at: [f64; 2],
    error: [f64; 2],
}

impl Encounter {
    fn compare(self, published: Self) -> Result<Meeting, Rejection> {
        if self.kind != published.kind || self.direction != published.direction {
            return Err(Rejection::ChangedMeetings);
        }
        Ok(Meeting {
            kind: self.kind,
            source: self.at,
            published: published.at,
            source_error: self.error,
            published_error: published.error,
        })
    }
}

struct Region {
    event: Encounter,
    /// 连通接触域在两条车道上的投影都是连续区间。来源取内界，发布取外界。
    spans: [[f64; 2]; 2],
    second_rank: usize,
    radial_join: bool,
    /// 接续域是否触及各侧的远端。端点净距在数值误差内时为 None。
    whole: [Option<bool>; 2],
}

struct Survey {
    clearance: f64,
    regions: Vec<Region>,
    /// 唯一连通、且在本次比较范围内没有中心线事件的接触域。
    unassigned: Option<[[f64; 2]; 2]>,
}

pub(super) struct Separation {
    pub distance: f64,
    pub fraction: f64,
    pub delta: [f64; 3],
}

/// 仅供构造候选。调用方预扣全部弦对和索引费用，最终路幅以 pair 为准。
pub(super) fn nearest_chords(a: &[Point], b: &[Point], radius: f64) -> Option<Vec<Separation>> {
    let mut size = a.len() + b.len();
    let a = Line::new(a, radius, &mut size).ok()?;
    let b = Line::new(b, radius, &mut size).ok()?;
    let pad = a.pad + b.pad;
    if pad > 0.00001 {
        return None;
    }
    a.chords
        .iter()
        .map(|&x| {
            let mut best = Separation {
                distance: f64::INFINITY,
                fraction: 0.,
                delta: [0.; 3],
            };
            for &y in &b.chords {
                let hit = x.contact(y, pad).ok()?;
                if hit.event.is_some() {
                    return None;
                }
                if hit.distance < best.distance {
                    let [u, v] = hit.closest;
                    let [ax, az] = x.point(u);
                    let [bx, bz] = y.point(v);
                    best = Separation {
                        distance: hit.distance,
                        fraction: u,
                        delta: [ax - bx, 0., az - bz],
                    };
                }
            }
            Some(best)
        })
        .collect()
}

pub(super) fn pair(
    a: Lane<'_>,
    b: Lane<'_>,
    remaining: &mut usize,
) -> Result<Comparison, Rejection> {
    compare(
        a,
        b,
        [a.width_m, b.width_m],
        ComparisonMode::MatchedFootprints,
        [0; 2],
        remaining,
    )
}

/// 用各版实际宽度独立核对连续的名义路幅接触范围。整条轨迹的唯一无事件
/// 接触域须在来源对应域的两个站位尺度内，都不能扩大。
pub(super) fn pair_with_widths(
    a: Lane<'_>,
    b: Lane<'_>,
    published_widths: [f64; 2],
    remaining: &mut usize,
) -> Result<Comparison, Rejection> {
    pair_with_shared_approach(a, b, published_widths, [0; 2], remaining)
}

/// 共用弦数由调用方根据来源区间及发布车道身份核验。
pub(super) fn pair_with_shared_approach(
    a: Lane<'_>,
    b: Lane<'_>,
    published_widths: [f64; 2],
    shared_approach: [usize; 2],
    remaining: &mut usize,
) -> Result<Comparison, Rejection> {
    compare(
        a,
        b,
        published_widths,
        ComparisonMode::CompleteFootprints,
        shared_approach,
        remaining,
    )
}

/// 固定邻边与其他固定边的交会是排序锚点。这里核对交会及两侧顺序，
/// 不向任何一条变更车道签发路幅资格。
pub(super) fn fixed_events(
    a: Lane<'_>,
    b: Lane<'_>,
    remaining: &mut usize,
) -> Result<Vec<Meeting>, Rejection> {
    compare(
        a,
        b,
        [a.width_m, b.width_m],
        ComparisonMode::Events,
        [0; 2],
        remaining,
    )
    .map(|result| result.meetings)
}

/// 返回已证实的单一合流接触域的两侧起点，仅供候选排序使用。
pub(super) fn source_merge_start(
    [a, b]: [&[Point]; 2],
    [width_a, width_b]: [f64; 2],
    work: &mut usize,
) -> Result<[f64; 2], Rejection> {
    let lines = [Line::new(a, width_a, work)?, Line::new(b, width_b, work)?];
    let proof = survey(&lines, (width_a + width_b) * 0.5, true, true, work)?;
    match proof.regions.as_slice() {
        [region] if region.event.kind == MeetingKind::Merge && region.event.at == [1., 1.] => {
            Ok(region.spans.map(|span| span[0]))
        }
        _ => Err(Rejection::Unproven),
    }
}

/// 合流候选只以来源接触起点处的净距排序，完整接触范围仍由 compare 核验。
pub(super) struct MergeProbe {
    line: Line,
    onset: [f64; 2],
}

impl MergeProbe {
    pub(super) fn new(
        points: &[Point],
        width: f64,
        onset: f64,
        work: &mut usize,
    ) -> Result<Self, Rejection> {
        let line = Line::new(points, width, work)?;
        let onset = line.at_station(onset);
        Ok(Self { line, onset })
    }

    pub(super) fn separation(&self, other: &Self, work: &mut usize) -> Result<f64, Rejection> {
        let distance = |point, peer: &Self, work: &mut usize| {
            spend(work, peer.line.chords.len())?;
            Ok::<f64, Rejection>(
                peer.line
                    .chords
                    .iter()
                    .map(|chord| chord.nearest(point).0)
                    .fold(f64::INFINITY, f64::min),
            )
        };
        Ok(distance(self.onset, other, work)?.min(distance(other.onset, self, work)?))
    }
}

enum ComparisonMode {
    Events,
    MatchedFootprints,
    CompleteFootprints,
}

fn compare(
    a: Lane<'_>,
    b: Lane<'_>,
    published_widths: [f64; 2],
    mode: ComparisonMode,
    shared_approach: [usize; 2],
    remaining: &mut usize,
) -> Result<Comparison, Rejection> {
    let footprints = !matches!(mode, ComparisonMode::Events);
    let complete = matches!(mode, ComparisonMode::CompleteFootprints);
    let source_widths = [a.width_m, b.width_m];
    let same_widths = source_widths == published_widths;
    let inspect =
        |points: [&[Point]; 2], [width_a, width_b]: [f64; 2], inner: bool, work: &mut usize| {
            let radius = (width_a + width_b) * 0.5;
            let lines = [
                Line::new(points[0], width_a, work)?,
                Line::new(points[1], width_b, work)?,
            ];
            let prefix = shared_approach[usize::from(!inner)];
            let checked =
                survey_with_shared_approach(&lines, radius, footprints, inner, prefix, work)?;
            if !complete && checked.unassigned.is_some() {
                return Err(Rejection::Unproven);
            }
            Ok(checked)
        };
    let source = inspect([a.source, b.source], source_widths, true, remaining)?;
    let identical = same_widths
        && a.source == a.published
        && b.source == b.published
        && shared_approach[0] == shared_approach[1];
    // 点列和宽度完全相同才可复用来源边界。
    let published;
    let after = if identical {
        &source
    } else {
        published = inspect(
            [a.published, b.published],
            published_widths,
            false,
            remaining,
        )?;
        &published
    };
    match (source.unassigned, after.unassigned) {
        // survey 仅在唯一的连通域没有中心线事件时给出 unassigned。
        // 点列与宽度都相同时，同一实际接触域直接构成数学同一性证明。
        (Some(before), Some(now)) if !identical => {
            contain_unassigned([a, b], before, now, remaining)?;
        }
        (Some(_), Some(_)) | (None, None) => {}
        (None, Some(_)) if source.regions.is_empty() && source.clearance > 0. => {
            return Err(Rejection::CreatedContact);
        }
        (None, Some(_)) if source.regions.is_empty() => return Err(Rejection::NewOverlap),
        _ => return Err(Rejection::ChangedMeetings),
    }
    if source.regions.len() != after.regions.len() {
        return Err(Rejection::ChangedMeetings);
    }
    let mut meetings = Vec::new();
    for (old, new) in source.regions.iter().zip(&after.regions) {
        if old.second_rank != new.second_rank {
            return Err(Rejection::ChangedMeetings);
        }
        meetings.push(old.event.compare(new.event)?);
        if footprints {
            if old.radial_join || new.radial_join {
                if old.whole.contains(&None) || new.whole.contains(&None) {
                    return Err(Rejection::Unproven);
                }
                if old.whole != new.whole {
                    return Err(Rejection::ChangedCoverage);
                }
            }
            for (before, now) in old.spans.iter().zip(&new.spans) {
                // 等宽的径向接续沿该接点自然向外退离。异宽时仍须
                // 比较接触站位，避免新宽度扩张同一个接触域。
                if same_widths && old.radial_join && new.radial_join {
                    continue;
                }
                if now[0] < before[0] || now[1] > before[1] {
                    return Err(Rejection::NewOverlap);
                }
            }
        }
    }
    Ok(Comparison {
        source_clearance_m: source.clearance,
        published_clearance_m: after.clearance,
        meetings,
    })
}

/// 无中心线事件的既有接触须在每条轨迹的两种里程尺度下都收在来源内。
///
/// 发布折线上落在来源折线上的折点是两条折线的共同点。有共同点时，两种尺度都只在
/// 接触端点两侧相邻的共同点之间换算：折点倒圆让车道在别处变短，不改变这一段内
/// 发布站位与来源站位的对应。没有共同点时这两个点取车道首末，即整条车道按比例、
/// 按米数各比一次。
///
/// 两端各自换算，会把接触区间里面的共同点之间增加的弧长也扣掉。所以有共同点时另比较
/// 接触区间本身的弧长，不得比来源长，见 [`CommonStations::contact_growth`]。
fn contain_unassigned(
    lanes: [Lane<'_>; 2],
    before: [[f64; 2]; 2],
    now: [[f64; 2]; 2],
    remaining: &mut usize,
) -> Result<(), Rejection> {
    spend(remaining, lanes.len())?;
    for ((lane, old), new) in lanes.into_iter().zip(before).zip(now) {
        if old[0] >= old[1] || new[0] >= new[1] {
            return Err(Rejection::Unproven);
        }
        let common = CommonStations::of(lane, remaining)?;
        if common.rows.is_empty() && (new[0] < old[0] || new[1] > old[1]) {
            return Err(Rejection::NewOverlap);
        }

        let old_length = arclength_bounds(lane.source, remaining)?;
        let new_length = arclength_bounds(lane.published, remaining)?;
        // 来源接触取内界，制品接触取外界。用最不利弧长并逐项外向舍入，
        // 保证比较的米制端点仍保守，弧长改变时不能借归一化掩盖扩张。
        let old_start = if old[0] == 0. {
            0.
        } else {
            (old[0] * old_length[1]).next_up()
        };
        let old_end = (old[1] * old_length[0]).next_down();
        let new_start = (new[0] * new_length[0]).next_down().max(0.);
        let new_end = (new[1] * new_length[1]).next_up();
        if old_start >= old_end {
            return Err(Rejection::Unproven);
        }
        if common.rows.is_empty() {
            if new_start < old_start || new_end > old_end {
                return Err(Rejection::NewOverlap);
            }
            continue;
        }
        let ends = [new_length[1], old_length[0]];
        // 接触到达车道首末端时，两版的首末端是同一处，不必换算。
        let starts_inside =
            new[0] == 0. && old[0] == 0. || common.source_range(new_start, ends)[0] >= old_start;
        let ends_inside =
            new[1] == 1. && old[1] == 1. || common.source_range(new_end, ends)[1] <= old_end;
        if !starts_inside
            || !ends_inside
            || common.contact_growth(lane, [new_start, new_end], [old_start, old_end], remaining)?
                > 0.
        {
            return Err(Rejection::NewOverlap);
        }
    }
    Ok(())
}

/// 发布折线与来源折线的共同点。
struct CommonStations {
    /// 每个共同点的 [发布站位, 来源站位]，按升序，不含车道首末。
    rows: Vec<[f64; 2]>,
    /// 每个共同点在发布点列里的下标，与 `rows` 一一对应。
    knots: Vec<usize>,
    /// 认定共同点时，发布折点到来源折线的距离上限。
    tolerance: f64,
    /// 共同点来源站位的误差上界。
    slack: f64,
}

impl CommonStations {
    /// 发布折点到来源折线的距离不超过坐标量化的误差时，认定它落在来源折线上。
    /// 共同点须沿两条折线同向前进，否则不认定任何共同点。
    fn of(lane: Lane<'_>, remaining: &mut usize) -> Result<Self, Rejection> {
        let Lane {
            source, published, ..
        } = lane;
        let radius = published
            .iter()
            .flatten()
            .fold(0.0_f64, |radius, c| radius.max(c.abs()));
        // 发布坐标是 f32；每个坐标的舍入误差不超过半个末位。
        let tolerance = 3.0_f64.sqrt() * radius * f64::from(f32::EPSILON);
        let none = Self {
            rows: Vec::new(),
            knots: Vec::new(),
            tolerance,
            slack: 2. * tolerance,
        };
        if source.len() < 2 || published.len() < 3 {
            return Ok(none);
        }
        let mut starts = Vec::with_capacity(source.len());
        let mut total = 0.;
        for pair in source.windows(2) {
            starts.push(total);
            total += length(pair);
        }
        let mut rows: Vec<[f64; 2]> = Vec::new();
        let mut knots = Vec::new();
        let (mut chord, mut station) = (0, 0.);
        for (knot, pair) in published.windows(2).take(published.len() - 2).enumerate() {
            station += length(pair);
            let point = pair[1];
            for c in chord..source.len() - 1 {
                spend(remaining, 1)?;
                let (a, b) = (source[c], source[c + 1]);
                let d: Point = std::array::from_fn(|i| b[i] - a[i]);
                let square = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
                if square == 0. {
                    continue;
                }
                let t =
                    ((0..3).map(|i| (point[i] - a[i]) * d[i]).sum::<f64>() / square).clamp(0., 1.);
                let foot: Point = std::array::from_fn(|i| a[i] + t * d[i]);
                if length(&[point, foot]) > tolerance {
                    continue;
                }
                let row = [station, starts[c] + t * square.sqrt()];
                let last = rows.last().copied().unwrap_or([0.; 2]);
                if row[0] <= last[0] || row[1] <= last[1] || row[1] >= total {
                    return Ok(none);
                }
                rows.push(row);
                knots.push(knot + 1);
                chord = c;
                break;
            }
        }
        Ok(Self {
            rows,
            knots,
            ..none
        })
    }

    /// 接触区间发布后比来源增加的弧长，已扣除坐标舍入能造成的部分；不大于 0 表示没有
    /// 增加。`now` 和 `before` 是发布和来源的接触区间，单位米。
    ///
    /// 接触区间里的共同点和车道首末在两版里是同一处，来源路径改为经过它们的发布坐标，
    /// 这些点的舍入误差就不会算成增长。相邻两点之间的发布折点不在来源折线上，舍入只能
    /// 使弧长增加到有限的程度：弧长是各折点坐标的凸函数，增量不超过每个折点的舍入误差
    /// 乘以两侧弦的单位方向之差。两项都只取决于折点本身的坐标，不随整条车道的最大坐标
    /// 放大。接触区间端点到最近一个共同点的两段直接相减；[`Self::source_range`] 已要求
    /// 换算后的端点留有余量。
    fn contact_growth(
        &self,
        lane: Lane<'_>,
        now: [f64; 2],
        before: [f64; 2],
        remaining: &mut usize,
    ) -> Result<f64, Rejection> {
        let Lane {
            source, published, ..
        } = lane;
        spend(remaining, source.len() + published.len())?;
        let total = |points: &[Point]| points.windows(2).map(length).sum::<f64>();
        let lengths = [total(published), total(source)];
        let last = published.len() - 1;
        // 接触区间里的 [发布站位, 来源站位] 和发布折点下标。
        let marks: Vec<_> = std::iter::once(([0.; 2], 0))
            .chain(self.rows.iter().copied().zip(self.knots.iter().copied()))
            .chain(std::iter::once((lengths, last)))
            .filter(|(row, _)| now[0] <= row[0] && row[0] <= now[1])
            .collect();
        let mut growth = (now[1] - now[0]) - (before[1] - before[0]);
        let (Some((first, _)), Some((end, _))) = (marks.first(), marks.last()) else {
            return Ok(growth);
        };
        growth += (end[1] - first[1]) - (end[0] - first[0]);

        // 首末端偏离来源超过坐标舍入时不是同一处，来源路径仍取来源端点。
        let shared = |knot: usize| {
            let point = published[knot];
            let end = match knot {
                0 => source[0],
                _ if knot == last => source[source.len() - 1],
                _ => return point,
            };
            if length(&[point, end]) <= self.tolerance {
                point
            } else {
                end
            }
        };
        let mut vertices = source
            .windows(2)
            .scan(0., |station, pair| {
                *station += length(pair);
                Some((*station, pair[1]))
            })
            .peekable();
        for pair in marks.windows(2) {
            let ([(from, a), (to, b)], mut path) = ([pair[0], pair[1]], vec![shared(pair[0].1)]);
            while let Some((station, vertex)) = vertices.next_if(|(station, _)| *station < to[1]) {
                // 来源折点与共同点相距不超过坐标舍入时是同一处，不重复经过。
                if station > from[1]
                    && [a, b]
                        .iter()
                        .all(|&knot| length(&[shared(knot), vertex]) > self.tolerance)
                {
                    path.push(vertex);
                }
            }
            path.push(shared(b));
            let piece = &published[a..=b];
            let rounding: f64 = piece
                .windows(3)
                .map(|w| {
                    let [x, y, z] = w[1];
                    // f32 的舍入误差不超过坐标的半个机器精度。
                    let error = x.hypot(y).hypot(z) * f64::from(f32::EPSILON) / 2.;
                    let [u, v] = [direction(&w[..2]), direction(&w[1..])];
                    error * length(&[u, v])
                })
                .sum();
            growth += total(piece) - total(&path) - rounding;
        }
        // 弧长按 f64 逐弦累加，另计这些运算的舍入。
        let count = (source.len() + published.len()) as f64;
        Ok(growth - 8. * count * f64::EPSILON * (lengths[0] + lengths[1]))
    }

    /// 发布站位对应的来源站位范围：在它两侧相邻的共同点之间，按比例和按米数各
    /// 换算一次，取两者的下界和上界，并计入共同点的误差。`ends` 是车道末端的
    /// [发布站位, 来源站位]。
    fn source_range(&self, station: f64, ends: [f64; 2]) -> [f64; 2] {
        let after = self.rows.partition_point(|row| row[0] <= station);
        let from = after.checked_sub(1).map_or([0.; 2], |i| self.rows[i]);
        let to = self.rows.get(after).copied().unwrap_or(ends);
        let along = station - from[0];
        let metric = from[1] + along;
        let proportional = if to[0] > from[0] {
            from[1] + along * (to[1] - from[1]) / (to[0] - from[0])
        } else {
            from[1]
        };
        [
            metric.min(proportional) - self.slack,
            metric.max(proportional) + self.slack,
        ]
    }
}

fn length(pair: &[Point]) -> f64 {
    (pair[1][0] - pair[0][0])
        .hypot(pair[1][1] - pair[0][1])
        .hypot(pair[1][2] - pair[0][2])
}

/// 一条弦的单位方向；长度为零时为零向量。
fn direction(pair: &[Point]) -> Point {
    let length = length(pair);
    std::array::from_fn(|i| {
        if length > 0. {
            (pair[1][i] - pair[0][i]) / length
        } else {
            0.
        }
    })
}

fn arclength_bounds(points: &[Point], remaining: &mut usize) -> Result<[f64; 2], Rejection> {
    let count = points
        .len()
        .checked_sub(1)
        .ok_or(Rejection::InvalidGeometry)?;
    spend(remaining, count)?;
    let mut length = [0., 0.];
    // survey 已核对点列为有限的水平几何。逐运算取外界，不用局部
    // 浮点弧长或近似为精确值，且每一弦与原有几何预算使用同一额度。
    for pair in points.windows(2).filter(|pair| pair[0] != pair[1]) {
        let [x, z] = [0, 2].map(|axis| {
            let delta = (pair[1][axis] - pair[0][axis]).abs();
            let lower = delta.next_down().max(0.);
            let upper = delta.next_up();
            [
                (lower * lower).next_down().max(0.),
                (upper * upper).next_up(),
            ]
        });
        let lower = (x[0] + z[0]).next_down().max(0.).sqrt().next_down().max(0.);
        let upper = (x[1] + z[1]).next_up().sqrt().next_up();
        length = [
            (length[0] + lower).next_down().max(0.),
            (length[1] + upper).next_up(),
        ];
    }
    if length[0] <= 0. || !length[1].is_finite() {
        return Err(Rejection::Unproven);
    }
    Ok(length)
}

/// 非相邻弦相近时，证明中间整段任一子弧向两端延长都使端点间距严格增加。
/// 从相邻的同向弦起归纳。两弦同向时，短一弦的子弧已给出近端导数，
/// 再向对侧远端移动只会增加该导数。转角较大时直接核对四个端点投影。
pub(super) fn same_lane(lane: Lane<'_>, remaining: &mut usize) -> Result<(), Rejection> {
    for points in [lane.source, lane.published] {
        let line = Line::new(points, lane.width_m, remaining)?;
        let mut last_turn = None;
        for (j, &b) in line.chords.iter().enumerate() {
            spend(remaining, j)?;
            for (i, &a) in line.chords[..j].iter().enumerate().rev() {
                if !a.forward(b) && (i + 1 == j || !a.receding(b)) {
                    last_turn = Some(last_turn.map_or(i, |k: usize| k.max(i)));
                }
                if last_turn.is_some_and(|k| i <= k) {
                    if i + 1 == j {
                        if !a.unfolded(b) {
                            return Err(Rejection::Unproven);
                        }
                    } else if a.contact(b, line.pad * 2.0)?.distance
                        <= lane.width_m + line.pad * 2.0
                    {
                        return Err(Rejection::Unproven);
                    }
                }
            }
        }
    }
    Ok(())
}

// 弦对的接触域是两个参数上仿射向量范数的次水平集，因而是凸集。相邻弦对
// 只在公共端点到对侧弦确有接触时相连。角点相接同样可沿单维邻接到达。
fn survey(
    lines: &[Line; 2],
    radius: f64,
    footprints: bool,
    inner: bool,
    remaining: &mut usize,
) -> Result<Survey, Rejection> {
    survey_with_shared_approach(lines, radius, footprints, inner, 0, remaining)
}

fn survey_with_shared_approach(
    lines: &[Line; 2],
    radius: f64,
    footprints: bool,
    inner: bool,
    shared: usize,
    remaining: &mut usize,
) -> Result<Survey, Rejection> {
    let pad = lines[0].pad + lines[1].pad;
    if shared > 0 {
        spend(remaining, shared)?;
        if lines.iter().any(|line| line.chords.len() <= shared)
            || lines[0]
                .chords
                .iter()
                .zip(&lines[1].chords)
                .take(shared)
                .any(|(a, b)| a.point(0.) != b.point(0.) || a.point(1.) != b.point(1.))
        {
            return Err(Rejection::Unproven);
        }
    }
    let mut clearance = f64::INFINITY;
    let mut near = BTreeMap::<Cell, Contact>::new();
    let mut regions = Vec::new();
    for (i, &a) in lines[0].chords.iter().enumerate() {
        spend(remaining, lines[1].chords.len())?;
        for (j, &b) in lines[1].chords.iter().enumerate() {
            // 身份一致的共用弦仍参加接触域计算。共用段的接缝本身不计为两支路交会。
            let hit = if shared > 0 && i == shared && j == shared {
                a.declared_split(b)?
            } else if i == j && i < shared {
                Contact {
                    distance: 0.,
                    closest: [0., 0.],
                    event: None,
                }
            } else if i.max(j) <= shared && i.abs_diff(j) == 1 && shared > 0 {
                let [u, v] = if i < j { [1., 0.] } else { [0., 1.] };
                if a.point(u) != b.point(v) || (!a.forward(b) && !a.unfolded(b)) {
                    return Err(Rejection::Unproven);
                }
                Contact {
                    distance: 0.,
                    closest: [u, v],
                    event: None,
                }
            } else {
                a.contact(b, pad)?
            };
            let gap = hit.distance - radius;
            clearance = clearance.min(gap - pad);
            if !footprints {
                if let Some(event) = hit.event {
                    if regions.len() == MAX_CONTACTS {
                        return Err(Rejection::Budget);
                    }
                    regions.push(Region {
                        event,
                        spans: event.at.map(|s| [s, s]),
                        second_rank: 0,
                        radial_join: false,
                        whole: [None; 2],
                    });
                }
                continue;
            }
            if gap > pad {
                continue;
            }
            if gap >= -pad {
                return Err(Rejection::Unproven);
            }
            // 限制活跃弦对，防止近似重合的长线占满工作区。
            if near.len() == MAX_CONTACTS {
                return Err(Rejection::Budget);
            }
            near.insert([i, j], hit);
        }
    }
    while let Some(first) = near.pop_first() {
        let mut event = None;
        let mut spans = [[1.0_f64, 0.0_f64]; 2];
        let mut extent = [[usize::MAX, 0]; 2];
        let mut end_gaps = [[f64::INFINITY; 2]; 2];
        let mut todo = vec![first];
        while let Some((cell, hit)) = todo.pop() {
            let chords = [lines[0].chords[cell[0]], lines[1].chords[cell[1]]];
            if let Some(found) = hit.event
                && event.replace(found).is_some()
            {
                return Err(Rejection::Unproven);
            }
            for axis in 0..2 {
                extent[axis][0] = extent[axis][0].min(cell[axis]);
                extent[axis][1] = extent[axis][1].max(cell[axis]);
                let [lo, hi] = reach(
                    chords[axis],
                    chords[1 - axis],
                    hit.closest[axis],
                    radius,
                    pad,
                    inner,
                    remaining,
                )?;
                spans[axis][0] = spans[axis][0].min(lo);
                spans[axis][1] = spans[axis][1].max(hi);
                for (end, nearest) in end_gaps[axis].iter_mut().enumerate() {
                    // 只累积同一连通域内的实际端点净距。归一化投影的
                    // 来源内界或发布外界都不能单独判定整边是否受接触。
                    let terminal = if end == 0 {
                        cell[axis] == 0
                    } else {
                        cell[axis] + 1 == lines[axis].chords.len()
                    };
                    if terminal {
                        spend(remaining, 1)?;
                        let gap =
                            chords[1 - axis].nearest(chords[axis].point(end as f64)).0 - radius;
                        *nearest = nearest.min(gap);
                        continue;
                    }
                    let mut neighbor = cell;
                    neighbor[axis] = if end == 0 {
                        cell[axis] - 1
                    } else {
                        cell[axis] + 1
                    };
                    if !near.contains_key(&neighbor) {
                        continue;
                    }
                    spend(remaining, 1)?;
                    let gap = chords[1 - axis].nearest(chords[axis].point(end as f64)).0 - radius;
                    if gap.abs() <= pad {
                        return Err(Rejection::Unproven);
                    }
                    if gap < 0.0 {
                        todo.push((neighbor, near.remove(&neighbor).expect("known neighbor")));
                    }
                }
            }
        }
        let Some(event) = event else {
            if !regions.is_empty() || !near.is_empty() {
                return Err(Rejection::Unproven);
            }
            return Ok(Survey {
                clearance,
                regions,
                unassigned: Some(spans),
            });
        };
        let radial_join =
            event.kind == MeetingKind::Join && radial_join(lines, extent, event, remaining)?;
        let whole = [0, 1].map(|axis| {
            let far = usize::from(event.at[axis] == 0.);
            let gap = end_gaps[axis][far];
            (gap.abs() > pad).then_some(gap < 0.)
        });
        regions.push(Region {
            event,
            spans,
            radial_join,
            whole,
            second_rank: 0,
        });
    }
    // 两个局部交会若在任一车道的站位上混叠，不能据此确定受影响的先后关系。
    for axis in [1, 0] {
        regions.sort_by(|a, b| a.event.at[axis].total_cmp(&b.event.at[axis]));
        if regions.windows(2).any(|w| {
            let [a, b] = [w[0].event, w[1].event];
            w[0].spans[axis][1] >= w[1].spans[axis][0]
                || a.at[axis] + a.error[axis] >= b.at[axis] - b.error[axis]
        }) {
            return Err(Rejection::Unproven);
        }
        if axis == 1 {
            for (i, region) in regions.iter_mut().enumerate() {
                region.second_rank = i;
            }
        }
    }
    Ok(Survey {
        clearance,
        regions,
        unassigned: None,
    })
}

/// 两侧行驶方向都在同一个半角小于 45° 的锥内时，各侧离接点的
/// 径向距离严格增加。两侧从接点向外的向量互成钝角，任一位置到对侧
/// 的最近点就是接点。局部接触范围恰为径向距离不超过半宽和的区间。
fn radial_join(
    lines: &[Line; 2],
    extent: [[usize; 2]; 2],
    event: Encounter,
    remaining: &mut usize,
) -> Result<bool, Rejection> {
    let pivot = if event.at[0] == 0. {
        extent[0][0]
    } else {
        extent[0][1]
    };
    let heading = lines[0].chords[pivot];
    for (line, [first, last]) in lines.iter().zip(extent) {
        spend(remaining, last - first + 1)?;
        if line.chords[first..=last]
            .iter()
            .any(|c| !c.aligned(heading))
        {
            return radial_from_vertices(lines, extent, event, remaining);
        }
    }
    Ok(true)
}

/// 大转角下直接检查每弦的径向距离递增，并检查两侧顶点相对接点的向量
/// 互成钝角。点积在弦对上为双线性函数，端点界覆盖全部内部点。
fn radial_from_vertices(
    lines: &[Line; 2],
    extent: [[usize; 2]; 2],
    event: Encounter,
    remaining: &mut usize,
) -> Result<bool, Rejection> {
    let sides = [0, 1].map(|i| &lines[i].chords[extent[i][0]..=extent[i][1]]);
    let origin = if event.at[0] == 0. {
        sides[0][0].point(0.)
    } else {
        sides[0][sides[0].len() - 1].point(1.)
    };
    for (side, at) in sides.iter().zip(event.at) {
        spend(remaining, side.len())?;
        if side.iter().any(|c| !c.radial(origin, at == 0.)) {
            return Ok(false);
        }
    }
    for a in sides[0] {
        spend(remaining, sides[1].len())?;
        if sides[1].iter().any(|&b| !a.opposite(b, origin)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 点到对侧线段的距离是凸函数。由已知近点向两端各求一次边界，始终保留
/// 来源侧已证有接触的内点，或发布侧已证分离的外点（最宽可达整条弦）。
fn reach(
    chord: Chord,
    other: Chord,
    center: f64,
    radius: f64,
    pad: f64,
    inner: bool,
    remaining: &mut usize,
) -> Result<[f64; 2], Rejection> {
    spend(remaining, 1)?;
    if other.nearest(chord.point(center)).0 >= radius - pad {
        return Err(Rejection::Unproven);
    }
    let mut result = [0.; 2];
    for (end, station) in result.iter_mut().enumerate() {
        let mut inside = center;
        let mut outside = end as f64;
        let mut t = outside;
        for _ in 0..=f64::MANTISSA_DIGITS {
            spend(remaining, 1)?;
            let gap = other.nearest(chord.point(t)).0 - radius;
            // 数值不确定的试点不能扩大来源内界，也不能缩小发布外界。
            if gap < -pad || (!inner && gap <= pad) {
                inside = t;
            } else {
                outside = t;
            }
            t = (inside + outside) * 0.5;
            if t == inside || t == outside {
                break;
            }
        }
        let t = if inner { inside } else { outside };
        *station = chord.bound(t, inner == (end == 0));
    }
    Ok(result)
}
