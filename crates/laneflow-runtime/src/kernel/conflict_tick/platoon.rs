use laneflow_static_network::BoundedDistance;

use super::decision::{ConflictCandidate, ConflictNoGrantReason};
use super::stacking::{Platoon, StackMember};
use super::{map_yield, no_grant_rank, reserve};
use crate::kernel::conflict::ClearingDuty;
use crate::kernel::diverging::Leader;
use crate::kernel::handoff::braking::{service_stop_distance_um, stop_from_cursor_mm};
use crate::kernel::handoff::execution::HandoffProtection;
use crate::kernel::phase::{StepReadView, StepWorkspace};
use crate::kernel::world::ReservationDownstreamClaimPlan;
use crate::{
    ConflictPassageAddress, ConflictPassageRange, GateCandidateKind, GatePolicyDecision, StepError,
    VehicleHandle, VehicleState,
};

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct PlatoonScratch {
    pub(super) owners: Vec<VehicleHandle>,
    pub(super) claims: Vec<crate::DownstreamInterval>,
    /// 候选和叠放序列的每一辆，由后向前。
    pub(super) members: Vec<StackMember>,
    /// 候选获准后，序列中各车对它的腾让义务。
    pub(super) duties: Vec<ClearingDuty>,
}

impl PlatoonScratch {
    #[cfg(any(test, feature = "execution-evidence"))]
    pub(super) fn retained_logical_bytes(&self) -> usize {
        self.owners.capacity() * size_of::<VehicleHandle>()
            + self.claims.capacity() * size_of::<crate::DownstreamInterval>()
            + self.members.capacity() * size_of::<StackMember>()
            + self.duties.capacity() * size_of::<ClearingDuty>()
    }
}

/// 直接前车，包括旁支前车。
fn direct_leader(read: StepReadView<'_>, state: VehicleState) -> Option<Leader> {
    read.nearest_leader(state.handle, read.body_of(&state)?, u32::MAX)
}

