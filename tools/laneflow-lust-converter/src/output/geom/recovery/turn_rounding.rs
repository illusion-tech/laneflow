//! 在固定端点之间选择相邻的规范坐标，同时约束相邻弦的转角。
use super::*;

const ADJACENT_WIDTH: usize = 9;
const METRIC_WIDTH: usize = 11;
const INTERIOR_ANGLE: f64 = 1.949_f64.to_radians();
const END_ANGLE: f64 = 0.949_f64.to_radians();

fn adjacent(value: f64) -> impl Iterator<Item = f64> {
    let q = value as f32;
    // 按最近值、远离零、靠近零的顺序枚举；相同代价时保留先到的路径。
    [
        q,
        q.abs().next_up().copysign(q),
        q.abs().next_down().copysign(q),
    ]
    .into_iter()
    .take(if q == 0. { 1 } else { 3 })
    .map(f64::from)
}

fn vertices(p: Vec3) -> Vec<Vec3> {
    let mut out = Vec::with_capacity(ADJACENT_WIDTH);
    for x in adjacent(p[0]) {
        out.extend(adjacent(p[2]).map(|z| [x, p[1], z]));
    }
    out
}

fn turn(from: [f64; 2], to: [f64; 2]) -> f64 {
    let cross = from[0] * to[1] - from[1] * to[0];
    let dot = from[0] * to[0] + from[1] * to[1];
    libm::atan2(cross, dot).abs()
}

#[derive(Clone, Copy)]
struct State {
    vertex: usize,
    parent: usize,
    chord: [f64; 2],
    displacement: f64,
}

pub(super) fn closest_path(
    raw: &[Vec3],
    clamps: [Vec3; 2],
    budget: &mut Units,
    transitions_left: &mut u64,
) -> Result<Option<Vec<Vec3>>> {
    solve::<ADJACENT_WIDTH>(
        raw,
        clamps,
        budget,
        transitions_left,
        &mut false,
        INTERIOR_ANGLE,
        |i| vertices(raw[i]),
    )
}

pub(super) fn closest_compact_path(
    raw: &[Vec3],
    clamps: [Vec3; 2],
    budget: &mut Units,
    transitions_left: &mut u64,
    exhausted: &mut bool,
) -> Result<Option<Vec<Vec3>>> {
    solve::<ADJACENT_WIDTH>(
        raw,
        clamps,
        budget,
        transitions_left,
        exhausted,
        4.949_f64.to_radians(),
        |i| vertices(raw[i]),
    )
}

pub(super) fn metric_path(
    raw: &[Vec3],
    clamps: [Vec3; 2],
    budget: &mut Units,
    transitions_left: &mut u64,
    exhausted: &mut bool,
) -> Result<Option<Vec<Vec3>>> {
    // 每层预扣构造偏移与逐点比较去重，随后由共享求解器逐跃迁计费。
    budget.sample(
        (METRIC_WIDTH * (METRIC_WIDTH + 1) / 2 + 2 * METRIC_WIDTH) as u64 * raw.len() as u64,
    )?;
    solve::<METRIC_WIDTH>(
        raw,
        clamps,
        budget,
        transitions_left,
        exhausted,
        INTERIOR_ANGLE,
        |i| {
            let p = raw[i];
            let tangent = unit(sub(raw[i + 1], raw[i - 1])).unwrap_or([0.; 3]);
            let normal = [-tangent[2], 0., tangent[0]];
            let mut choices = Vec::with_capacity(METRIC_WIDTH);
            let mut add_offset = |axis, offset| {
                let [x, _, z] = quantize_vec3(add(p, scale(axis, offset))).map(f64::from);
                let q = [x, p[1], z];
                if !choices.contains(&q) {
                    choices.push(q);
                }
            };
            // 米制偏移可跨越多个细轴 ULP。规范化并去重，保留距离相同的来源顺序。
            for offset in [0., -0.00030, 0.00030] {
                add_offset(tangent, offset);
            }
            for offset in [
                -0.00018, 0.00018, -0.00036, 0.00036, -0.00072, 0.00072, -0.00120, 0.00120,
            ] {
                add_offset(normal, offset);
            }
            choices
        },
    )
}

