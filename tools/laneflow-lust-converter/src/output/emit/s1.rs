//! #1093：保留生产声明和控制锚点的真实完整路径研究。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use laneflow_compiler::{DiagnosticBundle, DiagnosticPayload, SpatialGeometryViolation};
use serde_json::{Value, json};

use super::*;
use crate::output::geom::s1::{self as sampler, Candidate, program_bits, program_points};
use crate::output::model::ManeuverPath;

const ASSIGNMENT_LIMIT: usize = 128;

mod measurement;
mod recovery;
mod recovery_coverage;
mod successor_tests;

thread_local! {
    static ORIGINAL_PATH_KEYS: RefCell<Option<HashMap<String, String>>> = const { RefCell::new(None) };
}

struct PathKeysReset;
impl Drop for PathKeysReset {
    fn drop(&mut self) {
        ORIGINAL_PATH_KEYS.with(|keys| *keys.borrow_mut() = None);
    }
}

pub(super) fn preserve_path_keys(keys: &mut HashMap<String, PathKeys>) {
    ORIGINAL_PATH_KEYS.with(|original| {
        if let Some(original) = original.borrow().as_ref() {
            for (id, key) in keys {
                key.path_key = original[id].clone();
            }
        }
    });
}

fn path_edges(path: &ManeuverPath) -> Vec<&str> {
    std::iter::once(path.entry_edge_id.as_str())
        .chain(path.internal_edge_ids.iter().map(String::as_str))
        .chain(std::iter::once(path.exit_edge_id.as_str()))
        .collect()
}

fn clip(traffic: &TrafficPackage, path: &ManeuverPath) -> TrafficPackage {
    clip_paths(traffic, HashSet::from([path.id.as_str()]))
}

fn clip_paths<'a>(traffic: &'a TrafficPackage, mut paths: HashSet<&'a str>) -> TrafficPackage {
    // 保留完整控制器、相位及其关联路径，不改写相位或移除控制锚点。
    loop {
        let required = traffic
            .signals
            .maneuver_gates
            .iter()
            .filter(|g| paths.contains(g.maneuver_path_id.as_str()))
            .map(|g| g.signal_control.group_id.as_str())
            .collect::<HashSet<_>>();
        let groups = traffic
            .signals
            .controllers
            .iter()
            .filter(|c| c.group_ids.iter().any(|g| required.contains(g.as_str())))
            .flat_map(|c| c.group_ids.iter().map(String::as_str))
            .collect::<HashSet<_>>();
        let before = paths.len();
        paths.extend(
            traffic
                .signals
                .maneuver_gates
                .iter()
                .filter(|g| groups.contains(g.signal_control.group_id.as_str()))
                .map(|g| g.maneuver_path_id.as_str()),
        );
        if paths.len() == before {
            break;
        }
    }
    let mut part = traffic.clone();
    part.maneuver_paths
        .retain(|p| paths.contains(p.id.as_str()));
    let movements = part
        .maneuver_paths
        .iter()
        .map(|p| p.movement_id.as_str())
        .collect::<HashSet<_>>();
    part.movements.retain(|m| movements.contains(m.id.as_str()));
    let junctions = part
        .movements
        .iter()
        .map(|m| m.junction_id.as_str())
        .collect::<HashSet<_>>();
    part.junctions.retain(|j| junctions.contains(j.id.as_str()));
    part.signals
        .maneuver_gates
        .retain(|g| paths.contains(g.maneuver_path_id.as_str()));
    let required_groups = part
        .signals
        .maneuver_gates
        .iter()
        .map(|g| g.signal_control.group_id.as_str())
        .collect::<HashSet<_>>();
    part.signals.controllers.retain(|c| {
        c.group_ids
            .iter()
            .any(|g| required_groups.contains(g.as_str()))
    });
    let groups = part
        .signals
        .controllers
        .iter()
        .flat_map(|c| c.group_ids.iter().map(String::as_str))
        .collect::<HashSet<_>>();
    part.signals
        .groups
        .retain(|g| groups.contains(g.id.as_str()));
    let stops = part
        .signals
        .maneuver_gates
        .iter()
        .map(|g| g.stop_line_id.as_str())
        .collect::<HashSet<_>>();
    part.signals
        .stop_lines
        .retain(|s| stops.contains(s.id.as_str()));
    let mut edges = part
        .maneuver_paths
        .iter()
        .flat_map(path_edges)
        .collect::<HashSet<_>>();
    edges.extend(part.signals.stop_lines.iter().map(|s| s.edge_id.as_str()));
    part.lane_graph
        .edges
        .retain(|e| edges.contains(e.id.as_str()));
    part
}

