//! 近到车身可能相碰、来源又没有给出先后关系的机动对。它们须加占用互斥。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::junction_regeneration::JunctionReplacement;
use crate::{
    ModelFault, RejectionCode, Result,
    convert::junction::{RequestBindings, requests::SourceRequestEvidence},
    output::{
        clearance::may_touch,
        model::{ManeuverPath, Movement, Signals},
    },
};

/// 两条机动按进出车道的关系。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PairRelation {
    /// 同一入口车道分出。后车跟随尚未让开的前车由交通运行时处理，转换器不加互斥。
    SharedEntry,
    /// 一条的出口车道是另一条的入口车道，前后车沿车道跟随。
    Consecutive,
    Independent,
}

impl PairRelation {
    pub(super) fn between(a: &ManeuverPath, b: &ManeuverPath) -> Self {
        if a.entry_edge_id == b.entry_edge_id {
            Self::SharedEntry
        } else if a.exit_edge_id == b.entry_edge_id || b.exit_edge_id == a.entry_edge_id {
            Self::Consecutive
        } else {
            Self::Independent
        }
    }
}

/// 已有通行保护的机动对。
#[derive(Debug, Default)]
pub(super) struct ProtectedPairs(BTreeSet<(String, String)>);

impl ProtectedPairs {
    /// 来源声明冲突，并以让行或信号相位给出先后的机动对。只声明冲突、双方都不让行，信号又
    /// 不能把两侧分开时，来源没有给出先后，不算在内。
    pub(super) fn from_source(
        paths: &[ManeuverPath],
        requests: &RequestBindings,
        signals: &Signals,
    ) -> Self {
        let groups = signal_groups(signals);
        let mut protected = Self::default();
        for path in paths {
            let (SourceRequestEvidence::Complete(request)
            | SourceRequestEvidence::Asymmetric(request)) = requests.source_request(&path.id)
            else {
                continue;
            };
            for pair in &request.pairs {
                if (pair.source_foe || pair.target_foe)
                    && (pair.source_yields
                        || pair.target_yields
                        || signals_separate(signals, &groups, &path.id, pair.target_path_id))
                {
                    protected.insert(&path.id, pair.target_path_id);
                }
            }
        }
        protected
    }

    pub(super) fn insert(&mut self, a: &str, b: &str) {
        self.0.insert((a.min(b).to_owned(), a.max(b).to_owned()));
    }

    pub(super) fn remove(&mut self, a: &str, b: &str) {
        self.0.remove(&(a.min(b).to_owned(), a.max(b).to_owned()));
    }

    pub(super) fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    pub(super) fn contains(&self, a: &str, b: &str) -> bool {
        self.0.contains(&(a.min(b).to_owned(), a.max(b).to_owned()))
    }
}

/// 各机动的门所用的信号组。
fn signal_groups(signals: &Signals) -> HashMap<&str, &str> {
    signals
        .maneuver_gates
        .iter()
        .filter_map(|gate| {
            let group = gate.signal_control.group_id()?;
            Some((gate.maneuver_path_id.as_str(), group))
        })
        .collect()
}

/// 两条机动由同一控制器控制，并且每个相位都至少有一侧是红灯。黄灯时车辆仍可驶入，不算红灯。
fn signals_separate(signals: &Signals, groups: &HashMap<&str, &str>, a: &str, b: &str) -> bool {
    let (Some(a), Some(b)) = (groups.get(a), groups.get(b)) else {
        return false;
    };
    signals.controllers.iter().any(|controller| {
        [a, b]
            .iter()
            .all(|group| controller.group_ids.iter().any(|id| id.as_str() == **group))
            && controller.phases.iter().all(|phase| {
                phase.states.iter().any(|state| {
                    state.aspect == "red" && [*a, *b].contains(&state.group_id.as_str())
                })
            })
    })
}

