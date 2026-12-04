use super::*;

pub(super) struct Shape {
    pub points: Path,
    pub method: RecoveryMethod,
    pub station_error_m: f64,
}

pub(super) fn retain(pool: &mut Vec<Shape>, shape: Shape, budget: &mut Budget) -> Option<()> {
    budget.take(Resource::Sampling, pool.len() * (shape.points.len() + 1))?;
    if pool.iter().any(|entry| entry.points == shape.points) {
        return Some(());
    }
    // 相同误差的程序保留原枚举顺序；已经落选的重复项不能再排在前八位。
    let index = pool.partition_point(|entry| entry.station_error_m <= shape.station_error_m);
    if index < POOL {
        if pool.len() == POOL {
            pool.pop();
        }
        pool.insert(index, shape);
    }
    Some(())
}

fn advances(from: Vec3, to: Vec3, axis: Vec3) -> bool {
    dot(sub(to, from), axis) > 0.0 && dot(sub(shapes::quant(to), shapes::quant(from)), axis) > 0.0
}

fn assemble(
    source: &[Vec3],
    start: &[Vec3],
    parts: &[Path],
    end: &[Vec3],
    budget: &mut Budget,
) -> Option<Option<Path>> {
    let mut tip = *start.last()?;
    for (i, next) in parts.iter().enumerate() {
        budget.take(Resource::Sampling, 1)?;
        if !advances(tip, next[0], sub(source[i + 1], source[i])) {
            return Some(None);
        }
        tip = *next.last()?;
    }
    let last = source.len() - 1;
    if !advances(tip, *end.last()?, sub(source[last], source[last - 1])) {
        return Some(None);
    }
    let count = start.len() + parts.iter().map(Vec::len).sum::<usize>() + end.len();
    budget.take(Resource::CandidatePoints, count)?;
    budget.take(Resource::Sampling, count)?;
    Some(Some(
        start
            .iter()
            .chain(parts.iter().flatten())
            .chain(end.iter().rev())
            .copied()
            .collect(),
    ))
}

pub(super) struct EndRamps<'a> {
    starts: Vec<Path>,
    ends: Vec<Path>,
    pub(super) stations: &'a [Vec3],
}

pub(super) fn station_source(spatial: &SpatialEdge) -> Option<std::borrow::Cow<'_, [Vec3]>> {
    use std::borrow::Cow;
    let source = &spatial.centerline.points;
    let points = if let Some(end) = spatial.source_end_before_weld {
        let mut declared = source.clone();
        *declared.last_mut()? = end;
        declared.dedup();
        Cow::Owned(declared)
    } else {
        Cow::Borrowed(source.as_slice())
    };
    (points.len() >= 2).then_some(points)
}

pub(super) fn prepare<'a>(
    spatial: &SpatialEdge,
    clamps: [Option<Vec3>; 2],
    stations: &'a [Vec3],
    budget: &mut Budget,
) -> Option<EndRamps<'a>> {
    let source = &spatial.centerline.points;
    let last = source.len() - 1;
    budget.stage = "endpoint ramps";
    let starts = shapes::ramps(source[0], source[1], clamps[0], budget)?;
    let ends = shapes::ramps(
        source[last],
        source[last - 1],
        clamps[1].map(|d| scale(d, -1.)),
        budget,
    )?;
    Some(EndRamps {
        starts,
        ends,
        stations,
    })
}

pub(super) fn proposals(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    ramps: &EndRamps<'_>,
    rules: &[Radius],
    stage: &'static str,
    budget: &mut Budget,
) -> Option<Vec<Shape>> {
    let mut pool = Vec::with_capacity(POOL);
    for &radius in rules {
        budget.stage = stage;
        let Some(parts) = shapes::pieces(source, radius, budget)? else {
            continue;
        };
        budget.stage = "shape and station screening";
        for start in &ramps.starts {
            for end in &ramps.ends {
                budget.take(Resource::Attempts, 1)?;
                let Some(points) = assemble(source, start, &parts, end, budget)? else {
                    continue;
                };
                if !shapes::verify(&points, clamps[0], clamps[1], budget)? {
                    continue;
                }
                let Some(station_error_m) = station::error(&points, ramps.stations, budget)? else {
                    continue;
                };
                if station_error_m
                    <= GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters()
                {
                    retain(
                        &mut pool,
                        Shape {
                            points,
                            station_error_m,
                            method: RecoveryMethod::ExternalFillet(Fillet {
                                radius,
                                start_chords: start.len() - 1,
                                end_chords: end.len() - 1,
                                arrival_adjustment: None,
                            }),
                        },
                        budget,
                    )?;
                }
            }
        }
    }
    Some(pool)
}
