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

/// 路幅重叠不超过这个深度不计为新增重叠，留给规范坐标的量化。
pub(crate) const OVERLAP_TOLERANCE_MM: i64 = 10;

/// 来源里路幅分离、发布后路幅重叠超过容差的一对车道。间隙单位毫米，负值是重叠。
pub(crate) fn is_new_overlap(source_gap_mm: i64, published_gap_mm: i64) -> bool {
    source_gap_mm >= 0 && published_gap_mm < -OVERLAP_TOLERANCE_MM
}

/// 一个来源组里读回的车道校验数据，合并前的原始行。
#[derive(Debug, Default)]
pub(crate) struct LaneRows {
    pub(crate) deviations_mm: Vec<(String, u32)>,
    pub(crate) unresolved: Vec<String>,
    /// 车道对、来源路幅间隙、发布路幅间隙，单位毫米。负值是重叠。
    pub(crate) gaps_mm: Vec<([String; 2], i64, i64)>,
}

impl LaneRows {
    /// 有新增路幅重叠时拒绝，报出重叠最深的一对。
    ///
    /// # Errors
    /// 任一对车道在来源里路幅分离、发布后重叠超过 [`OVERLAP_TOLERANCE_MM`] 时返回
    /// [`CheckFault::LaneOverlapNew`]。
    pub(crate) fn reject_new_overlaps(&self) -> Result<()> {
        let new: Vec<_> = self
            .gaps_mm
            .iter()
            .filter(|(_, source, published)| is_new_overlap(*source, *published))
            .collect();
        let Some((lanes, source, published)) =
            new.iter().min_by_key(|(_, _, published)| *published)
        else {
            return Ok(());
        };
        Err(CheckFault::LaneOverlapNew.at(
            lanes,
            format!(
                "{:?} / {:?}: road widths overlap by {} mm in the published geometry and were {source} mm apart in the source; {} lane pair(s) newly overlap",
                lanes[0],
                lanes[1],
                -published,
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
        let source_gap = super::min_distance(
            std::slice::from_ref(&a.source),
            std::slice::from_ref(&b.source),
        ) - reach;
        let published_gap = super::min_distance(&a.published, &b.published) - reach;
        let mut lanes = [a.lane.laneflow_id(), b.lane.laneflow_id()];
        lanes.sort();
        rows.gaps_mm.push((
            lanes,
            signed_millimetres(source_gap),
            signed_millimetres(published_gap),
        ));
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

fn signed_millimetres(metres: f64) -> i64 {
    if metres.is_finite() {
        (metres * 1_000.0).round() as i64
    } else {
        i64::MAX
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RejectionCode;

    fn rows(gaps: &[(i64, i64)]) -> LaneRows {
        LaneRows {
            gaps_mm: gaps
                .iter()
                .enumerate()
                .map(|(i, &(source, published))| {
                    (
                        [format!("sumo:a{i}_0"), format!("sumo:b{i}_0")],
                        source,
                        published,
                    )
                })
                .collect(),
            ..LaneRows::default()
        }
    }

    #[test]
    fn overlap_within_the_tolerance_or_already_in_the_source_is_accepted() {
        // 恰在容差上、来源里本来就重叠、发布后更宽，三种都不算新增。
        assert!(
            rows(&[(0, -10), (-1, -500), (200, 150)])
                .reject_new_overlaps()
                .is_ok()
        );
        assert!(LaneRows::default().reject_new_overlaps().is_ok());
    }

    #[test]
    fn a_new_overlap_is_rejected_with_its_own_code_and_the_deepest_pair() {
        let error = rows(&[(200, -11), (0, -428), (300, 5)])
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
