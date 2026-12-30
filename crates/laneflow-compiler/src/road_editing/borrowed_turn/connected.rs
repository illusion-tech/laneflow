//! 两端的作者端口各自保留边界、预留和内部边。外部边只由上游出口发射一次。

use super::*;
use std::collections::BTreeSet;

impl Junction {
    pub(super) fn owner(&self, path: usize) -> u32 {
        self.roads[self.paths[path].entry].junction
    }

    pub(super) fn key(owner: u32) -> String {
        format!("junction-{owner}")
    }
}

pub(super) struct Links {
    origin: Vec<usize>,
    destination: Vec<usize>,
}

impl Links {
    pub fn origin(&self, road: usize) -> usize {
        self.origin[road]
    }

    pub fn destination(&self, road: usize) -> usize {
        self.destination[road]
    }

    pub fn shared(&self, road: usize) -> bool {
        self.origin(road) != self.destination(road)
    }

    // 路径已核对下标和每个端点的唯一角色。先验证端口配对，再验证所有路口连通。
    pub fn build(j: &Junction, entry: &[bool], budget: &mut Budget) -> Result<Self> {
        let n = j.roads.len();
        let mut links = Self {
            origin: (0..n).collect(),
            destination: (0..n).collect(),
        };
        for &Connection { exit, entry: inlet } in &j.connections {
            budget.charge(exit, 1 + 2 * j.paths.len() as u64)?;
            let a = j.roads.get(exit).ok_or(Failure::Topology(exit))?;
            let b = j.roads.get(inlet).ok_or(Failure::Topology(inlet))?;
            let direction = a.heading.vector();
            if entry[exit]
                || !entry[inlet]
                || links.shared(exit)
                || links.shared(inlet)
                || a.junction == b.junction
                || a.corridor != b.corridor
                || a.heading != b.heading
                || a.speed_mm_s != b.speed_mm_s
                || a.outside_mm != b.outside_mm
                || (0..2).any(|axis| {
                    i64::from(a.boundary_mm[axis])
                        + direction[axis] as i64 * i64::from(a.outside_mm)
                        != i64::from(b.boundary_mm[axis])
                })
            {
                return Err(Failure::Topology(inlet));
            }
            // 两端均须有覆盖道路全部设计车型的直线扫过。不能用较小车的包络代替。
            for (road, incoming) in [(exit, false), (inlet, true)] {
                if !j.paths.iter().any(|m| {
                    (if incoming { m.entry } else { m.exit }) == road
                        && m.vehicle == j.design.default_vehicle
                }) {
                    return Err(Failure::ConnectionCoverage(road));
                }
            }
            links.origin[inlet] = exit;
            links.destination[exit] = inlet;
        }
        let mut reached = BTreeSet::from([j.id]);
        loop {
            let before = reached.len();
            budget.charge(0, j.connections.len() as u64)?;
            for c in &j.connections {
                let owners = [c.exit, c.entry].map(|r| j.roads[r].junction);
                if owners.iter().any(|o| reached.contains(o)) {
                    reached.extend(owners);
                }
            }
            if reached.len() == before {
                break;
            }
        }
        if let Some(i) = j.roads.iter().position(|r| !reached.contains(&r.junction)) {
            return Err(Failure::Topology(i));
        }
        for (n, a) in j.accesses.iter().enumerate() {
            if j.corridor_crossing != Some(n) && a.sides.iter().any(|&(i, ..)| links.shared(i)) {
                return Err(Failure::Missing("连接车道上的设施尚未核对两端里程"));
            }
        }
        Ok(links)
    }
}
