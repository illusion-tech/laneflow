use core::mem::size_of;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use laneflow_format::{
    BoundedReReadableObjectSource, CheckedCanonicalNetworkInput, RegistryCheckedFieldValue,
    RegistryCheckedOrdinalVectorView, RegistryCheckedRecordVectorView, RegistryCheckedRowView,
    ValueCheckedObjectView,
};
use laneflow_static_contract::{
    CANONICAL_ARTIFACT_FORMAT_VERSION, CONSTRAINT_CONTRACT_VERSION, CanonicalFrameOrdinal,
    EntityKind, FacilityBandOrdinal, IDENTITY_ENCODING_VERSION, IDENTITY_REGISTRY_REVISION,
    JunctionOrdinal, LaneEdgeOrdinal, MAX_CONFLICT_ZONE_REGION_RING_POINTS, ManeuverGateOrdinal,
    ManeuverPathOrdinal, MovementOrdinal, NETWORK_REVISION_DERIVATION_VERSION,
    ParticipantStreamOrdinal, SPATIAL_JOIN_POSITION_TOLERANCE_METERS,
    STATIC_EXECUTION_CONTRACT_VERSION, StableId128, WaitingZoneOrdinal, hypot_rte_f32,
};

use crate::{
    BuildError, BuildStructure, CanonicalNetworkOrigin, CanonicalPoint, CanonicalPointXZ,
    EntityCounts, LanePoseNetwork, ManeuverTransitionCandidate, PartitionPlanningHints, RangeU32,
    SegmentGeometry, SharedIdentityIndex, SharedManeuverNetwork, SharedNetworkRevision,
    SharedSpatialNetwork, SharedTrafficNetwork, StaticContractVersions,
    identity::{
        allocate_forward_identity, build_identity_order, identity_sort_entry_bytes, kind_index,
        seal_forward_identity,
    },
    spatial::{ConflictZoneRegionEntry, FacilityGeometryEntry},
};

const ENTITY_KIND_COUNT: usize = EntityKind::ALL.len();
const CANCELLATION_POLL_MASK: u32 = 1_023;
const UNASSIGNED_MOVEMENT: u32 = u32::MAX;
const STOP_LINE_PRESENT: u8 = 1;
const ENTRY_GATED_STOP_LINE: u8 = 2;
type PredecessorIndex = (Box<[RangeU32]>, Box<[LaneEdgeOrdinal]>);
type ManeuverCandidateIndex = (Box<[RangeU32]>, Box<[ManeuverTransitionCandidate]>);

/// Spatial retained-data 构建选择；它不进入 LFCA 或持久化配置档。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpatialBuildOption {
    /// 即使 LFCA 携带 spatial payload 也不保留进共享静态路网；几何连通仍校验。
    Omit,
    /// LFCA 携带 spatial payload 时把全部 Spatial 数据保留进共享静态路网。
    RetainAvailable,
}

/// 调用方对一次共享静态路网构建施加的资源上限。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SharedNetworkBuildLimits {
    max_retained_bytes: u64,
    max_scratch_bytes: u64,
    max_policy_work: u64,
    max_station_rows: u32,
}

impl SharedNetworkBuildLimits {
    /// 创建构建资源上限；策略工作预算取默认值。
    #[must_use]
    pub const fn new(max_retained_bytes: u64, max_scratch_bytes: u64) -> Self {
        Self {
            max_retained_bytes,
            max_scratch_bytes,
            max_policy_work: 16_777_216,
            max_station_rows: 128_511,
        }
    }

    /// 设置锚点、分段、命名区间各表的独立行数上限。默认采用常规档。
    #[must_use]
    pub const fn with_max_station_rows(mut self, count: u32) -> Self {
        self.max_station_rows = if count > 16_000_000 {
            16_000_000
        } else {
            count
        };
        self
    }
    /// 返回三张站位表各自的行数上限。
    #[must_use]
    pub const fn max_station_rows(self) -> u32 {
        self.max_station_rows
    }

    /// 返回构建完成后允许持有的保留内存字节上限。
    #[must_use]
    pub const fn max_retained_bytes(self) -> u64 {
        self.max_retained_bytes
    }

    /// 返回构建过程中允许使用的暂存内存字节上限。
    #[must_use]
    pub const fn max_scratch_bytes(self) -> u64 {
        self.max_scratch_bytes
    }

    /// 策略解析的候选/引用访问上限；包含被 Access 拒绝的候选。
    #[must_use]
    pub const fn max_policy_work(self) -> u64 {
        self.max_policy_work
    }

    /// 收紧或显式配置本次构建的策略工作预算，不改变 retained/scratch 上限。
    #[must_use]
    pub const fn with_max_policy_work(mut self, max_policy_work: u64) -> Self {
        self.max_policy_work = max_policy_work;
        self
    }
}

/// 一次构建的非持久化调用选项。
#[derive(Clone, Copy, Debug)]
pub struct SharedNetworkBuildOptions<'a> {
    spatial: SpatialBuildOption,
    limits: SharedNetworkBuildLimits,
    cancellation: Option<&'a AtomicBool>,
}

impl<'a> SharedNetworkBuildOptions<'a> {
    /// 创建一次构建的调用选项；默认不绑定取消标志。
    #[must_use]
    pub const fn new(spatial: SpatialBuildOption, limits: SharedNetworkBuildLimits) -> Self {
        Self {
            spatial,
            limits,
            cancellation: None,
        }
    }

    /// 绑定外部取消标志；构建过程中周期性轮询该标志。
    #[must_use]
    pub const fn with_cancellation(mut self, cancellation: &'a AtomicBool) -> Self {
        self.cancellation = Some(cancellation);
        self
    }

    /// 返回 Spatial retained-data 构建选择。
    #[must_use]
    pub const fn spatial(self) -> SpatialBuildOption {
        self.spatial
    }

    /// 返回本次构建的资源上限。
    #[must_use]
    pub const fn limits(self) -> SharedNetworkBuildLimits {
        self.limits
    }
}

#[derive(Clone, Copy)]
struct BuildCounts {
    contracts: StaticContractVersions,
    entity_counts: EntityCounts,
    entity_count_total: u32,
    identity_count: u32,
    topology_pair_capacity: u32,
    maneuver_path_edge_count: u32,
    maneuver_path_gate_count: u32,
    maneuver_path_waiting_zone_count: u32,
    maneuver_transition_count: u32,
    spatial_present: bool,
    direction_profile: u8,
    lane_geometry_count: u32,
    lane_point_count: u32,
    lane_segment_count: u32,
    facility_geometry_count: u32,
    facility_point_count: u32,
    conflict_region_count: u32,
    conflict_region_point_count: u32,
    conflict_region_max_point_count: u32,
    conflict_passage_count: u32,
    diverging_branches: crate::diverging_branch::DivergingBranchCounts,
    relation_payloads: crate::relations::RelationPayloads,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct TransitionPair {
    predecessor: u32,
    successor: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LaneGeometryEndpoints {
    first: CanonicalPoint,
    last: CanonicalPoint,
}

#[derive(Clone, Copy)]
struct CandidateBuildEntry {
    predecessor: u32,
    candidate: ManeuverTransitionCandidate,
}

#[derive(Clone, Copy)]
struct GateTopology {
    maneuver_path: u32,
    transition_index: u32,
    stop_line: u32,
}

#[derive(Clone, Copy)]
struct WaitingZoneTopology {
    maneuver_path: u32,
    entry_transition_index: u32,
    release_transition_index: u32,
}

#[derive(Clone, Copy)]
struct StopLineTopology {
    lane_edge: u32,
}

#[derive(Clone, Copy)]
struct ManeuverPathBuildEntry {
    movement: MovementOrdinal,
    transition_range: RangeU32,
    waiting_zone_range: RangeU32,
}

impl ManeuverPathBuildEntry {
    const UNASSIGNED: Self = Self {
        movement: MovementOrdinal::from_raw(UNASSIGNED_MOVEMENT),
        transition_range: RangeU32::new(0, 0),
        waiting_zone_range: RangeU32::new(0, 0),
    };
}

#[derive(Clone, Copy)]
struct SequenceRankEntry {
    edge: u32,
    suffix_rank: u32,
    path: u32,
}

struct TopologyPlan {
    pairs: Vec<TransitionPair>,
    candidates: Vec<CandidateBuildEntry>,
    maneuver_paths: Vec<ManeuverPathBuildEntry>,
    waiting_zones: Vec<WaitingZoneOrdinal>,
}

impl TopologyPlan {
    fn successor_count(&self) -> Result<u32, BuildError> {
        u32::try_from(self.pairs.len()).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::LaneSuccessors,
        })
    }
}

/// 从受检 LFCA 构建完全拥有、不可变的共享路网修订。
///
/// # Errors
///
/// 受检 LFCA 携带的静态契约版本不受支持或与 ExecutionContract 行不一致（
/// `ContractMismatch`）、表格引用、实体种类或跨段引用违反输入不变量、路权策略闭合/
/// 身份排序或稳定 ID 匹配失败、Spatial presence 标记与实际 payload 不一致
/// （`SpatialPresenceMismatch`；无 Spatial payload 的 headless LFCA 是合法输入）
/// 或几何非法、访问规则歧义（同类别深度/目标具体度/优先级的规则对同一单元
/// 与参与者类别同时给出 allow 与 deny）、构建预算超限、算术溢出、容量预留失败
/// 或构建被取消时返回相应 [`BuildError`]；失败不产出共享静态路网。
pub fn build_shared_network_revision<S>(
    input: CheckedCanonicalNetworkInput<S>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<Arc<SharedNetworkRevision>, BuildError>
where
    S: BoundedReReadableObjectSource,
{
    build_input(input, options, Declarations::Ordinary)
}

/// 只用于重新构造认证比较的候选值。它不会被交给宿主或用于安装世界。
pub(crate) fn build_for_attestation<S: BoundedReReadableObjectSource>(
    input: CheckedCanonicalNetworkInput<S>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<Arc<SharedNetworkRevision>, BuildError> {
    build_input(input, options, Declarations::Read(Vec::new()))
}

fn build_input<S: BoundedReReadableObjectSource>(
    input: CheckedCanonicalNetworkInput<S>,
    options: SharedNetworkBuildOptions<'_>,
    declarations: Declarations,
) -> Result<Arc<SharedNetworkRevision>, BuildError> {
    #[cfg(test)]
    let input = crate::attestation::test_injection::BuilderInput::new(input);
    build_from_view(
        || input.value_checked_view(),
        |contracts| {
            CanonicalNetworkOrigin::new(
                input.canonical_artifact_digest(),
                input.canonical_artifact_byte_length(),
                input.network_revision(),
                contracts,
            )
        },
        options,
        declarations,
    )
}

enum Declarations {
    Ordinary,
    Read(
        Vec<(
            ManeuverPathOrdinal,
            laneflow_static_contract::BorrowedSteering,
        )>,
    ),
}

pub(crate) fn build_recompiled<'a>(
    objects: [&'a [u8]; 3],
    limits: laneflow_format::FormatLimits,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<
    (
        Arc<SharedNetworkRevision>,
        laneflow_format::BorrowedTurnSources<'a>,
    ),
    BuildError,
> {
    check_cancelled(options)?;
    let [lfca, map, diff] = objects;
    let invalid = |_| BuildError::InputInvariant {
        structure: BuildStructure::ManeuverCandidates,
    };
    let sources = laneflow_format::inspect_borrowed_sources(
        lfca,
        map,
        diff,
        laneflow_format::ExpectedSemanticDiffBase::Genesis,
        limits,
    )
    .map_err(invalid)?;
    let root = build_geometry_view(sources.network(), sources.identity(), options)?;
    Ok((root, sources))
}

pub(crate) fn build_geometry_view(
    view: ValueCheckedObjectView<'_>,
    (digest, len): (
        laneflow_static_contract::Sha256Digest,
        laneflow_static_contract::ExactByteLength,
    ),
    options: SharedNetworkBuildOptions<'_>,
) -> Result<Arc<SharedNetworkRevision>, BuildError> {
    check_cancelled(options)?;
    let revision = view
        .checked_network_revision()
        .map_err(|_| BuildError::InputInvariant {
            structure: BuildStructure::ManeuverCandidates,
        })?;
    build_from_view(
        || view,
        |contracts| CanonicalNetworkOrigin::new(digest, len, revision, contracts),
        options,
        Declarations::Read(Vec::new()),
    )
}

fn build_from_view<'a>(
    read: impl Fn() -> ValueCheckedObjectView<'a>,
    origin: impl FnOnce(StaticContractVersions) -> CanonicalNetworkOrigin,
    options: SharedNetworkBuildOptions<'_>,
    mut declarations: Declarations,
) -> Result<Arc<SharedNetworkRevision>, BuildError> {
    check_cancelled(options)?;
    let mut counts = count_and_preflight(read(), options)?;
    check_scratch_budget(counts, options)?;
    counts.relation_payloads = crate::relations_build::finish_relation_payloads(
        read(),
        &counts.entity_counts,
        counts.relation_payloads,
        options,
    )?;
    let topology = build_topology_plan(read(), &counts, options)?;
    check_retained_budget(counts, topology.successor_count()?, options)?;
    check_cancelled(options)?;

    let mut forward_identity = allocate_forward_identity(&counts.entity_counts)?;
    fill_identity(read(), &counts, &mut forward_identity, options)?;
    let identity_order = build_identity_order(&forward_identity, || check_cancelled(options))?;

    check_cancelled(options)?;
    let traffic = build_traffic(
        read(),
        &counts,
        &forward_identity,
        topology,
        options,
        &mut declarations,
    )?;
    let identity =
        SharedIdentityIndex::from_parts(seal_forward_identity(forward_identity), identity_order);
    let conflict = crate::conflict::build_conflict(
        read(),
        &traffic,
        &identity,
        counts.conflict_passage_count,
        |ordinal| poll_cancelled(options, ordinal),
    )?;
    let planning_hints =
        PartitionPlanningHints::from_traffic(&traffic, |ordinal| poll_cancelled(options, ordinal))?;
    let spatial = build_spatial(read(), &counts, &traffic, options)?;

    let prior_retained = size_of::<SharedNetworkRevision>() as u64
        + traffic.retained_logical_bytes()
        + identity.retained_logical_bytes()
        + conflict.retained_logical_bytes()
        + planning_hints.retained_logical_bytes()
        + spatial
            .as_ref()
            .map_or(0, SharedSpatialNetwork::retained_logical_bytes);
    let station = crate::station::build(read(), &traffic, prior_retained, options)?;
    let prior_retained = prior_retained + station.retained_logical_bytes();
    let policy = crate::policy_build::build(
        read(),
        &traffic,
        &conflict,
        &identity,
        prior_retained,
        options,
    )?;

    check_cancelled(options)?;
    let origin = origin(counts.contracts);
    let revision = SharedNetworkRevision {
        origin,
        traffic,
        identity,
        planning_hints,
        conflict,
        policy,
        station,
        spatial,
        borrowed_turns: Box::default(),
    };
    let revision = match declarations {
        Declarations::Read(turns) => SharedNetworkRevision {
            borrowed_turns: turns.into(),
            ..revision
        },
        #[cfg(feature = "attestation-fixtures")]
        Declarations::Ordinary => crate::borrowed_turn_fixtures::read_declarations(revision)?,
        #[cfg(not(feature = "attestation-fixtures"))]
        Declarations::Ordinary => revision,
    };
    let retained = revision.retained_logical_bytes();
    if retained > options.limits.max_retained_bytes {
        return Err(BuildError::BudgetExceeded {
            structure: BuildStructure::RetainedOutput,
            required: retained,
            limit: options.limits.max_retained_bytes,
        });
    }
    Ok(Arc::new(revision))
}

fn count_and_preflight(
    view: ValueCheckedObjectView<'_>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<BuildCounts, BuildError> {
    let registry = view.registry_view();
    let contract_row = singleton_row(view, 0, BuildStructure::ContractVersions)?;
    let contracts = StaticContractVersions::new(
        checked_u16(contract_row, 1, BuildStructure::ContractVersions)?,
        checked_u16(contract_row, 2, BuildStructure::ContractVersions)?,
        checked_u16(contract_row, 3, BuildStructure::ContractVersions)?,
        checked_u16(contract_row, 4, BuildStructure::ContractVersions)?,
        checked_u16(contract_row, 5, BuildStructure::ContractVersions)?,
        checked_u16(contract_row, 6, BuildStructure::ContractVersions)?,
    );
    validate_supported_contract_versions(contracts)?;

    let entity_section = registry.section(2).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::CanonicalEntityTable,
    })?;
    let mut entity_counts = [0_u32; ENTITY_KIND_COUNT];
    let mut entity_count_total = 0_u32;
    for table in entity_section.tables() {
        let entity_kind =
            EntityKind::from_code(table.kind()).ok_or(BuildError::InputInvariant {
                structure: BuildStructure::CanonicalEntityTable,
            })?;
        if entity_kind.network_table_index().is_none() {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::CanonicalEntityTable,
            });
        }
        let slot = kind_index(entity_kind);
        let Some(count) = entity_counts.get_mut(slot) else {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::CanonicalEntityTable,
            });
        };
        *count = table.row_count();
        entity_count_total = checked_add_count(
            entity_count_total,
            table.row_count(),
            BuildStructure::CanonicalEntityTable,
        )?;
    }
    let entity_counts = EntityCounts::new(entity_counts);

    let participant_stream_table = entity_section.table(21).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::Conflict,
    })?;
    let mut conflict_passage_count = 0_u32;
    for row in participant_stream_table.rows() {
        conflict_passage_count = checked_add_count(
            conflict_passage_count,
            checked_record_vector(row, 5, BuildStructure::Conflict)?.len(),
            BuildStructure::Conflict,
        )?;
    }

    let identity_count = registry
        .section(1)
        .and_then(|section| section.table(0))
        .map(|table| table.row_count())
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::CanonicalIdentity,
        })?;

    let lane_table = entity_section.table(3).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::LaneEdge,
    })?;
    let mut canonical_successor_count = 0_u32;
    for (index, row) in lane_table.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        canonical_successor_count = canonical_successor_count
            .checked_add(checked_ordinal_vector(row, 5, BuildStructure::LaneSuccessors)?.len())
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::LaneSuccessors,
            })?;
    }

    let maneuver_path_table = entity_section.table(6).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::ManeuverPath,
    })?;
    let mut maneuver_path_edge_count = 0_u32;
    let mut maneuver_path_gate_count = 0_u32;
    let mut maneuver_path_waiting_zone_count = 0_u32;
    let mut maneuver_transition_count = 0_u32;
    for (index, row) in maneuver_path_table.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let edges = checked_ordinal_vector(row, 4, BuildStructure::ManeuverPath)?;
        if edges.len() < 2 {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            });
        }
        maneuver_path_edge_count = checked_add_count(
            maneuver_path_edge_count,
            edges.len(),
            BuildStructure::ManeuverPath,
        )?;
        maneuver_transition_count = checked_add_count(
            maneuver_transition_count,
            edges
                .len()
                .checked_sub(1)
                .ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverPath,
                })?,
            BuildStructure::ManeuverCandidates,
        )?;
        maneuver_path_gate_count = checked_add_count(
            maneuver_path_gate_count,
            checked_ordinal_vector(row, 5, BuildStructure::ManeuverPath)?.len(),
            BuildStructure::ManeuverPath,
        )?;
        maneuver_path_waiting_zone_count = checked_add_count(
            maneuver_path_waiting_zone_count,
            checked_ordinal_vector(row, 6, BuildStructure::ManeuverPath)?.len(),
            BuildStructure::ManeuverPath,
        )?;
    }
    let topology_pair_capacity = checked_add_count(
        canonical_successor_count,
        maneuver_transition_count,
        BuildStructure::LaneSuccessors,
    )?;

    let spatial_section = registry.section(4).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::SpatialPresence,
    })?;
    let presence = spatial_section
        .table(0)
        .and_then(|table| table.row(0))
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::SpatialPresence,
        })?;
    let spatial_present = checked_u8(presence, 1, BuildStructure::SpatialPresence)? != 0;
    let direction_profile = checked_u8(presence, 2, BuildStructure::SpatialPresence)?;

    let lane_geometry_table = spatial_section.table(1).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::LaneEdgeGeometry,
    })?;
    let lane_geometry_count = lane_geometry_table.row_count();
    let mut lane_point_count = 0_u32;
    let mut lane_segment_count = 0_u32;
    for (index, row) in lane_geometry_table.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        lane_point_count = checked_add_count(
            lane_point_count,
            checked_record_vector(row, 4, BuildStructure::LaneEdgeGeometry)?.len(),
            BuildStructure::LaneEdgeGeometry,
        )?;
        lane_segment_count = checked_add_count(
            lane_segment_count,
            checked_record_vector(row, 5, BuildStructure::LaneEdgeGeometry)?.len(),
            BuildStructure::LaneEdgeGeometry,
        )?;
    }

    let facility_geometry_table = spatial_section.table(2).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::FacilityBandGeometry,
    })?;
    let facility_geometry_count = facility_geometry_table.row_count();
    let mut facility_point_count = 0_u32;
    for (index, row) in facility_geometry_table.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        facility_point_count = checked_add_count(
            facility_point_count,
            checked_record_vector(row, 3, BuildStructure::FacilityBandGeometry)?.len(),
            BuildStructure::FacilityBandGeometry,
        )?;
    }

    let conflict_region_table = spatial_section.table(3).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::ConflictZoneRegion,
    })?;
    let conflict_region_count = conflict_region_table.row_count();
    let mut conflict_region_point_count = 0_u32;
    let mut conflict_region_max_point_count = 0_u32;
    for (index, row) in conflict_region_table.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let ring_point_count =
            checked_record_vector(row, 5, BuildStructure::ConflictZoneRegion)?.len();
        if ring_point_count > MAX_CONFLICT_ZONE_REGION_RING_POINTS {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::ConflictZoneRegion,
            });
        }
        conflict_region_point_count = checked_add_count(
            conflict_region_point_count,
            ring_point_count,
            BuildStructure::ConflictZoneRegion,
        )?;
        conflict_region_max_point_count = conflict_region_max_point_count.max(ring_point_count);
    }

    let has_spatial_payload = direction_profile != 0
        || entity_counts.count(EntityKind::CanonicalFrame) != 0
        || lane_geometry_count != 0
        || facility_geometry_count != 0
        || conflict_region_count != 0;
    if spatial_present != has_spatial_payload {
        return Err(BuildError::SpatialPresenceMismatch);
    }

    let execution_row = singleton_row(view, 5, BuildStructure::ExecutionContract)?;
    if checked_u16(execution_row, 1, BuildStructure::ExecutionContract)?
        != contracts.static_execution_contract_version()
        || checked_u16(execution_row, 2, BuildStructure::ExecutionContract)?
            != contracts.constraint_contract_version()
    {
        return Err(BuildError::ContractMismatch {
            structure: BuildStructure::ExecutionContract,
        });
    }

    Ok(BuildCounts {
        contracts,
        entity_counts,
        entity_count_total,
        identity_count,
        topology_pair_capacity,
        maneuver_path_edge_count,
        maneuver_path_gate_count,
        maneuver_path_waiting_zone_count,
        maneuver_transition_count,
        spatial_present,
        direction_profile,
        lane_geometry_count,
        lane_point_count,
        lane_segment_count,
        facility_geometry_count,
        facility_point_count,
        conflict_region_count,
        conflict_region_point_count,
        conflict_region_max_point_count,
        conflict_passage_count,
        diverging_branches: crate::diverging_branch::count(view, options)?,
        relation_payloads: crate::relations_build::count_relation_payloads(
            view,
            &entity_counts,
            options,
        )?,
    })
}

