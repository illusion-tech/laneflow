use super::*;
use crate::{
    convert::arrival::Arrivals,
    output::{
        emit,
        model::{Centerline, TrafficPackage},
    },
};

/// 车道起点只有 0.45 m 的短弦，紧接着就是折点：放不下常规倒圆。外部车道的端部不设钳制。
fn bearing_example(first_turn: f64, last_turn: f64) -> (SpatialEdge, [Option<Vec3>; 2]) {
    let heading = |d: f64| [libm::cos(d.to_radians()), 0., libm::sin(d.to_radians())];
    let mut position = [0.; 3];
    let mut points = vec![position];
    for (meters, degrees) in [(0.31, 0.), (3., first_turn), (5., last_turn)] {
        position = add(position, scale(heading(degrees), meters));
        points.push(position);
    }
    (
        SpatialEdge {
            traffic_edge_id: "synthetic bearing test".into(),
            centerline: Centerline { points },
            source_end_before_weld: None,
        },
        [None, None],
    )
}

#[test]
fn source_bearing_mesh_closes_an_s_bend_and_preserves_the_reference() {
    let (edge, clamps) = bearing_example(12., 24.);
    assert!(base_rule(&edge).is_err());
    let pool = candidates(&edge, clamps, |_| true).unwrap();
    assert!(pool.stopped.is_none());
    assert!(!pool.candidates.is_empty());
    let mut last_error = 0.;
    for candidate in pool.candidates {
        let observation = candidate.observation;
        assert!(matches!(
            observation.method,
            Some(RecoveryMethod::ExternalBearingMesh(_))
        ));
        assert!(
            observation
                .authored_fit_m
                .unwrap()
                .within(observation.reference_fit_m)
        );
        assert!(
            observation
                .candidate_fit_m
                .within(observation.reference_fit_m)
        );
        let points = line_points(&candidate.repaired.program).unwrap();
        assert_eq!(points.first(), edge.centerline.points.first());
        assert_eq!(points.last(), edge.centerline.points.last());
        assert_eq!(
            shapes::verify(&points, clamps[0], clamps[1], &mut Budget::default()),
            Some(true)
        );
        let error = station::error(&points, &edge.centerline.points, &mut Budget::default())
            .unwrap()
            .unwrap();
        assert!((last_error..=0.05).contains(&error));
        last_error = error;
    }
    assert!(
        candidates(&edge, clamps, |_| false)
            .unwrap()
            .candidates
            .is_empty()
    );
}

#[test]
fn boundary_compensation_recovers_station_fit_and_preserves_endpoint_clamps() {
    let heading = |d: f64| [libm::cos(d.to_radians()), 0., libm::sin(d.to_radians())];
    let points = vec![[0., 0., 0.], [0.74, 0., -2.32], [3.50, 0., -6.01]];
    let clamps = [Some(heading(-65.18)), Some(heading(-55.16))];
    let edge = SpatialEdge {
        traffic_edge_id: "synthetic clamped bend".into(),
        centerline: Centerline { points },
        source_end_before_weld: None,
    };
    let source = &edge.centerline.points;
    let pool = candidates(&edge, clamps, |_| true).unwrap();
    assert!(!pool.candidates.is_empty());
    assert!(pool.stopped.is_none());
    for candidate in pool.candidates {
        let Some(RecoveryMethod::ExternalBearingMesh(parameters)) = candidate.observation.method
        else {
            panic!("expected a compensated bearing mesh");
        };
        assert_eq!(parameters.boundary_compensation_factor, Some(0.2));
        let points = line_points(&candidate.repaired.program).unwrap();
        assert_eq!(
            (points.first(), points.last()),
            (source.first(), source.last())
        );
        assert_eq!(
            shapes::verify(&points, clamps[0], clamps[1], &mut Budget::default()),
            Some(true)
        );
        let error = station::error(&points, source, &mut Budget::default())
            .unwrap()
            .unwrap();
        assert!(error <= 0.05);
    }
}

#[test]
fn boundary_compensation_requires_two_forward_source_spans_and_a_heading_difference() {
    let points = [[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]];
    let x = [1., 0., 0.];
    for (p, clamps) in [
        (&points[..2], [Some([0., 0., 1.]), None]),
        (&points[..], [Some([-1., 0., 0.]), None]),
        (&points[..], [Some([0., 0., 1.]), None]),
        (&points[..], [Some(x), Some(x)]),
        (&points[..], [None, None]),
    ] {
        let mut budget = Budget::default();
        let out = bearing_mesh::proposals(p, clamps, p, Some(0.5), &mut budget).unwrap();
        assert!(out.is_empty() && budget.stopped.is_none());
    }
}

