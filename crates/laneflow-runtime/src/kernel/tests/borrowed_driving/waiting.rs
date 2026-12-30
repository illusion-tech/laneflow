//! 在最终制品上区分逐流优先级、门前等待和远端路线贡献。
use super::*;
use crate::{
    ConflictDecisionOutcome as Outcome, ConflictNoGrantReason as Reason,
    ConflictYieldOutcome as Yield,
};
use laneflow_compiler::{DiagnosticPayload, PolicyViolation};

const LONG: u32 = 60_000;
const G: usize = 1;
const I: usize = 2;
const H: usize = 3;
const J: usize = 4;
const RING: [(usize, usize, usize); 4] = [(G, H, J), (H, I, G), (I, J, H), (J, G, I)];

fn grid(open: bool, merged: bool) -> Junction {
    use Heading::*;
    let mut j = junction();
    j.gaps_ms[0] = LONG;
    for (a, b, h) in [
        ([12_000, -30_000], [12_000, 30_000], North),
        ([-40_000, 8_000], [40_000, 8_000], East),
        ([-40_000, 18_000], [40_000, 18_000], East),
    ] {
        let n = j.roads.len();
        j.roads
            .extend([road(n as u32, a, h), road(n as u32 + 1, b, h)]);
        j.paths.push(Movement {
            entry: n,
            exit: n + 1,
            ..j.paths[1]
        });
    }
    for (path, next, prev) in RING {
        let mut high = vec![prev];
        if path == G {
            high.push(0);
        }
        let mut low = vec![next];
        if merged {
            low.append(&mut high);
        }
        j.ordinary_streams.push(turn::OrdinaryStream {
            path,
            partners: low,
            yield_to: if open && path == J {
                vec![]
            } else {
                vec![next]
            },
            priority: 1,
        });
        if !merged {
            j.ordinary_streams.push(turn::OrdinaryStream {
                path,
                partners: high,
                yield_to: vec![],
                priority: 2,
            });
        }
    }
    j
}

fn passage(
    w: &TrafficWorld,
    r: RouteHandle,
    n: u32,
) -> impl Iterator<Item = crate::ConflictPassageOccurrenceLocator> + '_ {
    (0..)
        .map_while(move |i| w.conflict_passage_occurrence_locator(r, i))
        .filter(move |p| p.maneuver_occurrence_index() == n)
}

#[derive(Clone, Copy)]
struct Head {
    car: VehicleHandle,
    route: RouteHandle,
}

fn head(w: &mut TrafficWorld, route: RouteHandle, at: u32) -> Head {
    Head {
        car: spawn(w, route, 0, at, 0),
        route,
    }
}

#[test]
fn the_head_that_stops_before_b_blocks_only_the_followers_future_visit() {
    let mut j = opposing();
    // 反向车道错位 20 m，使甲的前车可以在 B 停止线前结束路线。
    j.roads[2].boundary_mm[0] -= 20_000;
    for r in [2, 5] {
        j.roads[r].outside_mm -= 20_000;
    }
    let t = compile(&j);
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let path = &t.paths()[0];
    assert_eq!(path.route_edges().len(), path.maneuver_edges().len() + 1);
    let edges = path
        .maneuver_edges()
        .iter()
        .map(|&e| w.revision().identity().ordinal(e).unwrap())
        .collect::<Vec<_>>();
    let first = w.register_route(RouteRegisterInput::new(edges)).unwrap();
    let a = through(&mut w, &t, 0, 3);
    let b = through(&mut w, &t, 2, 1);
    let lead = head(&mut w, first, 36_000);
    let a = head(&mut w, a, 29_500);
    let b = head(&mut w, b, 36_000);
    let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
    advance(&mut w, &mut cold);
    edge(&w, lead, b, 1, true);
    edge(&w, b, a, 1, true);
    w.state.ensure_current_occupancy().unwrap();
    let read = w.state.read_view();
    let held = |h: Head| {
        let v = read.vehicle_state(h.car).unwrap();
        crate::kernel::held_approach::held_entry_mm(read, (&v).into(), 1e9)
    };
    assert_eq!([held(lead), held(a), held(b)], [u32::MAX, 6_500, u32::MAX]);
    cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
    advance(&mut w, &mut cold);
    assert_eq!(outcome(&w, b), Outcome::Granted);
    assert_eq!(outcome(&w, lead), Outcome::NoGrant(Reason::LeadGap));
    assert_eq!(w.vehicle(a.car).unwrap().progress_mm(), 29_500);
    let ticks = 1 + drain(&mut w, &mut cold, &[lead, a, b]);
    eprintln!("前车受阻后 B 第 2 拍获准，排空 tick={ticks}");
}

