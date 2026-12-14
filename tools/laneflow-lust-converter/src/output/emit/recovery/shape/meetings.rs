//! 将逐对几何交会归属到原有机动，并核对同一条边与不同邻边交会的先后。
use super::*;
use crate::convert::junction::RequestBindings;
use proximity::{Meeting, MeetingKind};

#[derive(Clone, Copy)]
struct Station {
    value: f64,
    error: f64,
}

impl Station {
    fn before(self, other: Self) -> bool {
        (self.value + self.error).next_up() < (other.value - other.error).next_down()
    }
    fn same_end(self, other: Self) -> bool {
        (self.value == 0. || self.value == 1.)
            && self.value == other.value
            && self.error == 0.
            && other.error == 0.
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Ends {
    pub(super) split: bool,
    pub(super) merge: bool,
    branch: bool,
}

pub(super) struct Check<'a> {
    requests: &'a RequestBindings,
    paths: BTreeMap<&'a str, BTreeSet<&'a str>>,
    successors: BTreeMap<&'a str, BTreeSet<&'a str>>,
    predecessors: BTreeMap<&'a str, BTreeSet<&'a str>>,
    visited: BTreeMap<[String; 2], Ends>,
    events: BTreeMap<String, LaneEvents>,
}

struct LaneEvents {
    owner: String,
    stations: Vec<(String, [Station; 2])>,
}

impl LaneEvents {
    fn push(&mut self, neighbor: &str, meeting: &Meeting, axis: usize) {
        self.stations.push((
            neighbor.to_owned(),
            [
                Station {
                    value: meeting.source[axis],
                    error: meeting.source_error[axis],
                },
                Station {
                    value: meeting.published[axis],
                    error: meeting.published_error[axis],
                },
            ],
        ));
    }
}

impl<'a> Check<'a> {
    pub(super) fn new(paths: &'a [ManeuverPath], requests: &'a RequestBindings) -> Self {
        let mut check = Self {
            requests,
            paths: BTreeMap::new(),
            successors: BTreeMap::new(),
            predecessors: BTreeMap::new(),
            visited: BTreeMap::new(),
            events: BTreeMap::new(),
        };
        for path in paths {
            let mut previous = None;
            for edge in path_edges(path) {
                check.paths.entry(edge).or_default().insert(&path.id);
                if let Some(prev) = previous {
                    check.successors.entry(prev).or_default().insert(edge);
                    check.predecessors.entry(edge).or_default().insert(prev);
                }
                previous = Some(edge);
            }
        }
        check
    }

    pub(super) fn record(
        &mut self,
        owner: &str,
        ids: [&str; 2],
        meetings: &[Meeting],
        report: &mut ShapeReadback,
    ) -> Result<()> {
        if meetings.is_empty() {
            return Ok(());
        }
        let [a, b] = ids;
        let common = |map: &BTreeMap<&str, BTreeSet<&str>>| {
            map.get(a)
                .zip(map.get(b))
                .is_some_and(|(x, y)| !x.is_disjoint(y))
        };
        for m in meetings {
            let matched = match m.kind {
                MeetingKind::Join => {
                    let [from, to] = if m.source[0] == 1. { [a, b] } else { [b, a] };
                    self.successors.get(from).is_some_and(|v| v.contains(to))
                }
                MeetingKind::Merge => common(&self.successors),
                MeetingKind::Split => common(&self.predecessors),
                MeetingKind::Crossing => {
                    let Some((paths, others)) = self.paths.get(a).zip(self.paths.get(b)) else {
                        return Err(mismatch(
                            CheckFault::RecoveryInputInconsistent,
                            a,
                            "crossing without complete source maneuvers",
                        ));
                    };
                    for &x in paths {
                        for &y in others {
                            // 来源冲突仅旁证这一对既有交会，无任何运行时路权推断。
                            if self.requests.foes(x, y) != Some(true) {
                                return Err(mismatch(
                                    CheckFault::RecoveredShapeRejected,
                                    x,
                                    &format!("unproven source crossing with {y}"),
                                ));
                            }
                            for id in [x, y] {
                                let binding = self.requests.binding(id).ok_or_else(|| {
                                    mismatch(
                                        CheckFault::RecoveryInputInconsistent,
                                        id,
                                        "road request",
                                    )
                                })?;
                                report.requests.insert(id.to_owned(), binding.clone());
                            }
                        }
                    }
                    true
                }
            };
            if !matched {
                return Err(mismatch(
                    CheckFault::RecoveredShapeRejected,
                    a,
                    &format!("no matching source {:?} with {b}", m.kind),
                ));
            }
        }
        self.anchors(owner, ids, meetings);
        Ok(())
    }

