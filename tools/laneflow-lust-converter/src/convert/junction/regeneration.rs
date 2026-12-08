//! 从同一个来源路口取得整组内连接再生成的输入。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::{
    Error, Result,
    output::{
        emit::junction_regeneration::{
            FixedExternalContact, JunctionReplacement, JunctionStation, source_station_at,
        },
        model::{ManeuverPath, Movement},
    },
    sumo::{SUMO_ID_PREFIX, SumoLane, SumoNetwork, net::SumoJunction},
};

use super::{NormalizedTopology, RequestBindings, requests::RequestBinding};

pub(crate) struct JunctionInput<'a> {
    /// 按来源环顺序投影到与车道一致的规范坐标。
    pub contour: Vec<[f64; 3]>,
    #[cfg(test)]
    pub approaches: Vec<&'a SumoLane>,
    pub maneuvers: Vec<ManeuverInput<'a>>,
    fixed_departures: BTreeSet<String>,
    source_windows: BTreeMap<String, [f64; 2]>,
}

pub(crate) struct ManeuverInput<'a> {
    pub movement: &'a Movement,
    pub path: &'a ManeuverPath,
    pub entry: &'a SumoLane,
    pub exit: &'a SumoLane,
    pub request: Option<&'a RequestBinding>,
}

/// 机动重选共用首轮还未消耗的资格与端点初筛额度。
#[derive(Default)]
pub(super) struct RegenerationBudgets<'p>(BTreeMap<&'p str, ManeuverBudget>);

impl RegenerationBudgets<'_> {
    pub(super) fn into_remaining_sweep_work(self) -> BTreeMap<String, usize> {
        self.0
            .into_iter()
            .map(|(id, budget)| (id.to_owned(), budget.sweep_work))
            .collect()
    }
}

struct ManeuverBudget {
    sweep_work: usize,
    endpoint_work: usize,
}

impl Default for ManeuverBudget {
    fn default() -> Self {
        Self {
            sweep_work: 8_000_000,
            endpoint_work: 16_384,
        }
    }
}

pub(super) struct SearchConstraints<'a, 'p> {
    arrival_sites: &'a BTreeMap<String, BTreeSet<u32>>,
    fixed_external: Option<&'a FixedExternalContact>,
    budgets: &'a mut RegenerationBudgets<'p>,
}

impl<'a, 'p> SearchConstraints<'a, 'p> {
    pub(super) fn new(
        arrival_sites: &'a BTreeMap<String, BTreeSet<u32>>,
        budgets: &'a mut RegenerationBudgets<'p>,
    ) -> Self {
        Self {
            arrival_sites,
            fixed_external: None,
            budgets,
        }
    }
}

impl<'a> JunctionInput<'a> {
    /// 缺少来源轮廓时返回 `None`，保留轮廓与请求旁证各自的缺失状态。
    pub(crate) fn from_source(
        network: &'a SumoNetwork,
        topology: &'a NormalizedTopology,
        requests: &'a RequestBindings,
        junction: &SumoJunction,
    ) -> Result<Option<Self>> {
        let Some(shape) = junction.shape()? else {
            return Ok(None);
        };
        let origin = network.location.canonical_origin()?;
        let contour = shape
            .into_iter()
            .map(|point| network.location.canonical_point(origin, point))
            .collect::<Result<_>>()?;

        let roads: HashSet<_> = network
            .edges
            .iter()
            .filter(|edge| {
                !edge.function_internal
                    && (edge.from_junction_id.as_deref() == Some(junction.id.as_str())
                        || edge.to_junction_id.as_deref() == Some(junction.id.as_str()))
            })
            .map(|edge| edge.id.as_str())
            .collect();
        let approaches: Vec<_> = network
            .lanes
            .iter()
            .filter(|lane| roads.contains(lane.edge_id.as_str()))
            .collect();
        let lanes_by_id: HashMap<_, _> = approaches
            .iter()
            .map(|&lane| (lane.id.as_str(), lane))
            .collect();
        let junction_id = format!("{SUMO_ID_PREFIX}{}", junction.id);
        let movements: HashMap<_, _> = topology
            .movements
            .iter()
            .filter(|movement| movement.junction_id == junction_id)
            .map(|movement| (movement.id.as_str(), movement))
            .collect();
        let approach = |id: &str| {
            id.strip_prefix(SUMO_ID_PREFIX)
                .and_then(|id| lanes_by_id.get(id).copied())
                .ok_or_else(|| {
                    Error::SumoModel(format!(
                        "junction {:?} maneuver references an unknown approach lane {id:?}",
                        junction.id
                    ))
                })
        };
        let maneuvers = topology
            .maneuver_paths
            .iter()
            .filter_map(|path| {
                movements
                    .get(path.movement_id.as_str())
                    .map(|&movement| (path, movement))
            })
            .map(|(path, movement)| {
                Ok(ManeuverInput {
                    movement,
                    path,
                    entry: approach(&path.entry_edge_id)?,
                    exit: approach(&path.exit_edge_id)?,
                    request: requests.binding(&path.id),
                })
            })
            .collect::<Result<_>>()?;

        Ok(Some(Self {
            contour,
            #[cfg(test)]
            approaches,
            maneuvers,
            fixed_departures: BTreeSet::new(),
            source_windows: BTreeMap::new(),
        }))
    }
}

