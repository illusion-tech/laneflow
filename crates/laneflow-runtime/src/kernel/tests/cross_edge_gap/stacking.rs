//! 叠放序列、叠放间距与限时驶离（联合设计 §6.11 与 §6.11.1，#1874）。
//!
//! 冲突段止于 70 m，出口从 80 m 开始，下一道 Gate 在出口末端。除另行说明外车长 4.5 m，候选停在停止线上。

use super::lifecycle::revise;
use super::*;
use crate::{
    CutoverError, ParkingError, RebindParkingTarget, ReplaceError, ReserveParkingTarget,
    SpawnError, VirtualEntryAnchorSelector,
};
use laneflow_static_contract::ParkingFacilityOrdinal;

#[path = "duties.rs"]
mod duties;

const FACILITY: ParkingFacilityOrdinal = ParkingFacilityOrdinal::from_raw(0);
const CLEAR_MM: u32 = 70_000;
/// 候选单车授权的终点。
const SINGLE_MM: u32 = CLEAR_MM + CAR_MM;
/// 远处的下一道 Gate。
const FAR_MM: u32 = 140_000;
const STEPS_MS: [u64; 3] = [4, 16, 100];

fn metres(from_mm: u32, to_mm: u32) -> f64 {
    f64::from(to_mm - from_mm) / 1_000.0
}

/// 下一道 Gate 在 `gate_mm` 处，出口上的停车入口在 `stops_mm`。
fn street(clear_mm: u32, gate_mm: u32, stops_mm: &[u32], profiles: &[Profile]) -> Network {
    let mut network = Merge {
        own_m: metres(STOP_MM, clear_mm),
        side_m: 16.4,
        later_m: None,
        exit_m: metres(EXIT_MM, gate_mm),
        side: false,
    }
    .network();
    network.parking = stops_mm
        .iter()
        .map(|&stop_mm| ("exit", metres(EXIT_MM, stop_mm)))
        .collect();
    network.profiles = profiles.to_vec();
    network
}

const SLOW: Profile = Profile {
    max_accel: 0.5,
    ..CAR
};
const WIDE_GAP: Profile = Profile {
    min_gap_m: 3.0,
    ..CAR
};

/// 各车型的叠放间距。
fn gaps(delta_ms: u64, profiles: &[Profile]) -> Vec<u32> {
    let scene = bench(street(CLEAR_MM, FAR_MM, &[], profiles), delta_ms, 1, &[]);
    scene.world.state.binding.stack_gaps_mm.to_vec()
}

fn gap(delta_ms: u64) -> u32 {
    gaps(delta_ms, &[CAR])[0]
}

/// 只有一辆前车时，它须到达的位置，也就是候选的授权终点。
fn stacked_mm(gap_mm: u32) -> u32 {
    SINGLE_MM + gap_mm + CAR_MM
}

impl Bench {
    /// 放入一辆停在停车入口 `stop_mm` 的车，车头在它之前 `short_mm` 处。
    fn park(&mut self, stop_mm: u32, short_mm: u32) -> usize {
        self.place((OWN, 0, stop_mm - short_mm, 0));
        let car = self.cars.len() - 1;
        self.stop_at_on(car, 2, stop_mm - EXIT_MM);
        car
    }

    /// 出口上 `station_mm` 处的停车入口。
    fn anchor(&self, station_mm: u32) -> VirtualEntryAnchorSelector {
        let revision = self.world.revision();
        let entries = revision
            .traffic()
            .relations()
            .parking_facility(FACILITY)
            .unwrap()
            .virtual_entries();
        let at = entries
            .iter()
            .position(|entry| entry.progress_mm() == station_mm)
            .unwrap();
        VirtualEntryAnchorSelector::from_raw(at as u32)
    }

    /// 预约出口上 `station_mm` 处的停车入口，返回是否成功。
    fn reserves(&mut self, car: usize, hop: u32, station_mm: u32) -> bool {
        self.try_reserve(car, hop, station_mm).is_ok()
    }

    fn try_reserve(&mut self, car: usize, hop: u32, station_mm: u32) -> Result<(), ParkingError> {
        let target = ReserveParkingTarget::VirtualPool {
            facility: FACILITY,
            entry_anchor: self.anchor(station_mm),
            entry_route_occurrence: hop,
        };
        let vehicle = self.cars[car].vehicle;
        self.world.reserve_parking(vehicle, target).map(|_| ())
    }

    /// 已在出口上、预约了停车的车辆改绑到从出口开始的路线，停车入口不变，返回是否成功。
    fn trims(&mut self, car: usize, route: &(crate::RouteHandle, Vec<u32>)) -> bool {
        self.stop_mm(car)
            .is_some_and(|stop_mm| self.rebinds(car, route, stop_mm))
    }

    /// 已在出口上、预约了停车的车辆改绑路线，并改在里程 `stop_mm` 处停车，返回是否成功。
    fn rebinds(
        &mut self,
        car: usize,
        route: &(crate::RouteHandle, Vec<u32>),
        stop_mm: u32,
    ) -> bool {
        self.try_rebind(car, route, stop_mm) == Some(Ok(()))
    }

    /// 车辆还没有完全驶入出口时为空。
    fn try_rebind(
        &mut self,
        car: usize,
        (route, stations): &(crate::RouteHandle, Vec<u32>),
        stop_mm: u32,
    ) -> Option<Result<(), ParkingError>> {
        let vehicle = self.cars[car].vehicle;
        let state = self.world.vehicle(vehicle).unwrap();
        let hop = stations.iter().position(|&at| at == EXIT_MM).unwrap() as u32;
        if self.cars[car].stations[state.route_edge_index() as usize] != EXIT_MM {
            return None;
        }
        let target = RebindParkingTarget::VirtualPool {
            facility: FACILITY,
            new_route: *route,
            new_current_route_occurrence: hop,
            new_entry_anchor: self.anchor(stop_mm - EXIT_MM),
            new_entry_route_occurrence: hop,
        };
        let rebound = self.world.rebind_parking_route(vehicle, target);
        if rebound.is_ok() {
            self.cars[car].stations.clone_from(stations);
        }
        Some(rebound.map(|_| ()))
    }

    /// 切换到目标修订；被拒绝时世界不变。
    fn switch(&mut self, revision: &super::lifecycle::Revision) -> Result<(), CutoverError> {
        let before = self.digest();
        let result = self
            .prepare(revision)
            .and_then(|transaction| transaction.commit(&mut self.world).map(|_| ()));
        assert!(result.is_ok() || self.digest() == before);
        result
    }

    /// 已预约停车的车辆先改到远处，再改在 `stop_mm` 处停车，返回后一步是否成功。路线始终不变。
    fn reserves_again(&mut self, car: usize, stop_mm: u32) -> bool {
        let route = self.state(car).route;
        let stations = self.cars[car].stations.clone();
        self.rebinds(car, &(route, stations), stop_mm)
    }

    /// 在已登记的路线上放入车辆。
    fn spawn_on(
        &mut self,
        (route, stations): &(crate::RouteHandle, Vec<u32>),
        profile: u32,
        front_mm: u32,
        speed: u32,
    ) -> Result<(), SpawnError> {
        let edge = stations.partition_point(|&at| at < front_mm) - 1;
        let input = crate::VehicleSpawnInput::new(
            VehicleProfileOrdinal::from_raw(profile),
            *route,
            edge as u32,
            front_mm - stations[edge],
            speed,
        );
        let vehicle = self.world.spawn_vehicle(input.with_open_entrance())?;
        self.cars.push(Placed {
            vehicle,
            stations: stations.clone(),
        });
        Ok(())
    }

    /// 登记一条经过出口的路线，返回它和各段起点的里程；出口总是从 80 m 开始。
    fn route(&mut self, route: Route) -> (crate::RouteHandle, Vec<u32>) {
        let (input, mut stations) = self.input_on(route, 0, 1_000, 0);
        if route[0] == "exit" {
            stations.iter_mut().for_each(|at| *at += EXIT_MM);
        }
        (input.route(), stations)
    }

    /// 已预约的停车入口在出口上的里程。
    fn stop_mm(&self, car: usize) -> Option<u32> {
        let state = &self.world.state;
        let vehicle = self.cars[car].vehicle;
        let Some(crate::ParkingBinding::Reserved(stop)) = state.committed.parking.binding(vehicle)
        else {
            return None;
        };
        Some(EXIT_MM + state.read_view().reservation_anchor(stop).unwrap().1)
    }

    /// 已提交预约的授权终点。
    fn endpoint_mm(&self, car: usize) -> Option<u32> {
        let held = self.world.conflict_reservation(self.cars[car].vehicle)?;
        let end = held.downstream_target();
        Some(self.cars[car].stations[end.route_edge_index() as usize] + end.progress_mm())
    }

    /// 推进一步；每辆车的行程都不得少于紧急制动的行程。
    fn step_all_in_time(&mut self) {
        let before: Vec<_> = (0..self.cars.len())
            .map(|car| (!self.completed(car)).then(|| (self.front_mm(car), self.speed_mm_s(car))))
            .collect();
        self.step_gently();
        let delta_s = self.world.config().fixed_delta_time_ms() as f64 / 1_000.0;
        let decel = f64::from(EMERGENCY_MM_S2);
        for (car, before) in before.into_iter().enumerate() {
            if let Some((from, speed)) = before
                && !self.completed(car)
            {
                let speed = f64::from(speed);
                let braking_s = delta_s.min(speed / decel);
                let least = (speed - decel * braking_s / 2.0) * braking_s;
                let travel = f64::from(self.front_mm(car) - from);
                assert!(
                    travel >= least - 2.0,
                    "{car} 在 {from}: {travel} mm，少于 {least}"
                );
            }
        }
    }

    /// 同 [`Bench::until`]，每一步都核对行程。
    fn until_in_time(&mut self, limit_ms: u64, done: impl Fn(&Self) -> bool) -> bool {
        let ticks = limit_ms / self.world.config().fixed_delta_time_ms();
        (0..ticks).any(|_| {
            self.step_all_in_time();
            done(self)
        })
    }

    /// 拍初预览是否认为第一道 Gate 后的空间足够。
    fn previews_open(&mut self, car: usize) -> bool {
        self.previews_open_at(car, 0)
    }

    fn previews_open_at(&mut self, car: usize, hop: u32) -> bool {
        let state = &mut self.world.state;
        state.ensure_current_occupancy().unwrap();
        let read = state.read_view();
        let vehicle = read.vehicle_state(self.cars[car].vehicle).unwrap();
        !read
            .conflict_storage_blocks_approach(
                vehicle,
                hop,
                read.conflict_read(),
                false,
                Default::default(),
            )
            .unwrap()
    }

    /// 直接改写车辆的已提交状态。
    fn edit(&mut self, car: usize, change: impl FnOnce(&mut crate::VehicleState)) {
        let state = &mut self.world.state;
        let index = self.cars[car].vehicle.index() as usize;
        change(
            state
                .committed
                .vehicles
                .slot_mut(index)
                .state
                .as_mut()
                .unwrap(),
        );
        state.invalidate_occupancy_source();
    }

    /// 让车辆静止在 `front_mm`，预约不变。
    fn stand(&mut self, car: usize, front_mm: u32) {
        let stations = &self.cars[car].stations;
        let edge = stations.partition_point(|&at| at < front_mm) - 1;
        let progress_mm = front_mm - stations[edge];
        self.edit(car, |row| {
            row.route_edge_index = edge as u32;
            row.progress_mm = progress_mm;
            (row.carry_um, row.speed_mm_s) = (0, 0);
        });
        self.world.state.committed.settle_clearing_duties();
    }

    /// 为 `car` 的预约腾让的各辆车和它们须到达的里程，由近及远。
    fn owed_to(&self, car: usize) -> Vec<(usize, u32)> {
        let read = self.world.state.conflict_read();
        let duties = read.duties_to(self.cars[car].vehicle).iter();
        duties
            .map(|duty| {
                let same = |car: &Placed| car.vehicle == duty.vehicle;
                let owes = self.cars.iter().position(same).unwrap();
                let hop = duty.required.route_edge_index() as usize;
                let required_mm = self.cars[owes].stations[hop] + duty.required.progress_mm();
                (owes, required_mm)
            })
            .collect()
    }
}

#[test]
fn a_vehicle_draws_up_to_within_its_stacking_gap() {
    const REAR_MM: u32 = 100_000;
    let profiles = [CAR, SLOW, WIDE_GAP];
    for (delta_ms, expected) in [
        (4, [2_190, 2_828, 3_286]),
        (16, [2_043, 2_138, 3_064]),
        (100, [2_006, 2_020, 3_010]),
        (1_000, [2_002, 2_002, 3_002]),
    ] {
        let gaps = gaps(delta_ms, &profiles);
        assert_eq!(gaps, expected, "{delta_ms}");
        for (profile, gap_mm) in (0..).zip(gaps) {
            for back_mm in [0, 1, 40, 3_000] {
                let stop_mm = REAR_MM + CAR_MM;
                let network = street(CLEAR_MM, FAR_MM, &[stop_mm], &profiles);
                let front_mm = REAR_MM - gap_mm - back_mm;
                let mut scene = bench(network, delta_ms, 1, &[(OWN, profile, front_mm, 0)]);
                scene.park(stop_mm, 0);
                assert!(
                    scene
                        .until(60_000, |scene| scene.front_mm(0) >= REAR_MM - gap_mm)
                        .is_some(),
                    "步长 {delta_ms} ms，车型 {profile}，起点再后退 {back_mm} mm"
                );
            }
        }
    }
}

