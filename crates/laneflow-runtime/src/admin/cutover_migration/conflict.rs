#[cfg(test)]
use super::CONFLICT_MIGRATION_CALLS;
use super::rebinding::{CrossRevisionRebinding, try_staging_slice, try_staging_vec};
use crate::kernel::conflict::RelativeDownstreamEnd;
use crate::kernel::state::WorldState;
use crate::{
    CutoverError, ManeuverTraversalPhase, ManeuverTraversalState, RouteHandle, VehicleStatus,
};
use laneflow_static_contract::ManeuverPathOrdinal;
use laneflow_static_network::{ConflictPathAnchor, SharedNetworkRevision};

pub(super) fn mapped_conflict_address(
    _source: &WorldState,
    target: &WorldState,
    rebinding: &CrossRevisionRebinding,
    source_address: crate::ConflictPassageAddress,
) -> Option<crate::ConflictPassageAddress> {
    let stream = rebinding.participant_stream(source_address.stream())?;
    let zone = rebinding.conflict_zone(source_address.zone())?;
    target.conflict_read().unique_address(zone, stream)
}

pub(super) fn conflict_anchor_rebinds(
    source: ConflictPathAnchor,
    target: ConflictPathAnchor,
    rebinding: &CrossRevisionRebinding,
) -> bool {
    match (source, target) {
        (ConflictPathAnchor::Gate(source), ConflictPathAnchor::Gate(target)) => {
            rebinding.maneuver_gate(source) == Some(target)
        }
        (ConflictPathAnchor::EdgeBoundary(source), ConflictPathAnchor::EdgeBoundary(target)) => {
            source == target
        }
        (
            ConflictPathAnchor::Interior {
                path_edge_index: source_index,
                progress_millimetres: source_progress,
            },
            ConflictPathAnchor::Interior {
                path_edge_index: target_index,
                progress_millimetres: target_progress,
            },
        ) => source_index == target_index && source_progress == target_progress,
        _ => false,
    }
}

pub(super) fn conflict_anchor_path_cursor(
    revision: &SharedNetworkRevision,
    path: ManeuverPathOrdinal,
    anchor: ConflictPathAnchor,
) -> Option<(usize, u32)> {
    let path_view = revision.traffic().maneuvers().maneuver_path(path)?;
    match anchor {
        ConflictPathAnchor::Gate(gate) => {
            let transition = revision
                .traffic()
                .relations()
                .maneuver_gate(gate)
                .filter(|gate| gate.path() == path)?
                .transition_index();
            let boundary = usize::try_from(transition).ok()?.checked_add(1)?;
            (boundary <= path_view.edges().len()).then_some((boundary, 0))
        }
        ConflictPathAnchor::EdgeBoundary(boundary) => {
            let boundary = usize::try_from(boundary).ok()?;
            (boundary <= path_view.edges().len()).then_some((boundary, 0))
        }
        ConflictPathAnchor::Interior {
            path_edge_index,
            progress_millimetres,
        } => {
            let index = usize::try_from(path_edge_index).ok()?;
            let edge = *path_view.edges().get(index)?;
            let length = *revision
                .traffic()
                .lane_lengths_millimetres()
                .get(edge.index())?;
            (progress_millimetres > 0 && progress_millimetres < length)
                .then_some((index, progress_millimetres))
        }
    }
}

