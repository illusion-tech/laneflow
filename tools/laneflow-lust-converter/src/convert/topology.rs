//! Convert a parsed SUMO network into Traffic + Spatial packages.
//!
//! Emits Junction / Movement / ManeuverPath, optional static Signals,
//! vehicleProfiles, and optional DUE-derived routes + population table.

#[cfg(test)]
mod shared_lane_cuts_tests;

use crate::{
    Error, ModelFault, Result,
    convert::{
        arrival::{Arrivals, DERIVATION_ID},
        junction::{
            NormalizedTopology, RequestBindings,
            network_regeneration::{
                NetworkRegenerationSource, SurveyedPlans, maneuver_survey::ManeuverSurvey,
            },
            normalize_junctions,
        },
        population::{
            POPULATION_CANDIDATE_COUNT, POPULATION_DEPART_END_SECONDS,
            POPULATION_DEPART_START_SECONDS, select_population,
        },
        profiles::VehicleProfiles,
        routes::{compiled, validate_population_route_edges},
        signals::{SignalArmAuthority, SignalConversion, convert_signals},
    },
    output::{
        TopologyArtifacts, compile_network_lfca_with_infeasibility_report,
        emit::{
            LaneCuts, compile_with_arrivals,
            junction_regeneration::{
                FullJunctionSource, GapParameters, JunctionSplice, JunctionTrial,
                JunctionTrialSource, ReadbackFindings, compile_full_network,
            },
        },
        geom::ReportSource,
        model::{
            Centerline, LaneEdge, LaneGraph, Parking, PopulationSelection, RoutesToml, SpatialEdge,
            SpatialPackage, TrafficPackage, Units, VehicleProfile,
        },
    },
    sumo::{DueVehicle, LUST_FRAME_ID, SumoNetwork, SumoTlLogic},
};

pub(crate) const DEFAULT_FIXED_DELTA_MS: u64 = 16;

/// Options for topology / static conversion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TopologyConvertOptions {
    /// 整个编制修订使用的编译器几何方向档。
    pub direction_profile: laneflow_compiler::GeometryDirectionProfile,
    pub source_shape_recovery: crate::config::SourceShapeRecovery,
    /// 全网路口重新生成时，来源让行采用的间隙接受参数。
    pub gap_acceptance: Option<crate::config::GapAcceptance>,
    /// When true, require pinned LuST `<location>` lexical anchors.
    pub require_lust_location_anchors: bool,
    /// When true, require exactly 10,592 filtered DUE candidates before taking 10k.
    pub require_lust_population_count: bool,
    /// When true, deliver the deterministic emission-layer infeasibility
    /// diagnosis report instead of `network.lfca`（#253 验收重划，见 G1 补充
    /// 记录）；默认 false 保持 fail-fast 行为不变。
    pub emit_infeasibility_report: bool,
    pub(crate) regenerate_junction_geometry: bool,
    /// 来源控制检查是否执行。只有逐来源组核查可以改为跳过。
    pub(crate) source_controls: crate::output::emit::junction_regeneration::SourceControls,
    /// stub 删焊授权域策略（#253 R8；默认 `Auto` = G1 授权域三条件）：
    /// `AllowUnrestricted` 仅限 fixture/单测，生产入口必须 Auto。
    pub stub_weld_policy: crate::convert::junction::StubWeldPolicy,
}

impl Default for TopologyConvertOptions {
    fn default() -> Self {
        Self {
            direction_profile: crate::config::DirectionProfile::default().compiler_profile(),
            source_shape_recovery: crate::config::SourceShapeRecovery::default(),
            gap_acceptance: None,
            require_lust_location_anchors: false,
            require_lust_population_count: false,
            emit_infeasibility_report: false,
            regenerate_junction_geometry: false,
            source_controls: crate::output::emit::junction_regeneration::SourceControls::Enforced,
            stub_weld_policy: crate::convert::junction::StubWeldPolicy::Auto,
        }
    }
}

/// Topology artifacts plus demand-side routes.toml bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct StaticConversionArtifacts {
    pub(crate) source_shape_recovery: Option<crate::config::SourceShapeRecovery>,
    pub(crate) gap_acceptance: Option<crate::config::GapAcceptance>,
    pub(crate) vehicle_geometry_derivation_id: Option<&'static str>,
    /// Topology artifacts（诊断清单或编译产物）。
    pub topology: TopologyArtifacts,
    /// 可执行模式交付 DUE 路线目录和人口表。诊断模式单独交付道路调查结果。
    pub routes_toml: Option<Vec<u8>>,
    pub population_record_count: usize,
    /// 选中记录的源序数（§4 契约：进转换报告，诊断模式亦不例外）。
    pub population_ordinals: Vec<crate::convert::population::PopulationOrdinal>,
    pub route_count: usize,
    /// 「声明的相位状态位置无受控 link」source-health 事实（#253 K4a；通常为 empty）。
    pub signal_health: Vec<crate::convert::signals::UnclaimedSignalArm>,
    /// 共享停止线处显式无灯的来源机动，按身份排序。
    pub signal_uncontrolled_paths: Vec<String>,
    pub(crate) source_signal_authority: Vec<SignalArmAuthority>,
}

pub(crate) struct SignalHealth {
    unclaimed_arms: Vec<crate::convert::signals::UnclaimedSignalArm>,
    uncontrolled_paths: Vec<String>,
    source_authority: Vec<SignalArmAuthority>,
}

/// Build validated packages with static signals and vehicle profiles.
///
/// 当前仅验收套件消费（无 tll/profiles 的 topology-only 组合在公开面收敛后
/// 没有生产调用方）；生产路径是 [`convert_static_with_due`]。新增生产调用方
/// 时去掉 `cfg(test)` 即可。
#[cfg(test)]
pub(crate) fn convert_network_topology_with_tll_and_profiles(
    network: &SumoNetwork,
    tll_programs: &[SumoTlLogic],
    vehicle_profiles: &[VehicleProfile],
    options: &TopologyConvertOptions,
    report_source: ReportSource,
) -> Result<TopologyArtifacts> {
    // signal health 事实只经 static 入口（conversion report）携带；topology-only
    // 路径（诊断清单交付）不产 report，丢弃。
    let (artifacts, _, _) = convert_network_packages(
        network,
        tll_programs,
        vehicle_profiles,
        options,
        report_source,
        &Arrivals::default(),
    )?;
    Ok(artifacts)
}

/// Convert topology + routes + population from network inputs and ordered DUE vehicles.
pub(crate) fn convert_static_with_due(
    network: &SumoNetwork,
    tll_programs: &[SumoTlLogic],
    vehicle_profiles: &VehicleProfiles,
    due_vehicles: &[DueVehicle],
    options: &TopologyConvertOptions,
    report_source: ReportSource,
) -> Result<StaticConversionArtifacts> {
    convert_static_with_plan(
        network,
        tll_programs,
        vehicle_profiles,
        due_vehicles,
        options,
        report_source,
        None,
    )
}

fn convert_static_with_plan(
    network: &SumoNetwork,
    tll_programs: &[SumoTlLogic],
    vehicle_profiles: &VehicleProfiles,
    due_vehicles: &[DueVehicle],
    options: &TopologyConvertOptions,
    report_source: ReportSource,
    trial: Option<(&NormalizedTopology, JunctionTrial<'_>)>,
) -> Result<StaticConversionArtifacts> {
    // population 选取与健康事实（精确 10,000 计数）两模式都保留。
    let population = select_population(due_vehicles, options.require_lust_population_count)?;

    validate_population_route_edges(network, &population)?;
    let arrivals = Arrivals::from_population(network, &population)?;
    let (topology, signal_health, cuts, splice) = convert_network_packages_inner(
        network,
        tll_programs,
        vehicle_profiles.rows(),
        options,
        report_source,
        &arrivals,
        trial.map_or(Junctions::ByOptions, |(topology, trial)| {
            Junctions::Trial(topology, Box::new(trial))
        }),
    )?;
    let (route_count, routes_toml) = if options.emit_infeasibility_report {
        (0, None)
    } else {
        let revision = compiled::checked_revision_with_spatial(
            &topology.network_lfca,
            laneflow_static_network::SpatialBuildOption::RetainAvailable,
        )?;
        // 交付前从制品读回车道几何：新增的路幅重叠一律拒绝。
        crate::lane_checks::readback::read_back(network, &revision, &cuts, splice.as_ref())?
            .reject_new_overlaps()?;
        let profiles = compiled::checked_profiles(&revision, &topology.profiles_lfps)?;
        let (routes, records) = compiled::build(
            network,
            &revision,
            &profiles,
            &population,
            &arrivals,
            &cuts,
            splice.as_ref(),
        )?;
        let count = routes.len();
        let table = RoutesToml {
            format_version: crate::output::model::ROUTES_FORMAT_VERSION,
            profile_set_id: format!("{:x}", profiles.profile_set().id().as_digest()),
            selection: PopulationSelection {
                arrival_derivation_id: DERIVATION_ID,
                depart_start_seconds: POPULATION_DEPART_START_SECONDS,
                depart_end_seconds_exclusive: POPULATION_DEPART_END_SECONDS,
                require_lust_candidate_count: options.require_lust_population_count,
                candidate_count_expected: options
                    .require_lust_population_count
                    .then_some(POPULATION_CANDIDATE_COUNT as u64),
                selected_count: u64::try_from(records.len()).expect("count fits u64"),
                route_catalog_count: u64::try_from(count).expect("count fits u64"),
            },
            routes,
            records,
        };
        let routes_toml =
            toml::to_string_pretty(&table).map_err(|source| Error::TomlSerialize {
                document: "routes.toml",
                source,
            })?;
        (count, Some(routes_toml.into_bytes()))
    };

    Ok(StaticConversionArtifacts {
        source_shape_recovery: options
            .source_shape_recovery
            .enabled(options.emit_infeasibility_report),
        gap_acceptance: options
            .gap_acceptance
            .filter(|_| options.regenerate_junction_geometry),
        vehicle_geometry_derivation_id: routes_toml.as_ref().and(vehicle_profiles.derivation_id),
        population_record_count: population.len(),
        population_ordinals: population
            .iter()
            .map(|record| crate::convert::population::PopulationOrdinal {
                population_rank: record.population_rank,
                source_file_ordinal: record.source_file_ordinal,
                source_vehicle_ordinal: record.source_vehicle_ordinal,
            })
            .collect(),
        route_count,
        topology,
        routes_toml,
        signal_health: signal_health.unclaimed_arms,
        signal_uncontrolled_paths: signal_health.uncontrolled_paths,
        source_signal_authority: signal_health.source_authority,
    })
}

/// Convert the network, signals and DUE XML with the profiles selected for delivery.
///
/// `due_xmls` must be the three `local.static.{0,1,2}.rou.xml` texts in order.
#[cfg(test)]
pub(crate) fn convert_static_from_inputs(
    net_xml: &str,
    tll_xml: &str,
    profiles: &VehicleProfiles,
    due_xmls: [&str; 3],
    options: &TopologyConvertOptions,
    report_source: ReportSource,
) -> Result<StaticConversionArtifacts> {
    let network = crate::sumo::parse_sumo_network_xml(net_xml)?;
    let tll = crate::sumo::parse_tll_static_xml(tll_xml)?;
    let mut due_vehicles = Vec::new();
    for (ordinal, xml) in due_xmls.into_iter().enumerate() {
        let file_ordinal = u8::try_from(ordinal).expect("0..2 fits u8");
        // edges 只为 population 候选物化（谓词与 select_population 单源）——
        // 全网 8,771,017 条 edge 引用中约 95% 属于非候选，永不消费。
        due_vehicles.extend(super::inputs::parse_due_file(xml, file_ordinal)?);
    }
    convert_static_with_due(
        &network,
        &tll,
        profiles,
        &due_vehicles,
        options,
        report_source,
    )
}

/// R8 授权域门控推导：Auto 按 ReportSource 判定（verified 的类型级保证来自
/// R2——外部调用方无法构造 verified=true）；AllowUnrestricted 仅 fixture。
fn stub_weld_gate(
    options: &TopologyConvertOptions,
    report_source: &crate::output::geom::ReportSource,
) -> crate::convert::junction::StubWeldGate {
    use crate::convert::junction::{StubWeldGate, StubWeldPolicy};
    match options.stub_weld_policy {
        #[cfg(test)]
        StubWeldPolicy::AllowUnrestricted => StubWeldGate::Unrestricted,
        StubWeldPolicy::Auto => {
            if report_source.is_verified() {
                StubWeldGate::VerifiedDomain {
                    net_digest: report_source.net_digest().map(str::to_owned),
                }
            } else {
                StubWeldGate::BlockedDomain
            }
        }
    }
}

pub(crate) fn convert_network_packages(
    network: &SumoNetwork,
    tll_programs: &[SumoTlLogic],
    vehicle_profiles: &[VehicleProfile],
    options: &TopologyConvertOptions,
    report_source: ReportSource,
    arrivals: &Arrivals,
) -> Result<(TopologyArtifacts, SignalHealth, LaneCuts)> {
    let (artifacts, health, cuts, _) = convert_network_packages_inner(
        network,
        tll_programs,
        vehicle_profiles,
        options,
        report_source,
        arrivals,
        Junctions::ByOptions,
    )?;
    Ok((artifacts, health, cuts))
}

/// 与 [`convert_network_packages`] 相同，另外返回车道切分与路口接合的记录，
/// 供制品读回后的独立校验把发布片段对回来源车道。`surveyed` 是整网核查留下的规划结果，
/// 重新生成路口时能确定与重新规划相同的直接取用。
pub(crate) fn convert_network_packages_with_splice(
    network: &SumoNetwork,
    tll_programs: &[SumoTlLogic],
    vehicle_profiles: &[VehicleProfile],
    options: &TopologyConvertOptions,
    report_source: ReportSource,
    arrivals: &Arrivals,
    surveyed: &SurveyedPlans,
) -> Result<(TopologyArtifacts, LaneCuts, Option<JunctionSplice>)> {
    let (artifacts, _, cuts, splice) = convert_network_packages_inner(
        network,
        tll_programs,
        vehicle_profiles,
        options,
        report_source,
        arrivals,
        Junctions::Surveyed(surveyed),
    )?;
    Ok((artifacts, cuts, splice))
}

/// 按转换选项归一化整网路口。[`regeneration_groups`] 和 [`survey_maneuvers`] 共用这份结果，
/// 同一次核查只归一化一次。
///
/// # Errors
/// 路口归一化被拒绝时返回错误。
pub(crate) fn normalize_network(
    network: &SumoNetwork,
    options: &TopologyConvertOptions,
    report_source: &ReportSource,
) -> Result<NormalizedTopology> {
    normalize_junctions(network, &stub_weld_gate(options, report_source))
}

/// 核查一个路网所用的来源。
pub(crate) struct NetworkSource<'a> {
    pub network: &'a SumoNetwork,
    pub signals: &'a [SumoTlLogic],
    pub profiles: &'a [VehicleProfile],
    pub arrivals: &'a Arrivals,
    pub report_source: &'a ReportSource,
}

