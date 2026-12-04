use super::*;
use crate::{
    convert::arrival::Arrivals,
    output::{
        emit,
        model::{Centerline, TrafficPackage},
    },
};

#[test]
fn compact_supports_both_clamped_ends_of_a_two_point_lane() {
    let source = vec![[585.95, 0., -81.11], [586.18, 0., -80.56]];
    let edge = SpatialEdge {
        traffic_edge_id: "two-point lane".into(),
        centerline: Centerline {
            points: source.clone(),
        },
        source_end_before_weld: None,
    };
    let clamps = [
        unit([0.38033128, 0., 0.92485032]),
        unit([0.32181720, 0., 0.94680182]),
    ];
    assert!(
        candidates(&edge, clamps, |_| true)
            .unwrap()
            .candidates
            .is_empty()
    );
    let pool = candidates_for_profile(
        &edge,
        clamps,
        GeometryDirectionProfile::Compact5Deg,
        std::iter::empty(),
        |_| true,
    )
    .unwrap();
    assert!(pool.stopped.is_none());
    let candidate = pool.candidates.first().expect("both endpoints supported");
    let points = line_points(&candidate.repaired.program).unwrap();
    assert_eq!(points.len(), 4);
    assert_eq!([points[0], points[3]], source[..]);
    let direction = GeometryDirectionProfile::Compact5Deg;
    for w in points.windows(2) {
        assert!(quantized_chord_meters(quantize_vec3(w[0]), quantize_vec3(w[1])) > 0.1);
    }
    for w in points.windows(3) {
        assert!(re::accepts_line_join(
            direction,
            sub(w[1], w[0]),
            sub(w[2], w[1])
        ));
    }
    let obs = &candidate.observation;
    assert!(obs.authored_fit_m.unwrap().within(obs.reference_fit_m));
    assert!(obs.candidate_fit_m.within(obs.reference_fit_m));
    assert!(obs.source_deviation.is_none());
}

#[test]
fn two_point_supports_cannot_shorten_or_reverse_the_connecting_chord() {
    let tilt = unit([1., 0., 0.07]);
    for length in [0.103, 0.3] {
        let edge = SpatialEdge {
            traffic_edge_id: "short lane".into(),
            centerline: Centerline {
                points: vec![[0.; 3], [length, 0., 0.]],
            },
            source_end_before_weld: None,
        };
        let pool = candidates_for_profile(
            &edge,
            [tilt, tilt],
            GeometryDirectionProfile::Compact5Deg,
            std::iter::empty(),
            |_| true,
        )
        .unwrap();
        assert!(pool.candidates.is_empty());
    }
}

fn bearing_example(first_turn: f64, last_turn: f64) -> (SpatialEdge, [Option<Vec3>; 2]) {
    let heading = |d: f64| [d.to_radians().cos(), 0., d.to_radians().sin()];
    let mut position = [0.; 3];
    let mut points = vec![position];
    for (meters, degrees) in [(0.45, 0.), (3., first_turn), (5., last_turn)] {
        position = add(position, scale(heading(degrees), meters));
        points.push(position);
    }
    (
        SpatialEdge {
            traffic_edge_id: "synthetic bearing test".into(),
            centerline: Centerline { points },
            source_end_before_weld: None,
        },
        [Some(heading(-3.)), Some(heading(last_turn))],
    )
}

