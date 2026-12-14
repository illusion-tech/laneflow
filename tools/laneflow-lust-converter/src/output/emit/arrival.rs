//! 源车道纵向坐标到本次实际发射的折线和 LFRE 切点。

use super::{edge_key, edge_ref, junction_regeneration::SourcePart, re};
use crate::{
    CheckFault, Result,
    convert::{
        arrival::{Arrivals, cut_key},
        routes::compiled::edge_ordinal,
    },
    output::model::{LaneEdge, SpatialEdge},
    sumo::SUMO_ID_PREFIX,
};
use laneflow_compiler::{
    DiagnosticBundle, GeometryAccuracyProfile, RoadEditingOwner, RoadEditingSubject,
};
use laneflow_static_network::SharedNetworkRevision;
use std::collections::{BTreeMap, BTreeSet};

/// 绝对来源站位在保留区间内的比例。保留段起点是接缝，不能再切一次。
pub(super) fn source_fraction(position_mm: u32, [from, to]: [f64; 2]) -> Option<f64> {
    let station = f64::from(position_mm) / 1_000.0;
    ((from..to).contains(&station) && (from == 0.0 || station > from))
        .then(|| (station - from) / (to - from))
}

#[derive(PartialEq)]
pub(crate) struct Cut {
    pub position_mm: u32,
    pub key: String,
    pub(super) station_m: f64,
    part: usize,
    pub is_arrival: bool,
}

#[derive(Default)]
pub(crate) struct LaneCuts {
    lanes: BTreeMap<String, CutLane>,
    handoff_domains: BTreeMap<String, [f64; 2]>,
}

struct CutLane {
    alignment: String,
    error_m: f64,
    cuts: Vec<Cut>,
}

impl LaneCuts {
    pub(super) fn record_handoff_domain(&mut self, lane: &str, domain: [f64; 2]) {
        self.handoff_domains.insert(lane.to_owned(), domain);
    }

    pub(super) fn handoff_domain(&self, lane: &str) -> Option<[f64; 2]> {
        self.handoff_domains.get(lane).copied()
    }
    pub(super) fn mapped_arrivals(&self) -> impl Iterator<Item = (&str, &[Cut])> {
        self.lanes
            .iter()
            .filter(|(_, r)| r.cuts.iter().any(|c| c.is_arrival))
            .map(|(id, r)| (id.as_str(), r.cuts.as_slice()))
    }
    pub fn lane(&self, lane_id: &str) -> &[Cut] {
        self.lanes
            .get(lane_id)
            .map(|row| row.cuts.as_slice())
            .unwrap_or_default()
    }

    pub(super) fn count(&self) -> u64 {
        self.lanes.values().map(|row| row.cuts.len() as u64).sum()
    }

    pub(super) fn head_key(&self, lane_id: &str) -> String {
        self.lane(lane_id)
            .first()
            .map_or_else(|| edge_key(lane_id), |c| c.key.clone())
    }

    pub(super) fn split_part(
        &self,
        lane_id: &str,
        part: usize,
        lane: re::AuthoringLaneInput,
    ) -> Result<re::AuthoringLaneInput> {
        let rows = self.lane(lane_id);
        let start = rows.partition_point(|c| c.part < part);
        let end = rows.partition_point(|c| c.part <= part);
        let cuts = &rows[start..end];
        let mut chain = cuts
            .iter()
            .map(|c| edge_ref(&c.key))
            .collect::<Result<Vec<_>>>()?;
        let mut stations: Vec<_> = cuts.iter().map(|c| c.station_m).collect();
        if cuts.last().is_some_and(|c| !c.is_arrival) {
            stations.pop();
        } else {
            chain.push(edge_ref(&edge_key(lane_id))?);
        }
        Ok(lane.with_edge_chain(chain, stations)?)
    }

