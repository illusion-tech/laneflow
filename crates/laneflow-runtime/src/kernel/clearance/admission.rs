//! 依据由受信编制工具封装。宿主只交付，不接受“已核对”开关或从流速反推的清空时间。
use std::sync::Arc;

use super::{ClearanceError, progress::Progress, terminal, window};
use crate::kernel::design_vehicle::BodyBinding;
use crate::kernel::policy::WorldPolicyBinding;
use crate::{CommittedNetworkSource, RoadEditingState, VehicleHandle};
use ClearanceError::{Allocation, Policy, Source, Window};
use laneflow_static_contract::{
    BorrowedSteering, EntityKind, GateInterpretation, GateProhibition, ManeuverGateOrdinal as Gate,
    ManeuverPathOrdinal as Path, ParticipantStreamOrdinal as Stream, RightOfWayPolicySetId,
    SignalPhaseOrdinal as Phase, StableId128, VehicleProfileContentDigest, VehicleProfileId,
    VehicleProfileOrdinal,
};
#[cfg(not(test))]
type Geometry = Arc<laneflow_static_network::CheckedBorrowedTurns>;
#[cfg(test)]
use laneflow_static_network::borrowed_turn_fixtures::FixtureProof as Geometry;
use laneflow_static_network::{
    CanonicalNetworkOrigin, PolicyView, ResolvedVehicleProfiles, SharedNetworkRevision,
};

/// 与最终制品和编制来源绑定的借道几何依据。
///
/// 发布资产与可编辑来源均经 [`crate::WorldInstallInput::with_borrowed_network`]
/// 绑定。公开入口不接收时间声明，快照也不补充声明。编制侧的配时算术检查
/// 不证明运行时的最低行驶进度。仅隔离测试可附加声明来验证时间上界。
/// 适用窗口与超时观测见 [`crate::TrafficWorld::verify_clearance_timing`]。
#[derive(Debug)]
pub struct BorrowedTurnEvidence {
    geometry: Geometry,
    geometry_binding: [u8; 32],
    origin: CanonicalNetworkOrigin,
    // 可编辑来源保留可逐模块重放的不可变状态，发布来源保留查找此受信记录的键。
    editable: Option<RoadEditingState>,
    asset_key: Option<Box<str>>,
    policy: RightOfWayPolicySetId,
    step_ms: u64,
    bounds: Box<[Bound]>,
}

// 相等只用于输入来源的值比较。规范状态不包含依据的选取或推导。
impl PartialEq for BorrowedTurnEvidence {
    fn eq(&self, other: &Self) -> bool {
        self.origin == other.origin
            && self.geometry_binding == other.geometry_binding
            && self.editable == other.editable
            && self.asset_key == other.asset_key
            && self.step_ms == other.step_ms
            && self.policy == other.policy
            && self.bounds == other.bounds
    }
}
impl Eq for BorrowedTurnEvidence {}

/// 精确的车型内容也是一个受支持的参数范围。仅断言出口此刻空闲不能覆盖合法后继。
#[derive(Clone, Debug, Eq, PartialEq)]
struct Bound {
    gate: StableId128,
    phase: StableId128,
    profile: VehicleProfileId,
    content: VehicleProfileContentDigest,
    latest_entry_ms: i64,
    clear_ms: u64,
    /// 只有独立窗口单测能省略行驶声明，最终制品重放必须保留完整输入。
    progress: Option<Progress>,
    /// 下游所有前车的闭区间。省略时按整份受检车型集的实际极值核对。
    leader_lengths_mm: Option<[u32; 2]>,
    /// 换用其他方案时，须另证目标规则下已越门的状态。不能沿用从进口起算的上界。
    continuation: Arc<[Continuation]>,
    /// 仅窗口单测使用独立的模拟签发器。实际道路一律按最终拓扑和车型验算。
    #[cfg(test)]
    assumption: Option<Assumption>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Assumption {
    WindowFixture,
    EmptyExit,
}

impl Bound {
    fn prove(
        &self,
        road: Option<terminal::Road>,
        fleet: Option<terminal::Fleet>,
        gate: Gate,
        phase: Phase,
        car: &laneflow_static_network::CheckedVehicleProfile,
    ) -> Result<Option<terminal::Budget>, ClearanceError> {
        let profile = car.id();
        let missing = ClearanceError::Missing {
            gate,
            phase,
            profile,
        };
        #[cfg(test)]
        match self.assumption {
            Some(Assumption::WindowFixture) => return Ok(None),
            Some(Assumption::EmptyExit) => return Err(missing),
            None => {}
        }
        let fleet = fleet
            .and_then(|f| f.covering(self.leader_lengths_mm))
            .ok_or(missing)?;
        let losses = road.ok_or(missing)?.loss_budget(fleet, gate, phase, car)?;
        let p = self.progress.ok_or(missing)?;
        if p.progress_mm != 1 || u64::from(p.lost_steps) < losses.steps() {
            return Err(missing);
        }
        // 接管时即便剩余路程很短，也可能尚在等待最前面的车辆。
        // 未单独推导较短的界时，只认可从头重算仍放得下的时间。
        if self.continuation.iter().any(|row| {
            row.through_mm > u64::from(p.distance_mm) || row.remaining_ms < self.clear_ms
        }) {
            return Err(missing);
        }
        Ok(Some(losses))
    }
}

/// 覆盖至多还需前行此距离的所有合法状态，包括未了的下游腾让义务。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Continuation {
    through_mm: u64,
    remaining_ms: u64,
}

