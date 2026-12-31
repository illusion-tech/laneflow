//! G1 只改测试编制器的端点选择。两组均从相同的 LFRE 进入实际编制、发射和轮迹查询。
use super::*;
use crate::{
    CompilationUnitBuilder, CompileProfile, Compiler, DiagnosticBundle, GeometryAccuracyProfile,
    GeometryDirectionProfile, PortableDiffBase, PortableEmissionProvenance,
    PortablePublicationCandidate, emit_portable_candidate,
};
use RoadEditingCurveSegment as Segment;
use RoadEditingDeclaration as D;
use laneflow_format::FormatLimits;
use laneflow_static_contract::RoadCorridorOrdinal;
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    attestation_fixtures::centerline_tracks as prove,
    build_shared_network_revision,
    vehicle::{
        AxleDimensions, CorridorTrace, Failure, HandoffSourceEvidence, HandoffSourceModule,
        RearAxleTrace, SteeringConstraint, SteeringLimits, TRACK_WORK_LIMIT, TrackOutcome,
        TrackQuery, TrackReport,
    },
};
use std::sync::Arc;

const LIMITS: SteeringLimits = SteeringLimits {
    speed_m_s: 8.,
    max_angle_rad: 0.6,
    max_rate_rad_s: 0.7,
};
const MODELS: [[f64; 2]; 3] = [[2.6, 0.8], [6., 1.], [6., 0.8]];

fn point(x: f64, y: f64, z: f64) -> RoadEditingPoint3 {
    RoadEditingPoint3::try_new(x, y, z).unwrap()
}

fn bend(grade: f64, radius: f64, parts: u32) -> RoadEditingCurveProgram {
    use native_curve::{HorizontalHeading, Law, NativeCurve, Scalar};
    let k = 1. / radius;
    let mut segments = vec![Segment::line(point(0., 0., 0.))];
    let mut p = [Scalar::exact(0.); 3];
    let mut heading = HorizontalHeading::from_derivative([0., 0., 1.].map(Scalar::exact)).unwrap();
    let length = (12. * std::f64::consts::PI - 10.) / f64::from(parts);
    let arcs = (0..parts).map(|_| Segment::circular_arc(length, radius, grade).unwrap());
    let entry = Segment::clothoid(10., 0., k, grade).unwrap();
    let exit = Segment::clothoid(10., k, 0., grade).unwrap();
    for seg in [entry].into_iter().chain(arcs).chain([exit]) {
        let law = Law::from_input(seg.geometry());
        let n = law.walk(|_, _| Ok(())).unwrap();
        let curve = NativeCurve::new(law, p, heading, n).unwrap();
        (p, heading) = curve.frame_at(1.).unwrap();
        segments.push(seg.with_smooth_entry(true));
    }
    let [x, y, z] = p.map(|v| v.value);
    let end = point(x + 16. * radius.signum(), y + 16. * grade, z);
    segments.push(Segment::line(end).with_smooth_entry(true));
    RoadEditingCurveProgram::try_new(point(0., -16. * grade, -16.), segments).unwrap()
}

fn save(program: RoadEditingCurveProgram) -> OwnedRoadEditingSourceBuffer {
    save_road(program, &[5.], &[])
}

