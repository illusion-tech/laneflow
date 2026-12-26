#[cfg(test)]
use super::STAGING_RESERVATIONS_BEFORE_FAILURE;
use crate::admin::migration_journal::VehicleDelta;
use crate::kernel::state::WorldState;
use crate::kernel::tables::compile_route;
use crate::{
    CutoverError, ManeuverTraversalPhase, ManeuverTraversalState, RouteHandle, VehicleHandle,
    VehicleState, VehicleStatus, WaitingMembership,
};
use laneflow_static_contract::{
    ConflictZoneOrdinal, EntityKind, EntityKindMarker, LaneEdgeOrdinal, ManeuverGateOrdinal,
    ManeuverPathOrdinal, Ordinal, OrdinalKind, ParkingFacilityOrdinal, ParkingSpaceOrdinal,
    ParticipantClassOrdinal, ParticipantStreamOrdinal, VehicleProfileOrdinal, WaitingZoneOrdinal,
};
use laneflow_static_network::{SharedIdentityIndex, SharedNetworkRevision};

/// 切换暂存预留：分配失败统一收敛到 [`CutoverError::StagingAllocFailed`]，
/// 由 Prepare 在关闭日志后返回，旧世界保持可用。
pub(super) fn try_reserve_staging_exact<T>(
    values: &mut Vec<T>,
    capacity: usize,
) -> Result<(), CutoverError> {
    if capacity == 0 {
        return Ok(());
    }
    #[cfg(test)]
    {
        let fail = STAGING_RESERVATIONS_BEFORE_FAILURE.with(|remaining| match remaining.get() {
            Some(0) => true,
            Some(value) => {
                remaining.set(Some(value - 1));
                false
            }
            None => false,
        });
        if fail {
            return Err(CutoverError::StagingAllocFailed);
        }
    }
    values
        .try_reserve_exact(capacity)
        .map_err(|_| CutoverError::StagingAllocFailed)
}

pub(super) fn try_staging_vec<T>(capacity: usize) -> Result<Vec<T>, CutoverError> {
    let mut values = Vec::new();
    try_reserve_staging_exact(&mut values, capacity)?;
    Ok(values)
}

pub(super) fn try_staging_slice<T: Default + Clone>(
    capacity: usize,
) -> Result<Box<[T]>, CutoverError> {
    let mut values = try_staging_vec(capacity)?;
    values.resize(capacity, T::default());
    Ok(values.into_boxed_slice())
}

/// base→target 稳定引用重绑表：按实体种类分列的稠密序数映射。
///
/// 构造自两侧 `SharedIdentityIndex`（切换合同 §2：base 侧来自活动聚合、
/// target 侧随候选；等价证明中共同复核稳定引用映射）。base 序数在 target
/// 无对应稳定引用时为 `None`——使用处即「引用不存在」失败关闭点。
pub(crate) struct CrossRevisionRebinding<'e> {
    pub(crate) handoff_sources: Option<(
        &'e laneflow_static_network::vehicle::HandoffSourceEvidence<'e>,
        &'e laneflow_static_network::vehicle::HandoffSourceEvidence<'e>,
    )>,
    pub(super) lane_edges: Vec<Option<LaneEdgeOrdinal>>,
    pub(super) parking_facilities: Vec<Option<ParkingFacilityOrdinal>>,
    pub(super) parking_spaces: Vec<Option<ParkingSpaceOrdinal>>,
    pub(super) vehicle_profiles: Vec<Option<VehicleProfileOrdinal>>,
    pub(super) participant_classes: Vec<Option<ParticipantClassOrdinal>>,
    pub(super) maneuver_paths: Vec<Option<ManeuverPathOrdinal>>,
    pub(super) maneuver_gates: Vec<Option<ManeuverGateOrdinal>>,
    pub(super) waiting_zones: Vec<Option<WaitingZoneOrdinal>>,
    pub(super) participant_streams: Vec<Option<ParticipantStreamOrdinal>>,
    pub(super) conflict_zones: Vec<Option<ConflictZoneOrdinal>>,
}

