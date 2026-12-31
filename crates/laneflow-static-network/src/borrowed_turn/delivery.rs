//! 把编制工具返回的站位换算到共享路网的路径坐标。
//! 直接读回 LFCA 的门、策略、双方通行段与转向声明，不改写路网。

use super::*;
use laneflow_format::borrowed_geometry::{self as record, Identity};
use std::sync::Arc;

/// 独立的几何结果。期望身份由宿主从发行清单取得，编辑时由本次重编结果给出。
#[derive(Clone, Copy)]
pub struct GeometryInput<'a> {
    /// 待核对文件。
    pub bytes: &'a [u8],
    /// 与资产键一起保存的几何文件精确身份。
    pub expected: Identity,
    /// 调用方允许的最大几何文件长度。
    pub byte_limit: usize,
}

fn map_error(err: record::Error) -> Error {
    match err {
        record::Error::Budget => Error::Budget,
        record::Error::Identity => Error::Origin,
        _ => Error::Source,
    }
}

impl<'a> GeometryInput<'a> {
    fn check(self) -> Result<record::View<'a>, Error> {
        record::View::check(self.bytes, self.expected, self.byte_limit).map_err(map_error)
    }
}

struct Route<'a> {
    path: Path,
    input: record::Path<'a>,
    entry: usize,
    exit: usize,
    gate: i64,
}

impl<'a> Route<'a> {
    fn resolve(root: &SharedNetworkRevision, input: record::Path<'a>) -> Result<Self, Error> {
        let traffic = root.traffic();
        let mut edges = Vec::new();
        edges
            .try_reserve_exact(input.edges().len())
            .map_err(|_| Error::Budget)?;
        let mut entry = None;
        let mut exit = None;
        let mut next = None;
        for (i, (id, station, _)) in input.edges().enumerate() {
            if next.is_some_and(|s| s != station) {
                return Err(Error::Source);
            }
            if station == 0 {
                entry = i.checked_sub(1);
            }
            if station == input.exit_mm {
                exit = Some(i);
            }
            let edge = root.identity().ordinal(id).ok_or(Error::Source)?;
            let length = traffic.lane_lengths_millimetres()[edge.index()];
            next = Some(
                station
                    .checked_add(i64::from(length))
                    .ok_or(Error::Source)?,
            );
            edges.push(edge);
        }
        if next != Some(input.end_mm) {
            return Err(Error::Source);
        }
        let entry = entry.ok_or(Error::Source)?;
        let exit = exit.ok_or(Error::Source)?;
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
        let gate = i64::from(traffic.lane_lengths_millimetres()[edges[entry].index()]);
        Ok(Self {
            path,
            input,
            entry,
            exit,
            gate,
        })
    }