fn solve<const WIDTH: usize>(
    raw: &[Vec3],
    clamps: [Vec3; 2],
    budget: &mut Units,
    transitions_left: &mut u64,
    exhausted: &mut bool,
    interior_angle: f64,
    choices_at: impl Fn(usize) -> Vec<Vec3>,
) -> Result<Option<Vec<Vec3>>> {
    if !(3..=MAX_PIECES as usize + 1).contains(&raw.len()) {
        return Ok(None);
    }
    if *transitions_left == 0 {
        *exhausted = true;
        return Ok(None);
    }
    budget.sample((WIDTH as u64 + 1) * raw.len() as u64)?;
    let last = raw.len() - 1;
    let choices = raw
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            if i == 0 || i == last {
                vec![quantize_vec3(p).map(f64::from)]
            } else {
                choices_at(i)
            }
        })
        .collect::<Vec<_>>();
    let [entry, exit] = clamps.map(|p| [p[0], p[2]]);
    let mut layers = vec![vec![State {
        vertex: 0,
        parent: 0,
        chord: entry,
        displacement: 0.,
    }]];
    for i in 1..=last {
        let turn_limit = if i == 1 { END_ANGLE } else { interior_angle };
        let previous = layers.last().expect("initial state");
        let mut next = Vec::<State>::new();
        let mut slots = [usize::MAX; METRIC_WIDTH * METRIC_WIDTH];
        for (parent_index, parent) in previous.iter().enumerate() {
            let from = choices[i - 1][parent.vertex];
            for (vertex, point) in choices[i].iter().enumerate() {
                if *transitions_left == 0 {
                    *exhausted = true;
                    return Ok(None);
                }
                *transitions_left -= 1;
                // 候选弦长、入弦转角、出端钳制及位移代价共预扣四个单位。
                budget.sample(4)?;
                let chord = [point[0] - from[0], point[2] - from[2]];
                if libm::hypot(chord[0], chord[1]) <= 0.100_001
                    || turn(parent.chord, chord) > turn_limit
                    || (i == last && turn(chord, exit) > END_ANGLE)
                {
                    continue;
                }
                let offset = sub(*point, raw[i]);
                let state = State {
                    vertex,
                    parent: parent_index,
                    chord,
                    displacement: parent.displacement + dot(offset, offset),
                };
                // 相同末两点带来的弦方向完全相同，后面的可行选择也相同。
                let slot = &mut slots[parent.vertex * WIDTH + vertex];
                if *slot == usize::MAX {
                    *slot = next.len();
                    next.push(state);
                } else if state.displacement < next[*slot].displacement {
                    next[*slot] = state;
                }
            }
        }
        if next.is_empty() {
            return Ok(None);
        }
        layers.push(next);
    }
    let (mut index, _) = layers[last]
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.displacement.total_cmp(&b.displacement))
        .expect("nonempty last layer");
    let mut result = raw.to_vec();
    for i in (1..=last).rev() {
        let state = layers[i][index];
        if i != last {
            result[i] = choices[i][state.vertex];
        }
        index = state.parent;
    }
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_one_coordinate_one_ulp_while_preserving_authored_endpoints() {
        for sign in [1., -1.] {
            let raw = [8192., 8192.10005, 8192.20130].map(|x| [sign * x, 1.25, 0.]);
            let clamps = [[sign, 0., 0.]; 2];
            let rounded = raw.map(quantize_vec3);
            assert!(quantized_chord_meters(rounded[0], rounded[1]) <= 0.1);
            let path = closest_path(&raw, clamps, &mut Units(1000), &mut 1000)
                .unwrap()
                .expect("adjacent grid point clears both spans");
            assert_eq!((path[0], path[2]), (raw[0], raw[2]));
            assert_eq!(path[1], [sign * (8192. + 103. / 1024.), 1.25, 0.]);
            assert!(
                path.windows(2)
                    .all(
                        |w| quantized_chord_meters(quantize_vec3(w[0]), quantize_vec3(w[1])) > 0.1
                    )
            );
        }
    }

    #[test]
    fn respects_both_work_limits_and_exit_direction() {
        let raw = [[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]];
        let forward = [1., 0., 0.];
        assert!(closest_path(&raw, [forward; 2], &mut Units(0), &mut 100).is_err());
        let mut left = 1;
        assert!(
            closest_path(&raw, [forward; 2], &mut Units(1000), &mut left)
                .unwrap()
                .is_none()
        );
        assert_eq!(left, 0);
        assert!(
            closest_path(&raw, [forward, [-1., 0., 0.]], &mut Units(1000), &mut 1000)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn chooses_earlier_vertices_to_keep_the_last_turn_feasible() {
        let mut raw = vec![[8193.0125, 0., 7767.8163]];
        let directions = [1.0_f64, 2.94, 4.88].map(|degrees| {
            let (z, x) = libm::sincos(degrees.to_radians());
            [x, 0., z]
        });
        for direction in directions {
            raw.push(add(*raw.last().unwrap(), scale(direction, 0.102)));
        }
        let path = closest_path(
            &raw,
            [directions[0], directions[2]],
            &mut Units(4096),
            &mut 4096,
        )
        .unwrap()
        .expect("joint rounding of the two interior vertices");
        for i in [1, 2] {
            let [x, y, z] = quantize_vec3(raw[i]);
            assert_eq!(path[i], [x, y, z.next_up()].map(f64::from));
        }
    }
    #[test]
    fn spending_the_last_transition_on_a_solution_does_not_report_exhaustion() {
        let points = [[0.; 3], [1., 0., 0.], [2., 0., 0.]];
        let clamps = [[1., 0., 0.]; 2];
        for (mut remaining, expected) in [(1, false), (2, true)] {
            let mut stopped = false;
            let solution = solve::<1>(
                &points,
                clamps,
                &mut Units(1000),
                &mut remaining,
                &mut stopped,
                INTERIOR_ANGLE,
                |i| vec![points[i]],
            )
            .unwrap();
            assert_eq!(solution.is_some(), expected);
            assert_eq!(stopped, !expected);
            assert_eq!(remaining, 0);
        }
    }
}