fn check_retained_budget(
    counts: BuildCounts,
    runtime_successor_count: u32,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    let lane_count = counts.entity_counts.count(EntityKind::LaneEdge);
    let maneuver_path_count = counts.entity_counts.count(EntityKind::ManeuverPath);
    let mut retained = u64::try_from(size_of::<SharedNetworkRevision>()).map_err(|_| {
        BuildError::ArithmeticOverflow {
            structure: BuildStructure::RetainedOutput,
        }
    })?;
    retained = add_retained::<StableId128>(retained, counts.entity_count_total)?;
    // 各种类按 StableId 排列的 typed ordinal，每个稳定实体 4 B。
    retained = add_retained::<u32>(retained, counts.identity_count)?;
    retained = add_retained::<laneflow_static_contract::DesignVehicle>(retained, lane_count)?;
    retained =
        add_retained::<laneflow_static_contract::DesignVehicle>(retained, maneuver_path_count)?;
    retained = add_retained::<u32>(
        retained,
        lane_count
            .checked_mul(2)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::RetainedOutput,
            })?,
    )?;
    retained = add_retained::<RangeU32>(
        retained,
        lane_count
            .checked_mul(2)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::RetainedOutput,
            })?,
    )?;
    retained = add_retained::<LaneEdgeOrdinal>(
        retained,
        runtime_successor_count
            .checked_mul(2)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::RetainedOutput,
            })?,
    )?;
    retained = add_retained::<u32>(retained, lane_count)?;
    retained = add_retained::<MovementOrdinal>(retained, maneuver_path_count)?;
    retained = add_retained::<RangeU32>(
        retained,
        maneuver_path_count
            .checked_mul(3)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::RetainedOutput,
            })?,
    )?;
    retained = add_retained::<LaneEdgeOrdinal>(retained, counts.maneuver_path_edge_count)?;
    retained = add_retained::<ManeuverGateOrdinal>(retained, counts.maneuver_path_gate_count)?;
    retained =
        add_retained::<WaitingZoneOrdinal>(retained, counts.maneuver_path_waiting_zone_count)?;
    retained = add_retained::<RangeU32>(retained, lane_count)?;
    retained =
        add_retained::<ManeuverTransitionCandidate>(retained, counts.maneuver_transition_count)?;

    retained = retained
        .checked_add(crate::relations::relation_retained_floor(
            &counts.entity_counts,
            counts.relation_payloads,
        )?)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::RetainedOutput,
        })?;

    let diverging = counts.diverging_branches;
    if diverging.rows != 0 {
        retained = add_retained::<RangeU32>(retained, lane_count)?;
        retained =
            add_retained::<crate::diverging_branch::DivergingBranchRow>(retained, diverging.rows)?;
        retained = add_retained::<LaneEdgeOrdinal>(retained, diverging.edges)?;
        retained = add_retained::<RangeU32>(retained, lane_count)?;
        retained = add_retained::<u32>(retained, diverging.leader_edges)?;
    }

    let conflict_zone_count = counts.entity_counts.count(EntityKind::ConflictZone);
    let participant_stream_count = counts.entity_counts.count(EntityKind::ParticipantStream);
    retained = add_retained::<JunctionOrdinal>(retained, conflict_zone_count)?;
    retained =
        add_retained::<RangeU32>(retained, counts.entity_counts.count(EntityKind::Junction))?;
    retained = add_retained::<laneflow_static_contract::ConflictZoneOrdinal>(
        retained,
        conflict_zone_count,
    )?;
    retained = add_retained::<RangeU32>(retained, conflict_zone_count)?;
    retained = add_retained::<ParticipantStreamOrdinal>(retained, counts.conflict_passage_count)?;
    retained = add_retained::<JunctionOrdinal>(retained, participant_stream_count)?;
    retained =
        add_retained::<RangeU32>(retained, counts.entity_counts.count(EntityKind::Junction))?;
    retained = add_retained::<ParticipantStreamOrdinal>(retained, participant_stream_count)?;
    retained = add_retained::<ManeuverPathOrdinal>(retained, participant_stream_count)?;
    retained = add_retained::<RangeU32>(
        retained,
        counts.entity_counts.count(EntityKind::ManeuverPath),
    )?;
    retained = add_retained::<ParticipantStreamOrdinal>(retained, participant_stream_count)?;
    retained = add_retained::<RangeU32>(retained, participant_stream_count)?;
    retained = add_retained::<crate::ConflictPassage>(retained, counts.conflict_passage_count)?;

    if options.spatial == SpatialBuildOption::RetainAvailable && counts.spatial_present {
        if counts.lane_geometry_count != 0 {
            retained = add_retained::<CanonicalFrameOrdinal>(retained, lane_count)?;
            retained = add_retained::<f32>(retained, lane_count)?;
            retained = add_retained::<RangeU32>(
                retained,
                lane_count
                    .checked_mul(2)
                    .ok_or(BuildError::ArithmeticOverflow {
                        structure: BuildStructure::RetainedOutput,
                    })?,
            )?;
            retained = add_retained::<CanonicalPoint>(retained, counts.lane_point_count)?;
            retained = add_retained::<SegmentGeometry>(retained, counts.lane_segment_count)?;
        }
        retained = add_retained::<FacilityGeometryEntry>(retained, counts.facility_geometry_count)?;
        retained = add_retained::<CanonicalPoint>(retained, counts.facility_point_count)?;
        retained = add_retained::<ConflictZoneRegionEntry>(retained, counts.conflict_region_count)?;
        retained = add_retained::<CanonicalPointXZ>(retained, counts.conflict_region_point_count)?;
    }

    if retained > options.limits.max_retained_bytes {
        return Err(BuildError::BudgetExceeded {
            structure: BuildStructure::RetainedOutput,
            required: retained,
            limit: options.limits.max_retained_bytes,
        });
    }

    Ok(())
}

fn check_scratch_budget(
    counts: BuildCounts,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    let lane_count = counts.entity_counts.count(EntityKind::LaneEdge);
    let topology_pairs = structure_bytes::<TransitionPair>(
        counts.topology_pair_capacity,
        BuildStructure::BuilderScratch,
    )?;
    let candidate_entries = structure_bytes::<CandidateBuildEntry>(
        counts.maneuver_transition_count,
        BuildStructure::BuilderScratch,
    )?;
    let maneuver_path_entries = structure_bytes::<ManeuverPathBuildEntry>(
        counts.entity_counts.count(EntityKind::ManeuverPath),
        BuildStructure::BuilderScratch,
    )?;
    let waiting_zone_entries = structure_bytes::<WaitingZoneOrdinal>(
        counts.maneuver_path_waiting_zone_count,
        BuildStructure::BuilderScratch,
    )?;
    let topology_base = topology_pairs
        .checked_add(candidate_entries)
        .and_then(|bytes| bytes.checked_add(maneuver_path_entries))
        .and_then(|bytes| bytes.checked_add(waiting_zone_entries))
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let gate_lookup = structure_bytes::<GateTopology>(
        counts.entity_counts.count(EntityKind::ManeuverGate),
        BuildStructure::BuilderScratch,
    )?;
    let waiting_zone_lookup = structure_bytes::<WaitingZoneTopology>(
        counts.entity_counts.count(EntityKind::WaitingZone),
        BuildStructure::BuilderScratch,
    )?;
    let stop_line_lookup = structure_bytes::<StopLineTopology>(
        counts.entity_counts.count(EntityKind::StopLine),
        BuildStructure::BuilderScratch,
    )?;
    let maneuver_lookup = gate_lookup
        .checked_add(waiting_zone_lookup)
        .and_then(|bytes| bytes.checked_add(stop_line_lookup))
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let stop_line_count = counts.entity_counts.count(EntityKind::StopLine);
    let stop_line_lane_owner_count = if stop_line_count == 0 { 0 } else { lane_count };
    let stop_line_lane_owners =
        structure_bytes::<u8>(stop_line_lane_owner_count, BuildStructure::BuilderScratch)?;
    let maneuver_lookup = maneuver_lookup.checked_add(stop_line_lane_owners).ok_or(
        BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        },
    )?;
    let maneuver_path_count = counts.entity_counts.count(EntityKind::ManeuverPath);
    let sequence_rank_entry_multiplier = match maneuver_path_count {
        0 | 1 => 0,
        2..=256 => 1,
        _ => 2,
    };
    let sequence_rank_entries = maneuver_path_count
        .checked_mul(sequence_rank_entry_multiplier)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let sequence_rank_scratch = structure_bytes::<SequenceRankEntry>(
        sequence_rank_entries,
        BuildStructure::BuilderScratch,
    )?;
    let entry_gate_coverage = if stop_line_count == 0 {
        0
    } else {
        let pair_count =
            maneuver_path_count
                .checked_mul(2)
                .ok_or(BuildError::ArithmeticOverflow {
                    structure: BuildStructure::BuilderScratch,
                })?;
        structure_bytes::<TransitionPair>(pair_count, BuildStructure::BuilderScratch)?
            .checked_add(structure_bytes::<u32>(
                lane_count,
                BuildStructure::BuilderScratch,
            )?)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::BuilderScratch,
            })?
    };
    let post_lookup_closure = stop_line_lane_owners
        .checked_add(sequence_rank_scratch.max(entry_gate_coverage))
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let radix_pairs = structure_bytes::<TransitionPair>(
        counts.topology_pair_capacity,
        BuildStructure::BuilderScratch,
    )?;
    let dense_cursors = structure_bytes::<u32>(lane_count, BuildStructure::BuilderScratch)?;
    let radix_sort = stop_line_lane_owners
        .checked_add(radix_pairs)
        .and_then(|bytes| bytes.checked_add(dense_cursors))
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    // 身份排列逐种类排序：源与目标两份暂存按最大种类规模预留；排列本身计入保留内存。
    // 身份行数与各种类实体数在填充时逐种类核对相等，最大种类规模不超过身份总数。
    let largest_kind = counts
        .entity_counts
        .as_array()
        .iter()
        .copied()
        .max()
        .unwrap_or(0)
        .min(counts.identity_count);
    let identity_scratch = u64::from(largest_kind)
        .checked_mul(2 * identity_sort_entry_bytes() as u64)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let predecessor_scratch = structure_bytes::<u32>(lane_count, BuildStructure::BuilderScratch)?;
    let scratch = topology_base
        .checked_add(
            maneuver_lookup
                .max(radix_sort)
                .max(identity_scratch)
                .max(predecessor_scratch)
                .max(post_lookup_closure),
        )
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let spatial_join_scratch = if options.spatial == SpatialBuildOption::Omit {
        structure_bytes::<CanonicalFrameOrdinal>(
            counts.lane_geometry_count,
            BuildStructure::BuilderScratch,
        )?
        .checked_add(structure_bytes::<LaneGeometryEndpoints>(
            counts.lane_geometry_count,
            BuildStructure::BuilderScratch,
        )?)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?
    } else {
        0
    };
    // 设计车辆闭包在拓扑暂存释放后独占一张逐边位图。
    let scratch = scratch.max(spatial_join_scratch).max(structure_bytes::<u8>(
        lane_count,
        BuildStructure::BuilderScratch,
    )?);
    let scratch = scratch.max(relation_scratch_bytes(
        &counts.entity_counts,
        counts.relation_payloads,
    )?);
    let scratch = scratch.max(counts.relation_payloads.pass_a_scratch);
    let conflict_owner_count = counts
        .entity_counts
        .count(EntityKind::ConflictZone)
        .max(counts.entity_counts.count(EntityKind::Junction))
        .max(counts.entity_counts.count(EntityKind::ManeuverPath));
    let conflict_scratch =
        structure_bytes::<u32>(conflict_owner_count, BuildStructure::BuilderScratch)?
            .checked_mul(2)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::BuilderScratch,
            })?;
    let scratch = scratch.max(conflict_scratch);
    // 区域验证同时保留一份 ring，并在精确面积符号求和中保留至多两份、每份
    // `2 * point_count` 的 f64 expansion。这里按单个最大 ring 计峰值，而不是把所有
    // region 的点数误当成同时存续。
    let conflict_expansion_count = counts
        .conflict_region_max_point_count
        .checked_mul(4)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let conflict_region_scratch = structure_bytes::<CanonicalPointXZ>(
        counts.conflict_region_max_point_count,
        BuildStructure::BuilderScratch,
    )?
    .checked_add(structure_bytes::<f64>(
        conflict_expansion_count,
        BuildStructure::BuilderScratch,
    )?)
    .ok_or(BuildError::ArithmeticOverflow {
        structure: BuildStructure::BuilderScratch,
    })?;
    let scratch = scratch.max(conflict_region_scratch);
    let scratch = scratch.max(crate::diverging_branch::scratch_bytes(
        counts.diverging_branches,
        lane_count,
    )?);
    if scratch > options.limits.max_scratch_bytes {
        return Err(BuildError::BudgetExceeded {
            structure: BuildStructure::BuilderScratch,
            required: scratch,
            limit: options.limits.max_scratch_bytes,
        });
    }
    Ok(())
}

fn relation_scratch_bytes(
    entity_counts: &EntityCounts,
    payloads: crate::relations::RelationPayloads,
) -> Result<u64, BuildError> {
    let unique_limit = EntityKind::ALL
        .iter()
        .map(|kind| entity_counts.count(*kind))
        .max()
        .unwrap_or(0)
        .max(1);
    let unique = structure_bytes::<u32>(unique_limit, BuildStructure::BuilderScratch)?;
    let intern_node = u64::try_from(size_of::<(Box<str>, u32)>() + 3 * size_of::<usize>())
        .map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let intern = u64::from(payloads.intern_keys)
        .checked_mul(intern_node)
        .and_then(|bytes| bytes.checked_add(u64::from(payloads.intern_utf8)))
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let class_count = entity_counts.count(EntityKind::ParticipantClass);
    let class_scratch = structure_bytes::<u32>(class_count, BuildStructure::BuilderScratch)?
        .checked_mul(5)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?
        .checked_add(structure_bytes::<usize>(
            class_count,
            BuildStructure::BuilderScratch,
        )?)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?
        .checked_add(structure_bytes::<Vec<u32>>(
            class_count,
            BuildStructure::BuilderScratch,
        )?)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?
        .checked_add(structure_bytes::<Option<u32>>(
            class_count,
            BuildStructure::BuilderScratch,
        )?)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let lane_count = entity_counts.count(EntityKind::LaneEdge);
    let path_count = entity_counts.count(EntityKind::ManeuverPath);
    let bucket_units = lane_count
        .checked_add(entity_counts.count(EntityKind::LaneGroup))
        .and_then(|count| count.checked_add(entity_counts.count(EntityKind::RoadSection)))
        .and_then(|count| count.checked_add(path_count))
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let bucket_headers = structure_bytes::<Vec<u32>>(bucket_units, BuildStructure::BuilderScratch)?;
    let verdicts = if class_count == 0 {
        0
    } else {
        let targets = entity_counts
            .count(EntityKind::RoadSection)
            .checked_add(entity_counts.count(EntityKind::LaneGroup))
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::BuilderScratch,
            })?;
        let verdict_rows =
            targets
                .checked_mul(class_count)
                .ok_or(BuildError::ArithmeticOverflow {
                    structure: BuildStructure::BuilderScratch,
                })?;
        structure_bytes::<(u32, u8, i32, Option<u32>, Option<u32>)>(
            verdict_rows,
            BuildStructure::BuilderScratch,
        )?
        .checked_mul(3)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?
    };
    let access_scratch =
        bucket_headers
            .checked_add(verdicts)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::BuilderScratch,
            })?;
    let peak = class_scratch.max(access_scratch);
    unique
        .checked_add(intern)
        .and_then(|bytes| bytes.checked_add(peak))
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })
}

