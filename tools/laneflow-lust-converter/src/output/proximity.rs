//! 两条有向折线的连续名义路幅核查。交会的来源授权由持有完整机动的调用方判断。

use std::collections::BTreeMap;

use crate::lane_checks::readback::OVERLAP_TOLERANCE_METERS;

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

/// 重叠不超过这个深度（米）的部分可以全部由坐标舍入造成，不计入接触范围。规范坐标在 8,192 m
/// 以内时，`f32` 舍入使两条车道的间距改变不到 0.7 mm。
const ROUNDING_OVERLAP_METERS: f64 = 0.001;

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
    /// 名义路幅净距的保守下界，等于 `gap - pad`。
    clearance: f64,
    /// 量得的名义路幅净距，以及它的误差上界。
    gap: f64,
    pad: f64,
    regions: Vec<Region>,
    /// 在本次比较范围内没有中心线事件的接触域，除可以不计的浅接触域外只有这一个。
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
/// 接触域不得比来源加深或越出来源接触区间超过容差，见 [`contain_unassigned`]。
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
    let inspect = |points: [&[Point]; 2],
                   [width_a, width_b]: [f64; 2],
                   inner: bool,
                   shallow: f64,
                   work: &mut usize| {
        let radius = (width_a + width_b) * 0.5;
        let lines = [
            Line::new(points[0], width_a, work)?,
            Line::new(points[1], width_b, work)?,
        ];
        let prefix = shared_approach[usize::from(!inner)];
        let checked =
            survey_with_shared_approach(&lines, radius, footprints, inner, prefix, shallow, work)?;
        if !complete && checked.unassigned.is_some() {
            return Err(Rejection::Unproven);
        }
        Ok(checked)
    };
    let source = inspect([a.source, b.source], source_widths, true, 0., remaining)?;
    let identical = same_widths
        && a.source == a.published
        && b.source == b.published
        && shared_approach[0] == shared_approach[1];
    // 点列和宽度完全相同才可复用来源边界。
    let published;
    // 坐标舍入可使既有接触断开，多出的浅接触域不计。来源没有这样的接触时不放宽。
    let shallow = source.unassigned.map_or(0., |_| ROUNDING_OVERLAP_METERS);
    let after = if identical {
        &source
    } else {
        published = inspect(
            [a.published, b.published],
            published_widths,
            false,
            shallow,
            remaining,
        )?;
        &published
    };
    match (source.unassigned, after.unassigned) {
        // survey 仅在各接触域都没有中心线事件、需要计的只有一个时给出 unassigned。
        // 点列与宽度都相同时，同一实际接触域直接构成数学同一性证明。
        (Some(before), Some(_)) if !identical => {
            // 两次量测的误差不计为加深，恰好加深到容差时结论不随折点数量改变。
            let error = source.pad + after.pad;
            if source.gap - after.gap > OVERLAP_TOLERANCE_METERS + error {
                return Err(Rejection::NewOverlap);
            }
            contain_unassigned([a, b], published_widths, before, remaining)?;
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

/// 无中心线事件的既有接触，发布后在每条车道上都不得越出来源接触区间 `before` 两端超过
/// [`OVERLAP_TOLERANCE_METERS`]。重叠不超过 [`ROUNDING_OVERLAP_METERS`] 的部分不计。
///
/// 发布车道上的一处对应来源中心线上离它最近的一处，越出多少沿来源中心线量取，不按发布车道的
/// 里程换算：别处的折角倒圆、同一条直线上多一个折点都不改变对应关系。
///
/// 两端的位置含计算误差，两条车道接近平行时误差沿车道放大。误差使越出多少不能确定时，按超出
/// 处理。
fn contain_unassigned(
    [a, b]: [Lane<'_>; 2],
    [width_a, width_b]: [f64; 2],
    before: [[f64; 2]; 2],
    remaining: &mut usize,
) -> Result<(), Rejection> {
    // 来源全长接触的车道没有可以越出的地方。
    if before == [[0., 1.]; 2] {
        return Ok(());
    }
    let source = [
        Line::new(a.source, a.width_m, remaining)?,
        Line::new(b.source, b.width_m, remaining)?,
    ];
    let published = [
        Line::new(a.published, width_a, remaining)?,
        Line::new(b.published, width_b, remaining)?,
    ];
    // 中心线距离小于这个值的地方，重叠超过坐标舍入。
    let radius = (width_a + width_b) * 0.5 - ROUNDING_OVERLAP_METERS;
    let pad = published[0].pad + published[1].pad;
    let mut overlaps: Vec<(Cell, [f64; 2])> = Vec::new();
    for (i, &x) in published[0].chords.iter().enumerate() {
        spend(remaining, published[1].chords.len())?;
        for (j, &y) in published[1].chords.iter().enumerate() {
            let hit = x.contact(y, pad)?;
            if hit.distance - radius < -2. * pad {
                overlaps.push(([i, j], hit.closest));
            }
        }
    }
    for axis in 0..2 {
        if before[axis] == [0., 1.] {
            continue;
        }
        let chords = overlaps.iter().map(|(cell, _)| cell[axis]);
        let (Some(first), Some(last)) = (chords.clone().min(), chords.max()) else {
            return Ok(());
        };
        // 重叠区间的两端在首末两条有重叠的弦上。
        let mut span = [1.0_f64, 0.0_f64];
        for (cell, closest) in &overlaps {
            if cell[axis] != first && cell[axis] != last {
                continue;
            }
            let chord = published[axis].chords[cell[axis]];
            let other = published[1 - axis].chords[cell[1 - axis]];
            let [low, high] = reach(chord, other, closest[axis], radius, pad, false, remaining)?;
            span = [span[0].min(low), span[1].max(high)];
        }
        let line = &source[axis];
        let margin = (OVERLAP_TOLERANCE_METERS + line.pad + pad) / line.length;
        let allowed = [before[axis][0] - margin, before[axis][1] + margin];
        for chord in &published[axis].chords[first..=last] {
            spend(remaining, 4 * line.chords.len())?;
            if !line.nearest_within(chord.clipped(span), allowed)? {
                return Err(Rejection::NewOverlap);
            }
        }
    }
    Ok(())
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
    survey_with_shared_approach(lines, radius, footprints, inner, 0, 0., remaining)
}

/// 各接触域都没有中心线事件时，可以证明重叠处处不超过 `shallow` 米的附加接触域不计。
fn survey_with_shared_approach(
    lines: &[Line; 2],
    radius: f64,
    footprints: bool,
    inner: bool,
    shared: usize,
    shallow: f64,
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
    let mut smallest_gap = f64::INFINITY;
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
            smallest_gap = smallest_gap.min(gap);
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
    // 没有中心线事件的接触域里最深的一个：最深处的净距和站位范围。
    let mut unassigned: Option<(f64, [[f64; 2]; 2])> = None;
    while let Some(first) = near.pop_first() {
        let mut event = None;
        let mut deepest = f64::INFINITY;
        let mut spans = [[1.0_f64, 0.0_f64]; 2];
        let mut extent = [[usize::MAX, 0]; 2];
        let mut end_gaps = [[f64::INFINITY; 2]; 2];
        let mut todo = vec![first];
        while let Some((cell, hit)) = todo.pop() {
            let chords = [lines[0].chords[cell[0]], lines[1].chords[cell[1]]];
            deepest = deepest.min(hit.distance - radius);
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
            let other = unassigned.map_or(f64::INFINITY, |(gap, _)| gap);
            // 两个接触域中较浅的一个须可以不计。
            if !regions.is_empty() || deepest.max(other) < pad - shallow {
                return Err(Rejection::Unproven);
            }
            if deepest < other {
                unassigned = Some((deepest, spans));
            }
            continue;
        };
        if unassigned.is_some() {
            return Err(Rejection::Unproven);
        }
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
        clearance: smallest_gap - pad,
        gap: smallest_gap,
        pad,
        regions,
        unassigned: unassigned.map(|(_, spans)| spans),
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
