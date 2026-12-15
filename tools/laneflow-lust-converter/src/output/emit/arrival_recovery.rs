//! 带到达切点的编译，以及建立不了到达站位对应的独立外部车道的恢复程序和验证。

use super::*;
use crate::convert::routes::compiled::{edge_ordinal, profile_class};
use crate::output::{model::RouteWindow, report::RecoveredEdge};
use laneflow_static_network::vehicle::HandoffTargetsError;
use std::collections::BTreeSet;

mod qualification;
use qualification::qualify_unmapped;

#[cfg(test)]
mod tests;

pub(super) type Programs = BTreeMap<String, Selection>;

#[derive(Clone)]
pub(super) struct Selection {
    pub(super) repaired: geom::RepairedCurve,
    measurement: Box<geom::recovery::GeometryObservation>,
}

pub(super) type Windows = BTreeSet<(
    String,
    laneflow_static_contract::LaneEdgeId,
    String,
    RouteWindow,
)>;

pub(super) struct Plan<'a> {
    pub(super) selected: &'a Programs,
}

fn invalid(lane: &str, reason: &str) -> Error {
    CheckFault::ArrivalReadbackMismatch.at([lane], reason)
}

impl<'a> Plan<'a> {
    fn new(selected: &'a Programs) -> Self {
        Self { selected }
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
                .ok_or_else(|| invalid(&edge.id, "recovered lane has no source requests"))?;
            let rows = cuts.lane(&edge.id);
            let interval = geometry.source_interval(edge);
            let expected = requests
                .vehicles_at
                .keys()
                .copied()
                .filter(|&mm| arrival::source_fraction(mm, interval).is_some());
            if rows.is_empty()
                || !rows
                    .iter()
                    .filter(|r| r.is_arrival)
                    .map(|r| r.position_mm)
                    .eq(expected)
            {
                return Err(invalid(
                    &edge.id,
                    "compiled arrival positions differ from the source requests",
                ));
            }
            let mut total = recovery::lane(output, &key)?.length_mm();
            for cut in rows {
                let compiled = recovery::lane(output, &cut.key)?;
                total = total
                    .checked_add(compiled.length_mm())
                    .ok_or_else(|| invalid(&edge.id, "arrival lane length overflow"))?;
                let actual = compiled
                    .spatial_geometry()
                    .and_then(|g| g.points().last())
                    .ok_or_else(|| invalid(&edge.id, "compiled cut has no spatial endpoint"))?;
                let fraction = arrival::source_fraction(cut.position_mm, interval)
                    .ok_or_else(|| invalid(&edge.id, "published cut is outside source interval"))?;
                let [x, y, z] =
                    arrival::StationMap::source_at(geometry.curves[edge.id.as_str()], fraction)
                        .ok_or_else(|| {
                            invalid(&edge.id, "missing source position for published cut")
                        })?;
                if (x - f64::from(actual.x))
                    .hypot(y - f64::from(actual.y))
                    .hypot(z - f64::from(actual.z))
                    > GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters()
                {
                    return Err(invalid(
                        &edge.id,
                        "published cut is outside source position accuracy",
                    ));
                }
            }
            report.insert(
                edge.id.clone(),
                RecoveredEdge {
                    shape_readback: None,
                    measurement: program.measurement.clone(),
                    source_length_m: edge.length,
                    compiled_length_mm: total,
                    source_length_delta_m: f64::from(total) / 1000. - edge.length,
                },
            );
        }
        Ok(report)
    }

    pub(super) fn verify_strict_readback(
        &self,
        traffic: &TrafficPackage,
        cuts: &LaneCuts,
        revision: &laneflow_static_network::SharedNetworkRevision,
        arrivals: &Arrivals,
        geometry: EdgeGeometry<'_>,
    ) -> Result<()> {
        for edge in &traffic.lane_graph.edges {
            if let Some(program) = self.selected.get(&edge.id) {
                recovery::check_external_geometry(
                    revision,
                    edge,
                    &program.repaired.program,
                    geometry.curves[edge.id.as_str()],
                    cuts,
                    arrivals,
                    geometry.source_interval(edge),
                )?;
            }
        }
        Ok(())
    }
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
                .ok_or_else(|| {
                    CheckFault::ArrivalReadbackMismatch
                        .at([&p.id], "missing vehicle profile in checked revision")
                })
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
                .ok_or_else(|| invalid(&lane.id, "missing published lane fragment"))?;
            if let Some(prev) = previous
                && revision.traffic().successors(prev) != Some(&[edge])
            {
                return Err(invalid(
                    &lane.id,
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
                return Err(invalid(
                    &lane.id,
                    "stop line moved between published fragments",
                ));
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
                                            &lane.id,
                                            "published handoff window failed same-revision binding",
                                        )
                                    })?;
                                if changed.contains_key(&lane.id) {
                                    return Err(invalid(
                                        &lane.id,
                                        "recovered independent lane acquired a handoff window",
                                    ));
                                }
                                let stable =
                                    laneflow_runtime::StableRouteHandoffWindow::from_binding(
                                        revision, 0, binding,
                                    )
                                    .ok_or_else(|| {
                                        invalid(
                                            &lane.id,
                                            "handoff window lacks stable owner or members",
                                        )
                                    })?;
                                let destination = revision
                                    .identity()
                                    .stable_id(target.edges()[1])
                                    .ok_or_else(|| {
                                        invalid(&lane.id, "missing destination fragment identity")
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
                            &lane.id,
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
    geometry: EdgeGeometry<'_>,
    weld_records: &[crate::convert::junction::StubWeldRecord],
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) -> Result<(TopologyArtifacts, LaneCuts)> {
    compile_graph(
        traffic,
        EdgeGeometry {
            arrival_programs: Some(&Plan::new(&Programs::new())),
            ..geometry
        },
        None,
        weld_records,
        &RecoveryMode::Network,
        internal,
        arrivals,
    )
}

pub(super) fn compile_regeneration(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    selected: &mut Programs,
) -> Result<(TopologyArtifacts, LaneCuts)> {
    let run = |selected: &Programs| {
        compile_graph(
            traffic,
            EdgeGeometry {
                arrival_programs: Some(&Plan::new(selected)),
                ..geometry
            },
            None,
            &[],
            &RecoveryMode::Network,
            internal,
            arrivals,
        )
    };
    // 让行通道使用首次读回的几何和切片，发布轮不得重新选线。
    if geometry
        .regeneration
        .is_some_and(|plan| plan.yield_policy.is_some())
    {
        return run(selected);
    }

    let (initial, cuts) = run(selected)?;
    let mut changed = false;
    for edge in &traffic.lane_graph.edges {
        if !cuts.lane(&edge.id).iter().any(|cut| cut.is_arrival)
            && !selected.contains_key(&edge.id)
            && let Some(program) =
                qualify_unmapped(traffic, geometry, edge, selected, internal, arrivals)?
        {
            selected.insert(edge.id.clone(), program);
            changed = true;
        }
    }
    if changed {
        drop(initial);
        run(selected)
    } else {
        Ok((initial, cuts))
    }
}
