//! 只调整同一机动两条失败内边间推算的方向。使用方以完整路网为准。
use super::*;
use geom::recovery::Candidate;

pub(super) fn owner<'a>(
    paths: &'a [ManeuverPath],
    id: &str,
) -> Option<(&'a ManeuverPath, [&'a str; 2])> {
    let owner = paths
        .iter()
        .find(|p| p.internal_edge_ids.iter().any(|e| e == id))?;
    let [first, second] = owner.internal_edge_ids.as_slice() else {
        return None;
    };
    let pair = [first.as_str(), second.as_str()];
    if first == second
        || paths
            .iter()
            .flat_map(path_edges)
            .filter(|edge| pair.contains(edge))
            .count()
            != 2
    {
        return None;
    }
    Some((owner, pair))
}

#[test]
fn a_second_user_of_either_half_disqualifies_both() {
    let path = ManeuverPath {
        id: "p".into(),
        movement_id: "m".into(),
        entry_edge_id: "in".into(),
        exit_edge_id: "out".into(),
        internal_edge_ids: vec!["a".into(), "b".into()],
    };
    let mut paths = vec![path.clone()];
    assert_eq!(owner(&paths, "b").unwrap().1, ["a", "b"]);
    paths.push(ManeuverPath {
        id: "other".into(),
        internal_edge_ids: vec!["b".into()],
        ..path
    });
    assert!(owner(&paths, "a").is_none());
    paths[1].internal_edge_ids.clear();
    paths[1].exit_edge_id = "a".into();
    assert!(owner(&paths, "b").is_none());
}

pub(super) struct Pool<'a> {
    pub ids: [&'a str; 2],
    pub candidates: Vec<[Candidate; 2]>,
}

// 来源和钳制在严格轮与可选轮间相同。连同停止原因一起复用，避免重开预算。
pub(super) type Reviewed<'a> = BTreeMap<&'a str, Result<Vec<[Candidate; 2]>>>;

pub(super) fn propose<'a>(
    geometry: EdgeGeometry<'_>,
    component: &Component<'a>,
    internal: &HashSet<String>,
    id: &str,
    reviewed: &mut Reviewed<'a>,
) -> Result<Option<Pool<'a>>> {
    if geometry.direction != GeometryDirectionProfile::Compact5Deg || geometry.requests.is_none() {
        return Ok(None);
    }
    let Some((path, pair)) = owner(&geometry.full_traffic.maneuver_paths, id) else {
        return Ok(None);
    };
    if !component.paths.contains(path.id.as_str()) {
        return Ok(None);
    }
    let [Some(&first), Some(&second)] = pair.map(|key| component.failed.get(key)) else {
        return Ok(None);
    };
    let ids = [first, second];
    if ids
        .iter()
        .any(|&key| !internal.contains(key) || geometry.approaches.contains(key))
    {
        return Ok(None);
    }
    let [Some(a), Some(b)] = ids.map(|key| geometry.curves.get(key)) else {
        return Ok(None);
    };
    if a.source_end_before_weld.is_some() || b.source_end_before_weld.is_some() {
        return Ok(None);
    }
    let candidates = reviewed.entry(first).or_insert_with(|| {
        geom::recovery::paired::candidates(
            [&a.centerline.points, &b.centerline.points],
            ids.map(|key| {
                [
                    geometry.clamps.at_start(key),
                    geometry.clamps.at_finish(key),
                ]
            }),
        )
    });
    let candidates = candidates.as_ref().map_err(|e| {
        let fault = match e.rejection() {
            (crate::RejectionCode::RecoveryBudget, _) => CheckFault::RecoveredShapeBudget,
            _ => CheckFault::RecoveredShapeRejected,
        };
        mismatch(fault, first, &format!("paired turn: {e}"))
    })?;
    Ok((!candidates.is_empty()).then(|| Pool {
        ids,
        candidates: candidates.clone(),
    }))
}
