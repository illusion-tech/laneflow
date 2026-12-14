//! 原成功外边的逐车道复现、完整使用方资格与复原对照。
use super::*;
use crate::output::model::LaneEdge;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Single,
    Pair,
}

fn propose(
    edge: &LaneEdge,
    geometry: EdgeGeometry<'_>,
    arrivals: &Arrivals,
    scope: Scope,
) -> Result<Option<ArrivalProgram>> {
    let id = edge.id.as_str();
    let Ok(original) = geometry.repair(id) else {
        return Ok(None);
    };
    let spatial = geometry.curves[id];
    let mut original_cuts = LaneCuts::default();
    let key = edge_key(id);
    if let Some(part) = geometry.retained_part(id) {
        original_cuts.map_retained_lane(
            arrivals,
            edge,
            spatial,
            (&original.program, &key, 0.0),
            part,
        )?;
    } else {
        original_cuts.map_lane(arrivals, edge, spatial, &original.program, &key, 0.0)?;
    }
    let stations = original_cuts
        .lane(id)
        .iter()
        .map(|c| c.station_m)
        .collect::<Vec<_>>();
    if stations.is_empty() {
        return Ok(None);
    }
    let source = &spatial.centerline.points;
    let clamps = [geometry.clamps.at_start(id), geometry.clamps.at_finish(id)];
    let mut proposal = refit(source, clamps, &original.program, &stations)?;
    if proposal.is_none() && geometry.direction == GeometryDirectionProfile::Compact5Deg {
        let [from, to] = geometry.source_interval(edge);
        let fractions = original_cuts
            .lane(id)
            .iter()
            .map(|c| (f64::from(c.position_mm) / 1_000. - from) / (to - from))
            .collect::<Vec<_>>();
        proposal = geom::recovery::arrival::align(
            source,
            clamps,
            &original.program,
            &fractions,
            scope == Scope::Pair,
        )?;
    }
    // 重新生成路口的路网里，前两种调整都没有候选时，才对齐与相邻点共线的内点。
    if proposal.is_none() && geometry.regeneration.is_some() {
        let [from, to] = geometry.source_interval(edge);
        let fractions = original_cuts
            .lane(id)
            .iter()
            .map(|c| (f64::from(c.position_mm) / 1_000. - from) / (to - from))
            .collect::<Vec<_>>();
        proposal = geom::recovery::arrival::align_collinear(
            source,
            clamps,
            &original.program,
            &fractions,
        )?;
    }
    let Some(proposal) = proposal else {
        return Ok(None);
    };
    if arrival::StationMap::measure(spatial, &proposal.repaired.program, 0.).is_none() {
        return Ok(None);
    }
    Ok(Some(proposal))
}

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
    if arrival::StationMap::measure(spatial, &original.program, 0.).is_some() {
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
        |p| arrival::StationMap::measure(spatial, &p.program, 0.).is_some(),
    )?;
    let mut trial = selected.clone();
    for candidate in pool.candidates {
        trial.insert(
            id.to_owned(),
            Selection {
                repaired: candidate.repaired,
                measurement: RecoveryMeasurement::Curve(Box::new(candidate.observation)),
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

pub(super) fn qualify(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    id: &str,
    selected: &Programs,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    scope: Scope,
) -> Result<Option<Programs>> {
    if scope == Scope::Pair && geometry.direction != GeometryDirectionProfile::Compact5Deg {
        return Ok(None);
    }
    let Some(edge) = traffic.lane_graph.edges.iter().find(|e| e.id == id) else {
        return Ok(None);
    };
    if edge.road.is_none() || !edge.passenger.allowed || internal.contains(id) {
        return Ok(None);
    }
    // 按完整来源分组。即使目标自己独立，只要同路其他成员共用走廊也排除整路。
    let road = traffic
        .lane_graph
        .edges
        .iter()
        .filter(|e| e.road == edge.road);
    let siblings = road
        .clone()
        .map(|e| e.id.as_str())
        .filter(|&e| e != id)
        .collect::<BTreeSet<_>>();
    if !siblings.is_empty()
        && (geometry.direction != GeometryDirectionProfile::Compact5Deg
            || !corridors::parallel_groups(road, geometry, arrivals)?.is_empty())
    {
        return Ok(None);
    }

    let mut targets = vec![edge];
    if scope == Scope::Pair {
        if siblings.len() != 1 {
            return Ok(None);
        }
        let sibling = traffic
            .lane_graph
            .edges
            .iter()
            .find(|e| siblings.contains(e.id.as_str()))
            .expect("same road member");
        if selected.contains_key(&sibling.id)
            || internal.contains(&sibling.id)
            || !sibling.passenger.allowed
        {
            return Ok(None);
        }
        targets.push(sibling);
    }
    let network = RecoveryMode::Network;
    let run = |part: &TrafficPackage, plan: &Plan<'_>, requests: &Arrivals| {
        compile_graph(
            part,
            EdgeGeometry {
                arrival_programs: Some(plan),
                ..geometry
            },
            None,
            &[],
            &network,
            internal,
            requests,
        )
    };

    let mut approved = Programs::new();
    let mut candidate = selected.clone();
    for edge in &targets {
        let id = &edge.id;
        let Some(mut proposal) = propose(edge, geometry, arrivals, scope)? else {
            return Ok(None);
        };
        let alone = recovery::arrival_lane(traffic, id);
        let base = Plan::new(selected);
        if run(&alone, &base, arrivals).is_ok()
            || !base.rejected.borrow().contains(id)
            || run(&alone, &base, &Arrivals::default()).is_err()
        {
            return Ok(None);
        }
        proposal.evidence.paired_lane = targets
            .iter()
            .find(|other| other.id != *id)
            .map(|other| other.id.clone());
        let selection = Selection::from(proposal);
        candidate.insert(id.clone(), selection.clone());
        approved.insert(id.clone(), selection);
        if run(&alone, &Plan::new(&candidate), arrivals).is_err() {
            return Ok(None);
        }
    }
    let users = recovery::arrival_users(traffic, id, geometry, |e| {
        siblings.contains(e) || selected.contains_key(e)
    })?;
    let members = users
        .lane_graph
        .edges
        .iter()
        .map(|e| e.id.as_str())
        .collect::<BTreeSet<_>>();
    if !members.contains(id) || !siblings.is_subset(&members) {
        return Ok(None);
    }
    let trial = Plan::new(&candidate);
    let Ok((qualified, cuts)) = run(&users, &trial, arrivals) else {
        return Ok(None);
    };

    let mut roads = HashSet::new();
    let shared = users
        .lane_graph
        .edges
        .iter()
        .filter_map(|e| e.road.as_deref())
        .any(|r| !roads.insert(r));
    if shared || !siblings.is_empty() {
        let ids = approved.keys().map(String::as_str).collect::<Vec<_>>();
        // 双车道先复原两条，再分别复原其中一条。其余车道均保留全部请求。
        let controls =
            std::iter::once(ids.as_slice()).chain(ids.chunks(1).filter(|_| scope == Scope::Pair));
        for uncut in controls {
            let mut restored = candidate.clone();
            for &lane in uncut {
                restored.remove(lane);
            }
            let plan = Plan {
                uncut,
                ..Plan::new(&restored)
            };
            let Ok((control, control_cuts)) = run(&users, &plan, arrivals) else {
                return Ok(None);
            };
            if uncut.iter().any(|lane| !control_cuts.lane(lane).is_empty()) {
                return Ok(None);
            }
            if siblings.is_empty() {
                if check_revision(
                    &users,
                    &control_cuts,
                    &control.network_lfca,
                    &control.geometry_recovery,
                )? != check_revision(
                    &users,
                    &cuts,
                    &qualified.network_lfca,
                    &qualified.geometry_recovery,
                )? {
                    return Ok(None);
                }
            } else {
                // FixedGeometry 同时读回全体六车型的绑定窗口。
                let fixed = members
                    .iter()
                    .copied()
                    .filter(|lane| !uncut.contains(lane))
                    .collect::<BTreeSet<_>>();
                if fixed
                    .iter()
                    .any(|lane| control_cuts.lane(lane) != cuts.lane(lane))
                    || recovery::FixedGeometry::read(&users, &fixed, &control, &control_cuts)?
                        != recovery::FixedGeometry::read(&users, &fixed, &qualified, &cuts)?
                {
                    return Ok(None);
                }
            }
        }
    }
    let (confirmed, _) = run(&users, &trial, arrivals)?;
    if confirmed.network_lfca != qualified.network_lfca {
        return Err(CheckFault::ArrivalReadbackMismatch
            .because("all-user LFCA changed during qualification"));
    }
    Ok(Some(approved))
}