    pub(super) fn confirm_branch(&mut self, [a, b]: [&str; 2]) {
        if let Some(ends) = self.visited.get_mut(&lane_pair(a, b)) {
            ends.branch = true;
        }
    }

    /// 已比对来源与发布的固定边对只提供次序锚点，不授予冲突或接触资格。
    pub(super) fn anchors(&mut self, owner: &str, ids: [&str; 2], meetings: &[Meeting]) -> Ends {
        let [a, b] = ids;
        let key = lane_pair(a, b);
        if let Some(&ends) = self.visited.get(&key) {
            return ends;
        }
        let mut ends = Ends::default();
        for event in meetings {
            ends.split |= event.kind == MeetingKind::Split;
            ends.merge |= event.kind == MeetingKind::Merge;
            for (i, id) in ids.into_iter().enumerate() {
                let lane = self
                    .events
                    .entry(id.to_owned())
                    .or_insert_with(|| LaneEvents {
                        owner: owner.to_owned(),
                        stations: Vec::new(),
                    });
                lane.push(ids[1 - i], event, i);
            }
        }
        // 同两条机动可能既分流又合流。其无交会的中间边对也复用检查，
        // 空记录数不超过本地机动车道数。达到上限后仍按原额度重新核验。
        if !meetings.is_empty() || self.visited.len() < self.paths.len() {
            self.visited.insert(key, ends);
        }
        ends
    }

    pub(super) fn recorded(&self, a: &str, b: &str) -> Option<Ends> {
        self.visited.get(&lane_pair(a, b)).copied()
    }

    pub(super) fn interior_lanes(&self, full: &TrafficPackage) -> Result<BTreeSet<String>> {
        let lanes: BTreeSet<_> = self
            .events
            .iter()
            .filter(|(_, events)| {
                events
                    .stations
                    .iter()
                    .any(|(_, event)| event[0].value > 0. && event[0].value < 1.)
            })
            .map(|(id, _)| id.clone())
            .collect();
        // 固定外边可能还属于局部编译以外的机动。交叉处的每一对使用方
        // 都须在 record 中核对，不能从已收录的子集推断完整来源冲突。
        if !lanes.is_empty() {
            for path in &full.maneuver_paths {
                for id in path_edges(path).filter(|id| lanes.contains(*id)) {
                    if !self
                        .paths
                        .get(id)
                        .is_some_and(|paths| paths.contains(path.id.as_str()))
                    {
                        return Err(mismatch(
                            CheckFault::RecoveryInputInconsistent,
                            &path.id,
                            "missing user of a crossing lane",
                        ));
                    }
                }
            }
        }
        Ok(lanes)
    }

    pub(super) fn record_station(&mut self, id: &str, neighbor: &str, m: &Meeting) {
        self.events
            .get_mut(id)
            .expect("known crossing lane")
            .push(neighbor, m, 0);
    }

    pub(super) fn finish(self, budgets: &mut BTreeMap<String, usize>) -> Result<()> {
        let mut first = None;
        self.visit_reversals(budgets, |id, order, pair, _| {
            first.get_or_insert_with(|| order.participants(id, pair));
            Ok(())
        })?;
        if let Some(edges) = first {
            return Err(CheckFault::BranchMeetingsChanged
                .because(format!("crossing order reversed across {edges:?}")));
        }
        Ok(())
    }

