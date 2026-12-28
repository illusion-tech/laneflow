//! #1612 的路线交接试算：有界整数编制一条两车道道路，安装 `TrafficWorld`，
//! 再走生产入口 `preview_route_handoff` 与 `preview_route_handoff_approaches`。
//!
//! 后者先做逐出现试算（含源侧停止线），再按连续扫过核对已提交车辆。
//! 编制、编译、安装、绑定或生成失败的输入直接结束，不作为发现。
//! 字节不足时读零，长度都不按输入分配。同一进程缓存最近 32 条编制结果，失败也保留。
//!
//! 断言依据：
//!
//! - 同一修订、候选与预算的裁决和工作计数一致：横断面几何 §6.2。
//!   试算不改命令游标、路线表和已提交车辆：`route-system` 交接试算与
//!   `preview_route_handoff_approaches` 段。
//! - 工作计数不超过所给预算且不相加溢出：横断面几何 §6.2；路线边下标与距离
//!   溢出保持为 `BeyondFinite` 或结构化错误：`route-system` D4；占用距离
//!   禁止 `u32` 回绕：`vehicle-following` 占用坐标。
//! - 已定位交接的过缝站位落在出现窗口内，且与 approaches 复用的同一次试算一致：
//!   `route-system` 交接试算段。
//! - `Occupied` 的距离为 0；`CannotStop` 在声明了所需距离时，报告距离严格更小：
//!   `route-system` 进入者段（含前驱末端与后继零点的接缝）。

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, OnceLock};

use laneflow_compiler::road_editing::*;
use laneflow_compiler::{
    derive_canonical_stable_id_v1, emit_portable_candidate, CompilationUnitBuilder, CompileProfile,
    Compiler, GateInterpretation, GateProhibition, GeometryAccuracyProfile,
    GeometryDirectionProfile, PortableDiffBase, PortableEmissionProvenance, RegulationIdentity,
    RigidTwoAxleGeometryInput, RoadVehicleGeometryInput,
};
use laneflow_format::{check_canonical_network_input, FormatLimits};
use laneflow_runtime::{
    encode_lfrs, BoundRouteHandoff, PolicyPin, RouteHandoffApproachError, RouteHandoffApproaches,
    RouteHandoffEntrantError, RouteHandoffEntrantReason, RouteHandoffOccurrence,
    RouteHandoffPreview, RouteHandoffTrial, RouteHandoffTrialError, RouteRegisterInput,
    TrafficWorld, VehicleSpawnInput, WorldBinding, WorldId, WorldInstallInput,
    WorldPolicySelection,
};
use laneflow_static_contract::{
    EntityKind, LaneEdgeOrdinal, RightOfWayPolicySetId, RoadSectionOrdinal, VehicleProfileId,
    VehicleProfileOrdinal,
};
use laneflow_static_network::vehicle::{
    GeometryWorkLimits, HandoffOutcome, SWEEP_WORK_LIMIT, TRACK_WORK_LIMIT,
};
use laneflow_static_network::{
    build_shared_network_revision, BoundaryOwner, SharedNetworkBuildLimits,
    SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
};

use crate::snapshot;

/// 道路与车型字节数。其后的字节只描述这次试算，不改变已编译道路。
const NETWORK_BYTES: usize = 33;
/// 同一进程内缓存的已编译道路数。满后整体清空。
const CACHE_CAPACITY: usize = 32;
const NAMESPACE: &str = "fuzz";

const STOP_LINE: u8 = 4;
const SPAWN: u8 = 8;
const CURB: u8 = 16;
const SEAM: u8 = 32;
const FORCE_CLOTHOID: u8 = 64;
const FORCE_ARC: u8 = 128;

const SEGMENT_LENGTHS_M: [f64; 8] = [8., 12., 16., 20., 24., 32., 40., 4.];
const RADII_M: [f64; 8] = [5., 8., 12., 19. / 6., 35., 80., 3., 200.];
const END_CURVATURES: [f64; 8] = [
    1. / 80.,
    -1. / 80.,
    1. / 35.,
    -1. / 35.,
    1. / 12.,
    -1. / 12.,
    1. / 5.,
    1. / 8.,
];
const GRADES: [f64; 5] = [0., 0., 0.03, -0.03, 0.02];
const WIDTHS_M: [f64; 8] = [3.5, 3., 2.5, 4., 5., 2.8, 6., 3.2];
const CUT_GAPS_M: [f64; 8] = [0.001, 0.002, 0.01, 0.05, 0.5, 2., 5., 10.];
const CURB_EDGES_M: [[f64; 2]; 4] = [[0., -0.15], [0.15, 0.], [0.5, -0.5], [0., -0.001]];
const SPEEDS_M_S: [f64; 4] = [1., 0.5, 5., 13.];
const TRAVEL_ENDS_MM: [u64; 4] = [0, 500, 2_000, 8_000];
const TOLERANCES_MM: [u32; 4] = [1, 5, 20, 100];
const ENTRANT_LIMITS: [u32; 4] = [u32::MAX, 256, 8, 0];
/// 前四档保留原有取值；中间档落在扫过、交接与两侧准入已用之后、停止线不够的区间，
/// 用于检查失败路径的累计工作。
const GEOMETRY_LIMITS: [u32; 8] = [u32::MAX, 4_096, 64, 1, 256, 512, 1_024, 2_048];
/// 接缝输入的后轴起点比首边切点再往下游 2 毫米。
/// Fine2Cm 下外扩圆整不再扫到前驱；再多 1 毫米则后继起点离开 0。
const SEAM_REAR_PAST_CUT_MM: u64 = 2;

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn byte(&mut self) -> u8 {
        let value = self.data.get(self.at).copied().unwrap_or(0);
        self.at += 1;
        value
    }
}

trait Why<T> {
    fn why(self) -> Result<T, String>;
}

impl<T, E: std::fmt::Debug> Why<T> for Result<T, E> {
    #[track_caller]
    fn why(self) -> Result<T, String> {
        let line = std::panic::Location::caller().line();
        self.map_err(|error| {
            let text = format!("{error:?}");
            let text = text
                .find("code:")
                .map(|index| text[index..].to_string())
                .unwrap_or(text);
            let text: String = text.chars().take(280).collect();
            format!("handoff.rs:{line}: {text}")
        })
    }
}

impl<T> Why<T> for Option<T> {
    #[track_caller]
    fn why(self) -> Result<T, String> {
        let line = std::panic::Location::caller().line();
        self.ok_or_else(|| format!("handoff.rs:{line}: rejected"))
    }
}

fn p(x: f64, z: f64, y: f64) -> Option<RoadEditingPoint3> {
    RoadEditingPoint3::try_new(x, y, z).ok()
}

