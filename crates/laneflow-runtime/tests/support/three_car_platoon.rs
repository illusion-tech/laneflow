use super::*;
use laneflow_runtime::{
    ConflictDecisionOutcome, ConflictPassageOccurrenceLocator, ConflictRouteAnchor,
    ExecutionConfig, SnapshotDigestLimits, StateDigest, TrafficTransitionAnchor,
    TrafficTransitionKind as Kind,
};
use std::num::NonZeroU32;

pub(super) fn recover(world: &TrafficWorld, workers: u32) -> TrafficWorld {
    let captured = world.capture_snapshot().unwrap();
    assert_eq!(
        deterministic_state_digest(&captured).unwrap(),
        world
            .direct_state_digest(SnapshotDigestLimits::new(16 * 1024 * 1024))
            .unwrap()
    );
    let snapshot = encode_lfrs(&captured);
    let restored = restore_lfrs(
        &snapshot,
        world.revision(),
        world.profiles().profile_set().clone(),
        world.committed_source().clone(),
        world.config(),
        ExecutionConfig::new(NonZeroU32::new(workers).unwrap()),
        SnapshotRestoreLimits::new(16 * 1024 * 1024, 4096),
    )
    .unwrap()
    .into_world();
    assert_eq!(encode_lfrs(&restored.capture_snapshot().unwrap()), snapshot);
    restored
}

#[derive(Debug, PartialEq)]
struct Frame {
    digest: StateDigest,
    decisions: Vec<(
        u32,
        ConflictRouteAnchor,
        Option<ConflictPassageOccurrenceLocator>,
        ConflictDecisionOutcome,
    )>,
    events: Vec<(u32, TrafficTransitionAnchor, Kind)>,
}

fn run(revision: Arc<SharedNetworkRevision>, workers: u32, cold: bool) -> Vec<Frame> {
    let config = WorldConfig::try_new(WorldConfigInput {
        vehicle_capacity: 3,
        route_capacity: 1,
        route_edge_occurrence_capacity: 3,
        route_conflict_occurrence_capacity: 1,
        fixed_delta_time_ms: 100,
    })
    .unwrap();
    let mut world = TrafficWorld::install(WorldInstallInput {
        profiles: compiled_profiles(&revision),
        config,
        execution: ExecutionConfig::new(NonZeroU32::new(workers).unwrap()),
        world_id: WorldId::new(1511),
        source: published_source(&revision, "fixture://three-car-platoon"),
        policy_selection: test_policy::selection(&revision),
        revision: revision.clone(),
    })
    .unwrap();
    let route = register_first_stream(&mut world);
    let profile = conflict_profile(&revision, "car");
    let mut trace = Vec::new();
    let mut crossed = Vec::new();
    let mut entered = Vec::new();
    let mut cleared = Vec::new();
    let mut acquired = Vec::new();
    let mut released = Vec::new();
    let mut removed = false;
    let mut saw_rear_alone = false;
    for tick in 0..600 {
        if [0, 35, 70].contains(&tick) {
            world
                .spawn_vehicle(VehicleSpawnInput::new(profile, route, 0, 0, 0).with_open_entrance())
                .unwrap();
        }
        world.step(TickInput::new(100)).unwrap();
        let events: Vec<_> = world
            .latest_transition_events()
            .iter()
            .map(|e| (e.vehicle_update_sequence(), e.anchor(), e.kind()))
            .collect();
        for &(sequence, _, kind) in &events {
            // 移除中车后，尾车在公开更新序列中的位置由 2 变为 1。
            let car = if removed && sequence == 1 {
                2
            } else {
                sequence
            };
            match kind {
                Kind::GateCrossed { .. } => {
                    if car > 0 {
                        assert!(entered.contains(&(car - 1)) && !cleared.contains(&(car - 1)));
                    }
                    crossed.push(car);
                }
                Kind::ReservationAcquired { .. } => acquired.push(car),
                Kind::ConflictEntered { .. } => entered.push(car),
                Kind::ConflictCleared { .. } => cleared.push(car),
                Kind::ReservationReleased { .. } => released.push(car),
                _ => {}
            }
        }
        trace.push(Frame {
            digest: world
                .direct_state_digest(SnapshotDigestLimits::new(16 * 1024 * 1024))
                .unwrap(),
            decisions: world
                .latest_conflict_decisions()
                .iter()
                .map(|d| {
                    (
                        d.vehicle_update_sequence(),
                        d.anchor(),
                        d.passage(),
                        d.outcome(),
                    )
                })
                .collect(),
            events,
        });
        if !removed && entered.len() == 3 {
            assert_eq!(crossed, [0, 1, 2]);
            assert_eq!(entered, [0, 1, 2]);
            assert_eq!(acquired, [0, 1, 2]);
            assert!(cleared.is_empty());
            assert!(released.is_empty());
            if cold {
                world = recover(&world, 4);
            }
            let [front, middle, rear] = *world.live_vehicles() else {
                panic!("expected three vehicles")
            };
            let held = [front, middle, rear].map(|car| world.conflict_reservation(car).unwrap());
            assert!(
                held.windows(2)
                    .all(|w| w[0].acquired_tick() < w[1].acquired_tick())
            );
            let removal = world.despawn_vehicle(middle).unwrap();
            assert_eq!(removal.vehicle, middle);
            assert_eq!(removal.conflict_release, Some(held[1]));
            assert!(world.vehicle(middle).is_none());
            assert!(world.conflict_reservation(middle).is_none());
            assert_eq!(world.conflict_reservation(front), Some(held[0]));
            assert_eq!(world.conflict_reservation(rear), Some(held[2]));
            if cold {
                world = recover(&world, 2);
            }
            removed = true;
        }
        if removed && !saw_rear_alone && released.as_slice() == [0] {
            let cars = world.live_vehicles();
            assert!(world.conflict_reservation(cars[0]).is_none());
            assert!(world.conflict_reservation(cars[1]).is_some());
            if cold {
                world = recover(&world, 4);
            }
            saw_rear_alone = true;
        }
        if removed && released.len() == 2 {
            assert!(saw_rear_alone);
            assert_eq!(cleared, [0, 2]);
            assert_eq!(released, [0, 2]);
            assert!(
                world
                    .live_vehicles()
                    .iter()
                    .all(|&v| world.conflict_reservation(v).is_none())
            );
            return trace;
        }
    }
    panic!("incomplete platoon: crossed={crossed:?} entered={entered:?} released={released:?}");
}

#[test]
fn three_car_passage_survives_middle_removal_restore_and_worker_changes() {
    let revision =
        compile_road_editing_revision(conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.0,
            ConflictPolicyFixture {
                // 区间足以容纳三辆按正常跟车间距驶入的车，出口也留足逐车腾让空间。
                close_internal_m: 240.,
                clearance: Some((1, 180.)),
                ..Default::default()
            },
        ));
    let reference = run(revision.clone(), 1, false);
    for actual in [run(revision.clone(), 4, false), run(revision, 1, true)] {
        assert_eq!(actual.len(), reference.len());
        for (index, (actual, expected)) in actual.iter().zip(&reference).enumerate() {
            assert_eq!(actual, expected, "tick {}", index + 1);
        }
    }
}
