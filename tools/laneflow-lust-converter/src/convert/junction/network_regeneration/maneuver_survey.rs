//! 全网逐条机动的核查：每条机动能否取得满足几何资格的连接，以及来源控制检查在它上面的
//! 发现。
//!
//! 交付流程在第一处拒绝停止。这里不停止，逐个来源组运行规划器，并把来源控制检查的发现
//! 全部收齐。结果只用于核查：不发射几何，不产出制品，也不做制品读回的交会核对。

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
};

use laneflow_compiler::GeometryDirectionProfile;
use serde::Serialize;

use super::{
    NetworkRegenerationSource, PlanningSource, SourceWindowBaseline, SpatialPackage, SurveyedPlans,
    TrafficPackage,
};
use crate::{
    RejectionCode, Result,
    convert::junction::regeneration::{MissingConnection, PlannedShape},
    output::{
        emit::junction_regeneration::survey_full_network_source,
        geom::junction_curve::STRAIGHT_DEGREES,
    },
};

/// 机动按进出车道端向的夹角分类，阈值 30°。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Turn {
    Straight,
    Left,
    Right,
}

/// 一条机动没有取得连接的原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MissingReason {
    /// 所属路口在规划前即被拒绝，其全部机动都没有连接。
    Owner(String),
    Connection(MissingConnection),
}

/// 一条机动的核查结果。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ManeuverRow {
    /// 所属来源组的序号，与来源组的确定顺序一致。
    pub(crate) group: usize,
    pub(crate) owner: String,
    pub(crate) path_id: String,
    pub(crate) turn: Turn,
    /// 所取得连接的形状，或者没有取得连接的原因。
    pub(crate) connection: std::result::Result<PlannedShape, MissingReason>,
    /// 来源控制检查在这条机动上的全部发现。
    pub(crate) source_controls: BTreeSet<RejectionCode>,
}

/// 逐条机动的核查结果，按来源组、路口和机动的确定顺序排列。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ManeuverSurvey {
    /// 参加核查的来源组数。
    pub(crate) groups: usize,
    pub(crate) owners: usize,
    /// 参加核查的机动的进出车道里，来源有可执行换道窗口的车道数，每条车道只计一次。
    /// 这些车道上的接点不得进入原窗口的范围。
    pub(crate) window_lanes: usize,
    pub(crate) maneuvers: Vec<ManeuverRow>,
}

impl ManeuverSurvey {
    /// 取得连接的机动数。
    pub(crate) fn planned(&self) -> usize {
        self.maneuvers
            .iter()
            .filter(|row| row.connection.is_ok())
            .count()
    }

    /// 满足条件的机动占满整组的来源组数。
    pub(crate) fn groups_where(&self, accept: impl Fn(&ManeuverRow) -> bool) -> usize {
        let mut rejected = BTreeSet::new();
        for row in &self.maneuvers {
            if !accept(row) {
                rejected.insert(row.group);
            }
        }
        self.groups - rejected.len()
    }
}

