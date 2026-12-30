//! 借道的编制证明。生产入口没有签发者，也不能由 LFCA 中的来源枚举构造。
//! 工具给出保守界，核对方只重放与最终路网的对应及整数边界，不替工具做连续扫掠。

use laneflow_static_contract::{
    BorrowedSteering, ConflictZoneOrdinal as Zone, DimensionError, JunctionOrdinal as Junction,
    LaneEdgeOrdinal, ManeuverPathOrdinal as Path, ParticipantStreamOrdinal as Stream,
    PassageCoverage, PassageOrigin,
};
use sha2::{Digest, Sha256};

use crate::{CanonicalNetworkOrigin, ConflictPassage, SharedNetworkRevision};

#[cfg(feature = "attestation-fixtures")]
pub mod fixtures;
mod speed;
#[cfg(test)]
mod tests;

/// 核对编制依据时的首个失败。序号只在目标修订内有效。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BorrowedProofError {
    /// 发布引用与实际 LFCA 摘要、长度、修订或合同版本不符。
    Origin,
    /// 工具、规则、可重放来源或受信绑定缺失、失效。
    Source,
    /// 确定性核对预算用尽。
    Budget,
    /// 借道机动路径重复、次序错误、归属不符或转向条件非法。
    Path(Path),
    /// 车道几何或进度换算不完整。
    Geometry(Path),
    /// 机动路径、车道边、换算后速度上界和证明限速，单位为毫米每秒。
    Speed(Path, LaneEdgeOrdinal, u64, u32),
    /// 机动路径、回正终点上界与最早可裁去来路的后轴站位，单位为毫米。
    Unwind(Path, u64, u64),
    /// 所保矩形族不能覆盖该路径，含首项越界尺寸、实值和边界。
    Range(Path, DimensionError),
    /// 门或停止线不属于该路径、借道路径有多道门或等待区。
    Gate(Path),
    /// 缺少一对路径的依据，或剩余位置无法证明分离。
    Pair(Path, Path),
    /// 参与者流或冲突区归属不符。
    Stream(Path, Stream),
    /// 共同冲突区缺少双方的工具保护，或保护范围不足。
    Coverage(Stream, Zone),
    /// 通行段越界、跨门或没有同时覆盖接触。
    Interval(Stream, Zone),
}

use BorrowedProofError as Error;

/// 受信编制结果与最终规范路网的绑定。此类型仅允许只读消费。
///
/// 通过来源核对既不开放生产输入，也不代替逐世界的信号、配时、策略和车型核对。
#[derive(Debug)]
pub struct CheckedBorrowedTurns {
    origin: CanonicalNetworkOrigin,
    turns: Box<[(Path, BorrowedSteering)]>,
    records: Records,
    // 由受信资产管线提供，不能用待验内容自行签发。仅隔离测试模拟签发。
    binding: [u8; 32],
}

/// 来源对应最终 LFRE 及工具保留的连续几何、路面、站位和曲线对应。
/// LFCA 一侧的车道、门、限速、停车和跨越许可等整个对象都纳入绑定。
#[derive(Debug)]
struct Records {
    tool_version: Box<str>,
    rule_version: u32,
    source_digest: [u8; 32],
    geometry: Box<[Geometry]>,
    pairs: Box<[Pair]>,
    contacts: Box<[Contact]>,
    work_limit: u64,
}

#[derive(Debug)]
struct Geometry {
    // 与路径边逐项对应。分母为一百万，已经向上取整。
    progress_ratio_ppm: Box<[u32]>,
    // 最早转向点，按后轴站位向下取整，允许落在进口上游。
    steering_from_mm: i64,
    // 与出口起点同一坐标，沿本次机动由进口边起点量取，已向上取整。
    unwind_at_mm: u64,
    upstream: Box<[Continuation]>,
    downstream: Box<[Continuation]>,
}

#[derive(Debug)]
struct Continuation {
    edge: LaneEdgeOrdinal,
    remaining_mm: u64,
    progress_ratio_ppm: u32,
}

#[derive(Debug)]
struct Pair {
    paths: [Path; 2],
    // 省略保护时各侧的有效矩形族，不能借用同路口其他路径的尺寸。
    coverage: [PassageCoverage; 2],
    // 没有分配给共同区间的剩余位置均须分离，按两种先后顺序保留下界。
    // 涵盖门前、出口外、分流及可能再汇入的交接点；同路径也不能省略。
    separation_um: [u64; 2],
    // 下标为后车一侧。普通后车仅在与借道前车共用的进口按 §4.2 扣除。
    following_gap_mm: [u32; 2],
}

