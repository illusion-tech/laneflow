//! 跨修订直移核心（#302 切换合同 §3；#513 C-2 部分）。
//!
//! LFSD 认证消费见 [`crate::admin::cutover`] 的描述符方法。本模块交付另外两件：
//! base→target 稳定引用重绑表（两侧 `SharedIdentityIndex` 共同解析，LFSD
//! 绑定行完成两侧制品交叉验证后，映射正本即身份索引对）与结构克隆迁移
//! （候选与旧世界槽位布局一致——当期句柄恒等保持；逐实体重绑即重验证，
//! 任一实体引用不存在或原样重绑违反 target 不变量都整体失败关闭）。

mod conflict;
mod rebinding;

pub(crate) use self::conflict::{
    ConflictCutoverFinalizationPlan, conflict_passage_semantics_continuous,
    finalize_conflict_cutover_floors, migrate_conflict_state, project_expected_conflict,
};
pub(crate) use self::rebinding::{
    CrossRevisionRebinding, revalidate_waiting_routes, vehicle_state_from_delta,
};
use self::rebinding::{
    try_clone, try_reserve_staging_exact, try_staging_slice, try_staging_vec,
    waiting_occurrences_rebind,
};
#[cfg(test)]
use crate::{RouteHandle, VehicleState};
#[cfg(test)]
use laneflow_static_contract::{LaneEdgeOrdinal, ParkingSpaceOrdinal};

use crate::kernel::state::WorldState;

use std::sync::Arc;

use laneflow_static_contract::{EntityKind, SignalAspect, WaitingZoneOrdinal};
use laneflow_static_network::SharedNetworkRevision;

use crate::admin::migration_journal::VehicleDelta;
use crate::kernel::parking::ParkingRuntimeState;
use crate::kernel::tables::{RouteSlot, VehicleSlot, route_access_denied};
use crate::{
    CommittedNetworkSource, CutoverError, ParkingBinding, ParkingReservation, ParkingSpaceState,
    ParkingTarget, VehicleHandle, VehicleStatus, VirtualEntryAnchorSelector,
};

#[cfg(test)]
thread_local! {
    static STAGING_RESERVATIONS_BEFORE_FAILURE: core::cell::Cell<Option<usize>> =
        const { core::cell::Cell::new(None) };
    static CONFLICT_MIGRATION_CALLS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: STAGING_RESERVATIONS_BEFORE_FAILURE, CONFLICT_MIGRATION_CALLS);

#[cfg(test)]
pub(crate) fn reset_conflict_migration_calls() {
    CONFLICT_MIGRATION_CALLS.with(|calls| calls.set(0));
}

#[cfg(test)]
pub(crate) fn conflict_migration_calls() -> usize {
    CONFLICT_MIGRATION_CALLS.with(core::cell::Cell::get)
}

#[cfg(test)]
struct StagingAllocationFailpointReset(Option<usize>);

#[cfg(test)]
impl Drop for StagingAllocationFailpointReset {
    fn drop(&mut self) {
        STAGING_RESERVATIONS_BEFORE_FAILURE.with(|remaining| remaining.set(self.0));
    }
}

/// 只供同线程单元测试确定性覆盖第 N 次切换暂存预留失败。
#[cfg(test)]
pub(crate) fn with_staging_allocation_failure_after<T>(
    successful_reservations: usize,
    run: impl FnOnce() -> T,
) -> T {
    STAGING_RESERVATIONS_BEFORE_FAILURE.with(|remaining| {
        let _reset =
            StagingAllocationFailpointReset(remaining.replace(Some(successful_reservations)));
        run()
    })
}

/// 把 `world` 的动态状态结构克隆到 `target_revision` 上并完成直移。
///
/// 候选与旧世界槽位布局一致（当期 `RouteHandle` / `VehicleHandle` 恒等保持，
/// 切换合同 §3 逻辑恒等）；tick/时间/游标保持克隆时点的基线值。逐实体
/// 重绑即重验证：任一引用不存在、路线重编译失败或车辆原样重绑违反
/// target 不变量（进度越界、超速、后缀访问被拒、与其它迁移车辆重叠）都
/// 返回错误并丢弃候选——旧世界从不被本函数触及。
#[cfg(test)]
pub(crate) fn migrate_structural_clone(
    world: &WorldState,
    target_revision: Arc<SharedNetworkRevision>,
    target_source: CommittedNetworkSource,
    rebinding: &CrossRevisionRebinding,
) -> Result<WorldState, CutoverError> {
    migrate_structural_clone_with_conflict_plan(world, target_revision, target_source, rebinding)
        .map(|(candidate, _)| candidate)
}