#[test]
fn source_bearing_mesh_closes_an_s_bend_and_preserves_the_reference() {
    let (edge, clamps) = bearing_example(-2.2, 2.2);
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
    let heading = |d: f64| [d.to_radians().cos(), 0., d.to_radians().sin()];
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
    let (edge, clamps) = bearing_example(2.2, 3.3);
    let mut earlier = Vec::new();
    fill(
        &edge,
        clamps,
        &edge.centerline.points,
        &mut Budget::default(),
        &mut earlier,
        &|_| true,
    );
    assert!(earlier.is_empty());
    let recovered = candidates(&edge, clamps, |_| true).unwrap().candidates;
    assert!(!recovered.is_empty());
    assert!(recovered.iter().all(|c| matches!(
        c.observation.method,
        Some(RecoveryMethod::ExternalSourceCorners(_))
    )));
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
    assert!(
        budget
            .stopped
            .unwrap()
            .to_string()
            .contains("source bearing mesh (Sampling")
    );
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
    let (edge, clamps) = road(0.);
    assert!(repair_curve(&edge.centerline.points, clamps[0], clamps[1], None, None).is_err());
    let pool = candidates(&edge, clamps, |_| true).unwrap();
    assert_eq!(pool.candidates.len(), 2);
    assert!(pool.stopped.is_none());
    let best = &pool.candidates[0];
    let points = line_points(&best.repaired.program).unwrap();
    assert_eq!(points.len(), 18);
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
    assert!((o.canonical_arc_m - 52.40785577148199).abs() < 1e-9);
    assert!(
        candidates(&edge, clamps, |_| false)
            .unwrap()
            .candidates
            .is_empty()
    );
    let (elevated, clamps) = road(120.);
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

#[test]
fn compact_arrival_replaces_only_qualified_fillet_slots() {
    let (edge, clamps) = road(0.);
    let original = candidates(&edge, clamps, |_| true).unwrap().candidates;
    let fraction = 20.73 / 52.42;
    let run = |admit| {
        let mut budget = Budget::default();
        let mode = corners::SearchMode::with_arrivals(std::iter::once(fraction), &mut budget);
        let mut pool = original.clone();
        corners::fill(
            &edge,
            clamps,
            &edge.centerline.points,
            &mut budget,
            &mut pool,
            &|_| admit,
            mode,
        );
        assert_eq!(pool.len(), original.len());
        pool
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
    let mut budget = Budget::default();
    let try_cut = |fraction, budget: &mut Budget| {
        adjust_arrivals(
            &pool,
            &edge.centerline.points,
            clamps,
            &[fraction],
            &|_| true,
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
    let stop = exhausted.reported_stop().unwrap().to_string();
    assert!(stop.contains("arrival knot adjustment") && stop.contains("Attempts"));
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
    let seed = qualify(
        &search::Shape {
            points: points.clone(),
            method: RecoveryMethod::ExternalArrival { seed: 0 },
            station_error_m: 0.,
        },
        &points,
        clamps,
        &reference,
        &mut budget,
        &|_| true,
        (direction, None),
    )
    .unwrap();
    let candidate =
        adjust_arrivals(&[seed], &points, clamps, &cuts, &|_| true, &mut budget).unwrap();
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
    let error = compile(removed.clone()).err().unwrap().to_string();
    assert!(error.contains("DegenerateSegment"), "{error}");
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
    let station = |c: &RepairedCurve| emit::observe::accepts_arrival_mapping(&source, &c.program);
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
            &station,
            (direction, None),
        )
        .unwrap()
    };
    // 仅检查整条未切分折线时，删点和初始种子都会通过。
    assert!(!knot::blocked(&removed, &cuts));
    assert!(knot::adjust(&removed, &cuts, knot::Action::Remove, 2, |_, _| Some(())).is_none());
    let short = qualify_seed(removed);
    let seed = qualify_seed(points.to_vec());
    let candidate =
        adjust_arrivals(&[seed], &points, clamps, &cuts, &station, &mut budget).unwrap();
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
    let distance = (at.x - before.x).hypot(at.z - before.z);
    assert!((distance - 0.109571).abs() < 1e-6);
    // 未修改种子本身也可能遇到同一类量化短弦。
    let from_short =
        adjust_arrivals(&[short], &points, clamps, &cuts, &station, &mut budget).unwrap();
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
        let error = compile(partial.clone()).err().unwrap().to_string();
        assert!(error.contains("DegenerateSegment"), "{error}");
        partial.remove(1);
    }

    let source = SpatialEdge {
        traffic_edge_id: lane.id.clone(),
        centerline: Centerline {
            points: vec![points[0], points[3]],
        },
        source_end_before_weld: None,
    };
    let station = |c: &RepairedCurve| emit::observe::accepts_arrival_mapping(&source, &c.program);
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
        &station,
        (GeometryDirectionProfile::Compact5Deg, None),
    )
    .unwrap();
    let candidate =
        adjust_arrivals(&[seed], original, clamps, &cuts, &station, &mut budget).unwrap();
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
    let (edge, clamps) = road(0.);
    let mut budget = Budget::default();
    budget
        .take(Resource::Distance, Resource::Distance.limit() - 320_000)
        .unwrap();
    let mut pool = vec![];
    fill(
        &edge,
        clamps,
        &search::station_source(&edge).unwrap(),
        &mut budget,
        &mut pool,
        &|_| true,
    );
    assert_eq!(pool.len(), 1);
    let stopped = budget.stopped.unwrap();
    assert!(stopped.to_string().contains("Distance"));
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
        [4. * turn.cos(), 0., 4. * turn.sin()],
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
    assert!(norm(sub(*outward, [cut * turn.cos(), 0., cut * turn.sin()])) < 1e-12);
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
        let (sin, cos) = degrees.to_radians().sin_cos();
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
                    &|_| true,
                    (GeometryDirectionProfile::Balanced2Deg, None)
                )
                .is_some()),
                expected
            );
            assert!(budget.stopped.is_none());
        }
    }
}