#[test]
fn source_bearing_mesh_rejects_the_same_lengths_with_unqualified_turns() {
    // 转角 8° 和 4°：方位网格没有候选，合格的候选来自别的方法。
    let (edge, clamps) = bearing_example(8., 12.);
    assert!(base_rule(&edge).is_err());
    let pool = candidates(&edge, clamps, |_| true).unwrap();
    assert!(!pool.candidates.is_empty());
    assert!(pool.candidates.iter().all(|candidate| !matches!(
        candidate.observation.method,
        Some(RecoveryMethod::ExternalBearingMesh(_))
    )));
    // 转角 12° 和 4°：所有方法都没有候选。
    let (edge, clamps) = bearing_example(12., 16.);
    assert!(base_rule(&edge).is_err());
    assert!(
        candidates(&edge, clamps, |_| true)
            .unwrap()
            .candidates
            .is_empty()
    );
    let mut budget = Budget::default();
    budget
        .take(Resource::Sampling, Resource::Sampling.limit() - 1)
        .unwrap();
    assert!(
        bearing_mesh::proposals(
            &edge.centerline.points,
            clamps,
            &edge.centerline.points,
            None,
            &mut budget
        )
        .is_none()
    );
    assert_eq!(
        budget.stopped.unwrap().cause(),
        (stage::BEARING_MESH, Resource::Sampling)
    );
}

fn base_rule(edge: &SpatialEdge) -> Result<RepairedCurve> {
    repair_curve(
        &edge.centerline.points,
        Corners::Rounded,
        None,
        None,
        None,
        None,
    )
}

/// 两个约 10° 的折点，第二个折点后只剩 0.62 m 的端弦。基础规则把回切用到端弦只剩
/// 一小段后可以直接发射这条车道；这里用它核对固定半径倒圆候选本身。
fn stub_road(y: f64) -> SpatialEdge {
    SpatialEdge {
        traffic_edge_id: "example".into(),
        centerline: Centerline {
            points: vec![
                [3915.88, y, 1564.21],
                [3923.56, y, 1569.50],
                [3931.43, y, 1577.29],
                [3931.79, y, 1577.80],
            ],
        },
        source_end_before_weld: None,
    }
}

fn road(y: f64) -> (SpatialEdge, [Option<Vec3>; 2]) {
    let points = vec![
        [-403.68, y, 1225.67],
        [-412.03, y, 1244.66],
        [-420.81, y, 1272.72],
        [-420.81, y, 1274.99],
    ];
    (
        SpatialEdge {
            traffic_edge_id: "example".into(),
            centerline: Centerline { points },
            source_end_before_weld: None,
        },
        [
            Some([-0.39327161562407614, 0., 0.9194223383975555]),
            Some([0.002447530454750493, 0., 0.999997004792851]),
        ],
    )
}

#[test]
fn fillet_keeps_fixed_endpoints_source_fit_and_stations() {
    let edge = stub_road(0.);
    let clamps = [None, None];
    let pool = candidates(&edge, clamps, |_| true).unwrap();
    assert_eq!(pool.candidates.len(), 3);
    assert!(pool.stopped.is_none());
    let best = &pool.candidates[0];
    let points = line_points(&best.repaired.program).unwrap();
    assert_eq!(points.len(), 16);
    assert_eq!(points.first(), edge.centerline.points.first());
    assert_eq!(points.last(), edge.centerline.points.last());
    let o = &best.observation;
    let Some(RecoveryMethod::ExternalFillet(fillet)) = o.method.as_ref() else {
        panic!("expected an external fillet");
    };
    let fields = serde_json::to_value(fillet).unwrap();
    assert!(fields.get("radiusM").is_some());
    assert!(fields.get("stepDegrees").is_none());
    assert!(o.authored_fit_m.unwrap().within(o.reference_fit_m));
    assert!(o.candidate_fit_m.within(o.reference_fit_m));
    assert!((o.canonical_arc_m - 21.0202304571867).abs() < 1e-9);
    assert!(
        candidates(&edge, clamps, |_| false)
            .unwrap()
            .candidates
            .is_empty()
    );
    let elevated = stub_road(120.);
    assert!(
        candidates(&elevated, clamps, |_| true)
            .unwrap()
            .candidates
            .iter()
            .any(|c| line_points(&c.repaired.program)
                .unwrap()
                .iter()
                .all(|p| p[1] == 120.))
    );
    assert!(
        candidates(&edge, [Some([0., 1., 0.]), clamps[1]], |_| true)
            .unwrap()
            .candidates
            .is_empty()
    );
}

/// 候选池里不需要调整的一项。
fn entry(seed: Candidate) -> Entry {
    Entry {
        settled: Some(seed.clone()),
        seed,
    }
}

#[test]
fn compact_arrival_replaces_only_qualified_fillet_slots() {
    let (edge, clamps) = road(0.);
    let original = candidates(&edge, clamps, |_| true).unwrap().candidates;
    let fraction = 20.73 / 52.42;
    let run = |admit| {
        let mut budget = Budget::default();
        let mode = corners::SearchMode::with_arrivals(std::iter::once(fraction), &mut budget);
        let mut pool: Vec<_> = original.iter().cloned().map(entry).collect();
        let placement = if admit {
            Placement::ANYWHERE
        } else {
            Placement::NOWHERE
        };
        corners::fill(
            &edge,
            clamps,
            &edge.centerline.points,
            &mut budget,
            &mut pool,
            (placement, GeometryDirectionProfile::Compact5Deg),
            mode,
        );
        assert_eq!(pool.len(), original.len());
        finish(pool)
    };
    let kept = run(false);
    for (before, after) in original.iter().zip(&kept) {
        assert_eq!(before.observation, after.observation);
        assert_eq!(before.repaired.program, after.repaired.program);
    }
    let adjusted = run(true);
    let Some(RecoveryMethod::ExternalFillet(fillet)) = adjusted[0].observation.method else {
        panic!("expected original fillet parameters");
    };
    assert!(fillet.arrival_adjustment.is_some());
    assert!(
        adjusted[0]
            .observation
            .candidate_fit_m
            .within(adjusted[0].observation.reference_fit_m)
    );
}

