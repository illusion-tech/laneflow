//! 从交付的 LFCA 核对机动与信号绑定，并按焊接前的来源站位验收独立外部车道的切点。

use super::*;
use crate::convert::routes::compiled::edge_ordinal;
use crate::output::model::{LaneEdge, SpatialEdge};
use laneflow_static_contract::EntityKind;
use laneflow_static_network::SharedNetworkRevision;

type Point = [f64; 3];

#[cfg(test)]
mod tests;

/// 核对从 LFRE 原始声明验过的绑定确实出现在可安装的 LFCA 修订中。
pub(in crate::output::emit) fn check_published_bindings(
    output: &CompilationOutput,
    revision: &SharedNetworkRevision,
) -> Result<()> {
    let lir = output.lir();
    let identity = revision.identity();
    let traffic = revision.traffic();
    let relations = traffic.relations();
    for path in lir.maneuver_paths() {
        let actual = traffic.maneuvers().maneuver_path(path.ordinal());
        if identity.stable_id(path.ordinal()) != Some(path.stable_id())
            || !actual.is_some_and(|p| {
                p.edges() == path.edges()
                    && p.movement() == path.movement()
                    && p.maneuver_gates() == path.maneuver_gates()
            })
        {
            return Err(mismatch_in(
                CheckFault::PublishedBindingMismatch,
                "LFCA",
                "maneuver path",
            ));
        }
    }
    for stop in lir.stop_lines() {
        if identity.stable_id(stop.ordinal()) != Some(stop.stable_id())
            || !relations
                .stop_line(stop.ordinal())
                .is_some_and(|s| s.edge() == stop.lane_edge() && s.gates() == stop.maneuver_gates())
        {
            return Err(mismatch_in(
                CheckFault::PublishedBindingMismatch,
                "LFCA",
                "stop line",
            ));
        }
    }
    for gate in lir.maneuver_gates() {
        let group = signal_group(gate.signal_control())?;
        if identity.stable_id(gate.ordinal()) != Some(gate.stable_id())
            || !relations.maneuver_gate(gate.ordinal()).is_some_and(|g| {
                g.path() == gate.maneuver_path()
                    && g.transition_index() == gate.transition_index()
                    && g.stop_line() == gate.stop_line()
                    && g.signal_group() == group
            })
        {
            return Err(mismatch_in(
                CheckFault::PublishedBindingMismatch,
                "LFCA",
                "maneuver gate",
            ));
        }
    }
    for group in lir.signal_groups() {
        if identity.stable_id(group.ordinal()) != Some(group.stable_id()) {
            return Err(mismatch_in(
                CheckFault::PublishedBindingMismatch,
                "LFCA",
                "signal group identity",
            ));
        }
    }
    for controller in lir.signal_controllers() {
        if identity.stable_id(controller.ordinal()) != Some(controller.stable_id())
            || !relations
                .signal_controller(controller.ordinal())
                .is_some_and(|c| {
                    c.groups() == controller.signal_groups()
                        && c.phases() == controller.phases()
                        && c.offset_ms() == controller.offset_ms()
                        && c.cycle_ms() == controller.cycle_duration_ms()
                })
        {
            return Err(mismatch_in(
                CheckFault::PublishedBindingMismatch,
                "LFCA",
                "controller program",
            ));
        }
        for &id in controller.phases() {
            let phase = lir.signal_phase(id).ok_or_else(|| {
                mismatch_in(CheckFault::PublishedBindingMismatch, "LFRE", "phase")
            })?;
            if identity.stable_id(id) != Some(phase.stable_id())
                || !relations.signal_phase(id).is_some_and(|p| {
                    p.controller() == controller.ordinal()
                        && p.duration_ms() == phase.duration_ms()
                        && p.states()
                            .eq(phase.states().map(|s| (s.signal_group(), s.aspect())))
                })
            {
                return Err(mismatch_in(
                    CheckFault::PublishedBindingMismatch,
                    "LFCA",
                    "phase states",
                ));
            }
        }
    }
    let counts = traffic.entity_counts();
    for (kind, expected) in [
        (EntityKind::ManeuverPath, lir.maneuver_paths().len()),
        (EntityKind::StopLine, lir.stop_lines().len()),
        (EntityKind::ManeuverGate, lir.maneuver_gates().len()),
        (EntityKind::SignalGroup, lir.signal_groups().len()),
        (EntityKind::SignalController, lir.signal_controllers().len()),
        (EntityKind::SignalPhase, lir.signal_phases().len()),
    ] {
        if counts.count(kind) as usize != expected {
            return Err(mismatch_in(
                CheckFault::PublishedBindingMismatch,
                "LFCA",
                &format!("{} count", kind.slug()),
            ));
        }
    }
    Ok(())
}

