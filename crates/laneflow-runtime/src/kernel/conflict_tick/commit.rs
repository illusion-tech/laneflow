use crate::RouteHandle;
use crate::admin::migration_journal::{ConflictOccurrenceJournalLocator, MigrationDeltaJournal};
use crate::kernel::conflict::RelativeDownstreamEnd;

impl crate::kernel::state::CommittedWorldState {
    /// 按已写回的车辆位置结束已兑现的腾让义务。不再行驶的车辆不需要继续腾让。
    pub(crate) fn settle_clearing_duties(&mut self) {
        let vehicles = &self.vehicles;
        self.conflict.settle_duties(|duty| {
            vehicles
                .active_binding(duty.vehicle)
                .is_none_or(|row| duty.required.reached_by(row.position()))
        });
    }
}

impl crate::kernel::phase::CommittedStateMut<'_> {
    /// mutation boundary：提交已验证的 grant 与冲突通行段转移。
    pub(crate) fn commit_conflict_transitions(
        &mut self,
        updates: &crate::kernel::motion_updates::MotionUpdates,
        post_step_time_ms: u64,
    ) {
        let journal_armed = self.journal.is_some();
        // mutation boundary：下面只执行上方已经完整验证且已预留容量的操作。
        for prepared in self.workspace.conflict_grants.drain(..) {
            #[cfg(test)]
            crate::kernel::conflict::count_conflict_work(|counts| counts.grant_update_lookups += 1);
            let index = self.workspace.next_state_by_vehicle[prepared.vehicle.index() as usize]
                as usize
                - 1;
            let next = updates.get(index, &self.committed.vehicles).1;
            debug_assert_eq!(next.handle, prepared.vehicle);
            if next.route_edge_index <= prepared.gate_hop {
                continue;
            }
            if journal_armed && prepared.reservation.is_some() {
                self.workspace
                    .conflict_changed_owners
                    .push(prepared.vehicle);
            }
            match prepared.reservation {
                Some((range, target)) => {
                    let crossing = crate::kernel::conflict::ConflictWrite::new(
                        &mut self.committed.conflict,
                        &mut self.derived.conflict,
                        &mut self.workspace.conflict,
                    )
                    .commit_gate_crossing_deferred(prepared.grant, range, target)
                    .expect("prevalidated Conflict crossing commit");
                    if !self.binding.turns.gates.is_empty()
                        && let Some(record) = self
                            .binding
                            .crossing_window(
                                self.committed,
                                range,
                                crossing.reservation.acquired_tick(),
                                next.profile,
                            )
                            .expect("越门拍及窗口已在提交前验证")
                    {
                        self.committed
                            .conflict
                            .windows
                            .insert_reserved(prepared.vehicle, record);
                    }
                }
                None => {
                    crate::kernel::conflict::ConflictWrite::new(
                        &mut self.committed.conflict,
                        &mut self.derived.conflict,
                        &mut self.workspace.conflict,
                    )
                    .consume_pure_waiting_grant(prepared.grant)
                    .expect("prevalidated pure Waiting grant commit");
                }
            }
        }
        crate::kernel::conflict::ConflictWrite::new(
            &mut self.committed.conflict,
            &mut self.derived.conflict,
            &mut self.workspace.conflict,
        )
        .expire_unconsumed_grants();
        let mut released = false;
        for transition in self.workspace.conflict_passage_transitions.iter().copied() {
            if journal_armed && (transition.enter || transition.clear) {
                self.workspace
                    .conflict_changed_owners
                    .push(transition.vehicle);
            }
            if transition.enter {
                assert!(
                    crate::kernel::conflict::ConflictWrite::new(
                        &mut self.committed.conflict,
                        &mut self.derived.conflict,
                        &mut self.workspace.conflict
                    )
                    .enter_passage(transition.vehicle, transition.address),
                    "prevalidated Conflict passage entry"
                );
            }
            if transition.clear {
                released |= crate::kernel::conflict::ConflictWrite::new(
                    &mut self.committed.conflict,
                    &mut self.derived.conflict,
                    &mut self.workspace.conflict,
                )
                .clear_passage_deferred(transition.vehicle, transition.address, post_step_time_ms)
                .expect("prevalidated Conflict passage clearance")
                    == crate::kernel::conflict::ConflictClearOutcome::ReservationReleased;
            }
        }
        if released {
            crate::kernel::conflict::ConflictWrite::new(
                &mut self.committed.conflict,
                &mut self.derived.conflict,
                &mut self.workspace.conflict,
            )
            .finish_releases();
        }
        if journal_armed {
            self.workspace
                .conflict_changed_owners
                .sort_unstable_by_key(|owner| (owner.index(), owner.generation()));
            self.workspace.conflict_changed_owners.dedup();
        }
    }

    /// 提交本拍 Conflict 资格表与决定批次到已发布状态。
    pub(crate) fn commit_conflict_step(&mut self) {
        #[cfg(test)]
        let _commit = crate::kernel::eligibility_commit_research::begin(
            4,
            self.workspace.conflict_next_eligibility.len(),
        );
        // P6 已完成本拍资格计算。全空表直接保留紧凑表示，避免先复制再清空；
        // 非空表仍逐槽提交，沿用预留容量及 P7 不新增可恢复失败的约束。
        let all_empty = {
            #[cfg(test)]
            let _scan = crate::kernel::eligibility_commit_research::begin(
                3,
                self.workspace.conflict_next_eligibility.len(),
            );
            let next = &self.workspace.conflict_next_eligibility;
            let noted = &self.workspace.conflict_table_writes.next;
            if noted.complete {
                noted
                    .slots
                    .iter()
                    .all(|&slot| next.get(slot as usize).is_none_or(Option::is_none))
            } else {
                next.iter().all(Option::is_none)
            }
        };
        let slots = self.workspace.conflict_next_eligibility.len();
        let committed = &self.committed.conflict_eligibility;
        let writes = &mut self.workspace.conflict_table_writes;
        if all_empty {
            self.committed.conflict_eligibility.clear();
            writes.committed.slots.clear();
            writes.committed.complete = true;
            writes.committed_version = Some(self.committed.conflict_eligibility.version());
        } else if committed.len() == slots && committed.capacity() == slots {
            // 上拍已发布的是同长整表：直接交换两张表，不再整表复制。暂存侧拿回的
            // 旧表在下一拍 Conflict 准备时清空，期间无人读取：版本未变时只清上拍
            // 交换记下的位置，否则整表清空。两份清单随表一起交换。
            let previous_known = writes.committed_version == Some(committed.version());
            let next = core::mem::take(&mut self.workspace.conflict_next_eligibility).into_vec();
            let previous =
                core::mem::replace(&mut self.committed.conflict_eligibility, next.into());
            self.workspace.conflict_next_eligibility = previous.into_vec().into_boxed_slice();
            core::mem::swap(&mut writes.next, &mut writes.committed);
            writes.next.complete &= previous_known;
            writes.committed_version = Some(self.committed.conflict_eligibility.version());
        } else {
            #[cfg(test)]
            let _copy = crate::kernel::eligibility_commit_research::begin(
                2,
                self.workspace.conflict_next_eligibility.len(),
            );
            self.committed.conflict_eligibility.clear();
            self.committed
                .conflict_eligibility
                .extend_from_slice(&self.workspace.conflict_next_eligibility);
            // 复制路径罕见（首拍或容量变化）：不复制清单，下次交换整表清空。
            writes.committed.complete = false;
            writes.committed_version = None;
        }
        core::mem::swap(
            &mut self.committed.latest_conflict_decisions,
            &mut self.workspace.conflict_staged_decisions,
        );
        core::mem::swap(
            &mut self.committed.conflict.clearance_events,
            &mut self.workspace.conflict.clearance_events,
        );
    }

    /// 把本拍 Conflict 资格、裁决与清空记录写入迁移日志。
    pub(crate) fn write_conflict_tick_journal(
        &self,
        journal: &mut MigrationDeltaJournal,
        updates: &crate::kernel::motion_updates::MotionUpdates,
    ) {
        for slot in updates.slot_indices() {
            let previous = self
                .committed
                .conflict_eligibility
                .get(slot)
                .copied()
                .flatten();
            let next = self
                .workspace
                .conflict_next_eligibility
                .get(slot)
                .copied()
                .flatten();
            if previous == next {
                continue;
            }
            let owner = self
                .committed
                .vehicles
                .get(slot)
                .and_then(|slot| slot.state)
                .map(|state| state.handle)
                .expect("successful tick update retains its vehicle slot");
            let encoded = next
                .map(|value| {
                    self.conflict_journal_locator(
                        value.locator().route(),
                        value.locator().conflict_occurrence_index(),
                    )
                    .map(|locator| (locator, value.first_eligible_tick()))
                })
                .transpose()
                .expect("committed Conflict eligibility resolves its compiled occurrence");
            journal.tick_conflict_eligibility(owner, encoded);
        }

        for owner in self.workspace.conflict_changed_owners.iter().copied() {
            let Some(reservation) = self.conflict_read().reservation(owner) else {
                journal.tick_conflict_authority_absent(owner);
                continue;
            };
            let range = reservation.passage_range();
            let start = range.first_conflict_occurrence_index() as usize;
            let end = start
                .checked_add(range.passage_count() as usize)
                .expect("validated Conflict reservation range does not overflow");
            let compiled = self
                .compiled_route(range.route())
                .expect("validated Conflict reservation retains its route");
            let occurrences = compiled
                .conflicts
                .get(start..end)
                .expect("validated Conflict reservation range resolves");
            let cells = occurrences.iter().enumerate().map(|(offset, occurrence)| {
                let index = u32::try_from(start + offset)
                    .expect("compiled Conflict occurrence index fits u32");
                let locator = ConflictOccurrenceJournalLocator {
                    route: range.route(),
                    stream: occurrence.stream.raw(),
                    zone: occurrence.zone.raw(),
                    passage_local_index: occurrence.passage_local_index,
                    entry_route_edge_index: occurrence.entry.route_edge_index,
                    entry_progress_mm: occurrence.entry.progress_mm,
                    clearance_route_edge_index: occurrence.clearance.route_edge_index,
                    clearance_progress_mm: occurrence.clearance.progress_mm,
                };
                let stage = self
                    .conflict_read()
                    .passage_stage(owner, compiled.conflicts[index as usize].address())
                    .expect("reservation range owns every encoded Conflict cell")
                    .journal_tag();
                (locator, stage)
            });
            let end = RelativeDownstreamEnd::from_range(
                compiled,
                range,
                reservation.downstream_target(),
            )
            .expect("committed downstream end follows its maneuver entry at integer millimetres");
            // 整条替换原有的预约，所以每次都携带尚未兑现的各项义务。兑现另由车辆位置决定，不写日志。
            journal.tick_conflict_authority(
                owner,
                reservation.acquired_tick(),
                self.committed.conflict.windows.get(owner),
                end,
                cells,
                self.conflict_read().duties_to(owner),
            );
        }

        for transition in self
            .workspace
            .conflict_passage_transitions
            .iter()
            .filter(|transition| transition.clear)
        {
            let reference = self
                .conflict_read()
                .lag_reference(transition.address)
                .expect("validated clear transition retains its Conflict cell");
            journal.tick_conflict_lag(transition.address, reference);
        }
    }

    /// 把路线内的冲突出现记录编码为迁移日志的稳定 locator。
    pub(crate) fn conflict_journal_locator(
        &self,
        route: RouteHandle,
        conflict_occurrence_index: u32,
    ) -> Result<ConflictOccurrenceJournalLocator, ()> {
        self.read_view()
            .conflict_journal_locator(route, conflict_occurrence_index)
    }
}
