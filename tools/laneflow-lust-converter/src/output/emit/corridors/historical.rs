//! 在经过来源核验的历史直道上，单独保留路口两侧的原始端点和切向。
use super::{EdgeGeometry, Group, LaneCuts, LaneEdge, Straight, edge_key, geom, re};
use crate::{
    Result,
    convert::arrival::Arrivals,
    output::{
        emit::{add_single_lane, arrival::StationMap},
        model::SpatialEdge,
    },
};

pub(in crate::output::emit) struct Clip {
    middle: re::RoadEditingCurveProgram,
    lanes: Vec<Parts>,
}

struct Parts {
    caps: [re::RoadEditingCurveProgram; 2],
    source_ends_m: [f64; 4],
    lengths_m: [f64; 3],
    error_m: f64,
}

impl Clip {
    /// 只收录直弦及其两个有界接头。任何一侧失证就沿用独立车道及其原机动。
    pub(super) fn fit(
        line: &Straight,
        lanes: &[&LaneEdge],
        inputs: EdgeGeometry<'_>,
        arrivals: &Arrivals,
        gap: f64,
    ) -> Option<Self> {
        let EdgeGeometry { curves, clamps, .. } = inputs;
        let source_at = |lane, s| {
            let [from, to] = inputs.source_interval(lane);
            from + s / line.length * (to - from)
        };
        let [dx, dz] = line.heading;
        let at = |s: f64, t: f64| {
            [
                line.origin[0] + dx * s - dz * t,
                line.origin[1],
                line.origin[2] + dz * s + dx * t,
            ]
        };
        // 外端预留 5 m 修复空间。避免让物理分段与已选人口终点进入同一条最短弦。
        let choose = |near_start: bool| {
            (0..=20)
                .map(|n| {
                    if near_start {
                        5. + f64::from(n) * 0.25
                    } else {
                        (line.length - 5.).floor() - f64::from(n) * 0.25
                    }
                })
                .find(|s| {
                    lanes.iter().all(|l| {
                        l.road
                            .as_ref()
                            .and_then(|r| arrivals.roads.get(r))
                            .is_none_or(|r| {
                                let source_mm = source_at(l, *s) * 1000.;
                                let half_width =
                                    2. * f64::from(
                                        laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS,
                                    ) * 1000.;
                                r.vehicles_at
                                    .range(
                                        (source_mm - half_width).max(0.) as u32
                                            ..=(source_mm + half_width).ceil() as u32,
                                    )
                                    .next()
                                    .is_none()
                            })
                    })
                })
        };
        let [lo, hi] = [choose(true)?, choose(false)?];
        if hi - lo <= f64::from(laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS) {
            return None;
        }
        let inner = [at(lo, 0.), at(hi, 0.)];
        let middle = geom::repair_curve(&inner, None, None, None, None)
            .ok()?
            .program;
        let mut parts = Vec::new();
        let mut offset = 0.;
        for (i, lane) in lanes.iter().enumerate() {
            if i > 0 {
                offset += (lanes[i - 1].width + lane.width) * 0.5 + gap;
            }
            let spatial = *curves.get(lane.id.as_str())?;
            if spatial.source_end_before_weld.is_some() {
                return None;
            }
            let raw = &spatial.centerline.points;
            let (first, last) = (*raw.first()?, *raw.last()?);
            let raw_at = |s: f64| {
                std::array::from_fn(|k| first[k] + (last[k] - first[k]) * (s / line.length))
            };
            let section = |points: [[f64; 3]; 2]| SpatialEdge {
                traffic_edge_id: lane.id.clone(),
                centerline: crate::output::model::Centerline {
                    points: points.to_vec(),
                },
                source_end_before_weld: None,
            };
            let mid_map = StationMap::measure(&section([raw_at(lo), raw_at(hi)]), &middle, offset)?;
            let [from, to] = inputs.source_interval(lane);
            let source_ends_m = [from, source_at(lane, lo), source_at(lane, hi), to];
            let cap = |start: bool| {
                let [a, b, c, d] = source_ends_m;
                let limits = if start { [a, b] } else { [c, d] };
                let (s, e) = if start { (0., lo) } else { (hi, line.length) };
                let points = if start {
                    [first, at(e, offset)]
                } else {
                    [at(s, offset), last]
                };
                // 两条端弦保留各自的来源钳制，过渡仅落在外段。逐折点验证整个线性位置包络。
                let raw = section([raw_at(s), raw_at(e)]);
                let original = [0.35, 0.7, 1.4]
                    .into_iter()
                    .filter(|v| *v < e - s)
                    .find_map(|reach| {
                        let near = if start {
                            raw_at(s + reach)
                        } else {
                            raw_at(e - reach)
                        };
                        let fit = geom::repair_curve(
                            &[points[0], near, points[1]],
                            if start {
                                clamps.at_start(&lane.id)
                            } else {
                                Some([dx, 0., dz])
                            },
                            if start {
                                Some([dx, 0., dz])
                            } else {
                                clamps.at_finish(&lane.id)
                            },
                            if start {
                                clamps.source_at_start(&lane.id)
                            } else {
                                None
                            },
                            if start {
                                None
                            } else {
                                clamps.source_at_finish(&lane.id)
                            },
                        )
                        .ok()?;
                        let map = StationMap::measure(&raw, &fit.program, 0.)?;
                        (map.error
                            <= f64::from(
                                laneflow_static_contract::SPATIAL_JOIN_POSITION_TOLERANCE_METERS,
                            ))
                        .then_some((fit.program, map))
                    })?;
                let adjusted = adjust_cap(&original.0, &raw, lane, arrivals, limits, start);
                Some(adjusted.unwrap_or(original))
            };
            let (entry, entrance) = cap(true)?;
            let (exit, departure) = cap(false)?;
            if mid_map.error
                > f64::from(laneflow_static_contract::SPATIAL_JOIN_POSITION_TOLERANCE_METERS)
            {
                return None;
            }
            parts.push(Parts {
                caps: [entry, exit],
                source_ends_m,
                lengths_m: [entrance.length, mid_map.length, departure.length],
                error_m: mid_map.error.max(entrance.error).max(departure.error),
            });
        }
        Some(Self {
            middle,
            lanes: parts,
        })
    }