impl crate::WorldInstallInput {
    /// 为当前来源、路权策略和步长配套交付几何。安装、恢复和换根仍按实际世界重验。
    /// 只读取已核对的几何，不附加任何按期清空的声明。
    /// 有适用信号窗口和可进入车型时，[`crate::TrafficWorld::verify_clearance_timing`]
    /// 将报告缺少声明，世界仍可按实际车尾位置释放冲突区。
    ///
    /// # Errors
    /// 来源、资产键、差异基线、文档或路网不对应，或者没有选择路权策略时拒绝。
    pub fn with_borrowed_network(
        mut self,
        network: &laneflow_static_network::borrowed_network::BorrowedNetwork,
    ) -> Result<Self, ClearanceError> {
        if !Arc::ptr_eq(&self.revision, network.revision()) {
            return Err(Source);
        }
        let origin = *self.revision.canonical_origin();
        let (asset_key, editable) = match &self.source {
            CommittedNetworkSource::Published { reference }
                if network.matches_asset(reference.asset_key())
                    && reference.canonical_artifact_digest()
                        == origin.canonical_artifact_digest()
                    && reference.canonical_artifact_byte_length()
                        == origin.canonical_artifact_byte_length()
                    && reference.network_revision() == origin.network_revision() =>
            {
                (Some(reference.asset_key().into()), None)
            }
            CommittedNetworkSource::Editable { state, diff_base }
                if diff_base.corresponds_to(origin)
                    && diff_base.network_revision() == origin.network_revision()
                    && network.matches_documents(
                        state
                            .modules()
                            .iter()
                            .map(|m| (m.source_document_key(), m.source_bytes())),
                    ) =>
            {
                (None, Some(state.clone()))
            }
            _ => return Err(Source),
        };
        let crate::WorldPolicySelection::Pinned(pin) = self.policy_selection else {
            return Err(Policy);
        };
        let geometry = Arc::clone(network.proof());
        #[cfg(test)]
        let geometry = Geometry::from(geometry);
        let evidence = BorrowedTurnEvidence {
            geometry_binding: geometry.binding(),
            geometry,
            origin,
            editable,
            asset_key,
            policy: pin.policy,
            step_ms: self.config.fixed_delta_time_ms(),
            bounds: Box::default(),
        };
        self.source = self.source.with_borrowed_turn_evidence(Arc::new(evidence));
        Ok(self)
    }
}

#[cfg(test)]
impl BorrowedTurnEvidence {
    /// 测试专用签发器。提供的上界只对应本夹具，不从限速或当前空闲状态推导。
    pub(crate) fn fixture(input: &crate::WorldInstallInput, source: &[u8], clear_ms: u64) -> Self {
        Self::fixture_for(input, source, clear_ms, input.revision.borrowed_turns())
    }

