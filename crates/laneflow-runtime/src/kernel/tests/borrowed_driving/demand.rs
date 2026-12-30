//! 按稳定需求标识重试。同一到达清单只删借道车，保留普通车对照。

use super::*;
use crate::SpawnError;

#[derive(Clone, Default)]
struct Demand {
    id: usize,
    stream: usize,
    arrival: u32,
    born: Option<(u32, VehicleHandle)>,
    blocked: Option<usize>,
    stopped: u32,
    finish: Option<u32>,
}

#[derive(Debug, Default)]
struct Stats {
    arrivals: u32,
    generated: u32,
    completed: u32,
    outside: u32,
    // 期末仍未生成者的最近一次阻挡，按重叠、跟车制动、停车约束、同流排队分列。
    reasons: [u32; 4],
    at_gate: u32,
    moving: u32,
    before: u32,
    stopped: u32,
    trips: u32,
    censored_wait: u32,
    max_queue: u32,
}

fn measure(
    rows: &[Demand],
    world: &TrafficWorld,
    t: &Trial,
    tick: u32,
    peak: &mut [u32; 2],
) -> [Stats; 2] {
    let mut stats = [Stats::default(), Stats::default()];
    for row in rows.iter().filter(|r| r.arrival <= tick) {
        let s = &mut stats[row.stream];
        s.arrivals += 1;
        let before = row.born.map_or(tick + 1, |b| b.0) - row.arrival;
        s.before += before;
        s.stopped += row.stopped;
        if row.finish.is_none() {
            s.censored_wait += before + row.stopped;
        }
        let Some((start, h)) = row.born else {
            s.outside += 1;
            s.reasons[row.blocked.unwrap_or(3)] += 1;
            continue;
        };
        s.generated += 1;
        if let Some(done) = row.finish {
            s.completed += 1;
            s.trips += done - start + 1;
        } else {
            let v = world.vehicle(h).unwrap();
            if v.speed_mm_s() == 0 && front(t, row.stream, v) <= 0 {
                s.at_gate += 1;
            } else {
                s.moving += 1;
            }
        }
    }
    for (s, high) in stats.iter_mut().zip(peak) {
        assert_eq!(s.generated, s.completed + s.at_gate + s.moving);
        assert_eq!(s.arrivals, s.outside + s.generated);
        assert_eq!(s.outside, s.reasons.iter().sum::<u32>());
        *high = (*high).max(s.outside + s.at_gate);
        s.max_queue = *high;
    }
    stats
}

fn run(
    t: &Trial,
    rows: &mut [Demand],
    seed: u32,
    period: usize,
    control: bool,
    horizon: Option<u32>,
) -> [Stats; 2] {
    let fleet = fleet();
    let bus = fleet
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9_900)
        .unwrap() as u32;
    let mut setup = input(t, fleet, 1);
    if horizon.is_some() {
        setup.config = WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 256,
            route_capacity: 32,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: STEP,
        })
        .unwrap();
    }
    let mut w = TrafficWorld::install(setup).unwrap();
    let routes = register(&mut w, t);
    let mut peak = [0; 2];
    let cutoff = horizon.unwrap_or(rows.last().unwrap().arrival);
    for tick in 1..=24_000 {
        // 每个流向独立按到达次序等候，重试同一条需求。
        let mut tried = [false; 2];
        for r in rows.iter_mut().take_while(|r| r.arrival <= tick) {
            let i = r.stream;
            if r.born.is_none() && !tried[i] {
                tried[i] = true;
                let new = VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw([bus, 1 - bus][i]),
                    routes[i],
                    0,
                    10_000,
                    0,
                )
                .with_open_entrance();
                match w.spawn_vehicle(new) {
                    Ok(h) => r.born = Some((tick, h)),
                    Err(SpawnError::Overlap) => r.blocked = Some(0),
                    Err(SpawnError::UnsafeLeader { .. }) => r.blocked = Some(1),
                    Err(SpawnError::StopConstraintUnsatisfiable) => r.blocked = Some(2),
                    Err(e) => panic!("demand {} failed at {tick}: {e:?}", r.id),
                }
            }
        }
        w.step(TickInput::new(STEP)).unwrap();
        for r in rows.iter_mut().filter(|r| r.finish.is_none()) {
            let Some((_, h)) = r.born else {
                continue;
            };
            let v = w.vehicle(h).unwrap();
            if v.status() == VehicleStatus::Completed {
                assert!(w.conflict_reservation(h).is_none());
                r.finish = Some(tick);
            } else if v.speed_mm_s() == 0 && front(t, r.stream, v) <= 0 {
                r.stopped += 1;
            }
        }
        let values = measure(rows, &w, t, tick, &mut peak);
        let drained = rows.iter().all(|r| r.finish.is_some());
        if tick == cutoff || drained {
            println!(
                "seed={seed} bus=1/{period} control={control} tick={tick} drained={drained} bus,straight={values:?}"
            );
            if drained {
                assert!(w.state.conflict_read().duties().is_empty());
                return values;
            }
            assert!(values[1].outside > 0 && values[1].censored_wait > 0);
            if horizon.is_some() {
                assert!(values[1].completed > 0);
                if !control {
                    assert!(values[0].censored_wait > 0 && values[0].at_gate > 0);
                }
                // 截尾统计已经输出。停止新到达，保留原车、预约和未生成的需求继续排空。
                assert!(rows.iter().all(|r| r.arrival <= cutoff));
            }
        }
    }
    panic!("undrained demand after arrivals stopped");
}

