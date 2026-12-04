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

#[derive(Default)]
struct AssignmentBudget {
    used: usize,
    // 只有逐项试完且全部拒绝才允许换池。复验漂移和编译前置错误不能触发重试。
    pool_rejected: bool,
}

#[derive(Default)]
struct Search<'a> {
    budget: AssignmentBudget,
    pairs: paired::Reviewed<'a>,
}

pub(super) fn select<'a>(
    traffic: &'a TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    corridors: &Groups<'a>,
    component: Component<'a>,
) -> Result<BTreeMap<String, geom::recovery::Candidate>> {
    let mut search = Search::default();
    // 50 cm 的逐边候选可能遮住原拟合可解的双内边。仅对存在这种机动的
    // 分量先争取严格赋值。两轮共用完整赋值额度，已选中的严格赢家直接复用。
    if geometry.enable_shape
        && geometry.direction == GeometryDirectionProfile::Compact5Deg
        && component.failed.len() >= 2
        && traffic.maneuver_paths.iter().any(|p| {
            p.internal_edge_ids.len() == 2
                && p.internal_edge_ids
                    .iter()
                    .all(|id| component.failed.contains(id.as_str()))
        })
    {
        let strict = EdgeGeometry {
            enable_shape: false,
            ..geometry
        };
        let result = select_component(
            traffic,
            strict,
            internal,
            arrivals,
            corridors,
            component.clone(),
            &mut search,
        );
        let Err(error) = result else {
            return result;
        };
        if search.budget.used == MAX_ASSIGNMENTS {
            return Err(Error::SumoModel(format!(
                "assignment_budget_stopped: tried {MAX_ASSIGNMENTS}/{MAX_ASSIGNMENTS} complete assignments, source shape recovery remains unvisited; {error}"
            )));
        }
    }
    select_component(
        traffic,
        geometry,
        internal,
        arrivals,
        corridors,
        component,
        &mut search,
    )
}

fn select_component<'a>(
    traffic: &'a TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    corridors: &Groups<'a>,
    mut component: Component<'a>,
    search: &mut Search<'a>,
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
    let mut followers = BTreeMap::new();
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
                let independent =
                    if geometry.enable_shape && spatial.source_end_before_weld.is_none() {
                        geom::recovery::candidates_with_shape_recovery
                    } else {
                        geom::recovery::candidates_for_profile
                    };
                let original = independent(&spatial.centerline.points, clamps, geometry.direction);
                if !original.as_ref().is_ok_and(|pool| !pool.is_empty())
                    && let Some(pair) =
                        paired::propose(geometry, &component, internal, id, &mut search.pairs)?
                {
                    added.extend(pair.ids);
                    install_pair(pair, &mut collected, &mut followers);
                    continue;
                }
                original?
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
                let pool = if geometry.enable_shape {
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
        budget: &mut search.budget,
        followers: &followers,
    };
    if !expanded.is_empty() {
        let strict = EdgeGeometry {
            enable_shape: false,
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
    let mixed = geometry.enable_shape
        && geometry.direction == GeometryDirectionProfile::Compact5Deg
        && expanded.iter().any(|&id| {
            internal.contains(id) && collected[id][0].observation.source_deviation.is_some()
        });
    let retry = mixed.then(|| component.clone());
    let pools = collected.into_iter().collect::<Vec<_>>();
    let primary = qualification.select(geometry, component, &pools, |why| {
        if expanded.is_empty() {
            reject(why)
        } else if !followers.is_empty() {
            reject(&format!("paired internal recovery {followers:?}: {why}"))
        } else {
            reject(&format!(
                "original pool empty on {expanded:?}; source shape recovery: {why}"
            ))
        }
    });
    let (component, error) = match (retry, primary) {
        (Some(component), Err(error)) if search.budget.pool_rejected => (component, error),
        (_, result) => return result,
    };
    // 例如外边只能使用 50 cm 档，而同一分量中内边的放宽池遮住了
    // 原拟合配对。仅在原池全部失败后再试一轮，复用所有其余池和已冻结赢家。
    let mut changed = BTreeSet::new();
    let mut collected: BTreeMap<_, _> = pools.into_iter().collect();
    for &id in &expanded {
        if !internal.contains(id) || collected[id][0].observation.source_deviation.is_none() {
            continue;
        }
        let Some(pair) = paired::propose(geometry, &component, internal, id, &mut search.pairs)?
        else {
            continue;
        };
        if search.budget.used == MAX_ASSIGNMENTS {
            return Err(reject(&format!(
                "assignment_budget_stopped: tried {MAX_ASSIGNMENTS}/{MAX_ASSIGNMENTS} complete assignments, paired internal recovery remains unvisited; {error}"
            )));
        }
        changed.extend(pair.ids);
        install_pair(pair, &mut collected, &mut followers);
    }
    if changed.is_empty() {
        return Err(error);
    }
    let extended = shape::include_neighbors(traffic, geometry, component, &changed)?;
    // 新配对的两端必须都在完整邻域中。这一轮不为新缺边重新搜索或放松冻结条件。
    if !extended.failed.iter().eq(collected.keys()) {
        return Err(reject("paired recovery needs additional failed neighbors"));
    }
    let mut qualification = Qualification {
        traffic,
        internal,
        arrivals,
        corridors,
        followers: &followers,
        budget: &mut search.budget,
    };
    let pools = collected.into_iter().collect::<Vec<_>>();
    qualification.select(geometry, extended, &pools, |why| {
        reject(&format!(
            "paired internal recovery after source shape rejection {followers:?}: {why}"
        ))
    })
}

fn install_pair<'a>(
    pair: paired::Pool<'a>,
    collected: &mut BTreeMap<&'a str, Vec<geom::recovery::Candidate>>,
    followers: &mut BTreeMap<&'a str, &'a str>,
) {
    let [first, second] = pair.ids;
    let (left, right) = pair.candidates.into_iter().map(|[a, b]| (a, b)).unzip();
    collected.insert(first, left);
    collected.insert(second, right);
    followers.insert(first.max(second), first.min(second));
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
    budget: &'b mut AssignmentBudget,
    followers: &'b BTreeMap<&'a str, &'a str>,
}

