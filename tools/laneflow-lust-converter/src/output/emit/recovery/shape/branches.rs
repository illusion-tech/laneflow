//! 由完整来源机动确定分合流。外边接点的邻近检查无法覆盖同一转弯的另一端。
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Side {
    Split,
    Merge,
}

impl Side {
    fn present(self, ends: meetings::Ends) -> bool {
        match self {
            Self::Split => ends.split,
            Self::Merge => ends.merge,
        }
    }
}

// 键是公共车道以及它的哪一端。相邻两边可来自直连机动或多内边的中间接点。
type Link<'a> = ((Side, &'a str), &'a str, &'a [String]);

fn links(path: &ManeuverPath) -> impl Iterator<Item = Link<'_>> {
    let internal = &path.internal_edge_ids;
    path_edges(path)
        .zip(path_edges(path).skip(1))
        .enumerate()
        .flat_map(move |(i, (a, b))| {
            let next = if i == internal.len() {
                std::slice::from_ref(&path.exit_edge_id)
            } else {
                &internal[i..]
            };
            let prev = if i == 0 {
                std::slice::from_ref(&path.entry_edge_id)
            } else {
                &internal[..i]
            };
            [((Side::Split, a), b, next), ((Side::Merge, b), a, prev)]
        })
}

#[derive(Default)]
struct Group<'a> {
    /// 受影响分支及负责这项检查的恢复边。
    active: BTreeMap<&'a str, &'a str>,
    /// 借用各使用方的内边序列，避免为每个接点复制整条机动。
    all: BTreeMap<&'a str, Vec<&'a [String]>>,
}

fn members<'a>(tails: &[&'a [String]], remaining: &mut usize) -> Option<BTreeSet<&'a str>> {
    let mut result = BTreeSet::new();
    for &tail in tails {
        *remaining = remaining.checked_sub(tail.len())?;
        result.extend(tail.iter().map(String::as_str));
    }
    Some(result)
}

pub(super) struct Branches<'a> {
    groups: BTreeMap<(Side, &'a str), Group<'a>>,
    paths: BTreeMap<&'a str, &'a ManeuverPath>,
}

/// 只标记同一机动的分支端，不给作为对照的另一侧增加候选。
pub(in crate::output::emit::recovery) fn branch_ends<'a>(
    full: &'a [ManeuverPath],
    roads: &BTreeSet<&str>,
) -> BTreeMap<&'a str, [bool; 2]> {
    let mut ends = BTreeMap::new();
    if !roads.is_empty() {
        let branches = Branches::new(full, |id| roads.contains(id));
        for ((side, _), group) in branches.groups {
            let i = usize::from(side == Side::Merge);
            for &id in group.active.keys() {
                ends.entry(id).or_insert([false; 2])[i] = true;
            }
        }
    }
    ends
}

impl<'a> Branches<'a> {
    pub(super) fn new(full: &'a [ManeuverPath], changed: impl Fn(&str) -> bool) -> Self {
        let mut groups = BTreeMap::<_, Group>::new();
        for path in full {
            let Some(owner) = path_edges(path).filter(|id| changed(id)).min() else {
                continue;
            };
            for (end, branch, _) in links(path) {
                let active = &mut groups.entry(end).or_default().active;
                let selected = active.entry(branch).or_insert(owner);
                *selected = (*selected).min(owner);
            }
        }
        // 只展开有受影响分支的接点。对照机动另一端的无关路口不再递归展开。
        let mut paths = BTreeMap::new();
        for path in full {
            for (end, branch, tail) in links(path) {
                if let Some(group) = groups.get_mut(&end) {
                    group.all.entry(branch).or_default().push(tail);
                    paths.insert(path.id.as_str(), path);
                }
            }
        }
        groups.retain(|_, group| group.all.len() > 1);
        Self { groups, paths }
    }

