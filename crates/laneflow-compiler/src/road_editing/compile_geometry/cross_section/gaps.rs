use super::*;
use crate::road_editing::gap::{Gap, GapRow};
use std::sync::Arc;

/// left 是走廊展开后的标称成员下标。间隔仅参与横向距离累加。
pub(in crate::road_editing::compile_geometry) struct Positioned<'a> {
    pub left: usize,
    pub section: Option<u32>,
    pub gap: &'a Arc<Gap>,
}

pub(in crate::road_editing::compile_geometry) fn collect<'a>(
    plan: &'a ResolvedCorridorPlan<'_>,
    scratch: &mut GeometryScratchBudget,
) -> Result<Vec<Positioned<'a>>, GeometryCompilationError> {
    let corridor = plan.corridor.authoring_geometry.as_ref().expect("resolved");
    let count = plan.elements.iter().fold(corridor.gaps.len(), |n, e| {
        n.saturating_add(match e {
            ResolvedCorridorElement::RoadSection(s) => s.gaps.len(),
            _ => 0,
        })
    });
    scratch.reserve::<Positioned>(count)?;
    let mut rows = Vec::with_capacity(count);
    let mut offset = 0;
    let mut across = corridor.gaps.iter().peekable();
    let lane_direction = |l: &crate::declaration::AuthoringLaneDeclaration| {
        l.authoring_geometry.as_ref().map(|g| g.direction)
    };
    for (i, e) in plan.elements.iter().enumerate() {
        match e {
            ResolvedCorridorElement::FacilityBand(_) => offset += 1,
            ResolvedCorridorElement::RoadSection(section) => {
                for g in &section.gaps {
                    let j = g.left as usize;
                    let pair = section
                        .lanes
                        .get(j..j + 2)
                        .ok_or_else(|| not_proven(&g.source.primary))?;
                    if lane_direction(&pair[0]) != lane_direction(&pair[1]) {
                        return Err(not_proven(&g.source.primary));
                    }
                    rows.push(Positioned {
                        left: offset + j,
                        section: Some(i as u32),
                        gap: g,
                    });
                }
                offset += section.lanes.len();
                if let Some(g) = across.next_if(|g| g.left as usize == i) {
                    let right = plan.elements.get(i + 1);
                    let Some(ResolvedCorridorElement::RoadSection(right)) = right else {
                        return Err(not_proven(&g.source.primary));
                    };
                    let a = section.lanes.last().and_then(lane_direction);
                    let b = right.lanes.first().and_then(lane_direction);
                    if a.is_none() || a != b {
                        return Err(not_proven(&g.source.primary));
                    }
                    rows.push(Positioned {
                        left: offset - 1,
                        section: None,
                        gap: g,
                    });
                }
            }
        }
    }
    if let Some(g) = across.next() {
        return Err(not_proven(&g.source.primary));
    }
    Ok(rows)
}

pub(in crate::road_editing::compile_geometry) fn slot(
    gaps: &[Positioned<'_>],
    member: usize,
) -> usize {
    member + gaps.partition_point(|g| g.left < member)
}

pub(super) fn compile(
    gaps: &[Positioned<'_>],
    boundaries: &[WidthBoundary],
    domain: [f64; 2],
    station_error: f64,
    scratch: &mut GeometryScratchBudget,
) -> Result<Box<[GapRow]>, GeometryCompilationError> {
    retain::<GapRow>(scratch, gaps.len())?;
    let mut rows = Vec::with_capacity(gaps.len());
    for (i, g) in gaps.iter().enumerate() {
        let at = &g.gap.source.primary;
        let index = g.left + i + 1;
        let a = boundaries[index].millimeters;
        let b = boundaries[index + 1].millimeters;
        let mut widths_mm = [0; 2];
        for (end, width) in [g.gap.width.start_width_meters, g.gap.width.end_width_meters]
            .into_iter()
            .enumerate()
        {
            let delta = i64::from(a[end].ok_or_else(|| not_proven(at))?)
                - i64::from(b[end].ok_or_else(|| not_proven(at))?);
            widths_mm[end] = u32::try_from(delta).map_err(|_| not_proven(at))?;
            if (widths_mm[end] == 0) != (width == 0.) {
                return Err(not_proven(at));
            }
        }
        let n = g.gap.support.len();
        retain::<[(u64, u32); 2]>(scratch, n)?;
        scratch.reserve::<[u64; 2]>(n)?;
        let mut stations = Vec::with_capacity(n);
        let mut ranges = Vec::with_capacity(n);
        for s in &g.gap.support {
            let mut nodes = [(0, 0); 2];
            for (i, end) in s.ends.iter().enumerate() {
                let value = match *end {
                    BoundaryStation::Fixed(v) => v,
                    BoundaryStation::CorridorEndpoint => domain[i],
                };
                if !(domain[0]..=domain[1]).contains(&value) {
                    return Err(not_proven(&s.source.primary));
                }
                nodes[i] = crate::road_editing::station_proof::node(
                    domain[0],
                    crate::road_editing::native_curve::Scalar::exact(value).widen(station_error),
                    Some(value),
                )
                .map_err(|_| not_proven(&s.source.primary))?;
            }
            if nodes[0].0 >= nodes[1].0 {
                return Err(not_proven(&s.source.primary));
            }
            ranges.push(nodes.map(|p| p.0));
            stations.push(nodes);
        }
        ranges.sort_unstable();
        if ranges.windows(2).any(|w| w[0][1] > w[1][0]) {
            return Err(not_proven(at));
        }
        drop(ranges);
        scratch.release::<[u64; 2]>(n);
        rows.push(GapRow {
            section_element: g.section,
            declaration: Arc::clone(g.gap),
            widths_mm,
            stations: stations.into_boxed_slice(),
        });
    }
    rows.sort_unstable_by_key(|g| (g.section_element, g.declaration.left));
    Ok(rows.into_boxed_slice())
}