#[test]
fn the_space_ahead_is_measured_with_the_gap_of_each_follower() {
    let profiles = [CAR, SLOW, WIDE_GAP];
    for delta_ms in [4, 16, 100, 1_000] {
        let gaps = gaps(delta_ms, &profiles);
        for (subject, leader) in [(0, 0), (1, 1), (0, 1), (2, 0)] {
            let target_mm = stacked_mm(gaps[subject as usize]);
            let stop_mm = target_mm + gaps[leader as usize] + CAR_MM;
            // 行程余数不足 1 mm，不能算作让出的空间。
            for (short_mm, carry_um, fits) in [(0, 0, true), (1, 0, false), (1, 999, false)] {
                let network = street(CLEAR_MM, FAR_MM, &[stop_mm], &profiles);
                let cars = [
                    (OWN, subject, STOP_MM, 0),
                    (OWN, leader, target_mm - 3_000, 2_000),
                ];
                let mut scene = bench(network, delta_ms, 1, &cars);
                let parked = scene.park(stop_mm, short_mm);
                scene.edit(parked, |state| state.carry_um = carry_um);
                scene.step_gently();
                let name = format!("步长 {delta_ms} ms，车型 {subject} 与 {leader}，短 {short_mm}");
                assert_eq!(scene.holds(0), fits, "{name}");
                if fits {
                    assert_eq!(scene.endpoint_mm(0), Some(target_mm), "{name}");
                    assert!(
                        scene.until(60_000, |scene| !scene.holds(0)).is_some(),
                        "{name}: 没有清空"
                    );
                    assert!(scene.front_mm(1) >= target_mm, "{name}");
                }
            }
        }
    }
}

#[test]
fn a_vehicle_with_no_one_to_follow_keeps_the_minimum_gap() {
    for delta_ms in STEPS_MS {
        let margin_mm = gap(delta_ms) - MIN_GAP_MM;
        for (short_mm, fits) in [(0, true), (1, false)] {
            let stop_mm = SINGLE_MM + MIN_GAP_MM + CAR_MM - short_mm;
            let network = street(CLEAR_MM, FAR_MM, &[stop_mm], &[CAR]);
            let mut scene = bench(network, delta_ms, 1, &[(OWN, 0, STOP_MM, 0)]);
            scene.park(stop_mm, 0);
            scene.step_gently();
            assert_eq!(scene.holds(0), fits, "步长 {delta_ms}，短 {short_mm}");
            if fits {
                assert_eq!(scene.endpoint_mm(0), Some(SINGLE_MM));
                // 可能差几毫米没有清空，只由停稳余量引起。
                let near = |scene: &mut Bench| scene.front_mm(0) >= SINGLE_MM - margin_mm;
                assert!(scene.until(60_000, near).is_some());
            }
        }
    }
}

#[test]
fn a_leader_counts_only_if_it_can_make_the_room_itself() {
    for delta_ms in STEPS_MS {
        let target_mm = stacked_mm(gap(delta_ms));
        let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, target_mm - 3_000, 2_000)];
        for (short_mm, fits) in [(0, true), (1, false)] {
            // 前车预约的停车入口，以及前方的下一道 Gate。
            let stop_mm = target_mm - short_mm;
            let mut parks = bench(
                street(CLEAR_MM, FAR_MM, &[stop_mm], &[CAR]),
                delta_ms,
                1,
                &cars,
            );
            parks.stop_at_on(1, 2, stop_mm - EXIT_MM);
            let gate = bench(street(CLEAR_MM, stop_mm, &[], &[CAR]), delta_ms, 1, &cars);
            // 前车登记另一条路线，分叉处就是所需路段的末端。
            let fork = Fork {
                own: (1, 10.0),
                exit_m: metres(EXIT_MM, stop_mm),
                left_m: 37.5,
                side: false,
                min_gaps_m: vec![2.0],
            };
            let [subject, leader] = cars;
            let cars = [(RIGHT, 0, subject.2, 0), (LEFT, 0, leader.2, leader.3)];
            let route = bench(fork.network(), delta_ms, 1, &cars);
            for (name, mut scene) in [("停车入口", parks), ("Gate", gate), ("分叉", route)] {
                scene.step_gently();
                assert_eq!(
                    scene.holds(0),
                    fits,
                    "{name}，步长 {delta_ms}，短 {short_mm}"
                );
                if fits {
                    assert_eq!(scene.endpoint_mm(0), Some(target_mm));
                    assert!(scene.until(60_000, |scene| !scene.holds(0)).is_some());
                }
            }
        }
    }
}

#[test]
fn a_leader_from_another_approach_counts_once_its_rear_has_merged() {
    // 冲突段止于 74.5 m，前车的车尾还没有让出 81 m 之前的空间，它从未持有过与候选相同的预约。
    for (rear_mm, counts) in [(EXIT_MM, true), (EXIT_MM - 1, false)] {
        let network = Merge {
            own_m: 14.5,
            side_m: 16.4,
            later_m: None,
            exit_m: 60.0,
            side: true,
        };
        let cars = [(OWN, 0, STOP_MM, 0), (SIDE, 0, rear_mm + CAR_MM, 1_000)];
        let mut scene = bench(network.network(), 100, 1, &cars);
        scene.step_gently();
        assert_eq!(scene.holds(0), counts, "{rear_mm}");
        assert!(scene.finishes());
    }
}

#[test]
fn a_leader_at_the_next_gate_must_leave_the_room_behind_it() {
    // 下一道 Gate 比前车须到达的位置近 1 mm。前车停在这道门前，与候选在同一拍获准；此后它持有这道门的
    // 预约。候选须等到它让出单车所需的空间。
    let target_mm = stacked_mm(gap(100));
    let network = street(CLEAR_MM, target_mm - 1, &[], &[CAR]);
    let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, target_mm - 1 - 2_000, 2_000)];
    let mut scene = bench(network, 100, 1, &cars);
    let mut waited = [false; 2];
    loop {
        let clear = scene.front_mm(1) >= SINGLE_MM + MIN_GAP_MM + CAR_MM;
        let passed = scene.front_mm(1) >= target_mm;
        scene.step_gently();
        assert_eq!(scene.holds(0), clear);
        if clear {
            break;
        }
        waited[usize::from(passed)] = true;
    }
    assert!(waited[0]);
    assert!(scene.finishes());
}

#[test]
fn a_leader_must_reach_its_position_within_three_seconds() {
    for delta_ms in STEPS_MS {
        let target_mm = stacked_mm(gap(delta_ms));
        for (back_mm, soon) in [(3_000, true), (3_001, false)] {
            let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, target_mm - back_mm, 1_000)];
            let network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
            let mut scene = bench(network, delta_ms, 1, &cars);
            assert_eq!(scene.previews_open(0), soon);
            scene.step_gently();
            assert_eq!(scene.holds(0), soon, "步长 {delta_ms}，{back_mm} mm");
            assert!(scene.finishes());
        }
        // 候选以 4 m/s 驶来，紧急制动须 2 m。前车静止，不能很快让开；候选停不住时仍可获准。
        for (back_mm, open) in [(2_000, false), (1_999, true)] {
            let cars = [
                (OWN, 0, STOP_MM - back_mm, 4_000),
                (OWN, 0, target_mm - 3_000, 0),
            ];
            let network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
            let mut scene = bench(network, delta_ms, 1, &cars);
            assert_eq!(
                scene.previews_open(0),
                open,
                "步长 {delta_ms}，{back_mm} mm"
            );
            // 两种情形都不截停。前车起步以后，停在门前的候选也能获准。
            assert!(scene.until_in_time(10_000, |scene| scene.holds(0)));
            assert!(scene.finishes());
        }
    }
}

#[test]
fn members_with_and_without_a_reservation_are_stacked_together() {
    // 三辆车依次驶出停止线，前方停着一辆车。第三辆获准时，第一辆已经释放预约，第二辆仍持有。
    const CLEAR_MM: u32 = 74_500;
    for delta_ms in STEPS_MS {
        let gap_mm = gap(delta_ms);
        let target_mm = CLEAR_MM + 3 * CAR_MM + 2 * gap_mm;
        let stop_mm = target_mm + gap_mm + CAR_MM;
        for (short_mm, fits) in [(0, true), (1, false)] {
            let stop_mm = stop_mm - short_mm;
            let cars = [0, 1, 2].map(|at| (OWN, 0, STOP_MM - at * (CAR_MM + 3_000), 0));
            let network = street(CLEAR_MM, FAR_MM, &[stop_mm], &[CAR]);
            let mut scene = bench(network, delta_ms, 1, &cars);
            scene.park(stop_mm, 0);
            assert!(scene.until_in_time(60_000, |scene| scene.holds(2)));
            let name = format!("步长 {delta_ms}，短 {short_mm}");
            assert_eq!(scene.endpoint_mm(2) == Some(target_mm), fits, "{name}");
            if fits {
                assert_eq!([scene.holds(0), scene.holds(1)], [false, true], "{name}");
            }
            assert!(scene.until(60_000, |scene| !scene.holds(2)).is_some());
        }
    }
}

#[test]
fn vehicles_are_not_cut_short_by_the_space_beyond_the_gate() {
    for delta_ms in STEPS_MS {
        let gap_mm = gap(delta_ms);
        // 门后停着一辆没有预约、不再前进的车。
        for (at, rear_mm) in (0_u32..).zip((CLEAR_MM + 100..SINGLE_MM + MIN_GAP_MM).step_by(1_600))
        {
            let stop_mm = rear_mm + CAR_MM;
            if stop_mm <= EXIT_MM {
                continue;
            }
            let speed = [4_000, 8_000, 12_000][at as usize % 3];
            let network = street(CLEAR_MM, FAR_MM, &[stop_mm], &[CAR]);
            let mut scene = bench(network, delta_ms, 1, &[(OWN, 0, 25_000, speed)]);
            scene.park(stop_mm, 0);
            scene.stops_in_time(0);
            assert!(!scene.holds(0));
        }
        // 只容得下一辆。
        for (room_mm, speed, spacing_mm) in [
            (200, 4_000, 9_000),
            (3_000, 8_000, 14_000),
            (6_000, 12_000, 25_000),
        ] {
            let stop_mm = SINGLE_MM + MIN_GAP_MM + room_mm + CAR_MM;
            let cars = [
                (OWN, 0, 40_000, speed),
                (OWN, 0, 40_000 - spacing_mm, speed),
            ];
            let network = street(CLEAR_MM, FAR_MM, &[stop_mm], &[CAR]);
            let mut scene = bench(network, delta_ms, 1, &cars);
            scene.park(stop_mm, 0);
            assert!(
                scene.until_in_time(60_000, |scene| scene.front_mm(1) >= STOP_MM - 2
                    && scene.speed_mm_s(1) == 0)
            );
            assert!(scene.front_mm(0) > STOP_MM && !scene.holds(0) && scene.front_mm(1) <= STOP_MM);
        }
        // 车队依次通过，前车在后车接近时释放预约；最后一段出口容不下全部车辆。
        for (spacing_mm, speed) in [
            (6_500, 0),
            (8_000, 4_000),
            (10_000, 8_000),
            (14_000, 12_000),
        ] {
            let cars = [0, 1, 2, 3].map(|at| (OWN, 0, STOP_MM - 1_000 - at * spacing_mm, speed));
            let stop_mm = CLEAR_MM + 4 * (CAR_MM + gap_mm);
            let network = street(CLEAR_MM, FAR_MM, &[stop_mm], &[CAR]);
            let mut scene = bench(network, delta_ms, 1, &cars);
            scene.park(stop_mm, 0);
            assert!(scene.until_in_time(90_000, |scene| {
                (0..3).all(|car| scene.front_mm(car) > STOP_MM && !scene.holds(car))
                    && scene.front_mm(3) >= STOP_MM - 2
                    && scene.speed_mm_s(3) == 0
            }));
            assert!(scene.front_mm(3) <= STOP_MM);
        }
    }
}

#[test]
fn a_vehicle_does_not_wait_in_the_crossing_for_a_long_queue_to_move() {
    // 出口上停着一列车，同时起步。候选等在停止线上，进入冲突区以后很快就能清空。
    for delta_ms in STEPS_MS {
        for count in [2, 8] {
            let queue = (0..count)
                .rev()
                .map(|at| (OWN, 0, EXIT_MM + 1_000 + at * 6_600, 0));
            let cars: Vec<Run> = [(OWN, 0, STOP_MM, 0)].into_iter().chain(queue).collect();
            let network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
            let mut scene = bench(network, delta_ms, 1, &cars);
            let limit_ms = 90_000 / delta_ms;
            let mut held = 0;
            for _ in 0..limit_ms {
                scene.step_all_in_time();
                held += u64::from(scene.holds(0));
                if scene.completed(0) {
                    break;
                }
            }
            assert!(scene.completed(0) && held > 0);
            assert!(
                held * delta_ms < 10_000,
                "{count} 辆，步长 {delta_ms}: {} ms",
                held * delta_ms
            );
        }
    }
}

/// 候选与前车，前车须再走 3 m。推进一步以后候选按叠放获准。
fn stacked_scene(delta_ms: u64, gate_mm: u32, stops_mm: &[u32]) -> (Bench, u32) {
    let target_mm = stacked_mm(gap(delta_ms));
    let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, target_mm - 3_000, 2_000)];
    let mut scene = bench(
        street(CLEAR_MM, gate_mm, stops_mm, &[CAR]),
        delta_ms,
        1,
        &cars,
    );
    scene.step_gently();
    assert_eq!(scene.endpoint_mm(0), Some(target_mm));
    (scene, target_mm)
}

