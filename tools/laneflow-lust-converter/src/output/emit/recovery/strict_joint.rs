//! 初次整件读回出现分支反证时，只从当时已经通过逐边资格的普通严格池改选。

use super::*;
use geom::recovery::Candidate;

#[derive(Default)]
pub(in crate::output::emit) struct StrictJoint {
    original: BTreeMap<String, Saved>,
    used: Vec<usize>,
}

struct Saved {
    searches: Vec<usize>,
    pool: Vec<Candidate>,
}

pub(super) struct Trial<'a> {
    pub(super) used: usize,
    pub(super) pools: Vec<(&'a str, Vec<Candidate>)>,
    pub(super) violations: Vec<BTreeSet<&'a str>>,
}

fn ordinary(candidate: &Candidate) -> bool {
    let o = &candidate.observation;
    !o.strict_branch && o.source_deviation.is_none() && !geom::recovery::paired::is_paired(o)
}

fn same(a: &Candidate, b: &Candidate) -> bool {
    a.observation == b.observation
        && a.repaired.program == b.repaired.program
        && a.repaired.quantized_arc_meters == b.repaired.quantized_arc_meters
}

#[derive(Default)]
pub(super) struct Pending(BTreeMap<String, Vec<Candidate>>);

impl Pending {
    /// 只在本轮全部失败内边已固定为原严格赢家时暂存反证。
    /// 若内边仍在枚举，原搜索可能自行消除交会变化，不能提前选定外边。
    pub(super) fn frozen_alternatives<'a>(
        &self,
        collected: &BTreeMap<&'a str, Vec<Candidate>>,
        internal: &HashSet<String>,
    ) -> BTreeSet<&'a str> {
        let mut alternatives = BTreeSet::new();
        for (&id, pool) in collected {
            if !internal.contains(id) {
                continue;
            }
            let [winner] = pool.as_slice() else {
                return BTreeSet::new();
            };
            let Some(original) = self.0.get(id) else {
                return BTreeSet::new();
            };
            if !original.iter().any(|p| same(p, winner)) {
                return BTreeSet::new();
            }
            if original
                .iter()
                .any(|p| p.repaired.program != winner.repaired.program)
            {
                alternatives.insert(id);
            }
        }
        alternatives
    }

    pub(super) fn remember(
        &mut self,
        id: &str,
        augmented_ends: Option<[bool; 2]>,
        pool: &[Candidate],
    ) {
        // 在冻结或配对前逐边核对出处。对允许追加端向备选的池，保守地整池禁用联选。
        if !augmented_ends.unwrap_or_default().contains(&true)
            && !pool.is_empty()
            && pool.iter().all(ordinary)
        {
            self.0.insert(id.to_owned(), pool.to_vec());
        }
    }
}

impl StrictJoint {
    // 在原分量全部轮次完成时统一记账，包含冻结邻边后的显式重试。
    // 同一池可能参与多次初选，同次初选也可能提供多条可重选边。
    pub(super) fn commit(
        &mut self,
        mut pending: Pending,
        selected: &BTreeMap<String, Candidate>,
        used: usize,
    ) -> Result<()> {
        // 另一条内边独立失败时，本边在成功轮中可能已被配对替换。
        pending
            .0
            .retain(|id, _| selected.get(id).is_none_or(ordinary));
        for (id, pool) in &pending.0 {
            if !selected
                .get(id)
                .is_some_and(|c| pool.iter().any(|p| same(c, p)))
            {
                return Err(mismatch(id, "original strict winner"));
            }
            if let Some(old) = self.original.get(id)
                && (old.pool.len() != pool.len()
                    || !old.pool.iter().zip(pool).all(|(a, b)| same(a, b)))
            {
                return Err(mismatch(id, "original strict pools"));
            }
        }
        for (id, pool) in pending.0 {
            self.original.entry(id).or_insert(Saved {
                searches: Vec::new(),
                pool,
            });
        }
        let index = self.used.len();
        let mut tracked = false;
        for id in selected.keys() {
            if let Some(saved) = self.original.get_mut(id) {
                saved.searches.push(index);
                tracked = true;
            }
        }
        if tracked {
            self.used.push(used);
        }
        Ok(())
    }

    fn spent(&self, variables: &BTreeMap<&str, &[usize]>, component: &Component<'_>) -> usize {
        component
            .edges
            .iter()
            .filter_map(|id| variables.get(id))
            .flat_map(|indices| indices.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|index| self.used[index])
            .fold(0usize, usize::saturating_add)
    }

