use super::{
    ConflictAcquireError, ConflictPassageRange, ConflictReservation, DownstreamRoutePoint,
};
use crate::kernel::conflict_tick::{StackMember, covered};
use crate::kernel::phase::StepReadView;
use crate::kernel::state::WorldState;
use crate::kernel::tables::CompiledRoute;
use crate::{VehicleHandle, VehicleState, VehicleStatus};

type Proof<T> = Result<T, ConflictAcquireError>;
const INVALID: ConflictAcquireError = ConflictAcquireError::InvalidBundle;

#[derive(Debug)]
pub(crate) enum RebindConflictError {
    Occurrence(crate::VehicleDesignError),
    Conflict(ConflictAcquireError),
}

impl From<ConflictAcquireError> for RebindConflictError {
    fn from(error: ConflictAcquireError) -> Self {
        Self::Conflict(error)
    }
}

/// 以本次机动入口为原点的下游授权终点。机动内各道准入门共用这一原点。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RelativeDownstreamEnd {
    pub(crate) relative_hop_offset: u32,
    pub(crate) progress_mm: u32,
}

impl RelativeDownstreamEnd {
    pub(crate) fn from_range(
        compiled: &CompiledRoute,
        range: ConflictPassageRange,
        point: DownstreamRoutePoint,
    ) -> Option<Self> {
        let maneuver = compiled
            .maneuvers
            .get(range.maneuver_occurrence_index() as usize)?;
        Self::from_point(maneuver.entry_route_edge_index, point)
    }

    pub(crate) fn from_point(entry: u32, point: DownstreamRoutePoint) -> Option<Self> {
        if point.carry_um() != 0 {
            return None;
        }
        Some(Self {
            relative_hop_offset: point.route_edge_index().checked_sub(entry)?,
            progress_mm: point.progress_mm(),
        })
    }

    pub(crate) fn point(self, entry: u32) -> Option<DownstreamRoutePoint> {
        DownstreamRoutePoint::new(
            entry.checked_add(self.relative_hop_offset)?,
            self.progress_mm,
            0,
        )
    }
}

fn position(state: VehicleState) -> Proof<DownstreamRoutePoint> {
    DownstreamRoutePoint::new(state.route_edge_index, state.progress_mm, state.carry_um)
        .ok_or(INVALID)
}