pub(crate) fn migrate_structural_clone_with_conflict_plan(
    world: &WorldState,
    target_revision: Arc<SharedNetworkRevision>,
    target_source: CommittedNetworkSource,
    rebinding: &CrossRevisionRebinding,
) -> Result<(WorldState, ConflictCutoverFinalizationPlan), CutoverError> {
    if !world.committed.handoffs.is_empty() {
        return Err(CutoverError::ActiveHandoff);
    }
    world.validate_cutover_policy(&target_revision)?;
    let policy_binding = crate::kernel::policy::WorldPolicyBinding::install(
        &target_revision,
        world.policy_selection(),
        world.binding.config.fixed_delta_time_ms(),
    )
    .map_err(CutoverError::PolicyInstall)?;
    let target_traffic = target_revision.traffic();

    // 路线：逐槽位重绑边序数并对 target 修订重编译（等价重执行 register_route
    // 的编译检查）。
    let mut routes = Vec::new();
    routes
        .try_reserve_exact(world.committed.routes.len())
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    let mut conflict_occurrence_total = 0_u64;
    for slot in &world.committed.routes {
        let Some(compiled) = slot.compiled.as_ref() else {
            routes.push(RouteSlot {
                generation: slot.generation,
                compiled: None,
                live_vehicles: slot.live_vehicles,
            });
            continue;
        };
        let mut target_edges = Vec::new();
        target_edges
            .try_reserve_exact(compiled.edges.len())
            .map_err(|_| CutoverError::StagingAllocFailed)?;
        for edge in &compiled.edges {
            let Some(target_edge) = rebinding.lane_edge(*edge) else {
                return Err(CutoverError::UnmappableLaneEdge {
                    base_edge: edge.raw(),
                });
            };
            target_edges.push(target_edge);
        }
        let migrated = rebinding
            .compile_route_with_windows(
                &world.binding.revision,
                &target_revision,
                &target_edges,
                compiled.handoff_windows(),
                conflict_occurrence_total,
                world.binding.config.route_conflict_occurrence_capacity(),
            )
            .map_err(|error| match error {
                crate::RouteError::AllocationFailed => CutoverError::StagingAllocFailed,
                crate::RouteError::ConflictOccurrenceCapacityExceeded {
                    current,
                    added,
                    capacity,
                } => CutoverError::ConflictOccurrenceCapacityExceeded {
                    total: current.saturating_add(added),
                    capacity,
                },
                _ => CutoverError::RouteRevalidationFailed,
            })?;
        if !waiting_occurrences_rebind(compiled, &migrated, rebinding) {
            return Err(CutoverError::WaitingRevalidationFailed);
        }
        conflict_occurrence_total = conflict_occurrence_total
            .checked_add(
                u64::try_from(migrated.conflicts.len())
                    .expect("conflict occurrence count fits u64"),
            )
            .expect("route conflict capacity preflight guarantees room");
        routes.push(RouteSlot {
            generation: slot.generation,
            compiled: Some(migrated),
            live_vehicles: slot.live_vehicles,
        });
    }

    // 车辆：车型序号不变，类别重绑，整值运动状态原样保留。停车由下方唯一 aggregate 重建。
    let mut vehicles = crate::kernel::vehicle_store::VehicleStore::default();
    vehicles
        .try_reserve_exact(world.committed.vehicles.len())
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    for slot in &world.committed.vehicles {
        let Some(state) = slot.state.as_ref() else {
            vehicles.push(VehicleSlot {
                generation: slot.generation,
                state: None,
            });
            continue;
        };
        let mut migrated = *state;
        migrated.class = rebinding.participant_class(state.class).ok_or(
            CutoverError::UnmappableParticipantClass {
                base_class: state.class.raw(),
            },
        )?;
        migrated.maneuver_traversal = None;
        migrated.waiting_membership = None;
        vehicles
            .try_prepare_state(vehicles.len(), Some(migrated))
            .map_err(|_| CutoverError::StagingAllocFailed)?;
        vehicles.push(VehicleSlot {
            generation: slot.generation,
            state: Some(migrated),
        });
    }

    // 停车 aggregate：显式资源按 stable space 重绑；virtual target 按 stable facility
    // 重绑，Reserved selected entry 再用 exact (stable LaneEdge, progress_mm) 解析。
    let target_space_count = usize::try_from(
        target_traffic
            .entity_counts()
            .count(EntityKind::ParkingSpace),
    )
    .expect("target parking space count fits usize");
    let target_facility_count = usize::try_from(
        target_traffic
            .entity_counts()
            .count(EntityKind::ParkingFacility),
    )
    .expect("target parking facility count fits usize");
    let vehicle_capacity = usize::try_from(world.binding.config.vehicle_capacity()).unwrap_or(0);
    let mut parking =
        ParkingRuntimeState::try_new(target_space_count, target_facility_count, vehicle_capacity)
            .map_err(|()| CutoverError::StagingAllocFailed)?;
    for vehicle in world.committed.live_order.iter().copied() {
        let Some(binding) = world.committed.parking.binding(vehicle) else {
            continue;
        };
        let slot_index = usize::try_from(vehicle.index()).expect("vehicle index fits usize");
        parking
            .try_reserve_binding_slot(slot_index)
            .map_err(|()| CutoverError::StagingAllocFailed)?;
        let migrated = match binding {
            ParkingBinding::Reserved(reservation) => {
                let (target, selector) = match reservation.target() {
                    ParkingTarget::ExplicitSpace(base_space) => {
                        let target_space = rebinding.parking_space(base_space).ok_or(
                            CutoverError::UnmappableParkingSpace {
                                base_space: base_space.raw(),
                            },
                        )?;
                        (ParkingTarget::ExplicitSpace(target_space), None)
                    }
                    ParkingTarget::VirtualPool(base_facility) => {
                        let target_facility = rebinding.parking_facility(base_facility).ok_or(
                            CutoverError::UnmappableParkingFacility {
                                base_facility: base_facility.raw(),
                            },
                        )?;
                        let base_selector = reservation.virtual_entry_selector().ok_or(
                            CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            },
                        )?;
                        let base_view = world
                            .binding
                            .revision
                            .traffic()
                            .relations()
                            .parking_facility(base_facility)
                            .ok_or(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            })?;
                        let base_anchor = base_view
                            .virtual_entries()
                            .get(base_selector.index())
                            .ok_or(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            })?;
                        let target_edge = rebinding.lane_edge(base_anchor.lane_edge()).ok_or(
                            CutoverError::UnmappableLaneEdge {
                                base_edge: base_anchor.lane_edge().raw(),
                            },
                        )?;
                        let target_view = target_traffic
                            .relations()
                            .parking_facility(target_facility)
                            .ok_or(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            })?;
                        let selector_index = target_view
                            .virtual_entries()
                            .iter()
                            .position(|anchor| {
                                anchor.lane_edge() == target_edge
                                    && anchor.progress_mm() == base_anchor.progress_mm()
                            })
                            .ok_or(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            })?;
                        (
                            ParkingTarget::VirtualPool(target_facility),
                            Some(VirtualEntryAnchorSelector::from_raw(
                                u32::try_from(selector_index)
                                    .expect("virtual entry selector fits u32"),
                            )),
                        )
                    }
                };
                ParkingBinding::Reserved(ParkingReservation::new(
                    target,
                    reservation.route(),
                    reservation.entry_route_occurrence(),
                    selector,
                ))
            }
            ParkingBinding::Occupied(base_target) => {
                let target = match base_target {
                    ParkingTarget::ExplicitSpace(base_space) => {
                        ParkingTarget::ExplicitSpace(rebinding.parking_space(base_space).ok_or(
                            CutoverError::UnmappableParkingSpace {
                                base_space: base_space.raw(),
                            },
                        )?)
                    }
                    ParkingTarget::VirtualPool(base_facility) => ParkingTarget::VirtualPool(
                        rebinding.parking_facility(base_facility).ok_or(
                            CutoverError::UnmappableParkingFacility {
                                base_facility: base_facility.raw(),
                            },
                        )?,
                    ),
                };
                ParkingBinding::Occupied(target)
            }
        };
        match migrated {
            ParkingBinding::Reserved(reservation) => {
                match reservation.target() {
                    ParkingTarget::ExplicitSpace(space) => {
                        if parking.explicit_state(space) != Some(ParkingSpaceState::Vacant) {
                            return Err(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            });
                        }
                    }
                    ParkingTarget::VirtualPool(facility) => {
                        let state = parking.virtual_state(facility).ok_or(
                            CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            },
                        )?;
                        let capacity = target_traffic
                            .relations()
                            .parking_facility(facility)
                            .ok_or(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            })?
                            .virtual_capacity();
                        let used = state
                            .reserved_count
                            .checked_add(state.occupied_count)
                            .ok_or(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            })?;
                        if used >= capacity {
                            return Err(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            });
                        }
                    }
                }
                parking.insert_reserved(vehicle, reservation);
            }
            ParkingBinding::Occupied(target) => {
                match target {
                    ParkingTarget::ExplicitSpace(space) => {
                        if parking.explicit_state(space) != Some(ParkingSpaceState::Vacant) {
                            return Err(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            });
                        }
                    }
                    ParkingTarget::VirtualPool(facility) => {
                        let state = parking.virtual_state(facility).ok_or(
                            CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            },
                        )?;
                        let capacity = target_traffic
                            .relations()
                            .parking_facility(facility)
                            .ok_or(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            })?
                            .virtual_capacity();
                        let used = state
                            .reserved_count
                            .checked_add(state.occupied_count)
                            .ok_or(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            })?;
                        if used >= capacity {
                            return Err(CutoverError::ParkingRevalidationFailed {
                                vehicle: vehicle.index(),
                            });
                        }
                    }
                }
                parking.insert_occupied(vehicle, target);
            }
        }
    }

    let group_count = usize::try_from(
        target_traffic
            .entity_counts()
            .count(EntityKind::SignalGroup),
    )
    .expect("target signal group count fits usize");

    let mut free_routes = try_clone(world.committed.free_routes.as_slice())?;
    let mut free_vehicles = try_clone(world.committed.free_vehicles.as_slice())?;
    let mut live_order = try_clone(world.committed.live_order.as_slice())?;
    let mut active_order = try_clone(world.derived.active_order.as_slice())?;
    // install 同构容量余量：晋升后的世界在配置容量内的生命周期命令不触发
    // 无检分配；窗口重放的 push 同界（上游注册已受容量约束）。
    let route_capacity = usize::try_from(world.binding.config.route_capacity()).unwrap_or(0);
    routes
        .try_reserve_exact(route_capacity.saturating_sub(routes.len()))
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    free_routes
        .try_reserve_exact(route_capacity.saturating_sub(free_routes.len()))
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    vehicles
        .try_reserve_exact(vehicle_capacity.saturating_sub(vehicles.len()))
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    free_vehicles
        .try_reserve_exact(vehicle_capacity.saturating_sub(free_vehicles.len()))
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    live_order
        .try_reserve_exact(vehicle_capacity.saturating_sub(live_order.len()))
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    active_order
        .try_reserve_exact(vehicle_capacity.saturating_sub(active_order.len()))
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    let mut next_states = Vec::new();
    next_states
        .try_reserve_exact(world.workspace.next_states.capacity())
        .map_err(|_| CutoverError::StagingAllocFailed)?;
    let motion_next =
        crate::kernel::motion_updates::MotionUpdates::try_with_capacity(vehicle_capacity)
            .map_err(|_| CutoverError::StagingAllocFailed)?;
    let mut signal_aspects = Vec::new();
    try_reserve_staging_exact(&mut signal_aspects, group_count)?;
    signal_aspects.resize(group_count, SignalAspect::Red);
    let mut next_signal_aspects = Vec::new();
    try_reserve_staging_exact(&mut next_signal_aspects, group_count)?;
    next_signal_aspects.resize(group_count, SignalAspect::Red);
    let waiting_zone_count = usize::try_from(
        target_revision
            .traffic()
            .entity_counts()
            .count(laneflow_static_contract::EntityKind::WaitingZone),
    )
    .expect("waiting zone count fits usize");
    let conflict_arbiter =
        crate::kernel::conflict::ConflictArbiter::install(&target_revision, vehicle_capacity)
            .map_err(|_| CutoverError::StagingAllocFailed)?;

    // occurrence 总数重算（迁移不增减边数；防御性闭合后文校验容量）。
    let mut occurrence_total: u64 = 0;
    for slot in &routes {
        if let Some(compiled) = slot.compiled.as_ref() {
            occurrence_total +=
                u64::try_from(compiled.edges.len()).expect("route edge count fits u64");
        }
    }

    let revision = target_revision;
    let source = target_source;
    let world_id = world.binding.world_id;
    let world_generation = world.binding.world_generation;
    let config = world.binding.config;
    let (conflict, conflict_indexes, conflict_workspace) = conflict_arbiter.into_parts();
    let conflict_eligibility = try_staging_vec(vehicle_capacity)?;
    let conflict_candidates = try_staging_vec(vehicle_capacity)?;
    let conflict_candidate_order = try_staging_vec(vehicle_capacity)?;
    let conflict_schedule = crate::kernel::conflict_tick::ConflictSchedule::default();
    let conflict_candidate_cells = Vec::new();
    let conflict_candidate_downstream = Vec::new();
    let conflict_cell_work = Vec::new();
    let conflict_downstream_work = Vec::new();
    let conflict_grants = try_staging_vec(vehicle_capacity)?;
    let conflict_motion_by_vehicle = try_staging_slice(vehicle_capacity)?;
    let conflict_next_eligibility = try_staging_slice(vehicle_capacity)?;
    let conflict_passage_transitions = Vec::new();
    let conflict_changed_owners = try_staging_vec(vehicle_capacity)?;
    let waiting_dependencies = crate::kernel::waiting_dependencies::WaitingDependencies::default();
    let conflict_staged_decisions = try_staging_vec(vehicle_capacity)?;
    let latest_conflict_decisions = try_staging_vec(vehicle_capacity)?;
    let tick_index = world.committed.tick_index;
    let time_ms = world.committed.time_ms;
    let command_cursor = world.committed.command_cursor;
    let event_cursor = world.committed.event_cursor;
    let observation_state_sequence = world.committed.observation_state_sequence;
    let signal_aspects = signal_aspects.into_boxed_slice();
    let next_signal_aspects = next_signal_aspects.into_boxed_slice();
    let live_route_count = world.committed.live_route_count;
    let live_route_edge_occurrence_count = occurrence_total;
    let live_route_conflict_occurrence_count = conflict_occurrence_total;
    let waiting_zones = try_staging_slice(waiting_zone_count)?;
    let waiting_queue_ends = try_staging_slice(waiting_zone_count)?;
    let waiting_links = try_staging_slice(vehicle_capacity)?;
    let waiting_occupied_storage_mm = try_staging_slice(waiting_zone_count)?;
    let profiles = laneflow_static_network::ResolvedVehicleProfiles::bind(
        &revision,
        std::sync::Arc::clone(world.binding.profiles.profile_set()),
    )?;
    let turns = crate::kernel::clearance::TurnBinding::bind(
        &revision,
        &source,
        &profiles,
        &policy_binding,
        config.fixed_delta_time_ms(),
    )
    .map_err(crate::InstallError::from)
    .map_err(CutoverError::PolicyInstall)?;
    let mut stack_gaps_mm = try_staging_vec(profiles.classes().len())?;
    let profile_bounds = crate::kernel::profile_bounds::ProfileSearchBounds::from_profiles(
        revision.traffic(),
        config,
        profiles.vehicles(),
        &mut stack_gaps_mm,
    );
    if stack_gaps_mm.as_slice() != world.binding.stack_gaps_mm.as_ref() {
        return Err(CutoverError::StackGapMismatch);
    }
    let waiting_member_rows = try_staging_vec(vehicle_capacity)?;
    let waiting_claims = try_staging_vec(vehicle_capacity)?;
    let waiting_plans =
        crate::kernel::waiting::WaitingPlans::new(try_staging_vec(vehicle_capacity)?);
    let waiting_plan_by_vehicle = try_staging_slice(vehicle_capacity)?;
    let next_state_by_vehicle = try_staging_slice(vehicle_capacity)?;
    let waiting_staged_decisions = Vec::new();
    let staged_transition_events = Vec::new();
    let waiting_next_counters = try_staging_slice(waiting_zone_count)?;
    let waiting_staged_occupancy = try_staging_slice(waiting_zone_count)?;
    let waiting_staged_storage_mm = try_staging_slice(waiting_zone_count)?;
    let latest_waiting_decisions = Vec::new();
    let latest_transition_events = Vec::new();
    let (occupancy, occupancy_scratch) =
        crate::kernel::occupancy::OccupancyIndex::with_capacity(0, 0);
    let mut candidate = WorldState {
        binding: crate::kernel::state::WorldBindingState {
            turns,
            profiles,
            policy_binding,
            revision,
            source,
            world_id,
            world_generation,
            config,
            stack_gaps_mm: stack_gaps_mm.into_boxed_slice(),
            profile_bounds,
        },
        committed: crate::kernel::state::CommittedWorldState {
            handoffs: Vec::new(),
            conflict,
            conflict_eligibility: conflict_eligibility.into(),
            latest_conflict_decisions,
            tick_index,
            time_ms,
            command_cursor,
            event_cursor,
            observation_state_sequence,
            signal_aspects,
            routes,
            free_routes,
            live_route_count,
            live_route_edge_occurrence_count,
            live_route_conflict_occurrence_count,
            vehicles,
            free_vehicles,
            live_order,
            parking,
            waiting_zones,
            latest_waiting_decisions,
            latest_transition_events,
        },
        derived: crate::kernel::state::DerivedIndexes {
            handoff_plans: Vec::new(),
            conflict: conflict_indexes,
            active_order,
            live_order_index: Default::default(),
            waiting_queue_ends,
            waiting_links,
            waiting_occupied_storage_mm,
            waiting_member_rows,
            occupancy,
            spawn_overlap: Default::default(),
            spawn_contenders: Default::default(),
        },
        workspace: crate::kernel::state::TickWorkspace {
            conflict: conflict_workspace,
            conflict_candidates,
            conflict_candidate_order,
            conflict_schedule,
            conflict_candidate_cells,
            conflict_candidate_downstream,
            conflict_cell_work,
            conflict_downstream_work,
            conflict_grants,
            conflict_motion_by_vehicle,
            conflict_next_eligibility,
            conflict_table_writes: Default::default(),
            committed_check: Default::default(),
            conflict_passage_transitions,
            conflict_changed_owners,
            waiting_dependencies,
            conflict_staged_decisions,
            next_signal_aspects,
            waiting_claims,
            waiting_plans,
            waiting_plan_by_vehicle,
            next_state_by_vehicle,
            waiting_staged_decisions,
            waiting_non_entry_anchors: Vec::new(),
            staged_transition_events,
            waiting_next_counters,
            waiting_staged_occupancy,
            waiting_staged_storage_mm,
            occupancy_scratch,
            command_occupancy: crate::kernel::occupancy::CommandOccupancy::Rebuild,
            motion_cache: Vec::new(),
            motion_cache_spare: Vec::new(),
            motion_bases: Vec::new(),
            motion_cursor_rows: Vec::new(),
            motion_cursor_identity: None,
            motion_previews: Vec::new(),
            waiting_preview_bases: Vec::new(),
            waiting_preview_payloads: Vec::new(),
            next_states,
            motion_next,
            handoff_buffers: Default::default(),
            motion_kernel: world.workspace.motion_kernel,
            waiting_preview_inputs: Vec::new(),
            waiting_preview_slots: Vec::new(),
            conflict_inputs: Vec::new(),
            conflict_slots: Vec::new(),
            frontier_maintenance: crate::kernel::entry_frontier::FrontierMaintenance::default(),
        },
        admin: world.admin.for_cutover(),
    };
    candidate
        .admin
        .check_binding(&candidate.binding, &candidate.binding.revision)?;
    if candidate.committed.live_route_edge_occurrence_count
        > world.binding.config.route_edge_occurrence_capacity()
    {
        return Err(CutoverError::EdgeOccurrenceCapacityExceeded {
            total: candidate.committed.live_route_edge_occurrence_count,
            capacity: world.binding.config.route_edge_occurrence_capacity(),
        });
    }
    candidate.refresh_signals();
    for (base_index, base_zone) in world.committed.waiting_zones.iter().copied().enumerate() {
        let base = WaitingZoneOrdinal::from_raw(
            u32::try_from(base_index).expect("WaitingZone index fits u32"),
        );
        match rebinding.waiting_zone(base) {
            Some(target) => {
                candidate.committed.waiting_zones[target.index()].next_admission_sequence =
                    base_zone.next_admission_sequence;
            }
            None if base_zone.next_admission_sequence == 0 => {}
            None => return Err(CutoverError::WaitingRevalidationFailed),
        }
    }
    for handle in world.committed.live_order.iter().copied() {
        let base_state = world
            .vehicle_state(handle)
            .ok_or(CutoverError::WaitingRevalidationFailed)?;
        let delta = VehicleDelta::from_state(&base_state, world.compiled_route(base_state.route))
            .ok_or(CutoverError::VehicleRevalidationFailed {
            vehicle: handle.index(),
        })?;
        let migrated =
            vehicle_state_from_delta(&world.binding.revision, &candidate, rebinding, &delta)?;
        candidate
            .committed
            .vehicles
            .slot_mut(handle.index() as usize)
            .state = Some(migrated);
    }
    if !candidate.rebuild_waiting_aggregate_from_semantics() {
        return Err(CutoverError::WaitingRevalidationFailed);
    }
    let conflict_finalization =
        migrate_conflict_state(world, &mut candidate, rebinding, world.committed.time_ms)?;
    revalidate_migrated_vehicles(&mut candidate)?;
    preserve_active_paths(world, &candidate)?;
    if !candidate
        .conflict_read()
        .committed_reservations()
        .is_empty()
    {
        candidate
            .rebuild_occupancy_index()
            .map_err(CutoverError::OccupancyRebuild)?;
        revalidate_clearance(world, &candidate)?;
        // 此后重放直接改写车辆，这份索引不再是当前的；提交前重建。
        candidate.invalidate_occupancy_source();
    }
    Ok((candidate, conflict_finalization))
}

