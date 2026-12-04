//! 源车道纵向坐标到本次实际发射的折线和 LFRE 切点。

use super::{edge_key, edge_ref, re};
use crate::{
    Result,
    convert::{
        arrival::{Arrivals, cut_key},
        routes::compiled::invalid,
    },
    output::model::{LaneEdge, SpatialEdge},
    sumo::SUMO_ID_PREFIX,
};
use laneflow_compiler::{
    DiagnosticBundle, GeometryAccuracyProfile, RoadEditingOwner, RoadEditingSubject,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(PartialEq)]
pub(crate) struct Cut {
    pub position_mm: u32,
    pub key: String,
    pub(super) station_m: f64,
    part: usize,
    pub is_arrival: bool,
}

#[derive(Default)]
pub(crate) struct LaneCuts(BTreeMap<String, CutLane>);

struct CutLane {
    alignment: String,
    error_m: f64,
    cuts: Vec<Cut>,
}

impl LaneCuts {
    pub(super) fn mapped_arrivals(&self) -> impl Iterator<Item = (&str, &[Cut])> {
        self.0
            .iter()
            .filter(|(_, r)| r.cuts.iter().any(|c| c.is_arrival))
            .map(|(id, r)| (id.as_str(), r.cuts.as_slice()))
    }
    pub fn lane(&self, lane_id: &str) -> &[Cut] {
        self.0
            .get(lane_id)
            .map(|row| row.cuts.as_slice())
            .unwrap_or_default()
    }

    pub(super) fn count(&self) -> u64 {
        self.0.values().map(|row| row.cuts.len() as u64).sum()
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
                        return Err(invalid(format!(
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
        self.0.insert(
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
        self.insert_cuts(&road.vehicles_at, lane, alignment_key, mapping)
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
        let fitted = super::geom::recovery::line_points(alignment)
            .ok_or_else(|| invalid(format!("{key}: expected an independent polyline")))?;
        let proof = source_shape::measure(&source, &fitted, &anchors)
            .map_err(|why| invalid(format!("{key}: {why}")))?;
        let pad = fitted
            .iter()
            .map(|p| distance(*p, [0.; 3]))
            .fold(0.0_f64, f64::max)
            * f64::from(f32::EPSILON)
            + 0.0005;
        let error = proof.anchor_upper_m + pad;
        if proof.upper_m + pad > source_shape::MAX_DEVIATION_M || error > source_shape::MAX_ANCHOR_M
        {
            return Err(invalid(format!(
                "{key}: source or arrival position exceeds its bound"
            )));
        }
        let length = fitted.windows(2).map(|w| distance(w[0], w[1])).sum();
        // 两个锚点的误差和至多 100 mm。取两倍最大锚点误差不改变严格 >100 mm 的判定。
        self.insert_cuts(&road.vehicles_at, lane, key, StationMap { length, error })
    }

    fn insert_cuts(
        &mut self,
        requests: &BTreeMap<u32, Vec<String>>,
        lane: &LaneEdge,
        alignment_key: &str,
        mapping: StationMap,
    ) -> Result<()> {
        let raw = lane
            .id
            .strip_prefix(SUMO_ID_PREFIX)
            .expect("SUMO lane identity");
        let mut cuts = Vec::new();
        for (&p, vehicles) in requests {
            let source_m = f64::from(p) / 1_000.0;
            if source_m >= lane.length {
                continue;
            }
            // 同一来源距离按候选车道自己的声明长度映射。
            let station_m = source_m / lane.length * mapping.length;
            let previous = cuts.last().map_or(0.0, |c: &Cut| c.station_m);
            let gap = (station_m - previous).min(mapping.length - station_m);
            if gap <= 2.0 * mapping.error
                || gap <= f64::from(laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS)
            {
                let previous = cuts
                    .last()
                    .map(|c| (c.position_mm, &requests[&c.position_mm]));
                return Err(invalid(format!(
                    "incompatible arrival cuts on {raw:?}: {previous:?}, {p} mm {vehicles:?}; station {station_m} m, gap {gap} m, mapping error {} m",
                    mapping.error
                )));
            }
            let key = cut_key(raw, p);
            edge_ref(&key).map_err(|err| {
                invalid(format!(
                    "invalid arrival key for lane {raw:?}, {p} mm, vehicles {vehicles:?}: {err}"
                ))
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
            self.0.insert(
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
            let Some(mapped) = self.0.get(&lane.id) else {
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