#[test]
fn arrival_adjustment_keeps_a_clear_pool_and_stops_before_unfunded_work() {
    let (edge, clamps) = road(0.);
    let pool = candidates(&edge, clamps, |_| true).unwrap().candidates;
    let pool: Vec<_> = pool.into_iter().map(entry).collect();
    let mut budget = Budget::default();
    let try_cut = |fraction, budget: &mut Budget| {
        adjust_arrivals(
            &pool,
            &edge.centerline.points,
            clamps,
            &[fraction],
            (Placement::ANYWHERE, GeometryDirectionProfile::Compact5Deg),
            budget,
        )
    };
    assert!(try_cut(0.25, &mut budget).is_none());
    assert!(budget.reported_stop().is_none());
    let mut exhausted = Budget::default();
    exhausted
        .take(Resource::Attempts, Resource::Attempts.limit())
        .unwrap();
    assert!(try_cut(20.73 / 52.42, &mut exhausted).is_none());
    assert_eq!(
        exhausted.reported_stop().unwrap().cause(),
        (stage::KNOT_ADJUSTMENT, Resource::Attempts)
    );
}

#[test]
fn arrival_adjustment_skips_a_removal_only_legal_after_quantization() {
    let points = vec![
        [0., 0., 5000.00021],
        [0.10958841508253281, 0., 5000.00971680176],
        [0.3269050195704212, 0., 5000.043973091896],
        [0.5428498015009866, 0., 5000.086018914007],
        [4.440988604377982, 0., 5000.982965887637],
        [8.179854780638866, 0., 5001.981855128751],
    ];
    let cuts = [0.300 / 8.42];
    let direction = GeometryDirectionProfile::Compact5Deg;
    let legal = |pts: &[Vec3]| {
        pts.windows(3)
            .all(|w| re::accepts_line_join(direction, sub(w[1], w[0]), sub(w[2], w[1])))
    };
    let adjust = |action| knot::adjust(&points, &cuts, action, 1, |_, _| Some(())).unwrap();
    let (removed, _) = adjust(knot::Action::Remove);
    assert!(!legal(&removed));
    assert!(legal(
        &removed
            .iter()
            .copied()
            .map(shapes::quant)
            .collect::<Vec<_>>()
    ));
    let (aligned, edits) = adjust(knot::Action::AlignKnot);
    assert!(legal(&aligned));

    let mut budget = Budget::default();
    let clamps = [
        unit(sub(points[1], points[0])),
        unit(sub(points[5], points[4])),
    ];
    let reference = reference(&points, clamps, &mut budget).unwrap();
    let mut seed = qualify(
        &search::Shape {
            points: points.clone(),
            method: RecoveryMethod::ExternalArrival { seed: 0 },
            station_error_m: 0.,
        },
        &points,
        clamps,
        &reference,
        &mut budget,
        (Placement::ANYWHERE, direction),
        (direction, None),
    )
    .unwrap();
    // 这里只考察动作的取舍。来源取候选折线自身时基准曲线与它相差不到 2 mm，
    // 任何移动折点的调整都会被拟合比较拒绝，所以给种子记一个 5 cm 的基准偏差。
    seed.seed.observation.reference_fit_m = quality::Fit {
        curve_to_source_estimate_m: 0.05,
        source_to_curve_estimate_m: 0.05,
    };
    let placed = (Placement::ANYWHERE, direction);
    let candidate = adjust_arrivals(&[seed], &points, clamps, &cuts, placed, &mut budget).unwrap();
    assert_eq!(candidate.observation.arrival_knot_edits, edits);
    assert_eq!(line_points(&candidate.repaired.program).unwrap(), aligned);
}

fn arrival_lane(positions: &[u32]) -> (TrafficPackage, Arrivals) {
    use crate::{
        convert::{
            arrival::DestinationRoad, topology::convert_network_topology_with_tll_and_profiles,
        },
        sumo::parse_sumo_network_xml,
    };

    let net = parse_sumo_network_xml(
        r#"<net>
        <location netOffset="0,0" convBoundary="-10,-10,10,10"/>
        <edge id="R" from="A" to="B"><lane id="R_0" index="0" speed="3"
            length="8.192" shape="0,0 8.192,0"/></edge>
        <junction id="A" type="dead_end" incLanes="" intLanes=""/>
        <junction id="B" type="dead_end" incLanes="R_0" intLanes=""/>
        </net>"#,
    )
    .unwrap();
    let (result, obs) = emit::observe::capture(|| {
        convert_network_topology_with_tll_and_profiles(
            &net,
            &[],
            &[],
            &Default::default(),
            ReportSource::unverified_unknown(),
        )
    });
    result.unwrap();
    let traffic = obs.traffic.unwrap();
    let lane = &traffic.lane_graph.edges[0];
    let mut arrivals = Arrivals::default();
    arrivals.roads.insert(
        lane.road.clone().unwrap(),
        DestinationRoad {
            reference_lane: "R_0".into(),
            length_mm: 8192,
            vehicles_at: positions
                .iter()
                .map(|&mm| (mm, vec![mm.to_string()]))
                .collect(),
        },
    );
    (traffic, arrivals)
}