/// 重绑即重验证：对候选内每个 live 车辆按其生命周期状态复核 target
/// 不变量（切换合同 §3 原则 2，等价重执行 spawn 检查）。
pub(crate) fn preserve_active_paths(
    source: &WorldState,
    candidate: &WorldState,
) -> Result<(), CutoverError> {
    for &handle in &candidate.committed.live_order {
        let old = source
            .vehicle_state(handle)
            .ok_or(CutoverError::VehicleRevalidationFailed {
                vehicle: handle.index(),
            })?;
        let new =
            candidate
                .vehicle_state(handle)
                .ok_or(CutoverError::VehicleRevalidationFailed {
                    vehicle: handle.index(),
                })?;
        let held = candidate
            .conflict_reservation(handle)
            .map(|r| r.maneuver_occurrence_index());
        source
            .preserve_active_paths(old, candidate, new, held)
            .map_err(|source| CutoverError::VehicleDesign {
                vehicle: handle.index(),
                source,
            })?;
    }
    Ok(())
}

pub(crate) fn revalidate_migrated_vehicles(candidate: &mut WorldState) -> Result<(), CutoverError> {
    candidate
        .check_migrated_windows()
        .map_err(crate::InstallError::from)
        .map_err(CutoverError::PolicyInstall)?;
    if !candidate.waiting_state_valid() || !candidate.waiting_snapshot_storage_valid() {
        return Err(CutoverError::WaitingRevalidationFailed);
    }
    if !candidate.conflict_state_valid() {
        return Err(CutoverError::ConflictRevalidationFailed);
    }
    candidate
        .prepare_waiting_dependencies(false)
        .map_err(|error| match error {
            crate::StepError::ConflictScratchAllocFailed => CutoverError::StagingAllocFailed,
            _ => CutoverError::WaitingRevalidationFailed,
        })?;
    for index in 0..candidate.committed.live_order.len() {
        let handle = candidate.committed.live_order[index];
        revalidate_vehicle_on(candidate, handle)?;
    }
    Ok(())
}