fn curve(r: &mut Reader<'_>, flags: u8) -> Result<(RoadEditingCurveProgram, f64), String> {
    let count = 1 + usize::from(r.byte() % 3);
    let mut slots = [[0_u8; 5]; 3];
    for slot in &mut slots {
        for byte in slot.iter_mut() {
            *byte = r.byte();
        }
    }
    let mut segments = Vec::with_capacity(count);
    let mut total = 0.;
    let mut curvature = 0.;
    let mut first_line = false;
    for (index, slot) in slots.iter().take(count).enumerate() {
        let length = SEGMENT_LENGTHS_M[usize::from(slot[1]) % 8] + f64::from(slot[2] >> 3) * 0.01;
        let parameter = slot[3];
        let grade = GRADES[usize::from(slot[4]) % 5];
        let class = if index == 1 && flags & FORCE_CLOTHOID != 0 {
            2
        } else if index == 0 && flags & FORCE_ARC != 0 {
            1
        } else {
            slot[0] % 3
        };
        let smooth = slot[0] & 0x80 == 0;
        let segment = match class {
            0 if index == 0 => {
                first_line = true;
                curvature = 0.;
                RoadEditingCurveSegment::line(p(0., length, grade * length).why()?)
            }
            0 | 1 => {
                let radius = RADII_M[usize::from(parameter) % 8]
                    * if parameter & 0x80 == 0 { 1. } else { -1. };
                let continuous = index > 0 && curvature == 1. / radius;
                curvature = 1. / radius;
                RoadEditingCurveSegment::circular_arc(length, radius, grade)
                    .why()?
                    .with_smooth_entry(smooth && continuous)
            }
            _ => {
                let start = curvature;
                let mut end = END_CURVATURES[usize::from(parameter) % 8];
                if end == start {
                    end = END_CURVATURES[(usize::from(parameter) + 1) % 8];
                }
                curvature = end;
                RoadEditingCurveSegment::clothoid(length, start, end, grade)
                    .why()?
                    .with_smooth_entry(smooth && index > 0)
            }
        };
        total += length;
        segments.push(segment);
    }
    let program = RoadEditingCurveProgram::try_new_with_tangent(
        p(0., 0., 0.).why()?,
        segments,
        (!first_line).then_some([0., 1.]),
    )
    .why()?;
    Ok((program, total))
}

fn lane_reference(key: &str) -> Option<AuthoringLaneReference> {
    AuthoringLaneReference::owner_scoped(vec!["road".into(), "section".into()], key).ok()
}

fn cuts(r: &mut Reader<'_>, total: f64) -> Vec<f64> {
    let count = usize::from(r.byte() % 3);
    let pos = r.byte();
    let gap = CUT_GAPS_M[usize::from(r.byte()) % 8];
    if count == 0 || total <= 0.002 {
        return Vec::new();
    }
    let first = if pos == 0 {
        0.001
    } else {
        (total * f64::from(pos) / 256.).clamp(0.001, total - 0.001)
    };
    let mut stations = vec![first];
    if count >= 2 {
        let second = first + gap;
        if second < total {
            stations.push(second);
        }
    }
    stations
}

fn add_stop(
    module: &mut RoadEditingSourceModuleBuilder,
    entry: &str,
    exit: &str,
) -> Result<(), String> {
    use RoadEditingDeclaration as D;
    let edge = |key: &str| LaneEdgeReference::local(key).why();
    let junction = JunctionReference::local(entry).why()?;
    // 路径所有者是路口下的流向；流向键与出口道键相同，和手写样例一致。
    let movement = MovementReference::owner_scoped(vec![entry.into()], exit).why()?;
    let path =
        ManeuverPathReference::owner_scoped(vec![entry.into(), exit.into()], "path").why()?;
    let gate = ManeuverGateReference::owner_scoped(
        vec![entry.into(), exit.into(), "path".into()],
        "entry",
    )
    .why()?;
    module
        .add_declaration(D::Junction(
            JunctionInput::try_new(entry, vec![edge(entry)?, edge(exit)?], vec![]).why()?,
        ))
        .why()?;
    module
        .add_declaration(D::StopLine(
            StopLineInput::try_new(entry, edge(entry)?).why()?,
        ))
        .why()?;
    for declaration in [
        D::Movement(MovementInput::try_new(exit, junction, entry, exit).why()?),
        D::ManeuverPath(
            ManeuverPathInput::try_new("path", movement, edge(entry)?, vec![], edge(exit)?)
                .why()?,
        ),
        D::ManeuverGate(
            ManeuverGateInput::try_new(
                "entry",
                path,
                0,
                StopLineReference::local(entry).why()?,
                RoadEditingSignalControl::None,
            )
            .why()?,
        ),
    ] {
        module.add_declaration(declaration).why()?;
    }
    let rule = PolicyGateRuleInput::try_new(
        exit,
        gate,
        None,
        GateInterpretation::Uncontrolled,
        GateProhibition::None,
        vec![],
    )
    .why()?;
    module
        .add_declaration(D::RightOfWayPolicySet(
            RightOfWayPolicySetInput::try_new(
                "policy",
                RegulationIdentity::try_new("engineering", "fuzz-1")
                    .why()?
                    .with_source("repository:handoff-fuzz")
                    .why()?,
                vec![],
                vec![],
                vec![],
                vec![rule],
            )
            .why()?,
        ))
        .why()?;
    Ok(())
}

struct Built {
    profiles: Arc<laneflow_static_network::CheckedParticipantProfileSet>,
    network: Arc<SharedNetworkRevision>,
}

type Cache = Mutex<HashMap<[u8; NETWORK_BYTES], Result<Arc<Built>, String>>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prefix(data: &[u8]) -> [u8; NETWORK_BYTES] {
    std::array::from_fn(|index| data.get(index).copied().unwrap_or(0))
}

fn handoff_design() -> NetworkVehicleDesign {
    // 接缝车后悬为零，前伸等于全车长。普通车的前伸只有 3400 mm。
    let mut design = NetworkVehicleDesign::PASSENGER;
    design.default_vehicle.front_mm = 4150;
    design
}