fn add_programs(
    builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
    traffic: &TrafficPackage,
    programs: &BTreeMap<String, re::RoadEditingCurveProgram>,
    approaches: &HashSet<&str>,
) -> Result<()> {
    let frame = re::CanonicalFrameReference::local(LUST_FRAME_ID)?;
    let mut direct_successors = direct_successors(traffic, &LaneCuts::default())?;
    for edge in &traffic.lane_graph.edges {
        let key = edge_key(&edge.id);
        let successors = direct_successors
            .remove(edge.id.as_str())
            .unwrap_or_default();
        let geometry = programs[&edge.id].clone();
        if approaches.contains(edge.id.as_str()) {
            let corridor_key = format!("{key}.road");
            let section =
                re::RoadSectionReference::owner_scoped(vec![corridor_key.clone()], "section")?;
            let lane = re::AuthoringLaneReference::owner_scoped(
                vec![corridor_key.clone(), "section".to_owned()],
                "lane",
            )?;
            builder.add_alignment(re::RoadAlignmentInput::try_new(
                &key,
                frame.clone(),
                geometry,
            )?)?;
            builder.add_declaration(re::RoadEditingDeclaration::RoadCorridor(
                re::RoadCorridorInput::try_new(
                    &corridor_key,
                    re::RoadAlignmentReference::try_new(&key)?,
                    0.0,
                    re::RoadEditingStationEnd::AlignmentEnd,
                    section.clone(),
                    lane.clone(),
                    vec![re::RoadEditingCorridorElement::RoadSection(section.clone())],
                )?,
            ))?;
            builder.add_declaration(re::RoadEditingDeclaration::RoadSection(
                re::RoadSectionInput::try_new(
                    "section",
                    "motorLane",
                    vec![lane.clone()],
                    re::RoadCorridorReference::local(&corridor_key)?,
                )?,
            ))?;
            builder.add_declaration(re::RoadEditingDeclaration::AuthoringLane(
                re::AuthoringLaneInput::try_new(
                    "lane",
                    edge_ref(&key)?,
                    re::RoadEditingLaneDirection::Forward,
                    re::LinearWidthProfile::try_new(
                        SUMO_LANE_WIDTH_METERS,
                        SUMO_LANE_WIDTH_METERS,
                    )?,
                    None,
                    section,
                )?,
            ))?;
            builder.add_declaration(re::RoadEditingDeclaration::LaneEdge(
                re::LaneEdgeInput::try_new(&key, edge.speed_limit, successors, None)?,
            ))?;
        } else {
            builder.add_declaration(re::RoadEditingDeclaration::LaneEdge(
                re::LaneEdgeInput::try_new(&key, edge.speed_limit, successors, Some(geometry))?,
            ))?;
        }
    }
    Ok(())
}

fn rejected(stage: &str, bundle: &DiagnosticBundle, path: &ManeuverPath) -> Value {
    let pairs = path_edges(path)
        .windows(2)
        .map(|w| (edge_key(w[0]), edge_key(w[1])))
        .collect::<Vec<_>>();
    let mut status = "target_check_not_completed";
    if stage == "compile" {
        for d in bundle.diagnostics() {
            if let DiagnosticPayload::InvalidSpatialGeometry {
                lane_edge_key,
                related_lane_edge_key: Some(right),
                violation,
                ..
            } = d.payload()
                && pairs.iter().any(|(a, b)| {
                    a.as_str() == lane_edge_key.as_ref() && b.as_str() == right.as_ref()
                })
            {
                match violation {
                    SpatialGeometryViolation::DiscontinuousJoin { .. } => {
                        status = "join_position_rejected"
                    }
                    SpatialGeometryViolation::DirectionDiscontinuity { .. } => {
                        status = "cross_edge_direction_rejected"
                    }
                    _ => {}
                }
            }
        }
    }
    json!({"status":status,"stage":stage,"diagnostics":bundle.diagnostics().iter().map(|d|
        format!("{} {:?}: {:?}",d.code().as_str(),d.stable_key(),d.payload())).collect::<Vec<_>>()})
}

