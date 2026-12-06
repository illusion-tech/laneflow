//! 全网重生成的来源资格、完整使用方和接点规划。

use std::collections::{BTreeMap, BTreeSet};

use laneflow_compiler::GeometryDirectionProfile;

use crate::{
    Error, Result,
    output::{
        emit::junction_regeneration::{
            FixedExternalContact, FullJunctionRegeneration, JunctionReplacement,
            JunctionTrialSource, SourceWindowBaseline, qualify_full_network_source,
        },
        model::{Signals, SpatialPackage, TrafficPackage, VehicleProfile},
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
    pub source: JunctionTrialSource<'a>,
}

impl NetworkRegenerationSource<'_> {
    pub(crate) fn plan<'a>(
        &self,
        direction: GeometryDirectionProfile,
        original: (&'a TrafficPackage, &SpatialPackage),
    ) -> Result<(FullJunctionRegeneration<'static>, SourceWindowBaseline<'a>)> {
        let scope = self.scope()?;
        let obligations = qualify_full_network_source(
            &self.topology.maneuver_paths,
            &self.topology.movements,
            self.signals,
            self.source.phase_authority,
            self.requests,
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

        let baseline = SourceWindowBaseline::collect(original, self.source, direction)?;
        let extents = baseline.required_extents();
        let profiles: Vec<_> = original.0.vehicle_profiles.iter().collect();
        let sites = self.departure_arrival_sites(&scope)?;
        let mut replacements = Vec::with_capacity(self.topology.maneuver_paths.len());
        for component in scope.components(&BTreeSet::new())?.into_values() {
            for owner in component.owner_ids {
                let mut input = self.owner_input(&scope, &owner)?;
                input.keep_source_windows(&extents);
                let paths: Vec<_> = scope.owners[&owner]
                    .path_ids
                    .iter()
                    .map(String::as_str)
                    .collect();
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

        Ok((
            FullJunctionRegeneration {
                replacements,
                gate_points: BTreeMap::new(),
                yield_policy: None,
            },
            baseline,
        ))
    }

    /// 在同一来源资格下改选独立机动的接点。最终资格仍由完整制品读回核对。
    pub(crate) fn retry_fixed_external(
        &self,
        witness: &FixedExternalContact,
        direction: GeometryDirectionProfile,
        profiles: &[VehicleProfile],
    ) -> Result<Option<JunctionReplacement>> {
        let scope = self.scope()?;
        if !scope
            .owners
            .get(&witness.owner_id)
            .is_some_and(|owner| owner.path_ids.contains(&witness.path_id))
        {
            return Ok(None);
        }
        let input = self.owner_input(&scope, &witness.owner_id)?;
        let Some(path) = input
            .maneuvers
            .iter()
            .find(|maneuver| maneuver.path.id == witness.path_id)
            .map(|maneuver| maneuver.path)
        else {
            return Ok(None);
        };
        if witness.peer_id == path.entry_edge_id || witness.peer_id == path.exit_edge_id {
            return Ok(None);
        }
        let entry = &scope.lanes[&path.entry_edge_id];
        let exit = &scope.lanes[&path.exit_edge_id];
        // 多车道路段的裁切会改变换道窗口，需与兄弟车道联合资格。
        if [entry, exit]
            .into_iter()
            .any(|lane| scope.roads[&lane.road_id].lane_ids.len() != 1)
        {
            return Ok(None);
        }
        let departure = entry.departures.as_ref();
        let arrival = exit.arrivals.as_ref();
        if [departure, arrival].into_iter().any(|attachment| {
            !attachment.is_some_and(|end| {
                end.owner_id == witness.owner_id
                    && end.path_ids.len() == 1
                    && end.path_ids.contains(&path.id)
            })
        }) {
            return Ok(None);
        }
        let profiles: Vec<_> = profiles.iter().collect();
        let sites = self.departure_arrival_sites(&scope)?;
        input.plan_fixed_external(
            self.network,
            direction,
            &profiles,
            input.source_speed_limit()?,
            &sites,
            witness,
        )
    }

    fn scope(&self) -> Result<RegenerationScope> {
        RegenerationScope::from_normalized(
            self.network,
            self.topology,
            self.signals,
            self.source.arrivals,
        )
    }

    fn owner_input(&self, scope: &RegenerationScope, owner: &str) -> Result<JunctionInput<'_>> {
        let source_id = owner
            .strip_prefix(SUMO_ID_PREFIX)
            .ok_or_else(|| invalid(owner, "junction identity has no source namespace"))?;
        let junction = self
            .network
            .junction(source_id)
            .ok_or_else(|| invalid(owner, "missing source junction"))?;
        let mut input =
            JunctionInput::from_source(self.network, self.topology, self.requests, junction)?
                .ok_or_else(|| invalid(owner, "missing source road contour"))?;
        let paths = &scope.owners[owner].path_ids;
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
                owner,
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
        Ok(input)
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
