use super::kinematics::more_urgent;
use super::{
    AdmissionPreview, CandidateOverlay, ClaimRead, NewcomerRequest, PlacementMotionError,
    StagedAcquire, YieldAdmission, note_acquisition_replay, note_admission_scratch,
    note_body_reserve, sort_ranked_contenders,
};
use crate::kernel::conflict::{
    ApproachEstimate, ConflictAcquireError, ConflictGapOutcome, ConflictLagReference,
    DownstreamInterval, check_gap, intervals_conflict,
};
use crate::kernel::occupancy::LeaderQueryHorizon;
use crate::kernel::state::{ApproachNote, ContenderRank, ZoneContender};
use crate::kernel::tables::{
    CompiledRoute, body_interval_slots, distance_to_occurrence_progress,
    for_each_occupancy_interval,
};
use crate::{VehicleState, VehicleStatus};
use laneflow_static_network::BoundedDistance;

impl<'a> crate::kernel::phase::StepReadView<'a> {
    /// 这辆已经在路上的申请者这一拍能不能真正占上。让行失败、格子被占、下游放不下、
    /// 或者更早的车已经占了这个路口，都算没占上。没占上的不挡后面的车。
    pub(super) fn earlier_request(
        self,
        contender: crate::kernel::state::ZoneContender,
        zone: usize,
        staged: &StagedAcquire,
        overlay: CandidateOverlay<'_>,
    ) -> AdmissionPreview {
        let Some(state) = self.vehicle_state(contender.vehicle) else {
            return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                distance: BoundedDistance::Finite(0),
                hop: contender.hop,
            });
        };
        if state.status != VehicleStatus::Active {
            return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                distance: BoundedDistance::Finite(0),
                hop: contender.hop,
            });
        }
        if staged.zones.contains(&zone) {
            return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                distance: BoundedDistance::Finite(0),
                hop: contender.hop,
            });
        }
        let Some(compiled) = self.compiled_route(state.route) else {
            return AdmissionPreview::Unprovable;
        };
        let occurrence_index = compiled.conflicts.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("tick:2231");
            |entry| entry.admission_hop < contender.hop
        });
        let mut index = occurrence_index;
        while index < compiled.conflicts.len()
            && compiled.conflicts[index].admission_hop == contender.hop
        {
            let address = compiled.conflicts[index].address();
            if self
                .conflict_read()
                .cells_unavailable(state.handle, std::slice::from_ref(&address))
            {
                return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                    distance: BoundedDistance::Finite(0),
                    hop: contender.hop,
                });
            }
            index = index.saturating_add(1);
        }
        if !contender.rank.is_protected() {
            match self.yield_outcome(
                &state,
                compiled,
                contender.hop,
                occurrence_index,
                overlay.incoming,
            ) {
                YieldAdmission::Clear => {}
                YieldAdmission::Stop => {
                    return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                        distance: BoundedDistance::Finite(0),
                        hop: contender.hop,
                    });
                }
                YieldAdmission::Unprovable => return AdmissionPreview::Unprovable,
            }
        }
        match self.claim_intervals(
            &state,
            contender.hop,
            contender.rank.update_sequence(),
            overlay.obstacle,
        ) {
            Ok(ClaimRead::NoGrant) => {
                AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                    distance: BoundedDistance::Finite(0),
                    hop: contender.hop,
                })
            }
            Ok(ClaimRead::Open(intervals)) => {
                let Some(profile) = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .vehicle_profile(state.profile)
                else {
                    return AdmissionPreview::Unprovable;
                };
                if intervals.iter().any(|interval| {
                    self.conflict_read().committed_downstream_conflicts(
                        *interval,
                        state.handle,
                        profile.min_gap_mm(),
                    ) || staged
                        .intervals
                        .iter()
                        .any(|(staged_interval, staged_gap)| {
                            intervals_conflict(
                                *interval,
                                profile.min_gap_mm(),
                                *staged_interval,
                                *staged_gap,
                            )
                        })
                }) {
                    return AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
                        distance: BoundedDistance::Finite(0),
                        hop: contender.hop,
                    });
                }
                AdmissionPreview::Clear
            }
            Err(preview) => preview,
        }
    }

    pub(super) fn yield_outcome(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        hop: u32,
        occurrence_index: usize,
        incoming: &[ApproachNote],
    ) -> YieldAdmission {
        let Some(policy) = self.policy() else {
            return YieldAdmission::Unprovable;
        };
        let mut index = occurrence_index;
        while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop {
            let occurrence = compiled.conflicts[index];
            index = index.saturating_add(1);
            let Some((zone, targets)) = policy.yield_targets(
                occurrence.stream,
                state.class,
                occurrence.passage_local_index,
            ) else {
                return YieldAdmission::Unprovable;
            };
            if zone != occurrence.zone {
                return YieldAdmission::Unprovable;
            }
            let Some(stream) = policy.stream(occurrence.stream, state.class) else {
                return YieldAdmission::Unprovable;
            };
            let Some(gap_index) = stream.gap_profile_index() else {
                if targets.is_empty() {
                    continue;
                }
                return YieldAdmission::Unprovable;
            };
            let Some(gap) = self
                .binding
                .policy_binding
                .gaps()
                .get(gap_index as usize)
                .copied()
            else {
                return YieldAdmission::Unprovable;
            };
            for target in targets {
                let address = crate::ConflictPassageAddress::new(
                    occurrence.zone,
                    target.stream(),
                    target.passage_local_index(),
                );
                let Some(cell) = self.conflict_read().cell_index_of(address) else {
                    return YieldAdmission::Unprovable;
                };
                let Some(cached) = self.approach_excluding_subject(cell, address, state.handle)
                else {
                    return YieldAdmission::Unprovable;
                };
                let approach = incoming.iter().fold(cached, |current, note| {
                    if note.address != address || note.estimate == ApproachEstimate::Unprovable {
                        current
                    } else {
                        more_urgent(current, note.estimate)
                    }
                });
                let lag = self
                    .conflict_read()
                    .lag_reference(address)
                    .unwrap_or(ConflictLagReference::NoHistory);
                match check_gap(
                    self.committed.time_ms,
                    lag,
                    gap.required_lag_ms(),
                    approach,
                    gap.required_lead_ms(),
                ) {
                    Some(ConflictGapOutcome::Accepted) => {}
                    Some(ConflictGapOutcome::ApproachUnprovable) | None => {
                        return YieldAdmission::Unprovable;
                    }
                    Some(ConflictGapOutcome::LagGap | ConflictGapOutcome::LeadGap) => {
                        return YieldAdmission::Stop;
                    }
                }
            }
        }
        YieldAdmission::Clear
    }

    pub(super) fn downstream_admission(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        hop: u32,
        gate_distance: BoundedDistance,
        candidate_rank: ContenderRank,
        overlay: CandidateOverlay<'_>,
    ) -> AdmissionPreview {
        let stop = AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
            distance: gate_distance,
            hop,
        });
        let Some(hop_index) = usize::try_from(hop).ok() else {
            return AdmissionPreview::Unprovable;
        };
        let Some(range) = compiled.conflict_gate_ranges.get(hop_index).copied() else {
            return AdmissionPreview::Unprovable;
        };
        if range.len == 0 {
            return AdmissionPreview::Clear;
        }
        let Ok(maneuver_index) = u32::try_from(compiled.maneuvers.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("tick:2436");
            |entry| entry.exit_route_edge_index <= hop
        })) else {
            return AdmissionPreview::Unprovable;
        };
        let Some(passage) = crate::ConflictPassageRange::new(
            state.route,
            maneuver_index,
            hop,
            range.start,
            range.len,
        ) else {
            return AdmissionPreview::Unprovable;
        };
        let plan = match self.reservation_downstream_claim_plan(passage, *state) {
            Ok(plan) => plan,
            Err(ConflictAcquireError::NoGrant(_)) => return stop,
            Err(_) => return AdmissionPreview::Unprovable,
        };
        let target = plan.target();
        let required = match distance_to_occurrence_progress(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            target.route_edge_index() as usize,
            target.progress_mm(),
        ) {
            Some(BoundedDistance::Finite(value)) => value,
            Some(BoundedDistance::BeyondFinite) => return stop,
            None => return AdmissionPreview::Unprovable,
        };
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
        else {
            return AdmissionPreview::Unprovable;
        };
        let mut claims = Vec::new();
        if crate::kernel::placement::admission_reserve_denied(
            crate::kernel::placement::AdmissionReserve::Downstream,
        ) || claims.try_reserve(plan.raw_interval_capacity()).is_err()
        {
            return AdmissionPreview::Alloc;
        }
        if self
            .derive_reservation_downstream_claims_from_plan(plan, &mut claims)
            .is_err()
        {
            return AdmissionPreview::Unprovable;
        }
        match self.earlier_downstream_blocks(
            candidate_rank,
            &claims,
            profile.min_gap_mm(),
            stop,
            overlay,
        ) {
            AdmissionPreview::Clear => {}
            other => return other,
        }
        if claims.iter().any(|interval| {
            self.conflict_read().committed_downstream_conflicts(
                *interval,
                state.handle,
                profile.min_gap_mm(),
            )
        }) {
            return stop;
        }
        match self.handoffs_deny_claims(
            state.handle,
            profile.min_gap_mm(),
            &claims,
            (*state, target),
        ) {
            Some(false) => {}
            Some(true) => return stop,
            None => return AdmissionPreview::Unprovable,
        }
        let window = required.saturating_add(profile.min_gap_mm());
        let leader_gap = self.derived.occupancy.leader_gap(
            state.handle,
            &compiled.edges,
            state.route_edge_index as usize,
            state.progress_mm,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            LeaderQueryHorizon::new(window, window),
        );
        if leader_gap.is_some_and(|gap| {
            gap < i64::from(required).saturating_add(i64::from(profile.min_gap_mm()))
        }) {
            return stop;
        }
        if let Some(next_gate) = compiled.gate_hops.iter().copied().find(|item| *item > hop) {
            let Some(boundary) =
                crate::DownstreamRoutePoint::new(next_gate.saturating_add(1), 0, 0)
            else {
                return AdmissionPreview::Unprovable;
            };
            if plan.target() > boundary {
                return stop;
            }
        }
        match self.claim_blocked_by_parking_or_waiting(
            state,
            compiled,
            hop,
            candidate_rank.update_sequence(),
            plan.target(),
        ) {
            Ok(true) => stop,
            Ok(false) => AdmissionPreview::Clear,
            Err(AdmissionPreview::Alloc) => AdmissionPreview::Alloc,
            Err(_) => AdmissionPreview::Unprovable,
        }
    }

    /// 排在候选前面、并且这一拍真能占上的下游声明。没申请到的不算占用。
    pub(super) fn earlier_downstream_blocks(
        self,
        candidate_rank: ContenderRank,
        claims: &[DownstreamInterval],
        gap_mm: u32,
        blocked: AdmissionPreview,
        overlay: CandidateOverlay<'_>,
    ) -> AdmissionPreview {
        let staged = match self.acquisitions_before(candidate_rank, overlay) {
            Ok(staged) => staged,
            Err(preview) => return preview,
        };
        if claims.iter().any(|interval| {
            staged
                .intervals
                .iter()
                .any(|(staged_interval, staged_gap)| {
                    intervals_conflict(*interval, gap_mm, *staged_interval, *staged_gap)
                })
        }) {
            blocked
        } else {
            AdmissionPreview::Clear
        }
    }

    /// 名次更靠前、并且把更前面的人这一拍已经占上的路口和下游算进去之后仍然占得上的声明。
    pub(super) fn acquisitions_before(
        self,
        rank: ContenderRank,
        overlay: CandidateOverlay<'_>,
    ) -> Result<StagedAcquire, AdmissionPreview> {
        self.replay_acquisitions(Some(rank), None, overlay, |_, outcome| match outcome {
            AdmissionPreview::Clear | AdmissionPreview::Stop(_) => Ok(()),
            other => Err(other),
        })
    }

    /// 本拍能占上路口的已有申请者及其入口。`newcomer` 是还没提交的新车自己的申请。
    /// 算不清的申请者按占不上处理，与正式步进一致。
    pub(crate) fn granted_requests(
        self,
        incoming: &[ApproachNote],
        newcomer: Option<NewcomerRequest<'_>>,
    ) -> Result<Vec<(crate::VehicleHandle, u32)>, PlacementMotionError> {
        let mut granted = Vec::new();
        let overlay = CandidateOverlay {
            incoming,
            obstacle: newcomer.map(|newcomer| newcomer.state),
        };
        self.replay_acquisitions(
            None,
            newcomer,
            overlay,
            |contender, outcome| match outcome {
                AdmissionPreview::Clear => {
                    granted
                        .try_reserve(1)
                        .map_err(|_| AdmissionPreview::Alloc)?;
                    granted.push((contender.vehicle, contender.hop));
                    Ok(())
                }
                AdmissionPreview::Alloc => Err(AdmissionPreview::Alloc),
                AdmissionPreview::Stop(_)
                | AdmissionPreview::Undecided(_)
                | AdmissionPreview::Unprovable => Ok(()),
            },
        )
        .map_err(|_| PlacementMotionError::Alloc)?;
        Ok(granted)
    }

    /// 按名次逐个求申请者能不能占上，占上的计入后面各车的判断。`before` 为空时求全部
    /// 申请者。每个已有申请者的结果交给 `visit`，它返回错误时停止。
    fn replay_acquisitions(
        self,
        before: Option<ContenderRank>,
        newcomer: Option<NewcomerRequest<'_>>,
        overlay: CandidateOverlay<'_>,
        mut visit: impl FnMut(ZoneContender, AdmissionPreview) -> Result<(), AdmissionPreview>,
    ) -> Result<StagedAcquire, AdmissionPreview> {
        note_acquisition_replay();
        let newcomer_ranks = newcomer.map_or(&[][..], |newcomer| newcomer.ranks);
        let mut earlier = Vec::new();
        note_admission_scratch();
        let lists = self.derived.spawn_contenders.read_all_zones();
        let contender_count = lists.iter().fold(newcomer_ranks.len(), |count, list| {
            count.saturating_add(list.len())
        });
        if crate::kernel::placement::admission_reserve_denied(
            crate::kernel::placement::AdmissionReserve::Order,
        ) || earlier.try_reserve(contender_count).is_err()
        {
            return Err(AdmissionPreview::Alloc);
        }
        for (zone, list) in lists.iter().enumerate() {
            for contender in list {
                if before.is_none_or(|rank| contender.rank.sorts_before(rank)) {
                    earlier.push((zone, *contender));
                }
            }
        }
        for (zone, rank, hop) in newcomer_ranks {
            earlier.push((
                *zone,
                ZoneContender {
                    rank: *rank,
                    vehicle: crate::kernel::held_approach::NEW_VEHICLE,
                    hop: *hop,
                },
            ));
        }
        sort_ranked_contenders(&mut earlier)?;
        let mut staged = StagedAcquire {
            intervals: Vec::new(),
            zones: Vec::new(),
        };
        let mut cursor = 0usize;
        while cursor < earlier.len() {
            let vehicle = earlier[cursor].1.vehicle;
            let hop = earlier[cursor].1.hop;
            let start = cursor;
            while cursor < earlier.len()
                && earlier[cursor].1.vehicle == vehicle
                && earlier[cursor].1.hop == hop
            {
                cursor = cursor.saturating_add(1);
            }
            let group = &earlier[start..cursor];
            if group.iter().any(|(zone, _)| staged.zones.contains(zone)) {
                continue;
            }
            let (zone, contender) = group[0];
            if let Some(newcomer) = newcomer
                && contender.vehicle == crate::kernel::held_approach::NEW_VEHICLE
            {
                // 新车自己的结果在预检时已经算出，这里只让它占住该占的。
                if newcomer.granted {
                    for (group_zone, _) in group {
                        push_staged(&mut staged.zones, *group_zone)?;
                    }
                    for interval in newcomer.claims {
                        push_staged(&mut staged.intervals, (*interval, newcomer.gap_mm))?;
                    }
                }
                continue;
            }
            let outcome = self.earlier_request(contender, zone, &staged, overlay);
            let granted = matches!(outcome, AdmissionPreview::Clear);
            visit(contender, outcome)?;
            if !granted {
                continue;
            }
            if staged.zones.try_reserve(group.len()).is_err() {
                return Err(AdmissionPreview::Alloc);
            }
            for (group_zone, _) in group {
                staged.zones.push(*group_zone);
            }
            let Some(state) = self.vehicle_state(contender.vehicle) else {
                continue;
            };
            if state.status != VehicleStatus::Active {
                continue;
            }
            let Some(profile) = self
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(state.profile)
            else {
                return Err(AdmissionPreview::Unprovable);
            };
            let ClaimRead::Open(intervals) = self.claim_intervals(
                &state,
                contender.hop,
                contender.rank.update_sequence(),
                overlay.obstacle,
            )?
            else {
                continue;
            };
            if intervals.is_empty() {
                continue;
            }
            if crate::kernel::placement::admission_reserve_denied(
                crate::kernel::placement::AdmissionReserve::Downstream,
            ) || staged.intervals.try_reserve(intervals.len()).is_err()
            {
                return Err(AdmissionPreview::Alloc);
            }
            for interval in intervals {
                staged.intervals.push((interval, profile.min_gap_mm()));
            }
        }
        Ok(staged)
    }

    pub(super) fn claim_intervals(
        self,
        state: &VehicleState,
        hop: u32,
        update_sequence: u32,
        obstacle: Option<&VehicleState>,
    ) -> Result<ClaimRead, AdmissionPreview> {
        let Some(compiled) = self.compiled_route(state.route) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let Some(hop_index) = usize::try_from(hop).ok() else {
            return Err(AdmissionPreview::Unprovable);
        };
        let Some(range) = compiled.conflict_gate_ranges.get(hop_index).copied() else {
            return Err(AdmissionPreview::Unprovable);
        };
        if range.len == 0 {
            return Ok(ClaimRead::Open(Vec::new()));
        }
        let Ok(maneuver_index) = u32::try_from(compiled.maneuvers.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("tick:2699");
            |entry| entry.exit_route_edge_index <= hop
        })) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let Some(passage) = crate::ConflictPassageRange::new(
            state.route,
            maneuver_index,
            hop,
            range.start,
            range.len,
        ) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let plan = match self.reservation_downstream_claim_plan(passage, *state) {
            Ok(plan) => plan,
            Err(ConflictAcquireError::NoGrant(_)) => return Ok(ClaimRead::NoGrant),
            Err(_) => return Err(AdmissionPreview::Unprovable),
        };
        let mut claims = Vec::new();
        if crate::kernel::placement::admission_reserve_denied(
            crate::kernel::placement::AdmissionReserve::Downstream,
        ) || claims.try_reserve(plan.raw_interval_capacity()).is_err()
        {
            return Err(AdmissionPreview::Alloc);
        }
        if self
            .derive_reservation_downstream_claims_from_plan(plan, &mut claims)
            .is_err()
        {
            return Err(AdmissionPreview::Unprovable);
        }
        let target = plan.target();
        let required = match distance_to_occurrence_progress(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            target.route_edge_index() as usize,
            target.progress_mm(),
        ) {
            Some(BoundedDistance::Finite(value)) => value,
            Some(BoundedDistance::BeyondFinite) => return Ok(ClaimRead::NoGrant),
            None => return Err(AdmissionPreview::Unprovable),
        };
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        match self.handoffs_deny_claims(
            state.handle,
            profile.min_gap_mm(),
            &claims,
            (*state, target),
        ) {
            Some(false) => {}
            Some(true) => return Ok(ClaimRead::NoGrant),
            None => return Err(AdmissionPreview::Unprovable),
        }
        let leader_gap = self.derived.occupancy.leader_gap(
            state.handle,
            &compiled.edges,
            state.route_edge_index as usize,
            state.progress_mm,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            LeaderQueryHorizon::new(u32::MAX, u32::MAX),
        );
        if leader_gap.is_some_and(|gap| {
            gap < i64::from(required).saturating_add(i64::from(profile.min_gap_mm()))
        }) {
            return Ok(ClaimRead::NoGrant);
        }
        if let Some(next_gate) = compiled.gate_hops.iter().copied().find(|item| *item > hop) {
            let Some(boundary) =
                crate::DownstreamRoutePoint::new(next_gate.saturating_add(1), 0, 0)
            else {
                return Err(AdmissionPreview::Unprovable);
            };
            if target > boundary {
                return Ok(ClaimRead::NoGrant);
            }
        }
        if self.claim_blocked_by_parking_or_waiting(
            state,
            compiled,
            hop,
            update_sequence,
            target,
        )? {
            return Ok(ClaimRead::NoGrant);
        }
        if let Some(obstacle) = obstacle
            && self.obstacle_blocks_claims(&claims, profile.min_gap_mm(), obstacle)?
        {
            return Ok(ClaimRead::NoGrant);
        }
        Ok(ClaimRead::Open(claims))
    }

    /// 这一拍会申请、且下游和候选声明重叠的车。算不清的跳过。分配失败往外传。
    pub(crate) fn contenders_sharing_downstream(
        self,
        claims: &[DownstreamInterval],
        claim_gap_mm: u32,
    ) -> Result<Vec<crate::VehicleHandle>, PlacementMotionError> {
        if claims.is_empty() {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        let lists = self.derived.spawn_contenders.read_all_zones();
        let zone_count = lists.len();
        let mut zone_index = 0usize;
        while zone_index < zone_count {
            let zone = zone_index;
            zone_index = zone_index.saturating_add(1);
            let len = self
                .derived
                .spawn_contenders
                .best
                .get(zone)
                .map(|list| list.len())
                .unwrap_or(0);
            let mut item = 0usize;
            while item < len {
                let Some(contender) = self
                    .derived
                    .spawn_contenders
                    .best
                    .get(zone)
                    .and_then(|list| list.get(item))
                    .copied()
                else {
                    break;
                };
                item = item.saturating_add(1);
                if found.contains(&contender.vehicle) {
                    continue;
                }
                let Some(state) = self.vehicle_state(contender.vehicle) else {
                    continue;
                };
                if state.status != VehicleStatus::Active {
                    continue;
                }
                let gap = self
                    .binding
                    .revision
                    .traffic()
                    .relations()
                    .vehicle_profile(state.profile)
                    .map(|profile| profile.min_gap_mm())
                    .unwrap_or(0);
                match self.claim_intervals(
                    &state,
                    contender.hop,
                    contender.rank.update_sequence(),
                    None,
                ) {
                    Ok(ClaimRead::Open(theirs)) => {
                        let overlaps = theirs.iter().any(|interval| {
                            claims.iter().any(|claim| {
                                intervals_conflict(*claim, claim_gap_mm, *interval, gap)
                            })
                        });
                        if overlaps {
                            found
                                .try_reserve(1)
                                .map_err(|_| PlacementMotionError::Alloc)?;
                            found.push(contender.vehicle);
                        }
                    }
                    Ok(ClaimRead::NoGrant) => {}
                    Err(AdmissionPreview::Alloc) => return Err(PlacementMotionError::Alloc),
                    Err(_) => {}
                }
            }
        }
        Ok(found)
    }

    /// 车身沿路线从后杠铺到前杠。半开区间；贴在一点上的零长度不占下游。
    pub(super) fn body_intervals(
        self,
        state: &VehicleState,
    ) -> Result<Vec<DownstreamInterval>, AdmissionPreview> {
        let Some(compiled) = self.compiled_route(state.route) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let Ok(index) = usize::try_from(state.route_edge_index) else {
            return Err(AdmissionPreview::Unprovable);
        };
        let mut intervals = Vec::new();
        note_admission_scratch();
        let slots = body_interval_slots(state.length_mm);
        note_body_reserve(slots);
        if intervals.try_reserve(slots).is_err() {
            return Err(AdmissionPreview::Alloc);
        }
        let walked = for_each_occupancy_interval(
            lengths,
            &compiled.edges,
            index,
            state.progress_mm,
            state.length_mm,
            |edge, start_mm, end_mm| {
                if let Some(interval) = DownstreamInterval::new(edge, start_mm, end_mm) {
                    intervals.push(interval);
                }
            },
        );
        if walked.is_none() {
            return Err(AdmissionPreview::Unprovable);
        }
        Ok(intervals)
    }

    /// 已有声明和这辆还没提交的车身，在同一条边上叠住或间距小于最小跟车间隙。
    pub(super) fn obstacle_blocks_claims(
        self,
        claims: &[DownstreamInterval],
        claim_gap_mm: u32,
        obstacle: &VehicleState,
    ) -> Result<bool, AdmissionPreview> {
        if claims.is_empty() {
            return Ok(false);
        }
        let body = self.body_intervals(obstacle)?;
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(obstacle.profile)
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        let body_gap_mm = profile.min_gap_mm();
        Ok(claims.iter().any(|claim| {
            body.iter()
                .any(|occupied| intervals_conflict(*claim, claim_gap_mm, *occupied, body_gap_mm))
        }))
    }

    /// 已预约车位，或下一拍预览真正会用上的排队停车点，挡住这段声明。
    pub(super) fn claim_blocked_by_parking_or_waiting(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        hop: u32,
        update_sequence: u32,
        target: crate::DownstreamRoutePoint,
    ) -> Result<bool, AdmissionPreview> {
        if self.reserved_parking_blocks_claim(state, target)? {
            return Ok(true);
        }
        let Some(stop_hop) = self.next_tick_waiting_stop_hop(state, compiled, update_sequence)?
        else {
            return Ok(false);
        };
        if stop_hop <= hop {
            return Ok(false);
        }
        let Some(boundary) = crate::DownstreamRoutePoint::new(stop_hop.saturating_add(1), 0, 0)
        else {
            return Err(AdmissionPreview::Unprovable);
        };
        Ok(target > boundary)
    }
}

fn push_staged<T>(items: &mut Vec<T>, value: T) -> Result<(), AdmissionPreview> {
    items.try_reserve(1).map_err(|_| AdmissionPreview::Alloc)?;
    items.push(value);
    Ok(())
}
