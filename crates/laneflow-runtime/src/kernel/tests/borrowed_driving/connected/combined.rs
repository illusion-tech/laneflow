//! 两次经过同一走廊，第二次在 B 直行至停车设施。公交和普通车共用最终路网。
use super::*;
use laneflow_static_contract::ParkingFacilityOrdinal;
use turn::Access;

#[path = "combined/braking.rs"]
mod braking;
#[path = "combined/trace.rs"]
mod trace;

const CIRCUIT: &[usize] = &[8, 2, 4, 6, 8, 9];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Plan {
    #[default]
    Car,
    Bus,
}

impl Plan {
    fn window(self) -> [u64; 2] {
        match self {
            Self::Car => [25_000, 75_000],
            Self::Bus => [25_000, 85_000],
        }
    }

    fn link_mm(self) -> u32 {
        match self {
            Self::Car => 100_000,
            Self::Bus => 110_000,
        }
    }

    fn length_mm(self) -> u64 {
        match self {
            Self::Car => 30_000,
            Self::Bus => 45_000,
        }
    }

    fn body(self) -> sweep::Body {
        match self {
            Self::Car => sweep::SMALL,
            Self::Bus => sweep::BUS,
        }
    }

    fn source(self, rise: i32) -> Junction {
        let mut j = layout(self.link_mm(), self.window());
        j.corridor_rise_mm = rise;
        j
    }
}

pub(in super::super) fn network() -> Junction {
    Plan::Car.source(0)
}

fn layout(link: u32, window: [u64; 2]) -> Junction {
    let [lo, hi] = window.map(|s| i32::try_from(s).unwrap());
    let spacing = 110_000 + link as i32;
    let mut j = loop_roads(bus_junction(), spacing, link);
    j.pavement.min = [-380_000; 2];
    let west = |junction, corridor, x, z, outside_mm| Road {
        junction,
        outside_mm,
        ..road(corridor, [x, z], Heading::West)
    };
    j.roads.extend([
        west(1, 0, -55_000, 3_500, link),
        west(2, 0, 55_000 - spacing, 3_500, link),
        west(2, 25, -spacing - 55_000, 0, 80_000),
        west(2, 25, -spacing - 55_000, 3_500, 80_000),
    ]);
    j.connections.push(Connection {
        exit: 16,
        entry: 17,
    });
    j.paths.extend([
        Movement {
            exit: 16,
            ..j.paths[0]
        },
        Movement {
            entry: 4,
            exit: 18,
            vehicle: j.design.default_vehicle,
            ..j.paths[1]
        },
        Movement {
            entry: 17,
            exit: 19,
            vehicle: j.design.default_vehicle,
            ..j.paths[1]
        },
    ]);
    j.accesses.push(Access {
        sides: vec![(16, lo, hi), (1, lo, hi)],
        // 轨迹矩形覆盖两侧许可的全部锚点，仍按设计车外扩后检查两端。
        trace: Rectangle {
            min: [-55_000 - hi, -100],
            max: [-55_000 - lo, 3_600],
        },
        parking: false,
    });
    j.corridor_crossing = Some(0);
    j.accesses.push(Access {
        sides: vec![(18, 25_000, 50_000)],
        parking: true,
        trace: Rectangle {
            min: [-spacing - 105_000, -150],
            max: [-spacing - 80_000, 150],
        },
    });
    let point = |front_mm| turn::ParkingPoint {
        access: 1,
        front_mm,
    };
    j.parking = Some(turn::ParkingPool {
        capacity: 2,
        entries: vec![point(38_000)],
        exits: vec![point(48_000)],
    });
    j
}

pub(in super::super) fn setup(t: &Trial, workers: u32) -> WorldInstallInput {
    let mut setup = input(t, fleet(), workers);
    setup.config = demand::queue_config();
    revisions::handoff_input(setup)
}

