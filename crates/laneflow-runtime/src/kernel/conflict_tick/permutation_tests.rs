use std::cell::Cell;
use std::num::NonZeroU32;

thread_local! {
    // 仅协调器在规范排序前读写。分别计数真正被置换的候选批和决定批。
    static ORDER: Cell<(bool, usize, usize)> = const { Cell::new((false, 0, 0)) };
}

pub(super) fn permute<T>(rows: &mut [T], proposals: bool) {
    let (enabled, candidates, decisions) = ORDER.get();
    if enabled && rows.len() > 1 {
        if proposals {
            rows.reverse();
        } else {
            rows.rotate_left(1);
        }
        ORDER.set((
            enabled,
            candidates + usize::from(proposals),
            decisions + usize::from(!proposals),
        ));
    }
}

struct ResetOrder;

impl Drop for ResetOrder {
    fn drop(&mut self) {
        ORDER.set((false, 0, 0));
    }
}

#[test]
fn competing_gate_winner_events_and_digest_survive_proposal_and_decision_permutations() {
    let run = |workers, permuted| {
        use crate::{
            RouteRegisterInput, VehicleSpawnInput, WorldConfig, WorldConfigInput, WorldId,
            WorldInstallInput,
        };
        use laneflow_static_contract::{ParticipantStreamOrdinal, VehicleProfileOrdinal};
        let revision = crate::admin::cutover_migration::tests::conflict_scale_revision();
        let sample =
            crate::admin::cutover_migration::tests::conflict_scale_world(revision.clone(), 1);
        let mut world = crate::TrafficWorld::install(WorldInstallInput {
            profiles: sample.profiles().profile_set().clone(),
            world_id: WorldId::new(151111),
            source: sample.committed_source().clone(),
            policy_selection: sample.policy_selection(),
            revision: revision.clone(),
            execution: crate::ExecutionConfig::new(NonZeroU32::new(workers).unwrap()),
            config: WorldConfig::try_new(WorldConfigInput {
                vehicle_capacity: 3,
                route_capacity: 2,
                route_edge_occurrence_capacity: 8,
                route_conflict_occurrence_capacity: 2,
                fixed_delta_time_ms: 100,
            })
            .unwrap(),
        })
        .unwrap();
        for i in 0..2 {
            let stream = revision
                .conflict()
                .participant_stream(ParticipantStreamOrdinal::from_raw(i))
                .unwrap();
            let edges = revision
                .traffic()
                .maneuvers()
                .maneuver_path(stream.maneuver_path())
                .unwrap()
                .edges();
            let boundary = world.traffic().lane_lengths_millimetres()[edges[0].index()];
            let route = world
                .register_route(RouteRegisterInput::new(edges.to_vec()))
                .unwrap();
            world
                .state
                .place_existing_active_vehicle(
                    VehicleSpawnInput::new(
                        VehicleProfileOrdinal::from_raw(0),
                        route,
                        0,
                        boundary,
                        10_000,
                    )
                    .with_open_entrance(),
                )
                .unwrap();
        }
        let mut touched = (0, 0);
        let mut trace = Vec::new();
        let mut granted = false;
        for _ in 0..24 {
            let (_, proposals, containers) =
                world.execution.run(&mut world.state, |state, resources| {
                    ORDER.set((permuted, 0, 0));
                    let _reset = ResetOrder;
                    state
                        .step(crate::TickInput::new(100), Some(resources))
                        .unwrap();
                    ORDER.get()
                });
            touched.0 += proposals;
            touched.1 += containers;
            let decisions = world.latest_conflict_decisions().to_vec();
            granted |= decisions
                .iter()
                .any(|d| d.outcome() == crate::ConflictDecisionOutcome::Granted);
            trace.push((
                world.capture_snapshot().unwrap(),
                decisions,
                world.latest_transition_events().to_vec(),
                world
                    .direct_state_digest(crate::SnapshotDigestLimits::new(16 << 20))
                    .unwrap(),
            ));
        }
        let (proposals, containers) = touched;
        assert!(granted);
        if permuted {
            assert!(
                proposals > 0 && containers > 0,
                "workers={workers}, proposals={proposals}, containers={containers}"
            );
        }
        trace
    };
    let baseline = run(1, false);
    for workers in [1, 4] {
        assert_eq!(run(workers, true), baseline);
    }
}