fn build_topology_plan(
    view: ValueCheckedObjectView<'_>,
    counts: &BuildCounts,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<TopologyPlan, BuildError> {
    let entity_section = view
        .registry_view()
        .section(2)
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::CanonicalEntityTable,
        })?;
    let lane_count = counts.entity_counts.count(EntityKind::LaneEdge);
    let maneuver_path_count = counts.entity_counts.count(EntityKind::ManeuverPath);
    let maneuver_gate_count = counts.entity_counts.count(EntityKind::ManeuverGate);
    let waiting_zone_count = counts.entity_counts.count(EntityKind::WaitingZone);
    let stop_line_count = counts.entity_counts.count(EntityKind::StopLine);
    if counts.maneuver_path_gate_count != maneuver_gate_count
        || counts.maneuver_path_waiting_zone_count != waiting_zone_count
    {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        });
    }

    let mut pairs = allocate_vec(
        counts.topology_pair_capacity,
        BuildStructure::BuilderScratch,
    )?;
    let lane_table = entity_section.table(3).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::LaneEdge,
    })?;
    for (index, row) in lane_table.rows().enumerate() {
        let predecessor = u32::try_from(index).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::LaneSuccessors,
        })?;
        poll_cancelled(options, predecessor)?;
        let actual = checked_u32(row, 1, BuildStructure::LaneEdge)?;
        if actual != predecessor {
            return Err(BuildError::UnexpectedOrdinal {
                structure: BuildStructure::LaneEdge,
                expected: predecessor,
                actual,
            });
        }
        let successors = checked_ordinal_vector(row, 5, BuildStructure::LaneSuccessors)?;
        let mut previous = None;
        for vector_index in 0..successors.len() {
            poll_cancelled(options, vector_index)?;
            let successor = successors
                .get(vector_index)
                .ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::LaneSuccessors,
                })?;
            if successor >= lane_count {
                return Err(BuildError::ReferenceOutOfBounds {
                    structure: BuildStructure::LaneSuccessors,
                    ordinal: successor,
                    limit: lane_count,
                });
            }
            if let Some(previous) = previous
                && successor <= previous
            {
                return Err(BuildError::NonCanonicalOrder {
                    structure: BuildStructure::LaneSuccessors,
                    previous,
                    actual: successor,
                });
            }
            previous = Some(successor);
            pairs.push(TransitionPair {
                predecessor,
                successor,
            });
        }
    }
    let explicit_pair_count = pairs.len();
    let gate_table = entity_section.table(7).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::ManeuverCandidates,
    })?;
    let mut gate_topology = allocate_vec(maneuver_gate_count, BuildStructure::BuilderScratch)?;
    for (index, row) in gate_table.rows().enumerate() {
        let expected = u32::try_from(index).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverCandidates,
        })?;
        poll_cancelled(options, expected)?;
        let actual = checked_u32(row, 1, BuildStructure::ManeuverCandidates)?;
        if actual != expected {
            return Err(BuildError::UnexpectedOrdinal {
                structure: BuildStructure::ManeuverCandidates,
                expected,
                actual,
            });
        }
        let maneuver_path = checked_u32(row, 3, BuildStructure::ManeuverCandidates)?;
        if maneuver_path >= maneuver_path_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverCandidates,
                ordinal: maneuver_path,
                limit: maneuver_path_count,
            });
        }
        let stop_line = checked_u32(row, 5, BuildStructure::ManeuverCandidates)?;
        if stop_line >= stop_line_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverCandidates,
                ordinal: stop_line,
                limit: stop_line_count,
            });
        }
        gate_topology.push(GateTopology {
            maneuver_path,
            transition_index: checked_u32(row, 4, BuildStructure::ManeuverCandidates)?,
            stop_line,
        });
    }

    let stop_line_table = entity_section.table(9).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::ManeuverCandidates,
    })?;
    let mut stop_line_topology = allocate_vec(stop_line_count, BuildStructure::BuilderScratch)?;
    let stop_line_lane_owner_count = if stop_line_count == 0 { 0 } else { lane_count };
    let mut stop_line_lane_owners =
        allocate_vec(stop_line_lane_owner_count, BuildStructure::BuilderScratch)?;
    stop_line_lane_owners.resize(
        usize::try_from(stop_line_lane_owner_count).expect("u32 lane count fits usize"),
        0_u8,
    );
    let mut stop_line_gate_member_count = 0_u32;
    for (index, row) in stop_line_table.rows().enumerate() {
        let expected = u32::try_from(index).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverCandidates,
        })?;
        poll_cancelled(options, expected)?;
        let actual = checked_u32(row, 1, BuildStructure::ManeuverCandidates)?;
        if actual != expected {
            return Err(BuildError::UnexpectedOrdinal {
                structure: BuildStructure::ManeuverCandidates,
                expected,
                actual,
            });
        }
        let lane_edge = checked_u32(row, 3, BuildStructure::ManeuverCandidates)?;
        if lane_edge >= lane_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverCandidates,
                ordinal: lane_edge,
                limit: lane_count,
            });
        }
        assign_unique_stop_line(&mut stop_line_lane_owners, lane_edge)?;
        let gate_members = checked_ordinal_vector(row, 4, BuildStructure::ManeuverCandidates)?;
        if gate_members.is_empty() {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            });
        }
        let mut previous_gate = None;
        for member_index in 0..gate_members.len() {
            poll_cancelled(options, member_index)?;
            let gate = gate_members
                .get(member_index)
                .ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverCandidates,
                })?;
            validate_strictly_increasing_member(
                previous_gate,
                gate,
                BuildStructure::ManeuverCandidates,
            )?;
            previous_gate = Some(gate);
            let gate_entry =
                validate_stop_line_gate_owner(&gate_topology, gate, expected, maneuver_gate_count)?;
            if gate_entry.transition_index == 0 {
                stop_line_lane_owners
                    [usize::try_from(lane_edge).expect("checked lane ordinal fits usize")] =
                    ENTRY_GATED_STOP_LINE;
            }
            stop_line_gate_member_count = checked_add_count(
                stop_line_gate_member_count,
                1,
                BuildStructure::ManeuverCandidates,
            )?;
        }
        stop_line_topology.push(StopLineTopology { lane_edge });
    }
    if stop_line_gate_member_count != maneuver_gate_count {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverCandidates,
        });
    }
    let waiting_zone_table = entity_section.table(8).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::ManeuverPath,
    })?;
    let mut waiting_zone_topology =
        allocate_vec(waiting_zone_count, BuildStructure::BuilderScratch)?;
    for (index, row) in waiting_zone_table.rows().enumerate() {
        let expected = u32::try_from(index).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverPath,
        })?;
        poll_cancelled(options, expected)?;
        let actual = checked_u32(row, 1, BuildStructure::ManeuverPath)?;
        if actual != expected {
            return Err(BuildError::UnexpectedOrdinal {
                structure: BuildStructure::ManeuverPath,
                expected,
                actual,
            });
        }
        let maneuver_path = checked_u32(row, 3, BuildStructure::ManeuverPath)?;
        if maneuver_path >= maneuver_path_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverPath,
                ordinal: maneuver_path,
                limit: maneuver_path_count,
            });
        }
        let entry_gate = checked_u32(row, 4, BuildStructure::ManeuverPath)?;
        let release_gate = checked_u32(row, 5, BuildStructure::ManeuverPath)?;
        let entry = *gate_topology
            .get(
                usize::try_from(entry_gate).map_err(|_| BuildError::ReferenceOutOfBounds {
                    structure: BuildStructure::ManeuverPath,
                    ordinal: entry_gate,
                    limit: maneuver_gate_count,
                })?,
            )
            .ok_or(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverPath,
                ordinal: entry_gate,
                limit: maneuver_gate_count,
            })?;
        let release = *gate_topology
            .get(
                usize::try_from(release_gate).map_err(|_| BuildError::ReferenceOutOfBounds {
                    structure: BuildStructure::ManeuverPath,
                    ordinal: release_gate,
                    limit: maneuver_gate_count,
                })?,
            )
            .ok_or(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverPath,
                ordinal: release_gate,
                limit: maneuver_gate_count,
            })?;
        if entry.maneuver_path != maneuver_path
            || release.maneuver_path != maneuver_path
            || entry.transition_index >= release.transition_index
        {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            });
        }
        waiting_zone_topology.push(WaitingZoneTopology {
            maneuver_path,
            entry_transition_index: entry.transition_index,
            release_transition_index: release.transition_index,
        });
    }

    let path_table = entity_section.table(6).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::ManeuverPath,
    })?;
    let mut candidates = allocate_vec(
        counts.maneuver_transition_count,
        BuildStructure::BuilderScratch,
    )?;
    let mut maneuver_paths = allocate_vec(maneuver_path_count, BuildStructure::BuilderScratch)?;
    maneuver_paths.resize(
        usize::try_from(maneuver_path_count).expect("u32 maneuver-path count fits usize"),
        ManeuverPathBuildEntry::UNASSIGNED,
    );
    let mut path_waiting_zones = allocate_vec(
        counts.maneuver_path_waiting_zone_count,
        BuildStructure::BuilderScratch,
    )?;
    let movement_count = counts.entity_counts.count(EntityKind::Movement);
    let movement_table = entity_section.table(5).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::ManeuverPath,
    })?;
    for (index, row) in movement_table.rows().enumerate() {
        let movement = u32::try_from(index).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverPath,
        })?;
        poll_cancelled(options, movement)?;
        let actual = checked_u32(row, 1, BuildStructure::ManeuverPath)?;
        if actual != movement {
            return Err(BuildError::UnexpectedOrdinal {
                structure: BuildStructure::ManeuverPath,
                expected: movement,
                actual,
            });
        }
        let members = checked_ordinal_vector(row, 6, BuildStructure::ManeuverPath)?;
        let mut previous_path = None;
        for member_index in 0..members.len() {
            poll_cancelled(options, member_index)?;
            let path = members
                .get(member_index)
                .ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverPath,
                })?;
            validate_strictly_increasing_member(previous_path, path, BuildStructure::ManeuverPath)?;
            previous_path = Some(path);
            assign_maneuver_path_owner(&mut maneuver_paths, path, movement)?;
        }
    }
    for (index, row) in path_table.rows().enumerate() {
        let path = u32::try_from(index).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverPath,
        })?;
        poll_cancelled(options, path)?;
        let actual = checked_u32(row, 1, BuildStructure::ManeuverPath)?;
        if actual != path {
            return Err(BuildError::UnexpectedOrdinal {
                structure: BuildStructure::ManeuverPath,
                expected: path,
                actual,
            });
        }
        let movement = checked_u32(row, 3, BuildStructure::ManeuverPath)?;
        if movement >= movement_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverPath,
                ordinal: movement,
                limit: movement_count,
            });
        }
        let path_entry = maneuver_paths
            .get_mut(usize::try_from(path).expect("u32 maneuver-path ordinal fits usize"))
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })?;
        validate_maneuver_path_owner(*path_entry, movement)?;

        let edges = checked_ordinal_vector(row, 4, BuildStructure::ManeuverPath)?;
        let transition_count = edges
            .len()
            .checked_sub(1)
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })?;
        for edge_index in 0..edges.len() {
            poll_cancelled(options, edge_index)?;
            let edge = edges.get(edge_index).ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })?;
            if edge >= lane_count {
                return Err(BuildError::ReferenceOutOfBounds {
                    structure: BuildStructure::ManeuverPath,
                    ordinal: edge,
                    limit: lane_count,
                });
            }
        }

        let gates = checked_ordinal_vector(row, 5, BuildStructure::ManeuverPath)?;
        let mut previous_gate_transition = None;
        for gate_index in 0..gates.len() {
            poll_cancelled(options, gate_index)?;
            let gate = gates.get(gate_index).ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })?;
            let topology = *gate_topology
                .get(
                    usize::try_from(gate).map_err(|_| BuildError::ReferenceOutOfBounds {
                        structure: BuildStructure::ManeuverCandidates,
                        ordinal: gate,
                        limit: maneuver_gate_count,
                    })?,
                )
                .ok_or(BuildError::ReferenceOutOfBounds {
                    structure: BuildStructure::ManeuverCandidates,
                    ordinal: gate,
                    limit: maneuver_gate_count,
                })?;
            if topology.maneuver_path != path || topology.transition_index >= transition_count {
                return Err(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverCandidates,
                });
            }
            let expected_lane_edge =
                edges
                    .get(topology.transition_index)
                    .ok_or(BuildError::InputInvariant {
                        structure: BuildStructure::ManeuverCandidates,
                    })?;
            validate_gate_stop_line_edge(
                topology,
                &stop_line_topology,
                expected_lane_edge,
                stop_line_count,
            )?;
            if let Some(previous) = previous_gate_transition
                && topology.transition_index <= previous
            {
                return Err(BuildError::NonCanonicalOrder {
                    structure: BuildStructure::ManeuverCandidates,
                    previous,
                    actual: topology.transition_index,
                });
            }
            previous_gate_transition = Some(topology.transition_index);
        }

        let waiting_zones = checked_ordinal_vector(row, 6, BuildStructure::ManeuverPath)?;
        let waiting_zone_start = u32::try_from(path_waiting_zones.len()).map_err(|_| {
            BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverPath,
            }
        })?;
        let mut previous_waiting_release = None;
        for waiting_index in 0..waiting_zones.len() {
            poll_cancelled(options, waiting_index)?;
            let waiting_zone =
                waiting_zones
                    .get(waiting_index)
                    .ok_or(BuildError::InputInvariant {
                        structure: BuildStructure::ManeuverPath,
                    })?;
            if waiting_zone >= waiting_zone_count {
                return Err(BuildError::ReferenceOutOfBounds {
                    structure: BuildStructure::ManeuverPath,
                    ordinal: waiting_zone,
                    limit: waiting_zone_count,
                });
            }
            let topology = waiting_zone_topology[usize::try_from(waiting_zone)
                .expect("format-bounded waiting-zone ordinal fits usize")];
            if topology.maneuver_path != path {
                return Err(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverPath,
                });
            }
            validate_waiting_zone_interval(
                previous_waiting_release,
                topology.entry_transition_index,
                topology.release_transition_index,
            )?;
            previous_waiting_release = Some(topology.release_transition_index);
            path_waiting_zones.push(WaitingZoneOrdinal::from_raw(waiting_zone));
        }

        let transition_start =
            u32::try_from(candidates.len()).map_err(|_| BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverCandidates,
            })?;
        let mut gate_index = 0_u32;
        for transition_index in 0..transition_count {
            poll_cancelled(options, transition_index)?;
            let predecessor = edges
                .get(transition_index)
                .ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverPath,
                })?;
            let successor = edges
                .get(transition_index + 1)
                .ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverPath,
                })?;
            let maneuver_gate = if gate_index < gates.len() {
                let gate = gates.get(gate_index).ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverCandidates,
                })?;
                let topology = gate_topology
                    [usize::try_from(gate).expect("format-bounded gate ordinal fits usize")];
                if topology.transition_index == transition_index {
                    gate_index += 1;
                    Some(ManeuverGateOrdinal::from_raw(gate))
                } else {
                    None
                }
            } else {
                None
            };
            pairs.push(TransitionPair {
                predecessor,
                successor,
            });
            candidates.push(CandidateBuildEntry {
                predecessor,
                candidate: ManeuverTransitionCandidate::new(
                    LaneEdgeOrdinal::from_raw(successor),
                    ManeuverPathOrdinal::from_raw(path),
                    transition_index,
                    maneuver_gate,
                ),
            });
        }
        if gate_index != gates.len() {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            });
        }
        path_entry.transition_range = RangeU32::new(transition_start, transition_count);
        path_entry.waiting_zone_range = RangeU32::new(waiting_zone_start, waiting_zones.len());
    }

    drop(gate_topology);
    drop(waiting_zone_topology);
    drop(stop_line_topology);
    validate_unique_maneuver_path_edge_sequences(&maneuver_paths, &candidates, options)?;
    let pairs = close_executable_transition_pairs(
        pairs,
        explicit_pair_count,
        &stop_line_lane_owners,
        &maneuver_paths,
        &candidates,
        lane_count,
        options,
    )?;
    drop(stop_line_lane_owners);
    Ok(TopologyPlan {
        pairs,
        candidates,
        maneuver_paths,
        waiting_zones: path_waiting_zones,
    })
}

fn validate_gate_stop_line_edge(
    gate: GateTopology,
    stop_lines: &[StopLineTopology],
    expected_lane_edge: u32,
    stop_line_count: u32,
) -> Result<(), BuildError> {
    let stop_line = stop_lines
        .get(
            usize::try_from(gate.stop_line).map_err(|_| BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverCandidates,
                ordinal: gate.stop_line,
                limit: stop_line_count,
            })?,
        )
        .ok_or(BuildError::ReferenceOutOfBounds {
            structure: BuildStructure::ManeuverCandidates,
            ordinal: gate.stop_line,
            limit: stop_line_count,
        })?;
    if stop_line.lane_edge != expected_lane_edge {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverCandidates,
        });
    }
    Ok(())
}

fn validate_stop_line_gate_owner(
    gate_topology: &[GateTopology],
    gate: u32,
    stop_line: u32,
    gate_count: u32,
) -> Result<GateTopology, BuildError> {
    let topology = *gate_topology
        .get(
            usize::try_from(gate).map_err(|_| BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverCandidates,
                ordinal: gate,
                limit: gate_count,
            })?,
        )
        .ok_or(BuildError::ReferenceOutOfBounds {
            structure: BuildStructure::ManeuverCandidates,
            ordinal: gate,
            limit: gate_count,
        })?;
    if topology.stop_line != stop_line {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverCandidates,
        });
    }
    Ok(topology)
}

fn validate_strictly_increasing_member(
    previous: Option<u32>,
    actual: u32,
    structure: BuildStructure,
) -> Result<(), BuildError> {
    if let Some(previous) = previous
        && actual <= previous
    {
        return Err(BuildError::NonCanonicalOrder {
            structure,
            previous,
            actual,
        });
    }
    Ok(())
}

fn assign_unique_stop_line(lane_owners: &mut [u8], lane_edge: u32) -> Result<(), BuildError> {
    let lane_count =
        u32::try_from(lane_owners.len()).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverCandidates,
        })?;
    let owner = lane_owners
        .get_mut(
            usize::try_from(lane_edge).map_err(|_| BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverCandidates,
                ordinal: lane_edge,
                limit: lane_count,
            })?,
        )
        .ok_or(BuildError::ReferenceOutOfBounds {
            structure: BuildStructure::ManeuverCandidates,
            ordinal: lane_edge,
            limit: lane_count,
        })?;
    if *owner != 0 {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverCandidates,
        });
    }
    *owner = STOP_LINE_PRESENT;
    Ok(())
}

fn validate_unique_maneuver_path_edge_sequences(
    paths: &[ManeuverPathBuildEntry],
    candidates: &[CandidateBuildEntry],
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    if paths.len() < 2 {
        return Ok(());
    }

    let path_count = u32::try_from(paths.len()).map_err(|_| BuildError::ArithmeticOverflow {
        structure: BuildStructure::ManeuverPath,
    })?;
    let mut entries = allocate_vec(path_count, BuildStructure::BuilderScratch)?;
    for path_index in 0..paths.len() {
        let path = u32::try_from(path_index).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverPath,
        })?;
        poll_cancelled(options, path)?;
        entries.push(SequenceRankEntry {
            edge: maneuver_path_edge_from_end(path, paths, candidates, 0)?,
            suffix_rank: 0,
            path,
        });
    }
    let mut scratch = if path_count > 256 {
        let mut scratch = allocate_vec(path_count, BuildStructure::BuilderScratch)?;
        scratch.resize(
            entries.len(),
            SequenceRankEntry {
                edge: 0,
                suffix_rank: 0,
                path: 0,
            },
        );
        scratch
    } else {
        Vec::new()
    };

    // 每轮给等长 suffix 分配无碰撞 rank；完整序列只会在自己的长度轮次完成。
    // 小集合的排序规模固定有界，大集合使用无分配 radix pass，因此总工作量线性于 edge occurrence。
    let mut depth_from_end = 0_u32;
    while entries.len() > 1 {
        let completed_depth =
            depth_from_end
                .checked_add(1)
                .ok_or(BuildError::ArithmeticOverflow {
                    structure: BuildStructure::ManeuverPath,
                })?;
        radix_sort_sequence_rank_entries(&mut entries, &mut scratch, options)?;

        let mut previous_key = None;
        let mut suffix_rank = 0_u32;
        let mut completed_in_group = 0_u32;
        for (index, entry) in entries.iter_mut().enumerate() {
            poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
            let key = sequence_rank_key(*entry);
            if previous_key != Some(key) {
                suffix_rank = suffix_rank
                    .checked_add(1)
                    .ok_or(BuildError::ArithmeticOverflow {
                        structure: BuildStructure::ManeuverPath,
                    })?;
                completed_in_group = 0;
                previous_key = Some(key);
            }
            entry.suffix_rank = suffix_rank;
            if maneuver_path_edge_count(paths, entry.path)? == completed_depth {
                completed_in_group =
                    completed_in_group
                        .checked_add(1)
                        .ok_or(BuildError::ArithmeticOverflow {
                            structure: BuildStructure::ManeuverPath,
                        })?;
                if completed_in_group > 1 {
                    return Err(BuildError::InputInvariant {
                        structure: BuildStructure::ManeuverPath,
                    });
                }
            }
        }

        let mut retained = 0_usize;
        for index in 0..entries.len() {
            poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
            let entry = entries[index];
            if maneuver_path_edge_count(paths, entry.path)? > completed_depth {
                entries[retained] = entry;
                retained += 1;
            }
        }
        entries.truncate(retained);
        check_cancelled(options)?;
        if entries.len() < 2 {
            return Ok(());
        }
        depth_from_end = completed_depth;
        for (index, entry) in entries.iter_mut().enumerate() {
            poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
            entry.edge =
                maneuver_path_edge_from_end(entry.path, paths, candidates, depth_from_end)?;
        }
    }
    Ok(())
}

fn maneuver_path_edge_count(
    paths: &[ManeuverPathBuildEntry],
    path: u32,
) -> Result<u32, BuildError> {
    paths
        .get(
            usize::try_from(path).map_err(|_| BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverPath,
                ordinal: path,
                limit: u32::try_from(paths.len()).unwrap_or(u32::MAX),
            })?,
        )
        .ok_or(BuildError::ReferenceOutOfBounds {
            structure: BuildStructure::ManeuverPath,
            ordinal: path,
            limit: u32::try_from(paths.len()).unwrap_or(u32::MAX),
        })?
        .transition_range
        .len()
        .checked_add(1)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverPath,
        })
}

fn maneuver_path_edge_from_end(
    path: u32,
    paths: &[ManeuverPathBuildEntry],
    candidates: &[CandidateBuildEntry],
    depth_from_end: u32,
) -> Result<u32, BuildError> {
    let path_entry = paths
        .get(
            usize::try_from(path).map_err(|_| BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverPath,
                ordinal: path,
                limit: u32::try_from(paths.len()).unwrap_or(u32::MAX),
            })?,
        )
        .ok_or(BuildError::ReferenceOutOfBounds {
            structure: BuildStructure::ManeuverPath,
            ordinal: path,
            limit: u32::try_from(paths.len()).unwrap_or(u32::MAX),
        })?;
    let edge_count =
        path_entry
            .transition_range
            .len()
            .checked_add(1)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverPath,
            })?;
    let position = edge_count
        .checked_sub(
            depth_from_end
                .checked_add(1)
                .ok_or(BuildError::ArithmeticOverflow {
                    structure: BuildStructure::ManeuverPath,
                })?,
        )
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        })?;
    let transitions = path_entry.transition_range.slice(candidates);
    if position == 0 {
        transitions
            .first()
            .map(|entry| entry.predecessor)
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })
    } else {
        transitions
            .get(usize::try_from(position - 1).expect("u32 edge position fits usize"))
            .map(|entry| entry.candidate.successor().raw())
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })
    }
}

