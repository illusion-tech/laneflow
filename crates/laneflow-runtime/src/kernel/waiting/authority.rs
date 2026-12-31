#[cfg(test)]
use super::*;
use laneflow_static_contract::WaitingZoneOrdinal;

use super::model::{
    ManeuverTraversalPhase, ManeuverTraversalState, WaitingBindingError, WaitingMembership,
    WaitingQueueEnds, WaitingQueueLink, WaitingZoneMember,
};
use super::{
    WaitingTraversalInput, first_gate_hop, front_at_hop_boundary, maneuver_index_at_hop,
    post_step_physical_rank, waiting_front_distance_mm, waiting_membership_cursor_valid,
};
use crate::{RouteHandle, VehicleHandle};

impl crate::kernel::state::WorldState {
    pub(crate) fn validate_waiting_parking_anchor(
        &self,
        route: RouteHandle,
        route_occurrence: u32,
    ) -> Result<(), WaitingBindingError> {
        self.read_view()
            .validate_waiting_parking_anchor(route, route_occurrence)
    }

    pub(crate) fn rebind_waiting_authority(
        &self,
        state: crate::VehicleState,
        new_route: RouteHandle,
        new_cursor: usize,
    ) -> Result<(Option<ManeuverTraversalState>, Option<WaitingMembership>), WaitingBindingError>
    {
        let Some(old_traversal) = state.maneuver_traversal else {
            if state.waiting_membership.is_some() {
                return Err(WaitingBindingError::AuthorityMismatch);
            }
            return self
                .validate_waiting_bootstrap(new_route, new_cursor, state.length_mm)
                .map(|traversal| (traversal, None));
        };
        let old_compiled = self
            .compiled_route(state.route)
            .ok_or(WaitingBindingError::InvalidRoute)?;
        let old_maneuver = old_compiled
            .maneuvers
            .get(old_traversal.maneuver_occurrence_index as usize)
            .ok_or(WaitingBindingError::AuthorityMismatch)?;
        let new_compiled = self
            .compiled_route(new_route)
            .ok_or(WaitingBindingError::InvalidRoute)?;
        let new_cursor_u32 =
            u32::try_from(new_cursor).map_err(|_| WaitingBindingError::InvalidRoute)?;
        let (new_maneuver_index, new_maneuver) = new_compiled
            .maneuvers
            .iter()
            .enumerate()
            .find(|(_, maneuver)| {
                maneuver.path == old_maneuver.path
                    && new_cursor_u32 >= maneuver.entry_route_edge_index
                    && new_cursor_u32 < maneuver.exit_route_edge_index
            })
            .ok_or(WaitingBindingError::AuthorityMismatch)?;

        let map_hop = |old_hop: u32| -> Result<u32, WaitingBindingError> {
            let gate = old_compiled
                .hop_gate
                .get(old_hop as usize)
                .copied()
                .flatten()
                .ok_or(WaitingBindingError::AuthorityMismatch)?;
            (new_maneuver.entry_route_edge_index..new_maneuver.exit_route_edge_index)
                .find(|hop| {
                    new_compiled.hop_gate.get(*hop as usize).copied().flatten() == Some(gate)
                })
                .ok_or(WaitingBindingError::AuthorityMismatch)
        };
        let phase = match old_traversal.phase {
            ManeuverTraversalPhase::PreGate { next_gate_hop } => {
                let mapped = map_hop(next_gate_hop)?;
                if new_cursor_u32 > mapped {
                    return Err(WaitingBindingError::AuthorityMismatch);
                }
                ManeuverTraversalPhase::PreGate {
                    next_gate_hop: mapped,
                }
            }
            ManeuverTraversalPhase::Committed {
                last_crossed_gate_hop,
            } => {
                let mapped = map_hop(last_crossed_gate_hop)?;
                if new_cursor_u32 <= mapped {
                    return Err(WaitingBindingError::AuthorityMismatch);
                }
                ManeuverTraversalPhase::Committed {
                    last_crossed_gate_hop: mapped,
                }
            }
            ManeuverTraversalPhase::Waiting { release_gate_hop } => {
                let mapped = map_hop(release_gate_hop)?;
                if new_cursor_u32 != mapped {
                    return Err(WaitingBindingError::AuthorityMismatch);
                }
                ManeuverTraversalPhase::Waiting {
                    release_gate_hop: mapped,
                }
            }
            ManeuverTraversalPhase::Clearing { .. } => {
                return Err(WaitingBindingError::AuthorityMismatch);
            }
        };
        let membership = match state.waiting_membership {
            None => None,
            Some(old_membership) => {
                let old_waiting = old_compiled
                    .waiting
                    .iter()
                    .find(|waiting| {
                        waiting.maneuver_index == old_traversal.maneuver_occurrence_index
                            && waiting.zone == old_membership.waiting_zone
                            && waiting.release_hop == old_membership.release_hop
                    })
                    .ok_or(WaitingBindingError::AuthorityMismatch)?;
                let new_waiting = new_compiled
                    .waiting
                    .iter()
                    .find(|waiting| {
                        waiting.maneuver_index as usize == new_maneuver_index
                            && waiting.zone == old_waiting.zone
                            && new_compiled
                                .hop_gate
                                .get(waiting.entry_hop as usize)
                                .copied()
                                .flatten()
                                == old_compiled
                                    .hop_gate
                                    .get(old_waiting.entry_hop as usize)
                                    .copied()
                                    .flatten()
                            && new_compiled
                                .hop_gate
                                .get(waiting.release_hop as usize)
                                .copied()
                                .flatten()
                                == old_compiled
                                    .hop_gate
                                    .get(old_waiting.release_hop as usize)
                                    .copied()
                                    .flatten()
                    })
                    .ok_or(WaitingBindingError::AuthorityMismatch)?;
                if !waiting_membership_cursor_valid(new_cursor_u32, new_waiting) {
                    return Err(WaitingBindingError::AuthorityMismatch);
                }
                Some(WaitingMembership {
                    waiting_zone: old_membership.waiting_zone,
                    admission_sequence: old_membership.admission_sequence,
                    release_hop: new_waiting.release_hop,
                })
            }
        };
        for waiting in &new_compiled.waiting {
            let is_held = membership.is_some_and(|member| {
                member.waiting_zone == waiting.zone
                    && member.release_hop == waiting.release_hop
                    && waiting.maneuver_index as usize == new_maneuver_index
            });
            if !is_held
                && new_cursor_u32 <= waiting.release_hop
                && state.length_mm > waiting.storage_length_mm
            {
                return Err(WaitingBindingError::VehicleTooLong);
            }
        }
        Ok((
            Some(ManeuverTraversalState {
                route: new_route,
                maneuver_occurrence_index: u32::try_from(new_maneuver_index)
                    .map_err(|_| WaitingBindingError::InvalidRoute)?,
                phase,
            }),
            membership,
        ))
    }