impl StepWorkspace<'_> {
    pub(super) fn platoon_admission_reason(
        &self,
        candidate: ConflictCandidate,
        cells: &[ConflictPassageAddress],
    ) -> Result<Option<ConflictNoGrantReason>, StepError> {
        let read = self.read_view();
        let state = self
            .vehicle_state(candidate.vehicle)
            .ok_or(StepError::ConflictInvariantViolation)?;
        if candidate.key.is_protected() {
            return Ok(None);
        }
        let policy = read
            .binding
            .policy_binding
            .policy(&read.binding.revision)
            .ok_or(StepError::ConflictInvariantViolation)?;
        let mut reason = None;
        for &cell in cells {
            let stream = policy
                .stream(cell.stream(), state.class)
                .ok_or(StepError::ConflictInvariantViolation)?;
            let (_, targets) = policy
                .yield_targets(cell.stream(), state.class, cell.passage_local_index())
                .ok_or(StepError::ConflictInvariantViolation)?;
            let Some(index) = stream.gap_profile_index() else {
                if !targets.is_empty() {
                    return Err(StepError::ConflictInvariantViolation);
                }
                continue;
            };
            let gap = read
                .binding
                .policy_binding
                .gaps()
                .get(index as usize)
                .ok_or(StepError::ConflictInvariantViolation)?;
            for target in targets {
                let address = ConflictPassageAddress::new(
                    cell.zone(),
                    target.stream(),
                    target.passage_local_index(),
                );
                let outcome = self
                    .conflict_read()
                    .platoon_yield_target(
                        state.handle,
                        address,
                        read.committed.time_ms,
                        gap.required_lead_ms(),
                    )
                    .ok_or(StepError::ConflictInvariantViolation)?;
                if let Some(next) = map_yield(outcome)
                    && reason.is_none_or(|prev| no_grant_rank(next) < no_grant_rank(prev))
                {
                    reason = Some(next);
                }
            }
        }
        Ok(reason)
    }

    /// 候选获准所需的声明计划。候选和叠放序列的每一辆由后向前写入 `members`。
    pub(super) fn candidate_storage(
        &self,
        candidate: ConflictCandidate,
        platoon: Option<Platoon<'_>>,
        members: &mut Vec<StackMember>,
    ) -> Result<Option<ReservationDownstreamClaimPlan>, StepError> {
        members.clear();
        let Some(range) = candidate.passage_range else {
            return Ok(None);
        };
        let read = self.read_view();
        let state = read
            .vehicle_state(candidate.vehicle)
            .ok_or(StepError::ConflictInvariantViolation)?;
        read.stacked_storage(state, range, platoon, |member| {
            reserve(members, 1)?;
            members.push(member);
            Ok(())
        })
    }

    /// 冲突区只被同一跟入链持有时，候选跟入所需的声明计划；声明写入 `scratch`。
    ///
    /// 成员身份在取得资源前再与账本逐项核验。
    pub(super) fn platoon_storage(
        &self,
        candidate: ConflictCandidate,
        cells: &[ConflictPassageAddress],
        scratch: &mut PlatoonScratch,
    ) -> Result<Option<ReservationDownstreamClaimPlan>, StepError> {
        scratch.owners.clear();
        scratch.claims.clear();
        let Some(plan) =
            self.candidate_storage(candidate, Some(self.platoon()), &mut scratch.members)?
        else {
            return Ok(None);
        };
        let chained = scratch.members.iter().filter(|member| member.chained);
        reserve(&mut scratch.owners, chained.clone().count())?;
        scratch
            .owners
            .extend(chained.map(|member| member.state.handle));
        scratch.owners.sort_unstable_by_key(|owner| owner.index());
        if !self.conflict_read().matches_platoon(&scratch.owners, cells) {
            return Ok(None);
        }
        reserve(&mut scratch.claims, plan.raw_interval_capacity())?;
        self.read_view()
            .derive_reservation_downstream_claims_from_plan(plan, &mut scratch.claims)
            .map_err(|_| StepError::ConflictInvariantViolation)?;
        Ok(Some(plan))
    }

    /// 仲裁中跟入链成员的授权，包括本拍此前的授予。
    pub(super) fn platoon(&self) -> Platoon<'_> {
        Platoon {
            conflict: self.conflict_read(),
            staged: super::StagedPassages {
                motion: &self.workspace.conflict_motion_by_vehicle,
                grants: &self.workspace.conflict_grants,
            },
        }
    }

    /// 换道保护是否会妨碍已获准的车辆清空冲突段，包括本拍刚授予的预约（联合设计 §6.6）。
    pub(in crate::kernel) fn handoff_blocks_clearance(
        &self,
        changer: VehicleHandle,
        protections: &[HandoffProtection],
    ) -> Result<bool, StepError> {
        let read = self.read_view();
        let ledger = self.conflict_read();
        let committed = ledger.committed_reservations().iter();
        let committed = committed.flat_map(|held| read.clearing_members(held));
        let granted = self.workspace.conflict_grants.iter().filter_map(|grant| {
            let (range, end) = grant.reservation?;
            Some(read.holder_member(grant.vehicle, range, end))
        });
        let obliged = ledger.staged_duties().iter();
        let obliged = obliged.map(|duty| read.obliged_member(duty));
        for member in committed.chain(granted).chain(obliged) {
            let invariant = StepError::ConflictInvariantViolation;
            let member = member.ok_or(invariant)?;
            if member.state.handle != changer
                && read
                    .protection_inside_gap(member, protections)
                    .ok_or(invariant)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 换道保护是否会把一辆尚未获准的来车拦在 Gate 前，而它已经不能用常规制动停在门前。
    ///
    /// 保护本身在门后更远处，因此只核对来车能否在保护前停住并不够。
    pub(in crate::kernel) fn handoff_cuts_off_approach(
        &self,
        changer: VehicleHandle,
        protections: &[HandoffProtection],
    ) -> Result<bool, StepError> {
        let invariant = StepError::ConflictInvariantViolation;
        let read = self.read_view();
        let conflict = self.conflict_read();
        for &handle in &self.committed.live_order {
            let state = read.vehicle_state(handle).ok_or(invariant)?;
            if handle == changer || state.status != crate::VehicleStatus::Active {
                continue;
            }
            let route = read.compiled_route(state.route).ok_or(invariant)?;
            let profile = read.binding.profiles.get(state.profile).ok_or(invariant)?;
            let stop_mm = stop_from_cursor_mm(
                service_stop_distance_um(
                    state.speed_mm_s,
                    read.binding.config.fixed_delta_time_ms(),
                    profile.comfort_decel(),
                    0,
                ),
                state.carry_um,
            );
            let cursor = if state.progress_mm == 0 && state.carry_um == 0 {
                state.route_edge_index.saturating_sub(1)
            } else {
                state.route_edge_index
            };
            let mut index = route
                .conflicts
                .partition_point(|entry| entry.admission_hop < cursor);
            while let Some(entry) = route.conflicts.get(index) {
                let hop = entry.admission_hop;
                let distance = crate::kernel::tables::distance_to_occurrence_start(
                    &route.occurrence_segments,
                    &route.occurrence_offsets,
                    &route.segment_totals,
                    state.route_edge_index as usize,
                    state.progress_mm,
                    hop as usize + 1,
                )
                .ok_or(invariant)?;
                let BoundedDistance::Finite(distance_mm) = distance else {
                    break;
                };
                if stop_mm.is_some_and(|stop| stop <= u64::from(distance_mm)) {
                    break;
                }
                if self.handoff_denies_gate(state, hop, changer, protections, conflict)? {
                    return Ok(true);
                }
                index += covered(route, hop).ok_or(invariant)?.len().max(1);
            }
        }
        Ok(false)
    }

    /// 尚未获准的车辆原本可以在 `hop` 处获准，是否因这些换道保护而不能。
    fn handoff_denies_gate(
        &self,
        state: VehicleState,
        hop: u32,
        changer: VehicleHandle,
        protections: &[HandoffProtection],
        conflict: crate::kernel::conflict::ConflictRead<'_>,
    ) -> Result<bool, StepError> {
        let invariant = StepError::ConflictInvariantViolation;
        let granted = |range: ConflictPassageRange| range.admission_gate_hop() == hop;
        if conflict
            .reservation(state.handle)
            .is_some_and(|held| granted(held.passage_range()))
            || self.workspace.conflict_grants.iter().any(|grant| {
                grant.vehicle == state.handle
                    && grant.reservation.is_some_and(|(range, _)| granted(range))
            })
        {
            return Ok(false);
        }
        let read = self.read_view();
        let route = read.compiled_route(state.route).ok_or(invariant)?;
        let occupied = covered(route, hop)
            .ok_or(invariant)?
            .iter()
            .any(|entry| conflict.cells_unavailable(state.handle, &[entry.address()]));
        let mut inside = false;
        let Some(plan) = read.approach_storage(state, hop, self.platoon(), occupied, |member| {
            inside |= member.state.handle != changer
                && read
                    .protection_inside_gap(member, protections)
                    .ok_or(super::ConflictInvariant)?;
            Ok(())
        })?
        else {
            return Ok(false);
        };
        let mut hit = Some(inside);
        read.visit_downstream_claims(plan, |claim| {
            if hit == Some(false) {
                hit = read.protections_hit_claim(changer, protections, plan.gap_mm(), claim);
            }
        })
        .map_err(|_| invariant)?;
        hit.ok_or(invariant)
    }
}

/// `route` 在 `hop` 处的 Gate 所覆盖的冲突通行段。
pub(in crate::kernel) fn covered(
    route: &crate::kernel::tables::CompiledRoute,
    hop: u32,
) -> Option<&[crate::kernel::tables::ConflictPassageOccurrence]> {
    let range = route.conflict_gate_ranges.get(hop as usize)?;
    route
        .conflicts
        .get(range.start as usize..range.start.checked_add(range.len)? as usize)
}

impl StepReadView<'_> {
    /// `state` 接近 `hop` 处的 Gate 时，是否已知拿不到所需的下游空间，因而须以这道门为停止目标。
    ///
    /// `occupied` 表示门后的冲突区已被占用，此时只能跟入。
    pub(in crate::kernel) fn conflict_storage_blocks_approach(
        self,
        state: VehicleState,
        hop: u32,
        conflict: crate::kernel::conflict::ConflictRead<'_>,
        occupied: bool,
        staged: super::StagedPassages<'_>,
    ) -> Result<bool, super::ConflictInvariant> {
        let invariant = super::ConflictInvariant;
        let route = self.compiled_route(state.route).ok_or(invariant)?;
        let mut inside = false;
        let platoon = Platoon { conflict, staged };
        let Some(plan) = self.approach_storage(state, hop, platoon, occupied, |member| {
            inside |= self.handoff_inside_gap(member).ok_or(invariant)?;
            Ok(())
        })?
        else {
            return Ok(true);
        };
        if inside {
            return Ok(true);
        }
        let occurrences = covered(route, hop).ok_or(invariant)?;
        let gap_mm = plan.gap_mm();
        let mut blocked = Some(false);
        self.visit_downstream_claims(plan, |claim| {
            if blocked != Some(false) {
                return;
            }
            blocked = if conflict.downstream_conflicts_except(claim, gap_mm, |car| {
                car == state.handle
                    || (occupied && conflict.holds_ordinary_occurrences(car, occurrences))
            }) {
                Some(true)
            } else {
                self.handoff_hits_claim(state.handle, gap_mm, claim)
            };
        })
        .map_err(|_| invariant)?;
        blocked.ok_or(invariant)
    }

    /// 接近 `hop` 的车辆在该处获准所需的声明计划；已知拿不到所需空间时为空。
    ///
    /// 冲突区空闲而中间还有其他车辆时，只看它自己的硬边界：前一辆获准时它能停在对方的车尾之后，因此也
    /// 能停在 Gate 前（联合设计 §6.11.1）。
    fn approach_storage(
        self,
        state: VehicleState,
        hop: u32,
        platoon: Platoon<'_>,
        occupied: bool,
        mut visit: impl FnMut(StackMember) -> Result<(), super::ConflictInvariant>,
    ) -> Result<Option<ReservationDownstreamClaimPlan>, super::ConflictInvariant> {
        let invariant = super::ConflictInvariant;
        if occupied
            && self.ordinary_platoon_truncation(state, hop, platoon.conflict)? != Some(false)
        {
            return Ok(None);
        }
        let route = self.compiled_route(state.route).ok_or(invariant)?;
        let rows = route
            .conflict_gate_ranges
            .get(hop as usize)
            .ok_or(invariant)?;
        let first = route.conflicts.get(rows.start as usize).ok_or(invariant)?;
        let range =
            ConflictPassageRange::new(state.route, first.maneuver_index, hop, rows.start, rows.len)
                .ok_or(invariant)?;
        if occupied {
            return self.stacked_storage(state, range, Some(platoon), visit);
        }
        if !self.follows_before_gate(state, hop)? {
            return self.stacked_storage(state, range, None, visit);
        }
        let Some(plan) = self.single_storage(state, range)? else {
            return Ok(None);
        };
        visit(StackMember::new(state, plan.target(), plan.gap_mm(), false))?;
        Ok(Some(plan))
    }

    /// 最近的前车是否还没有驶过 `hop` 处的 Gate。
    fn follows_before_gate(
        self,
        state: VehicleState,
        hop: u32,
    ) -> Result<bool, super::ConflictInvariant> {
        let invariant = super::ConflictInvariant;
        let BoundedDistance::Finite(gate_mm) = self.distance_to_gate(state, hop)? else {
            return Err(invariant);
        };
        let body = self.body_of(&state).ok_or(invariant)?;
        let Some(leader) = self.nearest_leader(state.handle, body, gate_mm) else {
            return Ok(false);
        };
        let leader_body = self
            .vehicle_state(leader.vehicle)
            .and_then(|state| self.body_of(&state))
            .ok_or(invariant)?;
        let room_mm = i64::from(gate_mm) - leader.gap_mm;
        let fits = leader_body.covered_mm().ok_or(invariant)? <= room_mm;
        // 旁支前车的车尾是投影位置，按整个车身计。
        if fits || leader.branch.is_some() {
            return Ok(fits);
        }
        // 前车从其他来路驶入、车尾还没有汇入时，车头比按整个车身推算的更近。
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let covered_mm = body
            .leader_covered_mm(leader_body, lengths)
            .ok_or(invariant)?;
        Ok(covered_mm <= room_mm)
    }

    /// 返回同键直接前车的跨流截断事实；空间证明及最终授予分别由调用方核验。
    pub(crate) fn ordinary_platoon_truncation(
        self,
        state: VehicleState,
        hop: u32,
        conflict: crate::kernel::conflict::ConflictRead<'_>,
    ) -> Result<Option<bool>, super::ConflictInvariant> {
        let route = self
            .compiled_route(state.route)
            .ok_or(super::ConflictInvariant)?;
        let occurrences = covered(route, hop).ok_or(super::ConflictInvariant)?;
        let Some(first) = occurrences.first() else {
            return Ok(None);
        };
        let Some(leader) = direct_leader(self, state) else {
            return Ok(None);
        };
        if !conflict.holds_ordinary_occurrences(leader.vehicle, occurrences) {
            return Ok(None);
        }
        // 借道 §6.1：车尾未到出口或本拍才获准的直接前车仍独占冲突区。
        // 先排除这种占用，再判断截断。空间试算仍逐辆核对整条跟入链。
        if self.binding.has_borrowed_turns() {
            let invariant = super::ConflictInvariant;
            let path = route
                .maneuvers
                .get(first.maneuver_index as usize)
                .ok_or(invariant)?
                .path;
            if self.binding.borrowed_steering(path).is_some() {
                let Some(held) = conflict.reservation(leader.vehicle) else {
                    return Ok(None);
                };
                let ahead = self.vehicle_state(leader.vehicle).ok_or(invariant)?;
                if !self
                    .borrowed_tail_at_exit(path, ahead, held.passage_range())
                    .ok_or(invariant)?
                {
                    return Ok(None);
                }
            }
        }
        self.platoon_truncated(state, hop, occurrences).map(Some)
    }

    fn platoon_truncated(
        self,
        state: VehicleState,
        hop: u32,
        occurrences: &[crate::kernel::tables::ConflictPassageOccurrence],
    ) -> Result<bool, super::ConflictInvariant> {
        let invariant = super::ConflictInvariant;
        if !self.stops_at_gate(state, hop)? {
            return Ok(false);
        }
        let first = occurrences.first().ok_or(invariant)?;
        let clock = self
            .committed
            .conflict_eligibility
            .get(state.handle.index() as usize)
            .copied()
            .flatten()
            .filter(|e| {
                e.locator().route() == state.route && e.locator().admission_gate_hop() == hop
            })
            .map(|e| e.first_eligible_tick());
        let Some(subject_rank) = self.platoon_priority(state, hop, occurrences, clock)? else {
            return Ok(false);
        };
        if self.committed.conflict_eligibility.is_empty() {
            return Ok(false);
        }
        // 已建立资格的车辆只能在其准入门的上游边尾或跨过侧零点，后一种的
        // 正长度车身仍覆盖上游边。反查竞争流的门，仅访问门所在物理边的占用桶。
        let topology = self.binding.revision.conflict();
        let relations = self.binding.revision.traffic().relations();
        for occurrence in occurrences {
            let zone = occurrence.zone;
            for &stream in topology
                .conflict_zone(zone)
                .ok_or(invariant)?
                .participant_streams()
            {
                if stream == first.stream {
                    continue;
                }
                let competing = topology.participant_stream(stream).ok_or(invariant)?;
                for passage in competing
                    .passages()
                    .iter()
                    .filter(|p| p.conflict_zone() == zone)
                {
                    let gate = relations
                        .maneuver_gate(passage.admission_gate())
                        .ok_or(invariant)?;
                    let edge = relations
                        .stop_line(gate.stop_line())
                        .ok_or(invariant)?
                        .edge();
                    for owner in self.derived.occupancy.edge_vehicles(edge.index()) {
                        let Some(eligibility) = self
                            .committed
                            .conflict_eligibility
                            .get(owner.index() as usize)
                            .copied()
                            .flatten()
                        else {
                            continue;
                        };
                        let locator = eligibility.locator();
                        if locator.address().stream() == first.stream {
                            continue;
                        }
                        let vehicle = self.vehicle_state(owner).ok_or(invariant)?;
                        let other_route = self.compiled_route(vehicle.route).ok_or(invariant)?;
                        let hop = locator.admission_gate_hop();
                        if vehicle.route != locator.route()
                            || other_route.hop_gate.get(hop as usize).copied().flatten()
                                != Some(passage.admission_gate())
                        {
                            continue;
                        }
                        let other = covered(other_route, hop).ok_or(invariant)?;
                        if self
                            .platoon_priority(
                                vehicle,
                                hop,
                                other,
                                Some(eligibility.first_eligible_tick()),
                            )?
                            .is_some_and(|other_rank| other_rank < subject_rank)
                        {
                            return Ok(true);
                        }
                    }
                }
            }
        }
        Ok(false)
    }

    fn platoon_priority(
        self,
        state: VehicleState,
        hop: u32,
        occurrences: &[crate::kernel::tables::ConflictPassageOccurrence],
        clock: Option<u64>,
    ) -> Result<Option<TruncationPriority>, super::ConflictInvariant> {
        let invariant = super::ConflictInvariant;
        let gate = self
            .compiled_route(state.route)
            .and_then(|route| route.hop_gate.get(hop as usize))
            .copied()
            .flatten()
            .ok_or(invariant)?;
        let GatePolicyDecision::Candidate(kind) = self.gate_policy_decision(gate, state.profile)
        else {
            return Ok(None);
        };
        let policy = self
            .binding
            .policy_binding
            .policy(&self.binding.revision)
            .ok_or(invariant)?;
        let mut priority = None;
        for entry in occurrences {
            let value = policy
                .stream(entry.stream, state.class)
                .ok_or(invariant)?
                .priority();
            priority = Some(priority.map_or(value, |old: i32| old.min(value)));
        }
        Ok(Some((
            kind != GateCandidateKind::Protected,
            core::cmp::Reverse(priority.ok_or(invariant)?),
            clock.is_none(),
            clock.unwrap_or_default(),
        )))
    }
}

type TruncationPriority = (bool, core::cmp::Reverse<i32>, bool, u64);
