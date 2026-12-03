//! 用两个端点约束的对偶变量求带下界的加权最小二乘投影。
use super::*;

const ITERATIONS: usize = 28;
const LINE_SEARCH_STEPS: usize = 19;
pub(super) const MAX_PASSES: usize = ITERATIONS * (1 + LINE_SEARCH_STEPS);

/// 对任意乘子，取目标长度加上乘子沿弦方向的加权投影，并将弦长限制在下界以上。
/// 闭合残差的导数只含仍可移动的弦，是一个二维对称矩阵。
fn evaluate(
    chords: &[Chord],
    parameters: BearingMesh,
    end: Vec3,
    multiplier: Vec3,
    lengths: &mut [f64],
    budget: &mut Budget,
) -> Option<(Vec3, [f64; 3])> {
    budget.take(Resource::Sampling, chords.len())?;
    let mut residual = scale(end, -1.);
    let mut matrix = [0.; 3];
    for (chord, length) in chords.iter().zip(lengths) {
        let weight = if chord.source_bearing {
            1.
        } else {
            parameters.intermediate_weight
        };
        let free = chord.target_length + weight * dot(chord.axis, multiplier);
        *length = free.max(parameters.minimum_chord_m);
        residual = add(residual, scale(chord.axis, *length));
        if free >= parameters.minimum_chord_m {
            let [x, _, z] = chord.axis;
            matrix[0] += weight * x * x;
            matrix[1] += weight * x * z;
            matrix[2] += weight * z * z;
        }
    }
    Some((residual, matrix))
}

pub(super) fn solve(
    chords: &[Chord],
    parameters: BearingMesh,
    end: Vec3,
    budget: &mut Budget,
) -> Option<Option<Vec<f64>>> {
    project(chords, parameters, end, ITERATIONS, budget)
}

fn project(
    chords: &[Chord],
    parameters: BearingMesh,
    end: Vec3,
    iterations: usize,
    budget: &mut Budget,
) -> Option<Option<Vec<f64>>> {
    let mut multiplier = [0.; 3];
    let mut lengths = vec![0.; chords.len()];
    const CLOSURE_ERROR_M: f64 = 1e-8;
    for iteration in 0..iterations {
        let (residual, [xx, xz, zz]) =
            evaluate(chords, parameters, end, multiplier, &mut lengths, budget)?;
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
            let (next, _) = evaluate(chords, parameters, end, trial, &mut lengths, budget)?;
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

#[test]
fn final_allowed_step_can_close_without_another_evaluation() {
    let chords = [[1., 0., 0.], [0., 0., 1.]].map(|axis| Chord {
        axis,
        target_length: 1.,
        source_bearing: true,
    });
    let parameters = BearingMesh {
        max_step_degrees: 1.86,
        minimum_chord_m: 0.1016,
        clamp_allowance_degrees: 0.,
        intermediate_weight: 1.,
    };
    let mut budget = Budget::default();
    budget
        .take(Resource::Sampling, Resource::Sampling.limit() - 4)
        .unwrap();
    let lengths = project(&chords, parameters, [1.1, 0., 1.1], 1, &mut budget)
        .unwrap()
        .unwrap();
    assert!(lengths.into_iter().all(|v| (v - 1.1).abs() < 1e-8));
    assert!(budget.stopped.is_none());
    assert!(budget.take(Resource::Sampling, 1).is_none());
}
