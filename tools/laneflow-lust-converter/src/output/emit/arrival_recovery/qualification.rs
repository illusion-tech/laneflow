//! 原程序建立不了到达站位对应的独立外部车道：严格候选和完整使用方的对照。
use super::*;
use crate::output::model::LaneEdge;

/// 原程序可编译但无法建立站位对应时，在独立外边上尝试严格候选。
pub(super) fn qualify_unmapped(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    edge: &LaneEdge,
    selected: &Programs,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) -> Result<Option<Selection>> {
    let id = edge.id.as_str();
    let Some(road) = edge.road.as_ref() else {
        return Ok(None);
    };
    let Some(requests) = arrivals.roads.get(road) else {
        return Ok(None);
    };
    if !edge.passenger.allowed
        || internal.contains(id)
        || traffic
            .lane_graph
            .edges
            .iter()
            .any(|e| e.id != id && e.road.as_ref() == Some(road))
    {
        return Ok(None);
    }
    let interval = geometry.source_interval(edge);
    let fractions = || {
        requests
            .vehicles_at
            .keys()
            .copied()
            .filter_map(|mm| arrival::source_fraction(mm, interval))
            .filter(|&fraction| fraction > 0.0)
    };
    if fractions().next().is_none() {
        return Ok(None);
    }
    let Ok(original) = geometry.repair(id) else {
        return Ok(None);
    };
    let spatial = geometry.curves[id];
    let located = |program: &re::RoadEditingCurveProgram| {
        arrival::StationMap::locate(spatial, program, 0., fractions().collect()).is_some()
    };
    if located(&original.program) {
        return Ok(None);
    }
    let users = recovery::arrival_users(traffic, id, geometry, |id| selected.contains_key(id))?;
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
    let Ok((baseline, baseline_cuts)) = run(selected) else {
        return Ok(None);
    };
    let control = recovery::FixedGeometry::read(&users, &fixed, &baseline, &baseline_cuts)?;
    let pool = geom::recovery::external::candidates_for_profile(
        spatial,
        [geometry.clamps.at_start(id), geometry.clamps.at_finish(id)],
        geometry.direction,
        fractions(),
        |p| located(&p.program),
    )?;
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
            || recovery::FixedGeometry::read(&users, &fixed, &artifact, &cuts)? != control
        {
            continue;
        }
        return Ok(trial.remove(id));
    }
    Ok(None)
}
