//! #1612 的车身几何退化输入：有界整数先编制一段道路，再查询同一修订上的四轮路幅、
//! 转向、跨越规则和整车实体净空。
//!
//! 道路与查询都只从输入字节按固定表选取，字节不足时取零，任何长度都不按输入分配。
//! 编制、编译或建图拒绝的输入直接结束，不作为发现；查询结果必须满足下列不变量，
//! 依据均为 `docs/design/cross-section-stationing-and-lateral-geometry.md` 的现行条款：
//!
//! 1. 同一修订、候选与预算重复查询，裁决、已证前缀、未检范围和工作计数完全相同（§6.2）。
//! 2. 已证结论覆盖整条候选，见证与未证区间落在候选内，工作不超过所给预算；
//!    带未检范围返回时预算恰已用完（§6.2）。
//! 3. 恰好在限额内完成可用：以实际工作数为预算得到同一结果；全程已证的结论在少一项
//!    预算时只能返回预算耗尽的未证（§6.2）。
//! 4. 全程已证覆盖或无接触时，已做对照的子段不得被证实越出路幅、转向不可行、接触实体
//!    或触犯禁跨规则（§5 的三类结论互斥，§6.1）。世界直线按同一朝向截取，允许零长度
//!    单姿态。等偏移走廊只截取正长度站位，单姿态用沿原轨迹的 1 毫米子段，以保留曲率
//!    与转向；生产入口拒绝起止站位相同的走廊。两端偏移不同的横移不截短、也不重算横移
//!    曲线，因此整段跳过。参照查询返回 `InvalidInput` 或 `Binding` 时 harness 失败。
//! 5. 直线候选的车体参考姿态包络包含后轴中点的实际水平位置（§4.2 第 4 步）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use laneflow_compiler::road_editing::*;
use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, Compiler, GeometryAccuracyProfile,
    GeometryDirectionProfile, PortableDiffBase, PortableEmissionProvenance,
    emit_portable_candidate,
};
use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_static_contract::RoadCorridorOrdinal;
use laneflow_static_network::vehicle::{
    AxleDimensions, BodyEnvelope, CorridorTrace, Failure, GeometryReport, GeometryWorkLimits,
    RearAxleLine, RearAxleTrace, SWEEP_WORK_LIMIT, SteeringLimits, SweepOutcome, TRACK_WORK_LIMIT,
    TrackOutcome, TrackQuery,
};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
};

/// 道路描述固定占用的字节数；其后的字节描述查询。
const NETWORK_BYTES: usize = 46;
/// 同一进程内缓存的已编译道路数。满后整体清空，不影响单个输入的结果。
const CACHE_CAPACITY: usize = 32;
/// 自算后轴水平位置与生产区间比较时允许的浮点误差，单位米。
const POSITION_SLACK_M: f64 = 1e-9;

const SEGMENT_LENGTHS_M: [f64; 8] = [0.5, 1., 2., 4., 8., 16., 24., 40.];
const RADII_M: [f64; 8] = [3., 5., 8., 12., 19. / 6., 35., 80., 200.];
const END_CURVATURES: [f64; 8] = [
    0.,
    1. / 80.,
    -1. / 80.,
    1. / 35.,
    -1. / 35.,
    1. / 12.,
    -1. / 12.,
    1. / 5.,
];
const GRADES: [f64; 5] = [0., 0., 0.03, -0.03, 40. / 399.];
const WIDTHS_M: [f64; 8] = [2.5, 3., 3.5, 19. / 6., 4., 5., 8., 2.];
const CUT_GAPS_M: [f64; 8] = [0.001, 0.002, 0.01, 0.05, 0.5, 2., 5., 10.];
const RAIL_OFFSETS_M: [f64; 8] = [0., 0.5, -0.5, 1.75, -1.75, 0.95, -0.95, 3.5];
const RAIL_LENGTHS_M: [f64; 4] = [0.5, 2., 5., 10.];
const RAIL_RADII_M: [f64; 4] = [0.05, 0.15, 0.5, 0.001];
const HEIGHTS_M: [[f64; 2]; 4] = [[0.3, 0.85], [0., 1.5], [3.3, 3.85], [0., 0.15]];
const PARAMETER_ERRORS_M: [f64; 4] = [0.0005, 0.01, 0.000_001, 0.05];
const CURB_EDGES_M: [[f64; 2]; 4] = [[0., -0.15], [0.15, 0.], [0.5, -0.5], [0., -0.001]];
/// 轴距、半轮距、参考高度。
const AXLES: [[f64; 3]; 4] = [
    [2.6, 0.8, 0.55],
    [1., 0.3, 0.3],
    [6., 1.25, 0.8],
    [2.6, 0.8, 0.],
];
const OVERHANGS_M: [f64; 4] = [0., 0.75, 2., 0.001];
const FRONT_EXTRA_M: [f64; 4] = [0., 0.8, 1.5, 0.001];
const SIDE_EXTRA_M: [f64; 4] = [0., 0.15, 0.5, 0.001];
const STEERING_ANGLES: [f64; 4] = [0.6, 0.3, 1.2, 0.];
const STEERING_RATES: [f64; 4] = [0.6, 0.02, 5., 0.0001];
const SPEEDS_M_S: [f64; 4] = [5., 0.5, 19., 40.];
const SPANS_MM: [u64; 8] = [0, 1, 2, 1_000, 5_000, 15_000, 40_000, u64::MAX];
const WINDOW_MARGINS_MM: [u64; 4] = [0, 1, 1_000, 5_000];
const HEADINGS_RAD: [f64; 8] = [0., 0.2, -0.2, 0.05, -0.05, std::f64::consts::PI, 1.5, -1.5];