    /// 只有两份站位区间都能严格证明顺序，且顺序相反时才允许联合改选。
    pub(super) fn order_conflicts(
        self,
        budgets: &mut BTreeMap<String, usize>,
    ) -> Result<Vec<BTreeSet<String>>> {
        let mut conflicts = BTreeSet::new();
        self.visit_reversals(budgets, |id, order, _, remaining| {
            let mut preceding = BTreeSet::new();
            let mut pairs = Vec::new();
            for (i, &rank) in order.ranks.iter().enumerate() {
                for &earlier in preceding.range(rank + 1..) {
                    // 同一条边可有多个独立逆序。每个反证只约束实际参与的边，
                    // 让只有一个可变参与者的反证在枚举前排除原选项。
                    let pair = [order.published[earlier], i];
                    let work = pair
                        .iter()
                        .fold(id.len().saturating_add(1), |work, &index| {
                            work.saturating_add(order.events[index].0.len())
                        });
                    spend_order(id, remaining, work)?;
                    pairs.push(pair);
                }
                preceding.insert(rank);
            }
            // 先扣枚举与 ID 复制费用，以免失败时为这一车道分配大量冲突集合。
            conflicts.extend(pairs.into_iter().map(|pair| order.participants(id, pair)));
            Ok(())
        })?;
        Ok(conflicts.into_iter().collect())
    }

    fn visit_reversals(
        self,
        budgets: &mut BTreeMap<String, usize>,
        mut visit: impl FnMut(&str, &CrossingOrder<'_>, [usize; 2], &mut usize) -> Result<()>,
    ) -> Result<()> {
        for (id, mut lane) in self.events {
            let count = lane.stations.len();
            if count < 2 {
                continue;
            }
            // 有本边额度时继续使用该额度。否则由提供其首组交会的几何检查计费。
            let owner = if budgets.contains_key(&id) {
                &id
            } else {
                &lane.owner
            };
            let remaining = budgets.get_mut(owner).ok_or_else(|| {
                mismatch(
                    CheckFault::RecoveryInputInconsistent,
                    &id,
                    "missing crossing order budget",
                )
            })?;
            // 为两版排序、线性检查与索引先扣额度，然后才分配排序工作空间。
            let sort_levels = (count - 1).ilog2() as usize + 1;
            spend_order(&id, remaining, count.saturating_mul(2 * sort_levels + 2))?;
            let order = CrossingOrder::new(&mut lane.stations).ok_or_else(|| {
                mismatch(
                    CheckFault::RecoveredShapeRejected,
                    &id,
                    "unproven order of crossings with different neighbors",
                )
            })?;
            if let Some(pair) = order
                .reversal(|neighbor| {
                    self.visited
                        .get(&lane_pair(&id, neighbor))
                        .is_some_and(|ends| ends.branch)
                })
                .map_err(|()| {
                    mismatch(
                        CheckFault::RecoveredShapeRejected,
                        &id,
                        "crossing order reversed across neighbors",
                    )
                })?
            {
                visit(&id, &order, pair, remaining)?;
            }
        }
        Ok(())
    }
}

fn spend_order(id: &str, remaining: &mut usize, work: usize) -> Result<()> {
    *remaining = remaining.checked_sub(work).ok_or_else(|| {
        mismatch(
            CheckFault::RecoveredShapeBudget,
            id,
            "crossing order work budget exhausted",
        )
    })?;
    Ok(())
}

fn lane_pair(a: &str, b: &str) -> [String; 2] {
    [a.min(b).to_owned(), a.max(b).to_owned()]
}

struct CrossingOrder<'a> {
    events: &'a [(String, [Station; 2])],
    published: Vec<usize>,
    ranks: Vec<usize>,
}

impl<'a> CrossingOrder<'a> {
    fn new(events: &'a mut [(String, [Station; 2])]) -> Option<Self> {
        let order = |a: Station, b: Station| {
            if a.value == b.value {
                std::cmp::Ordering::Equal
            } else {
                a.value.total_cmp(&b.value)
            }
        };
        events.sort_by(|a, b| order(a.1[0], b.1[0]));
        let mut published: Vec<_> = (0..events.len()).collect();
        // 稳定排序使两版都在同一端点的交会保有相同索引顺序。
        published.sort_by(|&a, &b| order(events[a].1[1], events[b].1[1]));
        let ordered = |a: &[Station; 2], b: &[Station; 2], axis: usize| {
            a[axis].before(b[axis]) || (a[0].same_end(b[0]) && a[1].same_end(b[1]))
        };
        if !events.windows(2).all(|w| ordered(&w[0].1, &w[1].1, 0))
            || !published
                .windows(2)
                .all(|w| ordered(&events[w[0]].1, &events[w[1]].1, 1))
        {
            return None;
        }
        let mut ranks = vec![0; events.len()];
        for (rank, &i) in published.iter().enumerate() {
            ranks[i] = rank;
        }
        Some(Self {
            events,
            published,
            ranks,
        })
    }

