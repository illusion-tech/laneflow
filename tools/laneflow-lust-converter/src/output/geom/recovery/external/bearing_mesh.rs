//! 按来源顺序细分弦方向，求解带长度下界的端点闭合线段链。
use super::*;

mod closure;

const MAX_CHORDS: usize = 192;
const MERGED_ANGLE_RADIANS: f64 = 0.0005;

struct Chord {
    axis: Vec3,
    target_length: f64,
    source_bearing: bool,
}

fn angle(vector: Vec3) -> f64 {
    vector[2].atan2(vector[0])
}

fn signed_delta(angle: f64) -> f64 {
    angle.sin().atan2(angle.cos())
}

fn axis(angle: f64) -> Vec3 {
    [angle.cos(), 0., angle.sin()]
}

fn mesh(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    step: f64,
    floor: f64,
    allowance: f64,
    budget: &mut Budget,
) -> Option<Option<Vec<Chord>>> {
    budget.take(Resource::Sampling, 4 * source.len())?;
    let spans: Vec<_> = source.windows(2).map(|w| sub(w[1], w[0])).collect();
    let boundary = |bearing, clamp: Option<Vec3>| {
        clamp.map_or(bearing, |c| {
            let c = angle(c);
            c + signed_delta(bearing - c).clamp(-allowance, allowance)
        })
    };
    let mut previous = boundary(angle(spans[0]), clamps[0]);
    let finish = boundary(angle(*spans.last()?), clamps[1]);
    let mut chords = vec![Chord {
        axis: axis(previous),
        target_length: 0.,
        source_bearing: true,
    }];
    for (bearing, length) in spans
        .iter()
        .map(|&v| (angle(v), norm(v)))
        .chain(std::iter::once((finish, 0.)))
    {
        let turn = signed_delta(bearing - previous);
        if turn.abs() < MERGED_ANGLE_RADIANS {
            chords.last_mut()?.target_length += length;
            continue;
        }
        let pieces = (turn.abs() / step).ceil() as usize;
        if chords.len() + pieces > MAX_CHORDS {
            return Some(None);
        }
        budget.take(Resource::Sampling, 2 * pieces + 1)?;
        let start = chords.len() - 1;
        let mut projected = 0.;
        for i in 1..=pieces {
            let fraction = i as f64 / pieces as f64;
            let source_bearing = i == pieces;
            if !source_bearing {
                projected += (turn * (fraction - 0.5)).cos() * floor;
            }
            chords.push(Chord {
                axis: axis(previous + turn * fraction),
                target_length: if source_bearing { length } else { floor },
                source_bearing,
            });
        }
        // 等长中间弦的合位移沿角平分线，在两条来源方向上各扣去相同长度。
        let displacement = projected / (2. * (turn / 2.).cos());
        chords[start].target_length -= displacement;
        chords.last_mut()?.target_length -= displacement;
        previous = bearing;
    }
    Some(Some(chords))
}

pub(super) fn proposals(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    stations: &[Vec3],
    budget: &mut Budget,
) -> Option<Vec<search::Shape>> {
    budget.stage = "source bearing mesh";
    let mut retained = Vec::with_capacity(POOL);
    let end = *source.last()?;
    let displacement = sub(end, source[0]);
    let target = GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters();
    // 已有完整初筛结果时，给资格复核留下经费。每组最多建一次方向序列、解两次闭合、
    // 组装和验方向、线性归并站位，再与最多 POOL 份点列去重。实际访问仍逐批扣费。
    let per_solve =
        MAX_CHORDS * (closure::MAX_PASSES + 2 + 3 + POOL) + 3 * stations.len() + 3 + 2 * POOL;
    let per_group = 4 * source.len() + 3 * MAX_CHORDS + 2 * per_solve;
    for max_step_degrees in [1.86_f64, 1.73, 1.52] {
        for minimum_chord_m in [0.1016, 0.109] {
            for clamp_allowance_degrees in [0_f64, 0.8] {
                if !retained.is_empty() && !budget.can_screen(2, per_group) {
                    return Some(retained);
                }
                let Some(chords) = mesh(
                    source,
                    clamps,
                    max_step_degrees.to_radians(),
                    minimum_chord_m,
                    clamp_allowance_degrees.to_radians(),
                    budget,
                )?
                else {
                    continue;
                };
                for intermediate_weight in [0.08, 1.] {
                    if !retained.is_empty() && !budget.can_screen(1, per_solve) {
                        return Some(retained);
                    }
                    budget.take(Resource::Attempts, 1)?;
                    let parameters = BearingMesh {
                        max_step_degrees,
                        minimum_chord_m,
                        clamp_allowance_degrees,
                        intermediate_weight,
                    };
                    let Some(lengths) = closure::solve(&chords, parameters, displacement, budget)?
                    else {
                        continue;
                    };
                    budget.take(Resource::CandidatePoints, lengths.len() + 1)?;
                    budget.take(Resource::Sampling, lengths.len())?;
                    let mut position = source[0];
                    let mut points = vec![position];
                    for (chord, length) in chords.iter().zip(lengths) {
                        position = add(position, scale(chord.axis, length));
                        points.push(position);
                    }
                    *points.last_mut()? = end;
                    if !shapes::verify(&points, clamps[0], clamps[1], budget)? {
                        continue;
                    }
                    let Some(station_error_m) = station::error(&points, stations, budget)? else {
                        continue;
                    };
                    if station_error_m <= target {
                        search::retain(
                            &mut retained,
                            search::Shape {
                                points,
                                station_error_m,
                                method: RecoveryMethod::ExternalBearingMesh(parameters),
                            },
                            budget,
                        )?;
                    }
                }
            }
        }
    }
    Some(retained)
}
