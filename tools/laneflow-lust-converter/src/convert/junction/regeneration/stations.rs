//! 来源车道在路口一端可供连接占用的长度，以及接点的位置。

use std::collections::BTreeSet;

use laneflow_static_contract::hypot_rte_f32;

use crate::{
    ModelFault, Result,
    output::{
        emit::junction_regeneration::{JunctionStation, MAX_SETBACK_MM},
        geom::junction_curve::Anchor,
    },
    sumo::SumoLane,
};

type Point = [f64; 3];

/// 连接最多占用车道长度的比例，余下部分留给车道自身的几何。
const USABLE_SHARE: f64 = 0.85;
/// 接点离来源折点至少留出的长度，供折点倒圆使用。短弦取中点。
const VERTEX_CLEARANCE_METERS: f64 = 0.5;
const STEP_METERS: f64 = 0.5;
/// 接点离须保留的位置至少留出的长度，覆盖按来源长度换算的舍入。
const ROUNDING_METERS: f64 = 0.001;
/// 逐个尝试接点时，接点到路口一端的距离。
const TRIAL_METERS: [f64; 15] = [
    0.5, 1.5, 3.0, 4.5, 6.0, 8.0, 10.0, 13.0, 17.0, 22.0, 30.0, 40.0, 50.0, 65.0, 80.0,
];

/// 车道的哪一端接到路口。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Side {
    /// 车道驶入路口，连接从它的末端往回占用。
    Entry,
    /// 车道驶出路口，连接从它的起点往前占用。
    Exit,
}

/// 车道上不允许连接占用的来源位置。
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Kept<'a> {
    /// 来源停止线在车道末端，接点不能移动。
    pub(super) stop_line: bool,
    /// 到达站位，来源毫米。
    pub(super) arrivals: Option<&'a BTreeSet<u32>>,
    /// 原换道窗口的范围，来源米。
    pub(super) window: Option<[f64; 2]>,
}

#[derive(Clone)]
pub(super) struct LaneEnd<'a> {
    pub(super) lane: &'a SumoLane,
    pub(super) points: Vec<Point>,
    side: Side,
    /// 各折点的里程。
    stationing: Vec<f64>,
    /// 离路口最近的到达站位的里程。
    arrival_m: Option<f64>,
    /// 接点离路口一端最远的距离。
    reach_m: f64,
    /// 停止线后移以后的接点。定下后不再改选。
    moved: Option<JunctionStation>,
}

impl<'a> LaneEnd<'a> {
    /// # Errors
    /// 来源站位无效，或接点留在路口一端仍保不住到达站位时返回错误。
    pub(super) fn new(
        lane: &'a SumoLane,
        points: Vec<Point>,
        side: Side,
        kept: Kept<'_>,
    ) -> Result<Self> {
        let stationing = source_arclength(&points);
        let total = stationing[stationing.len() - 1];
        let mut end = Self {
            lane,
            points,
            side,
            stationing,
            arrival_m: None,
            reach_m: total * USABLE_SHARE,
            moved: None,
        };
        if let Some((&first, &last)) = kept
            .arrivals
            .and_then(|sites| sites.first().zip(sites.last()))
        {
            let length_mm = lane.length.to_strict_positive_millis()?;
            if first == 0 || u64::from(last) >= length_mm || !total.is_finite() || total <= 0.0 {
                return Err(ModelFault::ArrivalRangeInvalid.at(
                    [lane.id.to_string()],
                    format!(
                        "invalid absolute arrival range [{first}, {last}] mm on {:?}",
                        lane.id
                    ),
                ));
            }
            let position = match side {
                Side::Entry => last,
                Side::Exit => first,
            };
            end.arrival_m = Some(f64::from(position) / length_mm as f64 * total);
            if !end.keeps_arrival(end.mouth()) {
                return Err(ModelFault::AttachmentLosesArrival.at(
                    [lane.id.to_string()],
                    format!(
                        "no attachment station preserving arrival {position} mm on {:?}",
                        lane.id
                    ),
                ));
            }
        }
        if kept.stop_line {
            end.reach_m = 0.0;
        }
        for limit in [
            end.arrival_m,
            kept.window
                .map(|window| -> Result<f64> {
                    let source = match side {
                        Side::Entry => window[1],
                        Side::Exit => window[0],
                    };
                    Ok(source / lane.length.to_f64()? * total)
                })
                .transpose()?,
        ]
        .into_iter()
        .flatten()
        {
            end.reach_m = end
                .reach_m
                .min(end.occupied_to(limit) - ROUNDING_METERS)
                .max(0.0);
        }
        Ok(end)
    }

