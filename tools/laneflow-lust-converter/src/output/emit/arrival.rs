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

/// 一条道路的到达请求落在保留区间内的来源比例，按站位升序。
pub(super) fn arrival_fractions(
    requests: &BTreeMap<u32, Vec<String>>,
    interval: [f64; 2],
) -> Vec<f64> {
    requests
        .keys()
        .filter_map(|&position_mm| source_fraction(position_mm, interval))
        .collect()
}

#[derive(PartialEq)]
pub(crate) struct Cut {
    pub position_mm: u32,
    pub key: String,
    pub(super) station_m: f64,
    /// 切点在所属参考线上的比例，即吸附到折点之前的站位除以参考线全长。
    pub(super) fraction: f64,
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
                        fraction: station_m / lengths[part],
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
                    fraction: 1.0,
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
        let interval = [0.0, lane.length];
        let Some(mapping) = StationMap::locate(
            spatial,
            alignment,
            lateral_offset,
            arrival_fractions(&road.vehicles_at, interval),
        ) else {
            return Ok(());
        };
        self.insert_cuts(&road.vehicles_at, lane, alignment_key, mapping, interval)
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
        let interval = [part.from_m, part.to_m];
        let Some(mapping) = StationMap::locate(
            spatial,
            alignment,
            offset,
            arrival_fractions(&road.vehicles_at, interval),
        ) else {
            return Ok(());
        };
        self.insert_cuts(&road.vehicles_at, lane, alignment_key, mapping, interval)
    }

    /// 500 mm 来源偏差的候选专用。沿线误差可以较大，切点和两端仍须逐个证明在 50 mm 内。
    /// 切点与候选资格用同一种对应：到达站位在 `source_interval` 内的比例，就是切点在
    /// 候选全长上的比例。
    pub(super) fn map_recovered_lane(
        &mut self,
        requests: &Arrivals,
        lane: &LaneEdge,
        spatial: &SpatialEdge,
        (alignment, key): (&re::RoadEditingCurveProgram, &str),
        source_interval: [f64; 2],
    ) -> Result<()> {
        use crate::output::source_shape;
        let Some(road) = lane.road.as_ref().and_then(|r| requests.roads.get(r)) else {
            return Ok(());
        };
        if !lane.passenger.allowed {
            return Ok(());
        }
        let anchors: Vec<_> = arrival_fractions(&road.vehicles_at, source_interval)
            .into_iter()
            .map(|fraction| [fraction; 2])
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
            StationMap {
                length,
                error,
                anchors: Vec::new(),
                knots: Vec::new(),
            },
            source_interval,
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
            let fraction = mapping.fraction(fraction);
            let station_m = mapping.snap(fraction * mapping.length);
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
                fraction,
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
    libm::hypot(libm::hypot(a[0] - b[0], a[1] - b[1]), a[2] - b[2])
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
    /// 来源比例和参考线比例的对应点，按升序，不含两端。为空时两者按同一比例对应。
    anchors: Vec<[f64; 2]>,
    /// 参考线各折点的站位，按编译器逐弦累加的算法求得。
    knots: Vec<f64>,
}

/// 发射折线的折点落在来源折线上的判定距离。倒圆的切点由来源弦上的点算得，
/// 只有浮点舍入的差别。
const ON_SOURCE_METERS: f64 = 1e-6;

/// 站位与参考线折点相距不超过这个长度时取折点的站位。编译器只在站位完全相等时
/// 复用折点，否则会在折点旁切出一条短于规范下限的线段。
const KNOT_SNAP_METERS: f64 = 1e-6;

struct Frames {
    source: Polyline,
    fitted: Polyline,
    length: f64,
    quantization: f64,
    knots: Vec<f64>,
}