    #[cfg(test)]
    pub(crate) fn prepare_waiting_step(&mut self, delta_s: f32) -> Result<(), crate::StepError> {
        self.step_workspace().prepare_waiting_step(delta_s, None)
    }

    #[cfg(test)]
    pub(crate) fn finalize_waiting_step(
        &mut self,
        updates: &mut [(usize, crate::VehicleState)],
    ) -> Result<(), crate::StepError> {
        let mut columns = crate::kernel::motion_updates::MotionUpdates::from_states(
            updates,
            &self.committed.vehicles,
        );
        let result = self.step_workspace().finalize_waiting_step(&mut columns);
        for (index, update) in updates.iter_mut().enumerate() {
            *update = columns.get(index, &self.committed.vehicles);
        }
        result
    }

    #[cfg(test)]
    pub(crate) fn finalize_waiting_outputs(
        &mut self,
        updates: &[(usize, crate::VehicleState)],
        tick: u64,
    ) -> Result<(), crate::StepError> {
        let mut columns = crate::kernel::motion_updates::MotionUpdates::from_states(
            updates,
            &self.committed.vehicles,
        );
        let finalized =
            crate::kernel::conflict_tick::FinalizedRows::reference(&mut columns, &self.committed);
        self.step_workspace()
            .finalize_waiting_outputs(finalized, tick, None)
    }