fn compile_lane(
    traffic: &TrafficPackage,
    arrivals: &Arrivals,
    points: Vec<Vec3>,
) -> crate::Result<(emit::TopologyArtifacts, emit::LaneCuts)> {
    use crate::{output::model::SpatialPackage, sumo::LUST_FRAME_ID};
    let spatial = SpatialPackage {
        format_version: "1",
        frame_id: LUST_FRAME_ID.into(),
        edges: vec![SpatialEdge {
            traffic_edge_id: traffic.lane_graph.edges[0].id.clone(),
            centerline: Centerline { points },
            source_end_before_weld: None,
        }],
    };
    emit::compile_with_arrivals(
        traffic,
        &spatial,
        &Default::default(),
        arrivals,
        false,
        GeometryDirectionProfile::Compact5Deg,
        None,
    )
}

#[test]
fn arrival_adjustment_skips_a_removal_that_quantizes_to_a_short_fragment() {
    let positions = [400, 4096];
    let (traffic, arrivals) = arrival_lane(&positions);
    let lane = &traffic.lane_graph.edges[0];
    let cuts = positions.map(|mm| f64::from(mm) / 1000. / lane.length);
    let direction = GeometryDirectionProfile::Compact5Deg;
    let compile = |points| compile_lane(&traffic, &arrivals, points);

    // 删除第二个折点后，400 mm 切口与前一折点相隔 100.784 mm。
    // 大坐标下两端取整使这条弦缩至 99.805 mm。
    let length = 1696. / 1024.;
    let a = cuts[0] * length - 1321. / 65536.;
    let d = 45. / 2048.;
    let points =
        [0., a, a + d, a + 2. * d, 0.625, length].map(|x| [10000. + 3. * x, 0., 10000. + 4. * x]);
    let adjust = |action| knot::adjust(&points, &cuts, action, 1, |_, _| Some(())).unwrap();
    let (removed, _) = adjust(knot::Action::Remove);
    assert!(matches!(
        knot::clearance(&removed, &cuts),
        knot::Clearance::Short(..)
    ));
    let (aligned, edits) = adjust(knot::Action::AlignRun);
    let mut budget = Budget::default();
    let clamps = [None, unit([3.09, 0., 4.])];
    let source = SpatialEdge {
        traffic_edge_id: lane.id.clone(),
        centerline: Centerline {
            points: points.to_vec(),
        },
        source_end_before_weld: None,
    };
    let locate = |c: &RepairedCurve| {
        emit::observe::accepts_arrival_mapping(&source, &c.program).then(Vec::new)
    };
    let placement = Placement {
        locate: &locate,
        ..Placement::ANYWHERE
    };
    let placed = (placement, GeometryDirectionProfile::Compact5Deg);
    assert!(matches!(
        knot::clearance(&aligned, &cuts),
        knot::Clearance::Clear
    ));
    let reference = reference(&points, clamps, &mut budget).unwrap();
    let mut qualify_seed = |path| {
        qualify(
            &search::Shape {
                points: path,
                method: RecoveryMethod::ExternalArrival { seed: 0 },
                station_error_m: 0.,
            },
            &points,
            clamps,
            &reference,
            &mut budget,
            placed,
            (direction, None),
        )
        .unwrap()
    };
    // 仅检查整条未切分折线时，删点和初始种子都会通过。
    assert!(!knot::blocked(&removed, &cuts));
    assert!(knot::adjust(&removed, &cuts, knot::Action::Remove, 2, |_, _| Some(())).is_none());
    let short = qualify_seed(removed);
    let seed = qualify_seed(points.to_vec());
    let candidate = adjust_arrivals(&[seed], &points, clamps, &cuts, placed, &mut budget).unwrap();
    assert_eq!(candidate.observation.arrival_knot_edits, edits);
    let selected = line_points(&candidate.repaired.program).unwrap();
    assert_eq!(selected, aligned);
    let (artifact, mapped) = compile(selected).unwrap();
    assert_eq!(
        mapped
            .lane(&lane.id)
            .iter()
            .map(|c| c.position_mm)
            .collect::<Vec<_>>(),
        positions
    );
    use crate::convert::routes::compiled::{checked_revision_with_spatial, edge_ordinal};
    let revision = checked_revision_with_spatial(
        &artifact.network_lfca,
        laneflow_static_network::SpatialBuildOption::RetainAvailable,
    )
    .unwrap();
    let edge = edge_ordinal(&revision, &mapped.lane(&lane.id)[0].key).unwrap();
    let pose = revision.spatial().unwrap().lane_pose().unwrap();
    let geometry = pose.lane_geometry(edge).unwrap();
    let [before, at] = geometry.points().last_chunk::<2>().unwrap();
    let distance = hypot_rte_f32(at.x - before.x, at.z - before.z);
    assert!((distance - 0.109571).abs() < 1e-6);
    // 未修改种子本身也可能遇到同一类量化短弦。
    let from_short =
        adjust_arrivals(&[short], &points, clamps, &cuts, placed, &mut budget).unwrap();
    compile(line_points(&from_short.repaired.program).unwrap()).unwrap();
}