impl Frames {
    fn of(
        spatial: &SpatialEdge,
        alignment: &re::RoadEditingCurveProgram,
        offset: f64,
    ) -> Option<Self> {
        let mut source_points = spatial.centerline.points.clone();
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
        let mut knots = Vec::with_capacity(fitted.len());
        let mut station = 0.0;
        knots.push(station);
        for pair in fitted.windows(2) {
            let d: Point = std::array::from_fn(|i| pair[1][i] - pair[0][i]);
            station += (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            knots.push(station);
        }
        if offset != 0.0 {
            // 共享走廊只由 parallel_groups 接受完整平行直道，宽度恒定。
            let start = fitted[0];
            let end = fitted.last()?;
            let (dx, dz) = (end[0] - start[0], end[2] - start[2]);
            let length = libm::hypot(dx, dz);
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
        Some(Self {
            source,
            fitted: Polyline::new(fitted)?,
            length,
            quantization,
            knots,
        })
    }

    /// 每段离开来源折线的发射折点两侧，最近的两个仍在来源折线上的折点。
    /// 倒圆把折点换成圆弧，车道因此变短；这些点是两条折线上的同一物理点。
    fn anchors(&self) -> Option<Vec<[f64; 2]>> {
        let source = &self.source.points;
        let mut chord = 0;
        let mut on_source = Vec::with_capacity(self.fitted.points.len());
        for &(_, point) in &self.fitted.points {
            let found = (chord..source.len() - 1).find_map(|c| {
                let ((from, a), (to, b)) = (source[c], source[c + 1]);
                let (t, gap) = project(point, a, b);
                (gap <= ON_SOURCE_METERS).then_some((c, from + t * (to - from)))
            });
            if let Some((c, _)) = found {
                chord = c;
            }
            on_source.push(found.map(|(_, fraction)| fraction));
        }
        let mut anchors = Vec::new();
        for (j, pair) in on_source.windows(2).enumerate() {
            let knot = match pair {
                [Some(fraction), None] => [*fraction, self.fitted.points[j].0],
                [None, Some(fraction)] => [*fraction, self.fitted.points[j + 1].0],
                _ => continue,
            };
            let last = anchors.last().copied().unwrap_or([0.0; 2]);
            if knot == last || knot == [1.0; 2] {
                continue;
            }
            if !(0..2).all(|i| last[i] < knot[i] && knot[i] < 1.0) {
                return None;
            }
            anchors.push(knot);
        }
        Some(anchors)
    }
}

/// 点到线段的最近位置（沿线段的比例）和距离。
fn project(p: Point, a: Point, b: Point) -> (f64, f64) {
    let d: Point = std::array::from_fn(|i| b[i] - a[i]);
    let square = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    let t = if square > 0.0 {
        ((0..3).map(|i| (p[i] - a[i]) * d[i]).sum::<f64>() / square).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (t, distance(p, std::array::from_fn(|i| a[i] + t * d[i])))
}

/// 沿对应点分段线性换算；`from`、`to` 取 0（来源比例）或 1（参考线比例）。
fn interpolate(anchors: &[[f64; 2]], value: f64, from: usize, to: usize) -> f64 {
    if anchors.is_empty() {
        return value;
    }
    let mut lo = [0.0; 2];
    for hi in anchors.iter().copied().chain(std::iter::once([1.0; 2])) {
        if value <= hi[from] {
            return lo[to] + (value - lo[from]) / (hi[from] - lo[from]) * (hi[to] - lo[to]);
        }
        lo = hi;
    }
    1.0
}

impl StationMap {
    pub(super) fn source_at(spatial: &SpatialEdge, fraction: f64) -> Option<Point> {
        let mut points = spatial.centerline.points.clone();
        if let Some(end) = spatial.source_end_before_weld {
            *points.last_mut()? = end;
        }
        Some(Polyline::new(points)?.at(fraction))
    }

    /// 来源比例对应的参考线比例。
    pub(super) fn fraction(&self, source: f64) -> f64 {
        interpolate(&self.anchors, source, 0, 1)
    }

    /// 来源比例对应的站位，吸附到折点之前。
    pub(super) fn station(&self, source: f64) -> f64 {
        self.fraction(source) * self.length
    }

    fn snap(&self, station_m: f64) -> f64 {
        let i = self.knots.partition_point(|&knot| knot < station_m);
        [i.checked_sub(1), Some(i)]
            .into_iter()
            .flatten()
            .filter_map(|k| self.knots.get(k).copied())
            .find(|knot| (knot - station_m).abs() <= KNOT_SNAP_METERS)
            .unwrap_or(station_m)
    }

    /// 整条车道按同一比例对应时的最大偏离。走廊接头用它核对整段几何。
    pub(super) fn measure(
        spatial: &SpatialEdge,
        alignment: &re::RoadEditingCurveProgram,
        offset: f64,
    ) -> Option<Self> {
        let frames = Frames::of(spatial, alignment, offset)?;
        let deviation = frames.deviation(&[], None)?;
        let error = deviation + frames.quantization;
        (error <= GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters()).then_some(
            Self {
                length: frames.length,
                error,
                anchors: Vec::new(),
                knots: frames.knots,
            },
        )
    }

    /// 到达站位的对应关系。来源折线和发射折线先按倒圆两侧的共同点分段对应，
    /// 再只在 `arrivals`（来源比例）处核对两条折线的距离：折点倒圆的偏离只影响
    /// 落在圆弧范围内的到达点，不影响同一车道上的其他到达点。
    pub(super) fn locate(
        spatial: &SpatialEdge,
        alignment: &re::RoadEditingCurveProgram,
        offset: f64,
        arrivals: Vec<f64>,
    ) -> Option<Self> {
        let frames = Frames::of(spatial, alignment, offset)?;
        let anchors = frames.anchors()?;
        let deviation = frames.deviation(&anchors, Some(&arrivals))?;
        let error = deviation + frames.quantization;
        (error <= GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters()).then_some(
            Self {
                length: frames.length,
                error,
                anchors,
                knots: frames.knots,
            },
        )
    }

    /// 严格恢复候选的站位对应。与 [`Self::locate`] 用同一套共同点分段对应，但整条车道上
    /// 对应点之间的距离都计入上限，而不只是到达点：候选离开了发射规则，沿线也须贴近来源。
    pub(super) fn locate_along(
        spatial: &SpatialEdge,
        alignment: &re::RoadEditingCurveProgram,
        offset: f64,
    ) -> Option<Self> {
        let frames = Frames::of(spatial, alignment, offset)?;
        let anchors = frames.anchors()?;
        let deviation = frames.deviation(&anchors, None)?;
        let error = deviation + frames.quantization;
        (error <= GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters()).then_some(
            Self {
                length: frames.length,
                error,
                anchors,
                knots: frames.knots,
            },
        )
    }
}

impl Frames {
    /// 两条折线按 `anchors` 对应时的距离上界。`only` 给出时只计这些来源比例处的距离，
    /// 否则计整条车道。两种情形都要求对应点沿两条折线同向前进。
    fn deviation(&self, anchors: &[[f64; 2]], only: Option<&[f64]>) -> Option<f64> {
        let mut fractions: Vec<_> = self
            .source
            .points
            .iter()
            .map(|(s, _)| *s)
            .chain(
                self.fitted
                    .points
                    .iter()
                    .map(|(s, _)| interpolate(anchors, *s, 1, 0)),
            )
            .collect();
        fractions.sort_unstable_by(f64::total_cmp);
        fractions.dedup();
        let pair = |fraction: f64| {
            (
                self.source.at(fraction),
                self.fitted.at(interpolate(anchors, fraction, 0, 1)),
            )
        };
        let mut deviation = 0.0_f64;
        let mut previous: Option<(Point, Point)> = None;
        for fraction in fractions {
            let (a, b) = pair(fraction);
            // 两折线按累计弧长同向对应。在相邻折点间差是仿射的，距离上界取在端点。
            if let Some((pa, pb)) = previous
                && (0..3).map(|i| (a[i] - pa[i]) * (b[i] - pb[i])).sum::<f64>() < 0.0
            {
                return None;
            }
            previous = Some((a, b));
            if only.is_none() {
                deviation = deviation.max(distance(a, b));
            }
        }
        for &fraction in only.unwrap_or_default() {
            let (a, b) = pair(fraction);
            deviation = deviation.max(distance(a, b));
        }
        Some(deviation)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        CompileGeometry, LUST_FRAME_ID, RegeneratedGeometry, compile_network_lfca_inner,
    };
    use super::*;
    use crate::output::geom::recovery::external::Placement;
    use crate::{
        convert::{arrival::DestinationRoad, routes::compiled::checked_revision_with_spatial},
        output::{
            geom::{Corners, repair_curve},
            model::{
                Centerline, LaneGraph, Parking, Signals, SpatialPackage, TrafficPackage, Units,
            },
        },
        sumo::net::{Crossing, PassengerAccess},
    };
    use laneflow_compiler::GeometryDirectionProfile;
    use laneflow_static_network::SpatialBuildOption;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn an_arrival_at_a_corner_the_fillet_leaves_by_more_than_50_mm_needs_a_closer_program() {
        // 两侧各 50 m、转角 15.7°。发射规则把圆弧分成 14 段，半径约 5.42 m，圆弧在折点处
        // 离来源约 51 mm：到达点正在折点上时，原程序上建立不了站位对应。
        let bend = 15.7_f64.to_radians();
        let points = [
            [0., 0., 0.],
            [50., 0., 0.],
            [50. + 50. * libm::cos(bend), 0., 50. * libm::sin(bend)],
        ];
        let source = spatial(&points);
        let native = repair_curve(&points, Corners::Rounded, None, None, None, None).unwrap();
        assert!(StationMap::locate(&source, &native.program, 0., vec![0.5]).is_none());
        // 圆弧之外的到达点不受影响。
        assert!(StationMap::locate(&source, &native.program, 0., vec![0.25, 0.75]).is_some());
        // 严格候选在折点处离来源不到 50 mm，整条车道也在 50 mm 以内。
        let pool = crate::output::geom::recovery::external::candidates_for_profile(
            &source,
            [None, None],
            GeometryDirectionProfile::Balanced2Deg,
            std::iter::once(0.5),
            Placement {
                locate: &|candidate| {
                    StationMap::locate_along(&source, &candidate.program, 0.).map(|_| Vec::new())
                },
                ..Placement::ANYWHERE
            },
        )
        .unwrap();
        assert!(!pool.candidates.is_empty());
        for candidate in &pool.candidates {
            let program = &candidate.repaired.program;
            assert!(StationMap::locate(&source, program, 0., vec![0.5]).is_some());
        }
    }

    #[test]
    fn a_candidate_is_judged_by_the_cuts_the_formal_mapping_makes() {
        // 候选在两个折点各用 8 根 102 mm 的弦相切，第一个相切点在 15.146942 m。
        let leg = |degrees: f64, meters: f64| {
            let angle = degrees.to_radians();
            [meters * libm::cos(angle), 0., meters * libm::sin(angle)]
        };
        let add = |a: Point, b: Point| [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
        let source = lane_with_two_close_corners();
        let points = &source.centerline.points;
        let (corners, end) = ([points[5], points[6]], points[7]);

        let cutback =
            0.102 / (2. * libm::sin(0.875_f64.to_radians())) * libm::tan(7_f64.to_radians());
        assert!((15.557 - cutback - 15.146_942).abs() < 1e-6);
        let mut candidate = points[..5].to_vec();
        for (corner, heading) in corners.iter().zip([0., 14.]) {
            let mut point = add(*corner, leg(heading + 180., cutback));
            candidate.push(point);
            for chord in 0..8 {
                point = add(point, leg(heading + 1.75 * (f64::from(chord) + 0.5), 0.102));
                candidate.push(point);
            }
        }
        candidate.push(end);
        let program = re::RoadEditingCurveProgram::try_new(
            re::RoadEditingPoint3::try_new(0., 0., 0.).unwrap(),
            candidate[1..]
                .iter()
                .map(|p| {
                    re::RoadEditingCurveSegment::line(
                        re::RoadEditingPoint3::try_new(p[0], p[1], p[2]).unwrap(),
                    )
                })
                .collect(),
        )
        .unwrap();
        let length: f64 = candidate.windows(2).map(|w| distance(w[0], w[1])).sum();

        // 车辆到达 15.050 m。按来源比例乘候选全长估算时，切点离第一个相切点 103.137 mm。
        let request = 15.050 / 20.;
        let estimated = 15.557 - cutback - request * length;
        assert!((estimated - 0.103_137).abs() < 1e-6, "{estimated}");
        // 正式对应以第一个相切点为共同点，切点在 15.050 m，离它只有 96.942 mm。
        let map = StationMap::locate(&source, &program, 0., vec![request]).unwrap();
        let station = map.station(request);
        assert!((station - 15.050).abs() < 1e-9, "{station}");
        assert!((15.557 - cutback - station - 0.096_942).abs() < 1e-6);
        // 候选资格按正式对应的切点判定：这个候选切出不足 100 mm 的线段，不得入选。
        assert!(!crate::output::geom::recovery::arrival::cuts_clear(
            &program,
            &[station]
        ));
        // 入选前的调整与发射规则是同一项。5° 档下它把 15.050 m 设为折点并移去相切点，
        // 调整后的程序切点合格、整条车道仍在 50 mm 内；2° 档下移去相切点后的转角不合格，
        // 不调整，这个候选不入选。
        let stations = |program: &re::RoadEditingCurveProgram| {
            let map = StationMap::locate(&source, program, 0., vec![request])?;
            Some(vec![map.station(request)])
        };
        let adjust = |profile| {
            crate::output::geom::recovery::arrival::station_knots(&program, profile, stations)
                .unwrap()
        };
        assert!(adjust(GeometryDirectionProfile::Balanced2Deg).is_none());
        let adjusted = adjust(GeometryDirectionProfile::Compact5Deg).unwrap();
        let cut = stations(&adjusted.program).unwrap();
        assert!((cut[0] - 15.050).abs() < 1e-9);
        assert!(crate::output::geom::recovery::arrival::cuts_clear(
            &adjusted.program,
            &cut
        ));
        assert!(StationMap::locate_along(&source, &adjusted.program, 0.).is_some());
        let knots = crate::output::geom::recovery::line_points(&adjusted.program).unwrap();
        assert!((knots[5][0] - 15.050).abs() < 1e-9 && knots[6][0] > 15.2);
        // 到达 14.9 m 时切点离相切点 247 mm，同一候选合格。
        let request = 14.9 / 20.;
        let map = StationMap::locate(&source, &program, 0., vec![request]).unwrap();
        assert!(crate::output::geom::recovery::arrival::cuts_clear(
            &program,
            &[map.station(request)]
        ));
    }

    /// 20 m 的车道按 0°、14°、28° 依次走 15.557、0.930、3.513 m，首段在 2、4、6、8 m
    /// 有共线点。
    fn lane_with_two_close_corners() -> SpatialEdge {
        let after = |from: Point, degrees: f64, meters: f64| {
            let angle = degrees.to_radians();
            [
                from[0] + meters * libm::cos(angle),
                0.,
                from[2] + meters * libm::sin(angle),
            ]
        };
        let first = [15.557, 0., 0.];
        let second = after(first, 14., 0.930);
        let mut points = vec![[0.; 3]];
        points.extend([2., 4., 6., 8.].map(|x| [x, 0., 0.]));
        points.extend([first, second, after(second, 28., 3.513)]);
        spatial(&points)
    }

    #[test]
    fn a_settled_candidate_is_measured_again_and_kept_only_within_the_reference_fit() {
        use crate::output::geom::recovery::{
            arrival::station_knots, line_points, quality::polyline_fit,
        };
        struct Unlimited;
        impl crate::output::geom::recovery::quality::DistanceBudget for Unlimited {
            fn charge(&mut self, _: u64) -> bool {
                true
            }
        }
        let source = lane_with_two_close_corners();
        let profile = GeometryDirectionProfile::Compact5Deg;
        // 车辆到达 `at` 米时定稿前和定稿后的候选池，以及各候选移动折点后、重新核验前的点列。
        let search = |at: f64| {
            let passes = std::cell::RefCell::default();
            let run = |settle| settled_pool(&source, at, profile, (false, settle), &passes).0;
            let (before, after) = (run(false), run(true));
            let adjusted: Vec<_> = before
                .iter()
                .map(|candidate| {
                    let moved = station_knots(&candidate.repaired.program, profile, |program| {
                        stations_at(&source, at, program)
                    });
                    let moved = moved.unwrap();
                    let moved = moved.expect("the arrival lies beside a knot of every candidate");
                    line_points(&moved.program).unwrap()
                })
                .collect();
            (before, after, adjusted)
        };
        let report = |candidate: &crate::output::geom::recovery::Candidate| {
            serde_json::to_value(&candidate.observation).unwrap()
        };
        let number = |value: &serde_json::Value| value.as_f64().unwrap();

        // 到达 15.050 m：第一个相切点由 15.146942 m 移到 15.050 m，定稿后仍合格。
        // 弧长和绝对偏差按定稿后的点列报告，构造方式和参考不变。
        let (before, after, adjusted) = search(15.050);
        let ([old], [new], [points]) = (&before[..], &after[..], &adjusted[..]) else {
            panic!("one candidate");
        };
        assert_eq!(&line_points(&new.repaired.program).unwrap(), points);
        let knot = |candidate: &crate::output::geom::recovery::Candidate| {
            line_points(&candidate.repaired.program).unwrap()[5][0]
        };
        assert!((knot(old) - 15.146_942).abs() < 1e-6);
        assert!((knot(new) - 15.050).abs() < 1e-9);
        let (was, now) = (report(old), report(new));
        assert_eq!(was["externalFillet"], now["externalFillet"]);
        assert_eq!(was["referenceFitM"], now["referenceFitM"]);
        let arc = |row: &serde_json::Value| number(&row["canonicalArcM"]);
        assert_eq!(arc(&now), new.repaired.quantized_arc_meters);
        assert!((arc(&was) - arc(&now) - 5.797e-6).abs() < 1e-9);
        let length: f64 = points.windows(2).map(|w| distance(w[0], w[1])).sum();
        assert!((number(&now["candidateLengthEstimatesM"][0]) - length).abs() < 1e-12);
        let quantized: Vec<Point> = points
            .iter()
            .map(|p| p.map(|value| f64::from(value as f32)))
            .collect();
        let reverse = |points: &[Point]| {
            polyline_fit(points, &source.centerline.points, &mut Unlimited)
                .unwrap()
                .source_to_curve_estimate_m
        };
        let absolute =
            |row: &serde_json::Value| number(&row["absoluteFitM"]["source_to_curve_estimate_m"]);
        assert_eq!(absolute(&now), reverse(&quantized));
        assert!(absolute(&was) - absolute(&now) > 0.009);

        // 到达 16.420 m：候选定稿后切点合法，但离来源比原发射策略的参考更远，移出。
        let (before, after, adjusted) = search(16.420);
        assert!(!before.is_empty() && after.is_empty());
        for (candidate, points) in before.iter().zip(&adjusted) {
            let row = report(candidate);
            let bound = |side: &str| number(&row["referenceFitM"][side]);
            assert!(
                number(&row["authoredFitM"]["curve_to_source_estimate_m"])
                    <= bound("curve_to_source_estimate_m")
            );
            let fit = polyline_fit(points, &source.centerline.points, &mut Unlimited).unwrap();
            assert!(
                fit.curve_to_source_estimate_m > bound("curve_to_source_estimate_m")
                    || fit.source_to_curve_estimate_m > bound("source_to_curve_estimate_m"),
                "{fit:?} {row}"
            );
        }
    }

    /// `at` 米在 `source` 上的弧长分数。
    fn fraction_at(source: &SpatialEdge, at: f64) -> f64 {
        let points = &source.centerline.points;
        let length: f64 = points.windows(2).map(|w| distance(w[0], w[1])).sum();
        at / length
    }

    /// 来源 `at` 米处的到达切点在 `program` 上的站位。
    fn stations_at(
        source: &SpatialEdge,
        at: f64,
        program: &re::RoadEditingCurveProgram,
    ) -> Option<Vec<f64>> {
        let request = fraction_at(source, at);
        let map = StationMap::locate(source, program, 0., vec![request])?;
        Some(vec![map.station(request)])
    }

    /// 车辆到达 `at` 米时 `source` 的恢复候选池，和这条车道的采样计数。`relaxed` 启用
    /// 500 mm 来源偏差；`settle` 为假时只核验位置资格，不按切点定稿。`passes` 收集移动
    /// 折点之后每次站位映射的点数，包括来源的点。
    fn settled_pool(
        source: &SpatialEdge,
        at: f64,
        direction: GeometryDirectionProfile,
        (relaxed, settle): (bool, bool),
        passes: &std::cell::RefCell<Vec<usize>>,
    ) -> (Vec<crate::output::geom::recovery::Candidate>, usize) {
        use crate::output::geom::recovery::external::{
            candidates_for_profile, candidates_with_shape_recovery, observe_sampling,
        };
        let points = &source.centerline.points;
        let placement = Placement {
            locate: &|curve| {
                StationMap::locate_along(source, &curve.program, 0.)?;
                let stations = stations_at(source, at, &curve.program)?;
                Some(if settle { stations } else { Vec::new() })
            },
            stations: &|program| {
                passes
                    .borrow_mut()
                    .push(program.segments().len() + 1 + points.len());
                stations_at(source, at, program)
            },
        };
        let (ends, requests) = ([None, None], std::iter::once(fraction_at(source, at)));
        let (pool, samples) = observe_sampling(|| {
            if relaxed {
                let alone = || None;
                candidates_with_shape_recovery(source, ends, direction, requests, placement, &alone)
            } else {
                candidates_for_profile(source, ends, direction, requests, placement)
            }
        });
        let pool = pool.unwrap();
        assert!(pool.stopped.is_none());
        let [(_, samples)] = samples[..] else {
            panic!("one lane");
        };
        (pool.candidates, samples)
    }

    #[test]
    fn settling_charges_every_station_mapping_to_the_lane() {
        use GeometryDirectionProfile::{Balanced2Deg, Compact5Deg};
        let source = lane_with_two_close_corners();
        let declared = source.centerline.points.len();
        let mapping =
            |points: usize| points * (16 + 8 * points.next_power_of_two().ilog2() as usize);
        // 到达站位、方向档，定稿前后的候选数，以及移动折点的候选数。
        for (at, direction, pool, moved) in [
            // 切点远离折点，不移动，直接用位置资格核验得出的站位。
            (10., Compact5Deg, [1, 1], 0),
            // 移动后重新核验，仍合格。
            (15.050, Compact5Deg, [1, 1], 1),
            // 移动后离来源比参考更远，移出。
            (16.420, Compact5Deg, [1, 0], 1),
            // 移动后的点列在 2° 档不能发射，移出，没有再次映射。
            (15.050, Balanced2Deg, [1, 0], 0),
        ] {
            let passes = std::cell::RefCell::default();
            let (before, searched) = settled_pool(&source, at, direction, (false, false), &passes);
            assert!(passes.borrow().is_empty());
            let (after, settled) = settled_pool(&source, at, direction, (false, true), &passes);
            assert_eq!([before.len(), after.len()], pool);
            let passes = passes.into_inner();
            // 移动折点后的每次映射；重新核验时的发射检查，合格的再做一次位置资格核验。
            let mut expected: usize = passes.iter().copied().map(mapping).sum();
            if moved > 0 {
                let points = passes.last().unwrap() - declared;
                expected += moved * 4 * points + after.len() * mapping(points + declared);
            }
            assert_eq!(
                settled - searched,
                expected,
                "{at} {direction:?} {passes:?}"
            );
        }
    }

    #[test]
    fn an_emptied_strict_pool_continues_with_the_500_mm_candidates() {
        const SLOTS: usize = 8;
        let direction = GeometryDirectionProfile::Compact5Deg;
        let passes = std::cell::RefCell::default();
        let relaxed = |pool: &[crate::output::geom::recovery::Candidate]| {
            pool.iter()
                .filter(|c| c.observation.source_deviation.is_some())
                .count()
        };

        // 15 m 直道之后先转 40°，1.7 m 后再转 10°。折角搜索留下两个严格候选，到达 15.050 m
        // 的切点使它们在定稿时全部移出。没有启用 500 mm 时到此为止；启用时核验同一次搜索
        // 记下的点列，连同两个严格候选共用八个名额，不重新搜索。
        let after = |from: Point, degrees: f64, meters: f64| {
            let angle = degrees.to_radians();
            [
                from[0] + meters * libm::cos(angle),
                0.,
                from[2] + meters * libm::sin(angle),
            ]
        };
        let first = [15., 0., 0.];
        let second = after(first, 40., 1.7);
        let source = spatial(&[[0.; 3], first, second, after(second, 50., 3.5)]);
        let run = |mode| settled_pool(&source, 15.050, direction, mode, &passes);
        let (strict, _) = run((true, false));
        assert_eq!((strict.len(), relaxed(&strict)), (2, 0));
        let (stopped, samples) = run((false, true));
        assert!(stopped.is_empty());
        let (retried, retried_samples) = run((true, true));
        assert_eq!((retried.len(), relaxed(&retried)), (SLOTS - 2, SLOTS - 2));
        assert!(samples < retried_samples && retried_samples < samples + samples / 10);

        // 严格候选来自相切圆弧，折角还没有搜索过：到达 16.420 m 时定稿移出全部候选，
        // 之后才搜索折角。这条车道上没有合格的 500 mm 候选。
        let source = lane_with_two_close_corners();
        let run = |at, mode| settled_pool(&source, at, direction, mode, &passes);
        let (strict, samples) = run(16.420, (false, true));
        assert!(strict.is_empty());
        let (retried, retried_samples) = run(16.420, (true, true));
        assert!(retried.is_empty() && retried_samples > 2 * samples);

        // 定稿后仍有严格候选时不补试。
        let (strict, samples) = run(15.050, (false, true));
        let (kept, kept_samples) = run(15.050, (true, true));
        assert_eq!((strict.len(), kept.len(), relaxed(&kept)), (1, 1, 0));
        assert_eq!(samples, kept_samples);
    }

    #[test]
    fn requests_outside_the_retained_interval_are_not_arrival_points() {
        // 120 m 的保留区间取自原车道的 20 m 到 140 m。到达请求按原车道的绝对站位给出。
        let requests: BTreeMap<u32, Vec<String>> =
            [10_000, 20_000, 25_151, 68_787, 139_000, 140_000]
                .into_iter()
                .map(|mm| (mm, Vec::new()))
                .collect();
        // 10 m 已被裁去；20 m 是保留段的起点，那里是接缝，不再切一次；140 m 是末端。
        // 其余三个按保留段内的位置换算：68.787 m 是保留段的 48.787 m。
        assert_eq!(
            arrival_fractions(&requests, [20., 140.]),
            [25.151, 68.787, 139.].map(|station| (station - 20.) / 120.)
        );
        // 不裁剪时起点的请求仍然排除末端。
        assert_eq!(
            arrival_fractions(&requests, [0., 140.]).len(),
            requests.len() - 1
        );
    }

    fn spatial(points: &[[f64; 3]]) -> SpatialEdge {
        SpatialEdge {
            traffic_edge_id: "sumo:A_0".to_owned(),
            centerline: Centerline {
                points: points.to_vec(),
            },
            source_end_before_weld: None,
        }
    }

    #[test]
    fn a_rounded_corner_only_affects_arrivals_inside_its_arc() {
        // 直行 60 m 后转 90°，再走 40 m。折点倒圆后车道比来源折线短约 2 m。
        let points = [[0.0, 0.0, 0.0], [60.0, 0.0, 0.0], [60.0, 0.0, 40.0]];
        let source = spatial(&points);
        let program = repair_curve(&points, Corners::Rounded, None, None, None, None)
            .unwrap()
            .program;
        // 整条车道按同一比例对应时，直线部分也沿车道错开，超过 50 mm。
        assert!(StationMap::measure(&source, &program, 0.0).is_none());

        // 直线部分的到达点对应到同一物理点。
        let map = StationMap::locate(&source, &program, 0.0, vec![0.3, 0.8]).unwrap();
        assert!(map.error < 0.001, "{}", map.error);
        let fitted = Frames::of(&source, &program, 0.0).unwrap().fitted;
        let at = |fraction: f64| fitted.at(map.fraction(fraction));
        assert!(distance(at(0.3), [30.0, 0.0, 0.0]) < 1e-9);
        assert!(distance(at(0.8), [60.0, 0.0, 20.0]) < 1e-9);

        // 折点处的到达点落在圆弧范围内，离来源折线约 2 m。
        assert!(StationMap::locate(&source, &program, 0.0, vec![0.3, 0.6]).is_none());
        // 没有到达请求时，折点不影响这条车道。
        assert!(StationMap::locate(&source, &program, 0.0, Vec::new()).is_some());
    }

    #[test]
    fn a_station_within_a_micrometre_of_a_knot_takes_the_knot_station() {
        // 共线的来源折点原样保留为折点，站位 5 m。
        let points = [[0.0, 0.0, 0.0], [3.0, 0.0, 4.0], [6.0, 0.0, 8.0]];
        let program = repair_curve(&points, Corners::Rounded, None, None, None, None)
            .unwrap()
            .program;
        let map = StationMap::locate(&spatial(&points), &program, 0.0, Vec::new()).unwrap();
        assert_eq!(map.knots, [0.0, 5.0, 10.0]);
        assert_eq!(map.snap(5.000_000_4), 5.0);
        assert_eq!(map.snap(4.999_999_6), 5.0);
        assert_eq!(map.snap(5.000_01), 5.000_01);
        assert_eq!(map.snap(2.5), 2.5);
    }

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
        let program = |points: &[[f64; 3]]| {
            repair_curve(points, Corners::Rounded, None, None, None, None).unwrap()
        };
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
                        arrivals_selected: false,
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