impl WorldState {
    /// 以新旧车辆游标为对应点重绑定原机动、Gate、passages 和授权终点。物理区间及其 owner 不动。
    pub(crate) fn rebound_conflict_reservation(
        &self,
        old: VehicleState,
        new_route: crate::RouteHandle,
        new_cursor: u32,
    ) -> Result<Option<ConflictReservation>, RebindConflictError> {
        let Some(reservation) = self.conflict_reservation(old.handle) else {
            return Ok(None);
        };
        let range = reservation.passage_range;
        let source = self.compiled_route(old.route).ok_or(INVALID)?;
        let target = self.compiled_route(new_route).ok_or(INVALID)?;
        let shift = |index: u32| {
            u32::try_from(
                i64::from(index) + i64::from(new_cursor) - i64::from(old.route_edge_index),
            )
            .map_err(|_| INVALID)
        };
        let maneuver = source
            .maneuvers
            .get(range.maneuver_occurrence_index as usize)
            .ok_or(INVALID)?;
        let changed = || {
            let source = crate::kernel::design_vehicle::target(&self.binding.revision, maneuver)
                .map_or(
                    crate::VehicleDesignError::Unresolved,
                    crate::VehicleDesignError::ChangedOccurrence,
                );
            RebindConflictError::Occurrence(source)
        };
        let entry = shift(maneuver.entry_route_edge_index).map_err(|_| changed())?;
        let index = target
            .maneuvers
            .partition_point(|m| m.entry_route_edge_index < entry);
        let mapped = target.maneuvers.get(index).ok_or_else(changed)?;
        if mapped.entry_route_edge_index != entry
            || mapped.exit_route_edge_index
                != shift(maneuver.exit_route_edge_index).map_err(|_| changed())?
            || mapped.path != maneuver.path
        {
            return Err(changed());
        }
        let gate = shift(range.admission_gate_hop)?;
        let old_gate = source
            .hop_gate
            .get(range.admission_gate_hop as usize)
            .copied()
            .flatten()
            .ok_or(INVALID)?;
        if target.hop_gate.get(gate as usize).copied().flatten() != Some(old_gate) {
            return Err(INVALID.into());
        }
        let bounds = target
            .conflict_gate_ranges
            .get(gate as usize)
            .ok_or(INVALID)?;
        if range.passage_count() != bounds.len {
            return Err(INVALID.into());
        }
        let target_range = ConflictPassageRange::new(
            new_route,
            u32::try_from(index).map_err(|_| INVALID)?,
            gate,
            bounds.start,
            bounds.len,
        )
        .ok_or(INVALID)?;
        for offset in 0..bounds.len {
            let old = source
                .conflicts
                .get((range.first_conflict_occurrence_index + offset) as usize)
                .ok_or(INVALID)?;
            let new = target
                .conflicts
                .get((bounds.start + offset) as usize)
                .ok_or(INVALID)?;
            if old.address() != new.address()
                || new.maneuver_index != target_range.maneuver_occurrence_index()
                || new.admission_hop != gate
                || shift(old.entry.route_edge_index)? != new.entry.route_edge_index
                || old.entry.progress_mm != new.entry.progress_mm
                || shift(old.clearance.route_edge_index)? != new.clearance.route_edge_index
                || old.clearance.progress_mm != new.clearance.progress_mm
            {
                return Err(INVALID.into());
            }
        }
        let endpoint = reservation
            .downstream_target
            .rebase(range.admission_gate_hop, gate)
            .ok_or(INVALID)?;
        if source
            .edges
            .get(
                maneuver.entry_route_edge_index as usize
                    ..=reservation.downstream_target.route_edge_index() as usize,
            )
            .is_none_or(|edges| {
                target
                    .edges
                    .get(entry as usize..=endpoint.route_edge_index() as usize)
                    != Some(edges)
            })
        {
            return Err(INVALID.into());
        }
        let new = VehicleState {
            route: new_route,
            route_edge_index: new_cursor,
            ..old
        };
        // 终点在单车授权之后的，是按叠放取得的。
        let [_, single] = self
            .read_view()
            .reservation_clearance(range, old.length_mm)?;
        let stacked = single != reservation.downstream_target;
        if !self.rebind_keeps_path(old, new, reservation.downstream_target, stacked)? {
            return Err(INVALID.into());
        }
        // 新路线可以在间距段以内分叉，此时车主的声明会改变，不得重绑。
        let plan = self.reservation_downstream_claim_plan_to(target_range, old, endpoint)?;
        let mut rebuilt = Vec::new();
        #[cfg(test)]
        super::check_allocation_failpoint()?;
        rebuilt
            .try_reserve_exact(plan.raw_interval_capacity())
            .map_err(|_| ConflictAcquireError::ScratchAllocFailed)?;
        self.derive_reservation_downstream_claims_from_plan(plan, &mut rebuilt)?;
        let held = self
            .conflict_read()
            .committed_claims(old.handle)
            .ok_or(INVALID)?;
        if !held.iter().map(|claim| claim.interval).eq(rebuilt) {
            return Err(INVALID.into());
        }
        Ok(Some(ConflictReservation {
            passage_range: target_range,
            downstream_target: endpoint,
            ..reservation
        }))
    }

    /// 前置检查已证明车辆、资源和区间不变，提交时只更换原预约的路线出现坐标。
    pub(crate) fn install_rebound_conflict(&mut self, reservation: ConflictReservation) {
        let index = self
            .conflict_read()
            .committed_owner_index(reservation.owner.index() as usize)
            .expect("validated reservation owner");
        self.committed.conflict.committed_owners[index] = reservation;
    }

    /// 车辆 `old` 改到新路线的 `new_cursor` 以后，把它的各项腾让义务换算到新路线上。路段是否保留已在前置检查
    /// 中证明。
    pub(crate) fn rebase_clearing_duties(&mut self, old: VehicleState, new_cursor: u32) {
        self.committed
            .conflict
            .rebase_duties(old.handle, old.route_edge_index, new_cursor);
    }