    pub(crate) fn derive_waiting_traversal_with_signals(
        &self,
        state: crate::VehicleState,
        apply_current_signals: bool,
    ) -> Result<Option<ManeuverTraversalState>, crate::StepError> {
        self.read_view()
            .derive_waiting_traversal_with_signals(state, apply_current_signals)
    }

    /// 为没有既有 Waiting authority 的 Active 候选建立唯一可推导的初始状态。
    pub(crate) fn validate_waiting_bootstrap(
        &self,
        route: RouteHandle,
        cursor: usize,
        vehicle_length_mm: u32,
    ) -> Result<Option<ManeuverTraversalState>, WaitingBindingError> {
        let compiled = self
            .compiled_route(route)
            .ok_or(WaitingBindingError::InvalidRoute)?;
        let cursor_u32 = u32::try_from(cursor).map_err(|_| WaitingBindingError::InvalidRoute)?;

        for occurrence in &compiled.waiting {
            #[cfg(test)]
            count_waiting_lookup(0);
            if cursor_u32 <= occurrence.release_hop
                && vehicle_length_mm > occurrence.storage_length_mm
            {
                return Err(WaitingBindingError::VehicleTooLong);
            }
        }

        // 注册期已拒绝相交的机动半开区间；当前位置最多对应一个出现记录。
        let Some(maneuver_index) = maneuver_index_at_hop(compiled, cursor_u32) else {
            return Ok(None);
        };
        if compiled
            .waiting
            .binary_search_by_key(
                {
                    #[cfg(test)]
                    crate::kernel::route_query_research::note_search("waiting:1069");
                    &maneuver_index
                },
                |waiting| {
                    #[cfg(test)]
                    count_waiting_lookup(2);
                    waiting.maneuver_index as usize
                },
            )
            .is_err()
        {
            return Ok(None);
        }
        let maneuver = &compiled.maneuvers[maneuver_index];
        let first_gate_hop =
            first_gate_hop(compiled, maneuver).ok_or(WaitingBindingError::InvalidRoute)?;
        if cursor_u32 > first_gate_hop {
            return Err(WaitingBindingError::StatefulManeuverInterior);
        }
        Ok(Some(ManeuverTraversalState {
            route,
            maneuver_occurrence_index: u32::try_from(maneuver_index)
                .map_err(|_| WaitingBindingError::InvalidRoute)?,
            phase: ManeuverTraversalPhase::PreGate {
                next_gate_hop: first_gate_hop,
            },
        }))
    }

    pub(crate) fn waiting_state_valid(&self) -> bool {
        if self.committed.live_order.iter().any(|vehicle| {
            self.vehicle_state(*vehicle).is_some_and(|state| {
                self.conflict_reservation(*vehicle).is_some() && state.waiting_membership.is_some()
            })
        }) {
            return false;
        }
        let mut total = 0_usize;
        for zone_index in 0..self.committed.waiting_zones.len() {
            let zone = WaitingZoneOrdinal::from_raw(
                u32::try_from(zone_index).expect("waiting zone index fits u32"),
            );
            let Some(count) = self.waiting_zone_member_count(zone) else {
                return false;
            };
            total = match total.checked_add(count) {
                Some(value) if value <= self.committed.live_order.len() => value,
                _ => return false,
            };
        }
        self.waiting_semantic_member_count() == total
    }

    /// 稳态从已有 member batch 定位非空 zone，而非遍历静态表。队列和语义仍交叉
    /// 验证；未涉及的空 zone 保留历史 counter，由 restore/cutover 做全量验证。
    #[cfg(test)]
    pub(super) fn waiting_member_rows_valid(&self) -> bool {
        self.read_view().waiting_member_rows_valid()
    }

    /// 验证一个实际涉及的 zone；全量冷路径和稀疏热路径共享同一队列合同。
    fn waiting_zone_member_count(&self, zone: WaitingZoneOrdinal) -> Option<usize> {
        self.read_view().waiting_zone_member_count(zone)
    }

    fn waiting_semantic_member_count(&self) -> usize {
        self.read_view().waiting_semantic_member_count()
    }

