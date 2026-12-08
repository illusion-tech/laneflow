use std::sync::Arc;

use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_runtime::{
    ConflictDecisionOutcome, ConflictNoGrantReason, PolicyPin, RouteRegisterInput,
    SnapshotRestoreLimits, TickInput, VehicleSpawnInput, VehicleStatus, WorldConfigInput,
    WorldPolicySelection, encode_lfrs, restore_lfrs,
};
use laneflow_static_contract::{
    EntityKind, ManeuverPathOrdinal, RightOfWayPolicySetId, VehicleProfileOrdinal,
};
use laneflow_static_network::{SharedNetworkRevision, SpatialBuildOption};

use super::*;
use crate::{
    audit::world::install,
    convert::{
        routes::compiled::{checked_revision_with_spatial, edge_ordinal},
        topology::{TopologyConvertOptions, convert_static_with_due},
    },
};

#[test]
#[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3"]
fn lust_6338_fork_and_28494_merge_readback() {
    let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
    let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
    let mut network = parse_sumo_network_xml(source.net_xml()).expect("source network");
    slice_source_owners(&mut network, &["-6338", "-28494"]);
    assert!(network.connections.iter().all(|row| row.tl_id.is_none()));
    network.tl_logics.clear();
    let profiles =
        VehicleProfiles::read_verified(source.source(), Delivery::Executable).expect("profiles");
    let options = TopologyConvertOptions {
        direction_profile: GeometryDirectionProfile::Compact5Deg,
        require_lust_location_anchors: true,
        regenerate_junction_geometry: true,
        ..Default::default()
    };
    let artifact = convert_static_with_due(
        &network,
        &[],
        &profiles,
        &[],
        &options,
        source.report_source().clone(),
    )
    .expect("joint production fork and merge")
    .topology;
    let revision =
        checked_revision_with_spatial(&artifact.network_lfca, SpatialBuildOption::RetainAvailable)
            .unwrap();
    let traffic = revision.traffic();
    let counts = traffic.entity_counts();
    assert_eq!(counts.count(EntityKind::ManeuverPath), 4);
    assert_eq!(counts.count(EntityKind::ManeuverGate), 2);
    assert_eq!(counts.count(EntityKind::ParticipantStream), 2);
    assert_eq!(counts.count(EntityKind::ConflictZone), 1);
    assert_eq!(counts.count(EntityKind::VehicleProfile), 6);
    assert_eq!(artifact.junction_regeneration.len(), 4);
    let entry = edge_ordinal(&revision, "sumo:-31620_0").unwrap();
    let exits = ["sumo:-30356_0", "sumo:-32262_0"].map(|id| edge_ordinal(&revision, id).unwrap());
    let maneuvers = traffic.maneuvers();
    let rows: Vec<_> = (0..4)
        .map(|index| {
            maneuvers
                .maneuver_path(ManeuverPathOrdinal::from_raw(index))
                .unwrap()
        })
        .filter(|row| row.edges().first() == Some(&entry))
        .collect();
    let [left, right] = rows.as_slice() else {
        panic!("the joint artifact must contain both fork branches");
    };
    let rows = [left, right];
    assert!(
        rows.iter()
            .all(|row| row.edges().len() == 4 && row.edges()[0] == entry)
    );
    assert_eq!(rows[0].edges()[1], rows[1].edges()[1]);
    assert_ne!(rows[0].edges()[2], rows[1].edges()[2]);
    assert!(
        exits
            .iter()
            .all(|id| rows.iter().any(|row| row.edges().last() == Some(id)))
    );

    let routes = rows.map(|row| row.edges());
    for lead_path in 0..2 {
        replay(&revision, routes, lead_path, lead_path, false);
        let ordinary = replay(&revision, routes, lead_path, 1 - lead_path, false);
        let restored = replay(&revision, routes, lead_path, 1 - lead_path, true);
        assert_eq!(ordinary, restored);
    }
}