fn compile_path(
    traffic: &TrafficPackage,
    path: &ManeuverPath,
    programs: &BTreeMap<String, re::RoadEditingCurveProgram>,
) -> Value {
    let part = clip(traffic, path);
    compile_part(traffic, path, &part, programs, None)
}

fn compile_part(
    traffic: &TrafficPackage,
    path: &ManeuverPath,
    part: &TrafficPackage,
    programs: &BTreeMap<String, re::RoadEditingCurveProgram>,
    save: Option<&std::path::Path>,
) -> Value {
    compile_part_with_source(traffic, path, part, programs, save, |_, _, _| {})
}

fn compile_part_with_source(
    traffic: &TrafficPackage,
    path: &ManeuverPath,
    part: &TrafficPackage,
    programs: &BTreeMap<String, re::RoadEditingCurveProgram>,
    save: Option<&std::path::Path>,
    inspect_source: impl FnOnce(&[u8], &CompileProfile, &HashSet<&str>),
) -> Value {
    let dependency_paths = part
        .maneuver_paths
        .iter()
        .map(|p| p.id.as_str())
        .collect::<Vec<_>>();
    let missing = part
        .lane_graph
        .edges
        .iter()
        .map(|e| e.id.as_str())
        .filter(|id| !programs.contains_key(*id))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return json!({"status":"target_check_not_completed","stage":"emission_prerequisite","missing_real_programs":missing,"dependency_paths":dependency_paths});
    }
    let original_keys = path_keys(traffic).unwrap();
    let original_key = original_keys[&path.id].path_key.clone();
    ORIGINAL_PATH_KEYS.with(|slot| {
        assert!(slot.borrow().is_none(), "nested path key override");
        *slot.borrow_mut() = Some(
            original_keys
                .into_iter()
                .map(|(id, key)| (id, key.path_key))
                .collect(),
        );
    });
    let _reset = PathKeysReset;
    assert_eq!(path_keys(part).unwrap()[&path.id].path_key, original_key);
    let approaches = traffic
        .maneuver_paths
        .iter()
        .flat_map(|p| [p.entry_edge_id.as_str(), p.exit_edge_id.as_str()])
        .collect();
    let limits = CompileProfile::single_network_1m_stable_entities();
    let header = re::RoadEditingModuleHeader::try_new(
        LUST_NAMESPACE,
        DOCUMENT_KEY,
        Vec::new(),
        re::RoadEditingProvenance::generated(
            GENERATOR_BUILD_ID,
            [0; 32],
            [0; 32],
            None,
            PROVENANCE,
        )
        .unwrap(),
    )
    .unwrap();
    let mut builder = re::RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        &limits,
    )
    .unwrap();
    let declared = (|| -> Result<()> {
        add_profiles(&mut builder, part, false)?;
        builder.add_declaration(re::RoadEditingDeclaration::CanonicalFrame(
            re::CanonicalFrameInput::try_new(LUST_FRAME_ID)?,
        ))?;
        add_programs(&mut builder, part, programs, &approaches)?;
        add_junctions(&mut builder, part, &LaneCuts::default())?;
        add_signals(&mut builder, part)?;
        Ok(())
    })();
    if let Err(error) = declared {
        return json!({"status":"target_check_not_completed","stage":"declaration","error":error.to_string()});
    }
    let model = match builder.finish() {
        Ok(v) => v,
        Err(e) => return rejected("finish", &e, path),
    };
    let buffer = match re::RoadEditingSourceWriter::new(&limits).write(model) {
        Ok(v) => v,
        Err(e) => return rejected("write", &e, path),
    };
    inspect_source(buffer.as_bytes(), &limits, &approaches);
    let mut unit = CompilationUnitBuilder::new(limits);
    if let Err(e) = unit.add_road_editing_module(
        re::RoadEditingModuleInput::try_new(DOCUMENT_KEY, buffer.as_bytes(), None).unwrap(),
    ) {
        return rejected("module_admission", &e, path);
    }
    let unit = match unit.build() {
        Ok(v) => v,
        Err(e) => return rejected("unit_build", &e, path),
    };
    match Compiler::new().compile(unit) {
        Err(e) => rejected("compile", &e, path),
        Ok(output) => {
            let compiled_anchors = compiled_control_anchors(&output, part);
            let artifact = emit_lfca(&output).expect("complete checked artifact");
            assert!(!artifact.is_empty());
            if let Some(save) = save {
                fs::write(save, &artifact).unwrap();
            }
            let edges=part.lane_graph.edges.iter().map(|source| {
                let key=edge_key(&source.id);
                let matched=output.lir().lane_edges().filter(|e|e.identity_fields().any(|f|f.value_bytes()==key.as_bytes())).collect::<Vec<_>>();
                assert_eq!(matched.len(),1,"compiled identity");let edge=matched[0];
                let geometry=edge.spatial_geometry().unwrap();
                let actual=geometry.points().map(|p|[p.x.to_bits(),p.y.to_bits(),p.z.to_bits()]).collect::<Vec<_>>();
                let expected=program_points(&programs[&source.id]).into_iter().map(|p|p.map(|x|(x as f32).to_bits())).collect::<Vec<_>>();
                assert_eq!(actual,expected,"complete canonical program");
                json!({"edge":source.id,"length_mm":edge.length_mm(),"canonical_arc_m":geometry.arc_length_meters(),
                    "source_length_m":source.length,"source_length_delta_m":f64::from(edge.length_mm())/1_000.0-source.length,"all_points_match":true})
            }).collect::<Vec<_>>();
            let mut result = json!({"status":"accepted","stage":"compile","edges":edges,"original_path_key":original_key,"dependency_paths":dependency_paths,
                "stop_lines":part.signals.stop_lines,"maneuver_gates":part.signals.maneuver_gates});
            if save.is_some() {
                result["compiled_control_anchors"] = compiled_anchors;
                result["lfca_bytes"] = json!(artifact.len());
            }
            result
        }
    }
}