#[test]
fn the_space_of_a_stacked_reservation_stays_free() {
    let gap_mm = gap(100);
    let first_mm = stacked_mm(gap_mm) + gap_mm;
    for (rear_mm, allowed) in [
        (first_mm, true),
        (first_mm - 1, false),
        (first_mm - 5, false),
    ] {
        let front_mm = rear_mm + CAR_MM;
        // 生成。
        let (mut scene, _) = stacked_scene(100, FAR_MM, &[front_mm]);
        let leader = scene.cars[1].vehicle;
        let refused = SpawnError::UnsafeFollower { follower: leader };
        assert_eq!(
            scene.spawn((OWN, 0, front_mm, 0)).err(),
            (!allowed).then_some(refused)
        );
        if allowed {
            scene.stop_at_on(2, 2, front_mm - EXIT_MM);
            assert!(scene.until(20_000, |scene| !scene.holds(0)).is_some());
        }
        // 驶离停车。
        let (mut scene, _) = stacked_scene(100, FAR_MM, &[front_mm]);
        let refused = ParkingError::LeaveUnsafeFollower {
            follower: scene.cars[1].vehicle,
        };
        assert_eq!(
            scene.leaves_parking(OWN, front_mm).err(),
            (!allowed).then_some(refused)
        );
        // 替换。
        let (mut scene, target_mm) = stacked_scene(100, FAR_MM, &[]);
        scene.place((CROSS, 0, 119_000, 5_000));
        while !scene.completed(2) {
            scene.step();
        }
        assert!(scene.holds(0) && scene.front_mm(1) < target_mm);
        let (input, _) = scene.input_on(OWN, 0, front_mm, 0);
        let refused = ReplaceError::UnsafeFollower {
            follower: scene.cars[1].vehicle,
        };
        assert_eq!(
            scene
                .world
                .replace_completed_vehicle(scene.cars[2].vehicle, input)
                .err(),
            (!allowed).then_some(refused)
        );
    }

    // 先授权后换道。
    let (mut scene, _) = stacked_scene(100, FAR_MM, &[]);
    scene.world.state.ensure_current_occupancy().unwrap();
    check_protection(&mut scene, "exit", first_mm - EXIT_MM);
}

#[test]
fn a_lane_change_ahead_of_the_stack_must_let_an_approach_stop() {
    let gap_mm = gap(100);
    let target_mm = stacked_mm(gap_mm);
    let first_mm = target_mm + gap_mm - EXIT_MM;
    // 停在停止线前的候选可以继续等候；以 8 m/s 驶到 14 m 以内的已经停不住。
    for (front_mm, speed, stops) in [(STOP_MM - 14_000, 8_000, false), (30_000, 8_000, true)] {
        let cars = [
            (OWN, 0, front_mm, speed),
            (OWN, 0, target_mm - 3_000, 2_000),
            (CROSS, 0, 20_000, 0),
        ];
        let network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
        let mut scene = bench(network, 100, 1, &cars);
        let [leader, changer] = [1, 2].map(|car| scene.cars[car].vehicle);
        assert!(scene.previews_open(0));
        let exit = scene.edge("exit");
        // 序列前方有车换入，以及前车自己换出：它的保护区盖住自己的车身。
        for (vehicle, start_mm, blocked) in [
            (changer, first_mm, false),
            (changer, first_mm - 1, true),
            (leader, 0, true),
        ] {
            let change = change_on(vehicle, exit, start_mm);
            let state = &mut scene.world.state;
            assert_eq!(
                state
                    .step_workspace()
                    .handoff_cuts_off_approach(vehicle, &change.protections),
                Ok(blocked && !stops),
                "{front_mm} {start_mm}"
            );
            state.committed.handoffs.push(change);
            assert_eq!(scene.previews_open(0), !blocked, "{front_mm} {start_mm}");
            scene.world.state.committed.handoffs.clear();
        }
    }
    // 先换道后授权。
    let cars = [
        (OWN, 0, STOP_MM, 0),
        (OWN, 0, target_mm - 3_000, 2_000),
        (CROSS, 0, 20_000, 0),
    ];
    let mut scene = bench(street(CLEAR_MM, FAR_MM, &[], &[CAR]), 100, 1, &cars);
    let [subject, changer] = [0, 2].map(|car| scene.cars[car].vehicle);
    let exit = scene.edge("exit");
    let state = &mut scene.world.state;
    state.ensure_current_occupancy().unwrap();
    state.ensure_spawn_contenders().unwrap();
    for (start_mm, granted) in [(first_mm, true), (first_mm - 1, false)] {
        state
            .committed
            .handoffs
            .push(change_on(changer, exit, start_mm));
        let grants = state
            .read_complete(|state| state.read_view().granted_requests(&[], None))
            .unwrap()
            .unwrap();
        assert_eq!(grants.contains(&(subject, 0)), granted, "{start_mm}");
        state.committed.handoffs.clear();
    }
}

#[test]
fn traffic_joining_within_the_stacking_gap_is_granted_one_at_a_time() {
    // 前车须到达 85.506 m。叠放间距跨过分叉处 1 mm 时，候选还声明 left 的开头；最小间距到不了那里。
    let gap_mm = gap(100);
    let target_mm = 74_500 + CAR_MM + gap_mm + CAR_MM;
    for (seam_mm, together) in [(target_mm + gap_mm, true), (target_mm + gap_mm - 1, false)] {
        let network = Fork {
            own: (1, 14.5),
            exit_m: metres(EXIT_MM, seam_mm),
            left_m: 37.5,
            side: true,
            min_gaps_m: vec![2.0],
        };
        let cars = [
            (LEFT, 0, STOP_MM, 0),
            (TO_LEFT, 0, STOP_MM, 0),
            (LEFT, 0, target_mm - 3_000, 2_000),
        ];
        let mut scene = bench(network.network(), 100, 1, &cars);
        scene.step_gently();
        assert!(scene.holds(0) || scene.holds(1));
        assert_eq!(scene.holds(0) && scene.holds(1), together, "{seam_mm}");
        assert!(
            scene
                .until(60_000, |scene| scene.completed(0) && scene.completed(1))
                .is_some()
        );
    }
}

#[test]
fn members_owe_room_until_they_reach_their_position() {
    // 步长 4 ms 时叠放间距比最小间距大 190 mm。
    let gap_mm = gap(4);
    let target_mm = stacked_mm(gap_mm);
    let reserve = |scene: &mut Bench, car: usize, road_mm: u32| {
        let edge = scene.edge("exit");
        let revision = scene.world.revision();
        let entries = revision
            .traffic()
            .relations()
            .parking_facility(laneflow_static_contract::ParkingFacilityOrdinal::from_raw(
                0,
            ))
            .unwrap()
            .virtual_entries();
        let at = entries
            .iter()
            .position(|entry| (entry.lane_edge(), entry.progress_mm()) == (edge, road_mm))
            .unwrap();
        scene.world.reserve_parking(
            scene.cars[car].vehicle,
            crate::ReserveParkingTarget::VirtualPool {
                facility: laneflow_static_contract::ParkingFacilityOrdinal::from_raw(0),
                entry_anchor: crate::VirtualEntryAnchorSelector::from_raw(at as u32),
                entry_route_occurrence: 2,
            },
        )
    };
    // 前车已越过按最小间距算出的位置，停车入口差 1 mm 或恰在所需位置。
    for (stop_mm, allowed) in [(target_mm - 1, false), (target_mm, true)] {
        let (mut scene, _) = stacked_scene(4, FAR_MM, &[stop_mm]);
        scene.stand(1, target_mm - 100);
        let result = reserve(&mut scene, 1, stop_mm - EXIT_MM);
        assert_eq!(
            result.err(),
            (!allowed).then_some(ParkingError::ConflictTraversalActive)
        );
        if allowed {
            assert!(scene.until(20_000, |scene| !scene.holds(0)).is_some());
        }
    }

    // 再前方还有一辆。中间一辆到达所需位置以后，它停得比叠放间距近也不再有义务。
    let front_mm = target_mm + gap_mm + CAR_MM;
    let stop_mm = front_mm - 1;
    let cars = [
        (OWN, 0, STOP_MM, 0),
        (OWN, 0, target_mm - 1_500, 1_000),
        (OWN, 0, front_mm - 800, 1_000),
    ];
    let mut scene = bench(street(CLEAR_MM, FAR_MM, &[stop_mm], &[CAR]), 4, 1, &cars);
    scene.step_gently();
    assert_eq!(scene.endpoint_mm(0), Some(front_mm));
    for (middle_mm, allowed) in [(target_mm - 1, false), (target_mm, true)] {
        scene.stand(1, middle_mm);
        scene.stand(2, stop_mm);
        let result = reserve(&mut scene, 2, stop_mm - EXIT_MM);
        assert_eq!(
            result.err(),
            (!allowed).then_some(ParkingError::ConflictTraversalActive)
        );
    }
    let snapshot = scene.world.capture_snapshot().unwrap();
    let mut restored = reload(&scene, &snapshot).unwrap();
    for _ in 0..1_000 {
        scene.step();
        restored.step();
        assert_eq!(scene.digest(), restored.digest());
    }
    assert!(scene.until(20_000, |scene| !scene.holds(0)).is_some());
}

#[test]
fn a_revision_is_checked_with_its_own_stacking_gap() {
    // 只改变最大加速度：叠放间距由 2.006 m 变为 2.020 m 或 2.003 m。
    let gap_mm = gap(100);
    let target_mm = stacked_mm(gap_mm);
    let quick = Profile {
        max_accel: 3.0,
        ..CAR
    };
    for (profile, front_mm, allowed) in [
        (SLOW, target_mm - 3_000, false),
        (SLOW, target_mm + 13, false),
        // 前车已到达新修订中的所需位置。
        (SLOW, target_mm + 14, true),
        (quick, target_mm - 3_000, true),
    ] {
        let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, target_mm - 3_000, 2_000)];
        let [base, target] =
            [CAR, profile].map(|profile| street(CLEAR_MM, FAR_MM, &[], &[profile]));
        let (mut scene, revision) = revise(base, target, &cars);
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(target_mm));
        scene.stand(1, front_mm);
        let before = scene.world.capture_snapshot().unwrap();
        match scene.prepare(&revision) {
            Ok(transaction) => {
                assert!(allowed, "{front_mm}");
                let _ = transaction.commit(&mut scene.world).unwrap();
                assert_eq!(scene.endpoint_mm(0), Some(target_mm));
            }
            Err(error) => {
                assert!(!allowed, "{front_mm}: {error:?}");
                assert_eq!(error, CutoverError::ConflictRevalidationFailed);
                assert_eq!(scene.world.capture_snapshot().unwrap(), before);
            }
        }
        assert!(scene.finishes());
    }
}

#[test]
fn a_revision_must_keep_the_claimed_part_of_the_stacking_gap() {
    // 分叉处比叠放间距的末端近 1 mm 时，候选还声明 left 的开头；最小间距到不了那里。
    let gap_mm = gap(100);
    let target_mm = 74_500 + CAR_MM + gap_mm + CAR_MM;
    let cars = [(LEFT, 0, STOP_MM, 0), (LEFT, 0, target_mm - 3_000, 2_000)];
    for (seam_mm, from, to, kept) in [
        (target_mm + gap_mm - 1, true, true, true),
        (target_mm + gap_mm - 1, true, false, false),
        (target_mm + gap_mm - 1, false, true, false),
        (target_mm + gap_mm, true, false, true),
        (target_mm + gap_mm, false, true, true),
    ] {
        // 两份修订的提前间隙不同，与下游空间无关。
        let network = |side, lead_ms| {
            let mut network = Fork {
                own: (1, 14.5),
                exit_m: metres(EXIT_MM, seam_mm),
                left_m: 37.5,
                side,
                min_gaps_m: vec![2.0],
            }
            .network();
            network.gap_ms.0 = lead_ms;
            network
        };
        let (base, target) = (network(from, 8_000), network(to, 8_100));
        let (mut scene, revision) = revise(base, target, &cars);
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(target_mm));
        let claims = scene.claims(0).len();
        match scene.prepare(&revision) {
            Ok(transaction) => {
                assert!(kept, "{seam_mm} {from} {to}");
                let _ = transaction.commit(&mut scene.world).unwrap();
                assert_eq!(scene.claims(0).len(), claims);
            }
            Err(error) => {
                assert!(!kept, "{seam_mm} {from} {to}: {error:?}");
                assert_eq!(error, CutoverError::ConflictRevalidationFailed);
            }
        }
        assert!(scene.finishes());
    }
}

#[test]
fn a_saved_endpoint_with_only_the_minimum_gap_is_refused() {
    let (scene, target_mm) = stacked_scene(100, FAR_MM, &[]);
    for (end_mm, valid) in [
        (target_mm, true),
        (target_mm - 1, false),
        (target_mm - 6, false),
    ] {
        let mut snapshot = scene.world.capture_snapshot().unwrap();
        let held = snapshot.vehicles[0].conflict_reservation.as_mut().unwrap();
        held.downstream_end.progress_mm = end_mm - EXIT_MM;
        assert_eq!(reload(&scene, &snapshot).is_ok(), valid, "{end_mm}");
    }
}

#[test]
fn every_check_reaches_the_same_conclusion() {
    let profiles = [CAR, SLOW, WIDE_GAP];
    let revision = compile_module(module(street(CLEAR_MM, 88_000, &[], &profiles)));
    let mut draw = super::super::diverging::Draw(1_874);
    let mut seen = [[0; 2]; 2];
    for _ in 0..400 {
        // 候选、前车和更前方的一辆；后两辆间距从最小间距到 3 m。
        let subject = draw.next(3);
        let leader = (
            OWN,
            draw.next(3),
            74_600 + draw.next(5_900),
            draw.next(4) * 1_000,
        );
        let front_mm = leader.2 + CAR_MM + MIN_GAP_MM + draw.next(1_000);
        let ahead = (OWN, draw.next(3), front_mm, draw.next(4) * 1_000);
        for (unstoppable, back_mm, speed) in [(false, 0, 0), (true, 10, 1_000)] {
            let run = (OWN, subject, STOP_MM - back_mm, speed);
            let install = || {
                let mut scene = Scene::install(Arc::clone(&revision), (), 100, 1);
                scene.place(leader);
                scene.place(ahead);
                scene
            };
            let mut scene = install();
            scene.place(run);
            let open = scene.previews_open(2);
            let vehicle = scene.cars[2].vehicle;
            let state = &mut scene.world.state;
            state.ensure_spawn_contenders().unwrap();
            let granted = state
                .read_complete(|state| state.read_view().granted_requests(&[], None))
                .unwrap()
                .unwrap();
            let name = format!("{run:?} {leader:?} {ahead:?}");
            assert_eq!(granted.contains(&(vehicle, 0)), open, "{name}");
            scene.step();
            assert_eq!(scene.holds(2), open, "{name}");
            if unstoppable {
                // 停不住的新车只有能获准时才可以放入。
                assert_eq!(install().spawn(run).is_ok(), open, "{name}");
            }
            seen[usize::from(unstoppable)][usize::from(open)] += 1;
        }
    }
    assert!(
        seen.as_flattened().iter().all(|count| *count > 40),
        "{seen:?}"
    );
}