mod graph;

impl<'a> Qualification<'a, '_> {
    fn select(
        &mut self,
        geometry: EdgeGeometry<'_>,
        component: Component<'a>,
        pools: &[(&str, Vec<geom::recovery::Candidate>)],
        reject: impl Fn(&str) -> Error,
    ) -> Result<BTreeMap<String, geom::recovery::Candidate>> {
        self.budget.pool_rejected = false;
        let mut compile = graph::prepare(
            self.traffic,
            geometry,
            self.internal,
            self.arrivals,
            self.corridors,
            component,
            &reject,
        )?;
        select_retained(pools, self.followers, self.budget, &reject, |choices| {
            compile(&RecoveryMode::Assignment(choices))
        })
    }
}

fn select_retained<T: Clone>(
    pools: &[(&str, Vec<T>)],
    followers: &BTreeMap<&str, &str>,
    budget: &mut AssignmentBudget,
    reject: impl Fn(&str) -> Error,
    mut compile: impl FnMut(&[(&str, &T)]) -> Result<Vec<u8>>,
) -> Result<BTreeMap<String, T>> {
    budget.pool_rejected = false;
    let total = &mut budget.used;
    if *total >= MAX_ASSIGNMENTS {
        return Err(reject(&format!(
            "assignment_budget_stopped: tried {total}/{MAX_ASSIGNMENTS} complete assignments, unvisited combinations remain"
        )));
    }
    // 两条内边共享一个枚举位。地理方向由候选记录，轮换顺序按边 ID。
    let mut positions = Vec::with_capacity(pools.len());
    let mut sizes = Vec::new();
    for (i, (id, pool)) in pools.iter().enumerate() {
        if let Some(&leader) = followers.get(id) {
            let j = pools[..i]
                .iter()
                .position(|(k, v)| *k == leader && v.len() == pool.len())
                .ok_or_else(|| reject("incomplete paired candidate pool"))?;
            positions.push(positions[j]);
        } else {
            positions.push(sizes.len());
            sizes.push(pool.len());
        }
    }
    let mut indices = vec![0; sizes.len()];
    let mut attempted = 0;
    loop {
        attempted += 1;
        *total += 1;
        let choices = pools
            .iter()
            .zip(&positions)
            .map(|((id, pool), &i)| (*id, &pool[indices[i]]))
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
        let Some(i) = (0..sizes.len()).rev().find(|&i| indices[i] + 1 < sizes[i]) else {
            budget.pool_rejected = true;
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
