use super::*;

fn budget() -> SearchBudget {
    SearchBudget {
        partitions: Units(32_768),
        sampling: Units(32_000_000),
        fit: Units(32_000_000),
    }
}

#[test]
fn both_direction_meshes_refine_chord_lengths_without_moving_welds() {
    let source = [[0., 0., 0.], [8., 0., 0.], [14., 0., 3.], [17., 0., 9.]];
    let clamps = [unit([5., 0., -1.]), Some([0., 0., 1.])];
    let displacement = sub(source[3], source[0]);
    for directions in [Directions::Source, Directions::EndpointSweep] {
        let mut edge = budget();
        let mut window = Window::new(&mut edge);
        let p = Parameters {
            directions,
            step_degrees: 1.73,
            minimum_chord_m: 0.1016,
            clamp_allowance_degrees: 0.,
            intermediate_weight: 1.,
            refit_steps: 0,
            search_window_stopped: None,
        };
        let mut chords = chords(&source, clamps, p, &mut window).unwrap().unwrap();
        // 在第二条弦的初始分配中加入已知偏差，闭合后检验长度修正能重新贴近来源。
        chords[1].target_length += 1.;
        let lengths = chord_lengths::project(
            &chords,
            p.minimum_chord_m,
            p.intermediate_weight,
            displacement,
            chord_lengths::ITERATIONS,
            &mut |n| window.charge(Resource::Sampling, 2 * n + 8),
        )
        .unwrap()
        .unwrap();
        let initial = path(&source, &chords, &lengths, &mut window).unwrap();
        // 初始几何的正反向峰值定为 1，保留足够的误差用于检验后续长度修正。
        let fit = |limit| quality::Fit {
            curve_to_source_estimate_m: limit,
            source_to_curve_estimate_m: limit,
        };
        let (initial_error, _) = score(&initial, &source, fit(1.), &mut window).unwrap();
        let mut search = Search {
            source: &source,
            clamps,
            displacement,
            fit: fit(initial_error),
            best: Vec::new(),
        };
        search.refine(&chords, lengths, p, &mut window).unwrap();
        let improved = search
            .best
            .iter()
            .find(|r| r.parameters.refit_steps > 0 && r.score < 0.9)
            .expect("固定端向下的来源误差应至少减少十分之一");
        assert_eq!(improved.points.first(), source.first());
        assert_eq!(improved.points.last(), source.last());
        assert!(canonical_chords(&improved.points, clamps));
        assert!(improved.points.len() <= MAX_PIECES as usize + 1);
    }
}

#[test]
fn construction_and_duplicate_comparison_charge_before_visiting_points() {
    let source = [[0., 0., 0.], [1., 0., 0.]];
    let chords = [Chord {
        axis: [1., 0., 0.],
        target_length: 1.,
        source_bearing: true,
    }];
    let p = Parameters {
        directions: Directions::Source,
        step_degrees: 1.73,
        minimum_chord_m: 0.1016,
        clamp_allowance_degrees: 0.,
        intermediate_weight: 1.,
        refit_steps: 0,
        search_window_stopped: None,
    };
    let mut edge = budget();
    let mut window = Window::new(&mut edge);
    // 两点构造、首次审核和重复比较各用两次采样。
    window.remaining[1] = 6;
    let points = path(&source, &chords, &[1.], &mut window).unwrap();
    let mut search = Search {
        source: &source,
        clamps: [None, None],
        displacement: source[1],
        fit: quality::Fit {
            curve_to_source_estimate_m: 0.,
            source_to_curve_estimate_m: 0.,
        },
        best: vec![],
    };
    search.retain(points.clone(), 0., p, &mut window).unwrap();
    search.retain(points.clone(), 0., p, &mut window).unwrap();
    assert_eq!(window.remaining[1], 0);
    assert_eq!(search.best.len(), 1);
    assert_eq!(window.stopped, None);
    assert!(search.retain(points, 0., p, &mut window).is_none());
    assert_eq!(window.stopped, Some(Resource::Sampling));
    assert!(path(&source, &chords, &[1.], &mut window).is_none());
}

#[test]
fn exhaustion_reserves_the_final_review_and_reports_the_search_domain() {
    let mut edge = SearchBudget {
        partitions: Units(10),
        sampling: Units(100),
        fit: Units(70),
    };
    let mut window = Window::new(&mut edge);
    assert!(window.charge(Resource::Sampling, 75).is_some());
    assert!(window.charge(Resource::SourceFit, 35).is_some());
    assert!(window.charge(Resource::SourceFit, 1).is_none());
    assert_eq!(window.stopped, Some(Resource::SourceFit));
    assert_eq!(
        [edge.partitions.0, edge.sampling.0, edge.fit.0],
        [10, 25, 35]
    );
}
