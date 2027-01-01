//! 演示的确定性、车辆编号与输出形状。

use std::collections::{HashMap, HashSet};

use laneflow_scenario::signalized_corridor::{
    CorridorPopulationError, MAX_TARGET_VEHICLE_COUNT, MIN_TARGET_VEHICLE_COUNT,
};
use laneflow_web_demo::{CorridorDemo, DemoError, STATE_STRIDE, STOP_LINE_STRIDE};

fn demo(vehicles: usize, seed: u64) -> CorridorDemo {
    CorridorDemo::new(vehicles, seed).expect("走廊应能装载")
}

#[test]
fn vehicle_count_outside_the_scenario_range_is_rejected() {
    for vehicles in [
        0,
        MIN_TARGET_VEHICLE_COUNT - 1,
        MAX_TARGET_VEHICLE_COUNT + 1,
    ] {
        assert!(
            matches!(
                CorridorDemo::new(vehicles, 0),
                Err(DemoError::Population(
                    CorridorPopulationError::InvalidTargetVehicleCount { .. }
                ))
            ),
            "{vehicles} 辆应被拒绝"
        );
    }
    for vehicles in [MIN_TARGET_VEHICLE_COUNT, MAX_TARGET_VEHICLE_COUNT] {
        assert_eq!(demo(vehicles, 0).frame().vehicle_ids.len(), vehicles);
    }
}

#[test]
fn trajectory_depends_on_inputs_and_ticks_but_not_on_batching() {
    let mut whole = demo(100, 0);
    whole.advance(300).unwrap();
    let mut split = demo(100, 0);
    for ticks in [0, 1, 99, 200] {
        split.advance(ticks).unwrap();
    }
    assert_eq!(whole.tick(), 300);
    assert_eq!(whole.frame(), split.frame());
    let digest = whole.trajectory_digest();
    assert_eq!(digest, split.trajectory_digest());
    assert_eq!(digest.len(), 64);

    let mut other_seed = demo(100, 1);
    other_seed.advance(300).unwrap();
    assert_ne!(digest, other_seed.trajectory_digest());
    whole.advance(1).unwrap();
    assert_ne!(digest, whole.trajectory_digest());
}

#[test]
fn scene_arrays_are_consistent() {
    let demo = demo(100, 0);
    let scene = demo.scene();
    assert_eq!(scene.lane_starts.first(), Some(&0));
    assert_eq!(
        scene.lane_starts.last().map(|end| *end as usize * 2),
        Some(scene.lane_points.len())
    );
    // 每条折线至少两个点，页面可以直接相邻取段。
    assert!(
        scene
            .lane_starts
            .windows(2)
            .all(|pair| pair[1] >= pair[0] + 2)
    );
    assert_eq!(
        scene.stop_lines.len(),
        demo.frame().signals.len() * STOP_LINE_STRIDE
    );
    assert!(!scene.stop_lines.is_empty());
    for line in scene.stop_lines.as_chunks::<STOP_LINE_STRIDE>().0 {
        assert!((line[2] * line[2] + line[3] * line[3] - 1.0).abs() < 1e-5);
    }
    assert_eq!(scene.model_names.len(), scene.model_lengths_m.len());
    assert!(scene.model_lengths_m.iter().all(|length| *length > 0.0));
}

/// 车流里五款车都有，且同一车道上后车的前杠不越过前车的车尾；每 100 步核对一次。
#[test]
fn vehicles_of_every_model_keep_their_real_length_apart() {
    let mut demo = demo(200, 0);
    let mut pairs = 0;
    for _ in 0..60 {
        demo.advance(100).unwrap();
        pairs += check_gaps(&demo);
    }
    assert!(pairs > 3_000, "只核对了 {pairs} 对前后车");
}

/// 核对一帧中每一对前后车，返回对数。
fn check_gaps(demo: &CorridorDemo) -> usize {
    let (scene, frame) = (demo.scene(), demo.frame());
    let present: HashSet<_> = frame.vehicle_models.iter().copied().collect();
    assert_eq!(present.len(), scene.model_names.len());

    let states = frame.vehicle_states.as_chunks::<STATE_STRIDE>().0;
    let mut pairs = 0;
    for (leader, model) in states.iter().zip(&frame.vehicle_models) {
        let length = scene.model_lengths_m[usize::from(*model)];
        for follower in states {
            let (dx, dz) = (leader[0] - follower[0], leader[1] - follower[1]);
            let ahead = dx * follower[2] + dz * follower[3];
            let aside = dx * follower[3] - dz * follower[2];
            let aligned = leader[2] * follower[2] + leader[3] * follower[3];
            // 同向、同车道、相距 12 米以内的一对前后车。
            if aligned > 0.999 && aside.abs() < 0.5 && ahead > 0.0 && ahead < 12.0 {
                pairs += 1;
                assert!(
                    ahead >= length,
                    "前车长 {length} 米，两车前杠只差 {ahead} 米"
                );
            }
        }
    }
    pairs
}