/// 全网逐条机动的核查：连接规划的结果和来源控制检查的发现。不发射几何，不产出制品。
/// 另外返回各路口的规划结果，供 [`convert_network_packages_with_splice`] 取用。
/// `topology` 是同一来源、同一选项下 [`normalize_network`] 的结果。
/// `groups` 是要核查的来源组的序号；来源仍按整网归一化，所以结果与核查全部来源组时相同。
///
/// # Errors
/// 选项没有要求全网路口重新生成，或来源在规划之前即被拒绝时返回错误。
pub(crate) fn survey_maneuvers(
    source: &NetworkSource<'_>,
    topology: &NormalizedTopology,
    options: &TopologyConvertOptions,
    groups: &[usize],
) -> Result<(ManeuverSurvey, SurveyedPlans)> {
    let network = source.network;
    require_location_anchors(network, options)?;
    let SourcePackages {
        regeneration_topology,
        requests,
        signal_health,
        traffic,
        spatial,
        ..
    } = source_packages(
        network,
        source.signals,
        source.profiles,
        options,
        source.report_source,
        Some(topology),
    )?;
    let (Some(topology), Some(requests)) = (regeneration_topology, requests) else {
        return Err(ModelFault::SurveyNeedsRegeneration
            .because("maneuver survey requires whole-network junction regeneration".to_owned()));
    };
    NetworkRegenerationSource {
        network,
        topology: &topology,
        requests: &requests,
        signals: &traffic.signals,
        source: JunctionTrialSource {
            arrivals: source.arrivals,
            phase_authority: &signal_health.source_authority,
            pinned_layout: source.report_source.is_verified(),
            source_controls: options.source_controls,
        },
        gap: gap_parameters(options),
        surveyed: None,
    }
    .survey(options.direction_profile, (&traffic, &spatial), groups)
}

fn gap_parameters(options: &TopologyConvertOptions) -> Option<GapParameters<'static>> {
    options
        .gap_acceptance
        .map(crate::config::GapAcceptance::parameters)
}

fn require_location_anchors(network: &SumoNetwork, options: &TopologyConvertOptions) -> Result<()> {
    if options.require_lust_location_anchors && !network.location.matches_lust_anchors() {
        return Err(ModelFault::LocationAnchorMismatch.because(format!(
            "SUMO <location> does not match pinned LuST anchors (netOffset={:?}, convBoundary={:?})",
            network.location.net_offset_raw, network.location.conv_boundary_raw
        )));
    }
    Ok(())
}

/// 一个来源组：须联合重新生成的一组来源路口。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceGroup {
    pub junctions: std::collections::BTreeSet<String>,
    pub maneuvers: usize,
}

/// 按整网重新生成的规则划分来源组，顺序确定。`topology` 是同一来源下
/// [`normalize_network`] 的结果。
///
/// # Errors
/// 信号转换或来源索引被拒绝时返回错误。
pub(crate) fn regeneration_groups(
    network: &SumoNetwork,
    topology: &NormalizedTopology,
    tll_programs: &[SumoTlLogic],
    arrivals: &Arrivals,
) -> Result<Vec<SourceGroup>> {
    let signals = convert_signals(network, tll_programs, &topology.path_by_connection)?.signals;
    let scope = crate::convert::junction::regeneration_scope::RegenerationScope::from_normalized(
        network, topology, &signals, arrivals,
    )?;
    Ok(scope
        .components(&std::collections::BTreeSet::new())?
        .into_values()
        .map(|component| SourceGroup {
            maneuvers: component.path_ids.len(),
            junctions: component.owner_ids,
        })
        .collect())
}

#[cfg(test)]
pub(crate) fn convert_junction_trial(
    network: &SumoNetwork,
    tll_programs: &[SumoTlLogic],
    profiles: &[VehicleProfile],
    direction: laneflow_compiler::GeometryDirectionProfile,
    source: ReportSource,
    topology: &NormalizedTopology,
    mut trial: JunctionTrial<'_>,
) -> Result<(TopologyArtifacts, JunctionSplice)> {
    if trial.yield_policy.is_some() {
        let bindings = RequestBindings::new(network, topology);
        let moves: std::collections::HashSet<_> = topology
            .movements
            .iter()
            .filter(|movement| trial.includes_junction(&movement.junction_id))
            .map(|movement| movement.id.as_str())
            .collect();
        trial.yield_pairs.clear();
        for path in topology
            .maneuver_paths
            .iter()
            .filter(|path| moves.contains(path.movement_id.as_str()))
        {
            let control = bindings.source_yield(&path.id).ok_or_else(|| {
                ModelFault::TrialYieldEvidenceMissing.at(
                    [path.id.to_string()],
                    format!("missing source yield evidence for {:?}", path.id),
                )
            })?;
            trial.yield_pairs.extend(
                control
                    .yield_to
                    .into_iter()
                    .map(|target| (path.id.clone(), target.to_owned())),
            );
        }
        if trial.yield_pairs.iter().any(|(yielding, priority)| {
            trial.excluded_paths.contains(yielding) || trial.excluded_paths.contains(priority)
        }) {
            return Err(ModelFault::TrialExcludesYieldManeuver
                .because("trial would exclude a maneuver involved in source yield".to_owned()));
        }
        for id in &trial.continuation_paths {
            if !bindings
                .source_yield(id)
                .is_some_and(|row| row.yield_to.is_empty())
            {
                return Err(ModelFault::TrialContinuationUnqualified.at(
                    [id.to_string()],
                    format!("trial continuation {id:?} requires source control qualification"),
                ));
            }
        }
        if trial.yield_pairs.is_empty() {
            return Err(ModelFault::TrialWithoutYield
                .because("no source yield relationships in selected junction".to_owned()));
        }
    }
    let options = TopologyConvertOptions {
        direction_profile: direction,
        require_lust_location_anchors: source.is_verified(),
        ..TopologyConvertOptions::default()
    };
    let (artifacts, _, _, splice) = convert_network_packages_inner(
        network,
        tll_programs,
        profiles,
        &options,
        source,
        &Arrivals::default(),
        Junctions::Trial(topology, Box::new(trial)),
    )?;
    Ok((artifacts, splice.expect("trial supplied a splice")))
}

/// 来源网络归一化并装成交通包与空间包之后、几何发射之前的中间结果。
struct SourcePackages {
    /// 全网路口重新生成时保留的归一化拓扑。
    regeneration_topology: Option<NormalizedTopology>,
    requests: Option<RequestBindings>,
    enable_shape: bool,
    signal_health: SignalHealth,
    stub_weld_records: Vec<crate::convert::junction::StubWeldRecord>,
    traffic: TrafficPackage,
    spatial: SpatialPackage,
    internal_lanes: std::collections::HashSet<String>,
}

/// `normalized` 给出已经取得的归一化结果；没有给出时在这里归一化。
fn source_packages(
    network: &SumoNetwork,
    tll_programs: &[SumoTlLogic],
    vehicle_profiles: &[VehicleProfile],
    options: &TopologyConvertOptions,
    report_source: &ReportSource,
    normalized: Option<&NormalizedTopology>,
) -> Result<SourcePackages> {
    let origin = network.location.canonical_origin()?;

    let topology = match normalized {
        Some(topology) => topology.clone(),
        None => normalize_network(network, options, report_source)?,
    };
    let enable_shape = options
        .source_shape_recovery
        .enabled(options.emit_infeasibility_report)
        .is_some();
    let compact =
        options.direction_profile == laneflow_compiler::GeometryDirectionProfile::Compact5Deg;
    let requests = (options.regenerate_junction_geometry
        || enable_shape
        || compact && !options.emit_infeasibility_report)
        .then(|| RequestBindings::new(network, &topology));
    let SignalConversion {
        signals,
        unclaimed_arms,
        phase_authority,
    } = convert_signals(network, tll_programs, &topology.path_by_connection)?;
    let mut uncontrolled_paths = signals
        .maneuver_gates
        .iter()
        .filter(|gate| gate.signal_control.group_id().is_none())
        .map(|gate| gate.maneuver_path_id.clone())
        .collect::<Vec<_>>();
    uncontrolled_paths.sort();
    let signal_health = SignalHealth {
        unclaimed_arms,
        uncontrolled_paths,
        source_authority: phase_authority,
    };
    // G1 六条件之控制语义：焊接移除的 stub 内边不得出现在任何信号绑定
    // （stop line / maneuver gate 的路径 id）中；信号模型按运动（道路边）级
    // 绑定，本条为 fail-closed 守卫，语义漂移即拒。
    crate::convert::signals::validate_weld_signal_bindings(
        &signals,
        &topology.dropped_stub_lane_ids,
    )?;
    let stub_weld_records = topology.stub_weld_records.clone();

    let mut lane_edges = Vec::with_capacity(network.lanes.len());
    let mut spatial_edges = Vec::with_capacity(network.lanes.len());

    for lane in &network.lanes {
        // 点状 stub 内边已被 junction 归一化移除并焊接，不再进入 lane graph / spatial。
        if topology.dropped_stub_lane_ids.contains(lane.id.as_str()) {
            continue;
        }
        let id = lane.laneflow_id();
        let length = lane.length.to_f64()?;
        let speed_limit = lane.speed.to_f64()?;
        if length <= 0.0 {
            return Err(ModelFault::LaneLengthNotPositive.at(
                [lane.id.to_string()],
                format!("lane {:?} length must be positive, got {length}", lane.id),
            ));
        }
        if speed_limit <= 0.0 {
            return Err(ModelFault::LaneSpeedNotPositive.at(
                [lane.id.to_string()],
                format!(
                    "lane {:?} speed must be positive, got {speed_limit}",
                    lane.id
                ),
            ));
        }
        // 编译器规定路口穿越由 ManeuverPath 独占裁决权：路径链不写 LaneEdge 后继
        // （涉及 internal 边的转移只能由 ManeuverPath 边序承载），因此 successor
        // 一律为空，车道连接关系由 junction 归一化（normalize_junctions）承担。
        lane_edges.push(LaneEdge {
            id: id.clone(),
            length,
            speed_limit,
            road: (!lane.function_internal).then(|| lane.edge_id.clone()),
            index: lane.index,
            width: lane
                .width
                .map(|width| width.to_f64())
                .transpose()?
                .unwrap_or(crate::output::emit::SUMO_LANE_WIDTH_METERS),
            passenger: lane.passenger,
        });

        let mut points = lane
            .shape
            .iter()
            .map(|&point| network.location.canonical_point(origin, point))
            .collect::<Result<Vec<_>>>()?;
        // stub 焊接：入口边末点替换为出口边首点（同一投影链），消除点结处
        // 1–6 cm 的位置缝；被替换末点本就是 stub 起点的噪声坐标。
        let mut source_end_before_weld = None;
        if !options.regenerate_junction_geometry
            && let Some(&weld) = topology.stub_welds.get(lane.id.as_str())
        {
            let point = network.location.canonical_point(origin, weld)?;
            let last = points.last_mut().ok_or_else(|| {
                ModelFault::LaneShapeEmpty.at(
                    [lane.id.to_string()],
                    format!("welded entry lane {:?} has empty shape", lane.id),
                )
            })?;
            source_end_before_weld = Some(*last);
            *last = point;
        }
        spatial_edges.push(SpatialEdge {
            traffic_edge_id: id,
            centerline: Centerline { points },
            source_end_before_weld,
        });
    }

    let regeneration_topology = options
        .regenerate_junction_geometry
        .then(|| topology.clone());
    let traffic = TrafficPackage {
        format_version: "0.8",
        units: Units {
            distance: "meter",
            time: "second",
        },
        lane_graph: LaneGraph { edges: lane_edges },
        junctions: topology.junctions,
        movements: topology.movements,
        maneuver_paths: topology.maneuver_paths,
        vehicle_profiles: vehicle_profiles.to_vec(),
        signals,
        parking: Parking {
            areas: Vec::new(),
            spaces: Vec::new(),
        },
        dropped_point_stub_edges: topology.dropped_stub_lane_ids.len() as u64,
    };
    let spatial = SpatialPackage {
        format_version: "0.1",
        frame_id: LUST_FRAME_ID.to_owned(),
        edges: spatial_edges,
    };

    // #253 Q6：诊断条目的 internal/authored 分类按正本 function 元数据
    // （P4 已证 pinned 两法 0 不一致，survey 字节不变）。
    let internal_lanes: std::collections::HashSet<String> = network
        .lanes
        .iter()
        .filter(|lane| lane.function_internal)
        .map(|lane| lane.laneflow_id())
        .collect();
    Ok(SourcePackages {
        regeneration_topology,
        requests,
        enable_shape,
        signal_health,
        stub_weld_records,
        traffic,
        spatial,
        internal_lanes,
    })
}

/// 读回发现有连接新靠近外部车道后，重选连接的轮数上限。每一轮收齐全网新靠近的车道，
/// 轮数与涉及的车道数、路口数无关。
const NEAR_LANE_RESELECTIONS: usize = 2;

/// 读回发现有机动在停止线之前就可能接触后，后移停止线并重选连接的轮数上限。每一轮收齐全网
/// 这样的机动。
const SETBACK_RESELECTIONS: usize = 2;

/// 路口几何从哪里来。
enum Junctions<'a> {
    /// 由转换选项决定。
    ByOptions,
    /// 采用指定的局部试编。
    Trial(&'a NormalizedTopology, Box<JunctionTrial<'a>>),
    /// 由转换选项决定。重新生成时可以取用整网核查的规划结果。
    Surveyed(&'a SurveyedPlans),
}