fn sequence_rank_key(entry: SequenceRankEntry) -> u64 {
    (u64::from(entry.edge) << 32) | u64::from(entry.suffix_rank)
}

fn radix_sort_sequence_rank_entries(
    entries: &mut [SequenceRankEntry],
    scratch: &mut [SequenceRankEntry],
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    if entries.len() <= 256 {
        check_cancelled(options)?;
        entries.sort_unstable_by_key(|entry| sequence_rank_key(*entry));
        return check_cancelled(options);
    }
    let scratch = scratch
        .get_mut(..entries.len())
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        })?;
    for byte_index in 0..8_u32 {
        let shift = byte_index * 8;
        if byte_index & 1 == 0 {
            stable_count_sequence_rank_entries(entries, scratch, shift, options)?;
        } else {
            stable_count_sequence_rank_entries(scratch, entries, shift, options)?;
        }
    }
    Ok(())
}

fn stable_count_sequence_rank_entries(
    input: &[SequenceRankEntry],
    output: &mut [SequenceRankEntry],
    shift: u32,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    if input.len() != output.len() {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        });
    }
    let mut cursors = [0_u32; 256];
    for (index, entry) in input.iter().copied().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let bucket = usize::from(((sequence_rank_key(entry) >> shift) & 0xff) as u8);
        cursors[bucket] = cursors[bucket]
            .checked_add(1)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverPath,
            })?;
    }
    let mut start = 0_u32;
    for cursor in &mut cursors {
        let len = *cursor;
        *cursor = start;
        start = start
            .checked_add(len)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverPath,
            })?;
    }
    if usize::try_from(start).ok() != Some(input.len()) {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        });
    }
    for (index, entry) in input.iter().copied().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let bucket = usize::from(((sequence_rank_key(entry) >> shift) & 0xff) as u8);
        let cursor = cursors
            .get_mut(bucket)
            .expect("u8 radix bucket is always in range");
        let slot = output
            .get_mut(usize::try_from(*cursor).expect("u32 sequence cursor fits usize"))
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })?;
        *slot = entry;
        *cursor = cursor
            .checked_add(1)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverPath,
            })?;
    }
    Ok(())
}

fn close_executable_transition_pairs(
    pairs: Vec<TransitionPair>,
    explicit_pair_count: usize,
    stop_line_lane_owners: &[u8],
    paths: &[ManeuverPathBuildEntry],
    candidates: &[CandidateBuildEntry],
    lane_count: u32,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<Vec<TransitionPair>, BuildError> {
    validate_entry_gate_coverage(
        pairs
            .get(..explicit_pair_count)
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })?,
        stop_line_lane_owners,
        paths,
        candidates,
        lane_count,
        options,
    )?;
    radix_sort_transition_pairs(pairs, lane_count, options)
}

fn validate_entry_gate_coverage(
    explicit_pairs: &[TransitionPair],
    stop_line_lane_owners: &[u8],
    paths: &[ManeuverPathBuildEntry],
    candidates: &[CandidateBuildEntry],
    lane_count: u32,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    if stop_line_lane_owners.is_empty() {
        return Ok(());
    }
    if stop_line_lane_owners.len()
        != usize::try_from(lane_count).expect("u32 lane count fits usize")
    {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverCandidates,
        });
    }
    if !stop_line_lane_owners.contains(&ENTRY_GATED_STOP_LINE) {
        return Ok(());
    }

    let path_count = u32::try_from(paths.len()).map_err(|_| BuildError::ArithmeticOverflow {
        structure: BuildStructure::ManeuverPath,
    })?;
    let mut entry_pairs = allocate_vec(path_count, BuildStructure::BuilderScratch)?;
    for (path_index, path) in paths.iter().copied().enumerate() {
        let path_ordinal =
            u32::try_from(path_index).map_err(|_| BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverPath,
            })?;
        poll_cancelled(options, path_ordinal)?;
        let first =
            path.transition_range
                .slice(candidates)
                .first()
                .ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverPath,
                })?;
        if first.candidate.maneuver_path().raw() != path_ordinal
            || first.candidate.transition_index() != 0
        {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            });
        }
        let pair = TransitionPair {
            predecessor: first.predecessor,
            successor: first.candidate.successor().raw(),
        };
        entry_pairs.push(pair);
    }

    // 官方 compiler 会拒绝同一 edge 同时充当 path boundary 与 internal edge；builder 在
    // #440 完整消费该关系前，仍需直接保证入口门控 edge 的每个可执行候选都不能绕过 Gate。
    for (index, entry) in candidates.iter().copied().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let entry_gated = stop_line_lane_owners
            .get(usize::try_from(entry.predecessor).expect("checked lane ordinal fits usize"))
            .is_some_and(|owner| *owner == ENTRY_GATED_STOP_LINE);
        if entry_gated && entry.candidate.maneuver_gate().is_none() {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            });
        }
    }

    // 显式 successors 已排序；path entry pairs 保留重复后排序。每个入口门控显式
    // successor 必须由恰好一条完整 path 覆盖。多条 path 仍可合法共享 path-only
    // entry pair，但该 pair 不能同时形成第二份显式 successor 正本。
    let entry_pairs =
        radix_sort_transition_pairs_preserving_duplicates(entry_pairs, lane_count, options)?;
    let mut entry_cursor = 0_usize;
    for (index, pair) in explicit_pairs.iter().copied().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let entry_gated = stop_line_lane_owners
            .get(usize::try_from(pair.predecessor).expect("checked lane ordinal fits usize"))
            .is_some_and(|owner| *owner == ENTRY_GATED_STOP_LINE);
        if !entry_gated {
            continue;
        }
        if count_sorted_pair(&entry_pairs, &mut entry_cursor, pair, options)? != 1 {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            });
        }
    }
    Ok(())
}

fn count_sorted_pair(
    entries: &[TransitionPair],
    cursor: &mut usize,
    target: TransitionPair,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<u32, BuildError> {
    while entries.get(*cursor).is_some_and(|entry| *entry < target) {
        poll_cancelled(options, u32::try_from(*cursor).unwrap_or(u32::MAX))?;
        *cursor += 1;
    }
    let start = *cursor;
    while entries.get(*cursor) == Some(&target) {
        poll_cancelled(options, u32::try_from(*cursor).unwrap_or(u32::MAX))?;
        *cursor += 1;
    }
    u32::try_from(*cursor - start).map_err(|_| BuildError::ArithmeticOverflow {
        structure: BuildStructure::ManeuverCandidates,
    })
}

fn assign_maneuver_path_owner(
    maneuver_paths: &mut [ManeuverPathBuildEntry],
    path: u32,
    movement: u32,
) -> Result<(), BuildError> {
    let path_count =
        u32::try_from(maneuver_paths.len()).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverPath,
        })?;
    let entry = maneuver_paths
        .get_mut(
            usize::try_from(path).map_err(|_| BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverPath,
                ordinal: path,
                limit: path_count,
            })?,
        )
        .ok_or(BuildError::ReferenceOutOfBounds {
            structure: BuildStructure::ManeuverPath,
            ordinal: path,
            limit: path_count,
        })?;
    if entry.movement.raw() != UNASSIGNED_MOVEMENT {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        });
    }
    entry.movement = MovementOrdinal::from_raw(movement);
    Ok(())
}

fn validate_maneuver_path_owner(
    entry: ManeuverPathBuildEntry,
    movement: u32,
) -> Result<(), BuildError> {
    if entry.movement.raw() != movement {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        });
    }
    Ok(())
}

fn radix_sort_transition_pairs(
    pairs: Vec<TransitionPair>,
    lane_count: u32,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<Vec<TransitionPair>, BuildError> {
    let pairs = radix_sort_transition_pairs_preserving_duplicates(pairs, lane_count, options)?;
    deduplicate_sorted_transition_pairs(pairs, options)
}

fn deduplicate_sorted_transition_pairs(
    pairs: Vec<TransitionPair>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<Vec<TransitionPair>, BuildError> {
    check_cancelled(options)?;
    deduplicate_sorted_transition_pairs_with_poll(pairs, |index| poll_cancelled(options, index))
}

fn deduplicate_sorted_transition_pairs_with_poll(
    mut pairs: Vec<TransitionPair>,
    mut poll: impl FnMut(u32) -> Result<(), BuildError>,
) -> Result<Vec<TransitionPair>, BuildError> {
    if pairs.len() < 2 {
        return Ok(pairs);
    }

    let mut write_index = 1_usize;
    for read_index in 1..pairs.len() {
        poll(u32::try_from(read_index).unwrap_or(u32::MAX))?;
        let pair = pairs[read_index];
        if pair != pairs[write_index - 1] {
            pairs[write_index] = pair;
            write_index += 1;
        }
    }
    pairs.truncate(write_index);
    Ok(pairs)
}

fn radix_sort_transition_pairs_preserving_duplicates(
    mut pairs: Vec<TransitionPair>,
    lane_count: u32,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<Vec<TransitionPair>, BuildError> {
    if pairs.len() < 2 {
        return Ok(pairs);
    }
    let pair_count = u32::try_from(pairs.len()).map_err(|_| BuildError::ArithmeticOverflow {
        structure: BuildStructure::LaneSuccessors,
    })?;
    let mut scratch = allocate_vec(pair_count, BuildStructure::BuilderScratch)?;
    scratch.resize(
        pairs.len(),
        TransitionPair {
            predecessor: 0,
            successor: 0,
        },
    );
    let mut cursors = allocate_vec(lane_count, BuildStructure::BuilderScratch)?;
    cursors.resize(
        usize::try_from(lane_count).expect("u32 lane count fits usize"),
        0_u32,
    );

    stable_count_transition_pairs(
        &pairs,
        &mut scratch,
        &mut cursors,
        |pair| pair.successor,
        options,
    )?;
    cursors.fill(0);
    stable_count_transition_pairs(
        &scratch,
        &mut pairs,
        &mut cursors,
        |pair| pair.predecessor,
        options,
    )?;
    check_cancelled(options)?;
    Ok(pairs)
}

fn stable_count_transition_pairs(
    input: &[TransitionPair],
    output: &mut [TransitionPair],
    cursors: &mut [u32],
    key: impl Fn(TransitionPair) -> u32,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    if input.len() != output.len() {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::LaneSuccessors,
        });
    }
    for (index, pair) in input.iter().copied().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let raw = key(pair);
        let count = cursors
            .get_mut(usize::try_from(raw).expect("checked lane ordinal fits usize"))
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::LaneSuccessors,
            })?;
        *count = count.checked_add(1).ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::LaneSuccessors,
        })?;
    }

    let mut start = 0_u32;
    for (index, count) in cursors.iter_mut().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let len = *count;
        *count = start;
        start = start
            .checked_add(len)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::LaneSuccessors,
            })?;
    }
    if usize::try_from(start).ok() != Some(input.len()) {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::LaneSuccessors,
        });
    }

    for (index, pair) in input.iter().copied().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let raw = key(pair);
        let cursor = cursors
            .get_mut(usize::try_from(raw).expect("checked lane ordinal fits usize"))
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::LaneSuccessors,
            })?;
        let slot = output
            .get_mut(usize::try_from(*cursor).expect("u32 cursor fits usize"))
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::LaneSuccessors,
            })?;
        *slot = pair;
        *cursor = cursor
            .checked_add(1)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::LaneSuccessors,
            })?;
    }
    Ok(())
}

fn fill_identity(
    view: ValueCheckedObjectView<'_>,
    counts: &BuildCounts,
    forward: &mut [Vec<StableId128>; ENTITY_KIND_COUNT],
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    let table = view
        .registry_view()
        .section(1)
        .and_then(|section| section.table(0))
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::CanonicalIdentity,
        })?;
    let mut previous_kind = None;
    for (index, row) in table.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let entity_kind =
            EntityKind::from_code(checked_u16(row, 1, BuildStructure::CanonicalIdentity)?).ok_or(
                BuildError::InputInvariant {
                    structure: BuildStructure::CanonicalIdentity,
                },
            )?;
        if let Some(previous) = previous_kind
            && entity_kind < previous
        {
            return Err(BuildError::EntityKindOrder {
                previous,
                actual: entity_kind,
            });
        }
        previous_kind = Some(entity_kind);

        let kind_index = kind_index(entity_kind);
        let expected = u32::try_from(forward[kind_index].len()).map_err(|_| {
            BuildError::ArithmeticOverflow {
                structure: BuildStructure::CanonicalIdentity,
            }
        })?;
        let actual = checked_u32(row, 2, BuildStructure::CanonicalIdentity)?;
        if actual != expected {
            return Err(BuildError::UnexpectedOrdinal {
                structure: BuildStructure::CanonicalIdentity,
                expected,
                actual,
            });
        }
        if actual >= counts.entity_counts.count(entity_kind) {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::CanonicalIdentity,
                ordinal: actual,
                limit: counts.entity_counts.count(entity_kind),
            });
        }
        // StableId 的原像派生由 compiler 拥有；这里闭合声明 ID 与 typed ordinal 的双射。
        let stable_id = checked_stable_id(row, 3, BuildStructure::CanonicalIdentity)?;
        forward[kind_index].push(stable_id);
    }

    for entity_kind in EntityKind::ALL {
        let identity_count =
            u32::try_from(forward[kind_index(entity_kind)].len()).map_err(|_| {
                BuildError::ArithmeticOverflow {
                    structure: BuildStructure::CanonicalIdentity,
                }
            })?;
        let entity_count = counts.entity_counts.count(entity_kind);
        if identity_count != entity_count {
            return Err(BuildError::EntityCountMismatch {
                entity_kind,
                identity_count,
                entity_count,
            });
        }
    }
    Ok(())
}

fn read_declaration(
    row: RegistryCheckedRowView<'_>,
    declarations: &mut Declarations,
) -> Result<(), BuildError> {
    let structure = BuildStructure::ManeuverCandidates;
    let invalid = || BuildError::InputInvariant { structure };
    let number = |tag| match row.field_by_tag(tag) {
        None => Ok(None),
        Some(field) => match field.value().map_err(|_| invalid())? {
            RegistryCheckedFieldValue::F64(value) => Ok(Some(value)),
            _ => Err(invalid()),
        },
    };
    let steering = laneflow_static_contract::BorrowedSteering::decode(
        checked_u8(row, 11, structure)?,
        number(12)?,
        number(13)?,
        row.field_by_tag(14)
            .map(|_| checked_u32(row, 14, structure))
            .transpose()?,
        row.field_by_tag(15)
            .map(|_| checked_u8(row, 15, structure))
            .transpose()?,
    );
    // 不因上游已完成格式检查而默认拥有编制依据。
    match (steering, declarations) {
        (Ok(None), _) => Ok(()),
        (Ok(Some(turn)), Declarations::Read(turns)) => {
            turns
                .try_reserve(1)
                .map_err(|_| BuildError::AllocationFailure { structure })?;
            turns.push((
                ManeuverPathOrdinal::from_raw(checked_u32(row, 1, structure)?),
                turn,
            ));
            Ok(())
        }
        _ => Err(invalid()),
    }
}

fn read_design(
    row: RegistryCheckedRowView<'_>,
    tag: u16,
    min: laneflow_static_contract::VehicleMinimums,
    structure: BuildStructure,
) -> Result<laneflow_static_contract::DesignVehicle, BuildError> {
    let design = laneflow_static_contract::DesignVehicle {
        width_mm: checked_u32(row, tag, structure)?,
        front_mm: checked_u32(row, tag + 1, structure)?,
        rear_mm: checked_u32(row, tag + 2, structure)?,
        length_mm: checked_u32(row, tag + 3, structure)?,
    };
    design
        .validate(min)
        .map_err(|_| BuildError::InputInvariant { structure })?;
    Ok(design)
}

/// 区段的非内部边继承同一上限。合成来源在区段内推导出的内部边由使用路径决定，
/// 其角色已经由关系闭包逐条对照路径验证。
fn validate_section_designs(
    lanes: &[laneflow_static_contract::DesignVehicle],
    relations: &crate::SharedRelationClosure,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    for range in &relations.section_lane_ranges {
        let chains = range
            .slice(&relations.section_lanes)
            .iter()
            .map(|&lane| relations.authoring_edge_chain(lane));
        validate_section_design(
            lanes,
            chains,
            |edge| relations.lane_edge_junction(edge).is_some(),
            options,
        )?;
    }
    Ok(())
}

fn validate_section_design<'a>(
    lanes: &[laneflow_static_contract::DesignVehicle],
    chains: impl Iterator<Item = Option<&'a [LaneEdgeOrdinal]>>,
    internal: impl Fn(LaneEdgeOrdinal) -> bool,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    let invalid = BuildError::InputInvariant {
        structure: BuildStructure::RelationClosure,
    };
    let mut section = None;
    for chain in chains {
        for edge in chain.ok_or(invalid)? {
            poll_cancelled(options, edge.raw())?;
            let actual = lanes.get(edge.index()).ok_or(invalid)?;
            if internal(*edge) {
                continue;
            }
            if section.is_some_and(|expected| expected != actual) {
                return Err(invalid);
            }
            section = Some(actual);
        }
    }
    Ok(())
}

/// 路径逐项受两端和每条内部边约束。若每一项均被至少一条使用路径取到，
/// 则内部边恰为逐项最大值。四个位分别记录见证，另一个位区分无人使用的边。
fn validate_designs(
    min: laneflow_static_contract::VehicleMinimums,
    lanes: &[laneflow_static_contract::DesignVehicle],
    paths: &[laneflow_static_contract::DesignVehicle],
    maneuvers: &SharedManeuverNetwork,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    let structure = BuildStructure::ManeuverCandidates;
    if paths.len() != maneuvers.maneuver_path_count() as usize {
        return Err(BuildError::InputInvariant { structure });
    }
    if paths.is_empty() {
        return Ok(());
    }
    let mut seen = allocate_vec(
        u32::try_from(lanes.len()).map_err(|_| BuildError::ArithmeticOverflow { structure })?,
        BuildStructure::BuilderScratch,
    )?;
    seen.resize(lanes.len(), 0u8);
    for (index, &upper) in paths.iter().enumerate() {
        let index =
            u32::try_from(index).map_err(|_| BuildError::ArithmeticOverflow { structure })?;
        poll_cancelled(options, index)?;
        let view = maneuvers
            .maneuver_path(ManeuverPathOrdinal::from_raw(index))
            .ok_or(BuildError::InputInvariant { structure })?;
        let [entry, inner @ .., exit] = view.edges() else {
            return Err(BuildError::InputInvariant { structure });
        };
        let endpoint = |e: &LaneEdgeOrdinal| {
            lanes
                .get(e.index())
                .copied()
                .ok_or(BuildError::InputInvariant { structure })
        };
        endpoint(entry)?
            .intersection(endpoint(exit)?)
            .check_tightening(min, upper)
            .map_err(|_| BuildError::InputInvariant { structure })?;
        for edge in inner {
            let actual = endpoint(edge)?;
            actual
                .check_tightening(min, upper)
                .map_err(|_| BuildError::InputInvariant { structure })?;
            seen[edge.index()] |= 16
                | u8::from(actual.width_mm == upper.width_mm)
                | (u8::from(actual.front_mm == upper.front_mm) << 1)
                | (u8::from(actual.rear_mm == upper.rear_mm) << 2)
                | (u8::from(actual.length_mm == upper.length_mm) << 3);
        }
    }
    if seen.iter().any(|&mask| mask != 0 && mask != 31) {
        return Err(BuildError::InputInvariant { structure });
    }
    Ok(())
}

