//! 独立参考线的到达切点恢复。正常编译出现切片诊断后，用固定全网边界验证全部使用方。

use super::*;
use crate::convert::routes::compiled::{checked_revision, edge_ordinal, profile_class};
use crate::output::geom::recovery::arrival::{ArrivalProgram, refit};
use crate::output::{
    model::RouteWindow,
    report::{RecoveredEdge, RecoveryMeasurement},
};
use laneflow_compiler::{
    DiagnosticBundle, DiagnosticPayload, RoadEditingNumericViolation, RoadEditingSourceViolation,
    SpatialGeometryViolation,
};
use laneflow_static_network::vehicle::HandoffTargetsError;
use std::{cell::RefCell, collections::BTreeSet};

#[cfg(test)]
mod tests;

type Programs = BTreeMap<String, ArrivalProgram>;
pub(super) type Windows = BTreeSet<(
    String,
    laneflow_static_contract::LaneEdgeId,
    String,
    RouteWindow,
)>;

pub(super) struct Plan<'a> {
    pub(super) selected: &'a Programs,
    /// 仅对照编译可略过一条独立车道的切点。同路其他车道继续使用原请求。
    pub(super) uncut: Option<&'a str>,
    rejected: RefCell<BTreeSet<String>>,
}

fn invalid(reason: &str) -> Error {
    Error::Validation {
        stage: "arrival recovery",
        message: reason.to_owned(),
    }
}

impl<'a> Plan<'a> {
    fn new(selected: &'a Programs) -> Self {
        Self {
            selected,
            uncut: None,
            rejected: RefCell::default(),
        }
    }

    pub(super) fn record(&self, cuts: &LaneCuts, bundle: &DiagnosticBundle) {
        let mut rejected = self.rejected.borrow_mut();
        for diagnostic in bundle.diagnostics() {
            match diagnostic.payload() {
                DiagnosticPayload::InvalidSpatialGeometry {
                    lane_edge_key,
                    violation: SpatialGeometryViolation::DegenerateSegment { .. },
                    ..
                } => {
                    for (id, rows) in cuts.mapped_arrivals() {
                        if edge_key(id) == lane_edge_key.as_ref()
                            || rows.iter().any(|r| r.key == lane_edge_key.as_ref())
                        {
                            rejected.insert(id.to_owned());
                        }
                    }
                }
                // Numeric freeze 可只指向模块；后续须复现该车道有/无真实切点的差异。
                DiagnosticPayload::InvalidRoadEditingSource {
                    violation:
                        RoadEditingSourceViolation::NumericFreeze(
                            RoadEditingNumericViolation::ApproximationNotConverged,
                        ),
                    ..
                } => rejected.extend(cuts.mapped_arrivals().map(|(id, _)| id.to_owned())),
                _ => {}
            }
        }
    }