pub(super) fn map_kind<K>(
    base: &SharedIdentityIndex,
    target: &SharedIdentityIndex,
    kind: EntityKind,
) -> Result<Vec<Option<Ordinal<K>>>, CutoverError>
where
    K: EntityKindMarker + OrdinalKind,
{
    let count = usize::try_from(base.entity_count(kind)).expect("entity count fits usize");
    let mut map = Vec::new();
    try_reserve_staging_exact(&mut map, count)?;
    for raw in 0..base.entity_count(kind) {
        let ordinal = Ordinal::<K>::from_raw(raw);
        let stable = base
            .stable_id(ordinal)
            .expect("dense identity table resolves in-bounds ordinal");
        map.push(target.ordinal(stable));
    }
    Ok(map)
}

impl CrossRevisionRebinding<'_> {
    /// 从机动入口到授权终点逐出现核对边身份与整条边长度，再核对最小跟车间隙和终点之后并入声明的
    /// 间距段。重复边仍保留各自的位置。`plan` 是目标修订中的声明计划，间距段按各修订自己的间距求。
    pub(crate) fn conflict_path_rebinds(
        &self,
        base: &SharedNetworkRevision,
        target_binding: &crate::kernel::state::WorldBindingState,
        target_route: &crate::kernel::tables::CompiledRoute,
        range: crate::ConflictPassageRange,
        profile: VehicleProfileOrdinal,
        plan: crate::kernel::world::ReservationDownstreamClaimPlan,
    ) -> bool {
        let target = &target_binding.revision;
        let end = plan.target();
        let Some(maneuver) = target_route
            .maneuvers
            .get(range.maneuver_occurrence_index() as usize)
        else {
            return false;
        };
        let Some(edges) = target_route
            .edges
            .get(maneuver.entry_route_edge_index as usize..=end.route_edge_index() as usize)
        else {
            return false;
        };
        if edges.is_empty() {
            return false;
        }
        let base_lengths = base.traffic().lane_lengths_millimetres();
        let target_lengths = target.traffic().lane_lengths_millimetres();
        let source_edge = |edge: LaneEdgeOrdinal| {
            target
                .identity()
                .stable_id(edge)
                .and_then(|stable| base.identity().ordinal(stable))
                .filter(|&source| self.lane_edge(source) == Some(edge))
        };
        if !edges.iter().all(|&edge| {
            source_edge(edge)
                .is_some_and(|source| base_lengths[source.index()] == target_lengths[edge.index()])
        }) {
            return false;
        }
        let gap = |revision: &SharedNetworkRevision, profile| {
            let profile = revision.traffic().relations().vehicle_profile(profile)?;
            Some(profile.min_gap_mm())
        };
        let Some(source_profile) = target
            .identity()
            .stable_id(profile)
            .and_then(|stable| base.identity().ordinal(stable))
        else {
            return false;
        };
        let Some(min_gap_mm) = gap(base, source_profile) else {
            return false;
        };
        if gap(target, profile) != Some(min_gap_mm) {
            return false;
        }
        let source_gap_mm = if plan.stacked() {
            crate::kernel::tick::stack_gap_mm(base, source_profile, target_binding.config)
        } else {
            Some(min_gap_mm)
        };
        let Some(source_gap_mm) = source_gap_mm else {
            return false;
        };
        let target_edge = |index: usize| target_route.edges.get(index).copied();
        let spans = |revision: &SharedNetworkRevision,
                     edge_at: &dyn Fn(usize) -> Option<LaneEdgeOrdinal>,
                     gap_mm: u32,
                     visit: &mut dyn FnMut((usize, u32))| {
            crate::kernel::conflict::visit_gap_span(
                revision.traffic(),
                target_route.handoff_windows(),
                edge_at,
                end,
                gap_mm,
                |index, span| visit((index, span.end_mm())),
            );
        };
        let source_at = |index: usize| target_edge(index).and_then(source_edge);
        let (mut unmatched, mut same) = (0_usize, true);
        spans(base, &source_at, source_gap_mm, &mut |_| unmatched += 1);
        spans(target, &target_edge, plan.gap_mm(), &mut |span| {
            let mut found = false;
            spans(base, &source_at, source_gap_mm, &mut |source| {
                found |= source == span;
            });
            same &= found;
            unmatched = unmatched.wrapping_sub(1);
        });
        same && unmatched == 0
    }

    pub(crate) fn compile_route_with_windows(
        &self,
        base: &SharedNetworkRevision,
        target: &SharedNetworkRevision,
        edges: &[LaneEdgeOrdinal],
        windows: &[(u32, laneflow_static_network::vehicle::HandoffBinding)],
        live_conflicts: u64,
        capacity: u64,
    ) -> Result<crate::kernel::tables::CompiledRoute, crate::RouteError> {
        if windows.is_empty() {
            return compile_route(target, edges, live_conflicts, capacity);
        }
        let (old_sources, new_sources) = self
            .handoff_sources
            .ok_or(crate::RouteError::InvalidHandoffWindow)?;
        let mut occurrences = Vec::new();
        occurrences
            .try_reserve_exact(windows.len())
            .map_err(|_| crate::RouteError::AllocationFailed)?;
        for &(source_index, binding) in windows {
            let rebound = target
                .rebind_handoff_window(base, binding, old_sources, new_sources)
                .map_err(|_| crate::RouteError::InvalidHandoffWindow)?
                .window();
            occurrences.push(crate::RouteHandoffOccurrence {
                revision: target.network_revision(),
                source_index,
                owner: rebound.owner,
                left_index: rebound.left_index,
                stations_mm: rebound.stations_mm,
            });
        }
        crate::kernel::tables::CompiledRoute::compile_handoffs(
            target,
            edges,
            &occurrences,
            live_conflicts,
            capacity,
        )
    }

    /// 从两侧身份索引构建重绑表；预留失败按切换暂存失败关闭。
    pub(crate) fn build(
        base: &SharedIdentityIndex,
        target: &SharedIdentityIndex,
    ) -> Result<Self, CutoverError> {
        Ok(Self {
            handoff_sources: None,
            lane_edges: map_kind(base, target, EntityKind::LaneEdge)?,
            parking_facilities: map_kind(base, target, EntityKind::ParkingFacility)?,
            parking_spaces: map_kind(base, target, EntityKind::ParkingSpace)?,
            vehicle_profiles: map_kind(base, target, EntityKind::VehicleProfile)?,
            participant_classes: map_kind(base, target, EntityKind::ParticipantClass)?,
            maneuver_paths: map_kind(base, target, EntityKind::ManeuverPath)?,
            maneuver_gates: map_kind(base, target, EntityKind::ManeuverGate)?,
            waiting_zones: map_kind(base, target, EntityKind::WaitingZone)?,
            participant_streams: map_kind(base, target, EntityKind::ParticipantStream)?,
            conflict_zones: map_kind(base, target, EntityKind::ConflictZone)?,
        })
    }

    /// 释放四张重绑表（失败结算时归还内存；结算后事务不可再消费）。
    pub(crate) fn release(&mut self) {
        self.handoff_sources = None;
        self.lane_edges = Vec::new();
        self.parking_facilities = Vec::new();
        self.parking_spaces = Vec::new();
        self.vehicle_profiles = Vec::new();
        self.participant_classes = Vec::new();
        self.maneuver_paths = Vec::new();
        self.maneuver_gates = Vec::new();
        self.waiting_zones = Vec::new();
        self.participant_streams = Vec::new();
        self.conflict_zones = Vec::new();
    }

    /// 车道边序数重绑；`None` = 引用不存在。
    #[must_use]
    pub(crate) fn lane_edge(&self, base: LaneEdgeOrdinal) -> Option<LaneEdgeOrdinal> {
        self.lane_edges.get(base.index()).copied().flatten()
    }

    /// 停车位序数重绑；`None` = 引用不存在。
    #[must_use]
    pub(crate) fn parking_space(&self, base: ParkingSpaceOrdinal) -> Option<ParkingSpaceOrdinal> {
        self.parking_spaces.get(base.index()).copied().flatten()
    }

    /// 停车设施序数重绑；`None` = 引用不存在。
    #[must_use]
    pub(crate) fn parking_facility(
        &self,
        base: ParkingFacilityOrdinal,
    ) -> Option<ParkingFacilityOrdinal> {
        self.parking_facilities.get(base.index()).copied().flatten()
    }

    /// 车辆 profile 序数重绑；`None` = 引用不存在。
    #[must_use]
    pub(crate) fn vehicle_profile(
        &self,
        base: VehicleProfileOrdinal,
    ) -> Option<VehicleProfileOrdinal> {
        self.vehicle_profiles.get(base.index()).copied().flatten()
    }

    /// 参与者类别序数重绑；`None` = 引用不存在。
    #[must_use]
    pub(crate) fn participant_class(
        &self,
        base: ParticipantClassOrdinal,
    ) -> Option<ParticipantClassOrdinal> {
        self.participant_classes
            .get(base.index())
            .copied()
            .flatten()
    }

    #[must_use]
    pub(crate) fn maneuver_path(&self, base: ManeuverPathOrdinal) -> Option<ManeuverPathOrdinal> {
        self.maneuver_paths.get(base.index()).copied().flatten()
    }

    #[must_use]
    pub(crate) fn maneuver_gate(&self, base: ManeuverGateOrdinal) -> Option<ManeuverGateOrdinal> {
        self.maneuver_gates.get(base.index()).copied().flatten()
    }

    #[must_use]
    pub(crate) fn waiting_zone(&self, base: WaitingZoneOrdinal) -> Option<WaitingZoneOrdinal> {
        self.waiting_zones.get(base.index()).copied().flatten()
    }

    #[must_use]
    pub(crate) fn participant_stream(
        &self,
        base: ParticipantStreamOrdinal,
    ) -> Option<ParticipantStreamOrdinal> {
        self.participant_streams
            .get(base.index())
            .copied()
            .flatten()
    }

    #[must_use]
    pub(crate) fn conflict_zone(&self, base: ConflictZoneOrdinal) -> Option<ConflictZoneOrdinal> {
        self.conflict_zones.get(base.index()).copied().flatten()
    }
}