fn build_traffic(
    view: ValueCheckedObjectView<'_>,
    counts: &BuildCounts,
    forward_identity: &[Vec<StableId128>; ENTITY_KIND_COUNT],
    topology: TopologyPlan,
    options: SharedNetworkBuildOptions<'_>,
    declarations: &mut Declarations,
) -> Result<SharedTrafficNetwork, BuildError> {
    let lane_count = counts.entity_counts.count(EntityKind::LaneEdge);
    let mut lane_lengths = allocate_vec(lane_count, BuildStructure::LaneEdge)?;
    let mut lane_speed_limits = allocate_vec(lane_count, BuildStructure::LaneEdge)?;
    let row = singleton_row(view, 0, BuildStructure::ContractVersions)?;
    let minimums = laneflow_static_contract::VehicleMinimums {
        front_mm: checked_u32(row, 7, BuildStructure::ContractVersions)?,
        rear_mm: checked_u32(row, 8, BuildStructure::ContractVersions)?,
    };
    let mut lane_designs = allocate_vec(lane_count, BuildStructure::LaneEdge)?;
    let mut path_designs = allocate_vec(
        counts.entity_counts.count(EntityKind::ManeuverPath),
        BuildStructure::ManeuverCandidates,
    )?;

    let entity_section = view
        .registry_view()
        .section(2)
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::CanonicalEntityTable,
        })?;
    for table in entity_section.tables() {
        let entity_kind =
            EntityKind::from_code(table.kind()).ok_or(BuildError::InputInvariant {
                structure: BuildStructure::CanonicalEntityTable,
            })?;
        if entity_kind.network_table_index().is_none() {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::CanonicalEntityTable,
            });
        }
        for (row_index, row) in table.rows().enumerate() {
            let expected =
                u32::try_from(row_index).map_err(|_| BuildError::ArithmeticOverflow {
                    structure: BuildStructure::CanonicalEntityTable,
                })?;
            poll_cancelled(options, expected)?;
            let actual = checked_u32(row, 1, BuildStructure::CanonicalEntityTable)?;
            if actual != expected {
                return Err(BuildError::UnexpectedOrdinal {
                    structure: BuildStructure::CanonicalEntityTable,
                    expected,
                    actual,
                });
            }
            let stable_id = checked_stable_id(row, 2, BuildStructure::CanonicalEntityTable)?;
            if forward_identity[kind_index(entity_kind)]
                .get(row_index)
                .copied()
                != Some(stable_id)
            {
                return Err(BuildError::StableIdMismatch {
                    entity_kind,
                    ordinal: actual,
                });
            }

            if entity_kind == EntityKind::LaneEdge {
                lane_designs.push(read_design(row, 6, minimums, BuildStructure::LaneEdge)?);
                lane_lengths.push(u32_in_closed_range(
                    checked_u32(row, 3, BuildStructure::LaneEdge)?,
                    laneflow_static_contract::MIN_LANE_EDGE_LENGTH_MM,
                    laneflow_static_contract::MAX_LANE_EDGE_LENGTH_MM,
                    BuildStructure::LaneEdge,
                )?);
                lane_speed_limits.push(u32_in_closed_range(
                    checked_u32(row, 4, BuildStructure::LaneEdge)?,
                    laneflow_static_contract::MIN_SPEED_MM_S,
                    laneflow_static_contract::MAX_SPEED_MM_S,
                    BuildStructure::LaneEdge,
                )?);
            } else if entity_kind == EntityKind::ManeuverPath {
                let structure = BuildStructure::ManeuverCandidates;
                read_declaration(row, declarations)?;
                path_designs.push(read_design(row, 7, minimums, structure)?);
            }
        }
    }

    let TopologyPlan {
        pairs,
        candidates,
        maneuver_paths,
        waiting_zones,
    } = topology;
    let (successor_ranges, successors) = build_successors(lane_count, pairs, options)?;
    let (predecessor_ranges, predecessors) =
        build_predecessors(lane_count, &successor_ranges, &successors, options)?;
    let maneuvers =
        build_maneuver_network(counts, maneuver_paths, waiting_zones, candidates, options)?;
    validate_designs(minimums, &lane_designs, &path_designs, &maneuvers, options)?;
    let relations = crate::relations_build::build_relations(
        view,
        &counts.entity_counts,
        &lane_lengths,
        &successor_ranges,
        &successors,
        &maneuvers,
        options,
    )?;
    validate_section_designs(&lane_designs, &relations, options)?;
    let diverging_branches = crate::diverging_branch::build(
        view,
        counts.diverging_branches,
        counts.lane_geometry_count != 0,
        crate::diverging_branch::Connections {
            lane_lengths: &lane_lengths,
            successor_ranges: &successor_ranges,
            successors: &successors,
            maneuvers: &maneuvers,
            relations: &relations,
        },
        options,
    )?;
    Ok(SharedTrafficNetwork::new(
        counts.entity_counts,
        minimums,
        lane_designs.into_boxed_slice(),
        path_designs.into_boxed_slice(),
        lane_lengths.into_boxed_slice(),
        lane_speed_limits.into_boxed_slice(),
        successor_ranges.into_boxed_slice(),
        successors.into_boxed_slice(),
        predecessor_ranges,
        predecessors,
        maneuvers,
        relations,
        diverging_branches,
    ))
}

fn build_successors(
    lane_count: u32,
    pairs: Vec<TransitionPair>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(Vec<RangeU32>, Vec<LaneEdgeOrdinal>), BuildError> {
    let successor_count =
        u32::try_from(pairs.len()).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::LaneSuccessors,
        })?;
    let mut successor_ranges = allocate_vec(lane_count, BuildStructure::LaneSuccessors)?;
    let mut successors = allocate_vec(successor_count, BuildStructure::LaneSuccessors)?;
    let mut pairs = pairs.into_iter().peekable();
    for predecessor in 0..lane_count {
        poll_cancelled(options, predecessor)?;
        let start =
            u32::try_from(successors.len()).map_err(|_| BuildError::ArithmeticOverflow {
                structure: BuildStructure::LaneSuccessors,
            })?;
        while pairs
            .peek()
            .is_some_and(|pair| pair.predecessor == predecessor)
        {
            poll_cancelled(options, u32::try_from(successors.len()).unwrap_or(u32::MAX))?;
            let pair = pairs.next().expect("peeked transition pair");
            successors.push(LaneEdgeOrdinal::from_raw(pair.successor));
        }
        let end = u32::try_from(successors.len()).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::LaneSuccessors,
        })?;
        successor_ranges.push(RangeU32::new(start, end - start));
    }
    if pairs.next().is_some() {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::LaneSuccessors,
        });
    }
    Ok((successor_ranges, successors))
}

fn build_maneuver_network(
    counts: &BuildCounts,
    path_entries: Vec<ManeuverPathBuildEntry>,
    path_waiting_zones: Vec<WaitingZoneOrdinal>,
    candidate_entries: Vec<CandidateBuildEntry>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<SharedManeuverNetwork, BuildError> {
    let path_count = counts.entity_counts.count(EntityKind::ManeuverPath);
    let lane_count = counts.entity_counts.count(EntityKind::LaneEdge);
    if path_entries.len() != usize::try_from(path_count).expect("u32 path count fits usize")
        || path_waiting_zones.len()
            != usize::try_from(counts.maneuver_path_waiting_zone_count)
                .expect("u32 waiting-zone count fits usize")
        || candidate_entries.len()
            != usize::try_from(counts.maneuver_transition_count)
                .expect("u32 transition count fits usize")
    {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        });
    }
    let mut movements = allocate_vec(path_count, BuildStructure::ManeuverPath)?;
    let mut edge_ranges = allocate_vec(path_count, BuildStructure::ManeuverPath)?;
    let mut edges = allocate_vec(
        counts.maneuver_path_edge_count,
        BuildStructure::ManeuverPath,
    )?;
    let mut gate_ranges = allocate_vec(path_count, BuildStructure::ManeuverPath)?;
    let mut gates = allocate_vec(
        counts.maneuver_path_gate_count,
        BuildStructure::ManeuverPath,
    )?;
    let mut waiting_ranges = allocate_vec(path_count, BuildStructure::ManeuverPath)?;

    for (path_index, path) in path_entries.iter().copied().enumerate() {
        poll_cancelled(options, u32::try_from(path_index).unwrap_or(u32::MAX))?;
        movements.push(path.movement);

        let transition_entries = path.transition_range.slice(&candidate_entries);
        let first = transition_entries
            .first()
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })?;
        let expected_path =
            u32::try_from(path_index).map_err(|_| BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverPath,
            })?;
        let edge_start =
            u32::try_from(edges.len()).map_err(|_| BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverPath,
            })?;
        edges.push(LaneEdgeOrdinal::from_raw(first.predecessor));
        let mut previous_successor = None;
        for (transition_index, entry) in transition_entries.iter().copied().enumerate() {
            poll_cancelled(options, u32::try_from(transition_index).unwrap_or(u32::MAX))?;
            if entry.candidate.maneuver_path().raw() != expected_path
                || entry.candidate.transition_index()
                    != u32::try_from(transition_index).map_err(|_| {
                        BuildError::ArithmeticOverflow {
                            structure: BuildStructure::ManeuverCandidates,
                        }
                    })?
                || previous_successor.is_some_and(|edge| edge != entry.predecessor)
            {
                return Err(BuildError::InputInvariant {
                    structure: BuildStructure::ManeuverCandidates,
                });
            }
            let successor = entry.candidate.successor();
            edges.push(successor);
            previous_successor = Some(successor.raw());
        }
        edge_ranges.push(RangeU32::new(
            edge_start,
            path.transition_range
                .len()
                .checked_add(1)
                .ok_or(BuildError::ArithmeticOverflow {
                    structure: BuildStructure::ManeuverPath,
                })?,
        ));

        let gate_start =
            u32::try_from(gates.len()).map_err(|_| BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverPath,
            })?;
        for (transition_index, entry) in transition_entries.iter().enumerate() {
            poll_cancelled(options, u32::try_from(transition_index).unwrap_or(u32::MAX))?;
            if let Some(gate) = entry.candidate.maneuver_gate() {
                gates.push(gate);
            }
        }
        let gate_end = u32::try_from(gates.len()).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverPath,
        })?;
        gate_ranges.push(RangeU32::new(gate_start, gate_end - gate_start));

        let _ = path.waiting_zone_range.slice(&path_waiting_zones);
        waiting_ranges.push(path.waiting_zone_range);
    }

    if edges.len()
        != usize::try_from(counts.maneuver_path_edge_count)
            .expect("u32 maneuver path edge count fits usize")
        || gates.len()
            != usize::try_from(counts.maneuver_path_gate_count)
                .expect("u32 maneuver path gate count fits usize")
    {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        });
    }

    let (candidate_ranges, candidates) =
        build_maneuver_candidates(lane_count, candidate_entries, options)?;

    Ok(SharedManeuverNetwork::new(
        movements.into_boxed_slice(),
        edge_ranges.into_boxed_slice(),
        edges.into_boxed_slice(),
        gate_ranges.into_boxed_slice(),
        gates.into_boxed_slice(),
        waiting_ranges.into_boxed_slice(),
        path_waiting_zones.into_boxed_slice(),
        candidate_ranges,
        candidates,
    ))
}

fn build_maneuver_candidates(
    lane_count: u32,
    entries: Vec<CandidateBuildEntry>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<ManeuverCandidateIndex, BuildError> {
    let candidate_count =
        u32::try_from(entries.len()).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverCandidates,
        })?;
    let mut cursors = allocate_vec(lane_count, BuildStructure::BuilderScratch)?;
    cursors.resize(
        usize::try_from(lane_count).expect("u32 lane count fits usize"),
        0_u32,
    );
    for (index, entry) in entries.iter().copied().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let count = cursors
            .get_mut(usize::try_from(entry.predecessor).expect("checked lane ordinal fits usize"))
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })?;
        *count = count.checked_add(1).ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::ManeuverCandidates,
        })?;
    }

    let mut ranges = allocate_vec(lane_count, BuildStructure::ManeuverCandidates)?;
    let mut start = 0_u32;
    for (index, count) in cursors.iter_mut().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        ranges.push(RangeU32::new(start, *count));
        let next = start
            .checked_add(*count)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverCandidates,
            })?;
        *count = start;
        start = next;
    }
    if start != candidate_count {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverCandidates,
        });
    }

    let mut candidates = allocate_vec(candidate_count, BuildStructure::ManeuverCandidates)?;
    candidates.resize(
        entries.len(),
        ManeuverTransitionCandidate::new(
            LaneEdgeOrdinal::from_raw(0),
            ManeuverPathOrdinal::from_raw(0),
            0,
            None,
        ),
    );
    for (index, entry) in entries.into_iter().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let cursor = cursors
            .get_mut(usize::try_from(entry.predecessor).expect("checked lane ordinal fits usize"))
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })?;
        let slot = candidates
            .get_mut(usize::try_from(*cursor).expect("u32 cursor fits usize"))
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })?;
        *slot = entry.candidate;
        *cursor = cursor
            .checked_add(1)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::ManeuverCandidates,
            })?;
    }
    Ok((ranges.into_boxed_slice(), candidates.into_boxed_slice()))
}

fn build_predecessors(
    lane_count: u32,
    successor_ranges: &[RangeU32],
    successors: &[LaneEdgeOrdinal],
    options: SharedNetworkBuildOptions<'_>,
) -> Result<PredecessorIndex, BuildError> {
    let mut cursors = allocate_vec(lane_count, BuildStructure::BuilderScratch)?;
    cursors.resize(
        usize::try_from(lane_count).expect("u32 lane count fits usize"),
        0_u32,
    );
    for (index, successor) in successors.iter().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let count = cursors
            .get_mut(successor.index())
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::LanePredecessors,
            })?;
        *count = count.checked_add(1).ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::LanePredecessors,
        })?;
    }

    let mut predecessor_ranges = allocate_vec(lane_count, BuildStructure::LanePredecessors)?;
    let mut start = 0_u32;
    for (index, count) in cursors.iter_mut().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        predecessor_ranges.push(RangeU32::new(start, *count));
        let next = start
            .checked_add(*count)
            .ok_or(BuildError::ArithmeticOverflow {
                structure: BuildStructure::LanePredecessors,
            })?;
        *count = start;
        start = next;
    }
    if usize::try_from(start).ok() != Some(successors.len()) {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::LanePredecessors,
        });
    }

    let mut predecessors = allocate_vec(start, BuildStructure::LanePredecessors)?;
    predecessors.resize(
        usize::try_from(start).expect("u32 predecessor count fits usize"),
        LaneEdgeOrdinal::from_raw(0),
    );
    let mut transition_index = 0_u32;
    for (source_raw, range) in successor_ranges.iter().copied().enumerate() {
        poll_cancelled(options, u32::try_from(source_raw).unwrap_or(u32::MAX))?;
        let source = LaneEdgeOrdinal::try_from_usize(source_raw).map_err(|_| {
            BuildError::ArithmeticOverflow {
                structure: BuildStructure::LanePredecessors,
            }
        })?;
        for target in range.slice(successors) {
            poll_cancelled(options, transition_index)?;
            let cursor = cursors
                .get_mut(target.index())
                .ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::LanePredecessors,
                })?;
            let slot = predecessors
                .get_mut(usize::try_from(*cursor).expect("u32 cursor fits usize"))
                .ok_or(BuildError::InputInvariant {
                    structure: BuildStructure::LanePredecessors,
                })?;
            *slot = source;
            *cursor = cursor
                .checked_add(1)
                .ok_or(BuildError::ArithmeticOverflow {
                    structure: BuildStructure::LanePredecessors,
                })?;
            transition_index =
                transition_index
                    .checked_add(1)
                    .ok_or(BuildError::ArithmeticOverflow {
                        structure: BuildStructure::LanePredecessors,
                    })?;
        }
    }

    Ok((
        predecessor_ranges.into_boxed_slice(),
        predecessors.into_boxed_slice(),
    ))
}

fn build_spatial(
    view: ValueCheckedObjectView<'_>,
    counts: &BuildCounts,
    traffic: &SharedTrafficNetwork,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<Option<SharedSpatialNetwork>, BuildError> {
    let retain = options.spatial == SpatialBuildOption::RetainAvailable;
    let lane_count = counts.entity_counts.count(EntityKind::LaneEdge);
    let frame_count = counts.entity_counts.count(EntityKind::CanonicalFrame);
    let facility_count = counts.entity_counts.count(EntityKind::FacilityBand);
    if counts.lane_geometry_count != 0 && counts.lane_geometry_count != lane_count {
        return Err(BuildError::SpatialCoverageMismatch {
            lane_edges: lane_count,
            geometries: counts.lane_geometry_count,
        });
    }

    let lane_frame_structure = if retain {
        BuildStructure::LaneEdgeGeometry
    } else {
        BuildStructure::BuilderScratch
    };
    let mut lane_frames = allocate_vec(counts.lane_geometry_count, lane_frame_structure)?;
    let mut lane_endpoints = allocate_if_retained(
        !retain,
        counts.lane_geometry_count,
        BuildStructure::BuilderScratch,
    )?;
    let mut lane_arc_lengths = allocate_if_retained(
        retain,
        counts.lane_geometry_count,
        BuildStructure::LaneEdgeGeometry,
    )?;
    let mut lane_point_ranges = allocate_if_retained(
        retain,
        counts.lane_geometry_count,
        BuildStructure::LaneEdgeGeometry,
    )?;
    let mut lane_points = allocate_if_retained(
        retain,
        counts.lane_point_count,
        BuildStructure::LaneEdgeGeometry,
    )?;
    let mut lane_segment_ranges = allocate_if_retained(
        retain,
        counts.lane_geometry_count,
        BuildStructure::LaneEdgeGeometry,
    )?;
    let mut lane_segments = allocate_if_retained(
        retain,
        counts.lane_segment_count,
        BuildStructure::LaneEdgeGeometry,
    )?;

    let spatial_section = view
        .registry_view()
        .section(4)
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::SpatialPresence,
        })?;
    let lane_table = spatial_section.table(1).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::LaneEdgeGeometry,
    })?;
    for (row_index, row) in lane_table.rows().enumerate() {
        let expected = u32::try_from(row_index).map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::LaneEdgeGeometry,
        })?;
        poll_cancelled(options, expected)?;
        let lane_edge = checked_u32(row, 1, BuildStructure::LaneEdgeGeometry)?;
        if lane_edge != expected {
            return Err(BuildError::UnexpectedOrdinal {
                structure: BuildStructure::LaneEdgeGeometry,
                expected,
                actual: lane_edge,
            });
        }
        if lane_edge >= lane_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::LaneEdgeGeometry,
                ordinal: lane_edge,
                limit: lane_count,
            });
        }
        let frame = checked_u32(row, 2, BuildStructure::LaneEdgeGeometry)?;
        if frame >= frame_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::LaneEdgeGeometry,
                ordinal: frame,
                limit: frame_count,
            });
        }
        let arc_length = checked_f32(row, 3, BuildStructure::LaneEdgeGeometry)?;
        let traffic_length_mm = *traffic
            .lane_lengths_millimetres()
            .get(usize::try_from(lane_edge).expect("u32 lane ordinal fits usize"))
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::LaneEdgeGeometry,
            })?;
        if !spatial_length_matches(f64::from(traffic_length_mm) / 1_000.0, arc_length) {
            return Err(BuildError::SpatialLengthMismatch {
                lane_edge,
                traffic_length_mm,
                spatial_length_meters: arc_length,
            });
        }

        let points = checked_record_vector(row, 4, BuildStructure::LaneEdgeGeometry)?;
        let segments = checked_record_vector(row, 5, BuildStructure::LaneEdgeGeometry)?;
        lane_frames.push(CanonicalFrameOrdinal::from_raw(frame));
        if retain {
            lane_arc_lengths.push(arc_length);
            let point_start =
                u32::try_from(lane_points.len()).map_err(|_| BuildError::ArithmeticOverflow {
                    structure: BuildStructure::LaneEdgeGeometry,
                })?;
            fill_points(
                points,
                &mut lane_points,
                BuildStructure::LaneEdgeGeometry,
                options,
            )?;
            lane_point_ranges.push(RangeU32::new(point_start, points.len()));

            let segment_start =
                u32::try_from(lane_segments.len()).map_err(|_| BuildError::ArithmeticOverflow {
                    structure: BuildStructure::LaneEdgeGeometry,
                })?;
            fill_segments(segments, &mut lane_segments, options)?;
            lane_segment_ranges.push(RangeU32::new(segment_start, segments.len()));
        } else {
            lane_endpoints.push(read_lane_geometry_endpoints(points, options)?);
        }
    }
    if counts.lane_geometry_count != 0 {
        if retain {
            validate_connected_lane_geometry(
                traffic,
                &lane_frames,
                |lane_edge| {
                    retained_lane_geometry_endpoints(lane_edge, &lane_point_ranges, &lane_points)
                },
                options,
            )?;
        } else {
            validate_connected_lane_geometry(
                traffic,
                &lane_frames,
                |lane_edge| scratch_lane_geometry_endpoints(lane_edge, &lane_endpoints),
                options,
            )?;
        }
    }

    let mut facility_entries = allocate_if_retained(
        retain,
        counts.facility_geometry_count,
        BuildStructure::FacilityBandGeometry,
    )?;
    let mut facility_points = allocate_if_retained(
        retain,
        counts.facility_point_count,
        BuildStructure::FacilityBandGeometry,
    )?;
    let facility_table = spatial_section.table(2).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::FacilityBandGeometry,
    })?;
    let mut previous_facility = None;
    for (row_index, row) in facility_table.rows().enumerate() {
        poll_cancelled(options, u32::try_from(row_index).unwrap_or(u32::MAX))?;
        let facility = checked_u32(row, 1, BuildStructure::FacilityBandGeometry)?;
        if facility >= facility_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::FacilityBandGeometry,
                ordinal: facility,
                limit: facility_count,
            });
        }
        if let Some(previous) = previous_facility
            && facility <= previous
        {
            return Err(BuildError::NonCanonicalOrder {
                structure: BuildStructure::FacilityBandGeometry,
                previous,
                actual: facility,
            });
        }
        previous_facility = Some(facility);
        let frame = checked_u32(row, 2, BuildStructure::FacilityBandGeometry)?;
        if frame >= frame_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::FacilityBandGeometry,
                ordinal: frame,
                limit: frame_count,
            });
        }
        let points = checked_record_vector(row, 3, BuildStructure::FacilityBandGeometry)?;
        if retain {
            let start = u32::try_from(facility_points.len()).map_err(|_| {
                BuildError::ArithmeticOverflow {
                    structure: BuildStructure::FacilityBandGeometry,
                }
            })?;
            fill_points(
                points,
                &mut facility_points,
                BuildStructure::FacilityBandGeometry,
                options,
            )?;
            facility_entries.push(FacilityGeometryEntry {
                facility_band: FacilityBandOrdinal::from_raw(facility),
                canonical_frame: CanonicalFrameOrdinal::from_raw(frame),
                point_range: RangeU32::new(start, points.len()),
            });
        }
    }

    let mut conflict_region_entries = allocate_if_retained(
        retain,
        counts.conflict_region_count,
        BuildStructure::ConflictZoneRegion,
    )?;
    let mut conflict_region_points = allocate_if_retained(
        retain,
        counts.conflict_region_point_count,
        BuildStructure::ConflictZoneRegion,
    )?;
    let conflict_region_table = spatial_section.table(3).ok_or(BuildError::InputInvariant {
        structure: BuildStructure::ConflictZoneRegion,
    })?;
    let conflict_zone_count = counts.entity_counts.count(EntityKind::ConflictZone);
    let mut previous_zone = None;
    for (row_index, row) in conflict_region_table.rows().enumerate() {
        poll_cancelled(options, u32::try_from(row_index).unwrap_or(u32::MAX))?;
        let zone = checked_u32(row, 1, BuildStructure::ConflictZoneRegion)?;
        if zone >= conflict_zone_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ConflictZoneRegion,
                ordinal: zone,
                limit: conflict_zone_count,
            });
        }
        if previous_zone.is_some_and(|previous| zone <= previous) {
            return Err(BuildError::NonCanonicalOrder {
                structure: BuildStructure::ConflictZoneRegion,
                previous: previous_zone.unwrap_or(zone),
                actual: zone,
            });
        }
        previous_zone = Some(zone);
        let frame = checked_u32(row, 2, BuildStructure::ConflictZoneRegion)?;
        if frame >= frame_count {
            return Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ConflictZoneRegion,
                ordinal: frame,
                limit: frame_count,
            });
        }
        let min_y = checked_f32(row, 3, BuildStructure::ConflictZoneRegion)?;
        let max_y = checked_f32(row, 4, BuildStructure::ConflictZoneRegion)?;
        if !canonical_spatial_component(min_y)
            || !canonical_spatial_component(max_y)
            || min_y >= max_y
        {
            return Err(BuildError::InputInvariant {
                structure: BuildStructure::ConflictZoneRegion,
            });
        }
        let records = checked_record_vector(row, 5, BuildStructure::ConflictZoneRegion)?;
        let mut ring = allocate_vec(records.len(), BuildStructure::BuilderScratch)?;
        for point in records.rows() {
            let point = CanonicalPointXZ {
                x: checked_f32(point, 1, BuildStructure::ConflictZoneRegion)?,
                z: checked_f32(point, 2, BuildStructure::ConflictZoneRegion)?,
            };
            if !canonical_spatial_component(point.x) || !canonical_spatial_component(point.z) {
                return Err(BuildError::InputInvariant {
                    structure: BuildStructure::ConflictZoneRegion,
                });
            }
            ring.push(point);
        }
        validate_canonical_conflict_ring(&ring, options)?;
        if retain {
            let start = u32::try_from(conflict_region_points.len()).map_err(|_| {
                BuildError::ArithmeticOverflow {
                    structure: BuildStructure::ConflictZoneRegion,
                }
            })?;
            conflict_region_points.extend_from_slice(&ring);
            conflict_region_entries.push(ConflictZoneRegionEntry {
                conflict_zone: laneflow_static_contract::ConflictZoneOrdinal::from_raw(zone),
                canonical_frame: CanonicalFrameOrdinal::from_raw(frame),
                min_y,
                max_y,
                ring_range: RangeU32::new(start, records.len()),
            });
        }
    }

    if !retain || !counts.spatial_present {
        return Ok(None);
    }
    let lane_pose = if counts.lane_geometry_count == 0 {
        None
    } else {
        Some(LanePoseNetwork::new(
            lane_frames.into_boxed_slice(),
            lane_arc_lengths.into_boxed_slice(),
            lane_point_ranges.into_boxed_slice(),
            lane_points.into_boxed_slice(),
            lane_segment_ranges.into_boxed_slice(),
            lane_segments.into_boxed_slice(),
        ))
    };
    Ok(Some(SharedSpatialNetwork::new(
        counts.direction_profile,
        lane_pose,
        facility_entries.into_boxed_slice(),
        facility_points.into_boxed_slice(),
        conflict_region_entries.into_boxed_slice(),
        conflict_region_points.into_boxed_slice(),
    )))
}

