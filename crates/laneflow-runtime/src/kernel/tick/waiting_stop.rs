use super::kinematics::{MotionReach, nearer_induced};
use super::{
    AdmissionPreview, ClaimRead, IncomingPressure, PlacementMotionError, WaitingGrant,
    YieldAdmission,
};
#[cfg(any(test, feature = "placement-fixtures"))]
use super::{EXCLUSION_CALLS, EXCLUSION_WORK};
use crate::VehicleState;
use crate::kernel::conflict::{ApproachEstimate, DownstreamInterval, intervals_conflict};
use crate::kernel::phase::NewVehicle;
use crate::kernel::state::ApproachNote;
use crate::kernel::tables::{CompiledRoute, distance_to_occurrence_start};
use laneflow_static_network::BoundedDistance;

impl<'a> crate::kernel::phase::StepReadView<'a> {
    /// 格点到达去掉这辆车自己。只读这个格子留下的两名车，不随更后面的人变长。
    /// 格点不存在或按需求值不成立时返回 `None`，调用方按不可证明处理。
    pub(super) fn approach_excluding_subject(
        self,
        cell: usize,
        address: crate::ConflictPassageAddress,
        subject: crate::VehicleHandle,
    ) -> Option<ApproachEstimate> {
        #[cfg(any(test, feature = "placement-fixtures"))]
        {
            EXCLUSION_CALLS.with(|count| count.set(count.get().saturating_add(1)));
            EXCLUSION_WORK.with(|count| count.set(count.get().saturating_add(1)));
        }
        self.contender_cell(cell, address)
            .ok()
            .flatten()
            .map(|slot| slot.value_excluding(subject))
    }

    /// 新车这一拍自己的停车点、占得上的下游，以及其后须留出的间距。整次生成只算一遍。
    pub(crate) fn candidate_hold(
        self,
        candidate: &VehicleState,
        update_sequence: u32,
        first_hop: Option<u32>,
        incoming: &[ApproachNote],
    ) -> Result<(Option<u32>, Vec<DownstreamInterval>, u32), PlacementMotionError> {
        let blocked = match self.admission_stop(candidate, update_sequence, incoming) {
            AdmissionPreview::Clear => None,
            AdmissionPreview::Stop(stop) | AdmissionPreview::Undecided(stop) => Some(stop.hop),
            AdmissionPreview::Unprovable => return Err(PlacementMotionError::Unprovable),
            AdmissionPreview::Alloc => return Err(PlacementMotionError::Alloc),
        };
        let Some(hop) = first_hop.filter(|hop| blocked.is_none_or(|stop| *hop < stop)) else {
            return Ok((blocked, Vec::new(), 0));
        };
        match self.claim_intervals(candidate, hop, None) {
            Ok(ClaimRead::Open(claims, gap_mm)) => Ok((blocked, claims, gap_mm)),
            Ok(ClaimRead::NoGrant) => Ok((blocked, Vec::new(), 0)),
            Err(AdmissionPreview::Alloc) => Err(PlacementMotionError::Alloc),
            Err(_) => Err(PlacementMotionError::Unprovable),
        }
    }

