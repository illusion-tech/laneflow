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
    let supported = |component: &Component<'_>| {
        let has_external = component.failed.iter().any(|id| !internal.contains(*id));
        let limited_to_pair =
            !has_external && geometry.direction != GeometryDirectionProfile::Compact5Deg;
        if component.paths.is_empty() || (limited_to_pair && component.failed.len() > 2) {
            return Err(reject("unsupported recovery component"));
        }
        if component.failed.iter().any(|id| corridors.contains_key(id)) {
            return Err(reject(
                "component contains a shared road corridor requiring geometry recovery",
            ));
        }
        Ok(())
    };
    let mut collected = BTreeMap::new();
    let mut expanded = BTreeSet::new();
    loop {
        supported(&component)?;
        let mut added = BTreeSet::new();
        for &id in &component.failed {
            if collected.contains_key(id) {
                continue;
            }
            let spatial = geometry
                .curves
                .get(id)
                .ok_or_else(|| reject("missing spatial edge"))?;
            let clamps = [geometry.clamps.at_start(id), geometry.clamps.at_finish(id)];
            let mut candidates = if internal.contains(id) {
                if geometry.approaches.contains(id) {
                    return Err(reject("internal approach geometry"));
                }
                let search =
                    if geometry.requests.is_some() && spatial.source_end_before_weld.is_none() {
                        geom::recovery::candidates_with_shape_recovery
                    } else {
                        geom::recovery::candidates_for_profile
                    };
                search(&spatial.centerline.points, clamps, geometry.direction)?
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
                let station = |curve: &geom::RepairedCurve| {
                    arrival::StationMap::measure(spatial, &curve.program, 0.).is_some()
                };
                let pool = if geometry.requests.is_some() {
                    geom::recovery::external::candidates_with_shape_recovery(
                        spatial,
                        clamps,
                        geometry.direction,
                        stations,
                        station,
                    )?
                } else {
                    geom::recovery::external::candidates_for_profile(
                        spatial,
                        clamps,
                        geometry.direction,
                        stations,
                        station,
                    )?
                };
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
            // 首批只替换没有任何原合格程序的边。存在原合格程序时，完整保留其顺序与选择。
            if candidates
                .iter()
                .any(|c| c.observation.source_deviation.is_none())
            {
                candidates.retain(|c| c.observation.source_deviation.is_none());
            } else {
                added.insert(id);
            }
            collected.insert(id, candidates);
        }
        if added.is_empty() {
            break;
        }
        expanded.extend(added.iter().copied());
        component = shape::include_neighbors(traffic, geometry, component, &added)?;
    }
    let mut qualification = Qualification {
        traffic,
        internal,
        arrivals,
        corridors,
        attempted: 0,
    };
    if !expanded.is_empty() {
        let strict = EdgeGeometry {
            requests: None,
            ..geometry
        };
        freeze_neighbors(
            &mut collected,
            &expanded,
            |id| {
                let mut original = Component::discover(traffic, strict, id)?;
                // 与 recover 一致：已固定的原成功边到达方案参与闭包，但不重复选型。
                original.failed.retain(|id| {
                    !strict
                        .arrival_programs
                        .is_some_and(|p| p.selected.contains_key(*id))
                });
                if !original.edges.is_subset(&component.edges)
                    || !original.paths.is_subset(&component.paths)
                    || !original.groups.is_subset(&component.groups)
                {
                    return Err(reject("incomplete original neighbor component"));
                }
                Ok(original)
            },
            |original, pools| {
                supported(&original)?;
                qualification.select(strict, original, pools, |why| {
                    reject(&format!("strict neighbor {}: {why}", pools[0].0))
                })
            },
        )?;
    }
    let pools = collected.into_iter().collect::<Vec<_>>();
    qualification.select(geometry, component, &pools, |why| {
        if expanded.is_empty() {
            reject(why)
        } else {
            reject(&format!(
                "original pool empty on {expanded:?}; source shape recovery: {why}"
            ))
        }
    })
}

/// 恢复前的依赖分量按缺边分区。仅当整个原分量都能用严格池时，独立复核
/// 原赢家并冻结。始终从同一份池取值，按 ID 顺序访问，与发射顺序无关。
fn freeze_neighbors<'a, T>(
    pools: &mut BTreeMap<&'a str, Vec<T>>,
    expanded: &BTreeSet<&str>,
    mut discover: impl FnMut(&'a str) -> Result<Component<'a>>,
    mut qualify: impl FnMut(Component<'a>, &[(&str, Vec<T>)]) -> Result<BTreeMap<String, T>>,
) -> Result<()> {
    let mut pending: BTreeSet<_> = pools.keys().copied().collect();
    while let Some(&seed) = pending.first() {
        let original = discover(seed)?;
        if !original.failed.contains(seed) || !original.failed.is_subset(&pending) {
            return Err(mismatch(seed, "original component partition"));
        }
        for id in &original.failed {
            pending.remove(id);
        }
        if !original.failed.is_disjoint(expanded) {
            continue;
        }
        let independent: Vec<_> = original
            .failed
            .iter()
            .map(|&id| (id, pools.remove(id).expect("pending candidate pool")))
            .collect();
        let mut selected = qualify(original, &independent)?;
        for (id, _) in independent {
            let winner = selected
                .remove(id)
                .ok_or_else(|| mismatch(id, "strict neighbor winner"))?;
            pools.insert(id, vec![winner]);
        }
    }
    Ok(())
}

struct Qualification<'a, 'b> {
    traffic: &'a TrafficPackage,
    internal: &'b HashSet<String>,
    arrivals: &'b Arrivals,
    corridors: &'b Groups<'a>,
    attempted: usize,
}

impl<'a> Qualification<'a, '_> {
    fn select(
        &mut self,
        geometry: EdgeGeometry<'_>,
        mut component: Component<'a>,
        pools: &[(&str, Vec<geom::recovery::Candidate>)],
        reject: impl Fn(&str) -> Error,
    ) -> Result<BTreeMap<String, geom::recovery::Candidate>> {
        let (traffic, internal, arrivals, corridors) =
            (self.traffic, self.internal, self.arrivals, self.corridors);
        let fixed = members(corridors, &component.edges);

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
        select_retained(pools, &mut self.attempted, &reject, |choices| {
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
}

fn select_retained<T: Clone>(
    pools: &[(&str, Vec<T>)],
    total: &mut usize,
    reject: impl Fn(&str) -> Error,
    mut compile: impl FnMut(&[(&str, &T)]) -> Result<Vec<u8>>,
) -> Result<BTreeMap<String, T>> {
    if *total >= MAX_ASSIGNMENTS {
        return Err(reject(&format!(
            "assignment_budget_stopped: tried {total}/{MAX_ASSIGNMENTS} complete assignments, unvisited combinations remain"
        )));
    }
    let mut indices = vec![0; pools.len()];
    let mut attempted = 0;
    loop {
        attempted += 1;
        *total += 1;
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
        if *total == MAX_ASSIGNMENTS {
            return Err(reject(&format!(
                "assignment_budget_stopped: tried {total}/{MAX_ASSIGNMENTS} complete assignments, unvisited combinations remain; last trial: {error}"
            )));
        }
        indices[i] += 1;
        indices[i + 1..].fill(0);
    }
}

#[cfg(test)]
mod tests;
