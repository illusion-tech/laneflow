//! LFCA emit: compile the converted network model through the checked compiler path.
//!
//! The Traffic/Spatial intermediate model is declared as RoadEditing source, compiled
//! fail-closed by `laneflow-compiler`, then emitted as `network.lfca` (Road Editing v4).
//! 对照来源核验编译后的机动与信号绑定，再从发布的 LFCA 读回相同的绑定。

use crate::{CheckFault, ModelFault};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use laneflow_compiler::road_editing as re;
use laneflow_compiler::{
    CompilationOutput, CompilationUnitBuilder, CompileProfile, Compiler, GeometryAccuracyProfile,
    GeometryDirectionProfile, PortableDiffBase, PortableEmissionProvenance, SignalAspect,
    emit_portable_candidate,
};
use laneflow_format::{FormatLimits, check_post_emission_bundle};
use sha2::{Digest, Sha256};

use crate::{
    Error, Result,
    convert::arrival::Arrivals,
    output::{
        geom,
        model::{LaneEdge, ManeuverGate, SpatialPackage, TrafficPackage},
    },
    source::LUST_COMMIT,
    sumo::{LUST_FRAME_ID, SUMO_ID_PREFIX},
};

/// Authoring namespace for the LuST network module.
pub const LUST_NAMESPACE: &str = "laneflow/lust-workload";
const DOCUMENT_KEY: &str = "lust-network";
const GENERATOR_BUILD_ID: &str = "laneflow-lust-converter";
const COMPILER_BUILD_ID: &str = "laneflow-lust-converter-v1";
const PROVENANCE: &str = "repository:tools/laneflow-lust-converter";
/// 冻结契约 §3.4：固定声明 `motorVehicle -> car` 两级 ParticipantClass。
const PARTICIPANT_CLASS_PARENT_KEY: &str = "motorVehicle";
pub(crate) const PARTICIPANT_CLASS_KEY: &str = "car";
/// SUMO default lane width; LuST net.xml does not override @width.
pub(crate) const SUMO_LANE_WIDTH_METERS: f64 = 3.2;

mod arrival;
mod arrival_recovery;
pub(crate) use arrival::{LaneCuts, layout_key};
mod corridors;
mod junction_conflict_readback;
mod junction_exclusions;
mod junction_interactions;
mod junction_passages;
pub(crate) mod junction_regeneration;
mod junction_yield;
#[cfg(test)]
pub(crate) use junction_yield::{
    assert_runtime_yield, assert_runtime_yield_with_profiles, published_policy_id,
};
mod recovery;

/// 声明 @length 与发射量化弧长偏差的灾难天花板（米）：25。
///
/// 推导（pinned LuST 全网 24,575 车道实测，`LUST_LENGTH_DEBUG` 插桩）：
/// 源数据自身的 @length 相对 authored shape 弦长和漂移达 12.19m（>1m 的
/// 1,882 条——LuST 作者在 netconvert 后手工修过 shape，@length 是过时
/// 元数据，属 G1 基线已含的源属性）；发射侧的曲线重建/量化在最大漂移
/// 车道上再贡献 0.84m，declared-vs-量化弧长实测最大 13.02m。因此紧一致性
/// 校验在 pinned 源上不存在，天花板只挡灾难性错配（单位混淆、截断、
/// 发射管线系统性 bug 级），取实测最大值的约 2 倍。车道级几何一致性由
/// EmissionSink 的逐弦预算与倒圆/焊接有界记录承担。
const DECLARED_ARC_DIVERGENCE_CEILING_METERS: f64 = 25.0;

#[cfg(test)]
pub(crate) mod registration_fixture;
#[cfg(test)]
mod s1;

/// Entity counts of the compiled network, used by the conversion report and manifest.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TopologyCounts {
    pub lane_edges: u64,
    pub junctions: u64,
    pub movements: u64,
    pub maneuver_paths: u64,
    pub vehicle_profiles: u64,
    pub signal_controllers: u64,
    pub signal_groups: u64,
    /// 信号相位对象计数（#253 K7；§3.3 契约与其他信号计数并列入转换报告）。
    pub signal_phases: u64,
    pub stop_lines: u64,
    pub maneuver_gates: u64,
    pub parking_registry_empty: bool,
    /// 转换期移除并焊接的点状 stub 内边数量（LuST 全网为 58）。
    pub dropped_point_stub_edges: u64,
}

/// Compiled `network.lfca` bytes plus the entity counts of the source model.
///
/// `infeasibility_report` 仅诊断清单模式（见
/// `compile_network_lfca_with_infeasibility_report`）为 `Some`；该模式下
/// `network_lfca` 为空（compiler 阶段跳过，清单为交付物）。
#[derive(Clone, Debug, PartialEq)]
pub struct TopologyArtifacts {
    pub network_lfca: Vec<u8>,
    /// 供世界安装的独立配置集，诊断清单模式不交付。
    pub profiles_lfps: Vec<u8>,
    pub(crate) geometry_recovery: BTreeMap<String, super::report::RecoveredEdge>,
    pub(crate) junction_regeneration: BTreeMap<String, super::report::RegeneratedManeuver>,
    pub counts: TopologyCounts,
    pub infeasibility_report: Option<geom::InfeasibilityReport>,
}

/// Compile the intermediate Traffic/Spatial model into checked `network.lfca` bytes.
///
/// Fail-fast：任一条 lane 的发射层不可行即整体报错（诊断含 span / 坐标 /
/// 切向来源）。
#[cfg(test)]
pub(crate) fn compile_network_lfca(
    traffic: &TrafficPackage,
    spatial: &SpatialPackage,
    internal_lanes: &HashSet<String>,
) -> Result<TopologyArtifacts> {
    compile_with_arrivals(
        traffic,
        spatial,
        internal_lanes,
        &Arrivals::default(),
        false,
        GeometryDirectionProfile::Balanced2Deg,
        None,
    )
    .map(|(a, _)| a)
}

pub(crate) fn compile_with_arrivals(
    traffic: &TrafficPackage,
    spatial: &SpatialPackage,
    internal_lanes: &HashSet<String>,
    arrivals: &Arrivals,
    pinned_layout: bool,
    direction: GeometryDirectionProfile,
    requests: Option<(&crate::convert::junction::RequestBindings, bool)>,
) -> Result<(TopologyArtifacts, LaneCuts)> {
    compile_network_lfca_inner(
        traffic,
        spatial,
        None,
        internal_lanes,
        arrivals,
        pinned_layout,
        CompileGeometry {
            direction,
            requests,
            regeneration: None,
            arrival_selection: None,
        },
    )
}

/// 诊断清单模式：不可行的 lane 记录诊断后使用占位程序继续处理，不产出
/// `network_lfca`，交付物为 `TopologyArtifacts::infeasibility_report`
/// （#253 验收重划，见 G1 补充记录）。`source` 声明实际转换输入的字节摘要
/// 与独立校验状态，随清单渲染，不得声称与输入不符的基线。`survey_base`
/// 为清单总量基数（#804 事项 2），按实际输入网络统计传入。
pub fn compile_network_lfca_with_infeasibility_report(
    traffic: &TrafficPackage,
    spatial: &SpatialPackage,
    source: geom::ReportSource,
    survey_base: geom::SurveyBaseCounts,
    weld_records: &[crate::convert::junction::StubWeldRecord],
    internal_lanes: &HashSet<String>,
    direction: GeometryDirectionProfile,
) -> Result<TopologyArtifacts> {
    compile_network_lfca_inner(
        traffic,
        spatial,
        Some(Survey {
            source,
            survey_base,
            weld_records,
        }),
        internal_lanes,
        &Arrivals::default(),
        false,
        CompileGeometry {
            direction,
            requests: None,
            regeneration: None,
            arrival_selection: None,
        },
    )
    .map(|(a, _)| a)
}

struct Survey<'a> {
    source: geom::ReportSource,
    survey_base: geom::SurveyBaseCounts,
    weld_records: &'a [crate::convert::junction::StubWeldRecord],
}

