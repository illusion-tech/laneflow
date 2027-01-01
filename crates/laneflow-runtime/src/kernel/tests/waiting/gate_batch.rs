use super::*;
use crate::StepError;
use crate::kernel::conflict_tick::gate_batch::{GATE_GROWTH, GateGrowth};

fn run(world: &mut TrafficWorld, probe: GateGrowth) -> (Result<(), StepError>, GateGrowth) {
    GATE_GROWTH.set(probe);
    let result = world.step(TickInput::new(100)).map(|_| ());
    (result, GATE_GROWTH.take())
}

#[test]
fn gate_batch_replays_only_missing_emissions_and_delays_failure_until_after_rows() {
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    let mut reference = multi_gate_world(5);
    let mut tick = 0;
    let partial = GateGrowth {
        spare: Some(3),
        deny_growth: true,
        ..Default::default()
    };
    // 独立定位确有五条无资源门决定的一拍。
    for n in 1..=64 {
        reference.step(TickInput::new(100)).unwrap();
        if reference
            .latest_waiting_decisions()
            .iter()
            .filter(|d| d.zone().is_none())
            .count()
            == 5
        {
            tick = n;
            break;
        }
    }
    assert!(tick > 0);
    for workers in [1, 4] {
        for (probe, error) in [
            (partial, None),
            (
                GateGrowth {
                    fail_required: true,
                    ..partial
                },
                Some(StepError::ConflictScratchAllocFailed),
            ),
            (
                GateGrowth {
                    deny_exact: true,
                    ..partial
                },
                Some(StepError::ConflictScratchAllocFailed),
            ),
            (
                GateGrowth {
                    bad_row: Some(4),
                    deny_exact: true,
                    fail_required: true,
                    ..partial
                },
                Some(StepError::ConflictInvariantViolation),
            ),
        ] {
            let mut world = multi_gate_world(5);
            install_execution(&mut world, workers);
            for _ in 1..tick {
                world.step(TickInput::new(100)).unwrap();
            }
            let sequence = world.state.committed.observation_state_sequence;
            let snapshot = world.capture_snapshot().unwrap();
            let waiting = world.latest_waiting_decisions().to_vec();
            let previous = world.latest_conflict_decisions().to_vec();
            let events = world.latest_transition_events().to_vec();
            let (result, seen) = run(&mut world, probe);
            assert_eq!(result.err(), error, "workers={workers} {seen:?}");
            assert_eq!(seen.growth, 1, "workers={workers} {seen:?}");
            if probe.bad_row.is_some() {
                assert_eq!(seen.required, 0);
                if workers == 1 {
                    assert_eq!(seen.exact, 0);
                }
            } else {
                assert_eq!(seen.required, 1, "{seen:?}");
                assert_eq!(seen.last[2] - seen.last[0], 5);
                if !probe.fail_required {
                    assert_eq!(seen.exact, 1);
                    assert_eq!(seen.additional, if workers == 1 { 2 } else { 5 });
                }
            }
            if error.is_some() {
                assert_eq!(world.state.committed.observation_state_sequence, sequence);
                assert_eq!(world.capture_snapshot().unwrap(), snapshot);
                assert_eq!(world.latest_waiting_decisions(), waiting);
                assert_eq!(world.latest_conflict_decisions(), previous);
                assert_eq!(world.latest_transition_events(), events);
                world.step(TickInput::new(100)).unwrap();
            }
            assert_eq!(
                world.capture_snapshot().unwrap(),
                reference.capture_snapshot().unwrap()
            );
            assert_eq!(
                world.state.committed.observation_state_sequence,
                sequence.checked_next().unwrap()
            );
            assert_eq!(
                world.latest_conflict_decisions(),
                reference.latest_conflict_decisions()
            );
            assert_eq!(
                world.latest_waiting_decisions(),
                reference.latest_waiting_decisions()
            );
            assert_eq!(
                world.latest_transition_events(),
                reference.latest_transition_events()
            );
        }
    }
}
