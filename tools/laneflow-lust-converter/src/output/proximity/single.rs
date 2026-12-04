//! 供机动接续与统一站位配对核对的单一连通域。此处不授予通过资格。
use super::*;

type Spans = [[f64; 2]; 2];

#[derive(Clone, Copy)]
pub(in crate::output) struct SingleContact {
    pub clearance: [f64; 2],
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
        meeting,
        ends: old.ends,
        source: old.spans,
        published: new.spans,
        radial: old.radial && new.radial,
        unchanged: lanes.iter().all(|s| s.source == s.published),
    })
}
