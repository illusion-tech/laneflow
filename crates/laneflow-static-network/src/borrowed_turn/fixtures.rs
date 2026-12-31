//! Runtime 隔离验收的直线夹具和重编路口。路径、门、限速、范围、
//! 共同保护和绑定仍由正式重放器核对。夹具类型不能转换成生产编制证明。

use super::*;

mod trial;
pub use trial::{GeometryInput, TrialBuild, build_published, build_trial};

const WORK_LIMIT: u64 = 10_000;
const STRAIGHT_RATIO_PPM: u32 = 1_000_000;

/// 隔离夹具把声明挂在测试流的编制依据上，使其随 LFCA 进入修订身份。
/// 这个定位符只标识一种固定的直线声明，不授予证明，也不作为生产制品字段。
pub const STRAIGHT_DECLARATION: &str = "fixture:laneflow/borrowed-straight-100000/v1";

/// 本夹具唯一支持的转向条件。
pub const STEERING: BorrowedSteering = BorrowedSteering {
    minimum_rear_radius_m: 0.,
    maximum_curvature_rate_per_m2: 0.,
    verified_speed_mm_s: 100_000,
};

/// 只在隔离 feature 下模拟已编译的标记。每次读回都从相同的规范输入恢复，
/// 不允许宿主在建根后写入、删除或更换标记。夹具只有一套策略。
pub(crate) fn read_declarations(
    mut root: SharedNetworkRevision,
) -> Result<SharedNetworkRevision, crate::BuildError> {
    use laneflow_static_contract::{EntityKind, RightOfWayPolicySetOrdinal};
    let network = root.policy();
    if network.policies.len() != 1
        || !network
            .evidence
            .iter()
            .any(|e| e.locator() == STRAIGHT_DECLARATION)
    {
        return Ok(root);
    }
    let policy = network
        .policy(RightOfWayPolicySetOrdinal::from_raw(0))
        .expect("夹具唯一策略");
    let mut turns = Vec::new();
    for raw in 0..root
        .traffic()
        .entity_counts()
        .count(EntityKind::ParticipantStream)
    {
        let stream = Stream::from_raw(raw);
        if policy.stream_classes(stream).iter().any(|row| {
            policy
                .stream_evidence(stream, row.class())
                .is_some_and(|mut evidence| evidence.any(|e| e.locator() == STRAIGHT_DECLARATION))
        }) {
            let view = root
                .conflict()
                .participant_stream(stream)
                .expect("已读回的参与者流");
            turns
                .try_reserve(1)
                .map_err(|_| crate::BuildError::AllocationFailure {
                    structure: crate::BuildStructure::RetainedOutput,
                })?;
            turns.push((view.maneuver_path(), STEERING));
        }
    }
    turns.sort_unstable_by_key(|(path, _)| path.raw());
    turns.dedup_by_key(|(path, _)| path.raw());
    root.borrowed_turns = turns.into();
    Ok(root)
}

/// 只在隔离验收中交付，不能取出内部证明。
#[derive(Debug)]
pub struct FixtureProof(CheckedBorrowedTurns);

impl FixtureProof {
    /// 编制证明与来源的绑定值。
    #[must_use]
    pub const fn binding(&self) -> [u8; 32] {
        self.0.binding()
    }

    /// 编制时的制品身份。
    #[must_use]
    pub const fn origin(&self) -> CanonicalNetworkOrigin {
        self.0.origin()
    }

    /// 编制时核对的路径与转向条件。
    #[must_use]
    pub fn turns(&self) -> &[(Path, BorrowedSteering)] {
        self.0.turns()
    }

    /// 在目标修订上重新核对完整编制证明。
    ///
    /// # Errors
    /// 正式重验拒绝来源、路径保护、绑定或预算时失败。与声明逐项比对由 Runtime 完成。
    pub fn revalidate(&self, revision: &SharedNetworkRevision) -> Result<(), BorrowedProofError> {
        self.0.revalidate(revision)
    }

    /// 以相同的正式重放器核对世界绑定的拍内限速。
    ///
    /// # Errors
    /// 结构、受信绑定、速度上界或预算不成立时拒绝。
    pub fn revalidate_with_speed_margin(
        &self,
        revision: &SharedNetworkRevision,
        margin: impl Fn(Path, BorrowedSteering) -> u32,
    ) -> Result<(), BorrowedProofError> {
        self.0.revalidate_with_speed_margin(revision, margin)
    }
}

/// 以编译该修订的原始 LFRE 为来源，模拟零内部边、平面直线路口的工具记录。
/// 测试调用者负责把同一份来源交给编译器与夹具，夹具只将其摘要纳入绑定。
///
/// # Errors
/// 来源或声明为空、缺少工具通行段、形状超出夹具范围、超出预算或重放失败时拒绝。
pub fn issue(
    root: &SharedNetworkRevision,
    source: &[u8],
    turns: &[(Path, BorrowedSteering)],
) -> Result<FixtureProof, BorrowedProofError> {
    if source.is_empty() || turns.is_empty() {
        return Err(Error::Source);
    }
    let mut tool = Replay {
        root,
        speed_margin_mm_s: 0,
        hash: Sha256::new(),
        pairs: [].iter(),
        contacts: [].iter(),
        remaining: WORK_LIMIT,
    };
    // 夹具签发还会读取原始来源，按 SHA-256 输入块先计入构造预算。
    tool.charge(source.len().div_ceil(64))?;
    tool.charge(turns.len())?;
    let mut geometry = Vec::new();
    let mut pairs = Vec::new();
    let mut contacts = Vec::new();
    for &(path, steering) in turns {
        if !steering.is_straight() {
            return Err(Error::Geometry(path));
        }
        geometry.push(tool.straight_geometry(path)?);
        tool.fixture_pairs(path, &mut pairs)?;
        tool.fixture_contacts(path, &mut contacts, |work, p, s, c, _| {
            work.fixture_bounds(p, s, c)
        })?;
    }
    let mut proof = CheckedBorrowedTurns {
        origin: *root.canonical_origin(),
        turns: turns.into(),
        records: Records {
            tool_version: "runtime-straight-fixture".into(),
            rule_version: 1,
            source_digest: Sha256::digest(source).into(),
            geometry: geometry.into(),
            pairs: pairs.into(),
            contacts: contacts.into(),
            work_limit: WORK_LIMIT,
        },
        binding: [0; 32],
    };
    proof.binding = proof.replay(root)?;
    Ok(FixtureProof(proof))
}