#[derive(Clone, Copy)]
struct RegeneratedGeometry<'a> {
    curves: &'a HashMap<String, geom::RepairedCurve>,
    source_parts: &'a BTreeMap<String, junction_regeneration::SourcePart>,
    original_arrival_geometry: &'a BTreeMap<String, (f64, crate::output::model::SpatialEdge)>,
    /// 到达切点的程序已在先前一次编译中选定，这一次不再选线。
    arrivals_selected: bool,
    yield_policy: Option<junction_yield::YieldPolicy<'a>>,
}

struct CompileGeometry<'a> {
    direction: GeometryDirectionProfile,
    requests: Option<(&'a crate::convert::junction::RequestBindings, bool)>,
    regeneration: Option<RegeneratedGeometry<'a>>,
    arrival_selection: Option<&'a mut arrival_recovery::Programs>,
}

/// `report` 为 `Some` 时进入诊断清单模式；`None` 为 fail-fast。诊断收集器
/// 为本次转换的局部 `Vec`（随 `report` 创建、随返回消费），无跨转换全局
/// 状态：失败路径不残留、并发转换互不相偷。
fn compile_network_lfca_inner(
    traffic: &TrafficPackage,
    spatial: &SpatialPackage,
    report: Option<Survey<'_>>,
    internal_lanes: &HashSet<String>,
    arrivals: &Arrivals,
    pinned_layout: bool,
    CompileGeometry {
        direction,
        requests,
        regeneration,
        arrival_selection,
    }: CompileGeometry<'_>,
) -> Result<(TopologyArtifacts, LaneCuts)> {
    let curve_by_edge = spatial
        .edges
        .iter()
        .map(|edge| (edge.traffic_edge_id.as_str(), edge))
        .collect::<HashMap<_, _>>();
    // 编译器要求路口路径的两侧边界边（entry 与 exit）都声明为该路口的 approach，
    // 且 approach 边必须由 alignment → corridor → section → lane 链派生。
    let approach_edges: HashSet<&str> = traffic
        .maneuver_paths
        .iter()
        .flat_map(|path| [path.entry_edge_id.as_str(), path.exit_edge_id.as_str()])
        .collect();
    // G1 修订（几何修复）：maneuver 边界端点切向钳制，配合 repair_curve 的
    // Bezier 重拟合与硬角倒圆，保证 numeric freeze 的方向连续性。
    let clamps = geom::boundary_clamps(&traffic.maneuver_paths, &curve_by_edge)?;
    let keys = path_keys(traffic)?;
    let geometry = EdgeGeometry {
        mapping_neighbors: None,
        full_traffic: traffic,
        requests: requests.map(|(bindings, _)| bindings),
        enable_shape: requests.is_some_and(|(_, enabled)| enabled),
        curves: &curve_by_edge,
        regeneration,
        approaches: &approach_edges,
        internal_lanes,
        clamps: &clamps,
        keys: &keys,
        arrival_programs: None,
        pinned_layout,
        direction,
    };
    if report.is_none() && !arrivals.roads.is_empty() {
        let mut local = arrival_recovery::Programs::new();
        return arrival_recovery::compile(
            traffic,
            geometry,
            &[],
            internal_lanes,
            arrivals,
            arrival_selection.unwrap_or(&mut local),
        );
    }
    let weld_records = report.as_ref().map_or(&[][..], |r| r.weld_records);
    compile_graph(
        traffic,
        geometry,
        report.map(|r| (r.source, r.survey_base)),
        weld_records,
        &RecoveryMode::Network,
        internal_lanes,
        arrivals,
    )
}

enum RecoveryMode<'a> {
    Network,
    Assignment(&'a [(&'a str, &'a geom::recovery::Candidate)]),
    /// 单件终验只接受已选程序，不再启动搜索。
    Recheck {
        choices: &'a BTreeMap<String, geom::recovery::Candidate>,
        active: &'a BTreeSet<String>,
    },
}

fn network_vehicle_design(traffic: &TrafficPackage) -> Result<re::NetworkVehicleDesign> {
    let mut design: Option<re::NetworkVehicleDesign> = None;
    for profile in &traffic.vehicle_profiles {
        if let Some(geometry) = profile.geometry {
            let vehicle = re::vehicle_road_design(profile.length, geometry)?;
            design = Some(design.map_or(vehicle, |prior| prior.union(vehicle)));
        }
    }
    Ok(design.unwrap_or(re::NetworkVehicleDesign::PASSENGER))
}