impl NetworkRegenerationSource<'_> {
    /// 逐条机动核查连接规划和来源控制，只核查序号在 `groups` 里的来源组。另外返回各路口的
    /// 规划结果，供逐来源组转换取用。
    ///
    /// # Errors
    /// 来源范围、来源窗口或信号范围不可用时返回错误。单条机动、单个路口的拒绝保留在
    /// 结果中。
    pub(crate) fn survey(
        &self,
        direction: GeometryDirectionProfile,
        original: (&TrafficPackage, &SpatialPackage),
        groups: &[usize],
    ) -> Result<(ManeuverSurvey, SurveyedPlans)> {
        let (mut survey, plans) = self.survey_connections(direction, original, groups)?;
        let mut findings = self.source_control_findings()?;
        for row in &mut survey.maneuvers {
            row.source_controls = findings.remove(&row.path_id).unwrap_or_default();
        }
        Ok((survey, plans))
    }

    /// 来源控制检查在各条机动上的发现。没有选定间隙接受参数时，有来源让行义务的机动另记
    /// 一项。
    fn source_control_findings(&self) -> Result<BTreeMap<String, BTreeSet<RejectionCode>>> {
        let checked = survey_full_network_source(
            &self.topology.maneuver_paths,
            self.signals,
            self.source.phase_authority,
            self.requests,
        )?;
        let mut found: BTreeMap<String, BTreeSet<RejectionCode>> = BTreeMap::new();
        for finding in &checked.findings {
            let (code, subjects) = finding.rejection();
            for subject in subjects {
                found.entry(subject).or_default().insert(code);
            }
        }
        for (yielding, _) in checked.yields.into_iter().filter(|_| self.gap.is_none()) {
            found
                .entry(yielding)
                .or_default()
                .insert(RejectionCode::SourceYieldWithoutPlan);
        }
        Ok(found)
    }

    fn survey_connections(
        &self,
        direction: GeometryDirectionProfile,
        original: (&TrafficPackage, &SpatialPackage),
        groups: &[usize],
    ) -> Result<(ManeuverSurvey, SurveyedPlans)> {
        let scope = self.scope()?;
        let components = scope.components(&BTreeSet::new())?;
        let groups: Vec<_> = components
            .values()
            .enumerate()
            .filter(|(index, _)| groups.contains(index))
            .collect();
        let baseline = SourceWindowBaseline::collect(original, self.source, direction)?;
        let windows = baseline.required_extents();
        let sites = self.departure_arrival_sites(&scope)?;
        let source = PlanningSource::new(self.network, direction, &sites)?;
        let next = AtomicUsize::new(0);
        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(groups.len().max(1));
        // 每个来源组独立规划，结果与线程数和完成顺序无关。
        let surveyed: Vec<(Vec<ManeuverRow>, SurveyedPlans)> = std::thread::scope(|threads| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    threads.spawn(|| {
                        let mut rows = Vec::new();
                        let mut plans = SurveyedPlans::new();
                        loop {
                            let next = next.fetch_add(1, Ordering::Relaxed);
                            let Some(&(index, group)) = groups.get(next) else {
                                break;
                            };
                            for owner in &group.owner_ids {
                                let paths: Vec<_> = scope.owners[owner]
                                    .path_ids
                                    .iter()
                                    .map(String::as_str)
                                    .collect();
                                let (turns, result) = match self.owner_input(&scope, owner) {
                                    Ok(mut input) => {
                                        input.keep_source_windows(&windows);
                                        let turns: BTreeMap<_, _> = input
                                            .maneuvers
                                            .iter()
                                            .map(|row| {
                                                (row.path.id.clone(), turn_of(row.entry, row.exit))
                                            })
                                            .collect();
                                        (turns, input.survey(&source, &paths))
                                    }
                                    Err(error) => (BTreeMap::new(), Err(error)),
                                };
                                let result = result.map(|(rows, plan)| {
                                    plans.insert(owner.clone(), plan);
                                    rows
                                });
                                for &path in &paths {
                                    let connection = match &result {
                                        Ok(rows) => {
                                            rows[path].clone().map_err(MissingReason::Connection)
                                        }
                                        Err(error) => Err(MissingReason::Owner(error.to_string())),
                                    };
                                    rows.push(ManeuverRow {
                                        group: index,
                                        owner: owner.clone(),
                                        path_id: path.to_owned(),
                                        // 路口整体被拒绝时可能取不到端向，归入直行。
                                        turn: turns.get(path).copied().unwrap_or(Turn::Straight),
                                        connection,
                                        source_controls: BTreeSet::new(),
                                    });
                                }
                            }
                        }
                        (rows, plans)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("survey worker"))
                .collect()
        });
        let (mut rows, mut plans) = (Vec::new(), SurveyedPlans::new());
        for (some, planned) in surveyed {
            rows.extend(some);
            plans.extend(planned);
        }
        // 各线程按来源组序号领取任务，组内顺序已定；稳定排序把来源组归位。
        rows.sort_by_key(|row| row.group);
        // 窗口在整网上收集，规划时全部作为约束；这里只计参加核查的机动用到的车道。
        let paths: BTreeSet<&str> = rows.iter().map(|row| row.path_id.as_str()).collect();
        let window_lanes = self
            .topology
            .maneuver_paths
            .iter()
            .filter(|path| paths.contains(path.id.as_str()))
            .flat_map(|path| [path.entry_edge_id.as_str(), path.exit_edge_id.as_str()])
            .filter(|lane| windows.contains_key(lane))
            .collect::<BTreeSet<_>>()
            .len();
        let survey = ManeuverSurvey {
            groups: groups.len(),
            owners: groups.iter().map(|(_, group)| group.owner_ids.len()).sum(),
            window_lanes,
            maneuvers: rows,
        };
        Ok((survey, plans))
    }
}

fn turn_of(entry: &crate::sumo::SumoLane, exit: &crate::sumo::SumoLane) -> Turn {
    let direction = |shape: &[(crate::sumo::ExactDecimal, crate::sumo::ExactDecimal)],
                     last: bool| {
        let (a, b) = match (last, shape) {
            (true, [.., a, b]) | (false, [a, b, ..]) => (*a, *b),
            _ => return None,
        };
        let value = |v: crate::sumo::ExactDecimal| v.to_f64().unwrap_or(f64::NAN);
        Some([value(b.0) - value(a.0), value(b.1) - value(a.1)])
    };
    // 取不到端向的机动归入直行。
    let (Some(from), Some(to)) = (direction(&entry.shape, true), direction(&exit.shape, false))
    else {
        return Turn::Straight;
    };
    let cross = from[0] * to[1] - from[1] * to[0];
    let dot = from[0] * to[0] + from[1] * to[1];
    if libm::atan2(cross, dot).abs() < STRAIGHT_DEGREES.to_radians() {
        Turn::Straight
    } else if cross > 0.0 {
        Turn::Left
    } else {
        Turn::Right
    }
}
