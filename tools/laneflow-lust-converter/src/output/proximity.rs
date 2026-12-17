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
/// 两种尺度都只在接触端点两侧相邻的共同点之间换算，见 [`CommonStations`]：折点倒圆让车道在
/// 别处变短，不改变这一段内发布站位与来源站位的对应。车道首末总是共同点，所以内部没有
/// 共同点时就是整条车道按比例、按米数各比一次。
///
/// 两端各自换算，会把接触区间里面的共同点之间增加的弧长也扣掉。所以另比较接触区间本身的
/// 弧长，不得比来源长，见 [`CommonStations::contact_before_rounding`]。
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
        let common = CommonStations::of(lane, remaining)?;
        let slack = common.slack;
        // 来源接触到达车道首末端时，发布接触不会超出这一端。
        let starts_inside =
            old[0] == 0. || common.source_stations(new_start)[0] - slack >= old_start;
        let ends_inside = old[1] == 1. || common.source_stations(new_end)[1] + slack <= old_end;
        if !starts_inside
            || !ends_inside
            || common.contact_before_rounding(lane.published, [new_start, new_end], remaining)?
                > old_end - old_start + slack
        {
            return Err(Rejection::NewOverlap);
        }
    }
    Ok(())
}

/// 发布折线与来源折线的共同点。
///
/// 发布坐标是 f32，来源折线经过一个发布折点的舍入区间时，这个折点落在来源折线上，是共同点，
/// 见 [`rounds_to`]。车道首末总是共同点。
struct CommonStations {
    /// 共同点的 [发布站位, 来源站位]，按站位升序，首项和末项是车道首末。
    stations: Vec<[f64; 2]>,
    /// 落在来源折线上的发布折点在来源折线上的位置，逐个发布折点给出。
    places: Vec<Option<Point>>,
    /// 站位和弧长按 f64 逐项累加的误差上界，城市尺度上不到 1 μm。
    slack: f64,
}

impl CommonStations {
    /// 来源站位和位置取来源折线上离发布折点最近的一处，不随同一条直线上另有多少折点改变。
    /// 内部折点须沿两条折线同向前进，否则一个也不认定。
    fn of(lane: Lane<'_>, remaining: &mut usize) -> Result<Self, Rejection> {
        let Lane {
            source, published, ..
        } = lane;
        spend(remaining, source.len() + published.len())?;
        let mut starts = Vec::with_capacity(source.len());
        let mut old_total = 0.;
        for pair in source.windows(2) {
            starts.push(old_total);
            old_total += length(pair);
        }
        let new_total: f64 = published.windows(2).map(length).sum();
        let last = published.len() - 1;
        let mut chords = source.windows(2).filter(|pair| pair[0] != pair[1]);
        let first_chord = chords.next().unwrap_or(source);
        let last_chord = chords.next_back().unwrap_or(first_chord);
        // 发布端点舍入后可以沿端弦落在来源端点之外，来源站位因此可以略小于 0 或略大于全长。
        let end = |point: Point, place: Point, chord: &[Point]| {
            let heading = direction(chord);
            rounds_to(point, [place, place]).map(|_| {
                let offset: f64 = (0..3).map(|i| (point[i] - place[i]) * heading[i]).sum();
                (offset, place)
            })
        };
        let first = end(published[0], source[0], first_chord);
        let finish = end(published[last], source[source.len() - 1], last_chord);
        let ends = [
            [0., first.map_or(0., |(offset, _)| offset)],
            [
                new_total,
                old_total + finish.map_or(0., |(offset, _)| offset),
            ],
        ];
        let count = (source.len() + published.len()) as f64;
        let scale = source
            .iter()
            .chain(published)
            .flatten()
            .fold(old_total.max(new_total), |scale, c| scale.max(c.abs()));

        let mut places = vec![None; published.len()];
        let mut stations = vec![ends[0]];
        let (mut from, mut station) = (0, 0.);
        for knot in 1..last {
            station += length(&published[knot - 1..=knot]);
            let point = published[knot];
            // 离发布折点最近的一处：[距离, 来源站位]、所在的弦和位置。
            let mut nearest: Option<([f64; 2], usize, Point)> = None;
            for c in from..source.len() - 1 {
                spend(remaining, 1)?;
                let chord = [source[c], source[c + 1]];
                let Some([low, high]) = rounds_to(point, chord) else {
                    if nearest.is_some() {
                        break;
                    }
                    continue;
                };
                let t = foot(point, chord).clamp(low, high);
                let place = along(chord, t);
                let distance = length(&[point, place]);
                if nearest.is_none_or(|([best, _], ..)| distance < best) {
                    nearest = Some(([distance, starts[c] + t * length(&chord)], c, place));
                }
                // 来源折点也在舍入区间里时，后面的弦还有一段在区间里。
                if high < 1. {
                    break;
                }
            }
            let Some(([_, at], c, place)) = nearest else {
                continue;
            };
            let previous = stations[stations.len() - 1];
            if station <= previous[0] || at <= previous[1] || at >= ends[1][1] {
                places.fill(None);
                stations.truncate(1);
                break;
            }
            from = c;
            places[knot] = Some(place);
            stations.push([station, at]);
        }
        places[0] = first.map(|(_, place)| place);
        places[last] = finish.map(|(_, place)| place);
        stations.push(ends[1]);
        Ok(Self {
            stations,
            places,
            slack: 16. * count * f64::EPSILON * scale,
        })
    }