#[derive(Debug)]
struct Contact {
    zone: Zone,
    streams: [Stream; 2],
    coverage: [PassageCoverage; 2],
    // 无接触时仍要求有这项对应，并核对该路径对的分离依据。
    bounds: Option<[Bounds; 2]>,
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    head_lower_um: u64,
    tail_upper_um: u64,
}

impl CheckedBorrowedTurns {
    /// 与受信结果对应的完整 LFCA 身份。
    #[must_use]
    pub const fn origin(&self) -> CanonicalNetworkOrigin {
        self.origin
    }

    /// 按机动路径序号严格递增排列的借道条件。
    #[must_use]
    pub fn turns(&self) -> &[(Path, BorrowedSteering)] {
        &self.turns
    }

    /// 连同工具、规则、编制依据和最终制品的绑定值，供配时依据引用。
    #[must_use]
    pub const fn binding(&self) -> [u8; 32] {
        self.binding
    }

    /// 针对目标共享路网重放全部借道结构与来源核对。全程只读，无临时集合。
    ///
    /// # Errors
    /// 身份或受信绑定不匹配、依据不完整、保护不成立或预算用尽时拒绝。
    pub fn revalidate(&self, revision: &SharedNetworkRevision) -> Result<(), BorrowedProofError> {
        self.revalidate_with_speed_margin(revision, |_, _| 0)
    }

    /// 世界绑定在静态重放之外，逐路径加上可进入车型单拍内的速度变化上界（毫米每秒）。
    /// 余量只收紧校验，不改变受信来源。普通的结构重放不能替代这一步。
    ///
    /// # Errors
    /// 静态核对失败，或受限区间内有一处无法证明拍内速度上界时拒绝。
    pub fn revalidate_with_speed_margin(
        &self,
        revision: &SharedNetworkRevision,
        margin: impl Fn(Path, BorrowedSteering) -> u32,
    ) -> Result<(), BorrowedProofError> {
        if self.origin != *revision.canonical_origin() {
            return Err(Error::Origin);
        }
        if self.replay_with_margin(revision, margin)? != self.binding {
            return Err(Error::Source);
        }
        Ok(())
    }

    #[cfg(any(test, feature = "attestation-fixtures"))]
    fn replay(&self, root: &SharedNetworkRevision) -> Result<[u8; 32], Error> {
        self.replay_with_margin(root, |_, _| 0)
    }

    fn replay_with_margin(
        &self,
        root: &SharedNetworkRevision,
        margin: impl Fn(Path, BorrowedSteering) -> u32,
    ) -> Result<[u8; 32], Error> {
        let records = &self.records;
        if self.turns.is_empty()
            || self.turns.len() != records.geometry.len()
            || records.tool_version.is_empty()
            || records.rule_version == 0
            || records.source_digest == [0; 32]
        {
            return Err(Error::Source);
        }
        let mut check = Replay {
            root,
            speed_margin_mm_s: 0,
            hash: Sha256::new(),
            pairs: records.pairs.iter(),
            contacts: records.contacts.iter(),
            remaining: records.work_limit,
        };
        check.charge(records.tool_version.len())?;
        check.hash.update(b"LaneFlow borrowed turn source v1\0");
        check
            .hash
            .update(self.origin.canonical_artifact_digest().as_bytes());
        check.hash.update(
            self.origin
                .canonical_artifact_byte_length()
                .get()
                .to_le_bytes(),
        );
        check
            .hash
            .update(self.origin.network_revision().as_digest().as_bytes());
        check
            .hash
            .update((records.tool_version.len() as u64).to_le_bytes());
        check.hash.update(records.tool_version.as_bytes());
        check.hash.update(records.rule_version.to_le_bytes());
        check.hash.update(records.source_digest);
        check.hash.update((self.turns.len() as u64).to_le_bytes());
        check
            .hash
            .update((records.pairs.len() as u64).to_le_bytes());
        check
            .hash
            .update((records.contacts.len() as u64).to_le_bytes());
        let mut previous = None;
        for (&(path, steering), geometry) in self.turns.iter().zip(&records.geometry) {
            check.charge(1)?;
            if previous.is_some_and(|raw| raw >= path.raw()) || steering.validate().is_err() {
                return Err(Error::Path(path));
            }
            previous = Some(path.raw());
            check.speed_margin_mm_s = margin(path, steering);
            let junction = check.path(path, steering, geometry)?;
            check.pairs(path, junction, &self.turns)?;
            check.contacts(path, junction)?;
        }
        if check.pairs.next().is_some() || check.contacts.next().is_some() {
            return Err(Error::Source);
        }
        Ok(check.hash.finalize().into())
    }
}