    pub(super) fn emit(
        &self,
        builder: &mut re::RoadEditingSourceModuleBuilder<'_>,
        frame: &re::CanonicalFrameReference,
        group: &Group<'_>,
        cuts: &mut LaneCuts,
        arrivals: &Arrivals,
    ) -> Result<()> {
        let mid_key = super::super::arrival::layout_key(&group.lanes[0].id, 1);
        for (lane, parts) in group.lanes.iter().zip(&self.lanes) {
            let [_, from, to, _] = parts.source_ends_m;
            cuts.record_handoff_domain(&lane.id, [from, to]);
            cuts.map_layout(
                arrivals,
                lane,
                &mid_key,
                parts.source_ends_m,
                parts.lengths_m,
                parts.error_m,
            )?;
            let entry = super::super::arrival::layout_key(&lane.id, 0);
            add_single_lane(builder, frame, parts.caps[0].clone(), &entry, lane, cuts, 0)?;
            add_single_lane(
                builder,
                frame,
                parts.caps[1].clone(),
                &edge_key(&lane.id),
                lane,
                cuts,
                2,
            )?;
        }
        super::add_corridor(
            builder,
            frame,
            self.middle.clone(),
            group,
            cuts,
            &mid_key,
            1,
        )
    }
}

/// 只在已成立的共享布局内修复外端短弦。失证时保留原布局及其编译诊断。
fn adjust_cap(
    program: &re::RoadEditingCurveProgram,
    raw: &SpatialEdge,
    lane: &LaneEdge,
    arrivals: &Arrivals,
    [lo, hi]: [f64; 2],
    start: bool,
) -> Option<(re::RoadEditingCurveProgram, StationMap)> {
    let requests = arrivals.roads.get(lane.road.as_ref()?)?;
    let mut stations = requests
        .vehicles_at
        .range((lo * 1000.).floor() as u32..=(hi * 1000.).ceil() as u32)
        .map(|(&p, _)| f64::from(p) / 1000.)
        .filter(|&s| s > lo && s < hi);
    // 其他到达点也依赖接头全长。当前仅处理此接头内恰好一个切点的情形。
    let fraction = (stations.next()? - lo) / (hi - lo);
    if stations.next().is_some() {
        return None;
    }
    let next = geom::recovery::align_cap(program, fraction, start)?;
    let map = StationMap::measure(raw, &next, 0.)?;
    (map.error <= f64::from(laneflow_static_contract::SPATIAL_JOIN_POSITION_TOLERANCE_METERS))
        .then_some((next, map))
}
