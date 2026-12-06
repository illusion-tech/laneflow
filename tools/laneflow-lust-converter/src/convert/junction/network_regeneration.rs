//! 全网重生成的来源资格、完整使用方和接点规划。

use std::collections::{BTreeMap, BTreeSet};

use laneflow_compiler::GeometryDirectionProfile;

use crate::{
    Error, Result,
    convert::{arrival::Arrivals, signals::SignalArmAuthority},
    output::{
        emit::junction_regeneration::{FullJunctionRegeneration, qualify_full_network_source},
        model::{Signals, VehicleProfile},
    },
    sumo::{SUMO_ID_PREFIX, SumoNetwork},
};

use super::{
    NormalizedTopology, RequestBindings, regeneration::JunctionInput,
    regeneration_scope::RegenerationScope,
};

pub(crate) struct NetworkRegenerationSource<'a> {
    pub network: &'a SumoNetwork,
    pub topology: &'a NormalizedTopology,
    pub requests: &'a RequestBindings,
    pub signals: &'a Signals,
    pub phase_authority: &'a [SignalArmAuthority],
    pub arrivals: &'a Arrivals,
}

impl NetworkRegenerationSource<'_> {
    pub(crate) fn plan(
        &self,
        direction: GeometryDirectionProfile,
        profiles: &[VehicleProfile],
    ) -> Result<FullJunctionRegeneration<'static>> {
        let scope = RegenerationScope::from_normalized(
            self.network,
            self.topology,
            self.signals,
            self.arrivals,
        )?;
        let obligations = qualify_full_network_source(
            &self.topology.maneuver_paths, self.signals, self.phase_authority, self.requests,
        ).map_err(|error| Error::SumoModel(format!(
            "whole-network regeneration source coverage: {} maneuvers across {} junctions; {error}",
            self.topology.maneuver_paths.len(), scope.owners.len(),
        )))?;
        if !obligations.is_empty() {
            return Err(Error::SumoModel(format!(
                "whole-network regeneration has {} source yield obligations without a qualified network gate and gap plan; first: {:?}",
                obligations.len(),
                obligations[0],
            )));
        }

        let profiles: Vec<_> = profiles.iter().collect();
        let sites = self.departure_arrival_sites(&scope)?;
        let mut replacements = Vec::with_capacity(self.topology.maneuver_paths.len());
        for component in scope.components(&BTreeSet::new())?.into_values() {
            for owner in component.owner_ids {
                let source_id = owner
                    .strip_prefix(SUMO_ID_PREFIX)
                    .ok_or_else(|| invalid(&owner, "junction identity has no source namespace"))?;
                let junction = self
                    .network
                    .junction(source_id)
                    .ok_or_else(|| invalid(&owner, "missing source junction"))?;
                let mut input = JunctionInput::from_source(
                    self.network,
                    self.topology,
                    self.requests,
                    junction,
                )?
                .ok_or_else(|| invalid(&owner, "missing source road contour"))?;
                let paths = &scope.owners[&owner].path_ids;
                if input.maneuvers.len() != paths.len()
                    || input.maneuvers.iter().any(|maneuver| {
                        !paths.contains(&maneuver.path.id)
                            || maneuver.movement.junction_id != owner
                            || maneuver
                                .request
                                .is_none_or(|request| request.junction_id != owner)
                    })
                {
                    return Err(invalid(
                        &owner,
                        "incomplete maneuver and source request coverage",
                    ));
                }
                for stop in scope
                    .stop_lines
                    .values()
                    .filter(|stop| stop.owner_id == owner)
                {
                    input.keep_source_departure(&stop.lane_id);
                }
                let paths: Vec<_> = paths.iter().map(String::as_str).collect();
                let speed = input.source_speed_limit()?;
                replacements.extend(
                    input
                        .plan_with_arrival_sites(
                            self.network,
                            direction,
                            &profiles,
                            &paths,
                            speed,
                            &sites,
                        )
                        .map_err(|error| invalid(&owner, &error.to_string()))?,
                );
            }
        }

        Ok(FullJunctionRegeneration {
            replacements,
            gate_points: BTreeMap::new(),
            yield_policy: None,
        })
    }

    fn departure_arrival_sites(
        &self,
        scope: &RegenerationScope,
    ) -> Result<BTreeMap<String, BTreeSet<u32>>> {
        // 规划时保留有资格从该车道结束的绝对站位。最终路线是否可达、
        // 切分量化和 50 mm 读回仍由整个 LFCA 校验。
        let mut sites = BTreeMap::new();
        for lane in self
            .network
            .lanes
            .iter()
            .filter(|lane| !lane.function_internal && lane.passenger.allowed)
        {
            let Some(road) = scope.roads.get(&lane.edge_id) else {
                continue;
            };
            if road.arrival_stations_mm.is_empty() {
                continue;
            }
            let length_m = lane.length.to_f64()?;
            if !length_m.is_finite() || length_m <= 0.0 {
                return Err(invalid(&lane.id, "invalid arrival lane length"));
            }
            let within: BTreeSet<_> = road
                .arrival_stations_mm
                .iter()
                .copied()
                .filter(|&station| 0 < station && f64::from(station) / 1_000.0 < length_m)
                .collect();
            if !within.is_empty() {
                sites.insert(lane.id.clone(), within);
            }
        }
        Ok(sites)
    }
}

fn invalid(owner: &str, reason: &str) -> Error {
    Error::SumoModel(format!("whole-network regeneration {owner:?}: {reason}"))
}
