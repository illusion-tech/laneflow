//! 已验证的 Waiting/Conflict 转移到唯一公开事件批次的投影。

use super::conflict_tick::ConflictInvariant;
use laneflow_static_contract::{ManeuverGateOrdinal, WaitingZoneOrdinal};

use crate::{
    ConflictPassageOccurrenceLocator, ConflictPassageRange, DownstreamRoutePoint,
    ManeuverTraversalPhase, RouteHandle, StepError, VehicleHandle, WaitingProjectionReason,
    WaitingRouteAnchor,
};

/// 事件的语义 Gate/机动出现记录和实际触发位置。车尾事件不锚回已驶过的入口。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrafficTransitionAnchor {
    route: RouteHandle,
    maneuver_occurrence_index: u32,
    hop: u32,
    position: DownstreamRoutePoint,
}

impl TrafficTransitionAnchor {
    /// 由 Waiting 路线锚点构造转移锚点；触发位置取该 Gate 之后下一 hop 起点。
    pub(crate) fn at_gate(anchor: WaitingRouteAnchor) -> Self {
        Self {
            route: anchor.route,
            maneuver_occurrence_index: anchor.maneuver_occurrence_index,
            hop: anchor.hop,
            position: DownstreamRoutePoint::new(
                anchor.hop.checked_add(1).expect("checked Gate hop"),
                0,
                0,
            )
            .expect("canonical Gate position"),
        }
    }

    /// 锚点所属路线句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.route
    }
    /// 语义机动出现记录下标。
    #[must_use]
    pub const fn maneuver_occurrence_index(self) -> u32 {
        self.maneuver_occurrence_index
    }
    /// 语义 hop 下标。
    #[must_use]
    pub const fn hop(self) -> u32 {
        self.hop
    }
    /// 实际触发位置。
    #[must_use]
    pub const fn position(self) -> DownstreamRoutePoint {
        self.position
    }
}

/// 一次成功固定步进实际提交的领域转移；Grant 仅暂存而未过门时没有资源事件。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrafficTransitionKind {
    /// 前保险杠被投影到等待区入口边界停止，未取得准入。
    ProjectionApplied {
        /// 被投影到的等待区序号。
        zone: WaitingZoneOrdinal,
        /// 触发投影的原因。
        reason: WaitingProjectionReason,
    },
    /// 车辆在本拍越过一道机动 Gate。
    GateCrossed {
        /// 被越过的机动 Gate 序号。
        gate: ManeuverGateOrdinal,
    },
    /// 车辆释放等待区 membership（前沿越过 release hop）。
    WaitingLeft {
        /// 被离开的等待区序号。
        zone: WaitingZoneOrdinal,
        /// 该 membership 的准入序号。
        admission_sequence: u64,
    },
    /// 车辆取得等待区准入并进入。
    WaitingEntered {
        /// 进入的等待区序号。
        zone: WaitingZoneOrdinal,
        /// 本拍分配的准入序号。
        admission_sequence: u64,
    },
    /// 车辆过门后取得冲突 passage 预约。
    ReservationAcquired {
        /// 取得的冲突 passage 区间。
        passage_range: ConflictPassageRange,
    },
    /// 车头进入冲突 passage。
    ConflictEntered {
        /// 进入的冲突 passage 出现记录。
        passage: ConflictPassageOccurrenceLocator,
    },
    /// 车尾清空冲突 passage。
    ConflictCleared {
        /// 清空的冲突 passage 出现记录。
        passage: ConflictPassageOccurrenceLocator,
    },
    /// 车辆释放所持冲突 passage 预约。
    ReservationReleased {
        /// 释放的冲突 passage 区间。
        passage_range: ConflictPassageRange,
    },
    /// 机动遍历完成；无冲突预留的机动在车头越过出口边即发（车尾可能仍在
    /// 机动内部），有预留的机动按其 coverage 清空判定。
    ManeuverTraversalCompleted {
        /// 完成的机动出现记录下标。
        maneuver_occurrence_index: u32,
    },
}

