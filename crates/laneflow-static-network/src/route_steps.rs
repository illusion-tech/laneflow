use std::fmt;

use laneflow_static_contract::{LaneEdgeOrdinal, ManeuverPathOrdinal, ParticipantClassOrdinal};

use crate::{AccessCell, SharedTrafficNetwork};

/// 从当前边出口可以追加到路线的一步。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteStep<'a> {
    /// 追加一条普通后继边。
    Ordinary(LaneEdgeOrdinal),
    /// 追加一条完整路口机动。
    Maneuver {
        /// 用于查询本修订内机动属性的路径序号。
        path: ManeuverPathOrdinal,
        /// 从入口的下一边到出口的借用切片，保留重复出现的边。
        append_edges: &'a [LaneEdgeOrdinal],
    },
}

/// 单边合法转移查询的输入错误。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RouteStepError {
    /// 起边序号越界。
    UnknownEdge,
    /// 参与者类别序号越界。
    UnknownClass,
    /// 起边位于路口内部，须从机动入口展开。
    InternalStart,
    /// 有效类别在起边被禁止通行。
    StartDenied,
}

impl fmt::Display for RouteStepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownEdge => "起边序号越界",
            Self::UnknownClass => "参与者类别序号越界",
            Self::InternalStart => "不能从路口内部边独立起步",
            Self::StartDenied => "该参与者类别禁止通行起边",
        })
    }
}

impl std::error::Error for RouteStepError {}

impl SharedTrafficNetwork {
    /// 按当前修订的规范顺序，先枚举普通后继（边序号顺序），再枚举完整机动（路径序号顺序）。
    /// `Some(class)` 按起边、后继边或整条机动路径及其各边的准入裁决过滤，保留项相对次序相同。
    /// `None` 仅略过车型准入。调用方须从同一修订解析输入序号。
    ///
    /// 创建与遍历都借用当前边的邻接和机动数据，无需堆分配。合法起边没有可追加项时，
    /// 迭代器为空。终点选择、搜索成本与横向交接由宿主另行处理。
    ///
    /// # Errors
    ///
    /// 起边越界、起边位于路口内部、类别越界或起边禁行分别返回对应的 [`RouteStepError`]。
    pub fn route_steps(
        &self,
        from: LaneEdgeOrdinal,
        class: Option<ParticipantClassOrdinal>,
    ) -> Result<impl Iterator<Item = RouteStep<'_>>, RouteStepError> {
        let successors = self.successors(from).ok_or(RouteStepError::UnknownEdge)?;
        let relations = self.relations();
        if relations.lane_edge_junction(from).is_some() {
            return Err(RouteStepError::InternalStart);
        }
        if let Some(class) = class {
            let start = relations
                .edge_access(from, class)
                .ok_or(RouteStepError::UnknownClass)?;
            if !start.permits() {
                return Err(RouteStepError::StartDenied);
            }
        }

        let maneuvers = self.maneuvers();
        let candidates = maneuvers
            .transition_candidates(from)
            .ok_or(RouteStepError::UnknownEdge)?;
        let edge_allowed = move |edge, class| {
            relations
                .edge_access(edge, class)
                .is_some_and(AccessCell::permits)
        };
        let ordinary = successors.iter().copied().filter_map(move |next| {
            // 零内部边机动的出口也是外部边。即使该机动禁行，其首跳也已被占用。
            (relations.lane_edge_junction(next).is_none()
                && !candidates
                    .iter()
                    .any(|candidate| candidate.successor() == next)
                && class.is_none_or(|class| edge_allowed(next, class)))
            .then_some(RouteStep::Ordinary(next))
        });
        let paths = candidates
            .iter()
            .filter(|candidate| candidate.transition_index() == 0)
            .filter_map(move |candidate| {
                let path = candidate.maneuver_path();
                let append_edges = maneuvers.maneuver_path(path)?.edges().get(1..)?;
                let allowed = class.is_none_or(|class| {
                    relations
                        .path_access(path, class)
                        .is_some_and(AccessCell::permits)
                        && append_edges.iter().all(|&edge| edge_allowed(edge, class))
                });
                allowed.then_some(RouteStep::Maneuver { path, append_edges })
            });
        Ok(ordinary.chain(paths))
    }
}