fn register_path(
    w: &mut TrafficWorld,
    t: &Trial,
    paths: &[usize],
    plan: Plan,
) -> (RouteHandle, Vec<u32>, u32) {
    let mut route = Vec::new();
    let mut windows = Vec::new();
    let mut visits = Vec::new();
    for &i in paths {
        let p = &t.paths()[i];
        let ids = p.route_edges();
        let offset = usize::from(route.last() == Some(&ids[0]));
        if !route.is_empty() && offset == 0 {
            assert_eq!(visits.last(), Some(&(route.len() as u32 - 1)));
            assert_eq!(route.last(), t.paths()[8].route_edges().last());
            assert_eq!(Some(&ids[0]), t.paths()[0].route_edges().last());
        }
        route.extend_from_slice(&ids[offset..]);
        if i == 8 {
            let n = route.len() as u32 - 1;
            let e = w
                .revision()
                .identity()
                .ordinal(*route.last().unwrap())
                .unwrap();
            let mut win = windows::window(w, e, n);
            win.stations_mm = match plan {
                Plan::Car => [[40_000, 48_000], [49_000, 58_000]],
                Plan::Bus => [[48_000, 52_000], [52_500, 58_000]],
            }[visits.len()];
            windows.push(win);
            visits.push(n);
        }
    }
    let end = route.len() as u32 - 1;
    let edges: Vec<_> = route
        .iter()
        .map(|&e| w.revision().identity().ordinal(e).unwrap())
        .collect();
    let r = w
        .register_route(RouteRegisterInput::new(edges).with_handoffs(windows))
        .unwrap();
    (r, visits, end)
}

