use super::model::{WaitingMembership, WaitingQueueLink, WaitingZoneMember};
#[cfg(test)]
use super::*;
use crate::VehicleHandle;

impl crate::kernel::phase::CommittedStateMut<'_> {
    pub(crate) fn commit_waiting_removals(
        &mut self,
        updates: &crate::kernel::motion_updates::MotionUpdates,
    ) {
        for update_index in updates.changed_indices() {
            let (slot, next) = updates.get(update_index, &self.committed.vehicles);
            let old = self
                .committed
                .vehicles
                .slot(slot)
                .state
                .expect("staged next state has a live predecessor");
            if let Some(membership) = old.waiting_membership
                && next.waiting_membership != Some(membership)
            {
                self.unlink_waiting_member(old.handle, membership);
            }
        }
    }

    pub(crate) fn commit_waiting_additions(
        &mut self,
        updates: &crate::kernel::motion_updates::MotionUpdates,
    ) {
        for plan_index in 0..self.workspace.waiting_plans.len() {
            let plan = self.workspace.waiting_plans[plan_index];
            let Some(sequence) = plan.admission_sequence else {
                continue;
            };
            if plan.vehicle.index() as usize >= self.workspace.next_state_by_vehicle.len() {
                continue;
            }
            let Some(update_index) = self.workspace.next_state_by_vehicle
                [plan.vehicle.index() as usize]
                .checked_sub(1)
                .map(|value| value as usize)
            else {
                continue;
            };
            let next = updates.get(update_index, &self.committed.vehicles).1;
            let membership = WaitingMembership {
                waiting_zone: plan.zone,
                admission_sequence: sequence,
                release_hop: plan.release_hop,
            };
            if next.waiting_membership == Some(membership) {
                self.append_waiting_member(plan.vehicle, membership);
            }
        }
        // finalize 后 claims 只含 successful entry，按 zone 排序；同拍 enter+leave
        // 虽无终态 member，仍必须提交该 zone 的 counter。
        for claims in self
            .workspace
            .waiting_claims
            .chunk_by(|left, right| left.zone == right.zone)
        {
            #[cfg(test)]
            count_waiting_work(|counts| counts.committed_zones += 1);
            let zone_index = claims[0].zone.index();
            self.committed.waiting_zones[zone_index].next_admission_sequence =
                self.workspace.waiting_next_counters[zone_index];
        }
        self.rebuild_waiting_member_rows_from_queues();
        std::mem::swap(
            &mut self.committed.latest_waiting_decisions,
            &mut self.workspace.waiting_staged_decisions,
        );
        std::mem::swap(
            &mut self.committed.latest_transition_events,
            &mut self.workspace.staged_transition_events,
        );
    }

    /// 提交阶段重建成员行：成员行的合同就是各 zone 队列自队首沿链的顺序
    /// （见 `waiting_member_rows_valid`），本拍移除与追加已落到队列上，因此只沿
    /// 各 zone 队列收集成员并读其 membership，不扫描全部车辆；再按同一键排序。
    /// 测试构建同时按全量扫描重建并比对。
    pub(crate) fn rebuild_waiting_member_rows_from_queues(&mut self) {
        let rows = &mut self.derived.waiting_member_rows;
        rows.clear();
        // 链表损坏成环时不无限循环：成员总数不超过 live 车辆数。
        let mut budget = self.committed.live_order.len();
        for queue in &self.derived.waiting_queue_ends {
            let mut current = queue.head;
            while let Some(vehicle) = current {
                let Some(left) = budget.checked_sub(1) else {
                    break;
                };
                budget = left;
                if let Some(membership) = self
                    .committed
                    .vehicles
                    .waiting_membership(vehicle)
                    .flatten()
                {
                    rows.push(WaitingZoneMember {
                        zone: membership.waiting_zone,
                        vehicle,
                        admission_sequence: membership.admission_sequence,
                        release_hop: membership.release_hop,
                    });
                }
                current = self.derived.waiting_links[vehicle.index() as usize].next;
            }
        }
        rows.sort_unstable_by_key(|member| (member.zone.raw(), member.admission_sequence));
        #[cfg(test)]
        {
            let from_queues = self.derived.waiting_member_rows.clone();
            self.rebuild_waiting_member_rows();
            assert_eq!(from_queues, self.derived.waiting_member_rows);
        }
    }

    pub(crate) fn rebuild_waiting_member_rows(&mut self) {
        self.derived.waiting_member_rows.clear();
        for vehicle in self.committed.live_order.iter().copied() {
            #[cfg(test)]
            count_waiting_work(|counts| counts.member_vehicles += 1);
            // 只读目录与控制记录，不为十万辆车组装整车状态。
            if let Some(membership) = self
                .committed
                .vehicles
                .waiting_membership(vehicle)
                .flatten()
            {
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
            .sort_unstable_by_key(|member| (member.zone.raw(), member.admission_sequence));
    }

    /// 成员的已占存储份额（(车长, 本车间隙) 毫米）；槽代不符、状态或关系
    /// 缺失时返回 `None`，调用方把派生聚合落异常哨兵（#1272 R6-2）。
    fn member_storage_terms(&self, vehicle: VehicleHandle) -> Option<(u64, u64)> {
        let slot = self.committed.vehicles.get(vehicle.index() as usize)?;
        if slot.generation != vehicle.generation() {
            return None;
        }
        let state = slot.state?;
        let gap = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)?
            .min_gap_mm();
        Some((u64::from(state.length_mm), u64::from(gap)))
    }

    pub(crate) fn unlink_waiting_member(
        &mut self,
        vehicle: VehicleHandle,
        membership: WaitingMembership,
    ) {
        let index = vehicle.index() as usize;
        let link = self.derived.waiting_links[index];
        let zone_index = membership.waiting_zone.index();
        // R6-2 复审修：已占存储聚合同链维护——移除者扣除车长与非队首的
        // 本车间隙；移除队首时新队首原计入的前方间隙一并扣除。份额读取
        // 失败或扣减下溢时落 `u64::MAX` 哨兵（sticky），消费侧按保守方向
        // 处理，等待重建路径恢复。
        let removed = self.member_storage_terms(vehicle);
        let was_head = link.previous.is_none();
        let successor_gap = link
            .next
            .and_then(|next| self.member_storage_terms(next))
            .map(|(_, gap)| gap);
        let zone = &mut self.committed.waiting_zones[zone_index];
        let queue = &mut self.derived.waiting_queue_ends[zone_index];
        match link.previous {
            Some(previous) => {
                self.derived.waiting_links[previous.index() as usize].next = link.next
            }
            None => queue.head = link.next,
        }
        match link.next {
            Some(next) => {
                self.derived.waiting_links[next.index() as usize].previous = link.previous
            }
            None => queue.tail = link.previous,
        }
        zone.occupancy = zone
            .occupancy
            .checked_sub(1)
            .expect("validated occupancy covers member");
        self.derived.waiting_links[index] = WaitingQueueLink::default();
        let storage = &mut self.derived.waiting_occupied_storage_mm[zone_index];
        if *storage == u64::MAX {
            return;
        }
        let Some((length, gap)) = removed else {
            *storage = u64::MAX;
            return;
        };
        let mut total = length.saturating_add(if was_head { 0 } else { gap });
        if was_head {
            total = total.saturating_add(successor_gap.unwrap_or(0));
        }
        *storage = storage.checked_sub(total).unwrap_or(u64::MAX);
    }

    pub(crate) fn append_waiting_member(
        &mut self,
        vehicle: VehicleHandle,
        membership: WaitingMembership,
    ) {
        let index = vehicle.index() as usize;
        let zone_index = membership.waiting_zone.index();
        // R6-2 复审修：追加成员计入存储——空队只计车长，非空队计（本车
        // 间隙 + 车长）；与 `waiting_zone_unavailable` / `stage_waiting_zone`
        // 的原队遍历同口径。
        let appended = self.member_storage_terms(vehicle);
        let zone = &mut self.committed.waiting_zones[zone_index];
        let queue = &mut self.derived.waiting_queue_ends[zone_index];
        let previous = queue.tail;
        self.derived.waiting_links[index] = WaitingQueueLink {
            previous,
            next: None,
        };
        if let Some(previous) = previous {
            self.derived.waiting_links[previous.index() as usize].next = Some(vehicle);
        } else {
            queue.head = Some(vehicle);
        }
        queue.tail = Some(vehicle);
        zone.occupancy = zone
            .occupancy
            .checked_add(1)
            .expect("admission preflight guarantees occupancy room");
        let storage = &mut self.derived.waiting_occupied_storage_mm[zone_index];
        if *storage == u64::MAX {
            return;
        }
        let Some((length, gap)) = appended else {
            *storage = u64::MAX;
            return;
        };
        let total = length.saturating_add(if previous.is_some() { gap } else { 0 });
        *storage = storage.checked_add(total).unwrap_or(u64::MAX);
    }
}
