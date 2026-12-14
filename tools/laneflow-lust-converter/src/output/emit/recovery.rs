//! 几何恢复分量的生产验收。编译分量沿用全网的边界切向和机动路径身份。

use crate::ModelFault;
use std::collections::BTreeSet;

use super::*;
use crate::output::model::{LaneGraph, ManeuverPath, Signals};
use laneflow_static_contract::FieldTag;

mod assignments;
mod external;
mod paired;
pub(super) mod shape;
mod strict_joint;
pub(super) use assignments::FixedGeometry;
pub(super) use external::{check_external_geometry, check_published_bindings};
pub(super) use strict_joint::StrictJoint;

pub(super) fn path_edges(path: &ManeuverPath) -> impl Iterator<Item = &str> {
    std::iter::once(path.entry_edge_id.as_str())
        .chain(path.internal_edge_ids.iter().map(String::as_str))
        .chain(std::iter::once(path.exit_edge_id.as_str()))
}

#[derive(Clone, Default)]
struct Component<'a> {
    paths: BTreeSet<&'a str>,
    edges: BTreeSet<&'a str>,
    failed: BTreeSet<&'a str>,
    groups: BTreeSet<&'a str>,
}

impl<'a> Component<'a> {
    fn seed(id: &'a str) -> Self {
        Self {
            edges: BTreeSet::from([id]),
            failed: BTreeSet::from([id]),
            ..Self::default()
        }
    }

    // 同一路段的全部车道参与原有走廊分组，同时保留来源车道次序。
    fn include_road_lanes(&mut self, traffic: &'a TrafficPackage) {
        let roads = traffic
            .lane_graph
            .edges
            .iter()
            .filter(|e| self.edges.contains(e.id.as_str()))
            .filter_map(|e| e.road.as_deref())
            .collect::<HashSet<_>>();
        self.edges.extend(
            traffic
                .lane_graph
                .edges
                .iter()
                .filter(|e| e.road.as_deref().is_some_and(|r| roads.contains(r)))
                .map(|e| e.id.as_str()),
        );
    }
    fn discover(
        traffic: &'a TrafficPackage,
        geometry: EdgeGeometry<'_>,
        seed: &'a str,
    ) -> Result<Self> {
        Self::seed(seed).expand(traffic, |edge| {
            geometry
                .arrival_programs
                .is_some_and(|plan| plan.selected.contains_key(edge))
                || geometry.repair(edge).is_err()
        })
    }

    fn expand(
        mut self,
        traffic: &'a TrafficPackage,
        missing: impl Fn(&str) -> bool,
    ) -> Result<Self> {
        let stops = traffic
            .signals
            .stop_lines
            .iter()
            .map(|s| (s.id.as_str(), s.edge_id.as_str()))
            .collect::<HashMap<_, _>>();
        let stopped_edges = stops.values().copied().collect::<HashSet<_>>();
        let mut active_stops = HashSet::new();
        loop {
            let before = (
                self.paths.len(),
                self.groups.len(),
                self.failed.len(),
                active_stops.len(),
            );
            for p in &traffic.maneuver_paths {
                // 停止线约束从该边出发的每条机动。仅以该边为终点的机动没有这项依赖。
                if active_stops.contains(p.entry_edge_id.as_str())
                    || path_edges(p).any(|e| self.failed.contains(e))
                {
                    self.paths.insert(&p.id);
                }
                if self.paths.contains(p.id.as_str())
                    && stopped_edges.contains(p.entry_edge_id.as_str())
                {
                    active_stops.insert(p.entry_edge_id.as_str());
                }
            }
            for g in &traffic.signals.maneuver_gates {
                let &stop = stops.get(g.stop_line_id.as_str()).ok_or_else(|| {
                    ModelFault::StopLineUnresolved.at(
                        [g.stop_line_id.to_string()],
                        format!("unresolved stop line {:?}", g.stop_line_id),
                    )
                })?;
                let group = g.signal_control.group_id();
                if self.failed.contains(stop)
                    || active_stops.contains(stop)
                    || group.is_some_and(|id| self.groups.contains(id))
                {
                    self.paths.insert(&g.maneuver_path_id);
                }
                if self.paths.contains(g.maneuver_path_id.as_str()) {
                    active_stops.insert(stop);
                    self.groups.extend(group);
                }
            }
            for c in &traffic.signals.controllers {
                if c.group_ids.iter().any(|g| self.groups.contains(g.as_str())) {
                    self.groups.extend(c.group_ids.iter().map(String::as_str));
                }
            }
            let required_edges = traffic
                .maneuver_paths
                .iter()
                .filter(|p| self.paths.contains(p.id.as_str()))
                .flat_map(path_edges)
                .chain(
                    traffic
                        .signals
                        .maneuver_gates
                        .iter()
                        .filter(|g| self.paths.contains(g.maneuver_path_id.as_str()))
                        .map(|g| stops[g.stop_line_id.as_str()]),
                );
            for edge in required_edges {
                if self.edges.insert(edge) && missing(edge) {
                    self.failed.insert(edge);
                }
            }
            if before
                == (
                    self.paths.len(),
                    self.groups.len(),
                    self.failed.len(),
                    active_stops.len(),
                )
            {
                break;
            }
        }
        Ok(self)
    }