    pub(super) fn users<'b>(&self, local: &'b [ManeuverPath]) -> Result<BTreeSet<&'b str>> {
        let mut users = BTreeSet::new();
        for path in local {
            let id = path.id.as_str();
            let Some(original) = self.paths.get(id) else {
                continue;
            };
            if !users.insert(id)
                || path.movement_id != original.movement_id
                || !path_edges(path).eq(path_edges(original))
            {
                return Err(mismatch(
                    CheckFault::RecoveryInputInconsistent,
                    id,
                    "split or merge maneuver",
                ));
            }
        }
        if let Some(&id) = self.paths.keys().find(|id| !users.contains(**id)) {
            return Err(missing_neighbor(id, "missing split or merge maneuver"));
        }
        Ok(users)
    }

    fn compares(&self, ids: [&str; 2], remaining: &mut usize) -> Option<bool> {
        // 查询一对失败边，不先展开所有分支的笛卡尔积。
        // 记录前面各臂是否包含目标边，以及该臂是否参加本轮核验。
        for group in self.groups.values() {
            let mut seen = [false; 2];
            let mut seen_active = [false; 2];
            for (&arm, tails) in &group.all {
                let mut found = [false; 2];
                for tail in tails {
                    *remaining = remaining.checked_sub(tail.len())?;
                    for id in *tail {
                        found[0] |= id == ids[0];
                        found[1] |= id == ids[1];
                    }
                }
                let active = group.active.contains_key(arm);
                for (i, found) in found.into_iter().enumerate() {
                    let j = 1 - i;
                    if found && (seen_active[j] || active && seen[j]) {
                        return Some(true);
                    }
                }
                for (i, found) in found.into_iter().enumerate() {
                    seen[i] |= found;
                    seen_active[i] |= active && found;
                }
            }
        }
        Some(false)
    }

    pub(super) fn neighbor_error(
        &self,
        ids: [&str; 2],
        traces: [&Trace; 2],
        error: proximity::Rejection,
        remaining: &mut usize,
    ) -> Error {
        let [a, b] = ids;
        if matches!(
            error,
            proximity::Rejection::Unproven
                | proximity::Rejection::NewOverlap
                | proximity::Rejection::ChangedMeetings
        ) && self.compares(ids, remaining) == Some(true)
            && matches!(
                proximity::fixed_events(traces[0].view(), traces[1].view(), remaining),
                Err(proximity::Rejection::ChangedMeetings)
            )
        {
            return CheckFault::BranchMeetingsChanged
                .at([a, b], format!("{a}: neighbor {b}: ChangedMeetings"));
        }
        mismatch(
            CheckFault::RecoveredShapeRejected,
            a,
            &format!("neighbor {b}: {error:?}"),
        )
    }

    pub(super) fn check(
        &self,
        traces: &BTreeMap<&str, Trace>,
        budgets: &mut BTreeMap<String, usize>,
        topology: &mut meetings::Check<'_>,
    ) -> Result<()> {
        self.walk(traces, budgets, topology, None)
    }

    /// 首次严格选型收齐有反证的边对。缺使用方、证明不足和超预算仍直接拒绝。
    pub(super) fn conflicts(
        &self,
        traces: &BTreeMap<&str, Trace>,
        budgets: &mut BTreeMap<String, usize>,
        topology: &mut meetings::Check<'_>,
    ) -> Result<Vec<BTreeSet<String>>> {
        let mut clashes = BTreeSet::new();
        self.walk(traces, budgets, topology, Some(&mut clashes))?;
        Ok(clashes.into_iter().map(BTreeSet::from).collect())
    }

    fn walk(
        &self,
        traces: &BTreeMap<&str, Trace>,
        budgets: &mut BTreeMap<String, usize>,
        topology: &mut meetings::Check<'_>,
        mut clashes: Option<&mut BTreeSet<[String; 2]>>,
    ) -> Result<()> {
        for (&(side, stem), group) in &self.groups {
            for (&a, &owner) in &group.active {
                let remaining = budgets.get_mut(owner).ok_or_else(|| {
                    mismatch(
                        CheckFault::RecoveryInputInconsistent,
                        owner,
                        "missing branch budget",
                    )
                })?;
                let exhausted = || {
                    mismatch(
                        CheckFault::RecoveredShapeBudget,
                        owner,
                        "branch work budget exhausted",
                    )
                };
                let left = members(&group.all[a], remaining).ok_or_else(exhausted)?;
                for (&b, tails) in &group.all {
                    if a == b || b < a && group.active.contains_key(b) {
                        continue;
                    }
                    let right = members(tails, remaining).ok_or_else(exhausted)?;
                    for &u in &left {
                        *remaining = remaining.checked_sub(right.len()).ok_or_else(exhausted)?;
                        for &v in &right {
                            if u == v {
                                continue;
                            }
                            let [Some(x), Some(y)] = [u, v].map(|id| traces.get(id)) else {
                                return Err(mismatch(
                                    CheckFault::RecoveredShapeRejected,
                                    stem,
                                    "missing split or merge geometry",
                                ));
                            };
                            let common = u == a && v == b;
                            if !common && !x.bounds.intersects(y.bounds) {
                                continue;
                            }
                            let ends = match (
                                compare(owner, [u, v], [x, y], remaining, topology),
                                clashes.as_deref_mut(),
                            ) {
                                (
                                    Err(Error::Validation {
                                        fault: CheckFault::BranchMeetingsChanged,
                                        ..
                                    }),
                                    Some(clashes),
                                ) => {
                                    clashes.insert([u.min(v).to_owned(), u.max(v).to_owned()]);
                                    continue;
                                }
                                (result, _) => result?,
                            };
                            if common && !side.present(ends) {
                                return Err(mismatch(
                                    CheckFault::RecoveredShapeRejected,
                                    stem,
                                    "missing common split or merge endpoint",
                                ));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn compare(
    owner: &str,
    ids: [&str; 2],
    traces: [&Trace; 2],
    remaining: &mut usize,
    topology: &mut meetings::Check<'_>,
) -> Result<meetings::Ends> {
    let [a, b] = ids;
    if let Some(ends) = topology.recorded(a, b) {
        topology.confirm_branch(ids);
        return Ok(ends);
    }
    let [x, y] = traces.map(Trace::view);
    let events = proximity::fixed_events(x, y, remaining).map_err(|error| {
        let reason = format!("split or merge {b}: {error:?}");
        if error == proximity::Rejection::ChangedMeetings {
            CheckFault::BranchMeetingsChanged.at([a, b], format!("{a}: {reason}"))
        } else {
            mismatch(CheckFault::RecoveredShapeRejected, a, &reason)
        }
    })?;
    let ends = topology.anchors(owner, ids, &events);
    topology.confirm_branch(ids);
    Ok(ends)
}

#[cfg(test)]
mod tests;