    /// 验证已提交的每份预约和它的各项腾让义务（联合设计 §6.11）。空账本不访问车辆表。
    ///
    /// 只核对记录，不寻找记录以外的车辆，也不因为它们挡在前方而判为非法。
    pub(crate) fn conflict_platoons_valid(&self) -> Proof<bool> {
        let ledger = self.conflict_read();
        for held in ledger.committed_reservations() {
            let Some(holder) = self.valid_holder(held)? else {
                return Ok(false);
            };
            if !self.duties_valid(held, holder).unwrap_or(false) {
                return Ok(false);
            }
        }
        Ok(ledger
            .duties()
            .iter()
            .all(|duty| ledger.reservation(duty.beneficiary).is_some()))
    }

    /// 预约持有者清空时须到达的位置。声明、同一冲突区内的先后、自身硬边界、间距段覆盖或换道保护不成立时为空。
    fn valid_holder(&self, held: &ConflictReservation) -> Proof<Option<StackMember>> {
        let read = self.read_view();
        let (owner, range) = (held.owner(), held.passage_range());
        let state = self.vehicle_state(owner).ok_or(INVALID)?;
        if self
            .reservation_downstream_claim_plan_to(range, state, held.downstream_target())
            .is_err()
            || !self.precedes_in_platoon(held, state)?
        {
            return Ok(None);
        }
        let holder = read
            .holder_member(owner, range, held.downstream_target())
            .ok_or(INVALID)?;
        let clears = read
            .own_bounds_allow(&state, Some(range.admission_gate_hop()), holder.required)
            .ok_or(INVALID)?
            && read.keeps_gap(owner, holder).ok_or(INVALID)?;
        Ok(clears.then_some(holder))
    }