fn build(spec: &[u8], design: NetworkVehicleDesign) -> Result<Built, String> {
    let mut r = Reader::new(spec);
    let flags = r.byte();
    let accuracy = if flags & 1 == 0 {
        GeometryAccuracyProfile::Fine2Cm
    } else {
        GeometryAccuracyProfile::Balanced5Cm
    };
    let direction = if flags & 2 == 0 {
        GeometryDirectionProfile::Smooth1Deg
    } else {
        GeometryDirectionProfile::Balanced2Deg
    };
    let (program, total) = curve(&mut r, flags)?;
    let widths: [[f64; 2]; 2] = std::array::from_fn(|_| {
        [
            WIDTHS_M[usize::from(r.byte()) % 8],
            WIDTHS_M[usize::from(r.byte()) % 8],
        ]
    });
    let min_gap = if r.byte() & 1 == 0 { 0. } else { 2. };
    let mut source_cuts = cuts(&mut r, total);
    let mut target_cuts = cuts(&mut r, total);
    // 接缝输入固定切在 8 米。后轴起点再往下游偏，扫过才只落在后继零点。
    if flags & SEAM != 0 {
        source_cuts = vec![8.];
        target_cuts = vec![8.];
    }
    let curb = [r.byte(), r.byte(), r.byte(), r.byte(), r.byte()];
    let _layout = (curb[2], curb[3], curb[4]);
    if r.at != NETWORK_BYTES {
        return Err(format!("handoff network layout drifted to {}", r.at));
    }

    let limits = CompileProfile::single_network_10k_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        design,
        NAMESPACE,
        "handoff",
        vec![],
        RoadEditingProvenance::direct("handoff fuzz").why()?,
    )
    .why()?;
    let mut module =
        RoadEditingSourceModuleBuilder::new(header, accuracy, direction, &limits).why()?;
    module
        .add_alignment(
            RoadAlignmentInput::try_new(
                "road",
                CanonicalFrameReference::local("frame").why()?,
                program,
            )
            .why()?,
        )
        .why()?;
    use RoadEditingDeclaration as D;
    module
        .add_declaration(D::CanonicalFrame(
            CanonicalFrameInput::try_new("frame").why()?,
        ))
        .why()?;
    let corridor = RoadCorridorReference::local("road").why()?;
    let section = RoadSectionReference::owner_scoped(vec!["road".into()], "section").why()?;
    let lanes = [
        lane_reference("inner").why()?,
        lane_reference("outer").why()?,
    ];
    let mut extents = Vec::with_capacity(2);
    extents.push(BoundaryExtentInput {
        left: BoundaryMemberInput::AuthoringLane(lanes[0].clone()),
        right: BoundaryMemberInput::AuthoringLane(lanes[1].clone()),
        kind: BoundaryExtentKind::Rule,
        local_key: "mark".into(),
        low: BoundaryStation::CorridorEndpoint,
        high: BoundaryStation::CorridorEndpoint,
        payload: Some(BoundaryPayloadInput::CrossingRule {
            directions: 3,
            effect: 1,
        }),
        canvas_selection: None,
    });
    if flags & CURB != 0 && total > 2. {
        let end = |edges: [f64; 2]| CurbEndInput {
            left_offset_meters: edges[0],
            right_offset_meters: edges[1],
            bottom_height_meters: 0.,
            top_height_meters: 0.15,
        };
        extents.push(BoundaryExtentInput {
            left: BoundaryMemberInput::AuthoringLane(lanes[0].clone()),
            right: BoundaryMemberInput::AuthoringLane(lanes[1].clone()),
            kind: BoundaryExtentKind::Obstacle,
            local_key: "curb".into(),
            low: BoundaryStation::Fixed(1.),
            high: BoundaryStation::Fixed(total - 1.),
            payload: Some(BoundaryPayloadInput::Curb {
                low: end(CURB_EDGES_M[usize::from(curb[0]) % 4]),
                high: end(CURB_EDGES_M[usize::from(curb[1]) % 4]),
                parameter_error_meters: 0.01,
            }),
            canvas_selection: None,
        });
    }
    module
        .add_declaration(D::RoadCorridor(
            RoadCorridorInput::try_new(
                "road",
                RoadAlignmentReference::try_new("road").why()?,
                0.,
                RoadEditingStationEnd::AlignmentEnd,
                section.clone(),
                lanes[0].clone(),
                vec![RoadEditingCorridorElement::RoadSection(section.clone())],
            )
            .why()?
            .with_cross_section(CrossSectionCoverage::Complete, vec![]),
        ))
        .why()?;
    module
        .add_declaration(D::RoadSection(
            RoadSectionInput::try_new("section", "motorLane", lanes.to_vec(), corridor)
                .why()?
                .with_boundary_extents(extents),
        ))
        .why()?;
    let mut source_keys = Vec::new();
    for (name, lane_cuts, width) in [
        ("inner", &source_cuts, widths[0]),
        ("outer", &target_cuts, widths[1]),
    ] {
        let keys: Vec<String> = (0..=lane_cuts.len())
            .map(|i| format!("{name}-{i}"))
            .collect();
        let edges = keys
            .iter()
            .map(|key| LaneEdgeReference::local(key).ok())
            .collect::<Option<Vec<_>>>()
            .why()?;
        for (index, key) in keys.iter().enumerate() {
            let next = edges.get(index + 1).cloned().into_iter().collect();
            module
                .add_declaration(D::LaneEdge(
                    LaneEdgeInput::try_new(key, 10., next, None).why()?,
                ))
                .why()?;
        }
        module
            .add_declaration(D::AuthoringLane(
                AuthoringLaneInput::try_new(
                    name,
                    edges[0].clone(),
                    RoadEditingLaneDirection::Forward,
                    LinearWidthProfile::try_new(width[0], width[1]).why()?,
                    None,
                    section.clone(),
                )
                .why()?
                .with_edge_chain(edges, lane_cuts.clone())
                .why()?
                .with_wheel_support(Some(true)),
            ))
            .why()?;
        if name == "inner" {
            source_keys = keys;
        }
    }
    module
        .add_declaration(D::ParticipantClass(
            ParticipantClassInput::try_new("car").why()?,
        ))
        .why()?;
    let authored = laneflow_compiler::profile_set::compile_profile_set(
        NAMESPACE,
        &[laneflow_compiler::VehicleProfileInput {
            vehicle_profile_key: "car",
            participant_class: laneflow_compiler::ParticipantClassReference::local("car"),
            geometry: RoadVehicleGeometryInput::RigidTwoAxle(RigidTwoAxleGeometryInput {
                wheelbase_m: 2.60,
                track_width_m: 1.60,
                reference_height_m: 0.55,
                // 接缝输入后悬为 0，车身不向切点上游伸出。外扩圆整仍可能在前驱留下闭端。
                rear_overhang_m: if flags & SEAM != 0 { 0. } else { 0.75 },
                width_m: 1.90,
                bottom_height_m: 0.,
                top_height_m: 1.50,
                max_steering_angle_rad: 0.6,
                max_steering_rate_rad_s: 0.6,
            }),
            iidm: laneflow_compiler::IidmVehicleProfileInput {
                length_meters: 4.15,
                desired_speed_meters_per_second: 13.,
                min_gap_meters: min_gap,
                time_headway_seconds: 1.2,
                max_acceleration_meters_per_second_squared: 2.,
                comfortable_deceleration_meters_per_second_squared: 3.,
                emergency_deceleration_meters_per_second_squared: 7.,
            },
        }],
        FormatLimits::HARD,
    )
    .why()?;
    let profiles = Arc::new(
        laneflow_static_network::CheckedParticipantProfileSet::read(
            authored.bytes(),
            FormatLimits::HARD,
        )
        .why()?,
    );
    if flags & STOP_LINE != 0 && source_keys.len() >= 2 {
        add_stop(&mut module, &source_keys[0], &source_keys[1])?;
    }
    let source = RoadEditingSourceWriter::new(&limits)
        .write(module.finish().why()?)
        .why()?;
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_road_editing_module(
        RoadEditingModuleInput::try_new("handoff", source.as_bytes(), None).why()?,
    )
    .why()?;
    let output = Compiler::new()
        .compile(unit.build().why()?)
        .map_err(|bundle| {
            bundle
                .diagnostics()
                .iter()
                .take(4)
                .map(|diagnostic| {
                    let payload: String = format!("{:?}", diagnostic.payload())
                        .chars()
                        .take(180)
                        .collect();
                    format!("{:?}: {payload}", diagnostic.code())
                })
                .collect::<Vec<_>>()
                .join(" | ")
        })?;
    let candidate = emit_portable_candidate(
        &output,
        &PortableEmissionProvenance::try_new("laneflow-fuzz-handoff").why()?,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .why()?;
    let checked =
        check_canonical_network_input(candidate.canonical_artifact().bytes(), FormatLimits::HARD)
            .why()?;
    let network = build_shared_network_revision(
        checked,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 << 20, 16 << 20),
        ),
    )
    .why()?;
    Ok(Built { network, profiles })
}