/// 按固定表读取的输入字节；越过末尾时读零，保证任意前缀都有确定解释。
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

    fn pick<T: Copy, const N: usize>(&mut self, values: &[T; N]) -> T {
        values[usize::from(self.byte()) % N]
    }

    fn unit(&mut self) -> f64 {
        f64::from(self.byte()) / 255.
    }

    fn signed_mm(&mut self) -> f64 {
        f64::from(self.byte() as i8) / 1_000.
    }
}

/// 一段道路解码后的几何概要，供查询选取有意义的偏移与站位。
#[derive(Clone, Copy)]
struct Road {
    /// 第一段是否为沿 +z 的直线及其长度；直线候选只在这一段上有路面。
    first_line_m: Option<f64>,
    /// 内侧（参考）与外侧车道在起点的宽度。
    widths_m: [f64; 2],
}

struct Built {
    network: Arc<SharedNetworkRevision>,
    road: Road,
}

/// 道路描述字节到编译结果的缓存；拒绝也缓存，避免同一道路重复编译。
type Cache = Mutex<HashMap<Vec<u8>, Option<Arc<Built>>>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn p(x: f64, z: f64, y: f64) -> Option<RoadEditingPoint3> {
    RoadEditingPoint3::try_new(x, y, z).ok()
}

fn curve(r: &mut Reader<'_>) -> Result<(RoadEditingCurveProgram, f64, Option<f64>), String> {
    let count = 1 + usize::from(r.byte() % 3);
    let mut segments = Vec::with_capacity(count);
    let mut total = 0.;
    let mut curvature = 0.;
    let mut first_line = None;
    for index in 0..count {
        let kind = r.byte();
        let length = r.pick(&SEGMENT_LENGTHS_M) + f64::from(r.byte() >> 3) * 0.01;
        let parameter = r.byte();
        let grade = r.pick(&GRADES);
        let smooth = kind & 0x80 == 0;
        let segment = match kind % 3 {
            // 直线只放在首段：其后的终点需要积分前段曲线才能保持切向连续。
            0 if index == 0 => {
                first_line = Some(length);
                curvature = 0.;
                RoadEditingCurveSegment::line(p(0., length, grade * length).why()?)
            }
            0 | 1 => {
                let radius = RADII_M[usize::from(parameter) % 8]
                    * if parameter & 0x80 == 0 { 1. } else { -1. };
                // 平顺接入要求曲率连续；只在入口曲率恰好相同时声明。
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
        // 原生首段须显式给出初始切向，直线首段不得多给。
        first_line.is_none().then_some([0., 1.]),
    )
    .why()?;
    Ok((program, total, first_line))
}

fn lane_reference(key: &str) -> Option<AuthoringLaneReference> {
    AuthoringLaneReference::owner_scoped(vec!["road".into(), "section".into()], key).ok()
}

fn station(r: &mut Reader<'_>, total: f64) -> BoundaryStation {
    match r.byte() {
        0..=31 => BoundaryStation::CorridorEndpoint,
        value => BoundaryStation::Fixed(total * f64::from(value) / 256.),
    }
}

fn extents(r: &mut Reader<'_>, total: f64) -> Option<Vec<BoundaryExtentInput>> {
    let mut extents = Vec::new();
    for index in 0..3 {
        let kind = r.byte();
        let low = station(r, total);
        let span = r.byte();
        let a = r.byte();
        let b = r.byte();
        let c = r.byte();
        let (kind, payload, low, high) = match kind % 5 {
            0 => continue,
            1 | 4 => {
                let high = match low {
                    BoundaryStation::CorridorEndpoint => BoundaryStation::CorridorEndpoint,
                    BoundaryStation::Fixed(s) => {
                        // 零宽度会被预检拒绝。至少占一个采样档，并截在走廊终点内。
                        let delta = total * f64::from(span.max(1)) / 256.;
                        BoundaryStation::Fixed((s + delta).min(total))
                    }
                };
                let payload = BoundaryPayloadInput::CrossingRule {
                    directions: 1 + a % 3,
                    effect: 1 + b % 2,
                };
                (BoundaryExtentKind::Rule, payload, low, high)
            }
            2 => {
                let length = RAIL_LENGTHS_M[usize::from(span) % 4];
                let start = match low {
                    BoundaryStation::Fixed(s) => s,
                    BoundaryStation::CorridorEndpoint => 0.,
                };
                let [bottom, top] = HEIGHTS_M[usize::from(c) % 4];
                let payload = BoundaryPayloadInput::Guardrail {
                    anchor_role: 1 + a % 2,
                    lateral_offset_meters: RAIL_OFFSETS_M[usize::from(b) % 8],
                    horizontal_length_meters: length,
                    radius_meters: RAIL_RADII_M[usize::from(b >> 3) % 4],
                    bottom_height_meters: bottom,
                    top_height_meters: top,
                    parameter_error_meters: PARAMETER_ERRORS_M[usize::from(c >> 2) % 4],
                };
                (
                    BoundaryExtentKind::Obstacle,
                    payload,
                    BoundaryStation::Fixed(start),
                    // 端点必须落在走廊里程内；轴线长度仍按原表，不随端点截断。
                    BoundaryStation::Fixed((start + length).min(total)),
                )
            }
            _ => {
                let end = |edges: [f64; 2], heights: [f64; 2]| CurbEndInput {
                    left_offset_meters: edges[0],
                    right_offset_meters: edges[1],
                    bottom_height_meters: heights[0],
                    top_height_meters: heights[1],
                };
                let high = match low {
                    BoundaryStation::CorridorEndpoint => BoundaryStation::CorridorEndpoint,
                    BoundaryStation::Fixed(s) => BoundaryStation::Fixed(
                        (s + 0.001 + total * f64::from(span) / 256.).min(total),
                    ),
                };
                let payload = BoundaryPayloadInput::Curb {
                    low: end(
                        CURB_EDGES_M[usize::from(a) % 4],
                        HEIGHTS_M[usize::from(c) % 4],
                    ),
                    high: end(
                        CURB_EDGES_M[usize::from(b) % 4],
                        HEIGHTS_M[usize::from(c >> 2) % 4],
                    ),
                    parameter_error_meters: PARAMETER_ERRORS_M[usize::from(c >> 4) % 4],
                };
                (BoundaryExtentKind::Obstacle, payload, low, high)
            }
        };
        extents.push(BoundaryExtentInput {
            left: BoundaryMemberInput::AuthoringLane(lane_reference("inner")?),
            right: BoundaryMemberInput::AuthoringLane(lane_reference("outer")?),
            kind,
            local_key: format!("e{index}").into(),
            low,
            high,
            payload: Some(payload),
            canvas_selection: None,
        });
    }
    Some(extents)
}

/// 编制链上的拒绝原因，附调用处源码行，供种子失效时定位。
trait Why<T> {
    fn why(self) -> Result<T, String>;
}

impl<T, E: std::fmt::Debug> Why<T> for Result<T, E> {
    #[track_caller]
    fn why(self) -> Result<T, String> {
        let line = std::panic::Location::caller().line();
        self.map_err(|e| format!("geometry.rs:{line}: {e:?}"))
    }
}

impl<T> Why<T> for Option<T> {
    #[track_caller]
    fn why(self) -> Result<T, String> {
        let line = std::panic::Location::caller().line();
        self.ok_or_else(|| format!("geometry.rs:{line}: rejected"))
    }
}

/// 一条车道的内部切点。第二切点必须严格落在走廊内部，否则只保留第一刀。
fn lane_cuts(r: &mut Reader<'_>, total: f64) -> Vec<f64> {
    let count = r.byte() % 3;
    let first = total * f64::from(r.byte().max(1)) / 256.;
    let gap = r.pick(&CUT_GAPS_M);
    let second = first + gap;
    match count {
        0 => Vec::new(),
        1 => vec![first],
        _ if second < total => vec![first, second],
        _ => vec![first],
    }
}

/// 按固定 46 字节编制一条两车道完整横断面道路；任一编制、编译或建图拒绝都返回所在源码行及原因。
fn build(spec: &[u8]) -> Result<Built, String> {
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
    let (program, total, first_line) = curve(&mut r)?;
    // 未用到的段描述也占位（每段 5 字节），使道路之后的字节位置固定。
    r.at = 17;
    let widths: [[f64; 2]; 2] = std::array::from_fn(|_| [r.pick(&WIDTHS_M), r.pick(&WIDTHS_M)]);
    let support = r.byte();
    let cuts: [Vec<f64>; 2] = std::array::from_fn(|_| lane_cuts(&mut r, total));
    r.at = 28;
    let extents = extents(&mut r, total).why()?;

    let limits = CompileProfile::single_network_10k_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        laneflow_compiler::road_editing::NetworkVehicleDesign::PASSENGER,
        "fuzz",
        "geometry",
        vec![],
        RoadEditingProvenance::direct("geometry fuzz").why()?,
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
    for (n, lane) in ["inner", "outer"].into_iter().enumerate() {
        let keys: Vec<String> = (0..=cuts[n].len()).map(|i| format!("{lane}-{i}")).collect();
        let edges = keys
            .iter()
            .map(|k| LaneEdgeReference::local(k).ok())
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
                    lane,
                    edges[0].clone(),
                    RoadEditingLaneDirection::Forward,
                    LinearWidthProfile::try_new(widths[n][0], widths[n][1]).why()?,
                    None,
                    section.clone(),
                )
                .why()?
                .with_edge_chain(edges, cuts[n].clone())
                .why()?
                .with_wheel_support(Some((support >> n) & 1 == 0 || support < 192)),
            ))
            .why()?;
    }
    let source = RoadEditingSourceWriter::new(&limits)
        .write(module.finish().why()?)
        .why()?;
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_road_editing_module(
        RoadEditingModuleInput::try_new("geometry", source.as_bytes(), None).why()?,
    )
    .why()?;
    let output = Compiler::new().compile(unit.build().why()?).why()?;
    let candidate = emit_portable_candidate(
        &output,
        &PortableEmissionProvenance::try_new("laneflow-fuzz-geometry").why()?,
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
    Ok(Built {
        network,
        road: Road {
            first_line_m: first_line,
            widths_m: [widths[0][0], widths[1][0]],
        },
    })
}