    pub(super) fn length_m(&self) -> f64 {
        self.stationing[self.stationing.len() - 1]
    }

    /// 离路口最近的到达站位的里程。
    pub(super) fn arrival_m(&self) -> Option<f64> {
        self.arrival_m
    }

    /// 连接最多可以占用的长度。
    pub(super) fn reach_m(&self) -> f64 {
        self.reach_m
    }

    /// 停止线从 `from` 起向上游后移 `setback_mm`，返回实际后移的距离，向上取整。新位置离上游的
    /// 来源折点太近、留不出倒圆所需的长度时，移到那个折点上。
    ///
    /// 总共要移过 [`MAX_SETBACK_MM`]，或新位置进入须保留的到达站位、换道窗口时返回 `None`，
    /// 接点不变。
    pub(super) fn set_back(&mut self, from: JunctionStation, setback_mm: u32) -> Option<u32> {
        let origin = self.along(from);
        let along = origin - f64::from(setback_mm) / 1_000.0;
        let chord = (self.stationing.partition_point(|&knot| knot < along)).checked_sub(1)?;
        let [start, end] = [self.stationing[chord], self.stationing[chord + 1]];
        let clearance = VERTEX_CLEARANCE_METERS.min((end - start) / 2.0);
        let station = if along - start < clearance {
            JunctionStation {
                chord: chord.checked_sub(1)?,
                fraction: 1.0,
            }
        } else {
            JunctionStation {
                chord,
                fraction: (along - start) / (end - start),
            }
        };
        let moved_mm = ((origin - self.along(station)) * 1_000.0 - 0.01).ceil() as u32;
        if moved_mm > MAX_SETBACK_MM || !self.allows(station) {
            return None;
        }
        self.moved = Some(station);
        Some(moved_mm)
    }

    /// 接点留在车道的路口一端，不占用车道。
    pub(super) fn mouth(&self) -> JunctionStation {
        match self.side {
            Side::Entry => JunctionStation {
                chord: self.points.len() - 2,
                fraction: 1.0,
            },
            Side::Exit => JunctionStation {
                chord: 0,
                fraction: 0.0,
            },
        }
    }

    fn occupied_to(&self, along: f64) -> f64 {
        match self.side {
            Side::Entry => self.length_m() - along,
            Side::Exit => along,
        }
    }

    fn along(&self, station: JunctionStation) -> f64 {
        let start = self.stationing[station.chord];
        start + station.fraction * (self.stationing[station.chord + 1] - start)
    }

    /// 接点占用的车道长度。
    pub(super) fn occupied_m(&self, station: JunctionStation) -> f64 {
        self.occupied_to(self.along(station))
    }

    /// 两端之间各来源折点到路口一端的距离，由近到远。
    pub(super) fn vertex_distances(&self) -> Vec<f64> {
        let inner = &self.stationing[1..self.stationing.len() - 1];
        let mut distances: Vec<_> = inner.iter().map(|&along| self.occupied_to(along)).collect();
        distances.sort_by(f64::total_cmp);
        distances
    }