    pub(super) fn map_layout(
        &mut self,
        requests: &Arrivals,
        lane: &LaneEdge,
        alignment: &str,
        ends: [f64; 4],
        lengths: [f64; 3],
        error: f64,
    ) -> Result<()> {
        let mut cuts = Vec::new();
        let raw = super::bare(&lane.id);
        let requests = lane.road.as_ref().and_then(|r| requests.roads.get(r));
        for part in 0..3 {
            let lo = ends[part];
            let hi = ends[part + 1];
            let mut previous = 0.;
            if let Some(requests) = requests {
                for (&p, vehicles) in requests
                    .vehicles_at
                    .range((lo * 1000.).floor() as u32..=(hi * 1000.).ceil() as u32)
                {
                    let source_m = f64::from(p) / 1000.;
                    if source_m <= lo || source_m >= hi {
                        continue;
                    }
                    let station_m = (source_m - lo) / (hi - lo) * lengths[part];
                    let gap = (station_m - previous).min(lengths[part] - station_m);
                    if gap <= 2. * error
                        || gap
                            <= f64::from(
                                laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS,
                            )
                    {
                        return Err(CheckFault::ArrivalCutsIncompatible.at([&lane.id], format!(
                            "incompatible arrival cuts on {raw:?} in part {part}: {p} mm {vehicles:?}, gap {gap} m"
                        )));
                    }
                    cuts.push(Cut {
                        position_mm: p,
                        key: cut_key(raw, p),
                        station_m,
                        part,
                        is_arrival: true,
                    });
                    previous = station_m;
                }
            }
            if part < 2 {
                cuts.push(Cut {
                    position_mm: (hi * 1000.).round() as u32,
                    key: layout_key(&lane.id, part),
                    station_m: lengths[part],
                    part,
                    is_arrival: false,
                });
            }
        }
        self.lanes.insert(
            lane.id.clone(),
            CutLane {
                alignment: alignment.into(),
                error_m: error,
                cuts,
            },
        );
        Ok(())
    }

    pub(super) fn map_lane(
        &mut self,
        requests: &Arrivals,
        lane: &LaneEdge,
        spatial: &SpatialEdge,
        alignment: &re::RoadEditingCurveProgram,
        alignment_key: &str,
        lateral_offset: f64,
    ) -> Result<()> {
        let Some(road) = lane.road.as_ref().and_then(|road| requests.roads.get(road)) else {
            return Ok(());
        };
        if !lane.passenger.allowed {
            return Ok(());
        }
        let Some(mapping) = StationMap::measure(spatial, alignment, lateral_offset) else {
            return Ok(());
        };
        self.insert_cuts(
            &road.vehicles_at,
            lane,
            alignment_key,
            mapping,
            [0.0, lane.length],
        )
    }

    /// 到达键保留原车道的绝对站位，LFRE 切点使用保留片段内的局部站位。
    pub(super) fn map_retained_lane(
        &mut self,
        requests: &Arrivals,
        lane: &LaneEdge,
        spatial: &SpatialEdge,
        (alignment, alignment_key, offset): (&re::RoadEditingCurveProgram, &str, f64),
        part: &SourcePart,
    ) -> Result<()> {
        let Some(road) = lane.road.as_ref().and_then(|id| requests.roads.get(id)) else {
            return Ok(());
        };
        if !lane.passenger.allowed {
            return Ok(());
        }
        if part.lane != lane.id
            || !part.from_m.is_finite()
            || !part.to_m.is_finite()
            || part.from_m < 0.0
            || part.to_m <= part.from_m
        {
            return Err(CheckFault::PublishedArrivalMismatch.at(
                [&lane.id],
                format!("{}: invalid retained source interval", lane.id),
            ));
        }
        let Some(mapping) = StationMap::measure(spatial, alignment, offset) else {
            return Ok(());
        };
        self.insert_cuts(
            &road.vehicles_at,
            lane,
            alignment_key,
            mapping,
            [part.from_m, part.to_m],
        )
    }