    fn clip(&self, traffic: &TrafficPackage) -> TrafficPackage {
        let paths = traffic
            .maneuver_paths
            .iter()
            .filter(|p| self.paths.contains(p.id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        let movements = paths.iter().map(|p| &p.movement_id).collect::<HashSet<_>>();
        let movements = traffic
            .movements
            .iter()
            .filter(|m| movements.contains(&m.id))
            .cloned()
            .collect::<Vec<_>>();
        let junctions = movements
            .iter()
            .map(|m| &m.junction_id)
            .collect::<HashSet<_>>();
        let gates = traffic
            .signals
            .maneuver_gates
            .iter()
            .filter(|g| self.paths.contains(g.maneuver_path_id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        let stops = gates
            .iter()
            .map(|g| &g.stop_line_id)
            .collect::<HashSet<_>>();
        let entry_edges = paths
            .iter()
            .map(|p| p.entry_edge_id.as_str())
            .collect::<HashSet<_>>();
        let stop_lines = traffic
            .signals
            .stop_lines
            .iter()
            .filter(|s| stops.contains(&s.id) || entry_edges.contains(s.edge_id.as_str()))
            .cloned()
            .collect();
        TrafficPackage {
            format_version: traffic.format_version,
            units: traffic.units.clone(),
            parking: traffic.parking.clone(),
            dropped_point_stub_edges: traffic.dropped_point_stub_edges,
            lane_graph: LaneGraph {
                edges: traffic
                    .lane_graph
                    .edges
                    .iter()
                    .filter(|e| self.edges.contains(e.id.as_str()))
                    .cloned()
                    .collect(),
            },
            junctions: traffic
                .junctions
                .iter()
                .filter(|j| junctions.contains(&j.id))
                .cloned()
                .collect(),
            movements,
            maneuver_paths: paths,
            vehicle_profiles: traffic.vehicle_profiles.clone(),
            signals: Signals {
                stop_lines,
                maneuver_gates: gates,
                groups: traffic
                    .signals
                    .groups
                    .iter()
                    .filter(|g| self.groups.contains(g.id.as_str()))
                    .cloned()
                    .collect(),
                controllers: traffic
                    .signals
                    .controllers
                    .iter()
                    .filter(|c| c.group_ids.iter().any(|g| self.groups.contains(g.as_str())))
                    .cloned()
                    .collect(),
            },
        }
    }
}

pub(super) fn arrival_lane(traffic: &TrafficPackage, id: &str) -> TrafficPackage {
    Component::seed(id).clip(traffic)
}

pub(super) fn arrival_users<'a>(
    traffic: &'a TrafficPackage,
    id: &'a str,
    geometry: EdgeGeometry<'_>,
    changed: impl Fn(&str) -> bool,
) -> Result<TrafficPackage> {
    let mut component = Component::seed(id);
    loop {
        component = component.expand(traffic, |edge| {
            changed(edge) || geometry.repair(edge).is_err()
        })?;
        let before = component.failed.len();
        component.include_road_lanes(traffic);
        component.failed.extend(
            component
                .edges
                .iter()
                .copied()
                .filter(|id| changed(id) || geometry.repair(id).is_err()),
        );
        if before == component.failed.len() {
            return Ok(component.clip(traffic));
        }
    }
}

#[cfg(test)]
pub(super) fn clip_fixed_paths<'a>(
    traffic: &'a TrafficPackage,
    paths: HashSet<&'a str>,
) -> TrafficPackage {
    Component {
        paths: paths.into_iter().collect(),
        ..Default::default()
    }
    .expand(traffic, |_| false)
    .expect("complete source controls")
    .clip(traffic)
}

pub(super) fn recover_with_joint(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    corridors: &HashMap<&str, Option<corridors::Group<'_>>>,
    seed: &str,
    joint: &mut StrictJoint,
) -> Result<BTreeMap<String, geom::recovery::Candidate>> {
    let mut component = Component::discover(traffic, geometry, seed)?;
    component.failed.retain(|id| {
        !geometry
            .arrival_programs
            .is_some_and(|plan| plan.selected.contains_key(*id))
    });
    assignments::select(
        traffic, geometry, internal, arrivals, corridors, component, joint,
    )
}

fn mismatch(fault: CheckFault, id: &str, field: &str) -> Error {
    fault.at([id], format!("{id}: {field} mismatch"))
}

/// 不针对某一条车道或机动的不一致，`part` 说明核对的是哪一部分。
fn mismatch_in(fault: CheckFault, part: &str, field: &str) -> Error {
    fault.because(format!("{part}: {field} mismatch"))
}

/// 仅在首次核对恢复边时校验本轮 LFRE，供缺边与到达切点恢复共用。
pub(super) struct SourcePrograms<'a> {
    bytes: &'a [u8],
    limits: &'a CompileProfile,
    reader: Option<re::RoadEditingCurveReader<'a>>,
}

impl<'a> SourcePrograms<'a> {
    pub(super) fn new(bytes: &'a [u8], limits: &'a CompileProfile) -> Self {
        Self {
            bytes,
            limits,
            reader: None,
        }
    }

