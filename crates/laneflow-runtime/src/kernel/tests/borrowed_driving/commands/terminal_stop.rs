//! 限时清空 §4.9。原反例的行程、声明和路终制动分别核对。
use super::*;
use long_exit::{STRIDE, queue_timing, rank, resume};

const TWO: i64 = 2 * STRIDE + 1_000;

fn boundary() -> Junction {
    // 两条路的最后接触点都在出口零点。改变长度不会同时移动清空点。
    queue_timing(split::timed(shared_exit::merge(), TWO))
}

#[test]
fn the_last_leader_needs_a_metre_and_a_full_stride_to_exclude_another_car() {
    let j = boundary();
    let t = compile(&j);
    // 扩大车型覆盖范围，不删除实际的 4,500 mm 车。叠放间距为 2,005 mm。
    for (lo, hi, allowed) in [
        (4_246, 4_500, true),
        (4_245, 4_500, false),
        (4_246, 4_501, false),
    ] {
        let result = TrafficWorld::install(trial_input(
            &t,
            profiles(),
            1,
            STEP,
            Timing::Prove(Some([lo, hi])),
        ));
        if allowed {
            result.unwrap();
        } else {
            assert!(
                matches!(result, Err(InstallError::Clearance(ClearanceError::Downstream{available_mm,..})) if available_mm==TWO as u64)
            );
        }
    }
    long_exit::check_two_switches(j);
}

#[test]
fn clearing_the_carry_for_a_terminal_stop_still_reduces_the_rank() {
    let t = compile(&boundary());
    for i in [0, 1] {
        let mut w = TrafficWorld::install(checked(&t, profiles(), 1)).unwrap();
        long_exit::populate(&mut w, &t, i, -3, 1_000);
        w.step(TickInput::new(STEP)).unwrap();
        let [_, last] = w.state.conflict_read().duties() else {
            panic!("expected two duties")
        };
        let position = w.vehicle(last.vehicle).unwrap().progress_mm();
        assert_eq!(last.required.progress_mm() - position, 4);
        // 车头距路终 1,004 mm。舒适停车界在余数 997 µm 处取等。
        let speed = 2_003;
        assert_eq!(
            laneflow_motion_kernel::stop_distance_um(speed, 2.),
            1_003_003
        );
        let mut sample = w.capture_snapshot().unwrap();
        let results = [0, 997, 998, 999].map(|carry| {
            let v = sample.vehicles.last_mut().unwrap();
            assert_eq!(v.progress_mm, position);
            v.speed_mm_s = speed;
            v.carry_um = carry;
            let mut world = matrix::resume_input(&sample, checked(&t, profiles(), 1));
            let mut cold = resume(&t, &world);
            let far = world.state.conflict_read().duties()[1].vehicle;
            let before = rank(&world, &t, i);
            world.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&world, &cold);
            let v = world.vehicle(far).unwrap();
            let progress = (v.progress_mm() - position) * 1_000 + u32::from(v.carry_um());
            assert!(progress >= 99_000 && rank(&world, &t, i) < before);
            assert_eq!(world.state.conflict_read().duties().len(), 1);
            if carry == 999 {
                long_exit::drain(&t, &mut world, &mut cold, i, true);
            }
            progress
        });
        eprintln!("terminal braking path={i} position_delta_um={results:?}");
        assert_eq!(results[0], results[2]);
        assert_eq!(results[0], results[3]);
        assert_ne!(results[0], results[1]);
    }
}

fn populate(
    w: &mut TrafficWorld,
    t: &Trial,
    i: usize,
    count: i64,
    gap: i64,
    pin: bool,
) -> Option<i64> {
    let p = &t.paths()[i];
    let target = p.clear_mm + LENGTH;
    let r = register(w, t)[i];
    spawn(w, r, 0, 36_000, if count > 0 { 1_000 } else { 0 });
    for k in 0..count {
        w.spawn_vehicle(at(p, r, target + k * (LENGTH + gap), 0))
            .unwrap();
    }
    pin.then(|| {
        // 单车留 A，叠放留 S。只移动这辆没有腾让义务的最前车。
        let wall = target
            + if count == 0 {
                LENGTH + GAP + 2
            } else {
                (count + 1) * STRIDE
            };
        w.spawn_vehicle(at(p, r, wall, 0)).unwrap();
        wall
    })
}