    fn participants(&self, id: &str, pair: [usize; 2]) -> BTreeSet<String> {
        let [a, b] = pair.map(|i| self.events[i].0.clone());
        BTreeSet::from([id.to_owned(), a, b])
    }

    // 任一普通交会参与的逆序均优先拒绝。用前缀中两种最大名次找反证，
    // 仅需诊断时无需遍历全部反转组合。
    fn reversal(
        &self,
        is_branch: impl Fn(&str) -> bool,
    ) -> std::result::Result<Option<[usize; 2]>, ()> {
        if self.published.is_sorted() {
            return Ok(None);
        }
        let mut highest = 0;
        let mut ordinary_highest = 0;
        let mut first = None;
        for (i, &rank) in self.ranks.iter().enumerate() {
            let branch = is_branch(&self.events[i].0);
            if ordinary_highest > rank || !branch && highest > rank {
                return Err(());
            }
            if highest > rank {
                first.get_or_insert([self.published[highest], i]);
            }
            highest = highest.max(rank);
            if !branch {
                ordinary_highest = ordinary_highest.max(rank);
            }
        }
        Ok(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(owner: &str) -> BTreeMap<String, usize> {
        BTreeMap::from([(owner.to_owned(), GEOMETRY_BUDGET)])
    }

    #[test]
    fn unchanged_pair_counts_do_not_hide_reordering_across_neighbors() {
        let check = |stations: [[f64; 2]; 2]| {
            let requests = RequestBindings::default();
            let mut check = Check::new(&[], &requests);
            let events = ["b", "c"]
                .into_iter()
                .zip(stations)
                .map(|(id, values)| {
                    (
                        id.to_owned(),
                        values.map(|value| Station { value, error: 0. }),
                    )
                })
                .collect();
            check.events.insert(
                "a".into(),
                LaneEvents {
                    owner: "a".into(),
                    stations: events,
                },
            );
            for neighbor in ["b", "c"] {
                check.visited.insert(
                    lane_pair("a", neighbor),
                    Ends {
                        branch: true,
                        ..Ends::default()
                    },
                );
            }
            check.order_conflicts(&mut budget("a"))
        };
        assert!(check([[0.7, 0.65], [0.3, 0.4]]).unwrap().is_empty());
        assert_eq!(
            check([[0.7, 0.4], [0.3, 0.65]]).unwrap(),
            vec![BTreeSet::from(["a".into(), "b".into(), "c".into()])],
        );
        assert!(check([[0.5, 0.5], [0.5, 0.5]]).is_err());
        assert!(check([[1., 1.], [1., 1.]]).unwrap().is_empty());
        assert!(check([[-0., 0.], [0., -0.]]).unwrap().is_empty());
    }

    #[test]
    fn a_tracked_lane_uses_its_own_budget_if_another_lane_first_recorded_it() {
        let requests = RequestBindings::default();
        let mut check = Check::new(&[], &requests);
        for (neighbor, owner, source, published) in [("b", "b", 0.2, 0.4), ("c", "a", 0.4, 0.2)] {
            check.anchors(
                owner,
                ["a", neighbor],
                &[Meeting {
                    kind: MeetingKind::Crossing,
                    source: [source, 0.5],
                    published: [published, 0.5],
                    source_error: [0.; 2],
                    published_error: [0.; 2],
                }],
            );
            check.confirm_branch(["a", neighbor]);
        }
        let mut budgets = BTreeMap::from([("a".into(), 100), ("b".into(), 0)]);
        assert_eq!(
            check.order_conflicts(&mut budgets).unwrap(),
            vec![BTreeSet::from(["a".into(), "b".into(), "c".into()])]
        );
        assert!(budgets["a"] < 100);
        assert_eq!(budgets["b"], 0);
    }

    #[test]
    fn three_branches_report_definite_reversal_with_both_neighbors() {
        let center = [[0., 0., 0.], [10., 0., 0.]];
        let displaced = [[0., 0., 0.], [2., 0., 0.04], [8., 0., 0.04], [10., 0., 0.]];
        let b = [[4., 0., -1.], [6., 0., 1.]];
        let c = [[6.02, 0., -1.], [4.02, 0., 1.]];
        let unchanged = |points| proximity::Lane {
            source: points,
            published: points,
            width_m: 1.,
        };
        let requests = RequestBindings::default();
        for (published, expected) in [
            (
                displaced.as_slice(),
                vec![BTreeSet::from(["a".into(), "b".into(), "c".into()])],
            ),
            (center.as_slice(), Vec::new()),
        ] {
            let mut check = Check::new(&[], &requests);
            for (id, points) in [("b", b.as_slice()), ("c", c.as_slice())] {
                let a = proximity::Lane {
                    source: &center,
                    published,
                    width_m: 1.,
                };
                let events = proximity::fixed_events(a, unchanged(points), &mut 10_000).unwrap();
                assert_eq!(events.len(), 1);
                check.anchors("a", ["a", id], &events);
                check.confirm_branch(["a", id]);
            }
            assert_eq!(check.order_conflicts(&mut budget("a")).unwrap(), expected);
        }
    }

    #[test]
    fn rotation_reports_the_nonadjacent_inversion_and_preserves_ordinary_errors() {
        let requests = RequestBindings::default();
        let check = |branches| {
            let mut check = Check::new(&[], &requests);
            // b, c, d, e → c, d, b, e。d 与 b 的反转不在来源相邻对内。
            for (neighbor, source, published) in [
                ("b", 0.2, 0.6),
                ("c", 0.4, 0.2),
                ("d", 0.6, 0.4),
                ("e", 0.8, 0.8),
            ] {
                let event = Meeting {
                    kind: MeetingKind::Crossing,
                    source: [source, 0.5],
                    published: [published, 0.5],
                    source_error: [0.; 2],
                    published_error: [0.; 2],
                };
                check.anchors("a", ["a", neighbor], &[event]);
                if branches {
                    check.confirm_branch(["a", neighbor]);
                }
            }
            check
        };
        assert_eq!(
            check(true).order_conflicts(&mut budget("a")).unwrap(),
            vec![
                BTreeSet::from(["a".into(), "b".into(), "c".into()]),
                BTreeSet::from(["a".into(), "b".into(), "d".into()]),
            ]
        );
        assert!(matches!(
            check(true).finish(&mut budget("a")),
            Err(Error::Validation {
                fault: CheckFault::BranchMeetingsChanged,
                ..
            })
        ));
        let error = check(false).finish(&mut budget("a")).unwrap_err();
        assert!(error.to_string().contains("crossing order reversed"));
        assert_eq!(
            error.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::RecoveredShapeRejected)
        );
        let mut mixed = check(true);
        for (neighbor, source, published) in [("x", 0.2, 0.4), ("y", 0.4, 0.2)] {
            mixed.anchors(
                "a",
                ["z", neighbor],
                &[Meeting {
                    kind: MeetingKind::Crossing,
                    source: [source, 0.5],
                    published: [published, 0.5],
                    source_error: [0.; 2],
                    published_error: [0.; 2],
                }],
            );
        }
        let error = mixed.finish(&mut budget("a")).unwrap_err();
        assert!(error.to_string().contains("z: crossing order reversed"));
        assert_eq!(
            error.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::RecoveredShapeRejected)
        );
    }

