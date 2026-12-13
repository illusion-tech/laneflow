//! 在两段参考曲线上共用一个来源弯点，按规范弦长与相邻方向联合选弦。

use super::*;
mod gap;
pub(super) use gap::LocalSampling;

const HALF_STEPS: usize = 256;
const LAST: usize = 2 * HALF_STEPS;
const TERMINAL_PATHS: usize = 32;

fn parameter(index: usize) -> f64 {
    index as f64 / HALF_STEPS as f64
}

fn interval(controls: &[Control; 2], from: usize, to: usize) -> (&Control, f64, f64) {
    let half = usize::from(from >= HALF_STEPS);
    let offset = half * HALF_STEPS;
    (
        &controls[half],
        parameter(from - offset),
        parameter(to - offset),
    )
}

#[derive(Clone, Copy)]
struct Chord {
    end: usize,
    direction: Vec3,
}

struct Prefix {
    chord: Chord,
    parent: Option<usize>,
    depth: usize,
}

fn grid_point(controls: &[Control; 2], index: usize) -> [f32; 3] {
    let half = usize::from(index > HALF_STEPS);
    quantize_vec3(point(&controls[half], parameter(index - half * HALF_STEPS)))
}

fn legal_chords(controls: &[Control; 2], work: &mut Units) -> Result<Vec<Vec<Chord>>> {
    work.sample((LAST + 1) as u64)?;
    let points: Vec<_> = (0..=LAST).map(|i| grid_point(controls, i)).collect();

    let mut outgoing = vec![Vec::new(); LAST + 1];
    for from in 0..LAST {
        let end = if from < HALF_STEPS { HALF_STEPS } else { LAST };
        work.sample((end - from) as u64)?;
        for to in (from + 1..=end).rev() {
            if quantized_chord_meters(points[from], points[to]) <= QUANTIZED_MIN_SEGMENT_METERS {
                continue;
            }
            let a = points[from].map(f64::from);
            let b = points[to].map(f64::from);
            let (c, lo, hi) = interval(controls, from, to);
            let part = restricted([c[0], c[1], c[2], c[3]], lo, hi);
            if quality::chord_error(part, a, b) <= CHORD_ERROR_METERS {
                outgoing[from].push(Chord {
                    end: to,
                    direction: unit(sub(b, a)).expect("positive quantized chord length"),
                });
            }
        }
    }
    Ok(outgoing)
}

fn reachable(
    mut outgoing: Vec<Vec<Chord>>,
    origin: usize,
    clamp: Option<Vec3>,
    work: &mut Units,
) -> Result<Vec<Prefix>> {
    work.sample(outgoing[origin].len() as u64)?;
    let mut reached: Vec<_> = std::mem::take(&mut outgoing[origin])
        .into_iter()
        .filter(|c| {
            clamp.is_none_or(|d| angle_rad(d, c.direction).to_degrees() <= END_CLAMP_DEGREES)
        })
        .map(|chord| Prefix {
            chord,
            parent: None,
            depth: 1,
        })
        .collect();
    let mut cursor = 0;
    while cursor < reached.len() {
        let Prefix { chord, depth, .. } = reached[cursor];
        let next = &mut outgoing[chord.end];
        work.sample(next.len() as u64)?;
        // 同一条有向弦只需记录首个可达前缀。下一次转角只依赖该弦，
        // 两个半段共用弯点处的入弦，也须通过同一转角检查。
        next.retain(|&candidate| {
            if angle_rad(chord.direction, candidate.direction) > WELD_MAX_TURN_RAD {
                return true;
            }
            reached.push(Prefix {
                chord: candidate,
                parent: Some(cursor),
                depth: depth + 1,
            });
            false
        });
        cursor += 1;
    }
    Ok(reached)
}

fn path_to_origin(
    reached: &[Prefix],
    index: usize,
    origin: usize,
    work: &mut Units,
) -> Result<Vec<usize>> {
    let size = reached[index].depth + 1;
    work.sample(size as u64)?;
    let mut path = Vec::with_capacity(size);
    let mut parent = Some(index);
    while let Some(i) = parent {
        path.push(reached[i].chord.end);
        parent = reached[i].parent;
    }
    path.push(origin);
    if origin == 0 {
        path.reverse();
    }
    Ok(path)
}

fn paths(
    controls: &[Control; 2],
    clamps: [Option<Vec3>; 2],
    work: &mut Units,
) -> Result<Vec<Vec<usize>>> {
    let graph = legal_chords(controls, work)?;
    let reached = reachable(graph, 0, clamps[0], work)?;
    let mut terminals = Vec::new();
    for (i, prefix) in reached
        .iter()
        .enumerate()
        .filter(|(_, p)| p.chord.end == LAST)
    {
        if clamps[1]
            .is_some_and(|d| angle_rad(d, prefix.chord.direction).to_degrees() > END_CLAMP_DEGREES)
        {
            continue;
        }
        let path = path_to_origin(&reached, i, 0, work)?;
        let knot = path.partition_point(|&k| k < HALF_STEPS);
        if knot <= MAX_PIECES as usize && path.len() - 1 - knot <= MAX_PIECES as usize {
            terminals.push((angle_rad(prefix.chord.direction, controls[1][5]), path));
        }
    }
    terminals.sort_by(|(a, x), (b, y)| {
        a.total_cmp(b)
            .then_with(|| x.len().cmp(&y.len()))
            .then_with(|| x.cmp(y))
    });
    Ok(terminals
        .into_iter()
        .take(TERMINAL_PATHS)
        .map(|(_, p)| p)
        .collect())
}