    /// 发布站位对应的来源站位：在它两侧相邻的共同点之间，按米数和按比例各换算一次，返回
    /// 两者中较小和较大的一个。
    fn source_stations(&self, station: f64) -> [f64; 2] {
        let after = self
            .stations
            .partition_point(|at| at[0] <= station)
            .clamp(1, self.stations.len() - 1);
        let [from, to] = [self.stations[after - 1], self.stations[after]];
        let passed = station - from[0];
        let metric = from[1] + passed;
        let proportional = from[1] + passed * (to[1] - from[1]) / (to[0] - from[0]);
        [metric.min(proportional), metric.max(proportional)]
    }

    /// 发布的接触区间去掉坐标舍入之后的弧长。`now` 是发布的接触区间，长度单位米。
    ///
    /// 落在来源折线上的折点换回它在来源折线上的位置，这样得到的折线舍入后正是发布点列。只经过
    /// 舍入的点列因此换回来源折线上的点，不会变长。其余折点是改动过的点，按发布坐标计。
    fn contact_before_rounding(
        &self,
        published: &[Point],
        now: [f64; 2],
        remaining: &mut usize,
    ) -> Result<f64, Rejection> {
        spend(remaining, published.len())?;
        let (mut station, mut contact) = (0., 0.);
        for (chord, places) in published.windows(2).zip(self.places.windows(2)) {
            let chord = [chord[0], chord[1]];
            let before = [0, 1].map(|i| places[i].unwrap_or(chord[i]));
            let run = length(&chord);
            // 接触端点在弦的中间时，取发布折线上的这一点在换回后的弦上的垂足。
            let [from, to] = now.map(|at| {
                if at <= station + self.slack {
                    0.
                } else if at >= station + run - self.slack {
                    1.
                } else {
                    foot(along(chord, (at - station) / run), before).clamp(0., 1.)
                }
            });
            contact += (to - from).max(0.) * length(&before);
            station += run;
        }
        Ok(contact)
    }
}

/// 弦上舍入后得到发布折点 `point` 的部分，以弦上的比例表示。
///
/// 发布坐标是 f32，舍入之前的每个坐标都在 [`half_steps`] 给出的范围里。弦上的点按 f64
/// 算得，另计这一步的舍入。
fn rounds_to(point: Point, [a, b]: [Point; 2]) -> Option<[f64; 2]> {
    let mut range = [0.0_f64, 1.0_f64];
    for i in 0..3 {
        let scale = a[i].abs().max(b[i].abs()).max(point[i].abs());
        let pad = 16. * f64::EPSILON * scale;
        let [down, up] = half_steps(point[i]);
        let offset = point[i] - a[i];
        let [low, high] = [offset - down - pad, offset + up + pad];
        let d = b[i] - a[i];
        if d == 0. {
            if low > 0. || high < 0. {
                return None;
            }
            continue;
        }
        let bounds = [low / d, high / d];
        range[0] = range[0].max(bounds[0].min(bounds[1]));
        range[1] = range[1].min(bounds[0].max(bounds[1]));
    }
    (range[0] <= range[1]).then_some(range)
}

/// 舍入后得到 f32 坐标 `value` 的数，最多比它小多少、大多少。
///
/// 两侧各取到相邻 f32 距离的一半。2 的整数次幂两侧的间距不同，不能用一侧代替另一侧。
fn half_steps(value: f64) -> [f64; 2] {
    let value = value as f32;
    [value.next_down(), value.next_up()].map(|next| (f64::from(next) - f64::from(value)).abs() / 2.)
}

/// 点到弦所在直线的垂足，以弦上的比例表示；弦长为零时为 0。
fn foot(point: Point, [a, b]: [Point; 2]) -> f64 {
    let d: Point = std::array::from_fn(|i| b[i] - a[i]);
    let square: f64 = d.iter().map(|v| v * v).sum();
    if square == 0. {
        return 0.;
    }
    (0..3).map(|i| (point[i] - a[i]) * d[i]).sum::<f64>() / square
}

fn along([a, b]: [Point; 2], t: f64) -> Point {
    if t == 1. {
        return b;
    }
    std::array::from_fn(|i| a[i] + t * (b[i] - a[i]))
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