#[test]
fn workers_restore_and_placement_order_do_not_change_a_stack() {
    let profiles = [CAR, SLOW, WIDE_GAP];
    let target_mm = stacked_mm(gaps(100, &profiles)[0]);
    let cars = [
        (OWN, 0, STOP_MM, 0),
        (OWN, 1, target_mm - 3_000, 2_000),
        (OWN, 2, STOP_MM - 8_000, 0),
        (OWN, 0, STOP_MM - 18_000, 4_000),
        (CROSS, 0, 20_000, 0),
    ];
    compare_runs(
        "叠放",
        || street(CLEAR_MM, FAR_MM, &[], &profiles),
        &cars,
        true,
    );
}

/// 从出口起点开始的路线：车身中段以后不在路线上。
const FROM_EXIT: Route = &["exit", "far-turn", "far-out"];

#[test]
fn a_leader_whose_route_starts_under_its_body_owes_the_same_room() {
    let gap_mm = gap(100);
    let clear_mm = 74_500;
    let target_mm = clear_mm + CAR_MM + gap_mm + CAR_MM;
    let first_mm = target_mm + gap_mm;
    // 前车车头在出口起点之后 1 m，路线从出口开始。
    let install = |stops_mm: &[u32]| {
        let network = street(clear_mm, FAR_MM, stops_mm, &[CAR]);
        let cars = [(OWN, 0, STOP_MM, 0), (FROM_EXIT, 0, 1_000, 2_000)];
        let mut scene = bench(network, 100, 1, &cars);
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(target_mm));
        reload(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
        scene
    };
    for (rear_mm, allowed) in [(first_mm, true), (first_mm - 1, false), (84_500, false)] {
        let front_mm = rear_mm + CAR_MM;
        let mut scene = install(&[front_mm]);
        let refused = SpawnError::UnsafeFollower {
            follower: scene.cars[1].vehicle,
        };
        assert_eq!(
            scene.spawn((OWN, 0, front_mm, 0)).err(),
            (!allowed).then_some(refused),
            "{rear_mm}"
        );
        reload(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
        if allowed {
            scene.stop_at_on(2, 2, front_mm - EXIT_MM);
            assert!(scene.until(20_000, |scene| !scene.holds(0)).is_some());
        }
    }
    // 换道保护同样按这一位置核对。
    let mut scene = install(&[]);
    scene.world.state.ensure_current_occupancy().unwrap();
    check_protection(&mut scene, "exit", first_mm - EXIT_MM);
}

/// 终止于出口末端的路线。
const TO_EXIT: Route = &["own-in", "own-turn", "exit"];

#[test]
fn a_leader_short_of_the_gate_is_not_taken_to_be_past_it() {
    // 入口道路只有 3 m，前车的路线从它的起点开始，车头在 Gate 前 1 m。
    let mut network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
    network.roads[0].1 = -3.0;
    network.roads.push(("before", -63.0, -3.0));
    network.links.push(("before", "own-in"));
    let follower: Route = &[
        "before", "own-in", "own-turn", "exit", "far-turn", "far-out",
    ];
    let cars = [(follower, 0, 40_000, 8_000), (OWN, 0, 2_000, 0)];
    let mut scene = bench(network, 100, 1, &cars);
    // 后车能停在前车之后，不必以这道 Gate 为停止目标。
    assert!(scene.previews_open_at(0, 1));
    assert!(scene.finishes());
}

#[test]
fn a_route_may_end_exactly_where_a_member_has_to_be() {
    // 出口末端没有 Gate，此后分叉。
    let clear_mm = 70_000;
    for delta_ms in STEPS_MS {
        let target_mm = clear_mm + CAR_MM + gap(delta_ms) + CAR_MM;
        for (own, leader) in [
            (RIGHT, TO_EXIT),
            (TO_EXIT, RIGHT),
            (TO_EXIT, TO_EXIT),
            (RIGHT, RIGHT),
        ] {
            for (extra_mm, fits) in [(-1_i32, false), (0, true), (1, true)] {
                let end_mm = target_mm.checked_add_signed(extra_mm).unwrap();
                let mut network = Fork {
                    own: (1, metres(STOP_MM, clear_mm)),
                    exit_m: metres(EXIT_MM, end_mm),
                    left_m: 37.5,
                    side: false,
                    min_gaps_m: vec![2.0],
                }
                .network();
                network
                    .paths
                    .retain(|path| !["left-path", "right-path"].contains(&path.key));
                let cars = [(own, 0, STOP_MM, 0), (leader, 0, target_mm - 3_000, 2_000)];
                let mut scene = bench(network, delta_ms, 1, &cars);
                scene.step_gently();
                let name = format!("{own:?} {leader:?}，步长 {delta_ms}，{extra_mm} mm");
                let ends = own != RIGHT || leader != RIGHT;
                assert_eq!(scene.holds(0), fits || !ends, "{name}");
                if scene.holds(0) {
                    assert_eq!(scene.endpoint_mm(0), Some(target_mm), "{name}");
                }
                // 别处有换道时，也按成员自己的路线核对。
                let change = change_on(CHANGER, scene.edge("cross-in"), 0);
                scene.world.state.committed.handoffs.push(change);
                let valid = scene.world.state.conflict_platoons_valid();
                assert_eq!(valid, Ok(true), "{name}");
                scene.world.state.committed.handoffs.clear();
                for _ in 0..20 {
                    let snapshot = scene.world.capture_snapshot().expect(&name);
                    reload(&scene, &snapshot).unwrap();
                    scene.step_gently();
                }
                assert!(scene.finishes(), "{name}");
            }
        }
    }
}

#[test]
fn a_leader_that_has_left_the_room_owes_nothing_even_if_its_route_starts_under_it() {
    // 三辆车都驶入 right，最前一辆随后被移除。另一辆车从出口起点驶离停车，驶入 left；中间一辆所需的空间
    // 恰好到出口起点为止。
    let gap_mm = gap(100);
    let middle_mm = EXIT_MM - gap_mm;
    let target_mm = EXIT_MM + CAR_MM;
    let mut network = Fork {
        own: (1, metres(STOP_MM, middle_mm - 2 * CAR_MM - gap_mm)),
        exit_m: 2.5,
        left_m: 37.5,
        side: false,
        min_gaps_m: vec![2.0],
    }
    .network();
    network
        .paths
        .retain(|path| !["left-path", "right-path"].contains(&path.key));
    network.parking.push(("exit", 1.0));
    network.streams[0].entry = (1, 4.0);
    let cars = [
        (RIGHT, 0, STOP_MM, 0),
        (RIGHT, 0, middle_mm - 1_500, 1_000),
        (RIGHT, 0, target_mm - 800, 1_000),
    ];
    let mut scene = bench(network, 100, 1, &cars);
    scene.step_gently();
    assert_eq!(scene.endpoint_mm(0), Some(target_mm));
    scene.world.despawn_vehicle(scene.cars[2].vehicle).unwrap();
    scene
        .leaves_parking(&["exit", "left", "far-turn", "far-out"], 1_000)
        .unwrap();
    assert!(scene.front_mm(1) < middle_mm);
    // 它前方不必再为候选留出空间。
    assert!(!scene.blocks("left", 3_000));
    while scene.holds(0) {
        reload(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
        scene.step_gently();
    }
}

#[test]
fn a_revision_counts_the_same_part_of_a_body_past_the_endpoint() {
    // 按叠放获准以后，原来的前车被移除；另一辆车的车头刚越过授权终点，车身还差 1 mm 没有进入出口：它的
    // 路线从出口开始，或者车尾还在侧路上。新修订的叠放间距大 14 mm，差 1 mm 时它就没有让出空间。差 15 mm
    // 时它在原修订中就没有让出，只能是自己驶到那里的，不因切换而改变。
    let [gap_mm, wider_mm, _] = gaps(100, &[CAR, SLOW, WIDE_GAP])[..] else {
        unreachable!()
    };
    let long = Profile {
        length_m: 8.0,
        ..CAR
    };
    for ((leader, short_mm), allowed) in [
        ((FROM_EXIT, 0), true),
        ((FROM_EXIT, 1), false),
        ((SIDE, 0), true),
        ((SIDE, 1), false),
        ((SIDE, 15), true),
    ] {
        let clear_mm = EXIT_MM - CAR_MM - wider_mm + short_mm;
        let target_mm = clear_mm + CAR_MM + gap_mm + CAR_MM;
        let [base, target] = [CAR, SLOW].map(|car| joining(clear_mm, &[car, long]));
        let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, target_mm - 1_000, 1_000)];
        let (mut scene, revision) = revise(base, target, &cars);
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(target_mm));
        scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
        let (run, front_mm) = if leader == SIDE {
            ((SIDE, 1, EXIT_MM + 7_999, 0), EXIT_MM + 7_999)
        } else {
            ((FROM_EXIT, 0, CAR_MM - 1, 0), EXIT_MM + CAR_MM - 1)
        };
        scene.place(run);
        assert!(front_mm > target_mm);
        let before = scene.world.capture_snapshot().unwrap();
        let result = scene
            .prepare(&revision)
            .and_then(|transaction| transaction.commit(&mut scene.world).map(|_| ()));
        let refused = CutoverError::ConflictRevalidationFailed;
        assert_eq!(result.err(), (!allowed).then_some(refused));
        if !allowed {
            assert_eq!(scene.world.capture_snapshot().unwrap(), before);
        }
    }
}

#[test]
fn a_gate_a_member_has_passed_is_not_a_boundary() {
    // 前车从另一条来路驶来，在 turn-b 末端的 Gate 获准以后，车头恰在出口起点；候选的路线在那里没有 Gate。
    // 前车不受自己已经越过的 Gate 限制，候选只因它的声明还没有释放而等候。
    let own: Route = &["own-in", "turn-a", "turn-b", "exit"];
    let side: Route = &["side-in", "turn-a", "turn-b", "exit"];
    let network = Network {
        roads: vec![
            ("own-in", -60.0, 0.0),
            ("side-in", -60.0, 0.0),
            ("exit", 20.0, 80.0),
            ("cross-in", -60.0, 0.0),
            ("cross-out", 20.0, 60.0),
        ],
        links: Vec::new(),
        turns: vec![
            ("turn-a", 0.0, 10.0),
            ("turn-b", 10.0, 20.0),
            ("cross-turn", 0.0, 20.0),
        ],
        paths: vec![
            path("own-path", own, &[0]),
            path("side-path", side, &[0, 2]),
            path("cross-path", CROSS, &[0]),
        ],
        streams: vec![
            stream("own", "own-path", "own-zone", ((1, 1.0), (2, 5.0)), &[]),
            stream("side", "side-path", "own-zone", ((1, 1.0), (1, 9.0)), &[]),
            stream("late", "side-path", "late-zone", ((3, 1.0), (3, 2.0)), &[]),
            stream(
                "cross",
                "cross-path",
                "late-zone",
                ((1, 8.0), (1, 12.0)),
                &[],
            ),
        ],
        gap_ms: (8_000, 500),
        profiles: vec![CAR],
        parking: Vec::new(),
        curves: Vec::new(),
    };
    let revision = compile_module(module(network));
    for carry_um in [0, 1] {
        let mut scene = Scene::install(Arc::clone(&revision), (), 100, 1);
        scene.place((side, 0, EXIT_MM - 100, 2_000));
        scene.step_gently();
        let held = scene.world.conflict_reservation(scene.cars[0].vehicle);
        assert_eq!(held.unwrap().admission_gate_hop(), 2);
        scene.stand(0, EXIT_MM + 1);
        scene.edit(0, |row| {
            (row.progress_mm, row.carry_um, row.speed_mm_s) = (0, carry_um, 3_000);
        });
        scene.place((own, 0, STOP_MM, 0));
        scene.step_gently();
        let outcomes: Vec<_> = scene
            .world
            .latest_conflict_decisions()
            .iter()
            .map(|decision| decision.outcome())
            .collect();
        assert_eq!(
            outcomes,
            [crate::ConflictDecisionOutcome::NoGrant(
                crate::ConflictNoGrantReason::DownstreamClaimConflict
            )],
            "{carry_um}"
        );
        assert!(scene.finishes());
    }
}

/// 有侧路汇入，来车的声明不到出口起点。
fn joining(clear_mm: u32, profiles: &[Profile]) -> Network {
    let mut network = Merge {
        own_m: metres(STOP_MM, clear_mm),
        side_m: 6.4,
        later_m: None,
        exit_m: 60.0,
        side: true,
    }
    .network();
    network.profiles = profiles.to_vec();
    network
}

/// 候选按叠放获准以后，原来的前车被移除。
fn joined_scene(delta_ms: u64, clear_mm: u32, profiles: &[Profile]) -> (Bench, u32) {
    let target_mm = clear_mm + CAR_MM + gap(delta_ms) + CAR_MM;
    let cars = [(OWN, 0, STOP_MM, 0), (OWN, 0, target_mm - 3_000, 2_000)];
    let mut scene = bench(joining(clear_mm, profiles), delta_ms, 1, &cars);
    scene.step_gently();
    assert_eq!(scene.endpoint_mm(0), Some(target_mm));
    scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
    (scene, target_mm)
}