fn compile_graph(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    report: Option<(geom::ReportSource, geom::SurveyBaseCounts)>,
    weld_records: &[crate::convert::junction::StubWeldRecord],
    mode: &RecoveryMode<'_>,
    internal_lanes: &HashSet<String>,
    arrivals: &Arrivals,
) -> Result<(TopologyArtifacts, LaneCuts)> {
    let mut diagnostic_entries = report.as_ref().map(|_| Vec::new());
    let limits = CompileProfile::single_network_1m_stable_entities();
    let mut config_text = format!(
        "lust-converter-v1\nsource_commit={LUST_COMMIT}\nframe={LUST_FRAME_ID}\ngeometry=balanced-5cm-{}deg\nlane_crossing=verified-parallel-lanes\npinned_historical_layout={}\narrival={}\n",
        geometry.direction.max_runtime_direction_jump_degrees(),
        geometry.pinned_layout,
        crate::convert::arrival::DERIVATION_ID
    );
    if geometry.enable_shape {
        config_text.push_str("source_shape_recovery=50cm\n");
    }
    let header = re::RoadEditingModuleHeader::try_new(
        network_vehicle_design(traffic)?,
        LUST_NAMESPACE,
        DOCUMENT_KEY,
        Vec::new(),
        re::RoadEditingProvenance::generated(
            GENERATOR_BUILD_ID,
            Sha256::digest(config_text.as_bytes()).into(),
            Sha256::digest(b"lust-road-editing-v12-design-vehicle").into(),
            None,
            PROVENANCE,
        )?,
    )?;
    // 只给实际进入本次全网编制的冲突通行段附证明。单独的信号策略没有通行段。
    let prove = std::ptr::eq(traffic, geometry.full_traffic)
        && geometry
            .regeneration
            .and_then(|plan| plan.yield_policy)
            .is_some_and(|policy| !policy.conflicts.is_empty());
    let header = if prove {
        header.with_passage_proof(re::PassageProof::pending(
            concat!("laneflow-lust-converter-", env!("CARGO_PKG_VERSION")),
            1,
        )?)
    } else {
        header
    };
    let mut builder = re::RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Balanced5Cm,
        geometry.direction,
        &limits,
    )?;

    builder.add_declaration(re::RoadEditingDeclaration::CanonicalFrame(
        re::CanonicalFrameInput::try_new(LUST_FRAME_ID)?,
    ))?;

    #[cfg(test)]
    if matches!(mode, RecoveryMode::Network) {
        observe::record_topology(traffic, geometry.curves);
    }
    let EmittedEdges {
        cuts,
        mut recovered,
        shared,
        joint,
    } = add_edges(
        &mut builder,
        traffic,
        geometry,
        diagnostic_entries.as_mut(),
        internal_lanes,
        arrivals,
        mode,
    )?;
    add_junctions(&mut builder, traffic, &cuts, geometry.keys)?;
    add_signals(&mut builder, traffic, geometry.keys)?;
    // 局部试编只验证候选几何。完整图再按已读回的通道编译统一路权。
    if std::ptr::eq(traffic, geometry.full_traffic)
        && let Some(policy) = geometry.regeneration.and_then(|plan| plan.yield_policy)
    {
        junction_regeneration::add_yield_policy(&mut builder, traffic, geometry.keys, policy)?;
    }

    // 诊断清单模式：compiler 阶段跳过（诊断用占位曲线不进入验收），交付
    // 确定性渲染的诊断清单。`diagnostics` 为本次转换局部收集器，此处随
    // 返回消费；错误路径由调用方整体丢弃，无残留。
    let profiles_lfps = add_profiles(&mut builder, traffic, report.is_some())?;
    if let Some((source, survey_base)) = report {
        let entries = diagnostic_entries
            .take()
            .expect("diagnostics collector present");
        return Ok((
            TopologyArtifacts {
                network_lfca: Vec::new(),
                profiles_lfps: Vec::new(),
                geometry_recovery: BTreeMap::new(),
                junction_regeneration: BTreeMap::new(),
                counts: topology_counts(traffic),
                infeasibility_report: Some(geom::InfeasibilityReport::render(
                    entries,
                    source,
                    weld_records,
                    survey_base,
                    geometry.direction,
                )),
            },
            cuts,
        ));
    }

    let model = builder.finish()?;
    let mut buffer = re::RoadEditingSourceWriter::new(&limits).write(model)?;
    if prove {
        // 编制方对按范围计算的通行段负责。正式发布前还须从最终制品重算并逐项比对。
        buffer.bind_verified_passages(DOCUMENT_KEY, &limits)?;
    }
    #[cfg(test)]
    if matches!(mode, RecoveryMode::Network) {
        observe::record_source(buffer.as_bytes());
    }
    let mut programs = recovery::SourcePrograms::new(buffer.as_bytes(), &limits);
    for (id, candidate) in &recovered {
        let key = edge_key(id);
        let owner = if internal_lanes.contains(id) {
            re::RoadEditingCurveOwner::ExplicitEdge(&key)
        } else {
            re::RoadEditingCurveOwner::Alignment(&key)
        };
        programs.check(id, owner, &candidate.repaired.program)?;
    }
    let mut unit = CompilationUnitBuilder::new(limits.clone());
    unit.add_road_editing_module(
        re::RoadEditingModuleInput::try_new(DOCUMENT_KEY, buffer.as_bytes(), None)
            .map_err(|error| CheckFault::ModuleInputInvalid.because(format!("{error:?}")))?,
    )?;
    let output = Compiler::new().compile(unit.build()?).map_err(|bundle| {
        let message = cuts.compile_error(&bundle, arrivals, &traffic.lane_graph.edges);
        CheckFault::CompilationRejected.diagnosed(bundle, message)
    })?;
    recovery::check_bindings(&output, traffic, geometry.keys, &cuts)?;
    let network_lfca = emit_lfca(&output)?;
    let mut geometry_recovery = match geometry.arrival_programs {
        Some(plan) => plan.verify(traffic, &cuts, &output, &mut programs, arrivals, geometry)?,
        None => BTreeMap::new(),
    };
    let has_arrival_repair = !geometry_recovery.is_empty();
    let has_external_repair = recovered.keys().any(|id| !internal_lanes.contains(id));
    let has_shape_repair = recovered.values().any(|c| {
        c.observation.strict_branch
            || c.observation.source_deviation.is_some()
            || geom::recovery::paired::is_paired(&c.observation)
    });
    let strict = match mode {
        RecoveryMode::Network
            if geometry.requests.is_some()
                && geometry.direction == GeometryDirectionProfile::Compact5Deg =>
        {
            // 有无可替换程序只影响联选资格，不能使同组的普通内边漏过初检。
            recovered
                .iter()
                .filter(|(id, c)| {
                    internal_lanes.contains(*id)
                        && c.observation.source_deviation.is_none()
                        && !geom::recovery::paired::is_paired(&c.observation)
                })
                .map(|(id, _)| id.clone())
                .collect()
        }
        RecoveryMode::Recheck { active, .. } => (*active).clone(),
        _ => BTreeSet::new(),
    };
    // 已选定的到达候选要从制品读回发布几何，逐条核对。
    let spatial = if has_external_repair
        || has_arrival_repair
        || has_shape_repair
        || !strict.is_empty()
        || geometry.regeneration.is_some()
    {
        laneflow_static_network::SpatialBuildOption::RetainAvailable
    } else {
        laneflow_static_network::SpatialBuildOption::Omit
    };
    let revision =
        crate::convert::routes::compiled::checked_revision_with_spatial(&network_lfca, spatial)?;
    recovery::check_published_bindings(&output, &revision)?;
    junction_regeneration::verify_published_sizes(
        &revision,
        &profiles_lfps,
        traffic,
        cuts.count(),
    )?;
    check_approved_curves(geometry, traffic, &output, &revision, &cuts, arrivals)?;
    if let Some(plan) = geometry.arrival_programs {
        plan.verify_strict_readback(traffic, &cuts, &revision, arrivals, geometry)?;
    }
    if let Some(plan) = geometry.regeneration {
        cuts.verify_retained_arrivals(&revision, plan.source_parts, |id| {
            plan.original_arrival_geometry
                .get(id)
                .map(|(length, spatial)| (*length, spatial))
        })?;
    }
    if !strict.is_empty() {
        let conflicts = recovery::shape::strict_conflicts(
            traffic, geometry, &revision, &cuts, &strict, &shared,
        )?;
        if !conflicts.is_empty() {
            if !matches!(mode, RecoveryMode::Network) {
                return Err(CheckFault::StrictBranchChanged.because(format!(
                    "split or merge changed after joint selection: {:?}",
                    conflicts[0]
                )));
            }
            // 初次整件仅用来发现反证。释放大块制品，再逐组实编并对原范围做一次完整终验。
            drop((revision, network_lfca, output, programs, geometry_recovery));
            drop(buffer);
            let choices = joint.select(
                traffic,
                geometry,
                internal_lanes,
                arrivals,
                &recovered,
                &conflicts,
            )?;
            drop((recovered, joint, shared, cuts));
            return compile_graph(
                traffic,
                geometry,
                None,
                weld_records,
                &RecoveryMode::Recheck {
                    choices: &choices,
                    active: &strict,
                },
                internal_lanes,
                arrivals,
            );
        }
    }
    let mut shape_readback = if has_shape_repair {
        recovery::shape::check(traffic, geometry, &revision, &cuts, &recovered, &shared)?
    } else {
        BTreeMap::new()
    };
    if !recovered.is_empty() {
        for edge in &traffic.lane_graph.edges {
            if let Some(candidate) = recovered.remove(&edge.id) {
                let length_mm = if !internal_lanes.contains(&edge.id) {
                    recovery::check_external_geometry(
                        &revision,
                        edge,
                        &candidate.repaired.program,
                        geometry.curves[edge.id.as_str()],
                        &cuts,
                        arrivals,
                        geometry.source_interval(edge),
                    )?
                } else {
                    recovery::check_compiled(&output, &edge.id, &candidate.repaired.program)?
                };
                geometry_recovery.insert(
                    edge.id.clone(),
                    super::report::RecoveredEdge {
                        shape_readback: shape_readback.remove(&edge.id),
                        measurement: Box::new(candidate.observation),
                        source_length_m: edge.length,
                        compiled_length_mm: length_mm,
                        source_length_delta_m: f64::from(length_mm) / 1_000.0 - edge.length,
                    },
                );
            } else if !matches!(mode, RecoveryMode::Network) && !shared.contains(edge.id.as_str()) {
                let original = geometry.repair(&edge.id)?;
                recovery::check_fixed(&output, &edge.id, &original.program, &cuts)?;
            }
        }
    }
    if has_external_repair || has_arrival_repair || has_shape_repair {
        arrival_recovery::revision_windows(traffic, &cuts, &revision, &geometry_recovery)?;
    }

    let mut counts = topology_counts(traffic);
    counts.lane_edges += cuts.count();
    Ok((
        TopologyArtifacts {
            network_lfca,
            profiles_lfps,
            geometry_recovery,
            junction_regeneration: BTreeMap::new(),
            counts,
            infeasibility_report: None,
        },
        cuts,
    ))
}

fn check_approved_curves(
    geometry: EdgeGeometry<'_>,
    traffic: &TrafficPackage,
    compiled: &CompilationOutput,
    revision: &laneflow_static_network::SharedNetworkRevision,
    cuts: &LaneCuts,
    arrivals: &Arrivals,
) -> Result<()> {
    let Some(plan) = geometry.regeneration else {
        return Ok(());
    };
    let poses = revision.spatial().and_then(|s| s.lane_pose());
    for edge in &traffic.lane_graph.edges {
        let Some(approved) = plan.curves.get(&edge.id) else {
            continue;
        };
        if edge.road.is_some()
            && let Some(part) = geometry.retained_part(&edge.id)
        {
            recovery::check_external_geometry(
                revision,
                edge,
                &approved.program,
                geometry.curves[edge.id.as_str()],
                cuts,
                arrivals,
                [part.from_m, part.to_m],
            )?;
            continue;
        }
        recovery::check_compiled(compiled, &edge.id, &approved.program)?;
        let key = edge_key(&edge.id);
        let ordinal = crate::convert::routes::compiled::edge_ordinal(revision, &key);
        let geometry = ordinal.and_then(|ordinal| poses?.lane_geometry(ordinal));
        let expected = geom::recovery::line_points(&approved.program);
        if !geometry.zip(expected).is_some_and(|(shape, points)| {
            shape
                .points()
                .iter()
                .map(|p| [p.x, p.y, p.z].map(f32::to_bits))
                .eq(points.iter().map(|p| p.map(|c| (c as f32).to_bits())))
        }) {
            return Err(CheckFault::RegeneratedGeometryChanged.at(
                [&key],
                format!("approved connector {key:?} differs in LFCA"),
            ));
        }
    }
    Ok(())
}