    pub(super) fn verify(
        &self,
        traffic: &TrafficPackage,
        cuts: &LaneCuts,
        output: &CompilationOutput,
        programs: &mut recovery::SourcePrograms<'_>,
        arrivals: &Arrivals,
        geometry: EdgeGeometry<'_>,
    ) -> Result<BTreeMap<String, RecoveredEdge>> {
        let mut report = BTreeMap::new();
        if self.selected.is_empty() {
            return Ok(report);
        }
        for edge in &traffic.lane_graph.edges {
            let Some(program) = self.selected.get(&edge.id) else {
                continue;
            };
            let key = edge_key(&edge.id);
            programs.check(
                &edge.id,
                re::RoadEditingCurveOwner::Alignment(&key),
                &program.repaired.program,
            )?;
            recovery::check_fixed(output, &edge.id, &program.repaired.program, cuts)?;
            let requests = edge
                .road
                .as_ref()
                .and_then(|r| arrivals.roads.get(r))
                .ok_or_else(|| invalid("recovered lane has no source requests"))?;
            let rows = cuts.lane(&edge.id);
            let expected = requests
                .vehicles_at
                .keys()
                .copied()
                .filter(|p| f64::from(*p) / 1000. < edge.length);
            if rows.is_empty()
                || !rows
                    .iter()
                    .filter(|r| r.is_arrival)
                    .map(|r| r.position_mm)
                    .eq(expected)
            {
                return Err(invalid(
                    "compiled arrival positions differ from the source requests",
                ));
            }
            let mut total = recovery::lane(output, &key)?.length_mm();
            for cut in rows {
                let compiled = recovery::lane(output, &cut.key)?;
                total = total
                    .checked_add(compiled.length_mm())
                    .ok_or_else(|| invalid("arrival lane length overflow"))?;
                let actual = compiled
                    .spatial_geometry()
                    .and_then(|g| g.points().last())
                    .ok_or_else(|| invalid("compiled cut has no spatial endpoint"))?;
                let [x, y, z] = arrival::StationMap::source_at(
                    geometry.curves[edge.id.as_str()],
                    f64::from(cut.position_mm) / 1_000. / edge.length,
                )
                .ok_or_else(|| invalid("missing source position for published cut"))?;
                if (x - f64::from(actual.x))
                    .hypot(y - f64::from(actual.y))
                    .hypot(z - f64::from(actual.z))
                    > GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters()
                {
                    return Err(invalid("published cut is outside source position accuracy"));
                }
            }
            report.insert(
                edge.id.clone(),
                RecoveredEdge {
                    shape_readback: None,
                    measurement: RecoveryMeasurement::Arrival {
                        arrival_knot: program.evidence.clone(),
                    },
                    source_length_m: edge.length,
                    compiled_length_mm: total,
                    source_length_delta_m: f64::from(total) / 1000. - edge.length,
                },
            );
        }
        Ok(report)
    }
}

pub(super) fn check_revision(
    traffic: &TrafficPackage,
    cuts: &LaneCuts,
    lfca: &[u8],
    changed: &BTreeMap<String, RecoveredEdge>,
) -> Result<Windows> {
    let revision = checked_revision(lfca)?;
    revision_windows(traffic, cuts, &revision, changed)
}

pub(super) fn revision_windows(
    traffic: &TrafficPackage,
    cuts: &LaneCuts,
    revision: &laneflow_static_network::SharedNetworkRevision,
    changed: &BTreeMap<String, RecoveredEdge>,
) -> Result<Windows> {
    let profiles = traffic
        .vehicle_profiles
        .iter()
        .map(|p| {
            profile_class(revision, &p.id)
                .map(|c| (p.id.as_str(), c))
                .ok_or_else(|| invalid("missing vehicle profile in checked revision"))
        })
        .collect::<Result<Vec<_>>>()?;
    let stop_edges = traffic
        .signals
        .stop_lines
        .iter()
        .map(|s| s.edge_id.as_str())
        .collect::<HashSet<_>>();
    let mut windows = Windows::new();
    for lane in &traffic.lane_graph.edges {
        if lane.road.is_none() {
            continue;
        }
        let stops = stop_edges.contains(lane.id.as_str());
        let tail = edge_key(&lane.id);
        let mut previous = None;
        for key in cuts
            .lane(&lane.id)
            .iter()
            .map(|c| c.key.as_str())
            .chain(std::iter::once(tail.as_str()))
        {
            let edge = edge_ordinal(revision, key)
                .ok_or_else(|| invalid("missing published lane fragment"))?;
            if let Some(prev) = previous
                && revision.traffic().successors(prev) != Some(&[edge])
            {
                return Err(invalid(
                    "arrival fragments have a different published order",
                ));
            }
            previous = Some(edge);
            if revision
                .traffic()
                .relations()
                .stop_line_for_edge(edge)
                .is_some()
                != (key == tail && stops)
            {
                return Err(invalid("stop line moved between published fragments"));
            }
            for &(profile, class) in &profiles {
                match revision.handoff_targets(edge, Some(class)) {
                    Ok(targets) if lane.passenger.allowed => {
                        for target in targets {
                            for stations in target.allowed_stations_mm() {
                                let binding = revision
                                    .bind_handoff_window(
                                        revision.network_revision(),
                                        target.window(stations),
                                    )
                                    .map_err(|_| {
                                        invalid(
                                            "published handoff window failed same-revision binding",
                                        )
                                    })?;
                                if changed.contains_key(&lane.id) {
                                    return Err(invalid(
                                        "recovered independent lane acquired a handoff window",
                                    ));
                                }
                                let stable =
                                    laneflow_runtime::StableRouteHandoffWindow::from_binding(
                                        revision, 0, binding,
                                    )
                                    .ok_or_else(|| {
                                        invalid("handoff window lacks stable owner or members")
                                    })?;
                                let destination = revision
                                    .identity()
                                    .stable_id(target.edges()[1])
                                    .ok_or_else(|| {
                                        invalid("missing destination fragment identity")
                                    })?;
                                windows.insert((
                                    key.to_owned(),
                                    destination,
                                    profile.to_owned(),
                                    stable.into(),
                                ));
                            }
                        }
                    }
                    Err(HandoffTargetsError::Unavailable) if lane.passenger.allowed => {}
                    Err(HandoffTargetsError::SourceDenied) if !lane.passenger.allowed => {}
                    _ => {
                        return Err(invalid(
                            "handoff query differs from source access on published fragment",
                        ));
                    }
                }
            }
        }
    }
    Ok(windows)
}

