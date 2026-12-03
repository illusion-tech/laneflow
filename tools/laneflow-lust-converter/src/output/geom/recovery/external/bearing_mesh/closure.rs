use super::*;
pub(super) use chord_lengths::MAX_PASSES;

pub(super) fn solve(
    chords: &[Chord],
    parameters: BearingMesh,
    end: Vec3,
    budget: &mut Budget,
) -> Option<Option<Vec<f64>>> {
    project(chords, parameters, end, chord_lengths::ITERATIONS, budget)
}

fn project(
    chords: &[Chord],
    parameters: BearingMesh,
    end: Vec3,
    iterations: usize,
    budget: &mut Budget,
) -> Option<Option<Vec<f64>>> {
    chord_lengths::project(
        chords,
        parameters.minimum_chord_m,
        parameters.intermediate_weight,
        end,
        iterations,
        &mut |n| budget.take(Resource::Sampling, n),
    )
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
        boundary_compensation_factor: None,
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
