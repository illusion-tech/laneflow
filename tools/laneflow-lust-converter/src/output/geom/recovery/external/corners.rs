//! 在固定端点之间用等长弦展开来源折角，再调整各折角的偏移和尺度。
use super::*;

mod evaluate;
mod optimize;
mod shape;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::output::geom::recovery) struct Parameters {
    turn_step_degrees: f64,
    chord_m: f64,
    ends: Ends,
    initial_offset_depth_ratio: f64,
    evaluation: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Ends {
    Gradual,
    Tight,
    ReturnToSource,
    ProjectNear,
    Project,
}
const ENDS: [Ends; 5] = [
    Ends::Gradual,
    Ends::Tight,
    Ends::ReturnToSource,
    Ends::ProjectNear,
    Ends::Project,
];

#[derive(Clone, Copy)]
struct Limits {
    direction: GeometryDirectionProfile,
    min_chord_m: f64,
}
impl Limits {
    fn new(direction: GeometryDirectionProfile) -> Self {
        Self {
            direction,
            min_chord_m: f64::from(laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS),
        }
    }

    fn direction_degrees(self) -> f64 {
        self.direction.max_runtime_direction_jump_degrees()
    }
}

fn authored_joins_fit(
    points: &[Vec3],
    direction: GeometryDirectionProfile,
    budget: &mut Budget,
    local: &mut budget::CornerAllowance,
) -> Option<bool> {
    for triple in points.windows(3) {
        local.take(budget, "authored line joins", [0, 1, 0])?;
        let incoming = sub(triple[1], triple[0]);
        let outgoing = sub(triple[2], triple[1]);
        if !re::accepts_line_join(direction, incoming, outgoing) {
            return Some(false);
        }
    }
    Some(true)
}

fn length(v: Vec3) -> f64 {
    v[0].hypot(v[2])
}
fn normalized(v: Vec3) -> Vec3 {
    scale(v, 1. / length(v))
}
fn cross(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[2] - a[2] * b[0]
}
fn angle(a: Vec3, b: Vec3) -> f64 {
    cross(a, b).atan2(dot(a, b))
}
fn normal(v: Vec3) -> Vec3 {
    [-v[2], 0., v[0]]
}
fn rotated(v: Vec3, radians: f64) -> Vec3 {
    let (s, c) = radians.sin_cos();
    add(scale(v, c), scale(normal(v), s))
}

pub(super) fn fill(
    spatial: &SpatialEdge,
    clamps: [Option<Vec3>; 2],
    declared: &[Vec3],
    budget: &mut Budget,
    pool: &mut Vec<Candidate>,
    station: &impl Fn(&RepairedCurve) -> bool,
    direction: GeometryDirectionProfile,
) {
    let source = &spatial.centerline.points;
    let search = optimize::Search::new(budget, Limits::new(direction));
    let Some(proposals) = search.proposals(source, clamps, declared) else {
        return;
    };
    if proposals.is_empty() {
        return;
    }
    let mut original = None;
    for proposal in proposals {
        if budget
            .take(Resource::CandidatePoints, proposal.points.len())
            .is_none()
        {
            break;
        }
        budget.stage = "source corner station";
        let Some(Some(error)) = station::error(&proposal.points, declared, budget) else {
            continue;
        };
        if error > GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters() {
            continue;
        }
        if original.is_none() {
            original = reference(source, clamps, budget);
        }
        let Some(reference) = &original else {
            break;
        };
        if let Some(candidate) = qualify(
            proposal, source, clamps, reference, budget, station, direction,
        ) {
            pool.push(candidate);
        }
        if budget.stopped.is_some() {
            break;
        }
    }
}