fn built(spec: &[u8]) -> Option<Arc<Built>> {
    let mut cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = cache.get(spec) {
        return found.clone();
    }
    if cache.len() >= CACHE_CAPACITY {
        cache.clear();
    }
    let value = build(spec).ok().map(Arc::new);
    cache.insert(spec.to_vec(), value.clone());
    value
}

/// 相对参考车道中心向左为正的候选偏移：车道中心、分界线及车身恰好贴线等位置，
/// 再叠加至多 ±127 毫米的整毫米微调。
fn offset(r: &mut Reader<'_>, road: Road, half_width: f64) -> f64 {
    let [inner, outer] = road.widths_m;
    let boundary = -inner / 2.;
    let bases = [
        0.,
        boundary - outer / 2.,
        boundary + half_width,
        boundary - half_width,
        inner / 2. - half_width,
        boundary - outer + half_width,
        boundary,
        inner / 2.,
    ];
    let base = r.pick(&bases);
    let scale = if r.byte() & 1 == 0 { 1. } else { 10. };
    base + r.signed_mm() * scale
}

struct Case<'n> {
    network: &'n SharedNetworkRevision,
    query: TrackQuery<'n>,
    steering: SteeringLimits,
    body: BodyEnvelope,
    /// 两个子段端点的相对位置，0..=1。
    samples: [f64; 2],
}

