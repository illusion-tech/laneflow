//! L1 换道路线的交接窗口由共享静态路网的交接目标查询求出。
//!
//! 独立成模块：合成声明以 Rust 调用点的行列作为来源位置写入 LFSM，LFCA 的
//! `sourceCollectionDigest` 覆盖它。移动 `network_lane_change.rs` 的行号只改变该摘要，
//! 语义表与路网修订不变；保持行号使生成结果可以逐字节核对。

use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_static_contract::{EntityKind, LaneEdgeId, LaneEdgeOrdinal};
use laneflow_static_network::{
    BoundaryOwner, SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision,
    SpatialBuildOption, build_shared_network_revision,
};

use crate::network_lane_change::{LC_EDIT_NAMESPACE, LC_ROUTES, cluster_key};
use crate::{Error, Identity, compile_error};

/// 允许前杠交接的站位闭区间，单位毫米。这是宿主的取舍，须落在查询给出的一段静态
/// 允许子区间内。
pub(crate) const HANDOFF_STATIONS_MM: [u64; 2] = [20_000, 110_000];

/// 一条换道路线登记的交接窗口：结构边界所属区段的稳定标识、左成员下标与站位。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LaneChangeWindow {
    pub section_id: String,
    pub left_index: u32,
    pub stations_mm: [u64; 2],
}

/// 从已编译路网按交接目标查询求出每个换道簇两条路线的窗口，顺序同 [`LC_ROUTES`]。
/// 查询给出的结构边界须属于编制时为该簇发射的换道区段。
pub(crate) fn handoff_windows(
    lfca: &[u8],
    identity: &Identity,
    sections: &[String],
) -> Result<Vec<[LaneChangeWindow; 2]>, Error> {
    let Some(params) = identity.lane_change() else {
        return Ok(Vec::new());
    };
    if sections.len() != params.clusters as usize {
        return Err(Error::Invalid("换道区段身份的数量与换道簇不一致".into()));
    }
    let network = build_shared_network_revision(
        check_canonical_network_input(lfca, FormatLimits::HARD)
            .map_err(|e| compile_error("check network", e))?,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(2 << 30, 2 << 30),
        ),
    )
    .map_err(|e| compile_error("shared network", e))?;
    sections
        .iter()
        .zip(0..)
        .map(|(section, cluster)| {
            let pair = [
                route_window(&network, &LC_ROUTES[0], cluster)?,
                route_window(&network, &LC_ROUTES[1], cluster)?,
            ];
            if pair.iter().any(|w| &w.section_id != section) {
                return Err(Error::Invalid(format!(
                    "{} 的交接边界不属于编制区段",
                    cluster_key("lc-road-section", cluster)
                )));
            }
            Ok(pair)
        })
        .collect()
}

fn route_window(
    network: &SharedNetworkRevision,
    route: &[&str; 4],
    cluster: u32,
) -> Result<LaneChangeWindow, Error> {
    let source = lane_change_edge(network, route[0], cluster)?;
    let target = lane_change_edge(network, route[1], cluster)?;
    let missing = || {
        Error::Invalid(format!(
            "{} 缺少可登记的交接",
            cluster_key(route[0], cluster)
        ))
    };
    let found = network
        .handoff_targets(source, None)
        .map_err(|e| Error::Invalid(format!("交接目标查询: {e:?}")))?
        .find(|t| t.edges()[1] == target)
        .ok_or_else(missing)?;
    let [lo, hi] = HANDOFF_STATIONS_MM;
    if !found.allowed_stations_mm().any(|[a, b]| a <= lo && hi <= b) {
        return Err(missing());
    }
    let BoundaryOwner::Section(section) = found.owner() else {
        return Err(missing());
    };
    let section = network.identity().stable_id(section).ok_or_else(missing)?;
    Ok(LaneChangeWindow {
        section_id: section.to_string(),
        left_index: found.left_index(),
        stations_mm: HANDOFF_STATIONS_MM,
    })
}

fn lane_change_edge(
    network: &SharedNetworkRevision,
    base: &str,
    cluster: u32,
) -> Result<LaneEdgeOrdinal, Error> {
    let key = cluster_key(base, cluster);
    let id = derive_canonical_stable_id_v1(EntityKind::LaneEdge, LC_EDIT_NAMESPACE, &key)
        .map_err(|e| compile_error("stable identity", e))?;
    network
        .identity()
        .ordinal(LaneEdgeId::from_untyped(id))
        .ok_or_else(|| Error::Invalid(format!("缺少换道边 {key}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Case, LaneChangeParams};

    #[test]
    fn query_windows_match_emitted_sections_and_junction_edges_have_no_targets() {
        let clusters = 64;
        let mut identity = Identity::new(
            10_000,
            Case::LaneChange(LaneChangeParams {
                clusters,
                changers_per_cluster: 2,
            }),
            16,
        )
        .unwrap();
        identity.scale = 100;
        let (lfca, sections, _) = crate::network_lane_change::compile(&identity).unwrap();
        let windows = handoff_windows(&lfca, &identity, &sections).unwrap();
        assert_eq!(windows.len(), clusters as usize);
        for (pair, section) in windows.iter().zip(&sections) {
            // 两条外侧车道经同一区段的两条相邻边界换入中道。
            assert!(pair.iter().all(|w| &w.section_id == section));
            assert_eq!(pair.each_ref().map(|w| w.left_index), [0, 1]);
            assert!(pair.iter().all(|w| w.stations_mm == HANDOFF_STATIONS_MM));
        }
        let mut swapped = sections.clone();
        swapped.swap(0, 1);
        assert!(handoff_windows(&lfca, &identity, &swapped).is_err());
        let network = build_shared_network_revision(
            check_canonical_network_input(lfca.as_slice(), FormatLimits::HARD).unwrap(),
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::Omit,
                SharedNetworkBuildLimits::new(64 << 20, 64 << 20),
            ),
        )
        .unwrap();
        // 路口内部边不属于区段编制车道，查询成功并返回空结果。
        let internal = lane_change_edge(&network, "lc-int", 0).unwrap();
        assert_eq!(network.handoff_targets(internal, None).unwrap().count(), 0);
    }
}