impl JunctionInput<'_> {
    pub(crate) fn keep_source_departure(&mut self, lane_id: &str) {
        self.fixed_departures.insert(lane_id.to_owned());
    }

    pub(super) fn keep_source_windows(&mut self, extents: &BTreeMap<&str, [f64; 2]>) {
        for maneuver in &self.maneuvers {
            for lane in [&maneuver.path.entry_edge_id, &maneuver.path.exit_edge_id] {
                if let Some(&extent) = extents.get(lane.as_str()) {
                    self.source_windows.insert(lane.clone(), extent);
                }
            }
        }
    }

    pub(crate) fn source_speed_limit(&self) -> Result<f64> {
        let mut limit = f64::INFINITY;
        for lane in self
            .maneuvers
            .iter()
            .flat_map(|path| [path.entry, path.exit])
        {
            let speed = lane.speed.to_f64()?;
            if !speed.is_finite() || speed <= 0.0 {
                return Err(Error::SumoModel(format!(
                    "invalid approach speed on {:?}",
                    lane.id
                )));
            }
            limit = limit.min(speed);
        }
        Ok(limit)
    }

    /// 为显式选择的来源机动计算接合方案。共享车道在同一方向只取一个接点。
    /// 有限候选失败只表示本轮找不到已核验的接合，不能当成全局无解。
    #[cfg(test)]
    pub(crate) fn plan(
        &self,
        network: &SumoNetwork,
        direction: laneflow_compiler::GeometryDirectionProfile,
        profiles: &[&crate::output::model::VehicleProfile],
        path_ids: &[&str],
        speed_m_s: f64,
    ) -> Result<Vec<JunctionReplacement>> {
        self.plan_with_arrival_sites(
            network,
            direction,
            profiles,
            path_ids,
            speed_m_s,
            SearchConstraints::new(&BTreeMap::new(), &mut RegenerationBudgets::default()),
        )
    }

    /// 站位按原始非内部车道标识和绝对来源毫米提供。
    /// 此处只保留站位的几何空间，路线仍由编译和读回核对。
    pub(super) fn plan_with_arrival_sites<'p>(
        &self,
        network: &SumoNetwork,
        direction: laneflow_compiler::GeometryDirectionProfile,
        profiles: &[&crate::output::model::VehicleProfile],
        path_ids: &[&'p str],
        speed_m_s: f64,
        constraints: SearchConstraints<'_, 'p>,
    ) -> Result<Vec<JunctionReplacement>> {
        let plan = self.search(
            network,
            direction,
            profiles,
            path_ids,
            speed_m_s,
            constraints,
        )?;
        if plan.rejected.is_empty() {
            return Ok(plan.replacements);
        }
        Err(Error::SumoModel(format!(
            "qualified {}/{} regeneration maneuvers; missing: {:?}",
            plan.replacements.len(),
            path_ids.len(),
            plan.rejected,
        )))
    }

    pub(super) fn plan_fixed_external(
        &self,
        network: &SumoNetwork,
        direction: laneflow_compiler::GeometryDirectionProfile,
        profiles: &[&crate::output::model::VehicleProfile],
        speed_m_s: f64,
        arrival_sites: &BTreeMap<String, BTreeSet<u32>>,
        witness: &FixedExternalContact,
    ) -> Result<Option<JunctionReplacement>> {
        let plan = self.search(
            network,
            direction,
            profiles,
            &[witness.path_id.as_str()],
            speed_m_s,
            SearchConstraints {
                arrival_sites,
                fixed_external: Some(witness),
                budgets: &mut RegenerationBudgets::default(),
            },
        )?;
        Ok(plan.replacements.into_iter().next())
    }

    fn search<'p>(
        &self,
        network: &SumoNetwork,
        direction: laneflow_compiler::GeometryDirectionProfile,
        profiles: &[&crate::output::model::VehicleProfile],
        path_ids: &[&'p str],
        speed_m_s: f64,
        constraints: SearchConstraints<'_, 'p>,
    ) -> Result<JunctionPlan<'p>> {
        use crate::output::geom::{
            junction_curve::{
                Curve, may_try_piecewise_turn, synthesize_from, synthesize_piecewise_turn,
            },
            junction_sweep::{SweepRejection, SweepSurface, vehicle_bodies},
        };

        if profiles.is_empty() || !speed_m_s.is_finite() || speed_m_s <= 0.0 {
            return Err(Error::SumoModel(
                "junction regeneration requires vehicle evidence and a positive speed".into(),
            ));
        }
        let origin = network.location.canonical_origin()?;
        let distinct_bodies = vehicle_bodies(profiles.iter().copied())?;
        let shared_vehicle_proof = distinct_bodies.len() > 1;
        let points = |lane: &SumoLane| {
            lane.shape
                .iter()
                .map(|&point| network.location.canonical_point(origin, point))
                .collect::<Result<Vec<_>>>()
        };
        let width = |lane: &SumoLane| -> Result<f64> {
            Ok(lane
                .width
                .map(|width| width.to_f64())
                .transpose()?
                .unwrap_or(crate::output::emit::SUMO_LANE_WIDTH_METERS))
        };
        let movements: HashMap<_, _> = self
            .maneuvers
            .iter()
            .map(|maneuver| (maneuver.path.id.as_str(), maneuver))
            .collect();
        let mut pending = Vec::with_capacity(path_ids.len());
        let mut original_order = HashMap::with_capacity(path_ids.len());
        let mut entry_users = HashMap::<&str, usize>::new();
        for (index, &path_id) in path_ids.iter().enumerate() {
            if original_order.insert(path_id, index).is_some() {
                return Err(Error::SumoModel(format!(
                    "duplicate regeneration maneuver {path_id:?}"
                )));
            }
            let maneuver = movements.get(path_id).ok_or_else(|| {
                Error::SumoModel(format!(
                    "regeneration maneuver {path_id:?} does not belong to selected junction"
                ))
            })?;
            let entry = points(maneuver.entry)?;
            let exit = points(maneuver.exit)?;
            let trial_surface = [
                self.contour.iter().map(|&[x, _, z]| [x, z]).collect(),
                regeneration_strip(&entry, width(maneuver.entry)?, true)
                    .ok_or_else(|| invalid_strip(&maneuver.entry.id))?,
                regeneration_strip(&exit, width(maneuver.exit)?, false)
                    .ok_or_else(|| invalid_strip(&maneuver.exit.id))?,
            ];
            let piecewise_turn = shared_vehicle_proof
                && may_try_piecewise_turn(
                    regeneration_anchor(
                        &entry,
                        JunctionStation {
                            chord: entry.len() - 2,
                            fraction: 1.0,
                        },
                    ),
                    regeneration_anchor(
                        &exit,
                        JunctionStation {
                            chord: 0,
                            fraction: 0.0,
                        },
                    ),
                );
            *entry_users.entry(maneuver.entry.id.as_str()).or_default() += 1;
            pending.push((
                path_id,
                *maneuver,
                entry,
                exit,
                trial_surface,
                piecewise_turn,
            ));
        }
        if shared_vehicle_proof {
            // 共享入口先给需要较多接点约束的转向定站，再尝试同车道的其他机动。
            pending.sort_by_key(|(_, maneuver, _, _, _, piecewise_turn)| {
                !(*piecewise_turn && entry_users[maneuver.entry.id.as_str()] > 1)
            });
        }

        let mut departing = HashMap::new();
        let mut arriving = HashMap::new();
        let mut replacements = Vec::with_capacity(path_ids.len());
        let mut rejections = Vec::new();
        let mut contact_work = 500_000;
        const NEAR_EXIT_PREFIXES: &[f64] = &[0.025, 0.05];
        for (path_id, maneuver, entry, exit, trial_surface, piecewise_turn) in pending {
            let mut entry_stations = match departing.get(maneuver.entry.id.as_str()) {
                Some(&station) => vec![station],
                None => attachment_stations(
                    maneuver.entry,
                    &entry,
                    constraints.arrival_sites.get(&maneuver.entry.id),
                    true,
                    shared_vehicle_proof,
                    false,
                    None,
                )?,
            };
            if self.fixed_departures.contains(&maneuver.path.entry_edge_id) {
                entry_stations
                    .retain(|station| station.chord + 2 == entry.len() && station.fraction == 1.0);
            }
            let mut exit_stations = match arriving.get(maneuver.exit.id.as_str()) {
                Some(&station) => vec![station],
                None => attachment_stations(
                    maneuver.exit,
                    &exit,
                    constraints.arrival_sites.get(&maneuver.exit.id),
                    false,
                    shared_vehicle_proof,
                    piecewise_turn,
                    constraints.fixed_external.map(|_| NEAR_EXIT_PREFIXES),
                )?,
            };
            if let Some(&[_, latest]) = self.source_windows.get(&maneuver.path.entry_edge_id) {
                retain_source_window(&mut entry_stations, &entry, maneuver.entry, latest, true)?;
            }
            if let Some(&[earliest, _]) = self.source_windows.get(&maneuver.path.exit_edge_id) {
                retain_source_window(&mut exit_stations, &exit, maneuver.exit, earliest, false)?;
            }
            const PROOF_WORK_LIMIT: usize = 1_000_000;
            let mut sweeps = SweepResults::default();
            let ManeuverBudget {
                sweep_work: work,
                endpoint_work,
            } = constraints.budgets.0.entry(path_id).or_default();
            let preparation_work = (*work).min(PROOF_WORK_LIMIT);
            let mut proof_limit = preparation_work;
            let surface = SweepSurface::prepare(&trial_surface, &mut proof_limit);
            *work -= preparation_work - proof_limit;
            let surface = match surface {
                Ok(surface) => surface,
                Err(rejection) => {
                    sweeps.record(rejection);
                    rejections.push((path_id, sweeps, *work));
                    continue;
                }
            };
            let single_entry = entry_stations.len() == 1;
            // 固定接点的车身已越界时，没有候选曲线能改变该姿态。
            // 静态初筛和连续曲线资格各自使用独立额度。
            let mut keeps_endpoint = |points: &[[f64; 3]], station| {
                let anchor = regeneration_anchor(points, station);
                let outside = distinct_bodies.iter().any(|&(length_mm, body)| {
                    surface.certify_endpoint_pose(
                        anchor.point,
                        anchor.tangent,
                        body,
                        length_mm,
                        endpoint_work,
                    ) == Err(SweepRejection::OutsideSurface)
                });
                if outside {
                    sweeps.outside_endpoints += 1;
                }
                !outside
            };
            entry_stations.retain(|&station| keeps_endpoint(&entry, station));
            exit_stations.retain(|&station| keeps_endpoint(&exit, station));
            let mut pairs: Vec<_> = entry_stations
                .iter()
                .flat_map(|&entry| exit_stations.iter().map(move |&exit| (entry, exit)))
                .collect();
            if shared_vehicle_proof {
                // 先用两个入口弦的中点尝试保留出口，再尝试越过出口首弦。
                // 同一对接点只试一次，其余候选保留旧顺序。
                pairs.sort_by_key(|&(entry, exit)| {
                    if entry.fraction != 0.5 {
                        2
                    } else if exit.chord == 0 && exit.fraction == 0.0 {
                        0
                    } else if exit.chord == 1 && matches!(exit.fraction, 0.25 | 0.375) {
                        1
                    } else {
                        2
                    }
                });
            }
            let mut prove = |curve: &Curve, points: &[[f64; 3]], work: &mut usize| {
                *work > 0
                    && distinct_bodies.iter().all(|&(length_mm, body)| {
                        let mut allowance = (*work).min(proof_limit);
                        let before = allowance;
                        let proof = surface
                            .certify(curve.controls(), body, length_mm, speed_m_s, &mut allowance)
                            .and_then(|()| {
                                surface.certify_candidate_chords(
                                    points,
                                    body,
                                    length_mm,
                                    &mut allowance,
                                )
                            });
                        *work -= before - allowance;
                        if let Err(rejection) = proof {
                            sweeps.record(rejection);
                        }
                        proof.is_ok()
                    })
            };
            // 分段搜索与单段共享原有总额度，先用最接近布局的站位。
            let mut candidate = None;
            if piecewise_turn && constraints.fixed_external.is_none() {
                let allowance = (*work).min(4_000_000);
                let mut turn_work = allowance;
                for &(entry_station, exit_station) in pairs.iter().filter(|&&(entry, exit)| {
                    (entry.fraction == 0.375 || single_entry) && exit.fraction == 0.575
                }) {
                    if turn_work == 0 {
                        break;
                    }
                    let start = regeneration_anchor(&entry, entry_station);
                    let finish = regeneration_anchor(&exit, exit_station);
                    let reference = regeneration_anchor(
                        &exit,
                        JunctionStation {
                            chord: exit_station.chord,
                            fraction: exit_station.fraction - 0.025,
                        },
                    );
                    if let Some(points) = synthesize_piecewise_turn(
                        start,
                        reference.point,
                        finish,
                        direction,
                        |curve, points| prove(curve, points, &mut turn_work),
                    ) {
                        candidate = Some((entry_station, exit_station, points));
                        break;
                    }
                }
                *work -= allowance - turn_work;
            }
            let mut deferred = Vec::new();
            for (entry_station, exit_station) in pairs {
                if candidate.is_some()
                    || *work == 0
                    || (constraints.fixed_external.is_some() && contact_work == 0)
                {
                    break;
                }
                let start = regeneration_anchor(&entry, entry_station);
                let finish = regeneration_anchor(&exit, exit_station);
                let mut next = 0;
                if let Some((_, points)) =
                    synthesize_from(start, finish, direction, &mut next, |curve, points| {
                        prove(curve, points, work)
                    })
                {
                    if constraints.fixed_external.is_some_and(|witness| {
                        !witness.accepts(entry_station, exit_station, &points, &mut contact_work)
                    }) {
                        deferred.push((entry_station, exit_station, next));
                        continue;
                    }
                    candidate = Some((entry_station, exit_station, points));
                    break;
                }
            }
            // 先保留首轮按接点改选的顺序。首轮没有结果时，再核对接点相同的其他
            // 曲线，沿用同一机动扫掠和邻道接触额度。
            if let Some(witness) = constraints.fixed_external
                && candidate.is_none()
            {
                for (entry_station, exit_station, mut next) in deferred {
                    if *work == 0 || contact_work == 0 {
                        break;
                    }
                    let start = regeneration_anchor(&entry, entry_station);
                    let finish = regeneration_anchor(&exit, exit_station);
                    if let Some((_, points)) =
                        synthesize_from(start, finish, direction, &mut next, |curve, points| {
                            contact_work > 0
                                && prove(curve, points, work)
                                && witness.accepts(
                                    entry_station,
                                    exit_station,
                                    points,
                                    &mut contact_work,
                                )
                        })
                    {
                        candidate = Some((entry_station, exit_station, points));
                        break;
                    }
                }
            }
            let Some((entry, exit, points)) = candidate else {
                rejections.push((path_id, sweeps, *work));
                continue;
            };
            let replacement = JunctionReplacement {
                path_id: path_id.to_owned(),
                entry,
                exit,
                points,
                speed_m_s,
                sweep_surface: Some(trial_surface),
            };
            departing.insert(maneuver.entry.id.as_str(), replacement.entry);
            arriving.insert(maneuver.exit.id.as_str(), replacement.exit);
            replacements.push(replacement);
        }
        if shared_vehicle_proof {
            replacements.sort_by_key(|plan| original_order[plan.path_id.as_str()]);
            rejections.sort_by_key(|(id, _, _)| original_order[id]);
        }
        Ok(JunctionPlan {
            replacements,
            rejected: rejections,
        })
    }
}