impl TrafficTransitionKind {
    fn order(self) -> (u8, u32, u32, u32) {
        match self {
            Self::ProjectionApplied { zone, .. } => (0, zone.raw(), 0, 0),
            Self::GateCrossed { gate } => (1, gate.raw(), 0, 0),
            Self::WaitingLeft { zone, .. } => (2, zone.raw(), 0, 0),
            Self::WaitingEntered { zone, .. } => (3, zone.raw(), 0, 0),
            Self::ReservationAcquired { .. } => (4, 0, 0, 0),
            Self::ConflictEntered { passage } | Self::ConflictCleared { passage } => {
                let address = passage.address();
                (
                    if matches!(self, Self::ConflictEntered { .. }) {
                        5
                    } else {
                        6
                    },
                    address.zone().raw(),
                    address.stream().raw(),
                    address.passage_local_index(),
                )
            }
            Self::ReservationReleased { .. } => (7, 0, 0, 0),
            Self::ManeuverTraversalCompleted { .. } => (8, 0, 0, 0),
        }
    }
}

/// 刚完成成功固定步进的统一交通转移事件。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrafficTransitionEvent {
    pub(crate) tick: u64,
    pub(crate) vehicle: VehicleHandle,
    pub(crate) vehicle_update_sequence: u32,
    pub(crate) anchor: TrafficTransitionAnchor,
    pub(crate) kind: TrafficTransitionKind,
}

impl TrafficTransitionEvent {
    /// 提交本事件的成功固定步进序号。
    #[must_use]
    pub const fn tick(self) -> u64 {
        self.tick
    }
    /// 触发事件的车辆句柄。
    #[must_use]
    pub const fn vehicle(self) -> VehicleHandle {
        self.vehicle
    }
    /// 该车在本拍 live-order 中的更新序号。
    #[must_use]
    pub const fn vehicle_update_sequence(self) -> u32 {
        self.vehicle_update_sequence
    }
    /// 转移锚点。
    #[must_use]
    pub const fn anchor(self) -> TrafficTransitionAnchor {
        self.anchor
    }
    /// 转移类别。
    #[must_use]
    pub const fn kind(self) -> TrafficTransitionKind {
        self.kind
    }
}

#[cfg(test)]
std::thread_local! {
    static TRANSITION_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: TRANSITION_VISITS);