fn case<'n>(
    built: &'n Built,
    lanes: &'n [laneflow_static_contract::AuthoringLaneOrdinal],
    r: &mut Reader<'_>,
) -> Option<Case<'n>> {
    let network = &*built.network;
    let corridor = RoadCorridorOrdinal::try_from_usize(0).ok()?;
    let mapping = network.station_mapping();
    let domain_mm = mapping.corridor_domain(corridor)?.length_mm();
    let frame = mapping.surface_spans(corridor).first()?.frame;
    let [wheelbase_m, half_track_m, reference_height_m] = r.pick(&AXLES);
    let axles = AxleDimensions {
        wheelbase_m,
        half_track_m,
        reference_height_m,
    };
    let half_width = half_track_m + r.pick(&SIDE_EXTRA_M);
    let body = BodyEnvelope {
        rear_overhang_m: r.pick(&OVERHANGS_M),
        front_from_rear_m: wheelbase_m + r.pick(&FRONT_EXTRA_M),
        half_width_m: half_width,
        heights_m: [0., 1.5],
    };
    let steering = SteeringLimits {
        max_angle_rad: r.pick(&STEERING_ANGLES),
        max_rate_rad_s: r.pick(&STEERING_RATES),
        speed_m_s: r.pick(&SPEEDS_M_S),
    };
    let kind = r.byte();
    // 多数候选离走廊两端各留出车身长度另加 1 米，使前轴与车尾的采样点留在里程域内；
    // 少数候选不留余量，保留贴近端面的情形。
    let reach_mm = |m: f64| ((m + 1.) * 1_000.) as u64;
    let interior = |end_mm: u64| {
        let lo = reach_mm(body.rear_overhang_m);
        let hi = end_mm.saturating_sub(reach_mm(body.front_from_rear_m));
        if kind & 8 == 0 && lo < hi {
            [lo, hi]
        } else {
            [0, end_mm]
        }
    };
    let span = r.pick(&SPANS_MM);
    let at = r.unit();
    let trace = match (kind % 2, built.road.first_line_m) {
        (1, Some(line_m)) => {
            let [lo, hi] = interior((line_m * 1_000.) as u64);
            let start_mm = lo + ((hi - lo) as f64 * at) as u64;
            let heading = r.pick(&HEADINGS_RAD);
            RearAxleTrace::Line(RearAxleLine {
                start_xz_m: [offset(r, built.road, half_width), start_mm as f64 / 1_000.],
                heading_xz: [libm::sin(heading), libm::cos(heading)],
                length_mm: span.min(hi - start_mm),
            })
        }
        _ => {
            let [lo, hi] = interior(domain_mm);
            // 起止站位相同的走廊在绑定阶段被拒绝，几何求解不会开始。
            if lo >= hi {
                return None;
            }
            let mut start_mm = lo + ((hi - lo) as f64 * at) as u64;
            let span = span.max(1);
            let reverse = kind & 2 != 0;
            // 正向贴着高站、反向贴着低站时，朝端外的行程会被端点夹成零长度。
            if reverse && start_mm <= lo {
                start_mm = lo + 1;
            } else if !reverse && start_mm >= hi {
                start_mm = hi - 1;
            }
            let end_mm = if reverse {
                start_mm.saturating_sub(span).max(lo)
            } else {
                start_mm.saturating_add(span).min(hi)
            };
            if start_mm == end_mm {
                return None;
            }
            let from = offset(r, built.road, half_width);
            let to = match r.byte() % 3 {
                0 => from,
                _ => offset(r, built.road, half_width),
            };
            RearAxleTrace::Corridor(CorridorTrace {
                stations_mm: [start_mm, end_mm],
                from_m: [from; 2],
                to_m: [to; 2],
            })
        }
    };
    // 多数查询开放整条走廊；少数把站位窗口收窄到候选两端外扩 0 至 5 米。
    let window = match trace {
        RearAxleTrace::Corridor(c) if kind & 4 != 0 => {
            let extra = r.pick(&WINDOW_MARGINS_MM);
            let [a, b] = c.stations_mm;
            [
                a.min(b).saturating_sub(extra),
                a.max(b).saturating_add(extra).min(domain_mm),
            ]
        }
        _ => [0, domain_mm],
    };
    Some(Case {
        network,
        query: TrackQuery {
            revision: network.network_revision(),
            corridor,
            frame,
            station_window_mm: window,
            traversable_lanes: lanes,
            axles,
            trace,
        },
        steering,
        body,
        samples: [r.unit(), r.unit()],
    })
}

fn length_mm(trace: RearAxleTrace) -> u64 {
    match trace {
        RearAxleTrace::Line(line) => line.length_mm,
        RearAxleTrace::Corridor(c) => c.stations_mm[0].abs_diff(c.stations_mm[1]),
    }
}

fn within(range: [u64; 2], length: u64) -> bool {
    range[0] <= range[1] && range[1] <= length
}

