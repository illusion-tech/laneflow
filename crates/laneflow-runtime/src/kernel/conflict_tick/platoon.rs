use laneflow_static_network::BoundedDistance;

use super::decision::{ConflictCandidate, ConflictNoGrantReason};
use super::task_view::{ConflictTaskView, DownstreamEvalError};
use super::{map_yield, no_grant_rank, reserve};
use crate::kernel::conflict::ConflictAcquireError;
use crate::kernel::diverging::Leader;
use crate::kernel::handoff::braking::{service_stop_distance_um, stop_from_cursor_mm};
use crate::kernel::handoff::execution::HandoffProtection;
use crate::kernel::occupancy::{LeaderContact, LeaderQueryHorizon};
use crate::kernel::phase::{StepReadView, StepWorkspace};
use crate::kernel::tables::distance_to_occurrence_progress;
use crate::kernel::world::ReservationDownstreamClaimPlan;
use crate::{
    ConflictPassageAddress, ConflictPassageRange, DownstreamRoutePoint, GateCandidateKind,
    GatePolicyDecision, StepError, VehicleHandle, VehicleState,
};

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct PlatoonScratch {
    pub(super) owners: Vec<VehicleHandle>,
    pub(super) claims: Vec<crate::DownstreamInterval>,
}

impl PlatoonScratch {
    #[cfg(any(test, feature = "execution-evidence"))]
    pub(super) fn retained_logical_bytes(&self) -> usize {
        self.owners.capacity() * size_of::<VehicleHandle>()
            + self.claims.capacity() * size_of::<crate::DownstreamInterval>()
    }
}

/// 获准所需的空间：候选的声明计划，以及须在其后留出间距的车辆和它在自身路线上的所需位置。跟入时是链首，
/// 否则是候选自己。
#[derive(Clone, Copy)]
pub(super) struct StackedStorage {
    plan: ReservationDownstreamClaimPlan,
    pub(super) head: VehicleState,
    pub(super) required: DownstreamRoutePoint,
}

impl StackedStorage {
    pub(super) const fn target(self) -> DownstreamRoutePoint {
        self.plan.target()
    }
}

/// 直接前车，包括旁支前车。
fn direct_leader(read: StepReadView<'_>, state: VehicleState) -> Option<Leader> {
    read.nearest_leader(state.handle, read.body_of(&state)?, u32::MAX)
}

