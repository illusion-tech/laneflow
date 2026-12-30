use laneflow_urban_generator::{
    Catalog, Direction, Layout, Scale, UrbanConfig, compare_artifacts, generate,
};

#[test]
fn profile_geometry_error_retains_the_urban_profile_key() {
    use laneflow_compiler::VehicleGeometryConfigError;
    use laneflow_static_contract::RoadVehicleGeometryField;
    use laneflow_urban_generator::Error;

    let input = include_str!("../../../examples/config/cn-urban.toml");
    let incomplete = input.replace("wheelbase_m = 2.6", "");
    let Error::ProfileGeometry { profile, source } = UrbanConfig::parse(&incomplete).unwrap_err()
    else {
        panic!("expected a structured geometry error");
    };
    assert_eq!(profile, "car");
    assert_eq!(
        source,
        VehicleGeometryConfigError::MissingField(RoadVehicleGeometryField::Wheelbase)
    );

    let typo = input.replace("wheelbase_m = 2.6", "wheelbases_m = 2.6");
    assert!(matches!(UrbanConfig::parse(&typo), Err(Error::Decode(_))));
}

#[test]
fn connected_fixture_delivers_repeatable_installable_artifacts_and_caller_routes() {
    let config =
        UrbanConfig::parse(include_str!("../../../examples/config/cn-urban.toml")).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("a");
    let b = temp.path().join("b");
    let first = generate(&config, Scale::Fixture, &a, None).unwrap();
    assert_eq!(
        first.compile_limits,
        laneflow_compiler::CompileProfile::single_network_1m_stable_entities().profile_id()
    );
    let frozen: toml::Table =
        toml::from_str(include_str!("../fixtures/v1/fixture/manifest.toml")).unwrap();
    assert_eq!(
        frozen["network_revision"].as_str(),
        Some(first.network_revision.as_str())
    );
    for (name, file) in &first.files {
        assert_eq!(
            frozen["files"][name]["sha256"].as_str(),
            Some(file.sha256.as_str()),
            "{name}"
        );
        assert_eq!(
            frozen["files"][name]["bytes"].as_integer(),
            Some(file.bytes as i64),
            "{name}"
        );
    }
    // 不匹配时三档清单都要重新生成，这里只重建最小的一档。
    for (field, bytes) in [
        (
            "shared_headless_retained_bytes",
            first.shared_headless_retained_bytes,
        ),
        (
            "shared_spatial_retained_bytes",
            first.shared_spatial_retained_bytes,
        ),
    ] {
        assert_eq!(frozen[field].as_integer(), Some(bytes as i64), "{field}");
    }
    assert_roads_admit_short_cars(&std::fs::read(a.join("network.lfca")).unwrap());
    let second = generate(&config, Scale::Fixture, &b, None).unwrap();
    assert_eq!(first.network_revision, second.network_revision);
    compare_artifacts(&a, &b).unwrap();
    assert_eq!(first.lir_counts["canonical_frames"], 1);
    assert_eq!(first.lir_counts["participant_classes"], 1);
    assert!(!first.lir_counts.contains_key("vehicle_profiles"));
    let profiles = laneflow_static_network::CheckedParticipantProfileSet::read(
        &std::fs::read(a.join("profiles.lfps")).unwrap(),
        laneflow_static_network::FormatLimits::HARD,
    )
    .unwrap();
    assert_eq!(profiles.profiles().len(), 3);
    assert_eq!(first.lir_counts["parking_spaces"], 40);
    assert!(first.parking_capacity_by_tile.values().all(|&n| n >= 750));
    let catalog: Catalog =
        toml::from_str(&std::fs::read_to_string(a.join("routes.toml")).unwrap()).unwrap();
    assert_eq!(
        catalog.profile_set_id,
        format!("{:x}", profiles.id().as_digest())
    );
    assert!(catalog.routes.iter().any(|r| r.category == "cross-tile"));
    // 即使清单没变，也必须发现独立配置集中的逐字节差异。
    let mut drift = std::fs::read(b.join("profiles.lfps")).unwrap();
    drift[0] ^= 1;
    std::fs::write(b.join("profiles.lfps"), drift).unwrap();
    assert!(compare_artifacts(&a, &b).is_err());
    for mode in ["ProtectedGroup", "PermissiveGroup", "Uncontrolled"] {
        assert!(catalog.movements.iter().any(|m| m.control == mode));
    }
    assert!(catalog.movements.iter().any(|m| m.waiting));
    assert!(
        catalog
            .movements
            .iter()
            .any(|m| m.entry == Direction::West && m.exit == Direction::North && m.turn == "Left")
    );
    for program in &catalog.signals {
        assert!(program.offset_ms < program.cycle_ms);
        assert!(
            program
                .phases
                .iter()
                .all(|p| p.duration_ms > 0 && p.duration_ms % 528 == 0)
        );
    }
    for target in &catalog.parking {
        for anchor in target.entries.iter().chain(&target.exits) {
            let route = catalog
                .routes
                .iter()
                .find(|r| r.key == anchor.route)
                .unwrap();
            assert_eq!(
                route.edge_keys[anchor.route_edge_index as usize],
                anchor.edge
            );
            assert_eq!(
                anchor.virtual_anchor_index.is_some(),
                target.kind == "virtual"
            );
        }
    }
}

