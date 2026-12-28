use std::sync::Arc;

use laneflow_runtime::{
    RouteRegisterInput, SpawnError, VehicleSpawnInput, WorldConfig, WorldConfigInput,
};
use laneflow_static_contract::{
    DimensionField, LaneEdgeOrdinal, ManeuverPathOrdinal, ParticipantClassOrdinal,
    VehicleDimensions,
};
use laneflow_static_network::{RouteStep, RouteStepError, SharedNetworkRevision};

use super::install_fixture;
use super::route_steps_fixture::{junction, junction_with_limits, ordinal};

fn path_for(revision: &SharedNetworkRevision, suffix: &[LaneEdgeOrdinal]) -> ManeuverPathOrdinal {
    let maneuvers = revision.traffic().maneuvers();
    let entry = ordinal(revision, "entry");
    (0..maneuvers.maneuver_path_count())
        .map(ManeuverPathOrdinal::from_raw)
        .find(|&path| {
            maneuvers.maneuver_path(path).unwrap().edges().split_first() == Some((&entry, suffix))
        })
        .expect("complete fixture path")
}

#[test]
fn ordinary_then_complete_maneuvers_in_canonical_order() {
    let forward = junction(false, None);
    let reverse = junction(true, None);
    let edge = |key| ordinal::<laneflow_static_contract::LaneEdgeKind>(&forward, key);
    let mut ordinary = [edge("ordinary-a"), edge("ordinary-b")];
    ordinary.sort_unstable();
    let short = ["shared", "short", "exit"].map(edge);
    let long = ["shared", "long", "shared", "long", "exit"].map(edge);
    let direct = [edge("direct-exit")];
    let mut paths = [
        (path_for(&forward, &short), short.as_slice()),
        (path_for(&forward, &long), long.as_slice()),
        (path_for(&forward, &direct), direct.as_slice()),
    ];
    paths.sort_unstable_by_key(|(path, _)| *path);
    let mut expected: Vec<_> = ordinary.map(RouteStep::Ordinary).into();
    expected.extend(paths.map(|(path, append_edges)| RouteStep::Maneuver { path, append_edges }));
    let detour = path_for(&forward, &long);
    let freight: Vec<_> = expected
        .iter()
        .copied()
        .filter(|step| match step {
            RouteStep::Ordinary(_) => true,
            RouteStep::Maneuver { path, .. } => *path == detour,
        })
        .collect();
    for revision in [&forward, &reverse] {
        let traffic = revision.traffic();
        let entry = ordinal(revision, "entry");
        for (class, wanted) in [
            (None, &expected),
            (Some(ordinal(revision, "road-user")), &expected),
            (Some(ordinal(revision, "freight")), &freight),
        ] {
            for _ in 0..2 {
                let steps: Vec<_> = traffic.route_steps(entry, class, None).unwrap().collect();
                assert_eq!(&steps, wanted);
                for step in steps {
                    if let RouteStep::Maneuver { path, append_edges } = step {
                        let canonical = traffic.maneuvers().maneuver_path(path).unwrap().edges();
                        assert!(std::ptr::eq(append_edges, &canonical[1..]));
                    }
                }
            }
        }
    }
}

