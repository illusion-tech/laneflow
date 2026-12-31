//! 在两侧都连接同一工况、共用衔接的经过和同组冲突保护。删除也要沿旧侧传播。
use super::Action;
use crate::{
    Cancellation, Error, Execution, FullNetwork, Strategy,
    coverage::target_of,
    request::Reservation,
    scope::{check, storage},
};

struct Node {
    parent: usize,
    rank: u32,
    dirty: bool,
}
struct Groups(Vec<Node>);
impl Groups {
    fn root(&mut self, mut i: usize) -> usize {
        while self.0[i].parent != i {
            let p = self.0[i].parent;
            self.0[i].parent = self.0[p].parent;
            i = p;
        }
        i
    }

    fn connect(&mut self, i: usize, j: usize) {
        let (mut a, mut b) = (self.root(i), self.root(j));
        if a == b {
            return;
        }
        if self.0[a].rank < self.0[b].rank {
            std::mem::swap(&mut a, &mut b);
        }
        self.0[a].rank += u32::from(self.0[a].rank == self.0[b].rank);
        self.0[a].dirty |= self.0[b].dirty;
        self.0[b].parent = a;
    }

    fn attach(&mut self, owner: &mut Option<usize>, index: usize) {
        if let Some(first) = *owner {
            self.connect(first, index);
        } else {
            *owner = Some(index);
        }
    }

    fn join(
        &mut self,
        plan: &FullNetwork<'_>,
        offset: usize,
        edges: usize,
        stop: &Cancellation,
        res: &mut Reservation,
    ) -> Result<(), Error> {
        let mut table = |n| -> Result<Vec<Option<usize>>, Error> {
            res.public::<Option<usize>>(n)?;
            let mut values = storage(n)?;
            for _ in 0..n {
                check(stop)?;
                values.push(None);
            }
            Ok(values)
        };
        let mut ends = table(edges)?;
        let mut protected = table(plan.fleet.len())?;
        for (i, t) in plan.trials.iter().enumerate() {
            check(stop)?;
            let visits = plan.journeys[i].visits;
            // 一次衔接占用两边。包含共同边的两次衔接按共享端点保守合并。
            if visits.len() > 1 {
                for v in visits {
                    check(stop)?;
                    self.attach(&mut ends[v.edge.index()], offset + i);
                }
            }
            if let Strategy::VariableBody(a) = t.strategy
                && a.protected.is_some()
            {
                let owner = plan
                    .fleet
                    .binary_search(&target_of(t))
                    .map_err(|_| Error::InvalidManifest)?;
                self.attach(&mut protected[owner], offset + i);
            }
        }
        Ok(())
    }
}

pub(super) fn propagate(
    old: &FullNetwork<'_>,
    new: &FullNetwork<'_>,
    edge_counts: [usize; 2],
    items: &mut [Execution],
    stop: &Cancellation,
    res: &mut Reservation,
) -> Result<usize, Error> {
    let n = old.trials.len();
    res.public::<Node>(n + items.len())?;
    let mut groups = Groups(storage(n + items.len())?);
    let mut removed = 0;
    for (i, t) in old.trials.iter().enumerate() {
        check(stop)?;
        let dirty = new.trials.binary_search_by_key(&t.key, |x| x.key).is_err();
        removed += usize::from(dirty);
        groups.0.push(Node {
            parent: i,
            rank: 0,
            dirty,
        });
    }
    let mut changed = false;
    for (i, v) in items.iter().enumerate() {
        check(stop)?;
        let dirty = !matches!(v.action, Action::Reused { .. });
        changed |= dirty;
        groups.0.push(Node {
            parent: n + i,
            rank: 0,
            dirty,
        });
        if let Ok(j) = old
            .trials
            .binary_search_by_key(&new.trials[i].key, |x| x.key)
        {
            groups.connect(j, n + i);
        }
    }
    if removed > 0 || changed {
        groups.join(old, 0, edge_counts[0], stop, res)?;
        groups.join(new, n, edge_counts[1], stop, res)?;
        for (i, item) in items.iter_mut().enumerate() {
            check(stop)?;
            let root = groups.root(n + i);
            if groups.0[root].dirty && matches!(item.action, Action::Reused { .. }) {
                item.action = Action::SharedDependency;
            }
        }
    }
    Ok(removed)
}