pub(in crate::output::emit) fn check_external_geometry(
    revision: &SharedNetworkRevision,
    edge: &LaneEdge,
    program: &re::RoadEditingCurveProgram,
    spatial: &SpatialEdge,
    cuts: &LaneCuts,
    arrivals: &Arrivals,
    source_interval: [f64; 2],
) -> Result<u32> {
    let id = &edge.id;
    let expected = geom::recovery::line_points(program)
        .ok_or_else(|| {
            mismatch(
                CheckFault::PublishedGeometryMismatch,
                id,
                "external line program",
            )
        })?
        .into_iter()
        .map(|p| p.map(|v| f64::from(v as f32)))
        .collect::<Vec<_>>();
    let fragments = cuts.lane(id);
    let stations = edge
        .road
        .as_ref()
        .and_then(|road| arrivals.roads.get(road))
        .into_iter()
        .flat_map(|r| r.vehicles_at.keys().copied())
        .filter(|&mm| {
            edge.passenger.allowed && arrival::source_fraction(mm, source_interval).is_some()
        });
    if !fragments
        .iter()
        .filter(|c| c.is_arrival)
        .map(|c| c.position_mm)
        .eq(stations)
    {
        return Err(mismatch(
            CheckFault::PublishedGeometryMismatch,
            id,
            "published source stations",
        ));
    }
    let poses = revision
        .spatial()
        .and_then(|s| s.lane_pose())
        .ok_or_else(|| {
            mismatch(
                CheckFault::PublishedGeometryMismatch,
                id,
                "LFCA spatial geometry",
            )
        })?;
    let tail = edge_key(id);
    let mut next = 0;
    let mut previous_cut = None;
    let mut last_fraction = 0.;
    let mut length = 0u32;
    for (i, key) in fragments
        .iter()
        .map(|c| c.key.as_str())
        .chain(std::iter::once(tail.as_str()))
        .enumerate()
    {
        let ordinal = edge_ordinal(revision, key)
            .ok_or_else(|| mismatch(CheckFault::PublishedGeometryMismatch, key, "LFCA lane"))?;
        let shape = poses.lane_geometry(ordinal).ok_or_else(|| {
            mismatch(
                CheckFault::PublishedGeometryMismatch,
                key,
                "LFCA lane points",
            )
        })?;
        length = length
            .checked_add(revision.traffic().lane_lengths_millimetres()[ordinal.index()])
            .ok_or_else(|| {
                mismatch(
                    CheckFault::PublishedGeometryMismatch,
                    id,
                    "summed fragment length",
                )
            })?;
        let points = shape.points();
        let cut = fragments.get(i);
        for (j, point) in points.iter().enumerate() {
            let p = [point.x, point.y, point.z].map(f64::from);
            if j == 0 && i > 0 {
                if previous_cut != Some(p) {
                    return Err(mismatch(
                        CheckFault::PublishedGeometryMismatch,
                        key,
                        "fragment continuity",
                    ));
                }
                continue;
            }
            let boundary = cut.filter(|_| j + 1 == points.len());
            if expected
                .get(next)
                .is_some_and(|q| q.map(f64::to_bits) == p.map(f64::to_bits))
            {
                next += 1;
                last_fraction = 0.;
            } else if boundary.is_some() && next > 0 && next < expected.len() {
                let fraction =
                    on_chord(expected[next - 1], expected[next], p).ok_or_else(|| {
                        mismatch(
                            CheckFault::PublishedGeometryMismatch,
                            key,
                            "cut on original chord",
                        )
                    })?;
                if fraction <= last_fraction {
                    return Err(mismatch(
                        CheckFault::PublishedGeometryMismatch,
                        key,
                        "cut order on chord",
                    ));
                }
                last_fraction = fraction;
            } else {
                return Err(mismatch(
                    CheckFault::PublishedGeometryMismatch,
                    key,
                    "canonical point sequence",
                ));
            }
            if let Some(c) = boundary {
                let fraction = arrival::source_fraction(c.position_mm, source_interval)
                    .ok_or_else(|| {
                        mismatch(
                            CheckFault::PublishedGeometryMismatch,
                            key,
                            "source interval for cut",
                        )
                    })?;
                let source =
                    arrival::StationMap::source_at(spatial, fraction).ok_or_else(|| {
                        mismatch(
                            CheckFault::PublishedGeometryMismatch,
                            key,
                            "source position",
                        )
                    })?;
                if distance(source, p)
                    > GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters()
                {
                    return Err(mismatch(
                        CheckFault::PublishedGeometryMismatch,
                        key,
                        "source position accuracy",
                    ));
                }
                previous_cut = Some(p);
            }
        }
    }
    if next != expected.len() {
        return Err(mismatch(
            CheckFault::PublishedGeometryMismatch,
            id,
            "missing canonical points",
        ));
    }
    Ok(length)
}

fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2])
}

fn on_chord(a: Point, b: Point, p: Point) -> Option<f64> {
    let direction: Point = std::array::from_fn(|i| b[i] - a[i]);
    let length_sq: f64 = direction.iter().map(|x| x * x).sum();
    let t: f64 = (0..3).map(|i| (p[i] - a[i]) * direction[i]).sum::<f64>() / length_sq;
    let projected = std::array::from_fn(|i| a[i] + t * direction[i]);
    // 端点和插值点分别量化为 f32。每坐标轴预留两次量化的误差。
    let rounding: Point = std::array::from_fn(|i| {
        a[i].abs().max(b[i].abs()).max(p[i].abs()) * f64::from(f32::EPSILON)
            + f64::from(f32::from_bits(1))
    });
    ((0.0..=1.0).contains(&t) && distance(projected, p) <= distance(rounding, [0.; 3])).then_some(t)
}