fn built(spec: &[u8; NETWORK_BYTES]) -> Result<Arc<Built>, String> {
    let mut cache = cache().lock().unwrap_or_else(|error| error.into_inner());
    if let Some(found) = cache.get(spec) {
        return found.clone();
    }
    if cache.len() >= CACHE_CAPACITY {
        cache.clear();
    }
    let value = build(spec, handoff_design()).map(Arc::new);
    cache.insert(*spec, value.clone());
    value
}

fn profile(
    profiles: &laneflow_static_network::CheckedParticipantProfileSet,
) -> Option<(VehicleProfileId, VehicleProfileOrdinal)> {
    let raw = derive_canonical_stable_id_v1(EntityKind::VehicleProfile, NAMESPACE, "car").ok()?;
    let id = VehicleProfileId::from_untyped(raw);
    let ordinal = profiles.ordinal(id)?;
    Some((id, ordinal))
}

fn policy(network: &SharedNetworkRevision) -> Option<WorldPolicySelection> {
    let raw =
        derive_canonical_stable_id_v1(EntityKind::RightOfWayPolicySet, NAMESPACE, "policy").ok()?;
    let id = RightOfWayPolicySetId::from_untyped(raw);
    if network.identity().ordinal(id).is_some() {
        return Some(WorldPolicySelection::Pinned(PolicyPin { policy: id }));
    }
    let counts = network.traffic().entity_counts();
    [
        EntityKind::ManeuverGate,
        EntityKind::ConflictZone,
        EntityKind::ParticipantStream,
    ]
    .into_iter()
    .all(|kind| counts.count(kind) == 0)
    .then_some(WorldPolicySelection::NotRequired)
}

fn edge_span(network: &SharedNetworkRevision, edge: LaneEdgeOrdinal) -> Option<[u64; 2]> {
    let mapping = network.station_mapping();
    let end = mapping.edge_end_station_mm(edge)?;
    let start = mapping
        .preceding_lane_edge(edge)
        .and_then(|previous| mapping.edge_end_station_mm(previous))
        .unwrap_or(0);
    (start < end).then_some([start, end])
}

struct Query {
    source_index: usize,
    target_index: usize,
    near_end: bool,
    speed_m_s: f64,
    travel_end_mm: u64,
    tolerance_mm: u32,
    entrant_limit: u32,
    geometry_limit: u32,
    inset: u8,
    progress_byte: u8,
}

fn query(data: &[u8]) -> Query {
    let mut r = Reader::new(data.get(NETWORK_BYTES..).unwrap_or(&[]));
    Query {
        source_index: usize::from(r.byte()),
        target_index: usize::from(r.byte()),
        near_end: r.byte() & 1 != 0,
        speed_m_s: SPEEDS_M_S[usize::from(r.byte()) % 4],
        travel_end_mm: TRAVEL_ENDS_MM[usize::from(r.byte()) % 4],
        tolerance_mm: TOLERANCES_MM[usize::from(r.byte()) % 4],
        entrant_limit: ENTRANT_LIMITS[usize::from(r.byte()) % 4],
        geometry_limit: GEOMETRY_LIMITS[usize::from(r.byte()) % 8],
        inset: r.byte(),
        progress_byte: r.byte(),
    }
}

struct Placement {
    /// 整车投影窗口。覆盖走廊，供车身伸出后轴后仍能求投影。
    station_window: [u64; 2],
    /// 允许前保险杠交接的窗口，必须落在两条边的共同站位内。
    occurrence: [u64; 2],
    rear: [u64; 2],
}

/// 后轴取走廊内部的缓变横移；预期过缝落在该行程的中段。
fn rear_and_band(domain: u64) -> Option<([u64; 2], [u64; 2])> {
    if domain < 3 {
        return None;
    }
    let margin = (domain / 5).clamp(1_000, 8_000);
    let rear = [margin.max(1), domain.saturating_sub(margin)];
    if rear[0] + 2_000 >= rear[1] {
        return None;
    }
    let span = rear[1] - rear[0];
    Some((rear, [rear[0] + span / 4, rear[1] - span / 4]))
}

/// 过缝窗口取预期中段，再收进两条边的共同站位。投影窗口保持整条走廊。
fn place(overlap: [u64; 2], domain: u64, near_end: bool, inset: u8) -> Option<Placement> {
    let (rear, mut band) = rear_and_band(domain)?;
    let shrink = ((band[1] - band[0]) / 4).min(u64::from(inset).saturating_mul(100));
    if band[1] > band[0] + shrink.saturating_mul(2) + 1 {
        band = [band[0] + shrink, band[1] - shrink];
    }
    if near_end {
        let lo = overlap[1]
            .saturating_sub(2_000)
            .max(overlap[0])
            .max(band[0]);
        let hi = overlap[1].min(band[1].max(lo + 1));
        if lo < hi {
            band = [lo, hi];
        }
    }
    let lo = band[0].max(overlap[0]);
    let hi = band[1].min(overlap[1]);
    if lo >= hi {
        return None;
    }
    Some(Placement {
        station_window: [0, domain],
        occurrence: [lo, hi],
        rear,
    })
}

