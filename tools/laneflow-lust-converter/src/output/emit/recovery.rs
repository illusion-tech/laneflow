//! 内部边恢复分量的生产验收。编译分量沿用全网的边界切向和机动路径身份。

use std::collections::BTreeSet;

use super::*;
use crate::output::model::{LaneGraph, ManeuverPath, Signals};
use laneflow_static_contract::FieldTag;

pub(super) fn path_edges(path: &ManeuverPath) -> impl Iterator<Item = &str> {
    std::iter::once(path.entry_edge_id.as_str())
        .chain(path.internal_edge_ids.iter().map(String::as_str))
        .chain(std::iter::once(path.exit_edge_id.as_str()))
}

#[derive(Default)]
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
        Self::seed(seed).expand(traffic, |edge| geometry.repair(edge).is_err())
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
        loop {
            let before = (self.paths.len(), self.groups.len(), self.failed.len());
            for p in &traffic.maneuver_paths {
                if path_edges(p).any(|e| self.failed.contains(e)) {
                    self.paths.insert(&p.id);
                }
            }
            for g in &traffic.signals.maneuver_gates {
                let stop = stops.get(g.stop_line_id.as_str()).ok_or_else(|| {
                    Error::SumoModel(format!("unresolved stop line {:?}", g.stop_line_id))
                })?;
                if self.failed.contains(stop)
                    || self.groups.contains(g.signal_control.group_id.as_str())
                {
                    self.paths.insert(&g.maneuver_path_id);
                }
                if self.paths.contains(g.maneuver_path_id.as_str()) {
                    self.groups.insert(&g.signal_control.group_id);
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
            if before == (self.paths.len(), self.groups.len(), self.failed.len()) {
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
                stop_lines: traffic
                    .signals
                    .stop_lines
                    .iter()
                    .filter(|s| stops.contains(&s.id))
                    .cloned()
                    .collect(),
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

pub(super) fn recover(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    corridors: &HashMap<&str, Option<corridors::Group<'_>>>,
    seed: &str,
) -> Result<BTreeMap<String, geom::recovery::Candidate>> {
    let component = Component::discover(traffic, geometry, seed)?;
    if component.failed.len() > 2
        || component.paths.is_empty()
        || component
            .failed
            .iter()
            .any(|id| !internal.contains(*id) || geometry.approaches.contains(*id))
    {
        return Err(Error::SumoModel(format!(
            "requires one or two failed internal edges; {} paths, {} edges, {} failed {:?}",
            component.paths.len(),
            component.edges.len(),
            component.failed.len(),
            component.failed
        )));
    }
    // 成组走廊的资格验证必须包含全部成员，本切片只覆盖具有独立车道几何的分量。
    if component.edges.iter().any(|id| corridors.contains_key(id)) {
        return Err(Error::SumoModel(
            "component contains a shared road corridor".into(),
        ));
    }
    let part = component.clip(traffic);
    let mut pools = Vec::with_capacity(component.failed.len());
    for &id in &component.failed {
        let candidates = geom::recovery::candidates(
            &geometry.curves[id].centerline.points,
            [geometry.clamps.at_start(id), geometry.clamps.at_finish(id)],
        )?;
        if candidates.is_empty() {
            return Err(Error::SumoModel(format!(
                "no qualified internal-edge candidate for {id:?}"
            )));
        }
        pools.push((id, candidates));
    }
    // 按来源边 ID 及各边候选原序枚举，每条边至多 8 个候选，双边至多 64 组。
    let assignments: Vec<Vec<_>> = match pools.as_slice() {
        [(id, pool)] => pool.iter().map(|c| vec![(*id, c)]).collect(),
        [(a, left), (b, right)] => left
            .iter()
            .flat_map(|l| right.iter().map(move |r| vec![(*a, l), (*b, r)]))
            .collect(),
        _ => unreachable!("one or two failed internal edges"),
    };
    let mut reason = String::from("no qualified internal-edge assignment");
    for choices in assignments {
        let mode = RecoveryMode::Assignment(&choices);
        let compile = || {
            compile_graph(&part, geometry, None, &[], &mode, internal, arrivals)
                .map(|(a, _)| a.network_lfca)
        };
        // 每试一组消耗一次分量赋值机会，首组可行时再独立复核其中的候选。
        let trial = match compile() {
            Ok(bytes) => bytes,
            Err(error) => {
                reason = error.to_string();
                continue;
            }
        };
        let qualified = compile()?;
        if qualified != trial {
            return Err(Error::SumoModel(
                "component LFCA changed on qualification".into(),
            ));
        }
        drop(trial);
        let selected = compile()?;
        if qualified != selected {
            return Err(Error::SumoModel(
                "selected component LFCA changed on verification".into(),
            ));
        }
        return Ok(choices
            .into_iter()
            .map(|(id, c)| (id.to_owned(), c.clone()))
            .collect());
    }
    Err(Error::SumoModel(reason))
}

fn mismatch(id: &str, field: &str) -> Error {
    Error::Validation {
        stage: "S1 qualification",
        message: format!("{id}: {field} mismatch"),
    }
}

pub(super) fn check_program_bytes(
    bytes: &[u8],
    limits: &CompileProfile,
    id: &str,
    expected: &re::RoadEditingCurveProgram,
) -> Result<()> {
    check_source_program(
        bytes,
        limits,
        id,
        re::RoadEditingCurveOwner::ExplicitEdge(&edge_key(id)),
        expected,
    )
}

pub(super) fn check_source_program(
    bytes: &[u8],
    limits: &CompileProfile,
    id: &str,
    owner: re::RoadEditingCurveOwner<'_>,
    expected: &re::RoadEditingCurveProgram,
) -> Result<()> {
    let input = re::RoadEditingModuleInput::try_new(DOCUMENT_KEY, bytes, None).map_err(|e| {
        Error::Validation {
            stage: "S1 module input",
            message: format!("{e:?}"),
        }
    })?;
    let read = re::RoadEditingCurveProgram::read_from(input, owner, limits)?
        .ok_or_else(|| mismatch(id, "LFRE explicit program"))?;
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
        return Err(mismatch(id, "LFRE program bits"));
    }
    Ok(())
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
        .ok_or_else(|| mismatch(key, "compiled edge"))
}

pub(super) fn check_compiled(
    output: &CompilationOutput,
    id: &str,
    expected: &re::RoadEditingCurveProgram,
) -> Result<u32> {
    let edge = lane(output, &edge_key(id))?;
    let spatial = edge
        .spatial_geometry()
        .ok_or_else(|| mismatch(id, "canonical points"))?;
    let points =
        geom::recovery::line_points(expected).ok_or_else(|| mismatch(id, "line program"))?;
    if !spatial
        .points()
        .map(|p| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()])
        .eq(points.iter().map(|p| p.map(|x| (x as f32).to_bits())))
    {
        return Err(mismatch(id, "canonical program bits"));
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
    let points =
        geom::recovery::line_points(expected).ok_or_else(|| mismatch(id, "fixed line program"))?;
    let head = lane(output, &cuts.head_key(id))?;
    let tail = lane(output, &edge_key(id))?;
    let head = head
        .spatial_geometry()
        .and_then(|g| g.points().next())
        .ok_or_else(|| mismatch(id, "fixed start"))?;
    let tail = tail
        .spatial_geometry()
        .and_then(|g| g.points().last())
        .ok_or_else(|| mismatch(id, "fixed end"))?;
    for (actual, expected) in [(head, points.first()), (tail, points.last())] {
        if Some([actual.x.to_bits(), actual.y.to_bits(), actual.z.to_bits()])
            != expected.map(|p| p.map(|x| (x as f32).to_bits()))
        {
            return Err(mismatch(id, "fixed endpoint"));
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
        .ok_or_else(|| mismatch("compiled identity", &format!("{tag:?}")))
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
        return Err(mismatch("network", "control anchor or path count"));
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
    let mut gates = traffic
        .signals
        .maneuver_gates
        .iter()
        .map(|g| (g.maneuver_path_id.as_str(), g))
        .collect::<HashMap<_, _>>();
    let stops = traffic
        .signals
        .stop_lines
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect::<HashMap<_, _>>();
    let mut compiled_gates = lir
        .maneuver_gates()
        .map(|g| (g.maneuver_path(), g))
        .collect::<HashMap<_, _>>();
    for path in lir.maneuver_paths() {
        let movement = lir
            .movement(path.movement())
            .ok_or_else(|| mismatch("path", "movement"))?;
        let junction = lir
            .junction(movement.junction())
            .ok_or_else(|| mismatch("path", "junction"))?;
        let key = (
            identity(junction.identity_fields(), FieldTag::JunctionKey)?,
            identity(movement.identity_fields(), FieldTag::MovementKey)?,
            identity(path.identity_fields(), FieldTag::PathKey)?,
        );
        let source = paths
            .remove(&key)
            .ok_or_else(|| mismatch(&key.2, "path owner"))?;
        let expected = std::iter::once(edge_key(&source.entry_edge_id))
            .chain(source.internal_edge_ids.iter().map(|i| edge_key(i)))
            .chain(std::iter::once(cuts.head_key(&source.exit_edge_id)));
        let actual = path
            .edges()
            .iter()
            .map(|&e| {
                lir.lane_edge(e)
                    .ok_or_else(|| mismatch(&source.id, "path edge"))
                    .and_then(|e| identity(e.identity_fields(), FieldTag::LaneEdgeKey))
            })
            .collect::<Result<Vec<_>>>()?;
        if !actual.into_iter().eq(expected) {
            return Err(mismatch(&source.id, "complete path"));
        }
        let Some(g) = gates.remove(source.id.as_str()) else {
            continue;
        };
        let gate = compiled_gates
            .remove(&path.ordinal())
            .ok_or_else(|| mismatch(&g.id, "gate owner"))?;
        let stop = lir
            .stop_line(gate.stop_line())
            .ok_or_else(|| mismatch(&g.id, "stop line"))?;
        let source_stop = stops
            .get(g.stop_line_id.as_str())
            .ok_or_else(|| mismatch(&g.id, "source stop line"))?;
        let edge = lir
            .lane_edge(stop.lane_edge())
            .ok_or_else(|| mismatch(&g.id, "stop edge"))?;
        let laneflow_compiler::CanonicalSignalControl::Group(group) = gate.signal_control() else {
            return Err(mismatch(&g.id, "group control"));
        };
        let group = lir
            .signal_group(group)
            .ok_or_else(|| mismatch(&g.id, "group"))?;
        if gate.transition_index() != g.transition_index
            || identity(stop.identity_fields(), FieldTag::StopLineKey)? != id_key(&g.stop_line_id)
            || source_stop.location != "edgeEnd"
            || identity(edge.identity_fields(), FieldTag::LaneEdgeKey)?
                != edge_key(&source_stop.edge_id)
            || identity(group.identity_fields(), FieldTag::SignalGroupKey)?
                != id_key(&g.signal_control.group_id)
        {
            return Err(mismatch(&g.id, "signal binding"));
        }
    }
    if !paths.is_empty() || !gates.is_empty() || !compiled_gates.is_empty() {
        return Err(mismatch("network", "remaining path or gate"));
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
        return Err(mismatch("network", "controller or group count"));
    }
    for c in lir.signal_controllers() {
        let id = identity(c.identity_fields(), FieldTag::SignalControllerKey)?;
        let source = expected
            .get(&id)
            .ok_or_else(|| mismatch(&id, "controller"))?;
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
            return Err(mismatch(&id, "controller program"));
        }
        for (&ordinal, phase) in c.phases().iter().zip(&source.phases) {
            let actual = lir
                .signal_phase(ordinal)
                .ok_or_else(|| mismatch(&phase.id, "phase"))?;
            let name = identity(actual.identity_fields(), FieldTag::PhaseKey)?;
            if with_prefix(&id) + &name != token(bare(&phase.id))
                || actual.duration_ms() != phase.duration_ms
            {
                return Err(mismatch(&phase.id, "phase order or duration"));
            }
            let mut states = phase
                .states
                .iter()
                .map(|s| Ok((id_key(&s.group_id), aspect(s.aspect)?)))
                .collect::<Result<HashMap<_, _>>>()?;
            for state in actual.states() {
                let group = groups
                    .get(&state.signal_group())
                    .ok_or_else(|| mismatch(&phase.id, "phase group"))?;
                if states.remove(group) != Some(state.aspect()) {
                    return Err(mismatch(&phase.id, "group aspect"));
                }
            }
            if !states.is_empty() {
                return Err(mismatch(&phase.id, "missing phase group"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