#[test]
fn a_leader_still_joining_from_another_approach_occupies_only_the_shared_road() {
    // 候选需要的空间在汇入点之前就到头，侧路来车的车尾还在侧路上时已经不妨碍它。
    let long = Profile {
        length_m: 5.0,
        ..CAR
    };
    for delta_ms in STEPS_MS {
        for profile in [0, 1] {
            for back_mm in [-1_i32, 0, 1, 500, 1_000] {
                let (mut scene, target_mm) = joined_scene(delta_ms, CLEAR_MM, &[CAR, long]);
                assert!(SINGLE_MM + gap(delta_ms) < EXIT_MM);
                let front_mm = target_mm.checked_add_signed(-back_mm).unwrap();
                let name = format!("步长 {delta_ms}，车型 {profile}，终点之前 {back_mm} mm");
                scene.spawn((SIDE, profile, front_mm, 0)).expect(&name);
                while scene.holds(0) {
                    let snapshot = scene.world.capture_snapshot().expect(&name);
                    reload(&scene, &snapshot).unwrap();
                    scene.step_gently();
                }
            }
            // 同一条来路上的车，车尾仍在候选需要的空间内。
            let (mut scene, target_mm) = joined_scene(delta_ms, CLEAR_MM, &[CAR, long]);
            let refused = SpawnError::UnsafeFollower {
                follower: scene.cars[0].vehicle,
            };
            let front_mm = SINGLE_MM + gap(delta_ms) + [CAR_MM, 5_000][profile as usize] - 1;
            assert!(front_mm.abs_diff(target_mm) <= 500);
            let spawned = scene.spawn((OWN, profile, front_mm, 0));
            assert_eq!(spawned.err(), Some(refused));
            scene.world.capture_snapshot().unwrap();
        }
    }
}

#[test]
fn a_leader_may_drive_in_from_another_approach_while_a_stack_clears() {
    // 不经过放入命令：5 m 长的侧路来车自己驶入出口，每一拍都能保存。
    let long = Profile {
        length_m: 5.0,
        ..CAR
    };
    let (mut scene, target_mm) = joined_scene(4, CLEAR_MM, &[CAR, long]);
    scene.place((SIDE, 1, EXIT_MM - 500, 8_000));
    let mut joining = false;
    while scene.holds(0) {
        let snapshot = scene.world.capture_snapshot().unwrap();
        reload(&scene, &snapshot).unwrap();
        joining |= (EXIT_MM + 1..target_mm).contains(&scene.front_mm(2));
        scene.step_gently();
    }
    assert!(joining);
}

#[test]
fn a_leader_joining_short_of_the_gate_is_not_taken_to_be_past_it() {
    // 入口道路只有 3 m，前车从另一条道路驶入，车头在 Gate 前 1 m，车尾还在原来的道路上。
    let mut network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
    network.roads[0].1 = -3.0;
    for road in ["before", "beside"] {
        network.roads.push((road, -63.0, -3.0));
        network.links.push((road, "own-in"));
    }
    let [follower, leader]: [Route; 2] = [
        &[
            "before", "own-in", "own-turn", "exit", "far-turn", "far-out",
        ],
        &[
            "beside", "own-in", "own-turn", "exit", "far-turn", "far-out",
        ],
    ];
    let cars = [(follower, 0, 40_000, 8_000), (leader, 0, 62_000, 0)];
    let mut scene = bench(network, 100, 1, &cars);
    assert!(scene.previews_open_at(0, 1));
    assert!(scene.finishes());
}

#[test]
fn a_leader_that_joined_before_the_gate_is_checked_when_saving() {
    // 两车从不同道路驶来，在候选的 Gate 之前汇合。前车不可能是授权后才驶入的，保存时仍要核对它。
    let mut network = street(CLEAR_MM, FAR_MM, &[], &[CAR]);
    network.roads[0].1 = -3.0;
    for road in ["before", "beside"] {
        network.roads.push((road, -60.0, -3.0));
        network.links.push((road, "own-in"));
    }
    let [follower, leader]: [Route; 2] = [
        &[
            "before", "own-in", "own-turn", "exit", "far-turn", "far-out",
        ],
        &[
            "beside", "own-in", "own-turn", "exit", "far-turn", "far-out",
        ],
    ];
    let target_mm = stacked_mm(gap(100));
    let cars = [
        (follower, 0, STOP_MM, 0),
        (leader, 0, target_mm - 3_000, 2_000),
    ];
    let mut scene = bench(network, 100, 1, &cars);
    scene.step_gently();
    assert_eq!(scene.endpoint_mm(0), Some(target_mm));
    check_protection(&mut scene, "exit", target_mm + gap(100) - EXIT_MM);
}

#[test]
fn whatever_may_be_placed_ahead_of_a_stack_can_be_saved() {
    // 候选按叠放获准以后，前车留在原处、已经前进或者被移除；再在前方依次放入两辆车，各走本路线或侧路。
    let profiles = [4.5, 5.0, 8.0].map(|length_m| Profile { length_m, ..CAR });
    let mut draw = super::super::diverging::Draw(1_893);
    let mut seen = [[0; 2]; 2];
    for clear_mm in [70_000, 72_500, 74_500] {
        let revision = compile_module(module(joining(clear_mm, &profiles)));
        let target_mm = clear_mm + CAR_MM + gap(100) + CAR_MM;
        for _ in 0..300 {
            let mut scene = Scene::install(Arc::clone(&revision), (), 100, 1);
            scene.place((OWN, 0, STOP_MM, 0));
            scene.place((OWN, 0, target_mm - 3_000, 2_000));
            for _ in 0..1 + draw.next(20) {
                scene.step_gently();
            }
            if draw.next(2) == 0 {
                scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
            }
            assert_eq!(scene.endpoint_mm(0), Some(target_mm));
            let mut placed = Vec::new();
            for order in 0..2 {
                let side = draw.next(2) as usize;
                let run = (
                    [OWN, SIDE][side],
                    draw.next(3),
                    target_mm - 1_500 + draw.next(12_000),
                    draw.next(3) * 1_000,
                );
                let accepted = scene.spawn(run).is_ok();
                seen[side][usize::from(accepted)] += 1;
                placed.push((order, run, accepted));
                let snapshot = scene.world.capture_snapshot();
                assert!(snapshot.is_ok(), "{clear_mm}: {placed:?}");
                reload(&scene, &snapshot.unwrap()).unwrap();
            }
        }
    }
    assert!(
        seen.as_flattened().iter().all(|count| *count > 100),
        "{seen:?}"
    );
}

/// 停在授权终点之前 `back_mm` 处的前车留在世界里，候选按叠放获准；再从侧路驶来一辆车。
fn drives_in(delta_ms: u64, clear_mm: u32, length_m: f64) -> (Bench, u32) {
    let side = Profile { length_m, ..CAR };
    let target_mm = clear_mm + CAR_MM + gap(delta_ms) + CAR_MM;
    let mut scene = bench(joining(clear_mm, &[CAR, side]), delta_ms, 1, &[]);
    scene.spawn((OWN, 0, STOP_MM, 0)).unwrap();
    scene.spawn((OWN, 0, target_mm - 3_000, 2_000)).unwrap();
    scene.step_gently();
    assert_eq!(scene.endpoint_mm(0), Some(target_mm));
    (scene, target_mm)
}

#[test]
fn a_vehicle_that_drives_in_after_the_grant_never_prevents_saving() {
    // 侧路来车没有声明汇入点，在候选获准以后才驶入。候选所需的空间恰好到汇入点为止，或者越过它：那时
    // 来车妨碍候选，候选要等它走开，但每一拍都能保存。
    let mut in_the_way = 0;
    for delta_ms in STEPS_MS {
        for length_m in [4.5, 5.0, 8.0] {
            for over_mm in [0, 1, 1_000] {
                for removed in [true, false] {
                    let clear_mm = EXIT_MM - gap(delta_ms) - CAR_MM + over_mm;
                    let (mut scene, target_mm) = drives_in(delta_ms, clear_mm, length_m);
                    let name = format!("{delta_ms} ms，{length_m} m，{over_mm} mm，{removed}");
                    if removed {
                        scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
                    } else {
                        let gone = |scene: &mut Bench| scene.front_mm(1) >= target_mm + 11_000;
                        assert!(scene.until(20_000, gone).is_some(), "{name}");
                    }
                    if !scene.holds(0) {
                        continue;
                    }
                    let entered = scene.spawn((SIDE, 1, EXIT_MM - 500, 8_000)).expect(&name);
                    while scene.holds(0) {
                        let snapshot = scene.world.capture_snapshot().expect(&name);
                        let mut restored = restore(&scene, &snapshot).expect(&name);
                        in_the_way += u32::from(
                            over_mm > 0
                                && !scene.completed(entered)
                                && scene.front_mm(entered) > EXIT_MM,
                        );
                        scene.step_gently();
                        restored.step();
                        assert_eq!(scene.digest(), restored.digest(), "{name}");
                    }
                }
            }
        }
    }
    assert!(in_the_way > 100, "{in_the_way}");
}

#[test]
fn a_vehicle_may_not_be_placed_where_it_would_be_in_the_way() {
    // 与上一项相同的位置，直接放入时仍要核对。
    for (over_mm, allowed) in [(0, true), (1, false)] {
        let clear_mm = EXIT_MM - gap(100) - CAR_MM + over_mm;
        let (mut scene, _) = drives_in(100, clear_mm, 5.0);
        scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
        let refused = SpawnError::UnsafeFollower {
            follower: scene.cars[0].vehicle,
        };
        assert_eq!(
            scene.spawn((SIDE, 1, EXIT_MM + 200, 0)).err(),
            (!allowed).then_some(refused)
        );
    }
}

#[test]
fn a_leader_that_joined_before_the_grant_still_owes_its_room() {
    // 侧路来车在候选获准以前已经汇入，计入叠放。它不能停在候选需要它到达的位置之前。
    let required_mm = 74_500 + CAR_MM + gap(100) + CAR_MM;
    for (stop_mm, allowed) in [(required_mm, true), (required_mm - 1, false)] {
        let mut network = joining(74_500, &[CAR]);
        network.parking = vec![("exit", metres(EXIT_MM, stop_mm))];
        let cars = [(OWN, 0, STOP_MM, 0), (SIDE, 0, EXIT_MM + CAR_MM, 1_000)];
        let mut scene = bench(network, 100, 1, &cars);
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(required_mm));
        assert_eq!(scene.reserves(1, 2, stop_mm - EXIT_MM), allowed);
        assert!(scene.until(20_000, |scene| !scene.holds(0)).is_some());
    }
}

#[test]
fn a_vehicle_in_the_way_does_not_hold_up_other_commands() {
    // 侧路来车在授权后驶入，妨碍了候选。其他车辆和它自己仍可以预约停车，它也可以改绑。
    let long = Profile {
        length_m: 8.0,
        ..CAR
    };
    let long_mm = 8_000;
    let mut network = joining(75_000, &[CAR, long]);
    network.parking = vec![
        ("exit", metres(EXIT_MM, 90_000)),
        ("exit", metres(EXIT_MM, 120_000)),
    ];
    let target_mm = 75_000 + CAR_MM + gap(100) + CAR_MM;
    let cars = [
        (OWN, 0, STOP_MM, 0),
        (OWN, 0, target_mm - 3_000, 2_000),
        (OWN, 0, 110_000, 0),
    ];
    let mut scene = bench(network, 100, 1, &cars);
    scene.step_gently();
    assert_eq!(scene.endpoint_mm(0), Some(target_mm));
    scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
    scene.spawn((SIDE, 1, EXIT_MM - 500, 8_000)).unwrap();
    while scene.front_mm(3) <= EXIT_MM {
        scene.step_gently();
    }
    assert!(scene.holds(0));
    assert!(scene.reserves(2, 2, 120_000 - EXIT_MM));
    assert!(scene.reserves(3, 2, 90_000 - EXIT_MM));
    // 车身全部驶入出口以后可以改绑，不必先让出候选所需的空间。
    let trimmed = scene.route(FROM_EXIT);
    let clear_mm = 75_000 + CAR_MM + gap(100) + long_mm;
    let there = |scene: &mut Bench| scene.front_mm(3) >= EXIT_MM + long_mm;
    assert!(scene.until(20_000, there).is_some());
    assert!(scene.holds(0) && scene.front_mm(3) < clear_mm);
    assert!(scene.trims(3, &trimmed));
    scene.world.capture_snapshot().unwrap();
}

/// 候选按叠放获准时计入了前车，此后侧路再驶来一辆较近的车。前车还差约 1.5 m 才到所需位置。
struct Late {
    leader: Route,
    /// 后来驶入的车长；为空时没有这辆车。
    late_m: Option<f64>,
}

impl Late {
    const CLEAR_MM: u32 = 79_500;
    const STOPS_MM: [u32; 4] = [90_000, 90_505, 90_506, 120_000];
    /// 前车须到达的位置，也是授权终点。
    const TARGET_MM: u32 = 90_506;

    /// 来路和后来车长度的各种组合。
    fn all() -> impl Iterator<Item = Self> {
        let late = [None, Some(4.0), Some(4.5), Some(4.501), Some(8.0)];
        [OWN, SIDE]
            .into_iter()
            .flat_map(move |leader| late.map(|late_m| Self { leader, late_m }))
    }

    fn name(&self) -> String {
        format!("{:?} {:?}", self.leader[0], self.late_m)
    }

    /// `car` 是候选和前车的车型。
    fn network(&self, car: Profile) -> Network {
        let late = Profile {
            length_m: self.late_m.unwrap_or(4.5),
            ..CAR
        };
        let mut network = joining(Self::CLEAR_MM, &[car, late]);
        network.parking = Self::STOPS_MM
            .map(|stop_mm| ("exit", metres(EXIT_MM, stop_mm)))
            .to_vec();
        network
    }