#[test]
fn queued_arrivals_and_drain_keep_stable_demand_ids() {
    let t = compile(&bus_junction());
    for period in [8, 2] {
        for seed in [7_u32, 11, 23] {
            let mut state = seed;
            let mut sustained = (0..150)
                .map(|id| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    Demand {
                        id,
                        stream: usize::from(id % period != 0),
                        arrival: 1 + 8 * id as u32 + (state >> 16) % 5,
                        ..Default::default()
                    }
                })
                .collect::<Vec<_>>();
            let mut rows = sustained[..24].to_vec();
            let mut baseline = rows
                .iter()
                .filter(|r| r.stream == 1)
                .cloned()
                .collect::<Vec<_>>();
            let [_, base] = run(&t, &mut baseline, seed, period, true, None);
            let [bus, ordinary] = run(&t, &mut rows, seed, period, false, None);
            assert_eq!(bus.completed * period as u32, 24);
            assert_eq!(base.completed, ordinary.completed);
            assert_eq!(ordinary.completed + bus.completed, 24);
            let mut delay = 0_i64;
            for (a, b) in rows.iter().filter(|r| r.stream == 1).zip(&baseline) {
                assert_eq!((a.id, a.arrival), (b.id, b.arrival));
                delay += i64::from(a.finish.unwrap()) - i64::from(b.finish.unwrap());
            }
            assert_eq!(
                delay,
                i64::from(ordinary.before + ordinary.trips) - i64::from(base.before + base.trips)
            );
            println!(
                "seed={seed} bus=1/{period} straight_delay_ticks={delay} queue_delta={}",
                i64::from(ordinary.max_queue) - i64::from(base.max_queue)
            );
            let mut control = sustained
                .iter()
                .filter(|r| r.stream == 1)
                .cloned()
                .collect::<Vec<_>>();
            let [_, base] = run(&t, &mut control, seed, period, true, Some(1200));
            let [waiting, through] = run(&t, &mut sustained, seed, period, false, Some(1200));
            assert_eq!(waiting.completed + through.completed, 150);
            assert_eq!(through.completed, base.completed);
            let mut delay = 0_i64;
            for (a, b) in sustained.iter().filter(|r| r.stream == 1).zip(&control) {
                assert_eq!((a.id, a.arrival), (b.id, b.arrival));
                delay += i64::from(a.finish.unwrap()) - i64::from(b.finish.unwrap());
            }
            assert_eq!(
                delay,
                i64::from(through.before + through.trips) - i64::from(base.before + base.trips)
            );
            println!(
                "seed={seed} bus=1/{period} sustained_delay_ticks={delay} queue_delta={}",
                i64::from(through.max_queue) - i64::from(base.max_queue)
            );
        }
    }
}
