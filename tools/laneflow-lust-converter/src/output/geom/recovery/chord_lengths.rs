//! 在有序方向上分配弦长，满足固定端点与最小弦长。调用方为各自的搜索窗口计费。
use super::source_turn::wrapped as signed_delta;
use super::*;

pub(super) const ITERATIONS: usize = 28;
const LINE_SEARCH_STEPS: usize = 19;
pub(super) const MAX_PASSES: usize = ITERATIONS * (1 + LINE_SEARCH_STEPS);
pub(super) const MERGED_ANGLE_RADIANS: f64 = 0.0005;

#[derive(Clone, Copy)]
pub(super) struct Chord {
    pub(super) axis: Vec3,
    pub(super) target_length: f64,
    pub(super) source_bearing: bool,
}

pub(super) fn axis(angle: f64) -> Vec3 {
    [libm::cos(angle), 0., libm::sin(angle)]
}

pub(super) fn mesh(
    mut previous: f64,
    bearings: impl IntoIterator<Item = (f64, f64)>,
    step: f64,
    floor: f64,
    limit: usize,
    mut charge: impl FnMut(usize) -> Option<()>,
) -> Option<Option<Vec<Chord>>> {
    let mut chords = vec![Chord {
        axis: axis(previous),
        target_length: 0.,
        source_bearing: true,
    }];
    for (bearing, length) in bearings {
        let turn = signed_delta(bearing - previous);
        if turn.abs() < MERGED_ANGLE_RADIANS {
            chords.last_mut()?.target_length += length;
            continue;
        }
        let pieces = (turn.abs() / step).ceil() as usize;
        if chords.len() + pieces > limit {
            return Some(None);
        }
        charge(2 * pieces + 1)?;
        let start = chords.len() - 1;
        let mut projected = 0.;
        for i in 1..=pieces {
            let fraction = i as f64 / pieces as f64;
            let source_bearing = i == pieces;
            if !source_bearing {
                projected += libm::cos(turn * (fraction - 0.5)) * floor;
            }
            chords.push(Chord {
                axis: axis(previous + turn * fraction),
                target_length: if source_bearing { length } else { floor },
                source_bearing,
            });
        }
        // 等长中间弦的合位移沿角平分线，在两条来源方向上各扣去相同长度。
        let displacement = projected / (2. * libm::cos(turn / 2.));
        chords[start].target_length -= displacement;
        chords.last_mut()?.target_length -= displacement;
        previous = bearing;
    }
    Some(Some(chords))
}

/// 对任意乘子，取目标长度加上乘子沿弦方向的加权投影，并将弦长限制在下界以上。
/// 闭合残差的导数只含仍可移动的弦，是一个二维对称矩阵。
fn evaluate(
    chords: &[Chord],
    minimum_chord_m: f64,
    intermediate_weight: f64,
    end: Vec3,
    multiplier: Vec3,
    lengths: &mut [f64],
    charge: &mut impl FnMut(usize) -> Option<()>,
) -> Option<(Vec3, [f64; 3])> {
    charge(chords.len())?;
    let mut residual = scale(end, -1.);
    let mut matrix = [0.; 3];
    for (chord, length) in chords.iter().zip(lengths) {
        let weight = if chord.source_bearing {
            1.
        } else {
            intermediate_weight
        };
        let free = chord.target_length + weight * dot(chord.axis, multiplier);
        *length = free.max(minimum_chord_m);
        residual = add(residual, scale(chord.axis, *length));
        if free >= minimum_chord_m {
            let [x, _, z] = chord.axis;
            matrix[0] += weight * x * x;
            matrix[1] += weight * x * z;
            matrix[2] += weight * z * z;
        }
    }
    Some((residual, matrix))
}

pub(super) fn project(
    chords: &[Chord],
    minimum_chord_m: f64,
    intermediate_weight: f64,
    end: Vec3,
    iterations: usize,
    charge: &mut impl FnMut(usize) -> Option<()>,
) -> Option<Option<Vec<f64>>> {
    let mut multiplier = [0.; 3];
    let mut lengths = vec![0.; chords.len()];
    const CLOSURE_ERROR_M: f64 = 1e-8;
    for iteration in 0..iterations {
        let (residual, [xx, xz, zz]) = evaluate(
            chords,
            minimum_chord_m,
            intermediate_weight,
            end,
            multiplier,
            &mut lengths,
            charge,
        )?;
        let error = norm(residual);
        if error < CLOSURE_ERROR_M {
            return Some(Some(lengths));
        }
        // 近乎平行的自由弦也给出有界搜索方向。只接受实际减少闭合误差的步长。
        let regularization = (xx + zz).max(1.) * 1e-8;
        let xx = xx + regularization;
        let zz = zz + regularization;
        let determinant = xx * zz - xz * xz;
        let step = [
            (zz * residual[0] - xz * residual[2]) / determinant,
            0.,
            (xx * residual[2] - xz * residual[0]) / determinant,
        ];
        let mut rate = 1.;
        let mut improved = false;
        for _ in 0..LINE_SEARCH_STEPS {
            let trial = sub(multiplier, scale(step, rate));
            let (next, _) = evaluate(
                chords,
                minimum_chord_m,
                intermediate_weight,
                end,
                trial,
                &mut lengths,
                charge,
            )?;
            let next_error = norm(next);
            if next_error < error * (1. - 1e-5 * rate) {
                // 最后一次已计费的求值同样可以给出闭合解。
                if iteration + 1 == iterations && next_error < CLOSURE_ERROR_M {
                    return Some(Some(lengths));
                }
                multiplier = trial;
                improved = true;
                break;
            }
            rate *= 0.5;
        }
        if !improved {
            return Some(None);
        }
    }
    Some(None)
}