fn save_road(
    program: RoadEditingCurveProgram,
    widths: &[f64],
    cuts: &[f64],
) -> OwnedRoadEditingSourceBuffer {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        NetworkVehicleDesign::PASSENGER,
        "city",
        "native",
        vec![],
        RoadEditingProvenance::direct("seam verification").unwrap(),
    )
    .unwrap();
    let mut b = RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        &limits,
    )
    .unwrap();
    b.add_declaration(D::CanonicalFrame(
        CanonicalFrameInput::try_new("frame").unwrap(),
    ))
    .unwrap();
    b.add_alignment(
        RoadAlignmentInput::try_new(
            "road",
            CanonicalFrameReference::local("frame").unwrap(),
            program,
        )
        .unwrap(),
    )
    .unwrap();
    let section = RoadSectionReference::owner_scoped(vec!["road".into()], "section").unwrap();
    let keys = &["inner", "outer"][..widths.len()];
    let lanes: Vec<_> = keys
        .iter()
        .map(|&key| {
            AuthoringLaneReference::owner_scoped(vec!["road".into(), "section".into()], key)
                .unwrap()
        })
        .collect();
    b.add_declaration(D::RoadCorridor(
        RoadCorridorInput::try_new(
            "road",
            RoadAlignmentReference::try_new("road").unwrap(),
            0.,
            RoadEditingStationEnd::AlignmentEnd,
            section.clone(),
            lanes[0].clone(),
            vec![RoadEditingCorridorElement::RoadSection(section.clone())],
        )
        .unwrap()
        .with_cross_section(CrossSectionCoverage::Complete, vec![]),
    ))
    .unwrap();
    b.add_declaration(D::RoadSection(
        RoadSectionInput::try_new(
            "section",
            "motorLane",
            lanes,
            RoadCorridorReference::local("road").unwrap(),
        )
        .unwrap(),
    ))
    .unwrap();
    for (&key, &width) in keys.iter().zip(widths) {
        let edges: Vec<_> = (0..=cuts.len())
            .map(|i| LaneEdgeReference::local(format!("{key}-{i}")).unwrap())
            .collect();
        for i in 0..edges.len() {
            let next = edges.get(i + 1).cloned().into_iter().collect();
            b.add_declaration(D::LaneEdge(
                LaneEdgeInput::try_new(format!("{key}-{i}"), 10., next, None).unwrap(),
            ))
            .unwrap();
        }
        b.add_declaration(D::AuthoringLane(
            AuthoringLaneInput::try_new(
                key,
                edges[0].clone(),
                RoadEditingLaneDirection::Forward,
                LinearWidthProfile::try_new(width, width).unwrap(),
                None,
                section.clone(),
            )
            .unwrap()
            .with_edge_chain(edges, cuts.to_vec())
            .unwrap()
            .with_wheel_support(Some(true)),
        ))
        .unwrap();
    }
    RoadEditingSourceWriter::new(&limits)
        .write(b.finish().unwrap())
        .unwrap()
}

fn compile(
    bytes: &OwnedRoadEditingSourceBuffer,
    shared: bool,
) -> Result<PortablePublicationCandidate, DiagnosticBundle> {
    let mut limits = CompileProfile::single_network_10k_stable_entities();
    limits.shared_surface_jets = shared;
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_road_editing_module(
        RoadEditingModuleInput::try_new("native", bytes.as_bytes(), None).unwrap(),
    )?;
    let output = Compiler::new().compile(unit.build()?)?;
    Ok(emit_portable_candidate(
        &output,
        &PortableEmissionProvenance::try_new("seam-verification").unwrap(),
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .unwrap())
}

fn load(
    candidate: &PortablePublicationCandidate,
    spatial: SpatialBuildOption,
) -> Arc<SharedNetworkRevision> {
    let checked = laneflow_format::check_canonical_network_input(
        candidate.canonical_artifact().bytes(),
        FormatLimits::HARD,
    )
    .unwrap();
    build_shared_network_revision(
        checked,
        SharedNetworkBuildOptions::new(spatial, SharedNetworkBuildLimits::new(64 << 20, 16 << 20)),
    )
    .unwrap()
}

fn source_matches(
    n: &SharedNetworkRevision,
    candidate: &PortablePublicationCandidate,
    bytes: &OwnedRoadEditingSourceBuffer,
) -> bool {
    let bundle = laneflow_format::check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .unwrap();
    HandoffSourceEvidence::check(
        n,
        &bundle,
        &[HandoffSourceModule {
            namespace: "city",
            document_key: "native",
            source_bytes: bytes.as_bytes(),
        }],
    )
    .is_ok()
}

fn corridor() -> RoadCorridorOrdinal {
    RoadCorridorOrdinal::try_from_usize(0).unwrap()
}

fn tracks(n: &SharedNetworkRevision, model: [f64; 2], stations_mm: [u64; 2]) -> TrackReport {
    n.wheel_tracks(&query(n, model, stations_mm), LIMITS, TRACK_WORK_LIMIT)
}

fn query(
    n: &SharedNetworkRevision,
    [wheelbase_m, half_track_m]: [f64; 2],
    stations_mm: [u64; 2],
) -> TrackQuery<'_> {
    let corridor = corridor();
    let r = n.traffic().relations();
    let s = r.corridor_reference_section(corridor).unwrap();
    let m = n.station_mapping();
    TrackQuery {
        revision: n.network_revision(),
        corridor,
        frame: m.surface_spans(corridor)[0].frame,
        station_window_mm: [0, m.corridor_domain(corridor).unwrap().length_mm()],
        traversable_lanes: r.section_lanes(s).unwrap(),
        axles: AxleDimensions {
            wheelbase_m,
            half_track_m,
            reference_height_m: 0.35,
        },
        trace: RearAxleTrace::Corridor(CorridorTrace {
            stations_mm,
            from_m: [0.; 2],
            to_m: [0.; 2],
        }),
    }
}