    pub(crate) fn fixture_for(
        input: &crate::WorldInstallInput,
        source: &[u8],
        clear_ms: u64,
        turns: &[(Path, BorrowedSteering)],
    ) -> Self {
        let revision = &input.revision;
        let geometry =
            laneflow_static_network::borrowed_turn_fixtures::issue(revision, source, turns)
                .expect("工具通行段与隔离路口应通过共享路网证明重放");
        let mut evidence = Self::for_windows(input, geometry, |_| Some((clear_ms, None)));
        for bound in &mut evidence.bounds {
            bound.assumption = Some(Assumption::WindowFixture);
        }
        evidence
    }

    pub(crate) fn with_geometry(
        input: &crate::WorldInstallInput,
        geometry: Geometry,
        clearance: impl Fn(Gate) -> Option<(u64, Progress)>,
    ) -> Self {
        Self::for_windows(input, geometry, |gate| {
            clearance(gate).map(|(ms, progress)| (ms, Some(progress)))
        })
    }

    fn for_windows(
        input: &crate::WorldInstallInput,
        geometry: Geometry,
        clearance: impl Fn(Gate) -> Option<(u64, Option<Progress>)>,
    ) -> Self {
        let revision = &input.revision;
        let step = input.config.fixed_delta_time_ms();
        let policy = WorldPolicyBinding::install(revision, input.policy_selection, step).unwrap();
        let mut bounds = Vec::new();
        let relations = revision.traffic().relations();
        for raw in 0..revision
            .traffic()
            .entity_counts()
            .count(laneflow_static_contract::EntityKind::ManeuverGate)
        {
            let gate = Gate::from_raw(raw);
            let Some(group) = relations.gate_signal_group(gate) else {
                continue;
            };
            let Some((clear_ms, progress)) = clearance(gate) else {
                continue;
            };
            let through_mm = progress.map_or(u64::MAX, |p| u64::from(p.distance_mm));
            let controller = relations
                .signal_controller(relations.signal_group(group).unwrap().controller())
                .unwrap();
            for (index, &phase) in controller.phases().iter().enumerate() {
                let elapsed = relations.phase_duration_ms(phase).unwrap() - step
                    + controller.offset_ms() % step;
                let Ok(Some(w)) = window::phase_window(revision, group, index, elapsed) else {
                    continue;
                };
                for p in input.profiles.profiles() {
                    bounds.push(Bound {
                        gate: revision.identity().stable_id(gate).unwrap().into_untyped(),
                        phase: revision.identity().stable_id(phase).unwrap().into_untyped(),
                        profile: p.id(),
                        content: p.content_digest(),
                        latest_entry_ms: i64::try_from(step).unwrap() - w.start,
                        clear_ms,
                        progress,
                        leader_lengths_mm: None,
                        continuation: Arc::new([Continuation {
                            through_mm,
                            remaining_ms: clear_ms,
                        }]),
                        assumption: None,
                    });
                }
            }
        }
        let (editable, asset_key) = match &input.source {
            CommittedNetworkSource::Published { reference } => {
                (None, Some(reference.asset_key().into()))
            }
            CommittedNetworkSource::Editable { state, .. } => (Some(state.clone()), None),
        };
        Self {
            geometry_binding: geometry.binding(),
            geometry,
            origin: *revision.canonical_origin(),
            editable,
            asset_key,
            policy: policy.policy(revision).unwrap().id(),
            step_ms: step,
            bounds: bounds.into_boxed_slice(),
        }
    }

    pub(crate) fn omit_ordinary_gate(&mut self, gate: StableId128) {
        self.bounds = self
            .bounds
            .iter()
            .filter(|b| b.gate != gate)
            .cloned()
            .collect();
    }

    pub(crate) fn assume_empty_exit(&mut self) {
        self.bounds[0].assumption = Some(Assumption::EmptyExit);
    }
    pub(crate) fn set_leader_lengths(&mut self, leader_lengths_mm: Option<[u32; 2]>) {
        for bound in &mut self.bounds {
            bound.leader_lengths_mm = leader_lengths_mm;
        }
    }
    pub(crate) fn certify_continuation(&mut self, ranges: &[(u64, u64)]) {
        for bound in &mut self.bounds {
            bound.continuation = ranges
                .iter()
                .map(|&(through_mm, remaining_ms)| Continuation {
                    through_mm,
                    remaining_ms,
                })
                .collect();
        }
    }
    pub(crate) fn change_geometry_binding(&mut self) {
        self.geometry_binding[0] ^= 1;
    }
}

