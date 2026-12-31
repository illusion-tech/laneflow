//! 按路线出现而非边身份查横移。静态覆盖和逐拍独立重算共用获准的起止站位。
use super::*;
use laneflow_static_network::vehicle::{
    GeometryWorkLimits as Limits, HandoffBinding, HandoffOutcome,
};
use shift::{LENGTH, ORIGIN, Point, Pose, SEAM, Shift};

#[path = "dynamic/cover.rs"]
mod cover;
#[path = "dynamic/shift.rs"]
mod shift;

#[derive(Clone, Copy)]
struct Visit {
    source: u32,
    binding: HandoffBinding,
    rear: [u64; 2],
}

impl Visit {
    fn path(self) -> Shift {
        Shift(self.rear[0] as f64 / 1_000.)
    }

    fn pose(self, g: &crate::CommittedHandoffGeometry, offset: f64) {
        assert_eq!(g.revision, self.binding.revision());
        assert_eq!(g.frame, self.binding.frame());
        assert_eq!(g.source_index, self.source);
        assert_eq!(
            g.front_occurrence,
            self.source + u32::from(g.front_handed_off)
        );
        let pose = self.path().at(offset);
        let Pose {
            rear: [s, z],
            cos,
            sin,
        } = pose;
        let check = |bounds: [[f64; 2]; 3], points: [f64; 3]| {
            for ([a, b], p) in bounds.into_iter().zip(points) {
                assert!(
                    a - 1e-6 <= p && p <= b + 1e-6,
                    "拍 {} 真值 {p} 未落在 {a}..{b}",
                    g.tick
                );
            }
        };
        check(g.pose.rear_m, [ORIGIN - s, 0.35, z]);
        check(g.pose.forward, [-cos, 0., -sin]);
        check(g.pose.left, [-sin, 0., cos]);
        check(g.pose.up, [0., 1., 0.]);
        let [front, side] = pose.point(SMALL.front, 0.);
        let footprint = &g.footprint;
        for ([a, b], x) in
            footprint
                .front_ground_mm
                .unwrap()
                .into_iter()
                .zip([ORIGIN - front, 0., side])
        {
            assert!((a as f64 - 0.001..=b as f64 + 0.001).contains(&(x * 1_000.)));
        }
        // 位于误差带时可以暂留源侧，明确分离后不能反向移交。
        assert!(if g.front_handed_off {
            side <= SEAM + 1e-6
        } else {
            side >= SEAM - 0.002
        });
        let edges = self.binding.window().edges;
        for (i, inside) in pose.clipped().into_iter().enumerate() {
            if let Some(extent) = inside {
                let on = &footprint.sides[i].as_ref().expect("漏掉一侧实体").enclosure;
                let [lo, hi] = on.stations_mm();
                for s in extent {
                    assert!((lo as f64 - 0.001..=hi as f64 + 0.001).contains(&(s * 1_000.)));
                    assert!(on.addresses().any(|a| {
                        a.edge == edges[i]
                            && (f64::from(a.progress_mm[0]) - 0.001
                                ..=f64::from(a.progress_mm[1]) + 0.001)
                                .contains(&(s * 1_000.))
                    }));
                }
            }
        }
    }
}

#[derive(Default)]
pub(in super::super) struct Crossings {
    visits: Vec<Visit>,
    previous: Option<f64>,
    samples: usize,
    both: usize,
    after_front: usize,
    needle: Option<Rectangle>,
}