#[path = "track_budget.rs"]
mod track_budget;

fn different(n: &SharedNetworkRevision) -> Vec<u64> {
    n.station_mapping()
        .surface_spans(corridor())
        .windows(2)
        .filter_map(|pair| {
            let [a, b] = [pair[0].jets[1], pair[1].jets[0]];
            (a[6] != b[6] || a[8] != b[8]).then_some(pair[0].stations_mm[1].0)
        })
        .collect()
}

// 分别核对接缝定位、错开整米的短区间和原预算下的单次完整候选。
fn check_intervals(
    n: &SharedNetworkRevision,
    model: [f64; 2],
    reverse: bool,
    seams: &[u64],
    start: u64,
) -> (usize, u32) {
    let check = |a, b| tracks(n, model, if reverse { [b, a] } else { [a, b] });
    let mut count = 0;
    let mut max = 0;
    for i in 0..50 {
        let a = start + 1_000 * i;
        let b = a + 1_000;
        let r = check(a, b);
        max = max.max(r.work);
        assert_eq!(r.unchecked_mm, None);
        if let Some(&s) = seams.iter().find(|&&s| a < s && s < b) {
            let at = if reverse { b - s } else { s - a };
            assert_eq!(
                r.outcome,
                TrackOutcome::Unproven {
                    range_mm: [at; 2],
                    reason: Failure::SteeringSeam
                }
            );
            count += 1;
        } else {
            assert!(matches!(r.outcome, TrackOutcome::Covered(_)), "{a} {r:?}");
            assert_eq!(r.covered_prefix_mm, 1_000);
        }
    }
    (count, max)
}

fn check_full(n: &SharedNetworkRevision, model: [f64; 2], reverse: bool, seams: &[u64]) -> u64 {
    let full = tracks(
        n,
        model,
        if reverse {
            [65_137, 15_137]
        } else {
            [15_137, 65_137]
        },
    );
    assert_eq!(full.work, TRACK_WORK_LIMIT);
    let [stop, end] = full.unchecked_mm.unwrap();
    assert!(stop < end && end == 50_000);
    assert!(matches!(
        full.outcome,
        TrackOutcome::Unproven {
            reason: Failure::SteeringSeam | Failure::WorkLimit,
            ..
        }
    ));
    if seams.is_empty() {
        assert!(matches!(
            full.outcome,
            TrackOutcome::Unproven {
                reason: Failure::WorkLimit,
                ..
            }
        ));
    }
    stop
}