    /// 独立失败边专用。沿线误差可以较大，切点和两端仍须逐个证明在 50 mm 内。
    pub(super) fn map_recovered_lane(
        &mut self,
        requests: &Arrivals,
        lane: &LaneEdge,
        spatial: &SpatialEdge,
        alignment: &re::RoadEditingCurveProgram,
        key: &str,
    ) -> Result<()> {
        use crate::output::source_shape;
        let Some(road) = lane.road.as_ref().and_then(|r| requests.roads.get(r)) else {
            return Ok(());
        };
        if !lane.passenger.allowed {
            return Ok(());
        }
        let anchors: Vec<_> = road
            .vehicles_at
            .keys()
            .map(|&p| f64::from(p) / 1_000.0)
            .take_while(|s| *s < lane.length)
            .map(|s| [s / lane.length; 2])
            .collect();
        let mut source = spatial.centerline.points.clone();
        if let (Some(before), Some(end)) = (spatial.source_end_before_weld, source.last_mut()) {
            *end = before;
        }
        let fitted = super::geom::recovery::line_points(alignment).ok_or_else(|| {
            CheckFault::PublishedArrivalMismatch
                .at([&key], format!("{key}: expected an independent polyline"))
        })?;
        let proof = source_shape::measure(&source, &fitted, &anchors).map_err(|why| {
            CheckFault::ArrivalGeometryRejected.at([&key], format!("{key}: {why}"))
        })?;
        let pad = fitted
            .iter()
            .map(|p| distance(*p, [0.; 3]))
            .fold(0.0_f64, f64::max)
            * f64::from(f32::EPSILON)
            + 0.0005;
        let error = proof.anchor_upper_m + pad;
        if proof.upper_m + pad > source_shape::MAX_DEVIATION_M || error > source_shape::MAX_ANCHOR_M
        {
            return Err(CheckFault::ArrivalGeometryRejected.at(
                [&key],
                format!("{key}: source or arrival position exceeds its bound"),
            ));
        }
        let length = fitted.windows(2).map(|w| distance(w[0], w[1])).sum();
        // 两个锚点的误差和至多 100 mm。取两倍最大锚点误差不改变严格 >100 mm 的判定。
        self.insert_cuts(
            &road.vehicles_at,
            lane,
            key,
            StationMap { length, error },
            [0.0, lane.length],
        )
    }

    fn insert_cuts(
        &mut self,
        requests: &BTreeMap<u32, Vec<String>>,
        lane: &LaneEdge,
        alignment_key: &str,
        mapping: StationMap,
        source_interval: [f64; 2],
    ) -> Result<()> {
        let raw = lane
            .id
            .strip_prefix(SUMO_ID_PREFIX)
            .expect("SUMO lane identity");
        let mut cuts = Vec::new();
        for (&p, vehicles) in requests {
            let Some(fraction) = source_fraction(p, source_interval) else {
                continue;
            };
            let station_m = fraction * mapping.length;
            let previous = cuts.last().map_or(0.0, |c: &Cut| c.station_m);
            let gap = (station_m - previous).min(mapping.length - station_m);
            if gap <= 2.0 * mapping.error
                || gap <= f64::from(laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS)
            {
                let previous = cuts
                    .last()
                    .map(|c| (c.position_mm, &requests[&c.position_mm]));
                return Err(CheckFault::ArrivalCutsIncompatible.at([&lane.id], format!(
                    "incompatible arrival cuts on {raw:?}: {previous:?}, {p} mm {vehicles:?}; station {station_m} m, gap {gap} m, mapping error {} m",
                    mapping.error
                )));
            }
            let key = cut_key(raw, p);
            edge_ref(&key).map_err(|err| {
                CheckFault::ArrivalCutsIncompatible.at(
                    [&lane.id],
                    format!(
                        "invalid arrival key for lane {raw:?}, {p} mm, vehicles {vehicles:?}: {err}"
                    ),
                )
            })?;
            cuts.push(Cut {
                position_mm: p,
                key,
                station_m,
                part: 0,
                is_arrival: true,
            });
        }
        if !cuts.is_empty() {
            self.lanes.insert(
                lane.id.clone(),
                CutLane {
                    alignment: alignment_key.to_owned(),
                    error_m: mapping.error,
                    cuts,
                },
            );
        }
        Ok(())
    }

