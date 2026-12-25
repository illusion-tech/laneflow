#[cfg(any(test, feature = "placement-fixtures"))]
use super::CANDIDATE_ADMISSION_CALLS;
use super::kinematics::{
    MotionCursorRow, MotionReach, closer_stop, unreachable_barrier_classes,
    unreachable_barrier_classes_with, waiting_zone_unavailable,
};
use super::motion::{MotionOutputs, MotionQuery, MotionStops};
#[cfg(test)]
use super::*;
use super::{
    AdmissionPreview, CandidateOverlay, MotionBasis, MotionBounds, MotionPreview, PlacementMotion,
    PlacementMotionError, ResourceBarrier, ResourceStopOverlay, ResourceStopSurface,
    WaitingPreviewEntry, YieldAdmission, leader_query_horizon, store_motion_payload,
};
use crate::kernel::occupancy::LeaderQueryHorizon;
use crate::kernel::phase::NewVehicle;
use crate::kernel::state::{ApproachNote, ContenderBuilt, ContenderRank};
use crate::kernel::tables::{CompiledRoute, distance_to_occurrence_start};
use crate::{StepError, VehicleState};
use laneflow_static_contract::VehicleProfileOrdinal;
use laneflow_static_network::{BoundedDistance, VehicleProfileView};

/// 冲突门准入预览的目标门：所在 hop、该门首个冲突出现下标与到门距离。
pub(super) struct ConflictHopGate {
    pub(super) hop: u32,
    pub(super) occurrence_index: usize,
    pub(super) gate_distance: BoundedDistance,
}

impl<'a> crate::kernel::phase::StepReadView<'a> {
    /// 无 Waiting/Conflict 停车约束地推进一步活动车辆。
    #[cfg(test)]
    pub(crate) fn advance_active_vehicle(
        self,
        state: VehicleState,
        delta_s: f32,
    ) -> Option<VehicleState> {
        self.advance_active_vehicle_with_waiting_stop(state, delta_s, None, None)
    }

    /// 在跟车、信号、停车与 Waiting/Conflict 停车约束下推进一步活动车辆。
    #[cfg(test)]
    pub(crate) fn advance_active_vehicle_with_waiting_stop(
        self,
        state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
    ) -> Option<VehicleState> {
        let parking_binding = self.committed.parking.binding(state.handle);
        self.advance_active_vehicle_with_parking_binding(
            state,
            delta_s,
            waiting_stop,
            conflict_stop,
            parking_binding,
            None,
        )
    }

    /// 冷路径差异验证入口；正式 P5 使用跨阶段基础数据。
    #[cfg(test)]
    pub(crate) fn advance_active_vehicle_with_parking_binding(
        self,
        state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
        parking_binding: Option<ParkingBinding>,
        horizon: Option<LeaderQueryHorizon>,
    ) -> Option<VehicleState> {
        self.advance_active_vehicle_with_basis(
            state,
            delta_s,
            MotionStops {
                waiting_stop,
                conflict_stop,
                ..MotionStops::default()
            },
            MotionQuery {
                parking_binding,
                horizon,
                ..MotionQuery::default()
            },
            None,
        )
    }

    #[cfg(test)]
    pub(super) fn advance_active_vehicle_with_basis(
        self,
        state: VehicleState,
        delta_s: f32,
        stops: MotionStops,
        query: MotionQuery,
        basis: Option<MotionBasis>,
    ) -> Option<VehicleState> {
        self.calculate_active_vehicle_motion(
            state,
            delta_s,
            stops,
            query,
            basis,
            MotionOutputs::default(),
        )
    }