struct Replay<'a> {
    root: &'a SharedNetworkRevision,
    speed_margin_mm_s: u32,
    hash: Sha256,
    pairs: std::slice::Iter<'a, Pair>,
    contacts: std::slice::Iter<'a, Contact>,
    remaining: u64,
}

impl Replay<'_> {
    fn charge(&mut self, count: usize) -> Result<(), Error> {
        self.remaining = self
            .remaining
            .checked_sub(count as u64)
            .ok_or(Error::Budget)?;
        Ok(())
    }

    fn path(
        &mut self,
        path: Path,
        steering: BorrowedSteering,
        geometry: &Geometry,
    ) -> Result<Junction, Error> {
        let traffic = self.root.traffic();
        let paths = traffic.maneuvers();
        let relations = traffic.relations();
        let view = paths.maneuver_path(path).ok_or(Error::Path(path))?;
        let junction = relations
            .movement_junction(view.movement())
            .ok_or(Error::Path(path))?;
        let [entry, .., _] = view.edges() else {
            return Err(Error::Path(path));
        };
        let [gate] = view.maneuver_gates() else {
            return Err(Error::Gate(path));
        };
        let owner = relations.maneuver_gate(*gate).ok_or(Error::Gate(path))?;
        let stop = relations
            .stop_line(owner.stop_line())
            .ok_or(Error::Gate(path))?;
        self.charge(stop.gates().len())?;
        if owner.path() != path
            || owner.transition_index() != 0
            || stop.edge() != *entry
            || !stop.gates().contains(gate)
            || !view.waiting_zones().is_empty()
        {
            return Err(Error::Gate(path));
        }
        self.hash.update(path.raw().to_le_bytes());
        self.hash
            .update(steering.minimum_rear_radius_m.to_le_bytes());
        self.hash
            .update(steering.maximum_curvature_rate_per_m2.to_le_bytes());
        self.hash.update(steering.verified_speed_mm_s.to_le_bytes());
        self.speed_limits(path, view.edges(), steering.verified_speed_mm_s, geometry)?;
        Ok(junction)
    }

    fn pairs(
        &mut self,
        path: Path,
        junction: Junction,
        turns: &[(Path, BorrowedSteering)],
    ) -> Result<(), Error> {
        let traffic = self.root.traffic();
        let relations = traffic.relations();
        let movements = relations
            .junction_movements(junction)
            .ok_or(Error::Path(path))?;
        let own_coverage = self.omitted_coverage(path)?;
        let mut seen = false;
        self.charge(movements.len())?;
        // 从完整路口枚举，不能从已有冲突区反推有哪些路径对。按每条借道路径的方向重放。
        for &movement in movements {
            let paths = relations
                .movement_paths(movement)
                .ok_or(Error::Path(path))?;
            self.charge(paths.len())?;
            for &other in paths {
                seen |= path == other;
                let error = Error::Pair(path, other);
                let pair = self.pairs.next().ok_or(error)?;
                if pair.paths != [path, other] || pair.separation_um.contains(&0) {
                    return Err(error);
                }
                if pair.coverage != [own_coverage, self.omitted_coverage(other)?] {
                    return Err(error);
                }
                let view = traffic.maneuvers().maneuver_path(other).ok_or(error)?;
                if view.movement() != movement
                    || relations.movement_junction(movement) != Some(junction)
                {
                    return Err(error);
                }
                self.charge(view.edges().len())?;
                let pose = self
                    .root
                    .spatial()
                    .and_then(|s| s.lane_pose())
                    .ok_or(Error::Geometry(other))?;
                if view
                    .edges()
                    .iter()
                    .any(|&e| pose.lane_geometry(e).is_none())
                {
                    return Err(Error::Geometry(other));
                }
                // §4.2 的两种局部交接都必须有真实共用边和共同保护。
                // 保护范围随后按 contacts 逐项重放。
                if pair.following_gap_mm[1] != 0
                    && turns
                        .binary_search_by_key(&other.raw(), |t| t.0.raw())
                        .is_err()
                {
                    let own = traffic.maneuvers().maneuver_path(path).ok_or(error)?;
                    let merge = own.edges().last() == view.edges().last();
                    if pair.following_gap_mm != [1; 2]
                        || (!merge && own.edges().first() != view.edges().first())
                        || !self.common_zone(path, other, merge)?
                    {
                        return Err(error);
                    }
                }
                self.hash.update(b"pair");
                for (side, &participant) in pair.paths.iter().enumerate() {
                    let gap = pair.following_gap_mm[side];
                    if gap > 1 {
                        return Err(error);
                    }
                    self.hash.update(participant.raw().to_le_bytes());
                    self.coverage(pair.coverage[side]);
                    self.hash.update(pair.separation_um[side].to_le_bytes());
                    self.hash.update(gap.to_le_bytes());
                }
            }
        }
        if !seen {
            return Err(Error::Path(path));
        }
        Ok(())
    }

    fn common_zone(&mut self, path: Path, other: Path, merge: bool) -> Result<bool, Error> {
        let error = Error::Pair(path, other);
        let network = self.root.conflict();
        let streams = network
            .maneuver_path_participant_streams(path)
            .ok_or(error)?;
        self.charge(streams.len())?;
        for &stream in streams {
            let passages = network.participant_stream(stream).ok_or(error)?.passages();
            self.charge(passages.len())?;
            for passage in passages {
                let members = network
                    .conflict_zone(passage.conflict_zone())
                    .ok_or(error)?
                    .participant_streams();
                self.charge(members.len())?;
                for &peer in members {
                    let partner = network.participant_stream(peer).ok_or(error)?;
                    if partner.maneuver_path() != other {
                        continue;
                    }
                    if !merge {
                        return Ok(true);
                    }
                    // 同进出口也可能先分后合。只有同一区内双方都覆盖到 E
                    // 才能交给出口跟车，两个不同区各保一侧不够。
                    self.charge(partner.passages().len())?;
                    let opposite = partner
                        .passages()
                        .iter()
                        .find(|p| p.conflict_zone() == passage.conflict_zone())
                        .ok_or(error)?;
                    let traffic = self.root.traffic();
                    let mut covered = true;
                    for (p, segment) in [(path, *passage), (other, *opposite)] {
                        let view = traffic.maneuvers().maneuver_path(p).ok_or(error)?;
                        self.charge(view.edges().len())?;
                        self.charge(view.maneuver_gates().len())?;
                        let [_, _, end, outlet] =
                            crate::conflict::passage_stations(p, segment, traffic).ok_or(error)?;
                        let exit = *view.edges().last().ok_or(error)?;
                        let length = traffic.lane_lengths_millimetres()[exit.index()];
                        covered &= end >= outlet
                            && length > traffic.path_design(p).ok_or(error)?.length_mm;
                    }
                    if covered {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    // 按网络编译器 §4.1 使用本路径全部工具通行段范围的交集。
    fn omitted_coverage(&mut self, path: Path) -> Result<PassageCoverage, Error> {
        let conflict = self.root.conflict();
        let streams = conflict
            .maneuver_path_participant_streams(path)
            .ok_or(Error::Path(path))?;
        self.charge(streams.len())?;
        let mut scope: Option<PassageCoverage> = None;
        for &stream in streams {
            let error = Error::Stream(path, stream);
            let view = conflict.participant_stream(stream).ok_or(error)?;
            if view.maneuver_path() != path {
                return Err(error);
            }
            self.charge(view.passages().len())?;
            for passage in view.passages() {
                let c = passage.coverage();
                if c.origin != PassageOrigin::Tool {
                    continue;
                }
                if let Some(current) = &mut scope {
                    current.width_mm = current.width_mm.min(c.width_mm);
                    current.front_mm[0] = current.front_mm[0].max(c.front_mm[0]);
                    current.front_mm[1] = current.front_mm[1].min(c.front_mm[1]);
                    current.rear_mm[0] = current.rear_mm[0].max(c.rear_mm[0]);
                    current.rear_mm[1] = current.rear_mm[1].min(c.rear_mm[1]);
                } else {
                    scope = Some(c);
                }
            }
        }
        let traffic = self.root.traffic();
        let design = traffic.path_design(path).ok_or(Error::Path(path))?;
        let min = traffic.vehicle_minimums();
        let scope = scope.unwrap_or_else(|| design.coverage(min, PassageOrigin::Tool));
        scope
            .covers(min, design)
            .map_err(|detail| Error::Range(path, detail))?;
        Ok(scope)
    }

    fn coverage(&mut self, coverage: PassageCoverage) {
        self.hash.update(coverage.width_mm.to_le_bytes());
        for bound in coverage.front_mm.into_iter().chain(coverage.rear_mm) {
            self.hash.update(bound.to_le_bytes());
        }
    }

    fn contacts(&mut self, path: Path, junction: Junction) -> Result<(), Error> {
        let conflict = self.root.conflict();
        let streams = conflict
            .maneuver_path_participant_streams(path)
            .ok_or(Error::Path(path))?;
        self.charge(streams.len())?;
        for &stream in streams {
            let bad = Error::Stream(path, stream);
            let own = conflict.participant_stream(stream).ok_or(bad)?;
            if own.junction() != junction
                || own.maneuver_path() != path
                || own.passages().is_empty()
            {
                return Err(bad);
            }
            self.charge(own.passages().len())?;
            for &passage in own.passages() {
                let zone = passage.conflict_zone();
                let view = conflict.conflict_zone(zone).ok_or(bad)?;
                self.charge(view.participant_streams().len())?;
                if view.junction() != junction || !view.participant_streams().contains(&stream) {
                    return Err(bad);
                }
                // 包括自己。同一路径的前后车不能只凭一个共同资源断言互斥。
                for &opposite in view.participant_streams() {
                    let err = Error::Coverage(opposite, zone);
                    let other = conflict.participant_stream(opposite).ok_or(err)?;
                    let other_path = self
                        .root
                        .traffic()
                        .maneuvers()
                        .maneuver_path(other.maneuver_path())
                        .ok_or(err)?;
                    if other.junction() != junction
                        || self
                            .root
                            .traffic()
                            .relations()
                            .movement_junction(other_path.movement())
                            != Some(junction)
                    {
                        return Err(err);
                    }
                    self.charge(other.passages().len())?;
                    let mut matches = other
                        .passages()
                        .iter()
                        .filter(|p| p.conflict_zone() == zone);
                    let &partner = matches.next().ok_or(err)?;
                    if matches.next().is_some() {
                        return Err(err);
                    }
                    let contact = self.contacts.next().ok_or(err)?;
                    if contact.zone != zone || contact.streams != [stream, opposite] {
                        return Err(err);
                    }
                    self.hash.update(b"contact");
                    self.hash.update(zone.raw().to_le_bytes());
                    self.hash.update([u8::from(contact.bounds.is_some())]);
                    let same_path = other.maneuver_path() == path;
                    self.side(contact, 0, path, passage, same_path)?;
                    self.side(contact, 1, other.maneuver_path(), partner, false)?;
                }
            }
        }
        Ok(())
    }

    fn side(
        &mut self,
        contact: &Contact,
        side: usize,
        path: Path,
        passage: ConflictPassage,
        leader: bool,
    ) -> Result<(), Error> {
        let traffic = self.root.traffic();
        let coverage = passage.coverage();
        let stream = contact.streams[side];
        let error = Error::Coverage(stream, contact.zone);
        let design = traffic.path_design(path).ok_or(Error::Path(path))?;
        if coverage.origin != PassageOrigin::Tool || coverage != contact.coverage[side] {
            return Err(error);
        }
        coverage
            .covers(traffic.vehicle_minimums(), design)
            .map_err(|detail| Error::Range(path, detail))?;
        self.hash.update(stream.raw().to_le_bytes());
        self.hash.update(path.raw().to_le_bytes());
        self.coverage(coverage);
        let bounds = contact.bounds.map(|b| b[side]);
        if let Some(b) = bounds {
            self.hash.update(b.head_lower_um.to_le_bytes());
            self.hash.update(b.tail_upper_um.to_le_bytes());
        }
        let view = traffic
            .maneuvers()
            .maneuver_path(path)
            .ok_or(Error::Path(path))?;
        self.charge(view.maneuver_gates().len())?;
        self.charge(view.edges().len())?;
        let error = Error::Interval(stream, contact.zone);
        let [gate, start, end, outlet] =
            crate::conflict::passage_stations(path, passage, traffic).ok_or(error)?;
        for mm in [gate, start, end, outlet] {
            self.hash.update(mm.to_le_bytes());
        }
        if let Some(b) = bounds {
            // 全部为保守整数界。车头须严格越门；车尾闭上界处仍可能相切。
            // 同路径前车只能在车尾严格早于 min(C, E) 时依赖预约。
            let microns = |mm: u64| u128::from(mm) * 1000;
            if u128::from(b.head_lower_um) <= microns(gate)
                || u128::from(b.head_lower_um) < microns(start)
                || u128::from(b.tail_upper_um) >= microns(end)
                || (leader && u128::from(b.tail_upper_um) >= microns(outlet))
            {
                return Err(error);
            }
        }
        Ok(())
    }
}
