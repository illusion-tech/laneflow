//! 同一份最终路网内的连接边只走一次。回到原路口后，同一条边有新的路线下标。
use super::*;
use turn::Connection;

#[path = "connected/choices.rs"]
mod choices;
#[path = "connected/combined.rs"]
pub(super) mod combined;
#[path = "connected/repeated.rs"]
mod repeated;

fn circuit() -> Junction {
    let mut j = loop_roads(junction(), 120_000, 60_000);
    // B 旁边的同向车道到上游只延伸 36 m。同步截面把 A→B 切成 24 m 和 36 m。
    j.roads[6].corridor = j.roads[1].corridor;
    j
}

fn loop_roads(base: Junction, spacing: i32, link: u32) -> Junction {
    use Heading::*;
    let mut j = base.clone();
    j.pavement.min = [-250_000; 2];
    j.paths.clear();
    j.roads.clear();
    for n in 0..4 {
        let [x, z] = [[0, 0], [-spacing, 0], [-spacing, -spacing], [0, -spacing]][n];
        for (r, mut road) in base.roads.iter().cloned().enumerate() {
            let [mut a, mut b] = road.boundary_mm;
            for _ in 0..n {
                (a, b) = (-b, a);
                road.heading = match road.heading {
                    North => West,
                    West => South,
                    South => East,
                    East => North,
                };
            }
            road.boundary_mm = [x + a, z + b];
            road.junction = n as u32 + 1;
            road.corridor = match r {
                0 => (n as u32 + 3) % 4,
                1 => n as u32,
                _ => (4 * n + r + 4) as u32,
            };
            if r < 2 {
                road.outside_mm = link;
            }
            j.roads.push(road);
        }
        for mut m in base.paths.iter().copied() {
            m.entry += 4 * n;
            m.exit += 4 * n;
            j.paths.push(m);
        }
        j.connections.push(Connection {
            exit: 4 * n + 1,
            entry: 4 * ((n + 1) % 4),
        });
    }
    j
}

const VISITS: [usize; 5] = [0, 2, 4, 6, 0];

struct Route {
    edges: Vec<laneflow_static_contract::LaneEdgeId>,
    stations: Vec<i64>,
    gates: Vec<(usize, i64)>,
}

impl Route {
    fn trace(t: &Trial) -> Self {
        let route = Self::through(t, VISITS);
        let (again, _) = route.gates[4];
        assert_eq!(&route.edges[again..], t.paths()[0].route_edges());
        route
    }

    fn through(t: &Trial, visits: impl IntoIterator<Item = usize>) -> Self {
        let mut route = Self {
            edges: vec![],
            stations: vec![],
            gates: vec![],
        };
        let mut gate = 0;
        for i in visits {
            let p = &t.paths()[i];
            let edges = p.route_edges();
            let approach = p.stations_mm.iter().position(|&s| s == 0).unwrap();
            let skip = if route.edges.is_empty() { 0 } else { approach };
            let start = route.edges.len() - skip;
            assert_eq!(&route.edges[start..], &edges[..skip]);
            let stations = p.stations_mm[..edges.len()]
                .iter()
                .map(|s| gate + s)
                .collect::<Vec<_>>();
            assert_eq!(&route.stations[start..], &stations[..skip]);
            let entry = start + approach - 1;
            route.gates.push((entry, gate));
            route.edges.extend_from_slice(&edges[skip..]);
            route.stations.extend_from_slice(&stations[skip..]);
            assert_eq!(
                t.occurrence(&route.edges[entry..entry + p.maneuver_edges().len()])
                    .unwrap(),
                i
            );
            gate += p.stations_mm[edges.len()];
        }
        route
    }

    fn end_before_stop_line(&mut self, t: &Trial) {
        self.trim_exit(t, 0);
    }

    fn trim_exit(&mut self, t: &Trial, path: usize) {
        self.edges.pop();
        self.stations.pop();
        assert_eq!(
            &self.edges[self.gates.last().unwrap().0..],
            t.paths()[path].maneuver_edges()
        );
    }

    fn input(&self, w: &TrafficWorld) -> RouteRegisterInput {
        let edges = self
            .edges
            .iter()
            .map(|&id| w.revision().identity().ordinal(id).unwrap())
            .collect::<Vec<_>>();
        RouteRegisterInput::new(edges)
    }

    fn head(&self, v: VehicleState) -> i64 {
        self.stations[v.route_edge_index() as usize] + i64::from(v.progress_mm())
    }
}