fn topology_counts(traffic: &TrafficPackage) -> TopologyCounts {
    TopologyCounts {
        lane_edges: traffic.lane_graph.edges.len() as u64,
        junctions: traffic.junctions.len() as u64,
        movements: traffic.movements.len() as u64,
        maneuver_paths: traffic.maneuver_paths.len() as u64,
        vehicle_profiles: traffic.vehicle_profiles.len() as u64,
        signal_controllers: traffic.signals.controllers.len() as u64,
        signal_groups: traffic.signals.groups.len() as u64,
        signal_phases: traffic
            .signals
            .controllers
            .iter()
            .map(|controller| controller.phases.len() as u64)
            .sum(),
        stop_lines: traffic.signals.stop_lines.len() as u64,
        maneuver_gates: traffic.signals.maneuver_gates.len() as u64,
        parking_registry_empty: true,
        dropped_point_stub_edges: traffic.dropped_point_stub_edges,
    }
}

/// Strip the `sumo:` prefix; internal lanes (`:J_0_0`) become `int:J_0_0` so keys
/// start with an alphanumeric byte as the token grammar requires.
pub(crate) fn edge_key(laneflow_id: &str) -> String {
    let raw = bare(laneflow_id);
    if let Some(rest) = raw.strip_prefix(':') {
        token(&format!("int:{rest}"))
    } else {
        token(raw)
    }
}

fn bare(laneflow_id: &str) -> &str {
    laneflow_id
        .strip_prefix(SUMO_ID_PREFIX)
        .unwrap_or(laneflow_id)
}

/// Sanitize one id for the token grammar.
///
/// Two rules from `external_token_violation` (compiler source.rs):
/// - `#` (SUMO split-edge marker) is not a token byte; `.` never appears in
///   LuST source ids, so `#` -> `.` is collision-free and reversible.
/// - First byte must be alphanumeric; LuST edge/junction ids start with `-`
///   (or `:` for internal lanes, handled by `edge_key` before this point).
///   Prepending `x` is collision-free for this source: no LuST id matches
///   `^x[^A-Za-z0-9]` (verified against the pinned net).
fn token(raw: &str) -> String {
    let mapped = raw.replace('#', ".");
    if mapped
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
    {
        mapped
    } else {
        format!("x{mapped}")
    }
}

/// `bare` + `token`: sanitize any non-edge key (junction, profile, signal, ...).
pub(crate) fn id_key(laneflow_id: &str) -> String {
    token(bare(laneflow_id))
}

fn edge_ref(key: &str) -> Result<re::LaneEdgeReference> {
    Ok(re::LaneEdgeReference::local(key)?)
}

fn direct_successors<'a>(
    traffic: &'a TrafficPackage,
    cuts: &LaneCuts,
) -> Result<BTreeMap<&'a str, Vec<re::LaneEdgeReference>>> {
    let mut targets = BTreeMap::<&str, Vec<String>>::new();
    for path in &traffic.maneuver_paths {
        if path.internal_edge_ids.is_empty() {
            targets
                .entry(path.entry_edge_id.as_str())
                .or_default()
                .push(cuts.head_key(&path.exit_edge_id));
        }
    }
    targets
        .into_iter()
        .map(|(entry, mut exits)| {
            exits.sort_unstable();
            exits.dedup();
            Ok((
                entry,
                exits
                    .iter()
                    .map(|key| edge_ref(key))
                    .collect::<Result<_>>()?,
            ))
        })
        .collect()
}

fn add_profiles(
    builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
    traffic: &TrafficPackage,
    survey_only: bool,
) -> Result<Vec<u8>> {
    builder.add_declaration(re::RoadEditingDeclaration::ParticipantClass(
        re::ParticipantClassInput::try_new(PARTICIPANT_CLASS_PARENT_KEY)?,
    ))?;
    builder.add_declaration(re::RoadEditingDeclaration::ParticipantClass(
        re::ParticipantClassInput::try_new(PARTICIPANT_CLASS_KEY)?.with_extends(
            re::ParticipantClassReference::local(PARTICIPANT_CLASS_PARENT_KEY)?,
        ),
    ))?;
    if survey_only {
        return Ok(Vec::new());
    }
    compile_profiles(&traffic.vehicle_profiles)
}

pub(crate) fn compile_profiles(
    profiles: &[crate::output::model::VehicleProfile],
) -> Result<Vec<u8>> {
    let keys: Vec<_> = profiles.iter().map(|p| id_key(&p.id)).collect();
    let mut rows = Vec::with_capacity(keys.len());
    for (profile, key) in profiles.iter().zip(&keys) {
        let iidm = laneflow_compiler::IidmVehicleProfileInput {
            length_meters: profile.length,
            desired_speed_meters_per_second: profile.desired_speed,
            min_gap_meters: profile.min_gap,
            time_headway_seconds: profile.time_headway,
            max_acceleration_meters_per_second_squared: profile.max_acceleration,
            comfortable_deceleration_meters_per_second_squared: profile.comfortable_deceleration,
            emergency_deceleration_meters_per_second_squared: profile.emergency_deceleration,
        };
        let Some(geometry) = profile.geometry else {
            return Err(ModelFault::VehicleGeometryMissing.at(
                [profile.id.to_string()],
                format!(
                    "vType {}: missing laneflow.geometry.configuration and vehicle geometry",
                    profile.id
                ),
            ));
        };
        rows.push(laneflow_compiler::VehicleProfileInput {
            vehicle_profile_key: key,
            participant_class: laneflow_compiler::ParticipantClassReference::local(
                PARTICIPANT_CLASS_KEY,
            ),
            iidm,
            geometry,
        });
    }
    laneflow_compiler::profile_set::compile_profile_set(LUST_NAMESPACE, &rows, FormatLimits::HARD)
        .map(|p| p.bytes().to_vec())
        .map_err(|e| CheckFault::CompilationRejected.because(format!("LFPS: {e}")))
}

#[derive(Clone, Copy)]
struct EdgeGeometry<'a> {
    mapping_neighbors: Option<&'a std::cell::RefCell<std::collections::BTreeSet<String>>>,
    full_traffic: &'a TrafficPackage,
    requests: Option<&'a crate::convert::junction::RequestBindings>,
    enable_shape: bool,
    curves: &'a HashMap<&'a str, &'a crate::output::model::SpatialEdge>,
    regeneration: Option<RegeneratedGeometry<'a>>,
    approaches: &'a HashSet<&'a str>,
    internal_lanes: &'a HashSet<String>,
    clamps: &'a geom::BoundaryClamps,
    keys: &'a HashMap<String, PathKeys>,
    arrival_programs: Option<&'a arrival_recovery::Plan<'a>>,
    pinned_layout: bool,
    direction: GeometryDirectionProfile,
}