    fn at(&self, metres: f64) -> JunctionStation {
        let along = match self.side {
            Side::Entry => self.length_m() - metres,
            Side::Exit => metres,
        };
        let chord =
            (self.stationing.partition_point(|&knot| knot <= along) - 1).min(self.points.len() - 2);
        let length = self.stationing[chord + 1] - self.stationing[chord];
        let clearance = (VERTEX_CLEARANCE_METERS / length).min(0.5);
        JunctionStation {
            chord,
            fraction: ((along - self.stationing[chord]) / length).clamp(clearance, 1.0 - clearance),
        }
    }

    fn allows(&self, station: JunctionStation) -> bool {
        self.occupied_m(station) <= self.reach_m + ROUNDING_METERS / 2.0
            && self.keeps_arrival(station)
    }

    /// 占用不超过 `metres` 的最远接点。
    pub(super) fn station_within(&self, metres: f64) -> JunctionStation {
        if let Some(station) = self.moved {
            return station;
        }
        let mut metres = metres.min(self.reach_m);
        while metres >= STEP_METERS {
            let station = self.at(metres);
            if self.allows(station) {
                return station;
            }
            metres -= STEP_METERS;
        }
        self.mouth()
    }

    /// 逐个尝试的接点，从不占用车道开始由近到远。
    pub(super) fn trial_stations(&self) -> Vec<JunctionStation> {
        if let Some(station) = self.moved {
            return vec![station];
        }
        let mut stations = vec![self.mouth()];
        for metres in TRIAL_METERS {
            let station = self.at(metres.min(self.length_m()));
            if metres <= self.reach_m && self.allows(station) && !stations.contains(&station) {
                stations.push(station);
            }
        }
        stations
    }

    /// 逐个尝试的范围内占用最长的接点。可占用长度的末端不在各档位上时，比各档位都远。
    pub(super) fn farthest_trial(&self) -> JunctionStation {
        self.station_within(TRIAL_METERS[TRIAL_METERS.len() - 1])
    }

    pub(super) fn anchor(&self, station: JunctionStation) -> Anchor {
        anchor(&self.points, station)
    }

    /// 接点以外留给车道自身的部分。
    pub(super) fn kept_points(&self, station: JunctionStation) -> Vec<Point> {
        self.split(station).0
    }

    /// 接点与路口之间由连接取代的部分。
    pub(super) fn replaced_points(&self, station: JunctionStation) -> Vec<Point> {
        self.split(station).1
    }

    fn split(&self, station: JunctionStation) -> (Vec<Point>, Vec<Point>) {
        let cut = self.anchor(station).point;
        let mut before = self.points[..=station.chord].to_vec();
        before.push(cut);
        let mut after = vec![cut];
        after.extend_from_slice(&self.points[station.chord + 1..]);
        before.dedup();
        after.dedup();
        match self.side {
            Side::Entry => (before, after),
            Side::Exit => (after, before),
        }
    }

    /// 到达站位与接点之间须能留下长于规范弦下限的各段。来源折点距到达站位不足 101 mm
    /// 时，发射时把到达站位设为折点会移去它，这里不把它算作一段的端点；发射和读回仍核对
    /// 实际结果。
    fn keeps_arrival(&self, station: JunctionStation) -> bool {
        const REMOVABLE_WITHIN_METERS: f64 = 0.101;

        let Some(arrival_m) = self.arrival_m else {
            return true;
        };
        let chord = self
            .stationing
            .partition_point(|&knot| knot <= arrival_m)
            .clamp(1, self.points.len() - 1)
            - 1;
        let arrival = JunctionStation {
            chord,
            fraction: (arrival_m - self.stationing[chord])
                / (self.stationing[chord + 1] - self.stationing[chord]),
        };
        let (before, after) = match self.side {
            Side::Entry => (arrival, station),
            Side::Exit => (station, arrival),
        };
        let [low, high] = [before, after].map(|station| self.along(station));
        if high - low <= 0.1 {
            return false;
        }
        let mut vertices = std::iter::once(self.anchor(before).point)
            .chain(
                self.points
                    .iter()
                    .zip(&self.stationing)
                    .filter_map(|(&point, &station)| {
                        (low < station
                            && station < high
                            && (station - arrival_m).abs() >= REMOVABLE_WITHIN_METERS)
                            .then_some(point)
                    }),
            )
            .chain(std::iter::once(self.anchor(after).point))
            .map(|point| point.map(|coordinate| coordinate as f32));
        let mut previous = vertices.next().expect("lower station");
        vertices.all(|point| {
            let chord = hypot_rte_f32(
                hypot_rte_f32(point[0] - previous[0], point[1] - previous[1]),
                point[2] - previous[2],
            );
            previous = point;
            chord > 0.1
        })
    }
}