    fn geometry(&self, root: &SharedNetworkRevision) -> Result<Geometry, Error> {
        let p = &self.input;
        let err = Error::Geometry(self.path);
        let traffic = root.traffic();
        let front = traffic.path_design(self.path).ok_or(err)?.front_mm;
        let start = p.start_mm.checked_add(self.gate).ok_or(err)?;
        let unwind = p.unwind_mm.checked_add(self.gate).ok_or(err)?;
        let mut downstream = Vec::new();
        let last = p.unwind_mm.checked_add(i64::from(front)).ok_or(err)?;
        for (id, station, ratio) in p.edges().skip(self.exit + 1) {
            if station > last {
                break;
            }
            downstream.push(Continuation {
                edge: root.identity().ordinal(id).ok_or(err)?,
                remaining_mm: last.checked_sub(station).ok_or(err)? as u64,
                progress_ratio_ppm: ratio,
            });
        }
        if start < 0 {
            return Err(err);
        }
        Ok(Geometry {
            progress_ratio_ppm: p
                .edges()
                .take(self.exit + 1)
                .skip(self.entry)
                .map(|(_, _, ratio)| ratio)
                .collect(),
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

/// 与已验证路网一起复用的只读几何。来源身份在核对制品时固定。
pub struct BorrowedNetwork {
    root: Arc<SharedNetworkRevision>,
    proof: Arc<CheckedBorrowedTurns>,
    source: Source,
}

enum Source {
    Published(Box<str>),
    Editable(Box<[(Box<str>, Identity)]>),
}

impl BorrowedNetwork {
    /// 实际构建并通过静态重放的路网。
    #[must_use]
    pub fn revision(&self) -> &Arc<SharedNetworkRevision> {
        &self.root
    }

    /// 与该路网配套的几何结果。逐世界约束另由运行时重验。
    #[must_use]
    pub fn proof(&self) -> &Arc<CheckedBorrowedTurns> {
        &self.proof
    }

    /// 核对宿主发布目录中的资产键。编辑来源不具有此身份。
    #[must_use]
    pub fn matches_asset(&self, key: &str) -> bool {
        matches!(&self.source, Source::Published(expected) if &**expected == key)
    }

    /// 逐个核对按文档键排序的编辑来源。发布文件不能补齐缺失的编辑文档。
    pub fn matches_documents<'a>(
        &self,
        modules: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    ) -> bool {
        let Source::Editable(expected) = &self.source else {
            return false;
        };
        let mut modules = modules.into_iter();
        expected.iter().all(|(name, id)| {
            modules.next().is_some_and(|(key, bytes)| {
                key == &**name
                    && bytes.len() as u64 == id.length.get()
                    && Identity::of(bytes) == *id
            })
        }) && modules.next().is_none()
    }
}

/// 宿主重编后的路网及用于跨修订重验横移的同根来源。
pub struct RecompiledNetwork<'a> {
    /// 可供可编辑世界绑定的路网。
    pub network: BorrowedNetwork,
    /// 只对对应根和来源有效。
    pub sources: crate::vehicle::HandoffSourceEvidence<'a>,
}

/// 宿主须先从完整生成输入和全部 LFRE 重新编制，再交付本次输出。
/// 三件套为本次编制的 LFCA、LFSM 和相对空基线的 LFSD。跨版接管另核实际相邻差异。
///
/// # Errors
/// 绑定、来源、站位、覆盖、限速、预算或最终路网与几何结果不符时拒绝。
pub fn build_recompiled<'a>(
    objects: [&'a [u8]; 3],
    modules: &[crate::vehicle::HandoffSourceModule<'a>],
    input: GeometryInput<'_>,
    limits: laneflow_format::FormatLimits,
    options: crate::SharedNetworkBuildOptions<'_>,
) -> Result<RecompiledNetwork<'a>, Error> {
    let view = input.check()?;
    let id = view.network();
    if modules.is_empty() || modules.len() > 2 || objects[0].len() as u64 != id.length.get() {
        return Err(Error::Origin);
    }
    let (root, views) =
        crate::builder::build_recompiled(objects, limits, options).map_err(|_| Error::Origin)?;
    if (id.digest, id.length) != views.identity()
        || laneflow_format::borrowed_geometry::validate_collection(views.network())
            .map_err(map_error)?
            != views.collection().1
    {
        return Err(Error::Origin);
    }
    let sources = crate::vehicle::HandoffSourceEvidence::check_recompiled(&root, &views, modules)
        .map_err(|_| Error::Source)?;
    let proof = resolve_proof(&root, &view, views.collection().1.into_bytes())?;
    let mut documents: Vec<_> = modules
        .iter()
        .map(|m| {
            (
                Box::<str>::from(m.document_key),
                Identity::of(m.source_bytes),
            )
        })
        .collect();
    documents.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    if documents.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err(Error::Source);
    }
    let network = BorrowedNetwork {
        root,
        proof: Arc::new(proof),
        source: Source::Editable(documents.into()),
    };
    Ok(RecompiledNetwork { network, sources })
}

/// 只读加载。宿主从自己的发布目录取得资产键以及两份文件的独立预期身份。
/// 不接触编译器或可编辑来源，不交付横移来源。
///
/// # Errors
/// 拒绝文件身份、制品、规则或与最终路网逐项核对不通过的几何结果。
pub fn build_published(
    asset_key: &str,
    network: &[u8],
    expected: Identity,
    input: GeometryInput<'_>,
    limits: laneflow_format::FormatLimits,
    options: crate::SharedNetworkBuildOptions<'_>,
) -> Result<BorrowedNetwork, Error> {
    if asset_key.is_empty() {
        return Err(Error::Origin);
    }
    let view = input.check()?;
    let (artifact, source) = view
        .inspect_network(network, expected, limits)
        .map_err(map_error)?;
    let root =
        crate::builder::build_geometry_view(artifact, (expected.digest, expected.length), options)
            .map_err(|_| Error::Origin)?;
    let proof = resolve_proof(&root, &view, source.into_bytes())?;
    Ok(BorrowedNetwork {
        root,
        proof: Arc::new(proof),
        source: Source::Published(asset_key.into()),
    })
}

// 发行冷读与来源重编共用同一次序的逐项核对。不从记录内的冲突列表枚举义务。
fn resolve_proof(
    root: &SharedNetworkRevision,
    view: &record::View<'_>,
    source_digest: [u8; 32],
) -> Result<CheckedBorrowedTurns, Error> {
    let traffic = root.traffic();
    if root.borrowed_turns().is_empty()
        || traffic.maneuvers().maneuver_path_count() as usize > record::MAX_PATHS
    {
        return Err(Error::Source);
    }
    let routes = view
        .paths()
        .map(|p| Route::resolve(root, p))
        .collect::<Result<Vec<_>, _>>()?;
    let pairs = view.pairs().collect::<Vec<_>>();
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
        // 文件预检已逐项核对上三角顺序和唯一性。
        let key = [i.min(j), i.max(j)];
        let index = pairs
            .binary_search_by_key(&key, |p| p.paths)
            .map_err(|_| Error::Pair(a, b))?;
        Ok((&pairs[index], usize::from(i > j)))
    };
    let mut geometry = Vec::new();
    let mut ordered = Vec::new();
    let mut contacts = Vec::new();
    let conflict = root.conflict();
    let mut work = Replay {
        root,
        speed_margin_mm_s: 0,
        hash: Sha256::new(),
        pairs: [].iter(),
        contacts: [].iter(),
        remaining: 1_000_000,
    };
    for &(path, _) in root.borrowed_turns() {
        let own = &routes[route(path)?];
        geometry.push(own.geometry(root)?);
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
        work.collect_contacts(path, &mut contacts, |_, a, _, _, b| {
            let (p, s) = pair(a, b)?;
            let [first, last] = p.contacts.ok_or(Error::Pair(a, b))?;
            routes[route(a)?].bounds(first[s], last[s])
        })?;
    }
    let mut proof = CheckedBorrowedTurns {
        origin: *root.canonical_origin(),
        turns: root.borrowed_turns().into(),
        records: Records {
            tool_version: record::TOOL.into(),
            rule_version: record::RULE,
            source_digest,
            geometry: geometry.into(),
            pairs: ordered.into(),
            contacts: contacts.into(),
            work_limit: 1_000_000,
        },
        binding: [0; 32],
    };
    proof.binding = proof.replay(root)?;
    Ok(proof)
}

