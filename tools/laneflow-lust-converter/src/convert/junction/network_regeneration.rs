//! 全网重生成的来源资格、完整使用方和接点规划。

pub(crate) mod maneuver_survey;
#[cfg(test)]
mod source_yield_tests;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use laneflow_compiler::GeometryDirectionProfile;
use laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS;

use crate::{
    Error, ModelFault, Result,
    output::{
        emit::junction_regeneration::{
            FullJunctionRegeneration, GapParameters, JunctionReplacement, JunctionTrialSource,
            ReadbackFindings, SourceWindowBaseline, overlapping_attachments,
            qualify_full_network_source,
        },
        model::{ManeuverPath, Signals, SpatialPackage, TrafficPackage},
    },
    sumo::{SUMO_ID_PREFIX, SumoNetwork},
};

use super::{
    NormalizedTopology, RequestBindings,
    regeneration::{JunctionInput, PlanningSource, SurveyedPlan},
    regeneration_scope::{AttachmentScope, PendingDependency, RegenerationScope},
};

/// 整网核查留下的各路口规划结果，按路口标识。
pub(crate) type SurveyedPlans = BTreeMap<String, SurveyedPlan>;

pub(crate) struct NetworkRegenerationSource<'a> {
    pub network: &'a SumoNetwork,
    pub topology: &'a NormalizedTopology,
    pub requests: &'a RequestBindings,
    pub signals: &'a Signals,
    pub source: JunctionTrialSource<'a>,
    /// 来源让行采用的间隙接受参数。没有选定时，含让行义务的网络不能转换。
    pub gap: Option<GapParameters<'static>>,
    /// 规划时可以取用的整网核查结果。
    pub surveyed: Option<&'a SurveyedPlans>,
}

/// `subjects` 指出的路口。一条车道涉及它两端的路口。
fn named_junctions<'a>(
    paths: impl Iterator<Item = (&'a ManeuverPath, &'a str)>,
    subjects: &HashSet<String>,
) -> BTreeSet<&'a str> {
    paths
        .filter(|(path, junction)| {
            [*junction, &path.id, &path.entry_edge_id, &path.exit_edge_id]
                .into_iter()
                .any(|id| subjects.contains(id))
        })
        .map(|(_, junction)| junction)
        .collect()
}

/// `settled` 加上可能造成拒绝的路口。先加 `subjects` 指出的路口。车道不够用时，占用它的可能是另一端
/// 的路口，报错却不指出，所以指出的路口都已在 `settled` 里时，改加与它们共用车道的路口；仍没有新增时
/// 加上它们所在来源组 `groups` 的全部路口。其他来源组与这次拒绝无关，不改。没有指出路口时加上全部
/// 路口。没有可加的路口时返回 `None`。
fn more_turn_targets<'a>(
    paths: impl Iterator<Item = (&'a ManeuverPath, &'a str)>,
    groups: &[BTreeSet<String>],
    settled: &BTreeSet<String>,
    subjects: &HashSet<String>,
) -> Option<BTreeSet<String>> {
    let paths: Vec<_> = paths.collect();
    let lanes = |path: &'a ManeuverPath| [&path.entry_edge_id, &path.exit_edge_id];
    let named = named_junctions(paths.iter().copied(), subjects);
    let shared: HashSet<_> = (paths.iter())
        .filter(|(_, junction)| named.contains(junction))
        .flat_map(|&(path, _)| lanes(path))
        .collect();
    let beside = (paths.iter())
        .filter(|(path, _)| lanes(path).iter().any(|lane| shared.contains(lane)))
        .map(|&(_, junction)| junction)
        .collect();
    let grouped = (groups.iter())
        .filter(|group| named.is_empty() || named.iter().any(|&id| group.contains(id)))
        .flatten()
        .map(String::as_str)
        .collect();
    [named, beside, grouped].into_iter().find_map(|junctions| {
        let mut more = settled.clone();
        more.extend(junctions.into_iter().map(str::to_owned));
        (more.len() > settled.len()).then_some(more)
    })
}