    /// 从同次 LFCA 读回每个保留车道的到达切点，并用原车道绝对站位验收。
    pub(super) fn verify_retained_arrivals<'a>(
        &self,
        revision: &SharedNetworkRevision,
        source_parts: &BTreeMap<String, SourcePart>,
        mut source: impl FnMut(&str) -> Option<(f64, &'a SpatialEdge)>,
    ) -> Result<()> {
        let poses = revision.spatial().and_then(|spatial| spatial.lane_pose());
        let limit = GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters();
        for (id, cuts) in self.mapped_arrivals() {
            let Some(part) = source_parts.get(id).filter(|part| part.lane == id) else {
                continue;
            };
            let (length, spatial) = source(id)
                .filter(|(length, spatial)| {
                    length.is_finite() && *length >= part.to_m && spatial.traffic_edge_id == id
                })
                .ok_or_else(|| {
                    CheckFault::PublishedArrivalMismatch
                        .at([id], format!("{id}: missing original arrival geometry"))
                })?;
            for cut in cuts.iter().filter(|cut| cut.is_arrival) {
                let station_m = f64::from(cut.position_mm) / 1_000.0;
                if !(station_m > part.from_m && station_m < part.to_m) {
                    return Err(CheckFault::PublishedArrivalMismatch.at(
                        [id],
                        format!(
                            "{id}: arrival {station_m} m is outside its retained source interval"
                        ),
                    ));
                }
                let expected =
                    StationMap::source_at(spatial, station_m / length).ok_or_else(|| {
                        CheckFault::PublishedArrivalMismatch
                            .at([id], format!("{id}: cannot locate arrival {station_m} m"))
                    })?;
                let endpoint = edge_ordinal(revision, &cut.key)
                    .and_then(|ordinal| poses?.lane_geometry(ordinal))
                    .and_then(|shape| shape.points().last())
                    .ok_or_else(|| {
                        CheckFault::PublishedArrivalMismatch
                            .at([id], format!("{id}: missing LFCA arrival {}", cut.key))
                    })?;
                let error = distance(
                    expected,
                    [endpoint.x, endpoint.y, endpoint.z].map(f64::from),
                );
                if !error.is_finite() || error > limit {
                    return Err(CheckFault::PublishedArrivalMismatch.at([id], format!(
                        "{id}: LFCA arrival {station_m} m is {error} m from the original position (limit {limit} m)"
                    )));
                }
            }
        }
        Ok(())
    }

    pub(super) fn compile_error(
        &self,
        bundle: &DiagnosticBundle,
        requests: &Arrivals,
        traffic: &[LaneEdge],
    ) -> String {
        use std::fmt::Write;
        let mut message = super::diagnostics(bundle);
        let mut keys = BTreeSet::new();
        for diagnostic in bundle.diagnostics() {
            keys.extend(diagnostic.stable_key());
            for location in diagnostic
                .primary_location()
                .into_iter()
                .chain(diagnostic.related_locations())
                .filter_map(|l| l.road_editing())
            {
                let address = match location.subject() {
                    RoadEditingSubject::RoadAlignment { address }
                    | RoadEditingSubject::Declaration { address } => address,
                    RoadEditingSubject::OwnerLocal {
                        owner: RoadEditingOwner::Address(address),
                        ..
                    } => address,
                    _ => continue,
                };
                keys.insert(address.local_key(location.context()));
                keys.extend(address.owner_local_keys(location.context()));
            }
        }
        for lane in traffic {
            let Some(mapped) = self.lanes.get(&lane.id) else {
                continue;
            };
            let Some(road) = lane.road.as_ref().and_then(|id| requests.roads.get(id)) else {
                continue;
            };
            let whole_lane = keys.contains(edge_key(&lane.id).as_str())
                || keys.contains(mapped.alignment.as_str())
                || keys.contains(format!("{}.road", mapped.alignment).as_str());
            for cut in mapped.cuts.iter().filter(|c| c.is_arrival) {
                if whole_lane || keys.contains(cut.key.as_str()) {
                    write!(
                        message,
                        "\n{} {} mm (station {} m, error <= {} m, vehicles {:?})",
                        lane.id,
                        cut.position_mm,
                        cut.station_m,
                        mapped.error_m,
                        road.vehicles_at[&cut.position_mm]
                    )
                    .expect("writing a String");
                }
            }
        }
        message
    }
}

pub(crate) fn layout_key(lane_id: &str, part: usize) -> String {
    let key = edge_key(lane_id);
    if part == 0 {
        format!("layout-in.{key}")
    } else {
        format!("layout-mid.{key}")
    }
}

type Point = [f64; 3];

fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2])
}

struct Polyline {
    points: Vec<(f64, Point)>,
}

