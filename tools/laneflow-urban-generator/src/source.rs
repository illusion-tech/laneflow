//! Urban authoring templates. All geometry is emitted through RoadEditing.
mod junction;
mod parking;

use std::collections::BTreeMap;

use laneflow_compiler::road_editing as re;
use laneflow_compiler::{CompileProfile, GeometryAccuracyProfile, GeometryDirectionProfile};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Cell, Direction, Layout, Result, Scale, UrbanConfig};

pub const NAMESPACE: &str = "workload/lf-cn-urban/v2";
pub const COMMON_NAMESPACE: &str = "workload/lf-cn-urban/common/v2";
pub const POLICY_KEY: &str = "urban-policy";
pub const FRAME_KEY: &str = "city-frame";
pub const BUILD_ID: &str = "laneflow-urban-generator-v2";
pub const DOCUMENT_KEY: &str = "cn-urban.document";
pub const COMMON_DOCUMENT_KEY: &str = "cn-urban-common.document";

type Builder<'a> = re::RoadEditingSourceModuleBuilder<'a>;
type Point = [f64; 2];

#[derive(Clone, Debug, Serialize)]
pub struct Edge {
    pub key: String,
    pub tile: u32,
    pub cell: u32,
    pub start: Point,
    pub end: Point,
    pub successors: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Movement {
    pub key: String,
    pub cell: u32,
    pub entry: Direction,
    pub exit: Direction,
    pub entry_lane: u32,
    pub exit_lane: u32,
    pub turn: String,
    pub waiting: bool,
    pub control: String,
    /// Maneuver path edges. A waiting fan stores only the post-release path.
    pub edges: Vec<String>,
    /// Shared waiting prefix, ending at the same edge `edges` starts on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_prefix: Vec<String>,
    #[serde(skip)]
    pub(crate) conflict_geometry: Vec<Point>,
}

impl Movement {
    pub(crate) fn route_edges(&self) -> Vec<String> {
        if self.route_prefix.is_empty() {
            self.edges.clone()
        } else {
            self.route_prefix
                .iter()
                .cloned()
                .chain(self.edges.iter().skip(1).cloned())
                .collect()
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ParkingAnchor {
    pub edge: String,
    pub progress_mm: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct ParkingPool {
    pub key: String,
    pub facility: String,
    pub tile: u32,
    pub virtual_pool: bool,
    pub capacity: u32,
    pub entries: Vec<ParkingAnchor>,
    pub exits: Vec<ParkingAnchor>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignalProgram {
    pub key: String,
    pub offset_ms: u64,
    pub cycle_ms: u64,
    pub phases: Vec<SignalPhase>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignalPhase {
    pub key: String,
    pub duration_ms: u64,
    pub states: BTreeMap<String, String>,
}

pub struct GeneratedSource {
    compile_profile: CompileProfile,
    pub layout: Layout,
    pub common: re::OwnedRoadEditingSourceBuffer,
    pub topology: re::OwnedRoadEditingSourceBuffer,
    pub declarations: BTreeMap<String, u64>,
    pub references: BTreeMap<String, u64>,
    pub edges: BTreeMap<String, Edge>,
    pub movements: Vec<Movement>,
    pub parking: Vec<ParkingPool>,
    pub signals: Vec<SignalProgram>,
}

impl GeneratedSource {
    pub(crate) fn compile_profile(&self) -> &CompileProfile {
        &self.compile_profile
    }
}

/// 使用调用方选择的编译政策构造来源，后续编译沿用同一选择。
///
/// # Errors
/// 配置无效或来源超过所选政策时返回错误，不自动升档。
pub fn generate_source(
    config: &UrbanConfig,
    scale: Scale,
    profile: CompileProfile,
) -> Result<GeneratedSource> {
    generate_source_inner(config, scale, None, profile)
}

/// #545 verification input: increase one named virtual-only garage by exactly one.
/// Stable identity anchors, geometry, routes, profiles, and policy remain unchanged.
///
/// # Errors
/// 目标车库不存在、容量溢出或来源超过所选编译政策时返回错误。
pub fn generate_capacity_increment_source(
    config: &UrbanConfig,
    scale: Scale,
    facility: &str,
    profile: CompileProfile,
) -> Result<GeneratedSource> {
    if !(0..scale.tile_count()).any(|tile| facility == format!("t{tile:03}.underground")) {
        return Err(crate::Error::Config(
            "capacity variant requires an existing virtual-only garage".into(),
        ));
    }
    config
        .garage_virtual_capacity
        .checked_add(1)
        .ok_or_else(|| crate::Error::Config("garage capacity cannot increase".into()))?;
    generate_source_inner(config, scale, Some(facility), profile)
}

fn generate_source_inner(
    config: &UrbanConfig,
    scale: Scale,
    increment: Option<&str>,
    limits: CompileProfile,
) -> Result<GeneratedSource> {
    config.validate()?;
    let config_text = toml::to_string(config)?;
    let config_digest: [u8; 32] = Sha256::digest(config_text.as_bytes()).into();
    let mut topology_digest = Sha256::new();
    topology_digest.update(config_digest);
    topology_digest.update(scale.name().as_bytes());
    if let Some(facility) = increment {
        topology_digest.update(b"\0capacity-increment\0");
        topology_digest.update(facility.as_bytes());
    }
    let mut design: Option<re::NetworkVehicleDesign> = None;
    for profile in &config.profiles {
        let vehicle =
            re::VehicleProfileInput::road_design(profile.length_meters, profile.geometry()?)?;
        design = Some(design.map_or(vehicle, |prior| prior.union(vehicle)));
    }
    let design =
        design.ok_or_else(|| crate::Error::Config("missing urban vehicle profiles".into()))?;
    let mut common = builder(
        design,
        COMMON_NAMESPACE,
        COMMON_DOCUMENT_KEY,
        Vec::new(),
        &limits,
        config_digest,
    )?;
    common.add_declaration(re::RoadEditingDeclaration::ParticipantClass(
        re::ParticipantClassInput::try_new("road-vehicle")?,
    ))?;
    for profile in &config.profiles {
        common.add_declaration(re::RoadEditingDeclaration::VehicleProfile(
            re::VehicleProfileInput::try_new(
                &profile.key,
                re::ParticipantClassReference::local("road-vehicle")?,
                profile.iidm()?,
                profile.geometry()?,
            )?,
        ))?;
    }
    let mut counts = BTreeMap::new();
    let mut references = BTreeMap::new();
    let common = finish(common, &limits, &mut counts, &mut references, 0)?;
    let layout = Layout::new(scale);
    let mut source = builder(
        design,
        NAMESPACE,
        DOCUMENT_KEY,
        vec![COMMON_NAMESPACE.into()],
        &limits,
        topology_digest.finalize().into(),
    )?;
    source.add_declaration(re::RoadEditingDeclaration::CanonicalFrame(
        re::CanonicalFrameInput::try_new(FRAME_KEY)?,
    ))?;
    let mut edges = BTreeMap::new();
    let mut movements = Vec::new();
    let mut streams = Vec::new();
    let mut gates = Vec::new();
    let mut signals = Vec::new();
    let mut policy_references = 0;
    for cell in &layout.cells {
        for arm in Direction::ALL.into_iter().filter(|&arm| cell.has_arm(arm)) {
            for entering in [true, false] {
                add_road(
                    &mut source,
                    config,
                    &layout,
                    cell,
                    arm,
                    entering,
                    &mut edges,
                )?;
            }
        }
        policy_references += junction::add(
            &mut source,
            config,
            &layout,
            cell,
            &mut edges,
            &mut movements,
            &mut streams,
            &mut gates,
            &mut signals,
        )?;
    }
    policy_references += gates.len() as u64;
    junction::add_policy(&mut source, streams, gates)?;
    let parking = parking::add(&mut source, config, &layout, increment)?;
    let topology = finish(
        source,
        &limits,
        &mut counts,
        &mut references,
        policy_references,
    )?;
    Ok(GeneratedSource {
        compile_profile: limits,
        layout,
        common,
        topology,
        declarations: counts,
        references,
        edges,
        movements,
        parking,
        signals,
    })
}

fn builder<'a>(
    design: re::NetworkVehicleDesign,
    namespace: &str,
    document: &str,
    imports: Vec<String>,
    limits: &'a CompileProfile,
    input_digest: [u8; 32],
) -> Result<Builder<'a>> {
    Ok(re::RoadEditingSourceModuleBuilder::new(
        re::RoadEditingModuleHeader::try_new(
            design,
            namespace,
            document,
            imports,
            re::RoadEditingProvenance::generated(
                BUILD_ID,
                input_digest,
                Sha256::digest(b"road-editing-v1-balanced-5cm-2deg").into(),
                None,
                "repository:tools/laneflow-urban-generator",
            )?,
        )?,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        limits,
    )?)
}

fn finish(
    builder: Builder<'_>,
    limits: &CompileProfile,
    counts: &mut BTreeMap<String, u64>,
    references: &mut BTreeMap<String, u64>,
    policy_references: u64,
) -> Result<re::OwnedRoadEditingSourceBuffer> {
    let model = builder.finish()?;
    for declaration in model.declarations() {
        *counts
            .entry(declaration.entity_kind().slug().to_owned())
            .or_default() += 1;
        use re::RoadEditingDeclaration as D;
        let count = match declaration {
            D::RightOfWayPolicySet(_) => policy_references as usize,
            D::RoadCorridor(v) => 2 + v.elements().len(),
            D::RoadSection(v) => 1 + v.authoring_lanes().len(),
            D::AuthoringLane(v) => 2 + usize::from(v.lane_group().is_some()),
            D::LaneEdge(v) => v.successors().len(),
            D::Junction(v) => v.approach_edges().len() + v.internal_edges().len(),
            D::Movement(_) | D::StopLine(_) | D::ConflictZone(_) | D::VehicleProfile(_) => 1,
            D::ManeuverPath(v) => 3 + v.internal_edges().len(),
            D::ManeuverGate(v) => {
                2 + usize::from(matches!(
                    v.signal_control(),
                    re::RoadEditingSignalControl::SignalGroup(_)
                ))
            }
            D::WaitingZone(_) => 3,
            D::SignalController(v) => v.signal_groups().len() + v.signal_phases().len(),
            D::SignalPhase(v) => 1 + v.states().len(),
            D::ParkingFacility(v) => v.virtual_entries().len() + v.virtual_exits().len(),
            D::ParkingSpace(v) => 2 + usize::from(v.parking_facility().is_some()),
            D::ParticipantClass(v) => usize::from(v.extends().is_some()),
            D::ParticipantStream(v) => {
                2 + v
                    .passages()
                    .iter()
                    .map(|p| {
                        1 + usize::from(matches!(p.entry(), re::PathAnchorInput::Gate(_)))
                            + usize::from(matches!(p.exit(), re::PathAnchorInput::Gate(_)))
                    })
                    .sum::<usize>()
            }
            D::CanonicalFrame(_) | D::SignalGroup(_) => 0,
            _ => {
                return Err(crate::validation(
                    "source counters",
                    "add the new template declaration to reference accounting",
                ));
            }
        };
        *references
            .entry(declaration.entity_kind().slug().to_owned())
            .or_default() += count as u64;
    }
    *counts.entry("road-alignment".into()).or_default() += model.road_alignments().len() as u64;
    *counts.entry("conflict-zone-region".into()).or_default() +=
        model.conflict_zone_regions().len() as u64;
    *references.entry("road-alignment".into()).or_default() += model.road_alignments().len() as u64;
    *references.entry("conflict-zone-region".into()).or_default() +=
        model.conflict_zone_regions().len() as u64 * 2;
    Ok(re::RoadEditingSourceWriter::new(limits).write(model)?)
}

fn point(value: Point) -> Result<re::RoadEditingPoint3> {
    Ok(re::RoadEditingPoint3::try_new(value[0], 0.0, value[1])?)
}

fn line(start: Point, end: Point) -> Result<re::RoadEditingCurveProgram> {
    Ok(re::RoadEditingCurveProgram::try_new(
        point(start)?,
        vec![re::RoadEditingCurveSegment::line(point(end)?)],
    )?)
}

fn bezier(start: Point, c1: Point, c2: Point, end: Point) -> Result<re::RoadEditingCurveProgram> {
    Ok(re::RoadEditingCurveProgram::try_new(
        point(start)?,
        vec![re::RoadEditingCurveSegment::cubic_bezier(
            point(c1)?,
            point(c2)?,
            point(end)?,
        )],
    )?)
}

/// 内侧车道中心距道路轴线的距离。向左平移 4 m 后，待转区落在轴线上，且不进入对向内侧车道。
const INNER_LATERAL_METERS: f64 = 4.0;
const LANE_WIDTH_METERS: f64 = 3.5;

/// 车道中心。0 号在参考线上，序号增大则靠右。
fn lane_port(cell: &Cell, arm: Direction, entering: bool, lane: u32, radius: f64) -> Point {
    let (cx, cz) = cell.center_meters();
    let (dx, dz) = arm.delta();
    let (tx, tz) = if entering {
        (-f64::from(dx), -f64::from(dz))
    } else {
        (f64::from(dx), f64::from(dz))
    };
    let lateral = INNER_LATERAL_METERS + f64::from(lane) * LANE_WIDTH_METERS;
    [
        cx + f64::from(dx) * radius + (-tz) * lateral,
        cz + f64::from(dz) * radius + tx * lateral,
    ]
}

struct CorridorLane {
    key: String,
    start: Point,
    end: Point,
    successors: Vec<String>,
}

/// 一条行驶方向的走廊。参考线是 0 号车道中心，参考车道是 `l0`。
fn add_corridor(
    builder: &mut Builder<'_>,
    alignment_key: &str,
    lanes: &[CorridorLane],
    speed: f64,
    edges: &mut BTreeMap<String, Edge>,
    tile: u32,
    cell_index: u32,
) -> Result<()> {
    let corridor_key = format!("{alignment_key}.road");
    let section = re::RoadSectionReference::owner_scoped(vec![corridor_key.clone()], "section")?;
    let lane_refs = (0..lanes.len())
        .map(|index| {
            re::AuthoringLaneReference::owner_scoped(
                vec![corridor_key.clone(), "section".into()],
                format!("l{index}"),
            )
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let reference = lanes.first().expect("corridor has a reference lane");
    builder.add_alignment(re::RoadAlignmentInput::try_new(
        alignment_key,
        re::CanonicalFrameReference::local(FRAME_KEY)?,
        line(reference.start, reference.end)?,
    )?)?;
    builder.add_declaration(re::RoadEditingDeclaration::RoadCorridor(
        re::RoadCorridorInput::try_new(
            &corridor_key,
            re::RoadAlignmentReference::try_new(alignment_key)?,
            0.0,
            re::RoadEditingStationEnd::AlignmentEnd,
            section.clone(),
            lane_refs[0].clone(),
            vec![re::RoadEditingCorridorElement::RoadSection(section.clone())],
        )?,
    ))?;
    builder.add_declaration(re::RoadEditingDeclaration::RoadSection(
        re::RoadSectionInput::try_new(
            "section",
            "motorLane",
            lane_refs.clone(),
            re::RoadCorridorReference::local(&corridor_key)?,
        )?,
    ))?;
    for (index, lane) in lanes.iter().enumerate() {
        builder.add_declaration(re::RoadEditingDeclaration::AuthoringLane(
            re::AuthoringLaneInput::try_new(
                format!("l{index}"),
                edge_ref(&lane.key)?,
                re::RoadEditingLaneDirection::Forward,
                re::LinearWidthProfile::try_new(LANE_WIDTH_METERS, LANE_WIDTH_METERS)?,
                None,
                section.clone(),
            )?,
        ))?;
        builder.add_declaration(re::RoadEditingDeclaration::LaneEdge(
            re::LaneEdgeInput::try_new(
                &lane.key,
                speed,
                lane.successors
                    .iter()
                    .map(|key| edge_ref(key))
                    .collect::<Result<_>>()?,
                None,
            )?,
        ))?;
        edges.insert(
            lane.key.clone(),
            Edge {
                key: lane.key.clone(),
                tile,
                cell: cell_index,
                start: lane.start,
                end: lane.end,
                successors: lane.successors.clone(),
            },
        );
    }
    Ok(())
}

fn edge_ref(key: &str) -> Result<re::LaneEdgeReference> {
    Ok(re::LaneEdgeReference::local(key)?)
}

#[allow(clippy::too_many_arguments)]
fn add_road(
    builder: &mut Builder<'_>,
    config: &UrbanConfig,
    layout: &Layout,
    cell: &Cell,
    arm: Direction,
    entering: bool,
    edges: &mut BTreeMap<String, Edge>,
) -> Result<()> {
    let entering_radius = if entering { 125.0 } else { 30.0 };
    let leaving_radius = if entering { 30.0 } else { 125.0 };
    let lanes = (0..arm.lane_count())
        .map(|lane| {
            let successors = if entering {
                Vec::new()
            } else {
                layout
                    .neighbour(cell, arm)
                    .map(|next| vec![next.edge_key(arm.opposite(), true, lane)])
                    .unwrap_or_default()
            };
            CorridorLane {
                key: cell.edge_key(arm, entering, lane),
                start: lane_port(cell, arm, entering, lane, entering_radius),
                end: lane_port(cell, arm, entering, lane, leaving_radius),
                successors,
            }
        })
        .collect::<Vec<_>>();
    let speed = if matches!(arm, Direction::West | Direction::East) {
        config.arterial_speed_mps
    } else {
        config.secondary_speed_mps
    };
    let alignment = format!(
        "{}.{}.{}",
        cell.key(),
        arm.key(),
        if entering { "in" } else { "out" }
    );
    add_corridor(
        builder, &alignment, &lanes, speed, edges, cell.tile, cell.index,
    )
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