fn request(
    w: &TrafficWorld,
    v: VehicleHandle,
    index: u32,
    plan: Plan,
) -> crate::RouteHandoffRequest {
    let state = w.vehicle(v).unwrap();
    let rear_overhang = w
        .profiles()
        .get(state.profile)
        .unwrap()
        .geometry()
        .rear_overhang_mm;
    let front = state.length_mm - rear_overhang;
    assert_eq!(f64::from(front), plan.body().front * 1_000.);
    let rear = u64::from(state.rounded_front_progress_mm() - front);
    let [lo, hi] = plan.window();
    assert!(rear >= lo && rear + plan.length_mm() <= hi);
    crate::RouteHandoffRequest {
        vehicle: v,
        route: state.route(),
        revision: w.revision().network_revision(),
        source_index: index,
        station_window_mm: plan.window(),
        rear_stations_mm: [rear, rear + plan.length_mm()],
        speed_m_s: 5.,
        limits: laneflow_static_network::vehicle::GeometryWorkLimits::STANDARD,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in super::super) struct Circuit {
    plan: Plan,
    visits: [u32; 2],
    end: u32,
    granted: usize,
    reserved: bool,
    parked: Option<u64>,
    left: bool,
}

impl Circuit {
    pub(in super::super) fn start(
        w: &mut TrafficWorld,
        t: &Trial,
        small: u32,
    ) -> (Self, [RouteHandle; 2]) {
        Self::start_with(w, t, small, Plan::Car)
    }

    fn start_with(
        w: &mut TrafficWorld,
        t: &Trial,
        profile: u32,
        plan: Plan,
    ) -> (Self, [RouteHandle; 2]) {
        let (route, visits, end) = register_path(w, t, CIRCUIT, plan);
        let (turn, _, _) = register_path(w, t, &[0, 9], plan);
        let (straight, _, _) = register_path(w, t, &[1], plan);
        spawn(w, route, profile, plan.link_mm(), 0);
        (
            Self {
                plan,
                visits: visits.try_into().unwrap(),
                end,
                granted: 0,
                reserved: false,
                parked: None,
                left: false,
            },
            [turn, straight],
        )
    }

    pub(in super::super) fn advance(&mut self, w: &mut TrafficWorld) {
        let h = w.state.committed.live_order[0];
        let v = w.vehicle(h).unwrap();
        let thresholds = match self.plan {
            Plan::Car => [33_750, 40_750],
            Plan::Bus => [35_500, 38_500],
        };
        let next =
            self.visits.get(self.granted).copied().filter(|&n| {
                n == v.route_edge_index() && v.progress_mm() >= thresholds[self.granted]
            });
        if let Some(i) = next {
            let action = request(w, h, i, self.plan);
            w.step_with_route_handoffs(TickInput::new(STEP), &[action])
                .unwrap();
            let handoff = w
                .vehicle_route_handoffs(h)
                .next()
                .unwrap_or_else(|| panic!("未获准 tick={} {action:?} {v:?}", w.tick_index()));
            assert_eq!(handoff.source_index, i);
            self.granted += 1;
        } else {
            w.step(TickInput::new(STEP)).unwrap();
        }
        let facility = ParkingFacilityOrdinal::from_raw(0);
        let target = crate::ParkingTarget::VirtualPool(facility);
        if self.granted == 2 && !self.reserved && w.vehicle_route_handoffs(h).next().is_none() {
            w.reserve_parking(
                h,
                crate::ReserveParkingTarget::VirtualPool {
                    facility,
                    entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(0),
                    entry_route_occurrence: self.end,
                },
            )
            .unwrap();
            self.reserved = true;
        }
        if self.parked.is_none() && w.parking_arrived(h, target) {
            w.park_vehicle(h, target).unwrap();
            self.parked = Some(w.tick_index());
        } else if self.parked.is_some() && !self.left {
            w.leave_parking(
                h,
                crate::LeaveParkingTarget::VirtualPool {
                    facility,
                    route: v.route(),
                    exit_anchor: crate::VirtualExitAnchorSelector::from_raw(0),
                    exit_route_occurrence: self.end,
                },
            )
            .unwrap();
            self.left = true;
        }
    }

    pub(in super::super) fn finished(&self, w: &TrafficWorld) -> bool {
        let h = w.state.committed.live_order[0];
        if w.vehicle(h).unwrap().status() != VehicleStatus::Completed {
            return false;
        }
        assert_eq!(self.granted, 2);
        assert!(self.left && self.parked.is_some() && self.reserved);
        assert!(w.vehicle_route_handoffs(h).next().is_none());
        assert!(w.conflict_reservation(h).is_none());
        true
    }
}

#[test]
fn both_crossings_and_parking_in_the_same_world() {
    drive(Plan::Car, 0);
}

#[test]
fn both_crossings_on_crest_and_sag() {
    assert_eq!(drive(Plan::Car, 24), drive(Plan::Car, -24));
}

#[test]
fn signed_grade_is_bound_to_both_documents_and_registered_windows() {
    for plan in [Plan::Car, Plan::Bus] {
        check_grade_binding(plan);
    }
}

fn check_grade_binding(plan: Plan) {
    let make = |rise| plan.source(rise);
    let profile = CompileProfile::single_network_1m_stable_entities();
    for h in [25, -25, i32::MIN] {
        assert!(matches!(
            turn::verify(&[make(h)], &profile, u64::MAX),
            Err(turn::Failure::Geometry(16))
        ));
    }
    let mut single = junction();
    single.corridor_rise_mm = 1;
    assert!(matches!(
        turn::verify(&[single], &profile, u64::MAX),
        Err(turn::Failure::Missing("变坡连接车道"))
    ));
    let a = compile(&make(24));
    let b = compile(&make(-24));
    let mut mixed = b.objects();
    assert_ne!(mixed.corridor, a.objects().corridor);
    mixed.corridor = a.objects().corridor;
    assert!(rebuild_with_sources(&b, mixed).is_err());
    assert!(turn::replay(&make(-24), a.objects(), &profile, u64::MAX).is_err());
    let mut w = TrafficWorld::install(setup(&a, 1)).unwrap();
    register_path(&mut w, &a, CIRCUIT, plan);
    let before = w.capture_snapshot().unwrap();
    let binding = w.world_binding();
    let cursor = w.event_cursor();
    let old = rebuild_with_sources(&a, a.objects()).unwrap();
    let new = rebuild_with_sources(&b, b.objects()).unwrap();
    assert!(matches!(
        revisions::prepare_sources(
            &mut w,
            setup(&b, 1),
            &b.diff_from(&a).unwrap(),
            Some((&old.sources, &new.sources))
        ),
        Err(crate::CutoverError::RouteRevalidationFailed)
    ));
    assert_eq!(before, w.capture_snapshot().unwrap());
    assert_eq!(cursor, w.event_cursor());
    assert_eq!(binding, w.world_binding());
}

#[test]
fn the_wider_window_cannot_be_squeezed_between_the_old_junctions() {
    let profile = CompileProfile::single_network_1m_stable_entities();
    let mut source = Plan::Car.source(24);
    let check = |j: &Junction| turn::verify(std::slice::from_ref(j), &profile, u64::MAX);
    // 两侧锚点都要在后轴轨迹矩形内，不能只加宽许可。
    for side in &mut source.accesses[0].sides {
        side.2 = 85_000;
    }
    assert!(matches!(
        check(&source),
        Err(turn::Failure::Missing("锚点未在轨迹内"))
    ));
    for (lo, hi, blocked) in [
        (22_000, 82_000, Some(0)),
        (23_000, 78_000, Some(2)),
        (22_500, 77_500, None),
    ] {
        let a = &mut source.accesses[0];
        for side in &mut a.sides {
            side.1 = lo;
            side.2 = hi;
        }
        a.trace.min[0] = -55_000 - hi;
        a.trace.max[0] = -55_000 - lo;
        match blocked {
            Some(path) => {
                assert!(
                    matches!(check(&source), Err(turn::Failure::Intrusion(n, _, 276)) if n == path)
                );
            }
            None => {
                check(&source).unwrap();
            }
        }
    }
    let mut different = layout(105_000, Plan::Car.window());
    different.corridor_rise_mm = 24;
    assert!(matches!(
        check(&different),
        Err(turn::Failure::Geometry(16))
    ));
}

#[test]
fn bus_crosses_twice_on_level_crest_and_sag() {
    assert_eq!(drive(Plan::Bus, 24), drive(Plan::Bus, -24));
    drive(Plan::Bus, 0);
}

fn drive(plan: Plan, rise: i32) -> Vec<trace::Sample> {
    eprintln!(
        "混行 {plan:?} 坡高 {rise:+} mm 连接边 {} mm 许可 {:?} mm",
        plan.link_mm(),
        plan.window()
    );
    let source = plan.source(rise);
    let t = compile(&source);
    let mut w = TrafficWorld::install(setup(&t, 1)).unwrap();
    let bus = fleet()
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9_900)
        .unwrap() as u32;
    let (mut cycle, [turn, straight]) = Circuit::start_with(
        &mut w,
        &t,
        if plan == Plan::Bus { bus } else { 1 - bus },
        plan,
    );
    let h = w.state.committed.live_order[0];
    let s = spawn(&mut w, straight, 1 - bus, 36_000, 0);
    let b = spawn(&mut w, turn, bus, 60_000, 0);
    let mut check = trace::Check::read(&w, &t, [h, s, b], plan);
    let initial = w.capture_snapshot().unwrap();
    let mut control = matrix::resume_input(&initial, setup(&t, 3));
    let [loop_car, other, _] = control.state.committed.live_order[..] else {
        panic!()
    };
    control.despawn_vehicle(other).unwrap();
    control.step(TickInput::new(STEP)).unwrap();
    assert!(control.conflict_reservation(loop_car).is_some());
    let mut cold = matrix::resume_input(&initial, setup(&t, 3));
    let mut gates = Vec::new();
    let mut bus_held = [false; 2];
    let mut released = 0;
    let mut held = None;
    let mut starts = vec![];
    let mut finish = vec![];
    let mut front = [false; 2];
    let mut active = false;
    for step in 1..=5_000 {
        let old = [h, s, b].map(|car| w.vehicle(car).unwrap());
        let mut replay = cycle;
        cycle.advance(&mut w);
        replay.advance(&mut cold);
        assert_eq!(cycle, replay);
        let saved = matrix::equal(&w, &cold);
        check.step(&t, &w, &cold, old);
        if step == 1 {
            use crate::ConflictDecisionOutcome::{Granted, NoGrant};
            let decision = |v| {
                w.latest_conflict_decisions()
                    .iter()
                    .find(|d| d.vehicle == v)
                    .unwrap()
                    .outcome
            };
            assert_eq!(decision(s), Granted);
            assert_eq!(
                decision(h),
                NoGrant(crate::ConflictNoGrantReason::ConflictOccupied)
            );
        }
        if let Some(held) = w.conflict_reservation(b) {
            bus_held[held.maneuver_occurrence_index() as usize] = true;
        }
        let now = w
            .conflict_reservation(h)
            .map(|p| p.maneuver_occurrence_index());
        let mut checkpoint = false;
        if now != held {
            if let Some(n) = now {
                assert_eq!(n as usize, gates.len());
                gates.push(step);
            } else {
                released += 1;
            }
            held = now;
            checkpoint = true;
        }
        if let Some(record) = w.vehicle_route_handoffs(h).next() {
            let i = cycle.granted - 1;
            assert_eq!(record.source_index, cycle.visits[i]);
            assert!(now.is_none());
            if !active {
                starts.push(step);
                let mut wrong = saved.clone();
                wrong.vehicles[0].handoffs[0].source_index = cycle.visits[1 - i];
                assert!(matches!(
                    reject(&t, &wrong),
                    crate::SnapshotRestoreError::InvalidHandoffState
                ));
                let mut swapped = saved.clone();
                let [first, second] = swapped.routes[0].windows.as_mut_slice() else {
                    panic!()
                };
                std::mem::swap(&mut first.stations_mm, &mut second.stations_mm);
                assert!(matches!(
                    reject(&t, &swapped),
                    crate::SnapshotRestoreError::InvalidHandoffState
                ));
                // 两个窗口若均包含本次车头交接站位，互换站位仍可恢复。
                let mut overlap = saved.clone();
                for (win, wide) in overlap.routes[0]
                    .windows
                    .iter_mut()
                    .zip([[32_000, 74_000], [26_000, 65_000]])
                {
                    win.stations_mm = wide;
                }
                let _valid = matrix::resume_input(&overlap, setup(&t, 3));
                checkpoint = true;
            }
            if record.front_handed_off && !front[i] {
                front[i] = true;
                checkpoint = true;
            }
            active = true;
        } else if active {
            finish.push(step);
            active = false;
            checkpoint = true;
        }
        if checkpoint || cycle.parked == Some(step) {
            cold = matrix::resume_input(&saved, setup(&t, 3));
        }
        if cycle.finished(&w)
            && [b, s]
                .into_iter()
                .all(|v| w.vehicle(v).unwrap().status() == VehicleStatus::Completed)
        {
            assert_eq!(gates.len(), 6);
            assert_eq!(bus_held, [true, true]);
            assert_eq!(released, 6);
            assert_eq!(front, [true, true]);
            assert_eq!((starts.len(), finish.len()), (2, 2));
            check.finish(&source, &t, &w);
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            eprintln!(
                "联合通过 授权={gates:?} 横移={starts:?} 清尾={finish:?} 停车={:?} 完成={step}",
                cycle.parked
            );
            return check.samples();
        }
    }
    panic!("未排空");
}

