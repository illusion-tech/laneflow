use super::source_turn::{ANCHORS, END_OFFSETS, HEADING_STEPS, MINIMUM_CHORDS, SourceDirections};

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Grid {
    Fixed,
    Adaptive,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::output::geom::recovery) struct Parameters {
    pub(super) grid: Grid,
    pub(super) turn_relative_end_offsets_degrees: [f64; 2],
    pub(super) max_heading_increment_degrees: f64,
    pub(super) source_directions: SourceDirections,
    pub(super) minimum_chord_m: f64,
    pub(super) heading_modulation: f64,
    pub(super) phase_turns: f64,
    pub(super) metric_coordinates: bool,
}

impl Grid {
    pub(super) const fn size(self) -> usize {
        match self {
            Self::Fixed => {
                END_OFFSETS.len() * HEADING_STEPS.len() * ANCHORS.len() * MINIMUM_CHORDS.len()
            }
            Self::Adaptive => 176,
        }
    }

    pub(super) fn parameters(self, index: usize, best: Option<Parameters>) -> Parameters {
        let mut p = Parameters {
            grid: self,
            turn_relative_end_offsets_degrees: [0.; 2],
            max_heading_increment_degrees: 1.9,
            source_directions: ANCHORS[index % ANCHORS.len()],
            minimum_chord_m: 0.101,
            heading_modulation: 0.,
            phase_turns: 0.,
            metric_coordinates: false,
        };
        if self == Self::Fixed {
            // 与原支撑线枚举嵌套顺序相同，先变最小弦长，最后变端向。
            let anchor_index = index / MINIMUM_CHORDS.len();
            let step_index = anchor_index / ANCHORS.len();
            p.turn_relative_end_offsets_degrees = END_OFFSETS[step_index / HEADING_STEPS.len()];
            p.max_heading_increment_degrees = HEADING_STEPS[step_index % HEADING_STEPS.len()];
            p.source_directions = ANCHORS[anchor_index % ANCHORS.len()];
            p.minimum_chord_m = MINIMUM_CHORDS[index % MINIMUM_CHORDS.len()];
        } else if index < 48 {
            const OFFSETS: [[f64; 2]; 8] = [
                [0.94, -0.94],
                [-0.94, 0.94],
                [0., 0.],
                [0.9, 0.],
                [0., -0.9],
                [0.93, 0.93],
                [-0.93, -0.93],
                [0.55, -0.55],
            ];
            p.turn_relative_end_offsets_degrees = OFFSETS[index % OFFSETS.len()];
            p.max_heading_increment_degrees =
                [1.948, 1.905, 1.865, 1.926, 1.83, 1.94][index / OFFSETS.len()];
            p.minimum_chord_m = [0.10022, 0.1008, 0.1015][(index / 7) % 3];
        } else if let Some(best) = best.filter(|_| index >= 112) {
            // 依次调整六个参数，试过正负两个方向后缩小步长。
            p = best;
            let n = index - 112;
            let sign = if n % 12 < 6 { 1. } else { -1. };
            let scale = sign * libm::pow(0.65, (n / 12) as f64);
            let (value, step, min, max) = match n % 6 {
                0 => (
                    &mut p.turn_relative_end_offsets_degrees[0],
                    0.3,
                    -0.946,
                    0.946,
                ),
                1 => (
                    &mut p.turn_relative_end_offsets_degrees[1],
                    0.3,
                    -0.946,
                    0.946,
                ),
                2 => (&mut p.max_heading_increment_degrees, 0.05, 1.6, 1.949),
                3 => (&mut p.minimum_chord_m, 0.0008, 0.10012, 0.106),
                4 => (&mut p.heading_modulation, 0.01, -0.02, 0.02),
                _ => (&mut p.phase_turns, 0.16, 0., 1.),
            };
            *value = (*value + scale * step).clamp(min, max);
        } else {
            // Halton 序列按互素基数取样，覆盖端向、角步长、弦长以及角密度的幅相。
            p.turn_relative_end_offsets_degrees =
                [2, 3].map(|base| (2. * halton(index, base) - 1.) * 0.946);
            p.max_heading_increment_degrees = 1.78 + 0.169 * halton(index, 5);
            p.minimum_chord_m = 0.10019 + 0.0028 * halton(index, 7);
            p.heading_modulation = (halton(index, 11) - 0.5) * 0.021;
            p.phase_turns = halton(index, 13);
        }
        p
    }
}

fn halton(mut index: usize, base: usize) -> f64 {
    let mut denominator = 1.;
    let mut value = 0.;
    while index > 0 {
        denominator *= base as f64;
        value += (index % base) as f64 / denominator;
        index /= base;
    }
    value
}