    /// 依次放入候选、前车和后来的车。
    fn run(&self, scene: &mut Bench) {
        assert_eq!(gap(100), 2_006);
        scene.spawn((OWN, 0, STOP_MM, 0)).unwrap();
        scene.spawn((self.leader, 0, 88_706, 1_000)).unwrap();
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(Self::TARGET_MM));
        if self.late_m.is_some() {
            scene.spawn((SIDE, 1, 79_900, 2_000)).unwrap();
        }
        scene.step_gently();
        assert!(self.late_m.is_none() || scene.front_mm(2) > EXIT_MM);
        assert!(scene.holds(0) && scene.front_mm(1) < Self::TARGET_MM);
    }

    fn scene(&self) -> Bench {
        let mut scene = bench(self.network(CAR), 100, 1, &[]);
        self.run(&mut scene);
        scene
    }
}

#[test]
fn a_late_vehicle_does_not_free_the_space_beyond_the_leader() {
    let first_mm = Late::TARGET_MM + gap(100);
    for late in Late::all() {
        for (rear_mm, allowed) in [(first_mm, true), (first_mm - 1, false), (91_511, false)] {
            let mut scene = late.scene();
            let name = format!("{} {rear_mm}", late.name());
            assert_eq!(scene.blocks("exit", rear_mm - EXIT_MM), !allowed, "{name}");
            let refused = SpawnError::UnsafeFollower {
                follower: scene.cars[1].vehicle,
            };
            assert_eq!(
                scene.spawn((OWN, 0, rear_mm + CAR_MM, 0)).err(),
                (!allowed).then_some(refused),
                "{name}"
            );
        }
    }
}

#[test]
fn a_late_vehicle_does_not_let_the_leader_stop_short() {
    // 前车直接预约停车，或者先预约远处再改绑：来路不变、改成另一条来路，或者从出口开始。
    for late in Late::all() {
        for (stop_mm, allowed) in [(90_000, false), (90_505, false), (90_506, true)] {
            let mut scene = late.scene();
            let name = format!("{} {stop_mm}", late.name());
            assert_eq!(scene.reserves(1, 2, stop_mm - EXIT_MM), allowed, "{name}");
            for route in [OWN, SIDE, FROM_EXIT] {
                let mut scene = late.scene();
                let route = scene.route(route);
                assert!(scene.reserves(1, 2, 120_000 - EXIT_MM), "{name}");
                assert_eq!(scene.rebinds(1, &route, stop_mm), allowed, "{name}");
                scene.world.capture_snapshot().unwrap();
                // 改绑以后，原来的义务仍在。
                assert!(allowed || !scene.reserves_again(1, stop_mm), "{name}");
            }
        }
    }
}

#[test]
fn a_late_vehicle_does_not_let_a_revision_move_the_leader_past_the_endpoint() {
    // 新修订的叠放间距大 14 mm，前车须到达的位置因此越过授权终点。它让出原来的位置以后才能切换。
    for late in Late::all() {
        let (mut scene, revision) = revise(late.network(CAR), late.network(SLOW), &[]);
        late.run(&mut scene);
        let refused = Some(CutoverError::ConflictRevalidationFailed);
        let name = late.name();
        assert_eq!(scene.switch(&revision).err(), refused, "{name}");
        let passes =
            |car: usize| move |scene: &mut Bench| scene.front_mm(car) >= Late::TARGET_MM + 14;
        assert!(scene.until(20_000, passes(1)).is_some() && scene.holds(0));
        scene.switch(&revision).expect(&name);
        scene.world.capture_snapshot().unwrap();
    }
}

#[test]
fn a_late_vehicle_owes_nothing_and_does_not_change_what_the_leader_owes() {
    // 授权时计入了较远的前车。后来的车可以改绑到不同的来路，也可以在任何位置停车；前车须到达的位置始终不变。
    const TARGET_MM: u32 = 98_006;
    let profiles =
        [(4.5, 0.5), (4.0, 1.5), (12.0, 1.5), (4.5, 1.5)].map(|(length_m, max_accel)| Profile {
            length_m,
            max_accel,
            ..CAR
        });
    let mut network = joining(79_500, &profiles);
    network.parking = [92_000, 97_006, 98_005, TARGET_MM, 120_000]
        .map(|stop_mm| ("exit", metres(EXIT_MM, stop_mm)))
        .to_vec();
    let cars = [(OWN, 2, STOP_MM, 0), (SIDE, 0, 93_706, 1_500)];
    let mut scene = bench(network, 100, 1, &cars);
    scene.step_gently();
    assert_eq!(scene.endpoint_mm(0), Some(TARGET_MM));
    scene.spawn((SIDE, 1, 79_900, 5_000)).unwrap();
    for _ in 0..10 {
        scene.step_gently();
    }
    assert!(scene.front_mm(2) > EXIT_MM + 4_000 && scene.front_mm(1) < TARGET_MM);
    assert!(scene.reserves(2, 2, 120_000 - EXIT_MM));
    let routes = [SIDE, OWN, FROM_EXIT].map(|route| scene.route(route));
    let guarded = |scene: &mut Bench| {
        assert_eq!(scene.owed_to(0), [(1, TARGET_MM)]);
        // 前车所需位置之后的间距仍受保护，也不能提前停车。
        assert!(scene.blocks("exit", 20_025) && !scene.blocks("exit", 20_026));
        let refused = SpawnError::UnsafeFollower {
            follower: scene.cars[1].vehicle,
        };
        assert_eq!(scene.spawn((OWN, 3, 104_012, 0)).err(), Some(refused));
        for stop_mm in [97_006, 98_005] {
            assert!(!scene.reserves(1, 2, stop_mm - EXIT_MM));
        }
    };
    guarded(&mut scene);
    for route in &routes {
        for stop_mm in [92_000, 98_005, 120_000] {
            assert!(scene.rebinds(2, route, stop_mm), "{stop_mm}");
            guarded(&mut scene);
        }
    }
    let mut restored = restore(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
    assert!(restored.blocks("exit", 20_025) && !restored.blocks("exit", 20_026));
    let passed = |scene: &mut Bench| scene.front_mm(1) >= TARGET_MM;
    assert!(scene.until(20_000, passed).is_some() && scene.holds(0));
    assert!(scene.owed_to(0).is_empty());
}

#[test]
fn a_late_vehicle_does_not_hold_up_others() {
    // 候选获准后，原前车被移除，侧路又驶来一辆车。它不因候选的预约负有义务，放车与换道不为它留出空间。
    let target_mm = Late::TARGET_MM;
    let first_mm = target_mm + gap(100);
    let enters = |network, own: Route, from: Route| {
        let cars = [(own, 0, STOP_MM, 0), (own, 0, 88_706, 1_000)];
        let mut scene = bench(network, 100, 1, &cars);
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(target_mm));
        assert!(scene.blocks(if own == OWN { "exit" } else { "right" }, {
            first_mm - 1 - if own == OWN { EXIT_MM } else { 84_000 }
        }));
        scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
        scene.spawn((from, 0, 79_900, 2_000)).unwrap();
        scene.step_gently();
        assert!(scene.front_mm(2) > EXIT_MM && scene.holds(0));
        assert!(scene.owed_to(0).is_empty());
        scene
    };
    let mut scene = enters(joining(Late::CLEAR_MM, &[CAR]), OWN, SIDE);
    assert!(!scene.blocks("exit", first_mm - 1 - EXIT_MM));
    scene.spawn((OWN, 0, first_mm - 1 + CAR_MM, 0)).unwrap();
    scene.world.capture_snapshot().unwrap();
    // 出口在 84 m 处分叉。
    for (from, branch) in [(SIDE_LEFT, "left"), (SIDE_RIGHT, "right")] {
        let mut scene = enters(joining_fork(Late::CLEAR_MM, &[CAR]), RIGHT, from);
        assert!(!scene.blocks(branch, first_mm - 1 - 84_000));
        scene.spawn((from, 0, first_mm - 1 + CAR_MM, 0)).unwrap();
        scene.world.capture_snapshot().unwrap();
    }
}

#[test]
fn a_reservation_granted_in_this_tick_is_already_protected() {
    // 仲裁之后、提交之前，声明还没有提交；前车从侧路驶入时同样保护它。
    let first_mm = Late::TARGET_MM + gap(100) - EXIT_MM;
    for leader in [OWN, SIDE] {
        let late = Late {
            leader,
            late_m: None,
        };
        let cars = [(OWN, 0, STOP_MM, 0), (leader, 0, 88_706, 1_000)];
        let mut scene = bench(late.network(CAR), 100, 1, &cars);
        assert!(!scene.blocks("exit", first_mm - 1));
        let state = &mut scene.world.state;
        state.ensure_current_occupancy().unwrap();
        state.prepare_waiting_step(0.1).unwrap();
        state.prepare_conflict_step(0.1, 1, None).unwrap();
        assert_eq!(state.workspace.conflict_grants.len(), 1);
        assert!(state.conflict_read().committed_reservations().is_empty());
        assert!(scene.blocks("exit", first_mm - 1));
        assert!(!scene.blocks("exit", first_mm));
    }
}

#[test]
fn a_vehicle_far_along_another_branch_does_not_hide_the_leader() {
    // 后来的长车已转入另一条分支，车尾还在共用的路段上，车头比前车更远。前车仍须前进，继续受保护。
    let clear_mm = Late::CLEAR_MM;
    let required_mm = Late::TARGET_MM;
    let long = Profile {
        length_m: 8.0,
        ..CAR
    };
    let first_mm = required_mm + gap(100);
    for (rear_mm, allowed) in [(first_mm, true), (first_mm - 1, false)] {
        let cars = [(RIGHT, 0, STOP_MM, 0), (RIGHT, 0, 88_706, 1_000)];
        let mut scene = bench(joining_fork(clear_mm, &[CAR, long]), 100, 1, &cars);
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(required_mm));
        scene.place((SIDE_LEFT, 1, 90_000, 0));
        assert!(scene.front_mm(1) < 90_000);
        assert_eq!(scene.blocks("right", rear_mm - 84_000), !allowed);
        let refused = SpawnError::UnsafeFollower {
            follower: scene.cars[1].vehicle,
        };
        let placed = scene.spawn((RIGHT, 0, rear_mm + CAR_MM, 0));
        assert_eq!(placed.err(), (!allowed).then_some(refused), "{rear_mm}");
        scene.world.capture_snapshot().unwrap();
    }
}

#[test]
fn a_revision_counts_a_body_whose_front_has_turned_off() {
    // 侧路来车或同一来路的前车，车头已转入另一条分支，车尾还在共用的路段上。间距增大 14 mm 后，车尾恰好让出空间时可以切换，差 1 mm
    // 时拒绝；它完全驶离以后可以切换。
    let long = |max_accel| {
        let long = Profile {
            length_m: 8.0,
            ..CAR
        };
        [Profile { max_accel, ..CAR }, long]
    };
    let clear_mm = 75_500;
    let first_mm = clear_mm + CAR_MM + gap(100) + 14;
    let cases = [SIDE_LEFT, LEFT].into_iter().flat_map(|from| {
        [(first_mm, true), (first_mm - 1, false)].map(|(rear_mm, allowed)| (from, rear_mm, allowed))
    });
    for (from, rear_mm, allowed) in cases {
        let [base, target] = [1.5, 0.5].map(|max_accel| joining_fork(clear_mm, &long(max_accel)));
        let (mut scene, revision) = revise(base, target, &[]);
        scene.place((RIGHT, 0, STOP_MM, 0));
        scene.place((RIGHT, 0, first_mm - 14 + CAR_MM - 1_500, 1_000));
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(first_mm - 14 + CAR_MM));
        scene.world.despawn_vehicle(scene.cars[1].vehicle).unwrap();
        scene.place((from, 1, rear_mm + 8_000, 0));
        scene.world.capture_snapshot().unwrap();
        let refused = Some(CutoverError::ConflictRevalidationFailed);
        let result = scene.switch(&revision);
        assert_eq!(
            result.err(),
            refused.filter(|_| !allowed),
            "{from:?} {rear_mm}"
        );
        if !allowed {
            let left = |scene: &mut Bench| scene.front_mm(2) >= first_mm + 8_000;
            assert!(scene.until(20_000, left).is_some() && scene.holds(0));
            scene.switch(&revision).unwrap();
        }
        scene.world.capture_snapshot().unwrap();
    }
}

const SIDE_RIGHT: Route = &["side-in", "side-turn", "exit", "right"];
const SIDE_LEFT: Route = &[
    "side-in",
    "side-turn",
    "exit",
    "left",
    "far-turn",
    "far-out",
];

/// 同 [`joining`]，但出口只有 4 m，此后分叉到 left 与 right。
fn joining_fork(clear_mm: u32, profiles: &[Profile]) -> Network {
    let side = joining(clear_mm, profiles);
    let mut network = Fork {
        own: (1, metres(STOP_MM, clear_mm)),
        exit_m: 4.0,
        left_m: 37.5,
        side: false,
        min_gaps_m: Vec::new(),
    }
    .network();
    network
        .paths
        .retain(|path| !["left-path", "right-path"].contains(&path.key));
    let of_side = |key: &str| key.starts_with("side");
    let roads = side.roads.into_iter().filter(|road| of_side(road.0));
    network.roads.extend(roads);
    let turns = side.turns.into_iter().filter(|turn| of_side(turn.0));
    network.turns.extend(turns);
    let paths = side.paths.into_iter().filter(|path| of_side(path.key));
    network.paths.extend(paths);
    let streams = side.streams.into_iter();
    network
        .streams
        .extend(streams.filter(|stream| of_side(stream.key)));
    network.curves.retain(|(key, _)| !of_side(key));
    network.profiles = side.profiles;
    network
}