fn assert_well_formed(report: &GeometryReport<'_>, budgets: GeometryWorkLimits, length: u64) {
    let tracks = &report.tracks;
    let sweep = &report.sweep;
    let track_budget = budgets.tracks.min(TRACK_WORK_LIMIT);
    let sweep_budget = budgets.sweep.min(SWEEP_WORK_LIMIT);
    assert!(
        tracks.work <= track_budget,
        "track work over budget: {tracks:?}"
    );
    assert!(
        sweep.work <= sweep_budget,
        "sweep work over budget: {sweep:?}"
    );
    assert!(
        tracks.covered_prefix_mm <= length,
        "track prefix beyond candidate: {tracks:?}"
    );
    assert!(
        sweep.covered_prefix_mm <= length,
        "sweep prefix beyond candidate: {sweep:?}"
    );
    for (unchecked, work, budget) in [
        (tracks.unchecked_mm, tracks.work, track_budget),
        (sweep.unchecked_mm, sweep.work, sweep_budget),
    ] {
        if let Some(range) = unchecked {
            assert!(
                within(range, length),
                "unchecked range outside candidate: {report:?}"
            );
            assert_eq!(
                work, budget,
                "unchecked suffix without exhausted budget: {report:?}"
            );
        }
    }
    match tracks.outcome {
        TrackOutcome::Covered(_) => {
            assert_eq!(
                tracks.covered_prefix_mm, length,
                "covered tracks with gap: {tracks:?}"
            );
            assert!(
                tracks.unchecked_mm.is_none(),
                "covered tracks left unchecked: {tracks:?}"
            );
        }
        TrackOutcome::Infeasible { at_mm, .. } | TrackOutcome::Outside { at_mm, .. } => {
            assert!(
                within(at_mm, length),
                "track witness outside candidate: {tracks:?}"
            );
        }
        TrackOutcome::Unproven { range_mm, .. } => {
            assert!(
                within(range_mm, length),
                "track gap outside candidate: {tracks:?}"
            );
        }
    }
    match sweep.outcome {
        SweepOutcome::Clear(clearance) => {
            assert_eq!(
                sweep.covered_prefix_mm, length,
                "clear sweep with gap: {sweep:?}"
            );
            assert!(
                sweep.unchecked_mm.is_none(),
                "clear sweep left unchecked: {sweep:?}"
            );
            if let Some(clearance) = clearance {
                assert!(
                    within(clearance.range_mm(), length),
                    "clearance range outside candidate: {sweep:?}"
                );
            }
        }
        SweepOutcome::Contact { at_mm, .. } | SweepOutcome::Denied { at_mm, .. } => {
            assert!(
                within(at_mm, length),
                "sweep witness outside candidate: {sweep:?}"
            );
        }
        SweepOutcome::Unproven { range_mm, .. } => {
            assert!(
                within(range_mm, length),
                "sweep gap outside candidate: {sweep:?}"
            );
        }
    }
}

fn geometry<'n>(
    case: &Case<'n>,
    query: &TrackQuery<'_>,
    budgets: GeometryWorkLimits,
) -> GeometryReport<'n> {
    case.network
        .vehicle_geometry(query, case.steering, case.body, budgets)
}

fn assert_exact_budgets(case: &Case<'_>, full: &GeometryReport<'_>) {
    let standard = GeometryWorkLimits::STANDARD;
    let exact = GeometryWorkLimits {
        tracks: full.tracks.work,
        sweep: full.sweep.work,
    };
    let again = geometry(case, &case.query, exact);
    assert_eq!(&again, full, "exact work budget changed the result");
    if full.tracks.work > 0 && matches!(full.tracks.outcome, TrackOutcome::Covered(_)) {
        let short = case
            .network
            .wheel_tracks(&case.query, case.steering, full.tracks.work - 1);
        assert!(
            matches!(
                short.outcome,
                TrackOutcome::Unproven {
                    reason: Failure::WorkLimit,
                    ..
                }
            ) && short.work == full.tracks.work - 1
                && short.unchecked_mm.is_some(),
            "one track item short still proved: {short:?} (full {:?})",
            full.tracks
        );
    }
    if full.sweep.work > 0 && matches!(full.sweep.outcome, SweepOutcome::Clear(_)) {
        let short = geometry(
            case,
            &case.query,
            GeometryWorkLimits {
                tracks: standard.tracks,
                sweep: full.sweep.work - 1,
            },
        )
        .sweep;
        assert!(
            matches!(
                short.outcome,
                SweepOutcome::Unproven {
                    reason: Failure::WorkLimit,
                    ..
                }
            ) && short.work == full.sweep.work - 1
                && short.unchecked_mm.is_some(),
            "one sweep item short still cleared: {short:?} (full {:?})",
            full.sweep
        );
    }
}

/// 两端偏移相同，且不随候选起止截面变化。这种走廊可以按站位截取而不改变轨迹。
fn constant_offset(trace: CorridorTrace) -> bool {
    trace.from_m == trace.to_m && trace.from_m[0] == trace.from_m[1]
}

/// 走廊上的单姿态没有合法的零长度入口。沿原轨迹取 1 毫米，曲率与转向保持不变。
fn corridor_pose(at: u64, length: u64) -> [u64; 2] {
    if at >= length {
        [length - 1, length]
    } else {
        [at, at + 1]
    }
}

/// 对照区间：采样子段、该采样点、起点与终点。
///
/// 世界直线保留零长度单姿态。等偏移走廊把点位扩成 1 毫米原轨迹。横移，或起止
/// 截面偏移不同的候选，返回 `None`：缩短后重算横移曲线会改变原轨迹。
fn reference_ranges(trace: RearAxleTrace, samples: [f64; 2], length: u64) -> Option<[[u64; 2]; 4]> {
    let corridor = match trace {
        RearAxleTrace::Line(_) => false,
        RearAxleTrace::Corridor(c) if constant_offset(c) && length > 0 => true,
        RearAxleTrace::Corridor(_) => return None,
    };
    let at = |unit: f64| (length as f64 * unit) as u64;
    let [x, y] = samples.map(at);
    let mut span = [x.min(y), x.max(y)];
    let pose = |p: u64| {
        if corridor {
            corridor_pose(p, length)
        } else {
            [p, p]
        }
    };
    if corridor && span[0] == span[1] {
        span = pose(span[0]);
    }
    Some([span, pose(x), pose(0), pose(length)])
}

/// 同一轨迹上的子段。直线按同一朝向平移起点；等偏移走廊按站位截取正长度区间。
fn sub_trace(trace: RearAxleTrace, [a, b]: [u64; 2]) -> Option<RearAxleTrace> {
    match trace {
        RearAxleTrace::Line(line) => {
            let norm = libm::hypot(line.heading_xz[0], line.heading_xz[1]);
            let unit = line.heading_xz.map(|v| v / norm);
            let start = std::array::from_fn(|i| line.start_xz_m[i] + unit[i] * a as f64 / 1_000.);
            Some(RearAxleTrace::Line(RearAxleLine {
                start_xz_m: start,
                heading_xz: line.heading_xz,
                length_mm: b - a,
            }))
        }
        RearAxleTrace::Corridor(c) if constant_offset(c) && a < b => {
            let [s0, s1] = c.stations_mm;
            let at = |d: u64| if s0 <= s1 { s0 + d } else { s0 - d };
            Some(RearAxleTrace::Corridor(CorridorTrace {
                stations_mm: [at(a), at(b)],
                ..c
            }))
        }
        RearAxleTrace::Corridor(_) => None,
    }
}