#[test]
fn arrival_adjustment_relocates_quantized_short_fragments_after_each_edit() {
    let positions = [
        256, 512, 1024, 1536, 2048, 2560, 3072, 3584, 4096, 4608, 5120, 5632, 6144, 6656, 7168,
        7680, 7936,
    ];
    let (traffic, arrivals) = arrival_lane(&positions);
    let lane = &traffic.lane_graph.edges[0];
    let cuts = positions.map(|mm| f64::from(mm) / 1000. / lane.length);
    let compile = |points| compile_lane(&traffic, &arrivals, points);

    // 512 和 4608 mm 的切口各距前一折点 100.784 mm，量化后都只剩 99.805 mm。
    let length = 1696. / 1024.;
    let a = cuts[1] * length - 1321. / 65536.;
    let points = [0., a, a + length / 2., length].map(|x| {
        let x = x - length * 112. / 8192.;
        [10000. + 3. * x, 0., 10000. + 4. * x]
    });
    let mut partial = points.to_vec();
    for u in [cuts[1], cuts[9]] {
        assert!(!knot::blocked(&partial, &cuts));
        assert!(matches!(knot::clearance(&partial, &cuts), knot::Clearance::Short(v, 1) if v == u));
        partial.remove(1);
    }

    let source = SpatialEdge {
        traffic_edge_id: lane.id.clone(),
        centerline: Centerline {
            points: vec![points[0], points[3]],
        },
        source_end_before_weld: None,
    };
    let locate = |c: &RepairedCurve| {
        emit::observe::accepts_arrival_mapping(&source, &c.program).then(Vec::new)
    };
    let placement = Placement {
        locate: &locate,
        ..Placement::ANYWHERE
    };
    let placed = (placement, GeometryDirectionProfile::Compact5Deg);
    let clamps = [None, unit([3.09, 0., 4.])];
    let mut budget = Budget::default();
    let original = &source.centerline.points;
    let reference = reference(original, clamps, &mut budget).unwrap();
    let seed = qualify(
        &search::Shape {
            points: points.to_vec(),
            method: RecoveryMethod::ExternalArrival { seed: 0 },
            station_error_m: 0.,
        },
        original,
        clamps,
        &reference,
        &mut budget,
        placed,
        (GeometryDirectionProfile::Compact5Deg, None),
    )
    .unwrap();
    let candidate = adjust_arrivals(&[seed], original, clamps, &cuts, placed, &mut budget).unwrap();
    assert_eq!(candidate.observation.arrival_knot_edits.len(), 2);
    let selected = line_points(&candidate.repaired.program).unwrap();
    assert_eq!(selected, partial);
    let (artifact, mapped) = compile(selected).unwrap();
    assert_eq!(
        mapped
            .lane(&lane.id)
            .iter()
            .map(|c| c.position_mm)
            .collect::<Vec<_>>(),
        positions
    );
    crate::convert::routes::compiled::checked_revision_with_spatial(
        &artifact.network_lfca,
        laneflow_static_network::SpatialBuildOption::RetainAvailable,
    )
    .unwrap();
}

#[test]
fn exhausted_fit_retains_only_the_fully_checked_prefix() {
    let edge = stub_road(0.);
    let clamps = [None, None];
    let mut budget = Budget::default();
    budget
        .take(Resource::Distance, Resource::Distance.limit() - 500_000)
        .unwrap();
    let mut pool = vec![];
    fill(
        &edge,
        clamps,
        &search::station_source(&edge).unwrap(),
        &mut budget,
        &mut pool,
        (Placement::ANYWHERE, GeometryDirectionProfile::Balanced2Deg),
    );
    assert_eq!(pool.len(), 1);
    let stopped = budget.stopped.unwrap();
    assert_eq!(stopped.cause().1, Resource::Distance);
    assert!(budget.take(Resource::Sampling, 1).is_none());
}

#[test]
fn indexed_fit_matches_exhaustive_bidirectional_distance() {
    let source = [[0., 0., 0.], [10., 0., 2.], [12., 0., 9.]];
    let controls = line_controls(&[[0., 0., 0.], [4., 0., 1.], [8., 0., 2.], [11., 0., 8.]]);
    assert_eq!(
        fit::indexed_fit(&controls, &source, &mut Budget::default()),
        quality::fit(&controls, &source, &mut Units(u64::MAX))
    );
}

