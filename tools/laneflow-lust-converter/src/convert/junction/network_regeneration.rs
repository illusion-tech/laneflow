//! 全网重生成的来源资格、完整使用方和接点规划。

pub(crate) mod maneuver_survey;

use std::collections::{BTreeMap, BTreeSet};

use laneflow_compiler::GeometryDirectionProfile;
use laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS;

use crate::{
    Error, ModelFault, Result,
    output::{
        emit::junction_regeneration::{
            FixedExternalContact, FullJunctionRegeneration, JunctionReplacement,
            JunctionTrialSource, SourceWindowBaseline, overlapping_attachments,
            qualify_full_network_source,
        },
        model::{Signals, SpatialPackage, TrafficPackage},
    },
    sumo::{SUMO_ID_PREFIX, SumoNetwork},
};

use super::{
    NormalizedTopology, RequestBindings,
    regeneration::{JunctionInput, RegenerationBudgets, SearchConstraints},
    regeneration_scope::{AttachmentScope, PendingDependency, RegenerationScope},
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
            self.source.source_controls,
        )
        .map_err(|error| {
            error.in_model_context(|inner| format!(
            "whole-network regeneration source coverage: {} maneuvers across {} junctions; {inner}",
            self.topology.maneuver_paths.len(), scope.owners.len(),
        ))
        })?;
        if !obligations.is_empty() {
            return Err(ModelFault::YieldObligationsWithoutPlan.because(format!(
                "whole-network regeneration has {} source yield obligations without a qualified network gate and gap plan; first: {:?}",
                obligations.len(),
                obligations[0],
            ))
            .rejected(
                crate::RejectionCode::SourceYieldWithoutPlan,
                [obligations[0].0.as_str()],
            ));
        }

        let baseline = SourceWindowBaseline::collect(original, self.source, direction)?;
        let mut extents = baseline.required_extents();
        let sites = self.departure_arrival_sites(&scope)?;
        let mut budgets = RegenerationBudgets::default();
        let mut plan_owner = |owner: &str, windows: &BTreeMap<&str, [f64; 2]>| {
            let mut input = self.owner_input(&scope, owner)?;
            input.keep_source_windows(windows);
            let paths: Vec<_> = scope.owners[owner]
                .path_ids
                .iter()
                .map(String::as_str)
                .collect();
            input
                .plan_with_arrival_sites(
                    self.network,
                    direction,
                    &paths,
                    SearchConstraints::new(&sites, &mut budgets),
                )
                .map_err(|error| {
                    error.in_model_context(|inner| {
                        format!("whole-network regeneration {owner:?}: {inner}")
                    })
                })
        };
        let owners: Vec<_> = scope
            .components(&BTreeSet::new())?
            .into_values()
            .flat_map(|component| component.owner_ids)
            .collect();
        let mut plans = owners
            .iter()
            .map(|owner| plan_owner(owner, &extents))
            .collect::<Result<Vec<_>>>()?;
        let affected =
            keep_clear_of_overlapping_attachments(&scope, original, &plans, &mut extents)?;
        // 一次收齐两端的窗口约束再重选，保留未受影响路口的首轮方案。
        for (owner, plan) in owners.iter().zip(&mut plans) {
            if affected.contains(owner.as_str()) {
                *plan = plan_owner(owner, &extents)?;
            }
        }

        Ok((
            FullJunctionRegeneration {
                replacements: plans.into_iter().flatten().collect(),
                remaining_sweep_work: budgets.into_remaining_sweep_work(),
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
        let sites = self.departure_arrival_sites(&scope)?;
        input.plan_fixed_external(self.network, direction, &sites, witness)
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
        let source_id = owner.strip_prefix(SUMO_ID_PREFIX).ok_or_else(|| {
            invalid(
                ModelFault::JunctionNamespaceMissing,
                owner,
                "junction identity has no source namespace",
            )
        })?;
        let junction = self.network.junction(source_id).ok_or_else(|| {
            invalid(
                ModelFault::SourceJunctionMissing,
                owner,
                "missing source junction",
            )
        })?;
        let mut input =
            JunctionInput::from_source(self.network, self.topology, self.requests, junction)?
                .ok_or_else(|| {
                    invalid(
                        ModelFault::SourceContourMissing,
                        owner,
                        "missing source road contour",
                    )
                })?;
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
                ModelFault::RegenerationCoverageIncomplete,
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
                return Err(invalid(
                    ModelFault::ArrivalLaneLengthInvalid,
                    &lane.id,
                    "invalid arrival lane length",
                ));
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

fn keep_clear_of_overlapping_attachments<'a>(
    scope: &'a RegenerationScope,
    original: (&TrafficPackage, &SpatialPackage),
    plans: &[Vec<JunctionReplacement>],
    windows: &mut BTreeMap<&'a str, [f64; 2]>,
) -> Result<BTreeSet<&'a str>> {
    let lengths: BTreeMap<_, _> = original
        .0
        .lane_graph
        .edges
        .iter()
        .map(|edge| (edge.id.as_str(), edge.length))
        .collect();
    let geometry: BTreeMap<_, _> = original
        .1
        .edges
        .iter()
        .map(|edge| (edge.traffic_edge_id.as_str(), &edge.centerline.points))
        .collect();
    let by_path: BTreeMap<_, _> = plans
        .iter()
        .flatten()
        .map(|plan| (plan.path_id.as_str(), plan))
        .collect();
    let mut affected = BTreeSet::new();
    for (dependency, owners) in &scope.pending {
        let PendingDependency::OppositeLaneEnds(lane) = dependency else {
            continue;
        };
        let lane = lane.as_str();
        let ends = &scope.lanes[lane];
        let plan_for = |end: Option<&AttachmentScope>| {
            // 一端的全部机动共享接点，从任一使用方读出该接点。
            end.and_then(|end| end.path_ids.first())
                .and_then(|path| by_path.get(path.as_str()))
                .copied()
                .ok_or_else(|| {
                    invalid(
                        ModelFault::EndpointPlanMissing,
                        lane,
                        "missing endpoint maneuver plan",
                    )
                })
        };
        let arriving = plan_for(ends.arrivals.as_ref())?;
        let departing = plan_for(ends.departures.as_ref())?;
        let points = geometry.get(lane).ok_or_else(|| {
            invalid(
                ModelFault::SharedLaneGeometryMissing,
                lane,
                "missing shared lane geometry",
            )
        })?;
        let Some(([before, after], physical_length)) =
            overlapping_attachments(points, arriving.exit, departing.entry, lane)?
        else {
            continue;
        };
        let minimum = f64::from(SPATIAL_MIN_SEGMENT_LENGTH_METERS);
        if physical_length <= minimum {
            continue;
        }
        let length = lengths.get(lane).ok_or_else(|| {
            invalid(
                ModelFault::SharedLaneLengthMissing,
                lane,
                "missing shared lane length",
            )
        })?;
        // 在见证重叠的中点两侧预留一条弦的空间。量化与全部使用方仍由终验核对。
        let half = 0.5 * (minimum + 0.002).min(physical_length);
        let midpoint = before.midpoint(after).clamp(half, physical_length - half);
        let scale = length / physical_length;
        let candidate = [(midpoint - half) * scale, (midpoint + half) * scale];
        let [first, last] = windows.entry(lane).or_insert(candidate);
        *first = first.min(candidate[0]);
        *last = last.max(candidate[1]);
        affected.extend(owners.iter().map(String::as_str));
    }
    Ok(affected)
}

fn invalid(fault: ModelFault, owner: &str, reason: &str) -> Error {
    fault.at(
        [owner],
        format!("whole-network regeneration {owner:?}: {reason}"),
    )
}