fn convert_network_packages_inner(
    network: &SumoNetwork,
    tll_programs: &[SumoTlLogic],
    vehicle_profiles: &[VehicleProfile],
    options: &TopologyConvertOptions,
    report_source: ReportSource,
    arrivals: &Arrivals,
    junctions: Junctions<'_>,
) -> Result<(
    TopologyArtifacts,
    SignalHealth,
    LaneCuts,
    Option<JunctionSplice>,
)> {
    let (trial, surveyed) = match junctions {
        Junctions::ByOptions => (None, None),
        Junctions::Trial(topology, trial) => (Some((topology, *trial)), None),
        Junctions::Surveyed(plans) => (None, Some(plans)),
    };
    require_location_anchors(network, options)?;

    if options.regenerate_junction_geometry
        && (options.emit_infeasibility_report || trial.is_some())
    {
        return Err(ModelFault::RegenerationNeedsExecutable.because(
            "whole-network junction regeneration requires the executable conversion".to_owned(),
        ));
    }

    let SourcePackages {
        regeneration_topology,
        requests,
        enable_shape,
        signal_health,
        stub_weld_records,
        mut traffic,
        mut spatial,
        mut internal_lanes,
    } = source_packages(
        network,
        tll_programs,
        vehicle_profiles,
        options,
        &report_source,
        trial.as_ref().map(|(topology, _)| *topology),
    )?;
    let source = JunctionTrialSource {
        arrivals,
        phase_authority: &signal_health.source_authority,
        pinned_layout: report_source.is_verified(),
        source_controls: options.source_controls,
    };
    if let Some(regeneration_topology) = regeneration_topology {
        let requests = requests.as_ref().expect("source requests indexed");
        let planner = NetworkRegenerationSource {
            network,
            topology: &regeneration_topology,
            requests,
            signals: &traffic.signals,
            source,
            gap: gap_parameters(options),
            surveyed,
        };
        // 读回发现有连接新靠近外部车道，或有机动在停止线之前就可能接触时，据此重选连接。
        let mut findings = ReadbackFindings::default();
        let mut reselections = [0; 2];
        // 各路口后移停止线之前的拒绝。后移以后同一路口仍不成立时报告它。
        let mut rejected = Vec::new();
        let (mut artifacts, cuts, splice) = loop {
            let (near_lanes, setbacks) = (findings.near_lanes(), findings.setbacks().clone());
            let compiled = planner
                .plan(options.direction_profile, (&traffic, &spatial), &findings)
                .and_then(|(plan, window_baseline)| {
                    compile_full_network(
                        plan,
                        &traffic,
                        &spatial,
                        &internal_lanes,
                        FullJunctionSource {
                            trial_source: source,
                            network,
                            welds: &stub_weld_records,
                            requests: (requests, enable_shape),
                            window_baseline: &window_baseline,
                            findings: &mut findings,
                        },
                        options.direction_profile,
                    )
                });
            let error = match compiled {
                Ok(compiled) => break compiled,
                Err(error) => error,
            };
            let causes = findings.take_setback_causes();
            let [near, setback] = &mut reselections;
            if *findings.setbacks() != setbacks && *setback < SETBACK_RESELECTIONS {
                *setback += 1;
                rejected.push(error);
                rejected.extend(causes);
            } else if findings.near_lanes() > near_lanes && *near < NEAR_LANE_RESELECTIONS {
                *near += 1;
            } else {
                // 另一路口的拒绝与后移无关。多个来源组一起转换时，仍报告前者会改错路口。
                let error = std::mem::take(&mut rejected)
                    .into_iter()
                    .find(|first| planner.share_a_junction(first, &error))
                    .unwrap_or(error);
                // 直行按道路限速定目标半径时不能转换，改按转弯的目标半径从头规划，逐次增加路口。
                let Some(retried) = planner.with_turn_targets(&findings, &error) else {
                    return Err(error);
                };
                findings = retried;
                reselections = [0; 2];
            }
        };
        for (path, junction) in planner.paths_and_junctions() {
            if findings.turn_target_junctions().contains(junction)
                && let Some(record) = artifacts.junction_regeneration.get_mut(&path.id)
            {
                record.use_turn_targets();
            }
        }
        return Ok((artifacts, signal_health, cuts, Some(splice)));
    }
    if let Some((_, trial)) = trial {
        let (artifacts, cuts, splice) = trial.compile(
            &mut traffic,
            &mut spatial,
            &mut internal_lanes,
            source,
            options.direction_profile,
        )?;
        return Ok((artifacts, signal_health, cuts, Some(splice)));
    }
    let (artifacts, cuts) = if options.emit_infeasibility_report {
        // #804 事项 2：清单总量基数按实际输入网络统计——lane 数按正本
        // function 元数据；junction 数用清单 junction 列口径
        // （geom::internal_lane_junction，LuST 命名约定，仅 pinned 字节
        // 输入渲染）。pinned 输入下渲染与基线逐字节一致。
        let survey_base = crate::output::geom::SurveyBaseCounts {
            internal_lanes: network
                .lanes
                .iter()
                .filter(|lane| lane.function_internal)
                .count(),
            external_lanes: network.external_lane_count(),
            junctions_with_internal_lanes: internal_lanes
                .iter()
                .filter_map(|id| crate::output::geom::internal_lane_junction(id))
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
        };
        (
            compile_network_lfca_with_infeasibility_report(
                &traffic,
                &spatial,
                report_source,
                survey_base,
                &stub_weld_records,
                &internal_lanes,
                options.direction_profile,
            )?,
            LaneCuts::default(),
        )
    } else {
        compile_with_arrivals(
            &traffic,
            &spatial,
            &internal_lanes,
            arrivals,
            report_source.is_verified(),
            options.direction_profile,
            requests.as_ref().map(|bindings| (bindings, enable_shape)),
        )?
    };
    Ok((artifacts, signal_health, cuts, None))
}

#[cfg(test)]
mod policy_gate_tests {
    use super::*;
    use crate::convert::junction::{StubWeldGate, StubWeldPolicy};

    /// R8 测试策略的显式逃生口：`AllowUnrestricted`（仅限 crate 内单测）经
    /// 门控推导必须得到 `Unrestricted`——否则该变体沦为不可达的摆设，且
    /// fixture 只能绕过策略直接伪造 gate，丧失「策略→门控」链路的覆盖。
    #[test]
    fn allow_unrestricted_policy_derives_unrestricted_gate() {
        let options = TopologyConvertOptions {
            stub_weld_policy: StubWeldPolicy::AllowUnrestricted,
            ..TopologyConvertOptions::default()
        };
        let gate = stub_weld_gate(&options, &ReportSource::unverified_unknown());
        assert!(
            matches!(gate, StubWeldGate::Unrestricted),
            "AllowUnrestricted must derive the Unrestricted gate"
        );
    }

    /// 对称锚点：默认 Auto + 未 verified 来源必须保持 BlockedDomain（R8
    /// 授权域三条件缺一即拒）。
    #[test]
    fn auto_policy_with_unverified_source_stays_blocked() {
        let gate = stub_weld_gate(
            &TopologyConvertOptions::default(),
            &ReportSource::unverified_unknown(),
        );
        assert!(
            matches!(gate, StubWeldGate::BlockedDomain),
            "Auto + unverified must stay BlockedDomain"
        );
    }

    #[test]
    fn regenerated_maneuver_preserves_shared_approach_in_lfca_and_route_catalog() {
        use crate::{
            catalog::registration_input,
            convert::routes::compiled::{Network, checked_revision, edge_ordinal, passenger_class},
            output::emit::junction_regeneration::{JunctionReplacement, JunctionStation},
            sumo::parse_sumo_network_xml,
        };
        use laneflow_static_network::RouteStep;
        use std::collections::BTreeSet;

        let mut source = parse_sumo_network_xml(include_str!(
            "../../tests/fixtures/minimal/t-junction.net.xml"
        ))
        .expect("source network");
        source.tl_logics.clear();
        for connection in &mut source.connections {
            connection.tl_id = None;
            connection.link_index = None;
        }
        let source_junction = source.junctions.iter_mut().find(|j| j.id == "J").unwrap();
        source_junction.junction_type = "priority".to_owned();
        let topology =
            normalize_junctions(&source, &StubWeldGate::BlockedDomain).expect("normalize source");
        let turn = &topology.path_by_connection[&("west".to_owned(), 0, "east".to_owned(), 0)];
        let profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .expect("profiles");
        let (artifact, splice) = convert_junction_trial(
            &source,
            &[],
            profiles.rows(),
            laneflow_compiler::GeometryDirectionProfile::Balanced2Deg,
            ReportSource::unverified_unknown(),
            &topology,
            JunctionTrial {
                junctions: &["sumo:J"],
                gate_points: [(turn.clone(), 1)].into_iter().collect(),
                yield_policy: None,
                yield_pairs: Vec::new(),
                yield_gate_transitions: Default::default(),
                occupancy_pairs: Vec::new(),
                excluded_paths: Default::default(),
                continuation_paths: Default::default(),
                replacements: vec![JunctionReplacement {
                    path_id: turn.clone(),
                    curves: Vec::new(),
                    motorway_taper: false,
                    stop_setback_mm: None,
                    sweep_surface: None,
                    entry: JunctionStation {
                        chord: 0,
                        fraction: 0.75,
                    },
                    exit: JunctionStation {
                        chord: 0,
                        fraction: 0.25,
                    },
                    points: vec![[-5.0, 0.0, 0.0], [3.0, 0.0, 0.0], [15.0, 0.0, 0.0]],
                }],
            },
        )
        .expect("compile regenerated junction");
        assert_eq!(artifact.counts.maneuver_paths, 2);
        assert_eq!(artifact.counts.stop_lines, 1);
        assert_eq!(artifact.counts.maneuver_gates, 1);
        assert!(artifact.junction_regeneration.contains_key(turn));
        let revision = checked_revision(&artifact.network_lfca).expect("read back junction");
        let approach = edge_ordinal(&revision, "sumo:west_0").expect("shared approach");
        let checked =
            Network::new_with_splice(&revision, &source, &LaneCuts::default(), Some(&splice))
                .expect("preserve all lane identities");
        let class = passenger_class(&revision).unwrap();
        let steps = revision
            .traffic()
            .route_steps(approach, None, None)
            .unwrap();
        let mut destinations = BTreeSet::new();
        for step in steps {
            let RouteStep::Maneuver { append_edges, .. } = step else {
                panic!("source connection must remain a maneuver");
            };
            let route = checked
                .catalog_route(
                    "sumo:review".to_owned(),
                    &std::iter::once(approach)
                        .chain(append_edges.iter().copied())
                        .collect::<Vec<_>>(),
                    Vec::new(),
                )
                .expect("catalog preserves connectors and replay");
            registration_input(&revision, &route, [(class, None)]).expect("register source route");
            let destination = route.edge_ids.last().unwrap().as_str();
            if destination == "sumo:east_0" {
                let [first, second] = splice.connectors[turn].as_slice() else {
                    panic!("connector split must be preserved in the route");
                };
                let first = format!("sumo:{first}");
                let second = format!("sumo:{second}");
                assert_eq!(
                    route.edge_ids,
                    ["sumo:west_0", &first, &second, "sumo:east_0"]
                );
            } else {
                assert_eq!(destination, "sumo:south_0");
                assert_eq!(route.edge_ids.len(), 4);
                assert_eq!(route.edge_ids[2], "sumo::J_1_0");
            }
            destinations.insert(destination.to_owned());
        }
        assert_eq!(
            destinations,
            BTreeSet::from(["sumo:east_0".to_owned(), "sumo:south_0".to_owned()])
        );
    }