fn compiled_control_anchors(output: &CompilationOutput, part: &TrafficPackage) -> Value {
    let lir = output.lir();
    let keys = path_keys(part).unwrap();
    assert_eq!(
        lir.maneuver_gates().len(),
        part.signals.maneuver_gates.len()
    );
    assert_eq!(lir.stop_lines().len(), part.signals.stop_lines.len());
    let rows = part.signals.maneuver_gates.iter().map(|source| {
        let key = &keys[&source.maneuver_path_id];
        let source_path = part.maneuver_paths.iter().find(|p|p.id == source.maneuver_path_id).unwrap();
        let source_movement = part.movements.iter().find(|m|m.id == source_path.movement_id).unwrap();
        let matched = lir.maneuver_paths().filter(|path| {
            let movement = lir.movement(path.movement()).unwrap();
            let junction = lir.junction(movement.junction()).unwrap();
            path.identity_fields().any(|f|f.value_bytes() == key.path_key.as_bytes())
                && junction.identity_fields().any(|f|f.value_bytes() == key.junction_key.as_bytes())
                && movement.directed_entry_approach_key() == token(&source_movement.from_road_edge_id)
                && movement.directed_exit_approach_key() == token(&source_movement.to_road_edge_id)
        }).collect::<Vec<_>>();
        assert_eq!(matched.len(),1,"complete path identity");
        let gates = lir.maneuver_gates().filter(|g|g.maneuver_path() == matched[0].ordinal()).collect::<Vec<_>>();
        assert_eq!(gates.len(),1);
        let gate = gates[0];
        assert_eq!(gate.transition_index(),source.transition_index);
        let stop = lir.stop_line(gate.stop_line()).unwrap();
        assert!(stop.identity_fields().any(|f|f.value_bytes() == id_key(&source.stop_line_id).as_bytes()));
        let source_stop = part.signals.stop_lines.iter().find(|s|s.id == source.stop_line_id).unwrap();
        let edge = lir.lane_edge(stop.lane_edge()).unwrap();
        assert!(edge.identity_fields().any(|f|f.value_bytes() == edge_key(&source_stop.edge_id).as_bytes()));
        let laneflow_compiler::CanonicalSignalControl::Group(group) = gate.signal_control() else {panic!("signal group retained");};
        assert!(lir.signal_group(group).unwrap().identity_fields().any(|f|f.value_bytes() == id_key(&source.signal_control.group_id).as_bytes()));
        let end = edge.spatial_geometry().unwrap().points().last().unwrap();
        json!({"gate":source.id,"path":source.maneuver_path_id,"transition_index":gate.transition_index(),
            "stop_line":source.stop_line_id,"stop_edge":source_stop.edge_id,"signal_group":source.signal_control.group_id,
            "stop_edge_length_mm":edge.length_mm(),"stop_endpoint_f32_bits":[end.x.to_bits(),end.y.to_bits(),end.z.to_bits()]})
    }).collect::<Vec<_>>();
    json!(rows)
}