fn fill_points(
    records: RegistryCheckedRecordVectorView<'_>,
    output: &mut Vec<CanonicalPoint>,
    structure: BuildStructure,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    for (index, row) in records.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        output.push(checked_canonical_point(row, structure)?);
    }
    Ok(())
}

fn canonical_spatial_component(value: f32) -> bool {
    value.is_finite()
        && (laneflow_static_contract::CANONICAL_POINT_COMPONENT_MIN_METERS
            ..=laneflow_static_contract::CANONICAL_POINT_COMPONENT_MAX_METERS)
            .contains(&value)
        && (value != 0.0 || value.to_bits() == 0)
}

fn validate_canonical_conflict_ring(
    points: &[CanonicalPointXZ],
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    let structure = BuildStructure::ConflictZoneRegion;
    if points.len() < 3
        || u32::try_from(points.len()).unwrap_or(u32::MAX) > MAX_CONFLICT_ZONE_REGION_RING_POINTS
    {
        return Err(BuildError::InputInvariant { structure });
    }
    let mut work_ordinal = 0_u32;
    for (index, point) in points.iter().enumerate() {
        for other in &points[..index] {
            poll_cancelled(options, work_ordinal)?;
            work_ordinal = work_ordinal.saturating_add(1);
            if point.x.to_bits() == other.x.to_bits() && point.z.to_bits() == other.z.to_bits() {
                return Err(BuildError::InputInvariant { structure });
            }
        }
    }
    let first = points[0];
    if points[1..].iter().any(|point| {
        point
            .x
            .total_cmp(&first.x)
            .then_with(|| point.z.total_cmp(&first.z))
            == core::cmp::Ordering::Less
    }) || polygon_area_sign(points, options)? != core::cmp::Ordering::Greater
    {
        return Err(BuildError::InputInvariant { structure });
    }
    let count = points.len();
    for vertex in 0..count {
        poll_cancelled(options, work_ordinal)?;
        work_ordinal = work_ordinal.saturating_add(1);
        let previous = points[(vertex + count - 1) % count];
        let current = points[vertex];
        let next = points[(vertex + 1) % count];
        if orientation_xz(previous, current, next) == core::cmp::Ordering::Equal
            && !strictly_between_xz(current, previous, next)
        {
            return Err(BuildError::InputInvariant { structure });
        }
    }
    for first_edge in 0..count {
        for second_edge in (first_edge + 1)..count {
            if second_edge == first_edge + 1 || (first_edge == 0 && second_edge == count - 1) {
                continue;
            }
            poll_cancelled(options, work_ordinal)?;
            work_ordinal = work_ordinal.saturating_add(1);
            if segments_intersect_xz(
                points[first_edge],
                points[(first_edge + 1) % count],
                points[second_edge],
                points[(second_edge + 1) % count],
            ) {
                return Err(BuildError::InputInvariant { structure });
            }
        }
    }
    Ok(())
}

fn polygon_area_sign(
    points: &[CanonicalPointXZ],
    options: SharedNetworkBuildOptions<'_>,
) -> Result<core::cmp::Ordering, BuildError> {
    let term_count = u32::try_from(points.len())
        .map_err(|_| BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?
        .checked_mul(2)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::BuilderScratch,
        })?;
    let mut expansion = allocate_vec(term_count, BuildStructure::BuilderScratch)?;
    let mut scratch = allocate_vec(term_count, BuildStructure::BuilderScratch)?;
    for index in 0..points.len() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        let left = points[index];
        let right = points[(index + 1) % points.len()];
        add_expansion_term(
            &mut expansion,
            &mut scratch,
            f64::from(left.x) * f64::from(right.z),
        );
        add_expansion_term(
            &mut expansion,
            &mut scratch,
            -(f64::from(left.z) * f64::from(right.x)),
        );
    }
    Ok(expansion_sign(&expansion))
}

fn orientation_xz(
    first: CanonicalPointXZ,
    second: CanonicalPointXZ,
    third: CanonicalPointXZ,
) -> core::cmp::Ordering {
    let mut expansion = [0.0_f64; 6];
    let mut scratch = [0.0_f64; 6];
    let mut expansion_len = 0_usize;
    for term in [
        f64::from(first.x) * f64::from(second.z),
        f64::from(second.x) * f64::from(third.z),
        f64::from(third.x) * f64::from(first.z),
        -(f64::from(first.z) * f64::from(second.x)),
        -(f64::from(second.z) * f64::from(third.x)),
        -(f64::from(third.z) * f64::from(first.x)),
    ] {
        expansion_len =
            add_bounded_expansion_term(&mut expansion, &mut scratch, expansion_len, term);
    }
    expansion_sign(&expansion[..expansion_len])
}

fn add_bounded_expansion_term<const N: usize>(
    expansion: &mut [f64; N],
    scratch: &mut [f64; N],
    expansion_len: usize,
    term: f64,
) -> usize {
    if term == 0.0 {
        return expansion_len;
    }
    let mut scratch_len = 0_usize;
    let mut accumulator = term;
    for &component in &expansion[..expansion_len] {
        let (sum, error) = two_sum(accumulator, component);
        if error != 0.0 {
            scratch[scratch_len] = error;
            scratch_len += 1;
        }
        accumulator = sum;
    }
    if accumulator != 0.0 || scratch_len == 0 {
        scratch[scratch_len] = accumulator;
        scratch_len += 1;
    }
    expansion[..scratch_len].copy_from_slice(&scratch[..scratch_len]);
    scratch_len
}

fn add_expansion_term(expansion: &mut Vec<f64>, scratch: &mut Vec<f64>, term: f64) {
    if term == 0.0 {
        return;
    }
    scratch.clear();
    let mut accumulator = term;
    for &component in expansion.iter() {
        let (sum, error) = two_sum(accumulator, component);
        if error != 0.0 {
            scratch.push(error);
        }
        accumulator = sum;
    }
    if accumulator != 0.0 || scratch.is_empty() {
        scratch.push(accumulator);
    }
    core::mem::swap(expansion, scratch);
}

fn two_sum(left: f64, right: f64) -> (f64, f64) {
    let sum = left + right;
    let right_virtual = sum - left;
    let left_virtual = sum - right_virtual;
    (sum, (left - left_virtual) + (right - right_virtual))
}

fn expansion_sign(expansion: &[f64]) -> core::cmp::Ordering {
    expansion
        .iter()
        .rev()
        .copied()
        .find(|value| *value != 0.0)
        .map_or(core::cmp::Ordering::Equal, |value| {
            if value.is_sign_negative() {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Greater
            }
        })
}

fn strictly_between_xz(
    point: CanonicalPointXZ,
    first: CanonicalPointXZ,
    second: CanonicalPointXZ,
) -> bool {
    if first.x != second.x {
        first.x.min(second.x) < point.x && point.x < first.x.max(second.x)
    } else {
        first.z.min(second.z) < point.z && point.z < first.z.max(second.z)
    }
}

fn segments_intersect_xz(
    first_start: CanonicalPointXZ,
    first_end: CanonicalPointXZ,
    second_start: CanonicalPointXZ,
    second_end: CanonicalPointXZ,
) -> bool {
    if first_start.x.max(first_end.x) < second_start.x.min(second_end.x)
        || second_start.x.max(second_end.x) < first_start.x.min(first_end.x)
        || first_start.z.max(first_end.z) < second_start.z.min(second_end.z)
        || second_start.z.max(second_end.z) < first_start.z.min(first_end.z)
    {
        return false;
    }
    let first_second_start = orientation_xz(first_start, first_end, second_start);
    let first_second_end = orientation_xz(first_start, first_end, second_end);
    let second_first_start = orientation_xz(second_start, second_end, first_start);
    let second_first_end = orientation_xz(second_start, second_end, first_end);
    if first_second_start == core::cmp::Ordering::Equal
        && point_on_segment_xz(second_start, first_start, first_end)
        || first_second_end == core::cmp::Ordering::Equal
            && point_on_segment_xz(second_end, first_start, first_end)
        || second_first_start == core::cmp::Ordering::Equal
            && point_on_segment_xz(first_start, second_start, second_end)
        || second_first_end == core::cmp::Ordering::Equal
            && point_on_segment_xz(first_end, second_start, second_end)
    {
        return true;
    }
    first_second_start != first_second_end && second_first_start != second_first_end
}

fn point_on_segment_xz(
    point: CanonicalPointXZ,
    start: CanonicalPointXZ,
    end: CanonicalPointXZ,
) -> bool {
    start.x.min(end.x) <= point.x
        && point.x <= start.x.max(end.x)
        && start.z.min(end.z) <= point.z
        && point.z <= start.z.max(end.z)
}

fn checked_canonical_point(
    row: RegistryCheckedRowView<'_>,
    structure: BuildStructure,
) -> Result<CanonicalPoint, BuildError> {
    Ok(CanonicalPoint {
        x: checked_f32(row, 1, structure)?,
        y: checked_f32(row, 2, structure)?,
        z: checked_f32(row, 3, structure)?,
    })
}

fn read_lane_geometry_endpoints(
    records: RegistryCheckedRecordVectorView<'_>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<LaneGeometryEndpoints, BuildError> {
    let mut first = None;
    let mut last_row = None;
    for (index, row) in records.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        if first.is_none() {
            first = Some(checked_canonical_point(
                row,
                BuildStructure::LaneEdgeGeometry,
            )?);
        }
        last_row = Some(row);
    }
    Ok(LaneGeometryEndpoints {
        first: first.ok_or(BuildError::InputInvariant {
            structure: BuildStructure::LaneEdgeGeometry,
        })?,
        last: checked_canonical_point(
            last_row.ok_or(BuildError::InputInvariant {
                structure: BuildStructure::LaneEdgeGeometry,
            })?,
            BuildStructure::LaneEdgeGeometry,
        )?,
    })
}

fn retained_lane_geometry_endpoints(
    lane_edge: LaneEdgeOrdinal,
    point_ranges: &[RangeU32],
    points: &[CanonicalPoint],
) -> Result<LaneGeometryEndpoints, BuildError> {
    let range = *point_ranges
        .get(lane_edge.index())
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::LaneEdgeGeometry,
        })?;
    let lane_points = range.slice(points);
    Ok(LaneGeometryEndpoints {
        first: *lane_points.first().ok_or(BuildError::InputInvariant {
            structure: BuildStructure::LaneEdgeGeometry,
        })?,
        last: *lane_points.last().ok_or(BuildError::InputInvariant {
            structure: BuildStructure::LaneEdgeGeometry,
        })?,
    })
}

fn scratch_lane_geometry_endpoints(
    lane_edge: LaneEdgeOrdinal,
    endpoints: &[LaneGeometryEndpoints],
) -> Result<LaneGeometryEndpoints, BuildError> {
    endpoints
        .get(lane_edge.index())
        .copied()
        .ok_or(BuildError::InputInvariant {
            structure: BuildStructure::LaneEdgeGeometry,
        })
}

fn validate_connected_lane_geometry(
    traffic: &SharedTrafficNetwork,
    lane_frames: &[CanonicalFrameOrdinal],
    endpoints: impl Fn(LaneEdgeOrdinal) -> Result<LaneGeometryEndpoints, BuildError>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    for predecessor_raw in 0..traffic.lane_edge_count() {
        poll_cancelled(options, predecessor_raw)?;
        let predecessor = LaneEdgeOrdinal::from_raw(predecessor_raw);
        let successors = traffic
            .successors(predecessor)
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::LaneEdgeGeometry,
            })?;
        if successors.is_empty() {
            continue;
        }
        let predecessor_endpoints = endpoints(predecessor)?;
        for (index, successor) in successors.iter().enumerate() {
            poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
            validate_lane_geometry_pair(
                lane_frames,
                predecessor,
                *successor,
                predecessor_endpoints,
                endpoints(*successor)?,
            )?;
        }
    }
    Ok(())
}

fn validate_lane_geometry_pair(
    lane_frames: &[CanonicalFrameOrdinal],
    predecessor: LaneEdgeOrdinal,
    successor: LaneEdgeOrdinal,
    predecessor_endpoints: LaneGeometryEndpoints,
    successor_endpoints: LaneGeometryEndpoints,
) -> Result<(), BuildError> {
    let predecessor_frame =
        *lane_frames
            .get(predecessor.index())
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::LaneEdgeGeometry,
            })?;
    let successor_frame =
        *lane_frames
            .get(successor.index())
            .ok_or(BuildError::InputInvariant {
                structure: BuildStructure::LaneEdgeGeometry,
            })?;
    if predecessor_frame != successor_frame {
        return Err(BuildError::SpatialFrameMismatch {
            predecessor: predecessor.raw(),
            successor: successor.raw(),
            predecessor_frame: predecessor_frame.raw(),
            successor_frame: successor_frame.raw(),
        });
    }
    let gap_meters =
        canonical_point_distance(predecessor_endpoints.last, successor_endpoints.first);
    if gap_meters > SPATIAL_JOIN_POSITION_TOLERANCE_METERS {
        return Err(BuildError::SpatialJoinGapMismatch {
            predecessor: predecessor.raw(),
            successor: successor.raw(),
            gap_meters,
            tolerance_meters: SPATIAL_JOIN_POSITION_TOLERANCE_METERS,
        });
    }
    Ok(())
}

fn canonical_point_distance(left: CanonicalPoint, right: CanonicalPoint) -> f32 {
    fn normalized_delta(left: f32, right: f32) -> f32 {
        let delta = right - left;
        if delta == 0.0 { 0.0 } else { delta }
    }

    let dx = normalized_delta(left.x, right.x);
    let dy = normalized_delta(left.y, right.y);
    let dz = normalized_delta(left.z, right.z);
    hypot_rte_f32(hypot_rte_f32(dx, dy), dz)
}

fn validate_supported_contract_versions(
    contracts: StaticContractVersions,
) -> Result<(), BuildError> {
    if contracts.canonical_format_version() != CANONICAL_ARTIFACT_FORMAT_VERSION
        || contracts.identity_encoding_version() != IDENTITY_ENCODING_VERSION
        || contracts.identity_registry_revision() != IDENTITY_REGISTRY_REVISION
        || contracts.network_revision_derivation_version() != NETWORK_REVISION_DERIVATION_VERSION
        || contracts.constraint_contract_version() != CONSTRAINT_CONTRACT_VERSION
        || contracts.static_execution_contract_version() != STATIC_EXECUTION_CONTRACT_VERSION
    {
        return Err(BuildError::ContractMismatch {
            structure: BuildStructure::ContractVersions,
        });
    }
    Ok(())
}

fn fill_segments(
    records: RegistryCheckedRecordVectorView<'_>,
    output: &mut Vec<SegmentGeometry>,
    options: SharedNetworkBuildOptions<'_>,
) -> Result<(), BuildError> {
    for (index, row) in records.rows().enumerate() {
        poll_cancelled(options, u32::try_from(index).unwrap_or(u32::MAX))?;
        output.push(SegmentGeometry {
            length_meters: checked_f32(row, 1, BuildStructure::LaneEdgeGeometry)?,
            cumulative_end_meters: checked_f32(row, 2, BuildStructure::LaneEdgeGeometry)?,
            tangent: [
                checked_f32(row, 3, BuildStructure::LaneEdgeGeometry)?,
                checked_f32(row, 4, BuildStructure::LaneEdgeGeometry)?,
                checked_f32(row, 5, BuildStructure::LaneEdgeGeometry)?,
            ],
            up: [
                checked_f32(row, 6, BuildStructure::LaneEdgeGeometry)?,
                checked_f32(row, 7, BuildStructure::LaneEdgeGeometry)?,
                checked_f32(row, 8, BuildStructure::LaneEdgeGeometry)?,
            ],
        });
    }
    Ok(())
}

fn spatial_length_matches(traffic_length_meters: f64, spatial_length_meters: f32) -> bool {
    let spatial = f64::from(spatial_length_meters);
    let tolerance = laneflow_static_contract::SPATIAL_LENGTH_ABS_TOLERANCE_METERS.max(
        laneflow_static_contract::SPATIAL_LENGTH_REL_TOLERANCE * traffic_length_meters.max(spatial),
    );
    (traffic_length_meters - spatial).abs() <= tolerance
}

