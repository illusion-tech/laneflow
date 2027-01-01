//! 按稳定需求标识重试。对照组只删清单中的公交，保留普通车和联合路网的回环车。

use super::connected::combined;
use super::*;
use crate::SpawnError;

pub(super) fn queue_config() -> WorldConfig {
    WorldConfig::try_new(WorldConfigInput {
        vehicle_capacity: 256,
        route_capacity: 32,
        route_edge_occurrence_capacity: 1_024,
        route_conflict_occurrence_capacity: 1_024,
        fixed_delta_time_ms: STEP,
    })
    .unwrap()
}

// 只统计尚未越过本次门的停止车辆。联合路网上，公交还有 B 的进口。
fn stopped(world: &TrafficWorld, v: VehicleState) -> bool {
    v.speed_mm_s() == 0 && world.route_gate(v.route(), v.route_edge_index()).is_some()
}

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

fn measure(rows: &[Demand], world: &TrafficWorld, tick: u32, peak: &mut [u32; 2]) -> [Stats; 2] {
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
            if stopped(world, v) {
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

// 在统计截尾处冷恢复，保留宿主的待生成清单和回环车的下一条命令。
struct Replay {
    world: TrafficWorld,
    routes: [RouteHandle; 2],
    cycle: combined::Circuit,
}

impl Replay {
    fn start(
        w: &TrafficWorld,
        t: &Trial,
        cycle: combined::Circuit,
        routes: [RouteHandle; 2],
    ) -> Self {
        let world = matrix::resume_input(&w.capture_snapshot().unwrap(), combined::setup(t, 3));
        matrix::equal_state(w, &world);
        let routes = routes.map(|r| {
            let mut same = world
                .live_routes()
                .filter(|&h| world.route_edges(h) == w.route_edges(r));
            let h = same.next().unwrap();
            assert!(same.next().is_none());
            h
        });
        Self {
            world,
            routes,
            cycle,
        }
    }

    fn advance(&mut self, w: &TrafficWorld, cycle: combined::Circuit) {
        self.cycle.advance(&mut self.world);
        assert_eq!(self.cycle, cycle);
        matrix::equal(w, &self.world);
    }
}

fn admit(
    world: &mut TrafficWorld,
    route: RouteHandle,
    profile: u32,
) -> Result<VehicleHandle, usize> {
    let new = VehicleSpawnInput::new(
        VehicleProfileOrdinal::from_raw(profile),
        route,
        0,
        10_000,
        0,
    )
    .with_open_entrance();
    world.spawn_vehicle(new).map_err(|e| match e {
        SpawnError::Overlap => 0,
        SpawnError::UnsafeLeader { .. } => 1,
        SpawnError::StopConstraintUnsatisfiable => 2,
        other => panic!("生成失败 {other:?}"),
    })
}

struct Case<'a> {
    t: &'a Trial,
    seed: u32,
    period: usize,
    joint: bool,
}

fn run(case: &Case<'_>, rows: &mut [Demand], control: bool, horizon: Option<u32>) -> [Stats; 2] {
    let Case {
        t,
        seed,
        period,
        joint,
    } = *case;
    let fleet = fleet();
    let bus = fleet
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9_900)
        .unwrap() as u32;
    let mut setup = input(t, fleet, 1);
    if joint || horizon.is_some() {
        setup.config = queue_config();
    }
    if joint {
        setup = revisions::handoff_input(setup);
    }
    let mut w = TrafficWorld::install(setup).unwrap();
    let (mut cycle, routes) = if joint {
        let (c, routes) = combined::Circuit::start(&mut w, t, 1 - bus);
        (Some(c), routes)
    } else {
        (None, register(&mut w, t).try_into().unwrap())
    };
    let label = if joint { "相连 " } else { "" };
    let mut replay: Option<Replay> = None;
    let mut peak = [0; 2];
    let cutoff = horizon.unwrap_or(rows.last().unwrap().arrival);
    for tick in 1..=24_000 {
        // 每个流向独立按到达次序等候，重试同一条需求。
        let mut tried = [false; 2];
        for r in rows.iter_mut().take_while(|r| r.arrival <= tick) {
            let i = r.stream;
            if r.born.is_none() && !tried[i] {
                tried[i] = true;
                let profile = [bus, 1 - bus][i];
                let actual = admit(&mut w, routes[i], profile);
                if let Some(rep) = &mut replay {
                    let other = admit(&mut rep.world, rep.routes[i], profile);
                    assert_eq!(
                        actual.map(drop),
                        other.map(drop),
                        "需求 {} 第 {tick} 拍",
                        r.id
                    );
                }
                match actual {
                    Ok(h) => r.born = Some((tick, h)),
                    Err(reason) => r.blocked = Some(reason),
                }
            }
        }
        if let Some(c) = &mut cycle {
            c.advance(&mut w);
            if let Some(rep) = &mut replay {
                rep.advance(&w, *c);
            }
        } else {
            w.step(TickInput::new(STEP)).unwrap();
        }
        for r in rows.iter_mut().filter(|r| r.finish.is_none()) {
            let Some((_, h)) = r.born else {
                continue;
            };
            let v = w.vehicle(h).unwrap();
            if v.status() == VehicleStatus::Completed {
                assert!(w.conflict_reservation(h).is_none());
                r.finish = Some(tick);
            } else if stopped(&w, v) {
                r.stopped += 1;
            }
        }
        let values = measure(rows, &w, tick, &mut peak);
        let drained = rows.iter().all(|r| r.finish.is_some())
            && cycle.as_ref().is_none_or(|c| c.finished(&w));
        if tick == cutoff || drained {
            println!(
                "{label}seed={seed} bus=1/{period} control={control} tick={tick} drained={drained} bus,straight={values:?}"
            );
            if drained {
                assert!(w.state.conflict_read().committed_reservations().is_empty());
                assert!(w.state.conflict_read().duties().is_empty());
                assert_eq!(replay.is_some(), joint);
                return values;
            }
            if let Some(c) = cycle {
                replay = Some(Replay::start(&w, t, c, routes));
            } else if control {
                // 单路口对照组只剩不共用进出口的直行车，包括已完成但仍在册的车。
                shared_entry::assert_gap_work(&w, (0, 0));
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
        for seed in [7, 11, 23] {
            compare(Case {
                t: &t,
                seed,
                period,
                joint: false,
            });
        }
    }
}

// 联合组从截尾后到排空逐拍复核两份世界。各组能单独复现，组内保留相同到达清单。
macro_rules! connected_demand {
    ($name:ident, $period:literal, $seed:literal) => {
        #[test]
        fn $name() {
            compare(Case {
                t: &compile(&combined::network()),
                seed: $seed,
                period: $period,
                joint: true,
            });
        }
    };
}

connected_demand!(loop_one_in_eight_seed_7, 8, 7);
connected_demand!(loop_one_in_eight_seed_11, 8, 11);
connected_demand!(loop_one_in_eight_seed_23, 8, 23);
connected_demand!(loop_one_in_two_seed_7, 2, 7);
connected_demand!(loop_one_in_two_seed_11, 2, 11);
connected_demand!(loop_one_in_two_seed_23, 2, 23);

fn compare(case: Case<'_>) {
    let seed = case.seed;
    let period = case.period;
    let label = if case.joint { "相连 " } else { "" };
    let mut state = seed;
    let arrivals = (0..150)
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
    for (count, horizon, name) in [(24, None, "straight"), (150, Some(1_200), "sustained")] {
        let mut rows = arrivals[..count].to_vec();
        let mut control = rows
            .iter()
            .filter(|r| r.stream == 1)
            .cloned()
            .collect::<Vec<_>>();
        let [_, base] = run(&case, &mut control, true, horizon);
        let [bus, ordinary] = run(&case, &mut rows, false, horizon);
        assert_eq!(bus.completed as usize, count.div_ceil(period));
        assert_eq!(base.completed, ordinary.completed);
        assert_eq!(ordinary.completed + bus.completed, count as u32);
        let mut delay = 0_i64;
        for (a, b) in rows.iter().filter(|r| r.stream == 1).zip(&control) {
            assert_eq!((a.id, a.arrival), (b.id, b.arrival));
            delay += i64::from(a.finish.unwrap()) - i64::from(b.finish.unwrap());
        }
        assert_eq!(
            delay,
            i64::from(ordinary.before + ordinary.trips) - i64::from(base.before + base.trips)
        );
        println!(
            "{label}seed={seed} bus=1/{period} {name}_delay_ticks={delay} queue_delta={}",
            i64::from(ordinary.max_queue) - i64::from(base.max_queue)
        );
    }
}