impl<'a> EdgeGeometry<'a> {
    fn retained_part(&self, id: &str) -> Option<&'a junction_regeneration::SourcePart> {
        self.regeneration?
            .source_parts
            .get(id)
            .filter(|part| part.lane == id)
    }

    fn source_interval(&self, lane: &LaneEdge) -> [f64; 2] {
        self.retained_part(&lane.id)
            .map_or([0.0, lane.length], |part| [part.from_m, part.to_m])
    }

    fn repair(&self, id: &str) -> Result<geom::RepairedCurve> {
        if let Some(curve) = self.regeneration.and_then(|plan| plan.curves.get(id)) {
            return Ok(curve.clone());
        }
        if let Some(program) = self.arrival_programs.and_then(|p| p.selected.get(id)) {
            return Ok(program.repaired.clone());
        }
        let spatial = self.curves.get(id).ok_or_else(|| {
            ModelFault::LaneCenterlineMissing.at(
                [id.to_string()],
                format!("lane edge {id:?} has no spatial centerline"),
            )
        })?;
        geom::repair_curve(
            &spatial.centerline.points,
            geom::Corners::of(!self.internal_lanes.contains(id)),
            self.clamps.at_start(id),
            self.clamps.at_finish(id),
            self.clamps.source_at_start(id),
            self.clamps.source_at_finish(id),
        )
    }

    /// 车道的发射程序。有到达请求的外部车道，在原程序上把紧邻折点的到达站位设为折点；
    /// 站位建立不了对应或调整不成立时保持原程序。
    ///
    /// 重新生成方案批准的程序和已选定的恢复程序在登记前已经按同一套站位核对过，
    /// 这里原样取用：选定、试编、发射和读回用的是同一份程序。
    fn program(&self, lane: &LaneEdge, arrivals: &Arrivals) -> Result<geom::RepairedCurve> {
        let base = self.repair(&lane.id)?;
        let registered = self
            .regeneration
            .is_some_and(|plan| plan.curves.contains_key(&lane.id))
            || self
                .arrival_programs
                .is_some_and(|plan| plan.selected.contains_key(&lane.id));
        if registered {
            return Ok(base);
        }
        let adjusted =
            geom::recovery::arrival::station_knots(&base.program, self.direction, |program| {
                self.arrival_stations(lane, arrivals, program)
                    .filter(|stations| !stations.is_empty())
            })?;
        Ok(adjusted.unwrap_or(base))
    }

    /// 一条车道在保留区间内的到达请求，以来源比例表示，按站位升序。
    fn arrival_requests(&self, lane: &LaneEdge, arrivals: &Arrivals) -> Vec<f64> {
        lane.road
            .as_ref()
            .filter(|_| lane.passenger.allowed)
            .and_then(|road| arrivals.roads.get(road))
            .map(|road| arrival::arrival_fractions(&road.vehicles_at, self.source_interval(lane)))
            .unwrap_or_default()
    }

    /// 一个程序上全部到达切点的站位（吸附到折点之前），与切点登记用同一套对应关系。
    /// 车道没有到达请求时为空；程序在到达点上建立不了对应时为 `None`。
    fn arrival_stations(
        &self,
        lane: &LaneEdge,
        arrivals: &Arrivals,
        program: &re::RoadEditingCurveProgram,
    ) -> Option<Vec<f64>> {
        let requested = self.arrival_requests(lane, arrivals);
        if requested.is_empty() {
            return Some(Vec::new());
        }
        let spatial = self.curves.get(lane.id.as_str())?;
        let map = arrival::StationMap::locate(spatial, program, 0., requested.clone())?;
        Some(requested.iter().map(|&f| map.station(f)).collect())
    }

    /// 严格恢复候选的位置资格，所有候选生成方式共用：整条车道按共同点分段对应后离来源
    /// 至多 50 mm，并且每个到达点上都能建立对应。合格时返回全部到达切点的站位。
    ///
    /// 切点切出的线段是否合法不在这里判定：生成器自己的到达调整要从切点尚不合法的候选
    /// 出发。生成器随后按这些站位给候选定稿；登记、试编、发射和读回用的都是定稿后的程序，
    /// [`Self::program`] 不再改动它。
    fn locate_strict_candidate(
        &self,
        lane: &LaneEdge,
        arrivals: &Arrivals,
        program: &re::RoadEditingCurveProgram,
    ) -> Option<Vec<f64>> {
        let spatial = self.curves.get(lane.id.as_str())?;
        let map = arrival::StationMap::locate_along(spatial, program, 0.)?;
        // 整条车道都在上限之内，其中的到达点也在，不必再建立一次对应。
        let requested = self.arrival_requests(lane, arrivals);
        Some(requested.iter().map(|&f| map.station(f)).collect())
    }
}

struct EmittedEdges<'a> {
    cuts: LaneCuts,
    recovered: BTreeMap<String, geom::recovery::Candidate>,
    shared: HashSet<&'a str>,
    joint: recovery::StrictJoint,
}

