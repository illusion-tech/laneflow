//! 原程序建立不了到达站位对应的外部车道：严格候选和完整使用方的对照。
use super::*;
use crate::output::model::LaneEdge;

/// 原程序可编译但在到达点上建立不了站位对应时，尝试严格候选。
///
/// 这样的车道都有折点，到达点落在倒圆的圆弧里、离来源超过到达精度；有折点的车道不在
/// 共享走廊里，各条车道独立选取。候选在到达点上须能建立对应，并且与同一批使用方的
/// 固定几何一起编译、读回后，其余车道的切点和几何都不变。
///
/// 这是在已经能发布的原程序之外另找一份程序。使用方取不出、候选生成失败、试编或读回
/// 不通过，都只表示没有合格候选，原程序照常发布，不让本来能完成的转换失败。
pub(super) fn qualify_unmapped(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    edge: &LaneEdge,
    selected: &Programs,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) -> Option<Selection> {
    let id = edge.id.as_str();
    if edge.road.is_none() || !edge.passenger.allowed || internal.contains(id) {
        return None;
    }
    let fractions = geometry.arrival_requests(edge, arrivals);
    if fractions.is_empty() {
        return None;
    }
    let Ok(original) = geometry.repair(id) else {
        return None;
    };
    let spatial = geometry.curves[id];
    if geometry
        .arrival_stations(edge, arrivals, &original.program)
        .is_some()
    {
        return None;
    }
    let users =
        recovery::arrival_users(traffic, id, geometry, |id| selected.contains_key(id)).ok()?;
    let fixed = users
        .lane_graph
        .edges
        .iter()
        .map(|e| e.id.as_str())
        .filter(|&e| e != id)
        .collect::<BTreeSet<_>>();
    let run = |choices: &Programs| {
        compile_graph(
            &users,
            EdgeGeometry {
                arrival_programs: Some(&Plan::new(choices)),
                ..geometry
            },
            None,
            &[],
            &RecoveryMode::Network,
            internal,
            arrivals,
        )
    };
    let (baseline, baseline_cuts) = run(selected).ok()?;
    let control = recovery::FixedGeometry::read(&users, &fixed, &baseline, &baseline_cuts).ok()?;
    let pool = geom::recovery::external::candidates_for_profile(
        spatial,
        [geometry.clamps.at_start(id), geometry.clamps.at_finish(id)],
        geometry.direction,
        fractions.iter().copied(),
        geom::recovery::external::Placement {
            locate: &|curve| geometry.locate_strict_candidate(edge, arrivals, &curve.program),
            stations: &|program| geometry.arrival_stations(edge, arrivals, program),
        },
    )
    .ok()?;
    let mut trial = selected.clone();
    for candidate in pool.candidates {
        trial.insert(
            id.to_owned(),
            Selection {
                repaired: candidate.repaired,
                measurement: Box::new(candidate.observation),
            },
        );
        let Ok((artifact, cuts)) = run(&trial) else {
            continue;
        };
        if fixed
            .iter()
            .any(|lane| cuts.lane(lane) != baseline_cuts.lane(lane))
            || recovery::FixedGeometry::read(&users, &fixed, &artifact, &cuts)
                .map_or(true, |read| read != control)
        {
            continue;
        }
        return trial.remove(id);
    }
    None
}