struct JunctionPlan<'p> {
    replacements: Vec<JunctionReplacement>,
    /// 机动、扫掠拒绝原因计数及剩余预算。
    rejected: Vec<(&'p str, SweepResults, usize)>,
}

#[derive(Default)]
struct SweepResults {
    candidate_rejections: [usize; 6],
    outside_endpoints: usize,
}

impl SweepResults {
    fn record(&mut self, rejection: crate::output::geom::junction_sweep::SweepRejection) {
        use crate::output::geom::junction_sweep::SweepRejection;

        let index = match rejection {
            SweepRejection::InvalidInput => 0,
            SweepRejection::SteeringAngle => 1,
            SweepRejection::SteeringRate => 2,
            SweepRejection::OutsideSurface => 3,
            SweepRejection::Unproven => 4,
            SweepRejection::WorkLimit => 5,
        };
        self.candidate_rejections[index] += 1;
    }
}

impl std::fmt::Debug for SweepResults {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("sweep rejections")
            .field("invalid", &self.candidate_rejections[0])
            .field("steering_angle", &self.candidate_rejections[1])
            .field("steering_rate", &self.candidate_rejections[2])
            .field("outside_surface", &self.candidate_rejections[3])
            .field("outside_endpoints", &self.outside_endpoints)
            .field("unproven", &self.candidate_rejections[4])
            .field("work_limit", &self.candidate_rejections[5])
            .finish()
    }
}

fn invalid_strip(id: &str) -> Error {
    Error::SumoModel(format!(
        "invalid approach strip for junction regeneration lane {id:?}"
    ))
}

fn attachment_stations(
    lane: &SumoLane,
    points: &[[f64; 3]],
    sites: Option<&BTreeSet<u32>>,
    entry: bool,
    shared_vehicle_proof: bool,
    piecewise_turn: bool,
    exit_prefixes: Option<&[f64]>,
) -> Result<Vec<JunctionStation>> {
    let chords = points.len() - 1;
    let mut stations = if let Some(fractions) = exit_prefixes {
        fractions
            .iter()
            .map(|&fraction| JunctionStation { chord: 0, fraction })
            .collect()
    } else {
        standard_attachment_stations(chords, entry, shared_vehicle_proof, piecewise_turn)
    };
    if let Some((&first, &last)) = sites.and_then(|sites| sites.first().zip(sites.last())) {
        let length_mm = lane.length.to_strict_positive_millis()?;
        let distances = source_arclength(points);
        let total = distances[chords];
        if first == 0 || u64::from(last) >= length_mm || !total.is_finite() || total <= 0.0 {
            return Err(Error::SumoModel(format!(
                "invalid absolute arrival range [{first}, {last}] mm on {:?}",
                lane.id
            )));
        }
        let position = if entry { last } else { first };
        let along = f64::from(position) / length_mm as f64 * total;
        let chord = distances.partition_point(|&knot| knot <= along) - 1;
        let arrival = JunctionStation {
            chord,
            fraction: (along - distances[chord]) / (distances[chord + 1] - distances[chord]),
        };
        stations.retain(|&attachment| {
            let (before, after) = if entry {
                (arrival, attachment)
            } else {
                (attachment, arrival)
            };
            supports_arrival_gap(points, &distances, before, after)
        });
        if stations.is_empty() && exit_prefixes.is_none() {
            return Err(Error::SumoModel(format!(
                "no attachment station preserving arrival {position} mm on {:?}",
                lane.id
            )));
        }
    }
    Ok(stations)
}

/// 仅排除裁切必然移除原窗口站位的接点。保留候选仍须通过完整制品读回。
fn retain_source_window(
    stations: &mut Vec<JunctionStation>,
    points: &[[f64; 3]],
    lane: &SumoLane,
    limit_m: f64,
    departure: bool,
) -> Result<()> {
    let length_m = lane.length.to_f64()?;
    let mut retained = Vec::with_capacity(stations.len());
    for &station in stations.iter() {
        let position = source_station_at(points, length_m, station, &lane.id)?;
        if (departure && position >= limit_m) || (!departure && position <= limit_m) {
            retained.push(station);
        }
    }
    if retained.is_empty() && !stations.is_empty() {
        let end = if departure { "departure" } else { "arrival" };
        return Err(Error::SumoModel(format!(
            "no {end} attachment preserving required source station {limit_m:.3} m on {:?}",
            lane.id
        )));
    }
    *stations = retained;
    Ok(())
}

fn standard_attachment_stations(
    chords: usize,
    entry: bool,
    shared_vehicle_proof: bool,
    piecewise_turn: bool,
) -> Vec<JunctionStation> {
    let mut stations = Vec::new();
    if !entry && chords > 1 {
        if piecewise_turn {
            stations.push(JunctionStation {
                chord: 1,
                fraction: 0.575,
            });
        }
        if shared_vehicle_proof {
            stations.push(JunctionStation {
                chord: 1,
                fraction: 0.25,
            });
        }
        stations.push(JunctionStation {
            chord: 1,
            fraction: 0.625,
        });
    }
    for offset in 0..chords.min(2) {
        let chord = if entry { chords - 1 - offset } else { offset };
        for fraction in [0.5, 0.375, 0.75] {
            stations.push(JunctionStation { chord, fraction });
        }
    }
    stations.push(if entry {
        JunctionStation {
            chord: chords - 1,
            fraction: 1.0,
        }
    } else {
        JunctionStation {
            chord: 0,
            fraction: 0.0,
        }
    });
    stations
}

fn source_arclength(points: &[[f64; 3]]) -> Vec<f64> {
    let mut distances = vec![0.0];
    for pair in points.windows(2) {
        let chord = (0..3)
            .map(|i| (pair[1][i] - pair[0][i]).powi(2))
            .sum::<f64>()
            .sqrt();
        distances.push(distances.last().expect("distance origin") + chord);
    }
    distances
}

fn supports_arrival_gap(
    points: &[[f64; 3]],
    distances: &[f64],
    before: JunctionStation,
    after: JunctionStation,
) -> bool {
    let along = |station: JunctionStation| {
        let a = distances[station.chord];
        a + station.fraction * (distances[station.chord + 1] - a)
    };
    let low = along(before);
    let high = along(after);
    if high - low <= 0.1 {
        return false;
    }
    let mut vertices = std::iter::once(regeneration_anchor(points, before).point)
        .chain(
            points
                .iter()
                .zip(distances)
                .filter_map(|(&point, &station)| {
                    (low < station && station < high).then_some(point)
                }),
        )
        .chain(std::iter::once(regeneration_anchor(points, after).point))
        .map(|point| point.map(|coordinate| coordinate as f32));
    let mut previous = vertices.next().expect("lower station");
    vertices.all(|point| {
        let chord = (point[0] - previous[0])
            .hypot(point[1] - previous[1])
            .hypot(point[2] - previous[2]);
        previous = point;
        chord > 0.1
    })
}

fn regeneration_anchor(
    points: &[[f64; 3]],
    station: JunctionStation,
) -> crate::output::geom::junction_curve::Anchor {
    use crate::output::geom::junction_curve::Anchor;

    let start = points[station.chord];
    let end = points[station.chord + 1];
    let tangent = std::array::from_fn(|i| end[i] - start[i]);
    let point = match station.fraction {
        0.0 => start,
        1.0 => end,
        fraction => std::array::from_fn(|i| start[i] + tangent[i] * fraction),
    };
    Anchor {
        point,
        tangent,
        curvature: [0.0; 3],
    }
}

// 名义车道条带的 30 mm 接缝重叠只沿切向，覆盖来源边界的厘米级拼接误差。
fn regeneration_strip(points: &[[f64; 3]], width: f64, entry: bool) -> Option<Vec<[f64; 2]>> {
    if points.len() < 2 || !width.is_finite() || width <= 0.0 {
        return None;
    }
    let mut spine: Vec<_> = points.iter().map(|&[x, _, z]| [x, z]).collect();
    let directions: Vec<_> = spine
        .windows(2)
        .map(|pair| {
            let [x, z] = [pair[1][0] - pair[0][0], pair[1][1] - pair[0][1]];
            let length = x.hypot(z);
            (length.is_finite() && length > 0.0).then_some([x / length, z / length])
        })
        .collect::<Option<_>>()?;
    let last = spine.len() - 1;
    let (join, [x, z], scale) = if entry {
        (last, directions[last - 1], 0.03)
    } else {
        (0, directions[0], -0.03)
    };
    spine[join][0] += x * scale;
    spine[join][1] += z * scale;
    let mut left = Vec::with_capacity(spine.len());
    let mut right = Vec::with_capacity(spine.len());
    for (i, [x, z]) in spine.into_iter().enumerate() {
        let [in_x, in_z] = directions[i.saturating_sub(1)];
        let [out_x, out_z] = directions[i.min(directions.len() - 1)];
        let denominator = 1.0 + in_x * out_x + in_z * out_z;
        if denominator <= 0.0 {
            return None;
        }
        let miter = width * 0.5 / denominator;
        let [dx, dz] = [-miter * (in_z + out_z), miter * (in_x + out_x)];
        left.push([x + dx, z + dz]);
        right.push([x - dx, z - dz]);
    }
    left.extend(right.into_iter().rev());
    Some(left)
}
#[cfg(test)]
mod tests {
    mod fixed_contact;
    mod shared_fork;
    use super::*;
    use crate::{
        config::Delivery,
        convert::{
            junction::{StubWeldGate, normalize_junctions},
            profiles::VehicleProfiles,
        },
        source::verify::prepare_verified_lust_inputs,
        sumo::parse_sumo_network_xml,
    };
    use laneflow_compiler::GeometryDirectionProfile;