    pub(super) fn check(
        &mut self,
        id: &str,
        owner: re::RoadEditingCurveOwner<'_>,
        expected: &re::RoadEditingCurveProgram,
    ) -> Result<()> {
        let reader = match &mut self.reader {
            Some(reader) => reader,
            None => {
                let input = re::RoadEditingModuleInput::try_new(DOCUMENT_KEY, self.bytes, None)
                    .map_err(|e| {
                        CheckFault::RecoveryModuleInputInvalid.because(format!("{e:?}"))
                    })?;
                self.reader
                    .insert(re::RoadEditingCurveReader::try_new(input, self.limits)?)
            }
        };
        let read = reader.read(owner)?.ok_or_else(|| {
            mismatch(
                CheckFault::PublishedGeometryMismatch,
                id,
                "LFRE explicit program",
            )
        })?;
        let bits = |program: &re::RoadEditingCurveProgram| {
            geom::recovery::line_points(program).map(|points| {
                points
                    .into_iter()
                    .map(|p| p.map(f64::to_bits))
                    .collect::<Vec<_>>()
            })
        };
        if read.initial_tangent_xz().is_some()
            || read
                .segments()
                .iter()
                .any(|s| s.smooth_entry() || s.fixed_end().is_some())
            || bits(&read) != bits(expected)
        {
            return Err(mismatch(
                CheckFault::PublishedGeometryMismatch,
                id,
                "LFRE program bits",
            ));
        }
        Ok(())
    }
}

pub(super) fn lane<'a>(
    output: &'a CompilationOutput,
    key: &str,
) -> Result<laneflow_compiler::CanonicalLaneEdgeView<'a>> {
    output
        .lir()
        .lane_edges()
        .find(|e| {
            e.identity_fields()
                .any(|f| f.tag() == FieldTag::LaneEdgeKey && f.value_bytes() == key.as_bytes())
        })
        .ok_or_else(|| mismatch(CheckFault::PublishedGeometryMismatch, key, "compiled edge"))
}

