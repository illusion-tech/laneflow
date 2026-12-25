//! 被等候车辆挡住的来车不计入接近记录。
//!
//! 合同见 `docs/design/waiting-zone-conflict-right-of-way.md` §6.4.1（#1838）。
//! 固定步进与新车准入共用本模块；结论只由已提交状态决定，每次现算，不保存。

use laneflow_static_contract::LaneEdgeOrdinal;
use laneflow_static_network::{BoundedDistance, VehicleProfileView};

use super::diverging::{self, Body};
use super::phase::StepReadView;
use super::tables::{CompiledRoute, distance_to_occurrence_start};
use super::vehicle_store::MotionPosition;
use crate::{VehicleHandle, VehicleState, VehicleStatus};

/// 来车或前车链上的一辆车。准入预检中的新车还没有提交，由读视图提供。
#[derive(Clone, Copy)]
pub(crate) struct ChainVehicle {
    pub(crate) handle: VehicleHandle,
    pub(crate) route: crate::RouteHandle,
    pub(crate) profile: laneflow_static_contract::VehicleProfileOrdinal,
    pub(crate) position: MotionPosition,
    pub(crate) speed_mm_s: u32,
    pub(crate) length_mm: u32,
}

impl From<&VehicleState> for ChainVehicle {
    fn from(state: &VehicleState) -> Self {
        Self {
            handle: state.handle,
            route: state.route,
            profile: state.profile,
            position: state.into(),
            speed_mm_s: state.speed_mm_s,
            length_mm: state.length_mm,
        }
    }
}

impl ChainVehicle {
    fn edge(&self) -> usize {
        self.position.route_edge_index as usize
    }

    fn body<'a>(&self, route: &'a CompiledRoute) -> Option<Body<'a>> {
        Body::new(
            route,
            self.position.route_edge_index,
            self.position.progress_mm,
            self.length_mm,
        )
    }
}

/// 前车链从来车到当前车辆的归约：当前车辆还能前进 `m` 毫米时，来车最多还能前进
/// `max(floor, m + shift)` 毫米；`m` 达到 `cap` 时链上某辆车已不再挡住它的后车。
///
/// `shift` 不为负：间距不足 `minGap` 时也按不小于前车的前进距离计算（§6.4.1）。
#[derive(Clone, Copy)]
struct Span {
    floor: i64,
    shift: i64,
    cap: i64,
}

impl Span {
    fn at(self, moves: i64) -> i64 {
        self.floor.max(moves.saturating_add(self.shift))
    }
}

/// 后车与前车之间的几何关系。距离都从后车车头沿后车路线量起。
struct Link {
    /// 前车车尾当前的位置。车尾还在另一条汇入边上时，是共用边的起点；旁支前车取投影位置。
    rear_mm: i64,
    /// 不受共用边起点和分流点截断的车尾位置；前车前进时由它推算。
    true_rear_mm: i64,
    /// 前车车尾到达这里就离开了后车的路线，并已让开。
    end_mm: i64,
    /// 后车再前进这么多就对前车让开。
    follower_release_mm: i64,
}

impl From<diverging::BranchLink> for Link {
    fn from(link: diverging::BranchLink) -> Self {
        Self {
            rear_mm: link.gap_mm,
            true_rear_mm: link.to_point_mm + link.rear_mm - link.advance_mm,
            end_mm: link.to_point_mm + link.clearance_mm - link.advance_mm,
            follower_release_mm: link.follower_release_mm,
        }
    }
}

/// 等候车辆不离开时，一辆来车最多还能前进多少毫米。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Farthest {
    travel_mm: i64,
    /// 本车连同到等候车辆为止的全部前车都已停稳。
    at_rest: bool,
}

