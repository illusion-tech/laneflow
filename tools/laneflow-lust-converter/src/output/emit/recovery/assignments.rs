use super::*;

const MAX_ASSIGNMENTS: usize = 256;

type Groups<'a> = HashMap<&'a str, Option<corridors::Group<'a>>>;

#[derive(PartialEq)]
pub(in crate::output::emit) struct FixedGeometry {
    windows: arrival_recovery::Windows,
    fragments: BTreeMap<String, (u32, Vec<[u32; 3]>)>,
}

impl FixedGeometry {
    pub(in crate::output::emit) fn read(
        traffic: &TrafficPackage,
        members: &BTreeSet<&str>,
        artifact: &TopologyArtifacts,
        cuts: &LaneCuts,
    ) -> Result<Self> {
        let revision = crate::convert::routes::compiled::checked_revision_with_spatial(
            &artifact.network_lfca,
            laneflow_static_network::SpatialBuildOption::RetainAvailable,
        )?;
        let windows = arrival_recovery::revision_windows(
            traffic,
            cuts,
            &revision,
            &artifact.geometry_recovery,
        )?;
        let poses = revision
            .spatial()
            .and_then(|s| s.lane_pose())
            .ok_or_else(|| mismatch("corridor", "LFCA spatial geometry"))?;
        let mut fragments = BTreeMap::new();
        for &id in members {
            let tail = edge_key(id);
            for key in cuts
                .lane(id)
                .iter()
                .map(|c| c.key.as_str())
                .chain(std::iter::once(tail.as_str()))
            {
                let ordinal = crate::convert::routes::compiled::edge_ordinal(&revision, key)
                    .ok_or_else(|| mismatch(key, "corridor fragment"))?;
                let geometry = poses
                    .lane_geometry(ordinal)
                    .ok_or_else(|| mismatch(key, "corridor geometry"))?;
                fragments.insert(
                    key.to_owned(),
                    (
                        revision.traffic().lane_lengths_millimetres()[ordinal.index()],
                        geometry
                            .points()
                            .iter()
                            .map(|p| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()])
                            .collect(),
                    ),
                );
            }
        }
        Ok(Self { windows, fragments })
    }
}

fn members<'a>(groups: &Groups<'a>, included: &BTreeSet<&str>) -> BTreeSet<Vec<&'a str>> {
    groups
        .values()
        .flatten()
        .filter(|group| group.lanes.iter().any(|e| included.contains(e.id.as_str())))
        .map(|group| group.lanes.iter().map(|e| e.id.as_str()).collect())
        .collect()
}

