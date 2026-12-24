//! 分流邻接关系的 Canonical LIR 记录。

use laneflow_static_contract::LaneEdgeOrdinal;

use crate::arena::TableRange;

/// 一对有向分支的让开位置与投影提前量。
pub(crate) struct LirDivergingBranch {
    /// 末端为分流点的共用边。
    pub(crate) shared_edge: LaneEdgeOrdinal,
    /// 后车分支从分流点起依次经过的边。
    pub(crate) follower: TableRange<LaneEdgeOrdinal>,
    /// 前车分支从分流点起依次经过的边。
    pub(crate) leader: TableRange<LaneEdgeOrdinal>,
    /// 让开位置：从分流点沿前车分支量起的里程，单位为毫米。
    pub(crate) clearance_mm: u32,
    /// 投影提前量，单位为毫米；不大于让开位置。
    pub(crate) projection_advance_mm: u32,
}
