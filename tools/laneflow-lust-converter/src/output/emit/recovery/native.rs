//! 显式档中，只有实际发布几何能证明原生独立外边超差，才可以替换它。
//! 默认档和已经由独立严格分量选中的恢复程序不因预筛改选。
use super::*;
use crate::{
    convert::routes::compiled::checked_revision_with_spatial,
    output::{report::NativeRejection, source_shape},
};
use laneflow_static_network::{SharedNetworkRevision, SpatialBuildOption};

pub(in crate::output::emit) struct Native<'a> {
    independent: HashSet<&'a str>,
    rejected: BTreeMap<&'a str, NativeRejection>,
}

impl<'a> Native<'a> {
    pub(in crate::output::emit) fn rejection(&self, id: &str) -> Option<&NativeRejection> {
        self.rejected.get(id)
    }

    pub(in crate::output::emit) fn discover(
        geometry: EdgeGeometry<'a>,
        internal: &HashSet<String>,
        arrivals: &Arrivals,
    ) -> Result<Option<Self>> {
        if !geometry.enable_shape || geometry.direction != GeometryDirectionProfile::Compact5Deg {
            return Ok(None);
        }
        let traffic = geometry.full_traffic;
        let groups = corridors::parallel_groups(
            &traffic.lane_graph.edges,
            geometry.curves,
            geometry.clamps,
            geometry.pinned_layout,
            arrivals,
        )?;
        let shared_roads: HashSet<_> = traffic
            .lane_graph
            .edges
            .iter()
            .filter(|e| groups.contains_key(e.id.as_str()))
            .filter_map(|e| e.road.as_deref())
            .collect();
        let mut native = Self {
            independent: HashSet::new(),
            rejected: BTreeMap::new(),
        };
        for lane in &traffic.lane_graph.edges {
            let id = lane.id.as_str();
            if internal.contains(id)
                || lane
                    .road
                    .as_deref()
                    .is_none_or(|r| shared_roads.contains(r))
            {
                continue;
            }
            let Ok(original) = geometry.repair(id) else {
                continue;
            };
            native.independent.insert(id);
            let spatial = geometry.curves[id];
            // 预筛仅省去原生对照编译。最终同件读回仍逐条核对，实际切点
            // 或量化若使漏筛项超限，必须拒绝发布。
            let mut source = spatial.centerline.points.clone();
            if let Some(end) = spatial.source_end_before_weld {
                *source
                    .last_mut()
                    .ok_or_else(|| mismatch(id, "empty native source"))? = end;
            }
            source.dedup();
            if let Some(mut points) = geom::recovery::line_points(&original.program) {
                for point in &mut points {
                    *point = point.map(|v| f64::from(v as f32));
                }
                if source_shape::native_distance(&source, &points)
                    .is_ok_and(|(d, _)| d.upper_m <= source_shape::MAX_DEVIATION_M)
                {
                    continue;
                }
            }
            // 使用全网端向、车型和到达请求，按原生程序实际可发布的片段拼回。
            // 原生可能未能映射请求。替换项仍须逐个核对真实到达点。
            let lane_only = arrival_lane(traffic, id);
            let Ok((base, cuts)) = compile_graph(
                &lane_only,
                geometry,
                None,
                &[],
                &RecoveryMode::Assignment(&[]),
                internal,
                arrivals,
            ) else {
                // 原生切点本身可能编译失败，此时没有原生 LFCA 可授予替换资格。
                // 保留原有的真实切点诊断/恢复路径，最终 check 仍核对该边。
                continue;
            };
            let revision = checked_revision_with_spatial(
                &base.network_lfca,
                SpatialBuildOption::RetainAvailable,
            )?;
            let trace = shape::Trace::read(&revision, lane, spatial, &cuts, false)?;
            let (d, lower_m) = source_shape::native_distance(&trace.source, &trace.published)
                .map_err(|e| mismatch(id, e))?;
            if lower_m <= source_shape::MAX_DEVIATION_M {
                continue;
            }
            if !arrival_recovery::revision_windows(
                &lane_only,
                &cuts,
                &revision,
                &base.geometry_recovery,
            )?
            .is_empty()
            {
                return Err(mismatch(id, "native independent handoff windows"));
            }
            native.rejected.insert(
                id,
                NativeRejection {
                    lower_m,
                    upper_m: d.upper_m,
                    fraction: d.source_fraction,
                },
            );
        }
        Ok(Some(native))
    }

    /// 每个分量和最终整件均读回。切点预筛遗漏、计划漏选或走廊变化都不能发布。
    pub(in crate::output::emit) fn check(
        &self,
        traffic: &TrafficPackage,
        geometry: EdgeGeometry<'_>,
        revision: &SharedNetworkRevision,
        cuts: &LaneCuts,
        recovered: &BTreeMap<String, geom::recovery::Candidate>,
        shared: &HashSet<&str>,
    ) -> Result<()> {
        for lane in &traffic.lane_graph.edges {
            let id = lane.id.as_str();
            if !self.independent.contains(id) {
                continue;
            }
            if self.rejected.contains_key(id) {
                if shared.contains(id) || !recovered.contains_key(id) {
                    return Err(mismatch(id, "missing independent native replacement"));
                }
                // 变更项另按 shape::check 核对路幅、到达点和全程。
                continue;
            }
            if shared.contains(id) {
                return Err(mismatch(id, "native corridor membership"));
            }
            let trace = shape::Trace::read(revision, lane, geometry.curves[id], cuts, false)?;
            check_unchanged(id, &trace.source, &trace.published)?;
        }
        Ok(())
    }
}

fn check_unchanged(id: &str, source: &[[f64; 3]], published: &[[f64; 3]]) -> Result<()> {
    let (d, _) = source_shape::native_distance(source, published).map_err(|e| mismatch(id, e))?;
    if d.upper_m > source_shape::MAX_DEVIATION_M {
        return Err(mismatch(
            id,
            &format!(
                "native LFCA source deviation at {}: upper bound {} m",
                d.source_fraction, d.upper_m
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intra_lane_readback_drift_cannot_pass_using_a_native_preview() {
        let source = [[0., 0., 0.], [2., 0., 0.]];
        for y in [0.49999, 0.5, 0.50001] {
            let points = [source[0], [1., y, 0.], source[1]];
            let (d, lower) = source_shape::native_distance(&source, &points).unwrap();
            assert_eq!(d.source_fraction, 0.5);
            assert!(lower <= y && y <= d.upper_m);
            assert_eq!(lower > 0.5, y > 0.5);
            assert_eq!(check_unchanged("lane", &source, &points).is_ok(), y < 0.5);
        }
    }
}