/// 备好源世界的占用索引，供 [`revalidate_clearance`] 查找源修订中的前车。步进以后索引仍停在拍初，不能直接使用。
/// 没有预约时不比较，也不重建。
pub(crate) fn prepare_source_occupancy(source: &mut WorldState) -> Result<(), CutoverError> {
    if source.conflict_read().committed_reservations().is_empty() {
        return Ok(());
    }
    source
        .ensure_current_occupancy()
        .map_err(CutoverError::OccupancyRebuild)
}

/// 在提交点按目标修订检查旁支关系和授权后的空间保障（跟车 §6.6、联合设计 §6.6）。
///
/// 候选和 `source` 须已备好占用索引，车辆状态相同。
pub(crate) fn revalidate_branch_relations(
    source: &WorldState,
    candidate: &WorldState,
) -> Result<(), CutoverError> {
    let read = candidate.read_view();
    let refused = read
        .refused_after_cutover(source.read_view())
        .ok_or(CutoverError::RouteRevalidationFailed)?;
    if let Some(vehicle) = refused {
        return Err(CutoverError::VehicleRevalidationFailed {
            vehicle: vehicle.index(),
        });
    }
    revalidate_clearance(source, candidate)
}

/// 按目标修订核对预约和腾让义务，并拒绝由不妨碍变为妨碍的车辆（联合设计 §6.11）。Prepare 和提交使用同一规则，
/// 各以当时的源世界为准。
///
/// 候选和 `source` 须已备好占用索引，车辆状态和预约相同。
fn revalidate_clearance(source: &WorldState, candidate: &WorldState) -> Result<(), CutoverError> {
    debug_assert!(
        source.conflict_read().committed_reservations().is_empty()
            || source.occupancy_current() && candidate.occupancy_current()
    );
    match candidate.conflict_platoons_valid() {
        Ok(true) => {}
        Err(crate::kernel::conflict::ConflictAcquireError::ScratchAllocFailed) => {
            return Err(CutoverError::StagingAllocFailed);
        }
        _ => return Err(CutoverError::ConflictRevalidationFailed),
    }
    match candidate.read_view().newly_obstructed(source.read_view()) {
        Some(false) => Ok(()),
        _ => Err(CutoverError::ConflictRevalidationFailed),
    }
}