fn small_observation() -> observe::EmissionObservation {
    use crate::convert::profiles::{convert_vehicle_profiles, select_passenger_vtypes};
    use crate::convert::topology::{
        TopologyConvertOptions, convert_network_topology_with_tll_and_profiles,
    };
    use crate::sumo::{parse_sumo_network_xml, parse_tll_static_xml, parse_vtypes_xml};
    let net = parse_sumo_network_xml(include_str!(
        "../../../tests/fixtures/minimal/t-junction.net.xml"
    ))
    .unwrap();
    let tll = parse_tll_static_xml(include_str!(
        "../../../tests/fixtures/minimal/t-junction.tll.xml"
    ))
    .unwrap();
    let vtypes = parse_vtypes_xml(include_str!(
        "../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let profiles = convert_vehicle_profiles(&select_passenger_vtypes(&vtypes).unwrap()).unwrap();
    let (result, observation) = observe::capture(|| {
        convert_network_topology_with_tll_and_profiles(
            &net,
            &tll,
            &profiles,
            &TopologyConvertOptions::default(),
            geom::ReportSource::unverified_unknown(),
        )
    });
    result.unwrap();
    observation
}

fn small_programs(
    observation: &observe::EmissionObservation,
) -> BTreeMap<String, re::RoadEditingCurveProgram> {
    observation
        .edges
        .iter()
        .map(|(id, e)| {
            let observe::EdgeEmission::Emitted(p) = e else {
                panic!("fixture emitted");
            };
            (id.clone(), p.clone())
        })
        .collect()
}

fn fixture_point(value: [f64; 3]) -> re::RoadEditingPoint3 {
    re::RoadEditingPoint3::try_new(value[0], value[1], value[2]).unwrap()
}

fn fixture_translate(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] + b[i])
}

#[test]
fn full_path_keeps_source_ordinal_and_control_anchors() {
    let observation = small_observation();
    let mut traffic = observation.traffic.as_ref().unwrap().clone();
    let selected = traffic.maneuver_paths[0].clone();
    let mut preceding = selected.clone();
    preceding.id.push_str("-preceding");
    traffic.maneuver_paths.insert(0, preceding);
    let programs = small_programs(&observation);
    let result = compile_path(&traffic, &selected, &programs);
    assert_eq!(result["status"], "accepted", "{result}");
    assert_eq!(result["original_path_key"], "path-1");
    assert_eq!(
        result["edges"].as_array().unwrap().len(),
        observation.edges.len()
    );
    assert_eq!(result["maneuver_gates"].as_array().unwrap().len(), 2);
    assert_eq!(result["stop_lines"].as_array().unwrap().len(), 1);
    assert_eq!(
        serde_json::to_value(&traffic.signals.maneuver_gates).unwrap(),
        result["maneuver_gates"]
    );
    assert!(ORIGINAL_PATH_KEYS.with(|keys| keys.borrow().is_none()));
}