impl crate::kernel::phase::StepWorkspace<'_> {
    /// 把本拍已验证转移暂存为规范排序的事件批次；失败时清空暂存，已发布批次不受影响。
    pub(crate) fn stage_transition_events(
        &mut self,
        updates: &super::motion_updates::MotionUpdates,
        tick: u64,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), StepError> {
        // prepare_waiting_step 已清空暂存；一遍验证并生成，容量按已发出的事件摊还增长，
        // 稳态复用上拍容量。增长失败只记下，遍历照常走完：验证错误先于分配错误公开。
        // 提交阶段仍发布空批次，替换上一拍的事件。
        let mut events = std::mem::take(&mut self.workspace.staged_transition_events);
        let parallel = execution
            .filter(|resources| {
                resources.coordinator_parallel()
                    && updates.resource_rows().len() >= TRANSITION_PARALLEL_ROWS
            })
            .and_then(|resources| {
                let mut parts = resources.transition_parts()?;
                #[cfg(test)]
                TRANSITION_VISITS.set(TRANSITION_VISITS.get() + 1);
                let buffers: &mut Vec<TransitionPart> = &mut parts;
                let view = &*self;
                let result = resources.install(|| {
                    view.visit_transition_events_parallel(updates, tick, resources, buffers)
                })?;
                Some(result.and_then(|(count, total)| {
                    crate::kernel::conflict_tick::reserve(&mut events, total)
                        .map_err(|_| StepError::ConflictScratchAllocFailed)?;
                    for part in &parts[..count] {
                        events.extend_from_slice(&part.events);
                    }
                    Ok(())
                }))
            });
        let result = match parallel {
            Some(result) => result,
            None => {
                let mut alloc_failed = false;
                let visited = self.visit_transition_events(updates, tick, |event| {
                    if alloc_failed {
                        return;
                    }
                    let len = events.len();
                    if len == events.capacity()
                        && crate::kernel::conflict_tick::reserve(&mut events, len.max(1)).is_err()
                    {
                        alloc_failed = true;
                        return;
                    }
                    events.push(event);
                });
                visited.and(if alloc_failed {
                    Err(StepError::ConflictScratchAllocFailed)
                } else {
                    Ok(())
                })
            }
        };
        if result.is_err() {
            events.clear();
        }
        events.sort_unstable_by_key(|event| {
            (
                event.vehicle_update_sequence,
                event.anchor.position,
                event.kind.order(),
                event.anchor.maneuver_occurrence_index,
                event.anchor.hop,
            )
        });
        self.workspace.staged_transition_events = events;
        result
    }

    /// 按 live-order 逐车发射本拍转移事件；不负责排序或暂存。
    pub(crate) fn visit_transition_events(
        &self,
        updates: &super::motion_updates::MotionUpdates,
        tick: u64,
        mut emit: impl FnMut(TrafficTransitionEvent),
    ) -> Result<(), StepError> {
        #[cfg(test)]
        TRANSITION_VISITS.set(TRANSITION_VISITS.get() + 1);
        let mut passage_cursor = 0;
        let mut sequence = 0;
        for &update in updates.resource_rows() {
            let row = updates.row(update, &self.committed.vehicles);
            let vehicle = row.source.handle();
            self.check_transition_row(vehicle, update)?;
            while self.committed.live_order.get(sequence) != Some(&vehicle) {
                sequence += 1;
                if sequence >= self.committed.live_order.len() {
                    return Err(StepError::ConflictInvariantViolation);
                }
            }
            let sequence =
                u32::try_from(sequence).map_err(|_| StepError::ConflictInvariantViolation)?;
            self.visit_row_transitions(&row, tick, sequence, &mut passage_cursor, &mut emit)?;
        }
        if passage_cursor != self.workspace.conflict_passage_transitions.len() {
            return Err(StepError::ConflictInvariantViolation);
        }
        Ok(())
    }

    /// 资源行必须是本车唯一的下一状态行。
    fn check_transition_row(
        &self,
        vehicle: VehicleHandle,
        update: usize,
    ) -> Result<(), ConflictInvariant> {
        if self.workspace.next_state_by_vehicle[vehicle.index() as usize].checked_sub(1)
            != u32::try_from(update).ok()
        {
            return Err(ConflictInvariant);
        }
        Ok(())
    }

    /// 一个资源行的转移事件；`passage_cursor` 是 passage 暂存的线性合并游标。
    fn visit_row_transitions(
        &self,
        row: &super::motion_updates::UpdateView<'_>,
        tick: u64,
        sequence: u32,
        passage_cursor: &mut usize,
        emit: &mut impl FnMut(TrafficTransitionEvent),
    ) -> Result<(), ConflictInvariant> {
        let vehicle = row.source.handle();
        {
            let compiled = self
                .compiled_route(row.source.route())
                .ok_or(ConflictInvariant)?;
            let prepared = self.workspace.conflict_motion_by_vehicle[vehicle.index() as usize]
                .and_then(|plan| plan.grant_index)
                .and_then(|index| self.workspace.conflict_grants.get(index.get() as usize - 1))
                .filter(|grant| row.position().route_edge_index > grant.gate_hop);
            let range = prepared
                .and_then(|grant| grant.passage_range())
                .or_else(|| {
                    self.conflict_read()
                        .reservation(vehicle)
                        .map(|value| value.passage_range())
                });
            let control = row.source.control();
            let waiting_plan = self
                .workspace
                .waiting_plan_by_vehicle
                .get(vehicle.index() as usize)
                .copied()
                .flatten()
                .and_then(|index| self.workspace.waiting_plans.get(index.get() as usize - 1))
                .is_some_and(|plan| plan.vehicle == vehicle);
            // 同 occurrence 也可能发生投影、成员离开、旧 grant 回看或车尾净空。
            // 只有这些实际义务和 passage 暂存都不存在，才省略整车组装。
            if row.source.position().route_edge_index == row.position().route_edge_index
                && control.waiting.is_none()
                && !control.maneuver.is_some_and(|traversal| {
                    matches!(traversal.phase, ManeuverTraversalPhase::Clearing { .. })
                })
                && !waiting_plan
                && prepared.is_none()
                && range.is_none()
                && !self
                    .workspace
                    .conflict_passage_transitions
                    .get(*passage_cursor)
                    .is_some_and(|transition| transition.vehicle == vehicle)
            {
                return Ok(());
            }
            let old = row.source.state();
            let next = row.state();
            self.visit_waiting_events(old, next, tick, sequence, &mut *emit);
            let mut push = |anchor, kind| {
                emit(TrafficTransitionEvent {
                    tick,
                    vehicle,
                    vehicle_update_sequence: sequence,
                    anchor,
                    kind,
                })
            };
            let first_hop = prepared.map_or(old.route_edge_index, |grant| {
                old.route_edge_index.min(grant.gate_hop)
            });
            // prepared grant 可能要求回看旧 cursor 之前的 Gate，不能只比较 old/next。
            let first = if first_hop < next.route_edge_index {
                compiled.gate_hops.partition_point({
                    #[cfg(test)]
                    super::route_query_research::note_search("transitions:265");
                    |hop| *hop < first_hop
                })
            } else {
                compiled.gate_hops.len()
            };
            for hop in compiled.gate_hops[first..]
                .iter()
                .copied()
                .take_while(|hop| *hop < next.route_edge_index)
            {
                let index = compiled.maneuvers.partition_point({
                    #[cfg(test)]
                    super::route_query_research::note_search("transitions:273");
                    |item| item.exit_route_edge_index <= hop
                });
                let gate = compiled.hop_gate[hop as usize].ok_or(ConflictInvariant)?;
                push(
                    TrafficTransitionAnchor::at_gate(WaitingRouteAnchor {
                        route: old.route,
                        maneuver_occurrence_index: index as u32,
                        hop,
                    }),
                    TrafficTransitionKind::GateCrossed { gate },
                );
            }
            let mut release_anchor = None;
            if let Some(range) = range {
                let anchor = TrafficTransitionAnchor::at_gate(WaitingRouteAnchor {
                    route: old.route,
                    maneuver_occurrence_index: range.maneuver_occurrence_index(),
                    hop: range.admission_gate_hop(),
                });
                if prepared.is_some_and(|grant| grant.reservation.is_some()) {
                    push(
                        anchor,
                        TrafficTransitionKind::ReservationAcquired {
                            passage_range: range,
                        },
                    );
                }
                if !next.maneuver_traversal.is_some_and(|traversal| {
                    matches!(traversal.phase, ManeuverTraversalPhase::Clearing { .. })
                }) {
                    let [_, position] = self
                        .read_view()
                        .reservation_clearance(range, next.length_mm)
                        .map_err(|_| ConflictInvariant)?;
                    let anchor = TrafficTransitionAnchor { position, ..anchor };
                    push(
                        anchor,
                        TrafficTransitionKind::ReservationReleased {
                            passage_range: range,
                        },
                    );
                    release_anchor = Some(anchor);
                }
            }
            // passage staging 和 updates 均按 active_order（live_order 的投影）产生，线性合并。
            while let Some(transition) = self
                .workspace
                .conflict_passage_transitions
                .get(*passage_cursor)
                .filter(|transition| transition.vehicle == vehicle)
            {
                *passage_cursor += 1;
                let occurrence = compiled.conflicts[transition.occurrence_index as usize];
                let passage = self
                    .conflict_passage_occurrence_locator(old.route, transition.occurrence_index)
                    .ok_or(ConflictInvariant)?;
                let anchor = TrafficTransitionAnchor {
                    route: old.route,
                    maneuver_occurrence_index: occurrence.maneuver_index,
                    hop: occurrence.admission_hop,
                    position: DownstreamRoutePoint::new(
                        occurrence.entry.route_edge_index,
                        occurrence.entry.progress_mm,
                        0,
                    )
                    .ok_or(ConflictInvariant)?,
                };
                if transition.enter {
                    push(anchor, TrafficTransitionKind::ConflictEntered { passage });
                }
                if transition.clear {
                    let position = crate::kernel::conflict::downstream_claim_target(
                        &compiled.edges,
                        self.binding.revision.traffic().lane_lengths_millimetres(),
                        DownstreamRoutePoint::new(
                            occurrence.clearance.route_edge_index,
                            occurrence.clearance.progress_mm,
                            0,
                        )
                        .ok_or(ConflictInvariant)?,
                        next.length_mm,
                    )
                    .map_err(|_| ConflictInvariant)?;
                    push(
                        TrafficTransitionAnchor { position, ..anchor },
                        TrafficTransitionKind::ConflictCleared { passage },
                    );
                }
            }
            // 同边无新出口，但 Clearing 仍可能在本拍车尾净空后完成。
            let (first_exit, last_exit) = if old.route_edge_index == next.route_edge_index
                && !old.maneuver_traversal.is_some_and(|traversal| {
                    matches!(traversal.phase, ManeuverTraversalPhase::Clearing { .. })
                }) {
                (0, 0)
            } else {
                let first = compiled.maneuvers.partition_point({
                    #[cfg(test)]
                    super::route_query_research::note_search("transitions:369");
                    |item| item.exit_route_edge_index <= old.route_edge_index
                });
                let last = compiled.maneuvers.partition_point({
                    #[cfg(test)]
                    super::route_query_research::note_search("transitions:372");
                    |item| item.exit_route_edge_index <= next.route_edge_index
                });
                (first, last)
            };
            let delayed = old
                .maneuver_traversal
                .filter(|traversal| {
                    matches!(traversal.phase, ManeuverTraversalPhase::Clearing { .. })
                        && (traversal.maneuver_occurrence_index as usize) < first_exit
                })
                .map(|traversal| traversal.maneuver_occurrence_index as usize);
            for index in delayed.into_iter().chain(first_exit..last_exit) {
                let maneuver = compiled.maneuvers.get(index).ok_or(ConflictInvariant)?;
                let pending_clearance = next.maneuver_traversal.is_some_and(|traversal| {
                    traversal.maneuver_occurrence_index as usize == index
                        && matches!(traversal.phase, ManeuverTraversalPhase::Clearing { .. })
                });
                if !pending_clearance {
                    let mut anchor = TrafficTransitionAnchor::at_gate(WaitingRouteAnchor {
                        route: old.route,
                        maneuver_occurrence_index: index as u32,
                        hop: maneuver
                            .exit_route_edge_index
                            .checked_sub(1)
                            .ok_or(ConflictInvariant)?,
                    });
                    if let Some(release) = release_anchor
                        .filter(|release| release.maneuver_occurrence_index as usize == index)
                    {
                        anchor.position = anchor.position.max(release.position);
                    }
                    push(
                        anchor,
                        TrafficTransitionKind::ManeuverTraversalCompleted {
                            maneuver_occurrence_index: index as u32,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    /// 并行版本：资源行分段，各段从 P2 缓存取 live 序号、二分定位本段 passage
    /// 游标起点后独立发射事件。协调器按段序核对：上一段游标终点等于下一段起点、
    /// live 序号跨段不回退，首个验证错误按行序公开，验证错误先于分配错误。缓存
    /// 取不到序号、游标链对不上或私有输出不足时返回 `None`，由调用方走串行。
    fn visit_transition_events_parallel(
        &self,
        updates: &super::motion_updates::MotionUpdates,
        tick: u64,
        resources: &crate::kernel::execution::ExecutionResources,
        parts: &mut Vec<TransitionPart>,
    ) -> Option<Result<(usize, usize), StepError>> {
        let rows = updates.resource_rows();
        let budget = resources
            .dispatch_threads()
            .saturating_mul(4)
            .min(TRANSITION_MAX_PARTS);
        let span = rows.len().div_ceil(budget);
        let count = rows.len().div_ceil(span);
        if parts.len() < count {
            parts.try_reserve(count - parts.len()).ok()?;
            parts.resize_with(count, TransitionPart::default);
        }
        let live = &self.committed.live_order;
        let motion_cache = &self.workspace.motion_cache;
        let transitions = &self.workspace.conflict_passage_transitions;
        let next_state = &self.workspace.next_state_by_vehicle;
        let view = self;
        resources.for_each_part(&mut parts[..count], 1, |part, out| {
            let out = &mut out[0];
            out.events.clear();
            out.alloc_failed = false;
            out.cache_miss = false;
            let start = part * span;
            let end = (start + span).min(rows.len());
            // 本段起点之前的 passage 暂存都属于更早的资源行；链核对在协调器做。
            let first_update = rows.get(start).copied().unwrap_or(usize::MAX);
            let mut cursor = transitions.partition_point(|transition| {
                next_state[transition.vehicle.index() as usize]
                    .checked_sub(1)
                    .is_some_and(|update| (update as usize) < first_update)
            });
            out.cursor_start = cursor;
            let mut emit = |event: TrafficTransitionEvent| {
                if out.alloc_failed {
                    return;
                }
                if out.events.len() == out.events.capacity() {
                    #[cfg(test)]
                    if std::mem::take(&mut out.deny_growth) {
                        out.alloc_failed = true;
                        return;
                    }
                    if out.events.try_reserve(1).is_err() {
                        out.alloc_failed = true;
                        return;
                    }
                }
                out.events.push(event);
            };
            let mut ranks = None::<(u32, u32)>;
            let mut error = None;
            for (row_index, &update) in rows.iter().enumerate().take(end).skip(start) {
                let row = updates.row(update, &view.committed.vehicles);
                let vehicle = row.source.handle();
                if let Err(found) = view.check_transition_row(vehicle, update) {
                    error = Some((row_index, found));
                    break;
                }
                let Some(sequence) = motion_cache
                    .get(update)
                    .filter(|entry| {
                        entry.vehicle == vehicle
                            && live.get(entry.update_sequence) == Some(&vehicle)
                    })
                    .and_then(|entry| u32::try_from(entry.update_sequence).ok())
                else {
                    out.cache_miss = true;
                    break;
                };
                // 串行逐项前移 live 游标：序号回退即找不到该车。
                if ranks.is_some_and(|(_, last)| sequence < last) {
                    error = Some((row_index, ConflictInvariant));
                    break;
                }
                ranks = Some((ranks.map_or(sequence, |(first, _)| first), sequence));
                if let Err(found) =
                    view.visit_row_transitions(&row, tick, sequence, &mut cursor, &mut emit)
                {
                    error = Some((row_index, found));
                    break;
                }
            }
            out.error = error;
            out.ranks = ranks;
            out.cursor_end = cursor;
        });
        let mut expected_cursor = 0;
        let mut last_rank = None::<u32>;
        let mut alloc_failed = false;
        let mut total = 0_usize;
        for (part, out) in parts[..count].iter().enumerate() {
            if out.cache_miss || out.cursor_start != expected_cursor {
                return None;
            }
            let start = (part * span).min(rows.len());
            // 段首行：资源行检查先于 live 游标前移。
            if let Some((row, error)) = out.error
                && row == start
            {
                return Some(Err(error.into()));
            }
            if let (Some(last), Some((first, _))) = (last_rank, out.ranks)
                && first < last
            {
                return Some(Err(StepError::ConflictInvariantViolation));
            }
            if let Some((_, error)) = out.error {
                return Some(Err(error.into()));
            }
            expected_cursor = out.cursor_end;
            if let Some((_, last)) = out.ranks {
                last_rank = Some(last);
            }
            alloc_failed |= out.alloc_failed;
            total += out.events.len();
        }
        if expected_cursor != transitions.len() {
            return Some(Err(StepError::ConflictInvariantViolation));
        }
        if alloc_failed {
            return None;
        }
        Some(Ok((count, total)))
    }
}

/// 并行转移事件发射的段数上限。
const TRANSITION_MAX_PARTS: usize = 128;
/// 资源行少于此数时串行发射。
#[cfg(not(test))]
const TRANSITION_PARALLEL_ROWS: usize = 4_096;
#[cfg(test)]
const TRANSITION_PARALLEL_ROWS: usize = 1;

/// 并行转移事件发射一段的输出，随池跨拍保留事件容量。
#[derive(Default)]
pub(crate) struct TransitionPart {
    events: Vec<TrafficTransitionEvent>,
    /// 本段首个验证错误所在的资源行号与错误。
    error: Option<(usize, ConflictInvariant)>,
    alloc_failed: bool,
    #[cfg(test)]
    deny_growth: bool,
    /// P2 缓存取不到本段某行的 live 序号。
    cache_miss: bool,
    /// 本段首末行的 live 序号。
    ranks: Option<(u32, u32)>,
    cursor_start: usize,
    cursor_end: usize,
}

#[cfg(feature = "execution-evidence")]
impl TransitionPart {
    pub(crate) fn retained_bytes(&self) -> u64 {
        crate::kernel::state::vec_bytes(&self.events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TickInput;
    use crate::kernel::waiting::tests::multi_gate_world;

    #[test]
    fn transition_private_growth_replays_before_shared_output_and_ignores_stale_tail() {
        use crate::kernel::execution::{RESOURCE_TEST_LOCK, WorldExecution};
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let mut reference = multi_gate_world(17);
        let mut world = multi_gate_world(17);
        world.execution = WorldExecution::start_private(
            crate::ExecutionConfig::new(std::num::NonZeroU32::new(4).unwrap()),
            &world.state,
        );
        {
            let mut parts = world.execution.resources().transition_parts().unwrap();
            parts.resize_with(TRANSITION_MAX_PARTS, TransitionPart::default);
            for part in parts.iter_mut() {
                part.deny_growth = true;
            }
        }
        let mut denied = false;
        let mut checked_tail = false;
        for _ in 0..64 {
            let expected = reference.step(TickInput::new(100)).unwrap();
            TRANSITION_VISITS.set(0);
            assert_eq!(world.step(TickInput::new(100)).unwrap(), expected);
            assert_eq!(
                world.latest_transition_events(),
                reference.latest_transition_events()
            );
            assert_eq!(
                world.capture_snapshot().unwrap(),
                reference.capture_snapshot().unwrap()
            );
            let mut parts = world.execution.resources().transition_parts().unwrap();
            if !denied && parts.iter().any(|part| !part.deny_growth) {
                assert_eq!(TRANSITION_VISITS.get(), 2);
                denied = true;
                for part in parts.iter_mut() {
                    part.deny_growth = false;
                }
                parts
                    .last_mut()
                    .unwrap()
                    .events
                    .push(world.latest_transition_events()[0]);
            } else if denied {
                assert_eq!(parts.last().unwrap().events.len(), 1);
                checked_tail |= TRANSITION_VISITS.get() == 1 && parts[0].events.capacity() > 0;
            }
        }
        assert!(denied && checked_tail);
    }

    #[test]
    fn transition_batch_is_generated_in_one_visit() {
        let mut world = multi_gate_world(2);
        let mut previous_nonempty = false;
        let mut saw_event_to_empty = false;
        for _ in 0..64 {
            TRANSITION_VISITS.set(0);
            world.step(TickInput::new(100)).unwrap();
            let empty = world.latest_transition_events().is_empty();
            assert_eq!(TRANSITION_VISITS.get(), 1);
            saw_event_to_empty |= previous_nonempty && empty;
            previous_nonempty = !empty;
        }
        assert!(
            saw_event_to_empty,
            "previous events must be replaced by an empty batch"
        );
    }

    #[test]
    fn zero_event_fast_path_does_not_skip_first_visit_validation() {
        let mut world = multi_gate_world(2);
        let vehicle = world.live_vehicles()[0];
        let state = world.state.vehicle_state(vehicle).unwrap();
        let slot = vehicle.index() as usize;
        world.state.workspace.next_state_by_vehicle.fill(0);
        world.state.workspace.next_state_by_vehicle[slot] = 1;
        world.state.committed.routes[state.route().index() as usize].compiled = None;
        TRANSITION_VISITS.set(0);
        let updates = crate::kernel::motion_updates::MotionUpdates::from_states(
            &[(slot, state)],
            &world.state.committed.vehicles,
        );
        assert_eq!(
            world
                .state
                .step_workspace()
                .stage_transition_events(&updates, 1, None),
            Err(StepError::ConflictInvariantViolation)
        );
        assert_eq!(TRANSITION_VISITS.get(), 1);
        assert!(world.latest_transition_events().is_empty());
    }
}

#[cfg(test)]
#[path = "tests/empty_ranges.rs"]
mod empty_range_tests;
