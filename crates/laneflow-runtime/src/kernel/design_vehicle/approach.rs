//! 只在活动车辆绑定时反查被裁去的来路。首边之前的机动不会出现在已编译路线的冲突表中。

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

use laneflow_static_contract::{LaneEdgeOrdinal as Edge, ManeuverPathOrdinal as Path};

use super::{Unresolved, VehicleDesignError, VehicleDesignTarget, WorldBindingState};
use crate::kernel::tables::{
    ManeuverOccurrence, RoutePosition, RouteRearPosition, map_conflict_anchor, route_rear_position,
};

/// rear_mm 以首边起点为零，伸出路线的部分为负。只查首边及其上游，不为路线里已有
/// 明确前驱的出口另猜来路。通行段止于出口边末端或更早，车尾恰好到达即已清空。
pub(super) fn check(
    binding: &WorldBindingState,
    first: Edge,
    rear_mm: i64,
) -> Result<(), VehicleDesignError> {
    let traffic = binding.revision.traffic();
    let lengths = traffic.lane_lengths_millimetres();
    if rear_mm >= i64::from(lengths[first.index()]) {
        return Ok(());
    }
    let network = traffic.maneuvers();
    // 先走最短来路，同一边第一次取出时车尾最靠上游。较长的绕行不可能恢复已清空的约束。
    // 仅在车尾伸出首边且确需继续向上查找时分配，集合只判断成员，不参与遍历顺序。
    let mut pending = BinaryHeap::new();
    let mut seen = HashSet::new();
    let mut current = Some(Reverse((rear_mm, first)));
    while let Some(Reverse((rear, edge))) = current {
        for &prev in traffic.predecessors(edge).ok_or(Unresolved)? {
            let mut ordinary_link = true;
            for candidate in network
                .transition_candidates(prev)
                .ok_or(Unresolved)?
                .iter()
                .filter(|c| c.successor() == edge)
            {
                ordinary_link = false;
                let path = candidate.maneuver_path();
                let view = network.maneuver_path(path).ok_or(Unresolved)?;
                let exit = candidate.transition_index() + 1;
                if exit as usize + 1 != view.edges().len() {
                    return Err(Unresolved);
                }
                if still_protected(binding, path, view.edges(), exit, rear)? {
                    return Err(VehicleDesignError::MissingApproach(
                        VehicleDesignTarget::Edge {
                            index: 0,
                            edge: binding
                                .revision
                                .identity()
                                .stable_id(first)
                                .ok_or(Unresolved)?,
                        },
                    ));
                }
                // 内部边可能共用。沿完整机动回到它自己的进口，不能逐跳拼接不同机动。
                if rear < 0 {
                    enqueue(&mut pending, &view.edges()[..exit as usize], lengths, rear)?;
                }
            }
            if ordinary_link && rear < 0 && traffic.relations().lane_edge_junction(prev).is_none() {
                enqueue(&mut pending, &[prev], lengths, rear)?;
            }
        }
        current = loop {
            let Some(next @ Reverse((_, edge))) = pending.pop() else {
                break None;
            };
            if edge != first {
                seen.try_reserve(1).map_err(|_| Unresolved)?;
                if seen.insert(edge) {
                    break Some(next);
                }
            }
        };
    }
    Ok(())
}

fn enqueue(
    pending: &mut BinaryHeap<Reverse<(i64, Edge)>>,
    prefix: &[Edge],
    lengths: &[u32],
    mut rear: i64,
) -> Result<(), VehicleDesignError> {
    let (&entry, internal) = prefix.split_first().ok_or(Unresolved)?;
    for edge in internal.iter().rev() {
        rear += i64::from(lengths[edge.index()]);
        if rear >= 0 {
            return Ok(());
        }
    }
    pending.try_reserve(1).map_err(|_| Unresolved)?;
    pending.push(Reverse((rear + i64::from(lengths[entry.index()]), entry)));
    Ok(())
}

fn still_protected(
    binding: &WorldBindingState,
    path: Path,
    edges: &[Edge],
    exit: u32,
    rear: i64,
) -> Result<bool, VehicleDesignError> {
    if rear < 0 && binding.borrowed_steering(path).is_some() {
        return Ok(true);
    }
    let traffic = binding.revision.traffic();
    let conflicts = binding.revision.conflict();
    // 普通流的保护点可能在出口之前。将车尾和通行段锚点都还原到这一次完整机动，
    // 复用已登记路线的边界、门和内部点判定，车尾恰到保护点即算清空。
    let rear = if rear < 0 {
        route_rear_position(
            traffic.lane_lengths_millimetres(),
            edges,
            exit as usize,
            0,
            0,
            u32::try_from(-rear).map_err(|_| Unresolved)?,
        )
        .ok_or(Unresolved)?
    } else {
        RouteRearPosition::Position(RoutePosition {
            route_edge_index: exit,
            progress_mm: u32::try_from(rear).map_err(|_| Unresolved)?,
        })
    };
    let occurrence = ManeuverOccurrence {
        path,
        entry_route_edge_index: 0,
        exit_route_edge_index: exit,
    };
    for &stream in conflicts
        .maneuver_path_participant_streams(path)
        .ok_or(Unresolved)?
    {
        let view = conflicts.participant_stream(stream).ok_or(Unresolved)?;
        // 借道路口的普通流也不能绕过门。没有借道的路口保持原来的准入规则。
        if !binding.borrowed_paths().any(|p| {
            traffic
                .maneuvers()
                .maneuver_path(p)
                .and_then(|v| traffic.relations().movement_junction(v.movement()))
                == Some(view.junction())
        }) {
            continue;
        }
        for passage in view.passages() {
            let end =
                map_conflict_anchor(&binding.revision, edges.len(), occurrence, passage.exit())
                    .map_err(|_| Unresolved)?;
            if !matches!(rear, RouteRearPosition::Position(at) if at >= end) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