    #[test]
    fn source_window_limits_allow_cuts_outside_the_window() {
        let network = parse_sumo_network_xml(include_str!(
            "../../../tests/fixtures/minimal/t-junction.net.xml"
        ))
        .unwrap();
        let lane = network.lane("west_0").unwrap();
        let length = lane.length.to_f64().unwrap();
        let points = [[0.0, 0.0, 0.0], [0.0, 4.0, 3.0]];
        let candidates = [0.25, 0.5, 0.75].map(|fraction| JunctionStation { chord: 0, fraction });
        for (departure, keep) in [(false, 0), (true, 2)] {
            let mut stations = candidates.to_vec();
            retain_source_window(
                &mut stations,
                &points,
                lane,
                length * candidates[keep].fraction,
                departure,
            )
            .unwrap();
            assert_eq!(stations, [candidates[keep]]);
        }
    }

    #[test]
    fn endpoint_reselection_keeps_spent_maneuver_budget() {
        let network = parse_sumo_network_xml(include_str!(
            "../../../tests/fixtures/minimal/shared-lane-cuts.net.xml"
        ))
        .unwrap();
        let topology = normalize_junctions(&network, &StubWeldGate::BlockedDomain).unwrap();
        let requests = RequestBindings::new(&network, &topology);
        let mut input = JunctionInput::from_source(
            &network,
            &topology,
            &requests,
            network.junction("A").unwrap(),
        )
        .unwrap()
        .unwrap();
        let profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .unwrap();
        let path_id = input.maneuvers[0].path.id.as_str();
        let paths = [path_id];
        let profiles = [&profiles.rows()[0]];
        let direction = GeometryDirectionProfile::Balanced2Deg;
        let sites = BTreeMap::new();
        let mut budgets = RegenerationBudgets::default();
        let first = input
            .plan_with_arrival_sites(
                &network,
                direction,
                &profiles,
                &paths,
                5.0,
                SearchConstraints::new(&sites, &mut budgets),
            )
            .unwrap();
        assert_eq!(first[0].exit.fraction, 0.5);
        let initial = ManeuverBudget::default();
        let spent = budgets.0.get_mut(path_id).unwrap();
        assert!(spent.sweep_work < initial.sweep_work);
        assert!(spent.endpoint_work < initial.endpoint_work);
        let remaining_endpoints = spent.endpoint_work;
        spent.sweep_work = 0;
        input.keep_source_windows(&BTreeMap::from([("sumo:ab_0", [9.949, 10.051])]));
        let retry = input
            .search(
                &network,
                direction,
                &profiles,
                &paths,
                5.0,
                SearchConstraints::new(&sites, &mut budgets),
            )
            .unwrap();
        assert!(retry.replacements.is_empty());
        assert_eq!(retry.rejected.len(), 1);
        assert_eq!(retry.rejected[0].0, path_id);
        assert_eq!(retry.rejected[0].1.candidate_rejections[5], 1);
        assert_eq!(retry.rejected[0].2, 0);
        assert_eq!(budgets.0[path_id].endpoint_work, remaining_endpoints);
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3"]
    fn lust_158_has_one_input_for_all_eight_source_maneuvers() {
        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        let topology = normalize_junctions(
            &network,
            &StubWeldGate::VerifiedDomain {
                net_digest: source.report_source().net_digest().map(str::to_owned),
            },
        )
        .expect("normalize the source topology");
        let requests = RequestBindings::new(&network, &topology);
        let junction = network.junction("-158").expect("source junction");
        let input = JunctionInput::from_source(&network, &topology, &requests, junction)
            .expect("regeneration input")
            .expect("source contour");

        assert_eq!(input.contour.len(), 6);
        assert_eq!(input.contour[0], [-435.39, 0.0, 1_291.36]);
        assert_eq!(input.contour[5], [-435.61, 0.0, 1_275.0]);
        assert_eq!(input.approaches.len(), 14);
        assert_eq!(input.maneuvers.len(), 8);
        assert!(input.maneuvers.iter().all(|maneuver| {
            maneuver.request.is_some() && maneuver.movement.junction_id == "sumo:-158"
        }));

        let turn_id =
            &topology.path_by_connection[&("-30892#2".to_owned(), 2, "-30298".to_owned(), 1)];
        let turn = input
            .maneuvers
            .iter()
            .find(|maneuver| maneuver.path.id == *turn_id)
            .expect("source left turn");
        assert_eq!(
            turn.path.internal_edge_ids,
            ["sumo::-158_3_0", "sumo::-158_8_0"]
        );
        assert_eq!(turn.entry.id, "-30892#2_2");
        assert_eq!(turn.exit.id, "-30298_1");
        let request = turn.request.expect("terminal request binding");
        assert_eq!(request.index, 3);
        assert_eq!(request.internal_lane_id, "sumo::-158_8_0");
        assert_eq!(request.response, "11100000");
        assert_eq!(request.cont, Some(true));
        let through = input
            .maneuvers
            .iter()
            .find(|maneuver| maneuver.entry.id == turn.entry.id && maneuver.exit.id == "-30892#3_2")
            .expect("shared-entry through maneuver");
        assert_eq!(requests.foes(&turn.path.id, &through.path.id), Some(false));
        let opposite: Vec<_> = input
            .maneuvers
            .iter()
            .filter(|maneuver| maneuver.movement.from_road_edge_id == "--30892#3")
            .filter(|maneuver| maneuver.movement.to_road_edge_id == "--30892#2")
            .collect();
        assert_eq!(opposite.len(), 3);
        assert!(
            opposite
                .iter()
                .all(|maneuver| { requests.foes(&turn.path.id, &maneuver.path.id) == Some(true) })
        );

        let obligations = requests.source_yield(&turn.path.id).expect("source yield");
        assert_eq!(obligations.cont, Some(true));
        let expected: HashSet<_> = opposite
            .iter()
            .map(|maneuver| maneuver.path.id.as_str())
            .collect();
        assert_eq!(
            obligations.yield_to.into_iter().collect::<HashSet<_>>(),
            expected
        );

        let profiles = VehicleProfiles::read_verified(source.source(), Delivery::Executable)
            .expect("vehicle geometry");
        let passenger = profiles
            .rows()
            .iter()
            .find(|p| p.id == "sumo:passenger1")
            .expect("passenger1");
        let plans = input
            .plan(
                &network,
                GeometryDirectionProfile::Balanced2Deg,
                &[passenger],
                &[turn_id],
                1.2,
            )
            .expect("qualify the pinned-source left turn");
        let [left] = plans.as_slice() else {
            panic!("expected one left-turn plan");
        };
        assert_eq!(left.path_id, *turn_id);
        assert!(left.entry.fraction < 1.0);
        assert!(left.exit.chord > 0 || left.exit.fraction > 0.0);
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3; geometry-only owner search"]
    fn lust_158_scoped_geometry_search() {
        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let mut network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        slice_source_owners(&mut network, &["-158"]);
        let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted)
            .expect("normalize the source owner");
        let requests = RequestBindings::new(&network, &topology);
        let input = JunctionInput::from_source(
            &network,
            &topology,
            &requests,
            network.junction("-158").expect("source junction"),
        )
        .expect("source owner")
        .expect("source contour");
        assert_eq!(input.maneuvers.len(), 8);
        assert_eq!(input.approaches.len(), 14);

        let profiles = VehicleProfiles::read_verified(source.source(), Delivery::Executable)
            .expect("vehicle geometry");
        let passenger = profiles
            .rows()
            .iter()
            .find(|profile| profile.id == "sumo:passenger1")
            .expect("passenger1");
        let mut ordered: Vec<_> = input.maneuvers.iter().collect();
        ordered.sort_by_key(|maneuver| match maneuver.request.map(|row| row.index) {
            Some(3) => 0,
            Some(4) => 1,
            Some(index) => index + 2,
            None => usize::MAX,
        });
        let ids: Vec<_> = ordered.iter().map(|row| row.path.id.as_str()).collect();
        let search = input
            .search(
                &network,
                GeometryDirectionProfile::Balanced2Deg,
                &[passenger],
                &ids,
                1.2,
                SearchConstraints::new(&BTreeMap::new(), &mut RegenerationBudgets::default()),
            )
            .expect("search all geometry in the sliced source owner");
        eprintln!(
            "-158 qualified {} of 8 by geometry; missing: {:?}",
            search.replacements.len(),
            search.rejected
        );
        assert_eq!(search.replacements.len() + search.rejected.len(), 8);
        assert!(search.replacements.len() >= 7);
        let current_gap = ordered
            .iter()
            .find(|row| row.path.internal_edge_ids == ["sumo::-158_4_0"])
            .expect("source right turn");
        assert!(
            search
                .rejected
                .iter()
                .all(|(path_id, _, _)| *path_id == current_gap.path.id)
        );

        let named: Vec<_> = profiles.rows().iter().collect();
        assert_eq!(named.len(), 6);
        let left = search
            .replacements
            .iter()
            .find(|plan| plan.path_id == ordered[0].path.id)
            .expect("certified passenger1 left");
        replay_candidate_for_named_profiles(&network, &input, left, &named);
        let individual = named
            .iter()
            .map(|profile| (profile.id.as_str(), std::slice::from_ref(profile)));
        for (label, selected) in std::iter::once(("all six", named.as_slice())).chain(individual) {
            let search = input
                .search(
                    &network,
                    GeometryDirectionProfile::Balanced2Deg,
                    selected,
                    &ids,
                    1.2,
                    SearchConstraints::new(&BTreeMap::new(), &mut RegenerationBudgets::default()),
                )
                .expect("qualify named source vehicle geometry");
            if label == "all six" {
                for internal in [
                    ":-158_0_0",
                    ":-158_0_1",
                    ":-158_0_2",
                    ":-158_5_0",
                    ":-158_5_1",
                    ":-158_5_2",
                ] {
                    assert!(
                        search
                            .replacements
                            .iter()
                            .any(|plan| plan.path_id.ends_with(internal)),
                        "shared six-profile straight proof missing {internal}"
                    );
                }
                let left = search
                    .replacements
                    .iter()
                    .find(|plan| plan.path_id == ordered[0].path.id)
                    .expect("source left turn qualifies in the generic six-profile search");
                let through = search
                    .replacements
                    .iter()
                    .find(|plan| plan.path_id.ends_with(":-158_0_2"))
                    .expect("shared-entry through movement");
                assert_eq!(left.entry, through.entry);
                assert_eq!(left.points[0], through.points[0]);
                let reversed = input
                    .plan(
                        &network,
                        GeometryDirectionProfile::Balanced2Deg,
                        &named,
                        &[through.path_id.as_str(), left.path_id.as_str()],
                        1.2,
                    )
                    .expect("left and through can share a source station in either request order");
                assert_eq!(reversed[0].path_id, through.path_id);
                assert_eq!(reversed[1].path_id, left.path_id);
                assert_eq!(reversed[0].entry, left.entry);
                assert_eq!(reversed[1].points, left.points);
                let common = search
                    .replacements
                    .iter()
                    .find(|plan| plan.path_id.ends_with(":-158_5_2"))
                    .expect("joint six-profile proof of the fixed straight maneuver");
                let reversed: Vec<_> = named.iter().rev().copied().collect();
                let second = input
                    .plan(
                        &network,
                        GeometryDirectionProfile::Balanced2Deg,
                        &reversed,
                        &[&common.path_id],
                        1.2,
                    )
                    .expect("independent of vehicle declaration order");
                assert_eq!(common.points, second[0].points);
                assert_eq!(common.entry, second[0].entry);
                assert_eq!(common.exit, second[0].exit);
                replay_candidate_for_named_profiles(&network, &input, common, &named);
            }
            assert_eq!(search.replacements.len() + search.rejected.len(), ids.len());
            eprintln!(
                "-158 {label} qualified {} of {} at 1.2 m/s",
                search.replacements.len(),
                ids.len()
            );
            for (path_id, sweeps, remaining) in search.rejected {
                eprintln!("  {path_id}: {sweeps:?}, {remaining} work remaining");
            }
            for path in search.replacements {
                eprintln!(
                    "  {}: entry {:?}, exit {:?}",
                    path.path_id, path.entry, path.exit
                );
            }
        }

        // 降速只用于区分转向速率和其余失败原因，保持默认方向档。
        let slower = input
            .search(
                &network,
                GeometryDirectionProfile::Balanced2Deg,
                &named,
                &ids,
                0.6,
                SearchConstraints::new(&BTreeMap::new(), &mut RegenerationBudgets::default()),
            )
            .expect("six-profile steering-rate diagnostic");
        assert_eq!(slower.replacements.len() + slower.rejected.len(), ids.len());
        eprintln!(
            "-158 all six qualified {} of {} at 0.6 m/s",
            slower.replacements.len(),
            ids.len()
        );
        for (path_id, sweeps, remaining) in slower.rejected {
            eprintln!("  {path_id}: {sweeps:?}, {remaining} work remaining");
        }
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source; six-profile geometry pilots"]
    fn lust_158_six_profile_remaining_pilots() {
        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let mut network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        slice_source_owners(&mut network, &["-158"]);
        let topology =
            normalize_junctions(&network, &StubWeldGate::Unrestricted).expect("topology");
        let requests = RequestBindings::new(&network, &topology);
        let input = JunctionInput::from_source(
            &network,
            &topology,
            &requests,
            network.junction("-158").expect("junction"),
        )
        .expect("actual source owner")
        .expect("source shape");
        let profiles = VehicleProfiles::read_verified(source.source(), Delivery::Executable)
            .expect("named bodies");
        let plans = fixed_six_profile_pilots(&network, &input, profiles.rows());
        assert_eq!(plans.len(), 5);
    }

    fn fixed_six_profile_pilots(
        network: &SumoNetwork,
        input: &JunctionInput<'_>,
        profiles: &[crate::output::model::VehicleProfile],
    ) -> Vec<JunctionReplacement> {
        use crate::output::geom::{
            junction_curve::{Anchor, synthesize},
            junction_sweep::SweepSurface,
        };
        use laneflow_compiler::road_editing::accepts_line_join;

        let bodies: Vec<_> = profiles
            .iter()
            .rev()
            .map(|profile| {
                let length = (profile.length * 1_000.0).round() as u32;
                let body = profile
                    .geometry
                    .expect("body")
                    .canonical(length)
                    .expect("canonical body");
                (length, body)
            })
            .collect();
        assert_eq!(bodies.len(), 6);
        let origin = network.location.canonical_origin().expect("source frame");
        let source_points = |lane: &SumoLane| {
            lane.shape
                .iter()
                .map(|&point| {
                    network
                        .location
                        .canonical_point(origin, point)
                        .expect("source point")
                })
                .collect::<Vec<_>>()
        };
        let strip = |lane: &SumoLane, points: &[[f64; 3]], entry| {
            let width = lane
                .width
                .map(|n| n.to_f64().expect("lane width"))
                .unwrap_or(crate::output::emit::SUMO_LANE_WIDTH_METERS);
            regeneration_strip(points, width, entry).expect("source strip")
        };
        let sub = |left: [f64; 3], right: [f64; 3]| std::array::from_fn(|i| left[i] - right[i]);
        let direction = GeometryDirectionProfile::Balanced2Deg;
        let mut plans = Vec::with_capacity(5);
        for request in [2, 3, 5, 6, 7] {
            let movement = input
                .maneuvers
                .iter()
                .find(|movement| movement.request.is_some_and(|r| r.index == request))
                .expect("fixed source request");
            let entry = source_points(movement.entry);
            let exit = source_points(movement.exit);
            let rings = [
                input.contour.iter().map(|&[x, _, z]| [x, z]).collect(),
                strip(movement.entry, &entry, true),
                strip(movement.exit, &exit, false),
            ];
            let mut remaining = 8_000_000usize;
            let mut proof_limit = 1_000_000usize;
            let surface = SweepSurface::prepare(&rings, &mut proof_limit).expect("source surface");
            remaining -= 1_000_000 - proof_limit;
            let mut reasons = SweepResults::default();
            let mut prove = |from: Anchor, to: Anchor| {
                synthesize(from, to, direction, |curve, _| {
                    remaining > 0
                        && bodies.iter().all(|&(length, body)| {
                            let mut work = remaining.min(proof_limit);
                            let available = work;
                            let result =
                                surface.certify(curve.controls(), body, length, 1.2, &mut work);
                            remaining -= available - work;
                            if let Err(reason) = result {
                                reasons.record(reason);
                            }
                            result.is_ok()
                        })
                })
                .map(|(_, points)| points)
            };
            let mut chosen = None;
            let mut start = JunctionStation {
                chord: 0,
                fraction: 0.375,
            };
            let mut finish = JunctionStation {
                chord: 1,
                fraction: 0.575,
            };
            if request == 2 {
                for fraction in [0.5, 0.375] {
                    let mut at_seam = None;
                    let a = regeneration_anchor(&entry, JunctionStation { chord: 0, fraction });
                    for at in [0.25, 0.20, 0.175, 0.325, 0.375, 0.3] {
                        let b = regeneration_anchor(
                            &exit,
                            JunctionStation {
                                chord: 1,
                                fraction: at,
                            },
                        );
                        if let Some(points) = prove(a, b) {
                            at_seam = Some(points);
                            finish.fraction = at;
                            eprintln!(
                                "-158 :0_2 all six exact pilot: entry {fraction}, outbound second chord {at}"
                            );
                            break;
                        }
                    }
                    chosen =
                        Some(at_seam.expect("through pilot qualifies at the exact shared seam"));
                }
            } else if request == 3 {
                let a = regeneration_anchor(&entry, start);
                let b = regeneration_anchor(
                    &exit,
                    JunctionStation {
                        chord: 1,
                        fraction: 0.55,
                    },
                );
                let chord = sub(b.point, a.point);
                let d = chord[0].hypot(chord[2]);
                // 固定本次采样得到的中间条件，再用生产扫掠和量化求证。
                let middle = Anchor {
                    point: [
                        a.point[0] + 0.55 * chord[0] + 4.0 * chord[2] / d,
                        a.point[1],
                        a.point[2] + 0.55 * chord[2] - 4.0 * chord[0] / d,
                    ],
                    tangent: [(-0.4f64).cos(), 0.0, (-0.4f64).sin()],
                    curvature: [0.0; 3],
                };
                let b = regeneration_anchor(
                    &exit,
                    JunctionStation {
                        chord: 1,
                        fraction: 0.575,
                    },
                );
                let chord = sub(b.point, middle.point);
                let d = chord[0].hypot(chord[2]);
                let after_corner = Anchor {
                    point: [
                        middle.point[0] + 0.5 * chord[0] + 0.25 * chord[2] / d,
                        middle.point[1],
                        middle.point[2] + 0.5 * chord[2] - 0.25 * chord[0] / d,
                    ],
                    tangent: [(-0.45f64).cos(), 0.0, (-0.45f64).sin()],
                    curvature: [0.0; 3],
                };
                let first = prove(a, middle);
                let second = prove(middle, after_corner);
                let third = prove(after_corner, b);
                eprintln!(
                    "-158 three-piece left exact six-profile sections: {:?}, {:?}, {:?}",
                    first.as_ref().map(Vec::len),
                    second.as_ref().map(Vec::len),
                    third.as_ref().map(Vec::len)
                );
                if let (Some(mut first), Some(second), Some(third)) = (first, second, third) {
                    let quantize = |point: [f64; 3]| point.map(|x| f64::from(x as f32));
                    let accepts = |[p, q]: [[f64; 3]; 2], [r, s]: [[f64; 3]; 2]| {
                        accepts_line_join(direction, sub(q, p), sub(s, r))
                    };
                    for next in [second, third] {
                        assert_eq!(first.last(), next.first());
                        let incoming = [first[first.len() - 2], first[first.len() - 1]];
                        let outgoing = [next[0], next[1]];
                        assert!(accepts(incoming, outgoing));
                        assert!(accepts(incoming.map(quantize), outgoing.map(quantize)));
                        first.extend_from_slice(&next[1..]);
                    }
                    chosen = Some(first);
                }
            } else {
                // 此来源回归把无灯优先机动接点放在原入口的前一弦。
                // 由各条编译路径的实际冲突入口检查其边界能否充当准入门。
                start = JunctionStation {
                    chord: entry.len() - 3,
                    fraction: 0.5,
                };
                finish = JunctionStation {
                    chord: 0,
                    fraction: 0.0,
                };
                chosen = prove(
                    regeneration_anchor(&entry, start),
                    regeneration_anchor(&exit, finish),
                );
            }
            eprintln!(
                "-158 source request {request} exact six-profile result {:?}; {reasons:?}; {remaining} work remaining",
                chosen.as_ref().map(Vec::len)
            );
            plans.push(JunctionReplacement {
                path_id: movement.path.id.clone(),
                entry: start,
                exit: finish,
                points: chosen.expect("pinned exact six-profile proof"),
                speed_m_s: 1.2,
                sweep_surface: None,
            });
        }
        plans
    }

    fn replay_candidate_for_named_profiles(
        network: &SumoNetwork,
        input: &JunctionInput<'_>,
        plan: &JunctionReplacement,
        profiles: &[&crate::output::model::VehicleProfile],
    ) {
        use crate::output::geom::{junction_curve::synthesize, junction_sweep::SweepSurface};

        let movement = input
            .maneuvers
            .iter()
            .find(|movement| movement.path.id == plan.path_id)
            .expect("candidate source movement");
        let origin = network.location.canonical_origin().expect("source frame");
        let lane_points = |lane: &SumoLane| {
            lane.shape
                .iter()
                .map(|&point| {
                    network
                        .location
                        .canonical_point(origin, point)
                        .expect("source lane point")
                })
                .collect::<Vec<_>>()
        };
        let width = |lane: &SumoLane| {
            lane.width
                .map(|value| value.to_f64().expect("source lane width"))
                .unwrap_or(crate::output::emit::SUMO_LANE_WIDTH_METERS)
        };
        let entry = lane_points(movement.entry);
        let exit = lane_points(movement.exit);
        let surface = [
            input.contour.iter().map(|&[x, _, z]| [x, z]).collect(),
            regeneration_strip(&entry, width(movement.entry), true).expect("entry strip"),
            regeneration_strip(&exit, width(movement.exit), false).expect("exit strip"),
        ];
        let (curve, _) = synthesize(
            regeneration_anchor(&entry, plan.entry),
            regeneration_anchor(&exit, plan.exit),
            GeometryDirectionProfile::Balanced2Deg,
            |_, points| points == plan.points,
        )
        .expect("replay the identical continuous candidate and quantized chord chain");
        eprintln!("-158 fixed candidate {}", plan.path_id);
        for profile in profiles {
            let length_mm = (profile.length * 1_000.0).round() as u32;
            let body = profile
                .geometry
                .expect("named vehicle geometry")
                .canonical(length_mm)
                .expect("canonical geometry");
            let mut work = 1_000_000;
            let result = SweepSurface::prepare(&surface, &mut work).and_then(|surface| {
                surface.certify(curve.controls(), body, length_mm, plan.speed_m_s, &mut work)
            });
            eprintln!("  {}: {result:?}, {} work", profile.id, 1_000_000 - work);
        }
    }

    #[test]
    fn arrival_site_clearance_uses_the_quantized_chord() {
        let points = [[4_096.000_26, 0.0, 0.0], [4_097.000_26, 0.0, 0.0]];
        let distances = source_arclength(&points);
        let arrival = JunctionStation {
            chord: 0,
            fraction: 0.0,
        };
        assert!(!supports_arrival_gap(
            &points,
            &distances,
            arrival,
            JunctionStation {
                chord: 0,
                fraction: 0.100_01
            },
        ));
        assert!(supports_arrival_gap(
            &points,
            &distances,
            arrival,
            JunctionStation {
                chord: 0,
                fraction: 0.101
            },
        ));
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3; absolute source arrival station"]
    fn lust_158_preserves_preassigned_arrival_at_3965_mm() {
        use crate::convert::arrival::{arrival_key, station_mm};

        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let mut network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        slice_source_owners(&mut network, &["-158"]);
        let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted)
            .expect("normalize source owner");
        let requests = RequestBindings::new(&network, &topology);
        let input = JunctionInput::from_source(
            &network,
            &topology,
            &requests,
            network.junction("-158").expect("source junction"),
        )
        .expect("source owner")
        .expect("source contour");
        let through = input
            .maneuvers
            .iter()
            .find(|movement| movement.path.internal_edge_ids == ["sumo::-158_0_0"])
            .expect("independent through lane");
        let left = input
            .maneuvers
            .iter()
            .find(|movement| {
                movement.path.internal_edge_ids == ["sumo::-158_3_0", "sumo::-158_8_0"]
            })
            .expect("source left turn");
        assert_eq!(through.entry.id, "-30892#2_0");
        assert_eq!(left.entry.id, "-30892#2_2");
        let source_length = u32::try_from(
            through
                .entry
                .length
                .to_strict_positive_millis()
                .expect("exact source length"),
        )
        .expect("reference length");
        let position = station_mm(arrival_key("h39525c1:1"), source_length)
            .expect("pinned population arrival station");
        assert_eq!(position, 3965);

        let profiles = VehicleProfiles::read_verified(source.source(), Delivery::Executable)
            .expect("named vehicle geometry");
        let profile = |id: &str| {
            profiles
                .rows()
                .iter()
                .find(|profile| profile.id == id)
                .expect("source profile")
        };
        let passenger = profile("sumo:passenger1");
        let selected = [left.path.id.as_str(), through.path.id.as_str()];
        let direction = GeometryDirectionProfile::Balanced2Deg;
        let baseline = input
            .plan(&network, direction, &[passenger], &selected, 1.2)
            .expect("unrestricted junction plans");
        assert_eq!(
            baseline[1].entry,
            JunctionStation {
                chord: 0,
                fraction: 0.5
            }
        );
        assert_eq!(source_length / 2, 3660);
        let sites = BTreeMap::from([(through.entry.id.clone(), BTreeSet::from([position]))]);
        let planned = input
            .plan_with_arrival_sites(
                &network,
                direction,
                &[passenger],
                &selected,
                1.2,
                SearchConstraints::new(&sites, &mut RegenerationBudgets::default()),
            )
            .expect("reserve the exact site on the independent through lane");
        assert_eq!(planned[0].entry, baseline[0].entry);
        assert_eq!(planned[0].points, baseline[0].points);
        let departure = planned[1].entry;
        assert_eq!(departure.chord, 0);
        assert!(departure.fraction * f64::from(source_length) > f64::from(position) + 100.0);
        eprintln!(
            "-158 source arrival {position} mm: passenger1 departs {} at {:.3} m, original left retained",
            through.entry.id,
            departure.fraction * f64::from(source_length) / 1000.0,
        );

        let passenger3 = input
            .plan_with_arrival_sites(
                &network,
                direction,
                &[profile("sumo:passenger3")],
                &[through.path.id.as_str()],
                1.2,
                SearchConstraints::new(&sites, &mut RegenerationBudgets::default()),
            )
            .expect("qualify the named passenger3 on the assigned through lane");
        let departure = passenger3[0].entry;
        assert_eq!(departure.chord, 0);
        assert!(departure.fraction * f64::from(source_length) > f64::from(position) + 100.0);
        eprintln!(
            "-158 named passenger3 independently qualifies the assigned through lane at {:.3} m",
            departure.fraction * f64::from(source_length) / 1000.0,
        );
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3; scoped yield control trial"]
    fn lust_158_scoped_seven_compile_with_source_yield() {
        scoped_158_source_yield(false);
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at fixed LuST source; joint six-profile trial"]
    fn lust_158_scoped_six_profile_compile_and_yield() {
        scoped_158_source_yield(true);
    }

    fn scoped_158_source_yield(all_six: bool) {
        use crate::output::{
            emit::junction_regeneration::{JunctionTrial, TrialYield},
            geom::ReportSource,
        };
        use laneflow_static_contract::EntityKind;

        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let mut network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        slice_source_owners(&mut network, &["-158", "-28070"]);
        assert!(network.connections.iter().all(|link| link.tl_id.is_none()));
        network.tl_logics.clear();
        let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted)
            .expect("normalize the complete source owner");
        let requests = RequestBindings::new(&network, &topology);
        let input = JunctionInput::from_source(
            &network,
            &topology,
            &requests,
            network.junction("-158").expect("source junction"),
        )
        .expect("source owner")
        .expect("source contour");
        assert_eq!(input.maneuvers.len(), 8);
        let by_request = |index| {
            input
                .maneuvers
                .iter()
                .find(|row| row.request.is_some_and(|request| request.index == index))
                .expect("source request")
        };
        let left = by_request(3);
        let unresolved = by_request(4);
        assert_eq!(unresolved.path.internal_edge_ids, ["sumo::-158_4_0"]);
        let continuation_lanes: &[u32] = if all_six { &[0, 1, 2] } else { &[2] };
        let mut continuations = Vec::with_capacity(continuation_lanes.len());
        for &lane in continuation_lanes {
            let continuation_id = &topology.path_by_connection
                [&("--30892#2".to_owned(), lane, "--30892#1".to_owned(), lane)];
            let continuation = topology
                .maneuver_paths
                .iter()
                .find(|path| path.id == *continuation_id)
                .expect("source priority route continuation");
            assert_eq!(
                continuation.internal_edge_ids,
                [format!("sumo::-28070_4_{lane}")]
            );
            let continuation_yield = requests
                .source_yield(continuation_id)
                .expect("complete source continuation requests");
            assert!(continuation_yield.yield_to.is_empty());
            continuations.push(continuation);
        }
        let mut ordered = vec![left.path.id.as_str()];
        ordered.extend(
            input
                .maneuvers
                .iter()
                .filter(|row| row.path.id != left.path.id && row.path.id != unresolved.path.id)
                .map(|row| row.path.id.as_str()),
        );
        let profiles = VehicleProfiles::read_verified(source.source(), Delivery::Executable)
            .expect("vehicle geometry");
        let passenger = profiles
            .rows()
            .iter()
            .find(|profile| profile.id == "sumo:passenger1")
            .expect("passenger1");
        let direction = GeometryDirectionProfile::Balanced2Deg;
        let trial_profiles = if all_six {
            profiles.rows()
        } else {
            std::slice::from_ref(passenger)
        };
        let mut arrival_sites = BTreeMap::new();
        if all_six {
            use crate::convert::arrival::{arrival_key, station_mm};
            // h39525c1:1 在此车道结束，完整前驱链已独立按来源核实。
            let lane = by_request(1).entry;
            assert_eq!(lane.id, "-30892#2_1");
            let source_length = lane.length.to_f64().unwrap();
            let station = station_mm(
                arrival_key("h39525c1:1"),
                (source_length * 1_000.0).round() as u32,
            )
            .expect("actual source arrival station");
            assert_eq!(station, 3_965);
            arrival_sites.insert(lane.id.clone(), BTreeSet::from([station]));
        }
        let evidence: Vec<_> = trial_profiles.iter().collect();
        let replacements = input
            .plan_with_arrival_sites(
                &network,
                direction,
                &evidence,
                &ordered,
                1.2,
                SearchConstraints::new(&arrival_sites, &mut RegenerationBudgets::default()),
            )
            .expect("jointly qualified connection curves from the general planner");
        let left_plan = replacements
            .iter()
            .find(|plan| plan.path_id == left.path.id)
            .expect("left path was planned");
        let origin = network.location.canonical_origin().expect("origin");
        let entry = left
            .entry
            .shape
            .iter()
            .map(|&point| {
                network
                    .location
                    .canonical_point(origin, point)
                    .expect("canonical point")
            })
            .collect::<Vec<_>>();
        let distance = |a: [f64; 3], b: [f64; 3]| (a[0] - b[0]).hypot(a[2] - b[2]);
        let retained = &entry[..=left_plan.entry.chord];
        let mut progress = retained
            .windows(2)
            .map(|p| distance(p[0], p[1]))
            .sum::<f64>()
            + distance(retained[retained.len() - 1], left_plan.points[0]);
        let holding = if all_six { 7.25 } else { 5.5 };
        let gate = left_plan
            .points
            .windows(2)
            .position(|points| {
                progress += distance(points[0], points[1]);
                progress >= holding
            })
            .expect("candidate reaches the upstream wait line")
            + 1;
        let trial = crate::convert::topology::convert_junction_trial(
            &network,
            &[],
            trial_profiles,
            direction,
            ReportSource::unverified_unknown(),
            &topology,
            JunctionTrial {
                junctions: &["sumo:-158"],
                gate_points: [(left.path.id.clone(), gate)].into_iter().collect(),
                yield_policy: Some(TrialYield {
                    version: "lust-158-yield-trial-v1",
                    lead_ms: 5_000,
                    lag_ms: 2_000,
                    clearance_ms: 500,
                }),
                yield_pairs: Vec::new(),
                yield_gate_transitions: Default::default(),
                occupancy_pairs: Vec::new(),
                excluded_paths: [unresolved.path.id.clone()].into_iter().collect(),
                continuation_paths: continuations.iter().map(|path| path.id.clone()).collect(),
                replacements,
            },
        );
        let (artifact, splice) =
            trial.expect("compile and read back the scoped source yield trial");
        assert_eq!(
            artifact.counts.maneuver_paths,
            7 + continuations.len() as u64
        );
        assert_eq!(artifact.junction_regeneration.len(), 7);
        let intervals: Vec<_> = splice
            .source_parts
            .iter()
            .filter(|(id, part)| **id == part.lane)
            .map(|(id, part)| (id.as_str(), [part.from_m, part.to_m]))
            .collect();
        eprintln!("-158 retained source stations in metres: {intervals:?}");
        for (id, stations) in &arrival_sites {
            let part = &splice.source_parts[&format!("sumo:{id}")];
            for &station in stations {
                let metres = f64::from(station) / 1_000.0;
                assert!(part.from_m <= metres && metres <= part.to_m);
            }
        }
        let report = &artifact.junction_regeneration[&left.path.id];
        let comparison = serde_json::to_value(report).expect("source deviation report");
        assert!(comparison["sourceDeviation"]["upperM"].as_f64().unwrap() > 0.5);
        eprintln!("-158 regenerated left turn: {comparison}");
        let revision = crate::convert::routes::compiled::checked_revision(&artifact.network_lfca)
            .expect("read scoped LFCA");
        let counts = revision.traffic().entity_counts();
        assert_eq!(counts.count(EntityKind::RightOfWayPolicySet), 1);
        assert_eq!(counts.count(EntityKind::ParticipantStream), 4);
        assert_eq!(counts.count(EntityKind::ConflictZone), 3);
        let admitted: Vec<_> = input
            .maneuvers
            .iter()
            .filter(|maneuver| maneuver.path.id != unresolved.path.id)
            .collect();
        let mut route_source = network.clone();
        route_source.lanes.retain(|lane| {
            admitted
                .iter()
                .any(|maneuver| lane.id == maneuver.entry.id || lane.id == maneuver.exit.id)
                || continuations.iter().any(|continuation| {
                    lane.laneflow_id() == continuation.exit_edge_id
                        || continuation.internal_edge_ids.contains(&lane.laneflow_id())
                })
        });
        use crate::convert::routes::compiled::{Network, edge_ordinal};
        use laneflow_static_contract::ManeuverPathOrdinal;

        let route_network = Network::new_with_splice(
            &revision,
            &route_source,
            &crate::output::emit::LaneCuts::default(),
            Some(&splice),
        )
        .expect("bind admitted LFCA lanes to the original source");
        let mut chains = HashMap::new();
        for maneuver in admitted {
            let path = maneuver.path;
            let chain: Vec<_> = std::iter::once(&path.entry_edge_id)
                .chain(&splice.connectors[&path.id])
                .chain(std::iter::once(&path.exit_edge_id))
                .map(|id| edge_ordinal(&revision, id).expect("compiled edge"))
                .collect();
            assert!((0..counts.count(EntityKind::ManeuverPath)).any(|ordinal| {
                revision
                    .traffic()
                    .maneuvers()
                    .maneuver_path(ManeuverPathOrdinal::from_raw(ordinal))
                    .is_some_and(|compiled| compiled.edges() == chain)
            }));
            let route = route_network
                .catalog_route(path.id.clone(), &chain, Vec::new())
                .expect("register exact admitted path in the route catalog");
            assert_eq!(route.edge_ids.len(), chain.len());
            assert_eq!(route.edge_ids.first(), Some(&path.entry_edge_id));
            assert_eq!(route.edge_ids.last(), Some(&path.exit_edge_id));
            chains.insert(path.id.as_str(), chain);
        }

        let obligations = requests.source_yield(&left.path.id).expect("source yield");
        assert_eq!(obligations.yield_to.len(), 3);
        let left_route = &chains[left.path.id.as_str()];
        let runtime_profiles = trial_profiles
            .iter()
            .map(|profile| {
                use laneflow_compiler::derive_canonical_stable_id_v1;
                use laneflow_static_contract::VehicleProfileId;
                let stable = derive_canonical_stable_id_v1(
                    EntityKind::VehicleProfile,
                    crate::output::emit::LUST_NAMESPACE,
                    &crate::output::emit::id_key(&profile.id),
                )
                .expect("canonical source vehicle identity");
                revision
                    .identity()
                    .ordinal(VehicleProfileId::from_untyped(stable))
                    .expect("read compiled vehicle profile by source identity")
            })
            .collect::<Vec<_>>();
        for foe in obligations.yield_to {
            let mut priority_route = chains[foe].clone();
            let source_path = topology
                .maneuver_paths
                .iter()
                .find(|path| path.id == foe)
                .expect("source priority maneuver");
            if let Some(continuation) = continuations
                .iter()
                .find(|path| path.entry_edge_id == source_path.exit_edge_id)
            {
                let tail = continuation
                    .internal_edge_ids
                    .iter()
                    .chain(std::iter::once(&continuation.exit_edge_id))
                    .map(|id| edge_ordinal(&revision, id).expect("compiled source continuation"));
                priority_route.extend(tail);
                let route = route_network
                    .catalog_route(foe.to_owned(), &priority_route, Vec::new())
                    .expect("bind priority route with the actual downstream continuation");
                assert_eq!(route.edge_ids.last(), Some(&continuation.exit_edge_id));
            }
            eprintln!("-158 runtime yield to {foe:?}");
            for &subject in &runtime_profiles {
                for &priority in &runtime_profiles {
                    crate::output::emit::assert_runtime_yield_with_profiles(
                        &revision,
                        left_route,
                        &priority_route,
                        [subject, priority],
                    );
                }
            }
        }
    }
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3"]
    fn lust_16224_complete_contact_retention_readback() {
        use crate::convert::{
            routes::compiled::{checked_revision_with_spatial, edge_ordinal},
            topology::{TopologyConvertOptions, convert_static_with_due},
        };
        use laneflow_static_contract::{EntityKind, ManeuverPathOrdinal};
        use laneflow_static_network::{CanonicalPoint, SpatialBuildOption};

        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let mut network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        slice_source_owners(&mut network, &["-16224"]);
        assert!(network.connections.iter().all(|row| row.tl_id.is_none()));
        network.tl_logics.clear();
        let profiles = VehicleProfiles::read_verified(source.source(), Delivery::Executable)
            .expect("profiles");
        assert_eq!(profiles.rows().len(), 6);
        let normalized = normalize_junctions(
            &network,
            &StubWeldGate::VerifiedDomain {
                net_digest: source.report_source().net_digest().map(str::to_owned),
            },
        )
        .expect("normalized source network");
        assert_eq!(normalized.maneuver_paths.len(), 2);
        assert!(
            normalized
                .maneuver_paths
                .iter()
                .all(|path| path.internal_edge_ids.is_empty())
        );

        let origin = network.location.canonical_origin().expect("source origin");
        let lane_points = |id: &str| -> Vec<_> {
            network
                .lane(
                    id.strip_prefix(SUMO_ID_PREFIX)
                        .expect("source lane identity"),
                )
                .expect("source lane")
                .shape
                .iter()
                .map(|&point| {
                    network
                        .location
                        .canonical_point(origin, point)
                        .expect("canonical source lane point")
                })
                .collect()
        };
        let canonical = |[x, y, z]: [f64; 3]| CanonicalPoint {
            x: x as f32,
            y: y as f32,
            z: z as f32,
        };
        for direction_profile in [
            GeometryDirectionProfile::Balanced2Deg,
            GeometryDirectionProfile::Compact5Deg,
        ] {
            let options = TopologyConvertOptions {
                direction_profile,
                require_lust_location_anchors: true,
                regenerate_junction_geometry: true,
                ..Default::default()
            };
            let data = convert_static_with_due(
                &network,
                &[],
                &profiles,
                &[],
                &options,
                source.report_source().clone(),
            )
            .expect("complete source junction with a qualified alternative");
            let artifact = data.topology;
            let revision = checked_revision_with_spatial(
                &artifact.network_lfca,
                SpatialBuildOption::RetainAvailable,
            )
            .expect("same published LFCA");
            let traffic = revision.traffic();
            assert_eq!(traffic.entity_counts().count(EntityKind::ManeuverPath), 2);
            assert_eq!(traffic.entity_counts().count(EntityKind::VehicleProfile), 6);
            assert_eq!(artifact.junction_regeneration.len(), 2);
            let geometry = revision.spatial().unwrap().lane_pose().unwrap();
            for path in &normalized.maneuver_paths {
                assert!(artifact.junction_regeneration.contains_key(&path.id));
                let entry = edge_ordinal(&revision, &path.entry_edge_id).unwrap();
                let exit = edge_ordinal(&revision, &path.exit_edge_id).unwrap();
                let compiled = (0..2)
                    .filter_map(|i| {
                        traffic
                            .maneuvers()
                            .maneuver_path(ManeuverPathOrdinal::from_raw(i))
                    })
                    .find(|row| {
                        row.edges().first() == Some(&entry) && row.edges().last() == Some(&exit)
                    })
                    .expect("same source lane chain");
                let [_, connector, _] = compiled.edges() else {
                    panic!("expected one complete regenerated connector");
                };
                let connector_points = geometry.lane_geometry(*connector).unwrap().points();
                let (entry_fraction, exit_fraction) = match path.entry_edge_id.as_str() {
                    "sumo:--31444#1_0" => (0.75, 0.05),
                    "sumo:-31444#0_0" => (0.5, 0.0),
                    id => panic!("unexpected source lane {id}"),
                };
                let entry_points = lane_points(&path.entry_edge_id);
                let exit_points = lane_points(&path.exit_edge_id);
                let entry_station = JunctionStation {
                    chord: entry_points.len() - 2,
                    fraction: entry_fraction,
                };
                let exit_station = JunctionStation {
                    chord: 0,
                    fraction: exit_fraction,
                };
                assert_eq!(
                    connector_points[0],
                    canonical(regeneration_anchor(&entry_points, entry_station).point),
                );
                assert_eq!(
                    *connector_points.last().unwrap(),
                    canonical(regeneration_anchor(&exit_points, exit_station).point),
                );
            }
        }
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3"]
    fn lust_28494_fixed_merge_readback() {
        use crate::convert::{
            routes::compiled::{checked_revision_with_spatial, edge_ordinal},
            topology::{TopologyConvertOptions, convert_static_with_due},
        };
        use laneflow_static_contract::{EntityKind, ManeuverPathOrdinal};
        use laneflow_static_network::{CanonicalPoint, SpatialBuildOption};

        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let mut network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        slice_source_owners(&mut network, &["-28494"]);
        assert!(network.connections.iter().all(|row| row.tl_id.is_none()));
        network.tl_logics.clear();
        let profiles = VehicleProfiles::read_verified(source.source(), Delivery::Executable)
            .expect("profiles");
        for direction_profile in [
            GeometryDirectionProfile::Balanced2Deg,
            GeometryDirectionProfile::Compact5Deg,
        ] {
            let options = TopologyConvertOptions {
                direction_profile,
                require_lust_location_anchors: true,
                regenerate_junction_geometry: true,
                ..Default::default()
            };
            let artifact = convert_static_with_due(
                &network,
                &[],
                &profiles,
                &[],
                &options,
                source.report_source().clone(),
            )
            .expect("qualified joint merge through production entry point")
            .topology;
            let revision = checked_revision_with_spatial(
                &artifact.network_lfca,
                SpatialBuildOption::RetainAvailable,
            )
            .expect("same published LFCA");
            let traffic = revision.traffic();
            assert_eq!(traffic.entity_counts().count(EntityKind::ManeuverPath), 2);
            assert_eq!(traffic.entity_counts().count(EntityKind::VehicleProfile), 6);
            assert_eq!(artifact.junction_regeneration.len(), 2);
            let geometry = revision.spatial().unwrap().lane_pose().unwrap();
            let exit = edge_ordinal(&revision, "sumo:-32754_0").unwrap();
            for (entry_id, start_x, start_z) in [
                ("sumo:-32342_0", 118.555, -1961.895),
                ("sumo:-32942#1_0", 111.675, -1967.16),
            ] {
                let entry = edge_ordinal(&revision, entry_id).unwrap();
                let path = (0..2)
                    .find_map(|i| {
                        traffic
                            .maneuvers()
                            .maneuver_path(ManeuverPathOrdinal::from_raw(i))
                            .filter(|path| path.edges().first() == Some(&entry))
                    })
                    .expect("same source entrance");
                let [_, connector, destination] = path.edges() else {
                    panic!("expected a complete merge connection");
                };
                assert_eq!(*destination, exit);
                let points = geometry.lane_geometry(*connector).unwrap().points();
                assert_eq!(
                    points[0],
                    CanonicalPoint {
                        x: start_x,
                        y: 0.0,
                        z: start_z
                    }
                );
                assert_eq!(
                    points.last(),
                    Some(&CanonicalPoint {
                        x: 42.98,
                        y: 0.0,
                        z: -1978.9
                    })
                );
            }
        }
    }

    // 保留本例完整入口、出口、内部续链及请求行。这里的切片仅用于快速调查，
    // 全网读取、边界站位及编译回归仍走上面的固定来源整路口试验。
    fn slice_source_owners(network: &mut SumoNetwork, owners: &[&str]) {
        let incoming: HashSet<_> = network
            .edges
            .iter()
            .filter(|edge| {
                edge.to_junction_id
                    .as_deref()
                    .is_some_and(|id| owners.contains(&id))
            })
            .map(|edge| edge.id.clone())
            .collect();
        let outgoing: HashSet<_> = network
            .edges
            .iter()
            .filter(|edge| {
                edge.from_junction_id
                    .as_deref()
                    .is_some_and(|id| owners.contains(&id))
            })
            .map(|edge| edge.id.clone())
            .collect();
        let internal: HashSet<_> = network
            .edges
            .iter()
            .filter(|edge| edge.function_internal)
            .map(|edge| edge.id.clone())
            .collect();
        network.connections.retain(|connection| {
            outgoing.contains(&connection.to_edge_id)
                && (incoming.contains(&connection.from_edge_id)
                    || internal.contains(&connection.from_edge_id))
        });
        let through: HashSet<_> = network
            .connections
            .iter()
            .map(|connection| connection.from_edge_id.as_str())
            .collect();
        let via: HashSet<_> = network
            .connections
            .iter()
            .flat_map(|connection| connection.via_lane_ids.iter().map(String::as_str))
            .collect();
        let via_edges: HashSet<_> = network
            .lanes
            .iter()
            .filter(|lane| via.contains(lane.id.as_str()))
            .map(|lane| lane.edge_id.clone())
            .collect();
        network.edges.retain(|edge| {
            incoming.contains(&edge.id)
                || outgoing.contains(&edge.id)
                || through.contains(edge.id.as_str())
                || via_edges.contains(&edge.id)
        });
        let edges: HashSet<_> = network.edges.iter().map(|edge| edge.id.as_str()).collect();
        network
            .lanes
            .retain(|lane| edges.contains(lane.edge_id.as_str()));
        network
            .junctions
            .retain(|junction| owners.contains(&junction.id.as_str()));
    }
}
