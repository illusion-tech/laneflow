use crate::{
    convert::{
        arrival::{arrival_key, station_mm},
        population::PopulationRecord,
    },
    sumo::{ExactDecimal, SumoNetwork, vtype::SumoVType},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Road {
    length_mm: u32,
    raw: BTreeSet<u32>,
    cuts: BTreeSet<u32>,
}

/// 首尾边界和相邻的不同来源切点之间的完整间隔。
fn spans(positions: &BTreeSet<u32>, length_mm: u32) -> impl Iterator<Item = u32> + '_ {
    let starts = std::iter::once(0).chain(positions.iter().copied());
    positions
        .iter()
        .copied()
        .chain([length_mm])
        .zip(starts)
        .map(|(end, start)| end - start)
}

fn millimetres(metres: ExactDecimal) -> u32 {
    // 精确乘 1000；秒换算毫秒使用相同的十进制操作。
    let scaled = metres
        .to_strict_positive_millis()
        .expect("positive integral source millimetres");
    u32::try_from(scaled).expect("source length fits u32")
}

pub(super) fn check_source_stations(
    network: &SumoNetwork,
    records: &[PopulationRecord],
    vtypes: &[SumoVType],
) {
    let mut roads: BTreeMap<_, _> = network
        .lanes
        .iter()
        .filter(|lane| !lane.function_internal && lane.index == 0)
        .map(|lane| {
            (
                lane.edge_id.as_str(),
                Road {
                    length_mm: millimetres(lane.length),
                    ..Road::default()
                },
            )
        })
        .collect();

    let mut largest_shift = 0;
    for record in records {
        let id = &record.vehicle_id;
        let end = record
            .road_edge_ids
            .last()
            .expect("selected DUE has a last road");
        let road = roads.get_mut(end.as_str()).expect("destination lane zero");
        let key = arrival_key(id);
        let cut = station_mm(key, road.length_mm)
            .unwrap_or_else(|| panic!("no source cell for {id} on {end}"));
        let raw = u32::try_from((u128::from(key >> 11) * u128::from(road.length_mm)) >> 53)
            .expect("source draw fits its lane");
        largest_shift = largest_shift.max(cut.abs_diff(raw));
        road.raw.insert(raw);
        road.cuts.insert(cut);
    }
    let mut destinations = 0;
    let mut cuts = 0;
    let mut short_raw_spans = 0;
    let mut short_raw_roads = 0;
    let mut min_span = u32::MAX;
    for road in roads.values().filter(|r| !r.cuts.is_empty()) {
        destinations += 1;
        cuts += road.cuts.len();
        let short = spans(&road.raw, road.length_mm)
            .filter(|&span| span <= 100)
            .count();
        short_raw_spans += short;
        short_raw_roads += usize::from(short > 0);
        min_span = min_span.min(
            spans(&road.cuts, road.length_mm)
                .min()
                .expect("road has spans"),
        );
    }
    assert_eq!(records.len(), 10_000, "fixed population");
    assert_eq!(
        (destinations, cuts),
        (2_501, 9_947),
        "destination roads and distinct source cuts"
    );
    assert_eq!(
        (short_raw_roads, short_raw_spans),
        (53, 67),
        "raw draws at most 100 mm apart, including endpoints"
    );
    assert_eq!(min_span, 101, "minimum source span in millimetres");
    assert_eq!(
        largest_shift, 101,
        "maximum shift from the integer source draw in millimetres"
    );
    let envelopes: BTreeMap<_, _> = vtypes
        .iter()
        .map(|v| {
            let length = v
                .length
                .checked_add(v.min_gap)
                .expect("vehicle length plus gap");
            (v.id.as_str(), millimetres(length))
        })
        .collect();
    let short_starts = records
        .iter()
        .filter(|record| {
            let road = &roads[record.road_edge_ids[0].as_str()];
            let first_span = road.cuts.first().copied().unwrap_or(road.length_mm);
            first_span < envelopes[record.type_id.as_str()]
        })
        .count();
    assert_eq!(
        short_starts, 176,
        "first source fragment shorter than the departure envelope"
    );
}
