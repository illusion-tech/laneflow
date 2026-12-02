use super::interval::Interval;
use super::surface::Projection;
use super::{Failure, TrackQuery, Work, partition};
use crate::{CorridorElement, GapSupport, LaneFootprint, SharedNetworkRevision};
use laneflow_static_contract::StationSpan;

fn station_m(mm: u64) -> Interval {
    Interval::meters(mm * super::super::NM_PER_MM)
}

fn possible_support(
    rows: &[GapSupport],
    station: Interval,
    work: &mut Work,
) -> Result<bool, Failure> {
    // 具名支撑按标称站位排序。先用发布误差上限定位候选，再按各端点的实际误差核对闭外包。
    let search =
        station.with_error(Interval::from_millimetres(StationSpan::MAX_SOURCE_ERROR_MM).hi);
    let first = partition(rows, |r| station_m(r.stations_mm[1]).hi < search.lo, work)?;
    for row in &rows[first..] {
        work.charge()?;
        let [lo, hi] = row.stations_mm.map(station_m);
        if lo.lo > search.hi {
            break;
        }
        let [low_error, high_error] = row.errors_mm.map(Interval::from_millimetres);
        if (lo - low_error).lo <= station.hi && station.lo <= (hi + high_error).hi {
            return Ok(true);
        }
    }
    Ok(false)
}

fn edge(row: &LaneFootprint, side: usize, fraction: Interval) -> Interval {
    let [a, b] = row.ends_mm.map(|ends| f64::from(ends[side]));
    let millimetres = Interval::point(a) + Interval::point(b - a) * fraction;
    (millimetres / Interval::point(1_000.)).with_error(Interval::from_millimetres(row.error_mm).hi)
}

pub(super) enum Coverage {
    Inside,
    Outside(usize, Option<f64>),
    Uncertain(usize),
}

/// 四轮重复取样前绑定一次同向车道对。越出共同支撑或外缘时仍逐轮分段分类。
pub(super) struct SupportedPair<'a> {
    lanes: [&'a LaneFootprint; 2],
    stations: [Interval; 2],
}
impl<'a> SupportedPair<'a> {
    pub fn bind(
        network: &'a SharedNetworkRevision,
        q: &TrackQuery<'_>,
        work: &mut Work,
    ) -> Result<Option<Self>, Failure> {
        let map = network.station_mapping();
        let [left, right] = q.traversable_lanes else {
            return Ok(None);
        };
        if map.gaps.is_empty() {
            return Ok(None);
        }
        let r = network.traffic().relations();
        work.charge()?;
        let Some(section) = r.authoring_section(*left) else {
            return Ok(None);
        };
        if r.section_corridor(section) != Some(q.corridor) {
            return Ok(None);
        }
        let Some(lanes) = r.section_lanes(section) else {
            return Ok(None);
        };
        let mut pair = None;
        for (i, adjacent) in lanes.windows(2).enumerate() {
            work.charge()?;
            if adjacent == [*left, *right] {
                pair = Some((crate::BoundaryOwner::Section(section), i as u32));
                break;
            }
        }
        let Some(key) = pair else { return Ok(None) };
        let i = partition(&map.gaps, |g| (g.owner, g.left_index) < key, work)?;
        work.charge()?;
        let Some(gap) = map.gaps.get(i).filter(|g| (g.owner, g.left_index) == key) else {
            return Ok(None);
        };
        let spans = gap.covered.slice(&map.covered);
        let [lo, hi] = q.station_window_mm;
        let idx = partition(spans, |s| s[1] < lo, work)?;
        work.charge()?;
        let Some(span) = spans.get(idx).filter(|s| s[0] <= lo && hi <= s[1]) else {
            return Ok(None);
        };
        let get = |lane, work: &mut Work| -> Result<_, Failure> {
            let i = partition(&map.footprints, |r| r.lane < lane, work)?;
            work.charge()?;
            map.footprints
                .get(i)
                .filter(|r| r.lane == lane)
                .ok_or(Failure::Unavailable)
        };
        let lanes = [get(*left, work)?, get(*right, work)?];
        Ok(lanes.iter().all(|f| f.supports_wheel).then_some(Self {
            lanes,
            stations: span.map(station_m),
        }))
    }
    pub fn contains(
        &self,
        fractions: [Interval; 4],
        wheels: [Projection; 4],
        work: &mut Work,
    ) -> Result<bool, Failure> {
        work.charge()?;
        Ok(wheels.iter().zip(fractions).all(|(wheel, s)| {
            self.stations[0].hi <= wheel.station.lo
                && wheel.station.hi <= self.stations[1].lo
                && wheel.lateral.hi <= edge(self.lanes[0], 0, s).lo
                && wheel.lateral.lo >= edge(self.lanes[1], 1, s).hi
        }))
    }
}