impl BorrowedTurnEvidence {
    fn verify<'a>(
        &'a self,
        revision: &SharedNetworkRevision,
        source: &CommittedNetworkSource,
        margin: impl Fn(Path, BorrowedSteering) -> u32,
    ) -> Result<&'a [(Path, BorrowedSteering)], ClearanceError> {
        let origin = *revision.canonical_origin();
        if origin != self.origin || self.geometry_binding == [0; 32] {
            return Err(Source);
        }
        match source {
            CommittedNetworkSource::Published { reference }
                if self.asset_key.as_deref() == Some(reference.asset_key())
                    && self.editable.is_none()
                    && reference.canonical_artifact_digest()
                        == origin.canonical_artifact_digest()
                    && reference.canonical_artifact_byte_length()
                        == origin.canonical_artifact_byte_length()
                    && reference.network_revision() == origin.network_revision() => {}
            CommittedNetworkSource::Editable { state, diff_base }
                if self.asset_key.is_none()
                    && self.editable.as_ref() == Some(state)
                    && diff_base.corresponds_to(origin) => {}
            _ => return Err(Source),
        }
        let proof = &self.geometry;
        if proof.origin() != origin || proof.binding() != self.geometry_binding {
            return Err(Source);
        }
        proof
            .revalidate_with_speed_margin(revision, margin)
            .map_err(|err| match err {
                laneflow_static_network::BorrowedProofError::Speed(path, edge, bound, limit) => {
                    ClearanceError::Speed {
                        path,
                        edge,
                        bound_mm_s: bound,
                        limit_mm_s: limit,
                    }
                }
                _ => Source,
            })?;
        Ok(proof.turns())
    }
}

#[derive(Default, PartialEq)]
pub(crate) struct TurnBinding {
    pub(super) paths: Vec<(Path, BorrowedSteering)>,
    /// 从路口的通行段推导，不由配时依据指定。
    pub(crate) gates: Vec<Gate>,
}

/// 临时结果只属于一次专项验证，不保存在世界绑定中。
pub(super) struct TimingAudit {
    limits: Vec<AcceptedLimit>,
}

#[derive(PartialEq)]
struct AcceptedLimit {
    gate: Gate,
    phase: StableId128,
    profile: VehicleProfileOrdinal,
    clear_ms: u64,
    continuation: Arc<[Continuation]>,
    terminal: Option<terminal::Budget>,
}