    pub(crate) fn restored_waiting_authority_valid(&self, state: crate::VehicleState) -> bool {
        // phase 是产生该状态的 tick-start Gate 归因，不以恢复/新修订的当前信号改判历史。
        let clearing = matches!(
            state.maneuver_traversal,
            Some(ManeuverTraversalState {
                phase: ManeuverTraversalPhase::Clearing { .. },
                ..
            })
        );
        if clearing {
            // Clearing 的完整 owner/passages/downstream 由 Conflict 聚合校验；
            // Waiting 侧只证明它没有 membership。跨修订新增的 Waiting 覆盖不得
            // 把已经 crossing 的 Conflict owner 重新解释为 Waiting member；其物理
            // 占用由既有 downstream reservation 继续保护。
            return state.status == crate::VehicleStatus::Active
                && state.waiting_membership.is_none();
        } else {
            let Ok(mut expected) = self.derive_waiting_traversal_with_signals(state, false) else {
                return false;
            };
            if let Some(ManeuverTraversalState {
                phase: ManeuverTraversalPhase::Waiting { release_gate_hop },
                ..
            }) = state.maneuver_traversal
            {
                let Some(membership) = state.waiting_membership else {
                    return false;
                };
                let Some(compiled) = self.compiled_route(state.route) else {
                    return false;
                };
                if release_gate_hop != membership.release_hop
                    || state.carry_um != 0
                    || !front_at_hop_boundary(
                        compiled,
                        &state,
                        release_gate_hop,
                        self.binding.revision.traffic().lane_lengths_millimetres(),
                    )
                {
                    return false;
                }
                // #1272：成员到达释放边界后按耗尽上界逐拍衰减，快照时点可以
                // 携带正的残余速度；位置钉在边界与 carry 清零仍是硬不变量。
                let Some(traversal) = expected.as_mut() else {
                    return false;
                };
                if !matches!(traversal.phase, ManeuverTraversalPhase::Committed { .. }) {
                    return false;
                }
                traversal.phase = ManeuverTraversalPhase::Waiting { release_gate_hop };
            }
            if expected != state.maneuver_traversal {
                return false;
            }
        }
        let Some(compiled) = self.compiled_route(state.route) else {
            return false;
        };
        if state.status == crate::VehicleStatus::Active
            && compiled.waiting.iter().any(|occurrence| {
                state.route_edge_index <= occurrence.release_hop
                    && state.length_mm > occurrence.storage_length_mm
            })
        {
            return false;
        }
        let Some(membership) = state.waiting_membership else {
            // 目标修订可以新增区间，但不能让 Active cursor 在区间内凭空获得 storage。
            // Parked / Completed 的保留 cursor 不代表一次 Waiting 进入。
            let next = compiled.waiting.partition_point({
                #[cfg(test)]
                crate::kernel::route_query_research::note_search("waiting:1205");
                |occurrence| occurrence.release_hop < state.route_edge_index
            });
            return state.status != crate::VehicleStatus::Active
                || compiled.waiting.get(next).is_none_or(|occurrence| {
                    !waiting_membership_cursor_valid(state.route_edge_index, occurrence)
                });
        };
        let Some(traversal) = state.maneuver_traversal else {
            return false;
        };
        compiled.waiting.iter().any(|occurrence| {
            occurrence.maneuver_index == traversal.maneuver_occurrence_index
                && occurrence.zone == membership.waiting_zone
                && occurrence.release_hop == membership.release_hop
                && waiting_membership_cursor_valid(state.route_edge_index, occurrence)
                && state.length_mm <= occurrence.storage_length_mm
        })
    }

