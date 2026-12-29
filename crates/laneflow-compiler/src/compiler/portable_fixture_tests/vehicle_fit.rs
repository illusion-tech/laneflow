use super::*;
use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_static_contract::{
    DimensionError, DimensionField, DimensionLimit, PassageCoverage, PassageOrigin,
    VehicleProfileId,
};
use laneflow_static_network::{
    CheckedParticipantProfileSet, ProfileClassError, ResolvedVehicleProfiles,
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
    vehicle_fit::{Passage, Target, VehicleFitReport},
};

const LIMITS: FormatLimits = FormatLimits::HARD;

fn read_network(output: &CompilationOutput) -> Arc<SharedNetworkRevision> {
    let candidate = crate::emit_portable_candidate(
        output,
        &crate::PortableEmissionProvenance::try_new("vehicle-fit").unwrap(),
        LIMITS,
        crate::PortableDiffBase::Genesis,
    )
    .unwrap();
    let input =
        check_canonical_network_input(candidate.canonical_artifact().bytes(), LIMITS).unwrap();
    build_shared_network_revision(
        input,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .unwrap()
}

fn fleet(rows: &[(&str, u32, u32, u32)]) -> CheckedParticipantProfileSet {
    use crate::RoadVehicleGeometryInput::RigidTwoAxle;
    let RigidTwoAxle(car) = crate::test_support::CAR_GEOMETRY else {
        unreachable!()
    };
    let inputs: Vec<_> = rows
        .iter()
        .map(|&(key, width, front, rear)| VehicleProfileInput {
            vehicle_profile_key: key,
            participant_class: ParticipantClassReference::local("missing"),
            geometry: RigidTwoAxle(crate::RigidTwoAxleGeometryInput {
                width_m: f64::from(width) / 1_000.,
                rear_overhang_m: f64::from(rear) / 1_000.,
                ..car
            }),
            iidm: IidmVehicleProfileInput {
                length_meters: f64::from(front + rear) / 1_000.,
                desired_speed_meters_per_second: 13.75,
                min_gap_meters: 2.0,
                time_headway_seconds: 1.4,
                max_acceleration_meters_per_second_squared: 1.8,
                comfortable_deceleration_meters_per_second_squared: 2.0,
                emergency_deceleration_meters_per_second_squared: 4.5,
            },
        })
        .collect();
    let bytes = crate::profile_set::compile_profile_set("fleet", &inputs, LIMITS).unwrap();
    CheckedParticipantProfileSet::read(bytes.bytes(), LIMITS).unwrap()
}

#[test]
fn every_field_matches_the_millimetre_contract_even_for_idle_profiles() {
    use DimensionField::{Front, Length, Rear, Width};
    use DimensionLimit::{Maximum, Minimum};
    let road = TRACE_NETWORK.default_vehicle;
    let output = compile_proof_case(ProofCase {
        trace_designs: Some(TraceDesigns {
            entry_a: road,
            exit_a: road,
            path_b: road,
        }),
        ..Default::default()
    })
    .unwrap();
    let revision = read_network(&output);
    let cases = [
        ("low", 2_000, 3_000, 500),
        ("front", 2_000, 4_000, 1_000),
        ("rear", 2_000, 3_500, 1_500),
        ("below", 1_999, 2_999, 499),
        ("above", 2_001, 4_001, 1_501),
        ("length", 2_000, 4_000, 1_001),
    ];
    let profiles = fleet(&cases);
    let report = VehicleFitReport::new(&profiles, &revision);
    let rows = report.rows().collect::<Vec<_>>();
    assert_eq!(rows.len(), cases.len() * 7);
    let key = |row: &laneflow_static_network::vehicle_fit::Row| {
        let target = match row.target {
            Target::LaneEdge(id) => (0, id.into_untyped()),
            Target::ManeuverPath { path, .. } => (1, path.into_untyped()),
        };
        (row.profile, target)
    };
    assert!(rows.windows(2).all(|pair| key(&pair[0]) < key(&pair[1])));

    let mut shifted = 0;
    for &(name, width, front, rear) in &cases {
        let id = VehicleProfileId::from_untyped(
            crate::derive_canonical_stable_id_v1(EntityKind::VehicleProfile, "fleet", name)
                .unwrap(),
        );
        let ordinal = profiles.ordinal(id).unwrap();
        let body = profiles.get(ordinal).unwrap().dimensions();
        let expected = [
            (Width, width, None, 2_000),
            (Front, front, Some(3_000), 4_000),
            (Rear, rear, Some(500), 1_500),
            (Length, front + rear, None, 5_000),
        ];
        let errors = expected
            .iter()
            .filter_map(|&(field, value, min, max)| {
                let (limit, bound) = match min {
                    Some(low) if value < low => (Minimum, low),
                    _ if value > max => (Maximum, max),
                    _ => return None,
                };
                Some(DimensionError {
                    field,
                    limit,
                    actual_mm: value.into(),
                    bound_mm: bound.into(),
                })
            })
            .collect::<Vec<_>>();
        let group = rows.iter().filter(|r| r.profile == id);
        assert_eq!(group.clone().count(), 7);
        for row in group {
            assert_eq!(
                row.dimensions.map(|d| {
                    let c = d.check;
                    (c.field, c.actual_mm, c.minimum_mm, c.maximum_mm)
                }),
                expected
            );
            assert!(row.violations().eq(errors.iter().copied()));
            assert_eq!(
                row.violations().next(),
                road.admit(TRACE_NETWORK.minimums, body).err()
            );
        }
        // 单独编制时序号一律为零。加入其余五款后，按稳定标识仍能找回全部原行。
        let single = fleet(&[(name, width, front, rear)]);
        assert_eq!(single.ordinal(id).unwrap().raw(), 0);
        shifted += usize::from(ordinal.raw() != 0);
        let report = VehicleFitReport::new(&single, &revision);
        assert!(
            report
                .rows()
                .eq(rows.iter().filter(|r| r.profile == id).copied())
        );
        assert!(
            report
                .rows()
                .flat_map(|row| row.violations())
                .eq((0..7).flat_map(|_| errors.iter().copied()))
        );
        if errors.is_empty() {
            assert!(matches!(
                ResolvedVehicleProfiles::bind(&revision, Arc::new(single)),
                Err(ProfileClassError::UnknownClass { vehicle, .. }) if vehicle == id
            ));
        }
    }
    assert_eq!(shifted, cases.len() - 1);
}

#[test]
fn shared_internal_edge_distinguishes_path_tightening_from_an_inherited_limit() {
    let profiles =
        CheckedParticipantProfileSet::read(full_spatial_profiles().bytes(), LIMITS).unwrap();
    let road = TRACE_NETWORK.default_vehicle;
    let width = |width_mm| editing::DesignVehicle { width_mm, ..road };
    // A 从出口继承上限，B 单独声明。共用内部边取两条路径的较大值。
    for (exit_a, path_b, only_path) in [(1_900, 1_899, true), (1_899, 2_000, false)] {
        let output = compile_proof_case(ProofCase {
            trace_designs: Some(TraceDesigns {
                entry_a: road,
                exit_a: width(exit_a),
                path_b: width(path_b),
            }),
            ..Default::default()
        })
        .unwrap();
        let revision = read_network(&output);
        let report = VehicleFitReport::new(&profiles, &revision);
        let rows = report.rows().collect::<Vec<_>>();
        assert_eq!(rows.len(), 7);
        assert!(
            rows.iter()
                .all(|row| row.profile == profiles.profiles()[0].id())
        );
        let (lanes, paths) = rows.split_at(5);
        assert!(
            lanes
                .iter()
                .all(|row| matches!(row.target, Target::LaneEdge(_)))
        );
        assert_eq!(
            lanes.iter().flat_map(|row| row.violations()).count(),
            usize::from(!only_path)
        );
        assert_eq!(paths.iter().flat_map(|row| row.violations()).count(), 1);
        let lir = output.lir().unit();
        for row in paths {
            let Target::ManeuverPath { path, edges_fit } = row.target else {
                panic!("expected maneuver path");
            };
            let source = lir
                .maneuver_paths
                .iter()
                .find(|p| p.stable_id == path)
                .unwrap();
            let narrow = source.design_vehicle.width_mm == 1_899;
            assert_eq!(edges_fit, !narrow || only_path);
            assert_eq!(
                row.dimensions[0].check.maximum_mm,
                source.design_vehicle.width_mm
            );
            assert_eq!(
                row.dimensions[0].tightened_from_mm,
                (narrow && only_path).then_some(2_000)
            );
            let violation = narrow.then_some(DimensionError {
                field: DimensionField::Width,
                limit: DimensionLimit::Maximum,
                actual_mm: 1_900,
                bound_mm: 1_899,
            });
            assert!(row.violations().eq(violation));
        }
    }
}

#[test]
fn a_dedicated_internal_edge_can_fail_even_when_both_endpoints_fit() {
    let output = compile_proof_case(ProofCase {
        tool_path_width: Some(1_899),
        ..Default::default()
    })
    .unwrap();
    let revision = read_network(&output);
    let profiles =
        CheckedParticipantProfileSet::read(full_spatial_profiles().bytes(), LIMITS).unwrap();
    let failures: Vec<_> = VehicleFitReport::new(&profiles, &revision)
        .rows()
        .filter(|row| row.violations().next().is_some())
        .collect();
    let [edge, path] = failures.as_slice() else {
        panic!("expected only the internal edge and its path to fail");
    };
    let lir = output.lir().unit();
    let narrow = lir
        .maneuver_paths
        .iter()
        .find(|p| p.design_vehicle.width_mm == 1_899)
        .unwrap();
    let internal = lir.maneuver_path_edges[narrow.edges.as_usize_range().start + 1];
    assert_eq!(
        edge.target,
        Target::LaneEdge(lir.lane_edges[internal.index()].stable_id)
    );
    assert_eq!(
        path.target,
        Target::ManeuverPath {
            path: narrow.stable_id,
            edges_fit: false
        }
    );
    assert_eq!(path.dimensions[0].tightened_from_mm, Some(2_000));
}

#[test]
fn endpoint_component_sum_is_applied_before_detecting_a_tighter_path_length() {
    let output = compile_proof_case(ProofCase {
        trace_designs: Some(joint_length_designs()),
        ..Default::default()
    })
    .unwrap();
    let revision = read_network(&output);
    let profiles = fleet(&[("car", 1_800, 3_901, 1_000)]);
    let mut lengths = Vec::new();
    for row in VehicleFitReport::new(&profiles, &revision).rows() {
        if let Target::ManeuverPath { edges_fit, .. } = row.target {
            assert!(edges_fit);
            let length = row.dimensions[3];
            lengths.push((length.check.maximum_mm, length.tightened_from_mm));
            let expected = (length.check.maximum_mm == 4_900).then_some(DimensionError {
                field: DimensionField::Length,
                limit: DimensionLimit::Maximum,
                actual_mm: 4_901,
                bound_mm: 4_900,
            });
            assert!(row.violations().eq(expected));
        }
    }
    // A 两端均允许 5500，但进口前伸 4000 加出口后悬 1000 已把推导值降到 5000。
    // B 额外收紧至 4900，车长恰超过 1 毫米。
    lengths.sort_unstable();
    assert_eq!(lengths, [(4_900, Some(5_000)), (5_000, None)]);
}

// 在原有双流路口上增设第二个冲突区，两条流以相反的顺序通过这两个区。
fn with_second_zone(
    base: &editing::RoadEditingSourceModule,
    [a, b]: [PassageCoverage; 2],
    limits: &CompileProfile,
) -> editing::RoadEditingSourceModule {
    use editing::{ConflictPassageInput as Segment, RoadEditingDeclaration as Declaration};
    let mut builder = editing::RoadEditingSourceModuleBuilder::new(
        base.header().clone(),
        base.geometry_accuracy_profile(),
        base.geometry_direction_profile(),
        limits,
    )
    .unwrap();
    for alignment in base.road_alignments() {
        builder.add_alignment(alignment.clone()).unwrap();
    }
    let [region] = base.conflict_zone_regions() else {
        panic!("expected one zone")
    };
    let owners = region
        .conflict_zone()
        .owner_keys()
        .map(str::to_owned)
        .collect();
    let zone = editing::ConflictZoneReference::owner_scoped(owners, "second-zone").unwrap();
    for declaration in base.declarations() {
        let Declaration::ParticipantStream(stream) = declaration else {
            builder.add_declaration(declaration.clone()).unwrap();
            continue;
        };
        let [original] = stream.passages() else {
            panic!("expected one passage")
        };
        let middle = editing::PathAnchorInput::interior(1, 4.0).unwrap();
        let passages = match stream.participant_stream_key() {
            // A 晚进入第二个区。B 同时进入两区，但早离开第二个区。
            "conflict-stream-a" => vec![
                original.clone(),
                Segment::new(a, zone.clone(), middle, original.exit().clone()),
            ],
            "conflict-stream-b" => vec![
                Segment::new(b, zone.clone(), original.entry().clone(), middle),
                original.clone(),
            ],
            key => panic!("unexpected stream {key}"),
        };
        let amended = editing::ParticipantStreamInput::try_new(
            stream.participant_stream_key(),
            stream.junction().clone(),
            stream.maneuver_path().clone(),
            passages,
        )
        .unwrap();
        builder
            .add_declaration(Declaration::ParticipantStream(amended))
            .unwrap();
    }
    let second = editing::ConflictZoneInput::try_new(
        zone.local_key(),
        editing::JunctionReference::local(zone.owner_keys().next().unwrap()).unwrap(),
    )
    .unwrap();
    builder
        .add_declaration(Declaration::ConflictZone(second))
        .unwrap();
    builder.add_conflict_zone_region(region.clone()).unwrap();
    let second_region = editing::ConflictZoneRegionInput::try_new(
        zone,
        region.canonical_frame().clone(),
        region.min_y(),
        region.max_y(),
        region.ring_xz().to_vec(),
    )
    .unwrap();
    builder.add_conflict_zone_region(second_region).unwrap();
    builder.finish().unwrap()
}

fn compile_passages(
    origin: PassageOrigin,
    extra_zone: Option<[PassageCoverage; 2]>,
) -> CompilationOutput {
    let limits = fixture_profile();
    let needs_proof = origin == PassageOrigin::Tool
        || extra_zone.is_some_and(|sides| sides.iter().any(|p| p.origin == PassageOrigin::Tool));
    let case = ProofCase {
        tool: origin == PassageOrigin::Tool,
        proof: needs_proof.then(|| editing::PassageProof::pending("test-tool-v1", 1).unwrap()),
        tool_path_width: Some(1_899),
        wider: true,
        ..Default::default()
    };
    let base = proof_topology(&limits, None, None, None, case)
        .finish()
        .unwrap();
    let source = match extra_zone {
        Some(sides) => with_second_zone(&base, sides, &limits),
        None => base,
    };
    let document = source.header().source_document_key().to_owned();
    let mut bytes = editing::RoadEditingSourceWriter::new(&limits)
        .write(source)
        .unwrap();
    if needs_proof {
        bytes.bind_verified_passages(&document, &limits).unwrap();
    }
    let mut builder = CompilationUnitBuilder::new(limits);
    let input =
        editing::RoadEditingModuleInput::try_new(&document, bytes.as_bytes(), None).unwrap();
    builder.add_road_editing_module(input).unwrap();
    Compiler::new().compile(builder.build().unwrap()).unwrap()
}

#[test]
fn empty_fleet_preserves_each_passage_origin_and_protected_range() {
    let profiles = fleet(&[]);
    for origin in [PassageOrigin::Author, PassageOrigin::Tool] {
        let output = compile_passages(origin, None);
        let revision = read_network(&output);
        // 报告先离开作用域，两份受检输入仍在。
        let (rows, passages) = {
            let report = VehicleFitReport::new(&profiles, &revision);
            (report.rows(), report.passages())
        };
        assert_eq!(rows.count(), 0);
        let passages = passages.collect::<Vec<_>>();
        assert_eq!(passages.len(), 2);
        assert!(passages[0].stream < passages[1].stream);
        let lir = output.lir().unit();
        for stream in lir.participant_streams.iter() {
            let passage = passages
                .iter()
                .find(|p| p.stream == stream.stable_id)
                .unwrap();
            let path = &lir.maneuver_paths[stream.maneuver_path.index()];
            assert_eq!(passage.path, path.stable_id);
            assert_eq!(passage.zone, lir.conflict_zones[0].stable_id);
            assert_eq!(passage.coverage.origin, origin);
            assert!(passage.coverage.width_mm > path.design_vehicle.width_mm);
            let source = &lir.conflict_passages[stream.passages.as_usize_range().start];
            assert_eq!(passage.coverage, source.coverage);
        }
    }
}

#[test]
fn mixed_origins_follow_each_stream_in_path_order_through_lfca() {
    use PassageOrigin::{Author, Tool};
    let profiles = fleet(&[]);
    for [origin_a, origin_b] in [[Tool, Author], [Author, Tool]] {
        let a = PassageCoverage {
            origin: origin_a,
            width_mm: 2_100,
            front_mm: [1, 4_100],
            rear_mm: [0, 1_600],
        };
        let b = PassageCoverage {
            origin: origin_b,
            width_mm: 2_200,
            front_mm: [1, 4_200],
            rear_mm: [0, 1_700],
        };
        let output = compile_passages(Author, Some([a, b]));
        let revision = read_network(&output);
        let lir = output.lir().unit();
        let mut expected = Vec::new();
        for stream in &lir.participant_streams {
            let path = &lir.maneuver_paths[stream.maneuver_path.index()];
            let source = &lir.conflict_passages[stream.passages.as_usize_range()];
            let [first, second] = source else {
                panic!("expected two passages per stream")
            };
            match path.design_vehicle.width_mm {
                1_899 => assert_eq!(second.coverage, a),
                2_000 => assert_eq!(first.coverage, b),
                width => panic!("unexpected path width {width}"),
            }
            expected.extend(source.iter().map(|p| Passage {
                stream: stream.stable_id,
                path: path.stable_id,
                zone: lir.conflict_zones[p.conflict_zone.index()].stable_id,
                coverage: p.coverage,
            }));
        }
        // 稳定排序保留编译器给出的流内位置顺序；按冲突区标识排序会弄反其中一条流。
        expected.sort_by_key(|p| p.stream);
        assert_eq!(expected.len(), 4);
        assert_eq!(expected[0].zone, expected[3].zone);
        assert_eq!(expected[1].zone, expected[2].zone);
        assert_ne!(expected[0].zone, expected[1].zone);
        let actual = VehicleFitReport::new(&profiles, &revision).passages();
        assert_eq!(actual.collect::<Vec<_>>(), expected);
    }
}