/// 从 `subject` 当前位置起，入口距离不小于返回值的冲突出现记录不计入；没有这样的
/// 出现记录时返回 `u32::MAX`。
///
/// 出现记录归属入口之前最近的 Gate，所以越靠后的出现记录，Gate 也越靠后，用一个距离
/// 就能表示。`reach_mm` 是来车在证明时窗内的可达距离上界，更远的 Gate 不必证明。
pub(crate) fn held_entry_mm(read: StepReadView<'_>, subject: ChainVehicle, reach_mm: f64) -> u32 {
    held_entry(read, subject, reach_mm).unwrap_or(u32::MAX)
}

fn held_entry(read: StepReadView<'_>, subject: ChainVehicle, reach_mm: f64) -> Option<u32> {
    // 没有任何车辆在等候，就没有来车被挡住。
    if read.committed.conflict_eligibility.is_empty()
        || read.conflict_reservation(subject.handle).is_some()
    {
        return None;
    }
    let compiled = read.compiled_route(subject.route)?;
    let position = subject.position;
    let ahead = compiled.conflicts.partition_point(|occurrence| {
        (
            occurrence.entry.route_edge_index,
            occurrence.entry.progress_mm,
        ) < (position.route_edge_index, position.progress_mm)
    });
    let ahead = &compiled.conflicts[ahead..];
    let limit_mm = if reach_mm < f64::from(u32::MAX) {
        reach_mm.ceil() as i64
    } else {
        i64::from(u32::MAX)
    };
    let entry_mm = |index: usize| {
        let entry = ahead[index].entry;
        finite(super::tables::distance_to_occurrence_progress(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            subject.edge(),
            position.progress_mm,
            usize::try_from(entry.route_edge_index).ok()?,
            entry.progress_mm,
        ))
    };
    let emergency_decel = read
        .binding
        .revision
        .traffic()
        .relations()
        .vehicle_profile(subject.profile)?
        .emergency_decel();
    // 能停在前面的 Gate 的距离。停不住的 Gate 挡不住来车。
    let stoppable_gate_mm = |index: usize| {
        gate_distance_mm(compiled, &subject, ahead[index].admission_hop).filter(|gate_mm| {
            super::placement::can_stop_before(subject.speed_mm_s, emergency_decel, *gate_mm)
        })
    };
    // 前车离开之前到不了这里，就得不到所需的下游空间，Gate 不会放行。它在 Gate 之后，所以不越过
    // Gate 的来车也到不了。
    let clearance_front_mm = |index: usize| {
        stoppable_gate_mm(index)?;
        clearance_front_mm(compiled, &subject, ahead[index].admission_hop)
    };
    // 前车链只需走到时窗内最远的一道 Gate。
    let last_front_mm = (0..ahead.len())
        .take_while(|index| entry_mm(*index).is_some_and(|mm| i64::from(mm) <= limit_mm))
        .filter_map(clearance_front_mm)
        .last()?;
    let farthest = farthest(read, subject, last_front_mm)?;
    let first = (0..ahead.len()).find(|index| {
        clearance_front_mm(*index).is_some_and(|front_mm| farthest.travel_mm < front_mm)
    })?;
    entry_mm(first)
}

/// 到路线第 `hop` 个连接处 Gate 的 `clearanceFrontTarget` 的距离（§6.6）。
fn clearance_front_mm(compiled: &CompiledRoute, subject: &ChainVehicle, hop: u32) -> Option<i64> {
    let range = compiled
        .conflict_gate_ranges
        .get(usize::try_from(hop).ok()?)?;
    let start = usize::try_from(range.start).ok()?;
    let end = start.checked_add(usize::try_from(range.len).ok()?)?;
    let farthest = compiled
        .conflicts
        .get(start..end)?
        .iter()
        .map(|occurrence| occurrence.clearance)
        .max()?;
    let position = subject.position;
    Some(
        compiled.mileage_mm(farthest.route_edge_index, farthest.progress_mm)?
            - compiled.mileage_mm(position.route_edge_index, position.progress_mm)?
            + i64::from(subject.length_mm),
    )
}

fn finite(distance: Option<BoundedDistance>) -> Option<u32> {
    match distance {
        Some(BoundedDistance::Finite(mm)) => Some(mm),
        Some(BoundedDistance::BeyondFinite) | None => None,
    }
}

