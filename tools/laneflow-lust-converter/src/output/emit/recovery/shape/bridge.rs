//! 将隔一条短边的局部路幅接触归属到两个有向接点。
use super::*;
use crate::output::report::BridgeReadback;
use proximity::Rejection;

// 离开 first 和进入 last 的机动各须唯一。中间边可以是单条机动内的内边，
// 也可以是前一机动的出口、后一机动的入口。只使用本地子集无法确认唯一性。
fn connection<'a>(
    paths: &'a [ManeuverPath],
    first: &str,
    last: &str,
) -> Option<(&'a str, [&'a str; 2])> {
    let mut leave = paths
        .iter()
        .filter(|p| p.entry_edge_id == first || p.internal_edge_ids.iter().any(|id| id == first));
    let mut enter = paths
        .iter()
        .filter(|p| p.exit_edge_id == last || p.internal_edge_ids.iter().any(|id| id == last));
    let a = leave.next()?;
    let b = enter.next()?;
    if leave.next().is_some() || enter.next().is_some() {
        return None;
    }
    let middle = if a.id == b.id {
        let [middle] = a.internal_edge_ids.as_slice() else {
            return None;
        };
        if a.entry_edge_id != first || a.exit_edge_id != last {
            return None;
        }
        middle
    } else {
        if a.internal_edge_ids.last()? != first
            || b.internal_edge_ids.first()? != last
            || a.exit_edge_id != b.entry_edge_id
        {
            return None;
        }
        &a.exit_edge_id
    };
    if middle == first
        || middle == last
        || paths.iter().any(|p| {
            path_edges(p).filter(|id| *id == middle).count()
                != usize::from(p.id == a.id || p.id == b.id)
        })
    {
        return None;
    }
    Some((middle, [&a.id, &b.id]))
}

pub(super) fn check(
    [x, y]: [&str; 2],
    traces: &BTreeMap<&str, Trace>,
    local: &TrafficPackage,
    full: &TrafficPackage,
    shared: &HashSet<&str>,
    remaining: &mut usize,
) -> std::result::Result<(proximity::Comparison, BridgeReadback), Rejection> {
    // 环形道路在两端都可能接续。几何证明要求接触域唯一且位于指定的两端。
    for (first, last) in [(x, y), (y, x)] {
        let Some((middle, paths)) = connection(&local.maneuver_paths, first, last) else {
            continue;
        };
        let edges = [first, middle, last];
        if edges
            .iter()
            .any(|id| shared.contains(id) || !traces.contains_key(id))
            || connection(&full.maneuver_paths, first, last) != Some((middle, paths))
        {
            continue;
        }
        let lanes = edges.map(|id| traces[id].view());
        match proximity::through(lanes, remaining) {
            Ok(check) => {
                return Ok((
                    check,
                    BridgeReadback {
                        edges: edges.map(str::to_owned),
                        paths: paths.map(str::to_owned),
                    },
                ));
            }
            Err(Rejection::Unproven) => {}
            Err(e) => return Err(e),
        }
    }
    Err(Rejection::Unproven)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(id: &str, entry: &str, inner: &str, exit: &str) -> ManeuverPath {
        ManeuverPath {
            id: id.into(),
            movement_id: id.into(),
            entry_edge_id: entry.into(),
            internal_edge_ids: vec![inner.into()],
            exit_edge_id: exit.into(),
        }
    }

    #[test]
    fn both_contacts_need_unique_source_users() {
        let pair = [path("p", "a", "i", "b"), path("q", "b", "j", "c")];
        assert_eq!(connection(&pair, "a", "b"), Some(("i", ["p", "p"])));
        assert_eq!(connection(&pair, "i", "j"), Some(("b", ["p", "q"])));
        assert_eq!(connection(&pair, "j", "i"), None);
        assert_eq!(connection(&pair[..1], "i", "j"), None);
        let mut full = pair.to_vec();
        full.push(path("branch", "d", "k", "b"));
        assert_eq!(connection(&full, "a", "b"), None);
        assert_eq!(connection(&full, "i", "j"), None);
    }
}
