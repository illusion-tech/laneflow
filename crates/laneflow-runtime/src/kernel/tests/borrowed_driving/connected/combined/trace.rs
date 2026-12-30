//! 依据实际边序列与读回的里程确定每次过门。跨车道期间用整条横移区间包围车身。
use super::*;
use sweep::{BUS, Body, SMALL, Swept, Track};

struct Leg {
    first: usize,
    path: usize,
    track: Track,
}

struct Trace {
    legs: Vec<Leg>,
    body: Body,
    length: i64,
    vehicle: VehicleHandle,
}

impl Trace {
    fn read(
        w: &TrafficWorld,
        t: &Trial,
        vehicle: VehicleHandle,
        paths: &[usize],
        body: Body,
    ) -> Self {
        let state = w.vehicle(vehicle).unwrap();
        let edges = w.route_edges(state.route()).unwrap();
        let root = w.revision();
        let mut first = 0;
        let mut legs = Vec::new();
        for &path in paths {
            let p = &t.paths()[path];
            let ids = p.route_edges();
            let end = first + ids.len();
            assert!(
                edges[first..end]
                    .iter()
                    .zip(ids)
                    .all(|(&e, &id)| root.identity().stable_id(e) == Some(id))
            );
            legs.push(Leg {
                first,
                path,
                track: Track::read(&root, p, body),
            });
            // 在 A 走 8 号机动时横移，其他连接只有一条共边。
            first = if path == 8 { end } else { end - 1 };
        }
        assert_eq!(first + 1, edges.len());
        assert_eq!(
            i64::from(state.length_mm),
            ((body.front + body.rear) * 1_000.).round() as i64
        );
        Self {
            legs,
            body,
            length: i64::from(state.length_mm),
            vehicle,
        }
    }

    fn sweep(&self, t: &Trial, w: &TrafficWorld, old: VehicleState, lateral: bool) -> Vec<Swept> {
        let next = w.vehicle(self.vehicle).unwrap();
        let before = old.route_edge_index() as usize;
        let after = next.route_edge_index() as usize;
        let pos = |v: VehicleState, leg: &Leg| {
            let p = &t.paths()[leg.path];
            let edge = v.route_edge_index() as usize - leg.first;
            (p.stations_mm[edge] + i64::from(v.progress_mm())) * 1_000 + i64::from(v.carry_um())
        };
        let held = w.conflict_reservation(self.vehicle);
        let expected = self.legs.iter().enumerate().find(|(_, leg)| {
            let p = &t.paths()[leg.path];
            if !(leg.first..leg.first + p.route_edges().len()).contains(&after) {
                return false;
            }
            let head = pos(next, leg);
            head > 0 && head < (p.clear_mm + self.length) * 1_000
        });
        assert_eq!(
            held.map(|c| c.maneuver_occurrence_index() as usize),
            expected.map(|(i, _)| i)
        );
        if let Some((_, leg)) = expected {
            assert_eq!(held.unwrap().admission_gate_hop() as usize, leg.first);
        }
        if lateral {
            // 后轴位于两条直线之间，站位在 25..75 m 内，出口 x=-55 m。
            // 从后轴到车身任一点和四轮均不足 4 m。向四边各扩 5 m，包含首末拍余程。
            for v in [old, next] {
                assert!((25_000..=75_000).contains(&v.progress_mm()));
                assert!(v.speed_mm_s() <= 5_000);
            }
            for radius in [self.body.front, self.body.rear, self.body.wheelbase] {
                assert!(libm::hypot(radius, self.body.width.max(self.body.track) * 0.5) < 4.);
            }
            return vec![Swept::bounds([-135., -5.], [-75., 8.5])];
        }
        let leg = self
            .legs
            .iter()
            .find(|leg| {
                leg.first <= before && after < leg.first + t.paths()[leg.path].route_edges().len()
            })
            .unwrap();
        leg.track.sweep(self.body, pos(old, leg), pos(next, leg))
    }
}

pub(super) struct Check([Trace; 3]);

impl Check {
    pub(super) fn read(w: &TrafficWorld, t: &Trial, [h, s, b]: [VehicleHandle; 3]) -> Self {
        Self([
            Trace::read(w, t, h, &[8, 2, 4, 6, 8, 9], SMALL),
            Trace::read(w, t, s, &[1], SMALL),
            Trace::read(w, t, b, &[0, 9], BUS),
        ])
    }
    pub(super) fn step(
        &self,
        t: &Trial,
        w: &TrafficWorld,
        prior: [VehicleState; 3],
        lateral: bool,
    ) {
        let intervals = std::array::from_fn::<_, 3, _>(|i| {
            if prior[i].status() != VehicleStatus::Active {
                return Vec::new();
            }
            self.0[i].sweep(t, w, prior[i], i == 0 && lateral)
        });
        for (a, b) in [(0, 1), (0, 2), (1, 2)] {
            assert!(
                sweep::separated(&intervals[a], &intervals[b]),
                "第 {} 拍 {a} 与 {b} 未证分离",
                w.tick_index()
            );
        }
    }
}