pub(super) fn check_compiled(
    output: &CompilationOutput,
    id: &str,
    expected: &re::RoadEditingCurveProgram,
) -> Result<u32> {
    let edge = lane(output, &edge_key(id))?;
    let spatial = edge.spatial_geometry().ok_or_else(|| {
        mismatch(
            CheckFault::PublishedGeometryMismatch,
            id,
            "canonical points",
        )
    })?;
    let points = geom::recovery::line_points(expected)
        .ok_or_else(|| mismatch(CheckFault::PublishedGeometryMismatch, id, "line program"))?;
    if !spatial
        .points()
        .map(|p| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()])
        .eq(points.iter().map(|p| p.map(|x| (x as f32).to_bits())))
    {
        return Err(mismatch(
            CheckFault::PublishedGeometryMismatch,
            id,
            "canonical program bits",
        ));
    }
    Ok(edge.length_mm())
}

// 到达切点可在原有弦内增加规范点，整条车道的两个来源端点仍固定。
pub(super) fn check_fixed(
    output: &CompilationOutput,
    id: &str,
    expected: &re::RoadEditingCurveProgram,
    cuts: &LaneCuts,
) -> Result<()> {
    if cuts.lane(id).is_empty() {
        check_compiled(output, id, expected)?;
        return Ok(());
    }
    let points = geom::recovery::line_points(expected).ok_or_else(|| {
        mismatch(
            CheckFault::PublishedGeometryMismatch,
            id,
            "fixed line program",
        )
    })?;
    let head = lane(output, &cuts.head_key(id))?;
    let tail = lane(output, &edge_key(id))?;
    let head = head
        .spatial_geometry()
        .and_then(|g| g.points().next())
        .ok_or_else(|| mismatch(CheckFault::PublishedGeometryMismatch, id, "fixed start"))?;
    let tail = tail
        .spatial_geometry()
        .and_then(|g| g.points().last())
        .ok_or_else(|| mismatch(CheckFault::PublishedGeometryMismatch, id, "fixed end"))?;
    for (actual, expected) in [(head, points.first()), (tail, points.last())] {
        if Some([actual.x.to_bits(), actual.y.to_bits(), actual.z.to_bits()])
            != expected.map(|p| p.map(|x| (x as f32).to_bits()))
        {
            return Err(mismatch(
                CheckFault::PublishedGeometryMismatch,
                id,
                "fixed endpoint",
            ));
        }
    }
    Ok(())
}

fn identity<'a>(
    fields: impl Iterator<Item = laneflow_compiler::CanonicalIdentityFieldView<'a>>,
    tag: FieldTag,
) -> Result<String> {
    fields
        .filter(|f| f.tag() == tag)
        .find_map(|f| std::str::from_utf8(f.value_bytes()).ok().map(str::to_owned))
        .ok_or_else(|| {
            mismatch_in(
                CheckFault::PublishedBindingMismatch,
                "compiled identity",
                &format!("{tag:?}"),
            )
        })
}

fn signal_group(
    control: laneflow_compiler::CanonicalSignalControl,
) -> Result<Option<laneflow_static_contract::SignalGroupOrdinal>> {
    match control {
        laneflow_compiler::CanonicalSignalControl::Group(group) => Ok(Some(group)),
        laneflow_compiler::CanonicalSignalControl::None => Ok(None),
        _ => Err(mismatch_in(
            CheckFault::PublishedBindingMismatch,
            "maneuver gate",
            "signal control kind",
        )),
    }
}

