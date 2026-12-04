//! 三条连续有向边的首尾两边可能隔着一段短边发生路幅接触。
use super::*;

fn concatenate([a, m, b]: [&[Point]; 3], remaining: &mut usize) -> Result<Vec<Point>, Rejection> {
    if [a, m, b].iter().any(|line| line.len() < 2) || a.last() != m.first() || m.last() != b.first()
    {
        return Err(Rejection::Unproven);
    }
    for line in [a, m, b] {
        spend(remaining, line.len())?;
    }
    Ok(a.iter().chain(&m[1..]).chain(&b[1..]).copied().collect())
}

struct ContactRange {
    clearance: f64,
    spans: [[f64; 2]; 2],
}

// 每一接触弦对都须在朝两侧外端移动时严格远离。反向移动时接触必然
// 连续保持，故整个接触域连到 (1, 0)，且每侧投影都是单一区间。
fn contact_range(
    first: &[Point],
    last: &[Point],
    width: f64,
    inner: bool,
    remaining: &mut usize,
) -> Result<ContactRange, Rejection> {
    let a = Line::new(first, width, remaining)?;
    let b = Line::new(last, width, remaining)?;
    let pad = a.pad + b.pad;
    let mut result = ContactRange {
        clearance: f64::INFINITY,
        spans: [[1., 0.]; 2],
    };
    for &x in &a.chords {
        spend(remaining, b.chords.len())?;
        for &y in &b.chords {
            let hit = x.contact(y, pad)?;
            let gap = hit.distance - width;
            result.clearance = result.clearance.min(gap - pad);
            if gap > pad {
                continue;
            }
            if gap >= -pad || hit.event.is_some() || !x.receding(y) {
                return Err(Rejection::Unproven);
            }
            for (axis, (one, other)) in [(x, y), (y, x)].into_iter().enumerate() {
                let [lo, hi] = reach(one, other, hit.closest[axis], width, pad, inner, remaining)?;
                let span = &mut result.spans[axis];
                span[0] = span[0].min(lo);
                span[1] = span[1].max(hi);
            }
        }
    }
    if result.spans[0][1] != 1. || result.spans[1][0] != 0. {
        return Err(Rejection::Unproven);
    }
    Ok(result)
}

pub(in crate::output) fn through(
    lanes: [Lane<'_>; 3],
    remaining: &mut usize,
) -> Result<Comparison, Rejection> {
    let [first, middle, last] = lanes;
    let width_m = first.width_m;
    if middle.width_m != width_m || last.width_m != width_m {
        return Err(Rejection::Unproven);
    }
    let old = contact_range(first.source, last.source, width_m, true, remaining)?;
    let new = contact_range(first.published, last.published, width_m, false, remaining)?;
    if (first.source != first.published || last.source != last.published)
        && (new.spans[0][0] < old.spans[0][0] || new.spans[1][1] > old.spans[1][1])
    {
        return Err(Rejection::NewOverlap);
    }
    let source = concatenate(lanes.map(|l| l.source), remaining)?;
    let published = concatenate(lanes.map(|l| l.published), remaining)?;
    let all = Lane {
        source: &source,
        published: &published,
        width_m,
    };
    same_lane(all, remaining)?;
    let before = Lane {
        source: &source[..source.len() - last.source.len() + 1],
        published: &published[..published.len() - last.published.len() + 1],
        width_m,
    };
    let after = Lane {
        source: &source[first.source.len() - 1..],
        published: &published[first.published.len() - 1..],
        width_m,
    };
    // 直接接续及把中间边分别并到两端后的接续，均须只有原来的有向接点。
    for (a, b) in [
        (first, middle),
        (middle, last),
        (before, last),
        (first, after),
    ] {
        let check = pair(a, b, remaining)?;
        if !matches!(check.meetings.as_slice(), [e] if e.kind == MeetingKind::Join
            && e.source == [1., 0.] && e.published == [1., 0.])
        {
            return Err(Rejection::Unproven);
        }
    }
    Ok(Comparison {
        source_clearance_m: old.clearance,
        published_clearance_m: new.clearance,
        meetings: vec![],
    })
}