fn rejected_before_geometry(report: &GeometryReport<'_>) -> bool {
    let bad = |reason| matches!(reason, Failure::InvalidInput | Failure::Binding);
    matches!(report.tracks.outcome, TrackOutcome::Unproven { reason, .. } if bad(reason))
        || matches!(report.sweep.outcome, SweepOutcome::Unproven { reason, .. } if bad(reason))
}

fn assert_sub_queries_agree(case: &Case<'_>, full: &GeometryReport<'_>, length: u64) {
    let covered = matches!(full.tracks.outcome, TrackOutcome::Covered(_));
    let clear = matches!(full.sweep.outcome, SweepOutcome::Clear(_));
    if !covered && !clear {
        return;
    }
    let Some(ranges) = reference_ranges(case.query.trace, case.samples, length) else {
        assert!(
            matches!(case.query.trace, RearAxleTrace::Corridor(c) if !constant_offset(c)),
            "reference ranges missing for {:?}",
            case.query.trace
        );
        return;
    };
    for range in ranges {
        let Some(trace) = sub_trace(case.query.trace, range) else {
            panic!("reference range {range:?} is not on {:?}", case.query.trace);
        };
        let query = TrackQuery {
            trace,
            ..case.query
        };
        let part = geometry(case, &query, GeometryWorkLimits::STANDARD);
        assert!(
            !rejected_before_geometry(&part),
            "reference {range:?} rejected before geometry: {part:?} (full {full:?})"
        );
        assert!(
            part.tracks.work > 0 && part.sweep.work > 0,
            "reference {range:?} did no geometry work: {part:?}"
        );
        if covered {
            assert!(
                !matches!(
                    part.tracks.outcome,
                    TrackOutcome::Outside { .. } | TrackOutcome::Infeasible { .. }
                ),
                "whole candidate covered but part {range:?} disproved: {:?} (full {:?})",
                part.tracks,
                full.tracks
            );
        }
        if clear {
            assert!(
                !matches!(
                    part.sweep.outcome,
                    SweepOutcome::Contact { .. } | SweepOutcome::Denied { .. }
                ),
                "whole candidate clear but part {range:?} touched: {:?} (full {:?})",
                part.sweep,
                full.sweep
            );
        }
    }
}

fn assert_rear_axle_enclosed(case: &Case<'_>, full: &GeometryReport<'_>, length: u64) {
    let (TrackOutcome::Covered(pose), RearAxleTrace::Line(line)) =
        (full.tracks.outcome, case.query.trace)
    else {
        return;
    };
    let norm = libm::hypot(line.heading_xz[0], line.heading_xz[1]);
    for u in [0., 0.5, 1., case.samples[0]] {
        let s = (length as f64 * u).floor() / 1_000.;
        let x = line.start_xz_m[0] + line.heading_xz[0] / norm * s;
        let z = line.start_xz_m[1] + line.heading_xz[1] / norm * s;
        for (value, [lo, hi]) in [(x, pose.rear_m[0]), (z, pose.rear_m[2])] {
            assert!(
                lo - POSITION_SLACK_M <= value && value <= hi + POSITION_SLACK_M,
                "rear axle {value} at {s} m outside pose bounds [{lo}, {hi}]: {pose:?}"
            );
        }
    }
}

/// 一次几何 fuzz 输入。
pub fn check_vehicle_geometry(data: &[u8]) {
    let spec: [u8; NETWORK_BYTES] = std::array::from_fn(|i| data.get(i).copied().unwrap_or(0));
    let Some(built) = built(&spec) else {
        return;
    };
    let relations = built.network.traffic().relations();
    let Some(lanes) = RoadCorridorOrdinal::try_from_usize(0)
        .ok()
        .and_then(|c| relations.corridor_reference_section(c))
        .and_then(|s| relations.section_lanes(s))
    else {
        return;
    };
    let mut reader = Reader::new(data.get(NETWORK_BYTES..).unwrap_or(&[]));
    let Some(case) = case(&built, lanes, &mut reader) else {
        return;
    };
    let length = length_mm(case.query.trace);
    let standard = GeometryWorkLimits::STANDARD;
    let full = geometry(&case, &case.query, standard);
    assert_eq!(
        geometry(&case, &case.query, standard),
        full,
        "repeated query changed its result"
    );
    assert_well_formed(&full, standard, length);
    assert_exact_budgets(&case, &full);
    assert_sub_queries_agree(&case, &full, length);
    assert_rear_axle_enclosed(&case, &full, length);
}

