//! 按固定人口和末道路 0 号车道派生来源坐标。

use super::population::PopulationRecord;
use crate::{CheckFault, Result, output::digest::hex_encode, sumo::SumoNetwork};
use std::collections::{BTreeMap, HashMap};
use twox_hash::XxHash3_64;

pub(crate) const DERIVATION_ID: &str = "LF-REAL-LUST-ARRIVAL-v1";
/// 规范弦须长于 100 mm，单格最少容纳两段各 101 mm 的整数来源长度。
const MIN_CELL_MM: u32 = 202;

pub(crate) fn arrival_key(vehicle: &str) -> u64 {
    let mut bytes = DERIVATION_ID.as_bytes().to_vec();
    bytes.push(0);
    bytes.extend_from_slice(vehicle.as_bytes());
    XxHash3_64::oneshot_with_seed(0, &bytes)
}

pub(crate) fn station_mm(key: u64, length_mm: u32) -> Option<u32> {
    let cells = length_mm / MIN_CELL_MM;
    if cells == 0 {
        return None;
    }
    let cell = (u128::from(key >> 11) * u128::from(cells)) >> 53;
    let middle = (2 * cell + 1) * u128::from(length_mm) / (2 * u128::from(cells));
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
    }
    assert_eq!(station_mm(0, 405), Some(101), "first of two cells");
    assert_eq!(station_mm(u64::MAX, 405), Some(303), "last of two cells");
}

#[test]
fn arrival_draws_match_reference_vectors() {
    for (vehicle, key, cut) in [
        ("1", 0xc126_a43e_916a_1b0b, 15_050),
        ("veh_000001", 0x6254_e021_593d_bce0, 7_777),
        ("车辆-1", 0x1e1b_839f_8d3f_ec33, 2_323),
    ] {
        assert_eq!(arrival_key(vehicle), key, "reference XXH3 for {vehicle}");
        assert_eq!(station_mm(key, 20_000), Some(cut), "20 m for {vehicle}");
    }
}