    /// 拍初已知资源停止查询的共用只读原语（#1272 R6-1 复审修）：P2 申请
    /// 预览、P3 补算与 P5 正式运动同一实现——沿编译路线自游标起找最近
    /// 未授权入口（位置屏障）与制动窗内最近已知阻塞（停止目标）。授权
    /// 事实只读 committed（已持裁决权、排队成员资格）；P4 本拍裁决与
    /// 申请预览按合同 §3.1.1 的门排除经 `overlay` 叠加。Conflict 只读面
    /// 由调用方传入（P2 用拍初 committed 面，P3/P5 叠加本拍 staged 面）。
    ///
    /// 几何上界只决定能否省掉某一类搜索。给不出证明、进度和余量都为
    /// 0，或索引缺行时，仍走完整查询。`cursor_row` 键已核对时从中读游
    /// 标处最近屏障，与从编译路线读取相同。
    pub(in crate::kernel) fn resource_stop_at(
        self,
        state: impl crate::kernel::vehicle_store::MotionRead,
        delta_s: f32,
        compiled: &CompiledRoute,
        profile: Option<VehicleProfileView>,
        cursor_row: Option<&MotionCursorRow>,
        surface: ResourceStopSurface<'_>,
    ) -> Result<Option<ResourceBarrier>, StepError> {
        let ResourceStopSurface {
            overlay,
            conflict_read,
            staged,
        } = surface;
        let position = state.position();
        // F2' 复审修（合同 §3.1.1）：查询窗用制动前视窗——已知阻塞的停止
        // 目标在窗内即参与速度归约，与本拍位移无关；不可证明时退回本拍
        // 上界。「尚未授权」本身不再制造停止目标：占用事实决定它只是位置
        // 屏障还是已知阻塞（F4 只退窗口没有拆语义，本修补上另一半）。
        let reach = profile.and_then(|profile| {
            MotionReach::from_braking_window(
                state.speed_mm_s(),
                profile.desired_speed_mm_s(),
                profile.max_accel(),
                profile.comfort_decel(),
                delta_s,
            )
            .or_else(|| MotionReach::from_tick(state.speed_mm_s(), profile.max_accel(), delta_s))
        });
        let (skip_conflict, skip_waiting) =
            match cursor_row.filter(|row| row.matches(state.route(), position.route_edge_index)) {
                Some(row) => unreachable_barrier_classes_with(row.hop.barriers, position, reach),
                None => unreachable_barrier_classes(compiled, position, reach),
            };
        if skip_conflict && skip_waiting {
            return Ok(None);
        }
        let owned_hop = conflict_read
            .reservation(state.handle())
            .map(|reservation| reservation.passage_range().admission_gate_hop());
        let first_hop = if position.progress_mm == 0 && position.carry_um == 0 {
            position.route_edge_index.saturating_sub(1)
        } else {
            position.route_edge_index
        };
        let held_waiting_hop = state.waiting_membership().and_then(|member| {
            let index = compiled.waiting.partition_point({
                #[cfg(test)]
                crate::kernel::route_query_research::note_search("tick:4232");
                |entry| entry.release_hop < member.release_hop
            });
            compiled
                .waiting
                .get(index)
                .filter(|entry| {
                    entry.release_hop == member.release_hop && entry.zone == member.waiting_zone
                })
                .map(|entry| entry.entry_hop)
        });
        let authorized =
            |hop| [overlay.grant_hop, owned_hop, held_waiting_hop].contains(&Some(hop));
        let gate_distance = |hop: u32| -> Result<BoundedDistance, StepError> {
            crate::kernel::tables::distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                position.route_edge_index as usize,
                position.progress_mm,
                hop as usize + 1,
            )
            .ok_or(StepError::ConflictInvariantViolation)
        };
        let within_window = |distance: BoundedDistance| match distance {
            BoundedDistance::Finite(mm) => reach.is_none_or(|reach| !reach.excludes(mm)),
            BoundedDistance::BeyondFinite => false,
        };
        // Conflict 扫描：最近未授权入口（位置屏障）与制动窗内最近已知阻塞
        // （停止目标）分别记录——近处空闲入口不遮挡窗内更远的已知阻塞
        // （R4-2 复审修）。同一 admission Gate 的多个 passage 用
        // partition_point 整段跳过。申请预览的门排除只跳过该门自身的停止
        // 目标记录（R6-1），位置屏障照常。
        let mut conflict_barrier: Option<(u32, BoundedDistance)> = None;
        let mut conflict_stop: Option<(u32, BoundedDistance)> = None;
        if !skip_conflict {
            #[cfg(test)]
            note_barrier_query(|counts| counts.conflict_scans += 1);
            // R5-3 复审修：一次定位后按 admission_hop 单调顺序推进（合同
            // §10.3 窗内单调行走），不再每门重做 partition_point。
            let mut index = compiled.conflicts.partition_point({
                #[cfg(test)]
                crate::kernel::route_query_research::note_search("tick:4253");
                |entry| entry.admission_hop < first_hop
            });
            while let Some(entry) = compiled.conflicts.get(index) {
                let hop = entry.admission_hop;
                if authorized(hop) {
                    index += 1;
                    continue;
                }
                let distance = gate_distance(hop)?;
                if conflict_barrier.is_none() {
                    conflict_barrier = Some((hop, distance));
                }
                if conflict_stop.is_none() && overlay.exclude_stop_hop != Some(hop) {
                    // 出现记录按路线距离有序：首个窗外目标之后全部窗外。
                    if !within_window(distance) {
                        break;
                    }
                    let occupied = compiled.conflicts[index..]
                        .iter()
                        .take_while(|entry| entry.admission_hop == hop)
                        .any(|entry| {
                            conflict_read.cells_unavailable(state.handle(), &[entry.address()])
                        });
                    let blocked = overlay.conflict_denied_hop == Some(hop)
                        || match self.vehicle_state(state.handle()) {
                            Some(vehicle) => {
                                (occupied
                                    || conflict_read.has_downstream_claims()
                                    || self.handoff_reservations().next().is_some()
                                    || compiled.next_handoff_hop(hop).is_some()
                                    || self.leader_beyond_gate(vehicle, distance))
                                    && self.conflict_storage_blocks_approach(
                                        vehicle,
                                        hop,
                                        conflict_read,
                                        occupied,
                                        staged,
                                    )?
                            }
                            None => occupied,
                        };
                    if blocked {
                        conflict_stop = Some((hop, distance));
                    }
                }
                if conflict_stop.is_some() {
                    break;
                }
                // 跳过同一 admission hop 的其余 passage，保持单调推进。
                while compiled
                    .conflicts
                    .get(index)
                    .is_some_and(|next| next.admission_hop == hop)
                {
                    index += 1;
                }
            }
        }
        // Waiting 扫描：同构二分；已知阻塞 = 容量满载或物理存储不足（R4-3
        // 复审修，生产 PhysicalStorage 口径）或 P4 本拍明确拒绝；申请预览
        // 的门排除同样只跳过该门自身的停止目标记录。
        let mut waiting_barrier: Option<(u32, BoundedDistance)> = None;
        let mut waiting_stop: Option<(u32, BoundedDistance)> = None;
        if !skip_waiting {
            #[cfg(test)]
            note_barrier_query(|counts| counts.waiting_entry_scans += 1);
            let waiting = compiled.waiting.partition_point({
                #[cfg(test)]
                crate::kernel::route_query_research::note_search("tick:4273");
                |entry| entry.entry_hop < first_hop
            });
            for entry in &compiled.waiting[waiting..] {
                let hop = entry.entry_hop;
                if authorized(hop) {
                    continue;
                }
                let distance = gate_distance(hop)?;
                if waiting_barrier.is_none() {
                    waiting_barrier = Some((hop, distance));
                }
                if waiting_stop.is_none() && overlay.exclude_stop_hop != Some(hop) {
                    if !within_window(distance) {
                        break;
                    }
                    let blocked = waiting_zone_unavailable(self, entry, profile)
                        || overlay.waiting_denied_hop == Some(hop);
                    if blocked {
                        waiting_stop = Some((hop, distance));
                    }
                }
                if waiting_stop.is_some() {
                    break;
                }
            }
        }
        // 申请资格不能决定运动屏障。既有裁决权和本拍 grant 只授权各自的 Gate。
        let barrier = [conflict_barrier, waiting_barrier]
            .into_iter()
            .flatten()
            .min_by_key(|&(hop, _)| hop);
        let stop = [conflict_stop, waiting_stop]
            .into_iter()
            .flatten()
            .min_by_key(|&(hop, _)| hop);
        let constraint = barrier
            .map(|(hop, distance)| crate::kernel::waiting::WaitingStopConstraint { distance, hop });
        let stop = stop
            .map(|(hop, distance)| crate::kernel::waiting::WaitingStopConstraint { distance, hop });
        // 停止目标只出现在未授权门上，屏障必先于或同于它被记录。
        let Some(constraint) = constraint else {
            return Ok(stop.map(|stop| ResourceBarrier {
                constraint: stop,
                stop: None,
            }));
        };
        Ok(Some(ResourceBarrier { constraint, stop }))
    }

    pub(crate) fn preview_active_vehicle_with_waiting_stop(
        self,
        state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        horizon: Option<LeaderQueryHorizon>,
    ) -> Option<MotionPreview> {
        self.preview_active_vehicle_with_basis_output(
            state,
            delta_s,
            waiting_stop,
            None,
            horizon,
            None,
        )
    }

    /// 完整运动预览（P2 融合第一遍 / P3 派发补算共用入口）。`conflict_stop`
    /// 传「仅停止目标」形态的拍初资源停止（R6-1：申请预览按合同 §3.1.1
    /// 纳入其他资源的停止义务；位置屏障不进预览——授权后屏障解除会造成
    /// 复用下的少位移）。
    pub(crate) fn preview_active_vehicle_with_basis_output(
        self,
        state: VehicleState,
        delta_s: f32,
        waiting_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        conflict_stop: Option<ResourceBarrier>,
        horizon: Option<LeaderQueryHorizon>,
        basis_output: Option<&mut Option<MotionBasis>>,
    ) -> Option<MotionPreview> {
        let mut bounds = MotionBounds::Unknown;
        let next = self.calculate_active_vehicle_motion(
            state,
            delta_s,
            MotionStops {
                waiting_stop,
                conflict_stop,
                ..MotionStops::default()
            },
            MotionQuery {
                parking_binding: self.committed.parking.binding(state.handle),
                horizon,
                ..MotionQuery::default()
            },
            None,
            MotionOutputs {
                bounds: Some(&mut bounds),
                basis: basis_output,
                ..MotionOutputs::default()
            },
        )?;
        Some(MotionPreview {
            next: next.into(),
            waiting_stop,
            conflict_stop: conflict_stop.and_then(|barrier| barrier.stop),
            bounds,
        })
    }

    /// P2 逐车独立预览原语：受检读取 state/route/profile，求值 Waiting 前视窗
    /// 与必要的运动预览，不触碰共享工作区。融合/分发共用同一领域原语：
    /// state/route/profile 缺失为 `WaitingInvariantViolation`；horizon 或预览
    /// 非有限为 `NonFiniteMotion`。无后续 Gate、Gate 距离非有限或超出前视窗时
    /// 按原语义返回 `None` 字段；明确不可达且无 membership 时保留 horizon，
    /// 省略运动预览，运动内核内部错误随完整求值后移 P5。调用方负责 Active 过滤（`vehicle` 必须来自
    /// `update_sequence` 处的 live 配对）与 `update_sequence` 暂存。
    #[cfg(test)]
    pub(crate) fn waiting_preview_entry(
        self,
        vehicle: crate::VehicleHandle,
        update_sequence: usize,
        delta_s: f32,
        cache_reachability: bool,
    ) -> Result<WaitingPreviewEntry, StepError> {
        self.waiting_preview_entry_with_basis(
            vehicle,
            update_sequence,
            delta_s,
            cache_reachability,
            None,
        )
    }

    pub(crate) fn waiting_preview_entry_with_basis(
        self,
        vehicle: crate::VehicleHandle,
        update_sequence: usize,
        delta_s: f32,
        cache_reachability: bool,
        basis_cache: Option<&mut Vec<MotionBasis>>,
    ) -> Result<WaitingPreviewEntry, StepError> {
        debug_assert_eq!(
            self.committed.live_order.get(update_sequence),
            Some(&vehicle),
            "preview entry provenance"
        );
        #[cfg(test)]
        {
            if crate::kernel::waiting::injected_preview_panics(
                self.binding.world_id,
                update_sequence,
            ) {
                panic!("injected P2 preview panic at logical position {update_sequence}");
            }
            if let Some(error) = crate::kernel::waiting::injected_preview_error(
                self.binding.world_id,
                update_sequence,
            ) {
                return Err(error);
            }
        }
        let row = self
            .committed
            .vehicles
            .active_binding(vehicle)
            .ok_or(StepError::WaitingInvariantViolation)?;
        let compiled = self
            .compiled_route(row.route())
            .ok_or(StepError::WaitingInvariantViolation)?;
        let position = row.position();
        // 同一 C(T) 的保守原语不产生领域错误；仅缓存前缀需要这次计算。
        let gate_reachable = cache_reachability.then(|| {
            crate::kernel::conflict_tick::gate_may_be_reached_on_route(
                self,
                compiled,
                position,
                row.speed_mm_s(),
                row.profile(),
                delta_s,
            )
        });
        let cursor = position.route_edge_index as usize;
        let gate_index = compiled.gate_hops.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("tick:1788");
            |hop| (*hop as usize) < cursor
        });
        let Some(gate_hop) = compiled.gate_hops.get(gate_index).copied() else {
            return Ok(WaitingPreviewEntry {
                gate_reachable,
                horizon: None,
                preview: None,
                basis_index: None,
            });
        };
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(row.profile())
            .ok_or(StepError::WaitingInvariantViolation)?;
        let horizon = leader_query_horizon(row.speed_mm_s(), profile, delta_s)
            .ok_or(StepError::NonFiniteMotion)?;
        let gate_distance = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            cursor,
            position.progress_mm,
            (gate_hop as usize)
                .checked_add(1)
                .ok_or(StepError::WaitingInvariantViolation)?,
        );
        let Some(BoundedDistance::Finite(gate_distance_mm)) = gate_distance else {
            return Ok(WaitingPreviewEntry {
                gate_reachable,
                horizon: Some(horizon),
                preview: None,
                basis_index: None,
            });
        };
        if gate_distance_mm > horizon.front_query_mm {
            return Ok(WaitingPreviewEntry {
                gate_reachable,
                horizon: Some(horizon),
                preview: None,
                basis_index: None,
            });
        }
        // 本拍可达性不是运动复用证明；这里只省略没有 membership 的入口
        // 预览。已有 horizon 仍供 P5 使用，最终运动及资源转移不能省略。
        if gate_reachable == Some(false) && row.control().waiting.is_none() {
            return Ok(WaitingPreviewEntry {
                gate_reachable,
                horizon: Some(horizon),
                preview: None,
                basis_index: None,
            });
        }
        // R6-1 复审修：P2 第一遍预览纳入拍初已知资源停止目标（合同
        // §3.1.1——申请预览仅排除本次待申请资源自身；排除在 P3 派发按
        // 门叠加，这里给全量版供缓存与派发复用）。无停止目标时与原
        // conflict=None 预览逐位一致。
        let tick_stop = self
            .resource_stop_at(
                &row.state(),
                delta_s,
                compiled,
                Some(profile),
                None,
                ResourceStopSurface {
                    overlay: ResourceStopOverlay::default(),
                    conflict_read: self.conflict_read(),
                    staged: crate::kernel::conflict_tick::StagedPassages::default(),
                },
            )?
            .and_then(|barrier| barrier.stop)
            .map(|stop| ResourceBarrier {
                constraint: stop,
                stop: Some(stop),
            });
        let mut basis = None;
        let preview = self
            .preview_active_vehicle_with_basis_output(
                row.state(),
                delta_s,
                None,
                tick_stop,
                Some(horizon),
                (cache_reachability && basis_cache.is_some()).then_some(&mut basis),
            )
            .ok_or(StepError::NonFiniteMotion)?;
        let basis_index = basis_cache
            .and_then(|bases| basis.and_then(|basis| store_motion_payload(bases, basis)));
        Ok(WaitingPreviewEntry {
            gate_reachable,
            horizon: Some(horizon),
            preview: Some(preview),
            basis_index,
        })
    }

    /// 用指定前车空隙预测本拍硬截断。不写入世界。
    ///
    /// `leader_constraint_only` 时硬房间只含这名前车的快照空隙。否则先问下一拍
    /// 会不会在入口硬截断，再交给现有运动内核。红灯、无信号拒绝门和路的尽头
    /// 仍由内核处理。材料不齐时这次预览失败，不假装有一个停得住的停车点。
    pub(crate) fn placement_motion(
        self,
        state: VehicleState,
        leader: Option<(i64, u32)>,
        leader_constraint_only: bool,
        update_sequence: u32,
        extra_stop: Option<crate::kernel::waiting::WaitingStopConstraint>,
        incoming: &[ApproachNote],
    ) -> Result<PlacementMotion, PlacementMotionError> {
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let mut refused_entry = None;
        let admission_stop = if leader_constraint_only {
            extra_stop
        } else {
            match self.admission_stop(&state, update_sequence, incoming) {
                AdmissionPreview::Clear => extra_stop,
                AdmissionPreview::Stop(stop) => {
                    refused_entry = Some(stop.distance);
                    Some(closer_stop(stop, extra_stop))
                }
                AdmissionPreview::Undecided(stop) => Some(closer_stop(stop, extra_stop)),
                AdmissionPreview::Unprovable => return Err(PlacementMotionError::Unprovable),
                AdmissionPreview::Alloc => return Err(PlacementMotionError::Alloc),
            }
        };
        let mut bounds = MotionBounds::Unknown;
        // 生成预检的停止点全部来自实际事实（让行/排队/候选占位截断），按
        // 「已知阻塞」参与速度归约（F2' 二分的位置屏障通道只属于运行期
        // 未授权入口）。
        let admission_barrier = admission_stop.map(|constraint| ResourceBarrier {
            constraint,
            stop: Some(constraint),
        });
        self.calculate_active_vehicle_motion(
            state,
            delta_s,
            MotionStops {
                conflict_stop: admission_barrier,
                leader_constraint_only,
                ..MotionStops::default()
            },
            MotionQuery {
                parking_binding: self.committed.parking.binding(state.handle),
                leader_gap_override: Some(leader),
                ..MotionQuery::default()
            },
            None,
            MotionOutputs {
                bounds: Some(&mut bounds),
                ..MotionOutputs::default()
            },
        )
        .ok_or(PlacementMotionError::Unprovable)?;
        let (committed_travel_mm, hard_clamped) = match bounds {
            MotionBounds::HardStopped => (0, true),
            MotionBounds::Travel {
                committed_mm,
                exhausted,
                ..
            } => (committed_mm, exhausted),
            MotionBounds::Unknown => return Err(PlacementMotionError::Unprovable),
        };
        Ok(PlacementMotion {
            committed_travel_mm,
            hard_clamped,
            refused_entry,
        })
    }

    /// 下一拍会在哪一处够得到的入口硬截断。够不到的后缀不再查让行、下游或排队。
    pub(super) fn admission_stop(
        self,
        state: &VehicleState,
        candidate_sequence: u32,
        incoming: &[ApproachNote],
    ) -> AdmissionPreview {
        #[cfg(any(test, feature = "placement-fixtures"))]
        if state.handle.index() == u32::MAX {
            CANDIDATE_ADMISSION_CALLS.with(|cell| cell.set(cell.get().saturating_add(1)));
        }
        let source = ContenderBuilt {
            generation: self.binding.world_generation,
            sequence: self.committed.observation_state_sequence,
        };
        if self.derived.spawn_contenders.built_for != Some(source) {
            return AdmissionPreview::Unprovable;
        }
        let Some(compiled) = self.compiled_route(state.route) else {
            return AdmissionPreview::Clear;
        };
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile);
        let Some(profile) = profile else {
            return AdmissionPreview::Unprovable;
        };
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let reach = MotionReach::from_tick(state.speed_mm_s, profile.max_accel(), delta_s);
        let first_hop = if state.progress_mm == 0 && state.carry_um == 0 {
            state.route_edge_index.saturating_sub(1)
        } else {
            state.route_edge_index
        };
        let mut conflict_index = compiled.conflicts.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("tick:1942");
            |entry| entry.admission_hop < first_hop
        });
        let mut waiting_index = compiled.waiting.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("tick:1945");
            |entry| entry.entry_hop < first_hop
        });
        let mut deferred: Option<crate::kernel::waiting::WaitingStopConstraint> = None;
        let mut blocked_by_reach = false;
        let mut granted_hop: Option<u32> = None;
        loop {
            let conflict_hop = compiled
                .conflicts
                .get(conflict_index)
                .map(|entry| entry.admission_hop);
            let waiting_hop = compiled
                .waiting
                .get(waiting_index)
                .map(|entry| entry.entry_hop);
            let Some(hop) = (match (conflict_hop, waiting_hop) {
                (Some(conflict), Some(waiting)) => Some(conflict.min(waiting)),
                (Some(conflict), None) => Some(conflict),
                (None, Some(waiting)) => Some(waiting),
                (None, None) => None,
            }) else {
                break;
            };
            let Some(stop_index) = usize::try_from(hop).ok().and_then(|hop| hop.checked_add(1))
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
            let within = match distance {
                BoundedDistance::Finite(mm) => reach.is_none_or(|reach| !reach.excludes(mm)),
                BoundedDistance::BeyondFinite => false,
            };
            if let Some(stop) = deferred
                && hop >= stop.hop
            {
                return AdmissionPreview::Undecided(stop);
            }
            if !within {
                blocked_by_reach = true;
                break;
            }
            if granted_hop.is_some_and(|granted| hop > granted) {
                return AdmissionPreview::Undecided(
                    crate::kernel::waiting::WaitingStopConstraint { distance, hop },
                );
            }
            let mut hop_granted = false;
            if conflict_hop == Some(hop) {
                if self.hop_is_restrictive(compiled, hop, state.profile) {
                    break;
                }
                match self.conflict_hop_admission(
                    state,
                    compiled,
                    ConflictHopGate {
                        hop,
                        occurrence_index: conflict_index,
                        gate_distance: distance,
                    },
                    candidate_sequence,
                    incoming,
                ) {
                    AdmissionPreview::Clear => hop_granted = true,
                    other => return other,
                }
                while conflict_index < compiled.conflicts.len()
                    && compiled.conflicts[conflict_index].admission_hop == hop
                {
                    conflict_index = conflict_index.saturating_add(1);
                }
            }
            if waiting_hop == Some(hop) {
                match self.waiting_hop_admission(
                    state,
                    compiled,
                    waiting_index,
                    distance,
                    candidate_sequence,
                    profile.min_gap_mm(),
                ) {
                    AdmissionPreview::Clear => hop_granted = true,
                    AdmissionPreview::Undecided(stop) => deferred = Some(stop),
                    other => return other,
                }
                waiting_index = compiled.waiting.len();
            }
            if hop_granted {
                granted_hop = Some(hop);
            }
        }
        if blocked_by_reach {
            AdmissionPreview::Clear
        } else if let Some(stop) = deferred {
            AdmissionPreview::Undecided(stop)
        } else {
            AdmissionPreview::Clear
        }
    }

    pub(super) fn hop_is_restrictive(
        self,
        compiled: &CompiledRoute,
        hop: u32,
        profile: VehicleProfileOrdinal,
    ) -> bool {
        usize::try_from(hop).ok().is_some_and(|index| {
            compiled
                .hop_gate
                .get(index)
                .copied()
                .flatten()
                .is_some_and(|gate| self.gate_is_restrictive(gate, profile))
        })
    }

    pub(super) fn conflict_hop_admission(
        self,
        state: &VehicleState,
        compiled: &CompiledRoute,
        gate: ConflictHopGate,
        candidate_sequence: u32,
        incoming: &[ApproachNote],
    ) -> AdmissionPreview {
        let ConflictHopGate {
            hop,
            occurrence_index,
            gate_distance,
        } = gate;
        let overlay = CandidateOverlay {
            incoming,
            obstacle: (state.handle.index() == u32::MAX).then_some(NewVehicle {
                state,
                update_sequence: candidate_sequence,
            }),
        };
        let stop = AdmissionPreview::Stop(crate::kernel::waiting::WaitingStopConstraint {
            distance: gate_distance,
            hop,
        });
        let mut index = occurrence_index;
        let mut owned = false;
        while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop {
            let address = compiled.conflicts[index].address();
            if self
                .conflict_read()
                .cells_unavailable(state.handle, std::slice::from_ref(&address))
            {
                owned = true;
            }
            index = index.saturating_add(1);
        }
        if owned {
            return stop;
        }
        let Some(rank) =
            self.candidate_rank(compiled, hop, occurrence_index, state, candidate_sequence)
        else {
            return AdmissionPreview::Unprovable;
        };
        let staged = match self.acquisitions_before(rank, overlay) {
            Ok(staged) => staged,
            Err(preview) => return preview,
        };
        index = occurrence_index;
        while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop {
            let occurrence = &compiled.conflicts[index];
            let zone = occurrence.zone.index();
            if self.derived.spawn_contenders.best.get(zone).is_none() {
                return AdmissionPreview::Unprovable;
            }
            if staged.zones.contains(&zone) {
                return stop;
            }
            index = index.saturating_add(1);
        }
        if !rank.is_protected() {
            match self.yield_outcome(state, compiled, hop, occurrence_index, &[]) {
                YieldAdmission::Clear => {}
                YieldAdmission::Stop => return stop,
                YieldAdmission::Unprovable => return AdmissionPreview::Unprovable,
            }
        }
        self.downstream_admission(state, compiled, hop, gate_distance, rank, overlay)
    }

    pub(super) fn candidate_rank(
        self,
        compiled: &CompiledRoute,
        hop: u32,
        occurrence_index: usize,
        state: &VehicleState,
        candidate_sequence: u32,
    ) -> Option<ContenderRank> {
        let gate = compiled
            .hop_gate
            .get(usize::try_from(hop).ok()?)
            .copied()
            .flatten()?;
        let protected = match self.gate_policy_decision(gate, state.profile) {
            crate::GatePolicyDecision::DenyAndStop => return None,
            crate::GatePolicyDecision::Candidate(crate::GateCandidateKind::Protected) => true,
            crate::GatePolicyDecision::Candidate(_) => false,
        };
        let policy = self.policy()?;
        let mut priority = None;
        let mut saw_stream = false;
        let mut index = occurrence_index;
        while index < compiled.conflicts.len() && compiled.conflicts[index].admission_hop == hop {
            let rule = policy.stream(compiled.conflicts[index].stream, state.class)?;
            saw_stream = true;
            priority =
                Some(priority.map_or(rule.priority(), |current: i32| current.min(rule.priority())));
            index = index.saturating_add(1);
        }
        if !saw_stream {
            return None;
        }
        let (first_eligible, waiting_sequence) =
            self.admission_clocks(state, hop, occurrence_index as u32);
        Some(ContenderRank::new(
            protected,
            priority,
            first_eligible,
            waiting_sequence,
            candidate_sequence,
        ))
    }

    pub(super) fn admission_clocks(
        self,
        state: &VehicleState,
        hop: u32,
        occurrence_index: u32,
    ) -> (u64, Option<u64>) {
        let stored = self
            .committed
            .conflict_eligibility
            .get(state.handle.index() as usize)
            .copied()
            .flatten();
        // 正式步进把新资格记在下一拍。预览漏记时也用下一拍，不能和刚记下的车挤在同一拍。
        let first = stored
            .and_then(|item| item.tick_if_same_passage(state.route, hop, occurrence_index))
            .unwrap_or_else(|| self.committed.tick_index.saturating_add(1));
        let waiting = state
            .waiting_membership
            .map(|member| member.admission_sequence);
        (first, waiting)
    }
}