pub(super) fn compile(
    traffic: &TrafficPackage,
    full_traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    weld_records: &[crate::convert::junction::StubWeldRecord],
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) -> Result<(TopologyArtifacts, LaneCuts)> {
    let mut selected = Programs::new();
    loop {
        let plan = Plan::new(&selected);
        let result = compile_graph(
            traffic,
            EdgeGeometry {
                arrival_programs: Some(&plan),
                ..geometry
            },
            None,
            weld_records,
            &RecoveryMode::Network,
            internal,
            arrivals,
        );
        let error = match result {
            Ok(ok) => return Ok(ok),
            Err(e) => e,
        };
        let rejected = plan.rejected.into_inner();
        let mut advanced = false;
        for id in rejected {
            if selected.contains_key(&id) {
                continue;
            }
            if let Some(program) =
                qualify(full_traffic, geometry, &id, &selected, internal, arrivals)?
            {
                selected.insert(id, program);
                advanced = true;
            }
        }
        if !advanced {
            return Err(error);
        }
    }
}

fn qualify(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    id: &str,
    selected: &Programs,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) -> Result<Option<ArrivalProgram>> {
    let Some(edge) = traffic.lane_graph.edges.iter().find(|e| e.id == id) else {
        return Ok(None);
    };
    if edge.road.is_none() || !edge.passenger.allowed || internal.contains(id) {
        return Ok(None);
    }
    // 按完整来源分组。即使目标自己独立，只要同路其他成员共用走廊也排除整路。
    let road = traffic
        .lane_graph
        .edges
        .iter()
        .filter(|e| e.road == edge.road);
    let siblings = road
        .clone()
        .map(|e| e.id.as_str())
        .filter(|&e| e != id)
        .collect::<BTreeSet<_>>();
    if !siblings.is_empty()
        && (geometry.direction != GeometryDirectionProfile::Compact5Deg
            || !corridors::parallel_groups(
                road,
                geometry.curves,
                geometry.clamps,
                geometry.pinned_layout,
                arrivals,
            )?
            .is_empty())
    {
        return Ok(None);
    }
    let Ok(original) = geometry.repair(id) else {
        return Ok(None);
    };
    let spatial = geometry.curves[id];
    let mut original_cuts = LaneCuts::default();
    original_cuts.map_lane(
        arrivals,
        edge,
        spatial,
        &original.program,
        &edge_key(id),
        0.,
    )?;
    let stations = original_cuts
        .lane(id)
        .iter()
        .map(|c| c.station_m)
        .collect::<Vec<_>>();
    if stations.is_empty() {
        return Ok(None);
    }
    let source = &spatial.centerline.points;
    let clamps = [geometry.clamps.at_start(id), geometry.clamps.at_finish(id)];
    let mut proposal = refit(source, clamps, &original.program, &stations)?;
    if proposal.is_none() && geometry.direction == GeometryDirectionProfile::Compact5Deg {
        let fractions = original_cuts
            .lane(id)
            .iter()
            .map(|c| f64::from(c.position_mm) / 1_000. / edge.length)
            .collect::<Vec<_>>();
        proposal = geom::recovery::arrival::align(source, clamps, &original.program, &fractions)?;
    }
    let Some(proposal) = proposal else {
        return Ok(None);
    };
    if arrival::StationMap::measure(spatial, &proposal.repaired.program, 0.).is_none() {
        return Ok(None);
    }
    let alone = recovery::arrival_lane(traffic, id);
    let network = RecoveryMode::Network;
    let run = |part: &TrafficPackage, plan: &Plan<'_>, requests: &Arrivals| {
        compile_graph(
            part,
            EdgeGeometry {
                arrival_programs: Some(plan),
                ..geometry
            },
            None,
            &[],
            &network,
            internal,
            requests,
        )
    };
    let base = Plan::new(selected);
    if run(&alone, &base, arrivals).is_ok()
        || !base.rejected.borrow().contains(id)
        || run(&alone, &base, &Arrivals::default()).is_err()
    {
        return Ok(None);
    }
    let users = recovery::arrival_users(traffic, id, geometry, |e| {
        siblings.contains(e) || selected.contains_key(e)
    })?;
    let mut candidate = selected.clone();
    candidate.insert(id.to_owned(), proposal.clone());
    let trial = Plan::new(&candidate);
    if run(&alone, &trial, arrivals).is_err() {
        return Ok(None);
    }
    let Ok((qualified, cuts)) = run(&users, &trial, arrivals) else {
        return Ok(None);
    };
    // 使用方含多车道路段时，保留原程序，仅略去目标车道切点供对照编译。
    let mut roads = HashSet::new();
    let shared = users
        .lane_graph
        .edges
        .iter()
        .filter_map(|e| e.road.as_deref())
        .any(|road| !roads.insert(road));
    if shared || !siblings.is_empty() {
        let control_plan = Plan {
            uncut: Some(id),
            ..base
        };
        let Ok((control, control_cuts)) = run(&users, &control_plan, arrivals) else {
            return Ok(None);
        };
        if !control_cuts.lane(id).is_empty() {
            return Ok(None);
        }
        if siblings.is_empty() {
            let windows = |artifact: &TopologyArtifacts, cuts: &LaneCuts| {
                check_revision(
                    &users,
                    cuts,
                    &artifact.network_lfca,
                    &artifact.geometry_recovery,
                )
            };
            if windows(&control, &control_cuts)? != windows(&qualified, &cuts)? {
                return Ok(None);
            }
        } else {
            let fixed = users
                .lane_graph
                .edges
                .iter()
                .map(|e| e.id.as_str())
                .filter(|&e| e != id)
                .collect::<BTreeSet<_>>();
            if !siblings.is_subset(&fixed)
                || fixed.iter().any(|s| control_cuts.lane(s) != cuts.lane(s))
                || recovery::FixedGeometry::read(&users, &fixed, &control, &control_cuts)?
                    != recovery::FixedGeometry::read(&users, &fixed, &qualified, &cuts)?
            {
                return Ok(None);
            }
        }
    }
    let (confirmed, _) = run(&users, &trial, arrivals)?;
    if confirmed.network_lfca != qualified.network_lfca {
        return Err(invalid("all-user LFCA changed during qualification"));
    }
    Ok(Some(proposal))
}