#[test]
fn the_original_forty_seconds_do_not_prove_the_declared_progress() {
    let t = compile(&original_long_exit());
    let p = &t.paths()[1];
    let target = p.clear_mm + LENGTH;
    let c = t.signal().unwrap().clearance[1];
    assert_eq!(
        (
            target,
            c.clear_ms,
            c.distance_mm,
            c.lost_steps,
            c.progress_mm
        ),
        (37_001, 40_000, 70_000, 25, 400)
    );
    // 仅在隔离行驶中反驳原声明。真实检查的拒绝见父模块的双前车反例。
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let wall = populate(&mut w, &t, 1, 5, GAP, true).unwrap();
    let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
    let h = owner(&w);
    let mut lost = 0;
    for tick in 1..=173 {
        let prev = front(&t, 1, w.vehicle(h).unwrap());
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        let snapshot = matrix::equal(&w, &cold);
        let x = front(&t, 1, w.vehicle(h).unwrap());
        if tick == 1 {
            assert_eq!(w.state.conflict_read().duties().len(), 5);
            assert_eq!(
                w.state.clearance_windows(h).unwrap().original.deadline_ms,
                45_000
            );
            cold = matrix::resume(&t, &snapshot);
        }
        if tick == 173 {
            assert!(w.conflict_reservation(h).is_none() && x >= target);
            assert!((tick - 1) * STEP < u64::from(c.clear_ms));
            break;
        }
        assert!(w.conflict_reservation(h).is_some() && x < target);
        lost += u32::from(tick > 1 && x - prev < i64::from(c.progress_mm));
        if tick == 172 {
            let minimum = (171 - c.lost_steps) * c.progress_mm;
            assert!(i64::from(minimum) > target);
            assert_eq!(lost, 122);
            eprintln!(
                "original tick={tick} front={x} target={target} minimum={minimum} lost={lost} release=173"
            );
        }
        for world in [&mut w, &mut cold] {
            replace_last(world, p, wall);
        }
    }
    long_exit::drain(&t, &mut w, &mut cold, 1, false);
}

#[test]
fn the_same_roads_with_a_proven_budget_clear_every_queue_size() {
    let t = compile(&queue_timing(original_long_exit()));
    for (i, p) in t.paths().iter().enumerate() {
        let target = p.clear_mm + LENGTH;
        let end = *p.stations_mm.last().unwrap();
        let n = (end - target) / STRIDE;
        let left = end - target - n * STRIDE;
        assert_eq!(
            (target, end, n, left),
            [(62_743, 90_742, 4, 1_979), (37_001, 81_000, 6, 4_969)][i]
        );
        for count in 0..=n {
            // 静止前车只要不重叠即可放入。相切时每个后车都可能被迫等前车让开。
            for gap in [GAP, 0] {
                if gap == 0 && count < 2 {
                    continue;
                }
                drive(&t, i, count, gap, false);
                if count < n {
                    drive(&t, i, count, gap, true);
                }
            }
        }
    }
}

fn drive(t: &Trial, i: usize, count: i64, gap: i64, pin: bool) {
    let p = &t.paths()[i];
    let target = p.clear_mm + LENGTH;
    let end = *p.stations_mm.last().unwrap();
    let n = (end - target) / STRIDE;
    let left = end - target - n * STRIDE;
    let mut w = TrafficWorld::install(checked(t, profiles(), 1)).unwrap();
    let wall = populate(&mut w, t, i, count, gap, pin);
    w.step(TickInput::new(STEP)).unwrap();
    let held = w.state.clearance_windows(owner(&w)).unwrap().original;
    assert_eq!(w.state.conflict_read().duties().len(), count as usize);
    let mut cold = resume(t, &w);
    let mut before = rank(&w, t, i);
    assert!(before > 0 && before <= u64::from(t.signal().unwrap().clearance[i].lost_steps));
    if count == n {
        let mut reduced = resume(t, &w);
        let mid = reduced.state.conflict_read().duties()[1].vehicle;
        reduced.despawn_vehicle(mid).unwrap();
        let last = *reduced.state.conflict_read().duties().last().unwrap();
        assert_eq!(
            p.exit_mm + i64::from(last.required.progress_mm()),
            target + n * STRIDE
        );
        assert!(rank(&reduced, t, i) < before);
        let mut other = resume(t, &reduced);
        long_exit::drain(t, &mut reduced, &mut other, i, true);
    }
    for tick in 2..=450 {
        if let Some(x) = wall {
            for world in [&mut w, &mut cold] {
                replace_last(world, p, x);
                assert_eq!(rank(world, t, i), before);
            }
        }
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        let after = rank(&w, t, i);
        assert!(after < before);
        before = after;
        if after == 0 {
            assert!(tick * STEP <= held.deadline_ms);
            assert!(front(t, i, w.vehicle(owner(&w)).unwrap()) >= target);
            eprintln!(
                "queue path={i} count={count} gap={gap} pin={pin} room={left} release={tick}"
            );
            break;
        }
        assert_eq!(w.state.clearance_windows(owner(&w)).unwrap().original, held);
    }
    assert_eq!(before, 0);
    long_exit::drain(t, &mut w, &mut cold, i, false);
}
