//! 从制品核对到达位置的提供情况。
//!
//! 一个到达位置在制品里对应一条按来源车道和站位命名的车道边，路线目录按同一个键选终点。
//! 这里只按键查找，不看发射时登记了哪些切点。

use std::collections::{BTreeMap, BTreeSet};

use laneflow_static_network::SharedNetworkRevision;

use crate::{
    convert::{
        arrival::{Arrivals, cut_key},
        routes::compiled::edge_ordinal_by_key,
    },
    sumo::SumoNetwork,
};

/// 一条道路上的到达位置，单位毫米。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RoadArrivals {
    /// 固定人口请求的到达位置，和在该处结束的行程数。
    pub requested: BTreeMap<u32, usize>,
    /// 至少有一条车道发布了到达切点的到达位置。
    pub published: BTreeSet<u32>,
}

impl RoadArrivals {
    /// 没有任何车道发布的到达位置，和在该处结束的行程数。
    pub(crate) fn missing(&self) -> impl Iterator<Item = (u32, usize)> {
        self.requested
            .iter()
            .filter(|(position, _)| !self.published.contains(position))
            .map(|(&position, &trips)| (position, trips))
    }
}

/// 按道路列出有到达请求的外部道路，和制品里实际提供的到达位置。
pub(crate) fn read_back(
    network: &SumoNetwork,
    revision: &SharedNetworkRevision,
    arrivals: &Arrivals,
) -> BTreeMap<String, RoadArrivals> {
    let mut roads: BTreeMap<String, RoadArrivals> = BTreeMap::new();
    for lane in network.lanes.iter().filter(|lane| !lane.function_internal) {
        let Some(destination) = arrivals.roads.get(&lane.edge_id) else {
            continue;
        };
        let road = roads
            .entry(lane.edge_id.clone())
            .or_insert_with(|| RoadArrivals {
                requested: destination
                    .vehicles_at
                    .iter()
                    .map(|(&position, vehicles)| (position, vehicles.len()))
                    .collect(),
                published: BTreeSet::new(),
            });
        road.published
            .extend(destination.vehicles_at.keys().filter(|&&position| {
                edge_ordinal_by_key(revision, &cut_key(&lane.id, position)).is_some()
            }));
    }
    roads
}
