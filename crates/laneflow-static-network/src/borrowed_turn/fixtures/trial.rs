//! 只在隔离验收中把编制工具返回的站位换算到共享路网的路径坐标。
//! 直接读回 LFCA 的门、策略、双方通行段与转向声明，不改写路网。

use super::*;
use laneflow_static_contract::LaneEdgeId;
use std::sync::Arc;

/// 按编制顺序排列。坐标均相对于停止线。
pub struct TrialPath<'a> {
    /// 含前后延续的全部边。
    pub edges: &'a [LaneEdgeId],
    /// 每条边的起点与最后一条边的终点。
    pub stations_mm: &'a [i64],
    /// 逐边行程比上界。
    pub ratio_ppm: &'a [u32],
    /// 转向起点下界。
    pub start_mm: i64,
    /// 回正点上界。
    pub unwind_mm: i64,
    /// 出口起点。
    pub exit_mm: i64,
    /// 编制时的转向条件。
    pub steering: Option<BorrowedSteering>,
}

/// 工具对一组无序路径对给出的全部接触与分离依据。
pub struct TrialPair {
    /// 对应的编制序号。
    pub paths: [usize; 2],
    /// 各侧的适用范围。
    pub coverage: [PassageCoverage; 2],
    /// 已排除接触位置的最小分离下界。
    pub separation_um: Option<u64>,
    /// 是否依赖跟车净距。
    pub following: bool,
    /// 分别为车头下界、车尾上界，每个数组内按路径顺序排列。
    pub contacts: Option<[[i64; 2]; 2]>,
}

struct Route<'a> {
    path: Path,
    input: &'a TrialPath<'a>,
    entry: usize,
    exit: usize,
    gate: i64,
}

impl<'a> Route<'a> {
    fn resolve(root: &SharedNetworkRevision, input: &'a TrialPath<'a>) -> Result<Self, Error> {
        let traffic = root.traffic();
        let ids = root.identity();
        if input.ratio_ppm.len() != input.edges.len()
            || input.stations_mm.len() != input.edges.len() + 1
        {
            return Err(Error::Source);
        }
        let edges = input
            .edges
            .iter()
            .map(|&id| ids.ordinal(id).ok_or(Error::Source))
            .collect::<Result<Vec<_>, _>>()?;
        for (&e, s) in edges.iter().zip(input.stations_mm.windows(2)) {
            if s[1].checked_sub(s[0])
                != Some(i64::from(traffic.lane_lengths_millimetres()[e.index()]))
            {
                return Err(Error::Source);
            }
        }
        let at = |s| {
            input
                .stations_mm
                .binary_search(&s)
                .map_err(|_| Error::Source)
        };
        let entry = at(0)?.checked_sub(1).ok_or(Error::Source)?;
        let exit = at(input.exit_mm)?;
        let sequence = edges.get(entry..=exit).ok_or(Error::Source)?;
        let paths = traffic.maneuvers();
        let mut matches = (0..paths.maneuver_path_count())
            .map(Path::from_raw)
            .filter(|&p| {
                paths
                    .maneuver_path(p)
                    .is_some_and(|v| v.edges() == sequence)
            });
        let path = matches.next().ok_or(Error::Source)?;
        let turn = root
            .borrowed_turns()
            .iter()
            .find(|t| t.0 == path)
            .map(|t| t.1);
        if matches.next().is_some() || input.steering != turn {
            return Err(Error::Path(path));
        }
        let gate = input.stations_mm[entry]
            .checked_neg()
            .ok_or(Error::Source)?;
        Ok(Self {
            path,
            input,
            entry,
            exit,
            gate,
        })
    }

    fn geometry(&self, root: &SharedNetworkRevision) -> Result<Geometry, Error> {
        let p = self.input;
        let err = Error::Geometry(self.path);
        let traffic = root.traffic();
        let front = traffic.path_design(self.path).ok_or(err)?.front_mm;
        let start = p.start_mm.checked_add(self.gate).ok_or(err)?;
        let unwind = p.unwind_mm.checked_add(self.gate).ok_or(err)?;
        let mut downstream = Vec::new();
        let last = p.unwind_mm.checked_add(i64::from(front)).ok_or(err)?;
        for n in self.exit + 1..p.edges.len() {
            if p.stations_mm[n] > last {
                break;
            }
            downstream.push(Continuation {
                edge: root.identity().ordinal(p.edges[n]).ok_or(err)?,
                remaining_mm: last.checked_sub(p.stations_mm[n]).ok_or(err)? as u64,
                progress_ratio_ppm: p.ratio_ppm[n],
            });
        }
        if start < 0 {
            return Err(err);
        }
        Ok(Geometry {
            progress_ratio_ppm: p.ratio_ppm[self.entry..=self.exit].into(),
            steering_from_mm: start,
            unwind_at_mm: u64::try_from(unwind).map_err(|_| err)?,
            upstream: Box::default(),
            downstream: downstream.into(),
        })
    }

    fn bounds(&self, first: i64, last: i64) -> Result<Bounds, Error> {
        let convert = |s: i64| {
            s.checked_add(self.gate)
                .and_then(|v| u64::try_from(v).ok())
                .and_then(|v| v.checked_mul(1_000))
                .ok_or(Error::Source)
        };
        Ok(Bounds {
            head_lower_um: convert(first)?,
            tail_upper_um: convert(last)?,
        })
    }
}

/// 隔离构建返回的精确路网、几何核验结果和同根横移来源。
pub struct TrialBuild<'a> {
    /// 本次构建的路网。
    pub root: Arc<SharedNetworkRevision>,
    /// 只能用在隔离路径上的几何依据。
    pub proof: FixtureProof,
    /// 仅可用于对应根上的横移窗口核对。
    pub sources: crate::vehicle::HandoffSourceEvidence<'a>,
}