fn add_edges<'a>(
    builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
    traffic: &'a TrafficPackage,
    geometry_sources: EdgeGeometry<'_>,
    mut diagnostics: Option<&mut Vec<geom::InfeasibilityDiagnosis>>,
    internal_lanes: &HashSet<String>,
    arrivals: &Arrivals,
    mode: &RecoveryMode<'_>,
) -> Result<EmittedEdges<'a>> {
    let mut recovered = BTreeMap::new();
    let mut joint = recovery::StrictJoint::default();
    let EdgeGeometry {
        curves: curve_by_edge,
        approaches: approach_edges,
        ..
    } = geometry_sources;
    #[cfg(test)]
    let clamps = geometry_sources.clamps;
    let mut cuts = LaneCuts::default();
    let mut standalone = HashMap::new();
    let frame = re::CanonicalFrameReference::local(LUST_FRAME_ID)?;
    let groups = if diagnostics.is_none() {
        let groups =
            corridors::parallel_groups(&traffic.lane_graph.edges, geometry_sources, arrivals)?;
        #[cfg(test)]
        if matches!(mode, RecoveryMode::Network) {
            observe::record_corridors(
                groups
                    .values()
                    .filter_map(|g| g.as_ref().map(|group| group.lanes.as_slice())),
            );
        }
        groups
    } else {
        HashMap::new()
    };
    // 契约比对插桩（LUST_LENGTH_DEBUG）：打印声明 @length 与发射量化弧长
    // 偏差超 5mm 的车道，用于 pinned 全网实测偏差分布（容差定值依据）。
    let length_debug = std::env::var_os("LUST_LENGTH_DEBUG").is_some();
    for edge in &traffic.lane_graph.edges {
        let key = edge_key(&edge.id);
        let spatial = curve_by_edge.get(edge.id.as_str()).ok_or_else(|| {
            ModelFault::LaneCenterlineMissing.at(
                [edge.id.to_string()],
                format!("lane edge {:?} has no spatial centerline", edge.id),
            )
        })?;
        let override_candidate = match mode {
            RecoveryMode::Recheck { choices, .. } => choices.get(&edge.id),
            RecoveryMode::Assignment(choices) => choices
                .iter()
                .find(|(id, _)| *id == edge.id)
                .map(|(_, candidate)| *candidate),
            RecoveryMode::Network => None,
        };
        let base = match override_candidate {
            Some(candidate) => {
                recovered.insert(edge.id.clone(), candidate.clone());
                Ok(candidate.repaired.clone())
            }
            None => geometry_sources.program(edge, arrivals),
        };
        let (geometry, quantized_arc) = match base {
            Ok(repaired) => {
                #[cfg(test)]
                if matches!(mode, RecoveryMode::Network) {
                    observe::record_edge(
                        &edge.id,
                        &spatial.centerline.points,
                        [clamps.at_start(&edge.id), clamps.at_finish(&edge.id)],
                        [
                            clamps.source_at_start(&edge.id),
                            clamps.source_at_finish(&edge.id),
                        ],
                        Ok(&repaired.program),
                    );
                }
                (repaired.program, Some(repaired.quantized_arc_meters))
            }
            Err(error) => {
                #[cfg(test)]
                if matches!(mode, RecoveryMode::Network) {
                    observe::record_edge(
                        &edge.id,
                        &spatial.centerline.points,
                        [clamps.at_start(&edge.id), clamps.at_finish(&edge.id)],
                        [
                            clamps.source_at_start(&edge.id),
                            clamps.source_at_finish(&edge.id),
                        ],
                        Err(&error),
                    );
                }
                let full = format!("lane edge {:?}: {error}", edge.id);
                if let Some(diagnostics) = diagnostics.as_mut() {
                    diagnostics.push(geom::classify_infeasible(
                        &edge.id,
                        &error,
                        internal_lanes.contains(edge.id.as_str()),
                    ));
                    (
                        geom::survey_fallback_program(&spatial.centerline.points)?,
                        None,
                    )
                } else {
                    if !matches!(mode, RecoveryMode::Network) {
                        return Err(error
                            .within(full)
                            .rejected(crate::RejectionCode::LaneNotEmittable, [edge.id.as_str()]));
                    }
                    // 同分量的其余失败边复用整组终验过的程序。
                    if !recovered.contains_key(&edge.id) {
                        let assignment = recovery::recover_with_joint(
                            traffic,
                            geometry_sources,
                            internal_lanes,
                            arrivals,
                            &groups,
                            &edge.id,
                            &mut joint,
                        )
                        .map_err(|why| {
                            let text = format!("{full}; S1: {why}");
                            why.within(text).rejected(
                                crate::RejectionCode::LaneNotEmittable,
                                [edge.id.as_str()],
                            )
                        })?;
                        for (id, choice) in assignment {
                            if let Some(existing) = recovered.get(&id)
                                && (existing.observation != choice.observation
                                    || geom::recovery::line_points(&existing.repaired.program)
                                        != geom::recovery::line_points(&choice.repaired.program))
                            {
                                return Err(ModelFault::RecoveryProgramsDisagree.at(
                                    [id.to_string()],
                                    format!(
                                        "{id}: overlapping components selected different programs"
                                    ),
                                ));
                            }
                            recovered.insert(id, choice);
                        }
                    }
                    let candidate = &recovered[&edge.id];
                    (
                        candidate.repaired.program.clone(),
                        Some(candidate.repaired.quantized_arc_meters),
                    )
                }
            }
        };
        if let Some(arc) = quantized_arc {
            // 契约显式比对（§3.1 LaneEdge.length 取 @length）：声明值与编译
            // 产物几何弧长的偏差超灾难天花板即 fail-closed 报车道 id。容差
            // 推导见 DECLARED_ARC_DIVERGENCE_CEILING_METERS——pinned 源自身
            // 漂移使紧校验不存在，本检查只拒灾难级错配。
            let delta = (edge.length - arc).abs();
            if delta > DECLARED_ARC_DIVERGENCE_CEILING_METERS {
                return Err(ModelFault::LaneLengthDiverges.at(
                    [edge.id.to_string()],
                    format!(
                        "lane {:?} declared length {:.5} m diverges from the emitted canonical \
                     arc {:.5} m by {:.5} m, beyond the {:.0} m catastrophe ceiling",
                        edge.id, edge.length, arc, delta, DECLARED_ARC_DIVERGENCE_CEILING_METERS
                    ),
                ));
            }
            if length_debug && delta > 0.005 {
                eprintln!(
                    "LUSTLEN {} declared={:.5} arc={:.5} delta={:.5}",
                    edge.id, edge.length, arc, delta
                );
            }
        }
        if !edge.passenger.allowed && diagnostics.is_none() {
            builder.add_declaration(re::RoadEditingDeclaration::AccessRule(
                re::AccessRuleInput::try_new(
                    format!("deny-car-{key}"),
                    re::RoadEditingAccessTarget::LaneEdge(edge_ref(&key)?),
                    laneflow_static_contract::AccessEffect::Deny,
                    vec![re::ParticipantClassReference::local(PARTICIPANT_CLASS_KEY)?],
                    0,
                )?,
            ))?;
        }
        if let Some(group) = groups.get(edge.id.as_str()) {
            if let Some(group) = group {
                group.emit(
                    builder,
                    &frame,
                    geometry,
                    geometry_sources,
                    arrivals,
                    &mut cuts,
                )?;
            }
            continue;
        }
        if recovered
            .get(&edge.id)
            .is_some_and(|c| c.observation.source_deviation.is_some())
        {
            let interval = geometry_sources.source_interval(edge);
            cuts.map_recovered_lane(arrivals, edge, spatial, (&geometry, &key), interval)?;
        } else if let Some(part) = geometry_sources.retained_part(&edge.id) {
            cuts.map_retained_lane(arrivals, edge, spatial, (&geometry, &key, 0.0), part)?;
        } else {
            cuts.map_lane(arrivals, edge, spatial, &geometry, &key, 0.0)?;
        }
        // 外部边从走廊取得坐标系，包括没有进出机动或没有可信终点映射的车道。
        // 只有机动内部的显式几何可以从入口及出口推导坐标系。
        if approach_edges.contains(edge.id.as_str())
            || (diagnostics.is_none() && edge.road.is_some())
        {
            add_single_lane(builder, &frame, geometry, &key, edge, &cuts, 0)?;
        } else {
            standalone.insert(edge.id.as_str(), geometry);
        }
    }
    let mut direct = direct_successors(traffic, &cuts)?;
    for edge in &traffic.lane_graph.edges {
        let tail = edge_key(&edge.id);
        let lane = cuts.lane(&edge.id);
        for (i, cut) in lane.iter().enumerate() {
            let next = lane.get(i + 1).map_or(tail.as_str(), |c| &c.key);
            builder.add_declaration(re::RoadEditingDeclaration::LaneEdge(
                re::LaneEdgeInput::try_new(
                    &cut.key,
                    edge.speed_limit,
                    vec![edge_ref(next)?],
                    None,
                )?,
            ))?;
        }
        builder.add_declaration(re::RoadEditingDeclaration::LaneEdge(
            re::LaneEdgeInput::try_new(
                &tail,
                edge.speed_limit,
                direct.remove(edge.id.as_str()).unwrap_or_default(),
                standalone.remove(edge.id.as_str()),
            )?,
        ))?;
    }
    Ok(EmittedEdges {
        cuts,
        recovered,
        joint,
        shared: groups.into_keys().collect(),
    })
}