#[test]
fn input_errors_and_filtered_dead_ends_are_distinct() {
    let revision = junction(false, Some("entry"));
    let traffic = revision.traffic();
    let entry = ordinal(&revision, "entry");
    let freight = Some(ordinal(&revision, "freight"));
    let approach = ordinal(&revision, "approach");
    let dead_end = ordinal(&revision, "exit");
    let internal = ordinal(&revision, "shared");
    assert_eq!(
        traffic
            .route_steps(LaneEdgeOrdinal::from_raw(u32::MAX), None, None)
            .err(),
        Some(RouteStepError::UnknownEdge)
    );
    assert_eq!(
        traffic
            .route_steps(
                dead_end,
                Some(ParticipantClassOrdinal::from_raw(u32::MAX)),
                None
            )
            .err(),
        Some(RouteStepError::UnknownClass)
    );
    assert_eq!(
        traffic.route_steps(internal, None, None).err(),
        Some(RouteStepError::InternalStart)
    );
    assert_eq!(
        traffic.route_steps(entry, freight, None).err(),
        Some(RouteStepError::StartDenied)
    );
    assert_eq!(
        traffic.route_steps(dead_end, freight, None).unwrap().next(),
        None
    );
    assert_eq!(
        traffic.route_steps(approach, freight, None).unwrap().next(),
        None
    );
    assert_eq!(
        traffic
            .route_steps(approach, None, None)
            .unwrap()
            .collect::<Vec<_>>(),
        [RouteStep::Ordinary(entry)]
    );
}