pub(super) fn check_bindings(
    output: &CompilationOutput,
    traffic: &TrafficPackage,
    keys: &HashMap<String, PathKeys>,
    cuts: &LaneCuts,
) -> Result<()> {
    let lir = output.lir();
    if lir.stop_lines().len() != traffic.signals.stop_lines.len()
        || lir.maneuver_gates().len() != traffic.signals.maneuver_gates.len()
        || lir.maneuver_paths().len() != traffic.maneuver_paths.len()
    {
        return Err(mismatch_in(
            CheckFault::PublishedBindingMismatch,
            "network",
            "control anchor or path count",
        ));
    }
    let mut paths = HashMap::new();
    for p in &traffic.maneuver_paths {
        let k = &keys[&p.id];
        paths.insert(
            (
                k.junction_key.clone(),
                k.movement_key.clone(),
                k.path_key.clone(),
            ),
            p,
        );
    }
    let first_transitions = first_gate_transitions(&traffic.signals.maneuver_gates)?;
    if lir.maneuver_gates().len() != traffic.signals.maneuver_gates.len() {
        return Err(mismatch_in(
            CheckFault::PublishedBindingMismatch,
            "network",
            "maneuver gate count",
        ));
    }
    let mut gates = traffic
        .signals
        .maneuver_gates
        .iter()
        .map(|g| ((g.maneuver_path_id.as_str(), g.transition_index), g))
        .collect::<HashMap<_, _>>();
    let stops = traffic
        .signals
        .stop_lines
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect::<HashMap<_, _>>();

    for path in lir.maneuver_paths() {
        let movement = lir
            .movement(path.movement())
            .ok_or_else(|| mismatch_in(CheckFault::PublishedBindingMismatch, "path", "movement"))?;
        let junction = lir
            .junction(movement.junction())
            .ok_or_else(|| mismatch_in(CheckFault::PublishedBindingMismatch, "path", "junction"))?;
        let key = (
            identity(junction.identity_fields(), FieldTag::JunctionKey)?,
            identity(movement.identity_fields(), FieldTag::MovementKey)?,
            identity(path.identity_fields(), FieldTag::PathKey)?,
        );
        let source = paths
            .remove(&key)
            .ok_or_else(|| mismatch(CheckFault::PublishedBindingMismatch, &key.2, "path owner"))?;
        let expected = std::iter::once(edge_key(&source.entry_edge_id))
            .chain(source.internal_edge_ids.iter().map(|i| edge_key(i)))
            .chain(std::iter::once(cuts.head_key(&source.exit_edge_id)));
        let actual = path
            .edges()
            .iter()
            .map(|&e| {
                lir.lane_edge(e)
                    .ok_or_else(|| {
                        mismatch(
                            CheckFault::PublishedBindingMismatch,
                            &source.id,
                            "path edge",
                        )
                    })
                    .and_then(|e| identity(e.identity_fields(), FieldTag::LaneEdgeKey))
            })
            .collect::<Result<Vec<_>>>()?;
        if !actual.into_iter().eq(expected) {
            return Err(mismatch(
                CheckFault::PublishedBindingMismatch,
                &source.id,
                "complete path",
            ));
        }
        for &ordinal in path.maneuver_gates() {
            let gate = lir.maneuver_gate(ordinal).ok_or_else(|| {
                mismatch(
                    CheckFault::PublishedBindingMismatch,
                    &source.id,
                    "maneuver gate",
                )
            })?;
            let transition = gate.transition_index();
            let g = gates
                .remove(&(source.id.as_str(), transition))
                .ok_or_else(|| {
                    mismatch(
                        CheckFault::PublishedBindingMismatch,
                        &source.id,
                        "gate transition",
                    )
                })?;
            let key = maneuver_gate_key(first_transitions[source.id.as_str()], transition);
            let stop = lir.stop_line(gate.stop_line()).ok_or_else(|| {
                mismatch(CheckFault::PublishedBindingMismatch, &g.id, "stop line")
            })?;
            let source_stop = stops.get(g.stop_line_id.as_str()).ok_or_else(|| {
                mismatch(
                    CheckFault::PublishedBindingMismatch,
                    &g.id,
                    "source stop line",
                )
            })?;
            let edge = lir.lane_edge(stop.lane_edge()).ok_or_else(|| {
                mismatch(CheckFault::PublishedBindingMismatch, &g.id, "stop edge")
            })?;
            let group = signal_group(gate.signal_control())?
                .map(|id| {
                    let group = lir.signal_group(id).ok_or_else(|| {
                        mismatch(CheckFault::PublishedBindingMismatch, &g.id, "group")
                    })?;
                    identity(group.identity_fields(), FieldTag::SignalGroupKey)
                })
                .transpose()?;
            if gate.maneuver_path() != path.ordinal()
                || identity(gate.identity_fields(), FieldTag::GateKey)? != key.as_ref()
                || identity(stop.identity_fields(), FieldTag::StopLineKey)?
                    != id_key(&g.stop_line_id)
                || source_stop.location != "edgeEnd"
                || identity(edge.identity_fields(), FieldTag::LaneEdgeKey)?
                    != edge_key(&source_stop.edge_id)
                || group != g.signal_control.group_id().map(id_key)
            {
                return Err(mismatch(
                    CheckFault::PublishedBindingMismatch,
                    &g.id,
                    "signal binding",
                ));
            }
        }
    }
    if !paths.is_empty() || !gates.is_empty() {
        return Err(mismatch_in(
            CheckFault::PublishedBindingMismatch,
            "network",
            "remaining path or gate",
        ));
    }
    check_controllers(output, traffic)
}