pub(super) fn conflict_passage_physical_interval_continuous(
    source: &SharedNetworkRevision,
    target: &SharedNetworkRevision,
    source_path: ManeuverPathOrdinal,
    target_path: ManeuverPathOrdinal,
    source_passage: laneflow_static_network::ConflictPassage,
    target_passage: laneflow_static_network::ConflictPassage,
) -> bool {
    let Some(source_path_view) = source.traffic().maneuvers().maneuver_path(source_path) else {
        return false;
    };
    let Some(target_path_view) = target.traffic().maneuvers().maneuver_path(target_path) else {
        return false;
    };
    let Some(source_start) =
        conflict_anchor_path_cursor(source, source_path, source_passage.entry())
    else {
        return false;
    };
    let Some(source_end) = conflict_anchor_path_cursor(source, source_path, source_passage.exit())
    else {
        return false;
    };
    let Some(target_start) =
        conflict_anchor_path_cursor(target, target_path, target_passage.entry())
    else {
        return false;
    };
    let Some(target_end) = conflict_anchor_path_cursor(target, target_path, target_passage.exit())
    else {
        return false;
    };
    if source_start != target_start
        || source_end != target_end
        || source_start >= source_end
        || source_path_view.edges().len() != target_path_view.edges().len()
    {
        return false;
    }
    let source_lengths = source.traffic().lane_lengths_millimetres();
    let target_lengths = target.traffic().lane_lengths_millimetres();
    let last = if source_end.1 == 0 {
        source_end.0
    } else {
        source_end.0.saturating_add(1)
    };
    for index in source_start.0..last {
        let Some(source_edge) = source_path_view.edges().get(index).copied() else {
            return false;
        };
        let Some(target_edge) = target_path_view.edges().get(index).copied() else {
            return false;
        };
        let Some(source_length) = source_lengths.get(source_edge.index()).copied() else {
            return false;
        };
        let Some(target_length) = target_lengths.get(target_edge.index()).copied() else {
            return false;
        };
        let start = if index == source_start.0 {
            source_start.1
        } else {
            0
        };
        let source_end_mm = if index == source_end.0 && source_end.1 != 0 {
            source_end.1
        } else {
            source_length
        };
        let target_end_mm = if index == target_end.0 && target_end.1 != 0 {
            target_end.1
        } else {
            target_length
        };
        if start >= source_end_mm || start >= target_end_mm || source_end_mm != target_end_mm {
            return false;
        }
    }
    true
}

pub(crate) fn conflict_passage_semantics_continuous(
    source: &SharedNetworkRevision,
    target: &SharedNetworkRevision,
    rebinding: &CrossRevisionRebinding,
    source_address: crate::ConflictPassageAddress,
    target_address: crate::ConflictPassageAddress,
) -> bool {
    let Some(source_stream) = source
        .conflict()
        .participant_stream(source_address.stream())
    else {
        return false;
    };
    let Some(target_stream) = target
        .conflict()
        .participant_stream(target_address.stream())
    else {
        return false;
    };
    let Some(source_passage) = source_stream
        .passages()
        .get(source_address.passage_local_index() as usize)
        .copied()
    else {
        return false;
    };
    let Some(target_passage) = target_stream
        .passages()
        .get(target_address.passage_local_index() as usize)
        .copied()
    else {
        return false;
    };
    let Some(target_path) = rebinding.maneuver_path(source_stream.maneuver_path()) else {
        return false;
    };
    if target_stream.maneuver_path() != target_path
        || rebinding.maneuver_gate(source_passage.admission_gate())
            != Some(target_passage.admission_gate())
        || source.identity().stable_id(source_stream.junction())
            != target.identity().stable_id(target_stream.junction())
    {
        return false;
    }
    let Some(source_path) = source
        .traffic()
        .maneuvers()
        .maneuver_path(source_stream.maneuver_path())
    else {
        return false;
    };
    let Some(target_path_view) = target.traffic().maneuvers().maneuver_path(target_path) else {
        return false;
    };
    source_path.edges().len() == target_path_view.edges().len()
        && source_path
            .edges()
            .iter()
            .zip(target_path_view.edges())
            .all(|(source, target)| rebinding.lane_edge(*source) == Some(*target))
        && conflict_anchor_rebinds(source_passage.entry(), target_passage.entry(), rebinding)
        && conflict_anchor_rebinds(source_passage.exit(), target_passage.exit(), rebinding)
        && conflict_passage_physical_interval_continuous(
            source,
            target,
            source_stream.maneuver_path(),
            target_path,
            source_passage,
            target_passage,
        )
}