pub(crate) fn vehicle_state_from_delta(
    base_revision: &SharedNetworkRevision,
    candidate: &WorldState,
    rebinding: &CrossRevisionRebinding,
    delta: &VehicleDelta,
) -> Result<VehicleState, CutoverError> {
    let invalid = || CutoverError::VehicleRevalidationFailed {
        vehicle: delta.slot,
    };
    let route = RouteHandle::new(delta.route_index, delta.route_generation);
    let compiled = candidate.compiled_route(route).ok_or_else(invalid)?;
    let mut traversal = None;
    if delta.traversal_present {
        let path = rebinding
            .maneuver_path(ManeuverPathOrdinal::from_raw(delta.maneuver_path))
            .ok_or_else(invalid)?;
        let gate = rebinding
            .maneuver_gate(ManeuverGateOrdinal::from_raw(delta.phase_gate))
            .ok_or_else(invalid)?;
        let anchor = candidate
            .resolve_maneuver_anchor(
                route,
                crate::kernel::world::ManeuverOccurrenceAnchor::EntryRouteEdgeIndex(
                    delta.maneuver_entry_route_edge_index,
                ),
                path,
                gate,
            )
            .ok_or_else(invalid)?;
        if delta.traversal_phase != 4
            && (delta.route_edge_index < anchor.entry_route_edge_index
                || delta.route_edge_index >= anchor.exit_route_edge_index)
        {
            return Err(invalid());
        }
        let phase_hop = anchor.gate_hop;
        let phase = match delta.traversal_phase {
            1 => Some(ManeuverTraversalPhase::PreGate {
                next_gate_hop: phase_hop,
            }),
            2 => Some(ManeuverTraversalPhase::Committed {
                last_crossed_gate_hop: phase_hop,
            }),
            3 => Some(ManeuverTraversalPhase::Waiting {
                release_gate_hop: phase_hop,
            }),
            // reservation 只属于 candidate ConflictArbiter；固定宽度 delta
            // 只重建 traversal 的 Gate 锚点，因此不会把 Clearing 误当成
            // “无 traversal”并触发 Waiting bootstrap。
            4 => Some(ManeuverTraversalPhase::Clearing {
                admission_gate_hop: phase_hop,
            }),
            _ => return Err(invalid()),
        };
        if let Some(phase) = phase {
            traversal = Some(ManeuverTraversalState {
                route,
                maneuver_occurrence_index: anchor.occurrence_index,
                phase,
            });
        }
    } else if delta.membership_present {
        return Err(invalid());
    }

    let mut membership = None;
    if delta.membership_present {
        let traversal = traversal.ok_or_else(invalid)?;
        let zone = rebinding
            .waiting_zone(WaitingZoneOrdinal::from_raw(delta.waiting_zone))
            .ok_or_else(invalid)?;
        let entry_gate = rebinding
            .maneuver_gate(ManeuverGateOrdinal::from_raw(delta.entry_gate))
            .ok_or_else(invalid)?;
        let release_gate = rebinding
            .maneuver_gate(ManeuverGateOrdinal::from_raw(delta.release_gate))
            .ok_or_else(invalid)?;
        let occurrence = compiled
            .waiting
            .iter()
            .find(|occurrence| {
                occurrence.maneuver_index == traversal.maneuver_occurrence_index
                    && occurrence.zone == zone
                    && compiled
                        .hop_gate
                        .get(occurrence.entry_hop as usize)
                        .copied()
                        .flatten()
                        == Some(entry_gate)
                    && compiled
                        .hop_gate
                        .get(occurrence.release_hop as usize)
                        .copied()
                        .flatten()
                        == Some(release_gate)
            })
            .ok_or_else(invalid)?;
        membership = Some(WaitingMembership {
            waiting_zone: zone,
            admission_sequence: delta.admission_sequence,
            release_hop: occurrence.release_hop,
        });
    }

    let mut state = VehicleState {
        handle: VehicleHandle::new(delta.slot, delta.generation),
        profile: rebinding
            .vehicle_profile(VehicleProfileOrdinal::from_raw(delta.profile))
            .ok_or(CutoverError::UnmappableVehicleProfile {
                base_profile: delta.profile,
            })?,
        class: rebinding
            .participant_class(ParticipantClassOrdinal::from_raw(delta.class))
            .ok_or(CutoverError::UnmappableParticipantClass {
                base_class: delta.class,
            })?,
        route,
        route_edge_index: delta.route_edge_index,
        progress_mm: delta.progress_mm,
        carry_um: delta.carry_um,
        speed_mm_s: delta.speed_mm_s,
        length_mm: delta.length_mm,
        status: delta.status,
        maneuver_traversal: traversal,
        waiting_membership: membership,
    };
    if state.status == VehicleStatus::Active && state.maneuver_traversal.is_none() {
        let bootstrap = candidate
            .derive_waiting_traversal_with_signals(state, false)
            .map_err(|_| invalid())?;
        if let Some(traversal) = bootstrap {
            if !matches!(traversal.phase, ManeuverTraversalPhase::PreGate { .. }) {
                return Err(invalid());
            }
            let path = compiled.maneuvers[traversal.maneuver_occurrence_index as usize].path;
            let stable_path = candidate
                .binding
                .revision
                .identity()
                .stable_id(path)
                .ok_or_else(invalid)?;
            let base_path = base_revision
                .identity()
                .ordinal(stable_path)
                .ok_or_else(invalid)?;
            if !base_revision
                .traffic()
                .maneuvers()
                .maneuver_path(base_path)
                .ok_or_else(invalid)?
                .waiting_zones()
                .is_empty()
            {
                return Err(invalid());
            }
            // 仅首次覆盖、尚未跨第一个 Gate 的零历史初始化；bootstrap 不生成 membership。
            state.maneuver_traversal = Some(traversal);
        }
    }
    if !candidate.restored_waiting_authority_valid(state) {
        return Err(invalid());
    }
    Ok(state)
}

