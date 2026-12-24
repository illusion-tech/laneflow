//! 按固定人口和末道路 0 号车道派生来源坐标。

use super::population::PopulationRecord;
use crate::{CheckFault, Result, output::digest::hex_encode, sumo::SumoNetwork};
use std::collections::{BTreeMap, HashMap};
use twox_hash::XxHash3_64;

/// 取样规则的标识，写入路线目录。改变取格方式须换标识。
pub(crate) const DERIVATION_ID: &str = "LF-REAL-LUST-ARRIVAL-v2";
/// 摘要的用途前缀。取格规则换版时不变，同一辆车沿用同一个摘要。
const DRAW_PREFIX: &[u8] = b"LF-REAL-LUST-ARRIVAL-v1\0";
/// 规范弦须长于 100 mm，单格最少容纳两段各 101 mm 的整数来源长度。
const MIN_CELL_MM: u32 = 202;
/// 到达位置离道路起点的最小距离，让整车能在到达前驶离路口。整条道路都不够远时取最末一格。
pub(crate) const MIN_ARRIVAL_MM: u32 = 15_000;

pub(crate) fn arrival_key(vehicle: &str) -> u64 {
    let mut bytes = DRAW_PREFIX.to_vec();
    bytes.extend_from_slice(vehicle.as_bytes());
    XxHash3_64::oneshot_with_seed(0, &bytes)
}

pub(crate) fn station_mm(key: u64, length_mm: u32) -> Option<u32> {
    let length = u128::from(length_mm);
    let cells = u128::from(length_mm / MIN_CELL_MM);
    let last = cells.checked_sub(1)?;
    // 中点 (2j + 1) L / 2K 不小于最小距离的第一格。
    let first = (2 * u128::from(MIN_ARRIVAL_MM) * cells)
        .saturating_sub(length)
        .div_ceil(2 * length)
        .min(last);
    let cell = first + ((u128::from(key >> 11) * (cells - first)) >> 53);
    let middle = (2 * cell + 1) * length / (2 * cells);
    u32::try_from(middle).ok()
}

pub(crate) fn cut_key(raw_lane: &str, position_mm: u32) -> String {
    format!("arrival.{}.{position_mm}", hex_encode(raw_lane.as_bytes()))
}

#[derive(Clone)]
pub(crate) struct DestinationRoad {
    pub reference_lane: String,
    pub length_mm: u32,
    pub vehicles_at: BTreeMap<u32, Vec<String>>,
}

#[derive(Default)]
pub(crate) struct Arrivals {
    pub roads: BTreeMap<String, DestinationRoad>,
    pub positions: Vec<u32>,
}

impl Arrivals {
    /// 只保留所给道路上的到达站位。人口序位不随裁剪保留，结果不能用于生成路线。
    pub(crate) fn on_roads(&self, keep: impl Fn(&str) -> bool) -> Self {
        Self {
            roads: self
                .roads
                .iter()
                .filter(|(road, _)| keep(road))
                .map(|(road, destination)| (road.clone(), destination.clone()))
                .collect(),
            positions: Vec::new(),
        }
    }

    pub fn from_population(network: &SumoNetwork, population: &[PopulationRecord]) -> Result<Self> {
        let mut references = HashMap::new();
        for lane in network
            .lanes
            .iter()
            .filter(|l| !l.function_internal && l.index == 0)
        {
            references
                .entry(lane.edge_id.as_str())
                .and_modify(|v| *v = None)
                .or_insert(Some(lane));
        }
        let mut arrivals = Self::default();
        for record in population {
            let road = record
                .road_edge_ids
                .last()
                .expect("validated population route");
            let error = |reason: &str| {
                CheckFault::ArrivalReferenceInvalid.at(
                    [&record.vehicle_id, road],
                    format!(
                        "vehicle {:?}, destination road {road:?}: {reason}",
                        record.vehicle_id
                    ),
                )
            };
            let destination = match arrivals.roads.entry(road.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let lane = references
                        .get(road.as_str())
                        .copied()
                        .flatten()
                        .ok_or_else(|| error("missing or ambiguous reference lane 0"))?;
                    let length_mm = lane
                        .length
                        .to_strict_positive_millis()
                        .ok()
                        .and_then(|length| u32::try_from(length).ok())
                        .ok_or_else(|| {
                            error("reference length must be positive integral u32 millimetres")
                        })?;
                    entry.insert(DestinationRoad {
                        reference_lane: lane.id.clone(),
                        length_mm,
                        vehicles_at: BTreeMap::new(),
                    })
                }
            };
            let position = station_mm(arrival_key(&record.vehicle_id), destination.length_mm)
                .ok_or_else(|| error("reference lane has no interior arrival cell"))?;
            destination
                .vehicles_at
                .entry(position)
                .or_default()
                .push(record.vehicle_id.clone());
            arrivals.positions.push(position);
        }
        Ok(arrivals)
    }
}

#[test]
fn shortest_cells_and_extreme_draws_stay_clear_of_both_ends() {
    for key in [0, 1 << 63, u64::MAX] {
        assert_eq!(station_mm(key, 201), None, "no interior cell for {key}");
        assert_eq!(station_mm(key, 202), Some(101), "one cell for {key}");
        // 整条道路都不够远时取最末一格。
        assert_eq!(
            station_mm(key, 405),
            Some(303),
            "last of two cells for {key}"
        );
        assert_eq!(station_mm(key, 15_101), Some(14_998), "last cell for {key}");
        assert_eq!(station_mm(key, 15_202), Some(15_100), "only cell for {key}");
    }
}

#[test]
fn draws_start_at_the_first_cell_beyond_the_minimum_distance() {
    // 30 m 分成 148 格，第 74 格的中点是 14,898 mm，下一格是 15,101 mm。
    assert_eq!(station_mm(0, 30_000), Some(15_101));
    assert_eq!(station_mm(u64::MAX, 30_000), Some(29_898));
    for length_mm in (202..60_000).step_by(97) {
        let cells = length_mm / MIN_CELL_MM;
        let middles: Vec<_> = (0..cells)
            .map(|cell| (2 * cell + 1) * length_mm / (2 * cells))
            .collect();
        let first = middles.iter().find(|&&middle| middle >= MIN_ARRIVAL_MM);
        assert_eq!(
            station_mm(0, length_mm).as_ref(),
            first.or(middles.last()),
            "{length_mm} mm"
        );
        assert_eq!(station_mm(u64::MAX, length_mm).as_ref(), middles.last());
    }
}

#[test]
fn arrival_draws_match_reference_vectors() {
    for (vehicle, key, cut) in [
        ("1", 0xc126_a43e_916a_1b0b, 18_686),
        ("veh_000001", 0x6254_e021_593d_bce0, 16_868),
        ("车辆-1", 0x1e1b_839f_8d3f_ec33, 15_454),
    ] {
        assert_eq!(arrival_key(vehicle), key, "reference XXH3 for {vehicle}");
        assert_eq!(station_mm(key, 20_000), Some(cut), "20 m for {vehicle}");
    }
}