pub(super) fn source_arclength(points: &[Point]) -> Vec<f64> {
    let mut distances = vec![0.0];
    for pair in points.windows(2) {
        let chord = (0..3)
            .map(|i| pair[1][i] - pair[0][i])
            .map(|d| d * d)
            .sum::<f64>()
            .sqrt();
        distances.push(distances.last().expect("distance origin") + chord);
    }
    distances
}

pub(super) fn anchor(points: &[Point], station: JunctionStation) -> Anchor {
    let start = points[station.chord];
    let end = points[station.chord + 1];
    let tangent = std::array::from_fn(|i| end[i] - start[i]);
    let point = match station.fraction {
        0.0 => start,
        1.0 => end,
        fraction => std::array::from_fn(|i| start[i] + tangent[i] * fraction),
    };
    Anchor { point, tangent }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sumo::parse_sumo_network_xml;

    fn west_lane(test: impl FnOnce(&SumoLane)) {
        let network = parse_sumo_network_xml(include_str!(
            "../../../../tests/fixtures/minimal/t-junction.net.xml"
        ))
        .unwrap();
        test(network.lane("west_0").unwrap());
    }

    fn straight(length: f64) -> Vec<Point> {
        vec![[0.0; 3], [length, 0.0, 0.0]]
    }

    #[test]
    fn stations_stay_clear_of_the_kept_window_at_either_end() {
        west_lane(|lane| {
            let length = lane.length.to_f64().unwrap();
            // 来源车道长度与折线长度不同，窗口按来源长度换算。
            let total = 60.0;
            let window = [length * 0.25, length * 0.75];
            for side in [Side::Entry, Side::Exit] {
                let end = LaneEnd::new(
                    lane,
                    straight(total),
                    side,
                    Kept {
                        window: Some(window),
                        ..Kept::default()
                    },
                )
                .unwrap();
                let station = end.station_within(40.0);
                assert!((0.0..0.002).contains(&(total * 0.25 - end.occupied_m(station))));
                assert!(
                    end.trial_stations()
                        .iter()
                        .all(|&station| end.occupied_m(station) <= total * 0.25)
                );
                assert_eq!(end.trial_stations()[0], end.mouth());
                assert_eq!(end.occupied_m(end.mouth()), 0.0);
            }
        });
    }

    #[test]
    fn a_stop_line_keeps_the_station_at_the_lane_end() {
        west_lane(|lane| {
            let end = LaneEnd::new(
                lane,
                straight(60.0),
                Side::Entry,
                Kept {
                    stop_line: true,
                    ..Kept::default()
                },
            )
            .unwrap();
            assert_eq!(end.station_within(20.0), end.mouth());
            assert_eq!(end.trial_stations(), [end.mouth()]);
        });
    }

    #[test]
    fn an_arrival_limits_the_station_and_an_arrival_at_the_lane_end_is_rejected() {
        west_lane(|lane| {
            let length_mm =
                u32::try_from(lane.length.to_strict_positive_millis().unwrap()).unwrap();
            let total = f64::from(length_mm) / 1_000.0;
            let end = |side, arrival| {
                LaneEnd::new(
                    lane,
                    straight(total),
                    side,
                    Kept {
                        arrivals: Some(&BTreeSet::from([arrival])),
                        ..Kept::default()
                    },
                )
            };
            let entry = end(Side::Entry, length_mm - 5_000).unwrap();
            let station = entry.station_within(40.0);
            assert!((4.0..4.9).contains(&entry.occupied_m(station)));
            let exit = end(Side::Exit, 5_000).unwrap();
            assert!((4.0..4.9).contains(&exit.occupied_m(exit.station_within(40.0))));
            assert_eq!(
                end(Side::Entry, length_mm - 50)
                    .err()
                    .and_then(|error| error.model_fault().map(|(fault, _)| fault)),
                Some(ModelFault::AttachmentLosesArrival)
            );
        });
    }

    #[test]
    fn a_stop_line_moves_back_only_as_far_as_asked() {
        west_lane(|lane| {
            let points = vec![[0.0; 3], [58.0, 0.0, 0.0], [60.0, 0.0, 0.0]];
            let end = |kept| LaneEnd::new(lane, points.clone(), Side::Entry, kept).unwrap();
            // 末段 2 m，上游折点两侧各留 0.5 m。
            for (from, asked, moved, occupied) in [
                (0.0, 60, 60, 0.06),
                (0.0, 1_500, 1_500, 1.5),
                // 离上游折点不足 0.5 m 时移到折点上。
                (0.0, 1_501, 2_000, 2.0),
                (0.0, 2_000, 2_000, 2.0),
                (0.0, 2_001, 2_001, 2.001),
                (0.0, 3_000, 3_000, 3.0),
                // 从已经占用的位置起算。
                (1.0, 400, 400, 1.4),
                (1.0, 3_000, 3_000, 4.0),
            ] {
                let mut end = end(Kept::default());
                let from = if from == 0.0 {
                    end.mouth()
                } else {
                    end.at(from)
                };
                assert_eq!(end.set_back(from, asked), Some(moved), "{asked}");
                let station = end.moved.unwrap();
                assert!((end.occupied_m(station) - occupied).abs() < 1e-6, "{asked}");
                assert_eq!(end.station_within(20.0), station);
                assert_eq!(end.trial_stations(), [station]);
            }

            let refused = |kept, asked| {
                let mut end = end(kept);
                let from = end.mouth();
                assert_eq!(end.set_back(from, asked), None);
                assert_eq!(end.moved, None);
            };
            refused(Kept::default(), 3_001);
            let stop_line = Kept {
                stop_line: true,
                ..Kept::default()
            };
            refused(stop_line, 60);
            // 到达站位和换道窗口都离车道末端约 1 m。
            let length = lane.length.to_f64().unwrap();
            let site = length * 59.0 / 60.0;
            let sites = BTreeSet::from([(site * 1_000.0) as u32]);
            let arrival = Kept {
                arrivals: Some(&sites),
                ..Kept::default()
            };
            let window = Kept {
                window: Some([length * 0.2, site]),
                ..Kept::default()
            };
            for kept in [arrival, window] {
                refused(kept, 1_200);
                let mut end = end(kept);
                let from = end.mouth();
                assert_eq!(end.set_back(from, 800), Some(800));
            }
        });
    }

    #[test]
    fn stations_keep_clear_of_source_vertices_and_split_the_lane() {
        west_lane(|lane| {
            let points = vec![[0.0; 3], [20.0, 0.0, 0.0], [30.0, 0.0, 1.0]];
            let end = LaneEnd::new(lane, points.clone(), Side::Entry, Kept::default()).unwrap();
            let bend = end.occupied_to(20.0);
            let station = end.station_within(bend);
            assert_eq!(station.chord, 1);
            let cut = end.anchor(station).point;
            assert!((cut[0] - 20.0) >= 0.49);
            assert_eq!(end.kept_points(station), [points[0], points[1], cut]);
            assert_eq!(end.replaced_points(station), [cut, points[2]]);
            assert_eq!(end.replaced_points(end.mouth()), [points[2]]);
        });
    }
}