fn add_single_lane(
    builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
    frame: &re::CanonicalFrameReference,
    geometry: re::RoadEditingCurveProgram,
    key: &str,
    edge: &crate::output::model::LaneEdge,
    cuts: &LaneCuts,
    part: usize,
) -> Result<()> {
    let corridor_key = format!("{key}.road");
    let section = re::RoadSectionReference::owner_scoped(vec![corridor_key.clone()], "section")?;
    let lane = re::AuthoringLaneReference::owner_scoped(
        vec![corridor_key.clone(), "section".to_owned()],
        "lane",
    )?;
    builder.add_alignment(re::RoadAlignmentInput::try_new(
        key,
        frame.clone(),
        geometry,
    )?)?;
    builder.add_declaration(re::RoadEditingDeclaration::RoadCorridor(
        re::RoadCorridorInput::try_new(
            &corridor_key,
            re::RoadAlignmentReference::try_new(key)?,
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
    builder.add_declaration(re::RoadEditingDeclaration::AuthoringLane(cuts.split_part(
        &edge.id,
        part,
        re::AuthoringLaneInput::try_new(
            "lane",
            edge_ref(key)?,
            re::RoadEditingLaneDirection::Forward,
            re::LinearWidthProfile::try_new(edge.width, edge.width)?,
            None,
            section,
        )?,
    )?))?;
    Ok(())
}

/// Local movement key within its junction owner: `sumo:J:A-to-B` -> `A-to-B`.
fn movement_key(junction_key: &str, movement_id: &str) -> Result<String> {
    let with_prefix = format!("{junction_key}:");
    let bare_id = token(bare(movement_id));
    let local = bare_id.strip_prefix(with_prefix.as_str()).ok_or_else(|| {
        ModelFault::MovementIdPrefix.at([movement_id.to_string()], format!(
            "movement id {movement_id:?} does not start with its junction prefix {with_prefix:?}"
        ))
    })?;
    // 剥离路口前缀后，本地键仍以带 `-` 前缀的边路 id 开头，需再过一次首字节规则。
    Ok(token(local))
}

/// Owner chain `(junction_key, movement_key, path_key)` for every ManeuverPath,
/// plus per-movement deterministic path ordinals.
struct PathKeys {
    junction_key: String,
    movement_key: String,
    path_key: String,
}

fn path_keys(traffic: &TrafficPackage) -> Result<HashMap<String, PathKeys>> {
    let junction_by_movement: HashMap<&str, String> = traffic
        .movements
        .iter()
        .map(|movement| (movement.id.as_str(), id_key(&movement.junction_id)))
        .collect();
    let mut ordinals: HashMap<&str, u64> = HashMap::new();
    let mut keys = HashMap::with_capacity(traffic.maneuver_paths.len());
    for path in &traffic.maneuver_paths {
        let junction_key = junction_by_movement
            .get(path.movement_id.as_str())
            .ok_or_else(|| {
                ModelFault::ManeuverMovementUnknown.at(
                    [path.id.to_string()],
                    format!(
                        "ManeuverPath {:?} references unknown movement {:?}",
                        path.id, path.movement_id
                    ),
                )
            })?
            .to_string();
        let movement_key = movement_key(&junction_key, &path.movement_id)?;
        let ordinal = ordinals.entry(path.movement_id.as_str()).or_insert(0);
        let path_key = format!("path-{ordinal}");
        *ordinal += 1;
        keys.insert(
            path.id.clone(),
            PathKeys {
                junction_key,
                movement_key,
                path_key,
            },
        );
    }
    #[cfg(test)]
    s1::preserve_path_keys(&mut keys);
    Ok(keys)
}

fn path_ref(keys: &PathKeys) -> Result<re::ManeuverPathReference> {
    Ok(re::ManeuverPathReference::owner_scoped(
        vec![keys.junction_key.clone(), keys.movement_key.clone()],
        &keys.path_key,
    )?)
}

fn add_junctions(
    builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
    traffic: &TrafficPackage,
    cuts: &LaneCuts,
    path_keys: &HashMap<String, PathKeys>,
) -> Result<()> {
    for junction in &traffic.junctions {
        let junction_key = id_key(&junction.id);
        let mut approaches: Vec<String> = Vec::new();
        let mut internals: Vec<String> = Vec::new();
        for path in traffic
            .maneuver_paths
            .iter()
            .filter(|path| path_keys[&path.id].junction_key == junction_key)
        {
            approaches.push(edge_key(&path.entry_edge_id));
            approaches.push(cuts.head_key(&path.exit_edge_id));
            internals.extend(path.internal_edge_ids.iter().map(|id| edge_key(id)));
        }
        approaches.sort();
        approaches.dedup();
        internals.sort();
        internals.dedup();
        builder.add_declaration(re::RoadEditingDeclaration::Junction(
            re::JunctionInput::try_new(
                junction_key,
                approaches
                    .iter()
                    .map(|key| edge_ref(key))
                    .collect::<Result<Vec<_>>>()?,
                internals
                    .iter()
                    .map(|key| edge_ref(key))
                    .collect::<Result<Vec<_>>>()?,
            )?,
        ))?;
    }
    for movement in &traffic.movements {
        let junction_key = id_key(&movement.junction_id);
        builder.add_declaration(re::RoadEditingDeclaration::Movement(
            re::MovementInput::try_new(
                movement_key(&junction_key, &movement.id)?,
                re::JunctionReference::local(junction_key)?,
                token(&movement.from_road_edge_id),
                token(&movement.to_road_edge_id),
            )?,
        ))?;
    }
    for path in &traffic.maneuver_paths {
        let keys = &path_keys[&path.id];
        builder.add_declaration(re::RoadEditingDeclaration::ManeuverPath(
            re::ManeuverPathInput::try_new(
                &keys.path_key,
                re::MovementReference::owner_scoped(
                    vec![keys.junction_key.clone()],
                    &keys.movement_key,
                )?,
                edge_ref(&edge_key(&path.entry_edge_id))?,
                path.internal_edge_ids
                    .iter()
                    .map(|id| edge_ref(&edge_key(id)))
                    .collect::<Result<Vec<_>>>()?,
                edge_ref(&cuts.head_key(&path.exit_edge_id))?,
            )?,
        ))?;
    }
    Ok(())
}

fn aspect(value: &str) -> Result<SignalAspect> {
    match value {
        "green" => Ok(SignalAspect::Green),
        "yellow" => Ok(SignalAspect::Yellow),
        "red" => Ok(SignalAspect::Red),
        other => Err(ModelFault::SignalAspectUnsupported
            .because(format!("unsupported signal aspect {other:?}"))),
    }
}

fn first_gate_transitions(gates: &[ManeuverGate]) -> Result<HashMap<&str, u32>> {
    let mut first = HashMap::<&str, u32>::with_capacity(gates.len());
    let mut transitions = HashSet::with_capacity(gates.len());
    for gate in gates {
        let path = gate.maneuver_path_id.as_str();
        let transition = gate.transition_index;
        if !transitions.insert((path, transition)) {
            return Err(ModelFault::ManeuverGateRepeated.at(
                [path.to_string()],
                format!("ManeuverPath {path:?} has more than one gate at transition {transition}"),
            ));
        }
        first
            .entry(path)
            .and_modify(|current| *current = (*current).min(transition))
            .or_insert(transition);
    }
    Ok(first)
}

fn maneuver_gate_key(first_transition: u32, transition: u32) -> Cow<'static, str> {
    if transition == first_transition {
        Cow::Borrowed("gate")
    } else {
        Cow::Owned(format!("gate-{transition}"))
    }
}

fn add_signals(
    builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
    traffic: &TrafficPackage,
    path_keys: &HashMap<String, PathKeys>,
) -> Result<()> {
    let signals = &traffic.signals;
    let first_transitions = first_gate_transitions(&signals.maneuver_gates)?;
    if signals.controllers.is_empty()
        && (!signals.groups.is_empty()
            || signals
                .maneuver_gates
                .iter()
                .any(|gate| gate.signal_control.group_id().is_some())
            || signals.stop_lines.iter().any(|stop| {
                !signals
                    .maneuver_gates
                    .iter()
                    .any(|gate| gate.stop_line_id == stop.id)
            }))
    {
        return Err(ModelFault::SignalsWithoutController.because(
            "signals declare signal control or an unbound stop line without any controller",
        ));
    }

    for stop_line in &signals.stop_lines {
        builder.add_declaration(re::RoadEditingDeclaration::StopLine(
            re::StopLineInput::try_new(
                id_key(&stop_line.id),
                edge_ref(&edge_key(&stop_line.edge_id))?,
            )?,
        ))?;
    }
    for group in &signals.groups {
        builder.add_declaration(re::RoadEditingDeclaration::SignalGroup(
            re::SignalGroupInput::try_new(id_key(&group.id))?,
        ))?;
    }
    for controller in &signals.controllers {
        let controller_key = id_key(&controller.id);
        for phase in &controller.phases {
            let states = phase
                .states
                .iter()
                .map(|state| {
                    Ok(re::RoadEditingSignalPhaseState::try_new(
                        re::SignalGroupReference::local(id_key(&state.group_id))?,
                        aspect(state.aspect)?,
                    )?)
                })
                .collect::<Result<Vec<_>>>()?;
            builder.add_declaration(re::RoadEditingDeclaration::SignalPhase(
                re::SignalPhaseInput::try_new(
                    phase_key(&controller_key, &phase.id)?,
                    phase.duration_ms,
                    states,
                    re::SignalControllerReference::local(controller_key.as_str())?,
                )?,
            ))?;
        }
        builder.add_declaration(re::RoadEditingDeclaration::SignalController(
            re::SignalControllerInput::try_new(
                controller_key.as_str(),
                controller.offset_ms,
                controller
                    .group_ids
                    .iter()
                    .map(|id| Ok(re::SignalGroupReference::local(id_key(id))?))
                    .collect::<Result<Vec<_>>>()?,
                controller
                    .phases
                    .iter()
                    .map(|phase| phase_ref(&controller.id, &phase.id))
                    .collect::<Result<Vec<_>>>()?,
            )?,
        ))?;
    }

    for gate in &signals.maneuver_gates {
        let keys = path_keys.get(&gate.maneuver_path_id).ok_or_else(|| {
            ModelFault::GateManeuverUnknown.at(
                [gate.id.to_string()],
                format!(
                    "ManeuverGate {:?} references unknown ManeuverPath {:?}",
                    gate.id, gate.maneuver_path_id
                ),
            )
        })?;
        let gate_key = maneuver_gate_key(
            first_transitions[gate.maneuver_path_id.as_str()],
            gate.transition_index,
        );
        let signal_control = match gate.signal_control.group_id() {
            Some(id) => re::RoadEditingSignalControl::SignalGroup(re::SignalGroupReference::local(
                id_key(id),
            )?),
            None => re::RoadEditingSignalControl::None,
        };
        builder.add_declaration(re::RoadEditingDeclaration::ManeuverGate(
            re::ManeuverGateInput::try_new(
                gate_key.as_ref(),
                path_ref(keys)?,
                gate.transition_index,
                re::StopLineReference::local(id_key(&gate.stop_line_id))?,
                signal_control,
            )?,
        ))?;
    }
    Ok(())
}

/// 相位在所属控制器内的键。
fn phase_key(controller_key: &str, phase_id: &str) -> Result<String> {
    let bare_id = token(bare(phase_id));
    bare_id
        .strip_prefix(with_prefix(controller_key).as_str())
        .map(str::to_owned)
        .ok_or_else(|| {
            ModelFault::SignalPhaseIdPrefix.at(
                [phase_id.to_string()],
                format!("signal phase id {phase_id:?} does not start with its controller prefix"),
            )
        })
}

fn phase_ref(controller_id: &str, phase_id: &str) -> Result<re::SignalPhaseReference> {
    let controller_key = id_key(controller_id);
    let key = phase_key(&controller_key, phase_id)?;
    Ok(re::SignalPhaseReference::owner_scoped(
        vec![controller_key],
        key,
    )?)
}

fn with_prefix(owner: &str) -> String {
    format!("{owner}:")
}

fn emit_lfca(output: &CompilationOutput) -> Result<Vec<u8>> {
    let provenance = PortableEmissionProvenance::try_new(COMPILER_BUILD_ID)
        .map_err(|error| CheckFault::ProvenanceInvalid.because(format!("{error:?}")))?;
    let candidate = emit_portable_candidate(
        output,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .map_err(|error| CheckFault::LfcaEmissionRejected.because(format!("{error:?}")))?;
    check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .map_err(|error| CheckFault::LfcaPostCheckRejected.because(format!("{error:?}")))?;
    Ok(candidate.canonical_artifact().bytes().to_vec())
}

fn diagnostics(bundle: &laneflow_compiler::DiagnosticBundle) -> String {
    bundle
        .diagnostics()
        .iter()
        .map(|diagnostic| {
            format!(
                "{} {:?}: {:?}",
                diagnostic.code().as_str(),
                diagnostic.stable_key(),
                diagnostic.payload()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl From<laneflow_compiler::DiagnosticBundle> for Error {
    fn from(value: laneflow_compiler::DiagnosticBundle) -> Self {
        let message = diagnostics(&value);
        CheckFault::RoadEditingSourceRejected.diagnosed(value, message)
    }
}

#[cfg(test)]
pub(crate) fn test_profiles(
    bytes: &[u8],
) -> std::sync::Arc<laneflow_static_network::CheckedParticipantProfileSet> {
    std::sync::Arc::new(
        laneflow_static_network::CheckedParticipantProfileSet::read(bytes, FormatLimits::HARD)
            .unwrap(),
    )
}

/// 仅测试的发射观察（#1084 S0-F）：在线程内显式开启时，记录本次转换的完整
/// 机动路径与每条车道图边的真实 `repair_curve` 结果（失败边记录原始错误，
/// 不记录诊断模式随后使用的占位程序）。未开启时不记录，也不改变发射行为。
#[cfg(test)]
pub(crate) mod observe {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use laneflow_compiler::road_editing as re;

    use crate::output::model::{ManeuverPath, Movement, TrafficPackage};

    pub(in crate::output) fn accepts_arrival_mapping(
        spatial: &crate::output::model::SpatialEdge,
        program: &re::RoadEditingCurveProgram,
    ) -> bool {
        super::arrival::StationMap::measure(spatial, program, 0.).is_some()
    }

    /// 一条车道图边的真实发射结果。
    pub(crate) enum EdgeEmission {
        Emitted(re::RoadEditingCurveProgram),
        Failed,
    }

    /// 一条边 `repair_curve` 的原样输入：规范坐标中心线与首/末边界钳制方向。
    pub(crate) struct EdgeInput {
        pub(crate) points: Vec<[f64; 3]>,
        pub(crate) clamps: [Option<[f64; 3]>; 2],
        pub(crate) clamp_sources: [Option<crate::ClampSource>; 2],
    }

    /// 一次转换的观察记录；边按发射顺序记录，`inputs` 与 `edges` 同序。
    #[derive(Default)]
    pub(crate) struct EmissionObservation {
        pub(crate) traffic: Option<TrafficPackage>,
        pub(crate) welded_source_ends: HashMap<String, [f64; 3]>,
        pub(crate) source_module: Option<Vec<u8>>,
        pub(crate) maneuver_paths: Vec<ManeuverPath>,
        pub(crate) movements: Vec<Movement>,
        pub(crate) edges: Vec<(String, EdgeEmission)>,
        pub(crate) inputs: Vec<EdgeInput>,
        pub(crate) corridor_counts: Option<(usize, usize, usize)>,
    }

    thread_local! {
        static ACTIVE: RefCell<Option<EmissionObservation>> = const { RefCell::new(None) };
    }

    /// 在当前线程开启观察并执行 `run`，返回其结果与观察记录。
    pub(crate) fn capture<T>(run: impl FnOnce() -> T) -> (T, EmissionObservation) {
        capture_with(EmissionObservation::default(), run)
    }

    /// 登记测试需要把同一份编制来源与宿主路权策略联合编译。
    pub(crate) fn capture_source<T>(run: impl FnOnce() -> T) -> (T, EmissionObservation) {
        capture_with(
            EmissionObservation {
                source_module: Some(Vec::new()),
                ..Default::default()
            },
            run,
        )
    }

    fn capture_with<T>(
        observation: EmissionObservation,
        run: impl FnOnce() -> T,
    ) -> (T, EmissionObservation) {
        ACTIVE.with(|slot| {
            assert!(slot.borrow().is_none(), "nested emission observation");
            *slot.borrow_mut() = Some(observation);
        });
        let output = run();
        let observation = ACTIVE
            .with(|slot| slot.borrow_mut().take())
            .expect("observation slot");
        (output, observation)
    }

    pub(super) fn record_topology(
        traffic: &TrafficPackage,
        curves: &HashMap<&str, &crate::output::model::SpatialEdge>,
    ) {
        ACTIVE.with(|slot| {
            if let Some(observation) = slot.borrow_mut().as_mut() {
                observation.welded_source_ends = curves
                    .iter()
                    .filter_map(|(id, sp)| Some(((*id).to_owned(), sp.source_end_before_weld?)))
                    .collect();
                observation.maneuver_paths = traffic.maneuver_paths.clone();
                observation.traffic = Some(traffic.clone());
                observation.movements = traffic.movements.clone();
            }
        });
    }

    pub(super) fn record_source(bytes: &[u8]) {
        ACTIVE.with(|slot| {
            if let Some(source) = slot
                .borrow_mut()
                .as_mut()
                .and_then(|o| o.source_module.as_mut())
            {
                source.clear();
                source.extend_from_slice(bytes);
            }
        });
    }

    pub(super) fn record_corridors<'a>(
        groups: impl Iterator<Item = &'a [&'a crate::output::model::LaneEdge]>,
    ) {
        ACTIVE.with(|slot| {
            if let Some(observation) = slot.borrow_mut().as_mut() {
                let mut roads = std::collections::HashSet::new();
                let mut corridors = 0;
                let mut boundaries = 0;
                for group in groups {
                    roads.insert(group[0].road.as_deref().expect("external road"));
                    corridors += 1;
                    boundaries += group.len() - 1;
                }
                observation.corridor_counts = Some((roads.len(), corridors, boundaries));
            }
        });
    }

    pub(super) fn record_edge(
        edge_id: &str,
        points: &[[f64; 3]],
        clamps: [Option<[f64; 3]>; 2],
        clamp_sources: [Option<&crate::ClampSource>; 2],
        result: std::result::Result<&re::RoadEditingCurveProgram, &crate::Error>,
    ) {
        ACTIVE.with(|slot| {
            if let Some(observation) = slot.borrow_mut().as_mut() {
                let emission = match result {
                    Ok(program) => EdgeEmission::Emitted(program.clone()),
                    Err(_) => EdgeEmission::Failed,
                };
                observation.edges.push((edge_id.to_owned(), emission));
                observation.inputs.push(EdgeInput {
                    points: points.to_vec(),
                    clamps,
                    clamp_sources: clamp_sources.map(|source| source.cloned()),
                });
            }
        });
    }
}