    /// 共用冲突区的各份预约是否属于同一跟入键，并且授予先后与物理先后一致。
    fn precedes_in_platoon(&self, held: &ConflictReservation, state: VehicleState) -> Proof<bool> {
        let ledger = self.conflict_read();
        if !ledger.reservation_shares_cell(state.handle) {
            return Ok(true);
        }
        let range = held.passage_range();
        let route = self.compiled_route(range.route()).ok_or(INVALID)?;
        let first = route
            .conflicts
            .get(range.first_conflict_occurrence_index() as usize)
            .ok_or(INVALID)?
            .address();
        let front = position(state)?;
        for other in ledger.committed_reservations() {
            if other.owner() == state.handle || !ledger.reservation_has_cell(other.owner(), first) {
                continue;
            }
            let vehicle = self.vehicle_state(other.owner()).ok_or(INVALID)?;
            // 同一物理门在两条循环路线上的绝对 occurrence 可以不同。
            let projected = position(vehicle)?
                .rebase(other.admission_gate_hop(), range.admission_gate_hop())
                .ok_or(INVALID)?;
            let edges = &self.compiled_route(vehicle.route).ok_or(INVALID)?.edges;
            if route.edges.get(projected.route_edge_index() as usize)
                != edges.get(vehicle.route_edge_index as usize)
                || projected == front
                || (projected > front
                    && (other.acquired_tick() > held.acquired_tick()
                        || !self
                            .read_view()
                            .borrowed_leader_exited(
                                range,
                                vehicle,
                                other.passage_range(),
                                Some(held.acquired_tick()),
                            )
                            .ok_or(INVALID)?))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 以 `held` 为受益者的各项腾让义务是否成立。记录引用了不存在的车辆或路线位置时为空。
    fn duties_valid(&self, held: &ConflictReservation, holder: StackMember) -> Option<bool> {
        let read = self.read_view();
        let ledger = self.conflict_read();
        let duties = ledger.duties_to(held.owner());
        if duties.is_empty() {
            return Some(true);
        }
        let range = held.passage_range();
        let gate_hop = range.admission_gate_hop();
        let route = self.compiled_route(range.route())?;
        let occurrences = covered(route, gate_hop)?;
        let end = held.downstream_target();
        let end_mm = route.mileage_mm(end.route_edge_index(), end.progress_mm())?;
        let mut front_mm = read.body_of(&holder.state)?.front_mm;
        let mut required_mm = route.mileage_mm(
            holder.required.route_edge_index(),
            holder.required.progress_mm(),
        )?;
        let mut gap_mm = holder.gap_mm;
        for (index, duty) in duties.iter().enumerate() {
            let member = read.obliged_member(duty)?;
            let StackMember {
                state, required, ..
            } = member;
            let body = read.body_of(&state)?;
            let own_mm = body
                .route
                .mileage_mm(required.route_edge_index(), required.progress_mm())?;
            // 归属、尚未兑现和坐标规范。
            if !holder.stacked
                || state.handle == held.owner()
                || state.status != VehicleStatus::Active
                || duties[..index]
                    .iter()
                    .any(|nearer| nearer.vehicle == duty.vehicle)
                || member.arrived()
                || read.point_at(body.route, own_mm) != Some(required)
            {
                return Some(false);
            }
            // 路线对应、终点以内、车序和到位间距。取满足各款的最近一次出现，后面各辆的余地因此最大。
            let own = ledger.reservation(state.handle);
            let ahead_mm = own_mm - body.front_mm;
            let nearest_mm = required_mm + i64::from(gap_mm) + i64::from(state.length_mm);
            let fits = |hop: u32| {
                let mapped_mm = route.mileage_mm(hop, state.progress_mm)?;
                Some(
                    mapped_mm > front_mm
                        && mapped_mm + ahead_mm >= nearest_mm
                        && mapped_mm + ahead_mm <= end_mm
                        && read.same_edges(
                            (route, mapped_mm),
                            (body.route, body.front_mm),
                            ahead_mm,
                        )?,
                )
            };
            let hop = match own
                .filter(|_| ledger.holds_ordinary_occurrences(state.handle, occurrences))
            {
                // 跟入键相同的两份预约经过的是同一次 Gate。
                Some(own) => position(state)
                    .ok()?
                    .rebase(own.admission_gate_hop(), gate_hop)
                    .map(|mapped| mapped.route_edge_index())
                    .filter(|&hop| fits(hop) == Some(true)),
                None => {
                    let edge = body.route.edges[body.cursor];
                    let mut from = holder.state.route_edge_index;
                    loop {
                        match route.first_edge_occurrence_at_or_after(edge, from) {
                            Some(hop) if fits(hop) != Some(true) => from = hop + 1,
                            hop => break hop,
                        }
                    }
                }
            };
            let Some(hop) = hop else {
                return Some(false);
            };
            front_mm = route.mileage_mm(hop, state.progress_mm)?;
            required_mm = front_mm + ahead_mm;
            gap_mm = member.gap_mm;
            let own_gate = own.map(|own| own.admission_gate_hop());
            if !read.own_bounds_allow(&state, own_gate, required)?
                || !read.keeps_gap(held.owner(), member)?
            {
                return Some(false);
            }
        }
        Some(true)
    }

    /// 停车命令以后，命令所针对的车辆是否仍满足它自己持有的预约和它负有的各项腾让义务。
    ///
    /// 其他车辆的预约和义务不受这一命令影响，不核对。
    pub(crate) fn parking_preserves_conflict_storage(
        &self,
        old: VehicleState,
        new: VehicleState,
        stop_hop: u32,
        stop_progress: u32,
    ) -> Proof<bool> {
        let stop = DownstreamRoutePoint::new(stop_hop, stop_progress, 0).ok_or(INVALID)?;
        let ledger = self.conflict_read();
        let read = self.read_view();
        let own = ledger.reservation(old.handle);
        let holder = own.map(|held| {
            let member =
                read.holder_member(old.handle, held.passage_range(), held.downstream_target());
            (old.handle, member)
        });
        let obliged = ledger
            .duties()
            .iter()
            .filter(|duty| duty.vehicle == old.handle)
            .map(|duty| (duty.beneficiary, read.obliged_member(duty)));
        let own_gate = own
            .and_then(|held| DownstreamRoutePoint::new(held.admission_gate_hop(), 0, 0))
            .and_then(|gate| gate.rebase(old.route_edge_index, new.route_edge_index))
            .map(|gate| gate.route_edge_index());
        for (beneficiary, member) in holder.into_iter().chain(obliged) {
            let member = member.ok_or(INVALID)?;
            let required = member
                .required
                .rebase(old.route_edge_index, new.route_edge_index)
                .filter(|required| stop >= *required);
            let Some(required) = required else {
                return Ok(false);
            };
            // 须保留的路段相同，才能在新路线上解析所需位置。
            if !self.rebind_keeps_path(old, new, member.required, member.stacked)? {
                return Ok(false);
            }
            let member = StackMember::new(new, required, member.gap_mm, member.stacked);
            if !read.road_allows(&new, own_gate, required).ok_or(INVALID)?
                || !read.keeps_gap(beneficiary, member).ok_or(INVALID)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 停车路线重绑是否保留 `old` 从当前位置到 `required` 的路段，连同其后会影响它能否到达的一段，以及
    /// 这一路段内的旁支关系（联合设计 §6.11）。
    fn rebind_keeps_path(
        &self,
        old: VehicleState,
        new: VehicleState,
        required: DownstreamRoutePoint,
        stacked: bool,
    ) -> Proof<bool> {
        if old.route == new.route && old.route_edge_index == new.route_edge_index {
            return Ok(true);
        }
        let read = self.read_view();
        let before = read.body_of(&old).ok_or(INVALID)?;
        let after = read.body_of(&new).ok_or(INVALID)?;
        let kept_mm = read.kept_path_mm(&old, required, stacked).ok_or(INVALID)?;
        Ok(before.edges_within(kept_mm) == after.edges_within(kept_mm)
            && read.branch_relations_kept(before, after, Some(kept_mm)))
    }
}

impl StepReadView<'_> {
    /// `member` 所需位置之后的间距是否都在 `beneficiary` 已提交的声明以内，并且没有被换道的车辆占用。
    fn keeps_gap(self, beneficiary: VehicleHandle, member: StackMember) -> Option<bool> {
        let claims = self.conflict_read().committed_claims(beneficiary)?;
        let mut covered = true;
        self.compiled_route(member.state.route)?.visit_gap_span(
            self.binding.revision.traffic(),
            member.required,
            member.gap_mm,
            |span| {
                covered &= claims
                    .iter()
                    .any(|held| held.interval.covers(held.follower_gap_mm, span));
            },
        );
        Some(covered && !self.handoff_inside_gap(member)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_admission_gate_uses_maneuver_entry_as_persisted_origin() {
        let (world, owner) =
            crate::admin::format_admission::tests::world_with_conflict_reservation();
        let reservation = world.conflict_reservation(owner).unwrap();
        let held = reservation.passage_range();
        let route = world.state.compiled_route(held.route()).unwrap();
        let entry =
            route.maneuvers[held.maneuver_occurrence_index() as usize].entry_route_edge_index;
        let later_gate = entry + 1;
        let range = crate::ConflictPassageRange::new(
            held.route(),
            held.maneuver_occurrence_index(),
            later_gate,
            held.first_conflict_occurrence_index(),
            held.passage_count(),
        )
        .unwrap();
        let point = DownstreamRoutePoint::new(later_gate + 1, 17, 0).unwrap();
        let encoded = RelativeDownstreamEnd::from_range(route, range, point).unwrap();
        assert_eq!(encoded.relative_hop_offset, 2);
        assert_eq!(encoded.point(entry), Some(point));
    }

    #[test]
    fn downstream_end_requires_forward_occurrence_and_zero_carry() {
        let point = |index, mm, carry| DownstreamRoutePoint::new(index, mm, carry).unwrap();
        let end = RelativeDownstreamEnd::from_point(7, point(10, 25, 0)).unwrap();
        assert_eq!(end.relative_hop_offset, 3);
        assert_eq!(end.point(7), Some(point(10, 25, 0)));
        assert_eq!(end.point(u32::MAX - 3), Some(point(u32::MAX, 25, 0)));
        assert_eq!(end.point(u32::MAX - 2), None);
        assert_eq!(RelativeDownstreamEnd::from_point(7, point(6, 25, 0)), None);
        assert_eq!(RelativeDownstreamEnd::from_point(7, point(7, 25, 1)), None);
    }
}