fn singleton_row(
    view: ValueCheckedObjectView<'_>,
    section_ordinal: u32,
    structure: BuildStructure,
) -> Result<RegistryCheckedRowView<'_>, BuildError> {
    view.registry_view()
        .section(section_ordinal)
        .and_then(|section| section.table(0))
        .and_then(|table| table.row(0))
        .ok_or(BuildError::InputInvariant { structure })
}

/// 读取受检行的指定字段并要求其为 U8 值，否则报输入不变量错误。
pub(crate) fn checked_u8(
    row: RegistryCheckedRowView<'_>,
    tag: u16,
    structure: BuildStructure,
) -> Result<u8, BuildError> {
    match checked_field(row, tag, structure)? {
        RegistryCheckedFieldValue::U8(value) => Ok(value),
        _ => Err(BuildError::InputInvariant { structure }),
    }
}

fn checked_u16(
    row: RegistryCheckedRowView<'_>,
    tag: u16,
    structure: BuildStructure,
) -> Result<u16, BuildError> {
    match checked_field(row, tag, structure)? {
        RegistryCheckedFieldValue::U16(value) => Ok(value),
        _ => Err(BuildError::InputInvariant { structure }),
    }
}

/// 读取受检行的指定字段并要求其为 U32 值，否则报输入不变量错误。
pub(crate) fn checked_u32(
    row: RegistryCheckedRowView<'_>,
    tag: u16,
    structure: BuildStructure,
) -> Result<u32, BuildError> {
    match checked_field(row, tag, structure)? {
        RegistryCheckedFieldValue::U32(value) => Ok(value),
        _ => Err(BuildError::InputInvariant { structure }),
    }
}

/// 读取受检行的指定字段并要求其为 I32 值，否则报输入不变量错误。
pub(crate) fn checked_i32(
    row: RegistryCheckedRowView<'_>,
    tag: u16,
    structure: BuildStructure,
) -> Result<i32, BuildError> {
    match checked_field(row, tag, structure)? {
        RegistryCheckedFieldValue::I32(value) => Ok(value),
        _ => Err(BuildError::InputInvariant { structure }),
    }
}

/// 校验计数值落在闭区间 [min, max] 内，否则报输入不变量错误。
pub(crate) fn u32_in_closed_range(
    value: u32,
    min: u32,
    max: u32,
    structure: BuildStructure,
) -> Result<u32, BuildError> {
    if value < min || value > max {
        return Err(BuildError::InputInvariant { structure });
    }
    Ok(value)
}

/// 校验存储的 heading f32 为有限值且落在 [-π, +π) 区间，否则报输入不变量错误。
pub(crate) fn heading_f32_stored(value: f32, structure: BuildStructure) -> Result<f32, BuildError> {
    use laneflow_static_contract::{HEADING_MINUS_PI_F32_BITS, HEADING_PLUS_PI_F32_BITS};

    if value.to_bits() == HEADING_PLUS_PI_F32_BITS {
        return Err(BuildError::InputInvariant { structure });
    }
    let min = f32::from_bits(HEADING_MINUS_PI_F32_BITS);
    let max = f32::from_bits(HEADING_PLUS_PI_F32_BITS);
    if !value.is_finite() || value < min || value >= max {
        return Err(BuildError::InputInvariant { structure });
    }
    Ok(value)
}

/// 读取受检行的指定字段并要求其为 F32 值，否则报输入不变量错误。
pub(crate) fn checked_f32(
    row: RegistryCheckedRowView<'_>,
    tag: u16,
    structure: BuildStructure,
) -> Result<f32, BuildError> {
    match checked_field(row, tag, structure)? {
        RegistryCheckedFieldValue::F32(value) => Ok(value),
        _ => Err(BuildError::InputInvariant { structure }),
    }
}

/// 读取受检行的指定字段并要求其为 StableId128 值，否则报输入不变量错误。
pub(crate) fn checked_stable_id(
    row: RegistryCheckedRowView<'_>,
    tag: u16,
    structure: BuildStructure,
) -> Result<StableId128, BuildError> {
    match checked_field(row, tag, structure)? {
        RegistryCheckedFieldValue::StableId128(value) => Ok(value),
        _ => Err(BuildError::InputInvariant { structure }),
    }
}

/// 读取受检行的指定字段并要求其为 ordinal 向量，否则报输入不变量错误。
pub(crate) fn checked_ordinal_vector(
    row: RegistryCheckedRowView<'_>,
    tag: u16,
    structure: BuildStructure,
) -> Result<RegistryCheckedOrdinalVectorView<'_>, BuildError> {
    match checked_field(row, tag, structure)? {
        RegistryCheckedFieldValue::OrdinalVectorU32(value) => Ok(value),
        _ => Err(BuildError::InputInvariant { structure }),
    }
}

/// 读取受检行的指定字段并要求其为 record 向量，否则报输入不变量错误。
pub(crate) fn checked_record_vector(
    row: RegistryCheckedRowView<'_>,
    tag: u16,
    structure: BuildStructure,
) -> Result<RegistryCheckedRecordVectorView<'_>, BuildError> {
    match checked_field(row, tag, structure)? {
        RegistryCheckedFieldValue::RecordVector(value) => Ok(value),
        _ => Err(BuildError::InputInvariant { structure }),
    }
}

/// 按 tag 读取受检行字段并取出其值；缺字段或值解码失败均报输入不变量错误。
pub(crate) fn checked_field<'a>(
    row: RegistryCheckedRowView<'a>,
    tag: u16,
    structure: BuildStructure,
) -> Result<RegistryCheckedFieldValue<'a>, BuildError> {
    row.field_by_tag(tag)
        .ok_or(BuildError::InputInvariant { structure })?
        .value()
        .map_err(|_| BuildError::InputInvariant { structure })
}

/// 按格式计数精确预分配 Vec；容量不足时报 AllocationFailure。
pub(crate) fn allocate_vec<T>(count: u32, structure: BuildStructure) -> Result<Vec<T>, BuildError> {
    #[cfg(test)]
    if inject_allocation_failure() {
        return Err(BuildError::AllocationFailure { structure });
    }
    let capacity = usize::try_from(count).expect("u32 format count fits usize");
    let mut values = Vec::new();
    values
        .try_reserve_exact(capacity)
        .map_err(|_| BuildError::AllocationFailure { structure })?;
    Ok(values)
}

