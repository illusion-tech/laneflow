//! 把制品读回，交给上一层的两项度量。
//!
//! 来源组核查和正式转换都从这里取结果：先由 [`read_back`] 量出每条外部车道的偏离和
//! 每一对车道的路幅间隙，再由 [`LaneRows::reject_new_overlaps`] 拒绝新增的路幅重叠。

use std::collections::{BTreeMap, HashMap};

use laneflow_static_network::SharedNetworkRevision;

use super::Point;
use crate::{
    CheckFault, Result,
    convert::routes::compiled::edge_ordinal_by_key,
    output::emit::{
        LaneCuts, SUMO_LANE_WIDTH_METERS, edge_key, junction_regeneration::JunctionSplice,
    },
    sumo::{SumoLane, SumoNetwork},
};

/// 路幅重叠不超过这个深度（米）不计为新增重叠，留给规范坐标的量化。路口内既有接触
/// 的最深处加深和沿车道外扩用同一数值。
pub(crate) const OVERLAP_TOLERANCE_METERS: f64 = 0.010;

/// 一对车道的路幅间隙，单位米。负值是重叠。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LaneGap {
    pub(crate) lanes: [String; 2],
    /// 来源路幅恰好相接时为 0，见 [`source_width_gap`]。
    pub(crate) source_m: f64,
    pub(crate) published_m: f64,
}

impl LaneGap {
    /// 来源里路幅分离或恰好相接、发布后路幅重叠超过容差。按量得的米数判定；报告里的
    /// 整数毫米只用于展示，不参与判定。
    pub(crate) fn is_new_overlap(&self) -> bool {
        self.source_m >= 0.0 && self.published_m < -OVERLAP_TOLERANCE_METERS
    }

    /// 来源路幅间隙的毫米数，向下取整。
    pub(crate) fn source_gap_mm(&self) -> u32 {
        millimetres_floor(self.source_m)
    }

    /// 发布路幅重叠深度的毫米数，向上取整：判为新增重叠的一对，展示值总大于容差。
    pub(crate) fn published_overlap_mm(&self) -> u32 {
        let depth = -self.published_m * 1_000.0;
        if depth.is_finite() {
            depth.ceil().clamp(0.0, f64::from(u32::MAX)) as u32
        } else {
            0
        }
    }
}

/// 两组折线的路幅间隙：中心线的最小距离减去两条车道各半个路幅。
fn width_gap(a: &[Vec<Point>], b: &[Vec<Point>], reach: f64) -> f64 {
    super::min_distance(a, b) - reach
}

/// 来源折线的路幅间隙。在舍入误差之内的间隙记为 0，即路幅恰好相接。
///
/// 来源坐标是十进制数，换成 f64 时各舍入一次，量距离时再舍入若干次。路幅恰好相接的
/// 两条车道因此会量出正负不定的极小间隙，而且随路网在坐标系里的位置变化。误差的上界
/// 与坐标的量级成正比：各次舍入合计不超过 64 个机器精度，坐标为 10 km 时约 0.14 nm。
fn source_width_gap(a: &[Point], b: &[Point], reach: f64) -> f64 {
    let gap = width_gap(&[a.to_vec()], &[b.to_vec()], reach);
    let scale = a
        .iter()
        .chain(b)
        .flatten()
        .fold(reach, |scale, value| scale.max(value.abs()));
    if gap.abs() <= 64.0 * f64::EPSILON * scale {
        0.0
    } else {
        gap
    }
}

/// 一个来源组里读回的车道校验数据，合并前的原始行。
#[derive(Debug, Default)]
pub(crate) struct LaneRows {
    pub(crate) deviations_mm: Vec<(String, u32)>,
    pub(crate) unresolved: Vec<String>,
    pub(crate) gaps: Vec<LaneGap>,
}

impl LaneRows {
    /// 有新增路幅重叠时拒绝，报出重叠最深的一对。
    ///
    /// # Errors
    /// 任一对车道在来源里路幅分离或恰好相接、发布后重叠超过 [`OVERLAP_TOLERANCE_METERS`]
    /// 时返回 [`CheckFault::LaneOverlapNew`]。
    pub(crate) fn reject_new_overlaps(&self) -> Result<()> {
        let new: Vec<_> = self
            .gaps
            .iter()
            .filter(|gap| gap.is_new_overlap())
            .collect();
        let Some(deepest) = new
            .iter()
            .min_by(|a, b| a.published_m.total_cmp(&b.published_m))
        else {
            return Ok(());
        };
        Err(CheckFault::LaneOverlapNew.at(
            &deepest.lanes,
            format!(
                "{:?} / {:?}: road widths overlap by {} mm in the published geometry and were {} mm apart in the source; {} lane pair(s) newly overlap",
                deepest.lanes[0],
                deepest.lanes[1],
                deepest.published_overlap_mm(),
                deepest.source_gap_mm(),
                new.len(),
            ),
        ))
    }
}