impl Polyline {
    fn new(points: impl IntoIterator<Item = Point>) -> Option<Self> {
        let mut points = points.into_iter();
        let mut last = points.next()?;
        let mut knots = vec![(0.0, last)];
        let mut length = 0.0;
        for point in points {
            if point != last {
                length += distance(point, last);
                knots.push((length, point));
                last = point;
            }
        }
        if !length.is_finite() || length <= 0.0 {
            return None;
        }
        for (station, _) in &mut knots {
            *station /= length;
        }
        Some(Self { points: knots })
    }

    fn at(&self, fraction: f64) -> Point {
        let i = self.points.partition_point(|(s, _)| *s < fraction).max(1);
        let (lo, a) = self.points[i - 1];
        let (hi, b) = self.points[i];
        let t = (fraction - lo) / (hi - lo);
        std::array::from_fn(|i| a[i] + t * (b[i] - a[i]))
    }
}

pub(super) struct StationMap {
    pub(super) length: f64,
    pub(super) error: f64,
}

impl StationMap {
    pub(super) fn source_at(spatial: &SpatialEdge, fraction: f64) -> Option<Point> {
        let mut points = spatial.centerline.points.clone();
        if let Some(end) = spatial.source_end_before_weld {
            *points.last_mut()? = end;
        }
        Some(Polyline::new(points)?.at(fraction))
    }
    pub(super) fn measure(
        spatial: &SpatialEdge,
        alignment: &re::RoadEditingCurveProgram,
        offset: f64,
    ) -> Option<Self> {
        let raw = &spatial.centerline.points;
        let mut source_points = raw.clone();
        if let Some(end) = spatial.source_end_before_weld {
            *source_points.last_mut()? = end;
        }
        let source = Polyline::new(source_points)?;
        let coords = |p: re::RoadEditingPoint3| [p.x(), p.y(), p.z()];
        let mut fitted = vec![coords(alignment.start())];
        for segment in alignment.segments() {
            let re::RoadEditingCurveSegmentGeometry::Line { end } = segment.geometry() else {
                return None;
            };
            fitted.push(coords(end));
        }
        // LFRE 的切点属于参考线。相同源距离的平行成员必须从同一条参考线计算站位，
        // 不得在横向平移后重新累加弧长，引入两个只差一个浮点尾数的站位。
        let length = fitted
            .windows(2)
            .map(|pair| distance(pair[0], pair[1]))
            .sum::<f64>();
        if offset != 0.0 {
            // 共享走廊只由 parallel_groups 接受完整平行直道，宽度恒定。
            let start = fitted[0];
            let end = fitted.last()?;
            let (dx, dz) = (end[0] - start[0], end[2] - start[2]);
            let length = dx.hypot(dz);
            if length == 0.0 {
                return None;
            }
            for p in &mut fitted {
                p[0] -= offset * dz / length;
                p[2] += offset * dx / length;
            }
        }
        // 对每个坐标使用保守的 f32 量化界，另计走廊毫米站位半格。
        let quantization = fitted
            .iter()
            .map(|p| distance(*p, [0.0; 3]))
            .fold(0.0_f64, f64::max)
            * f64::from(f32::EPSILON)
            + 0.0005;
        let fitted = Polyline::new(fitted)?;
        let mut fractions: Vec<_> = source
            .points
            .iter()
            .chain(&fitted.points)
            .map(|(s, _)| *s)
            .collect();
        fractions.sort_unstable_by(f64::total_cmp);
        fractions.dedup();
        let mut deviation = 0.0_f64;
        let mut previous: Option<(Point, Point)> = None;
        for fraction in fractions {
            let a = source.at(fraction);
            let b = fitted.at(fraction);
            // 两折线按累计弧长同向对应。在相邻折点间差是仿射的，距离上界取在端点。
            if let Some((pa, pb)) = previous
                && (0..3).map(|i| (a[i] - pa[i]) * (b[i] - pb[i])).sum::<f64>() < 0.0
            {
                return None;
            }
            previous = Some((a, b));
            deviation = deviation.max(distance(a, b));
        }
        let error = deviation + quantization;
        (error <= GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters())
            .then_some(Self { length, error })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        CompileGeometry, LUST_FRAME_ID, RegeneratedGeometry, compile_network_lfca_inner,
    };
    use super::*;
    use crate::{
        convert::{arrival::DestinationRoad, routes::compiled::checked_revision_with_spatial},
        output::{
            geom::repair_curve,
            model::{
                Centerline, LaneGraph, Parking, Signals, SpatialPackage, TrafficPackage, Units,
            },
        },
        sumo::net::{Crossing, PassengerAccess},
    };
    use laneflow_compiler::GeometryDirectionProfile;
    use laneflow_static_network::SpatialBuildOption;
    use std::collections::{HashMap, HashSet};