impl Crossings {
    pub fn step(
        &mut self,
        w: &TrafficWorld,
        cold: &TrafficWorld,
        car: VehicleHandle,
        old: VehicleState,
    ) -> Option<Swept> {
        let front = w.vehicle(car).unwrap();
        let ordinary = |state: VehicleState| {
            f64::from(state.progress_mm()) / 1_000. + f64::from(state.carry_um()) / 1_000_000.
                - SMALL.front
        };
        let live = w.committed_handoff_geometry(car).unwrap();
        assert_eq!(
            live.is_some(),
            w.vehicle_route_handoffs(car).next().is_some()
        );
        let resumed = cold
            .committed_handoff_geometry(cold.state.committed.live_order[0])
            .unwrap();
        assert_eq!(
            live.as_ref()
                .map(|a| (a.source_index, a.pose, &a.footprint)),
            resumed
                .as_ref()
                .map(|a| (a.source_index, a.pose, &a.footprint))
        );
        let Some(g) = live else {
            let last = self.previous.take()?;
            let visit = *self.visits.last().unwrap();
            assert_eq!(front.route_edge_index(), visit.source + 1);
            let shift = visit.path();
            let end = ordinary(front) - shift.0;
            assert!((LENGTH - 0.002..=LENGTH + 0.501).contains(&end));
            assert!(last <= LENGTH);
            eprintln!(
                "横移 {} 活动拍={} 双侧={} 前杠已交且双侧={} 清尾={} 余程={:.3} mm",
                visit.source,
                self.samples,
                self.both,
                self.after_front,
                w.tick_index(),
                (end - LENGTH) * 1_000.
            );
            assert!(
                self.samples > self.both && self.both > self.after_front && self.after_front > 0
            );
            // 清尾当拍先覆盖到横移末端，再含目标直路上的余程及毫米游标截断。
            return Some(shift.span(last.min(end), end.max(LENGTH) + 0.001).swept());
        };
        let record = w
            .state
            .committed
            .handoffs
            .iter()
            .find(|r| r.vehicle == car)
            .unwrap();
        assert_eq!(g.route, old.route());
        assert_eq!(g.profile, old.profile);
        assert_eq!(g.tick, w.tick_index());
        assert_eq!(g.front_occurrence, front.route_edge_index());
        assert_eq!(g.rear_travel_mm, record.rear_travel_um / 1000);
        assert_eq!(record.station_window_mm, [25_000, 75_000]);
        assert_eq!(record.trajectory_version, 1);
        assert_eq!(f64::from_bits(record.admitted_speed_bits), 5.);
        assert_eq!(
            Limits {
                tracks: record.tracks,
                sweep: record.sweep
            },
            Limits::STANDARD
        );
        if self.previous.is_none() {
            let (source, binding) = w.route_handoff_windows(g.route).unwrap()[self.visits.len()];
            assert_eq!(old.route_edge_index(), source);
            assert_eq!(
                record.rear_stations_mm[0],
                u64::from(old.rounded_front_progress_mm() - 3750)
            );
            self.visits.push(Visit {
                source,
                binding,
                rear: record.rear_stations_mm,
            });
            self.samples = 0;
            self.both = 0;
            self.after_front = 0;
        }
        let visit = *self.visits.last().unwrap();
        assert_eq!(visit.source, record.source_index);
        assert_eq!(visit.rear, record.rear_stations_mm);
        let shift = visit.path();
        let now = shift::invert(record.rear_travel_um);
        visit.pose(&g, now);
        let lo = self.previous.replace(now).unwrap_or_else(|| {
            let delta = ordinary(old) - shift.0;
            assert!(delta.abs() <= 0.001);
            delta.min(0.)
        });
        assert!(now >= lo && now - lo <= 0.501);
        self.samples += 1;
        if shift.at(now).clipped().iter().all(Option::is_some) {
            self.both += 1;
            self.after_front += usize::from(g.front_handed_off);
        }
        if self.needle.is_none() && (6.0..7.).contains(&lo) && now - lo > 0.4 {
            self.needle = Some(between_ticks(shift, lo, now));
        }
        // 起拍游标可能略越过取整起点，纳入直路上的这段误差。
        Some(shift.span(lo, now).swept())
    }
}

fn hole(shift: Shift, s: f64, a: f64, b: f64, radius: i32) -> Rectangle {
    let [station, z] = shift.at(s).point(a, b);
    let center = [ORIGIN - station, z].map(|v| (v * 1_000.).round() as i32);
    Rectangle {
        min: center.map(|x| x - radius),
        max: center.map(|x| x + radius),
    }
}

fn local_corners(p: Pose, r: Rectangle) -> [Point; 4] {
    std::array::from_fn(|i| {
        let x = [r.min[0], r.max[0]][i / 2];
        let z = [r.min[1], r.max[1]][i % 2];
        let u = ORIGIN - f64::from(x) / 1_000. - p.rear[0];
        let v = f64::from(z) / 1_000. - p.rear[1];
        [u * p.cos - v * p.sin, u * p.sin + v * p.cos]
    })
}

// 在两个实际拍端之间放置一处小禁入区。转向时前左角扫过的区域可能不在任一端的矩形内。
fn between_ticks(shift: Shift, lo: f64, hi: f64) -> Rectangle {
    let at = lo + 0.2;
    let test = hole(shift, at, 3.72, 0.945, 2);
    for [a, b] in local_corners(shift.at(at), test) {
        assert!((0.0..SMALL.front).contains(&a) && b.abs() < SMALL.width / 2.);
    }
    assert!(
        local_corners(shift.at(lo), test)
            .iter()
            .all(|p| p[0] > SMALL.front)
    );
    assert!(
        local_corners(shift.at(hi), test)
            .iter()
            .all(|p| p[1] > SMALL.width / 2.)
    );
    assert!(overlap(shift.span(lo, hi).body(), test));
    eprintln!("拍间前角 {test:?} 区间 {lo:.6}..{hi:.6}");
    test
}

fn overlap([[s, t], [a, b]]: shift::Bounds, r: Rectangle) -> bool {
    let lo = r.min.map(|x| f64::from(x) / 1_000.);
    let hi = r.max.map(|x| f64::from(x) / 1_000.);
    ORIGIN - t <= hi[0] && ORIGIN - s >= lo[0] && a <= hi[1] && b >= lo[1]
}
