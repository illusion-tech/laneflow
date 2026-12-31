//! 依据实际边序列与读回里程确定每次过门。按起止两拍间的连续轨迹包围车身。
use super::*;
use sweep::{BUS, Body, SMALL, Swept, Track};

#[path = "dynamic.rs"]
mod dynamic;
pub(super) use dynamic::{Crossings, Sample};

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
    start_mm: i64,
    grade_margin: f64,
}

impl Trace {
    fn read(w: &TrafficWorld, t: &Trial, state: VehicleState, paths: &[usize], body: Body) -> Self {
        assert_eq!((state.route_edge_index(), state.carry_um()), (0, 0));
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
            vehicle: state.handle(),
            grade_margin: dynamic::grade_margin(t),
            start_mm: t.paths()[paths[0]].stations_mm[0] + i64::from(state.progress_mm())
                - (body.front * 1_000.).round() as i64,
        }
    }

    fn sweep(
        &self,
        t: &Trial,
        w: &TrafficWorld,
        old: VehicleState,
        lateral: Option<Swept>,
    ) -> Vec<Swept> {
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
        if let Some(span) = lateral {
            for v in [old, next] {
                assert!((25_000..=75_000).contains(&v.progress_mm()));
                assert!(v.speed_mm_s() <= 5_000);
            }
            return vec![span];
        }
        let leg = self
            .legs
            .iter()
            .find(|leg| {
                leg.first <= before && after < leg.first + t.paths()[leg.path].route_edges().len()
            })
            .unwrap();
        let mut swept = leg.track.sweep(self.body, pos(old, leg), pos(next, leg));
        for piece in &mut swept {
            piece.expand(self.grade_margin);
        }
        swept
    }
}

pub(super) struct Check([Trace; 3], dynamic::Crossings);

impl Check {
    pub(super) fn samples(self) -> Vec<Sample> {
        self.1.history
    }

    pub(super) fn read(w: &TrafficWorld, t: &Trial, [h, s, b]: [VehicleHandle; 3]) -> Self {
        Self(
            [
                Trace::read(w, t, w.vehicle(h).unwrap(), CIRCUIT, SMALL),
                Trace::read(w, t, w.vehicle(s).unwrap(), &[1], SMALL),
                Trace::read(w, t, w.vehicle(b).unwrap(), &[0, 9], BUS),
            ],
            dynamic::Crossings::default(),
        )
    }
    pub(super) fn finish(&self, j: &Junction, t: &Trial, w: &TrafficWorld) {
        self.1.verify(j, t, w, &self.0);
    }
    pub(super) fn step(
        &mut self,
        t: &Trial,
        w: &TrafficWorld,
        cold: &TrafficWorld,
        prior: [VehicleState; 3],
    ) {
        let mut spans = [
            self.1.step(t, w, cold, self.0[0].vehicle, prior[0]),
            None,
            None,
        ];
        let intervals = std::array::from_fn::<_, 3, _>(|i| {
            if prior[i].status() != VehicleStatus::Active {
                return Vec::new();
            }
            self.0[i].sweep(t, w, prior[i], spans[i].take())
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