pub(super) fn select<'a>(
    traffic: &'a TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    corridors: &Groups<'a>,
    mut component: Component<'a>,
) -> Result<BTreeMap<String, geom::recovery::Candidate>> {
    let context = format!(
        "{} paths, {} edges, {} failed {:?}",
        component.paths.len(),
        component.edges.len(),
        component.failed.len(),
        component.failed
    );
    let reject = |why: &str| Error::SumoModel(format!("{context}; {why}"));
    let has_external = component.failed.iter().any(|id| !internal.contains(*id));
    let limited_to_pair =
        !has_external && geometry.direction != GeometryDirectionProfile::Compact5Deg;
    if component.paths.is_empty() || (limited_to_pair && component.failed.len() > 2) {
        return Err(reject("unsupported recovery component"));
    }
    let fixed = members(corridors, &component.edges);
    if component.failed.iter().any(|id| corridors.contains_key(id)) {
        return Err(reject(
            "component contains a shared road corridor requiring geometry recovery",
        ));
    }

    let mut pools = Vec::with_capacity(component.failed.len());
    for &id in &component.failed {
        let spatial = geometry
            .curves
            .get(id)
            .ok_or_else(|| reject("missing spatial edge"))?;
        let clamps = [geometry.clamps.at_start(id), geometry.clamps.at_finish(id)];
        let candidates = if internal.contains(id) {
            if geometry.approaches.contains(id) {
                return Err(reject("internal approach geometry"));
            }
            geom::recovery::candidates_for_profile(
                &spatial.centerline.points,
                clamps,
                geometry.direction,
            )?
        } else {
            let Some(lane) = traffic
                .lane_graph
                .edges
                .iter()
                .find(|e| e.id == id && e.road.is_some())
            else {
                return Err(reject("external lane has no source road"));
            };
            // 与 LaneCuts::map_lane 使用同一批真实终点及该车道的声明长度。
            let stations = lane
                .road
                .as_ref()
                .filter(|_| lane.passenger.allowed)
                .and_then(|road| arrivals.roads.get(road))
                .into_iter()
                .flat_map(|r| {
                    r.vehicles_at
                        .range(1..)
                        .map(|(&mm, _)| f64::from(mm) / 1_000.)
                })
                .take_while(|&m| m < lane.length)
                .map(|m| m / lane.length);
            let pool = geom::recovery::external::candidates_for_profile(
                spatial,
                clamps,
                geometry.direction,
                stations,
                |curve| arrival::StationMap::measure(spatial, &curve.program, 0.).is_some(),
            )?;
            if pool.candidates.is_empty()
                && let Some(stop) = pool.stopped
            {
                return Err(reject(&format!(
                    "no qualified external-edge candidate for {id:?}: {stop}"
                )));
            }
            pool.candidates
        };
        if candidates.is_empty() {
            return Err(reject(&format!("no qualified candidate for {id:?}")));
        }
        pools.push((id, candidates));
    }

    let fixed_ids = fixed.iter().flatten().copied().collect::<BTreeSet<_>>();
    component.edges.extend(fixed_ids.iter().copied());
    let part = component.clip(traffic);
    let local_groups = corridors::parallel_groups(
        &part.lane_graph.edges,
        geometry.curves,
        geometry.clamps,
        geometry.pinned_layout,
        arrivals,
    )?;
    if members(&local_groups, &component.edges) != fixed {
        return Err(reject("fixed corridor membership changed in the component"));
    }
    let control = if fixed_ids.is_empty() {
        None
    } else {
        let lanes = Component {
            edges: fixed_ids.clone(),
            ..Default::default()
        }
        .clip(traffic);
        let (artifact, cuts) = compile_graph(
            &lanes,
            geometry,
            None,
            &[],
            &RecoveryMode::Assignment(&[]),
            internal,
            arrivals,
        )?;
        Some(FixedGeometry::read(&lanes, &fixed_ids, &artifact, &cuts)?)
    };
    select_retained(&pools, reject, |choices| {
        let (artifact, cuts) = compile_graph(
            &part,
            geometry,
            None,
            &[],
            &RecoveryMode::Assignment(choices),
            internal,
            arrivals,
        )?;
        if let Some(before) = &control {
            let after = FixedGeometry::read(&part, &fixed_ids, &artifact, &cuts)?;
            if before != &after {
                return Err(reject("fixed corridor geometry or handoff windows changed"));
            }
        }
        Ok(artifact.network_lfca)
    })
}

fn select_retained<T: Clone>(
    pools: &[(&str, Vec<T>)],
    reject: impl Fn(&str) -> Error,
    mut compile: impl FnMut(&[(&str, &T)]) -> Result<Vec<u8>>,
) -> Result<BTreeMap<String, T>> {
    let mut indices = vec![0; pools.len()];
    let mut attempted = 0;
    loop {
        attempted += 1;
        let choices = pools
            .iter()
            .zip(&indices)
            .map(|((id, pool), &i)| (*id, &pool[i]))
            .collect::<Vec<_>>();
        let error = match compile(&choices) {
            Ok(trial) => {
                if compile(&choices)? != trial || compile(&choices)? != trial {
                    return Err(reject(
                        "component LFCA changed on qualification or verification",
                    ));
                }
                return Ok(choices
                    .into_iter()
                    .map(|(id, c)| (id.to_owned(), c.clone()))
                    .collect());
            }
            Err(error) => error,
        };
        // 右侧边最先轮换。只保留当前赋值，不展开候选数的笛卡尔积。
        let Some(i) = (0..pools.len())
            .rev()
            .find(|&i| indices[i] + 1 < pools[i].1.len())
        else {
            return Err(reject(&format!(
                "retained_pool_rejected: all {attempted} complete assignments failed; last trial: {error}"
            )));
        };
        if attempted == MAX_ASSIGNMENTS {
            return Err(reject(&format!(
                "assignment_budget_stopped: tried {attempted}/{MAX_ASSIGNMENTS} complete assignments, unvisited combinations remain; last trial: {error}"
            )));
        }
        indices[i] += 1;
        indices[i + 1..].fill(0);
    }
}

#[cfg(test)]
mod tests;
