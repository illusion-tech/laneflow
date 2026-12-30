//! 先按真实冲突区划分普通流，再按区的两侧解析让行目标。借道方的关系只由几何派生。
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, PartialEq)]
pub(super) struct Flow {
    pub path: usize,
    pub local: usize,
    pub passages: Vec<(usize, usize)>,
    pub priority: i32,
    pub targets: Vec<usize>,
}
impl Flow {
    pub fn key(&self) -> String {
        format!("flow-{}-{}", self.path, self.local)
    }
    pub fn gap(&self) -> Option<String> {
        (!self.targets.is_empty()).then(|| format!("gap-{}", self.path))
    }
}

impl Junction {
    pub(super) fn check_streams(&self, budget: &mut Budget) -> Result<()> {
        let n = self.paths.len();
        if self.ordinary_streams.len() > n * (n - 1) || self.gap_overrides.len() > n {
            return Err(Failure::Missing("流或间隙数量"));
        }
        for s in &self.ordinary_streams {
            if s.path >= n
                || s.priority <= 0
                || !matches!(
                    self.paths[s.path].shape,
                    Shape::Straight | Shape::OrdinaryRight { .. }
                )
                || s.partners.is_empty()
                || s.partners.len() >= n
                || s.yield_to.len() > s.partners.len()
            {
                return Err(Failure::Missing("普通流划分"));
            }
            budget.charge(
                s.path,
                1 + s.partners.len() as u64 + s.yield_to.len() as u64,
            )?;
        }
        Ok(())
    }

    pub(super) fn gap(&self, path: usize) -> [u32; 3] {
        self.gap_overrides
            .get(&path)
            .copied()
            .unwrap_or(self.gaps_ms)
    }
}

pub(super) fn build(j: &Junction, zones: &[Zone], budget: &mut Budget) -> Result<Vec<Flow>> {
    let n = j.paths.len();
    let borrowed = |i: usize| matches!(j.paths[i].shape, Shape::Right { .. });
    let mut sides = vec![BTreeMap::new(); n];
    for (z, zone) in zones.iter().enumerate() {
        for (side, &i) in zone.pair.iter().enumerate() {
            sides[i].insert(zone.pair[1 - side], (z, side));
        }
    }
    let mut groups = vec![Vec::new(); n];
    for s in &j.ordinary_streams {
        groups[s.path].push(s);
    }
    let mut flows = Vec::new();
    let mut owners = vec![[None; 2]; zones.len()];
    let mut yields = Vec::new();
    for (i, mut remaining) in sides.into_iter().enumerate() {
        budget.charge(i, 1 + remaining.len() as u64)?;
        let start = flows.len();
        let mut add = |priority, passages: Vec<(usize, usize)>, targets: Vec<(usize, usize)>| {
            for &(z, side) in &passages {
                owners[z][side] = Some(flows.len());
            }
            flows.push(Flow {
                path: i,
                local: flows.len() - start,
                passages,
                priority,
                targets: Vec::new(),
            });
            yields.push(targets);
        };
        if groups[i].is_empty() {
            if !remaining.is_empty() {
                let targets = remaining
                    .iter()
                    .filter_map(|(&k, &side)| (borrowed(i) && !borrowed(k)).then_some(side))
                    .collect();
                add(
                    i32::from(!borrowed(i)),
                    remaining.into_values().collect(),
                    targets,
                );
            }
            continue;
        }
        for s in &groups[i] {
            let mut requested = s.yield_to.iter().copied().collect::<BTreeSet<_>>();
            let mut passages = Vec::new();
            let mut targets = Vec::new();
            for k in &s.partners {
                let side = remaining
                    .remove(k)
                    .ok_or(Failure::Missing("普通流冲突区重复或不存在"))?;
                passages.push(side);
                if requested.remove(k) && !borrowed(*k) {
                    targets.push(side);
                }
            }
            if targets.len() != s.yield_to.len() {
                return Err(Failure::Missing("普通流让行目标"));
            }
            add(s.priority, passages, targets);
        }
        if !remaining.is_empty() {
            return Err(Failure::Missing("普通流漏区"));
        }
    }
    let mut unused = j.gap_overrides.clone();
    for (flow, targets) in flows.iter_mut().zip(yields) {
        for (z, side) in targets {
            flow.targets
                .push(owners[z][1 - side].ok_or(Failure::Stale)?);
            unused.remove(&flow.path);
        }
    }
    if !unused.is_empty() {
        return Err(Failure::Missing("无目标的间隙"));
    }
    Ok(flows)
}