/// 已登记的合法种子：每一条都必须完成编制并到达查询。
pub(crate) fn seeds() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    // 道路：字节 0 精度档，1 段数，2 起每段 5 字节（种类、长度档、长度微调、参数、纵坡），
    // 17 起车道宽度、支承与切边，28 起三条边界各 6 字节。查询从第 46 字节开始：
    // 车型 4 字节、转向 3 字节、候选种类、行程档、起点位置，其后为偏移或朝向。
    // 等偏移走廊在偏移选择器为 0 时，第 14、15 查询字节是子段采样。
    let mut straight = vec![0; NETWORK_BYTES + 24];
    // 40 米直线上沿参考车道中心前进 5 米。子段采样约在 1/4 与 3/4，
    // 使等偏移对照含一段实际生效的非零子段，而不是四个零长度点。
    straight[3] = 7;
    straight[NETWORK_BYTES + 8] = 4;
    straight[NETWORK_BYTES + 14] = 64;
    straight[NETWORK_BYTES + 15] = 191;
    let mut spiral = straight.clone();
    // 16 米直线、24 米回旋线（曲率 0 → 1/80）与半径 80 米的圆弧，候选走到尽头。
    spiral[1] = 2;
    spiral[2..17].copy_from_slice(&[0, 5, 0, 0, 0, 2, 6, 0, 1, 0, 1, 5, 0, 6, 0]);
    spiral[NETWORK_BYTES + 8] = 5;
    let mut budget = spiral.clone();
    // 同一道路上走完可用范围：路幅与转向的逻辑预算在弯道上耗尽。
    budget[NETWORK_BYTES + 8] = 7;
    let mut railed = straight.clone();
    // 允许双向跨越的分界线，以及轴线在分界线上的 2 米护栏。
    railed[28..40].copy_from_slice(&[1, 0, 0, 2, 0, 0, 2, 100, 1, 1, 0, 0]);
    let mut shift = railed.clone();
    // 同一道路上从参考车道中心换到外侧车道中心，行程取到可用范围尽头。
    // 第 15 查询字节在换道时是偏移比例，不是子段采样，保持为零。
    shift[NETWORK_BYTES + 8] = 7;
    shift[NETWORK_BYTES + 13] = 1;
    shift[NETWORK_BYTES + 14] = 1;
    shift[NETWORK_BYTES + 15] = 0;
    let mut line = straight.clone();
    // 首段直线上的世界直线候选。
    line[NETWORK_BYTES + 7] = 1;
    vec![
        ("vehicle_geometry", "straight", straight),
        ("vehicle_geometry", "spiral", spiral),
        ("vehicle_geometry", "budget", budget),
        ("vehicle_geometry", "railed", railed),
        ("vehicle_geometry", "shift", shift),
        ("vehicle_geometry", "line", line),
    ]
}

/// 种子必须完成编制并到达查询，失效时不能静默变成拒绝语料。
#[cfg(test)]
pub(crate) fn assert_seed_reaches_query(bytes: &[u8]) {
    let spec: [u8; NETWORK_BYTES] = std::array::from_fn(|i| bytes.get(i).copied().unwrap_or(0));
    if let Err(reason) = build(&spec) {
        panic!("geometry seed no longer compiles: {reason}");
    }
    check_vehicle_geometry(bytes);
}

