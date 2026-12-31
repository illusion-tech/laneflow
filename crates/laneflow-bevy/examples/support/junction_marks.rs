//! 把诊断画到路面上：前方的路径、机动门、冲突区与待转区。只算几何。
use bevy_math::Vec3;
use laneflow_static_contract::{LaneEdgeOrdinal, WaitingZoneOrdinal};
use laneflow_static_network::SharedNetworkRevision;

use super::{
    junction_diagnosis::{Claim, Diagnosis, Stretch},
    street::{line, surface::Surface},
};

/// 各层依次高于路面标线，互不遮挡（米）。
const AREA: f32 = 0.05;
const RING: f32 = 0.06;
const PATH: f32 = 0.07;
const GATE: f32 = 0.08;
/// 斜线的宽与间距（米）。
const STRIPE: f32 = 0.45;
const STRIPE_PITCH: f32 = 1.3;
/// 描边的线宽（米）：已被占用的冲突区最粗，拦住这辆车的次之，其余用细线。
const RESERVED: f32 = 0.5;
const REFUSED: f32 = 0.3;
const THIN: f32 = 0.14;
/// 路径的线宽，以及画成虚线时每段的长度与间隔（米）。
const PATH_WIDTH: f32 = 0.4;
const DASH: f32 = 1.2;
/// 机动门的线宽（米），拦住这辆车的画粗。
const GATE_WIDTH: f32 = 0.24;
const HOLDING_GATE_WIDTH: f32 = 0.7;
/// 待转区的框和机动门的两端，各离车道边线这么远（米）。
const WAITING_INSET: f32 = 0.5;
const GATE_INSET: f32 = 0.2;

/// 墨色的是事实，强调色的是这辆车停下的地方与原因。
#[derive(Debug, Default)]
pub struct Marks {
    pub ink: Surface,
    pub accent: Surface,
}

impl Marks {
    pub fn draw(
        revision: &SharedNetworkRevision,
        diagnosis: &Diagnosis,
        lane_width: f32,
    ) -> Option<Self> {
        let spatial = revision.spatial()?;
        let pose = spatial.lane_pose()?;
        let lane = |edge: LaneEdgeOrdinal| -> Option<Vec<Vec3>> {
            let points = pose.lane_geometry(edge)?.points().iter();
            Some(points.map(|p| Vec3::new(p.x, p.y, p.z)).collect())
        };
        let mut marks = Self::default();
        let is_holding = diagnosis.gates.iter().any(|gate| gate.is_holding);

        for &(zone, claim) in &diagnosis.zones {
            // 没有范围的冲突区由诊断列出编号，不自行求交。
            let Some(region) = spatial.conflict_zone_region(zone) else {
                continue;
            };
            let (low, high) = region.height_range();
            let height = (low + high) * 0.5;
            let ring = region.ring_xz().iter();
            let ring: Vec<_> = ring.map(|p| Vec3::new(p.x, height, p.z)).collect();
            match claim {
                Claim::Refused => {
                    hatch(&mut marks.accent, &ring);
                    outline(&mut marks.accent, &ring, REFUSED);
                }
                Claim::Reserved => outline(&mut marks.ink, &ring, RESERVED),
                Claim::Ahead => outline(&mut marks.ink, &ring, THIN),
            }
        }

        for &zone in &diagnosis.waiting {
            let line = waiting_line(revision, zone, &lane)?;
            let half = lane_width * 0.5 - WAITING_INSET;
            let mut ring = line::offset(&line, -half);
            ring.extend(line::offset(&line, half).into_iter().rev());
            outline(&mut marks.ink, &ring, THIN);
        }

        // 没有放行时，门后的路径画成虚线。
        let mut is_cleared = true;
        for &Stretch {
            edge,
            from_mm,
            to_mm,
            ..
        } in &diagnosis.path
        {
            let [from, to] = [from_mm, to_mm].map(|mm| mm as f32 / 1_000.0);
            let part = line::slice(&lane(edge)?, from, to);
            let parts = if is_cleared {
                vec![part]
            } else {
                line::dashes(&part, DASH, DASH)
            };
            for part in parts.iter().filter(|part| part.len() > 1) {
                let [left, right] = [-0.5, 0.5].map(|side| line::offset(part, side * PATH_WIDTH));
                marks.ink.ribbon(&left, &right, PATH);
            }
            let mut gates = diagnosis.gates.iter();
            is_cleared &= !(is_holding && gates.any(|gate| gate.edge == edge && gate.is_holding));
        }

        for gate in &diagnosis.gates {
            let line = lane(gate.edge)?;
            let end = line.len() - 1;
            let ahead = line::heading(&line, end);
            let across = line::right_of(ahead) * (lane_width * 0.5 - GATE_INSET);
            let (layer, width) = if gate.is_holding {
                (&mut marks.accent, HOLDING_GATE_WIDTH)
            } else {
                (&mut marks.ink, GATE_WIDTH)
            };
            let deep = ahead * (width * 0.5);
            let middle = line[end] + Vec3::Y * GATE;
            let corners = [
                middle - across - deep,
                middle + across - deep,
                middle + across + deep,
                middle - across + deep,
            ];
            layer.polygon(&corners, Vec3::Y);
        }
        Some(marks)
    }
}