fn check_controllers(output: &CompilationOutput, traffic: &TrafficPackage) -> Result<()> {
    let lir = output.lir();
    let groups = lir
        .signal_groups()
        .map(|g| {
            Ok((
                g.ordinal(),
                identity(g.identity_fields(), FieldTag::SignalGroupKey)?,
            ))
        })
        .collect::<Result<HashMap<_, _>>>()?;
    let expected = traffic
        .signals
        .controllers
        .iter()
        .map(|c| (id_key(&c.id), c))
        .collect::<HashMap<_, _>>();
    if lir.signal_controllers().len() != expected.len()
        || groups.len() != traffic.signals.groups.len()
    {
        return Err(mismatch_in(
            CheckFault::PublishedBindingMismatch,
            "network",
            "controller or group count",
        ));
    }
    for c in lir.signal_controllers() {
        let id = identity(c.identity_fields(), FieldTag::SignalControllerKey)?;
        let source = expected
            .get(&id)
            .ok_or_else(|| mismatch(CheckFault::PublishedBindingMismatch, &id, "controller"))?;
        let expected_groups = source
            .group_ids
            .iter()
            .map(|g| id_key(g))
            .collect::<BTreeSet<_>>();
        let actual_groups = c
            .signal_groups()
            .iter()
            .filter_map(|ordinal| groups.get(ordinal).cloned())
            .collect::<BTreeSet<_>>();
        if actual_groups != expected_groups
            || c.offset_ms() != source.offset_ms
            || c.phases().len() != source.phases.len()
        {
            return Err(mismatch(
                CheckFault::PublishedBindingMismatch,
                &id,
                "controller program",
            ));
        }
        for (&ordinal, phase) in c.phases().iter().zip(&source.phases) {
            let actual = lir.signal_phase(ordinal).ok_or_else(|| {
                mismatch(CheckFault::PublishedBindingMismatch, &phase.id, "phase")
            })?;
            let name = identity(actual.identity_fields(), FieldTag::PhaseKey)?;
            if with_prefix(&id) + &name != token(bare(&phase.id))
                || actual.duration_ms() != phase.duration_ms
            {
                return Err(mismatch(
                    CheckFault::PublishedBindingMismatch,
                    &phase.id,
                    "phase order or duration",
                ));
            }
            let mut states = phase
                .states
                .iter()
                .map(|s| Ok((id_key(&s.group_id), aspect(s.aspect)?)))
                .collect::<Result<HashMap<_, _>>>()?;
            for state in actual.states() {
                let group = groups.get(&state.signal_group()).ok_or_else(|| {
                    mismatch(
                        CheckFault::PublishedBindingMismatch,
                        &phase.id,
                        "phase group",
                    )
                })?;
                if states.remove(group) != Some(state.aspect()) {
                    return Err(mismatch(
                        CheckFault::PublishedBindingMismatch,
                        &phase.id,
                        "group aspect",
                    ));
                }
            }
            if !states.is_empty() {
                return Err(mismatch(
                    CheckFault::PublishedBindingMismatch,
                    &phase.id,
                    "missing phase group",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