#[test]
fn missing_real_program_is_not_a_compiler_rejection() {
    let observation = small_observation();
    let traffic = observation.traffic.as_ref().unwrap();
    let path = &traffic.maneuver_paths[0];
    let mut programs = small_programs(&observation);
    programs.remove(&path.entry_edge_id);
    let result = compile_path(traffic, path, &programs);
    assert_eq!(result["status"], "target_check_not_completed");
    assert_eq!(result["stage"], "emission_prerequisite");
    assert_eq!(result["missing_real_programs"], json!([path.entry_edge_id]));
}

#[test]
fn complete_path_keeps_multiple_internal_edges() {
    let observation = small_observation();
    let mut traffic = observation.traffic.as_ref().unwrap().clone();
    let path = traffic
        .maneuver_paths
        .iter_mut()
        .find(|p| p.exit_edge_id == "sumo:east_0")
        .unwrap();
    let first = path.internal_edge_ids[0].clone();
    let second = format!("{first}-tail");
    path.internal_edge_ids.push(second.clone());
    let path = path.clone();
    let mut programs = small_programs(&observation);
    let points = program_points(&programs[&first]);
    let a = points[0];
    let b = *points.last().unwrap();
    let m = std::array::from_fn(|i| (a[i] + b[i]) * 0.5);
    let line = |a, b| {
        re::RoadEditingCurveProgram::try_new(
            fixture_point(a),
            vec![re::RoadEditingCurveSegment::line(fixture_point(b))],
        )
        .unwrap()
    };
    programs.insert(first.clone(), line(a, m));
    programs.insert(second.clone(), line(m, b));
    let mut edge = traffic
        .lane_graph
        .edges
        .iter()
        .find(|e| e.id == first)
        .unwrap()
        .clone();
    edge.id = second;
    traffic.lane_graph.edges.push(edge);
    let result = compile_path(&traffic, &path, &programs);
    assert_eq!(result["status"], "accepted", "{result}");
    assert_eq!(
        result["edges"].as_array().unwrap().len(),
        observation.edges.len() + 1
    );
}

#[test]
fn real_compiler_separates_seam_failure_from_geometry_prerequisite() {
    let observation = small_observation();
    let traffic = observation.traffic.as_ref().unwrap();
    let path = traffic
        .maneuver_paths
        .iter()
        .find(|p| p.exit_edge_id == "sumo:east_0")
        .unwrap();
    let mut programs = small_programs(&observation);
    let key = &path.internal_edge_ids[0];
    let points = program_points(&programs[key]);
    let program = |points: &[[f64; 3]]| {
        re::RoadEditingCurveProgram::try_new(
            fixture_point(points[0]),
            points[1..]
                .iter()
                .map(|p| re::RoadEditingCurveSegment::line(fixture_point(*p)))
                .collect(),
        )
        .unwrap()
    };
    let moved = points
        .iter()
        .map(|p| fixture_translate(*p, [0.0, 0.2, 0.0]))
        .collect::<Vec<_>>();
    programs.insert(key.clone(), program(&moved));
    let seam = compile_path(traffic, path, &programs);
    assert_eq!(seam["status"], "join_position_rejected", "{seam}");
    programs.insert(
        key.clone(),
        program(&[
            points[0],
            fixture_translate(points[0], [0.01, 0.0, 0.0]),
            *points.last().unwrap(),
        ]),
    );
    let admission = compile_path(traffic, path, &programs);
    assert_eq!(admission["status"], "target_check_not_completed");
    assert_eq!(admission["stage"], "compile");
    assert!(
        admission["diagnostics"]
            .to_string()
            .contains("DegenerateSegment"),
        "{admission}"
    );
}