/// 到路线第 `hop` 个连接处的 Gate 的距离；已经越过时为 `None`。
fn gate_distance_mm(compiled: &CompiledRoute, subject: &ChainVehicle, hop: u32) -> Option<u32> {
    let position = subject.position;
    if hop < position.route_edge_index {
        // 停在 Gate 线上的车辆可能已经规范到下一条边的起点。
        return (hop + 1 == position.route_edge_index
            && position.progress_mm == 0
            && position.carry_um == 0)
            .then_some(0);
    }
    finite(distance_to_occurrence_start(
        &compiled.occurrence_segments,
        &compiled.occurrence_offsets,
        &compiled.segment_totals,
        subject.edge(),
        position.progress_mm,
        usize::try_from(hop).ok()?.checked_add(1)?,
    ))
}

/// 沿前车链走到第一辆等候车辆，求 `subject` 的最远位置。超过 `limit_mm` 时不再继续。
///
/// 不分配内存：停稳与没有停稳两种假设同时归约，走到等候车辆时取成立的一种。
///
/// 能按 §6.6 略过的旁支前车不必另外判断：它在自己的前车不动时也能到达让开的位置，下面按让开位置
/// 求出的上限因此已经使后车没有最远位置。
pub(crate) fn farthest(
    read: StepReadView<'_>,
    subject: ChainVehicle,
    limit_mm: i64,
) -> Option<Farthest> {
    let traffic = read.binding.revision.traffic();
    let delta_s = read.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
    let mut current = subject;
    let mut compiled = read.compiled_route(current.route)?;
    // 没有停稳的车辆按前车的最远位置推算；链上某处不再成立时为空。
    let mut moving = Some(Span {
        floor: 0,
        shift: 0,
        cap: handoff_mm(compiled, &current),
    })
    .filter(|span| span.cap > 0);
    // 从某辆车到当前车辆全部停稳时来车的最远位置；走到等候车辆才能确定是否成立。
    let mut resting = moving
        .filter(|_| current.speed_mm_s == 0)
        .map(|_| Farthest {
            travel_mm: 0,
            at_rest: true,
        });
    // Brent 判环：前车关系成环时不会遇到等候车辆。
    let (mut anchor, mut steps, mut power) = (current.handle, 0_u32, 1_u32);
    loop {
        let profile = traffic.relations().vehicle_profile(current.profile)?;
        let min_gap_mm = i64::from(profile.min_gap_mm());
        // 更远的前车使本车的最远前进距离超过 `limit_mm`，本车后面的车也一样。
        let mut window = limit_mm.saturating_add(min_gap_mm);
        if resting.is_some() {
            // 停稳要看完运动内核会考虑的前车，余量不受 `limit_mm` 限制。
            window = window.max(rest_window_mm(profile, delta_s)?);
        }
        let contact = nearest_leader(read, compiled, &current, window)?;
        let leader = if contact.vehicle == NEW_VEHICLE {
            ChainVehicle::from(read.new_vehicle?.state)
        } else {
            let state = read.vehicle_state(contact.vehicle)?;
            if state.status != VehicleStatus::Active {
                return None;
            }
            ChainVehicle::from(&state)
        };
        let leader_route = read.compiled_route(leader.route)?;
        let link = match contact.branch {
            Some(branch) => branch.into(),
            None => link(
                read,
                (compiled, &current),
                (leader_route, &leader),
                contact.gap_mm,
                window,
            )?,
        };
        let leader_cap =
            handoff_mm(leader_route, &leader).min(leaving_mm(read, leader_route, &leader)?);

        moving = moving.and_then(|mut span| {
            span.cap = span.cap.min(link.follower_release_mm);
            let floor = (link.rear_mm - min_gap_mm).max(0);
            let shift = (link.true_rear_mm - min_gap_mm).max(0);
            let cap = span
                .cap
                .saturating_sub(shift)
                .min(link.end_mm - link.true_rear_mm)
                .min(leader_cap);
            (floor < span.cap && cap > 0).then(|| Span {
                floor: span.at(floor),
                shift: span.shift.saturating_add(shift),
                cap,
            })
        });
        // 前车不动时本车也不会动，才算停稳；否则停稳的一段只能从前车重新开始。
        let speed_limit_mm_s = *traffic
            .lane_speed_limits_millimetres_per_second()
            .get(compiled.edges.get(current.edge())?.index())?;
        let leader_may_rest = leader.speed_mm_s == 0 && leader_cap > 0;
        resting = resting
            .filter(|_| {
                leader_may_rest
                    && super::tick::rests_behind_leader(
                        profile,
                        speed_limit_mm_s,
                        contact.gap_mm,
                        current.position.carry_um,
                        delta_s,
                    )
            })
            .or_else(|| {
                moving.filter(|_| leader_may_rest).map(|span| Farthest {
                    travel_mm: span.at(0),
                    at_rest: false,
                })
            });
        moving = moving.filter(|span| span.at(0) <= limit_mm);
        resting = resting.filter(|farthest| farthest.travel_mm <= limit_mm);

        if waits_at_gate(read, &leader) {
            // 资格只在车头恰在 Gate 线上时有效（`conflict_eligibility_position_valid`），
            // 等候车辆到它的 Gate 的距离总是 0。
            return resting.or(moving.map(|span| Farthest {
                travel_mm: span.at(0),
                at_rest: false,
            }));
        }
        if (moving.is_none() && resting.is_none()) || leader.handle == anchor {
            return None;
        }
        current = leader;
        compiled = leader_route;
        steps += 1;
        if steps == power {
            anchor = current.handle;
            power = power.saturating_mul(2);
            steps = 0;
        }
    }
}