#[path = "waiting/partial.rs"]
mod partial;

fn outcome(w: &TrafficWorld, h: Head) -> Outcome {
    let d = w
        .latest_conflict_decisions()
        .iter()
        .find(|d| d.vehicle() == h.car)
        .expect("门前裁决");
    assert_eq!(d.passage().unwrap().maneuver_occurrence_index(), 0);
    d.outcome()
}

// 对准那一次机动与交叉区查询。排除对方自身后间隙恢复，证明实际贡献者的身份。
fn edge(w: &TrafficWorld, from: Head, to: Head, visit: u32, log: bool) {
    let mut common = passage(w, to.route, visit)
        .filter(|b| passage(w, from.route, 0).any(|a| a.address().zone() == b.address().zone()));
    let b = common.next().unwrap();
    assert!(common.next().is_none());
    let c = w.state.conflict_read();
    let query = |car| {
        c.evaluate_yield_target(
            car,
            b.address(),
            w.state.committed.time_ms,
            0,
            u64::from(LONG),
        )
        .unwrap()
    };
    assert_eq!(query(from.car), Yield::LeadGap);
    assert_eq!(query(to.car), Yield::Accepted);
    assert_eq!(outcome(w, from), Outcome::NoGrant(Reason::LeadGap));
    assert!(w.conflict_reservation(from.car).is_none());
    assert_eq!(w.vehicle(from.car).unwrap().speed_mm_s(), 0);
    if log {
        eprintln!(
            "提前间隙 {:?}@0 → {:?}@{visit} 区={:?} 流={:?}",
            from.car,
            to.car,
            b.address().zone(),
            b.address().stream()
        );
    }
}

fn advance(w: &mut TrafficWorld, cold: &mut TrafficWorld) {
    for v in [&mut *w, &mut *cold] {
        v.step(TickInput::new(STEP)).unwrap();
    }
    matrix::equal(w, cold);
}

fn drain(w: &mut TrafficWorld, cold: &mut TrafficWorld, cars: &[Head]) -> u64 {
    for tick in 2..=2000 {
        advance(w, cold);
        if cars
            .iter()
            .all(|h| w.vehicle(h.car).unwrap().status() == VehicleStatus::Completed)
        {
            for h in cars {
                assert!(w.conflict_reservation(h.car).is_none());
                assert!(w.state.clearance_windows(h.car).is_none());
            }
            assert!(w.state.conflict_read().duties().is_empty());
            return tick;
        }
    }
    panic!("未排空 {:?}", w.latest_conflict_decisions());
}