    fn retained_lane() -> (LaneEdge, SourcePart, SpatialEdge, Arrivals) {
        let lane = LaneEdge {
            id: "sumo:A_0".to_owned(),
            road: Some("A".to_owned()),
            length: 14.0,
            speed_limit: 8.0,
            width: 3.2,
            index: 0,
            passenger: PassengerAccess {
                allowed: true,
                change_left: Crossing::Allowed,
                change_right: Crossing::Allowed,
            },
        };
        let part = SourcePart {
            lane: lane.id.clone(),
            from_m: 4.0,
            to_m: 18.0,
        };
        let spatial = SpatialEdge {
            traffic_edge_id: lane.id.clone(),
            centerline: Centerline {
                points: vec![[4.0, 0.0, 0.0], [18.0, 0.0, 0.0]],
            },
            source_end_before_weld: None,
        };
        let mut arrivals = Arrivals::default();
        arrivals.roads.insert(
            "A".to_owned(),
            DestinationRoad {
                reference_lane: "A_0".to_owned(),
                length_mm: 20_000,
                vehicles_at: [3_000, 4_000, 10_000, 18_000, 19_000]
                    .into_iter()
                    .map(|position| (position, vec![format!("vehicle-{position}")]))
                    .collect(),
            },
        );
        (lane, part, spatial, arrivals)
    }

