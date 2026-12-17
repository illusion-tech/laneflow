//! 供机动接续与统一站位配对核对的单一连通域。此处不授予通过资格。
use super::*;

type Spans = [[f64; 2]; 2];

#[derive(Clone, Copy)]
pub(in crate::output) struct SingleContact {
    pub clearance: [f64; 2],
    pub pad: f64,
    pub meeting: Option<Meeting>,
    /// 两轴分别记录首端和末端是否接触。来源与读回须一一对应。
    pub ends: [[bool; 2]; 2],
    pub source: Spans,
    pub published: Spans,
    pub radial: bool,
    pub unchanged: bool,
}

struct Side {
    spans: Spans,
    event: Option<Encounter>,
    radial: bool,
    clearance: f64,
    pad: f64,
    ends: [[bool; 2]; 2],
}

pub(in crate::output) fn single_contact(
    lanes: [Lane<'_>; 2],
    remaining: &mut usize,
) -> Result<SingleContact, Rejection> {
    let radius = (lanes[0].width_m + lanes[1].width_m) * 0.5;
    let mut inspect = |points: [&[Point]; 2], inner| {
        let lines = [
            Line::new(points[0], lanes[0].width_m, remaining)?,
            Line::new(points[1], lanes[1].width_m, remaining)?,
        ];
        let found = survey(&lines, radius, true, inner, remaining)?;
        let (spans, event, radial) = match (found.regions.as_slice(), found.unassigned) {
            ([r], None) => (r.spans, Some(r.event), r.radial_join),
            ([], Some(spans)) => (spans, None, false),
            _ => return Err(Rejection::Unproven),
        };
        let pad = lines[0].pad + lines[1].pad;
        let mut ends = [[false; 2]; 2];
        for axis in [0, 1] {
            let chords = &lines[axis].chords;
            let other = &lines[1 - axis].chords;
            let endpoints = [chords[0].point(0.), chords[chords.len() - 1].point(1.)];
            for (end, point) in endpoints.into_iter().enumerate() {
                spend(remaining, other.len())?;
                let distance = other
                    .iter()
                    .map(|c| c.nearest(point).0)
                    .fold(f64::INFINITY, f64::min);
                if (distance - radius).abs() <= pad {
                    return Err(Rejection::Unproven);
                }
                ends[axis][end] = distance < radius;
            }
        }
        Ok(Side {
            spans,
            event,
            radial,
            ends,
            clearance: found.clearance,
            pad,
        })
    };
    let old = inspect(lanes.map(|s| s.source), true)?;
    let new = inspect(lanes.map(|s| s.published), false)?;
    let meeting = match (old.event, new.event) {
        (None, None) => None,
        (Some(a), Some(b)) => Some(a.compare(b)?),
        _ => return Err(Rejection::ChangedMeetings),
    };
    if old.ends != new.ends {
        return Err(Rejection::NewOverlap);
    }
    Ok(SingleContact {
        clearance: [old.clearance, new.clearance],
        pad: old.pad.max(new.pad),
        meeting,
        ends: old.ends,
        source: old.spans,
        published: new.spans,
        radial: old.radial && new.radial,
        unchanged: lanes.iter().all(|s| s.source == s.published),
    })
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::output) struct RetainedDomain {
    pub source: Spans,
    pub published: Spans,
    /// 无中心线交点时，同一站位对在来源与读回形状上的净距上界。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub common_gap_upper_m: Option<f64>,
}

fn common_gap(
    lanes: [Lane<'_>; 2],
    area: &SingleContact,
    remaining: &mut usize,
) -> Result<f64, Rejection> {
    // 固定接缝处的两端可直接用站位 0 或 1，避免远端弯曲带来的偏差。
    let radius = (lanes[0].width_m + lanes[1].width_m) * 0.5;
    let ends = |p: &[Point]| [p[0], p[p.len() - 1]];
    let source = lanes.map(|lane| ends(lane.source));
    let published = lanes.map(|lane| ends(lane.published));
    for i in [0, 1] {
        for j in [0, 1] {
            if !area.ends[0][i] || !area.ends[1][j] {
                continue;
            }
            let distance = |a: Point, b: Point| libm::hypot(a[0] - b[0], a[2] - b[2]);
            let d = distance(source[0][i], source[1][j])
                .max(distance(published[0][i], published[1][j]));
            let gap = (d - radius + area.pad).next_up();
            if gap < 0. {
                return Ok(gap);
            }
        }
    }
    // 来源最近点对处，距离至多增加双方同站位偏移之和。
    let mut gap = (area.clearance[0] + 3. * area.pad).next_up();
    for lane in lanes {
        spend(remaining, lane.source.len())?;
        spend(remaining, lane.published.len())?;
        let d = crate::output::source_shape::measure(lane.source, lane.published, &[])
            .map_err(|_| Rejection::Unproven)?;
        gap = (gap + d.upper_m).next_up();
    }
    (gap < 0.).then_some(gap).ok_or(Rejection::Unproven)
}

/// 双内边采用原拟合资格时，允许同一接触域沿车道伸缩。
/// 有交点时由调用方逐项核对机动、来源冲突和顺序。否则以同一对站位为证。
pub(in crate::output) fn retained_domain(
    lanes: [Lane<'_>; 2],
    remaining: &mut usize,
) -> Result<(Comparison, Box<RetainedDomain>), Rejection> {
    let area = single_contact(lanes, remaining)?;
    let common_gap_upper_m = if area.meeting.is_none() {
        Some(common_gap(lanes, &area, remaining)?)
    } else {
        None
    };
    let check = Comparison {
        source_clearance_m: area.clearance[0],
        published_clearance_m: area.clearance[1],
        meetings: area.meeting.into_iter().collect(),
    };
    Ok((
        check,
        Box::new(RetainedDomain {
            source: area.source,
            published: area.published,
            common_gap_upper_m,
        }),
    ))
}