    pub(in crate::output::emit) fn select(
        &self,
        traffic: &TrafficPackage,
        geometry: EdgeGeometry<'_>,
        internal: &HashSet<String>,
        arrivals: &Arrivals,
        recovered: &BTreeMap<String, Candidate>,
        violations: &[BTreeSet<String>],
    ) -> Result<BTreeMap<String, Candidate>> {
        let ids: BTreeSet<_> = traffic
            .lane_graph
            .edges
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        let mut variables = BTreeMap::new();
        let mut issues = Vec::new();
        for pair in violations {
            let mut mutable = BTreeSet::new();
            for name in pair {
                let &id = ids.get(name.as_str()).ok_or_else(|| {
                    Error::SumoModel(format!("{name}: missing strict branch participant"))
                })?;
                let Some(saved) = self.original.get(id) else {
                    continue;
                };
                let current = recovered
                    .get(id)
                    .filter(|c| {
                        !saved.searches.is_empty()
                            && internal.contains(id)
                            && ordinary(c)
                            && saved.pool.iter().any(|p| same(c, p))
                    })
                    .ok_or_else(|| {
                        Error::SumoModel(format!("{id}: missing original strict selection"))
                    })?;
                if saved
                    .pool
                    .iter()
                    .any(|p| p.repaired.program != current.repaired.program)
                {
                    variables.insert(id, saved.searches.as_slice());
                    mutable.insert(id);
                }
            }
            if mutable.is_empty() {
                return Err(Error::SumoModel(format!(
                    "strict branch recovery {pair:?}: retained_pool_rejected: no alternative strict program"
                )));
            }
            issues.push(mutable);
        }
        let groups = components(
            &variables,
            &issues,
            |id| {
                geometry.native_rejection(id).is_some()
                    || recovered.get(id).is_some_and(|c| !ordinary(c))
            },
            |component, added| shape::include_neighbors(traffic, geometry, component, added),
        )?;
        let corridors = corridors::parallel_groups(
            &traffic.lane_graph.edges,
            geometry.curves,
            geometry.clamps,
            geometry.pinned_layout,
            arrivals,
        )?;
        let mut selected = recovered.clone();
        for component in groups {
            let violations = issues
                .iter()
                .filter(|pair| !pair.is_disjoint(&component.edges))
                .cloned()
                .collect::<Vec<_>>();
            let mut pools = Vec::new();
            for &id in &component.edges {
                let Some(current) = recovered.get(id) else {
                    continue;
                };
                let pool = if variables.contains_key(id) {
                    let must_change = violations
                        .iter()
                        .any(|pair| pair.len() == 1 && pair.contains(id));
                    options(current, &self.original[id].pool, must_change)
                } else {
                    vec![current.clone()]
                };
                pools.push((id, pool));
            }
            let trial = Trial {
                used: self.spent(&variables, &component),
                pools,
                violations,
            };
            selected.extend(assignments::qualify_joint(
                traffic, geometry, internal, arrivals, &corridors, component, trial,
            )?);
        }
        Ok(selected)
    }
}

fn options(current: &Candidate, original: &[Candidate], must_change: bool) -> Vec<Candidate> {
    let mut pool = Vec::new();
    if !must_change {
        pool.push(current.clone());
    }
    for c in original {
        if c.repaired.program == current.repaired.program {
            continue;
        }
        let mut changed = c.clone();
        changed.observation.strict_branch = true;
        pool.push(changed);
    }
    pool
}

// 可变边若共用原预算、共同参与反证或出现在彼此的完整验收范围内，必须同时选型。
// 两组只共享固定对照时可以独立求解。空间依赖可能单向，后发现的一侧合并此前的组。
fn components<'a>(
    variables: &BTreeMap<&'a str, &[usize]>,
    issues: &[BTreeSet<&'a str>],
    fixed_active: impl Fn(&str) -> bool,
    mut expand: impl FnMut(Component<'a>, &BTreeSet<&'a str>) -> Result<Component<'a>>,
) -> Result<Vec<Component<'a>>> {
    let mut related: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    let mut owners = BTreeMap::new();
    for (&id, &indices) in variables {
        for &index in indices {
            if let Some(previous) = owners.insert(index, id) {
                related.entry(previous).or_default().insert(id);
                related.entry(id).or_default().insert(previous);
            }
        }
    }
    for pair in issues {
        for &id in pair {
            related.entry(id).or_default().extend(pair);
        }
    }
    let mut groups: BTreeMap<&str, Component<'a>> = BTreeMap::new();
    let mut assigned = BTreeMap::new();
    for &seed in variables.keys() {
        if assigned.contains_key(seed) {
            continue;
        }
        let mut component = Component::default();
        let mut seen = BTreeSet::new();
        let mut added = BTreeSet::from([seed]);
        while !added.is_empty() {
            seen.extend(added.iter().copied());
            component = expand(component, &added)?;
            for &id in &added {
                if let Some(previous) = assigned.get(id).and_then(|old| groups.remove(*old)) {
                    seen.extend(
                        previous
                            .edges
                            .iter()
                            .copied()
                            .filter(|id| variables.contains_key(id) || fixed_active(id)),
                    );
                    component.edges.extend(previous.edges);
                    component.paths.extend(previous.paths);
                    component.failed.extend(previous.failed);
                    component.groups.extend(previous.groups);
                }
            }
            added = component
                .edges
                .iter()
                .copied()
                .filter(|id| variables.contains_key(id) || fixed_active(id))
                .chain(
                    added
                        .iter()
                        .flat_map(|id| related.get(id).into_iter().flatten().copied()),
                )
                .filter(|id| !seen.contains(id))
                .collect();
        }
        for &id in &component.edges {
            if variables.contains_key(id) {
                assigned.insert(id, seed);
            }
        }
        groups.insert(seed, component);
    }
    Ok(groups.into_values().collect())
}

#[cfg(test)]
mod tests;