#[test]
fn a_leader_past_a_vehicle_that_turns_off_still_owes_its_room() {
    // 出口只有 4 m，此后分叉。侧路来车在授权后驶入，将转向 left；它前方驶向 right 的前车仍须前进。
    let clear_mm = 79_500;
    let required_mm = clear_mm + CAR_MM + gap(100) + CAR_MM;
    let first_mm = required_mm + gap(100) + CAR_MM;
    for (front_mm, allowed) in [(first_mm, true), (first_mm - 1, false)] {
        let network = joining_fork(clear_mm, &[CAR]);
        let cars = [
            (RIGHT, 0, STOP_MM, 0),
            (RIGHT, 0, required_mm - 1_800, 1_000),
        ];
        let mut scene = bench(network, 100, 1, &cars);
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(required_mm));
        scene.spawn((SIDE_LEFT, 0, EXIT_MM - 100, 3_000)).unwrap();
        scene.step_gently();
        assert!(scene.front_mm(2) > EXIT_MM && scene.front_mm(1) < required_mm);
        let refused = SpawnError::UnsafeFollower {
            follower: scene.cars[1].vehicle,
        };
        assert_eq!(
            scene.spawn((RIGHT, 0, front_mm, 0)).err(),
            (!allowed).then_some(refused),
            "{front_mm}"
        );
        scene.world.capture_snapshot().unwrap();
    }
}

#[test]
fn a_leader_must_follow_the_holder_up_to_where_it_has_to_be() {
    // 前车须到达的位置恰在分叉处，或者越过它 1 mm。它改走另一条分支时，只有前者仍为候选让出空间。
    let fork_mm = 84_000;
    for (over_mm, valid) in [(0, true), (1, false)] {
        let clear_mm = fork_mm - CAR_MM - gap(100) - CAR_MM + over_mm;
        let target_mm = fork_mm + over_mm;
        let cars = [(RIGHT, 0, STOP_MM, 0), (RIGHT, 0, target_mm - 3_000, 2_000)];
        let mut scene = bench(joining_fork(clear_mm, &[CAR]), 100, 1, &cars);
        scene.step_gently();
        assert_eq!(scene.endpoint_mm(0), Some(target_mm));
        assert_eq!(scene.world.state.conflict_platoons_valid(), Ok(true));
        let left = scene.input_on(LEFT, 0, STOP_MM, 0).0.route();
        let slot = scene.cars[1].vehicle.index() as usize;
        let mut slot = scene.world.state.committed.vehicles.slot_mut(slot);
        slot.state.as_mut().unwrap().route = left;
        drop(slot);
        assert_eq!(scene.world.state.conflict_platoons_valid(), Ok(valid));
    }
}