pub(super) fn search(
    reference: &[Control],
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    old_fit: quality::Fit,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
) -> Result<()> {
    let mut fitted = Vec::new();
    for knot in 1..reference.len() {
        if !source[1..source.len() - 1].contains(&reference[knot][0]) {
            continue;
        }
        for start in FACTORS {
            for end in FACTORS {
                let factors = [start, end];
                let curves = [
                    joined(&reference[0], &reference[knot - 1], factors),
                    joined(&reference[knot], &reference[reference.len() - 1], factors),
                ];
                if !curves.iter().all(forward_controls) {
                    continue;
                }
                let fit = budget.fit(&curves, source)?;
                if !fit.within(old_fit) {
                    continue;
                }
                fitted.push((knot, factors, curves, fit));
                for path in paths(&curves, clamps, &mut budget.sampling)? {
                    budget.partition()?;
                    let chords = path.windows(2).map(|w| interval(&curves, w[0], w[1]));
                    if let Some(repaired) =
                        attempt(curves[0][0], chords, clamps, &mut budget.sampling)?
                    {
                        pool.insert(
                            Proposal {
                                repaired,
                                method: None,
                                controls: curves.to_vec(),
                                kept_knot: Some(knot),
                                factors,
                                score: fit.score(),
                            },
                            reference_arc,
                        );
                    }
                }
            }
        }
    }
    if !pool.programs.is_empty() {
        return Ok(());
    }
    // 先尝试所有原曲线的重取点。重拟合复用可达弦链，缓存超出一对完整图的状态数时按需重算。
    let mut remaining_states = 2 * HALF_STEPS * (HALF_STEPS + 1);
    let mut pending = Vec::new();
    for (knot, factors, curves, fit) in fitted {
        let Some(gap) = gap::Gap::prepare(&curves, clamps, &mut budget.sampling)? else {
            continue;
        };
        if let Some((repaired, sample)) = gap.resample(&curves, clamps, budget)? {
            pending.clear();
            pool.insert(
                Proposal {
                    repaired,
                    method: Some(RecoveryMethod::LocalSampling(sample)),
                    controls: curves.to_vec(),
                    kept_knot: Some(knot),
                    factors,
                    score: fit.score(),
                },
                reference_arc,
            );
        } else if pool.programs.is_empty() {
            let cached = remaining_states.checked_sub(gap.states()).map(|remaining| {
                remaining_states = remaining;
                gap
            });
            pending.push((knot, factors, curves, cached));
        }
    }
    for (knot, factors, curves, cached) in pending {
        let gap = match cached {
            Some(gap) => gap,
            None => {
                let Some(gap) = gap::Gap::prepare(&curves, clamps, &mut budget.sampling)? else {
                    continue;
                };
                gap
            }
        };
        for candidate in gap.refit(&curves, clamps, budget)? {
            let fit = budget.fit(&candidate.controls, source)?;
            if fit.within(old_fit) {
                pool.insert(
                    Proposal {
                        repaired: candidate.repaired,
                        method: Some(candidate.evidence),
                        controls: candidate.controls,
                        kept_knot: Some(knot),
                        factors,
                        score: fit.score(),
                    },
                    reference_arc,
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_halves_share_the_weld_and_endpoint_clamps() {
        let start = [0.0; 3];
        let knot = [0.16, 0.0, 0.0];
        let east = [1.0, 0.0, 0.0];
        let north = [0.0, 0.0, 1.0];
        let first = controls(SpanCurve::Line(start, knot, east));
        let straight = [
            first,
            controls(SpanCurve::Line(knot, [0.32, 0.0, 0.0], east)),
        ];
        let corner = [
            first,
            controls(SpanCurve::Line(knot, [0.16, 0.0, 0.16], north)),
        ];
        let accepted = paths(&straight, [Some(east); 2], &mut Units(1_000_000)).unwrap();
        assert_eq!(accepted, [vec![0, HALF_STEPS, LAST]]);
        for (curves, ends) in [
            (straight, [Some(north), None]),
            (straight, [None, Some(north)]),
            (corner, [Some(east), Some(north)]),
        ] {
            assert!(
                paths(&curves, ends, &mut Units(1_000_000))
                    .unwrap()
                    .is_empty()
            );
        }
        let error = paths(&straight, [None; 2], &mut Units(514)).unwrap_err();
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::BudgetSampling),
            "{error}"
        );
    }
}