    #[test]
    fn eight_independent_reversals_keep_eight_separate_constraints() {
        let center = [[0., 0., 0.], [50., 0., 0.]];
        let center = proximity::Lane {
            source: &center,
            published: &center,
            width_m: 1.,
        };
        let requests = RequestBindings::default();
        let mut check = Check::new(&[], &requests);
        let mut expected = Vec::new();
        for i in 0..8 {
            let x = 2. + f64::from(i) * 5.;
            let anchor = format!("anchor-{i}");
            let moved = format!("moved-{i}");
            for (id, before, after) in [(&anchor, x, x), (&moved, x + 0.02, x - 0.02)] {
                let source = [[before, 0., -1.], [before, 0., 1.]];
                let published = [[after, 0., -1.], [after, 0., 1.]];
                let neighbor = proximity::Lane {
                    source: &source,
                    published: &published,
                    width_m: 1.,
                };
                let events = proximity::fixed_events(center, neighbor, &mut 10_000).unwrap();
                assert_eq!(events.len(), 1);
                check.anchors("center", ["center", id], &events);
                check.confirm_branch(["center", id]);
            }
            expected.push(BTreeSet::from(["center".into(), anchor, moved]));
        }
        assert_eq!(
            check.order_conflicts(&mut budget("center")).unwrap(),
            expected
        );
    }
}