fn replay(
    revision: &Arc<SharedNetworkRevision>,
    paths: [&[laneflow_static_contract::LaneEdgeOrdinal]; 2],
    lead_path: usize,
    follow_path: usize,
    restore: bool,
) -> Vec<[u32; 6]> {
    let traffic = revision.traffic();
    let lengths = traffic.lane_lengths_millimetres();
    let path_lengths = paths.map(|path| {
        path.iter()
            .map(|edge| lengths[edge.index()])
            .collect::<Vec<_>>()
    });
    let gate = path_lengths[0][0];
    let fork = gate + path_lengths[0][1];
    let station = |index: u32, at: u32, path: usize| {
        at + path_lengths[path][..index as usize].iter().sum::<u32>()
    };
    let profile = (0..6)
        .map(VehicleProfileOrdinal::from_raw)
        .find(|&id| traffic.relations().vehicle_profile(id).unwrap().length_mm() == 7000)
        .unwrap();
    let approach_speed = traffic.lane_speed_limits_millimetres_per_second()[paths[0][0].index()];
    let policy = RightOfWayPolicySetId::from_untyped(
        derive_canonical_stable_id_v1(
            EntityKind::RightOfWayPolicySet,
            crate::output::emit::LUST_NAMESPACE,
            "sumo-unsignalized-yield",
        )
        .unwrap(),
    );
    let mut world = install(
        revision,
        WorldPolicySelection::Pinned(PolicyPin { policy }),
        WorldConfigInput {
            vehicle_capacity: 4,
            route_capacity: 4,
            route_edge_occurrence_capacity: 128,
            route_conflict_occurrence_capacity: 64,
            fixed_delta_time_ms: 100,
        },
    )
    .unwrap();
    let registered = paths.map(|path| {
        world
            .register_route(RouteRegisterInput::new(path.to_vec()))
            .unwrap()
    });
    let mut leader = world
        .spawn_vehicle(
            VehicleSpawnInput::new(profile, registered[lead_path], 0, fork - 8_000, 0)
                .with_open_entrance(),
        )
        .unwrap();
    let mut follower = None;
    let mut blocked = false;
    let mut saw_reservation = false;
    let mut followed_at_fork = None;
    let mut restored = false;
    let mut track = Vec::new();
    for tick in 1..=1200 {
        world.step(TickInput::new(100)).unwrap();
        let lead = world.vehicle(leader).unwrap();
        let a = station(lead.route_edge_index(), lead.progress_mm(), lead_path);
        let active = world.conflict_reservation(leader).is_some();
        saw_reservation |= active;
        if follower.is_none() && a >= fork + 7_000 {
            follower = Some(
                world
                    .spawn_vehicle(
                        VehicleSpawnInput::new(
                            profile,
                            registered[follow_path],
                            0,
                            fork - 6_000,
                            approach_speed,
                        )
                        .with_open_entrance(),
                    )
                    .unwrap(),
            );
        }
        let Some(follower_handle) = follower else {
            continue;
        };
        let follow = world.vehicle(follower_handle).unwrap();
        let b = station(follow.route_edge_index(), follow.progress_mm(), follow_path);
        let denied = world.latest_conflict_decisions().iter().any(|decision| {
            decision.vehicle() == follower_handle
                && decision.outcome()
                    == ConflictDecisionOutcome::NoGrant(ConflictNoGrantReason::ConflictOccupied)
        });
        let active_follower = world.conflict_reservation(follower_handle).is_some();
        track.push([
            a,
            b,
            lead.speed_mm_s(),
            follow.speed_mm_s(),
            u32::from(active),
            u32::from(active_follower),
        ]);
        if lead_path != follow_path && active {
            assert!(b <= gate && !active_follower);
        }
        if b > fork {
            followed_at_fork.get_or_insert(tick);
        }
        blocked |= denied;
        if restore && denied && !restored {
            let snapshot = world.capture_snapshot().unwrap();
            world = restore_lfrs(
                &encode_lfrs(&snapshot),
                world.revision(),
                world.committed_source().clone(),
                world.config(),
                world.execution_config(),
                SnapshotRestoreLimits::new(16 << 20, 4 << 10),
            )
            .unwrap()
            .into_world();
            leader = *world
                .live_vehicles()
                .iter()
                .find(|&&id| world.conflict_reservation(id).is_some())
                .unwrap();
            follower = world
                .live_vehicles()
                .iter()
                .copied()
                .find(|&id| id != leader);
            restored = true;
        }
        if lead.status() == VehicleStatus::Completed && follow.status() == VehicleStatus::Completed
        {
            assert!(saw_reservation);
            if lead_path == follow_path {
                assert!(!blocked);
                assert_eq!(followed_at_fork, Some(43));
            } else {
                assert!(blocked && (!restore || restored));
            }
            return track;
        }
    }
    panic!("both vehicles must finish the published route");
}