/// 静止车辆本拍会考虑多远以内的前车。
pub(crate) fn rest_window_mm(profile: VehicleProfileView, delta_s: f32) -> Option<i64> {
    super::tick::leader_query_horizon(0, profile, delta_s)
        .map(|horizon| i64::from(horizon.bumper_gap_mm))
}

/// 准入预检里还没有提交的新车。
pub(crate) const NEW_VEHICLE: VehicleHandle = VehicleHandle::new(u32::MAX, 0);

/// 拍初已在某道 Gate 前取得资格、至今没有获准的车辆。
fn waits_at_gate(read: StepReadView<'_>, vehicle: &ChainVehicle) -> bool {
    usize::try_from(vehicle.handle.index())
        .ok()
        .and_then(|slot| read.committed.conflict_eligibility.get(slot))
        .is_some_and(Option::is_some)
        && read.conflict_reservation(vehicle.handle).is_none()
}

/// `follower` 的最近前车是不是 `leader`。
pub(crate) fn leads(
    read: StepReadView<'_>,
    leader: VehicleHandle,
    follower: &VehicleState,
    window_mm: i64,
) -> bool {
    read.compiled_route(follower.route)
        .and_then(|compiled| nearest_leader(read, compiled, &follower.into(), window_mm))
        .is_some_and(|contact| contact.vehicle == leader)
}

/// `window_mm` 以内最近的前车；准入预检时把新车一并考虑。
fn nearest_leader(
    read: StepReadView<'_>,
    compiled: &CompiledRoute,
    vehicle: &ChainVehicle,
    window_mm: i64,
) -> Option<diverging::Leader> {
    let window_mm = u32::try_from(window_mm.max(0)).unwrap_or(u32::MAX);
    read.nearest_leader(vehicle.handle, vehicle.body(compiled)?, window_mm)
}