    pub(crate) fn waiting_snapshot_storage_valid(&self) -> bool {
        for (zone_index, queue) in self.derived.waiting_queue_ends.iter().copied().enumerate() {
            let mut used = 0_u64;
            let mut current = queue.head;
            let mut has_front = false;
            let mut previous_rank = None;
            let mut previous_length_mm = 0_u32;
            while let Some(vehicle) = current {
                let Some(vehicle_state) = self.vehicle_state(vehicle) else {
                    return false;
                };
                let Some(profile) = self.binding.profiles.get(vehicle_state.profile) else {
                    return false;
                };
                if has_front {
                    let Some(next) = used.checked_add(u64::from(profile.min_gap_mm())) else {
                        return false;
                    };
                    used = next;
                }
                let Some(next) = used.checked_add(u64::from(vehicle_state.length_mm)) else {
                    return false;
                };
                used = next;
                let Some(membership) = vehicle_state.waiting_membership else {
                    return false;
                };
                let Some(traversal) = vehicle_state.maneuver_traversal else {
                    return false;
                };
                let Some((compiled, occurrence)) = self
                    .compiled_route(vehicle_state.route)
                    .and_then(|compiled| {
                        compiled
                            .waiting
                            .iter()
                            .find(|occurrence| {
                                occurrence.maneuver_index == traversal.maneuver_occurrence_index
                                    && occurrence.zone == membership.waiting_zone
                                    && occurrence.release_hop == membership.release_hop
                            })
                            .map(|occurrence| (compiled, occurrence))
                    })
                else {
                    return false;
                };
                let Some(rank) =
                    post_step_physical_rank(compiled, &vehicle_state, occurrence.release_hop)
                else {
                    return false;
                };
                if previous_rank.is_some_and(|previous| previous >= rank) {
                    return false;
                }
                if let Some(front_rank) = previous_rank {
                    let Some(front_distance_mm) = waiting_front_distance_mm(front_rank, rank)
                    else {
                        return false;
                    };
                    let Some(required_distance_mm) =
                        u64::from(previous_length_mm).checked_add(u64::from(profile.min_gap_mm()))
                    else {
                        return false;
                    };
                    if front_distance_mm < required_distance_mm {
                        return false;
                    }
                }
                if used > u64::from(occurrence.storage_length_mm) {
                    return false;
                }
                previous_rank = Some(rank);
                previous_length_mm = vehicle_state.length_mm;
                has_front = true;
                current = self.derived.waiting_links[vehicle.index() as usize].next;
            }
            // R6-2：同一遍历交叉验证派生已占存储聚合（异常哨兵除外——
            // 哨兵本身是保守方向，等待重建恢复，不算失效）。
            match self.derived.waiting_occupied_storage_mm.get(zone_index) {
                Some(&u64::MAX) | None => {}
                Some(aggregate) if *aggregate == used => {}
                Some(_) => return false,
            }
        }
        true
    }

    pub(crate) fn rebuild_waiting_member_rows(&mut self) {
        self.committed_mut().rebuild_waiting_member_rows()
    }

    pub(crate) fn rebuild_waiting_aggregate_from_semantics(&mut self) -> bool {
        self.derived.waiting_member_rows.clear();
        for vehicle in self.committed.live_order.iter().copied() {
            let Some(state) = self.vehicle_state(vehicle) else {
                return false;
            };
            if let Some(membership) = state.waiting_membership {
                if self.derived.waiting_member_rows.len()
                    == self.derived.waiting_member_rows.capacity()
                {
                    return false;
                }
                self.derived.waiting_member_rows.push(WaitingZoneMember {
                    zone: membership.waiting_zone,
                    vehicle,
                    admission_sequence: membership.admission_sequence,
                    release_hop: membership.release_hop,
                });
            }
        }
        self.derived
            .waiting_member_rows
            .sort_unstable_by_key(|member| {
                (
                    member.zone.raw(),
                    member.admission_sequence,
                    member.vehicle.index(),
                    member.vehicle.generation(),
                )
            });
        if self.derived.waiting_member_rows.windows(2).any(|pair| {
            pair[0].zone == pair[1].zone && pair[0].admission_sequence == pair[1].admission_sequence
        }) {
            return false;
        }
        for state in &mut self.committed.waiting_zones {
            state.occupancy = 0;
        }
        self.derived
            .waiting_queue_ends
            .fill(WaitingQueueEnds::default());
        self.derived.waiting_links.fill(WaitingQueueLink::default());
        // R6-2：队列清零重放时聚合同步清零，随 append 恢复同口径累计。
        self.derived.waiting_occupied_storage_mm.fill(0);
        for index in 0..self.derived.waiting_member_rows.len() {
            let member = self.derived.waiting_member_rows[index];
            let Some(zone) = self.committed.waiting_zones.get(member.zone.index()) else {
                return false;
            };
            if member.admission_sequence >= zone.next_admission_sequence {
                return false;
            }
            self.append_waiting_member(
                member.vehicle,
                WaitingMembership {
                    waiting_zone: member.zone,
                    admission_sequence: member.admission_sequence,
                    release_hop: member.release_hop,
                },
            );
        }
        self.waiting_state_valid() && self.waiting_snapshot_storage_valid()
    }