    #[test]
    fn retained_lane_keeps_absolute_arrival_identity_and_cuts_at_local_station() {
        let (lane, part, spatial, mut arrivals) = retained_lane();
        let alignment = re::RoadEditingCurveProgram::try_new(
            re::RoadEditingPoint3::try_new(4.0, 0.0, 0.0).expect("start"),
            vec![re::RoadEditingCurveSegment::line(
                re::RoadEditingPoint3::try_new(18.0, 0.0, 0.0).expect("end"),
            )],
        )
        .expect("retained alignment");
        let map = |arrivals: &Arrivals| -> Result<LaneCuts> {
            let mut cuts = LaneCuts::default();
            cuts.map_retained_lane(arrivals, &lane, &spatial, (&alignment, "A_0", 0.0), &part)?;
            Ok(cuts)
        };
        let cuts = map(&arrivals).expect("retained source station");
        let [cut] = cuts.lane(&lane.id) else {
            panic!("only the retained interior station can serve as an arrival");
        };
        assert_eq!(cut.position_mm, 10_000);
        assert_eq!(cut.key, cut_key("A_0", 10_000));
        assert!((cut.station_m - 6.0).abs() < 1e-10);
        assert!(cut.is_arrival);

        arrivals
            .roads
            .get_mut("A")
            .expect("destination road")
            .vehicles_at
            .insert(4_050, vec!["too-close-to-the-new-start".to_owned()]);
        match map(&arrivals) {
            Ok(_) => panic!("the retained arrival slice must stay longer than 100 mm"),
            Err(error) => {
                assert_eq!(
                    error.check_fault(),
                    Some((CheckFault::ArrivalCutsIncompatible, vec!["sumo:A_0"])),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn retained_arrival_readback_compares_with_original_geometry() {
        let (lane, part, retained, arrivals) = retained_lane();
        let mut original = retained.clone();
        original.centerline.points = vec![[0.0, 0.0, 0.0], [20.0, 0.0, 0.0]];
        let mut parallel = lane.clone();
        parallel.id = "sumo:A_1".to_owned();
        parallel.index = 1;
        let parallel_shape = |first, last| SpatialEdge {
            traffic_edge_id: parallel.id.clone(),
            centerline: Centerline {
                points: vec![[first, 0.0, 3.2], [last, 0.0, 3.2]],
            },
            source_end_before_weld: None,
        };
        let parallel_retained = parallel_shape(4.0, 18.0);
        let parallel_original = parallel_shape(-2.0, 20.0);
        let parts = BTreeMap::from([
            (lane.id.clone(), part),
            (
                parallel.id.clone(),
                SourcePart {
                    lane: parallel.id.clone(),
                    from_m: 6.0,
                    to_m: 20.0,
                },
            ),
        ]);
        let traffic = TrafficPackage {
            format_version: "0.8",
            units: Units {
                distance: "meter",
                time: "second",
            },
            lane_graph: LaneGraph {
                edges: vec![lane, parallel],
            },
            junctions: Vec::new(),
            movements: Vec::new(),
            maneuver_paths: Vec::new(),
            vehicle_profiles: Vec::new(),
            signals: Signals {
                stop_lines: Vec::new(),
                maneuver_gates: Vec::new(),
                groups: Vec::new(),
                controllers: Vec::new(),
            },
            parking: Parking {
                areas: Vec::new(),
                spaces: Vec::new(),
            },
            dropped_point_stub_edges: 0,
        };
        let spatial = SpatialPackage {
            format_version: "0.1",
            frame_id: LUST_FRAME_ID.to_owned(),
            edges: vec![retained, parallel_retained],
        };
        let original_geometry = BTreeMap::from([
            ("sumo:A_0".to_owned(), (20.0, original.clone())),
            ("sumo:A_1".to_owned(), (22.0, parallel_original.clone())),
        ]);
        let program = |points: &[[f64; 3]]| repair_curve(points, None, None, None, None).unwrap();
        let mut approved = spatial
            .edges
            .iter()
            .map(|edge| {
                (
                    edge.traffic_edge_id.clone(),
                    program(&edge.centerline.points),
                )
            })
            .collect::<HashMap<_, _>>();
        let compile = |curves: &HashMap<_, _>| {
            compile_network_lfca_inner(
                &traffic,
                &spatial,
                None,
                &HashSet::new(),
                &arrivals,
                false,
                CompileGeometry {
                    direction: GeometryDirectionProfile::Balanced2Deg,
                    requests: None,
                    arrival_selection: None,
                    regeneration: Some(RegeneratedGeometry {
                        curves,
                        source_parts: &parts,
                        yield_policy: None,
                        original_arrival_geometry: &original_geometry,
                    }),
                },
            )
        };
        let (artifacts, cuts) = compile(&approved).expect("compile retained approved curves");
        assert_eq!(cuts.lane("sumo:A_0").len(), 1);
        let parallel_arrival = cuts
            .lane("sumo:A_1")
            .iter()
            .find(|cut| cut.position_mm == 10_000)
            .unwrap();
        assert!((parallel_arrival.station_m - 4.0).abs() < 1e-10);
        assert_eq!(
            cuts.lanes["sumo:A_1"].alignment,
            cuts.lanes["sumo:A_0"].alignment
        );
        let revision = checked_revision_with_spatial(
            &artifacts.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )
        .expect("read compiled arrival geometry");
        let verify = |original| {
            cuts.verify_retained_arrivals(&revision, &parts, |id| {
                if id == "sumo:A_0" {
                    Some((20.0, original))
                } else {
                    Some((22.0, &parallel_original))
                }
            })
        };
        verify(&original).expect("original 10 m station is preserved");

        let within = SpatialEdge {
            source_end_before_weld: Some([20.098, 0.0, 0.0]),
            ..original.clone()
        };
        verify(&within).expect("49 mm to the unwelded source is allowed");
        let outside = SpatialEdge {
            source_end_before_weld: Some([20.102, 0.0, 0.0]),
            ..original.clone()
        };
        let error = verify(&outside).expect_err("51 mm to the unwelded source must be rejected");
        assert_eq!(
            error.check_fault(),
            Some((CheckFault::PublishedArrivalMismatch, vec!["sumo:A_0"])),
            "{error}"
        );

        // 共享走廊沿首车道发布。另一条车道的批准程序若与实际切片不同，仍须拒绝。
        approved.insert(
            "sumo:A_1".to_owned(),
            program(&[[4.0, 0.0, 3.2], [18.0, 0.0, 3.201]]),
        );
        let Err(error) = compile(&approved) else {
            panic!("the approved geometry differs from the published lane");
        };
        assert_eq!(
            error.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::PublishedCutMismatch),
            "{error}"
        );
    }
}