pub(super) fn mapped_conflict_occurrence(
    source: &WorldState,
    target: &WorldState,
    rebinding: &CrossRevisionRebinding,
    source_route: RouteHandle,
    target_route: RouteHandle,
    source_occurrence_index: u32,
) -> Option<(u32, crate::ConflictPassageAddress)> {
    let source_compiled = source.compiled_route(source_route)?;
    let target_compiled = target.compiled_route(target_route)?;
    let source_occurrence = *source_compiled
        .conflicts
        .get(source_occurrence_index as usize)?;
    let source_address = source_occurrence.address();
    let target_address = mapped_conflict_address(source, target, rebinding, source_address)?;
    if !conflict_passage_semantics_continuous(
        &source.binding.revision,
        &target.binding.revision,
        rebinding,
        source_address,
        target_address,
    ) {
        return None;
    }
    let source_maneuver = *source_compiled
        .maneuvers
        .get(source_occurrence.maneuver_index as usize)?;
    let target_path = rebinding.maneuver_path(source_maneuver.path)?;
    let mut target_maneuvers =
        target_compiled
            .maneuvers
            .iter()
            .enumerate()
            .filter(|(_, maneuver)| {
                maneuver.path == target_path
                    && maneuver.entry_route_edge_index == source_maneuver.entry_route_edge_index
            });
    let (target_maneuver_index, _) = target_maneuvers.next()?;
    if target_maneuvers.next().is_some() {
        return None;
    }
    let target_maneuver_index = u32::try_from(target_maneuver_index).ok()?;
    let mut matches = target_compiled
        .conflicts
        .iter()
        .enumerate()
        .filter(|(_, occurrence)| {
            occurrence.maneuver_index == target_maneuver_index
                && occurrence.address() == target_address
                && occurrence.entry == source_occurrence.entry
                && occurrence.clearance == source_occurrence.clearance
        });
    let (target_occurrence_index, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some((u32::try_from(target_occurrence_index).ok()?, target_address))
}

pub(super) fn cutover_route_position_um(
    world: &WorldState,
    route: RouteHandle,
    route_edge_index: u32,
    progress_mm: u32,
    carry_um: u16,
) -> Option<u128> {
    if carry_um >= 1_000 {
        return None;
    }
    let edges = world.route_edges(route)?;
    let index = usize::try_from(route_edge_index).ok()?;
    let edge = *edges.get(index)?;
    let lengths = world.binding.revision.traffic().lane_lengths_millimetres();
    if progress_mm > *lengths.get(edge.index())? {
        return None;
    }
    let prefix = edges[..index].iter().try_fold(0_u128, |sum, edge| {
        sum.checked_add(u128::from(*lengths.get(edge.index())?))
    })?;
    prefix
        .checked_add(u128::from(progress_mm))?
        .checked_mul(1_000)?
        .checked_add(u128::from(carry_um))
}

/// Prepare 已验证的 Conflict 静默点最终化计划。
#[derive(Debug, Default)]
pub(crate) struct ConflictCutoverFinalizationPlan {
    pub(super) floor_addresses: Vec<crate::ConflictPassageAddress>,
    pub(super) removed_history_ready_at_ms: Option<u64>,
}

/// 从完整来源正本重建候选 Conflict 状态。Prepare 返回新/不连续 cell 的
/// 精确地址与删除历史到期计划；静默提交只校验/最终化该计划，不再全量重迁移。
pub(crate) fn migrate_conflict_state(
    source: &WorldState,
    target: &mut WorldState,
    rebinding: &CrossRevisionRebinding,
    prepare_time_ms: u64,
) -> Result<ConflictCutoverFinalizationPlan, CutoverError> {
    #[cfg(test)]
    CONFLICT_MIGRATION_CALLS.with(|calls| calls.set(calls.get() + 1));
    if prepare_time_ms != source.committed.time_ms {
        return Err(CutoverError::ConflictRevalidationFailed);
    }
    let vehicle_capacity = usize::try_from(target.binding.config.vehicle_capacity())
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    let mut arbiter = crate::kernel::conflict::ConflictArbiter::install(
        &target.binding.revision,
        vehicle_capacity,
    )
    .map_err(|_| CutoverError::StagingAllocFailed)?;
    let mut eligibility =
        try_staging_slice::<Option<crate::ConflictEligibilityState>>(vehicle_capacity)?;
    let source_vehicle_capacity = usize::try_from(source.binding.config.vehicle_capacity())
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    let mut source_conflict_index = try_staging_slice::<
        Option<crate::kernel::conflict::CommittedConflictIndexEntry>,
    >(source_vehicle_capacity)?;
    let source_conflict_view = source
        .conflict_read()
        .persistence_view(&mut source_conflict_index)
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
    source
        .check_clearance_windows()
        .map_err(CutoverError::from_clearance_check)?;

    for handle in source.committed.live_order.iter().copied() {
        let source_state = source
            .vehicle_state(handle)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let target_state = target
            .vehicle_state(handle)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        if let Some(source_eligibility) = source
            .committed
            .conflict_eligibility
            .get(handle.index() as usize)
            .copied()
            .flatten()
        {
            if source_conflict_view.authority(handle).is_some()
                || target_state.status != VehicleStatus::Active
            {
                return Err(CutoverError::ConflictRevalidationFailed);
            }
            let source_locator = source_eligibility.locator();
            let target_locator = mapped_conflict_occurrence(
                source,
                target,
                rebinding,
                source_state.route,
                target_state.route,
                source_locator.conflict_occurrence_index(),
            )
            .and_then(|(target_occurrence, _)| {
                target.conflict_passage_occurrence_locator(target_state.route, target_occurrence)
            });
            eligibility[handle.index() as usize] = target_locator.and_then(|target_locator| {
                let migrated = crate::ConflictEligibilityState::update(
                    None,
                    target_locator,
                    true,
                    source_eligibility.first_eligible_tick(),
                )
                .expect("true predicate creates eligibility");
                target
                    .conflict_eligibility_authority_valid(&target_state, migrated)
                    .then_some(migrated)
            });
        }

        let Some(source_authority) = source_conflict_view.authority(handle) else {
            continue;
        };
        let source_reservation = source_authority.reservation;
        if target_state.status != VehicleStatus::Active
            || target_state.waiting_membership.is_some()
            || source_reservation.acquired_tick() > source.committed.tick_index
        {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let source_range = source_reservation.passage_range();
        let end = source_range
            .first_conflict_occurrence_index()
            .checked_add(source_range.passage_count())
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let mut target_occurrences: Vec<(u32, crate::ConflictPassageAddress)> =
            try_staging_vec(source_range.passage_count() as usize)?;
        for source_occurrence in source_range.first_conflict_occurrence_index()..end {
            target_occurrences.push(
                mapped_conflict_occurrence(
                    source,
                    target,
                    rebinding,
                    source_state.route,
                    target_state.route,
                    source_occurrence,
                )
                .ok_or(CutoverError::ConflictRevalidationFailed)?,
            );
        }
        target_occurrences.sort_unstable_by_key(|(index, _)| *index);
        let first_target_occurrence = target_occurrences
            .first()
            .map(|(index, _)| *index)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        if target_occurrences
            .iter()
            .enumerate()
            .any(|(offset, (index, _))| {
                first_target_occurrence.checked_add(offset as u32) != Some(*index)
            })
        {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let target_compiled = target
            .compiled_route(target_state.route)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let first_static = target_compiled
            .conflicts
            .get(first_target_occurrence as usize)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        if target_occurrences.iter().any(|(index, _)| {
            target_compiled
                .conflicts
                .get(*index as usize)
                .is_none_or(|occurrence| {
                    occurrence.maneuver_index != first_static.maneuver_index
                        || occurrence.admission_hop != first_static.admission_hop
                })
        }) {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let target_range = crate::ConflictPassageRange::new(
            target_state.route,
            first_static.maneuver_index,
            first_static.admission_hop,
            first_target_occurrence,
            u32::try_from(target_occurrences.len())
                .map_err(|_| CutoverError::ConflictRevalidationFailed)?,
        )
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let front_um = cutover_route_position_um(
            target,
            target_state.route,
            target_state.route_edge_index,
            target_state.progress_mm,
            target_state.carry_um,
        )
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let tail_um = i128::try_from(front_um)
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?
            - i128::from(target_state.length_mm) * 1_000;
        let mut cells = try_staging_vec(target_occurrences.len())?;
        for (target_occurrence, address) in &target_occurrences {
            let occurrence = target_compiled
                .conflicts
                .get(*target_occurrence as usize)
                .ok_or(CutoverError::ConflictRevalidationFailed)?;
            let entry_um = cutover_route_position_um(
                target,
                target_state.route,
                occurrence.entry.route_edge_index,
                occurrence.entry.progress_mm,
                0,
            )
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
            let clearance_um = cutover_route_position_um(
                target,
                target_state.route,
                occurrence.clearance.route_edge_index,
                occurrence.clearance.progress_mm,
                0,
            )
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
            let cleared = tail_um
                >= i128::try_from(clearance_um)
                    .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
            cells.push(crate::kernel::conflict::RestoredConflictCell {
                address: *address,
                occupant: front_um >= entry_um && !cleared,
                cleared,
            });
        }
        cells.sort_unstable_by_key(|cell| cell.address);

        let claim_count = source_reservation.downstream_claim_count() as usize;
        let source_downstream_plan = source
            .reservation_downstream_claim_plan_to(
                source_range,
                source_state,
                source_reservation.downstream_target(),
            )
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
        let mut source_downstream = try_staging_vec(claim_count)?;
        for claim in source_authority.downstream_claims() {
            if claim.follower_gap_mm != source_downstream_plan.gap_mm() {
                return Err(CutoverError::ConflictRevalidationFailed);
            }
            source_downstream.push(claim.interval);
        }
        let mut expected_source = try_staging_vec(source_downstream_plan.raw_interval_capacity())?;
        source
            .derive_reservation_downstream_claims_from_plan(
                source_downstream_plan,
                &mut expected_source,
            )
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
        if source_downstream != expected_source {
            return Err(CutoverError::ConflictRevalidationFailed);
        }

        let mut mapped_source = try_staging_vec(claim_count)?;
        for claim in source_authority.downstream_claims() {
            let target_edge = rebinding
                .lane_edge(claim.interval.edge())
                .ok_or(CutoverError::ConflictRevalidationFailed)?;
            if claim.interval.end_mm()
                > target.binding.revision.traffic().lane_lengths_millimetres()[target_edge.index()]
            {
                return Err(CutoverError::ConflictRevalidationFailed);
            }
            mapped_source.push(claim.interval.on_edge(target_edge));
        }
        mapped_source.sort_unstable();
        if mapped_source.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let target_downstream_plan = target
            .reservation_downstream_claim_plan_to(
                target_range,
                target_state,
                source_reservation.downstream_target(),
            )
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
        if !rebinding.conflict_path_rebinds(
            &source.binding.revision,
            &target.binding,
            target_compiled,
            target_range,
            target_state.profile,
            target_downstream_plan,
        ) {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let mut downstream = try_staging_vec(target_downstream_plan.raw_interval_capacity())?;
        target
            .derive_reservation_downstream_claims_from_plan(target_downstream_plan, &mut downstream)
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
        if downstream != mapped_source {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        arbiter
            .write()
            .restore_reservation(
                handle,
                crate::kernel::conflict::RestoredConflictReservation {
                    follower_gap_mm: target_downstream_plan.gap_mm(),
                    acquired_tick: source_reservation.acquired_tick(),
                    downstream_target: target_downstream_plan.target(),
                    passage_range: target_range,
                    cells: &cells,
                    downstream: &downstream,
                    // 义务原样带过，不按目标修订重算；车辆的路线出现下标不随修订改变。
                    duties: source_authority.duties,
                },
            )
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
    }

    let retention_ms = source
        .policy_gap_profiles()
        .iter()
        .chain(target.policy_gap_profiles())
        .map(|gap| gap.required_lag_ms())
        .max()
        .unwrap_or(0);
    let mut inherited_addresses: Vec<crate::ConflictPassageAddress> =
        try_staging_vec(source.conflict_read().cell_count())?;
    let mut removed_history_ready_at_ms = None;
    for (source_address, reference, live_reference) in source.conflict_read().migration_rows() {
        let target_address = mapped_conflict_address(source, target, rebinding, source_address);
        let continuous = target_address.is_some_and(|target_address| {
            conflict_passage_semantics_continuous(
                &source.binding.revision,
                &target.binding.revision,
                rebinding,
                source_address,
                target_address,
            )
        });
        if continuous {
            let target_address = target_address.expect("continuous locator has target address");
            inherited_addresses.push(target_address);
            if reference != crate::ConflictLagReference::NoHistory {
                arbiter
                    .write()
                    .restore_lag_reference(target_address, reference)
                    .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
            }
            continue;
        }
        if live_reference {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        // 同一 locator 仍存在但物理语义不连续时，目标 cell 按新 cell 在
        // T_commit 建立更保守的 CutoverFloor；只有真正从目标删除的 cell
        // 才需要证明旧 lag 已超过保留期。
        if target_address.is_some() {
            continue;
        }
        let reference_time = match reference {
            crate::ConflictLagReference::NoHistory => continue,
            crate::ConflictLagReference::ActualClear(time)
            | crate::ConflictLagReference::CutoverFloor(time) => time,
        };
        if reference_time > prepare_time_ms {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let ready_at = reference_time
            .checked_add(retention_ms)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        removed_history_ready_at_ms = Some(
            removed_history_ready_at_ms.map_or(ready_at, |current: u64| current.max(ready_at)),
        );
    }
    inherited_addresses.sort_unstable();
    inherited_addresses.dedup();
    let mut target_addresses = try_staging_vec(arbiter.read().cell_count())?;
    target_addresses.extend(arbiter.read().addresses());
    target_addresses.retain(|address| inherited_addresses.binary_search(address).is_err());
    for address in target_addresses.iter().copied() {
        arbiter
            .write()
            .restore_lag_reference(
                address,
                crate::ConflictLagReference::CutoverFloor(prepare_time_ms),
            )
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
    }

    (
        target.committed.conflict,
        target.derived.conflict,
        target.workspace.conflict,
    ) = arbiter.into_parts();
    target.committed.conflict_eligibility = eligibility.into_vec().into();
    target.normalize_conflict_eligibility();
    // 目标预约已含重绑后的机动出现和门。直接按预约恢复，无须为每辆在册车暂存窗口和通行状态。
    for reservation in source.conflict_read().committed_reservations() {
        let handle = reservation.owner();
        let range = target
            .conflict_read()
            .reservation(handle)
            .ok_or(CutoverError::ConflictRevalidationFailed)?
            .passage_range();
        let windows = target
            .project_clearance(
                handle,
                range,
                reservation.acquired_tick(),
                source.clearance_windows(handle),
            )
            .map_err(CutoverError::from_clearance_check)?;
        target
            .restore_clearance_windows(handle, windows)
            .map_err(CutoverError::from_clearance_check)?;
        let traversal = ManeuverTraversalState {
            route: range.route(),
            maneuver_occurrence_index: range.maneuver_occurrence_index(),
            phase: ManeuverTraversalPhase::Clearing {
                admission_gate_hop: range.admission_gate_hop(),
            },
        };
        target
            .committed
            .vehicles
            .slot_mut(handle.index() as usize)
            .state
            .as_mut()
            .ok_or(CutoverError::ConflictRevalidationFailed)?
            .maneuver_traversal = Some(traversal);
    }
    if !target.conflict_state_valid() {
        return Err(CutoverError::ConflictRevalidationFailed);
    }
    Ok(ConflictCutoverFinalizationPlan {
        floor_addresses: target_addresses,
        removed_history_ready_at_ms,
    })
}

/// 静默点只把 Prepare 已登记的新/不连续 cell 推迟到最终 `T_commit`。
/// 地址集合由目标共享静态路网决定，循环量与本次新增/不连续 cell 数成正比。
pub(crate) fn finalize_conflict_cutover_floors(
    target: &mut WorldState,
    plan: &ConflictCutoverFinalizationPlan,
    commit_time_ms: u64,
) -> Result<(), CutoverError> {
    if plan
        .removed_history_ready_at_ms
        .is_some_and(|ready_at| commit_time_ms < ready_at)
    {
        return Err(CutoverError::ConflictRevalidationFailed);
    }
    for address in plan.floor_addresses.iter().copied() {
        if !matches!(
            target.conflict_read().lag_reference(address),
            Some(crate::ConflictLagReference::CutoverFloor(_))
        ) {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        crate::kernel::conflict::ConflictWrite::new(
            &mut target.committed.conflict,
            &mut target.derived.conflict,
            &mut target.workspace.conflict,
        )
        .restore_lag_reference(
            address,
            crate::ConflictLagReference::CutoverFloor(commit_time_ms),
        )
        .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
    }
    Ok(())
}

/// 从来源世界和目标共享静态路网独立构造 digest 期望的 Conflict 语义。
/// 该路径不读取候选 arbiter/reservation 内容，用于发现候选重建偏差。
pub(crate) fn project_expected_conflict(
    source: &WorldState,
    target: &WorldState,
    rebinding: &CrossRevisionRebinding,
    captured: &mut crate::CapturedSnapshot,
    commit_time_ms: u64,
) -> Result<(), CutoverError> {
    let mut captured_index = 0_usize;
    for slot in &source.committed.vehicles {
        let Some(source_state) = slot.state.as_ref() else {
            continue;
        };
        let vehicle = captured
            .vehicles
            .get_mut(captured_index)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        captured_index += 1;
        let target_state = target
            .vehicle_state(source_state.handle)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;

        vehicle.conflict_eligibility = match source
            .committed
            .conflict_eligibility
            .get(source_state.handle.index() as usize)
            .copied()
            .flatten()
        {
            None => None,
            Some(eligibility) => {
                if source.conflict_reservation(source_state.handle).is_some()
                    || target_state.status != VehicleStatus::Active
                {
                    return Err(CutoverError::ConflictRevalidationFailed);
                }
                let mapped = mapped_conflict_occurrence(
                    source,
                    target,
                    rebinding,
                    source_state.route,
                    target_state.route,
                    eligibility.locator().conflict_occurrence_index(),
                )
                .and_then(|(target_occurrence_index, _)| {
                    target
                        .conflict_passage_occurrence_locator(
                            target_state.route,
                            target_occurrence_index,
                        )
                        .map(|locator| (target_occurrence_index, locator))
                });
                match mapped {
                    None => None,
                    Some((target_occurrence_index, locator)) => {
                        let migrated = crate::ConflictEligibilityState::update(
                            None,
                            locator,
                            true,
                            eligibility.first_eligible_tick(),
                        )
                        .expect("true predicate creates eligibility");
                        if !target.conflict_eligibility_authority_valid(&target_state, migrated) {
                            None
                        } else {
                            let compiled = target
                                .compiled_route(target_state.route)
                                .ok_or(CutoverError::ConflictRevalidationFailed)?;
                            let gate = compiled
                                .hop_gate
                                .get(locator.admission_gate_hop() as usize)
                                .copied()
                                .flatten()
                                .ok_or(CutoverError::ConflictRevalidationFailed)?;
                            let maneuver = compiled
                                .maneuvers
                                .get(locator.maneuver_occurrence_index() as usize)
                                .ok_or(CutoverError::ConflictRevalidationFailed)?;
                            let stable = locator.stable_locator();
                            Some(crate::admin::snapshot::CapturedConflictEligibility {
                                maneuver_occurrence_index: locator.maneuver_occurrence_index(),
                                maneuver_entry_route_edge_index: maneuver.entry_route_edge_index,
                                admission_gate: *target
                                    .binding
                                    .revision
                                    .identity()
                                    .stable_id(gate)
                                    .ok_or(CutoverError::ConflictRevalidationFailed)?
                                    .as_untyped(),
                                conflict_occurrence_index: target_occurrence_index,
                                passage: crate::admin::snapshot::CapturedConflictPassageLocator {
                                    participant_stream: *stable
                                        .participant_stream_stable_id()
                                        .as_untyped(),
                                    conflict_zone: *stable.conflict_zone_stable_id().as_untyped(),
                                },
                                first_eligible_tick: eligibility.first_eligible_tick(),
                            })
                        }
                    }
                }
            }
        };

        let Some(source_reservation) = source.conflict_reservation(source_state.handle) else {
            vehicle.conflict_reservation = None;
            continue;
        };
        let source_range = source_reservation.passage_range();
        let end = source_range
            .first_conflict_occurrence_index()
            .checked_add(source_range.passage_count())
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let mut target_occurrences = try_staging_vec(source_range.passage_count() as usize)?;
        for source_occurrence in source_range.first_conflict_occurrence_index()..end {
            target_occurrences.push(
                mapped_conflict_occurrence(
                    source,
                    target,
                    rebinding,
                    source_state.route,
                    target_state.route,
                    source_occurrence,
                )
                .ok_or(CutoverError::ConflictRevalidationFailed)?,
            );
        }
        target_occurrences.sort_unstable_by_key(|(index, _)| *index);
        let target_compiled = target
            .compiled_route(target_state.route)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let first = target_occurrences
            .first()
            .map(|(index, _)| *index)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let first_static = target_compiled
            .conflicts
            .get(first as usize)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let maneuver = target_compiled
            .maneuvers
            .get(first_static.maneuver_index as usize)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let gate = target_compiled
            .hop_gate
            .get(first_static.admission_hop as usize)
            .copied()
            .flatten()
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let gate_stable = *target
            .binding
            .revision
            .identity()
            .stable_id(gate)
            .ok_or(CutoverError::ConflictRevalidationFailed)?
            .as_untyped();
        let path_stable = *target
            .binding
            .revision
            .identity()
            .stable_id(maneuver.path)
            .ok_or(CutoverError::ConflictRevalidationFailed)?
            .as_untyped();
        let mut passages = try_staging_vec(target_occurrences.len())?;
        for (index, _) in target_occurrences {
            let occurrence = target_compiled
                .conflicts
                .get(index as usize)
                .ok_or(CutoverError::ConflictRevalidationFailed)?;
            let locator = target
                .conflict_passage_occurrence_locator(target_state.route, index)
                .ok_or(CutoverError::ConflictRevalidationFailed)?
                .stable_locator();
            passages.push(crate::admin::snapshot::CapturedConflictPassage {
                conflict_occurrence_index: index,
                passage: crate::admin::snapshot::CapturedConflictPassageLocator {
                    participant_stream: *locator.participant_stream_stable_id().as_untyped(),
                    conflict_zone: *locator.conflict_zone_stable_id().as_untyped(),
                },
                entry_route_edge_index: occurrence.entry.route_edge_index,
                entry_progress_mm: occurrence.entry.progress_mm,
                clearance_route_edge_index: occurrence.clearance.route_edge_index,
                clearance_progress_mm: occurrence.clearance.progress_mm,
            });
        }
        let existing = vehicle
            .conflict_reservation
            .as_mut()
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let target_range = crate::ConflictPassageRange::new(
            target_state.route,
            first_static.maneuver_index,
            first_static.admission_hop,
            first,
            u32::try_from(passages.len()).map_err(|_| CutoverError::ConflictRevalidationFailed)?,
        )
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let downstream_plan = target
            .reservation_downstream_claim_plan_to(
                target_range,
                target_state,
                source_reservation.downstream_target(),
            )
            .map_err(|_| CutoverError::ConflictRevalidationFailed)?;
        if !rebinding.conflict_path_rebinds(
            &source.binding.revision,
            &target.binding,
            target_compiled,
            target_range,
            target_state.profile,
            downstream_plan,
        ) {
            return Err(CutoverError::ConflictRevalidationFailed);
        }
        let windows = target
            .project_clearance(
                source_state.handle,
                target_range,
                source_reservation.acquired_tick(),
                source.clearance_windows(source_state.handle),
            )
            .map_err(CutoverError::from_clearance_check)?;
        existing.set_clearance_windows(windows)?;
        existing.maneuver_occurrence_index = first_static.maneuver_index;
        existing.maneuver_entry_route_edge_index = maneuver.entry_route_edge_index;
        existing.admission_gate = gate_stable;
        existing.passages = passages;
        existing.downstream_end = RelativeDownstreamEnd::from_point(
            maneuver.entry_route_edge_index,
            downstream_plan.target(),
        )
        .ok_or(CutoverError::ConflictRevalidationFailed)?;
        let traversal = vehicle
            .maneuver_traversal
            .as_mut()
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        traversal.maneuver_occurrence_index = first_static.maneuver_index;
        traversal.maneuver_path = path_stable;
        traversal.phase = crate::admin::snapshot::CapturedManeuverTraversalPhase::Clearing;
        traversal.phase_gate = gate_stable;
    }
    if captured_index != captured.vehicles.len() {
        return Err(CutoverError::ConflictRevalidationFailed);
    }

    let mut inherited: Vec<(crate::ConflictPassageAddress, crate::ConflictPassageAddress)> =
        try_staging_vec(source.conflict_read().cell_count())?;
    for source_address in source.conflict_read().addresses() {
        if let Some(target_address) =
            mapped_conflict_address(source, target, rebinding, source_address)
            && conflict_passage_semantics_continuous(
                &source.binding.revision,
                &target.binding.revision,
                rebinding,
                source_address,
                target_address,
            )
        {
            inherited.push((target_address, source_address));
        }
    }
    inherited.sort_unstable_by_key(|(target, _)| *target);
    let mut lag_states = try_staging_vec(target.conflict_read().cell_count())?;
    for target_address in target.conflict_read().addresses() {
        let reference = inherited
            .binary_search_by_key(&target_address, |(target, _)| *target)
            .ok()
            .and_then(|index| source.conflict_read().lag_reference(inherited[index].1))
            .unwrap_or(crate::ConflictLagReference::CutoverFloor(commit_time_ms));
        if reference == crate::ConflictLagReference::NoHistory {
            continue;
        }
        let locator = target
            .conflict_passage_locator(target_address)
            .ok_or(CutoverError::ConflictRevalidationFailed)?;
        lag_states.push(crate::admin::snapshot::CapturedConflictLagState {
            passage: crate::admin::snapshot::CapturedConflictPassageLocator {
                participant_stream: *locator.participant_stream_stable_id().as_untyped(),
                conflict_zone: *locator.conflict_zone_stable_id().as_untyped(),
            },
            reference,
        });
    }
    lag_states.sort_unstable_by_key(|state| {
        (
            state.passage.participant_stream,
            state.passage.conflict_zone,
        )
    });
    captured.conflict_lag_states = lag_states;
    Ok(())
}