/// 单个车辆在候选上的重验证（C-3 部分 的增量重放复用同一入口）。
///
/// 复核面：路线解析、序列下标与进度对 target 边长、Active 的限速与后缀
/// 访问、Active 与其它 Active 的重叠（共享准入物理边索引，排除自身）。
pub(crate) fn revalidate_vehicle_on(
    candidate: &mut WorldState,
    handle: VehicleHandle,
) -> Result<(), CutoverError> {
    let traffic = candidate.binding.revision.traffic();
    let lengths = traffic.lane_lengths_millimetres();
    let state = candidate
        .vehicle_state(handle)
        .ok_or(CutoverError::VehicleRevalidationFailed {
            vehicle: handle.index(),
        })?;
    if !candidate.restored_waiting_authority_valid(state) {
        return Err(CutoverError::WaitingRevalidationFailed);
    }
    if !candidate.parking_state_valid(handle) {
        return Err(CutoverError::ParkingRevalidationFailed {
            vehicle: handle.index(),
        });
    }
    // 派生不变量（重执行 spawn 检查的派生面）：target profile 派生的
    // class/length 必须与车辆存量一致，否则不可映射——直移保留存量会
    // 与 save/restore 的派生态分歧（class 侧恢复被拒、length 侧静默漂移）。
    let profile = candidate.binding.profiles.get(state.profile).ok_or(
        CutoverError::ProfileDerivationMismatch {
            vehicle: handle.index(),
        },
    )?;
    if profile.class() != state.class || profile.length_mm() != state.length_mm {
        return Err(CutoverError::ProfileDerivationMismatch {
            vehicle: handle.index(),
        });
    }
    let compiled =
        candidate
            .compiled_route(state.route)
            .ok_or(CutoverError::VehicleRevalidationFailed {
                vehicle: handle.index(),
            })?;
    let edges = &compiled.edges;
    let cursor = usize::try_from(state.route_edge_index).map_err(|_| {
        CutoverError::VehicleRevalidationFailed {
            vehicle: handle.index(),
        }
    })?;
    let Some(edge) = edges.get(cursor).copied() else {
        return Err(CutoverError::VehicleRevalidationFailed {
            vehicle: handle.index(),
        });
    };
    if state.progress_mm > lengths[edge.index()] {
        return Err(CutoverError::VehicleRevalidationFailed {
            vehicle: handle.index(),
        });
    }
    // 全状态闭合（恢复兼容）：快照恢复对每个车辆（含 Parked/Completed）
    // 都经 spawn_vehicle 重建，速度上限与后缀准入对全部状态生效——迁移后
    // 存量必须同样满足，否则晋升的是恢复不兼容态。
    if candidate.binding.exceeds_binding_speed(
        compiled,
        state.route_edge_index,
        state.progress_mm,
        state.speed_mm_s,
        state.length_mm,
        state.status,
    ) {
        return Err(CutoverError::VehicleRevalidationFailed {
            vehicle: handle.index(),
        });
    }
    if route_access_denied(
        traffic,
        state.class,
        edges,
        cursor,
        compiled
            .maneuvers
            .iter()
            .map(|occurrence| (occurrence.path, occurrence.exit_route_edge_index)),
    ) {
        return Err(CutoverError::VehicleRevalidationFailed {
            vehicle: handle.index(),
        });
    }
    // Completed 恰在末边末端：与恢复侧 InvalidCompletedState 同判据
    //（目标加长末边时，旧端点不再在末端，属不可映射）。
    let held = candidate
        .conflict_reservation(handle)
        .map(|r| r.maneuver_occurrence_index());
    candidate
        .check_state_design(state, held)
        .map_err(|source| CutoverError::VehicleDesign {
            vehicle: handle.index(),
            source,
        })?;
    if state.status == VehicleStatus::Completed
        && (cursor + 1 != edges.len() || state.progress_mm != lengths[edge.index()])
    {
        return Err(CutoverError::VehicleRevalidationFailed {
            vehicle: handle.index(),
        });
    }
    if state.status == VehicleStatus::Active {
        candidate
            .try_refresh_overlap_index()
            .map_err(|()| CutoverError::StagingAllocFailed)?;
        if candidate
            .indexed_overlap_blocker(
                state.route,
                cursor,
                state.progress_mm,
                state.length_mm,
                Some(handle),
            )
            .is_some()
        {
            return Err(CutoverError::VehicleRevalidationFailed {
                vehicle: handle.index(),
            });
        }
        let authorized_hop = candidate
            .conflict_reservation(handle)
            .map(|reservation| reservation.admission_gate_hop());
        candidate
            .check_active_conflict_capability_with_options(
                state.route,
                cursor,
                state.progress_mm,
                state.carry_um,
                profile,
                crate::kernel::tables::ConflictCapabilityOptions {
                    authorized_hop,
                    defer_authority_required: false,
                },
            )
            .map_err(|error| CutoverError::from_conflict_check(handle.index(), error))?;
    }
    Ok(())
}

