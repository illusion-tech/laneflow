use super::*;
use crate::ModelFault;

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
            .ok_or_else(|| {
                mismatch_in(
                    CheckFault::PublishedGeometryMismatch,
                    "corridor",
                    "LFCA spatial geometry",
                )
            })?;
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
                    .ok_or_else(|| {
                        mismatch(
                            CheckFault::PublishedGeometryMismatch,
                            key,
                            "corridor fragment",
                        )
                    })?;
                let geometry = poses.lane_geometry(ordinal).ok_or_else(|| {
                    mismatch(
                        CheckFault::PublishedGeometryMismatch,
                        key,
                        "corridor geometry",
                    )
                })?;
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

#[derive(Default, PartialEq)]
enum Stop {
    #[default]
    Other,
    PoolRejected,
    PairingUnavailable,
    ExternalSearchFailed,
    VerificationFailed,
}

#[derive(Default)]
struct AssignmentBudget {
    used: usize,
    stop: Stop,
}

impl AssignmentBudget {
    fn allow_shape_retry(&self, error: Error) -> Result<()> {
        if matches!(
            self.stop,
            Stop::ExternalSearchFailed | Stop::VerificationFailed
        ) {
            return Err(error);
        }
        if self.used == MAX_ASSIGNMENTS {
            return Err(ModelFault::AssignmentBudget.because(format!(
                "assignment_budget_stopped: tried {MAX_ASSIGNMENTS}/{MAX_ASSIGNMENTS} complete assignments, source shape recovery remains unvisited; {error}"
            )));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Search<'a> {
    budget: AssignmentBudget,
    pairs: paired::Reviewed<'a>,
    pending: strict_joint::Pending,
    external: Option<BTreeMap<&'a str, geom::recovery::external::Pool>>,
    internal: BTreeMap<&'a str, geom::recovery::InternalPool>,
}

fn has_failed_pair(traffic: &TrafficPackage, component: &Component<'_>) -> bool {
    component.failed.len() >= 2
        && traffic.maneuver_paths.iter().any(|p| {
            p.internal_edge_ids.len() == 2
                && p.internal_edge_ids
                    .iter()
                    .all(|id| component.failed.contains(id.as_str()))
        })
}

pub(super) fn select<'a>(
    traffic: &'a TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    corridors: &Groups<'a>,
    component: Component<'a>,
    joint: &mut StrictJoint,
) -> Result<BTreeMap<String, geom::recovery::Candidate>> {
    let mut search = Search::default();
    // 50 cm 的逐边候选可能遮住原拟合可解的双内边。仅对存在这种机动的
    // 分量先争取严格赋值。两轮共用完整赋值额度，已选中的严格赢家直接复用。
    if geometry.enable_shape
        && geometry.direction == GeometryDirectionProfile::Compact5Deg
        && has_failed_pair(traffic, &component)
    {
        search.external = Some(BTreeMap::new());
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
        let error = match result {
            Ok(selected) => {
                joint.commit(search.pending, &selected, search.budget.used)?;
                return Ok(selected);
            }
            Err(error) => error,
        };
        search.budget.allow_shape_retry(error)?;
        // 配对试编可能已经冻结独立邻边。保留消耗与双边资格，丢弃失败轮的暂存池。
        search.pending = strict_joint::Pending::default();
    }
    let selected = select_component(
        traffic,
        geometry,
        internal,
        arrivals,
        corridors,
        component,
        &mut search,
    )?;
    joint.commit(search.pending, &selected, search.budget.used)?;
    Ok(selected)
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
    let reject = |fault: ModelFault, why: &str| fault.because(format!("{context}; {why}"));
    let supported = |component: &Component<'_>| {
        let has_external = component.failed.iter().any(|id| !internal.contains(*id));
        let limited_to_pair =
            !has_external && geometry.direction != GeometryDirectionProfile::Compact5Deg;
        if component.paths.is_empty() || (limited_to_pair && component.failed.len() > 2) {
            return Err(reject(
                ModelFault::RecoveryComponentUnsupported,
                "unsupported recovery component",
            ));
        }
        if component.failed.iter().any(|id| corridors.contains_key(id)) {
            return Err(reject(
                ModelFault::RecoveryComponentUnsupported,
                "component contains a shared road corridor requiring geometry recovery",
            ));
        }
        Ok(())
    };
    let mut collected = BTreeMap::new();
    let mut expanded = BTreeSet::new();
    let mut followers = BTreeMap::new();
    let single = component
        .failed
        .first()
        .copied()
        .filter(|_| component.failed.len() == 1);
    let mut endpoint_retry = None;
    let use_branches =
        geometry.enable_shape && geometry.direction == GeometryDirectionProfile::Compact5Deg;
    let mut relaxed_roads = BTreeSet::new();
    loop {
        supported(&component)?;
        let mut added = BTreeSet::new();
        // 先确定哪些外边确实需要 500 mm，再给同一机动的失败内边标记分支端。
        // 每组内部仍按 ID 访问。最终赋值的边序始终由 collected 确定。
        let mut pending = component.failed.iter().copied().collect::<Vec<_>>();
        if use_branches {
            pending.sort_by_key(|id| internal.contains(*id));
        }
        let mut branches = None;
        for id in pending {
            if collected.contains_key(id) {
                continue;
            }
            let spatial = geometry.curves.get(id).ok_or_else(|| {
                reject(
                    ModelFault::RecoveryComponentRejected,
                    "missing spatial edge",
                )
            })?;
            let clamps = [geometry.clamps.at_start(id), geometry.clamps.at_finish(id)];
            let mut candidates = if internal.contains(id) {
                if geometry.approaches.contains(id) {
                    return Err(reject(
                        ModelFault::RecoveryComponentRejected,
                        "internal approach geometry",
                    ));
                }
                let shape = (geometry.enable_shape && spatial.source_end_before_weld.is_none())
                    .then(|| {
                        branches
                            .get_or_insert_with(|| {
                                shape::branch_ends(
                                    &geometry.full_traffic.maneuver_paths,
                                    &relaxed_roads,
                                )
                            })
                            .get(id)
                            .copied()
                            .unwrap_or_default()
                    });
                let mut retry = None;
                let original = if !geometry.enable_shape && search.external.is_some() {
                    let pool = geom::recovery::InternalPool::prepare(
                        &spatial.centerline.points,
                        clamps,
                        geometry.direction,
                        spatial.source_end_before_weld.is_none(),
                    );
                    let strict = pool.strict_candidates();
                    search.internal.insert(id, pool);
                    Ok(strict)
                } else if let Some(pool) = search.internal.remove(id) {
                    pool.complete(shape)
                } else {
                    geom::recovery::internal_candidates(
                        &spatial.centerline.points,
                        clamps,
                        geometry.direction,
                        shape,
                        // 有双边机动时保留严格、显式和配对三轮的原顺序。
                        || !has_failed_pair(traffic, &component),
                        &mut retry,
                    )
                };
                if single == Some(id)
                    && let Some(retry) = retry
                {
                    endpoint_retry = Some((id, retry));
                }
                if !original.as_ref().is_ok_and(|pool| !pool.is_empty())
                    && let Some(pair) =
                        paired::propose(geometry, &component, internal, id, &mut search.pairs)?
                {
                    added.extend(pair.ids);
                    install_pair(pair, &mut collected, &mut followers);
                    continue;
                }
                let pool = original?;
                if geometry.requests.is_some()
                    && geometry.direction == GeometryDirectionProfile::Compact5Deg
                {
                    search.pending.remember(id, shape, &pool);
                }
                pool
            } else {
                let Some(lane) = traffic
                    .lane_graph
                    .edges
                    .iter()
                    .find(|e| e.id == id && e.road.is_some())
                else {
                    return Err(reject(
                        ModelFault::RecoveryComponentRejected,
                        "external lane has no source road",
                    ));
                };
                // 与 LaneCuts::map_lane 使用同一批真实终点及该车道的声明长度。
                let stations = arrival_fractions(lane, arrivals);
                let requested = arrival_fractions(lane, arrivals).collect::<Vec<_>>();
                let station = |curve: &geom::RepairedCurve| {
                    arrival::StationMap::locate(spatial, &curve.program, 0., requested.clone())
                        .is_some()
                };
                let pool = if let Some(pool) =
                    search.external.as_mut().and_then(|pools| pools.remove(id))
                {
                    pool
                } else if geometry.enable_shape || search.external.is_some() {
                    geom::recovery::external::candidates_with_shape_recovery(
                        spatial,
                        clamps,
                        geometry.direction,
                        stations,
                        station,
                        &|| {
                            let shape = EdgeGeometry {
                                enable_shape: true,
                                ..geometry
                            };
                            fixed_neighbor(shape, corridors, arrivals, lane)
                        },
                    )
                    .inspect_err(|_| search.budget.stop = Stop::ExternalSearchFailed)?
                } else {
                    geom::recovery::external::candidates_for_profile(
                        spatial,
                        clamps,
                        geometry.direction,
                        stations,
                        station,
                    )?
                };
                // 外边生成内部已先搜原拟合，再用同一份预算补审 500 mm。
                // 严格赋值只接收原拟合项，下一轮直接取出整池，不再生成该边。
                let pool = if !geometry.enable_shape
                    && let Some(pools) = &mut search.external
                {
                    let strict = geom::recovery::external::Pool {
                        candidates: pool
                            .candidates
                            .iter()
                            .filter(|c| c.observation.source_deviation.is_none())
                            .cloned()
                            .collect(),
                        stopped: pool.stopped,
                    };
                    pools.insert(id, pool);
                    strict
                } else {
                    pool
                };
                if pool.candidates.is_empty()
                    && let Some(stop) = pool.stopped
                {
                    return Err(reject(
                        ModelFault::RecoveryCandidateBudget,
                        &format!("no qualified external-edge candidate for {id:?}: {stop}"),
                    ));
                }
                pool.candidates
            };
            if candidates.is_empty() {
                return Err(reject(
                    ModelFault::RecoveryCandidateMissing,
                    &format!("no qualified candidate for {id:?}"),
                ));
            }
            // 首批只替换没有任何原合格程序的边。存在原合格程序时，完整保留其顺序与选择。
            if candidates
                .iter()
                .any(|c| c.observation.source_deviation.is_none())
            {
                candidates.retain(|c| c.observation.source_deviation.is_none());
            } else {
                added.insert(id);
                if use_branches && !internal.contains(id) {
                    relaxed_roads.insert(id);
                }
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
        violations: &[],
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
                    return Err(reject(
                        ModelFault::RecoveryComponentRejected,
                        "incomplete original neighbor component",
                    ));
                }
                Ok(original)
            },
            |original, pools| {
                supported(&original)?;
                qualification.select(strict, original, pools, |fault, why| {
                    reject(fault, &format!("strict neighbor {}: {why}", pools[0].0))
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
    let mut pools = collected.into_iter().collect::<Vec<_>>();
    let primary = qualification.select(geometry, component, &pools, |fault, why| {
        if expanded.is_empty() {
            reject(fault, why)
        } else if !followers.is_empty() {
            reject(
                fault,
                &format!("paired internal recovery {followers:?}: {why}"),
            )
        } else {
            reject(
                fault,
                &format!("original pool empty on {expanded:?}; source shape recovery: {why}"),
            )
        }
    });
    let (component, error) = match (retry, primary) {
        (Some(component), Err(error)) if qualification.budget.stop == Stop::PoolRejected => {
            (component, error)
        }
        (_, result) => return result,
    };
    // 原分量仅缺一条内边，其他分量均已独立选定严格程序。只有原池完整拒绝
    // 且该边确属分合流时才试下一批，避免为已通过的赋值重复资格计算。
    if let Some((id, retry)) = endpoint_retry
        && expanded.len() == 1
        && expanded.contains(id)
        && !has_failed_pair(traffic, &component)
        && pools
            .iter()
            .all(|(key, pool)| *key == id || pool.len() == 1)
        && let Some(&sides) =
            shape::branch_ends(&geometry.full_traffic.maneuver_paths, &expanded).get(id)
    {
        if qualification.budget.used == MAX_ASSIGNMENTS {
            return Err(reject(
                ModelFault::AssignmentBudget,
                &format!(
                    "assignment_budget_stopped: tried {MAX_ASSIGNMENTS}/{MAX_ASSIGNMENTS} complete assignments, branch endpoint recovery remains unvisited; {error}"
                ),
            ));
        }
        let (_, pool) = pools
            .iter_mut()
            .find(|(key, _)| *key == id)
            .ok_or_else(|| {
                reject(
                    ModelFault::RecoveryComponentRejected,
                    "missing branch candidate pool",
                )
            })?;
        let (extra, stop) = retry.candidates(
            &geometry.curves[id].centerline.points,
            [geometry.clamps.at_start(id), geometry.clamps.at_finish(id)],
            sides,
            pool,
        );
        let failure = |fault: ModelFault, why: &str| {
            let reason = stop.as_ref().map(|s| format!("; {s}")).unwrap_or_default();
            reject(
                fault,
                &format!("branch endpoint recovery: {why}{reason}; original: {error}"),
            )
        };
        if !extra.is_empty() {
            *pool = extra;
            return qualification.select(geometry, component, &pools, failure);
        }
        if stop.is_some() {
            return Err(failure(
                ModelFault::RecoveryCandidateBudget,
                "no additional endpoint candidate",
            ));
        }
        return Err(error);
    }
    // 例如外边只能使用 50 cm 档，而同一分量中内边的放宽池遮住了
    // 原拟合配对。保留独立池和已冻结赢家，配对只替换本轮选中的两半。
    let mut paired_pools = BTreeMap::new();
    let mut optional = BTreeMap::new();
    for &(id, ref pool) in &pools {
        if !expanded.contains(id)
            || !internal.contains(id)
            || paired_pools.contains_key(id)
            || pool[0].observation.source_deviation.is_none()
        {
            continue;
        }
        let Some(pair) = paired::propose(geometry, &component, internal, id, &mut search.pairs)?
        else {
            continue;
        };
        if search.budget.used == MAX_ASSIGNMENTS {
            return Err(reject(
                ModelFault::AssignmentBudget,
                &format!(
                    "assignment_budget_stopped: tried {MAX_ASSIGNMENTS}/{MAX_ASSIGNMENTS} complete assignments, paired internal recovery remains unvisited; {error}"
                ),
            ));
        }
        install_pair(pair, &mut paired_pools, &mut optional);
    }
    if optional.is_empty() {
        return Err(error);
    }
    select_pairings(
        &mut pools,
        &followers,
        paired_pools,
        &optional,
        &mut search.budget,
        |changed| shape::include_neighbors(traffic, geometry, component.clone(), changed),
        |extended, pools, followers, budget| {
            let mut qualification = Qualification {
                traffic,
                internal,
                arrivals,
                corridors,
                followers,
                violations: &[],
                budget,
            };
            qualification.select(geometry, extended, pools, |fault, why| {
                reject(
                    fault,
                    &format!(
                        "paired internal recovery after source shape rejection {followers:?}: {why}"
                    ),
                )
            })
        },
    )
}

// 仅将当前子集无法补齐的邻域单列。来源身份错误等仍直接上报。
fn pairing_neighbors<'a, T>(
    extended: Result<Component<'a>>,
    pools: &[(&str, Vec<T>)],
    budget: &mut AssignmentBudget,
) -> Result<Component<'a>> {
    let component = extended.inspect_err(|err| {
        if matches!(
            err,
            Error::Validation {
                fault: CheckFault::LocalNeighborMissing,
                ..
            }
        ) {
            budget.stop = Stop::PairingUnavailable;
        }
    })?;
    if !component.failed.iter().eq(pools.iter().map(|(id, _)| id)) {
        let retained: BTreeSet<_> = pools.iter().map(|&(id, _)| id).collect();
        if !retained.is_subset(&component.failed) {
            return Err(mismatch_in(
                CheckFault::RecoveryInputInconsistent,
                "paired recovery",
                "original failed neighbors",
            ));
        }
        // 两端完整邻域所需的新缺边没有池。不能裁掉它或重新搜索。
        if let Some(id) = component.failed.difference(&retained).next() {
            budget.stop = Stop::PairingUnavailable;
            return Err(ModelFault::PairedNeedsNeighbors.at(
                [id.to_string()],
                format!("paired recovery needs additional failed neighbors: {id}"),
            ));
        }
        return Err(mismatch_in(
            CheckFault::RecoveryInputInconsistent,
            "paired recovery",
            "candidate pool order",
        ));
    }
    Ok(component)
}

// 每个可编子集至少消耗一次赋值，原来最多能检查 MAX_ASSIGNMENTS 个。
// 缺邻域的子集及单对预检只计检查次数，避免无实编时遍历指数多的子集。
const MAX_PAIRING_SUBSETS: usize = MAX_ASSIGNMENTS;

fn isolate_unavailable_pair(
    active: &[bool],
    mut unavailable: impl FnMut(&[usize]) -> Result<bool>,
) -> Result<Option<usize>> {
    let enabled: Vec<_> = active
        .iter()
        .enumerate()
        .filter_map(|(index, enabled)| enabled.then_some(index))
        .collect();
    let Some((first, mut remaining)) = enabled.split_first() else {
        return Ok(None);
    };
    if unavailable(std::slice::from_ref(first))? {
        return Ok(Some(*first));
    }
    while !remaining.is_empty() {
        let (left, right) = remaining.split_at(remaining.len().div_ceil(2));
        remaining = if unavailable(left)? {
            left
        } else if !right.is_empty() && unavailable(right)? {
            right
        } else {
            return Ok(None);
        };
        if let [index] = remaining {
            return Ok(Some(*index));
        }
    }
    Ok(None)
}

/// 保留全配对优先序。按跟随边 ID 从全选递减到最后一个非空子集；
/// 全独立已经试完。仅在缺邻域或本池完整拒绝时切换。
fn select_pairings<'a, T>(
    pools: &mut [(&'a str, Vec<T>)],
    fixed: &BTreeMap<&'a str, &'a str>,
    mut paired: BTreeMap<&'a str, Vec<T>>,
    optional: &BTreeMap<&'a str, &'a str>,
    budget: &mut AssignmentBudget,
    mut preflight: impl FnMut(&BTreeSet<&'a str>) -> Result<Component<'a>>,
    mut qualify: impl FnMut(
        Component<'a>,
        &[(&'a str, Vec<T>)],
        &BTreeMap<&'a str, &'a str>,
        &mut AssignmentBudget,
    ) -> Result<BTreeMap<String, T>>,
) -> Result<BTreeMap<String, T>> {
    let mut pairs: Vec<_> = optional
        .iter()
        .map(|(&second, &first)| (second, first))
        .collect();
    let mut active = vec![true; pairs.len()];
    let mut checked_single = BTreeSet::new();
    let mut may_probe = true;
    let mut checked = 0;
    let mut unavailable = 0;
    let mut last_missing = None;
    let mut ready = BTreeMap::<BTreeSet<&str>, Component<'a>>::new();
    let mut qualify_subset = |component,
                              changed: &BTreeSet<&'a str>,
                              pools: &mut [(&'a str, Vec<T>)],
                              budget: &mut AssignmentBudget| {
        let mut followers = fixed.clone();
        followers.extend(
            optional
                .iter()
                .filter(|(second, _)| changed.contains(*second)),
        );
        let mut swap = |pools: &mut [(&str, Vec<T>)]| {
            for (id, pool) in pools {
                if changed.contains(*id) {
                    std::mem::swap(pool, paired.get_mut(*id).expect("paired candidate pool"));
                }
            }
        };
        swap(pools);
        let result = qualify(component, pools, &followers, budget);
        swap(pools);
        result
    };
    let assignment_stopped = |error: &Error| {
        ModelFault::AssignmentBudget.because(format!(
            "assignment_budget_stopped: tried {MAX_ASSIGNMENTS}/{MAX_ASSIGNMENTS} complete assignments, mixed pairings remain unvisited; {error}"
        ))
    };
    loop {
        let changed: BTreeSet<_> = pairs
            .iter()
            .zip(&active)
            .filter(|(_, enabled)| **enabled)
            .flat_map(|(&(second, first), _)| [first, second])
            .collect();
        budget.stop = Stop::Other;
        let component = if let Some(component) = ready.remove(&changed) {
            Ok(component)
        } else {
            checked += 1;
            pairing_neighbors(preflight(&changed), pools, budget)
        };
        let result =
            component.and_then(|component| qualify_subset(component, &changed, pools, budget));
        let mut blocked = None;
        let error = match result {
            Err(error) if budget.stop == Stop::PoolRejected => error,
            Err(error) if budget.stop == Stop::PairingUnavailable => {
                unavailable += 1;
                last_missing = Some(error.to_string());
                if changed.len() == 2 {
                    blocked = active.iter().position(|&enabled| enabled);
                } else if checked > 1 && may_probe {
                    // 优先预检最先两个子集。探测只沿已证缺邻域的子集收窄，
                    // 并为下一次实际子集预检留一个名额。
                    blocked = isolate_unavailable_pair(&active, |indices| {
                        if checked >= MAX_PAIRING_SUBSETS - 1
                            || matches!(indices, [index] if !checked_single.insert(pairs[*index].0))
                        {
                            return Ok(false);
                        }
                        let selected = indices
                            .iter()
                            .flat_map(|&index| {
                                let (second, first) = pairs[index];
                                [first, second]
                            })
                            .collect();
                        if ready.contains_key(&selected) {
                            return Ok(false);
                        }
                        checked += 1;
                        budget.stop = Stop::Other;
                        match pairing_neighbors(preflight(&selected), pools, budget) {
                            Ok(component) => {
                                ready.insert(selected, component);
                                Ok(false)
                            }
                            Err(error) if budget.stop == Stop::PairingUnavailable => {
                                unavailable += 1;
                                last_missing = Some(error.to_string());
                                Ok(true)
                            }
                            Err(error) => Err(error),
                        }
                    })?;
                    // 无法证明单对失格时继续原枚举。排除一对以后再探测剩余域。
                    may_probe = false;
                }
                error
            }
            other => return other,
        };
        if let Some(i) = blocked {
            // 此位仍为真。删除它并回到同一前缀的首个可用后缀。
            may_probe = true;
            let (second, _) = pairs.remove(i);
            ready.retain(|selected, _| !selected.contains(second));
            active.remove(i);
            active[i..].fill(true);
        } else {
            let i = active.iter().rposition(|&on| on).expect("nonempty pairing");
            active[i] = false;
            active[i + 1..].fill(true);
        }
        let has_next = active.contains(&true);
        if budget.used == MAX_ASSIGNMENTS && (has_next || !ready.is_empty()) {
            budget.stop = Stop::Other;
            return Err(assignment_stopped(&error));
        }
        if !has_next || checked == MAX_PAIRING_SUBSETS {
            let mut error = error;
            // 预检额度与试编额度互相独立。按原配对优先序直接试编已确认的子集。
            let mut ready: Vec<_> = ready.into_iter().collect();
            ready.sort_unstable_by(|(a, _), (b, _)| {
                optional
                    .keys()
                    .map(|id| b.contains(id))
                    .cmp(optional.keys().map(|id| a.contains(id)))
            });
            for (selected, component) in ready {
                if budget.used == MAX_ASSIGNMENTS {
                    budget.stop = Stop::Other;
                    return Err(assignment_stopped(&error));
                }
                budget.stop = Stop::Other;
                match qualify_subset(component, &selected, pools, budget) {
                    Err(rejected) if budget.stop == Stop::PoolRejected => error = rejected,
                    result => return result,
                }
            }
            if !has_next {
                if let Some(reason) = last_missing {
                    budget.stop = Stop::PairingUnavailable;
                    return Err(ModelFault::PairingUnavailable.because(format!(
                        "pairing_unavailable: {unavailable}/{checked} subsets lack a complete neighborhood; {reason}"
                    )));
                }
                return Err(error);
            }
            if budget.used == MAX_ASSIGNMENTS {
                budget.stop = Stop::Other;
                return Err(assignment_stopped(&error));
            }
            budget.stop = Stop::Other;
            return Err(ModelFault::PairingBudget.because(format!(
                "pairing_budget_stopped: checked {checked}/{MAX_PAIRING_SUBSETS} subsets, {unavailable} unavailable, mixed pairings remain unvisited; {error}"
            )));
        }
    }
}

fn arrival_fractions<'a>(
    lane: &'a crate::output::model::LaneEdge,
    arrivals: &'a Arrivals,
) -> impl Iterator<Item = f64> + 'a {
    lane.road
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
        .map(|m| m / lane.length)
}

// 两端都在相邻路幅附近的独立外边必须唯一。构造时使用该邻边的真实切口。
fn fixed_neighbor(
    geometry: EdgeGeometry<'_>,
    corridors: &Groups<'_>,
    arrivals: &Arrivals,
    lane: &crate::output::model::LaneEdge,
) -> Option<geom::recovery::external::Neighbor> {
    let ends = |id: &str| {
        let points = &geometry.curves.get(id)?.centerline.points;
        Some([*points.first()?, *points.last()?])
    };
    let [a, b] = ends(&lane.id)?;
    let mut neighbors = geometry
        .full_traffic
        .lane_graph
        .edges
        .iter()
        .filter_map(|other| {
            let id = other.id.as_str();
            if other.road.is_none() || id == lane.id || corridors.contains_key(id) {
                return None;
            }
            let [c, d] = ends(id)?;
            let radius = (lane.width + other.width) * 0.5;
            let near = |p: [f64; 3], q: [f64; 3]| {
                let gap = (p[0] - q[0]).hypot(p[2] - q[2]) - radius;
                gap > 0. && gap < crate::output::source_shape::MAX_DEVIATION_M
            };
            ((near(a, c) && near(b, d)) || (near(a, d) && near(b, c))).then_some((other, radius))
        });
    let (other, radius) = neighbors.next()?;
    if neighbors.next().is_some() {
        return None;
    }
    geom::recovery::external::Neighbor::new(
        geometry.curves.get(other.id.as_str())?,
        &geometry.repair(&other.id).ok()?.program,
        radius,
        arrival_fractions(other, arrivals),
    )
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
            return Err(mismatch(
                CheckFault::RecoveryInputInconsistent,
                seed,
                "original component partition",
            ));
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
            let winner = selected.remove(id).ok_or_else(|| {
                mismatch(
                    CheckFault::RecoveryInputInconsistent,
                    id,
                    "strict neighbor winner",
                )
            })?;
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
    violations: &'b [BTreeSet<&'a str>],
}

pub(super) fn qualify_joint<'a>(
    traffic: &'a TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    corridors: &Groups<'a>,
    component: Component<'a>,
    trial: strict_joint::Trial<'a>,
) -> Result<BTreeMap<String, geom::recovery::Candidate>> {
    let mut budget = AssignmentBudget {
        used: trial.used,
        ..Default::default()
    };
    let mut qualify = Qualification {
        traffic,
        internal,
        arrivals,
        corridors,
        budget: &mut budget,
        followers: &BTreeMap::new(),
        violations: &trial.violations,
    };
    qualify.select(geometry, component, &trial.pools, |fault, why| {
        fault.because(format!(
            "strict branch recovery {:?}: {why}",
            trial.violations
        ))
    })
}

mod graph;

impl<'a> Qualification<'a, '_> {
    fn select(
        &mut self,
        geometry: EdgeGeometry<'_>,
        component: Component<'a>,
        pools: &[(&str, Vec<geom::recovery::Candidate>)],
        reject: impl Fn(ModelFault, &str) -> Error,
    ) -> Result<BTreeMap<String, geom::recovery::Candidate>> {
        self.budget.stop = Stop::Other;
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
            if let Some(pair) = self.violations.iter().find(|pair| {
                !choices
                    .iter()
                    .any(|(id, c)| pair.contains(id) && c.observation.strict_branch)
            }) {
                // 同件读回已经证明该对有交会变化。仍按完整赋值计费。
                return Err(CheckFault::BranchMeetingsChanged
                    .at(pair, format!("unchanged branch programs {pair:?}")));
            }
            compile(&RecoveryMode::Assignment(choices))
        })
    }
}

fn select_retained<T: Clone>(
    pools: &[(&str, Vec<T>)],
    followers: &BTreeMap<&str, &str>,
    budget: &mut AssignmentBudget,
    reject: impl Fn(ModelFault, &str) -> Error,
    mut compile: impl FnMut(&[(&str, &T)]) -> Result<Vec<u8>>,
) -> Result<BTreeMap<String, T>> {
    budget.stop = Stop::Other;
    let total = &mut budget.used;
    if *total >= MAX_ASSIGNMENTS {
        return Err(reject(
            ModelFault::AssignmentBudget,
            &format!(
                "assignment_budget_stopped: tried {total}/{MAX_ASSIGNMENTS} complete assignments, unvisited combinations remain"
            ),
        ));
    }
    // 两条内边共享一个枚举位。地理方向由候选记录，轮换顺序按边 ID。
    let mut positions = Vec::with_capacity(pools.len());
    let mut sizes = Vec::new();
    for (i, (id, pool)) in pools.iter().enumerate() {
        if let Some(&leader) = followers.get(id) {
            let j = pools[..i]
                .iter()
                .position(|(k, v)| *k == leader && v.len() == pool.len())
                .ok_or_else(|| {
                    reject(
                        ModelFault::RecoveryComponentRejected,
                        "incomplete paired candidate pool",
                    )
                })?;
            positions.push(positions[j]);
        } else {
            positions.push(sizes.len());
            sizes.push(pool.len());
        }
    }
    let mut indices = vec![0; sizes.len()];
    let mut by_rank_sum = false;
    let mut attempted = 0;
    // 有赋值因核对用完额度而没有结论。全部赋值都被拒也不算搜索穷尽。
    let mut undecided = false;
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
                // 试编已成功，随后任何复编错误或字节漂移都必须向上传播。
                budget.stop = Stop::VerificationFailed;
                if compile(&choices)? != trial || compile(&choices)? != trial {
                    return Err(reject(
                        ModelFault::RecoveryResultUnstable,
                        "component LFCA changed on qualification or verification",
                    ));
                }
                budget.stop = Stop::Other;
                return Ok(choices
                    .into_iter()
                    .map(|(id, c)| (id.to_owned(), c.clone()))
                    .collect());
            }
            Err(error) => error,
        };
        undecided |= error.rejection().0 == crate::RejectionCode::RecoveryBudget;
        // 两种次序的最后一项都是全部索引取最大值。
        let Some(i) = (0..sizes.len()).rev().find(|&i| indices[i] + 1 < sizes[i]) else {
            budget.stop = Stop::PoolRejected;
            let fault = if undecided {
                ModelFault::RecoveryPoolUndecided
            } else {
                ModelFault::RecoveryPoolRejected
            };
            let why = format!(
                "retained_pool_rejected: all {attempted} complete assignments failed; last trial: {error}"
            );
            return Err(reject(fault, &why).caused_by(error));
        };
        if *total == MAX_ASSIGNMENTS {
            let why = format!(
                "assignment_budget_stopped: tried {total}/{MAX_ASSIGNMENTS} complete assignments, unvisited combinations remain; last trial: {error}"
            );
            return Err(reject(ModelFault::AssignmentBudget, &why).caused_by(error));
        }
        if attempted == 1
            && matches!(
                error,
                Error::Validation {
                    fault: CheckFault::BranchMeetingsChanged,
                    ..
                }
            )
        {
            let combinations = sizes.iter().copied().fold(1usize, usize::saturating_mul);
            by_rank_sum = combinations > MAX_ASSIGNMENTS - *total + 1;
        }
        if by_rank_sum {
            advance_rank_sum(&mut indices, &sizes);
        } else {
            indices[i] += 1;
            indices[i + 1..].fill(0);
        }
    }
}

/// 在相同索引和内按字典序轮换。该层穷尽后，从下一层的最小赋值继续。
/// 只在首个赋值因分合流交会变化而失败且无法穷举时使用。
fn advance_rank_sum(indices: &mut [usize], sizes: &[usize]) {
    let mut suffix = 0;
    let mut start = 0;
    for i in (0..indices.len()).rev() {
        if suffix > 0 && indices[i] + 1 < sizes[i] {
            indices[i] += 1;
            suffix -= 1;
            start = i + 1;
            break;
        }
        suffix += indices[i];
    }
    if start == 0 {
        suffix += 1;
    }
    for i in (start..indices.len()).rev() {
        indices[i] = suffix.min(sizes[i] - 1);
        suffix -= indices[i];
    }
    debug_assert_eq!(suffix, 0);
}

#[cfg(test)]
mod tests;