impl NetworkRegenerationSource<'_> {
    pub(crate) fn plan<'a>(
        &self,
        direction: GeometryDirectionProfile,
        original: (&'a TrafficPackage, &SpatialPackage),
        readback: &ReadbackFindings,
    ) -> Result<(FullJunctionRegeneration, SourceWindowBaseline<'a>)> {
        let scope = self.scope()?;
        let obligations = qualify_full_network_source(
            &self.topology.maneuver_paths,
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
        if !obligations.is_empty() && self.gap.is_none() {
            return Err(ModelFault::YieldObligationsWithoutPlan.because(format!(
                "whole-network regeneration has {} source yield obligations and no selected gap acceptance parameters; first: {:?}",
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
        let source = PlanningSource::new(self.network, direction, &sites)?.with_readback(readback);
        let plan_owner = |owner: &str, windows: &BTreeMap<&str, [f64; 2]>| {
            let mut input = self.owner_input(&scope, owner)?;
            input.keep_source_windows(windows);
            input.set_back_stop_lines(readback);
            if readback.turn_target_junctions().contains(owner) {
                input.use_turn_targets();
            }
            let paths: Vec<_> = scope.owners[owner]
                .path_ids
                .iter()
                .map(String::as_str)
                .collect();
            let surveyed = self.surveyed.and_then(|plans| plans.get(owner));
            input.plan(&source, &paths, surveyed).map_err(|error| {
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
                gap: self.gap,
            },
            baseline,
        ))
    }

    /// 转换因 `error` 失败后，改为按转弯的目标半径规划的路口，从头再选一次连接。先改 `error` 指出的
    /// 路口，再依次扩大到与它们共用车道的路口和同一来源组的路口。没有可改的路口时返回 `None`。
    pub(crate) fn with_turn_targets(
        &self,
        readback: &ReadbackFindings,
        error: &crate::Error,
    ) -> Option<ReadbackFindings> {
        let components = self.scope().ok()?.components(&BTreeSet::new()).ok()?;
        let groups: Vec<_> = (components.into_values())
            .map(|component| component.owner_ids)
            .collect();
        more_turn_targets(
            self.paths_and_junctions(),
            &groups,
            readback.turn_target_junctions(),
            &error.all_subjects().into_iter().collect(),
        )
        .map(ReadbackFindings::with_turn_targets)
    }

    /// 两次拒绝是否指出了同一路口。
    pub(crate) fn share_a_junction(&self, first: &crate::Error, second: &crate::Error) -> bool {
        let named = |error: &crate::Error| {
            let subjects = error.all_subjects().into_iter().collect();
            named_junctions(self.paths_and_junctions(), &subjects)
        };
        !named(first).is_disjoint(&named(second))
    }

    /// 全部机动和它们所属的路口。
    pub(crate) fn paths_and_junctions(&self) -> impl Iterator<Item = (&ManeuverPath, &str)> {
        let junctions: HashMap<_, _> = (self.topology.movements.iter())
            .map(|movement| (movement.id.as_str(), movement.junction_id.as_str()))
            .collect();
        (self.topology.maneuver_paths.iter())
            .map(move |path| (path, junctions[path.movement_id.as_str()]))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_changes_the_targets_of_the_junctions_it_names() {
        // 路口 A 经车道 `ab` 通到路口 B，再经 `bd` 通到 D。C 与 E 没有相连的路口。
        let path = |id: &str, entry: &str, exit: &str| ManeuverPath {
            id: id.to_owned(),
            movement_id: String::new(),
            entry_edge_id: entry.to_owned(),
            internal_edge_ids: Vec::new(),
            exit_edge_id: exit.to_owned(),
        };
        let paths = [
            (path("a", "in", "ab"), "A"),
            (path("b", "ab", "bd"), "B"),
            (path("d", "bd", "out"), "D"),
            (path("c", "c-in", "c-out"), "C"),
            (path("e", "e-in", "e-out"), "E"),
        ];
        let set = |ids: &[&str]| ids.iter().map(|&id| id.to_owned()).collect::<BTreeSet<_>>();
        // A 与 E 在同一来源组，其余路口各成一组。
        let groups = [set(&["A", "E"]), set(&["B"]), set(&["C"]), set(&["D"])];
        let more = |settled: &[&str], subjects: &[&str]| {
            more_turn_targets(
                paths.iter().map(|(path, junction)| (path, *junction)),
                &groups,
                &set(settled),
                &subjects.iter().map(|&id| id.to_owned()).collect(),
            )
        };
        assert_eq!(more(&[], &["a"]), Some(set(&["A"])));
        assert_eq!(more(&[], &["ab"]), Some(set(&["A", "B"])));
        assert_eq!(more(&["C"], &["B"]), Some(set(&["B", "C"])));
        // 指出的路口已经改过时，改与它共用车道的路口，再改同一来源组的路口。其他来源组不改。
        assert_eq!(more(&["A"], &["a"]), Some(set(&["A", "B"])));
        assert_eq!(more(&["B"], &["b"]), Some(set(&["A", "B", "D"])));
        assert_eq!(more(&["A", "B"], &["a"]), Some(set(&["A", "B", "E"])));
        assert_eq!(more(&["A", "B", "E"], &["a"]), None);
        assert_eq!(more(&["C"], &["c"]), None);
        // 没有指出路口时改全部路口。
        let all = set(&["A", "B", "C", "D", "E"]);
        assert_eq!(more(&["A"], &["elsewhere"]), Some(all));
        assert_eq!(more(&["A", "B", "C", "D", "E"], &["elsewhere"]), None);
    }
}