#[test]
fn repeated_gate_uses_a_new_reservation_and_signal_window_after_restore() {
    for (phases, stop) in [
        ([20_000, 5_000, 20_000], true),
        ([20_000, 2_000, 500], false),
    ] {
        drive(phases, stop, false);
        drive(phases, stop, true);
    }
}

fn drive(phases: [u32; 3], stop: bool, independent: bool) {
    let mut j = circuit();
    let slot = phases.into_iter().map(u64::from).sum::<u64>();
    let offsets = if independent {
        vec![0, slot + 51, 17, slot + 79]
    } else {
        vec![0]
    };
    let controllers = offsets
        .iter()
        .map(|&offset| turn::Controller {
            phases_ms: phases,
            offset_ms: offset as u32,
        })
        .collect();
    let path_groups = if independent {
        (0..4).flat_map(|c| [(c, 0), (c, 1)]).collect()
    } else {
        vec![
            (0, 0),
            (0, 1),
            (0, 1),
            (0, 0),
            (0, 0),
            (0, 1),
            (0, 1),
            (0, 0),
        ]
    };
    j.signal = Some(turn::Signal {
        controllers,
        path_groups,
        clearance: vec![],
        ..matrix::signal()
    });
    let t = compile(&j);
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let mut route = Route::trace(&t);
    // 保留末段就会把 B 的停止线当终点。裁去该段后，第二次过 A 就在第一段结束。
    let before = w.capture_snapshot().unwrap();
    assert_eq!(
        w.register_route(route.input(&w)),
        Err(crate::RouteError::ManeuverMismatch)
    );
    assert_eq!(
        crate::encode_lfrs(&w.capture_snapshot().unwrap()),
        crate::encode_lfrs(&before)
    );
    route.end_before_stop_line(&t);
    let handle = w.register_route(route.input(&w)).unwrap();
    let car = spawn(&mut w, handle, 0, 58_000, 3_000);
    let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
    let mut entries = Vec::new();
    let mut releases = 0;
    let mut waiting = false;
    let mut held = None;
    for tick in 1..=3_000_u64 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        let snap = matrix::equal(&w, &cold);
        let v = w.vehicle(car).unwrap();
        let head = route.head(v);
        let expected = route
            .gates
            .iter()
            .enumerate()
            .position(|(n, &(entry, at))| {
                v.route_edge_index() as usize > entry
                    && head - 4_500 < at + t.paths()[VISITS[n]].clear_mm
            });
        let claim = w.conflict_reservation(car);
        assert_eq!(
            claim.map(|c| c.maneuver_occurrence_index() as usize),
            expected,
            "tick {tick} at {head}"
        );
        let window = w.state.clearance_windows(car);
        assert_eq!(window.is_some(), claim.is_some());
        if let Some(c) = claim {
            let n = expected.unwrap();
            assert_eq!(c.admission_gate_hop() as usize, route.gates[n].0);
            let at = (c.acquired_tick() - 1) * STEP;
            let (id, group) = if independent { (n % 4, 0) } else { (0, n % 2) };
            let clock = at + offsets[id];
            let start = clock / (2 * slot) * (2 * slot) + group as u64 * slot;
            assert!((start..start + slot - u64::from(phases[2])).contains(&clock));
            if n == 4 {
                assert!(clock < start + u64::from(phases[0]));
            }
            let original = window.unwrap().original;
            let stable =
                |kind, key: &str| derive_canonical_stable_id_v1(kind, MODULE, key).unwrap();
            assert_eq!(
                original.controller,
                stable(EntityKind::SignalController, &format!("signal-{id}"))
            );
            assert_eq!(
                original.group,
                stable(EntityKind::SignalGroup, &format!("go-{id}-{group}"))
            );
            let deadline = original.deadline_ms;
            assert_eq!(deadline, start + slot - offsets[id]);
            if held != expected {
                assert_eq!(c.acquired_tick(), tick);
                assert_eq!(n, entries.len());
                entries.push(deadline);
            }
        } else if held.is_some() {
            releases += 1;
        }
        if held != expected {
            cold = matrix::resume(&t, &snap);
        }
        held = expected;
        if releases == 4 && head <= route.gates[4].1 && v.speed_mm_s() == 0 {
            waiting |= ((tick - 1) * STEP) % (2 * slot) >= slot - u64::from(phases[2]);
        }
        if v.status() == VehicleStatus::Completed {
            assert_eq!(releases, 5);
            assert_eq!(entries.len(), 5);
            assert_eq!(waiting, stop);
            assert!(entries[4] > entries[0]);
            eprintln!("回环完成 tick={tick} 期限={entries:?} 第二次停车={waiting}");
            assert!(held.is_none());
            return;
        }
    }
    panic!("未走完回环，已见期限 {entries:?}");
}