    pub(crate) fn unlink_waiting_member(
        &mut self,
        vehicle: VehicleHandle,
        membership: WaitingMembership,
    ) {
        self.committed_mut()
            .unlink_waiting_member(vehicle, membership)
    }

    pub(crate) fn append_waiting_member(
        &mut self,
        vehicle: VehicleHandle,
        membership: WaitingMembership,
    ) {
        self.committed_mut()
            .append_waiting_member(vehicle, membership)
    }
}

impl<'a> crate::kernel::phase::StepReadView<'a> {
    pub(crate) fn validate_waiting_parking_anchor(
        self,
        route: RouteHandle,
        route_occurrence: u32,
    ) -> Result<(), WaitingBindingError> {
        let compiled = self
            .compiled_route(route)
            .ok_or(WaitingBindingError::InvalidRoute)?;
        let cursor = route_occurrence;
        if compiled
            .maneuvers
            .iter()
            .enumerate()
            .any(|(index, maneuver)| {
                cursor >= maneuver.entry_route_edge_index
                    && cursor < maneuver.exit_route_edge_index
                    && compiled
                        .waiting
                        .iter()
                        .any(|waiting| waiting.maneuver_index as usize == index)
            })
        {
            return Err(WaitingBindingError::ParkingConflict);
        }
        Ok(())
    }

    pub(crate) fn derive_waiting_traversal_with_signals(
        self,
        state: crate::VehicleState,
        apply_current_signals: bool,
    ) -> Result<Option<ManeuverTraversalState>, crate::StepError> {
        self.derive_waiting_traversal_input((&state).into(), apply_current_signals)
            .map_err(Into::into)
    }