fn reject(t: &Trial, broken: &crate::CapturedSnapshot) -> crate::SnapshotRestoreError {
    let x = setup(t, 3);
    match crate::restore_lfrs(
        &crate::encode_lfrs(broken),
        x.revision,
        x.profiles,
        x.source,
        x.config,
        x.execution,
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    ) {
        Ok(_) => panic!("错圈横移恢复成功"),
        Err(e) => e,
    }
}

#[test]
fn both_access_envelopes_must_fit_the_bus() {
    let check = |j: Junction| {
        turn::verify(
            &[j],
            &CompileProfile::single_network_1m_stable_entities(),
            u64::MAX,
        )
    };
    let mut j = network();
    // 20 m 仍会侵入 A 出口附近的受保护车姿。
    for side in &mut j.accesses[0].sides {
        side.1 = 20_000;
    }
    j.accesses[0].trace.max[0] = -75_000;
    assert!(matches!(check(j), Err(turn::Failure::Intrusion(0, _, 276))));
    let mut j = network();
    j.parking.as_mut().unwrap().entries[0].front_mm = 30_000;
    assert!(matches!(
        check(j),
        Err(turn::Failure::Missing("停车锚点后轴包络或平面站位"))
    ));
}

// 两次经过的物理边完全相同，只有路线下标和车头交接范围能区分它们。
#[test]
fn cutover_checks_both_occurrences_before_and_after_the_first_crossing() {
    migrate(Plan::Car, 0)
}