/// 返回编制拒绝原因，或候选种类与两项查询结论的种类；用于固定种子的覆盖面。
#[cfg(test)]
fn outcome_kinds(data: &[u8]) -> Result<String, String> {
    let spec: [u8; NETWORK_BYTES] = std::array::from_fn(|i| data.get(i).copied().unwrap_or(0));
    let built = build(&spec)?;
    let relations = built.network.traffic().relations();
    let lanes = RoadCorridorOrdinal::try_from_usize(0)
        .ok()
        .and_then(|c| relations.corridor_reference_section(c))
        .and_then(|s| relations.section_lanes(s))
        .ok_or("no lanes")?;
    let mut reader = Reader::new(data.get(NETWORK_BYTES..).unwrap_or(&[]));
    let case = case(&built, lanes, &mut reader).ok_or("no case")?;
    let full = geometry(&case, &case.query, GeometryWorkLimits::STANDARD);
    let name = |s: String| s.split(['(', ' ', '{']).next().unwrap_or("").to_string();
    let tracks = match full.tracks.outcome {
        TrackOutcome::Unproven { reason, .. } => format!("Unproven:{reason:?}"),
        other => name(format!("{other:?}")),
    };
    let sweep = match full.sweep.outcome {
        SweepOutcome::Unproven { reason, .. } => format!("Unproven:{reason:?}"),
        other => name(format!("{other:?}")),
    };
    let kind = match case.query.trace {
        RearAxleTrace::Line(_) => "line",
        RearAxleTrace::Corridor(c) if c.from_m == c.to_m => "corridor",
        RearAxleTrace::Corridor(_) => "shift",
    };
    Ok(format!("{kind} tracks={tracks} sweep={sweep}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个种子到达预定的结论种类：覆盖、接触与预算耗尽各有入口，不会悄悄退化为未证。
    #[test]
    fn seeds_reach_their_intended_outcomes() {
        let expected = [
            ("straight", "corridor tracks=Covered sweep=Clear"),
            ("spiral", "corridor tracks=Covered sweep=Clear"),
            (
                "budget",
                "corridor tracks=Unproven:WorkLimit sweep=Unproven:Boundary",
            ),
            ("railed", "corridor tracks=Covered sweep=Clear"),
            ("shift", "shift tracks=Covered sweep=Contact"),
            ("line", "line tracks=Covered sweep=Clear"),
        ];
        let seeds = seeds();
        assert_eq!(seeds.len(), expected.len());
        for ((_, name, bytes), (want_name, want)) in seeds.iter().zip(expected) {
            assert_eq!(*name, want_name);
            assert_eq!(outcome_kinds(bytes).as_deref(), Ok(want), "seed {name}");
        }
    }

    fn lanes(built: &Built) -> &[laneflow_static_contract::AuthoringLaneOrdinal] {
        let relations = built.network.traffic().relations();
        RoadCorridorOrdinal::try_from_usize(0)
            .ok()
            .and_then(|c| relations.corridor_reference_section(c))
            .and_then(|s| relations.section_lanes(s))
            .expect("lanes")
    }

    /// 直走廊与曲线走廊的点查询必须沿原走廊进入几何求解，种子子段长度大于 1 毫米。
    #[test]
    fn corridor_reference_queries_enter_geometry() {
        for name in ["straight", "spiral", "railed"] {
            let bytes = seeds()
                .into_iter()
                .find(|(_, seed, _)| *seed == name)
                .unwrap_or_else(|| panic!("missing {name}"))
                .2;
            let spec: [u8; NETWORK_BYTES] =
                std::array::from_fn(|i| bytes.get(i).copied().unwrap_or(0));
            let built = build(&spec).unwrap_or_else(|reason| panic!("{name}: {reason}"));
            let mut reader = Reader::new(bytes.get(NETWORK_BYTES..).unwrap_or(&[]));
            let case = case(&built, lanes(&built), &mut reader).unwrap_or_else(|| panic!("{name}"));
            let RearAxleTrace::Corridor(origin) = case.query.trace else {
                panic!("{name} is not a corridor");
            };
            assert!(constant_offset(origin), "{name} changed lanes");
            let length = length_mm(case.query.trace);
            let ranges = reference_ranges(case.query.trace, case.samples, length)
                .unwrap_or_else(|| panic!("{name} has no reference ranges"));
            assert!(
                ranges[0][1] - ranges[0][0] > 1,
                "{name} subsegment {:?} is not a positive interior span",
                ranges[0]
            );
            assert!(
                ranges[1..].iter().any(|range| range[1] - range[0] == 1),
                "{name} has no 1 mm pose on the original corridor: {ranges:?}"
            );
            for range in ranges {
                let trace = sub_trace(case.query.trace, range)
                    .unwrap_or_else(|| panic!("{name} {range:?}"));
                let RearAxleTrace::Corridor(c) = trace else {
                    panic!("{name} pose replaced the corridor with a line");
                };
                assert_ne!(c.stations_mm[0], c.stations_mm[1], "{name} {range:?}");
                assert_eq!(c.from_m, origin.from_m);
                assert_eq!(c.to_m, origin.to_m);
                let query = TrackQuery {
                    trace,
                    ..case.query
                };
                let part = geometry(&case, &query, GeometryWorkLimits::STANDARD);
                assert!(
                    !rejected_before_geometry(&part) && part.tracks.work > 0 && part.sweep.work > 0,
                    "{name} {range:?} did not enter geometry: {part:?}"
                );
            }
        }
    }

    /// 贴着可用区间端点朝外时，走廊候选仍有正长度，不会在绑定阶段被拒绝。
    #[test]
    fn corridor_endpoints_keep_a_positive_length() {
        let straight = seeds()
            .into_iter()
            .find(|(_, name, _)| *name == "straight")
            .expect("straight")
            .2;
        let spec: [u8; NETWORK_BYTES] = std::array::from_fn(|i| straight[i]);
        let built = build(&spec).expect("straight road");
        let lanes = lanes(&built);
        // 种类、行程档、起点字节。行程 0 经生成器抬到至少 1 毫米。
        let samples = [
            ("forward end", 0_u8, 0_u8, 255_u8),
            ("reverse start", 2, 0, 0),
            ("flush forward end", 8, 0, 255),
            ("flush reverse start", 10, 0, 0),
            ("interior", 0, 4, 128),
        ];
        for (name, kind, span, at) in samples {
            let mut query = [0_u8; 16];
            query[7] = kind;
            query[8] = span;
            query[9] = at;
            let mut reader = Reader::new(&query);
            let case = case(&built, lanes, &mut reader).unwrap_or_else(|| panic!("{name}"));
            let RearAxleTrace::Corridor(c) = case.query.trace else {
                panic!("{name} is not a corridor");
            };
            let length = c.stations_mm[0].abs_diff(c.stations_mm[1]);
            assert!(length >= 1, "{name} length {length}");
            if name == "interior" {
                assert!(length > 1, "{name} length {length}");
            }
            let report = geometry(&case, &case.query, GeometryWorkLimits::STANDARD);
            assert!(
                !matches!(
                    report.tracks.outcome,
                    TrackOutcome::Unproven {
                        reason: Failure::InvalidInput,
                        ..
                    }
                ),
                "{name}: {:?}",
                report.tracks
            );
        }
    }

    /// 零宽度规则和越出走廊的护栏端点被收进里程域，且不会把整条直道编制拒绝。
    #[test]
    fn boundary_samples_stay_inside_the_straight_corridor() {
        let straight = seeds()
            .into_iter()
            .find(|(_, name, _)| *name == "straight")
            .expect("straight")
            .2;
        let mut spec = [0_u8; NETWORK_BYTES];
        spec.copy_from_slice(&straight[..NETWORK_BYTES]);
        let total = 40.;
        // 贴近终点的零宽度规则，以及轴线长于剩余里程的护栏。
        spec[28..40].copy_from_slice(&[1, 255, 0, 0, 0, 0, 2, 255, 3, 0, 0, 0]);
        let authored = extents(&mut Reader::new(&spec[28..]), total).expect("extents");
        assert_eq!(authored.len(), 2);
        for extent in &authored {
            let (BoundaryStation::Fixed(low), BoundaryStation::Fixed(high)) =
                (extent.low, extent.high)
            else {
                panic!("expected fixed stations");
            };
            assert!(
                low < high && high <= total + 1e-9,
                "{} spans [{low}, {high}] on {total}",
                extent.local_key
            );
        }
        // 字节 17 到 20 是四档宽度，21 是支承。22、23、24 才是内侧车道的切点数、第一切和间隙档。
        spec[22..25].copy_from_slice(&[2, 255, 7]);
        let mut cuts_reader = Reader::new(&spec);
        cuts_reader.at = 22;
        let cuts = lane_cuts(&mut cuts_reader, total);
        let first = total * f64::from(255_u8) / 256.;
        let second = first + CUT_GAPS_M[7];
        assert!(
            second >= total,
            "fixture second cut {second} is inside {total}"
        );
        assert_eq!(
            cuts,
            vec![first],
            "out-of-range second cut was kept: {cuts:?}"
        );
        build(&spec).unwrap_or_else(|reason| panic!("straight corridor rejected: {reason}"));
    }
}