#[test]
fn settling_stops_at_the_allowance_and_keeps_the_candidates_already_checked() {
    let edge = SpatialEdge {
        traffic_edge_id: "example".into(),
        centerline: Centerline {
            points: vec![[0., 0., 0.], [20., 0., 0.], [40., 0., 4.]],
        },
        source_end_before_weld: None,
    };
    let declared = search::station_source(&edge).unwrap();
    // 四个候选的切点都紧邻折点，各须移动折点并重新核验。
    let moves = std::cell::Cell::new(0);
    let cut = || Some(vec![19.575]);
    let placement = Placement {
        locate: &|_| cut(),
        stations: &|_| {
            moves.set(moves.get() + 1);
            cut()
        },
    };
    let placed = (placement, GeometryDirectionProfile::Balanced2Deg);
    // 采样只剩 `left` 时的候选池、停止原因和用掉的采样。
    let run = |left: usize| {
        let mut budget = Budget::default();
        let sampling = Resource::Sampling;
        budget.take(sampling, sampling.limit() - left).unwrap();
        let mut pool = Vec::new();
        fill(&edge, [None; 2], &declared, &mut budget, &mut pool, placed);
        let used = left - budget.remaining(sampling);
        (pool, budget.stopped.map(|stop| stop.cause()), used)
    };
    let points = |candidate: &Candidate| line_points(&candidate.repaired.program).unwrap();
    let (full, stop, mut left) = run(Resource::Sampling.limit());
    assert_eq!((full.len(), stop), (4, None));
    assert!(moves.get() >= full.len());
    let full: Vec<_> = finish(full).iter().map(points).collect();
    assert_eq!(full.len(), 4);

    // 依次停在每一次扣费之前，直到一个候选也没有。核验完的候选全部留下，正在定稿的
    // 那一个不入选。
    let mut kept = full.len();
    let mut interrupted = 0;
    while kept > 0 {
        let (pool, stop, used) = run(left - 1);
        let (_, resource) = stop.unwrap();
        assert_eq!(resource, Resource::Sampling);
        let settling = pool.last().is_some_and(|entry| entry.settled.is_none());
        let seeds = pool.len();
        let pool = finish(pool);
        assert_eq!(seeds, pool.len() + usize::from(settling));
        assert!(pool.len() == kept || pool.len() + 1 == kept);
        assert!(
            pool.iter()
                .map(points)
                .eq(full[..pool.len()].iter().cloned())
        );
        interrupted += usize::from(settling);
        (kept, left) = (pool.len(), used);
    }
    assert!(interrupted > full.len());
}

/// 沿 x 轴的直道。
fn straight(stops: &[f64]) -> SpatialEdge {
    SpatialEdge {
        traffic_edge_id: "straight".into(),
        centerline: Centerline {
            points: stops.iter().map(|&x| [x, 0., 0.]).collect(),
        },
        source_end_before_weld: None,
    }
}

fn stops(candidate: &Candidate) -> Vec<f64> {
    let points = line_points(&candidate.repaired.program).unwrap();
    points.iter().map(|p| p[0]).collect()
}

/// 直道上折点为 `points` 的候选，到达切点在 `cut` 米，采样只剩 `left`。
fn settled_on(points: &[f64], cut: f64, left: usize) -> (Option<Vec<f64>>, Option<BudgetStop>) {
    let length = points[points.len() - 1];
    let source = straight(&[0., length]).centerline.points;
    let direction = GeometryDirectionProfile::Compact5Deg;
    let placement = Placement {
        locate: &|_| Some(Vec::new()),
        stations: &|_| Some(vec![cut]),
    };
    let clamps = [None; 2];
    let shape = search::Shape {
        points: straight(points).centerline.points,
        method: RecoveryMethod::ExternalArrival { seed: 0 },
        station_error_m: 0.,
    };
    let mut budget = Budget::default();
    let reference = reference(&source, clamps, &mut budget).unwrap();
    let placed = (placement, direction);
    let seed = qualify(
        &shape,
        &source,
        clamps,
        &reference,
        &mut budget,
        placed,
        (direction, None),
    );
    let seed = seed.unwrap().seed;
    let spare = budget.remaining(Resource::Sampling) - left;
    budget.take(Resource::Sampling, spare).unwrap();
    let settled = settle(
        &seed,
        vec![cut],
        &source,
        clamps,
        direction,
        placement,
        &mut budget,
    );
    (settled.as_ref().map(stops), budget.stopped)
}

#[test]
fn an_unaffordable_move_keeps_a_candidate_whose_own_cut_is_clear() {
    const ENOUGH: usize = 10_000;
    // 切点离前一折点 101 mm：要移动折点，但原切点切出的线段也长于 100 mm。
    let line = [0., 5.050, 20.];
    let (moved, stop) = settled_on(&line, 5.151, ENOUGH);
    assert_eq!(moved.unwrap(), [0., 5.151, 20.]);
    assert!(stop.is_none());
    let (kept, stop) = settled_on(&line, 5.151, 0);
    assert_eq!(kept.unwrap(), line);
    assert_eq!(
        stop.unwrap().cause(),
        (stage::STATION_MAPPING, Resource::Sampling)
    );
    // 相距 99 mm 时原切点不合格，额度不足以移动就不入选。
    assert!(settled_on(&line, 5.149, ENOUGH).0.is_some());
    assert!(settled_on(&line, 5.149, 0).0.is_none());
}

#[test]
fn short_edge_candidates_pay_for_their_first_station_mapping() {
    let edge = straight(&[0., 0.093_75, 0.187_5, 0.375, 0.75, 1.5, 3.]);
    let source = &edge.centerline.points;
    let costs = std::cell::RefCell::new(Vec::new());
    let placement = Placement {
        locate: &|curve| {
            let points = curve.program.segments().len() + 1;
            costs
                .borrow_mut()
                .push(mapping_samples(points + source.len()));
            Some(vec![0.75])
        },
        stations: &|_| unreachable!("no knot lies beside the cut"),
    };
    let placed = (placement, GeometryDirectionProfile::Compact5Deg);
    let run = |left: usize| {
        let mut budget = Budget::default();
        let sampling = Resource::Sampling;
        budget.take(sampling, sampling.limit() - left).unwrap();
        let entries = short_entries(source, [None; 2], placed, &mut budget).unwrap();
        (finish(entries), left - budget.remaining(sampling))
    };
    let (found, used) = run(Resource::Sampling.limit());
    let costs = costs.take();
    assert!(!found.is_empty());
    assert_eq!(used, costs.iter().sum::<usize>());
    // 不够第一次映射时不执行。
    let (none, used) = run(costs[0] - 1);
    assert_eq!((none.len(), used), (0, 0));
}