    #[test]
    fn executable_regeneration_checks_unreferenced_spatial_neighbors() {
        use laneflow_compiler::RigidTwoAxleGeometryInput;

        let xml = r#"<net>
              <location netOffset="0,0" convBoundary="-100,-100,100,100"/>
              <edge id="W" from="w" to="J"><lane id="W_0" index="0" length="28" speed="5" shape="-40,0 -12,0"/></edge>
              <edge id="E" from="J" to="e"><lane id="E_0" index="0" length="28" speed="5" shape="12,0 40,0"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="24" speed="5" shape="-12,0 12,0"/></edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0" shape="-13,-6 13,-6 13,6 -13,6">
                <request index="0" response="0" foes="0" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
            </net>"#;
        let mut profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .unwrap()
        .rows()[..1]
            .to_vec();
        profiles[0].geometry = Some(
            RigidTwoAxleGeometryInput {
                wheelbase_m: 2.8,
                track_width_m: 1.6,
                reference_height_m: 0.5,
                rear_overhang_m: 1.1,
                width_m: 1.8,
                bottom_height_m: -0.3,
                top_height_m: 1.0,
                max_steering_angle_rad: 0.54,
                max_steering_rate_rad_s: 0.55,
            }
            .into(),
        );
        let options = TopologyConvertOptions {
            regenerate_junction_geometry: true,
            ..TopologyConvertOptions::default()
        };
        let convert = |xml| {
            let source = crate::sumo::parse_sumo_network_xml(xml).unwrap();
            convert_network_packages(
                &source,
                &[],
                &profiles,
                &options,
                ReportSource::unverified_unknown(),
                &Arrivals::default(),
            )
        };
        let (artifacts, _, _) =
            convert(xml).expect("straight connection has a complete readback proof");
        assert_eq!(artifacts.junction_regeneration.len(), 1);
        compiled::checked_revision(&artifacts.network_lfca).expect("read accepted LFCA");
        // 逐车型的记录随连接发布：直行连接上转向和车身都满足，路幅不越出。
        let record = |artifacts: &crate::output::emit::TopologyArtifacts| {
            serde_json::to_value(artifacts.junction_regeneration.values().next().unwrap()).unwrap()
        };
        let straight = record(&artifacts);
        assert_eq!(straight["nominalWidthMm"], 3_200);
        // 路幅与车道条带等宽，沿车道时两侧贴边，扫掠结论仍是留在路面内。
        assert_eq!(straight["nominalWidthSweep"], "clear");
        assert!(straight.get("nominalWidthExcursion").is_none());
        // 直行连接没有转弯，最小半径省略。
        assert!(straight.get("minRadiusMm").is_none());
        assert_eq!(straight["weaveMillidegrees"], 0);
        // 不是高速公路出入口的渐变段，没有渐变段长度。
        assert!(straight.get("taperLengthMm").is_none());
        let vehicle = &straight["vehicles"][profiles[0].id.as_str()];
        assert_eq!(vehicle["speedMmS"], 5_000);
        assert_eq!(vehicle["designCurve"], "clear");
        assert_eq!(vehicle["publishedSweep"], "clear");
        assert!(vehicle.get("publishedExcursion").is_none());

        // 车身比车道宽时连接照常发布，越出的范围写入记录。
        let mut wide = profiles.clone();
        wide[0].geometry = Some(
            RigidTwoAxleGeometryInput {
                wheelbase_m: 2.8,
                track_width_m: 1.6,
                reference_height_m: 0.5,
                rear_overhang_m: 1.1,
                width_m: 3.6,
                bottom_height_m: -0.3,
                top_height_m: 1.0,
                max_steering_angle_rad: 0.54,
                max_steering_rate_rad_s: 0.55,
            }
            .into(),
        );
        let (artifacts, _, _) = convert_network_packages(
            &crate::sumo::parse_sumo_network_xml(xml).unwrap(),
            &[],
            &wide,
            &options,
            ReportSource::unverified_unknown(),
            &Arrivals::default(),
        )
        .expect("vehicle evidence does not decide publication");
        let vehicle = &record(&artifacts)["vehicles"][wide[0].id.as_str()];
        assert_eq!(vehicle["designCurve"], "outsideSurface");
        assert_eq!(vehicle["publishedSweep"], "outsideSurface");
        // 车身每侧比车道带宽 0.2 m。连接不占用进出车道，全长 24 m 的首尾都在车道带内。
        assert_eq!(vehicle["publishedExcursion"]["maxMm"], 200);
        assert_eq!(vehicle["publishedExcursion"]["fromMm"], 0);
        assert_eq!(vehicle["publishedExcursion"]["toMm"], 24_000);

        // 这个右转由三段曲线拼成。各段的控制点随连接保留，车型的连续检查照常执行。
        let turn = r#"<net>
              <location netOffset="0,0" convBoundary="-100,-100,100,100"/>
              <edge id="W" from="w" to="J"><lane id="W_0" index="0" length="36" speed="5" shape="3.47,-27.78 0.99,-7.94 -0.99,7.94"/></edge>
              <edge id="E" from="J" to="e"><lane id="E_0" index="0" length="35.41" speed="5" shape="12.45,15.94 17.25,17.33 27.25,20.23 46.46,25.80"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="20" speed="5" shape="-0.99,7.94 2.73,14.94 12.45,15.94"/></edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0" shape="-12,-12 45,-12 45,35 -12,35">
                <request index="0" response="0" foes="0" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
            </net>"#;
        let (artifacts, _, _) = convert(turn).expect("right turn has a qualified connection");
        let turn = record(&artifacts);
        assert!(turn["minRadiusMm"].as_u64().unwrap() >= 6_000, "{turn}");
        assert_eq!(turn["weaveMillidegrees"], 0);
        let vehicle = &turn["vehicles"][profiles[0].id.as_str()];
        // 修复前这里没有设计曲线可查，只能记为未证。5 m/s 下这辆车的转向角速率不够。
        assert_eq!(vehicle["designCurve"], "steeringRate");
        assert_eq!(vehicle["publishedSweep"], "clear");

        let crossing = xml.replace(
            "length=\"24\" speed=\"5\" shape=\"-12,0 12,0\"",
            "length=\"29\" speed=\"5\" shape=\"-12,0 -7,0 -5,4 5,4 7,0 12,0\"",
        )
        // 进出车道很短，可试的接点不多。
        .replace("length=\"28\" speed=\"5\" shape=\"-40,0", "length=\"4\" speed=\"5\" shape=\"-16,0")
        .replace("length=\"28\" speed=\"5\" shape=\"12,0 40,0", "length=\"4\" speed=\"5\" shape=\"12,0 16,0")
        .replace(
            "</net>",
            r#"
              <edge id="cross" from="n1" to="n2"><lane id="cross_0" index="0" length="4" speed="5" width="0.3" shape="0,-3 0,1"/></edge>
              <junction id="n1" type="dead_end" intLanes=""/>
              <junction id="n2" type="dead_end" intLanes=""/>
            </net>"#,
        );
        let error = convert(&crossing)
            .err()
            .expect("a new crossing with an unused road must fail");
        assert_eq!(
            error.rejection().0,
            crate::RejectionCode::ConnectionNearLane,
            "{error}"
        );

        // 来源内部车道离无关的车道 N 在十进制下恰好 2.50 m，浮点相减略小于 2.5 m。发布的
        // 连接拉直到进出车道所在的 y = 1.70，离 N 只有 2.40 m，按新靠近拒绝；整体平移后
        // 结论相同。N 再近 1 cm 时来源本来就相距不到 2.5 m，不再要求。
        let beside = |shift: f64, lane: f64| {
            let y = |value: f64| format!("{:.2}", value + shift);
            let (side, middle) = (y(1.70), y(1.60));
            xml.replace(
                r#"length="24" speed="5" shape="-12,0 12,0""#,
                &format!(
                    r#"length="24" speed="5" shape="-12,{side} -6,{middle} 6,{middle} 12,{side}""#
                ),
            )
            .replace(
                r#"length="28" speed="5" shape="-40,0 -12,0""#,
                &format!(r#"length="4" speed="5" shape="-16,{side} -12,{side}""#),
            )
            .replace(
                r#"length="28" speed="5" shape="12,0 40,0""#,
                &format!(r#"length="4" speed="5" shape="12,{side} 16,{side}""#),
            )
            .replace(
                "</net>",
                &format!(
                    r#"
              <edge id="N" from="n1" to="n2"><lane id="N_0" index="0" length="4" speed="5" shape="-2,{lane} 2,{lane}"/></edge>
              <junction id="n1" type="dead_end" intLanes=""/>
              <junction id="n2" type="dead_end" intLanes=""/>
            </net>"#,
                    lane = y(lane),
                ),
            )
        };
        let exact = [0.0, -1.60].map(|shift| (shift, beside(shift, 4.10)));
        for (shift, network) in &exact {
            let error = convert(network)
                .err()
                .expect("sources exactly 2.5 m apart keep their distance");
            assert_eq!(
                error.rejection().0,
                crate::RejectionCode::ConnectionNearLane,
                "{shift}: {error}"
            );
        }
        let closer = beside(0.0, 4.09);
        convert(&closer).expect("sources already closer than 2.5 m");

        // 来源内部车道的首点与进口车道的末点不重合时拒绝。相差 1 mm 在 Spatial 的
        // 接缝容差之内，不论落在进口末点前方还是后方，都报交会比较不支持这类接缝；
        // 相差 10 mm 超出容差，按不连续拒绝。
        let seam =
            |first: &str| xml.replace(r#"shape="-12,0 12,0""#, &format!(r#"shape="{first} 12,0""#));
        let (ahead, behind, beyond) = (seam("-11.999,0"), seam("-12.001,0"), seam("-11.99,0"));
        for (source, expected) in [
            (&ahead, crate::CheckFault::SourceSeamUnsupported),
            (&behind, crate::CheckFault::SourceSeamUnsupported),
            (&beyond, crate::CheckFault::ComparisonChainDiscontinuous),
        ] {
            let error = convert(source).err().expect("a nonzero source seam");
            assert_eq!(
                error.check_fault().map(|(fault, _)| fault),
                Some(expected),
                "{error}"
            );
        }
    }

    #[test]
    fn a_motorway_taper_reports_its_published_length() {
        // 高速公路上出口车道偏开 3.3 m。转换报告的连接记录给出渐变段长度，与发布长度一致。
        let xml = r#"<net>
              <location netOffset="0,0" convBoundary="-7000,-6000,7000,6000"/>
              <edge id="W" from="w" to="J" type="highway.motorway"><lane id="W_0" index="0" length="100" speed="5" shape="4032,4096 4132,4096"/></edge>
              <edge id="E" from="J" to="e" type="highway.motorway"><lane id="E_0" index="0" length="100" speed="5" shape="4142,4099.3 4242,4099.3"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="10.53" speed="5" shape="4132,4096 4142,4099.3"/></edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0" shape="4131,4090 4143,4090 4143,4105 4131,4105">
                <request index="0" response="0" foes="0" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
            </net>"#;
        let profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .unwrap()
        .rows()[..1]
            .to_vec();
        let (artifacts, _, _) = convert_network_packages(
            &crate::sumo::parse_sumo_network_xml(xml).unwrap(),
            &[],
            &profiles,
            &TopologyConvertOptions {
                regenerate_junction_geometry: true,
                direction_profile: laneflow_compiler::GeometryDirectionProfile::Compact5Deg,
                ..TopologyConvertOptions::default()
            },
            ReportSource::unverified_unknown(),
            &Arrivals::default(),
        )
        .expect("the taper converts");
        let record =
            serde_json::to_value(artifacts.junction_regeneration.values().next().unwrap()).unwrap();
        let (taper_mm, published_m) = (
            record["taperLengthMm"].as_u64().unwrap(),
            record["publishedLengthM"].as_f64().unwrap(),
        );
        assert!(taper_mm >= 80_000, "{record}");
        assert_eq!(taper_mm, (published_m * 1_000.0) as u64, "{record}");
    }

    #[test]
    fn a_connection_is_reselected_when_a_shaped_lane_comes_too_close() {
        // 选连接时车道 N 还没有发射，按来源折线与首选的连接相距 2.5035 m。N 的折点倒圆后，
        // 制品里两者只相距 2.4942 m。按 N 在制品中的中心线重选后取到另一条连接。
        //
        // 同样的路口相隔 100 m 放三个，互不相干。一轮读回收齐三条车道，重选的轮数不随
        // 路口数增加。
        let junction = |index: usize| {
            let x = |metres: f64| metres + 100.0 * index as f64;
            format!(
                r#"<edge id="W{index}" from="w{index}" to="J{index}" type="highway.secondary"><lane id="W{index}_0" index="0" length="20" speed="5" shape="{},5000 {},5000"/></edge>
              <edge id="E{index}" from="J{index}" to="e{index}" type="highway.secondary"><lane id="E{index}_0" index="0" length="20" speed="5" shape="{},5012 {},5032"/></edge>
              <edge id=":J{index}_0" function="internal"><lane id=":J{index}_0_0" index="0" length="19.3137" speed="5" shape="{},5000 {},5000 {},5008 {},5012"/></edge>
              <edge id="N{index}" from="a{index}" to="b{index}"><lane id="N{index}_0" index="0" length="4.2441" speed="5" shape="{},4999.708 {},5001.168 {},5002.708"/></edge>
              <junction id="w{index}" type="dead_end" intLanes=""/>
              <junction id="e{index}" type="dead_end" intLanes=""/>
              <junction id="a{index}" type="dead_end" intLanes=""/>
              <junction id="b{index}" type="dead_end" intLanes=""/>
              <junction id="J{index}" type="priority" intLanes=":J{index}_0_0" shape="{},4999 {},4999 {},5013 {},5013 {},5001">
                <request index="0" response="0" foes="0" cont="0"/>
              </junction>
              <connection from="W{index}" to="E{index}" fromLane="0" toLane="0" via=":J{index}_0_0"/>
              <connection from=":J{index}_0" to="E{index}" fromLane="0" toLane="0"/>"#,
                x(4968.0),
                x(4988.0),
                x(5000.0),
                x(5000.0),
                x(4988.0),
                x(4992.0),
                x(5000.0),
                x(5000.0),
                x(4997.292),
                x(4998.832),
                x(5000.292),
                x(4987.0),
                x(5001.0),
                x(5001.0),
                x(4999.0),
                x(4987.0),
            )
        };
        let network = |junctions: usize| {
            format!(
                r#"<net>
              <location netOffset="0,0" convBoundary="-7000,-6000,7000,6000"/>
              {}
            </net>"#,
                (0..junctions).map(junction).collect::<String>()
            )
        };
        let mut profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .unwrap()
        .rows()[..1]
            .to_vec();
        profiles[0].geometry = Some(
            laneflow_compiler::RigidTwoAxleGeometryInput {
                wheelbase_m: 2.8,
                track_width_m: 1.6,
                reference_height_m: 0.5,
                rear_overhang_m: 1.1,
                width_m: 1.8,
                bottom_height_m: -0.3,
                top_height_m: 1.0,
                max_steering_angle_rad: 0.54,
                max_steering_rate_rad_s: 0.55,
            }
            .into(),
        );
        for junctions in [1, 3] {
            let (artifacts, _, _) = convert_network_packages(
                &crate::sumo::parse_sumo_network_xml(&network(junctions)).unwrap(),
                &[],
                &profiles,
                &TopologyConvertOptions {
                    regenerate_junction_geometry: true,
                    direction_profile: laneflow_compiler::GeometryDirectionProfile::Compact5Deg,
                    ..TopologyConvertOptions::default()
                },
                ReportSource::unverified_unknown(),
                &Arrivals::default(),
            )
            .expect("another connection keeps clear of the shaped lane");
            assert_eq!(artifacts.junction_regeneration.len(), junctions);
            for record in artifacts.junction_regeneration.values() {
                let record = serde_json::to_value(record).unwrap();
                assert!(record["minRadiusMm"].as_u64().unwrap() >= 6_000, "{record}");
            }
        }
    }

    #[test]
    fn crossing_connections_without_a_source_conflict_get_an_exclusion() {
        use laneflow_static_contract::EntityKind;

        // 两条直行连接在路口内垂直相交，来源请求矩阵没有声明冲突。
        let xml = r#"<net>
              <location netOffset="0,0" convBoundary="-100,-100,100,100"/>
              <edge id="W" from="w" to="K"><lane id="W_0" index="0" length="28" speed="5" shape="-40,0 -12,0"/></edge>
              <edge id="E" from="K" to="e"><lane id="E_0" index="0" length="28" speed="5" shape="12,0 40,0"/></edge>
              <edge id="N" from="n" to="K"><lane id="N_0" index="0" length="28" speed="5" shape="0,40 0,12"/></edge>
              <edge id="S" from="K" to="s"><lane id="S_0" index="0" length="28" speed="5" shape="0,-12 0,-40"/></edge>
              <edge id=":K_0" function="internal"><lane id=":K_0_0" index="0" length="24" speed="5" shape="-12,0 12,0"/></edge>
              <edge id=":K_1" function="internal"><lane id=":K_1_0" index="0" length="24" speed="5" shape="0,12 0,-12"/></edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="n" type="dead_end" intLanes=""/>
              <junction id="s" type="dead_end" intLanes=""/>
              <junction id="K" type="priority" intLanes=":K_0_0 :K_1_0" shape="-13,-13 13,-13 13,13 -13,13">
                <request index="0" response="00" foes="00" cont="0"/>
                <request index="1" response="00" foes="00" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":K_0_0"/>
              <connection from=":K_0" to="E" fromLane="0" toLane="0"/>
              <connection from="N" to="S" fromLane="0" toLane="0" via=":K_1_0"/>
              <connection from=":K_1" to="S" fromLane="0" toLane="0"/>
            </net>"#;
        let mut profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .unwrap()
        .rows()[..1]
            .to_vec();
        profiles[0].geometry = Some(
            laneflow_compiler::RigidTwoAxleGeometryInput {
                wheelbase_m: 2.8,
                track_width_m: 1.6,
                reference_height_m: 0.5,
                rear_overhang_m: 1.1,
                width_m: 1.8,
                bottom_height_m: -0.3,
                top_height_m: 1.0,
                max_steering_angle_rad: 0.54,
                max_steering_rate_rad_s: 0.55,
            }
            .into(),
        );
        let convert = |xml: &str, programs: &[SumoTlLogic]| {
            let mut network = crate::sumo::parse_sumo_network_xml(xml).unwrap();
            network.tl_logics = programs.to_vec();
            convert_network_packages(
                &network,
                programs,
                &profiles,
                &TopologyConvertOptions {
                    regenerate_junction_geometry: true,
                    ..TopologyConvertOptions::default()
                },
                ReportSource::unverified_unknown(),
                &Arrivals::default(),
            )
        };
        let zones = |xml: &str, programs: &[SumoTlLogic]| {
            let (artifacts, _, _) = convert(xml, programs).unwrap();
            let revision = compiled::checked_revision(&artifacts.network_lfca).unwrap();
            let counts = revision.traffic().entity_counts();
            [EntityKind::ParticipantStream, EntityKind::ConflictZone].map(|kind| counts.count(kind))
        };
        assert_eq!(zones(xml, &[]), [2, 1]);
        // 南北向移到 30 m 外，两条连接不再相近，不加互斥。
        let apart = xml
            .replace("0,40 0,12", "30,40 30,12")
            .replace("0,-12 0,-40", "30,-12 30,-40")
            .replace("0,12 0,-12", "30,12 30,-12")
            .replace("-13,-13 13,-13 13,13 -13,13", "-13,-13 33,-13 33,13 -13,13")
            .replace("12,0 40,0", "12,0 20,0");
        assert_eq!(zones(&apart, &[]), [0, 0]);

        // 信号路口声明了冲突，双方都不让行。只有相位把两侧分开时才算已有先后，其余的须加
        // 互斥。两侧在同一相位都受保护时，互斥不能成立。
        let signal = xml
            .replace(
                r#"id="K" type="priority""#,
                r#"id="K" type="traffic_light""#,
            )
            .replace(
                r#"index="0" response="00" foes="00""#,
                r#"index="0" response="00" foes="10""#,
            )
            .replace(
                r#"index="1" response="00" foes="00""#,
                r#"index="1" response="00" foes="01""#,
            )
            .replace(r#"via=":K_0_0""#, r#"via=":K_0_0" tl="K" linkIndex="0""#);
        let both = signal.replace(r#"via=":K_1_0""#, r#"via=":K_1_0" tl="K" linkIndex="1""#);
        let programs = |states: &[&str]| {
            let phases: String = states
                .iter()
                .map(|state| format!(r#"<phase duration="5" state="{state}"/>"#))
                .collect();
            crate::sumo::parse_tll_static_xml(&format!(
                r#"<additional><tlLogic id="K" type="static" programID="0" offset="0">{phases}</tlLogic></additional>"#
            ))
            .unwrap()
        };
        assert_eq!(zones(&both, &programs(&["Gr", "yr", "rG", "ry"])), [0, 0]);
        for (xml, states) in [
            (&both, &["Gr", "yG", "ry"][..]),
            (&both, &["Gg", "yy", "rr"]),
            (&signal, &["G", "y", "r"]),
        ] {
            assert_eq!(zones(xml, &programs(states)), [2, 1], "{states:?}");
        }
        let error = convert(&both, &programs(&["GG", "yy", "rr"]))
            .err()
            .expect("both maneuvers are protected at once");
        assert_eq!(
            error.rejection().0,
            crate::RejectionCode::OccupancyAtSignal,
            "{error}"
        );
    }

    #[test]
    fn regenerated_maneuver_keeps_closed_source_signal_bindings() {
        use crate::output::emit::junction_regeneration::{JunctionReplacement, JunctionStation};
        use laneflow_static_contract::{ManeuverGateOrdinal, SignalControllerOrdinal};

        let network = crate::sumo::parse_sumo_network_xml(include_str!(
            "../../tests/fixtures/minimal/t-junction.net.xml"
        ))
        .unwrap();
        let tll_xml = include_str!("../../tests/fixtures/minimal/t-junction.tll.xml");
        let tll = crate::sumo::parse_tll_static_xml(tll_xml).unwrap();
        let topology = normalize_junctions(&network, &StubWeldGate::BlockedDomain).unwrap();
        let turn = &topology.path_by_connection[&("west".to_owned(), 0, "east".to_owned(), 0)];
        let other = &topology.path_by_connection[&("west".to_owned(), 0, "south".to_owned(), 0)];
        let profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .unwrap();
        let options = TopologyConvertOptions::default();
        let original = convert_network_topology_with_tll_and_profiles(
            &network,
            &tll,
            profiles.rows(),
            &options,
            ReportSource::unverified_unknown(),
        )
        .unwrap();

        let compile = |entry: f64, omitted, programs: &[SumoTlLogic]| {
            convert_junction_trial(
                &network,
                programs,
                profiles.rows(),
                options.direction_profile,
                ReportSource::unverified_unknown(),
                &topology,
                JunctionTrial {
                    junctions: &["sumo:J"],
                    gate_points: Default::default(),
                    yield_policy: None,
                    yield_pairs: Vec::new(),
                    yield_gate_transitions: Default::default(),
                    occupancy_pairs: Vec::new(),
                    excluded_paths: omitted,
                    continuation_paths: Default::default(),
                    replacements: vec![JunctionReplacement {
                        path_id: turn.clone(),
                        curves: Vec::new(),
                        motorway_taper: false,
                        stop_setback_mm: None,
                        sweep_surface: None,
                        entry: JunctionStation {
                            chord: 0,
                            fraction: entry,
                        },
                        exit: JunctionStation {
                            chord: 0,
                            fraction: 0.0,
                        },
                        points: vec![[20.0 * (entry - 1.0), 0.0, 0.0], [10.0, 0.0, 0.0]],
                    }],
                },
            )
        };
        let (regenerated, splice) = compile(1.0, Default::default(), &tll).unwrap();
        assert_eq!(regenerated.junction_regeneration.len(), 1);
        assert!(regenerated.junction_regeneration.contains_key(turn));
        let original = compiled::checked_revision(&original.network_lfca).unwrap();
        let regenerated = compiled::checked_revision(&regenerated.network_lfca).unwrap();
        let connector = compiled::edge_ordinal(&regenerated, &splice.connectors[turn][0]).unwrap();
        assert!((0..2).any(|index| {
            let traffic = regenerated.traffic();
            let gate = traffic
                .relations()
                .maneuver_gate(ManeuverGateOrdinal::from_raw(index))
                .unwrap();
            traffic
                .maneuvers()
                .maneuver_path(gate.path())
                .unwrap()
                .edges()
                .contains(&connector)
        }));
        let read_program = |revision: &laneflow_static_network::SharedNetworkRevision| {
            let relations = revision.traffic().relations();
            let controller = relations
                .signal_controller(SignalControllerOrdinal::from_raw(0))
                .unwrap();
            let phases = controller
                .phases()
                .iter()
                .map(|&ordinal| {
                    let phase = relations.signal_phase(ordinal).unwrap();
                    (phase.duration_ms(), phase.states().collect::<Vec<_>>())
                })
                .collect::<Vec<_>>();
            assert_eq!(controller.cycle_ms(), 70_000);
            assert_eq!(phases.len(), 4);
            let gates = (0..2)
                .map(|index| {
                    let ordinal = ManeuverGateOrdinal::from_raw(index);
                    let gate = relations.maneuver_gate(ordinal).unwrap();
                    assert_eq!(gate.transition_index(), 0);
                    let stop = relations.stop_line(gate.stop_line()).unwrap();
                    assert_eq!(
                        stop.edge(),
                        compiled::edge_ordinal(revision, "sumo:west_0").unwrap()
                    );
                    (
                        revision.identity().stable_id(ordinal).unwrap().to_owned(),
                        gate.signal_group().unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            (controller.offset_ms(), phases, gates)
        };
        assert_eq!(read_program(&regenerated), read_program(&original));

        let error = compile(0.75, Default::default(), &tll).unwrap_err();
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::StopLineWouldMove),
            "{error}"
        );
        let error = compile(1.0, [other.clone()].into(), &tll).unwrap_err();
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::TrialSignalUsersMissing),
            "{error}"
        );

        let permissive = crate::sumo::parse_tll_static_xml(&tll_xml.replace("Gr", "gr")).unwrap();
        let (permissive, _) = compile(1.0, Default::default(), &permissive).unwrap();
        let permissive = compiled::checked_revision(&permissive.network_lfca).unwrap();
        assert_eq!(read_program(&permissive), read_program(&original));
    }

    #[test]
    fn regenerated_demand_keeps_absolute_arrival_and_rejects_removed_station() {
        use crate::{
            convert::arrival::{arrival_key, cut_key, station_mm},
            output::{
                emit::junction_regeneration::{JunctionReplacement, JunctionStation},
                model::{PopulationTableRecord, Route},
            },
        };
        use laneflow_static_network::SpatialBuildOption;

        let mut source = crate::sumo::parse_sumo_network_xml(include_str!(
            "../../tests/fixtures/minimal/t-junction.net.xml"
        ))
        .expect("source network");
        source.tl_logics.clear();
        for connection in &mut source.connections {
            connection.tl_id = None;
            connection.link_index = None;
        }
        source
            .junctions
            .iter_mut()
            .find(|j| j.id == "J")
            .unwrap()
            .junction_type = "priority".to_owned();
        let topology =
            normalize_junctions(&source, &StubWeldGate::BlockedDomain).expect("source topology");
        let turn = &topology.path_by_connection[&("west".to_owned(), 0, "east".to_owned(), 0)];
        let profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .expect("profiles");
        // 连接占用出口车道开头的 `exit_m`。
        let mode = |exit_m: f64| JunctionTrial {
            junctions: &["sumo:J"],
            gate_points: Default::default(),
            yield_policy: None,
            yield_pairs: Vec::new(),
            yield_gate_transitions: Default::default(),
            occupancy_pairs: Vec::new(),
            excluded_paths: Default::default(),
            continuation_paths: Default::default(),
            replacements: vec![JunctionReplacement {
                path_id: turn.clone(),
                curves: Vec::new(),
                motorway_taper: false,
                stop_setback_mm: None,
                sweep_surface: None,
                entry: JunctionStation {
                    chord: 0,
                    fraction: 0.75,
                },
                exit: JunctionStation {
                    chord: 0,
                    fraction: exit_m / 20.0,
                },
                points: vec![[-5.0, 0.0, 0.0], [10.0 + exit_m, 0.0, 0.0]],
            }],
        };
        let demand_at = |range: std::ops::Range<u32>| {
            let (id, position) = (0..100)
                .map(|i| format!("regenerated-arrival-{i}"))
                .map(|id| {
                    let position = station_mm(arrival_key(&id), 20_000).unwrap();
                    (id, position)
                })
                .find(|(_, p)| range.contains(p))
                .expect("draw a deterministic source position");
            (
                DueVehicle {
                    id,
                    type_id: "passenger1".to_owned(),
                    depart: "28800".parse().unwrap(),
                    road_edge_ids: vec!["west".to_owned(), "east".to_owned()],
                    depart_pos: Some("random".to_owned()),
                    random_arrival_on_any_lane: true,
                    source_file_ordinal: 0,
                    source_vehicle_ordinal: 0,
                },
                position,
            )
        };
        let convert = |vehicle, exit_m| {
            convert_static_with_plan(
                &source,
                &[],
                &profiles,
                &[vehicle],
                &TopologyConvertOptions::default(),
                ReportSource::unverified_unknown(),
                Some((&topology, mode(exit_m))),
            )
        };
        let (vehicle, station) = demand_at(15_000..17_000);
        let compiled = convert(vehicle, 5.0).expect("original arrival within retained interval");
        let routes: toml::Table = toml::from_slice(&compiled.routes_toml.unwrap()).unwrap();
        let records: Vec<PopulationTableRecord> = routes["records"].clone().try_into().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].arrival.position_mm, station);
        assert_eq!(records[0].arrival.reference_length_mm, 20_000);
        assert_eq!(records[0].arrival.reference_lane_id, "east_0");
        assert_eq!(records[0].arrival.lane_id, "east_0");

        let catalog: Vec<Route> = routes["routes"].clone().try_into().unwrap();
        let revision = compiled::checked_revision_with_spatial(
            &compiled.topology.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )
        .unwrap();
        let cut = cut_key("east_0", station);
        let ids = &catalog[0].edge_ids;
        let [entry, connector, end] = ids.as_slice() else {
            panic!("route must retain entry, new connector and original arrival: {ids:?}");
        };
        assert_eq!(entry, "sumo:west_0");
        let evidence =
            serde_json::to_value(&compiled.topology.junction_regeneration[turn]).unwrap();
        let published = evidence["connectors"][0].as_str().unwrap();
        assert_eq!(connector, &format!("sumo:{published}"));
        assert_eq!(end, &format!("sumo:{cut}"));
        let ordinal = compiled::edge_ordinal(&revision, &cut).unwrap();
        let lane = revision
            .spatial()
            .unwrap()
            .lane_pose()
            .unwrap()
            .lane_geometry(ordinal)
            .unwrap();
        let endpoint = lane.points().last().unwrap();
        assert!((f64::from(endpoint.x) - (10.0 + f64::from(station) / 1_000.0)).abs() < 0.001);
        let class = compiled::passenger_class(&revision).unwrap();
        crate::catalog::registration_input(&revision, &catalog[0], [(class, None)])
            .expect("register same revision");

        let (vehicle, removed) = demand_at(15_000..17_000);
        let error = convert(vehicle, 18.0).expect_err("removed source station is unreachable");
        assert_eq!(
            error.check_fault().map(|(fault, _)| fault),
            Some(crate::CheckFault::ArrivalStationUnmapped),
            "{error}"
        );
        assert!(
            error.to_string().contains(&format!("arrival {removed} mm")),
            "{error}"
        );
    }

    fn assert_route_storage_between_source_gates(
        grazing_source: &str,
        profiles: &[VehicleProfile],
    ) {
        use crate::convert::arrival::DestinationRoad;
        use crate::output::emit::junction_regeneration::GapParameters;

        let programs = crate::sumo::parse_tll_static_xml(
            r#"<additional><tlLogic id="K" type="static" programID="0" offset="0">
                <phase duration="60" state="G"/>
              </tlLogic></additional>"#,
        )
        .unwrap();
        for (length, expected_ok) in [(4.0, false), (4.18, false), (4.19, true), (7.0, true)] {
            let y = 1.805 + 0.006 * length;
            let following = format!(
                r#"
                <edge id="F" from="K" to="f"><lane id="F_0" index="0" length="20" speed="8" shape="{out},{y} {end},{y}"/></edge>
                <edge id=":K_0" function="internal"><lane id=":K_0_0" index="0" length="5" speed="8" shape="{length},{y} {out},{y}"/></edge>
                <junction id="f" type="dead_end" intLanes=""/>
                <junction id="K" type="traffic_light" intLanes=":K_0_0">
                    <request index="0" response="0" foes="0" cont="0"/>
                </junction>
                <connection from="E" to="F" fromLane="0" toLane="0" via=":K_0_0" tl="K" linkIndex="0"/>
                <connection from=":K_0" to="F" fromLane="0" toLane="0"/>
                </net>"#,
                out = length + 5.0,
                end = length + 25.0
            );
            let xml = grazing_source
                .replace(
                    r#"<edge id="E" from="J" to="e"><lane id="E_0" index="0" length="20" speed="8" shape="0,1.805 20,1.925"/></edge>"#,
                    &format!(r#"<edge id="E" from="J" to="K"><lane id="E_0" index="0" length="{length}" speed="8" shape="0,1.805 {length},{y}"/></edge>"#),
                )
                .replace("</net>", &following);
            let mut source = crate::sumo::parse_sumo_network_xml(&xml).unwrap();
            source.tl_logics.clone_from(&programs);
            let topology = normalize_junctions(&source, &StubWeldGate::BlockedDomain).unwrap();
            let binding = |from: &str, to: &str| {
                topology.path_by_connection[&(from.to_owned(), 0, to.to_owned(), 0)].clone()
            };
            let arrival = |lane: &str, position: u32, length_mm: u32| DestinationRoad {
                reference_lane: lane.to_owned(),
                length_mm,
                vehicles_at: [(position, vec![lane.to_owned()])].into_iter().collect(),
            };
            let arrivals = Arrivals {
                roads: [
                    (
                        "E".to_owned(),
                        arrival("E_0", 505, (length * 1_000.0) as u32),
                    ),
                    ("F".to_owned(), arrival("F_0", 12_500, 20_000)),
                ]
                .into_iter()
                .collect(),
                positions: vec![505, 12_500],
            };
            let converted = convert_network_packages_inner(
                &source,
                &programs,
                profiles,
                &TopologyConvertOptions::default(),
                ReportSource::unverified_unknown(),
                &arrivals,
                Junctions::Trial(
                    &topology,
                    Box::new(JunctionTrial {
                        junctions: &["sumo:J", "sumo:K"],
                        gate_points: Default::default(),
                        yield_policy: Some(GapParameters {
                            name: "trial",
                            version: "shared-road-storage-fixture",
                            lead_ms: 5_000,
                            lag_ms: 2_000,
                            clearance_ms: 500,
                        }),
                        yield_pairs: vec![(binding("W", "E"), binding("S", "N"))],
                        yield_gate_transitions: Default::default(),
                        occupancy_pairs: Vec::new(),
                        excluded_paths: Default::default(),
                        continuation_paths: Default::default(),
                        replacements: Vec::new(),
                    }),
                ),
            );
            if !expected_ok {
                // 两道灯控门之间放不下驶过通行段的车辆，转换时就拒绝。
                let Err(error) = converted else {
                    panic!("the next gate caps available storage");
                };
                assert_eq!(
                    error.check_fault(),
                    Some((
                        crate::CheckFault::PassageExitRoomShort,
                        vec![binding("W", "E").as_str()]
                    )),
                    "{error}"
                );
                continue;
            }
            let (artifact, _, cuts, splice) =
                converted.unwrap_or_else(|error| panic!("mixed LFCA for E {length}m: {error}"));
            let revision = compiled::checked_revision(&artifact.network_lfca).unwrap();
            let routes =
                compiled::Network::new_with_splice(&revision, &source, &cuts, splice.as_ref())
                    .unwrap();
            let record = crate::convert::population::PopulationRecord {
                population_rank: 0,
                vehicle_id: "next-gate".to_owned(),
                type_id: "passenger1".to_owned(),
                depart: "28800".parse().unwrap(),
                road_edge_ids: ["W", "E", "F"].into_iter().map(str::to_owned).collect(),
                source_file_ordinal: 0,
                source_vehicle_ordinal: 0,
            };
            routes
                .expand_record(
                    &compiled::checked_profiles(&revision, &artifact.profiles_lfps).unwrap(),
                    &record,
                    12_500,
                )
                .expect("a farther next gate provides storage");
        }
    }

    #[test]
    fn occupancy_conflict_uses_reservation_without_approach_yield() {
        check_occupancy_conflict(ConflictGateFixture::Single);
    }

    #[test]
    fn staged_conflicts_keep_entry_and_internal_gate_authority_separate() {
        check_occupancy_conflict(ConflictGateFixture::EntryOccupancy);
    }

    #[test]
    fn staged_conflicts_can_bind_directed_yield_at_the_entry_gate() {
        check_occupancy_conflict(ConflictGateFixture::EntryYield);
    }

    enum ConflictGateFixture {
        Single,
        EntryOccupancy,
        EntryYield,
    }

    fn check_occupancy_conflict(fixture: ConflictGateFixture) {
        use crate::audit::world::install;
        use crate::output::emit::junction_regeneration::{
            GapParameters, JunctionReplacement, JunctionStation,
        };
        use laneflow_compiler::RigidTwoAxleGeometryInput;
        use laneflow_runtime::{
            ConflictDecisionOutcome::{Granted, NoGrant},
            ConflictNoGrantReason::{ConflictOccupied, LeadGap},
            PolicyPin, RouteRegisterInput, TickInput, TrafficWorld, VehicleSpawnInput,
            WorldConfigInput, WorldPolicySelection,
        };
        use laneflow_static_contract::{
            EntityKind, ParticipantStreamOrdinal, RightOfWayPolicySetOrdinal, VehicleProfileOrdinal,
        };

        let staged = !matches!(fixture, ConflictGateFixture::Single);
        let entry_yield = matches!(fixture, ConflictGateFixture::EntryYield);
        let (yield_x, occupancy_x) = if entry_yield { (10, 40) } else { (40, 10) };
        let source = crate::sumo::parse_sumo_network_xml(&format!(
            r#"<net>
              <location netOffset="0,0" convBoundary="-100,-100,100,100"/>
              <edge id="W" from="w" to="J"><lane id="W_0" index="0" length="25" speed="8" shape="-35,0 -10,0"/></edge>
              <edge id="E" from="J" to="e"><lane id="E_0" index="0" length="25" speed="8" shape="60,0 85,0"/></edge>
              <edge id="S" from="s" to="J"><lane id="S_0" index="0" length="25" speed="8" shape="{yield_x},-35 {yield_x},-10"/></edge>
              <edge id="N" from="J" to="n"><lane id="N_0" index="0" length="25" speed="8" shape="{yield_x},10 {yield_x},35"/></edge>
              <edge id="C" from="c" to="J"><lane id="C_0" index="0" length="25" speed="8" shape="{occupancy_x},-35 {occupancy_x},-10"/></edge>
              <edge id="D" from="J" to="d"><lane id="D_0" index="0" length="25" speed="8" shape="{occupancy_x},10 {occupancy_x},35"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="70" speed="8" shape="-10,0 60,0"/></edge>
              <edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" length="20" speed="8" shape="{yield_x},-10 {yield_x},10"/></edge>
              <edge id=":J_2" function="internal"><lane id=":J_2_0" index="0" length="20" speed="8" shape="{occupancy_x},-10 {occupancy_x},10"/></edge>
              <junction id="w" type="dead_end" intLanes=""/><junction id="e" type="dead_end" intLanes=""/>
              <junction id="s" type="dead_end" intLanes=""/><junction id="n" type="dead_end" intLanes=""/>
              <junction id="c" type="dead_end" intLanes=""/><junction id="d" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0 :J_1_0 :J_2_0">
                <request index="0" response="010" foes="110" cont="0"/>
                <request index="1" response="000" foes="001" cont="0"/>
                <request index="2" response="000" foes="001" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
              <connection from="S" to="N" fromLane="0" toLane="0" via=":J_1_0"/>
              <connection from=":J_1" to="N" fromLane="0" toLane="0"/>
              <connection from="C" to="D" fromLane="0" toLane="0" via=":J_2_0"/>
              <connection from=":J_2" to="D" fromLane="0" toLane="0"/>
            </net>"#,
        ))
        .unwrap();
        let topology = normalize_junctions(&source, &StubWeldGate::BlockedDomain).unwrap();
        let binding = |from: &str, to: &str| {
            topology.path_by_connection[&(from.to_owned(), 0, to.to_owned(), 0)].clone()
        };
        let mut profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .unwrap()
        .rows()[..1]
            .to_vec();
        profiles[0].geometry = Some(
            RigidTwoAxleGeometryInput {
                wheelbase_m: 2.8,
                track_width_m: 1.6,
                reference_height_m: 0.5,
                rear_overhang_m: 1.1,
                width_m: 1.8,
                bottom_height_m: -0.3,
                top_height_m: 1.0,
                max_steering_angle_rad: 0.54,
                max_steering_rate_rad_s: 0.55,
            }
            .into(),
        );
        let compile = |interior_gate_x: Option<f64>| {
            let subject = binding("W", "E");
            let gate_points = interior_gate_x
                .map(|_| (subject.clone(), 1))
                .into_iter()
                .collect();
            let replacements = interior_gate_x
                .map(|x| JunctionReplacement {
                    path_id: subject.clone(),
                    points: vec![[-12.5, 0.0, 0.0], [x, 0.0, 0.0], [65.0, 0.0, 0.0]],
                    entry: JunctionStation {
                        chord: 0,
                        fraction: 0.9,
                    },
                    exit: JunctionStation {
                        chord: 0,
                        fraction: 0.2,
                    },
                    curves: Vec::new(),
                    motorway_taper: false,
                    stop_setback_mm: None,
                    sweep_surface: None,
                })
                .into_iter()
                .collect();
            convert_junction_trial(
                &source,
                &[],
                &profiles,
                laneflow_compiler::GeometryDirectionProfile::Balanced2Deg,
                ReportSource::unverified_unknown(),
                &topology,
                JunctionTrial {
                    junctions: &["sumo:J"],
                    gate_points,
                    yield_policy: Some(GapParameters {
                        name: "trial",
                        version: "fixture-v1",
                        lead_ms: 5_000,
                        lag_ms: 2_000,
                        clearance_ms: 500,
                    }),
                    yield_pairs: Vec::new(),
                    yield_gate_transitions: entry_yield
                        .then(|| ((binding("W", "E"), binding("S", "N")), [0, 0]))
                        .into_iter()
                        .collect(),
                    occupancy_pairs: vec![[
                        (binding("W", "E"), u32::from(entry_yield)),
                        (binding("C", "D"), 0),
                    ]],
                    excluded_paths: Default::default(),
                    continuation_paths: Default::default(),
                    replacements,
                },
            )
        };
        if staged && !entry_yield {
            for (gate_x, expected) in [
                (14.0, crate::CheckFault::PassageBlocksNextGate),
                (42.0, crate::CheckFault::PassageReachesGate),
            ] {
                let error = compile(Some(gate_x))
                    .err()
                    .unwrap_or_else(|| panic!("unsafe stage at {gate_x} m was accepted"));
                assert_eq!(
                    error.check_fault().map(|(fault, _)| fault),
                    Some(expected),
                    "{error}"
                );
            }
        }
        let (artifact, _) =
            compile(staged.then_some(25.0)).expect("compile mixed conflict passages");
        let revision = compiled::checked_revision(&artifact.network_lfca).unwrap();
        let first_edges = ["sumo:W_0", "sumo:S_0", "sumo:C_0"]
            .map(|key| compiled::edge_ordinal(&revision, key).unwrap());
        let count = revision
            .traffic()
            .entity_counts()
            .count(EntityKind::ParticipantStream);
        assert_eq!(count, if staged { 4 } else { 3 });
        let paths = first_edges.map(|edge| {
            let streams = (0..count)
                .map(ParticipantStreamOrdinal::from_raw)
                .filter_map(|ordinal| {
                    let stream = revision.conflict().participant_stream(ordinal)?;
                    let path = revision
                        .traffic()
                        .maneuvers()
                        .maneuver_path(stream.maneuver_path())?;
                    (path.edges().first() == Some(&edge)).then_some((
                        ordinal,
                        stream.passages(),
                        path.edges().to_vec(),
                    ))
                })
                .collect::<Vec<_>>();
            assert!(!streams.is_empty());
            streams
        });
        let policy = revision
            .policy()
            .policy(RightOfWayPolicySetOrdinal::from_raw(0))
            .unwrap();
        let (priority, priority_passages, _) = &paths[1][0];
        let (occupancy, occupancy_passages, _) = &paths[2][0];
        let classes = policy.stream_classes(*occupancy);
        assert_eq!(
            classes.len(),
            revision
                .identity()
                .entity_count(EntityKind::ParticipantClass) as usize
        );
        for rule in classes {
            let class = rule.class();
            assert_eq!(policy.stream(*occupancy, class).unwrap().priority(), 0);
            assert!(
                policy
                    .stream(*occupancy, class)
                    .unwrap()
                    .gap_profile_index()
                    .is_none()
            );
            let subject_passages = paths[0]
                .iter()
                .flat_map(|(stream, passages, _)| {
                    passages
                        .iter()
                        .enumerate()
                        .map(move |(index, passage)| (*stream, index, passage))
                })
                .collect::<Vec<_>>();
            assert_eq!(subject_passages.len(), 2);
            for (subject, index, passage) in subject_passages {
                let (zone, targets) = policy.yield_targets(subject, class, index as u32).unwrap();
                assert_eq!(zone, passage.conflict_zone());
                assert_eq!(policy.stream(subject, class).unwrap().priority(), 0);
                let transition = revision
                    .traffic()
                    .relations()
                    .maneuver_gate(passage.admission_gate())
                    .unwrap()
                    .transition_index();
                if zone == priority_passages[0].conflict_zone() {
                    assert_eq!(transition, u32::from(staged && !entry_yield));
                    assert_eq!(targets.len(), 1);
                    assert_eq!(targets[0].stream(), *priority);
                } else {
                    assert_eq!(transition, u32::from(entry_yield));
                    assert_eq!(zone, occupancy_passages[0].conflict_zone());
                    assert!(targets.is_empty());
                }
            }
        }
        let scenarios = [
            (1, false, NoGrant(LeadGap)),
            (2, false, Granted),
            (2, true, NoGrant(ConflictOccupied)),
        ];
        for (rival_index, occupied, expected) in scenarios
            .into_iter()
            .filter(|(_, occupied, _)| !entry_yield || !occupied)
        {
            let mut world = install(
                &revision,
                crate::output::emit::test_profiles(&artifact.profiles_lfps),
                WorldPolicySelection::Pinned(PolicyPin {
                    policy: policy.id(),
                }),
                WorldConfigInput {
                    vehicle_capacity: 4,
                    route_capacity: 4,
                    route_edge_occurrence_capacity: 64,
                    route_conflict_occurrence_capacity: 16,
                    fixed_delta_time_ms: 100,
                },
            )
            .expect("install the compiled policy");
            let subject_route = world
                .register_route(RouteRegisterInput::new(paths[0][0].2.clone()))
                .unwrap();
            let rival_route = world
                .register_route(RouteRegisterInput::new(paths[rival_index][0].2.clone()))
                .unwrap();
            let lengths = revision.traffic().lane_lengths_millimetres();
            let profile = VehicleProfileOrdinal::from_raw(0);
            let spawn_subject = |world: &mut TrafficWorld| {
                world
                    .spawn_vehicle(
                        VehicleSpawnInput::new(
                            profile,
                            subject_route,
                            0,
                            lengths[first_edges[0].index()] - 100,
                            1_000,
                        )
                        .with_open_entrance(),
                    )
                    .unwrap()
            };
            let late = staged && ((rival_index == 1) != entry_yield);
            let approaching_inner = late.then(|| {
                let subject = spawn_subject(&mut world);
                let approach_length = lengths[paths[0][0].2[1].index()];
                let mut entered = false;
                for _ in 0..120 {
                    world.step(TickInput::new(100)).unwrap();
                    entered |= world.latest_conflict_decisions().iter().any(|decision| {
                        decision.vehicle() == subject
                            && decision.anchor().hop() == 0
                            && decision.outcome() == Granted
                    });
                    let view = world.vehicle(subject).unwrap();
                    if view.route_edge_index() == 1 && view.progress_mm() + 1_600 >= approach_length
                    {
                        assert!(entered);
                        assert!(world.conflict_reservation(subject).is_none());
                        return subject;
                    }
                }
                panic!("subject did not enter or did not clear its first passage");
            });
            let rival_start =
                lengths[first_edges[rival_index].index()] - if occupied { 100 } else { 3_000 };
            let rival = world
                .spawn_vehicle(
                    VehicleSpawnInput::new(profile, rival_route, 0, rival_start, 1_000)
                        .with_open_entrance(),
                )
                .unwrap();
            if occupied {
                for _ in 0..10 {
                    world.step(TickInput::new(100)).unwrap();
                    if world.conflict_reservation(rival).is_some() {
                        break;
                    }
                }
                assert!(world.conflict_reservation(rival).is_some());
            }
            let subject = approaching_inner.unwrap_or_else(|| spawn_subject(&mut world));
            let outcome = (0..30)
                .find_map(|_| {
                    world.step(TickInput::new(100)).unwrap();
                    world
                        .latest_conflict_decisions()
                        .iter()
                        .find(|decision| {
                            decision.vehicle() == subject
                                && decision.anchor().hop() == u32::from(late)
                        })
                        .map(|decision| decision.outcome())
                })
                .expect("subject reached its admission gate");
            assert_eq!(
                outcome, expected,
                "rival {rival_index}, occupied {occupied}"
            );
            assert_eq!(
                world.conflict_reservation(subject).is_some(),
                expected == Granted
            );
            assert_eq!(world.conflict_reservation(rival).is_some(), occupied);
            if late && expected == NoGrant(LeadGap) {
                // 来车通过以后，同一辆车从第二个门取得许可并驶出这段机动。
                assert_eq!(world.vehicle(subject).unwrap().route_edge_index(), 1);
                let mut inner_granted = false;
                for _ in 0..250 {
                    world.step(TickInput::new(100)).unwrap();
                    inner_granted |= world.latest_conflict_decisions().iter().any(|decision| {
                        decision.vehicle() == subject
                            && decision.anchor().hop() == 1
                            && decision.outcome() == Granted
                    });
                    if world.vehicle(subject).unwrap().route_edge_index() == 3 {
                        break;
                    }
                }
                assert!(inner_granted);
                assert_eq!(world.vehicle(subject).unwrap().route_edge_index(), 3);
            }
        }
    }

    #[test]
    fn source_yield_policy_is_compiled_from_published_passages() {
        use crate::output::emit::junction_regeneration::{
            GapParameters, JunctionReplacement, JunctionStation,
        };
        use laneflow_compiler::RigidTwoAxleGeometryInput;
        use laneflow_static_contract::EntityKind;

        let xml = r#"<net>
          <location netOffset="0,0" convBoundary="-100,-100,100,100"/>
          <edge id="W" from="w" to="J"><lane id="W_0" index="0" length="15" speed="8" shape="-20,0 -5,0"/></edge>
          <edge id="E" from="J" to="e"><lane id="E_0" index="0" length="15" speed="8" shape="5,0 20,0"/></edge>
          <edge id="S" from="s" to="J"><lane id="S_0" index="0" length="15" speed="8" shape="0,-20 0,-5"/></edge>
          <edge id="N" from="J" to="n"><lane id="N_0" index="0" length="15" speed="8" shape="0,5 0,20"/></edge>
          <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="10" speed="5" shape="-5,0 5,0"/></edge>
          <edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" length="10" speed="5" shape="0,-5 0,5"/></edge>
          <junction id="w" type="dead_end" intLanes=""/><junction id="e" type="dead_end" intLanes=""/>
          <junction id="s" type="dead_end" intLanes=""/><junction id="n" type="dead_end" intLanes=""/>
          <junction id="J" type="priority" intLanes=":J_0_0 :J_1_0">
            <request index="0" response="10" foes="10" cont="1"/>
            <request index="1" response="00" foes="01" cont="0"/>
          </junction>
          <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
          <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
          <connection from="S" to="N" fromLane="0" toLane="0" via=":J_1_0"/>
          <connection from=":J_1" to="N" fromLane="0" toLane="0"/>
        </net>"#;
        let source = crate::sumo::parse_sumo_network_xml(xml).expect("source");
        let topology =
            normalize_junctions(&source, &StubWeldGate::BlockedDomain).expect("normalize source");
        let west = topology.path_by_connection[&("W".to_owned(), 0, "E".to_owned(), 0)].clone();
        let south = topology.path_by_connection[&("S".to_owned(), 0, "N".to_owned(), 0)].clone();
        let mut profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .expect("profiles")
        .rows()[..1]
            .to_vec();
        profiles[0].geometry = Some(
            RigidTwoAxleGeometryInput {
                wheelbase_m: 2.8,
                track_width_m: 1.6,
                reference_height_m: 0.5,
                rear_overhang_m: 1.1,
                width_m: 1.8,
                bottom_height_m: -0.3,
                top_height_m: 1.0,
                max_steering_angle_rad: 0.54,
                max_steering_rate_rad_s: 0.55,
            }
            .into(),
        );
        let replacement = |path_id, points| JunctionReplacement {
            path_id,
            curves: Vec::new(),
            motorway_taper: false,
            stop_setback_mm: None,
            sweep_surface: None,
            points,
            entry: JunctionStation {
                chord: 0,
                fraction: 2.0 / 3.0,
            },
            exit: JunctionStation {
                chord: 0,
                fraction: 1.0 / 3.0,
            },
        };
        let (artifact, splice) = convert_junction_trial(
            &source,
            &[],
            &profiles,
            laneflow_compiler::GeometryDirectionProfile::Balanced2Deg,
            ReportSource::unverified_unknown(),
            &topology,
            JunctionTrial {
                junctions: &["sumo:J"],
                gate_points: [(west.clone(), 1)].into_iter().collect(),
                yield_policy: Some(GapParameters {
                    name: "trial",
                    version: "fixture-v1",
                    lead_ms: 5_000,
                    lag_ms: 2_000,
                    clearance_ms: 500,
                }),
                yield_pairs: Vec::new(),
                yield_gate_transitions: Default::default(),
                occupancy_pairs: Vec::new(),
                excluded_paths: Default::default(),
                continuation_paths: Default::default(),
                replacements: vec![
                    replacement(
                        west,
                        vec![[-10.0, 0.0, 0.0], [-6.0, 0.0, 0.0], [10.0, 0.0, 0.0]],
                    ),
                    replacement(south, vec![[0.0, 0.0, -10.0], [0.0, 0.0, 10.0]]),
                ],
            },
        )
        .expect("compile source-owned yield and read back");
        let revision = compiled::checked_revision(&artifact.network_lfca).expect("read LFCA");
        let counts = revision.traffic().entity_counts();
        assert_eq!(counts.count(EntityKind::ManeuverGate), 2);
        assert_eq!(counts.count(EntityKind::ParticipantStream), 2);
        assert_eq!(counts.count(EntityKind::ConflictZone), 1);
        assert_eq!(counts.count(EntityKind::RightOfWayPolicySet), 1);
        let route = |id| {
            use laneflow_static_network::RouteStep;
            let first = compiled::edge_ordinal(&revision, id).unwrap();
            let mut steps = revision.traffic().route_steps(first, None, None).unwrap();
            let Some(RouteStep::Maneuver { append_edges, .. }) = steps.next() else {
                panic!("missing fixture maneuver");
            };
            assert!(steps.next().is_none());
            std::iter::once(first)
                .chain(append_edges.iter().copied())
                .collect::<Vec<_>>()
        };
        let west = route("sumo:W_0");
        let south = route("sumo:S_0");
        let limits = revision
            .traffic()
            .lane_speed_limits_millimetres_per_second();
        assert_eq!(limits[west[0].index()], 8_000);
        assert_eq!(limits[south[0].index()], 8_000);
        // 连接沿用来源内部车道较低的限速，与车型无关。
        for id in splice.connectors.values().flatten() {
            let lane = compiled::edge_ordinal(&revision, id).expect("published connector");
            assert_eq!(limits[lane.index()], 5_000);
        }
        crate::output::emit::assert_runtime_yield(
            &revision,
            &artifact.profiles_lfps,
            &west,
            &south,
        );

        let policy = revision
            .policy()
            .policy(RightOfWayPolicySetOrdinal::from_raw(0))
            .unwrap()
            .id();
        let mut world = crate::audit::world::install(
            &revision,
            crate::output::emit::test_profiles(&artifact.profiles_lfps),
            WorldPolicySelection::Pinned(PolicyPin { policy }),
            WorldConfigInput {
                vehicle_capacity: 2,
                route_capacity: 2,
                route_edge_occurrence_capacity: 16,
                route_conflict_occurrence_capacity: 16,
                fixed_delta_time_ms: 100,
            },
        )
        .unwrap();
        let driving = world.register_route(RouteRegisterInput::new(west)).unwrap();
        let driver = world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    driving,
                    0,
                    5_500,
                    7_000,
                )
                .with_open_entrance(),
            )
            .unwrap();
        let mut braked_on_approach = false;
        let mut entered = false;
        for _ in 0..80 {
            world.step(TickInput::new(100)).unwrap();
            let view = world.vehicle(driver).unwrap();
            if view.route_edge_index() == 0 {
                braked_on_approach |= view.speed_mm_s() < 7_000;
            } else if view.route_edge_index() == 1 {
                assert!(view.speed_mm_s() <= 5_000);
                entered = true;
                break;
            }
        }
        assert!(braked_on_approach && entered);
        // 出口到达切点可位于冲突之后，也可能截断当前机动能够表达的清空锚。
        use crate::convert::arrival::DestinationRoad;
        let cut_source = xml
            .replace(
                r#"length="15" speed="8" shape="5,0 20,0""#,
                r#"length="20" speed="8" shape="0,0 20,0""#,
            )
            .replace(
                r#"length="10" speed="5" shape="-5,0 5,0""#,
                r#"length="5" speed="8" shape="-5,0 0,0""#,
            )
            .replace(
                r#"response="10" foes="10" cont="1""#,
                r#"response="10" foes="10" cont="0""#,
            );
        let grazing_source = cut_source
            .replace(r#"shape="-20,0 -5,0""#, r#"shape="-20,1.925 -7,1.847""#)
            .replace(r#"shape="-5,0 0,0""#, r#"shape="-7,1.847 0,1.805""#)
            .replace(r#"shape="0,0 20,0""#, r#"shape="0,1.805 20,1.925""#)
            .replace(r#"shape="0,-20 0,-5""#, r#"shape="-20,0 -7,0""#)
            .replace(r#"shape="0,-5 0,5""#, r#"shape="-7,0 0,0""#)
            .replace(r#"shape="0,5 0,20""#, r#"shape="0,0 20,0""#);
        for (source_xml, vehicle, position, valid, grazing) in [
            (&cut_source, "exit-cut-5", 4_949, true, false),
            (&cut_source, "exit-cut-188", 505, false, false),
            (&grazing_source, "exit-cut-188", 505, true, true),
        ] {
            let cut_source = crate::sumo::parse_sumo_network_xml(source_xml).unwrap();
            let cut_topology =
                normalize_junctions(&cut_source, &StubWeldGate::BlockedDomain).unwrap();
            let binding = |from: &str, to: &str| {
                cut_topology.path_by_connection[&(from.to_owned(), 0, to.to_owned(), 0)].clone()
            };
            let mut vehicles_at = [(position, vec![vehicle.to_owned()])]
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>();
            let mut positions = vec![position];
            let farther = 12_500;
            if grazing {
                vehicles_at.insert(farther, vec!["past-conflict".to_owned()]);
                positions.push(farther);
            }
            let arrivals = Arrivals {
                roads: [(
                    "E".to_owned(),
                    DestinationRoad {
                        reference_lane: "E_0".to_owned(),
                        length_mm: 20_000,
                        vehicles_at,
                    },
                )]
                .into_iter()
                .collect(),
                positions,
            };
            let trial = JunctionTrial {
                junctions: &["sumo:J"],
                gate_points: Default::default(),
                yield_policy: Some(GapParameters {
                    name: "trial",
                    version: "fixture-v1",
                    lead_ms: 5_000,
                    lag_ms: 2_000,
                    clearance_ms: 500,
                }),
                yield_pairs: vec![(binding("W", "E"), binding("S", "N"))],
                yield_gate_transitions: Default::default(),
                occupancy_pairs: Vec::new(),
                excluded_paths: Default::default(),
                continuation_paths: Default::default(),
                replacements: Vec::new(),
            };
            let result = convert_network_packages_inner(
                &cut_source,
                &[],
                &profiles,
                &TopologyConvertOptions::default(),
                ReportSource::unverified_unknown(),
                &arrivals,
                Junctions::Trial(&cut_topology, Box::new(trial)),
            );
            if valid {
                let (artifact, _, cuts, splice) =
                    result.expect("yield and arrival cuts share a checked LFCA");
                assert_eq!(cuts.lane("sumo:E_0")[0].position_mm, position);
                let revision = compiled::checked_revision(&artifact.network_lfca).unwrap();
                assert_eq!(
                    revision
                        .traffic()
                        .entity_counts()
                        .count(EntityKind::ParticipantStream),
                    2
                );
                if grazing {
                    use laneflow_static_contract::ParticipantStreamOrdinal;
                    use laneflow_static_network::ConflictPathAnchor;
                    let traffic = revision.traffic();
                    let route = |id| {
                        let start = compiled::edge_ordinal(&revision, id).unwrap();
                        let (stream, path) = (0..2)
                            .find_map(|i| {
                                let stream = revision
                                    .conflict()
                                    .participant_stream(ParticipantStreamOrdinal::from_raw(i))?;
                                let path =
                                    traffic.maneuvers().maneuver_path(stream.maneuver_path())?;
                                (path.edges().first() == Some(&start)).then_some((stream, path))
                            })
                            .unwrap();
                        let mut edges = path.edges().to_vec();
                        if id == "sumo:W_0" {
                            // 擦边接触只在折角附近，车尾驶离它时还在路口内的连接上。
                            assert!(matches!(
                                stream.passages()[0].exit(),
                                ConflictPathAnchor::Interior {
                                    path_edge_index: 1,
                                    ..
                                }
                            ));
                            edges.extend(
                                cuts.lane("sumo:E_0").iter().skip(1).map(|cut| {
                                    compiled::edge_ordinal(&revision, &cut.key).unwrap()
                                }),
                            );
                            edges.push(compiled::edge_ordinal(&revision, "sumo:E_0").unwrap());
                        }
                        edges
                    };
                    crate::output::emit::assert_runtime_yield(
                        &revision,
                        &artifact.profiles_lfps,
                        &route("sumo:W_0"),
                        &route("sumo:S_0"),
                    );
                    let routes = compiled::Network::new_with_splice(
                        &revision,
                        &cut_source,
                        &cuts,
                        splice.as_ref(),
                    )
                    .unwrap();
                    let mut record = crate::convert::population::PopulationRecord {
                        population_rank: 0,
                        vehicle_id: vehicle.to_owned(),
                        type_id: "passenger1".to_owned(),
                        depart: "28800".parse().unwrap(),
                        road_edge_ids: vec!["W".to_owned(), "E".to_owned()],
                        source_file_ordinal: 0,
                        source_vehicle_ordinal: 0,
                    };
                    let Err(error) = routes.expand_record(
                        &compiled::checked_profiles(&revision, &artifact.profiles_lfps).unwrap(),
                        &record,
                        position,
                    ) else {
                        panic!("a vehicle finishing at its clearance anchor cannot clear the gate");
                    };
                    assert_eq!(
                        error.check_fault().map(|(fault, _)| fault),
                        Some(crate::CheckFault::ArrivalBeforeClearance),
                        "{error}"
                    );
                    assert!(
                        routes
                            .expand_record(
                                &compiled::checked_profiles(&revision, &artifact.profiles_lfps)
                                    .unwrap(),
                                &record,
                                farther
                            )
                            .is_ok()
                    );
                    record.road_edge_ids.remove(0);
                    assert!(
                        routes
                            .expand_record(
                                &compiled::checked_profiles(&revision, &artifact.profiles_lfps)
                                    .unwrap(),
                                &record,
                                position
                            )
                            .is_ok()
                    );
                }
            } else {
                let error = result
                    .err()
                    .expect("published maneuver cannot express this clearance");
                assert_eq!(
                    error.check_fault().map(|(fault, _)| fault),
                    Some(crate::CheckFault::PassagePastExit),
                    "{error}"
                );
            }
        }

        // 进口车道上的到达切点只把它拆成普通接续的片段，门和道路都没有动，
        // 门前的等候空间不因切分而变小。
        {
            let source = crate::sumo::parse_sumo_network_xml(&cut_source).unwrap();
            let topology = normalize_junctions(&source, &StubWeldGate::BlockedDomain).unwrap();
            let binding = |from: &str, to: &str| {
                topology.path_by_connection[&(from.to_owned(), 0, to.to_owned(), 0)].clone()
            };
            let streams = |arrivals: &Arrivals| {
                let trial = JunctionTrial {
                    junctions: &["sumo:J"],
                    gate_points: Default::default(),
                    yield_policy: Some(GapParameters {
                        name: "trial",
                        version: "fixture-v1",
                        lead_ms: 5_000,
                        lag_ms: 2_000,
                        clearance_ms: 500,
                    }),
                    yield_pairs: vec![(binding("W", "E"), binding("S", "N"))],
                    yield_gate_transitions: Default::default(),
                    occupancy_pairs: Vec::new(),
                    excluded_paths: Default::default(),
                    continuation_paths: Default::default(),
                    replacements: Vec::new(),
                };
                let (artifact, _, cuts, _) = convert_network_packages_inner(
                    &source,
                    &[],
                    &profiles,
                    &TopologyConvertOptions::default(),
                    ReportSource::unverified_unknown(),
                    arrivals,
                    Junctions::Trial(&topology, Box::new(trial)),
                )
                .expect("the yielding vehicle still waits on the same entry lane");
                let revision = compiled::checked_revision(&artifact.network_lfca).unwrap();
                (
                    cuts.lane("sumo:W_0").len(),
                    revision
                        .traffic()
                        .entity_counts()
                        .count(EntityKind::ParticipantStream),
                )
            };
            // 15 m 的进口车道在 14 m 处切开，原车道键只剩门前 1 m 的末片。
            let entry_cut = Arrivals {
                roads: [(
                    "W".to_owned(),
                    DestinationRoad {
                        reference_lane: "W_0".to_owned(),
                        length_mm: 15_000,
                        vehicles_at: [(14_000, vec!["entry-cut".to_owned()])]
                            .into_iter()
                            .collect(),
                    },
                )]
                .into_iter()
                .collect(),
                positions: vec![14_000],
            };
            assert_eq!(streams(&Arrivals::default()), (0, 2));
            assert_eq!(streams(&entry_cut), (1, 2));

            // 门离交点只有 0.5 m 时，车头停在门前，车身已经伸进对方的通行范围，
            // 这道门不能用。进口车道上的到达切分不改变道路和门，结论也不应改变。
            let near_gate = xml
                .replace(
                    r#"response="10" foes="10" cont="1""#,
                    r#"response="10" foes="10" cont="0""#,
                )
                .replace(r#"shape="-20,0 -5,0""#, r#"shape="-15.5,0 -0.5,0""#)
                .replace(
                    r#"length="10" speed="5" shape="-5,0 5,0""#,
                    r#"length="5.5" speed="5" shape="-0.5,0 5,0""#,
                );
            let source = crate::sumo::parse_sumo_network_xml(&near_gate).unwrap();
            let topology = normalize_junctions(&source, &StubWeldGate::BlockedDomain).unwrap();
            let binding = |from: &str, to: &str| {
                topology.path_by_connection[&(from.to_owned(), 0, to.to_owned(), 0)].clone()
            };
            for arrivals in [&Arrivals::default(), &entry_cut] {
                let trial = JunctionTrial {
                    junctions: &["sumo:J"],
                    gate_points: Default::default(),
                    yield_policy: Some(GapParameters {
                        name: "trial",
                        version: "fixture-v1",
                        lead_ms: 5_000,
                        lag_ms: 2_000,
                        clearance_ms: 500,
                    }),
                    yield_pairs: vec![(binding("W", "E"), binding("S", "N"))],
                    yield_gate_transitions: Default::default(),
                    occupancy_pairs: Vec::new(),
                    excluded_paths: Default::default(),
                    continuation_paths: Default::default(),
                    replacements: Vec::new(),
                };
                let error = convert_network_packages_inner(
                    &source,
                    &[],
                    &profiles,
                    &TopologyConvertOptions::default(),
                    ReportSource::unverified_unknown(),
                    arrivals,
                    Junctions::Trial(&topology, Box::new(trial)),
                )
                .err()
                .unwrap_or_else(|| {
                    panic!(
                        "with {} arrival cuts the body waiting at this gate still overlaps the crossing vehicle",
                        arrivals.positions.len()
                    )
                });
                assert_eq!(
                    error.check_fault().map(|(fault, _)| fault),
                    Some(crate::CheckFault::PassageReachesGate),
                    "{} arrival cuts: {error}",
                    arrivals.positions.len()
                );
            }
        }

        assert_route_storage_between_source_gates(&grazing_source, &profiles);

        // 两路口的来源让行都位于入口，E 同时是 J 的出口和 K 的引道。
        let adjoining = xml
            .replace(
                r#"response="10" foes="10" cont="1""#,
                r#"response="10" foes="10" cont="0""#,
            )
            .replace(
                r#"<edge id="E" from="J" to="e"><lane id="E_0" index="0" length="15" speed="8" shape="5,0 20,0"/></edge>"#,
                r#"<edge id="E" from="J" to="K"><lane id="E_0" index="0" length="35" speed="8" shape="5,0 40,0"/></edge>"#,
            )
            .replace(
                "</net>",
                r#"
          <edge id="KE" from="K" to="ke"><lane id="KE_0" index="0" length="15" speed="8" shape="50,0 65,0"/></edge>
          <edge id="KS" from="ks" to="K"><lane id="KS_0" index="0" length="15" speed="8" shape="45,-20 45,-5"/></edge>
          <edge id="KN" from="K" to="kn"><lane id="KN_0" index="0" length="15" speed="8" shape="45,5 45,20"/></edge>
          <edge id=":K_0" function="internal"><lane id=":K_0_0" index="0" length="10" speed="8" shape="40,0 50,0"/></edge>
          <edge id=":K_1" function="internal"><lane id=":K_1_0" index="0" length="10" speed="8" shape="45,-5 45,5"/></edge>
          <junction id="ke" type="dead_end" intLanes=""/><junction id="ks" type="dead_end" intLanes=""/>
          <junction id="kn" type="dead_end" intLanes=""/>
          <junction id="K" type="priority" intLanes=":K_0_0 :K_1_0">
            <request index="0" response="10" foes="10" cont="0"/>
            <request index="1" response="00" foes="01" cont="0"/>
          </junction>
          <connection from="E" to="KE" fromLane="0" toLane="0" via=":K_0_0"/>
          <connection from=":K_0" to="KE" fromLane="0" toLane="0"/>
          <connection from="KS" to="KN" fromLane="0" toLane="0" via=":K_1_0"/>
          <connection from=":K_1" to="KN" fromLane="0" toLane="0"/>
        </net>"#,
            );
        let network =
            crate::sumo::parse_sumo_network_xml(&adjoining).expect("two source junctions");
        let topology = normalize_junctions(&network, &StubWeldGate::BlockedDomain).unwrap();
        let compile = |excluded_paths| {
            convert_junction_trial(
                &network,
                &[],
                &profiles,
                laneflow_compiler::GeometryDirectionProfile::Balanced2Deg,
                ReportSource::unverified_unknown(),
                &topology,
                JunctionTrial {
                    junctions: &["sumo:J", "sumo:K"],
                    replacements: Vec::new(),
                    gate_points: Default::default(),
                    yield_policy: Some(GapParameters {
                        name: "trial",
                        version: "two-junction-fixture-v1",
                        lead_ms: 5_000,
                        lag_ms: 2_000,
                        clearance_ms: 500,
                    }),
                    yield_pairs: Vec::new(),
                    yield_gate_transitions: Default::default(),
                    occupancy_pairs: Vec::new(),
                    excluded_paths,
                    continuation_paths: Default::default(),
                },
            )
        };
        let (joint, _) = compile(Default::default()).expect("compile both sets of source rules");
        let revision = compiled::checked_revision(&joint.network_lfca).unwrap();
        let counts = revision.traffic().entity_counts();
        assert_eq!(counts.count(EntityKind::ManeuverGate), 4);
        assert_eq!(counts.count(EntityKind::ParticipantStream), 4);
        assert_eq!(counts.count(EntityKind::ConflictZone), 2);
        assert_eq!(counts.count(EntityKind::RightOfWayPolicySet), 1);
        let omitted =
            topology.path_by_connection[&("KS".to_owned(), 0, "KN".to_owned(), 0)].clone();
        let error = compile([omitted].into()).unwrap_err();
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::TrialExcludesYieldManeuver),
            "{error}"
        );

        let signal_xml = adjoining
            .replace(r#"<junction id="K" type="priority""#, r#"<junction id="K" type="traffic_light""#)
            .replace(
                r#"<connection from="E" to="KE" fromLane="0" toLane="0" via=":K_0_0"/>"#,
                r#"<connection from="E" to="KE" fromLane="0" toLane="0" via=":K_0_0" tl="K" linkIndex="0"/>"#,
            )
            .replace(
                r#"<connection from="KS" to="KN" fromLane="0" toLane="0" via=":K_1_0"/>"#,
                r#"<connection from="KS" to="KN" fromLane="0" toLane="0" via=":K_1_0" tl="K" linkIndex="1"/>"#,
            );
        let programs = crate::sumo::parse_tll_static_xml(
            r#"<additional>
          <tlLogic id="K" type="static" programID="0" offset="0">
            <phase duration="2" state="Gr"/>
            <phase duration="30" state="rG"/>
          </tlLogic>
        </additional>"#,
        )
        .unwrap();
        let qualify = |source: &SumoNetwork, normalized: &NormalizedTopology| {
            let converted = convert_signals(source, &programs, &normalized.path_by_connection)?;
            crate::output::emit::junction_regeneration::qualify_full_network_source(
                &normalized.maneuver_paths,
                &converted.signals,
                &converted.phase_authority,
                &RequestBindings::new(source, normalized),
                crate::output::emit::junction_regeneration::SourceControls::Enforced,
            )
        };
        let mut overlap = crate::sumo::parse_sumo_network_xml(&signal_xml).unwrap();
        overlap.tl_logics.clone_from(&programs);
        let topology = normalize_junctions(&overlap, &StubWeldGate::BlockedDomain).unwrap();
        assert_eq!(qualify(&overlap, &topology).unwrap().len(), 2);

        // K 的来源信号和 J 的无信号让行共用外道 E，但分别约束不同路口的准入。
        let mut separate = crate::sumo::parse_sumo_network_xml(&signal_xml.replace(
            r#"<junction id="K" type="traffic_light" intLanes=":K_0_0 :K_1_0">
            <request index="0" response="10" foes="10" cont="0"/>"#,
            r#"<junction id="K" type="traffic_light" intLanes=":K_0_0 :K_1_0">
            <request index="0" response="00" foes="10" cont="0"/>"#,
        ))
        .unwrap();
        separate.tl_logics.clone_from(&programs);
        let topology = normalize_junctions(&separate, &StubWeldGate::BlockedDomain).unwrap();
        let obligations =
            qualify(&separate, &topology).expect("production preflight separates owners");
        assert_eq!(obligations.len(), 1);
        let (mixed, _) = convert_junction_trial(
            &separate,
            &programs,
            &profiles,
            laneflow_compiler::GeometryDirectionProfile::Balanced2Deg,
            ReportSource::unverified_unknown(),
            &topology,
            JunctionTrial {
                junctions: &["sumo:J", "sumo:K"],
                replacements: Vec::new(),
                gate_points: Default::default(),
                yield_policy: Some(GapParameters {
                    name: "trial",
                    version: "two-junction-fixture-v1",
                    lead_ms: 5_000,
                    lag_ms: 2_000,
                    clearance_ms: 500,
                }),
                yield_pairs: Vec::new(),
                yield_gate_transitions: Default::default(),
                occupancy_pairs: Vec::new(),
                excluded_paths: Default::default(),
                continuation_paths: Default::default(),
            },
        )
        .expect("preserve protected signals and separate yield control in one module");
        let revision = compiled::checked_revision(&mixed.network_lfca).unwrap();
        let traffic = revision.traffic();
        let counts = traffic.entity_counts();
        assert_eq!(counts.count(EntityKind::ManeuverGate), 4);
        assert_eq!(counts.count(EntityKind::SignalController), 1);
        assert_eq!(counts.count(EntityKind::ParticipantStream), 2);
        assert_eq!(counts.count(EntityKind::ConflictZone), 1);
        assert_eq!(counts.count(EntityKind::RightOfWayPolicySet), 1);
        let route = |lane| {
            use laneflow_static_network::RouteStep;
            let first = compiled::edge_ordinal(&revision, lane).unwrap();
            let mut steps = traffic.route_steps(first, None, None).unwrap();
            let Some(RouteStep::Maneuver { append_edges, .. }) = steps.next() else {
                panic!("missing source maneuver");
            };
            std::iter::once(first)
                .chain(append_edges.iter().copied())
                .collect::<Vec<_>>()
        };
        let mut yielding = route("sumo:W_0");
        // E 的下游端受 K 控制，真实续行须登记穿过该门的完整机动。
        yielding.extend(route("sumo:E_0").into_iter().skip(1));
        crate::output::emit::assert_runtime_yield(
            &revision,
            &mixed.profiles_lfps,
            &yielding,
            &route("sumo:S_0"),
        );

        use laneflow_runtime::{
            PolicyPin, RouteRegisterInput, TickInput, VehicleSpawnInput, WorldConfigInput,
            WorldPolicySelection,
        };
        use laneflow_static_contract::{RightOfWayPolicySetOrdinal, VehicleProfileOrdinal};
        let policy = revision
            .identity()
            .stable_id(RightOfWayPolicySetOrdinal::from_raw(0))
            .unwrap();
        let mut world = crate::audit::world::install(
            &revision,
            crate::output::emit::test_profiles(&mixed.profiles_lfps),
            WorldPolicySelection::Pinned(PolicyPin { policy }),
            WorldConfigInput {
                vehicle_capacity: 2,
                route_capacity: 2,
                route_edge_occurrence_capacity: 16,
                route_conflict_occurrence_capacity: 8,
                fixed_delta_time_ms: 100,
            },
        )
        .expect("install mixed LFCA under the yield policy");
        let route = world
            .register_route(RouteRegisterInput::new(route("sumo:KS_0")))
            .unwrap();
        let subject = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 14_800, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        for _ in 0..20 {
            world.step(TickInput::new(100)).unwrap();
            assert_eq!(
                world.vehicle(subject).unwrap().route_edge_index(),
                0,
                "red gate must hold"
            );
        }
        let passed = (0..100).any(|_| {
            world.step(TickInput::new(100)).unwrap();
            world.vehicle(subject).unwrap().route_edge_index() > 0
        });
        assert!(
            passed,
            "protected green must allow the signal-controlled movement"
        );
    }

    /// #253 W2：诊断模式跳过 lane 级展开，但不跳过入选集 route 边引用校验——
    /// unknown/internal 边引用在诊断模式下同样 fail-closed（K3(a) 失败域不
    /// 因模式而豁免）。
    #[test]
    fn diagnostic_mode_rejects_bad_population_edge_references() {
        let net = include_str!("../../tests/fixtures/minimal/t-junction.net.xml");
        let tll = include_str!("../../tests/fixtures/minimal/t-junction.tll.xml");
        let vtypes = include_str!("../../tests/fixtures/minimal/vtypes.add.xml");
        let options = TopologyConvertOptions {
            emit_infeasibility_report: true,
            ..TopologyConvertOptions::default()
        };
        let due_unknown = r#"<routes>
  <vehicle id="v0" type="passenger1" depart="28800" departPos="random" arrivalPos="random">
    <route edges="west ghost"/>
  </vehicle>
</routes>"#;
        let profiles = super::VehicleProfiles::explicit_xml(vtypes).unwrap();
        let error = super::convert_static_from_inputs(
            net,
            tll,
            &profiles,
            [due_unknown, "<routes/>", "<routes/>"],
            &options,
            ReportSource::unverified_unknown(),
        )
        .expect_err("diagnostic mode must reject unknown route edges");
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::RouteEdgeUnknown),
            "{error}"
        );

        let due_internal = r#"<routes>
  <vehicle id="v1" type="passenger1" depart="28800" departPos="random" arrivalPos="random">
    <route edges="west :J_0"/>
  </vehicle>
</routes>"#;
        let error = super::convert_static_from_inputs(
            net,
            tll,
            &profiles,
            [due_internal, "<routes/>", "<routes/>"],
            &options,
            ReportSource::unverified_unknown(),
        )
        .expect_err("diagnostic mode must reject internal route edges");
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::RouteEdgeInternal),
            "{error}"
        );
    }
}