#[test]
fn ordinary_network_uses_the_same_public_query() {
    let revision = super::compile_exit_topology_revision();
    let traffic = revision.traffic();
    assert_eq!(traffic.maneuvers().maneuver_path_count(), 0);
    let from = ordinal(&revision, "loop");
    let expected = [RouteStep::Ordinary(ordinal(&revision, "middle"))];
    for class in [None, Some(ordinal(&revision, "road-user"))] {
        assert_eq!(
            traffic
                .route_steps(from, class, None)
                .unwrap()
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn each_denied_edge_removes_just_the_steps_using_it() {
    for denied in ["ordinary-a", "shared", "long", "exit"] {
        let revision = junction(false, Some(denied));
        let traffic = revision.traffic();
        let entry = ordinal(&revision, "entry");
        let denied_edge = ordinal(&revision, denied);
        let long =
            ["shared", "long", "shared", "long", "exit"].map(|name| ordinal(&revision, name));
        let detour = path_for(&revision, &long);
        let expected: Vec<_> = traffic
            .route_steps(entry, None, None)
            .unwrap()
            .filter(|step| match step {
                RouteStep::Ordinary(edge) => *edge != denied_edge,
                RouteStep::Maneuver { path, append_edges } => {
                    *path == detour && !append_edges.contains(&denied_edge)
                }
            })
            .collect();
        assert_eq!(
            traffic
                .route_steps(entry, Some(ordinal(&revision, "freight")), None)
                .unwrap()
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn dimensions_are_checked_before_search_including_same_edge_trips() {
    for invalid in [
        (0, 3600, 900, 4500),
        (1800, 0, 900, 900),
        (1800, 3600, 900, 4501),
        (1800, u32::MAX, 2, 1),
    ] {
        assert!(VehicleDimensions::from_parts(invalid.0, invalid.1, invalid.2, invalid.3).is_err());
    }
    let revision = junction_with_limits(false, None, Some("ordinary-a"), None);
    let dead_end = ordinal(&revision, "ordinary-a");
    let traffic = revision.traffic();
    let exact = VehicleDimensions::from_parts(1800, 3600, 900, 4500).unwrap();
    assert!(
        traffic
            .route_steps(dead_end, None, Some(exact))
            .unwrap()
            .next()
            .is_none()
    );
    for (body, expected) in [
        (
            VehicleDimensions::new(1801, 4500, 900),
            DimensionField::Width,
        ),
        (
            VehicleDimensions::new(1800, 4901, 900),
            DimensionField::Front,
        ),
        (
            VehicleDimensions::new(1800, 4500, 1501),
            DimensionField::Rear,
        ),
        (
            VehicleDimensions::new(1800, 5001, 1200),
            DimensionField::Length,
        ),
    ] {
        assert!(matches!(
            traffic.route_steps(dead_end, None, Some(body.unwrap())),
            Err(RouteStepError::StartDimensionsDenied(e)) if e.field == expected
        ));
    }
}

#[test]
fn dimensions_filter_each_path_and_each_edge_without_reopening_a_direct_maneuver() {
    let wide = Some(VehicleDimensions::new(1801, 4500, 900).unwrap());
    let exact = Some(VehicleDimensions::new(1800, 4500, 900).unwrap());
    for (edge, path, ordinary, paths) in [
        (Some("ordinary-a"), None, 1, vec![1, 3, 5]),
        (None, Some("direct"), 2, vec![3, 5]),
        (None, Some("shortcut"), 2, vec![1, 5]),
        (None, Some("detour"), 2, vec![1, 3]),
        (Some("direct-exit"), None, 2, vec![3, 5]),
        (Some("exit"), None, 2, vec![1]),
    ] {
        let revision = junction_with_limits(false, None, edge, path);
        let entry = ordinal(&revision, "entry");
        let steps = |body| revision.traffic().route_steps(entry, None, body).unwrap();
        assert!(steps(None).eq(steps(exact)));
        let mut lengths = Vec::new();
        let mut count = 0;
        for step in steps(wide) {
            match step {
                RouteStep::Ordinary(_) => count += 1,
                RouteStep::Maneuver { append_edges, .. } => lengths.push(append_edges.len()),
            }
        }
        lengths.sort_unstable();
        assert_eq!((count, lengths), (ordinary, paths), "{edge:?} {path:?}");
    }
}

#[test]
fn registered_steps_agree_with_binding_at_entry_and_exit() {
    for revision in [
        junction(false, None),
        junction_with_limits(false, None, None, Some("detour")),
    ] {
        let entry = ordinal(&revision, "entry");
        let profiles = laneflow_static_network::ResolvedVehicleProfiles::bind(
            &revision,
            crate::compiled_profiles(&revision),
        )
        .unwrap();
        let stable = laneflow_compiler::derive_canonical_stable_id_v1(
            laneflow_static_contract::EntityKind::VehicleProfile,
            "city/runtime-coverage",
            "truck",
        )
        .unwrap();
        let profile = profiles
            .profile_set()
            .ordinal(laneflow_static_contract::VehicleProfileId::from_untyped(
                stable,
            ))
            .unwrap();
        let vehicle = profiles.get(profile).unwrap();
        let class = vehicle.class();
        let body = VehicleDimensions::new(
            vehicle.geometry().width_mm,
            vehicle.length_mm(),
            vehicle.geometry().rear_overhang_mm,
        )
        .unwrap();
        let access: Vec<_> = revision
            .traffic()
            .route_steps(entry, Some(class), None)
            .unwrap()
            .collect();
        let allowed: Vec<_> = revision
            .traffic()
            .route_steps(entry, Some(class), Some(body))
            .unwrap()
            .collect();
        let config = WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 1,
            route_capacity: 1,
            route_edge_occurrence_capacity: 16,
            route_conflict_occurrence_capacity: 0,
            fixed_delta_time_ms: 100,
        })
        .unwrap();
        for step in revision.traffic().route_steps(entry, None, None).unwrap() {
            let mut world = install_fixture(Arc::clone(&revision), config).unwrap();
            let mut edges = vec![entry];
            match step {
                RouteStep::Ordinary(next) => edges.push(next),
                RouteStep::Maneuver { append_edges, .. } => edges.extend_from_slice(append_edges),
            }
            let exit = u32::try_from(edges.len() - 1).unwrap();
            let route = world
                .register_route(RouteRegisterInput::new(edges))
                .unwrap();
            let at_entry =
                world.spawn_vehicle(VehicleSpawnInput::new(profile, route, 0, 10_000, 0));
            if allowed.contains(&step) {
                at_entry.unwrap();
            } else {
                if access.contains(&step) {
                    assert!(matches!(at_entry, Err(SpawnError::VehicleDesign(_))));
                } else {
                    assert_eq!(at_entry, Err(SpawnError::AccessDenied));
                }
                world
                    .spawn_vehicle(VehicleSpawnInput::new(profile, route, exit, 10_000, 0))
                    .unwrap();
            }
        }
    }
}