// 分配失败注入倒计数（0 = 关闭；#959 认证测试）。
#[cfg(test)]
thread_local! {
    static ALLOCATION_FAILURE_COUNTDOWN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// 测试注入：按计数预留失败的确定性钩子（#959 认证测试；真实内存压力
/// 无法在单测中稳定构造）。倒计数归零的那一次分配报失败；0 表示关闭。
#[cfg(test)]
fn inject_allocation_failure() -> bool {
    ALLOCATION_FAILURE_COUNTDOWN.with(|countdown| {
        let current = countdown.get();
        if current == 0 {
            false
        } else {
            countdown.set(current - 1);
            current == 1
        }
    })
}

/// 启用分配失败注入：此后第 `count` 次 `allocate_vec` 报 `AllocationFailure`。
#[cfg(test)]
pub(crate) fn arm_allocation_failure_injection(count: u32) {
    ALLOCATION_FAILURE_COUNTDOWN.with(|countdown| countdown.set(count));
}

/// 复位分配失败注入。
#[cfg(test)]
pub(crate) fn reset_allocation_failure_injection() {
    arm_allocation_failure_injection(0);
}

fn allocate_if_retained<T>(
    retain: bool,
    count: u32,
    structure: BuildStructure,
) -> Result<Vec<T>, BuildError> {
    if retain {
        allocate_vec(count, structure)
    } else {
        Ok(Vec::new())
    }
}

/// 两个 u32 计数的受检加法；溢出时报 ArithmeticOverflow。
pub(crate) fn checked_add_count(
    left: u32,
    right: u32,
    structure: BuildStructure,
) -> Result<u32, BuildError> {
    left.checked_add(right)
        .ok_or(BuildError::ArithmeticOverflow { structure })
}

fn retained_bytes<T>(count: u32) -> Result<u64, BuildError> {
    structure_bytes::<T>(count, BuildStructure::RetainedOutput)
}

pub(crate) fn structure_bytes<T>(count: u32, structure: BuildStructure) -> Result<u64, BuildError> {
    u64::from(count)
        .checked_mul(
            u64::try_from(size_of::<T>())
                .map_err(|_| BuildError::ArithmeticOverflow { structure })?,
        )
        .ok_or(BuildError::ArithmeticOverflow { structure })
}

fn add_retained<T>(total: u64, count: u32) -> Result<u64, BuildError> {
    total
        .checked_add(retained_bytes::<T>(count)?)
        .ok_or(BuildError::ArithmeticOverflow {
            structure: BuildStructure::RetainedOutput,
        })
}

/// 立即检查取消标志；已置位时返回 Cancelled。
pub(crate) fn check_cancelled(options: SharedNetworkBuildOptions<'_>) -> Result<(), BuildError> {
    if options
        .cancellation
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
    {
        Err(BuildError::Cancelled)
    } else {
        Ok(())
    }
}

/// 按序号的低位掩码周期性轮询取消标志，降低每步检查开销。
pub(crate) fn poll_cancelled(
    options: SharedNetworkBuildOptions<'_>,
    ordinal: u32,
) -> Result<(), BuildError> {
    if ordinal & CANCELLATION_POLL_MASK == 0 {
        check_cancelled(options)?;
    }
    Ok(())
}

fn validate_waiting_zone_interval(
    previous_release: Option<u32>,
    entry: u32,
    release: u32,
) -> Result<(), BuildError> {
    if entry >= release || previous_release.is_some_and(|previous| entry < previous) {
        return Err(BuildError::InputInvariant {
            structure: BuildStructure::ManeuverPath,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_OPTIONS: SharedNetworkBuildOptions<'static> = SharedNetworkBuildOptions::new(
        SpatialBuildOption::Omit,
        SharedNetworkBuildLimits::new(u64::MAX, u64::MAX),
    );

    #[test]
    fn builder_independently_rejects_a_borrowed_mark_on_a_registry_checked_row() {
        use laneflow_format::{FormatLimits, preflight_object_registry};
        use laneflow_static_contract::PortableObjectKind;
        use sha2::{Digest, Sha256};

        // 只做 registry 预检，绕开正式读取中的值检查，单独考验构建器。
        fn paths(bytes: &[u8]) -> (usize, laneflow_format::RegistryCheckedTableView<'_>) {
            let object = preflight_object_registry(
                bytes,
                PortableObjectKind::CanonicalArtifact,
                FormatLimits::HARD,
            )
            .unwrap();
            let section = object.sections().find(|s| s.kind() == 3).unwrap();
            let table = section.tables().find(|t| t.kind() == 7).unwrap();
            (section.byte_offset() as usize, table)
        }
        let mut bytes = include_bytes!(
            "../../laneflow-compiler/tests/fixtures/portable/lfca-full-spatial/expected.lfca"
        )
        .to_vec();
        let (base, table) = paths(&bytes);
        let row = table.row(0).unwrap();
        read_declaration(row, &mut Declarations::Ordinary).unwrap();
        let mark = row.field_by_tag(11).unwrap().value_bytes();
        let mark_index = mark.as_ptr().addr() - bytes.as_ptr().addr();
        let old = table.chunk_digest(0).unwrap();
        let digest_index = bytes.windows(32).position(|w| w == old.as_bytes()).unwrap();
        let start = base + table.chunk_byte_offset(0).unwrap() as usize;
        let end = start + table.chunk_exact_byte_length(0).unwrap() as usize;
        bytes[mark_index] = 1;
        let digest = Sha256::digest(&bytes[start..end]);
        bytes[digest_index..digest_index + 32].copy_from_slice(&digest);
        let (_, table) = paths(&bytes);
        assert!(matches!(
            read_declaration(table.row(0).unwrap(), &mut Declarations::Ordinary),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates
            })
        ));
    }

    #[test]
    fn section_design_covers_both_lanes_beyond_handoff_edges_without_maneuvers() {
        let source = [0, 1, 2, 3].map(LaneEdgeOrdinal::from_raw);
        let target = [4, 5, 6].map(LaneEdgeOrdinal::from_raw);
        let upper = laneflow_static_contract::NetworkVehicleDesign::PASSENGER.default_vehicle;
        let validate = |lanes: &[_]| {
            validate_section_design(
                lanes,
                [Some(source.as_slice()), Some(target.as_slice())].into_iter(),
                |_| false,
                TEST_OPTIONS,
            )
        };
        validate(&[upper; 7]).unwrap();
        // 交接在源侧第三条和目标侧第二条。源侧后续边和目标侧前置边
        // 均不在登记路线中，任一维度不同都不能再用登记边代替核对。
        for index in [3, 4] {
            for different in [
                laneflow_static_contract::DesignVehicle {
                    width_mm: 1800,
                    ..upper
                },
                laneflow_static_contract::DesignVehicle {
                    front_mm: 3999,
                    ..upper
                },
                laneflow_static_contract::DesignVehicle {
                    rear_mm: 1499,
                    ..upper
                },
                laneflow_static_contract::DesignVehicle {
                    length_mm: 4999,
                    ..upper
                },
            ] {
                let mut lanes = [upper; 7];
                lanes[index] = different;
                assert_eq!(
                    validate(&lanes),
                    Err(BuildError::InputInvariant {
                        structure: BuildStructure::RelationClosure
                    })
                );
            }
        }
    }

    fn maximum_canonical_conflict_ring() -> Vec<CanonicalPointXZ> {
        let side = i32::try_from(MAX_CONFLICT_ZONE_REGION_RING_POINTS / 4).unwrap();
        let half = side / 2;
        let mut points = Vec::with_capacity(MAX_CONFLICT_ZONE_REGION_RING_POINTS as usize);
        points.extend((-half..half).map(|x| CanonicalPointXZ {
            x: x as f32,
            z: -half as f32,
        }));
        points.extend((-half..half).map(|z| CanonicalPointXZ {
            x: half as f32,
            z: z as f32,
        }));
        points.extend(((-half + 1)..=half).rev().map(|x| CanonicalPointXZ {
            x: x as f32,
            z: half as f32,
        }));
        points.extend(((-half + 1)..=half).rev().map(|z| CanonicalPointXZ {
            x: -half as f32,
            z: z as f32,
        }));
        points
    }

    #[test]
    fn conflict_ring_accepts_the_local_region_point_ceiling() {
        let points = maximum_canonical_conflict_ring();
        assert_eq!(points.len(), MAX_CONFLICT_ZONE_REGION_RING_POINTS as usize);
        validate_canonical_conflict_ring(&points, TEST_OPTIONS).unwrap();
    }

    #[test]
    fn conflict_ring_rejects_point_ceiling_plus_one_before_pair_work() {
        let points = vec![
            CanonicalPointXZ { x: 0.0, z: 0.0 };
            MAX_CONFLICT_ZONE_REGION_RING_POINTS as usize + 1
        ];
        assert!(matches!(
            validate_canonical_conflict_ring(&points, TEST_OPTIONS),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ConflictZoneRegion,
            })
        ));
    }

    #[test]
    fn all_six_contract_versions_must_be_supported() {
        let supported = StaticContractVersions::new(
            CANONICAL_ARTIFACT_FORMAT_VERSION,
            IDENTITY_ENCODING_VERSION,
            IDENTITY_REGISTRY_REVISION,
            NETWORK_REVISION_DERIVATION_VERSION,
            CONSTRAINT_CONTRACT_VERSION,
            STATIC_EXECUTION_CONTRACT_VERSION,
        );
        assert!(validate_supported_contract_versions(supported).is_ok());

        let unsupported = [
            StaticContractVersions::new(
                1,
                IDENTITY_ENCODING_VERSION,
                IDENTITY_REGISTRY_REVISION,
                NETWORK_REVISION_DERIVATION_VERSION,
                CONSTRAINT_CONTRACT_VERSION,
                STATIC_EXECUTION_CONTRACT_VERSION,
            ),
            StaticContractVersions::new(
                CANONICAL_ARTIFACT_FORMAT_VERSION,
                2,
                IDENTITY_REGISTRY_REVISION,
                NETWORK_REVISION_DERIVATION_VERSION,
                CONSTRAINT_CONTRACT_VERSION,
                STATIC_EXECUTION_CONTRACT_VERSION,
            ),
            StaticContractVersions::new(
                CANONICAL_ARTIFACT_FORMAT_VERSION,
                IDENTITY_ENCODING_VERSION,
                1,
                NETWORK_REVISION_DERIVATION_VERSION,
                CONSTRAINT_CONTRACT_VERSION,
                STATIC_EXECUTION_CONTRACT_VERSION,
            ),
            StaticContractVersions::new(
                CANONICAL_ARTIFACT_FORMAT_VERSION,
                IDENTITY_ENCODING_VERSION,
                IDENTITY_REGISTRY_REVISION,
                1,
                CONSTRAINT_CONTRACT_VERSION,
                STATIC_EXECUTION_CONTRACT_VERSION,
            ),
            StaticContractVersions::new(
                CANONICAL_ARTIFACT_FORMAT_VERSION,
                IDENTITY_ENCODING_VERSION,
                IDENTITY_REGISTRY_REVISION,
                NETWORK_REVISION_DERIVATION_VERSION,
                1,
                STATIC_EXECUTION_CONTRACT_VERSION,
            ),
            StaticContractVersions::new(
                CANONICAL_ARTIFACT_FORMAT_VERSION,
                IDENTITY_ENCODING_VERSION,
                IDENTITY_REGISTRY_REVISION,
                NETWORK_REVISION_DERIVATION_VERSION,
                CONSTRAINT_CONTRACT_VERSION,
                1,
            ),
        ];
        for contracts in unsupported {
            assert_eq!(
                validate_supported_contract_versions(contracts),
                Err(BuildError::ContractMismatch {
                    structure: BuildStructure::ContractVersions,
                })
            );
        }
    }

    fn maneuver_path_fixture(
        sequences: &[&[u32]],
    ) -> (Vec<ManeuverPathBuildEntry>, Vec<CandidateBuildEntry>) {
        let entry_gates = vec![false; sequences.len()];
        maneuver_path_fixture_with_entry_gates(sequences, &entry_gates)
    }

    fn maneuver_path_fixture_with_entry_gates(
        sequences: &[&[u32]],
        entry_gates: &[bool],
    ) -> (Vec<ManeuverPathBuildEntry>, Vec<CandidateBuildEntry>) {
        assert_eq!(sequences.len(), entry_gates.len());
        let mut paths = Vec::with_capacity(sequences.len());
        let mut candidates = Vec::new();
        for (path_index, sequence) in sequences.iter().enumerate() {
            assert!(sequence.len() >= 2);
            let start = u32::try_from(candidates.len()).expect("fixture candidate start");
            let path = u32::try_from(path_index).expect("fixture path ordinal");
            for (transition_index, pair) in sequence.windows(2).enumerate() {
                candidates.push(CandidateBuildEntry {
                    predecessor: pair[0],
                    candidate: ManeuverTransitionCandidate::new(
                        LaneEdgeOrdinal::from_raw(pair[1]),
                        ManeuverPathOrdinal::from_raw(path),
                        u32::try_from(transition_index).expect("fixture transition index"),
                        (entry_gates[path_index] && transition_index == 0)
                            .then_some(ManeuverGateOrdinal::from_raw(path)),
                    ),
                });
            }
            paths.push(ManeuverPathBuildEntry {
                movement: MovementOrdinal::from_raw(0),
                transition_range: RangeU32::new(
                    start,
                    u32::try_from(sequence.len() - 1).expect("fixture transition count"),
                ),
                waiting_zone_range: RangeU32::new(0, 0),
            });
        }
        (paths, candidates)
    }

    #[test]
    fn gate_stop_line_must_cover_transition_predecessor() {
        let gate = GateTopology {
            maneuver_path: 0,
            transition_index: 0,
            stop_line: 0,
        };
        let stop_lines = [StopLineTopology { lane_edge: 4 }];

        assert!(validate_gate_stop_line_edge(gate, &stop_lines, 4, 1).is_ok());
        assert!(matches!(
            validate_gate_stop_line_edge(gate, &stop_lines, 3, 1),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })
        ));
    }

    #[test]
    fn stop_line_gate_membership_must_round_trip() {
        let gates = [
            GateTopology {
                maneuver_path: 0,
                transition_index: 0,
                stop_line: 0,
            },
            GateTopology {
                maneuver_path: 0,
                transition_index: 1,
                stop_line: 1,
            },
        ];

        assert!(validate_stop_line_gate_owner(&gates, 0, 0, 2).is_ok());
        assert!(matches!(
            validate_stop_line_gate_owner(&gates, 1, 0, 2),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })
        ));
        assert!(matches!(
            validate_stop_line_gate_owner(&gates, 2, 0, 2),
            Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverCandidates,
                ordinal: 2,
                limit: 2,
            })
        ));
    }

    #[test]
    fn stop_line_membership_is_ordered_and_lane_owner_is_unique() {
        assert!(
            validate_strictly_increasing_member(None, 1, BuildStructure::ManeuverCandidates)
                .is_ok()
        );
        assert!(matches!(
            validate_strictly_increasing_member(Some(1), 1, BuildStructure::ManeuverCandidates,),
            Err(BuildError::NonCanonicalOrder {
                structure: BuildStructure::ManeuverCandidates,
                previous: 1,
                actual: 1,
            })
        ));
        assert!(matches!(
            validate_strictly_increasing_member(Some(2), 1, BuildStructure::ManeuverPath,),
            Err(BuildError::NonCanonicalOrder {
                structure: BuildStructure::ManeuverPath,
                previous: 2,
                actual: 1,
            })
        ));

        let mut lane_owners = [0_u8; 2];
        assert!(assign_unique_stop_line(&mut lane_owners, 0).is_ok());
        assert!(matches!(
            assign_unique_stop_line(&mut lane_owners, 0),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })
        ));
        assert!(matches!(
            assign_unique_stop_line(&mut lane_owners, 2),
            Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverCandidates,
                ordinal: 2,
                limit: 2,
            })
        ));
    }

    #[test]
    fn maneuver_path_edge_sequences_are_globally_unique() {
        let (unique_paths, unique_candidates) =
            maneuver_path_fixture(&[&[0, 1, 2], &[0, 1, 3], &[0, 1], &[4, 0, 1]]);
        assert!(
            validate_unique_maneuver_path_edge_sequences(
                &unique_paths,
                &unique_candidates,
                TEST_OPTIONS,
            )
            .is_ok()
        );

        let (duplicate_paths, duplicate_candidates) =
            maneuver_path_fixture(&[&[0, 1, 0], &[0, 1, 0]]);
        assert!(matches!(
            validate_unique_maneuver_path_edge_sequences(
                &duplicate_paths,
                &duplicate_candidates,
                TEST_OPTIONS,
            ),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })
        ));

        let mut large_sequences: Vec<Vec<u32>> =
            (0..257_u32).map(|edge| vec![edge, edge + 1]).collect();
        let large_refs: Vec<&[u32]> = large_sequences.iter().map(Vec::as_slice).collect();
        let (large_paths, large_candidates) = maneuver_path_fixture(&large_refs);
        assert!(
            validate_unique_maneuver_path_edge_sequences(
                &large_paths,
                &large_candidates,
                TEST_OPTIONS,
            )
            .is_ok()
        );

        large_sequences.push(vec![42, 43]);
        let duplicate_large_refs: Vec<&[u32]> = large_sequences.iter().map(Vec::as_slice).collect();
        let (duplicate_large_paths, duplicate_large_candidates) =
            maneuver_path_fixture(&duplicate_large_refs);
        assert!(matches!(
            validate_unique_maneuver_path_edge_sequences(
                &duplicate_large_paths,
                &duplicate_large_candidates,
                TEST_OPTIONS,
            ),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })
        ));
    }

    #[test]
    fn successor_and_predecessor_csr_honor_cancellation() {
        let cancellation = AtomicBool::new(true);
        let options = TEST_OPTIONS.with_cancellation(&cancellation);
        assert_eq!(
            build_successors(1, Vec::new(), options),
            Err(BuildError::Cancelled)
        );
        assert_eq!(
            build_predecessors(1, &[RangeU32::new(0, 0)], &[], options),
            Err(BuildError::Cancelled)
        );
    }

    #[test]
    fn entry_gated_lane_requires_candidate_gates_and_explicit_path_coverage() {
        let executable_pairs = [
            TransitionPair {
                predecessor: 0,
                successor: 1,
            },
            TransitionPair {
                predecessor: 0,
                successor: 2,
            },
        ];
        let stop_line_lane_owners = [ENTRY_GATED_STOP_LINE, 0, 0, 0, 0];
        let (covered_paths, covered_candidates) =
            maneuver_path_fixture_with_entry_gates(&[&[0, 1], &[0, 2]], &[true, true]);
        assert!(
            validate_entry_gate_coverage(
                &executable_pairs,
                &stop_line_lane_owners,
                &covered_paths,
                &covered_candidates,
                5,
                TEST_OPTIONS,
            )
            .is_ok()
        );

        let (ungated_paths, ungated_candidates) =
            maneuver_path_fixture_with_entry_gates(&[&[0, 1], &[0, 2]], &[true, false]);
        assert!(matches!(
            validate_entry_gate_coverage(
                &executable_pairs,
                &stop_line_lane_owners,
                &ungated_paths,
                &ungated_candidates,
                5,
                TEST_OPTIONS,
            ),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })
        ));

        let (missing_path, missing_path_candidates) =
            maneuver_path_fixture_with_entry_gates(&[&[0, 1]], &[true]);
        assert!(matches!(
            validate_entry_gate_coverage(
                &executable_pairs,
                &stop_line_lane_owners,
                &missing_path,
                &missing_path_candidates,
                5,
                TEST_OPTIONS,
            ),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })
        ));

        let (shared_entry_paths, shared_entry_candidates) =
            maneuver_path_fixture_with_entry_gates(&[&[0, 1, 3], &[0, 1, 4]], &[true, true]);
        assert!(matches!(
            validate_entry_gate_coverage(
                &executable_pairs[..1],
                &stop_line_lane_owners,
                &shared_entry_paths,
                &shared_entry_candidates,
                5,
                TEST_OPTIONS,
            ),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })
        ));
        assert!(
            validate_entry_gate_coverage(
                &[],
                &stop_line_lane_owners,
                &shared_entry_paths,
                &shared_entry_candidates,
                5,
                TEST_OPTIONS,
            )
            .is_ok()
        );

        let (later_predecessor_paths, mut later_predecessor_candidates) =
            maneuver_path_fixture_with_entry_gates(&[&[0, 1], &[2, 0, 3]], &[true, false]);
        assert!(matches!(
            validate_entry_gate_coverage(
                &executable_pairs[..1],
                &stop_line_lane_owners,
                &later_predecessor_paths,
                &later_predecessor_candidates,
                5,
                TEST_OPTIONS,
            ),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })
        ));
        let candidate = later_predecessor_candidates[2].candidate;
        later_predecessor_candidates[2].candidate = ManeuverTransitionCandidate::new(
            candidate.successor(),
            candidate.maneuver_path(),
            candidate.transition_index(),
            Some(ManeuverGateOrdinal::from_raw(1)),
        );
        assert!(
            validate_entry_gate_coverage(
                &executable_pairs[..1],
                &stop_line_lane_owners,
                &later_predecessor_paths,
                &later_predecessor_candidates,
                5,
                TEST_OPTIONS,
            )
            .is_ok()
        );

        let (path_only_ungated_paths, path_only_ungated_candidates) =
            maneuver_path_fixture_with_entry_gates(&[&[0, 1], &[0, 2]], &[true, false]);
        // 第一项模拟显式 successor，后两项模拟两条 path entry；0 -> 2 只来自 path。
        let combined_pairs = vec![
            executable_pairs[0],
            executable_pairs[0],
            executable_pairs[1],
        ];
        assert!(
            close_executable_transition_pairs(
                combined_pairs.clone(),
                1,
                &stop_line_lane_owners,
                &covered_paths,
                &covered_candidates,
                5,
                TEST_OPTIONS,
            )
            .is_ok()
        );
        assert!(matches!(
            close_executable_transition_pairs(
                combined_pairs,
                1,
                &stop_line_lane_owners,
                &path_only_ungated_paths,
                &path_only_ungated_candidates,
                5,
                TEST_OPTIONS,
            ),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverCandidates,
            })
        ));
    }

    #[test]
    fn waiting_zone_intervals_may_touch_but_not_overlap() {
        assert!(validate_waiting_zone_interval(None, 0, 3).is_ok());
        assert!(validate_waiting_zone_interval(Some(3), 3, 4).is_ok());
        assert!(matches!(
            validate_waiting_zone_interval(Some(3), 1, 4),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })
        ));
        assert!(matches!(
            validate_waiting_zone_interval(None, 2, 2),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })
        ));
    }

    #[test]
    fn executable_lane_connections_must_share_frame_and_close_endpoint_gap() {
        let frames = [
            CanonicalFrameOrdinal::from_raw(0),
            CanonicalFrameOrdinal::from_raw(0),
            CanonicalFrameOrdinal::from_raw(1),
        ];
        let endpoint = |x| LaneGeometryEndpoints {
            first: CanonicalPoint { x, y: 0.0, z: 0.0 },
            last: CanonicalPoint { x, y: 0.0, z: 0.0 },
        };

        assert!(
            validate_lane_geometry_pair(
                &frames,
                LaneEdgeOrdinal::from_raw(0),
                LaneEdgeOrdinal::from_raw(1),
                endpoint(0.0),
                endpoint(SPATIAL_JOIN_POSITION_TOLERANCE_METERS),
            )
            .is_ok()
        );
        assert_eq!(
            validate_lane_geometry_pair(
                &frames,
                LaneEdgeOrdinal::from_raw(0),
                LaneEdgeOrdinal::from_raw(2),
                endpoint(0.0),
                endpoint(0.0),
            ),
            Err(BuildError::SpatialFrameMismatch {
                predecessor: 0,
                successor: 2,
                predecessor_frame: 0,
                successor_frame: 1,
            })
        );
        let above_tolerance = f32::from_bits(SPATIAL_JOIN_POSITION_TOLERANCE_METERS.to_bits() + 1);
        assert_eq!(
            validate_lane_geometry_pair(
                &frames,
                LaneEdgeOrdinal::from_raw(0),
                LaneEdgeOrdinal::from_raw(1),
                endpoint(0.0),
                endpoint(above_tolerance),
            ),
            Err(BuildError::SpatialJoinGapMismatch {
                predecessor: 0,
                successor: 1,
                gap_meters: above_tolerance,
                tolerance_meters: SPATIAL_JOIN_POSITION_TOLERANCE_METERS,
            })
        );
    }

    #[test]
    fn lane_connections_reject_a_gap_just_above_the_tolerance() {
        // 与编译器 `spatial_join_distance_uses_the_canonical_f32_predicate` 使用同一组坐标。
        let frames = [CanonicalFrameOrdinal::from_raw(0); 2];
        let endpoint = |[x, y, z]: [f32; 3]| LaneGeometryEndpoints {
            first: CanonicalPoint { x, y, z },
            last: CanonicalPoint { x, y, z },
        };
        assert_eq!(
            validate_lane_geometry_pair(
                &frames,
                LaneEdgeOrdinal::from_raw(0),
                LaneEdgeOrdinal::from_raw(1),
                endpoint([0.0; 3]),
                endpoint([0x3b80_0072, 0x35b5_0544, 0x3b4c_8a1b].map(f32::from_bits)),
            ),
            Err(BuildError::SpatialJoinGapMismatch {
                predecessor: 0,
                successor: 1,
                gap_meters: f32::from_bits(0x3ba3_d70b),
                tolerance_meters: SPATIAL_JOIN_POSITION_TOLERANCE_METERS,
            })
        );
    }

    #[test]
    fn maneuver_path_owner_membership_is_exact() {
        let mut paths = [ManeuverPathBuildEntry::UNASSIGNED; 2];
        assign_maneuver_path_owner(&mut paths, 0, 1).expect("first owner assignment");
        assign_maneuver_path_owner(&mut paths, 1, 0).expect("second owner assignment");

        assert!(validate_maneuver_path_owner(paths[0], 1).is_ok());
        assert!(validate_maneuver_path_owner(paths[1], 0).is_ok());
        assert!(matches!(
            assign_maneuver_path_owner(&mut paths, 0, 0),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })
        ));
        assert!(matches!(
            validate_maneuver_path_owner(paths[0], 0),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })
        ));
        assert!(matches!(
            assign_maneuver_path_owner(&mut paths, 2, 0),
            Err(BuildError::ReferenceOutOfBounds {
                structure: BuildStructure::ManeuverPath,
                ordinal: 2,
                limit: 2,
            })
        ));
        assert!(matches!(
            validate_maneuver_path_owner(ManeuverPathBuildEntry::UNASSIGNED, 0),
            Err(BuildError::InputInvariant {
                structure: BuildStructure::ManeuverPath,
            })
        ));
    }

    #[test]
    fn dense_pair_sort_is_lexicographic_and_deduplicates() {
        let pairs = vec![
            TransitionPair {
                predecessor: 2,
                successor: 1,
            },
            TransitionPair {
                predecessor: 0,
                successor: 2,
            },
            TransitionPair {
                predecessor: 2,
                successor: 0,
            },
            TransitionPair {
                predecessor: 0,
                successor: 2,
            },
        ];

        let actual = radix_sort_transition_pairs(pairs, 3, TEST_OPTIONS).expect("dense pair sort");
        assert_eq!(
            actual,
            [
                TransitionPair {
                    predecessor: 0,
                    successor: 2,
                },
                TransitionPair {
                    predecessor: 2,
                    successor: 0,
                },
                TransitionPair {
                    predecessor: 2,
                    successor: 1,
                },
            ]
        );
    }

    #[test]
    fn transition_pair_deduplication_polls_in_bounded_batches() {
        let pairs = vec![
            TransitionPair {
                predecessor: 0,
                successor: 1,
            };
            2_048
        ];
        let mut last_polled = 0_u32;

        let result = deduplicate_sorted_transition_pairs_with_poll(pairs, |index| {
            last_polled = index;
            if index == 1_024 {
                Err(BuildError::Cancelled)
            } else {
                Ok(())
            }
        });

        assert_eq!(result, Err(BuildError::Cancelled));
        assert_eq!(last_polled, 1_024);
    }

    #[test]
    fn candidate_csr_groups_predecessors_and_preserves_path_order() {
        let candidate = |predecessor, successor, path, transition_index| CandidateBuildEntry {
            predecessor,
            candidate: ManeuverTransitionCandidate::new(
                LaneEdgeOrdinal::from_raw(successor),
                ManeuverPathOrdinal::from_raw(path),
                transition_index,
                None,
            ),
        };
        let entries = vec![
            candidate(2, 1, 0, 0),
            candidate(0, 2, 0, 1),
            candidate(2, 0, 1, 0),
        ];

        let (ranges, candidates) =
            build_maneuver_candidates(3, entries, TEST_OPTIONS).expect("candidate CSR");
        assert_eq!(ranges[0].slice(&candidates).len(), 1);
        assert!(ranges[1].slice(&candidates).is_empty());
        let predecessor_two = ranges[2].slice(&candidates);
        assert_eq!(predecessor_two.len(), 2);
        assert_eq!(predecessor_two[0].maneuver_path().raw(), 0);
        assert_eq!(predecessor_two[1].maneuver_path().raw(), 1);
    }

    #[test]
    fn retained_budget_counts_forward_identity_by_entity_rows() {
        let mut entity_counts = [0; ENTITY_KIND_COUNT];
        entity_counts[kind_index(EntityKind::Junction)] = 2;
        let base = u64::try_from(size_of::<SharedNetworkRevision>()).expect("root size");
        let one_id = u64::try_from(size_of::<StableId128>()).expect("stable ID size");
        let counts = BuildCounts {
            contracts: StaticContractVersions::new(0, 0, 0, 0, 0, 0),
            entity_counts: EntityCounts::new(entity_counts),
            entity_count_total: 2,
            identity_count: 0,
            topology_pair_capacity: 0,
            maneuver_path_edge_count: 0,
            maneuver_path_gate_count: 0,
            maneuver_path_waiting_zone_count: 0,
            maneuver_transition_count: 0,
            spatial_present: false,
            direction_profile: 0,
            lane_geometry_count: 0,
            lane_point_count: 0,
            lane_segment_count: 0,
            facility_geometry_count: 0,
            facility_point_count: 0,
            conflict_region_count: 0,
            conflict_region_point_count: 0,
            conflict_region_max_point_count: 0,
            conflict_passage_count: 0,
            diverging_branches: crate::diverging_branch::DivergingBranchCounts::default(),
            relation_payloads: crate::relations::RelationPayloads::default(),
        };
        let options = SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(base + one_id, u64::MAX),
        );

        assert!(matches!(
            check_retained_budget(counts, 0, options),
            Err(BuildError::BudgetExceeded {
                structure: BuildStructure::RetainedOutput,
                ..
            })
        ));
    }

    #[test]
    fn scratch_budget_counts_live_stop_line_bitmap_during_pair_sort() {
        let lane_count = 1_024;
        let pair_count = 4_096;
        let mut entity_counts = [0; ENTITY_KIND_COUNT];
        entity_counts[kind_index(EntityKind::LaneEdge)] = lane_count;
        entity_counts[kind_index(EntityKind::StopLine)] = 1;
        let counts = BuildCounts {
            contracts: StaticContractVersions::new(0, 0, 0, 0, 0, 0),
            entity_counts: EntityCounts::new(entity_counts),
            entity_count_total: lane_count + 1,
            identity_count: 0,
            topology_pair_capacity: pair_count,
            maneuver_path_edge_count: 0,
            maneuver_path_gate_count: 0,
            maneuver_path_waiting_zone_count: 0,
            maneuver_transition_count: 0,
            spatial_present: false,
            direction_profile: 0,
            lane_geometry_count: 0,
            lane_point_count: 0,
            lane_segment_count: 0,
            facility_geometry_count: 0,
            facility_point_count: 0,
            conflict_region_count: 0,
            conflict_region_point_count: 0,
            conflict_region_max_point_count: 0,
            conflict_passage_count: 0,
            diverging_branches: crate::diverging_branch::DivergingBranchCounts::default(),
            relation_payloads: crate::relations::RelationPayloads::default(),
        };
        let options = SharedNetworkBuildOptions::new(
            SpatialBuildOption::RetainAvailable,
            SharedNetworkBuildLimits::new(u64::MAX, 0),
        );
        let topology_pairs =
            structure_bytes::<TransitionPair>(pair_count, BuildStructure::BuilderScratch)
                .expect("topology pair bytes");
        let dense_cursors = structure_bytes::<u32>(lane_count, BuildStructure::BuilderScratch)
            .expect("dense cursor bytes");
        let stop_line_lane_owners =
            structure_bytes::<u8>(lane_count, BuildStructure::BuilderScratch)
                .expect("stop-line owner bytes");
        let expected = topology_pairs
            .checked_add(topology_pairs)
            .and_then(|bytes| bytes.checked_add(dense_cursors))
            .and_then(|bytes| bytes.checked_add(stop_line_lane_owners))
            .expect("scratch peak");

        assert!(matches!(
            check_scratch_budget(counts, options),
            Err(BuildError::BudgetExceeded {
                structure: BuildStructure::BuilderScratch,
                required,
                limit: 0,
            }) if required == expected
        ));
    }

    #[test]
    fn conflict_owner_scratch_budget_matches_two_live_u32_arrays() {
        let zone_count = 1_024;
        let mut entity_counts = [0; ENTITY_KIND_COUNT];
        entity_counts[kind_index(EntityKind::ConflictZone)] = zone_count;
        let counts = BuildCounts {
            contracts: StaticContractVersions::new(0, 0, 0, 0, 0, 0),
            entity_counts: EntityCounts::new(entity_counts),
            entity_count_total: zone_count,
            identity_count: 0,
            topology_pair_capacity: 0,
            maneuver_path_edge_count: 0,
            maneuver_path_gate_count: 0,
            maneuver_path_waiting_zone_count: 0,
            maneuver_transition_count: 0,
            spatial_present: false,
            direction_profile: 0,
            lane_geometry_count: 0,
            lane_point_count: 0,
            lane_segment_count: 0,
            facility_geometry_count: 0,
            facility_point_count: 0,
            conflict_region_count: 0,
            conflict_region_point_count: 0,
            conflict_region_max_point_count: 0,
            conflict_passage_count: 0,
            diverging_branches: crate::diverging_branch::DivergingBranchCounts::default(),
            relation_payloads: crate::relations::RelationPayloads::default(),
        };
        let expected = structure_bytes::<u32>(zone_count, BuildStructure::BuilderScratch)
            .expect("conflict owner bytes")
            .checked_mul(2)
            .expect("conflict scratch peak");
        let accepted = SharedNetworkBuildOptions::new(
            SpatialBuildOption::RetainAvailable,
            SharedNetworkBuildLimits::new(u64::MAX, expected),
        );
        let rejected = SharedNetworkBuildOptions::new(
            SpatialBuildOption::RetainAvailable,
            SharedNetworkBuildLimits::new(u64::MAX, expected - 1),
        );

        assert_eq!(check_scratch_budget(counts, accepted), Ok(()));
        assert!(matches!(
            check_scratch_budget(counts, rejected),
            Err(BuildError::BudgetExceeded {
                structure: BuildStructure::BuilderScratch,
                required,
                limit,
            }) if required == expected && limit == expected - 1
        ));
    }
}