pub(super) fn classify(
    network: &SharedNetworkRevision,
    query: &TrackQuery<'_>,
    fractions: [Interval; 4],
    wheels: [Projection; 4],
    work: &mut Work,
) -> Result<Coverage, Failure> {
    let relations = network.traffic().relations();
    work.charge()?;
    let elements = relations
        .corridor_elements(query.corridor)
        .ok_or(Failure::Binding)?;
    let mut eligible = query.traversable_lanes.iter().peekable();
    let mut possible = [false; 4];
    let mut distance = [f64::INFINITY; 4];
    let mut inside = [false; 4];
    let mut groups = [None; 4];
    let finish = |i: usize,
                  group: &mut Option<(&LaneFootprint, &LaneFootprint)>,
                  work: &mut Work,
                  possible: &mut [bool; 4],
                  distance: &mut [f64; 4],
                  inside: &mut [bool; 4]|
     -> Result<(), Failure> {
        if let Some((first, last)) = group.take() {
            work.charge()?;
            let left = edge(first, 0, fractions[i]);
            let right = edge(last, 1, fractions[i]);
            let at = wheels[i].lateral;
            distance[i] = distance[i].min((right - at).lo.max((at - left).lo).max(0.));
            possible[i] |= at.hi >= right.lo && at.lo <= left.hi;
            inside[i] |= at.lo >= right.hi && at.hi <= left.lo;
        }
        Ok(())
    };
    let mapping = network.station_mapping();
    let station_hull = wheels
        .iter()
        .map(|p| p.station)
        .reduce(Interval::hull)
        .expect("four wheels");
    let covers = |domain: &[u64; 2], s: Interval| {
        station_m(domain[0]).hi <= s.lo && s.hi <= station_m(domain[1]).lo
    };

    for (ei, element) in elements.iter().enumerate() {
        work.charge()?;
        let CorridorElement::RoadSection(section) = *element else {
            for (i, g) in groups.iter_mut().enumerate() {
                finish(i, g, work, &mut possible, &mut distance, &mut inside)?;
            }
            continue;
        };
        work.charge()?;
        for (j, lane) in relations
            .section_lanes(section)
            .ok_or(Failure::Binding)?
            .iter()
            .enumerate()
        {
            work.charge()?;
            let row = if eligible.next_if(|next| *next == lane).is_some() {
                let index = partition(&mapping.footprints, |r| r.lane < *lane, work)?;
                work.charge()?;
                Some(
                    mapping
                        .footprints
                        .get(index)
                        .filter(|r| r.lane == *lane)
                        .ok_or(Failure::Unavailable)?,
                )
                .filter(|r| r.supports_wheel)
            } else {
                None
            };
            let key = if j > 0 {
                Some((crate::BoundaryOwner::Section(section), (j - 1) as u32))
            } else {
                ei.checked_sub(1)
                    .map(|i| (crate::BoundaryOwner::Corridor(query.corridor), i as u32))
            };
            let support = if let Some(key) = key.filter(|_| {
                row.is_some() && groups.iter().any(Option::is_some) && !mapping.gaps.is_empty()
            }) {
                let index = partition(&mapping.gaps, |g| (g.owner, g.left_index) < key, work)?;
                work.charge()?;
                mapping
                    .gaps
                    .get(index)
                    .filter(|g| (g.owner, g.left_index) == key)
                    .map(|g| (g.covered.slice(&mapping.covered), mapping.named_support(g)))
            } else {
                None
            };
            // 四个车轮共享同一连续支撑时，只查一次站位索引。临近缺口时再分轮证明。
            let support = if let Some((covered, named)) = support {
                let k = partition(covered, |r| station_m(r[1]).hi < station_hull.lo, work)?;
                work.charge()?;
                (!covered.get(k).is_some_and(|r| covers(r, station_hull)))
                    .then_some((&covered[k..], named))
            } else {
                None
            };
            for (i, g) in groups.iter_mut().enumerate() {
                let Some(row) = row else {
                    finish(i, g, work, &mut possible, &mut distance, &mut inside)?;
                    continue;
                };
                if let (Some((_, previous)), Some((covered, named))) = (*g, support) {
                    let station = wheels[i].station;
                    let k = partition(covered, |r| station_m(r[1]).hi < station.lo, work)?;
                    work.charge()?;
                    if !covered.get(k).is_some_and(|r| covers(r, station)) {
                        if possible_support(named, station, work)? {
                            let left = edge(previous, 1, fractions[i]);
                            let right = edge(row, 0, fractions[i]);
                            let at = wheels[i].lateral;
                            possible[i] |= at.hi >= right.lo && at.lo <= left.hi;
                            distance[i] =
                                distance[i].min((right - at).lo.max((at - left).lo).max(0.));
                        }
                        finish(i, g, work, &mut possible, &mut distance, &mut inside)?;
                    }
                }
                *g = Some((g.map_or(row, |(first, _)| first), row));
            }
        }
    }
    if eligible.next().is_some() {
        return Err(Failure::Binding);
    }
    for (i, g) in groups.iter_mut().enumerate() {
        finish(i, g, work, &mut possible, &mut distance, &mut inside)?;
    }
    if let Some(i) = possible.iter().position(|&v| !v) {
        return Ok(Coverage::Outside(
            i,
            distance[i].is_finite().then_some(distance[i]),
        ));
    }
    Ok(inside
        .iter()
        .position(|&v| !v)
        .map_or(Coverage::Inside, Coverage::Uncertain))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn possible_support_uses_each_end_error_even_when_the_inner_interval_is_empty() {
        let row = |key, anchors, stations_mm, errors_mm| {
            let mut name = [0; 53];
            name[0] = key;
            GapSupport {
                name,
                name_len: 1,
                anchors,
                stations_mm,
                errors_mm,
            }
        };
        let rows = [
            row(b'a', [1, 2], [20_000, 20_001], [1, 1]),
            row(b'b', [3, 4], [30_000, 30_001], [0, 1]),
        ];
        for (station, expected) in [
            (19_998, false),
            (19_999, true),
            (20_002, true),
            (20_003, false),
            (29_999, false),
            (30_000, true),
            (30_002, true),
            (30_003, false),
        ] {
            assert_eq!(
                possible_support(&rows, station_m(station), &mut Work::new(16)),
                Ok(expected),
                "station = {station} mm"
            );
        }
    }
}