#[test]
fn a_world_moved_to_a_revision_stacks_with_its_own_gap() {
    // 切换时没有车辆，此后才授权；与直接安装目标修订、切换后先保存再恢复的结果相同。
    let network = |car| street(CLEAR_MM, FAR_MM, &[], &[car]);
    let profiles = [CAR, SLOW];
    let gaps = gaps(100, &profiles);
    for (from, to) in [(0, 1), (1, 0)] {
        let (mut moved, revision) = revise(network(profiles[from]), network(profiles[to]), &[]);
        let transaction = moved.prepare(&revision).unwrap();
        let _ = transaction.commit(&mut moved.world).unwrap();
        let restored = reload(&moved, &moved.world.capture_snapshot().unwrap()).unwrap();
        let direct = bench(network(profiles[to]), 100, 1, &[]);
        let runs = [moved, restored, direct].map(|mut scene| {
            let front_mm = stacked_mm(gaps[to]) - 3_000;
            scene.spawn((OWN, 0, STOP_MM, 0)).unwrap();
            scene.spawn((OWN, 0, front_mm, 2_000)).unwrap();
            scene.step_gently();
            assert_eq!(scene.endpoint_mm(0), Some(stacked_mm(gaps[to])));
            reload(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
            let mut fronts = Vec::new();
            while scene.holds(0) {
                scene.step_gently();
                fronts.push([scene.front_mm(0), scene.front_mm(1)]);
            }
            fronts
        });
        assert!(runs[0] == runs[1] && runs[0] == runs[2], "{from} 到 {to}");
    }
}

/// 两处互不相连的路口。
fn twice(first: Network, second: Network) -> Network {
    let rename = |key: &'static str| -> &'static str { format!("b-{key}").leak() };
    let mut both = first;
    let ends = |rows: Vec<(&'static str, f64, f64)>| {
        rows.into_iter()
            .map(move |(key, from, to)| (rename(key), from, to))
            .collect::<Vec<_>>()
    };
    both.roads.extend(ends(second.roads));
    both.turns.extend(ends(second.turns));
    both.paths.extend(second.paths.into_iter().map(|path| Path {
        key: rename(path.key),
        edges: again(path.edges),
        ..path
    }));
    both.streams
        .extend(second.streams.into_iter().map(|stream| Stream {
            key: rename(stream.key),
            path: rename(stream.path),
            zone: rename(stream.zone),
            yields: again(stream.yields),
            ..stream
        }));
    both
}

/// 第二处路口的同一条路线。
fn again(route: Route) -> Route {
    let keys: Vec<&'static str> = route
        .iter()
        .map(|key| &*format!("b-{key}").leak())
        .collect();
    keys.leak()
}

#[test]
fn a_revision_may_not_put_another_vehicle_in_the_way() {
    // 两处互不相连的路口，各有一个按叠放获准的候选和一辆侧路来车。新修订的叠放间距大 14 mm。来车切换前后
    // 都不妨碍、切换后才妨碍，或者早已妨碍；一处早已妨碍，不能使另一处新出现的妨碍被忽略。
    let [gap_mm, wider_mm, _] = gaps(100, &[CAR, SLOW, WIDE_GAP])[..] else {
        unreachable!()
    };
    let long = Profile {
        length_m: 8.0,
        ..CAR
    };
    let clear = EXIT_MM - CAR_MM - wider_mm;
    let before = EXIT_MM - CAR_MM - gap_mm + 1;
    for drives in [true, false] {
        for first in [clear, clear + 1, before] {
            for second in [clear, clear + 1, before] {
                let places = [(OWN, SIDE, first), (again(OWN), again(SIDE), second)];
                let [base, target] = [CAR, SLOW]
                    .map(|car| twice(joining(first, &[car, long]), joining(second, &[car, long])));
                let (mut scene, revision) = revise(base, target, &[]);
                let ends = places.map(|(own, _, clear_mm)| {
                    let end_mm = clear_mm + CAR_MM + gap_mm + CAR_MM;
                    scene.place((own, 0, STOP_MM, 0));
                    scene.place((own, 0, end_mm - 1_000, 1_000));
                    end_mm
                });
                scene.step_gently();
                for (at, (_, side, _)) in places.into_iter().enumerate() {
                    assert_eq!(scene.endpoint_mm(2 * at), Some(ends[at]));
                    scene
                        .world
                        .despawn_vehicle(scene.cars[2 * at + 1].vehicle)
                        .unwrap();
                    if drives {
                        scene.spawn((side, 1, EXIT_MM - 500, 8_000)).unwrap();
                    } else {
                        scene.place((side, 1, EXIT_MM + 7_999, 0));
                    }
                }
                while drives && (0..2).any(|at| scene.front_mm(4 + at) <= ends[at]) {
                    scene.step_gently();
                }
                assert!(scene.holds(0) && scene.holds(2));
                let saved = scene.world.capture_snapshot().unwrap();
                let result = scene
                    .prepare(&revision)
                    .and_then(|transaction| transaction.commit(&mut scene.world).map(|_| ()));
                let refused = [first, second].contains(&(clear + 1));
                assert_eq!(
                    result.err(),
                    refused.then_some(CutoverError::ConflictRevalidationFailed),
                    "{first} {second} {drives}"
                );
                if refused {
                    assert_eq!(scene.world.capture_snapshot().unwrap(), saved);
                }
            }
        }
    }
}

#[test]
fn traffic_joining_at_random_can_always_be_saved() {
    // 两条来路上随机放入长短不一的车辆，部分预约出口上的停车入口，此后改绑到从出口开始的路线，部分中途
    // 移除；中途切换到叠放间距不同的修订。部分路网在汇入点之后不远处分叉。来车没有声明汇入点，随时可以驶到
    // 已获准的车辆前方。每一拍都能保存，恢复后下一拍的结果相同。
    const STOPS_MM: [u32; 4] = [81_000, 84_000, 88_000, 95_000];
    let lengths = [4.5, 5.0, 8.0];
    let mut draw = super::super::diverging::Draw(3);
    // 预约停车、移除、改绑、切换被拒绝、切换成功，以及各拍持有的预约。
    let (mut seen, mut overlapped) = ([0_usize; 6], 0);
    for (clear_mm, slower, forks) in [
        (70_000, true, false),
        (73_000, false, false),
        (75_500, true, false),
        (78_000, false, false),
        (77_000, true, true),
        (79_500, false, true),
    ] {
        let network = |slow: bool| {
            let max_accel = if slow { 0.5 } else { 1.5 };
            let profiles = lengths.map(|length_m| Profile {
                length_m,
                max_accel,
                ..CAR
            });
            if forks {
                return joining_fork(clear_mm, &profiles);
            }
            let mut network = joining(clear_mm, &profiles);
            network.parking = STOPS_MM
                .map(|stop_mm| ("exit", metres(EXIT_MM, stop_mm)))
                .to_vec();
            network
        };
        let (base, revision) = revise(network(!slower), network(slower), &[]);
        let base = base.world.revision();
        for round in 0..4 {
            let mut scene = Scene::install(Arc::clone(&base), (), 100, 1);
            let mut route = |route: Route| scene.route(route);
            let routes = if forks {
                [RIGHT, SIDE_LEFT, LEFT, SIDE_RIGHT]
                    .map(&mut route)
                    .to_vec()
            } else {
                [OWN, SIDE].map(&mut route).to_vec()
            };
            let trimmed = (!forks).then(|| route(FROM_EXIT));
            let switches_at = 20 + draw.next(120);
            for tick in 0..250 {
                let name = format!("{clear_mm} {round} {tick}");
                if scene.cars.len() < 24 && draw.next(6) == 0 {
                    let (route, stations) = routes[draw.next(routes.len() as u32) as usize].clone();
                    let front_mm = [STOP_MM, 45_000 + draw.next(55_000)][draw.next(2) as usize];
                    let edge = stations.partition_point(|&at| at < front_mm) - 1;
                    let input = crate::VehicleSpawnInput::new(
                        VehicleProfileOrdinal::from_raw(draw.next(3)),
                        route,
                        edge as u32,
                        front_mm - stations[edge],
                        draw.next(4) * 2_000,
                    );
                    if let Ok(vehicle) = scene.world.spawn_vehicle(input.with_open_entrance()) {
                        scene.cars.push(Placed { vehicle, stations });
                        let stop_mm = STOPS_MM[draw.next(4) as usize] - EXIT_MM;
                        let car = scene.cars.len() - 1;
                        let parks = draw.next(4) == 0 && !forks;
                        seen[0] += usize::from(parks && scene.reserves(car, 2, stop_mm));
                    }
                }
                if draw.next(20) == 0 && !scene.cars.is_empty() {
                    let car = draw.next(scene.cars.len() as u32) as usize;
                    let vehicle = scene.cars[car].vehicle;
                    if draw.next(3) == 0 {
                        seen[1] += usize::from(scene.world.despawn_vehicle(vehicle).is_ok());
                    } else if let Some(trimmed) = &trimmed {
                        seen[2] += usize::from(scene.trims(car, trimmed));
                    }
                }
                if tick == switches_at {
                    seen[3 + usize::from(scene.switch(&revision).is_ok())] += 1;
                }
                let snapshot = scene.world.capture_snapshot();
                assert!(snapshot.is_ok(), "{name}: {:?}", snapshot.err());
                let mut restored = match restore(&scene, &snapshot.unwrap()) {
                    Ok(restored) => restored,
                    // 没有声明的汇入点不防止两侧同时驶入（§6.6）；两车重叠时这一局到此为止。
                    Err(crate::SnapshotRestoreError::Vehicle {
                        error: SpawnError::Overlap,
                        ..
                    }) => {
                        overlapped += 1;
                        break;
                    }
                    Err(error) => panic!("{name}: {error:?}"),
                };
                assert_eq!(scene.digest(), restored.digest(), "{name}");
                seen[5] += scene
                    .world
                    .state
                    .conflict_read()
                    .committed_reservations()
                    .len();
                scene.step();
                restored.step();
                assert_eq!(scene.digest(), restored.digest(), "{name}");
            }
        }
    }
    let least = [20, 20, 1, 1, 8, 2_000];
    assert!(
        seen.iter().zip(least).all(|(count, least)| *count >= least),
        "{seen:?}"
    );
    assert!(overlapped < 4, "{overlapped}");
}

/// 一次授权计入的车辆，由测试自己按授权以前的位置算出。
struct Granted {
    /// 持有者和尚未到达所需位置的前车，由近及远，各附须到达的里程。
    members: Vec<(usize, u32)>,
}

impl Granted {
    /// 前车到达所需位置以后，它和更前方的各辆都不再有义务。
    fn settle(&mut self, scene: &Bench) {
        let arrived = |&(car, required_mm): &(usize, u32)| {
            scene.completed(car) || scene.front_mm(car) >= required_mm
        };
        if let Some(at) = self.members[1..].iter().position(arrived) {
            self.members.truncate(at + 1);
        }
    }
}

impl Bench {
    /// 车辆在出口所在车道上占用的一段：车尾、车头和车长。侧路来车只算到汇入点。
    fn on_lane(&self, car: usize) -> Option<[u32; 3]> {
        let state = self.world.vehicle(self.cars[car].vehicle)?;
        if state.status() != VehicleStatus::Active {
            return None;
        }
        let (front_mm, length_mm) = (self.front_mm(car), state.length_mm());
        let own = self.world.state.route_edges(state.route()).unwrap()[0] == self.edge("own-in");
        if !own && front_mm <= EXIT_MM {
            return None;
        }
        let from_mm = if own { 0 } else { EXIT_MM };
        let rear_mm = (front_mm - length_mm).max(from_mm);
        (rear_mm < self.leaves_lane_at(car)).then_some([rear_mm, front_mm, length_mm])
    }

    /// 车辆在哪里离开候选所走的车道；始终不离开时取最大值。
    fn leaves_lane_at(&self, car: usize) -> u32 {
        let edges = |car: usize| self.world.state.route_edges(self.state(car).route).unwrap();
        let exit = self.edge("exit");
        let after = |car: usize| {
            edges(car)
                .iter()
                .copied()
                .skip_while(move |edge| *edge != exit)
                .nth(1)
        };
        if after(car) == after(0) {
            u32::MAX
        } else {
            EXIT_MM + 4_000
        }
    }

    /// 候选和它前方车道上的各辆车。
    fn lane(&self) -> Vec<usize> {
        let holder_mm = self.front_mm(0);
        let ahead = |car: usize| self.on_lane(car).is_some_and(|row| row[1] > holder_mm);
        (0..self.cars.len())
            .filter(|&car| car == 0 || ahead(car))
            .collect()
    }

    fn gap_behind_mm(&self, car: usize) -> u32 {
        self.world.state.binding.stack_gaps_mm[self.state(car).profile.index()]
    }

    /// 按 `holder` 获准之前各辆车的位置 `lanes`，求出计入了哪些车辆；最前一辆的所需位置就是授权终点。
    fn counts(&self, holder: usize, clear_mm: u32, lanes: &[Option<[u32; 3]>]) -> Granted {
        let end_mm = self.endpoint_mm(holder).unwrap();
        let mut last = (holder, clear_mm + lanes[holder].unwrap()[2]);
        let mut members = vec![last];
        while last.1 < end_mm {
            let ahead = lanes.iter().enumerate().filter_map(|(car, lane)| {
                let [_, front_mm, length_mm] = (*lane)?;
                (front_mm > lanes[last.0]?[1]).then_some((front_mm, car, length_mm))
            });
            let (_, next, length_mm) = ahead.min().unwrap();
            last = (next, last.1 + self.gap_behind_mm(last.0) + length_mm);
            members.push(last);
        }
        assert_eq!(last.1, end_mm);
        Granted { members }
    }

    /// 计入的车辆是否都能到达所需位置。`placed` 是授权后直接放在车道上的车辆。
    fn keeps(&self, granted: &Granted, placed: &[usize]) -> bool {
        granted.members.iter().all(|&(car, required_mm)| {
            let front_mm = self.on_lane(car).unwrap()[1];
            let ends_mm = required_mm + self.gap_behind_mm(car);
            let in_the_way = |&other: &usize| {
                self.on_lane(other)
                    .is_some_and(|[rear, front, _]| front > front_mm && rear < ends_mm)
            };
            self.stop_mm(car)
                .is_none_or(|stop_mm| stop_mm >= required_mm)
                && !placed.iter().any(in_the_way)
        })
    }

    /// 叠放间距改为 `gaps_mm` 以后，各辆到位时是否仍留得出间距，并且没有其他车辆由不妨碍变为妨碍。
    fn survives(&self, granted: &Granted, gaps_mm: &[u32]) -> bool {
        let gap_mm = |car: usize| gaps_mm[self.state(car).profile.index()];
        let spaced = granted.members.windows(2).all(|pair| {
            let [(behind, required_mm), (ahead, ahead_mm)] = [pair[0], pair[1]];
            required_mm + gap_mm(behind) + self.state(ahead).length_mm <= ahead_mm
        });
        let obstructed = |&(car, required_mm): &(usize, u32)| {
            let front_mm = self.on_lane(car).unwrap()[1];
            let newly = required_mm + self.gap_behind_mm(car)..required_mm + gap_mm(car);
            (0..self.cars.len())
                .filter(|other| granted.members.iter().all(|(member, _)| member != other))
                .filter_map(|other| self.on_lane(other))
                .any(|[rear, front, _]| front > front_mm && newly.contains(&rear))
        };
        spaced && !granted.members.iter().any(obstructed)
    }
}

#[test]
fn no_command_takes_away_the_room_counted_at_the_grant() {
    // 候选按叠放获准，此后侧路又驶来至多两辆车，再随机放入和移除车辆、预约停车、改绑路线、换道和切换修订。部分路
    // 网在汇入点之后 4 m 处分叉。测试自己记下授权时计入的车辆和所需位置，核对三件事：保存的义务逐项相同；这些
    // 车辆始终能兑现义务；命令是否被拒绝只取决于这些义务。每次命令之后都能保存，恢复后的结论相同。
    let lengths_mm = [CAR_MM, 4_000, 5_000, 8_000];
    let stops_mm: Vec<u32> = (81_000..=110_000).step_by(250).collect();
    let mut draw = super::super::diverging::Draw(15);
    // 授权时计入了侧路来车、此后又有车驶入的次数；各类命令被拒绝与成功的次数。
    let (mut mixed, mut seen) = (0, [[0_u32; 2]; 6]);
    for (clear_mm, forks) in [
        (73_000, false),
        (76_000, false),
        (79_500, false),
        (76_000, true),
        (79_500, true),
    ] {
        let network = |max_accel| {
            let profiles = lengths_mm.map(|length_mm| Profile {
                length_m: metres(0, length_mm),
                max_accel,
                ..CAR
            });
            if forks {
                return joining_fork(clear_mm, &profiles);
            }
            let mut network = joining(clear_mm, &profiles);
            let stops = stops_mm.iter();
            network.parking = stops
                .map(|&stop_mm| ("exit", metres(EXIT_MM, stop_mm)))
                .collect();
            network
        };
        let (base, revision) = revise(network(1.5), network(0.5), &[]);
        let base = base.world.revision();
        let wider_mm = revision.stack_gaps_mm();
        for round in 0..50 {
            let mut scene = Scene::install(Arc::clone(&base), (), 100, 1);
            let routes = if forks {
                [RIGHT, SIDE_RIGHT, SIDE_LEFT]
            } else {
                [OWN, SIDE, FROM_EXIT]
            };
            let routes = routes.map(|route| scene.route(route));
            scene.spawn_on(&routes[0], 0, STOP_MM, 0).unwrap();
            let mut rear_mm = clear_mm + CAR_MM;
            for _ in 0..1 + draw.next(2) {
                let profile = draw.next(4);
                let front_mm = rear_mm + lengths_mm[profile as usize] + draw.next(1_500);
                let from = usize::from(draw.next(2) == 1 && front_mm > EXIT_MM);
                let _ = scene.spawn_on(&routes[from], profile, front_mm, 1_000);
                rear_mm = front_mm + 1_000;
            }
            let cars = 0..scene.cars.len();
            let lanes: Vec<_> = cars.map(|car| scene.on_lane(car)).collect();
            scene.step();
            if !scene.holds(0) {
                continue;
            }
            let mut granted = scene.counts(0, clear_mm, &lanes);
            if granted.members.len() == 1 {
                continue;
            }
            let joined = |&(car, _): &(usize, u32)| scene.state(car).route == routes[1].0;
            let counts_joined = granted.members.iter().any(joined);
            granted.settle(&scene);
            let (mut late, mut placed, mut moved) = (0, Vec::new(), false);
            for command in 0..40 {
                if late < 2 && draw.next(4) == 0 {
                    let (profile, speed) = (draw.next(4), 1_000 + draw.next(3) * 1_000);
                    let from = 1 + usize::from(forks) * draw.next(2) as usize;
                    if scene
                        .spawn_on(&routes[from], profile, 79_900, speed)
                        .is_ok()
                    {
                        late += 1;
                        if draw.next(2) == 0 && !forks {
                            let stop_mm = stops_mm[12 + draw.next(36) as usize];
                            scene.reserves(scene.cars.len() - 1, 2, stop_mm - EXIT_MM);
                        }
                    }
                }
                for _ in 0..draw.next(3) {
                    scene.step();
                }
                if !scene.holds(0) {
                    break;
                }
                granted.settle(&scene);
                let owed = granted.members.clone();
                assert_eq!(scene.owed_to(0), owed[1..], "{clear_mm} {round} {command}");
                assert!(
                    scene.keeps(&granted, &placed),
                    "{clear_mm} {round} {command}"
                );
                mixed += u32::from(counts_joined && late > 0 && owed.len() > 1);
                let cars = scene.lane();
                let (of, required_mm) = owed[draw.next(owed.len() as u32) as usize];
                let any = cars[draw.next(cars.len() as u32) as usize];
                let car = [of, any][draw.next(2) as usize];
                let next_stop = stops_mm.partition_point(|&stop_mm| stop_mm < required_mm);
                let stop_mm = stops_mm[(next_stop + draw.next(8) as usize).saturating_sub(4)];
                let near_mm = required_mm + scene.gap_behind_mm(of) + 1_500 - draw.next(3_500);
                let kind = [0, 1, 2, 3, 4, 5, 2, 3][draw.next(8) as usize];
                let name = format!("{clear_mm} {forks} {round} {command} {kind}");
                let hop = scene.cars[car]
                    .stations
                    .iter()
                    .position(|&at| at == EXIT_MM)
                    .unwrap() as u32;
                let short = owed[1..]
                    .iter()
                    .any(|&(at, required_mm)| at == car && required_mm > stop_mm);
                let blocks = |scene: &mut Bench, near_mm: u32| {
                    let (edge, from_mm) = if forks && near_mm >= EXIT_MM + 4_000 {
                        ("right", EXIT_MM + 4_000)
                    } else {
                        ("exit", EXIT_MM)
                    };
                    scene.blocks(edge, near_mm - from_mm)
                };
                let done = match kind {
                    0 => {
                        let profile = draw.next(4);
                        let front_mm = near_mm + lengths_mm[profile as usize];
                        let from = usize::from(draw.next(2) == 1 && front_mm > EXIT_MM);
                        let done = scene.spawn_on(&routes[from], profile, front_mm, 0);
                        placed.extend(done.is_ok().then(|| scene.cars.len() - 1));
                        let rear_mm = if from == 1 {
                            near_mm.max(EXIT_MM)
                        } else {
                            near_mm
                        };
                        let in_the_way = owed.iter().any(|&(at, required_mm)| {
                            scene.on_lane(at).unwrap()[0] < front_mm
                                && rear_mm < required_mm + scene.gap_behind_mm(at)
                        });
                        assert!(done.is_err() || !in_the_way, "{name}");
                        done.is_ok()
                    }
                    1 if car > 0 && !forks => {
                        match scene.try_reserve(car, hop, stop_mm - EXIT_MM) {
                            Ok(()) => assert!(!short, "{name}"),
                            Err(ParkingError::ConflictTraversalActive) => {
                                assert!(short, "{name}");
                            }
                            Err(_) => continue,
                        }
                        !short
                    }
                    2 if car > 0 && !forks => {
                        // 改绑须先有停车点。来路改变不影响结论，只看新的停车点。
                        let far_mm = *stops_mm.last().unwrap();
                        let _ = scene.try_reserve(car, hop, far_mm - EXIT_MM);
                        let holds = scene.world.conflict_reservation(scene.cars[car].vehicle);
                        let holds = holds.is_some();
                        match scene.try_rebind(car, &routes[draw.next(3) as usize], stop_mm) {
                            Some(Ok(())) => assert!(!short, "{name}"),
                            Some(Err(ParkingError::ConflictTraversalActive)) if !holds => {
                                assert!(short, "{name}");
                            }
                            _ => continue,
                        }
                        !short
                    }
                    3 if near_mm > EXIT_MM => {
                        let inside = owed.iter().any(|&(at, required_mm)| {
                            near_mm < required_mm + scene.gap_behind_mm(at)
                                && required_mm < near_mm + 500
                        });
                        let blocked = blocks(&mut scene, near_mm);
                        assert_eq!(blocked, inside, "{name}");
                        !blocked
                    }
                    4 if !moved && draw.next(4) == 0 => {
                        let kept = scene.survives(&granted, &wider_mm);
                        moved = scene.switch(&revision).is_ok();
                        assert!(kept || !moved, "{name}");
                        assert!(moved || !kept || forks, "{name}");
                        moved
                    }
                    5 if car > 0 && draw.next(4) == 0 => {
                        // 移除中间的一辆，不改变更前方各辆的所需位置。
                        scene
                            .world
                            .despawn_vehicle(scene.cars[car].vehicle)
                            .unwrap();
                        granted.members.retain(|&(at, _)| at != car);
                        let more = granted.members.len() > 1;
                        assert_eq!(scene.owed_to(0), granted.members[1..], "{name}");
                        more
                    }
                    _ => continue,
                };
                seen[kind][usize::from(done)] += 1;
                assert_eq!(scene.owed_to(0), granted.members[1..], "{name}");
                assert!(scene.keeps(&granted, &placed), "{name} {done}");
                let mut restored = match restore(&scene, &scene.world.capture_snapshot().unwrap()) {
                    // 没有声明的汇入点不防止两侧同时驶入（§6.6）；两车重叠时这一局到此为止。
                    Err(crate::SnapshotRestoreError::Vehicle {
                        error: SpawnError::Overlap,
                        ..
                    }) => break,
                    restored => restored.unwrap(),
                };
                for near_mm in [near_mm, near_mm + 700].map(|near_mm| near_mm.max(EXIT_MM)) {
                    let blocked = blocks(&mut scene, near_mm);
                    assert_eq!(blocks(&mut restored, near_mm), blocked, "{name}");
                }
            }
        }
    }
    assert!(mixed > 200, "{mixed}");
    assert!(seen.iter().flatten().all(|count| *count > 5), "{seen:?}");
}