/// 同一路径上的直接前车；旁支前车不在授权终点以内的路段上。
fn leader_within(
    read: StepReadView<'_>,
    state: VehicleState,
    window_mm: u32,
) -> Option<LeaderContact> {
    let route = read.compiled_route(state.route)?;
    read.derived.occupancy.nearest_leader(
        state.handle,
        &route.edges,
        state.route_edge_index as usize,
        state.progress_mm,
        read.binding.revision.traffic().lane_lengths_millimetres(),
        LeaderQueryHorizon::new(window_mm, window_mm),
        false,
    )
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

    /// 只在一份普通 coverage 已被持有时进入此路径。每一跳从占用索引取得物理
    /// 直接前车，遇到链外车辆即结束。成员身份在取得资源前再与账本逐项核验。
    pub(super) fn platoon_storage(
        &self,
        candidate: ConflictCandidate,
        cells: &[ConflictPassageAddress],
        scratch: &mut PlatoonScratch,
    ) -> Result<Option<StackedStorage>, StepError> {
        scratch.owners.clear();
        scratch.claims.clear();
        let Some(range) = candidate.passage_range else {
            return Ok(None);
        };
        let read = self.read_view();
        let conflict = self.conflict_read();
        let state = read
            .vehicle_state(candidate.vehicle)
            .ok_or(StepError::ConflictInvariantViolation)?;
        let view = ConflictTaskView {
            read,
            conflict,
            waiting_plans: &self.workspace.waiting_plans,
            waiting_plan_by_vehicle: &self.workspace.waiting_plan_by_vehicle,
            motion_cache: &self.workspace.motion_cache,
            motion_previews: &self.workspace.motion_previews,
        };
        let Some(stacked) = read.stack_target(
            state,
            range,
            conflict,
            super::StagedPassages {
                motion: &self.workspace.conflict_motion_by_vehicle,
                grants: &self.workspace.conflict_grants,
            },
            |state, hop, target| view.downstream_hard_bounds_allow(state, hop, target),
            |owner| {
                reserve(&mut scratch.owners, 1)?;
                scratch.owners.push(owner);
                Ok(())
            },
        )?
        else {
            return Ok(None);
        };
        scratch.owners.sort_unstable_by_key(|owner| owner.index());
        if !conflict.matches_platoon(&scratch.owners, cells) {
            return Ok(None);
        }
        reserve(&mut scratch.claims, stacked.plan.raw_interval_capacity())?;
        read.derive_reservation_downstream_claims_from_plan(stacked.plan, &mut scratch.claims)
            .map_err(|_| StepError::ConflictInvariantViolation)?;
        Ok(Some(stacked))
    }

    /// 换道保护是否会妨碍已获准的车辆清空冲突段，包括本拍刚授予的预约（联合设计 §6.6）。
    pub(in crate::kernel) fn handoff_blocks_clearance(
        &self,
        changer: VehicleHandle,
        protections: &[HandoffProtection],
    ) -> Result<bool, StepError> {
        let read = self.read_view();
        let conflict = self.conflict_read();
        let committed = conflict
            .committed_reservations()
            .iter()
            .map(|held| (held.owner(), held.passage_range(), held.downstream_target()));
        let staged = self.workspace.conflict_grants.iter().filter_map(|grant| {
            let (range, target) = grant.reservation?;
            Some((grant.vehicle, range, target))
        });
        for (owner, range, endpoint) in committed.chain(staged) {
            if read.any_required_front(owner, range, endpoint, |vehicle, required| {
                vehicle.handle != changer
                    && read
                        .protection_inside_gap(vehicle, required, protections)
                        .unwrap_or(true)
            })? {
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
            let profile = read
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(state.profile)
                .ok_or(invariant)?;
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
        let staged = super::StagedPassages {
            motion: &self.workspace.conflict_motion_by_vehicle,
            grants: &self.workspace.conflict_grants,
        };
        let Some(storage) = read.approach_storage(state, hop, conflict, occupied, staged)? else {
            return Ok(false);
        };
        let mut hit = Some(false);
        read.visit_downstream_claims(storage.plan, |claim| {
            if hit == Some(false) {
                hit =
                    read.protections_hit_claim(changer, protections, storage.plan.gap_mm(), claim);
            }
        })
        .map_err(|_| invariant)?;
        Ok(hit.ok_or(invariant)?
            || read
                .protection_inside_gap(storage.head, storage.required, protections)
                .ok_or(invariant)?)
    }
}

impl StepReadView<'_> {
    /// 对预约持有者及其授权终点以内、尚未到达所需位置的每辆前车求 `test`（联合设计 §6.11）。
    ///
    /// 所需位置以各车自身的路线表示。
    pub(in crate::kernel) fn any_required_front(
        self,
        owner: VehicleHandle,
        range: ConflictPassageRange,
        endpoint: DownstreamRoutePoint,
        test: impl Fn(VehicleState, DownstreamRoutePoint) -> bool,
    ) -> Result<bool, StepError> {
        let invariant = StepError::ConflictInvariantViolation;
        let traffic = self.binding.revision.traffic();
        let mut state = self.vehicle_state(owner).ok_or(invariant)?;
        let [_, single] = self
            .reservation_clearance(range, state.length_mm)
            .map_err(|_| invariant)?;
        // 以下里程都从持有者的车头算起。
        let end = signed_distance(self, state, endpoint).ok_or(invariant)?;
        let mut required = signed_distance(self, state, single).ok_or(invariant)?;
        let mut front = 0;
        loop {
            if let Ok(ahead) = u32::try_from(required - front) {
                let local = crate::kernel::conflict::downstream_claim_target(
                    &self.compiled_route(state.route).ok_or(invariant)?.edges,
                    traffic.lane_lengths_millimetres(),
                    DownstreamRoutePoint::new(state.route_edge_index, state.progress_mm, 0)
                        .ok_or(invariant)?,
                    ahead,
                )
                .map_err(|_| invariant)?;
                if test(state, local) {
                    return Ok(true);
                }
            }
            let Ok(window) = u32::try_from(end - front) else {
                return Ok(false);
            };
            let Some(contact) = (single != endpoint)
                .then(|| leader_within(self, state, window))
                .flatten()
            else {
                return Ok(false);
            };
            let gap_mm = traffic
                .relations()
                .vehicle_profile(state.profile)
                .ok_or(invariant)?
                .min_gap_mm();
            state = self.vehicle_state(contact.vehicle).ok_or(invariant)?;
            front += contact.gap_mm + i64::from(state.length_mm);
            required += i64::from(gap_mm) + i64::from(state.length_mm);
            if front > end {
                return Ok(false);
            }
        }
    }

    /// 沿直接前车逐车累加车长和后随间距，按当前阶段可见的授予确定每个成员的通行段。
    fn stack_target(
        self,
        mut state: VehicleState,
        range: ConflictPassageRange,
        conflict: crate::kernel::conflict::ConflictRead<'_>,
        staged: super::StagedPassages<'_>,
        bounds: impl Fn(VehicleState, u32, DownstreamRoutePoint) -> Result<(), DownstreamEvalError>,
        mut visit: impl FnMut(VehicleHandle) -> Result<(), StepError>,
    ) -> Result<Option<StackedStorage>, StepError> {
        let read = self;
        let member_range_for = |car| {
            conflict
                .reservation(car)
                .map(|r| r.passage_range())
                .or_else(|| staged.range_for(car))
        };
        let invariant = StepError::ConflictInvariantViolation;
        let source = read.compiled_route(range.route()).ok_or(invariant)?;
        let gate = range.admission_gate_hop();
        let occurrences = covered(source, gate).ok_or(invariant)?;
        let lengths = read.binding.revision.traffic().lane_lengths_millimetres();
        let Some(single) = storage_plan(read, range, state)? else {
            return Ok(None);
        };
        let mut target = single.target();
        let mut member_range = range;
        let first = occurrences.first().ok_or(invariant)?;
        let owners = conflict.zone_owner_count(first.zone);
        if owners == 0
            || occurrences
                .iter()
                .any(|row| conflict.zone_owner_count(row.zone) != owners)
        {
            return Ok(None);
        }
        let candidate = state;
        let mut different_routes = false;
        for count in 0..=owners {
            let member_gate = member_range.admission_gate_hop();
            different_routes |= state.route != range.route() || member_gate != gate;
            let local = target.rebase(gate, member_gate).ok_or(invariant)?;
            match bounds(state, member_gate, local) {
                Ok(()) => {}
                Err(DownstreamEvalError::NoGrant) => return Ok(None),
                Err(DownstreamEvalError::Invariant) => return Err(invariant),
            }
            let profile = read
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(state.profile)
                .ok_or(invariant)?;
            let leader = direct_leader(read, state);
            if count == owners {
                if leader.is_some_and(|contact| {
                    conflict.holds_ordinary_occurrences(contact.vehicle, occurrences)
                }) || !read
                    .leaders_leave_room(&state, local, profile.min_gap_mm())
                    .ok_or(invariant)?
                {
                    return Ok(None);
                }
                // 目标确定后只比较所需区间。同路线同门的常见路径无需第二次遍历。
                if different_routes {
                    let used = (target.route_edge_index() - gate) as usize
                        + usize::from(target.progress_mm() != 0);
                    let required = source
                        .edges
                        .get(gate as usize..gate as usize + used)
                        .ok_or(invariant)?;
                    let mut previous = candidate;
                    for _ in 0..owners {
                        let contact = direct_leader(read, previous).ok_or(invariant)?;
                        let member = member_range_for(contact.vehicle).ok_or(invariant)?;
                        let route = read.compiled_route(member.route()).ok_or(invariant)?;
                        let start = member.admission_gate_hop() as usize;
                        if route.edges.get(start..).and_then(|edges| edges.get(..used))
                            != Some(required)
                        {
                            return Ok(None);
                        }
                        previous = read.vehicle_state(contact.vehicle).ok_or(invariant)?;
                    }
                }
                let Ok(plan) = read.extend_downstream_claim_plan(single, gate, target) else {
                    return Ok(None);
                };
                // 链首的间距和此后的路线可以与候选不同，它的间距段须由候选的声明覆盖。其余各车
                // 所需位置之后的间距都止于授权终点之前，上文已证明这一段路线相同。
                let covered = read.claims_cover_gap(plan, state, local)?;
                return Ok(covered.then_some(StackedStorage {
                    plan,
                    head: state,
                    required: local,
                }));
            }
            let Some(contact) = leader.filter(|contact| {
                conflict.holds_ordinary_occurrences(contact.vehicle, occurrences)
            }) else {
                return Ok(None);
            };
            visit(contact.vehicle)?;
            let Some(next_range) = member_range_for(contact.vehicle) else {
                return Ok(None);
            };
            member_range = next_range;
            state = read.vehicle_state(contact.vehicle).ok_or(invariant)?;
            let Some(delta) = state.length_mm.checked_add(profile.min_gap_mm()) else {
                return Ok(None);
            };
            match crate::kernel::conflict::downstream_claim_target(
                &source.edges,
                lengths,
                target,
                delta,
            ) {
                Ok(next) => target = next,
                Err(ConflictAcquireError::NoGrant(_)) => return Ok(None),
                Err(_) => return Err(invariant),
            }
        }
        Ok(None)
    }

    /// `plan` 的声明是否覆盖 `head` 所需位置之后的间距段（联合设计 §6.11）。
    fn claims_cover_gap(
        self,
        plan: ReservationDownstreamClaimPlan,
        head: VehicleState,
        required: DownstreamRoutePoint,
    ) -> Result<bool, StepError> {
        let invariant = StepError::ConflictInvariantViolation;
        let traffic = self.binding.revision.traffic();
        let gap_mm = traffic
            .relations()
            .vehicle_profile(head.profile)
            .ok_or(invariant)?
            .min_gap_mm();
        let mut covered = true;
        self.compiled_route(head.route)
            .ok_or(invariant)?
            .visit_gap_span(traffic, required, gap_mm, |span| {
                let mut held = false;
                covered &= self
                    .visit_downstream_claims(plan, |claim| {
                        held |= claim.covers(plan.gap_mm(), span);
                    })
                    .is_ok()
                    && held;
            });
        Ok(covered)
    }

    /// 冲突区已经空出，但门后的车辆仍占着候选所需的空间，而且候选本来就因间距段不能跟在它们后面。
    ///
    /// 前车释放预约后，候选改等它们让出空间；这段时间门仍是停止目标，否则候选会重新加速，再被截停。
    fn waits_behind_uncovered_gap(
        self,
        candidate: VehicleState,
        hop: u32,
        single: ReservationDownstreamClaimPlan,
    ) -> Result<bool, StepError> {
        let invariant = StepError::ConflictInvariantViolation;
        let traffic = self.binding.revision.traffic();
        let lengths = traffic.lane_lengths_millimetres();
        let source = self.compiled_route(candidate.route).ok_or(invariant)?;
        // 以下里程都从候选的车头算起。
        let gate = DownstreamRoutePoint::new(hop + 1, 0, 0).ok_or(invariant)?;
        let gate = signed_distance(self, candidate, gate).ok_or(invariant)?;
        let mut required = signed_distance(self, candidate, single.target()).ok_or(invariant)?;
        let mut target = single.target();
        let (mut head, mut front) = (candidate, 0);
        loop {
            let gap_mm = traffic
                .relations()
                .vehicle_profile(head.profile)
                .ok_or(invariant)?
                .min_gap_mm();
            let Ok(window) = u32::try_from(required - front + i64::from(gap_mm)) else {
                return Ok(false);
            };
            let Some(contact) = leader_within(self, head, window)
                .filter(|contact| contact.gap_mm < i64::from(window))
            else {
                break;
            };
            let leader = self.vehicle_state(contact.vehicle).ok_or(invariant)?;
            front += contact.gap_mm + i64::from(leader.length_mm);
            if front <= gate || leader.handle == candidate.handle {
                return Ok(false);
            }
            let Some(added) = leader.length_mm.checked_add(gap_mm) else {
                return Ok(false);
            };
            match crate::kernel::conflict::downstream_claim_target(
                &source.edges,
                lengths,
                target,
                added,
            ) {
                Ok(next) => target = next,
                Err(ConflictAcquireError::NoGrant(_)) => return Ok(false),
                Err(_) => return Err(invariant),
            }
            required += i64::from(added);
            head = leader;
        }
        if head.handle == candidate.handle {
            return Ok(false);
        }
        let Ok(ahead) = u32::try_from(required - front) else {
            return Ok(false);
        };
        let local = match crate::kernel::conflict::downstream_claim_target(
            &self.compiled_route(head.route).ok_or(invariant)?.edges,
            lengths,
            DownstreamRoutePoint::new(head.route_edge_index, head.progress_mm, 0)
                .ok_or(invariant)?,
            ahead,
        ) {
            Ok(local) => local,
            Err(ConflictAcquireError::NoGrant(_)) => return Ok(false),
            Err(_) => return Err(invariant),
        };
        let Ok(plan) = self.extend_downstream_claim_plan(single, hop, target) else {
            return Ok(false);
        };
        Ok(!self.claims_cover_gap(plan, head, local)?)
    }
}

fn covered(
    route: &crate::kernel::tables::CompiledRoute,
    hop: u32,
) -> Option<&[crate::kernel::tables::ConflictPassageOccurrence]> {
    let range = route.conflict_gate_ranges.get(hop as usize)?;
    route
        .conflicts
        .get(range.start as usize..range.start.checked_add(range.len)? as usize)
}

impl StepReadView<'_> {
    /// 最近的前车是否已经驶过前方 `gate` 处的门。
    pub(in crate::kernel) fn leader_beyond_gate(
        self,
        state: VehicleState,
        gate: BoundedDistance,
    ) -> bool {
        let BoundedDistance::Finite(gate_mm) = gate else {
            return false;
        };
        direct_leader(self, state).is_some_and(|contact| {
            self.vehicle_state(contact.vehicle).is_some_and(|leader| {
                contact.gap_mm + i64::from(leader.length_mm) > i64::from(gate_mm)
            })
        })
    }

    pub(in crate::kernel) fn conflict_storage_blocks_approach(
        self,
        state: VehicleState,
        hop: u32,
        conflict: crate::kernel::conflict::ConflictRead<'_>,
        occupied: bool,
        staged: super::StagedPassages<'_>,
    ) -> Result<bool, StepError> {
        let invariant = StepError::ConflictInvariantViolation;
        let route = self.compiled_route(state.route).ok_or(invariant)?;
        let Some(storage) = self.approach_storage(state, hop, conflict, occupied, staged)? else {
            // 车队不能跟入，或者在登记横移之前清空不了，都是已知阻塞。
            return Ok(occupied || route.next_handoff_hop(hop).is_some());
        };
        let occurrences = covered(route, hop).ok_or(invariant)?;
        let gap_mm = storage.plan.gap_mm();
        let mut blocked = Some(false);
        self.visit_downstream_claims(storage.plan, |claim| {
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
        if blocked.ok_or(invariant)? {
            return Ok(true);
        }
        if self
            .handoff_inside_gap(storage.head, storage.required)
            .ok_or(invariant)?
        {
            return Ok(true);
        }
        // 不能略过的旁支前车还没有让出空间：本车只跟到它的投影车尾之后，会越过 Gate 才停，因此在制动
        // 前视窗内就以 Gate 为停止目标。
        if !occupied
            && !self
                .branch_leaders_leave_room(&storage.head, storage.required, storage.plan.gap_mm())
                .ok_or(invariant)?
        {
            return Ok(true);
        }
        Ok(!occupied && self.waits_behind_uncovered_gap(state, hop, storage.plan)?)
    }

    /// 接近 `hop` 的车辆在该处获准所需的空间；`occupied` 时按跟入求取。车队不能跟入，或者冲突区空闲而
    /// 所需位置越过路线终点或登记横移的源边末端时为空。
    fn approach_storage(
        self,
        state: VehicleState,
        hop: u32,
        conflict: crate::kernel::conflict::ConflictRead<'_>,
        occupied: bool,
        staged: super::StagedPassages<'_>,
    ) -> Result<Option<StackedStorage>, StepError> {
        if occupied && self.ordinary_platoon_truncation(state, hop, conflict)? != Some(false) {
            return Ok(None);
        }
        let invariant = StepError::ConflictInvariantViolation;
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
            return self.stack_target(
                state,
                range,
                conflict,
                staged,
                |state, gate, target| self.committed_downstream_bounds_allow(state, gate, target),
                |_| Ok(()),
            );
        }
        let bound = route
            .next_handoff_hop(hop)
            .map(super::gate_boundary)
            .transpose()
            .map_err(|_| invariant)?;
        Ok(storage_plan(self, range, state)?
            .filter(|plan| bound.is_none_or(|bound| plan.target() <= bound))
            .map(|plan| StackedStorage {
                plan,
                head: state,
                required: plan.target(),
            }))
    }

    /// 返回同键直接前车的跨流截断事实；空间证明及最终授予分别由调用方核验。
    pub(crate) fn ordinary_platoon_truncation(
        self,
        state: VehicleState,
        hop: u32,
        conflict: crate::kernel::conflict::ConflictRead<'_>,
    ) -> Result<Option<bool>, StepError> {
        let route = self
            .compiled_route(state.route)
            .ok_or(StepError::ConflictInvariantViolation)?;
        let occurrences = covered(route, hop).ok_or(StepError::ConflictInvariantViolation)?;
        if occurrences.is_empty() {
            return Ok(None);
        }
        let Some(leader) = direct_leader(self, state) else {
            return Ok(None);
        };
        if !conflict.holds_ordinary_occurrences(leader.vehicle, occurrences) {
            return Ok(None);
        }
        self.platoon_truncated(state, hop, occurrences).map(Some)
    }

    fn platoon_truncated(
        self,
        state: VehicleState,
        hop: u32,
        occurrences: &[crate::kernel::tables::ConflictPassageOccurrence],
    ) -> Result<bool, StepError> {
        let invariant = StepError::ConflictInvariantViolation;
        let route = self.compiled_route(state.route).ok_or(invariant)?;
        let distance = crate::kernel::tables::distance_to_occurrence_start(
            &route.occurrence_segments,
            &route.occurrence_offsets,
            &route.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            hop as usize + 1,
        );
        let Some(BoundedDistance::Finite(mm)) = distance else {
            return Ok(false);
        };
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
            .ok_or(invariant)?;
        // 整数几何 §5.1 的连续可停判据与黄灯豁免相同；离散位移余数由运动提交处理。
        if laneflow_motion_kernel::stop_distance_um(state.speed_mm_s, profile.emergency_decel())
            > u64::from(mm) * 1_000
        {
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
    ) -> Result<Option<TruncationPriority>, StepError> {
        let invariant = StepError::ConflictInvariantViolation;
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

fn storage_plan(
    read: StepReadView<'_>,
    range: ConflictPassageRange,
    state: VehicleState,
) -> Result<Option<ReservationDownstreamClaimPlan>, StepError> {
    match read.reservation_downstream_claim_plan(range, state) {
        Ok(plan) => Ok(Some(plan)),
        Err(ConflictAcquireError::NoGrant(_)) => Ok(None),
        Err(_) => Err(StepError::ConflictInvariantViolation),
    }
}

/// 车头沿自身路线到 `target` 的毫米数，已经越过时为负。
fn signed_distance(
    read: StepReadView<'_>,
    state: VehicleState,
    target: DownstreamRoutePoint,
) -> Option<i64> {
    let compiled = read.compiled_route(state.route)?;
    let current = (state.route_edge_index, state.progress_mm);
    let endpoint = (target.route_edge_index(), target.progress_mm());
    let (start, end) = if current <= endpoint {
        (current, endpoint)
    } else {
        (endpoint, current)
    };
    let Some(BoundedDistance::Finite(mm)) = distance_to_occurrence_progress(
        &compiled.occurrence_segments,
        &compiled.occurrence_offsets,
        &compiled.segment_totals,
        start.0 as usize,
        start.1,
        end.0 as usize,
        end.1,
    ) else {
        return None;
    };
    Some(if current <= endpoint {
        i64::from(mm)
    } else {
        -i64::from(mm)
    })
}
