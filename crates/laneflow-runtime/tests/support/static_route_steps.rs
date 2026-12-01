use std::sync::Arc;

use laneflow_runtime::{
    RouteRegisterInput, SpawnError, VehicleSpawnInput, WorldConfig, WorldConfigInput,
};
use laneflow_static_contract::{LaneEdgeOrdinal, ManeuverPathOrdinal, ParticipantClassOrdinal};
use laneflow_static_network::{RouteStep, RouteStepError, SharedNetworkRevision};

use super::install_fixture;
use super::route_steps_fixture::{junction, ordinal};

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
                let steps: Vec<_> = traffic.route_steps(entry, class).unwrap().collect();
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
            .route_steps(LaneEdgeOrdinal::from_raw(u32::MAX), None)
            .err(),
        Some(RouteStepError::UnknownEdge)
    );
    assert_eq!(
        traffic
            .route_steps(dead_end, Some(ParticipantClassOrdinal::from_raw(u32::MAX)))
            .err(),
        Some(RouteStepError::UnknownClass)
    );
    assert_eq!(
        traffic.route_steps(internal, None).err(),
        Some(RouteStepError::InternalStart)
    );
    assert_eq!(
        traffic.route_steps(entry, freight).err(),
        Some(RouteStepError::StartDenied)
    );
    assert_eq!(traffic.route_steps(dead_end, freight).unwrap().next(), None);
    assert_eq!(traffic.route_steps(approach, freight).unwrap().next(), None);
    assert_eq!(
        traffic
            .route_steps(approach, None)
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
                .route_steps(from, class)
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
            .route_steps(entry, None)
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
                .route_steps(entry, Some(ordinal(&revision, "freight")))
                .unwrap()
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn registered_steps_agree_with_binding_at_entry_and_exit() {
    let revision = junction(false, None);
    let entry = ordinal(&revision, "entry");
    let profile = ordinal(&revision, "truck");
    let class = revision
        .traffic()
        .relations()
        .vehicle_profile(profile)
        .unwrap()
        .class();
    let allowed: Vec<_> = revision
        .traffic()
        .route_steps(entry, Some(class))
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
    for step in revision.traffic().route_steps(entry, None).unwrap() {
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
        let at_entry = world.spawn_vehicle(VehicleSpawnInput::new(profile, route, 0, 10_000, 0));
        if allowed.contains(&step) {
            at_entry.unwrap();
        } else {
            assert_eq!(at_entry, Err(SpawnError::AccessDenied));
            world
                .spawn_vehicle(VehicleSpawnInput::new(profile, route, exit, 10_000, 0))
                .unwrap();
        }
    }
}