/// 同一路口里须加占用互斥的机动对，先各取入口处的门。在路口内等候的机动随后改用内部机动门。距离按发布所用的规范坐标计算。
///
/// # Errors
/// 其中有机动受来源信号控制时拒绝：现有的门不能同时表达信号和占用互斥。
pub(super) fn plan_exclusions(
    paths: &[ManeuverPath],
    movements: &[Movement],
    signals: &Signals,
    replacements: &[JunctionReplacement],
    protected: &ProtectedPairs,
) -> Result<Vec<[(String, u32); 2]>> {
    let owners: HashMap<_, _> = movements
        .iter()
        .map(|movement| (movement.id.as_str(), movement.junction_id.as_str()))
        .collect();
    let paths: HashMap<_, _> = paths.iter().map(|path| (path.id.as_str(), path)).collect();
    let mut junctions = BTreeMap::<&str, BTreeMap<&str, Vec<[f64; 3]>>>::new();
    for replacement in replacements {
        let owner = paths
            .get(replacement.path_id.as_str())
            .and_then(|path| owners.get(path.movement_id.as_str()))
            .ok_or_else(|| {
                ModelFault::ReplacementWithoutManeuver.at(
                    [&replacement.path_id],
                    format!(
                        "junction regeneration {:?}: replacement has no source maneuver",
                        replacement.path_id
                    ),
                )
            })?;
        let points = replacement
            .points
            .iter()
            .map(|point| point.map(|value| f64::from(value as f32)))
            .collect();
        junctions
            .entry(owner)
            .or_default()
            .insert(&replacement.path_id, points);
    }
    let signalled = signal_groups(signals);
    let mut exclusions = Vec::new();
    for connections in junctions.values() {
        let rows: Vec<_> = connections.iter().collect();
        for (index, (a, left)) in rows.iter().enumerate() {
            for (b, right) in &rows[index + 1..] {
                if PairRelation::between(paths[**a], paths[**b]) != PairRelation::Independent
                    || protected.contains(a, b)
                    || !may_touch(left, right)
                {
                    continue;
                }
                if [**a, **b].iter().any(|id| signalled.contains_key(id)) {
                    return Err(ModelFault::ExclusionAtSignal
                        .at(
                            [**a, **b],
                            format!(
                                "junction regeneration {a:?} / {b:?}: an exclusion cannot share a source signal gate"
                            ),
                        )
                        .rejected(RejectionCode::OccupancyAtSignal, [**a, **b]));
                }
                exclusions.push([((**a).to_owned(), 0), ((**b).to_owned(), 0)]);
            }
        }
    }
    Ok(exclusions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::{
        emit::junction_regeneration::JunctionStation,
        model::{ManeuverGate, SignalControl},
    };

    fn path(id: &str, entry: &str, exit: &str) -> ManeuverPath {
        ManeuverPath {
            id: id.to_owned(),
            movement_id: format!("{id}-movement"),
            entry_edge_id: entry.to_owned(),
            internal_edge_ids: Vec::new(),
            exit_edge_id: exit.to_owned(),
        }
    }

    fn connection(id: &str, ends: [[f64; 2]; 2]) -> JunctionReplacement {
        let station = JunctionStation {
            chord: 0,
            fraction: 0.0,
        };
        JunctionReplacement {
            path_id: id.to_owned(),
            entry: station,
            exit: station,
            points: ends.map(|[x, z]| [x, 0.0, z]).to_vec(),
            curves: Vec::new(),
            motorway_taper: false,
            sweep_surface: None,
        }
    }

    /// `junctions` 依次是各机动所在的路口。
    fn exclusions(
        paths: &[ManeuverPath],
        junctions: &[&str],
        connections: &[JunctionReplacement],
        protected: &ProtectedPairs,
        signalled: &[&str],
    ) -> Result<Vec<[(String, u32); 2]>> {
        let movements: Vec<_> = paths
            .iter()
            .zip(junctions)
            .map(|(path, junction)| Movement {
                id: path.movement_id.clone(),
                junction_id: (*junction).to_owned(),
                from_road_edge_id: String::new(),
                to_road_edge_id: String::new(),
            })
            .collect();
        let signals = Signals {
            stop_lines: Vec::new(),
            maneuver_gates: signalled
                .iter()
                .map(|id| ManeuverGate {
                    id: format!("{id}-gate"),
                    maneuver_path_id: (*id).to_owned(),
                    transition_index: 0,
                    stop_line_id: String::new(),
                    signal_control: SignalControl::Group {
                        group_id: "group".to_owned(),
                    },
                })
                .collect(),
            groups: Vec::new(),
            controllers: Vec::new(),
        };
        plan_exclusions(paths, &movements, &signals, connections, protected)
    }

    #[test]
    fn only_independent_unprotected_pairs_closer_than_a_body_are_excluded() {
        // `b` 与 `a` 平行，相距 2.4 m。`c` 相距 2.8 m，`d` 与 `a` 同一入口车道。
        let paths = [
            path("a", "west-0", "east-0"),
            path("b", "west-1", "east-1"),
            path("c", "west-2", "east-2"),
            path("d", "west-0", "north-0"),
        ];
        let line = |z: f64| [[0.0, z], [20.0, z]];
        let connections = [
            connection("b", line(2.4)),
            connection("a", line(0.0)),
            connection("c", line(-2.8)),
            connection("d", line(-0.15)),
        ];
        let none = ProtectedPairs::default();
        let pair = [("a".to_owned(), 0), ("b".to_owned(), 0)];
        let same = ["J"; 4];
        assert_eq!(
            exclusions(&paths, &same, &connections, &none, &["c"]).unwrap(),
            [pair]
        );
        // 已有来源冲突和让行，或不在同一路口时不再加。
        let mut declared = ProtectedPairs::default();
        declared.insert("b", "a");
        assert!(
            exclusions(&paths, &same, &connections, &declared, &[])
                .unwrap()
                .is_empty()
        );
        assert!(
            exclusions(&paths, &["J", "K", "J", "J"], &connections, &none, &[])
                .unwrap()
                .is_empty()
        );
        // 任一侧受信号控制时，入口处的门不能再表达互斥。
        for signalled in ["a", "b"] {
            let error = exclusions(&paths, &same, &connections, &none, &[signalled]).unwrap_err();
            assert_eq!(
                error.rejection(),
                (
                    RejectionCode::OccupancyAtSignal,
                    vec!["a".to_owned(), "b".to_owned()]
                )
            );
        }
    }

    #[test]
    fn pairs_are_classed_by_their_lanes() {
        let a = path("a", "west", "east");
        for (b, relation) in [
            (path("b", "west", "north"), PairRelation::SharedEntry),
            (path("b", "east", "far"), PairRelation::Consecutive),
            (path("b", "south", "west"), PairRelation::Consecutive),
            (path("b", "south", "east"), PairRelation::Independent),
        ] {
            assert_eq!(PairRelation::between(&a, &b), relation, "{b:?}");
            assert_eq!(PairRelation::between(&b, &a), relation, "{b:?}");
        }
    }
}