#[test]
fn an_adjustment_that_cannot_settle_yields_to_the_next_one() {
    let edge = straight(&[0., 8.]);
    let source = &edge.centerline.points;
    let direction = GeometryDirectionProfile::Compact5Deg;
    let clamps = [None; 2];
    let mut budget = Budget::default();
    let reference = reference(source, clamps, &mut budget).unwrap();
    let shape = search::Shape {
        points: straight(&[0., 3.94, 4.041, 4.142, 8.]).centerline.points,
        method: RecoveryMethod::ExternalArrival { seed: 0 },
        station_error_m: 0.,
    };
    let anywhere = (Placement::ANYWHERE, direction);
    let seed = qualify(
        &shape,
        source,
        clamps,
        &reference,
        &mut budget,
        anywhere,
        (direction, None),
    );
    let pool = [seed.unwrap()];
    // 前 `failing` 次调整后的切点离车道起点 50 mm，不能定稿。
    let adjusted = |failing: usize| {
        let calls = std::cell::Cell::new(0);
        let placement = Placement {
            locate: &|_| {
                calls.set(calls.get() + 1);
                Some(if calls.get() > failing {
                    Vec::new()
                } else {
                    vec![0.05]
                })
            },
            stations: &|_| Some(vec![0.05]),
        };
        let placed = (placement, direction);
        let mut budget = Budget::default();
        let found = adjust_arrivals(&pool, source, clamps, &[0.5], placed, &mut budget);
        (found.as_ref().map(stops), calls.get())
    };
    let (first, calls) = adjusted(0);
    assert_eq!(calls, 1);
    let (second, calls) = adjusted(1);
    assert_eq!(calls, 2);
    assert!(first.is_some() && second.is_some() && first != second);
    assert!(adjusted(usize::MAX).0.is_none());
}

#[test]
fn each_direction_profile_reviews_its_own_eight_corner_programs() {
    // 先转 8°、3 m 后再转 10°。两个方向档的折角搜索各提出八个点列。
    let after = |from: Vec3, degrees: f64, meters: f64| {
        let (z, x) = libm::sincos(degrees.to_radians());
        [from[0] + meters * x, 0., from[2] + meters * z]
    };
    let first = [8., 0., 0.];
    let second = after(first, 8., 3.);
    let edge = SpatialEdge {
        traffic_edge_id: "two corners".into(),
        centerline: Centerline {
            points: vec![[0.; 3], first, second, after(second, 18., 8.)],
        },
        source_end_before_weld: None,
    };
    // 每个转角都不到 2° 的点列来自 5° 档之前的构造，最后八个是 2° 档的折角搜索。
    let fine = |curve: &RepairedCurve| {
        let points = line_points(&curve.program).unwrap();
        let chords: Vec<_> = points
            .windows(2)
            .map(|w| unit(sub(w[1], w[0])).unwrap())
            .collect();
        chords
            .windows(2)
            .all(|w| angle_rad(w[0], w[1]).to_degrees() < 2.1)
    };
    // 5° 档之前的构造都不合格，只有第 `unsettled` 个取得资格、但定稿时移出。
    let run = |unsettled: usize| {
        let seen = std::cell::Cell::new(0);
        let placement = Placement {
            locate: &|curve| {
                if !fine(curve) {
                    return Some(Vec::new());
                }
                seen.set(seen.get() + 1);
                (seen.get() == unsettled).then(|| vec![0.05])
            },
            stations: &|_| Some(vec![0.05]),
        };
        let pool = candidates_with_shape_recovery(
            &edge,
            [None; 2],
            GeometryDirectionProfile::Compact5Deg,
            std::iter::empty(),
            placement,
            &|| None,
        );
        (pool.unwrap().candidates, seen.get())
    };
    // 2° 档核验八个点列都没有取得资格，不占 5° 档的名额。
    let (pool, seen) = run(0);
    assert!(seen >= POOL);
    assert_eq!(pool.len(), POOL);
    // 2° 档的第三个点列取得资格后在定稿时移出：补试只扣除这一个名额。
    let (pool, again) = run(seen - POOL + 3);
    assert_eq!(again, seen);
    assert_eq!(pool.len(), POOL - 1);
}