pub(super) fn try_clone<T: Clone>(source: &[T]) -> Result<Vec<T>, CutoverError> {
    let mut clone = Vec::new();
    clone
        .try_reserve_exact(source.len())
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    clone.extend_from_slice(source);
    Ok(clone)
}

pub(super) fn waiting_occurrences_rebind(
    base: &crate::kernel::tables::CompiledRoute,
    target: &crate::kernel::tables::CompiledRoute,
    rebinding: &CrossRevisionRebinding,
) -> bool {
    base.waiting.iter().all(|occurrence| {
        let Some(base_maneuver) = base.maneuvers.get(occurrence.maneuver_index as usize) else {
            return false;
        };
        let Some(target_path) = rebinding.maneuver_path(base_maneuver.path) else {
            return false;
        };
        let Some(target_zone) = rebinding.waiting_zone(occurrence.zone) else {
            return false;
        };
        let Some(target_entry_gate) = base
            .hop_gate
            .get(occurrence.entry_hop as usize)
            .copied()
            .flatten()
            .and_then(|gate| rebinding.maneuver_gate(gate))
        else {
            return false;
        };
        let Some(target_release_gate) = base
            .hop_gate
            .get(occurrence.release_hop as usize)
            .copied()
            .flatten()
            .and_then(|gate| rebinding.maneuver_gate(gate))
        else {
            return false;
        };
        target.waiting.iter().any(|candidate| {
            candidate.entry_hop == occurrence.entry_hop
                && candidate.release_hop == occurrence.release_hop
                && candidate.zone == target_zone
                && target
                    .maneuvers
                    .get(candidate.maneuver_index as usize)
                    .is_some_and(|maneuver| maneuver.path == target_path)
                && target
                    .hop_gate
                    .get(candidate.entry_hop as usize)
                    .copied()
                    .flatten()
                    == Some(target_entry_gate)
                && target
                    .hop_gate
                    .get(candidate.release_hop as usize)
                    .copied()
                    .flatten()
                    == Some(target_release_gate)
        })
    })
}

pub(crate) fn revalidate_waiting_routes(
    base: &WorldState,
    target: &WorldState,
    rebinding: &CrossRevisionRebinding,
) -> Result<(), CutoverError> {
    if base.committed.routes.len() != target.committed.routes.len() {
        return Err(CutoverError::ReplayInconsistent);
    }
    for (base_slot, target_slot) in base.committed.routes.iter().zip(&target.committed.routes) {
        if base_slot.generation != target_slot.generation {
            return Err(CutoverError::ReplayInconsistent);
        }
        match (base_slot.compiled.as_ref(), target_slot.compiled.as_ref()) {
            (Some(base_route), Some(target_route))
                if waiting_occurrences_rebind(base_route, target_route, rebinding) => {}
            (None, None) => {}
            (Some(_), Some(_)) => return Err(CutoverError::WaitingRevalidationFailed),
            _ => return Err(CutoverError::ReplayInconsistent),
        }
    }
    Ok(())
}