fn check_seams(
    n: &SharedNetworkRevision,
    model: [f64; 2],
    reverse: bool,
    gaps: &[u64],
    side_mm: u64,
) {
    let spans = n.station_mapping().surface_spans(corridor());
    let check = |a, b| tracks(n, model, if reverse { [b, a] } else { [a, b] });
    for pair in spans.windows(2) {
        let s = pair[0].stations_mm[1].0;
        assert_eq!(s, pair[1].stations_mm[0].0);
        for r in [check(s - side_mm, s), check(s, s + side_mm)] {
            assert!(
                matches!(r.outcome, TrackOutcome::Covered(_)),
                "{s} {model:?} {r:?}"
            );
        }
        let r = check(s - 1, s + 1);
        if gaps.contains(&s) {
            assert_eq!(
                r.outcome,
                TrackOutcome::Unproven {
                    reason: Failure::SteeringSeam,
                    range_mm: [1, 1]
                }
            );
        } else {
            assert!(
                matches!(r.outcome, TrackOutcome::Covered(_)),
                "{s} {model:?} {r:?}"
            );
        }
    }
}

// 圆弧在来源中分成六个等长段。独立按端点的累计转角计算位置导数。
// 与来源的偏差要计入每一侧的最终误差，不能只检查两侧相等。
fn arc_jets(n: &SharedNetworkRevision, grade: f64, radius: f64) {
    let rows = n.station_mapping().surface_spans(corridor());
    let length = (12. * std::f64::consts::PI - 10.) / 6.;
    let station =
        |i: usize| ((26. + length * i as f64) * libm::hypot(1., grade) * 1_000.).round() as u64;
    for i in 0..6 {
        let a = station(i);
        let b = station(i + 1);
        let row = rows.iter().find(|row| row.stations_mm[0].0 == a).unwrap();
        assert_eq!(row.stations_mm[1].0, b);
        let speed = length * 1_000. / (b - a) as f64;
        for (j, jet) in row.jets.iter().enumerate() {
            let theta = (5. + (i + j) as f64 * length) / radius;
            let (x, z) = libm::sincos(theta);
            let check = |k: usize, want: [f64; 3]| {
                let delta: [f64; 3] = std::array::from_fn(|d| f64::from(jet[k * 3 + d]) - want[d]);
                let error = libm::hypot(libm::hypot(delta[0], delta[2]), delta[1]);
                assert!(
                    error <= f64::from(row.derivative_errors[k]),
                    "grade={grade} index={i} end={j} derivative={k}: {error} > {}",
                    row.derivative_errors[k]
                );
            };
            let scale = speed * speed / radius;
            check(1, [speed * x, speed * grade, speed * z]);
            check(2, [scale * z, 0., -scale * x]);
        }
    }
}

fn paired(bytes: &OwnedRoadEditingSourceBuffer) -> [Arc<SharedNetworkRevision>; 2] {
    let [control, trial] = [false, true].map(|shared| {
        compile(bytes, shared)
            .unwrap_or_else(|e| panic!("{shared} {:?}", e.diagnostics()[0].payload()))
    });
    let fresh = compile(bytes, true).unwrap();
    assert_eq!(
        trial.canonical_artifact().bytes(),
        fresh.canonical_artifact().bytes()
    );
    assert_eq!(trial.source_map().bytes(), fresh.source_map().bytes());
    assert_eq!(trial.semantic_diff().bytes(), fresh.semantic_diff().bytes());
    let a = load(&control, SpatialBuildOption::Omit);
    let b = load(&fresh, SpatialBuildOption::RetainAvailable);
    assert_ne!(a.network_revision(), b.network_revision());
    assert!(source_matches(&a, &control, bytes) && source_matches(&b, &trial, bytes));
    assert!(!source_matches(&a, &trial, bytes) && !source_matches(&b, &control, bytes));
    [a, b]
}