impl TurnBinding {
    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        (self.paths.capacity() * size_of::<(Path, BorrowedSteering)>()
            + self.gates.capacity() * size_of::<Gate>()) as u64
    }

    pub(crate) fn same_paths(&self, other: &Self) -> bool {
        self.paths == other.paths && self.gates == other.gates
    }

    /// 禁止越门的车仍能沿进口驶近。只有静态车体绑定明确排除的车型才可跳过。
    pub(in crate::kernel) fn speed_margin_mm_s(
        revision: &SharedNetworkRevision,
        profiles: &ResolvedVehicleProfiles,
        step_ms: u64,
        path: Path,
        steering: BorrowedSteering,
    ) -> u32 {
        let mut rate = 0.0_f32;
        for vehicle in profiles.vehicles() {
            let eligible = BodyBinding::new(revision, vehicle)
                .and_then(|body| body.allows_path(path, vehicle, Some(steering)));
            if !matches!(eligible, Ok(false)) {
                rate = rate.max(vehicle.emergency_decel()).max(vehicle.max_accel());
            }
        }
        // m/s² × ms = mm/s。车型值由 LFPS 核对，放宽到 f64 再乘受限的整数步长。
        (f64::from(rate) * step_ms as f64).ceil() as u32
    }

    pub(crate) fn bind(
        revision: &SharedNetworkRevision,
        source: &CommittedNetworkSource,
        profiles: &ResolvedVehicleProfiles,
        binding: &WorldPolicyBinding,
        step_ms: u64,
    ) -> Result<Self, ClearanceError> {
        let evidence = BorrowedTurnEvidence::from_source(source);
        // 先从不可变路网确定义务。宿主漏交依据不能把带标记的路口降为普通路口。
        let expected = revision.borrowed_turns();
        let evidence = match (expected.is_empty(), evidence) {
            (true, None) => return Ok(Self::default()),
            (false, Some(proof)) => proof,
            _ => return Err(Source),
        };
        let policy = binding.policy(revision).ok_or(Policy)?;
        if evidence.step_ms != step_ms
            || step_ms == 0
            || policy.id() != evidence.policy
            || evidence.geometry.turns() != expected
        {
            return Err(Source);
        }
        let paths = evidence.verify(revision, source, |path, steering| {
            Self::speed_margin_mm_s(revision, profiles, step_ms, path, steering)
        })?;
        let mut result = Self::default();
        result
            .paths
            .try_reserve_exact(paths.len())
            .map_err(|_| Allocation)?;
        // 绑定和逐项规范校验都以路网声明为准，浮点数值相等不能掩盖声明中的负零。
        result.paths.extend_from_slice(expected);
        result.resolve_gates(revision, policy)?;
        result.visit_windows(revision, profiles, policy, step_ms, |_, _, _, _| Ok(()))?;
        Ok(result)
    }

    pub(super) fn steering(&self, path: Path) -> Option<BorrowedSteering> {
        // 已重放的证明与声明逐项相同，路径序号严格递增。
        self.paths
            .binary_search_by_key(&path, |&(id, _)| id)
            .ok()
            .map(|index| self.paths[index].1)
    }

    fn borrowed(&self, path: Path) -> bool {
        self.steering(path).is_some()
    }

    fn resolve_gates(
        &mut self,
        revision: &SharedNetworkRevision,
        policy: PolicyView<'_>,
    ) -> Result<(), ClearanceError> {
        let relations = revision.traffic().relations();
        let network = revision.conflict();
        let mut junctions = Vec::new();
        junctions
            .try_reserve(self.paths.len())
            .map_err(|_| Allocation)?;
        for &(path, steering) in &self.paths {
            steering.validate().map_err(|_| Source)?;
            let view = revision
                .traffic()
                .maneuvers()
                .maneuver_path(path)
                .ok_or(Source)?;
            let junction = relations.movement_junction(view.movement()).ok_or(Source)?;
            if !junctions.contains(&junction) {
                junctions.push(junction);
            }
            // 不保护通行段的门也须逐类核对解释，但不为它构造预约。
            for &gate in view.maneuver_gates() {
                for row in policy.gate_classes(gate) {
                    if !matches!(
                        (relations.gate_signal_group(gate), row.interpretation()),
                        (None, GateInterpretation::Uncontrolled)
                            | (
                                Some(_),
                                GateInterpretation::PermissiveGroup
                                    | GateInterpretation::DirectionalRightPermissive
                            )
                    ) {
                        return Err(Policy);
                    }
                }
            }
        }
        let mut priorities = Vec::new();
        for junction in junctions {
            let mut borrowed_priority = None;
            let streams = network
                .junction_participant_streams(junction)
                .ok_or(Policy)?;
            // 仲裁按同一门覆盖的全部通行段取最低优先级。每个可进入类别都必须
            // 严格高于借道，因此再对类别取小。其他门的通行段不影响本门。
            priorities.clear();
            for &stream in streams {
                let view = network.participant_stream(stream).ok_or(Policy)?;
                if self.borrowed(view.maneuver_path()) {
                    continue;
                }
                if let Some(minimum) = policy
                    .stream_classes(stream)
                    .iter()
                    .map(|r| r.priority())
                    .min()
                {
                    priorities
                        .try_reserve(view.passages().len())
                        .map_err(|_| Allocation)?;
                    priorities.extend(
                        view.passages()
                            .iter()
                            .map(|p| (p.admission_gate(), minimum)),
                    );
                }
            }
            priorities.sort_unstable();
            priorities.dedup_by_key(|entry| entry.0);
            for &stream in streams {
                let view = network.participant_stream(stream).ok_or(Policy)?;
                let borrowed = self.borrowed(view.maneuver_path());
                if borrowed {
                    for row in policy.stream_classes(stream) {
                        if *borrowed_priority.get_or_insert(row.priority()) != row.priority() {
                            return Err(Policy);
                        }
                        let mut yields = false;
                        for local in 0..view.passages().len() {
                            let (_, targets) = policy
                                .yield_targets(
                                    stream,
                                    row.class(),
                                    u32::try_from(local).map_err(|_| Policy)?,
                                )
                                .ok_or(Policy)?;
                            yields |= !targets.is_empty();
                        }
                        if yields != row.gap_profile_index().is_some() {
                            return Err(Policy);
                        }
                    }
                }
                for (local, passage) in view.passages().iter().enumerate() {
                    let gate = passage.admission_gate();
                    if relations.maneuver_gate(gate).ok_or(Policy)?.path() != view.maneuver_path() {
                        return Err(Policy);
                    }
                    // 解析表按全部路网类别及路径、边准入生成，不依赖当前 LFPS 中有哪些车型。
                    if !policy
                        .stream_classes(stream)
                        .iter()
                        .map(|s| s.class())
                        .eq(policy.gate_classes(gate).iter().map(|g| g.class()))
                    {
                        return Err(Policy);
                    }
                    if borrowed {
                        self.check_priority(
                            revision,
                            policy,
                            &priorities,
                            stream,
                            u32::try_from(local).map_err(|_| Policy)?,
                        )?;
                    }
                    if relations.gate_signal_group(gate).is_some() && !self.gates.contains(&gate) {
                        self.gates.try_reserve(1).map_err(|_| Allocation)?;
                        self.gates.push(gate);
                    }
                }
            }
        }
        self.gates.sort_unstable();
        self.check_gap_profiles(revision, policy)
    }

    /// 专用间隙按选中策略中的档案身份区分。另一个冲突区或路口也不能借用。
    fn check_gap_profiles(
        &self,
        revision: &SharedNetworkRevision,
        policy: PolicyView<'_>,
    ) -> Result<(), ClearanceError> {
        let mut users = Vec::new();
        let count = policy.gap_profiles().len();
        users.try_reserve_exact(count).map_err(|_| Allocation)?;
        users.resize(count, None);
        for raw in 0..revision
            .traffic()
            .entity_counts()
            .count(EntityKind::ParticipantStream)
        {
            let stream = Stream::from_raw(raw);
            let path = revision
                .conflict()
                .participant_stream(stream)
                .ok_or(Policy)?
                .maneuver_path();
            let borrowed = self.borrowed(path);
            for index in policy
                .stream_classes(stream)
                .iter()
                .filter_map(|row| row.gap_profile_index())
            {
                let user = users.get_mut(index as usize).ok_or(Policy)?;
                if *user.get_or_insert(borrowed) != borrowed {
                    return Err(Policy);
                }
            }
        }
        Ok(())
    }

    fn check_priority(
        &self,
        revision: &SharedNetworkRevision,
        policy: PolicyView<'_>,
        priorities: &[(Gate, i32)],
        stream: Stream,
        local: u32,
    ) -> Result<(), ClearanceError> {
        let network = revision.conflict();
        let passage = network
            .participant_stream(stream)
            .ok_or(Policy)?
            .passages()
            .get(local as usize)
            .ok_or(Policy)?;
        let zone = passage.conflict_zone();
        for row in policy.stream_classes(stream) {
            let (actual, targets) = policy
                .yield_targets(stream, row.class(), local)
                .ok_or(Policy)?;
            if actual != zone || (!targets.is_empty() && row.gap_profile_index().is_none()) {
                return Err(Policy);
            }
            for &other in network
                .conflict_zone(zone)
                .ok_or(Policy)?
                .participant_streams()
            {
                if other == stream {
                    continue;
                }
                let opposite = network.participant_stream(other).ok_or(Policy)?;
                let borrowed = self.borrowed(opposite.maneuver_path());
                for (position, other_passage) in opposite.passages().iter().enumerate() {
                    if other_passage.conflict_zone() != zone {
                        continue;
                    }
                    let position = u32::try_from(position).map_err(|_| Policy)?;
                    let yields = targets
                        .iter()
                        .any(|t| t.stream() == other && t.passage_local_index() == position);
                    if !borrowed && !policy.stream_classes(other).is_empty() {
                        let gate = other_passage.admission_gate();
                        let index = priorities
                            .binary_search_by_key(&gate, |entry| entry.0)
                            .map_err(|_| Policy)?;
                        if !yields || priorities[index].1 <= row.priority() {
                            return Err(Policy);
                        }
                    }
                    for peer in policy.stream_classes(other) {
                        let (_, back) = policy
                            .yield_targets(other, peer.class(), position)
                            .ok_or(Policy)?;
                        if back
                            .iter()
                            .any(|t| t.stream() == stream && t.passage_local_index() == local)
                            || (borrowed && (yields || peer.priority() != row.priority()))
                        {
                            return Err(Policy);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn visit_windows(
        &self,
        revision: &SharedNetworkRevision,
        profiles: &ResolvedVehicleProfiles,
        policy: PolicyView<'_>,
        step: u64,
        mut visit: impl FnMut(
            Gate,
            Phase,
            window::RelativeWindow,
            &[VehicleProfileOrdinal],
        ) -> Result<(), ClearanceError>,
    ) -> Result<(), ClearanceError> {
        let relations = revision.traffic().relations();
        let mut entrants = Vec::new();
        for &gate in &self.gates {
            let path = relations.maneuver_gate(gate).ok_or(Policy)?.path();
            let proof = self.steering(path);
            entrants.clear();
            for (i, vehicle) in profiles.vehicles().enumerate() {
                let Some(row) = policy.gate(gate, profiles.classes()[i]) else {
                    continue;
                };
                if row.prohibition() == GateProhibition::Always
                    || !BodyBinding::new(revision, vehicle)?.allows_path(path, vehicle, proof)?
                {
                    continue;
                }
                entrants.try_reserve(1).map_err(|_| Allocation)?;
                entrants.push(VehicleProfileOrdinal::from_raw(
                    u32::try_from(i).map_err(|_| Source)?,
                ));
            }
            // 先确定能越门的车型，避免为永久禁行的门构造不存在的黄灯窗口。
            if entrants.is_empty() {
                continue;
            }
            let group = relations.gate_signal_group(gate).ok_or(Policy)?;
            let controller = relations
                .signal_controller(relations.signal_group(group).ok_or(Policy)?.controller())
                .ok_or(Policy)?;
            for (index, &phase) in controller.phases().iter().enumerate() {
                // 安装已核对所有相位时长都是步长的倍数。最后一个授权拍的拍末可能在下一相位。
                let invalid = ClearanceError::PhaseWindow { gate, phase };
                let duration = relations.phase_duration_ms(phase).ok_or(invalid)?;
                let first = controller.offset_ms() % step;
                let elapsed = duration
                    .checked_sub(step)
                    .and_then(|v| v.checked_add(first))
                    .ok_or(invalid)?;
                let window_at = |elapsed| {
                    window::phase_window(revision, group, index, elapsed).map_err(|_| invalid)
                };
                // 早期绿灯的正偏移最大，最晚授权的预算最紧，两个端点都须可编码。
                if first != elapsed {
                    window_at(first)?;
                }
                let Some(span) = window_at(elapsed)? else {
                    continue;
                };
                visit(gate, phase, span, &entrants)?;
            }
        }
        Ok(())
    }
}

impl BorrowedTurnEvidence {
    fn from_source(source: &CommittedNetworkSource) -> Option<&Self> {
        match source {
            CommittedNetworkSource::Published { reference } => reference.turn_evidence.as_deref(),
            CommittedNetworkSource::Editable { diff_base, .. } => {
                diff_base.turn_evidence.as_deref()
            }
        }
    }
}

impl TimingAudit {
    pub(super) fn check(
        binding: &crate::kernel::state::WorldBindingState,
    ) -> Result<Self, ClearanceError> {
        let mut audit = Self { limits: Vec::new() };
        if binding.turns.gates.is_empty() {
            return Ok(audit);
        }
        let evidence = BorrowedTurnEvidence::from_source(&binding.source).ok_or(Source)?;
        let revision = &binding.revision;
        let profiles = &binding.profiles;
        let policy = binding.policy_binding.policy(revision).ok_or(Policy)?;
        let step = binding.config.fixed_delta_time_ms();
        // 出口前车可以从本门以外放入。不能按本门的准入类别过滤。
        let fleet = terminal::Fleet::read(profiles, step);
        let facilities = super::isolation::Facilities::read(revision)?;
        let mut previous = None;
        let mut terminal = None;
        // 优先给出能实测反驳的进度、预算诊断。另一门缺少充分条件不得掩盖它。
        let mut unproved = None;
        binding.turns.visit_windows(
            revision,
            profiles,
            policy,
            step,
            |gate, phase, span, entrants| {
                if previous != Some(gate) {
                    terminal =
                        fleet.and_then(|f| terminal::Road::read(revision, gate, &facilities, f));
                    previous = Some(gate);
                }
                let gate_id = revision
                    .identity()
                    .stable_id(gate)
                    .ok_or(Source)?
                    .into_untyped();
                let phase_id = revision
                    .identity()
                    .stable_id(phase)
                    .ok_or(Source)?
                    .into_untyped();
                for &ordinal in entrants {
                    let vehicle = profiles.profile_set().get(ordinal).ok_or(Source)?;
                    let profile = vehicle.id();
                    let mut applicable = evidence.bounds.iter().filter(|b| {
                        b.gate == gate_id
                            && b.phase == phase_id
                            && b.profile == profile
                            && b.content == vehicle.content_digest()
                    });
                    let missing = ClearanceError::Missing {
                        gate,
                        phase,
                        profile,
                    };
                    let b = applicable.next().ok_or(missing)?;
                    if applicable.next().is_some()
                        || b.clear_ms == 0
                        || b.continuation
                            .iter()
                            .any(|c| c.through_mm == 0 || c.remaining_ms == 0)
                        || b.continuation.windows(2).any(|pair| {
                            pair[0].through_mm >= pair[1].through_mm
                                || pair[0].remaining_ms > pair[1].remaining_ms
                        })
                        || i128::from(b.latest_entry_ms) < i128::from(step) - i128::from(span.start)
                    {
                        return Err(missing);
                    }
                    if let Some(p) = b.progress {
                        p.check(revision, gate, phase, vehicle, step, b.clear_ms)?;
                    }
                    let shortfall = i128::from(b.latest_entry_ms)
                        + i128::from(b.clear_ms)
                        + i128::from(span.start)
                        - i128::from(span.deadline);
                    if shortfall > 0 {
                        return Err(ClearanceError::Budget {
                            gate,
                            phase,
                            profile,
                            shortfall_ms: u64::try_from(shortfall).map_err(|_| Window)?,
                        });
                    }
                    let budget = match b.prove(terminal, fleet, gate, phase, vehicle) {
                        Ok(value) => value,
                        Err(err) => {
                            unproved.get_or_insert(err);
                            continue;
                        }
                    };
                    audit.limits.try_reserve(1).map_err(|_| Allocation)?;
                    audit.limits.push(AcceptedLimit {
                        gate,
                        phase: phase_id,
                        profile: ordinal,
                        clear_ms: b.clear_ms,
                        continuation: Arc::clone(&b.continuation),
                        terminal: budget,
                    });
                }
                Ok(())
            },
        )?;
        unproved.map_or(Ok(audit), Err)
    }

    /// 返回上界对应的最迟清空时刻。推导过程不参与逐拍放行或窗口的记录。
    pub(super) fn latest_clearance(
        &self,
        owner: VehicleHandle,
        gate: Gate,
        phase: StableId128,
        profile: VehicleProfileOrdinal,
        world: &crate::kernel::state::WorldState,
        state: super::ContinuationState,
    ) -> Result<u64, ClearanceError> {
        let limit = self
            .limits
            .iter()
            .find(|r| r.gate == gate && r.phase == phase && r.profile == profile)
            .ok_or(Window)?;
        let now = world.committed.time_ms;
        let remaining = match limit.terminal {
            Some(budget) => budget.remaining_ms(world, owner)?,
            None => None,
        };
        let super::ContinuationState {
            remaining_mm,
            original_crossing_ms,
        } = state;
        // 只查能覆盖当前车尾的最紧一档。不能按限速外推，也不能从新上界扣减旧方案耗时。
        let ranges = &limit.continuation;
        let first = ranges.partition_point(|c| c.through_mm < remaining_mm);
        let bound = ranges.get(first).ok_or(ClearanceError::Deadline(owner))?;
        // 长出口已另证当前全部义务的逐拍上界，迁移时可以用它收紧全程估计。
        let budget = remaining.map_or(bound.remaining_ms, |n| n.min(bound.remaining_ms));
        now.checked_add(budget)
            .filter(|&end| {
                original_crossing_ms.is_none_or(|crossing| {
                    crossing
                        .checked_add(limit.clear_ms)
                        .is_some_and(|original| end <= original)
                })
            })
            .ok_or(ClearanceError::Deadline(owner))
    }
}