/// 把来源组里每条外部车道的发布片段从制品读回，量它离来源的偏离，并核对
/// 同一道路的相邻车道和对向道路的内侧车道之间的路幅间隙。
pub(crate) fn read_back(
    network: &SumoNetwork,
    revision: &SharedNetworkRevision,
    cuts: &LaneCuts,
    splice: Option<&JunctionSplice>,
) -> Result<LaneRows> {
    let origin = network.location.canonical_origin()?;
    let geometry = revision.spatial().and_then(|spatial| spatial.lane_pose());
    let published_edge = |key: &str| -> Option<Vec<Point>> {
        let points = geometry?
            .lane_geometry(edge_ordinal_by_key(revision, key)?)?
            .points();
        Some(
            points
                .iter()
                .map(|point| [f64::from(point.x), f64::from(point.z)])
                .collect(),
        )
    };
    // 一条来源车道的发布片段：到达站位切出的各段，以及路口重新生成后保留的各段。
    let mut retained: HashMap<&str, Vec<&str>> = HashMap::new();
    for (fragment, part) in splice.iter().flat_map(|splice| &splice.source_parts) {
        retained
            .entry(part.lane.as_str())
            .or_default()
            .push(fragment.as_str());
    }
    let fragments = |lane_id: &str| -> Vec<Vec<Point>> {
        let mut holders = vec![lane_id];
        holders.extend(retained.get(lane_id).into_iter().flatten().copied());
        let mut keys: Vec<String> = Vec::new();
        for holder in holders {
            keys.extend(cuts.lane(holder).iter().map(|cut| cut.key.clone()));
            keys.push(edge_key(holder));
        }
        keys.sort();
        keys.dedup();
        keys.iter().filter_map(|key| published_edge(key)).collect()
    };

    struct Checked<'a> {
        lane: &'a SumoLane,
        source: Vec<Point>,
        published: Vec<Vec<Point>>,
        width_m: f64,
    }
    let mut rows = LaneRows::default();
    let mut checked: Vec<Checked<'_>> = Vec::new();
    for lane in network.lanes.iter().filter(|lane| !lane.function_internal) {
        let id = lane.laneflow_id();
        let published = fragments(&id);
        if published.is_empty() {
            rows.unresolved.push(id);
            continue;
        }
        let source = lane
            .shape
            .iter()
            .map(|&point| {
                network
                    .location
                    .canonical_point(origin, point)
                    .map(|[x, _, z]| [x, z])
            })
            .collect::<Result<Vec<Point>>>()?;
        let deviation = super::lateral_deviation(&published, &source);
        rows.deviations_mm.push((id, millimetres(deviation)));
        checked.push(Checked {
            lane,
            source,
            published,
            width_m: lane
                .width
                .map(|width| width.to_f64())
                .transpose()?
                .unwrap_or(SUMO_LANE_WIDTH_METERS),
        });
    }

    let ends: HashMap<&str, (Option<&str>, Option<&str>)> = network
        .edges
        .iter()
        .map(|edge| {
            (
                edge.id.as_str(),
                (
                    edge.from_junction_id.as_deref(),
                    edge.to_junction_id.as_deref(),
                ),
            )
        })
        .collect();
    let mut by_road: BTreeMap<&str, Vec<&Checked<'_>>> = BTreeMap::new();
    for row in &checked {
        by_road
            .entry(row.lane.edge_id.as_str())
            .or_default()
            .push(row);
    }
    for lanes in by_road.values_mut() {
        lanes.sort_by_key(|row| row.lane.index);
    }
    let mut pairs: Vec<[&Checked<'_>; 2]> = Vec::new();
    for (road, lanes) in &by_road {
        pairs.extend(
            lanes
                .windows(2)
                .filter(|pair| pair[0].lane.index + 1 == pair[1].lane.index)
                .map(|pair| [pair[0], pair[1]]),
        );
        // 对向道路只取一次，并且只比较两侧最内侧的车道。
        let Some(&(Some(from), Some(to))) = ends.get(road) else {
            continue;
        };
        for (other, opposite) in &by_road {
            if road < other
                && ends.get(other) == Some(&(Some(to), Some(from)))
                && let (Some(a), Some(b)) = (lanes.last(), opposite.last())
            {
                pairs.push([a, b]);
            }
        }
    }
    for [a, b] in pairs {
        let reach = (a.width_m + b.width_m) * 0.5;
        let mut lanes = [a.lane.laneflow_id(), b.lane.laneflow_id()];
        lanes.sort();
        rows.gaps.push(LaneGap {
            lanes,
            source_m: source_width_gap(&a.source, &b.source, reach),
            published_m: width_gap(&a.published, &b.published, reach),
        });
    }
    Ok(rows)
}