fn covers_crossing(overlap: [u64; 2], domain: u64) -> bool {
    let Some((_, band)) = rear_and_band(domain) else {
        return false;
    };
    overlap[0] <= band[0] && overlap[1] >= band[1]
}

struct Lanes {
    section: RoadSectionOrdinal,
    source: Vec<LaneEdgeOrdinal>,
    target: Vec<LaneEdgeOrdinal>,
    domain_mm: u64,
}

fn lanes(network: &SharedNetworkRevision) -> Option<Lanes> {
    let relations = network.traffic().relations();
    let sections = network
        .traffic()
        .entity_counts()
        .count(EntityKind::RoadSection);
    let section = (0..sections)
        .map(RoadSectionOrdinal::from_raw)
        .find(|section| {
            relations
                .section_lanes(*section)
                .is_some_and(|lanes| lanes.len() == 2)
        })?;
    let pair = relations.section_lanes(section)?;
    let source = relations.authoring_edge_chain(pair[0])?.to_vec();
    let target = relations.authoring_edge_chain(pair[1])?.to_vec();
    let corridor = relations.section_corridor(section)?;
    let domain_mm = network
        .station_mapping()
        .corridor_domain(corridor)?
        .length_mm();
    let linked = |edges: &[LaneEdgeOrdinal]| {
        edges.windows(2).all(|window| {
            network
                .traffic()
                .successors(window[0])
                .is_some_and(|next| next.contains(&window[1]))
        })
    };
    if source.is_empty() || target.is_empty() || !linked(&source) || !linked(&target) {
        return None;
    }
    Some(Lanes {
        section,
        source,
        target,
        domain_mm,
    })
}

struct Attempt {
    binding: BoundRouteHandoff,
    trial: RouteHandoffTrial,
    travel: RangeInclusive<u64>,
}

fn attempt(
    world: &TrafficWorld,
    lanes: &Lanes,
    profile: VehicleProfileId,
    query: &Query,
    seam: bool,
) -> Option<Attempt> {
    let mut order = Vec::with_capacity(lanes.source.len() * lanes.target.len());
    for source in 0..lanes.source.len() {
        for target in 0..lanes.target.len() {
            order.push((source, target));
        }
    }
    let prefer = (
        query.source_index % lanes.source.len(),
        query.target_index % lanes.target.len(),
    );
    order.sort_by_key(|&(source, target)| {
        let overlap = edge_span(&world.revision(), lanes.source[source])
            .zip(edge_span(&world.revision(), lanes.target[target]));
        let covers = overlap.is_some_and(|(left, right)| {
            let lo = left[0].max(right[0]);
            let hi = left[1].min(right[1]);
            lo < hi && covers_crossing([lo, hi], lanes.domain_mm)
        });
        (
            usize::from(!covers),
            usize::from((source, target) != prefer),
        )
    });
    let limits = GeometryWorkLimits {
        tracks: GeometryWorkLimits::STANDARD
            .tracks
            .min(query.geometry_limit),
        sweep: GeometryWorkLimits::STANDARD.sweep.min(query.geometry_limit),
    };
    for (source_index, target_index) in order {
        let revision = world.revision();
        let Some(overlap) = edge_span(&revision, lanes.source[source_index])
            .zip(edge_span(&revision, lanes.target[target_index]))
            .and_then(|(source, target)| {
                let lo = source[0].max(target[0]);
                let hi = source[1].min(target[1]);
                (lo < hi).then_some([lo, hi])
            })
        else {
            continue;
        };
        let Some(mut placement) = place(overlap, lanes.domain_mm, query.near_end, query.inset)
        else {
            continue;
        };
        if seam {
            let cut = revision
                .station_mapping()
                .edge_end_station_mm(lanes.source[0])?;
            let start = cut.saturating_add(SEAM_REAR_PAST_CUT_MM);
            if start >= placement.rear[1] {
                continue;
            }
            placement.rear[0] = start;
        }
        let mut edges = Vec::with_capacity(source_index + 2);
        edges.extend_from_slice(&lanes.source[..=source_index]);
        edges.push(lanes.target[target_index]);
        let occurrence = RouteHandoffOccurrence {
            revision: world.revision().network_revision(),
            source_index: u32::try_from(source_index).ok()?,
            owner: BoundaryOwner::Section(lanes.section),
            left_index: 0,
            stations_mm: placement.occurrence,
        };
        let Ok(binding) = world.bind_route_handoff(&RouteRegisterInput::new(edges), occurrence)
        else {
            continue;
        };
        let trial = RouteHandoffTrial {
            profile,
            station_window_mm: placement.station_window,
            rear_stations_mm: placement.rear,
            speed_m_s: query.speed_m_s,
            limits,
        };
        return Some(Attempt {
            binding,
            trial,
            travel: 0..=query.travel_end_mm,
        });
    }
    None
}

