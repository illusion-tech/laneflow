//! 固定端点的两个局部见证。全部输入取自指定修订的原始成功程序。
use super::*;

pub(crate) enum Adjustment {
    /// 调整入端前若干弦的方向，位移平滑衰减至零。
    TaperEntry { end_index: usize },
    /// 在原末段三次曲线上增加一个采样点。
    SplitExit,
}

pub(crate) struct Witness {
    pub(crate) program: re::RoadEditingCurveProgram,
    pub(crate) join_degrees: [f64; 2],
    pub(crate) absolute: quality::Fit,
}

fn raw_points(program: &re::RoadEditingCurveProgram) -> Vec<Vec3> {
    let coords = |p: re::RoadEditingPoint3| [p.x(), p.y(), p.z()];
    std::iter::once(coords(program.start()))
        .chain(program.segments().iter().map(|s| {
            let re::RoadEditingCurveSegmentGeometry::Line { end } = s.geometry() else {
                panic!("expected source line");
            };
            coords(end)
        }))
        .collect()
}

pub(crate) fn witness(
    input: &EdgeInput,
    original: &re::RoadEditingCurveProgram,
    external: &re::RoadEditingCurveProgram,
    adjustment: Adjustment,
) -> Witness {
    let mut raw = raw_points(original);
    let endpoints = [raw[0], *raw.last().unwrap()].map(|p| p.map(f64::to_bits));
    let mut other = program_points(external);
    let entry = matches!(adjustment, Adjustment::TaperEntry { .. });
    // 统一按从接缝向内的方向计算。末端见证完成后恢复来源顺序。
    if entry {
        other.reverse();
    } else {
        raw.reverse();
    }
    let quantized = |p| quantize_vec3(p).map(f64::from);
    assert_eq!(other[0], quantized(raw[0]));
    let external_direction = unit(sub(other[0], other[1])).unwrap();
    let join = |p: &[Vec3]| {
        angle_rad(
            unit(sub(quantized(p[1]), quantized(p[0]))).unwrap(),
            external_direction,
        )
        .to_degrees()
    };
    let before = join(&raw);
    match adjustment {
        Adjustment::TaperEntry { end_index } => {
            let first = sub(raw[1], raw[0]);
            let toward = unit(add(
                scale(unit(first).unwrap(), 11.0 / 16.0),
                scale(external_direction, 5.0 / 16.0),
            ))
            .unwrap();
            let delta = sub(add(raw[0], scale(toward, norm(first))), raw[1]);
            for (index, p) in raw.iter_mut().enumerate().take(end_index).skip(1) {
                let t = (index - 1) as f64 / (end_index - 1) as f64;
                let falloff = 1.0 - (3.0 * t * t - 2.0 * t * t * t);
                *p = add(*p, scale(delta, index as f64 * falloff));
            }
        }
        Adjustment::SplitExit => {
            let controls = reference(input);
            let last = controls.last().unwrap();
            let on_curve = |t| cubic_at(last[3], last[2], last[1], last[0], t);
            let distance = |i| norm(sub(on_curve(f64::from(i) / 4096.0), raw[1]));
            let neighbor = (1..=4096)
                .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
                .unwrap();
            raw.insert(1, on_curve(f64::from(neighbor) / 4096.0 / 4.0));
        }
    }
    let after = join(&raw);
    let clamp = if entry {
        input.clamps[0].unwrap()
    } else {
        scale(input.clamps[1].unwrap(), -1.0)
    };
    let terminal_chord = unit(sub(quantized(raw[1]), quantized(raw[0]))).unwrap();
    assert!(angle_rad(terminal_chord, clamp).to_degrees() <= 0.95);
    if !entry {
        raw.reverse();
    }
    assert_eq!(
        [raw[0], *raw.last().unwrap()].map(|p| p.map(f64::to_bits)),
        endpoints
    );
    let mut sink = EmissionSink::new(raw[0]);
    for &point in &raw[1..] {
        sink.push(point).expect("canonical chord length and turn");
    }
    let program =
        re::RoadEditingCurveProgram::try_new(point3(raw[0]).unwrap(), sink.segments).unwrap();
    let absolute = quality::polyline_fit(
        &program_points(&program),
        &input.points,
        &mut Budget::default(),
    )
    .unwrap();
    let previous_absolute = quality::polyline_fit(
        &program_points(original),
        &input.points,
        &mut Budget::default(),
    )
    .unwrap();
    assert!(absolute.within(previous_absolute));
    Witness {
        program,
        join_degrees: [before, after],
        absolute,
    }
}