#[test]
fn narrow_lane_separates_seam_continuity_from_the_work_limit() {
    for grade in [0., 0.02, -0.02] {
        let saved = save_road(bend(grade, -24., 6), &[3.5], &[]);
        let [a, b] = paired(&saved);
        let sites = different(&a);
        assert_eq!(sites.len(), if grade == 0. { 7 } else { 6 });
        assert!(different(&b).is_empty());
        for (i, n) in [&a, &b].into_iter().enumerate() {
            arc_jets(n, grade, -24.);
            let gaps = different(n);
            let mut exhausted = [0; 3];
            let mut first = None;
            for (j, model) in MODELS.into_iter().enumerate() {
                for reverse in [false, true] {
                    check_seams(n, model, reverse, &gaps, 1);
                    for &s in &sites {
                        for [lo, hi] in [[s - 1_000, s], [s, s + 1_000]] {
                            let q = if reverse { [hi, lo] } else { [lo, hi] };
                            let r = tracks(n, model, q);
                            if matches!(r.outcome, TrackOutcome::Covered(_)) {
                                assert_eq!(r.covered_prefix_mm, 1_000);
                                assert_eq!(r.unchecked_mm, None);
                                continue;
                            }
                            assert!(
                                matches!(
                                    r.outcome,
                                    TrackOutcome::Unproven {
                                        reason: Failure::WorkLimit,
                                        ..
                                    }
                                ),
                                "{q:?} {model:?} {r:?}"
                            );
                            assert_eq!(r.work, TRACK_WORK_LIMIT);
                            let [stop, end] = r.unchecked_mm.unwrap();
                            assert!(stop < end && end == 1_000);
                            assert_eq!(r.covered_prefix_mm, stop);
                            exhausted[j] += 1;
                            if q == [25_000, 26_000] && j == 1 {
                                first = Some(stop);
                            }
                        }
                    }
                }
            }
            eprintln!(
                "width=3.5 grade={grade} shared={} work_limit={exhausted:?}/{} prefix_25_to_26_m_mm={first:?}",
                i == 1,
                sites.len() * 4 * MODELS.len()
            );
            // 两种编制都必须如实报告当前预算下的未查区间。改变求证算法时另行复核。
            if grade == 0. {
                assert_eq!(first, Some(312));
                assert_eq!(exhausted, [0, 24, 3]);
            } else {
                assert_eq!(exhausted, [0, 20, 1]);
            }
        }
    }
}

#[test]
fn shared_native_endpoints() {
    let width = 5.;
    let mut totals = [0; 2];
    let mut on_meter = 0;
    for grade in [0., 0.02, -0.02] {
        let saved = save_road(bend(grade, -24., 6), &[width], &[]);
        let [a, b] = paired(&saved);
        let expected: &[u64] = if grade == 0. {
            &[26_000, 30_617, 35_233, 39_850, 44_466, 49_083, 53_699]
        } else {
            &[26_005, 30_623, 35_240, 39_858, 49_092, 53_710]
        };
        assert_eq!(different(&a), expected);
        assert!(different(&b).is_empty());
        for (i, n) in [&a, &b].into_iter().enumerate() {
            arc_jets(n, grade, -24.);
            let seams = different(n);
            let mut max = 0;
            let mut gaps = 0;
            let mut stops = vec![];
            for model in MODELS {
                for reverse in [false, true] {
                    check_seams(n, model, reverse, &seams, 1_000);
                    let (count, work) = check_intervals(n, model, reverse, &seams, 15_137);
                    if i == 0 {
                        // 整米查询恰好漏掉平路 26 米处的接缝。
                        let (aligned, _) = check_intervals(n, model, reverse, &seams, 15_000);
                        assert_eq!(count - aligned, usize::from(grade == 0.));
                        on_meter += aligned;
                    }
                    stops.push(check_full(n, model, reverse, &seams));
                    max = max.max(work);
                    gaps += count;
                }
            }
            assert_eq!(gaps, seams.len() * 6);
            totals[i] += gaps;
            eprintln!(
                "width={width} grade={grade} shared={} seams={seams:?} unresolved={gaps}/300 max={max} unchecked_from_mm={stops:?}",
                i == 1
            );
        }
    }
    assert_eq!(totals, [114, 0]);
    assert_eq!(on_meter, 108);
}