    pub(crate) fn derive_waiting_traversal_input(
        self,
        state: WaitingTraversalInput,
        apply_current_signals: bool,
    ) -> Result<Option<ManeuverTraversalState>, crate::kernel::conflict_tick::GateInvariant> {
        if state.status != crate::VehicleStatus::Active {
            return Ok(None);
        }
        let compiled = self
            .compiled_route(state.route)
            .ok_or(crate::kernel::conflict_tick::GateInvariant::Waiting)?;
        if compiled.waiting.is_empty() {
            return Ok(None);
        }
        let cursor = state.position.route_edge_index;
        let Some(maneuver_index) = maneuver_index_at_hop(compiled, cursor) else {
            return Ok(None);
        };
        if compiled
            .waiting
            .binary_search_by_key(
                {
                    #[cfg(test)]
                    crate::kernel::route_query_research::note_search("waiting:1449");
                    &maneuver_index
                },
                |waiting| waiting.maneuver_index as usize,
            )
            .is_err()
        {
            return Ok(None);
        }
        let maneuver = &compiled.maneuvers[maneuver_index];
        let first_gate = first_gate_hop(compiled, maneuver)
            .ok_or(crate::kernel::conflict_tick::GateInvariant::Waiting)?;
        let gate_index = compiled.gate_hops.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("waiting:1457");
            |hop| *hop < cursor
        });
        let last_crossed = gate_index
            .checked_sub(1)
            .and_then(|index| compiled.gate_hops.get(index).copied())
            .filter(|hop| *hop >= maneuver.entry_route_edge_index);
        let next_gate = compiled
            .gate_hops
            .get(gate_index)
            .copied()
            .filter(|hop| *hop < maneuver.exit_route_edge_index);
        let phase = if let Some(membership) = state.waiting_membership {
            let release_gate = compiled
                .hop_gate
                .get(membership.release_hop as usize)
                .copied()
                .flatten()
                .ok_or(crate::kernel::conflict_tick::GateInvariant::Waiting)?;
            if front_at_hop_boundary(
                compiled,
                state.position,
                membership.release_hop,
                self.binding.revision.traffic().lane_lengths_millimetres(),
            ) && apply_current_signals
                && self.gate_is_restrictive(release_gate, state.profile)
            {
                ManeuverTraversalPhase::Waiting {
                    release_gate_hop: membership.release_hop,
                }
            } else if let Some(last_crossed) = last_crossed {
                ManeuverTraversalPhase::Committed {
                    last_crossed_gate_hop: last_crossed,
                }
            } else {
                ManeuverTraversalPhase::PreGate {
                    next_gate_hop: next_gate.unwrap_or(first_gate),
                }
            }
        } else if let Some(last_crossed) = last_crossed {
            ManeuverTraversalPhase::Committed {
                last_crossed_gate_hop: last_crossed,
            }
        } else {
            ManeuverTraversalPhase::PreGate {
                next_gate_hop: next_gate.unwrap_or(first_gate),
            }
        };
        Ok(Some(ManeuverTraversalState {
            route: state.route,
            maneuver_occurrence_index: u32::try_from(maneuver_index)
                .map_err(|_| crate::kernel::conflict_tick::GateInvariant::Waiting)?,
            phase,
        }))
    }

    /// 稳态从已有 member batch 定位非空 zone，而非遍历静态表。队列和语义仍交叉
    /// 验证；未涉及的空 zone 保留历史 counter，由 restore/cutover 做全量验证。
    pub(crate) fn waiting_member_rows_valid(self) -> bool {
        if self.derived.waiting_member_rows.windows(2).any(|pair| {
            (pair[0].zone.raw(), pair[0].admission_sequence)
                >= (pair[1].zone.raw(), pair[1].admission_sequence)
        }) {
            return false;
        }
        for members in self
            .derived
            .waiting_member_rows
            .chunk_by(|left, right| left.zone == right.zone)
        {
            if self.waiting_zone_member_count(members[0].zone) != Some(members.len()) {
                return false;
            }
            let mut current = self.derived.waiting_queue_ends[members[0].zone.index()].head;
            for member in members {
                if current != Some(member.vehicle)
                    || self
                        .vehicle_state(member.vehicle)
                        .and_then(|state| state.waiting_membership)
                        != Some(WaitingMembership {
                            waiting_zone: member.zone,
                            admission_sequence: member.admission_sequence,
                            release_hop: member.release_hop,
                        })
                {
                    return false;
                }
                current = self.derived.waiting_links[member.vehicle.index() as usize].next;
            }
        }
        self.waiting_semantic_member_count() == self.derived.waiting_member_rows.len()
    }

    /// 验证一个实际涉及的 zone；全量冷路径和稀疏热路径共享同一队列合同。
    pub(crate) fn waiting_zone_member_count(self, zone: WaitingZoneOrdinal) -> Option<usize> {
        #[cfg(test)]
        count_waiting_work(|counts| counts.checked_zones += 1);
        let state = self.committed.waiting_zones.get(zone.index())?;
        let queue = self.derived.waiting_queue_ends.get(zone.index())?;
        let view = self
            .binding
            .revision
            .traffic()
            .relations()
            .waiting_zone(zone)?;
        if state.occupancy > view.max_occupancy()
            || (state.occupancy == 0) != (queue.head.is_none() && queue.tail.is_none())
        {
            return None;
        }
        let mut previous = None;
        let mut current = queue.head;
        let mut count = 0_u32;
        let mut previous_sequence = None;
        while let Some(vehicle) = current {
            let membership = self.vehicle_state(vehicle)?.waiting_membership?;
            if membership.waiting_zone != zone
                || membership.admission_sequence >= state.next_admission_sequence
                || previous_sequence.is_some_and(|value| value >= membership.admission_sequence)
            {
                return None;
            }
            let link = self.derived.waiting_links.get(vehicle.index() as usize)?;
            if link.previous != previous {
                return None;
            }
            previous = Some(vehicle);
            previous_sequence = Some(membership.admission_sequence);
            current = link.next;
            count = count.checked_add(1)?;
            if count as usize > self.committed.live_order.len() {
                return None;
            }
        }
        (count == state.occupancy && previous == queue.tail).then_some(count as usize)
    }

    pub(crate) fn waiting_semantic_member_count(self) -> usize {
        self.committed
            .live_order
            .iter()
            .filter(|vehicle| {
                self.vehicle_state(**vehicle)
                    .is_some_and(|state| state.waiting_membership.is_some())
            })
            .count()
    }
}