#[test]
fn four_heads_wait_even_though_individual_stream_priorities_are_acyclic() {
    let bad = grid(false, true);
    let Err(turn::Failure::Compile(e)) = turn::verify(
        &[bad],
        &CompileProfile::single_network_1m_stable_entities(),
        u64::MAX,
    ) else {
        panic!("合并后应因逐流优先级矛盾被拒");
    };
    assert!(
        e.diagnostics().iter().any(|d| matches!(
            d.payload(),
            DiagnosticPayload::InvalidPolicy {
                violation: PolicyViolation::YieldPriority,
                ..
            }
        )),
        "{e:?}"
    );
    for open in [false, true] {
        let t = compile(&grid(open, false));
        assert_eq!(t.zones().len(), 5);
        let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
        let r = register(&mut w, &t);
        let cars = [G, I, H, J].map(|i| head(&mut w, r[i], 36_000));
        let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
        for tick in 1..=60 {
            advance(&mut w, &mut cold);
            if open {
                assert_eq!(outcome(&w, cars[J - 1]), Outcome::Granted);
                let done = drain(&mut w, &mut cold, &cars);
                eprintln!("四门去掉 J→G 后排空 tick={done}");
                break;
            }
            for (i, k, _) in RING {
                edge(&w, cars[i - 1], cars[k - 1], 0, tick == 1);
                assert_eq!(w.vehicle(cars[i - 1].car).unwrap().progress_mm(), 36_000);
            }
            if tick == 30 {
                cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
            }
            if tick == 60 {
                eprintln!("四门同时等待 {tick} 拍，未完成 4");
            }
        }
    }
}

// 两道借道门面向相反方向。每条连接车道同时是另一处普通直行的进口。
fn opposing() -> Junction {
    use Heading::*;
    let mut j = junction();
    j.pavement.min = [-230_000; 2];
    j.gaps_ms[0] = LONG;
    j.roads[2] = road(2, [-30_000, -8_000], East);
    j.roads[3] = road(3, [30_000, -8_000], East);
    j.roads.extend([
        road(4, [-120_000, 22_000], South),
        road(2, [-90_000, -8_000], East),
        road(2, [-90_000, 0], West),
        road(5, [-150_000, 0], West),
    ]);
    for r in &mut j.roads[4..] {
        r.junction = 2;
    }
    for n in [1, 2, 5, 6] {
        j.roads[n].outside_mm = 60_000;
    }
    j.paths.extend([
        Movement {
            entry: 4,
            exit: 5,
            ..j.paths[0]
        },
        Movement {
            entry: 6,
            exit: 7,
            ..j.paths[1]
        },
    ]);
    j.connections = vec![
        turn::Connection { exit: 1, entry: 6 },
        turn::Connection { exit: 5, entry: 2 },
    ];
    j
}

fn through(w: &mut TrafficWorld, t: &Trial, i: usize, k: usize) -> RouteHandle {
    let a = t.paths()[i].route_edges();
    let b = t.paths()[k].route_edges();
    let n = t.paths()[k]
        .stations_mm
        .iter()
        .position(|&s| s == 0)
        .unwrap();
    assert_eq!(&a[a.len() - n..], &b[..n]);
    let edges = a
        .iter()
        .chain(&b[n..])
        .map(|&id| w.revision().identity().ordinal(id).unwrap())
        .collect::<Vec<_>>();
    w.register_route(RouteRegisterInput::new(edges)).unwrap()
}

#[test]
fn two_borrowed_heads_count_each_other_at_the_next_ordinary_gate() {
    for short in [false, true] {
        let mut j = opposing();
        if short {
            j.gap_overrides.insert(0, [100, 1_000, 100]);
        }
        let t = compile(&j);
        assert_eq!(t.zones().len(), 2);
        let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
        let [a, b] = [(0, 3), (2, 1)]
            .map(|(i, k)| through(&mut w, &t, i, k))
            .map(|r| head(&mut w, r, 36_000));
        let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
        for tick in 1..=60 {
            advance(&mut w, &mut cold);
            if short {
                assert_eq!(outcome(&w, a), Outcome::Granted);
                assert_eq!(outcome(&w, b), Outcome::NoGrant(Reason::LeadGap));
                let done = drain(&mut w, &mut cold, &[a, b]);
                eprintln!("只缩短 A 侧间隙后排空 tick={done}");
                break;
            }
            edge(&w, a, b, 1, tick == 1);
            edge(&w, b, a, 1, tick == 1);
            if tick == 30 {
                cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
            }
            if tick == 60 {
                eprintln!("跨门同时等待 {tick} 拍，未完成 2");
            }
        }
    }
}