/// 统一的已提交逻辑状态比较器（C 部分 测试共用；含信号灯色组轴）。
#[cfg(test)]
pub(crate) fn assert_committed_logical_state_equal(left: &WorldState, right: &WorldState) {
    assert_eq!(left.tick_index(), right.tick_index());
    assert_eq!(left.time_ms(), right.time_ms());
    assert_eq!(left.live_vehicles(), right.live_vehicles());
    for handle in right.live_vehicles() {
        assert_eq!(
            left.vehicle_state(*handle).expect("vehicle"),
            right.vehicle_state(*handle).expect("vehicle"),
        );
    }
    assert_eq!(
        left.committed_pose_sources().collect::<Vec<_>>().as_slice(),
        right
            .committed_pose_sources()
            .collect::<Vec<_>>()
            .as_slice(),
    );
    assert_eq!(
        left.committed_signal_groups().as_slice(),
        right.committed_signal_groups().as_slice(),
    );
    let spaces = usize::try_from(
        right
            .traffic()
            .entity_counts()
            .count(laneflow_static_contract::EntityKind::ParkingSpace),
    )
    .expect("space count");
    for raw in 0..spaces {
        let space = laneflow_static_contract::ParkingSpaceOrdinal::from_raw(
            u32::try_from(raw).expect("fits u32"),
        );
        assert_eq!(
            left.committed_parking_occupant(space),
            right.committed_parking_occupant(space),
        );
    }
}

#[cfg(test)]
#[path = "tests/cutover_migration.rs"]
pub(crate) mod tests;