impl Replay<'_> {
    pub(super) fn collect_contacts(
        &mut self,
        path: Path,
        contacts: &mut Vec<Contact>,
        mut resolve: impl FnMut(&mut Self, Path, Stream, ConflictPassage, Path) -> Result<Bounds, Error>,
    ) -> Result<(), Error> {
        let conflict = self.root.conflict();
        let streams = conflict
            .maneuver_path_participant_streams(path)
            .filter(|s| !s.is_empty())
            .ok_or(Error::Path(path))?;
        self.charge(streams.len())?;
        for &stream in streams {
            let own = conflict
                .participant_stream(stream)
                .ok_or(Error::Stream(path, stream))?;
            self.charge(own.passages().len())?;
            for &passage in own.passages() {
                let zone = passage.conflict_zone();
                let participants = conflict
                    .conflict_zone(zone)
                    .ok_or(Error::Coverage(stream, zone))?
                    .participant_streams();
                self.charge(participants.len())?;
                for &opposite in participants {
                    let error = Error::Coverage(opposite, zone);
                    let other = conflict.participant_stream(opposite).ok_or(error)?;
                    self.charge(other.passages().len())?;
                    let &partner = other
                        .passages()
                        .iter()
                        .find(|p| p.conflict_zone() == zone)
                        .ok_or(error)?;
                    // 同路径靠逐对分离和跟车交接，不能在出口后借同区预约证明前后车互斥。
                    let bounds = if other.maneuver_path() == path {
                        None
                    } else {
                        Some([
                            resolve(self, path, stream, passage, other.maneuver_path())?,
                            resolve(self, other.maneuver_path(), opposite, partner, path)?,
                        ])
                    };
                    contacts.push(Contact {
                        zone,
                        streams: [stream, opposite],
                        coverage: [passage.coverage(), partner.coverage()],
                        bounds,
                    });
                }
            }
        }
        Ok(())
    }
}