/// 验收时只接受完整三件套，所有路径和路径对必须与重放结果一一对应。
/// 返回的证明只能交给 Runtime 自身的隔离测试。
///
/// # Errors
/// 绑定、路径、站位、通行段、逐对覆盖或实际限速无法核对时拒绝。
pub fn build_trial<'a>(
    objects: [&'a [u8]; 3],
    sources: &[crate::vehicle::HandoffSourceModule<'a>],
    (tool, rule): (&str, u32),
    paths: &[TrialPath<'_>],
    pairs: &[TrialPair],
    options: crate::SharedNetworkBuildOptions<'_>,
) -> Result<TrialBuild<'a>, Error> {
    let n = paths.len();
    if sources.is_empty()
        || n == 0
        || n > 32
        || pairs.len() != n * (n - 1) / 2 + paths.iter().filter(|p| p.steering.is_some()).count()
    {
        return Err(Error::Source);
    }
    let (root, views) = crate::builder::build_trial(objects, options).map_err(|_| Error::Origin)?;
    let sources = crate::vehicle::HandoffSourceEvidence::check_trial(&root, &views, sources)
        .map_err(|_| Error::Source)?;
    let routes = paths
        .iter()
        .map(|p| Route::resolve(&root, p))
        .collect::<Result<Vec<_>, _>>()?;
    let traffic = root.traffic();
    if routes.len() != traffic.maneuvers().maneuver_path_count() as usize
        || routes
            .iter()
            .enumerate()
            .any(|(i, r)| routes[..i].iter().any(|s| r.path == s.path))
    {
        return Err(Error::Source);
    }
    let route = |path| {
        routes
            .iter()
            .position(|r| r.path == path)
            .ok_or(Error::Path(path))
    };
    let pair = |a, b| {
        let i = route(a)?;
        let j = route(b)?;
        let mut found = pairs.iter().filter(|p| p.paths == [i.min(j), i.max(j)]);
        let record = found.next().ok_or(Error::Pair(a, b))?;
        if found.next().is_some() {
            return Err(Error::Pair(a, b));
        }
        Ok((record, usize::from(i > j)))
    };
    let mut geometry = Vec::new();
    let mut ordered = Vec::new();
    let mut contacts = Vec::new();
    let conflict = root.conflict();
    let mut work = Replay {
        root: &root,
        speed_margin_mm_s: 0,
        hash: Sha256::new(),
        pairs: [].iter(),
        contacts: [].iter(),
        remaining: 1_000_000,
    };
    for &(path, _) in root.borrowed_turns() {
        let own = &routes[route(path)?];
        geometry.push(own.geometry(&root)?);
        let relations = traffic.relations();
        let movement = traffic
            .maneuvers()
            .maneuver_path(path)
            .ok_or(Error::Path(path))?
            .movement();
        let junction = relations
            .movement_junction(movement)
            .ok_or(Error::Path(path))?;
        for &m in relations
            .junction_movements(junction)
            .ok_or(Error::Source)?
        {
            for &other in relations.movement_paths(m).ok_or(Error::Source)? {
                let (p, s) = pair(path, other)?;
                let gap = u32::from(p.following);
                ordered.push(Pair {
                    paths: [path, other],
                    coverage: [p.coverage[s], p.coverage[1 - s]],
                    separation_um: [p.separation_um.ok_or(Error::Pair(path, other))?; 2],
                    following_gap_mm: [gap; 2],
                });
                if let Some([first, last]) = p.contacts {
                    let mut longest = 0;
                    for &stream in conflict
                        .maneuver_path_participant_streams(path)
                        .ok_or(Error::Source)?
                    {
                        for &passage in conflict
                            .participant_stream(stream)
                            .ok_or(Error::Source)?
                            .passages()
                        {
                            let [gate, _, end, outlet] =
                                crate::conflict::passage_stations(path, passage, traffic)
                                    .ok_or(Error::Source)?;
                            let zone = conflict
                                .conflict_zone(passage.conflict_zone())
                                .ok_or(Error::Source)?;
                            if path == other
                                || zone.participant_streams().iter().any(|&x| {
                                    conflict
                                        .participant_stream(x)
                                        .is_some_and(|v| v.maneuver_path() == other)
                                })
                            {
                                let end = if path == other { end.min(outlet) } else { end };
                                longest = longest.max(end.checked_sub(gate).ok_or(Error::Source)?);
                            }
                        }
                    }
                    let (head, tail) = if path == other {
                        (first[0].min(first[1]), last[0].max(last[1]))
                    } else {
                        (first[s], last[s])
                    };
                    if head <= 0 || i128::from(tail) >= i128::from(longest) {
                        return Err(Error::Pair(path, other));
                    }
                }
            }
        }
        work.fixture_contacts(path, &mut contacts, |_, a, _, _, b| {
            let (p, s) = pair(a, b)?;
            let [first, last] = p.contacts.ok_or(Error::Pair(a, b))?;
            routes[route(a)?].bounds(first[s], last[s])
        })?;
    }
    let mut proof = CheckedBorrowedTurns {
        origin: *root.canonical_origin(),
        turns: root.borrowed_turns().into(),
        records: Records {
            tool_version: tool.into(),
            rule_version: rule,
            source_digest: views.collection().1.into_bytes(),
            geometry: geometry.into(),
            pairs: ordered.into(),
            contacts: contacts.into(),
            work_limit: 1_000_000,
        },
        binding: [0; 32],
    };
    proof.binding = proof.replay(&root)?;
    Ok(TrialBuild {
        root,
        proof: FixtureProof(proof),
        sources,
    })
}