fn millimetres(metres: f64) -> u32 {
    // 偏离量非负；无法计算时记为最大值，使它出现在报告里。
    if metres.is_finite() {
        (metres * 1_000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32
    } else {
        u32::MAX
    }
}

fn millimetres_floor(metres: f64) -> u32 {
    if metres.is_finite() {
        (metres * 1_000.0).floor().clamp(0.0, f64::from(u32::MAX)) as u32
    } else {
        u32::MAX
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RejectionCode;

    fn rows(gaps: &[(f64, f64)]) -> LaneRows {
        LaneRows {
            gaps: gaps
                .iter()
                .enumerate()
                .map(|(i, &(source_m, published_m))| LaneGap {
                    lanes: [format!("sumo:a{i}_0"), format!("sumo:b{i}_0")],
                    source_m,
                    published_m,
                })
                .collect(),
            ..LaneRows::default()
        }
    }

    #[test]
    fn overlap_within_the_tolerance_or_already_in_the_source_is_accepted() {
        // 恰在容差上、来源里本来就重叠、发布后更宽，三种都不算新增。
        assert!(
            rows(&[(0.0, -0.010), (-0.001, -0.5), (0.2, 0.15)])
                .reject_new_overlaps()
                .is_ok()
        );
        assert!(LaneRows::default().reject_new_overlaps().is_ok());
    }

    /// 两条 3.20 m 宽的直车道，来源里路幅相距 9.751 mm。发布时把第一条的末点横移。
    fn gap_after_moving_the_end(end_y: f64) -> LaneGap {
        let quantized = |[x, y]: Point| [f64::from(x as f32), f64::from(y as f32)];
        let first = vec![[0.0, 0.0], [10.20, 0.80]];
        let second = vec![[-0.25, 3.20], [9.95, 4.00]];
        let published = [vec![first[0], [10.20, end_y]], second.clone()]
            .map(|line| vec![line.into_iter().map(quantized).collect::<Vec<_>>()]);
        LaneGap {
            lanes: ["sumo:a_0".to_owned(), "sumo:b_0".to_owned()],
            source_m: source_width_gap(&first, &second, 3.20),
            published_m: width_gap(&published[0], &published[1], 3.20),
        }
    }

    #[test]
    fn the_tolerance_is_judged_on_the_measured_gap_not_on_whole_millimetres() {
        // 重叠 10.188 mm：四舍五入成 10 mm 后不超过容差，按量得的米数则超过。
        let over = gap_after_moving_the_end(0.82);
        assert!((over.source_m * 1_000.0 - 9.751).abs() < 0.001, "{over:?}");
        assert!(
            (over.published_m * 1_000.0 + 10.188).abs() < 0.001,
            "{over:?}"
        );
        assert!(over.is_new_overlap());
        assert_eq!((over.source_gap_mm(), over.published_overlap_mm()), (9, 11));
        // 重叠 9.690 mm：仍在容差内。
        let within = gap_after_moving_the_end(0.8195);
        assert!(
            (within.published_m * 1_000.0 + 9.690).abs() < 0.001,
            "{within:?}"
        );
        assert!(!within.is_new_overlap());
        // 来源里已经重叠 0.4 mm：四舍五入成 0 会被当成来源分离。
        assert!(!rows(&[(-0.0004, -0.5)]).gaps[0].is_new_overlap());
    }

    #[test]
    fn a_source_gap_within_the_rounding_of_its_coordinates_counts_as_touching() {
        // 两条车道的中心线恰好相距一个路幅。直接相减时，结果随坐标位置为零、为正或为负。
        let gap = |north: f64, spacing: f64| {
            let line = |z: f64| vec![[0.0, z], [50.0, z]];
            source_width_gap(&line(north), &line(north + spacing), 3.20)
        };
        let lines = [20.0, 23.2].map(|z| vec![vec![[0.0, z], [50.0, z]]]);
        assert!(width_gap(&lines[0], &lines[1], 3.20) < 0.0);
        for north in [0.0, 20.0, 6_789.13, -13_500.07] {
            assert_eq!(gap(north, 3.20), 0.0, "{north}");
        }
        // 实际的重叠和间隙不受影响，哪怕只有 1 微米。
        for north in [20.0, -13_500.07] {
            assert!((gap(north, 3.199_999) + 1e-6).abs() < 1e-10, "{north}");
            assert!((gap(north, 3.200_001) - 1e-6).abs() < 1e-10, "{north}");
            assert!((gap(north, 3.1996) + 4e-4).abs() < 1e-10, "{north}");
        }
    }

    #[test]
    fn a_new_overlap_is_rejected_with_its_own_code_and_the_deepest_pair() {
        let error = rows(&[(0.2, -0.011), (0.0, -0.428), (0.3, 0.005)])
            .reject_new_overlaps()
            .unwrap_err();
        let (code, subjects) = error.rejection();
        assert_eq!(code, RejectionCode::LaneNewOverlap);
        assert_eq!(code.stable_name(), "LF-LUST-LANE-NEW-OVERLAP");
        assert_eq!(subjects, ["sumo:a1_0", "sumo:b1_0"]);
        let text = error.to_string();
        assert!(
            text.contains("overlap by 428 mm") && text.contains("2 lane pair(s)"),
            "{text}"
        );
    }
}