    /// 新车的接近或更优先的名次，会不会在这一拍给这辆已有车多加一个停车点。
    pub(crate) fn incoming_hard_stop(
        self,
        existing: &VehicleState,
        existing_sequence: u32,
        pressure: IncomingPressure<'_>,
    ) -> Result<Option<crate::kernel::waiting::WaitingStopConstraint>, PlacementMotionError> {
        let Some(compiled) = self.compiled_route(existing.route) else {
            return Ok(None);
        };
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(existing.profile)
        else {
            return Err(PlacementMotionError::Unprovable);
        };
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let reach = MotionReach::from_tick(existing.speed_mm_s, profile.max_accel(), delta_s);
        let first_hop = if existing.progress_mm == 0 && existing.carry_um == 0 {
            existing.route_edge_index.saturating_sub(1)
        } else {
            existing.route_edge_index
        };
        let candidate_blocked_at = pressure.candidate_blocked_at;
        let candidate_claims = pressure.candidate_claims;
        let candidate_gap = pressure.candidate_gap_mm;
        let candidate_reaches =
            |gate: u32| candidate_blocked_at.is_none_or(|blocked| gate < blocked);
        let mut conflict_stop = None;
        let mut index = compiled.conflicts.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("tick:3197");
            |entry| entry.admission_hop < first_hop
        });
        while index < compiled.conflicts.len() {
            let hop = compiled.conflicts[index].admission_hop;
            let Some(stop_index) = usize::try_from(hop).ok().and_then(|hop| hop.checked_add(1))
            else {
                return Err(PlacementMotionError::Unprovable);
            };
            let Some(distance) = distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                existing.route_edge_index as usize,
                existing.progress_mm,
                stop_index,
            ) else {
                return Err(PlacementMotionError::Unprovable);
            };
            let within = match distance {
                BoundedDistance::Finite(mm) => reach.is_none_or(|reach| !reach.excludes(mm)),
                BoundedDistance::BeyondFinite => false,
            };
            if !within || self.hop_is_restrictive(compiled, hop, existing.profile) {
                break;
            }
            let stop = crate::kernel::waiting::WaitingStopConstraint { distance, hop };
            let displaced = pressure.ranks.iter().any(|(zone, rank, candidate_hop)| {
                candidate_reaches(*candidate_hop)
                    && compiled.conflicts[index..]
                        .iter()
                        .take_while(|entry| entry.admission_hop == hop)
                        .any(|entry| entry.zone.index() == *zone)
                    && self
                        .derived
                        .spawn_contenders
                        .read_zone(*zone)
                        .is_some_and(|list| {
                            list.iter().any(|best| {
                                best.vehicle == existing.handle && rank.sorts_before(best.rank)
                            })
                        })
            });
            if displaced {
                conflict_stop = Some(stop);
                break;
            }
            match self.claim_intervals(existing, hop, None) {
                Ok(ClaimRead::NoGrant) => {}
                Ok(ClaimRead::Open(..)) => {
                    // 新车占用的空间使它占不上，或者新车计入它的叠放序列，声明随之改变。
                    let new = NewVehicle {
                        state: pressure.candidate,
                        update_sequence: pressure.candidate_sequence,
                    };
                    let (old_claims, gap_mm) = match self.claim_intervals(existing, hop, Some(new))
                    {
                        Ok(ClaimRead::Open(claims, gap_mm)) => (claims, gap_mm),
                        Ok(ClaimRead::NoGrant) => {
                            conflict_stop = Some(stop);
                            break;
                        }
                        Err(AdmissionPreview::Alloc) => {
                            return Err(PlacementMotionError::Alloc);
                        }
                        Err(_) => return Err(PlacementMotionError::Unprovable),
                    };
                    if let Some(old_rank) =
                        self.candidate_rank(compiled, hop, index, existing, existing_sequence)
                    {
                        let candidate_ahead =
                            pressure.ranks.iter().any(|(_, rank, candidate_hop)| {
                                candidate_reaches(*candidate_hop) && rank.sorts_before(old_rank)
                            });
                        if candidate_ahead
                            && !candidate_claims.is_empty()
                            && old_claims.iter().any(|interval| {
                                candidate_claims.iter().any(|candidate_interval| {
                                    intervals_conflict(
                                        *interval,
                                        gap_mm,
                                        *candidate_interval,
                                        candidate_gap,
                                    )
                                })
                            })
                        {
                            conflict_stop = Some(stop);
                            break;
                        }
                    }
                }
                Err(AdmissionPreview::Alloc) => return Err(PlacementMotionError::Alloc),
                Err(_) => {}
            }
            let protected = self
                .candidate_rank(compiled, hop, index, existing, existing_sequence)
                .is_some_and(|rank| rank.is_protected());
            if !protected {
                match (
                    self.yield_outcome(existing, compiled, hop, index, &[]),
                    self.yield_outcome(existing, compiled, hop, index, pressure.approaches),
                ) {
                    (YieldAdmission::Clear, YieldAdmission::Stop) => {
                        conflict_stop = Some(stop);
                        break;
                    }
                    (YieldAdmission::Clear, YieldAdmission::Unprovable) => {
                        return Err(PlacementMotionError::Unprovable);
                    }
                    _ => {}
                }
            }
            while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop
            {
                index = index.saturating_add(1);
            }
        }
        let waiting_stop = self.induced_waiting_stop(
            existing,
            existing_sequence,
            profile.min_gap_mm(),
            reach,
            candidate_blocked_at,
            pressure,
        )?;
        Ok(nearer_induced(conflict_stop, waiting_stop))
    }

    /// 排队入口不必同时是冲突入口。新车抢走名额时，按这辆旧车自己的入口复核。
    pub(super) fn induced_waiting_stop(
        self,
        existing: &VehicleState,
        existing_sequence: u32,
        min_gap_mm: u32,
        reach: Option<MotionReach>,
        candidate_blocked_at: Option<u32>,
        pressure: IncomingPressure<'_>,
    ) -> Result<Option<crate::kernel::waiting::WaitingStopConstraint>, PlacementMotionError> {
        let Some(compiled) = self.compiled_route(existing.route) else {
            return Ok(None);
        };
        let Some((zone, waiting_hop, entrant)) = pressure.waiting else {
            return Ok(None);
        };
        if candidate_blocked_at.is_some_and(|blocked| waiting_hop >= blocked) {
            return Ok(None);
        }
        let first_hop = if existing.progress_mm == 0 && existing.carry_um == 0 {
            existing.route_edge_index.saturating_sub(1)
        } else {
            existing.route_edge_index
        };
        let Some(occurrence) = compiled
            .waiting
            .iter()
            .copied()
            .find(|entry| entry.zone.index() == zone && entry.entry_hop >= first_hop)
        else {
            return Ok(None);
        };
        let hop = occurrence.entry_hop;
        let Some(stop_index) = usize::try_from(hop).ok().and_then(|hop| hop.checked_add(1)) else {
            return Err(PlacementMotionError::Unprovable);
        };
        let Some(distance) = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            existing.route_edge_index as usize,
            existing.progress_mm,
            stop_index,
        ) else {
            return Err(PlacementMotionError::Unprovable);
        };
        let within = match distance {
            BoundedDistance::Finite(mm) => reach.is_none_or(|reach| !reach.excludes(mm)),
            BoundedDistance::BeyondFinite => false,
        };
        if !within || self.hop_is_restrictive(compiled, hop, existing.profile) {
            return Ok(None);
        }
        let BoundedDistance::Finite(approach) = distance else {
            return Ok(None);
        };
        let without = self.waiting_grant(
            existing,
            occurrence,
            approach,
            existing_sequence,
            min_gap_mm,
            None,
        );
        let with = self.waiting_grant(
            existing,
            occurrence,
            approach,
            existing_sequence,
            min_gap_mm,
            Some(entrant),
        );
        if matches!(
            (without, with),
            (WaitingGrant::Granted, WaitingGrant::Denied)
        ) {
            Ok(Some(crate::kernel::waiting::WaitingStopConstraint {
                distance,
                hop,
            }))
        } else {
            Ok(None)
        }
    }

    pub(super) fn waiting_hop_admission(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        occurrence_index: usize,
        gate_distance: BoundedDistance,
        candidate_sequence: u32,
        min_gap_mm: u32,
    ) -> AdmissionPreview {
        let Some(occurrence) = compiled.waiting.get(occurrence_index).copied() else {
            return AdmissionPreview::Unprovable;
        };
        let stop_here = AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
            distance: gate_distance,
            hop: occurrence.entry_hop,
        });
        let Some(approach_mm) = (|| {
            let BoundedDistance::Finite(mm) = gate_distance else {
                return None;
            };
            Some(mm)
        })() else {
            return AdmissionPreview::Unprovable;
        };
        let granted = match self.waiting_grant(
            state,
            occurrence,
            approach_mm,
            candidate_sequence,
            min_gap_mm,
            None,
        ) {
            WaitingGrant::Granted => true,
            WaitingGrant::Denied => false,
            WaitingGrant::Unprovable => return AdmissionPreview::Unprovable,
        };
        if !granted {
            return stop_here;
        }
        let Some(next) = compiled
            .waiting
            .get(occurrence_index.saturating_add(1))
            .copied()
        else {
            return AdmissionPreview::Clear;
        };
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let Some(preview) =
            self.preview_active_vehicle_with_waiting_stop(*state, delta_s, None, None)
        else {
            return AdmissionPreview::Unprovable;
        };
        if preview.next.route_edge_index <= next.entry_hop {
            return AdmissionPreview::Clear;
        }
        let Some(stop_index) = usize::try_from(next.entry_hop)
            .ok()
            .and_then(|hop| hop.checked_add(1))
        else {
            return AdmissionPreview::Unprovable;
        };
        let Some(distance) = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            stop_index,
        ) else {
            return AdmissionPreview::Unprovable;
        };
        let BoundedDistance::Finite(_) = distance else {
            return AdmissionPreview::Unprovable;
        };
        AdmissionPreview::Undecided(crate::kernel::waiting::WaitingStopConstraint {
            distance,
            hop: next.entry_hop,
        })
    }

    pub(super) fn waiting_grant(
        self,
        state: &VehicleState,
        occurrence: crate::kernel::tables::WaitingOccurrence,
        approach_mm: u32,
        candidate_sequence: u32,
        min_gap_mm: u32,
        extra: Option<crate::kernel::state::WaitingEntrant>,
    ) -> WaitingGrant {
        let zone_index = occurrence.zone.index();
        let Some(zone_state) = self.committed.waiting_zones.get(zone_index) else {
            return WaitingGrant::Unprovable;
        };
        let Some(zone) = self
            .binding
            .revision
            .traffic()
            .relations()
            .waiting_zone(occurrence.zone)
        else {
            return WaitingGrant::Unprovable;
        };
        // R6-2 复审修：拍初已占存储读派生聚合（与队列链同维护的 O(1) 读，
        // 原逐成员遍历的 Unprovable 保守语义由异常哨兵保留）。
        let Some(mut used) = self
            .derived
            .waiting_occupied_storage_mm
            .get(zone_index)
            .filter(|used| **used != u64::MAX)
            .copied()
        else {
            return WaitingGrant::Unprovable;
        };
        let mut occupancy = zone_state.occupancy;
        let Some(entrants) = self.derived.spawn_contenders.read_waiting(zone_index) else {
            return WaitingGrant::Unprovable;
        };
        let mut extra = extra;
        let mut cursor = 0usize;
        loop {
            let listed = entrants.get(cursor).copied();
            let extra_first = match (extra, listed) {
                (Some(next), Some(listed)) => {
                    (next.approach_mm, next.update_sequence)
                        <= (listed.approach_mm, listed.update_sequence)
                }
                (Some(_), None) => true,
                _ => false,
            };
            let Some(entrant) = (if extra_first {
                extra.take()
            } else {
                cursor = cursor.saturating_add(1);
                listed
            }) else {
                break;
            };
            let closer = entrant.approach_mm < approach_mm
                || (entrant.approach_mm == approach_mm
                    && entrant.update_sequence < candidate_sequence);
            if !closer {
                break;
            }
            if occupancy >= zone.max_occupancy() {
                continue;
            }
            let gap = if occupancy == 0 {
                0
            } else {
                u64::from(entrant.min_gap_mm)
            };
            let Some(next_used) = used
                .checked_add(gap)
                .and_then(|value| value.checked_add(u64::from(entrant.length_mm)))
            else {
                return WaitingGrant::Unprovable;
            };
            if next_used > u64::from(occurrence.storage_length_mm) {
                continue;
            }
            used = next_used;
            occupancy = occupancy.saturating_add(1);
        }
        if occupancy >= zone.max_occupancy() {
            return WaitingGrant::Denied;
        }
        let gap = if occupancy == 0 {
            0
        } else {
            u64::from(min_gap_mm)
        };
        let Some(required) = used
            .checked_add(gap)
            .and_then(|value| value.checked_add(u64::from(state.length_mm)))
        else {
            return WaitingGrant::Unprovable;
        };
        if required > u64::from(occurrence.storage_length_mm) {
            WaitingGrant::Denied
        } else {
            WaitingGrant::Granted
        }
    }
}