/// 待转区所在的一段路径：入口门之后到放行门为止。
fn waiting_line(
    revision: &SharedNetworkRevision,
    zone: WaitingZoneOrdinal,
    lane: &impl Fn(LaneEdgeOrdinal) -> Option<Vec<Vec3>>,
) -> Option<Vec<Vec3>> {
    let relations = revision.traffic().relations();
    let zone = relations.waiting_zone(zone)?;
    let transition = |gate| {
        let gate = relations.maneuver_gate(gate)?;
        Some(gate.transition_index() as usize)
    };
    let (entry, release) = (
        transition(zone.entry_gate())?,
        transition(zone.release_gate())?,
    );
    let path = revision.traffic().maneuvers().maneuver_path(zone.path())?;
    let mut line = Vec::new();
    for &edge in path.edges().get(entry + 1..=release)? {
        line.extend(lane(edge)?);
    }
    Some(line::tidy(line))
}

/// 多边形的描边，线宽 `width`。
fn outline(layer: &mut Surface, ring: &[Vec3], width: f32) {
    let half = width * 0.5;
    for (index, &from) in ring.iter().enumerate() {
        let to = ring[(index + 1) % ring.len()];
        let ahead = line::heading(&[from, to], 0) * half;
        let across = line::right_of(ahead) * half;
        let lift = Vec3::Y * RING;
        let corners = [
            from - ahead - across,
            from - ahead + across,
            to + ahead + across,
            to + ahead - across,
        ];
        layer.polygon(&corners.map(|corner| corner + lift), Vec3::Y);
    }
}

/// 多边形内的斜线，看得见下面的路面和标线。
fn hatch(layer: &mut Surface, ring: &[Vec3]) {
    let across = Vec3::new(1.0, 0.0, 1.0).normalize();
    let along = |point: &Vec3| point.dot(across);
    let low = ring.iter().map(along).fold(f32::MAX, f32::min);
    let high = ring.iter().map(along).fold(f32::MIN, f32::max);
    let count = ((high - low) / STRIPE_PITCH).ceil() as usize;
    for index in 0..count {
        let from = low + index as f32 * STRIPE_PITCH;
        let stripe = clip(&clip(ring, across, from), -across, -(from + STRIPE));
        if stripe.len() > 2 {
            layer.area(&stripe, AREA);
        }
    }
}

/// 多边形在 `dot(normal) >= from` 一侧的部分。
fn clip(ring: &[Vec3], normal: Vec3, from: f32) -> Vec<Vec3> {
    let mut kept = Vec::new();
    for (index, &a) in ring.iter().enumerate() {
        let b = ring[(index + 1) % ring.len()];
        let (inside, next) = (a.dot(normal) - from, b.dot(normal) - from);
        if inside >= 0.0 {
            kept.push(a);
        }
        if inside * next < 0.0 {
            kept.push(a.lerp(b, inside / (inside - next)));
        }
    }
    kept
}