impl Replay<'_> {
    fn straight_geometry(&mut self, path: Path) -> Result<Geometry, Error> {
        let root = self.root;
        let traffic = root.traffic();
        let view = traffic
            .maneuvers()
            .maneuver_path(path)
            .ok_or(Error::Path(path))?;
        let missing = Error::Geometry(path);
        let [entry, exit] = view.edges() else {
            return Err(missing);
        };
        let pose = root.spatial().and_then(|s| s.lane_pose()).ok_or(missing)?;
        let first = pose.lane_geometry(*entry).ok_or(missing)?;
        let tangent = first.segments().first().ok_or(missing)?.tangent;
        let mut straight = |edge, previous| {
            let lane = pose.lane_geometry(edge).ok_or(missing)?;
            self.charge(lane.segments().len())?;
            if tangent[1] != 0.0
                || lane.segments().is_empty()
                || lane
                    .segments()
                    .iter()
                    .any(|segment| segment.tangent != tangent)
            {
                return Err(missing);
            }
            if let Some(previous) = previous {
                let before = pose.lane_geometry(previous).ok_or(missing)?;
                if before.canonical_frame() != lane.canonical_frame()
                    || before.points().last() != lane.points().first()
                {
                    return Err(missing);
                }
            }
            Ok(())
        };
        straight(*entry, None)?;
        straight(*exit, Some(*entry))?;
        let length = |edge: LaneEdgeOrdinal| {
            traffic
                .lane_lengths_millimetres()
                .get(edge.index())
                .copied()
                .map(u64::from)
                .ok_or(missing)
        };
        // 回正位置取出口起点。出口短于最大车头距离时，前杠已可能进入后继边。
        let mut downstream = Vec::new();
        let mut edge = *exit;
        let mut distance = u64::from(traffic.path_design(path).ok_or(Error::Path(path))?.front_mm);
        let mut cursor = 0;
        loop {
            if let Some(remaining_mm) = distance.checked_sub(length(edge)?) {
                let next = traffic.successors(edge).ok_or(missing)?;
                for &successor in next {
                    straight(successor, Some(edge))?;
                    downstream.push(Continuation {
                        edge: successor,
                        remaining_mm,
                        progress_ratio_ppm: STRAIGHT_RATIO_PPM,
                    });
                }
            }
            let Some(next) = downstream.get(cursor) else {
                break;
            };
            edge = next.edge;
            distance = next.remaining_mm;
            cursor += 1;
        }
        Ok(Geometry {
            progress_ratio_ppm: Box::new([STRAIGHT_RATIO_PPM; 2]),
            steering_from_mm: 0,
            unwind_at_mm: length(*entry)?,
            upstream: Box::default(),
            downstream: downstream.into(),
        })
    }

    fn fixture_pairs(&mut self, path: Path, pairs: &mut Vec<Pair>) -> Result<(), Error> {
        let traffic = self.root.traffic();
        let relations = traffic.relations();
        let bad = Error::Path(path);
        let movement = traffic
            .maneuvers()
            .maneuver_path(path)
            .ok_or(bad)?
            .movement();
        let junction = relations.movement_junction(movement).ok_or(bad)?;
        let movements = relations.junction_movements(junction).ok_or(bad)?;
        let own = self.omitted_coverage(path)?;
        self.charge(movements.len())?;
        for &movement in movements {
            let paths = relations.movement_paths(movement).ok_or(bad)?;
            self.charge(paths.len())?;
            for &other in paths {
                pairs.push(Pair {
                    paths: [path, other],
                    coverage: [own, self.omitted_coverage(other)?],
                    separation_um: [1_000; 2],
                    following_gap_mm: [u32::from(path == other); 2],
                });
            }
        }
        Ok(())
    }

    fn fixture_contacts(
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

    fn fixture_bounds(
        &mut self,
        path: Path,
        stream: Stream,
        passage: ConflictPassage,
    ) -> Result<Bounds, Error> {
        let traffic = self.root.traffic();
        let error = Error::Interval(stream, passage.conflict_zone());
        let view = traffic.maneuvers().maneuver_path(path).ok_or(error)?;
        self.charge(view.edges().len())?;
        self.charge(view.maneuver_gates().len())?;
        let [gate, start, end, _] =
            crate::conflict::passage_stations(path, passage, traffic).ok_or(error)?;
        Ok(Bounds {
            head_lower_um: (gate * 1_000 + 1).max(start * 1_000),
            tail_upper_um: end * 1_000 - 1,
        })
    }
}
