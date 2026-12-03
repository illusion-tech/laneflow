//! 按来源顺序细分弦方向，求解带长度下界的端点闭合线段链。
use super::super::chord_lengths::{self, Chord, MERGED_ANGLE_RADIANS};
use super::super::source_turn::{bearing as angle, wrapped as signed_delta};
use super::*;

mod closure;

const MAX_CHORDS: usize = 192;

fn mesh(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    step: f64,
    floor: f64,
    allowance: f64,
    compensation: Option<f64>,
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
    let start = boundary(angle(spans[0]), clamps[0]);
    let finish = boundary(angle(*spans.last()?), clamps[1]);
    if compensation.is_some()
        && signed_delta(angle(spans[0]) - start).abs() < MERGED_ANGLE_RADIANS
        && signed_delta(angle(*spans.last()?) - finish).abs() < MERGED_ANGLE_RADIANS
    {
        return Some(None);
    }
    let adjust = |span: Vec3, incident: f64, factor| {
        let bearing = angle(span);
        bearing + factor * signed_delta(bearing - incident)
    };
    let bearings = spans.iter().enumerate().map(|(i, &span)| {
        let bearing = match compensation {
            Some(factor) if i == 0 => adjust(span, start, factor),
            Some(factor) if i + 1 == spans.len() => adjust(span, finish, factor),
            _ => angle(span),
        };
        (bearing, norm(span))
    });
    chord_lengths::mesh(
        start,
        bearings.chain(std::iter::once((finish, 0.))),
        step,
        floor,
        MAX_CHORDS,
        |n| budget.take(Resource::Sampling, n),
    )
}

pub(super) fn proposals(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    stations: &[Vec3],
    compensation: Option<f64>,
    budget: &mut Budget,
) -> Option<Vec<search::Shape>> {
    budget.stage = if compensation.is_some() {
        "source bearing boundary compensation"
    } else {
        "source bearing mesh"
    };
    let mut retained = Vec::with_capacity(POOL);
    if compensation.is_some() {
        // 补偿需要两条不同的来源端段，且夹持指向各自端段的前方。
        if source.len() < 3 {
            return Some(retained);
        }
        budget.take(Resource::Sampling, 2)?;
        let first = sub(source[1], source[0]);
        let last = sub(source[source.len() - 1], source[source.len() - 2]);
        let mut different = false;
        for (span, clamp) in [first, last].into_iter().zip(clamps) {
            if let Some(clamp) = clamp {
                if dot(span, clamp) <= 0. {
                    return Some(retained);
                }
                different |= signed_delta(angle(span) - angle(clamp)).abs() >= MERGED_ANGLE_RADIANS;
            }
        }
        if !different {
            return Some(retained);
        }
    }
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
                    compensation,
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
                        boundary_compensation_factor: compensation,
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