#[test]
fn lane_cut_on_one_arc_and_reflected_curve() {
    let input = save_road(bend(0., 24., 6), &[5.], &[28.123_4]);
    let [a, b] = paired(&input);
    let seams = different(&a);
    assert!(seams.contains(&28_123), "{seams:?}");
    assert!(different(&b).is_empty());
    for model in MODELS {
        for reverse in [false, true] {
            check_seams(&a, model, reverse, &seams, 1_000);
            check_seams(&b, model, reverse, &[], 1_000);
        }
    }
}

#[test]
fn sharing_does_not_replace_projection_evidence() {
    let wide = save_road(bend(0., -24., 1), &[8., 3.5], &[]);
    let narrow = save(bend(0., -24., 1));
    for shared in [false, true] {
        assert!(matches!(
            failure(&wide, shared),
            crate::RoadEditingNumericViolation::StationMappingNotProven
        ));
        let n = load(&compile(&narrow, shared).unwrap(), SpatialBuildOption::Omit);
        let r = tracks(&n, MODELS[0], [19_137, 20_137]);
        let q = query(&n, MODELS[0], [19_137, 20_137]);
        let trial = prove(&n, &q, LIMITS, TRACK_WORK_LIMIT);
        assert_eq!(trial.outcome, r.outcome);
        assert!(trial.unchecked_mm.is_some());
        assert_eq!(trial.work, TRACK_WORK_LIMIT);
        assert_eq!(prove(&n, &q, LIMITS, u32::MAX), trial);
        assert!(
            matches!(
                r.outcome,
                TrackOutcome::Unproven {
                    reason: Failure::Projection,
                    ..
                }
            ),
            "{r:?}"
        );
        assert!(r.unchecked_mm.is_some());
    }
}

#[test]
fn a_direction_change_hidden_by_rounding_is_still_rejected() {
    let kink = RoadEditingCurveProgram::try_new(
        point(0., 0., 0.),
        vec![
            Segment::line(point(30., 0., 40.)),
            Segment::line(point(60., 0., 80_f64.next_up())),
        ],
    )
    .unwrap();
    let bytes = save(kink);
    for shared in [false, true] {
        assert!(matches!(
            failure(&bytes, shared),
            crate::RoadEditingNumericViolation::StationMappingNotProven
        ));
    }
}

// 不借用准入检查中的方向或曲率容差。平顺门槛不等同于允许共享端点的条件。
fn failure(
    bytes: &OwnedRoadEditingSourceBuffer,
    shared: bool,
) -> crate::RoadEditingNumericViolation {
    let e = compile(bytes, shared).expect_err("应拒绝编制");
    let crate::DiagnosticPayload::InvalidRoadEditingSource {
        violation: crate::RoadEditingSourceViolation::NumericFreeze(why),
        ..
    } = e.diagnostics()[0].payload()
    else {
        panic!("{:?}", e.diagnostics()[0].payload())
    };
    *why
}

// 两个半径取倒数后相等。故意选两段取整方向不同的弧长，使误共用端值可以从 LFCA 检出。
#[test]
fn distinct_arc_radii_do_not_share_a_jet_even_if_reciprocals_match() {
    let radius = 27_f64;
    let boundary = 20_500;
    let bytes = save(
        RoadEditingCurveProgram::try_new(
            point(0., 0., -16.),
            vec![
                Segment::line(point(0., 0., 0.)),
                Segment::circular_arc(4.500_1, radius, 0.).unwrap(),
                Segment::circular_arc(4.500_7, radius.next_up(), 0.)
                    .unwrap()
                    .with_smooth_entry(true),
            ],
        )
        .unwrap(),
    );
    let [a, b] = [false, true].map(|shared| compile(&bytes, shared).unwrap());
    assert_eq!(a, b);
    assert!(different(&load(&b, SpatialBuildOption::Omit)).contains(&boundary));
}