#[test]
fn source_angle_fillets_qualify_in_station_order_after_fixed_radii_fail() {
    let edge = SpatialEdge {
        traffic_edge_id: "example".into(),
        centerline: Centerline {
            points: vec![
                [3949.67, 0., 1669.52],
                [3941.5, 0., 1663.63],
                [3933.36, 0., 1654.97],
                [3926.71, 0., 1644.33],
                [3922.34, 0., 1632.58],
                [3922.01, 0., 1630.54],
            ],
        },
        source_end_before_weld: None,
    };
    let clamps = [
        Some([-0.8598382608262195, 0., -0.5105665140012045]),
        Some([-0.16929516970360953, 0., -0.9855653938298696]),
    ];
    let source = &edge.centerline.points;
    let within_stations = |curve: &RepairedCurve| {
        line_points(&curve.program)
            .and_then(|points| station::error(&points, source, &mut Budget::default()).flatten())
            .is_some_and(|error| error <= 0.05)
    };
    let pool = candidates(&edge, clamps, within_stations).unwrap();
    assert_eq!(pool.candidates.len(), POOL);
    assert!(pool.stopped.is_none());
    assert!(matches!(
        pool.candidates[0].observation.method,
        Some(RecoveryMethod::ExternalFillet(Fillet {
            arrival_adjustment: None,
            radius: Radius::SourceAngle {
                step_degrees: 1.78,
                chord_m: 0.103
            },
            start_chords: 11,
            end_chords: 0,
        }))
    ));
    let mut previous = 0.;
    for candidate in pool.candidates {
        let o = candidate.observation;
        let Some(RecoveryMethod::ExternalFillet(fillet)) = o.method else {
            panic!("expected an external fillet");
        };
        assert!(matches!(fillet.radius, Radius::SourceAngle { .. }));
        let fields = serde_json::to_value(fillet).unwrap();
        assert!(fields.get("stepDegrees").is_some() && fields.get("chordM").is_some());
        assert!(fields.get("radiusM").is_none());
        assert!(o.authored_fit_m.unwrap().within(o.reference_fit_m));
        assert!(o.candidate_fit_m.within(o.reference_fit_m));
        let points = line_points(&candidate.repaired.program).unwrap();
        assert_eq!(
            (points.first(), points.last()),
            (source.first(), source.last())
        );
        let mut budget = Budget::default();
        assert_eq!(
            shapes::verify(&points, clamps[0], clamps[1], &mut budget),
            Some(true)
        );
        let error = station::error(&points, source, &mut budget)
            .unwrap()
            .unwrap();
        assert!((previous..=0.05).contains(&error));
        previous = error;
    }
    assert!(
        candidates(&edge, clamps, |_| false)
            .unwrap()
            .candidates
            .is_empty()
    );
}

#[test]
fn source_angle_fillet_touches_both_source_rays_at_equal_distance() {
    let turn = 16_f64.to_radians();
    let source = [
        [-4., 0., 0.],
        [0., 0., 0.],
        [4. * libm::cos(turn), 0., 4. * libm::sin(turn)],
    ];
    let radius = Radius::SourceAngle {
        step_degrees: 1.78,
        chord_m: 0.103,
    };
    let arcs = shapes::pieces(&source, radius, &mut Budget::default())
        .unwrap()
        .unwrap();
    let arc = &arcs[0];
    let inward = arc.first().unwrap();
    let outward = arc.last().unwrap();
    let cut = norm(*inward);
    assert!(inward[0] < 0. && inward[2] == 0.);
    assert!(
        norm(sub(
            *outward,
            [cut * libm::cos(turn), 0., cut * libm::sin(turn)]
        )) < 1e-12
    );
    assert!(
        arc.windows(2)
            .all(|pair| (norm(sub(pair[1], pair[0])) - 0.103).abs() < 1e-12)
    );
    let shorter = [source[0], source[1], scale(*outward, 0.5)];
    assert!(
        shapes::pieces(&shorter, radius, &mut Budget::default())
            .unwrap()
            .is_none()
    );
}

#[test]
fn source_angle_fillets_screen_generated_bends_in_both_directions() {
    let rule = Radius::SourceAngle {
        step_degrees: 1.64,
        chord_m: 0.1012,
    };
    let heading = |degrees: f64| {
        let (sin, cos) = libm::sincos(degrees.to_radians());
        [cos, 0., sin]
    };
    for (turn, spacing, expected) in [(13., 1.5, true), (13., 6., true), (60., 1.5, false)] {
        let mut source = vec![[-1710., 52., 5030.]];
        for (angle, length) in [
            (0., 5.),
            (turn, spacing),
            (1.85 * turn, 1.37 * spacing),
            (0.75 * turn, 1.1 * spacing),
            (1.4 * turn, 3.),
        ] {
            source.push(add(
                *source.last().unwrap(),
                scale(heading(-51. + angle), length),
            ));
        }
        let mut clamps = [Some(heading(-52.7)), Some(heading(-50.2 + 1.4 * turn))];
        for reverse in [false, true] {
            if reverse {
                source.reverse();
                clamps.reverse();
                clamps = clamps.map(|d| d.map(|v| scale(v, -1.)));
            }
            let edge = SpatialEdge {
                traffic_edge_id: "generated".into(),
                centerline: Centerline {
                    points: source.clone(),
                },
                source_end_before_weld: None,
            };
            let mut budget = Budget::default();
            let stations = search::station_source(&edge).unwrap();
            let ramps = search::prepare(&edge, clamps, &stations, &mut budget).unwrap();
            let proposals = search::proposals(
                &source,
                clamps,
                &ramps,
                &[rule],
                "source-angle fillets",
                &mut budget,
            )
            .unwrap();
            let old = reference(&source, clamps, &mut budget).unwrap();
            assert_eq!(
                proposals.into_iter().any(|p| qualify(
                    &p,
                    &source,
                    clamps,
                    &old,
                    &mut budget,
                    (Placement::ANYWHERE, GeometryDirectionProfile::Balanced2Deg),
                    (GeometryDirectionProfile::Balanced2Deg, None)
                )
                .is_some()),
                expected
            );
            assert!(budget.stopped.is_none());
        }
    }
}