#[test]
fn the_second_visit_counts_again_and_failed_registration_is_atomic() {
    let t = compile(&circuit());
    let mut route = Route::trace(&t);
    route.end_before_stop_line(&t);
    for capacity in [4, 5] {
        let mut setup = input(&t, profiles(), 1);
        setup.config = WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 32,
            route_capacity: 32,
            route_edge_occurrence_capacity: 1024,
            route_conflict_occurrence_capacity: capacity,
            fixed_delta_time_ms: STEP,
        })
        .unwrap();
        let mut w = TrafficWorld::install(setup).unwrap();
        let before = w.capture_snapshot().unwrap();
        let edges = route.input(&w);
        let mut mixed = edges.edges().to_vec();
        mixed[route.gates[4].0 + 1] = mixed[route.gates[1].0 + 1];
        assert!(w.register_route(RouteRegisterInput::new(mixed)).is_err());
        assert_eq!(
            crate::encode_lfrs(&before),
            crate::encode_lfrs(&w.capture_snapshot().unwrap())
        );
        let outcome = w.register_route(edges.clone());
        if capacity == 5 {
            outcome.unwrap();
        } else {
            assert_eq!(
                outcome,
                Err(crate::RouteError::ConflictOccurrenceCapacityExceeded {
                    current: 0,
                    added: 5,
                    capacity
                })
            );
            assert_eq!(
                crate::encode_lfrs(&before),
                crate::encode_lfrs(&w.capture_snapshot().unwrap())
            );
            // 失败后仍可登记只经过 A 一次的短路线。
            w.register_route(RouteRegisterInput::new(
                edges.edges()[..t.paths()[0].maneuver_edges().len()].to_vec(),
            ))
            .unwrap();
        }
    }
}

fn check_leader(w: &mut TrafficWorld, first: VehicleHandle, second: VehicleHandle) {
    w.state.ensure_current_occupancy().unwrap();
    let read = w.state.read_view();
    let car = read.vehicle_state(second).unwrap();
    let body = read.body_of(&car).unwrap();
    assert!(read.nearest_leader(second, body, 5_499).is_none());
    let hit = read.nearest_leader(second, body, 5_500).unwrap();
    assert_eq!((hit.vehicle, hit.gap_mm), (first, 5_500));
    assert!(hit.branch.is_none());
}

#[test]
fn both_visits_find_the_same_physical_leader_in_either_registration_order() {
    let mut j = circuit();
    j.roads.push(road(100, [0, 30_000], Heading::North));
    j.paths.push(Movement {
        entry: 0,
        exit: 16,
        ..j.paths[1]
    });
    let t = compile(&j);
    let mut route = Route::trace(&t);
    route.end_before_stop_line(&t);
    for visit in [0, 4] {
        for reverse in [false, true] {
            let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
            let straight = t.paths()[8]
                .route_edges()
                .iter()
                .map(|&id| w.revision().identity().ordinal(id).unwrap())
                .collect::<Vec<_>>();
            let mut inputs = [route.input(&w), RouteRegisterInput::new(straight)];
            if reverse {
                inputs.reverse();
            }
            let mut handles = inputs.map(|r| w.register_route(r).unwrap());
            if reverse {
                handles.reverse();
            }
            let [turn, ordinary] = handles;
            let leader = spawn(&mut w, ordinary, 0, 50_000, 0);
            let follower = w
                .spawn_vehicle(VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    turn,
                    route.gates[visit].0 as u32,
                    40_000,
                    0,
                ))
                .unwrap();
            check_leader(&mut w, leader, follower);
            let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
            let live = &cold.state.committed.live_order;
            let (first, second) = (live[0], live[1]);
            check_leader(&mut cold, first, second);
            let mut seen = false;
            for _ in 0..2_000 {
                w.step(TickInput::new(STEP)).unwrap();
                cold.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, &cold);
                if !seen && let Some(c) = w.conflict_reservation(follower) {
                    assert_eq!(c.maneuver_occurrence_index() as usize, visit);
                    seen = true;
                }
                if w.vehicle(follower).unwrap().status() == VehicleStatus::Completed {
                    break;
                }
            }
            assert!(seen);
            for h in [leader, follower] {
                assert_eq!(w.vehicle(h).unwrap().status(), VehicleStatus::Completed);
                assert!(w.conflict_reservation(h).is_none());
            }
        }
    }
}