#[test]
fn both_crossings_after_graded_corridor_rebind() {
    for rise in [24, -24] {
        migrate(Plan::Car, rise);
    }
}

#[test]
fn bus_crosses_twice_after_rebind() {
    for rise in [0, 24, -24] {
        migrate(Plan::Bus, rise);
    }
}

fn migrate(plan: Plan, rise: i32) {
    eprintln!("换版 {plan:?} 坡高 {rise:+} mm");
    let sources = [38_000, 39_000, 40_000].map(|front| {
        let mut j = plan.source(rise);
        j.parking.as_mut().unwrap().entries[0].front_mm = front;
        j
    });
    let versions = sources.each_ref().map(compile);
    let mut w = TrafficWorld::install(setup(&versions[0], 1)).unwrap();
    let bus = fleet()
        .profiles()
        .iter()
        .position(|p| p.length_mm() == 9_900)
        .unwrap() as u32;
    let (mut cycle, _) = Circuit::start_with(
        &mut w,
        &versions[0],
        if plan == Plan::Bus { bus } else { 1 - bus },
        plan,
    );
    let h = w.state.committed.live_order[0];
    let origin = w.vehicle(h).unwrap();
    let route = origin.route();
    let mut crossings = trace::Crossings::new(plan);
    let saved = w.capture_snapshot().unwrap();
    let [first, second] = saved.routes[0].windows.as_slice() else {
        panic!()
    };
    let [i, j] = cycle.visits;
    assert_eq!((first.source_index, second.source_index), (i, j));
    let edges = saved.routes[0].edges();
    assert_eq!(
        edges[i as usize..=i as usize + 1],
        edges[j as usize..=j as usize + 1]
    );
    assert!(first.stations_mm[1] < second.stations_mm[0]);
    let mut commits = Vec::new();
    let mut cold = matrix::resume_input(&saved, setup(&versions[0], 3));
    for step in 1..=4_000 {
        let prior = w.vehicle(h).unwrap();
        let mut replay = cycle;
        cycle.advance(&mut w);
        replay.advance(&mut cold);
        assert_eq!(cycle, replay);
        matrix::equal(&w, &cold);
        let n = commits.len();
        if crossings.step(&versions[n], &w, &cold, h, prior).is_some()
            && w.vehicle_route_handoffs(h).next().is_none()
        {
            crossings.verify_revision(&sources[n], &versions[n], &w, origin, n);
        }
        if n < 2 && cycle.granted == n && w.vehicle_route_handoffs(h).next().is_none() {
            let (a, b) = (&versions[n], &versions[n + 1]);
            assert_eq!(a.objects().corridor, b.objects().corridor);
            let old = rebuild_with_sources(a, a.objects()).unwrap();
            let new = rebuild_with_sources(b, b.objects()).unwrap();
            let diff = b.diff_from(a).unwrap();
            let tx = revisions::prepare_sources(
                &mut w,
                setup(b, 1),
                &diff,
                Some((&old.sources, &new.sources)),
            )
            .unwrap();
            let _events = tx.commit(&mut w).unwrap();
            commits.push(step);
            let rebound = w.capture_snapshot().unwrap();
            assert_eq!(rebound.routes(), saved.routes());
            for (idx, win) in w.route_handoff_windows(route).unwrap() {
                assert_eq!(win.revision(), w.revision().network_revision());
                assert_eq!(
                    win.window().stations_mm,
                    if *idx == i {
                        first.stations_mm
                    } else {
                        second.stations_mm
                    }
                );
            }
            cold = matrix::resume_input(&rebound, setup(b, 3));
        }
        if cycle.finished(&w) {
            assert_eq!(commits.len(), 2);
            assert!(w.state.conflict_read().duties().is_empty());
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            eprintln!(
                "同一走廊出现 {i}/{j} 换版={commits:?} 停车={:?} 完成={step}",
                cycle.parked
            );
            return;
        }
    }
    panic!("换版后回环未完成");
}