#[test]
fn a_jump_is_not_a_quantization_seam() {
    use crate::RoadEditingNumericViolation as Numeric;
    for grade in [0., 0.02, -0.02] {
        let curve = |smooth| {
            save(
                RoadEditingCurveProgram::try_new(
                    point(0., -16. * grade, -16.),
                    vec![
                        Segment::line(point(0., 0., 0.)),
                        Segment::circular_arc(16., -80., grade)
                            .unwrap()
                            .with_smooth_entry(smooth),
                    ],
                )
                .unwrap(),
            )
        };
        let joint = (16_000. * libm::hypot(1., grade)).round() as u64;
        for shared in [false, true] {
            assert!(matches!(
                failure(&curve(true), shared),
                Numeric::SmoothEntryConflict { .. }
            ));
            let n = load(
                &compile(&curve(false), shared).unwrap(),
                SpatialBuildOption::Omit,
            );
            for model in MODELS {
                for reverse in [false, true] {
                    let check = |a, b| tracks(&n, model, if reverse { [b, a] } else { [a, b] });
                    for side in [[joint - 1_000, joint], [joint, joint + 1_000]] {
                        let r = check(side[0], side[1]);
                        assert!(matches!(r.outcome, TrackOutcome::Covered(_)), "{r:?}");
                    }
                    let r = check(joint - 1, joint + 1);
                    let stations = if reverse {
                        [joint + 1, joint - 1]
                    } else {
                        [joint - 1, joint + 1]
                    };
                    let trial = prove(&n, &query(&n, model, stations), LIMITS, TRACK_WORK_LIMIT);
                    assert_eq!(trial.outcome, r.outcome);
                    assert!(
                        matches!(
                            r.outcome,
                            TrackOutcome::Infeasible {
                                constraint: SteeringConstraint::Jump,
                                at_mm: [1, 1],
                                ..
                            }
                        ),
                        "{r:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn unmarked_nearby_and_grade_changing_joins_keep_their_own_values() {
    for (smooth, delta, grade) in [
        (false, 0., 0.),
        (true, 5e-13, 0.),
        (true, 0., 5e-10),
        (false, 0., 0.005),
        (false, 0., 0.02),
    ] {
        let bytes = save(
            RoadEditingCurveProgram::try_new(
                point(0., 0., -16.),
                vec![
                    Segment::line(point(0., 0., 0.)),
                    Segment::clothoid(10., 0., -1. / 24. + delta, 0.)
                        .unwrap()
                        .with_smooth_entry(true),
                    Segment::circular_arc(12. * std::f64::consts::PI - 10., -24., grade)
                        .unwrap()
                        .with_smooth_entry(smooth),
                ],
            )
            .unwrap(),
        );
        if grade == 0.02 {
            for shared in [false, true] {
                assert!(matches!(
                    failure(&bytes, shared),
                    crate::RoadEditingNumericViolation::DirectionDiscontinuity
                ));
            }
            continue;
        }
        let endpoints = [false, true].map(|shared| {
            let candidate = compile(&bytes, shared).unwrap_or_else(|e| {
                panic!(
                    "{smooth} {delta} {grade} {:?}",
                    e.diagnostics()[0].payload()
                )
            });
            let n = load(&candidate, SpatialBuildOption::Omit);
            let pair = n
                .station_mapping()
                .surface_spans(corridor())
                .windows(2)
                .find(|rows| rows[0].stations_mm[1].0 == 26_000)
                .unwrap();
            [pair[0].jets[1], pair[1].jets[0]]
        });
        assert_eq!(endpoints[0], endpoints[1]);
        let [a, b] = endpoints[0];
        assert!(a[6] != b[6] || a[8] != b[8]);
        assert_eq!(a[4], 0.);
        assert_eq!(b[4] != 0., grade != 0.);
    }
}