/// 尺寸范围属于道路：上限取三款车型的包络，两项下限不挡短车。
fn assert_roads_admit_short_cars(lfca: &[u8]) {
    use laneflow_static_contract::{
        DesignVehicle, EntityKind, LaneEdgeOrdinal, ManeuverPathOrdinal, VehicleDimensions,
        VehicleMinimums,
    };
    use laneflow_static_network::{
        FormatLimits, SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
        build_shared_network_revision,
    };

    let revision = build_shared_network_revision(
        laneflow_format::check_canonical_network_input(lfca, FormatLimits::HARD).unwrap(),
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 64 * 1_024 * 1_024),
        ),
    )
    .unwrap();
    let traffic = revision.traffic();
    let minimums = traffic.vehicle_minimums();
    assert_eq!(
        minimums,
        VehicleMinimums {
            front_mm: 1,
            rear_mm: 0,
        }
    );
    let count = |kind| traffic.entity_counts().count(kind);
    let edges = (0..count(EntityKind::LaneEdge))
        .map(|i| traffic.lane_design(LaneEdgeOrdinal::from_raw(i)).unwrap());
    let paths = (0..count(EntityKind::ManeuverPath)).map(|i| {
        traffic
            .path_design(ManeuverPathOrdinal::from_raw(i))
            .unwrap()
    });
    for design in edges.chain(paths) {
        assert_eq!(
            design,
            DesignVehicle {
                width_mm: 2_050,
                front_mm: 4_850,
                rear_mm: 1_150,
                length_mm: 6_000,
            }
        );
        for (width, length, rear) in [
            (1_600, 2_700, 400),
            (1_700, 3_600, 600),
            (2_050, 6_000, 1_150),
        ] {
            let body = VehicleDimensions::new(width, length, rear).unwrap();
            design.admit(minimums, body).unwrap();
        }
    }
}

#[test]
fn both_scales_use_the_accepted_integer_layout_and_reciprocal_ports() {
    for (scale, cells, columns) in [
        (Scale::TenThousand, 100, 5),
        (Scale::HundredThousand, 1_000, 15),
    ] {
        let layout = Layout::new(scale);
        assert_eq!(layout.cells.len(), cells);
        assert_eq!(layout.tile_columns, columns);
        for cell in &layout.cells {
            for arm in Direction::ALL {
                if let Some(other) = layout.neighbour(cell, arm) {
                    assert_eq!(
                        layout.neighbour(other, arm.opposite()).unwrap().index,
                        cell.index
                    );
                }
            }
        }
    }
}

#[test]
fn explicit_profile_is_preserved_and_never_upgraded() {
    use laneflow_compiler::{
        CompileProfile, PortableDiffBase, PortableEmissionProvenance, emit_portable_candidate,
    };
    use laneflow_format::FormatLimits;
    use laneflow_urban_generator::{compile_source, generate_source};

    let config =
        UrbanConfig::parse(include_str!("../../../examples/config/cn-urban.toml")).unwrap();
    let provenance = PortableEmissionProvenance::try_new("profile-selection-regression").unwrap();
    let mut artifacts = Vec::new();
    for profile in [
        CompileProfile::single_network_10k_stable_entities(),
        CompileProfile::single_network_1m_stable_entities(),
    ] {
        let expected_id = profile.profile_id();
        let source = generate_source(&config, Scale::Fixture, profile).unwrap();
        let output = compile_source(&source).unwrap();
        assert_eq!(output.compile_profile_id(), expected_id);
        let candidate = emit_portable_candidate(
            &output,
            &provenance,
            FormatLimits::HARD,
            PortableDiffBase::Genesis,
        )
        .unwrap();
        artifacts.push((
            candidate.canonical_artifact().bytes().to_vec(),
            candidate.source_map().bytes().to_vec(),
            candidate.semantic_diff().bytes().to_vec(),
        ));
    }
    assert_eq!(artifacts[0], artifacts[1]);
    let result = generate_source(
        &config,
        Scale::TenThousand,
        CompileProfile::single_network_10k_stable_entities(),
    )
    .and_then(|source| compile_source(&source));
    let error = result.err().expect("capacity must not silently upgrade");
    assert!(
        error.to_string().contains("LF-COMP-RESOURCE-LIMIT"),
        "{error}"
    );
}
