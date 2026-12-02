//! 读回间隔的物理成员，核对标称边缘和同走廊支撑锚点。
use super::*;
use laneflow_format::RegistryCheckedTableView;

pub(super) fn read_gaps(
    table: RegistryCheckedTableView<'_>,
    traffic: &SharedTrafficNetwork,
    lanes: &[Option<Lane>],
    options: SharedNetworkBuildOptions<'_>,
) -> Result<Vec<LaneGap>, BuildError> {
    let mut result = allocate_vec(table.row_count(), STRUCTURE)?;
    let relations = traffic.relations();
    for (i, row) in table.rows().enumerate() {
        let at = mapping_row(12, i as u32);
        poll_cancelled(options, i as u32)?;
        let ordinal = index(row, 2)?;
        let left = index(row, 3)?;
        let j = left as usize;
        let (owner, corridor, pair) = match checked_field(row, 1, STRUCTURE)? {
            RegistryCheckedFieldValue::U16(1) => {
                let c = RoadCorridorOrdinal::from_raw(ordinal);
                let elements = relations.corridor_elements(c).ok_or(at)?;
                let [
                    CorridorElement::RoadSection(a),
                    CorridorElement::RoadSection(b),
                ] = elements
                    .get(j..)
                    .and_then(|s| s.first_chunk::<2>())
                    .ok_or(at)?
                else {
                    return Err(at);
                };
                let a = relations
                    .section_lanes(*a)
                    .and_then(|s| s.last())
                    .ok_or(at)?;
                let b = relations
                    .section_lanes(*b)
                    .and_then(|s| s.first())
                    .ok_or(at)?;
                (BoundaryOwner::Corridor(c), c, [*a, *b])
            }
            RegistryCheckedFieldValue::U16(2) => {
                let s = RoadSectionOrdinal::from_raw(ordinal);
                let pair = relations
                    .section_lanes(s)
                    .and_then(|s| s.get(j..))
                    .and_then(|s| s.first_chunk::<2>())
                    .ok_or(at)?;
                (
                    BoundaryOwner::Section(s),
                    relations.section_corridor(s).ok_or(at)?,
                    *pair,
                )
            }
            _ => return Err(at),
        };
        let [a, b] = pair.map(|l| lanes.get(l.index()).copied().flatten());
        let (a, b) = (a.ok_or(at)?, b.ok_or(at)?);
        validate(
            at,
            a.corridor == corridor
                && b.corridor == corridor
                && a.increasing == b.increasing
                && result
                    .last()
                    .is_none_or(|g: &LaneGap| (g.owner, g.left_index) < (owner, left)),
        )?;
        result.push(LaneGap {
            owner,
            corridor,
            left_index: left,
            lanes: pair,
            widths_mm: [index(row, 4)?, index(row, 5)?],
            support: RangeU32::new(0, 0),
            covered: RangeU32::new(0, 0),
        });
    }
    Ok(result)
}

pub(super) struct SupportCoverage {
    pub rows: Box<[GapSupport]>,
    pub intervals: Box<[[u64; 2]]>,
}

pub(super) fn read_support(
    table: RegistryCheckedTableView<'_>,
    gaps: &mut [LaneGap],
    ranges: &[Option<RangeU32>],
    stations: &[u64],
    errors: &[u32],
    options: SharedNetworkBuildOptions<'_>,
) -> Result<SupportCoverage, BuildError> {
    let mut rows = allocate_vec(table.row_count(), STRUCTURE)?;
    let mut previous = None;
    for (i, row) in table.rows().enumerate() {
        poll_cancelled(options, i as u32)?;
        let at = mapping_row(13, i as u32);
        let gap = index(row, 1)?;
        let g = gaps.get_mut(gap as usize).ok_or(at)?;
        let RegistryCheckedFieldValue::Utf8(name) = checked_field(row, 2, STRUCTURE)? else {
            return Err(at);
        };
        validate(at, previous.is_none_or(|p| p < (gap, name)))?;
        previous = Some((gap, name));
        let nodes = [index(row, 3)?, index(row, 4)?];
        let domain = ranges[g.corridor.index()].ok_or(at)?;
        validate(
            at,
            domain.start() <= nodes[0]
                && nodes[0] < nodes[1]
                && nodes[1] < domain.start() + domain.len(),
        )?;
        let mut key = [0; 53];
        key.get_mut(..name.len())
            .ok_or(at)?
            .copy_from_slice(name.as_bytes());
        if g.support.is_empty() {
            g.support.start = i as u32;
        }
        g.support.len += 1;
        rows.push(GapSupport {
            name: key,
            name_len: name.len() as u8,
            anchors: nodes,
            stations_mm: nodes.map(|n| stations[n as usize]),
            errors_mm: nodes.map(|n| errors[n as usize]),
        });
    }
    // 每条间隔单独按站位排序。原始内部重叠即使被端点误差掩盖也须拒绝。
    let mut covered = allocate_vec(table.row_count(), STRUCTURE)?;
    for g in gaps.iter_mut() {
        let start = g.support.start() as usize;
        let support = &mut rows[start..start + g.support.len() as usize];
        support.sort_unstable_by_key(|s| s.anchors);
        g.covered.start = covered.len() as u32;
        let mut iter = support.iter().peekable();
        while let Some(first) = iter.next() {
            let mut last = first;
            while let Some(next) = iter.peek() {
                if next.anchors[0] < last.anchors[1] {
                    return Err(mapping_row(13, start as u32));
                }
                if next.anchors[0] != last.anchors[1] {
                    break;
                }
                last = iter.next().expect("adjacent support");
            }
            let lo = first.stations_mm[0] + u64::from(first.errors_mm[0]);
            if let Some(hi) = last.stations_mm[1].checked_sub(u64::from(last.errors_mm[1]))
                && lo <= hi
            {
                covered.push([lo, hi]);
                g.covered.len += 1;
            }
        }
    }
    Ok(SupportCoverage {
        rows: rows.into_boxed_slice(),
        intervals: covered.into_boxed_slice(),
    })
}