/// 推进一段足以让车辆驶出并补充的时间，核对编号从不复用，也不会出现在相距很远的两处。
#[test]
fn replacement_vehicles_get_new_ids() {
    let vehicles = 100;
    let mut demo = demo(vehicles, 0);
    let mut last_seen: HashMap<u32, (u64, [f32; 2])> = HashMap::new();
    let mut models: HashMap<u32, u8> = HashMap::new();
    let mut signals_seen = HashSet::new();
    for _ in 0..4_000 {
        demo.advance(1).unwrap();
        let tick = demo.tick();
        let frame = demo.frame();
        assert_eq!(
            frame.vehicle_states.len(),
            frame.vehicle_ids.len() * STATE_STRIDE
        );
        assert!(frame.vehicle_ids.len() <= vehicles);
        assert_eq!(frame.vehicle_models.len(), frame.vehicle_ids.len());
        for (id, model) in frame.vehicle_ids.iter().zip(&frame.vehicle_models) {
            assert!(usize::from(*model) < demo.scene().model_names.len());
            assert_eq!(
                models.entry(*id).or_insert(*model),
                model,
                "车辆 {id} 的车型变了"
            );
        }
        signals_seen.extend(frame.signals.iter().copied());
        for (id, state) in frame
            .vehicle_ids
            .iter()
            .zip(frame.vehicle_states.as_chunks::<STATE_STRIDE>().0)
        {
            let position = [state[0], state[1]];
            if let Some((previous_tick, previous)) = last_seen.insert(*id, (tick, position)) {
                assert_eq!(previous_tick + 1, tick, "车辆 {id} 消失后又出现");
                let moved = (position[0] - previous[0]).abs() + (position[1] - previous[1]).abs();
                assert!(moved < 1.0, "车辆 {id} 在一拍内移动了 {moved} 米");
            }
        }
    }
    let highest = last_seen.keys().max().copied().unwrap();
    assert!(highest as usize >= vehicles, "这段时间内应有车辆被补充");
    assert_eq!(last_seen.len(), highest as usize + 1, "编号应连续分配");
    assert_eq!(signals_seen, HashSet::from([0, 1, 2]));
}

#[test]
fn removing_a_vehicle_is_an_input_that_replays_exactly() {
    let run = |removals: &[(u32, u32)]| {
        let mut demo = demo(100, 1);
        for &(ticks, id) in removals {
            demo.advance(ticks).unwrap();
            demo.remove_vehicle(id).unwrap();
        }
        demo.advance(3_000).unwrap();
        demo
    };
    let untouched = run(&[]);
    let first = run(&[(400, 17), (200, 42)]);
    let second = run(&[(400, 17), (200, 42)]);
    assert_eq!(first.trajectory_digest(), second.trajectory_digest());
    assert_eq!(first.frame(), second.frame());
    assert_ne!(first.trajectory_digest(), untouched.trajectory_digest());
    for id in [17, 42] {
        assert!(!first.frame().vehicle_ids.contains(&id));
    }
}

#[test]
fn a_vehicle_can_be_removed_only_once() {
    let mut demo = demo(100, 1);
    demo.advance(10).unwrap();
    demo.remove_vehicle(3).unwrap();
    demo.advance(1).unwrap();
    assert!(!demo.frame().vehicle_ids.contains(&3));
    for id in [3, 99_999] {
        assert!(
            matches!(demo.remove_vehicle(id), Err(DemoError::UnknownVehicle(unknown)) if unknown == id)
        );
    }
    demo.advance(6_000).unwrap();
}

/// 第 2,876 步恰有最后一辆车驶出路网。
#[test]
fn a_vehicle_can_be_removed_right_after_another_leaves() {
    let mut demo = demo(50, 2);
    demo.advance(2_875).unwrap();
    assert!(demo.frame().vehicle_ids.contains(&49));
    demo.advance(1).unwrap();
    assert!(!demo.frame().vehicle_ids.contains(&49));
    demo.remove_vehicle(0).unwrap();
    demo.advance(6_000).unwrap();
}

#[test]
fn every_vehicle_can_be_removed() {
    let mut demo = demo(50, 2);
    demo.advance(5).unwrap();
    while let Some(&id) = demo.frame().vehicle_ids.first() {
        demo.remove_vehicle(id).unwrap();
        demo.advance(7).unwrap();
    }
    demo.advance(500).unwrap();
    assert!(demo.frame().vehicle_ids.is_empty());
}