fn spawn(
    world: &mut TrafficWorld,
    lanes: &Lanes,
    profile: VehicleProfileOrdinal,
    seam: bool,
    progress_byte: u8,
) -> bool {
    let Ok(route) = world.register_route(RouteRegisterInput::new(lanes.source.clone())) else {
        return false;
    };
    let length = world
        .traffic()
        .lane_lengths_millimetres()
        .get(lanes.source[0].index())
        .copied()
        .unwrap_or(0);
    if length == 0 {
        return false;
    }
    let progress = if seam {
        length
    } else if progress_byte == 0 {
        length / 2
    } else {
        u32::try_from(u64::from(length) * u64::from(progress_byte) / 255).unwrap_or(length)
    };
    world
        .spawn_vehicle(VehicleSpawnInput::new(profile, route, 0, progress, 0))
        .is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewDigest {
    outcome: HandoffOutcome,
    work: u32,
    side_access_work: u32,
    stop_line_work: u32,
    tracks_work: u32,
    sweep_work: u32,
}

/// 车头恰在当前边末端，后继扫过从零点开始，占用距离为 0。
/// 任一含车头的同边闭区间都足以单独给出占用，这种情况不算跨边特判。
fn cross_edge_occupied(approaches: &RouteHandoffApproaches, world: &TrafficWorld) -> bool {
    let Some(state) = world
        .live_vehicles()
        .first()
        .copied()
        .and_then(|handle| world.vehicle(handle))
    else {
        return false;
    };
    let Some(edges) = world.route_edges(state.route()) else {
        return false;
    };
    let Some(&edge) = edges.get(state.route_edge_index() as usize) else {
        return false;
    };
    let length = world
        .traffic()
        .lane_lengths_millimetres()
        .get(edge.index())
        .copied()
        .unwrap_or(0);
    if length == 0 || state.progress_mm() != length {
        return false;
    }
    let occupied = approaches
        .entrants
        .side_blockers
        .iter()
        .flatten()
        .any(|blocker| {
            blocker.distance_mm == 0 && blocker.reason == RouteHandoffEntrantReason::Occupied
        });
    if !occupied {
        return false;
    }
    let successors = world.traffic().successors(edge);
    let mut successor_zero = false;
    let mut same_edge = false;
    for side in approaches.swept_sides.iter().flatten() {
        for address in side.addresses() {
            if successors.is_some_and(|next| next.contains(&address.edge))
                && address.progress_mm[0] == 0
            {
                successor_zero = true;
            }
            let progress = state.progress_mm();
            if address.edge == edge
                && address.progress_mm[0] <= progress
                && progress <= address.progress_mm[1]
            {
                same_edge = true;
            }
        }
    }
    successor_zero && !same_edge
}

fn digest(
    result: Result<RouteHandoffPreview<'_>, RouteHandoffTrialError>,
) -> Result<PreviewDigest, RouteHandoffTrialError> {
    let preview = result?;
    Ok(PreviewDigest {
        outcome: preview.report.outcome,
        work: preview.report.work,
        side_access_work: preview.side_access_work,
        stop_line_work: preview.stop_line_work,
        tracks_work: preview
            .report
            .geometry
            .map(|geometry| geometry.tracks.work)
            .unwrap_or(0),
        sweep_work: preview
            .report
            .geometry
            .map(|geometry| geometry.sweep.work)
            .unwrap_or(0),
    })
}

fn caps(limits: GeometryWorkLimits) -> (u32, u32) {
    (
        limits.tracks.min(TRACK_WORK_LIMIT),
        limits.sweep.min(SWEEP_WORK_LIMIT),
    )
}

fn within_budget(values: [u32; 4], cap: u32) -> bool {
    values
        .into_iter()
        .try_fold(0_u32, |sum, value| sum.checked_add(value))
        .is_some_and(|sum| sum <= cap)
}

/// 试算前后须逐字节相同的已提交状态：完整快照编码覆盖车辆进度、速度、路线内容与
/// 路线表，世界绑定覆盖代际与命令／事件游标。
#[derive(Debug, PartialEq)]
struct Observed {
    command: u64,
    event: u64,
    binding: WorldBinding,
    snapshot: Result<Vec<u8>, String>,
    vehicles: usize,
}

fn observed(world: &TrafficWorld) -> Observed {
    Observed {
        command: world.command_cursor(),
        event: world.event_cursor(),
        binding: world.world_binding(),
        snapshot: world
            .capture_snapshot()
            .map(|snapshot| encode_lfrs(&snapshot))
            .map_err(|error| error.to_string()),
        vehicles: world.live_vehicles().len(),
    }
}

fn kind_of(result: &Result<RouteHandoffApproaches, RouteHandoffApproachError>) -> String {
    match result {
        Ok(approaches) => {
            let blockers = approaches.entrants.side_blockers;
            let occupied = blockers
                .iter()
                .flatten()
                .any(|item| item.reason == RouteHandoffEntrantReason::Occupied);
            let cannot_stop = blockers
                .iter()
                .flatten()
                .any(|item| matches!(item.reason, RouteHandoffEntrantReason::CannotStop { .. }));
            if occupied {
                "Located/occupied".to_string()
            } else if cannot_stop {
                "Located/cannot-stop".to_string()
            } else {
                "Located/clear".to_string()
            }
        }
        Err(RouteHandoffApproachError::Trial(RouteHandoffTrialError::StopLineUnproven {
            ..
        })) => "trial:stop-line".to_string(),
        Err(RouteHandoffApproachError::Trial(RouteHandoffTrialError::SideAccessUnproven {
            ..
        })) => "trial:side-access".to_string(),
        Err(RouteHandoffApproachError::Trial(error)) => format!("trial:{error:?}"),
        Err(RouteHandoffApproachError::Unlocated(HandoffOutcome::OutsideWindow { .. })) => {
            "unlocated:outside-window".to_string()
        }
        Err(RouteHandoffApproachError::Unlocated(HandoffOutcome::GeometryRejected)) => {
            "unlocated:geometry-rejected".to_string()
        }
        Err(RouteHandoffApproachError::Unlocated(HandoffOutcome::Unproven { reason, .. })) => {
            format!("unlocated:{reason:?}")
        }
        Err(RouteHandoffApproachError::Unlocated(_)) => "unlocated:located".to_string(),
        Err(RouteHandoffApproachError::InvalidTravelRange) => "invalid-travel".to_string(),
        Err(RouteHandoffApproachError::Travel { reason, .. }) => format!("travel:{reason:?}"),
        Err(RouteHandoffApproachError::Sweep { reason, .. }) => format!("sweep:{reason:?}"),
        Err(RouteHandoffApproachError::Entrants(error)) => format!("entrants:{error:?}"),
    }
}

fn assert_preview(
    digest: &Result<PreviewDigest, RouteHandoffTrialError>,
    trial: &RouteHandoffTrial,
    occurrence: [u64; 2],
) {
    let (tracks, sweep) = caps(trial.limits);
    match digest {
        Ok(preview) => {
            assert!(
                preview.tracks_work <= tracks,
                "track work {} exceeds {tracks}",
                preview.tracks_work
            );
            assert!(
                within_budget(
                    [
                        preview.sweep_work,
                        preview.work,
                        preview.side_access_work,
                        preview.stop_line_work,
                    ],
                    sweep,
                ),
                "sweep budget exceeded or wrapped: {preview:?} cap {sweep}"
            );
            if let HandoffOutcome::Located { stations_mm, .. } = preview.outcome {
                let [lo, hi] = occurrence;
                assert!(
                    stations_mm[0] >= lo
                        && stations_mm[1] <= hi
                        && stations_mm[0] <= stations_mm[1],
                    "located stations {stations_mm:?} outside occurrence [{lo}, {hi}]"
                );
                assert_eq!(
                    preview.side_access_work, 2,
                    "located handoff skipped a side"
                );
            }
        }
        Err(RouteHandoffTrialError::StopLineUnproven { work, .. }) => {
            assert!(*work <= sweep, "stop-line work {work} exceeds {sweep}");
        }
        Err(_) => {}
    }
}

/// 停止线失败只报告本段工作；补上之前已完成阶段的用量后，合计仍须在扫过预算内。
/// 停止线之前的扫过、交接和两侧准入都已在原预算内完成，按固定顺序计数，
/// 以标准上限重跑得到的这几段工作与原试算相同。重跑若仍停在停止线，前段用量
/// 无从读取，本项不作判断。
fn assert_stop_line_cumulative(
    world: &TrafficWorld,
    prepared: &Attempt,
    first: &Result<PreviewDigest, RouteHandoffTrialError>,
) {
    let Err(RouteHandoffTrialError::StopLineUnproven { work, .. }) = first else {
        return;
    };
    let (_, sweep) = caps(prepared.trial.limits);
    let mut wide = prepared.trial;
    wide.limits.sweep = SWEEP_WORK_LIMIT;
    let Ok(full) = digest(world.preview_route_handoff(&prepared.binding, &wide)) else {
        return;
    };
    assert!(
        within_budget(
            [full.sweep_work, full.work, full.side_access_work, *work],
            sweep
        ),
        "stop-line failure over budget: earlier {} + {} + {}, stop line {work}, cap {sweep}",
        full.sweep_work,
        full.work,
        full.side_access_work
    );
}

fn assert_consistent(
    preview: &Result<PreviewDigest, RouteHandoffTrialError>,
    approaches: &Result<RouteHandoffApproaches, RouteHandoffApproachError>,
) {
    match (preview, approaches) {
        (Ok(preview), Ok(_)) => assert!(
            matches!(preview.outcome, HandoffOutcome::Located { .. }),
            "approaches returned a sweep without a located trial: {:?}",
            preview.outcome
        ),
        (Err(preview), Err(RouteHandoffApproachError::Trial(approaches))) => {
            assert_eq!(preview, approaches, "repeated trial changed its error");
        }
        (Ok(preview), Err(RouteHandoffApproachError::Unlocated(outcome))) => {
            assert!(
                !matches!(outcome, HandoffOutcome::Located { .. }),
                "unlocated result carried a located crossing"
            );
            assert_eq!(preview.outcome, *outcome, "unlocated outcome drifted");
        }
        (Ok(preview), Err(error)) => {
            assert!(
                matches!(preview.outcome, HandoffOutcome::Located { .. }),
                "later approach error without a located trial: {:?}",
                preview.outcome
            );
            assert!(
                matches!(
                    error,
                    RouteHandoffApproachError::InvalidTravelRange
                        | RouteHandoffApproachError::Travel { .. }
                        | RouteHandoffApproachError::Sweep { .. }
                        | RouteHandoffApproachError::Entrants(_)
                ),
                "located trial paired with a repeated trial error: {error:?}"
            );
        }
        (Err(error), other) => panic!("approaches diverged from trial {error:?}: {other:?}"),
    }
}

fn assert_approaches(
    approaches: &RouteHandoffApproaches,
    trial: &RouteHandoffTrial,
    entrant_limit: u32,
    vehicles: usize,
) {
    let (tracks, sweep) = caps(trial.limits);
    assert!(
        approaches.travel_work > 0 && approaches.travel_work <= tracks,
        "travel lookup did no bounded work: {} cap {tracks}",
        approaches.travel_work
    );
    assert!(
        approaches.sweep_work <= sweep,
        "sweep work {} exceeds {sweep}",
        approaches.sweep_work
    );
    assert!(
        approaches.entrants.work <= entrant_limit,
        "entrant work {} exceeds {entrant_limit}",
        approaches.entrants.work
    );
    let touched = approaches
        .swept_sides
        .iter()
        .flatten()
        .any(|side| side.addresses().next().is_some());
    if vehicles > 0 && touched {
        assert!(
            approaches.entrants.work > 0,
            "committed vehicle was not visited"
        );
    }
    for blocker in approaches.entrants.side_blockers.into_iter().flatten() {
        match blocker.reason {
            RouteHandoffEntrantReason::Occupied => {
                assert_eq!(
                    blocker.distance_mm, 0,
                    "occupied entrant has a positive distance"
                );
            }
            RouteHandoffEntrantReason::CannotStop {
                required_mm: Some(required),
                ..
            } => assert!(
                u64::from(blocker.distance_mm) < required,
                "cannot-stop distance {} is not inside {required}",
                blocker.distance_mm
            ),
            RouteHandoffEntrantReason::CannotStop {
                required_mm: None, ..
            } => {}
        }
    }
}

fn assert_approach_error(
    error: &RouteHandoffApproachError,
    trial: &RouteHandoffTrial,
    entrant_limit: u32,
) {
    let (tracks, sweep) = caps(trial.limits);
    match error {
        RouteHandoffApproachError::Travel { work, .. } => {
            assert!(*work <= tracks, "travel work {work} exceeds {tracks}");
        }
        RouteHandoffApproachError::Sweep { work, .. } => {
            assert!(*work <= sweep, "sweep work {work} exceeds {sweep}");
        }
        RouteHandoffApproachError::Entrants(entrant) => {
            let work = match entrant {
                RouteHandoffEntrantError::Budget { work }
                | RouteHandoffEntrantError::Invariant { work } => *work,
            };
            assert!(
                work <= entrant_limit,
                "entrant work {work} exceeds {entrant_limit}"
            );
        }
        _ => {}
    }
}

fn evaluate(data: &[u8]) -> Result<String, String> {
    let spec = prefix(data);
    let built = built(&spec)?;
    evaluate_on(data, &built, spec[0])
}

fn evaluate_on(data: &[u8], built: &Built, flags: u8) -> Result<String, String> {
    let (profile_id, profile_ordinal) = profile(&built.profiles).ok_or("profile")?;
    let lanes = lanes(&built.network).ok_or("lanes")?;
    let policy = policy(&built.network).ok_or("policy")?;
    let mut world = TrafficWorld::install(WorldInstallInput {
        profiles: Arc::clone(&built.profiles),
        revision: Arc::clone(&built.network),
        config: snapshot::config(),
        execution: snapshot::execution(),
        source: snapshot::published(&built.network),
        world_id: WorldId::new(1_612),
        policy_selection: policy,
    })
    .map_err(|error| format!("install:{error}"))?;
    let query = query(data);
    if flags & SPAWN != 0
        && !spawn(
            &mut world,
            &lanes,
            profile_ordinal,
            flags & SEAM != 0,
            query.progress_byte,
        )
    {
        return Err("spawn".into());
    }
    let prepared = attempt(&world, &lanes, profile_id, &query, flags & SEAM != 0).ok_or("bind")?;
    let tolerance = std::num::NonZeroU32::new(query.tolerance_mm).ok_or("tolerance")?;
    let before = observed(&world);
    let first = digest(world.preview_route_handoff(&prepared.binding, &prepared.trial));
    let second = digest(world.preview_route_handoff(&prepared.binding, &prepared.trial));
    assert_eq!(first, second, "repeated handoff trial changed");
    let occurrence = prepared
        .binding
        .windows()
        .first()
        .map(|window| window.1.window().stations_mm)
        .unwrap_or(prepared.trial.station_window_mm);
    assert_preview(&first, &prepared.trial, occurrence);
    assert_stop_line_cumulative(&world, &prepared, &first);
    let approaches = world.preview_route_handoff_approaches(
        &prepared.binding,
        prepared.trial_source(),
        &prepared.trial,
        prepared.travel.clone(),
        tolerance,
        query.entrant_limit,
    );
    let repeated = world.preview_route_handoff_approaches(
        &prepared.binding,
        prepared.trial_source(),
        &prepared.trial,
        prepared.travel,
        tolerance,
        query.entrant_limit,
    );
    assert_eq!(approaches, repeated, "repeated approach check changed");
    assert_consistent(&first, &approaches);
    match &approaches {
        Ok(item) => assert_approaches(item, &prepared.trial, query.entrant_limit, before.vehicles),
        Err(error) => assert_approach_error(error, &prepared.trial, query.entrant_limit),
    }
    let after = observed(&world);
    assert_eq!(before, after, "handoff trial changed committed world state");
    let mut kind = kind_of(&approaches);
    if approaches
        .as_ref()
        .is_ok_and(|approaches| cross_edge_occupied(approaches, &world))
    {
        kind = "Located/occupied-seam".to_string();
    }
    if approaches.is_ok() {
        let source_edge = prepared
            .binding
            .windows()
            .first()
            .map(|window| window.1.window().edges[0]);
        let revision = world.revision();
        let relations = revision.traffic().relations();
        let saw_stop = source_edge.is_some_and(|edge| {
            relations.stop_line_for_edge(edge).is_some()
                || revision
                    .station_mapping()
                    .preceding_lane_edge(edge)
                    .is_some_and(|previous| relations.stop_line_for_edge(previous).is_some())
        });
        let stop_work = first
            .as_ref()
            .map(|preview| preview.stop_line_work)
            .unwrap_or(0);
        if saw_stop && stop_work > 0 {
            kind.push_str("|stop");
        }
    }
    Ok(kind)
}

impl Attempt {
    fn trial_source(&self) -> u32 {
        self.binding
            .windows()
            .first()
            .map(|window| window.0)
            .unwrap_or(0)
    }
}
/// 一次路线交接 fuzz 输入。拒绝的编制不触发断言。
pub fn check_route_handoff(data: &[u8]) {
    let _ = evaluate(data);
}

/// 已登记种子必须进入生产试算。编制失败时 panic，不能静默变成拒绝语料。
#[cfg(test)]
pub(crate) fn assert_seed_reaches(bytes: &[u8]) {
    evaluate(bytes).unwrap_or_else(|reason| panic!("seed rejected: {reason}"));
}

pub(crate) fn seeds() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    let mut straight = vec![0; NETWORK_BYTES + 9];
    // 40 米直线，单边全走廊交接。
    straight[3] = 6;
    let mut spiral = straight.clone();
    // 16 米直线、24 米回旋线（终点曲率 1/80）与半径 35 米的圆弧。
    spiral[1] = 2;
    spiral[2..17].copy_from_slice(&[0, 2, 0, 0, 0, 2, 4, 0, 0, 0, 1, 2, 0, 4, 0]);
    let mut short = straight.clone();
    // 10 米处再切 0.5 米。更短的切开会被规范折线判为退化段而在编制阶段拒绝。
    short[22] = 2;
    short[23] = 64;
    short[24] = 4;
    short[25] = 2;
    short[26] = 64;
    short[27] = 4;
    let mut curb = straight.clone();
    // 两端偏移不同的路缘，覆盖分界线中段。
    curb[0] = CURB;
    curb[28] = 0;
    curb[29] = 2;
    let mut stop = straight.clone();
    // 源车道在约 38 米切开，停止线在这条长边的末端。交接窗口在切点之前。
    stop[0] = STOP_LINE;
    stop[22] = 1;
    stop[23] = 243;
    let mut occupied = straight.clone();
    // 车头约在 9 米，落入直线种子源侧扫过的进度区间。
    occupied[0] = SPAWN;
    occupied.resize(NETWORK_BYTES + 10, 0);
    occupied[NETWORK_BYTES + 9] = 57;
    let mut seam = straight.clone();
    // SEAM 把两侧都切在 8 米。后轴起点再往下游偏，车头停在首边末端。
    seam[0] = SPAWN | SEAM;
    seam[NETWORK_BYTES] = 1;
    seam[NETWORK_BYTES + 1] = 1;
    vec![
        ("route_handoff", "straight", straight),
        ("route_handoff", "spiral", spiral),
        ("route_handoff", "short", short),
        ("route_handoff", "curb", curb),
        ("route_handoff", "stop", stop),
        ("route_handoff", "occupied", occupied),
        ("route_handoff", "seam", seam),
    ]
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seam_one_millimetre_over_the_front_limit_cannot_spawn() {
        let (_, _, bytes) = seeds().into_iter().find(|s| s.1 == "seam").unwrap();
        let spec = prefix(&bytes);
        let mut design = handoff_design();
        design.default_vehicle.front_mm -= 1;
        let network = build(&spec, design).unwrap();
        assert_eq!(evaluate_on(&bytes, &network, spec[0]).unwrap_err(), "spawn");
    }

    #[test]
    fn seeds_reach_their_intended_outcomes() {
        let expected = [
            ("straight", "Located/clear"),
            ("spiral", "unlocated:geometry-rejected"),
            ("short", "Located/clear"),
            ("curb", "Located/clear"),
            ("stop", "Located/clear|stop"),
            ("occupied", "Located/occupied"),
            ("seam", "Located/occupied-seam"),
        ];
        let seeds = seeds();
        assert_eq!(seeds.len(), expected.len());
        for ((_, name, bytes), (want_name, want)) in seeds.iter().zip(expected) {
            assert_eq!(*name, want_name);
            let kind = evaluate(bytes).unwrap_or_else(|reason| panic!("{name}: {reason}"));
            assert_eq!(kind, want, "seed {name}");
        }
    }

    fn located_digest() -> PreviewDigest {
        let address = laneflow_static_network::StationAddress {
            edge: LaneEdgeOrdinal::from_raw(0),
            progress_mm: [0, 1],
        };
        PreviewDigest {
            outcome: HandoffOutcome::Located {
                stations_mm: [14_000, 14_001],
                trace_range_mm: [0, 1],
                addresses: [address, address],
            },
            work: 1,
            side_access_work: 2,
            stop_line_work: 0,
            tracks_work: 1,
            sweep_work: 1,
        }
    }

    #[test]
    fn located_trial_rejects_a_repeated_trial_error() {
        let digest = located_digest();
        let error = RouteHandoffApproachError::Trial(RouteHandoffTrialError::StopLineUnproven {
            edge: LaneEdgeOrdinal::from_raw(0),
            reason: None,
            work: 1,
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_consistent(&Ok(digest), &Err(error));
        }));
        assert!(
            result.is_err(),
            "located trial accepted a repeated trial error"
        );
    }

    #[test]
    fn located_trial_accepts_a_later_travel_error() {
        assert_consistent(
            &Ok(located_digest()),
            &Err(RouteHandoffApproachError::InvalidTravelRange),
        );
    }
}