/// 对齐两车路线，求前车车尾的位置和两条路线从接触处起共用到哪里。
///
/// 前车车尾还在共用边上、两车此后驶入不同分支的，一直延续到前车对后车让开。离开共用边以后不扣除投影
/// 提前量：车尾离开之前按它推算，只会使后车的最远位置偏大。
fn link(
    read: StepReadView<'_>,
    (follower_route, follower): (&CompiledRoute, &ChainVehicle),
    (leader_route, leader): (&CompiledRoute, &ChainVehicle),
    gap_mm: i64,
    window_mm: i64,
) -> Option<Link> {
    let lengths = read.binding.revision.traffic().lane_lengths_millimetres();
    let length = |edge: LaneEdgeOrdinal| lengths.get(edge.index()).copied().map(i64::from);
    let length_mm = i64::from(
        read.binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(leader.profile)?
            .length_mm(),
    );
    let leg_start = leader_route.ordinary_leg_start(leader.edge());
    let mut start_mm = -i64::from(follower.position.progress_mm);
    for (at, &edge) in follower_route
        .edges
        .iter()
        .enumerate()
        .skip(follower.edge())
    {
        if start_mm > gap_mm {
            return None;
        }
        // 从车头向后找落在这条边上、车尾位置与间隙相符的一段车身。
        let mut index = leader.edge();
        let mut rear_mm = i64::from(leader.position.progress_mm) - length_mm;
        let matched = loop {
            if *leader_route.edges.get(index)? == edge && start_mm + rear_mm.max(0) == gap_mm {
                break true;
            }
            if rear_mm >= 0 || index <= leg_start {
                break false;
            }
            index -= 1;
            rear_mm += length(leader_route.edges[index])?;
        };
        if matched {
            let mut end_mm = start_mm + length(edge)?;
            let mut shared = 0;
            for (&edge, _) in follower_route.edges[at + 1..]
                .iter()
                .zip(&leader_route.edges[index + 1..])
                .take_while(|(follower, leader)| follower == leader)
            {
                if end_mm > window_mm {
                    break;
                }
                end_mm += length(edge)?;
                shared += 1;
            }
            let mut follower_release_mm = i64::MAX;
            if let Some([leader_mm, follower_mm]) = diverging::clearances(
                read.binding.revision.traffic(),
                (follower_route, at + shared),
                (leader_route, index + shared),
            ) {
                follower_release_mm = end_mm + follower_mm + i64::from(follower.length_mm);
                end_mm += leader_mm;
            }
            return Some(Link {
                rear_mm: gap_mm,
                true_rear_mm: start_mm + rear_mm,
                end_mm,
                follower_release_mm,
            });
        }
        start_mm += length(edge)?;
    }
    None
}

/// 车头到达这里之后，车辆可以横移到别的车道，不再受原来的前车限制。
fn handoff_mm(compiled: &CompiledRoute, vehicle: &ChainVehicle) -> i64 {
    let windows = compiled.handoff_windows();
    let next = windows.partition_point(|(edge, _)| (*edge as usize) < vehicle.edge());
    let Some((edge, _)) = windows.get(next) else {
        return i64::MAX;
    };
    if *edge as usize == vehicle.edge() {
        return 0;
    }
    finite(distance_to_occurrence_start(
        &compiled.occurrence_segments,
        &compiled.occurrence_offsets,
        &compiled.segment_totals,
        vehicle.edge(),
        vehicle.position.progress_mm,
        *edge as usize,
    ))
    .map_or(i64::MAX, i64::from)
}

/// 前车车头到达停车入口或路线终点后会离开车道。
fn leaving_mm(
    read: StepReadView<'_>,
    compiled: &CompiledRoute,
    vehicle: &ChainVehicle,
) -> Option<i64> {
    let end = super::tables::remaining_to_route_end(
        *compiled.remaining_to_end.get(vehicle.edge())?,
        vehicle.position.progress_mm,
    );
    let parking = read.parking_stop_distance(
        compiled,
        vehicle.route,
        (vehicle.edge(), vehicle.position.progress_mm),
        read.committed.parking.binding(vehicle.handle),
    )?;
    let mm = |distance| finite(Some(distance)).map_or(i64::MAX, i64::from);
    Some(mm(end).min(parking.map_or(i64::MAX, |(_, distance)| mm(distance))))
}

#[cfg(test)]
#[path = "tests/held_approach.rs"]
mod tests;
