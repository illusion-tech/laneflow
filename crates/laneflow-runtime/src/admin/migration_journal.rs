//! 迁移增量日志（#302 切换合同 §5；#513 C-1 部分）：已提交变更流的有界物化。
//!
//! 日志在切换事务 Prepare 边界原子开启：arena 按字节上界一次预留，此后
//! 旧世界每次提交把已提交变更写进预留空间——日志开启期间稳态 tick 不因准备新增
//! 分配（切换合同 §9 在线准备干扰口径）。溢出是粘性失败：置位后丢弃后续
//! 记录，旧世界步进不受影响；事务在下个边界观察到溢出即放弃候选，整个
//! 日志随之废弃（不截断、不丢弃尾记录后续写、不降级为全量重放）。
//!
//! 编码是本进程内的小端字节流，不是持久制品。记录用槽位下标 + generation
//! （即句柄）作耐久键：日志只在同一进程、同一槽位布局的旧世界与候选之间
//! 搬运（候选由 Prepare 时的结构克隆构造），不存在跨进程重解释；generation
//! 消解窗口期内槽位回收的歧义。覆盖区间为半开区间 [基线游标, 静默点提交
//! 游标)：命令记录携带自身提交游标，静默边界上最终游标由事务在同一原子
//! 边界取样，不存在既不在基线也不在日志、也不由最终游标定归属的提交。

use laneflow_static_contract::{
    LaneEdgeOrdinal, ManeuverGateOrdinal, ManeuverPathOrdinal, WaitingZoneOrdinal,
};
use thiserror::Error;

use crate::kernel::clearance::{ClearanceWindow, ClearanceWindows};
use crate::kernel::conflict::{ClearingDuty, RelativeDownstreamEnd};
use crate::kernel::tables::CompiledRoute;
use crate::{
    ManeuverTraversalPhase, ParkingBinding, ParkingTarget, RouteHandle, VehicleHandle,
    VehicleState, VehicleStatus,
};

/// 迁移增量日志字节上界的文档化默认值（切换合同 §5：默认值由容量合同登记）。
///
/// 当前取 8 MiB：按 37 字节 TICK 头、每个发生变化的活跃车辆 78 字节条目，
/// 以及发生变化的 WaitingZone/Conflict authority 增量估算；千车量级世界约可覆盖
/// 百 tick 左右的在线追赶窗口。更大的世界按比例缩小可追窗口，超界由事务
/// 失败关闭放弃、宿主显式改用维护暂停模式重试。初值随C 部分 证据登记
/// （合同 §9「迁移增量日志」行）。
pub const DEFAULT_MIGRATION_DELTA_JOURNAL_BYTES: u64 = 8 * 1024 * 1024;

/// 已开启迁移增量日志的宿主可观测统计快照（#513 C 部分：追赶滞后与
/// 后台资源预算的观测面）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MigrationJournalStats {
    /// 字节上界（arena 预留量）。
    pub byte_bound: u64,
    /// 已写入字节数。
    pub written_bytes: u64,
    /// 成功写入的记录数。
    pub record_count: u64,
    /// 是否已溢出（粘性）。
    pub overflowed: bool,
    /// 开启后首条 TICK 记录的 tick 序号。
    pub first_tick: Option<u64>,
    /// 最近一条 TICK 记录的 tick 序号。
    pub last_tick: Option<u64>,
    /// 覆盖区间下界的基线命令游标。
    pub baseline_command_cursor: u64,
}

/// 日志开启失败（切换合同 §8 按「候选构造失败」处置：丢弃候选，旧世界无感知）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub(crate) enum MigrationJournalError {
    /// arena 预留失败（含上界超出本机 `usize` 可寻址范围）。
    #[error("迁移增量日志 arena 预留失败（{requested} 字节）")]
    ArenaReserveFailed {
        /// 请求预留的字节数。
        requested: u64,
    },
    /// 已有开启的日志（在途唯一：每世界至多一个在途切换事务）。
    #[error("迁移增量日志已开启")]
    AlreadyArmed,
}

// 记录种类标签。封闭集合；未知标签是编码器/解码器漂移，按内部不变量处置。
const TAG_TICK: u8 = 1;
const TAG_ROUTE_REGISTERED: u8 = 2;
const TAG_ROUTE_REMOVED: u8 = 3;
const TAG_VEHICLE_SPAWNED: u8 = 4;
const TAG_VEHICLE_REPLACED: u8 = 5;
const TAG_VEHICLE_PARKING_UPDATED: u8 = 6;
const TAG_VEHICLE_PARKING_SPAWNED: u8 = 7;
const TAG_VEHICLE_DESPAWNED: u8 = 8;
const TAG_ROUTE_REGISTERED_WITH_HANDOFFS: u8 = 9;
const HANDOFF_WINDOW_BYTES: usize = 4 + 1 + 4 + 4 + 8 + 8;

// 状态封闭 u8 编码（与快照摘要 §6 的车辆记录一致）。
const STATUS_ACTIVE: u8 = 1;
const STATUS_PARKED: u8 = 2;
const STATUS_COMPLETED: u8 = 3;

// TICK 记录头：tag + tick/time + vehicle/waiting/conflict 三类增量计数。
const TICK_HEADER_BYTES: usize = 1 + 8 + 8 + 4 + 4 + 4 + 4 + 4;
const WAITING_ZONE_DELTA_BYTES: usize = 4 + 8;
/// journal 内单个 Conflict occurrence 定位值的固定字节宽度。
pub(crate) const CONFLICT_OCCURRENCE_JOURNAL_BYTES: usize = 9 * 4;
/// 单条 Conflict eligibility 增量的固定字节宽度。
pub(crate) const CONFLICT_ELIGIBILITY_DELTA_BYTES: usize =
    4 + 4 + 1 + CONFLICT_OCCURRENCE_JOURNAL_BYTES + 8;
/// 单条 Conflict authority 增量记录头的固定字节宽度。
pub(crate) const CONFLICT_AUTHORITY_HEADER_BYTES: usize = 4 + 4 + 1 + 8 + 4 + 4 + 4 + 4;
/// 已有存在标志扩为 0 无预约，1 普通，2 原窗口，3 原窗口及最紧窗口。
const WINDOW_BYTES: usize = 32 + 3 * 16 + 3 * 8;

fn window_bytes(tag: u8) -> usize {
    usize::from(tag.saturating_sub(1)) * WINDOW_BYTES
}

fn encode_window(bytes: &mut Vec<u8>, record: ClearanceWindow) {
    bytes.extend_from_slice(record.revision.as_digest().as_bytes());
    for id in [record.controller, record.group, record.phase] {
        bytes.extend_from_slice(id.as_bytes());
    }
    bytes.extend_from_slice(&record.yellow_start_ms.to_le_bytes());
    bytes.extend_from_slice(&record.yellow_end_ms.to_le_bytes());
    put_u64(bytes, record.deadline_ms);
}

/// 日志由本进程单写者构造，定长段边界与同一条增量的其他字段共用预检。
fn decode_window(bytes: &[u8]) -> ClearanceWindow {
    use laneflow_static_contract::{NetworkRevisionId, Sha256Digest, StableId128};
    let id = |at: usize| StableId128::from_bytes(bytes[at..at + 16].try_into().expect("window id"));
    ClearanceWindow {
        revision: NetworkRevisionId::from_digest(Sha256Digest::from_bytes(
            bytes[..32].try_into().expect("revision"),
        )),
        controller: id(32),
        group: id(48),
        phase: id(64),
        yellow_start_ms: i64::from_le_bytes(bytes[80..88].try_into().expect("yellow start")),
        yellow_end_ms: i64::from_le_bytes(bytes[88..96].try_into().expect("yellow end")),
        deadline_ms: read_u64(bytes, 96),
    }
}
/// 记录头中腾让义务项数的偏移。
const CONFLICT_AUTHORITY_DUTY_COUNT_AT: usize = CONFLICT_AUTHORITY_HEADER_BYTES - 4;
/// 单项腾让义务的固定字节宽度：车辆句柄和它自己路线上的所需位置。
const CLEARING_DUTY_BYTES: usize = 4 * 4;
/// 单个 Conflict authority 单元增量的固定字节宽度。
pub(crate) const CONFLICT_AUTHORITY_CELL_BYTES: usize = CONFLICT_OCCURRENCE_JOURNAL_BYTES + 1;
/// 单条 Conflict lag 增量的固定字节宽度。
pub(crate) const CONFLICT_LAG_DELTA_BYTES: usize = 4 + 4 + 4 + 1 + 8;

/// journal 内的 source-route exact Conflict occurrence；消费侧经 LFSD 重绑静态地址，
/// 再以 route-local entry/clearance 位置解析目标 occurrence。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictOccurrenceJournalLocator {
    pub(crate) route: RouteHandle,
    pub(crate) stream: u32,
    pub(crate) zone: u32,
    pub(crate) passage_local_index: u32,
    pub(crate) entry_route_edge_index: u32,
    pub(crate) entry_progress_mm: u32,
    pub(crate) clearance_route_edge_index: u32,
    pub(crate) clearance_progress_mm: u32,
}

/// 单条 Conflict eligibility 增量：owner 车辆及其最新资格值（occurrence
/// 定位值与首次获得刻度）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictEligibilityJournalDelta {
    pub(crate) owner: VehicleHandle,
    pub(crate) value: Option<(ConflictOccurrenceJournalLocator, u64)>,
}

/// 单条 Conflict authority 增量：owner 车辆、正本获得刻度及变长单元字节段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictAuthorityJournalDelta<'a> {
    pub(crate) owner: VehicleHandle,
    pub(crate) windows: Option<ClearanceWindows>,
    pub(crate) acquired_tick: Option<u64>,
    pub(crate) downstream_end: Option<RelativeDownstreamEnd>,
    pub(crate) cells: &'a [u8],
    /// 以这份预约为受益者、尚未按本拍位置结算的腾让义务，见 [`clearing_duty_delta_stream`]。
    pub(crate) duties: &'a [u8],
}

/// 单个 Conflict authority 单元增量：occurrence 定位值及其阶段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictAuthorityCellJournalDelta {
    pub(crate) locator: ConflictOccurrenceJournalLocator,
    pub(crate) stage: u8,
}

/// 单条 Conflict lag 增量：冲突通行段地址及其滞后基准。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictLagJournalDelta {
    pub(crate) address: crate::ConflictPassageAddress,
    pub(crate) reference: crate::ConflictLagReference,
}

impl ConflictOccurrenceJournalLocator {
    fn encode(self, out: &mut Vec<u8>) {
        put_u32(out, self.route.index());
        put_u32(out, self.route.generation());
        put_u32(out, self.stream);
        put_u32(out, self.zone);
        put_u32(out, self.passage_local_index);
        put_u32(out, self.entry_route_edge_index);
        put_u32(out, self.entry_progress_mm);
        put_u32(out, self.clearance_route_edge_index);
        put_u32(out, self.clearance_progress_mm);
    }

    /// 从固定宽度小端字节解码 occurrence 定位值。
    pub(crate) fn decode(bytes: &[u8]) -> Self {
        Self {
            route: RouteHandle::new(read_u32(bytes, 0), read_u32(bytes, 4)),
            stream: read_u32(bytes, 8),
            zone: read_u32(bytes, 12),
            passage_local_index: read_u32(bytes, 16),
            entry_route_edge_index: read_u32(bytes, 20),
            entry_progress_mm: read_u32(bytes, 24),
            clearance_route_edge_index: read_u32(bytes, 28),
            clearance_progress_mm: read_u32(bytes, 32),
        }
    }
}

/// 单条车辆增量：tick 条目与生成/替换记录共用，固定 78 字节小端布局
/// （见 [`VEHICLE_DELTA_BYTES`]）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct VehicleDelta {
    /// 车辆槽位下标（句柄 index）。
    pub(crate) slot: u32,
    /// 车辆槽位 generation（句柄 generation）。
    pub(crate) generation: u32,
    /// profile 序数（base 侧原始值；消费方经 LFSD 映射重绑）。
    pub(crate) profile: u32,
    /// 参与者类别序数（base 侧原始值）。
    pub(crate) class: u32,
    /// 绑定路线槽位下标。
    pub(crate) route_index: u32,
    /// 绑定路线 generation。
    pub(crate) route_generation: u32,
    /// 路线序列下标。
    pub(crate) route_edge_index: u32,
    /// 当前边进度（毫米）。
    pub(crate) progress_mm: u32,
    /// 未凑满 1 mm 的微米余数。
    pub(crate) carry_um: u16,
    /// 已提交速度（毫米每秒）。
    pub(crate) speed_mm_s: u32,
    /// 车身长度（毫米）。
    pub(crate) length_mm: u32,
    /// 生命周期状态。
    pub(crate) status: VehicleStatus,
    pub(crate) traversal_present: bool,
    /// maneuver 在动态路线中的 exact entry edge occurrence；跨修订时与 stable path
    /// 共同定位目标 maneuver，不依赖可能已越过 exit 的车辆前端 cursor。
    pub(crate) maneuver_entry_route_edge_index: u32,
    pub(crate) maneuver_path: u32,
    pub(crate) traversal_phase: u8,
    pub(crate) phase_gate: u32,
    pub(crate) membership_present: bool,
    pub(crate) waiting_zone: u32,
    pub(crate) entry_gate: u32,
    pub(crate) release_gate: u32,
    pub(crate) admission_sequence: u64,
}

#[cfg(test)]
std::thread_local! {
    static VEHICLE_DELTA_MATERIALIZATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: VEHICLE_DELTA_MATERIALIZATIONS);

impl VehicleDelta {
    /// 从已提交状态提取迁移增量。遍历或等待成员无法解析到实际出现和 Gate 时失败。
    pub(crate) fn from_state(
        state: &VehicleState,
        compiled: Option<&CompiledRoute>,
    ) -> Option<Self> {
        #[cfg(test)]
        VEHICLE_DELTA_MATERIALIZATIONS.with(|count| count.set(count.get() + 1));
        let authority = if let Some(traversal) = state.maneuver_traversal {
            let compiled = compiled?;
            let maneuver = compiled
                .maneuvers
                .get(traversal.maneuver_occurrence_index as usize)?;
            let (traversal_phase, phase_hop) = match traversal.phase {
                ManeuverTraversalPhase::PreGate { next_gate_hop } => (1, next_gate_hop),
                ManeuverTraversalPhase::Committed {
                    last_crossed_gate_hop,
                } => (2, last_crossed_gate_hop),
                ManeuverTraversalPhase::Waiting { release_gate_hop } => (3, release_gate_hop),
                ManeuverTraversalPhase::Clearing { admission_gate_hop } => (4, admission_gate_hop),
            };
            let phase_gate = compiled
                .hop_gate
                .get(phase_hop as usize)
                .copied()
                .flatten()?;
            Some((
                maneuver.entry_route_edge_index,
                maneuver.path,
                traversal_phase,
                phase_gate,
            ))
        } else {
            None
        };
        let membership = if let Some(membership) = state.waiting_membership {
            let traversal = state.maneuver_traversal?;
            let compiled = compiled?;
            let occurrence = compiled.waiting.iter().find(|occurrence| {
                occurrence.maneuver_index == traversal.maneuver_occurrence_index
                    && occurrence.zone == membership.waiting_zone
                    && occurrence.release_hop == membership.release_hop
            })?;
            let entry_gate = compiled
                .hop_gate
                .get(occurrence.entry_hop as usize)
                .copied()
                .flatten()?;
            let release_gate = compiled
                .hop_gate
                .get(occurrence.release_hop as usize)
                .copied()
                .flatten()?;
            Some((membership, entry_gate, release_gate))
        } else {
            None
        };
        Some(Self {
            slot: state.handle().index(),
            generation: state.handle().generation(),
            profile: state.profile().raw(),
            class: state.class().raw(),
            route_index: state.route().index(),
            route_generation: state.route().generation(),
            route_edge_index: state.route_edge_index(),
            progress_mm: state.progress_mm(),
            carry_um: state.carry_um(),
            speed_mm_s: state.speed_mm_s(),
            length_mm: state.length_mm(),
            status: state.status(),
            traversal_present: authority.is_some(),
            maneuver_entry_route_edge_index: authority.map_or(0, |value| value.0),
            maneuver_path: authority.map_or(0, |value| value.1.raw()),
            traversal_phase: authority.map_or(0, |value| value.2),
            phase_gate: authority.map_or(0, |value| value.3.raw()),
            membership_present: membership.is_some(),
            waiting_zone: membership.map_or(0, |value| value.0.waiting_zone.raw()),
            entry_gate: membership.map_or(0, |value| value.1.raw()),
            release_gate: membership.map_or(0, |value| value.2.raw()),
            admission_sequence: membership.map_or(0, |value| value.0.admission_sequence),
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        put_u32(out, self.slot);
        put_u32(out, self.generation);
        put_u32(out, self.profile);
        put_u32(out, self.class);
        put_u32(out, self.route_index);
        put_u32(out, self.route_generation);
        put_u32(out, self.route_edge_index);
        put_u32(out, self.progress_mm);
        put_u16(out, self.carry_um);
        put_u32(out, self.speed_mm_s);
        put_u32(out, self.length_mm);
        put_u8(out, status_to_raw(self.status));
        put_u8(out, u8::from(self.traversal_present));
        put_u32(out, self.maneuver_entry_route_edge_index);
        put_u32(out, self.maneuver_path);
        put_u8(out, self.traversal_phase);
        put_u32(out, self.phase_gate);
        put_u8(out, u8::from(self.membership_present));
        put_u32(out, self.waiting_zone);
        put_u32(out, self.entry_gate);
        put_u32(out, self.release_gate);
        put_u64(out, self.admission_sequence);
    }

    /// 从固定宽度小端字节解码车辆增量；入参不足全宽时 panic（内部不变量）。
    pub(crate) fn decode(bytes: &[u8]) -> Self {
        assert!(
            bytes.len() >= VEHICLE_DELTA_BYTES,
            "vehicle delta needs full width"
        );
        Self {
            slot: read_u32(bytes, 0),
            generation: read_u32(bytes, 4),
            profile: read_u32(bytes, 8),
            class: read_u32(bytes, 12),
            route_index: read_u32(bytes, 16),
            route_generation: read_u32(bytes, 20),
            route_edge_index: read_u32(bytes, 24),
            progress_mm: read_u32(bytes, 28),
            carry_um: read_u16(bytes, 32),
            speed_mm_s: read_u32(bytes, 34),
            length_mm: read_u32(bytes, 38),
            status: status_from_raw(bytes[42]),
            traversal_present: bytes[43] == 1,
            maneuver_entry_route_edge_index: read_u32(bytes, 44),
            maneuver_path: read_u32(bytes, 48),
            traversal_phase: bytes[52],
            phase_gate: read_u32(bytes, 53),
            membership_present: bytes[57] == 1,
            waiting_zone: read_u32(bytes, 58),
            entry_gate: read_u32(bytes, 62),
            release_gate: read_u32(bytes, 66),
            admission_sequence: read_u64(bytes, 70),
        }
    }
}

/// 车辆增量固定字节宽度。
pub(crate) const VEHICLE_DELTA_BYTES: usize = 78;

/// despawn 命令内可选 Waiting release 的跨修订稳定语义。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct WaitingMembershipReleaseDelta {
    pub(crate) present: bool,
    pub(crate) waiting_zone: u32,
    pub(crate) maneuver_occurrence_index: u32,
    pub(crate) maneuver_path: u32,
    pub(crate) release_gate: u32,
    pub(crate) admission_sequence: u64,
}

impl WaitingMembershipReleaseDelta {
    /// 从已提交车辆状态提取 Waiting release 增量；无等待隶属时返回缺省
    /// 值（`present = false`）。
    pub(crate) fn from_state(state: &VehicleState, compiled: Option<&CompiledRoute>) -> Self {
        let Some(membership) = state.waiting_membership else {
            return Self::default();
        };
        let traversal = state
            .maneuver_traversal
            .expect("Waiting membership has traversal");
        let compiled = compiled.expect("Waiting membership route is compiled");
        let maneuver = compiled
            .maneuvers
            .get(traversal.maneuver_occurrence_index as usize)
            .expect("Waiting maneuver occurrence exists");
        let release_gate = compiled
            .hop_gate
            .get(membership.release_hop as usize)
            .copied()
            .flatten()
            .expect("Waiting release hop resolves Gate");
        Self {
            present: true,
            waiting_zone: membership.waiting_zone.raw(),
            maneuver_occurrence_index: traversal.maneuver_occurrence_index,
            maneuver_path: maneuver.path.raw(),
            release_gate: release_gate.raw(),
            admission_sequence: membership.admission_sequence,
        }
    }

    fn encode(self, out: &mut Vec<u8>) {
        put_u8(out, u8::from(self.present));
        put_u32(out, self.waiting_zone);
        put_u32(out, self.maneuver_occurrence_index);
        put_u32(out, self.maneuver_path);
        put_u32(out, self.release_gate);
        put_u64(out, self.admission_sequence);
    }

    fn decode(bytes: &[u8]) -> Self {
        assert!(
            bytes.len() >= WAITING_RELEASE_DELTA_BYTES,
            "Waiting release delta needs full width"
        );
        Self {
            present: bytes[0] == 1,
            waiting_zone: read_u32(bytes, 1),
            maneuver_occurrence_index: read_u32(bytes, 5),
            maneuver_path: read_u32(bytes, 9),
            release_gate: read_u32(bytes, 13),
            admission_sequence: read_u64(bytes, 17),
        }
    }

    /// 返回等待区序数。
    pub(crate) const fn waiting_zone(self) -> WaitingZoneOrdinal {
        WaitingZoneOrdinal::from_raw(self.waiting_zone)
    }

    /// 返回机动路径序数。
    pub(crate) const fn maneuver_path(self) -> ManeuverPathOrdinal {
        ManeuverPathOrdinal::from_raw(self.maneuver_path)
    }

    /// 返回放行机动门序数。
    pub(crate) const fn release_gate(self) -> ManeuverGateOrdinal {
        ManeuverGateOrdinal::from_raw(self.release_gate)
    }
}

const WAITING_RELEASE_DELTA_BYTES: usize = 25;

const PARKING_BINDING_DELTA_BYTES: usize = 20;

/// parking binding 的固定宽度进程内增量。virtual Reserved 的 selector 以 base
/// 修订 exact semantic anchor 保存，消费方在 target facility 内重新解析 selector。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ParkingBindingDelta {
    pub(crate) binding: Option<ParkingBinding>,
    pub(crate) semantic_entry_edge: Option<LaneEdgeOrdinal>,
    pub(crate) semantic_entry_progress_mm: u32,
}

impl ParkingBindingDelta {
    /// 由 parking binding 与语义入口锚点构造固定宽度增量。
    pub(crate) const fn new(
        binding: Option<ParkingBinding>,
        semantic_entry: Option<(LaneEdgeOrdinal, u32)>,
    ) -> Self {
        Self {
            binding,
            semantic_entry_edge: match semantic_entry {
                Some((edge, _)) => Some(edge),
                None => None,
            },
            semantic_entry_progress_mm: match semantic_entry {
                Some((_, progress_mm)) => progress_mm,
                None => 0,
            },
        }
    }

    fn encode(self, out: &mut Vec<u8>) {
        let (state, target_kind, target_raw, entry_occurrence) = match self.binding {
            None => (0, 0, 0, 0),
            Some(ParkingBinding::Reserved(reservation)) => {
                let (kind, raw) = target_raw(reservation.target());
                (1, kind, raw, reservation.entry_route_occurrence())
            }
            Some(ParkingBinding::Occupied(target)) => {
                let (kind, raw) = target_raw(target);
                (2, kind, raw, 0)
            }
        };
        put_u8(out, u8::from(self.binding.is_some()));
        put_u8(out, state);
        put_u8(out, target_kind);
        put_u32(out, target_raw);
        put_u32(out, entry_occurrence);
        put_u8(out, u8::from(self.semantic_entry_edge.is_some()));
        put_u32(
            out,
            self.semantic_entry_edge.map_or(0, LaneEdgeOrdinal::raw),
        );
        put_u32(out, self.semantic_entry_progress_mm);
    }

    fn decode(bytes: &[u8], route: RouteHandle) -> Self {
        assert!(bytes.len() >= PARKING_BINDING_DELTA_BYTES);
        let present = bytes[0] == 1;
        let state = bytes[1];
        let target_kind = bytes[2];
        let target_raw = read_u32(bytes, 3);
        let entry_occurrence = read_u32(bytes, 7);
        let semantic_present = bytes[11] == 1;
        let semantic_edge = read_u32(bytes, 12);
        let semantic_progress = read_u32(bytes, 16);
        let target = match target_kind {
            1 => ParkingTarget::ExplicitSpace(
                laneflow_static_contract::ParkingSpaceOrdinal::from_raw(target_raw),
            ),
            2 => ParkingTarget::VirtualPool(
                laneflow_static_contract::ParkingFacilityOrdinal::from_raw(target_raw),
            ),
            _ if !present => ParkingTarget::ExplicitSpace(
                laneflow_static_contract::ParkingSpaceOrdinal::from_raw(0),
            ),
            other => panic!("unknown parking target kind {other}"),
        };
        let binding = if !present {
            None
        } else {
            Some(match state {
                1 => ParkingBinding::Reserved(crate::ParkingReservation::new(
                    target,
                    route,
                    entry_occurrence,
                    match target {
                        ParkingTarget::ExplicitSpace(_) => None,
                        ParkingTarget::VirtualPool(_) => {
                            // selector 本身不跨修订；消费方必须用 semantic entry 覆盖。
                            Some(crate::VirtualEntryAnchorSelector::from_raw(0))
                        }
                    },
                )),
                2 => ParkingBinding::Occupied(target),
                other => panic!("unknown parking binding state {other}"),
            })
        };
        Self {
            binding,
            semantic_entry_edge: semantic_present.then(|| LaneEdgeOrdinal::from_raw(semantic_edge)),
            semantic_entry_progress_mm: semantic_progress,
        }
    }
}

fn target_raw(target: ParkingTarget) -> (u8, u32) {
    match target {
        ParkingTarget::ExplicitSpace(space) => (1, space.raw()),
        ParkingTarget::VirtualPool(facility) => (2, facility.raw()),
    }
}

fn status_to_raw(status: VehicleStatus) -> u8 {
    match status {
        VehicleStatus::Active => STATUS_ACTIVE,
        VehicleStatus::Parked => STATUS_PARKED,
        VehicleStatus::Completed => STATUS_COMPLETED,
    }
}

fn status_from_raw(raw: u8) -> VehicleStatus {
    match raw {
        STATUS_ACTIVE => VehicleStatus::Active,
        STATUS_PARKED => VehicleStatus::Parked,
        STATUS_COMPLETED => VehicleStatus::Completed,
        other => panic!("unknown vehicle status raw {other}"),
    }
}

/// 解码后的单条日志记录。边序列与 tick 条目流以原始小端 `u32` 字节段借出，
/// 由消费方（候选追赶）按需迭代。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum JournalRecord<'a> {
    /// 一个固定步进边界的已提交动态增量。每个成功 `step` 恰一条，即使零条目
    /// （tick/时间是候选侧时钟与摘要头部的收敛依据，不可省略）。
    Tick {
        /// 已提交 tick 序号。
        tick_index: u64,
        /// 已提交世界时间（毫秒）。
        time_ms: u64,
        /// 78 字节步长的 [`VehicleDelta`] 流。
        entries: &'a [u8],
        /// 12 字节步长的 `(base WaitingZone ordinal, next admission sequence)` 流。
        waiting_zones: &'a [u8],
        /// 固定宽度 Conflict eligibility replacement 行。
        conflict_eligibility: &'a [u8],
        /// 变长 Conflict owner authority replacement 行。
        conflict_authorities: &'a [u8],
        /// 固定宽度 Conflict lag reference replacement 行。
        conflict_lags: &'a [u8],
    },
    /// 路线注册（base 侧边序数；消费方经 LFSD 重绑到 target 再编译验证）。
    RouteRegistered {
        /// 提交时的命令游标。
        command_cursor: u64,
        /// 路线槽位下标。
        slot: u32,
        /// 路线槽位 generation。
        generation: u32,
        /// 4 字节步长的边序数原始值流。
        edges: &'a [u8],
        /// 源修订的有序窗口流，由 `handoff_window_stream` 读回。
        windows: &'a [u8],
    },
    /// 路线移除（仅无引用路线可成功）。
    RouteRemoved {
        /// 提交时的命令游标。
        command_cursor: u64,
        /// 路线槽位下标。
        slot: u32,
        /// 槽位 generation 是否可继续递增并回收。
        recyclable: bool,
        /// 移除后的槽位 generation。
        generation_after: u32,
    },
    /// 车辆生成。
    VehicleSpawned {
        /// 提交时的命令游标。
        command_cursor: u64,
        /// 新车辆增量（含句柄槽位与全部整值状态）。
        vehicle: VehicleDelta,
    },
    /// Completed 车辆原子替换：旧句柄立即 stale，新句柄占用 live 序原位。
    VehicleReplaced {
        /// 提交时的命令游标。
        command_cursor: u64,
        /// 失效旧句柄的槽位下标。
        old_slot: u32,
        /// 失效旧句柄的 generation。
        old_generation: u32,
        /// 替换在 live 序中的原位下标。
        order_index: u32,
        /// 新车辆增量。
        vehicle: VehicleDelta,
    },
    /// 既有车辆的停车生命周期原子更新（reserve/cancel/park/leave/rebind）。
    VehicleParkingUpdated {
        command_cursor: u64,
        vehicle: VehicleDelta,
        parking: ParkingBindingDelta,
    },
    /// parked spawn：新 identity、完整状态与 Occupied binding 同一条记录。
    VehicleParkingSpawned {
        command_cursor: u64,
        vehicle: VehicleDelta,
        parking: ParkingBindingDelta,
    },
    /// 真正移除 live vehicle。
    VehicleDespawned {
        command_cursor: u64,
        slot: u32,
        generation: u32,
        order_index: u32,
        recyclable: bool,
        generation_after: u32,
        waiting_release: WaitingMembershipReleaseDelta,
    },
}

/// 迁移增量日志：已预留 arena + 粘性溢出标记与只读统计。
pub(crate) struct MigrationDeltaJournal {
    bytes: Vec<u8>,
    byte_bound: u64,
    overflowed: bool,
    /// 首条无法解析到已登记路线及 Gate 的车辆增量会终止日志。
    invalid_vehicle: Option<u32>,
    active_handoff: bool,
    record_count: u64,
    first_tick: Option<u64>,
    last_tick: Option<u64>,
    baseline_command_cursor: u64,
    /// 打开的 TICK 记录的 entry_count 字段在 arena 中的绝对偏移。
    open_tick_count_at: Option<usize>,
    open_tick_waiting_count_at: Option<usize>,
    open_tick_conflict_eligibility_count_at: Option<usize>,
    open_tick_conflict_authority_count_at: Option<usize>,
    open_tick_conflict_lag_count_at: Option<usize>,
    /// 当前打开 TICK 记录已成功写入的条目数。
    open_tick_entries: u32,
    open_tick_waiting_zones: u32,
    open_tick_conflict_eligibility: u32,
    open_tick_conflict_authorities: u32,
    open_tick_conflict_lags: u32,
}

#[cfg(any(test, feature = "execution-evidence"))]
impl MigrationDeltaJournal {
    /// 返回日志保留的逻辑字节数（仅测试用）。
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            bytes,
            byte_bound: _,
            overflowed: _,
            invalid_vehicle: _,
            active_handoff: _,
            record_count: _,
            first_tick: _,
            last_tick: _,
            baseline_command_cursor: _,
            open_tick_count_at: _,
            open_tick_waiting_count_at: _,
            open_tick_conflict_eligibility_count_at: _,
            open_tick_conflict_authority_count_at: _,
            open_tick_conflict_lag_count_at: _,
            open_tick_entries: _,
            open_tick_waiting_zones: _,
            open_tick_conflict_eligibility: _,
            open_tick_conflict_authorities: _,
            open_tick_conflict_lags: _,
        } = self;
        crate::kernel::state::vec_bytes(bytes)
    }
}

impl MigrationDeltaJournal {
    /// 开启日志：按字节上界一次预留 arena。基线命令游标只作覆盖区间下界的
    /// 登记与断言素材，不参与写入路径。
    pub(crate) fn arm(
        byte_bound: u64,
        baseline_command_cursor: u64,
    ) -> Result<Self, MigrationJournalError> {
        let capacity =
            usize::try_from(byte_bound).map_err(|_| MigrationJournalError::ArenaReserveFailed {
                requested: byte_bound,
            })?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(capacity).map_err(|_| {
            MigrationJournalError::ArenaReserveFailed {
                requested: byte_bound,
            }
        })?;
        Ok(Self {
            bytes,
            byte_bound,
            overflowed: false,
            invalid_vehicle: None,
            active_handoff: false,
            record_count: 0,
            first_tick: None,
            last_tick: None,
            baseline_command_cursor,
            open_tick_count_at: None,
            open_tick_waiting_count_at: None,
            open_tick_conflict_eligibility_count_at: None,
            open_tick_conflict_authority_count_at: None,
            open_tick_conflict_lag_count_at: None,
            open_tick_entries: 0,
            open_tick_waiting_zones: 0,
            open_tick_conflict_eligibility: 0,
            open_tick_conflict_authorities: 0,
            open_tick_conflict_lags: 0,
        })
    }

    /// 是否已溢出（粘性）。
    pub(crate) const fn overflowed(&self) -> bool {
        self.overflowed
    }

    pub(crate) const fn invalid_vehicle(&self) -> Option<u32> {
        self.invalid_vehicle
    }

    pub(crate) fn refuse_invalid_vehicle(&mut self, slot: u32) {
        self.invalid_vehicle.get_or_insert(slot);
    }

    /// 追赶期间一旦出现已提交的横移，整次接管失效，包括同拍已经清空的情形。
    pub(crate) fn mark_active_handoff(&mut self) {
        self.active_handoff = true;
    }

    pub(crate) const fn active_handoff(&self) -> bool {
        self.active_handoff
    }

    /// 已写入字节数。
    pub(crate) fn written_bytes(&self) -> u64 {
        u64::try_from(self.bytes.len()).expect("journal length fits u64")
    }

    /// 成功写入的记录数。
    pub(crate) const fn record_count(&self) -> u64 {
        self.record_count
    }

    /// 开启后首条 TICK 记录的 tick 序号。
    pub(crate) const fn first_tick(&self) -> Option<u64> {
        self.first_tick
    }

    /// 最近一条 TICK 记录的 tick 序号。
    pub(crate) const fn last_tick(&self) -> Option<u64> {
        self.last_tick
    }

    /// 覆盖区间下界的基线命令游标。
    pub(crate) const fn baseline_command_cursor(&self) -> u64 {
        self.baseline_command_cursor
    }

    /// 宿主可观测统计快照：滞后、字节占用、溢出与覆盖区间下界。
    ///
    /// 该统计的可观测字段由步进等值轨迹测试核对。
    #[must_use]
    pub fn stats(&self) -> MigrationJournalStats {
        MigrationJournalStats {
            byte_bound: self.byte_bound,
            written_bytes: self.written_bytes(),
            record_count: self.record_count(),
            overflowed: self.overflowed(),
            first_tick: self.first_tick(),
            last_tick: self.last_tick(),
            baseline_command_cursor: self.baseline_command_cursor(),
        }
    }

    /// 从记录边界的字节偏移处续读（消费侧持久化游标；偏移必须由
    /// [`RecordIter::offset`] 产生且不超过已写字节）。
    pub(crate) fn records_from(&self, offset: usize) -> RecordIter<'_> {
        assert!(
            !self.overflowed,
            "overflowed migration journal must be abandoned, not decoded"
        );
        assert!(
            self.invalid_vehicle.is_none(),
            "journal with an invalid vehicle must be abandoned, not decoded"
        );
        assert!(
            offset <= self.bytes.len(),
            "resumed offset beyond written journal bytes"
        );
        RecordIter {
            bytes: self.bytes.as_slice(),
            pos: offset,
        }
    }

    fn remaining(&self) -> usize {
        usize::try_from(self.byte_bound).expect("byte bound fits usize") - self.bytes.len()
    }

    /// 预检并粘性置位溢出。返回 `false` 时调用方必须丢弃本条记录。
    fn ensure(&mut self, needed: usize) -> bool {
        if self.overflowed || self.invalid_vehicle.is_some() {
            return false;
        }
        if self.remaining() < needed {
            self.overflowed = true;
            return false;
        }
        true
    }

    /// 打开一条 TICK 记录：写头（条目数占位为零），条目随后流式写入，
    /// [`Self::finish_tick`] 回填计数。零变化步进也必须开记录——tick/时间
    /// 是候选时钟与摘要头部的收敛依据。
    pub(crate) fn begin_tick(&mut self, tick_index: u64, time_ms: u64) {
        debug_assert!(
            self.open_tick_count_at.is_none(),
            "previous tick not closed"
        );
        if !self.ensure(TICK_HEADER_BYTES) {
            return;
        }
        let count_at = self.bytes.len() + 1 + 8 + 8;
        let waiting_count_at = count_at + 4;
        let conflict_eligibility_count_at = waiting_count_at + 4;
        let conflict_authority_count_at = conflict_eligibility_count_at + 4;
        let conflict_lag_count_at = conflict_authority_count_at + 4;
        put_u8(&mut self.bytes, TAG_TICK);
        put_u64(&mut self.bytes, tick_index);
        put_u64(&mut self.bytes, time_ms);
        put_u32(&mut self.bytes, 0);
        put_u32(&mut self.bytes, 0);
        put_u32(&mut self.bytes, 0);
        put_u32(&mut self.bytes, 0);
        put_u32(&mut self.bytes, 0);
        self.open_tick_count_at = Some(count_at);
        self.open_tick_waiting_count_at = Some(waiting_count_at);
        self.open_tick_conflict_eligibility_count_at = Some(conflict_eligibility_count_at);
        self.open_tick_conflict_authority_count_at = Some(conflict_authority_count_at);
        self.open_tick_conflict_lag_count_at = Some(conflict_lag_count_at);
        self.open_tick_entries = 0;
        self.open_tick_waiting_zones = 0;
        self.open_tick_conflict_eligibility = 0;
        self.open_tick_conflict_authorities = 0;
        self.open_tick_conflict_lags = 0;
        if self.first_tick.is_none() {
            self.first_tick = Some(tick_index);
        }
        self.last_tick = Some(tick_index);
    }

    /// 向打开的 TICK 记录写入一条车辆增量（无变化条目由调用方过滤）。
    pub(crate) fn tick_entry(&mut self, delta: &VehicleDelta) {
        let Some(_) = self.open_tick_count_at else {
            return;
        };
        if !self.ensure(VEHICLE_DELTA_BYTES) {
            return;
        }
        delta.encode(&mut self.bytes);
        self.open_tick_entries = self.open_tick_entries.saturating_add(1);
    }

    /// 向打开的 TICK 记录写入一个发生变化的单调 WaitingZone counter。
    pub(crate) fn tick_waiting_zone(
        &mut self,
        zone: WaitingZoneOrdinal,
        next_admission_sequence: u64,
    ) {
        let Some(_) = self.open_tick_count_at else {
            return;
        };
        if !self.ensure(WAITING_ZONE_DELTA_BYTES) {
            return;
        }
        put_u32(&mut self.bytes, zone.raw());
        put_u64(&mut self.bytes, next_admission_sequence);
        self.open_tick_waiting_zones = self.open_tick_waiting_zones.saturating_add(1);
    }

    /// 向打开的 TICK 记录追加一条 Conflict eligibility 增量。
    pub(crate) fn tick_conflict_eligibility(
        &mut self,
        owner: VehicleHandle,
        value: Option<(ConflictOccurrenceJournalLocator, u64)>,
    ) {
        if self.open_tick_count_at.is_none() || !self.ensure(CONFLICT_ELIGIBILITY_DELTA_BYTES) {
            return;
        }
        put_u32(&mut self.bytes, owner.index());
        put_u32(&mut self.bytes, owner.generation());
        put_u8(&mut self.bytes, u8::from(value.is_some()));
        let (locator, first_tick) = value.unwrap_or((
            ConflictOccurrenceJournalLocator {
                route: RouteHandle::new(0, 0),
                stream: 0,
                zone: 0,
                passage_local_index: 0,
                entry_route_edge_index: 0,
                entry_progress_mm: 0,
                clearance_route_edge_index: 0,
                clearance_progress_mm: 0,
            },
            0,
        ));
        locator.encode(&mut self.bytes);
        put_u64(&mut self.bytes, first_tick);
        self.open_tick_conflict_eligibility = self.open_tick_conflict_eligibility.saturating_add(1);
    }

    /// 向打开的 TICK 记录追加一条 owner 车辆无 Conflict authority 的增量。
    pub(crate) fn tick_conflict_authority_absent(&mut self, owner: VehicleHandle) {
        if self.open_tick_count_at.is_none() || !self.ensure(CONFLICT_AUTHORITY_HEADER_BYTES) {
            return;
        }
        put_u32(&mut self.bytes, owner.index());
        put_u32(&mut self.bytes, owner.generation());
        put_u8(&mut self.bytes, 0);
        put_u64(&mut self.bytes, 0);
        put_u32(&mut self.bytes, 0);
        put_u32(&mut self.bytes, 0);
        put_u32(&mut self.bytes, 0);
        put_u32(&mut self.bytes, 0);
        self.open_tick_conflict_authorities = self.open_tick_conflict_authorities.saturating_add(1);
    }

    /// 向打开的 TICK 记录追加一条 Conflict authority 增量（含逐单元阶段和以它为受益者的腾让义务）。
    pub(crate) fn tick_conflict_authority<I>(
        &mut self,
        owner: VehicleHandle,
        acquired_tick: u64,
        windows: Option<ClearanceWindows>,
        downstream_end: RelativeDownstreamEnd,
        cells: I,
        duties: &[ClearingDuty],
    ) where
        I: ExactSizeIterator<Item = (ConflictOccurrenceJournalLocator, u8)>,
    {
        let cell_count = cells.len();
        let tag = windows.map_or(1, |record| 2 + u8::from(record.tightest.is_some()));
        let Some(needed) = duties
            .len()
            .checked_mul(CLEARING_DUTY_BYTES)
            .zip(cell_count.checked_mul(CONFLICT_AUTHORITY_CELL_BYTES))
            .and_then(|(duties, cells)| duties.checked_add(cells))
            .and_then(|bytes| bytes.checked_add(CONFLICT_AUTHORITY_HEADER_BYTES))
            .and_then(|bytes| bytes.checked_add(window_bytes(tag)))
        else {
            self.overflowed = true;
            return;
        };
        if self.open_tick_count_at.is_none() || !self.ensure(needed) {
            return;
        }
        put_u32(&mut self.bytes, owner.index());
        put_u32(&mut self.bytes, owner.generation());
        put_u8(&mut self.bytes, tag);
        put_u64(&mut self.bytes, acquired_tick);
        put_u32(
            &mut self.bytes,
            u32::try_from(cell_count).unwrap_or(u32::MAX),
        );
        put_u32(&mut self.bytes, downstream_end.relative_hop_offset);
        put_u32(&mut self.bytes, downstream_end.progress_mm);
        put_u32(
            &mut self.bytes,
            u32::try_from(duties.len()).unwrap_or(u32::MAX),
        );
        if let Some(record) = windows {
            encode_window(&mut self.bytes, record.original);
            if let Some(tightest) = record.tightest {
                encode_window(&mut self.bytes, tightest);
            }
        }
        for (locator, stage) in cells {
            locator.encode(&mut self.bytes);
            put_u8(&mut self.bytes, stage);
        }
        for duty in duties {
            debug_assert_eq!(duty.beneficiary, owner);
            put_u32(&mut self.bytes, duty.vehicle.index());
            put_u32(&mut self.bytes, duty.vehicle.generation());
            put_u32(&mut self.bytes, duty.required.route_edge_index());
            put_u32(&mut self.bytes, duty.required.progress_mm());
        }
        self.open_tick_conflict_authorities = self.open_tick_conflict_authorities.saturating_add(1);
    }

    /// 向打开的 TICK 记录追加一条 Conflict lag 增量。
    pub(crate) fn tick_conflict_lag(
        &mut self,
        address: crate::ConflictPassageAddress,
        reference: crate::ConflictLagReference,
    ) {
        if self.open_tick_count_at.is_none() || !self.ensure(CONFLICT_LAG_DELTA_BYTES) {
            return;
        }
        put_u32(&mut self.bytes, address.stream().raw());
        put_u32(&mut self.bytes, address.zone().raw());
        put_u32(&mut self.bytes, address.passage_local_index());
        match reference {
            crate::ConflictLagReference::NoHistory => {
                put_u8(&mut self.bytes, 0);
                put_u64(&mut self.bytes, 0);
            }
            crate::ConflictLagReference::ActualClear(at) => {
                put_u8(&mut self.bytes, 1);
                put_u64(&mut self.bytes, at);
            }
            crate::ConflictLagReference::CutoverFloor(at) => {
                put_u8(&mut self.bytes, 2);
                put_u64(&mut self.bytes, at);
            }
        }
        self.open_tick_conflict_lags = self.open_tick_conflict_lags.saturating_add(1);
    }

    /// 关闭 TICK 记录并回填条目数。
    pub(crate) fn finish_tick(&mut self) {
        let Some(count_at) = self.open_tick_count_at.take() else {
            return;
        };
        let entries = self.open_tick_entries;
        let waiting_zones = self.open_tick_waiting_zones;
        let conflict_eligibility = self.open_tick_conflict_eligibility;
        let conflict_authorities = self.open_tick_conflict_authorities;
        let conflict_lags = self.open_tick_conflict_lags;
        write_u32_at(&mut self.bytes, count_at, entries);
        let waiting_count_at = self
            .open_tick_waiting_count_at
            .take()
            .expect("open tick has WaitingZone count slot");
        write_u32_at(&mut self.bytes, waiting_count_at, waiting_zones);
        write_u32_at(
            &mut self.bytes,
            self.open_tick_conflict_eligibility_count_at
                .take()
                .expect("open tick has Conflict eligibility count slot"),
            conflict_eligibility,
        );
        write_u32_at(
            &mut self.bytes,
            self.open_tick_conflict_authority_count_at
                .take()
                .expect("open tick has Conflict authority count slot"),
            conflict_authorities,
        );
        write_u32_at(
            &mut self.bytes,
            self.open_tick_conflict_lag_count_at
                .take()
                .expect("open tick has Conflict lag count slot"),
            conflict_lags,
        );
        self.record_count += 1;
    }

    /// 路线注册记录。
    pub(crate) fn record_route_registered(
        &mut self,
        command_cursor: u64,
        route: RouteHandle,
        edges: &[LaneEdgeOrdinal],
        windows: &[crate::RouteHandoffOccurrence],
    ) {
        let edge_count =
            u32::try_from(edges.len()).expect("route edge count fits journal u32 count");
        let window_bytes = if windows.is_empty() {
            0
        } else {
            4usize.saturating_add(HANDOFF_WINDOW_BYTES.saturating_mul(windows.len()))
        };
        let needed = 21usize
            .saturating_add(4usize.saturating_mul(edges.len()))
            .saturating_add(window_bytes);
        if !self.ensure(needed) {
            return;
        }
        put_u8(
            &mut self.bytes,
            if windows.is_empty() {
                TAG_ROUTE_REGISTERED
            } else {
                TAG_ROUTE_REGISTERED_WITH_HANDOFFS
            },
        );
        put_u64(&mut self.bytes, command_cursor);
        put_u32(&mut self.bytes, route.index());
        put_u32(&mut self.bytes, route.generation());
        put_u32(&mut self.bytes, edge_count);
        for edge in edges {
            put_u32(&mut self.bytes, edge.raw());
        }
        if !windows.is_empty() {
            put_u32(
                &mut self.bytes,
                u32::try_from(windows.len()).expect("window count is bounded by route occurrences"),
            );
            for window in windows {
                let (kind, owner) = match window.owner {
                    laneflow_static_network::BoundaryOwner::Corridor(owner) => (1, owner.raw()),
                    laneflow_static_network::BoundaryOwner::Section(owner) => (2, owner.raw()),
                };
                put_u32(&mut self.bytes, window.source_index);
                put_u8(&mut self.bytes, kind);
                put_u32(&mut self.bytes, owner);
                put_u32(&mut self.bytes, window.left_index);
                put_u64(&mut self.bytes, window.stations_mm[0]);
                put_u64(&mut self.bytes, window.stations_mm[1]);
            }
        }
        self.record_count += 1;
    }

    /// 路线移除记录。
    pub(crate) fn record_route_removed(
        &mut self,
        command_cursor: u64,
        slot: u32,
        recyclable: bool,
        generation_after: u32,
    ) {
        if !self.ensure(1 + 8 + 4 + 1 + 4) {
            return;
        }
        put_u8(&mut self.bytes, TAG_ROUTE_REMOVED);
        put_u64(&mut self.bytes, command_cursor);
        put_u32(&mut self.bytes, slot);
        put_u8(&mut self.bytes, u8::from(recyclable));
        put_u32(&mut self.bytes, generation_after);
        self.record_count += 1;
    }

    /// 车辆生成记录。
    pub(crate) fn record_vehicle_spawned(&mut self, command_cursor: u64, vehicle: VehicleDelta) {
        if !self.ensure(1 + 8 + VEHICLE_DELTA_BYTES) {
            return;
        }
        put_u8(&mut self.bytes, TAG_VEHICLE_SPAWNED);
        put_u64(&mut self.bytes, command_cursor);
        vehicle.encode(&mut self.bytes);
        self.record_count += 1;
    }

    /// 车辆替换记录。
    pub(crate) fn record_vehicle_replaced(
        &mut self,
        command_cursor: u64,
        old: VehicleHandle,
        order_index: u32,
        vehicle: VehicleDelta,
    ) {
        if !self.ensure(1 + 8 + 4 + 4 + 4 + VEHICLE_DELTA_BYTES) {
            return;
        }
        put_u8(&mut self.bytes, TAG_VEHICLE_REPLACED);
        put_u64(&mut self.bytes, command_cursor);
        put_u32(&mut self.bytes, old.index());
        put_u32(&mut self.bytes, old.generation());
        put_u32(&mut self.bytes, order_index);
        vehicle.encode(&mut self.bytes);
        self.record_count += 1;
    }

    /// 既有车辆停车生命周期更新记录。
    pub(crate) fn record_vehicle_parking_updated(
        &mut self,
        command_cursor: u64,
        vehicle: VehicleDelta,
        parking: ParkingBindingDelta,
    ) {
        if !self.ensure(1 + 8 + VEHICLE_DELTA_BYTES + PARKING_BINDING_DELTA_BYTES) {
            return;
        }
        put_u8(&mut self.bytes, TAG_VEHICLE_PARKING_UPDATED);
        put_u64(&mut self.bytes, command_cursor);
        vehicle.encode(&mut self.bytes);
        parking.encode(&mut self.bytes);
        self.record_count += 1;
    }

    /// parked spawn 的完整原子记录。
    pub(crate) fn record_vehicle_parking_spawned(
        &mut self,
        command_cursor: u64,
        vehicle: VehicleDelta,
        parking: ParkingBindingDelta,
    ) {
        if !self.ensure(1 + 8 + VEHICLE_DELTA_BYTES + PARKING_BINDING_DELTA_BYTES) {
            return;
        }
        put_u8(&mut self.bytes, TAG_VEHICLE_PARKING_SPAWNED);
        put_u64(&mut self.bytes, command_cursor);
        vehicle.encode(&mut self.bytes);
        parking.encode(&mut self.bytes);
        self.record_count += 1;
    }

    /// despawn 的 identity/live-order 槽位变更记录。
    pub(crate) fn record_vehicle_despawned(
        &mut self,
        command_cursor: u64,
        vehicle: VehicleHandle,
        order_index: u32,
        recyclable: bool,
        generation_after: u32,
        waiting_release: WaitingMembershipReleaseDelta,
    ) {
        if !self.ensure(1 + 8 + 4 + 4 + 4 + 1 + 4 + WAITING_RELEASE_DELTA_BYTES) {
            return;
        }
        put_u8(&mut self.bytes, TAG_VEHICLE_DESPAWNED);
        put_u64(&mut self.bytes, command_cursor);
        put_u32(&mut self.bytes, vehicle.index());
        put_u32(&mut self.bytes, vehicle.generation());
        put_u32(&mut self.bytes, order_index);
        put_u8(&mut self.bytes, u8::from(recyclable));
        put_u32(&mut self.bytes, generation_after);
        waiting_release.encode(&mut self.bytes);
        self.record_count += 1;
    }
}

/// 4 字节步长的小端 `u32` 流迭代（边序数 / tick 条目计数等原始段）。
pub(crate) fn raw_u32_stream(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| read_u32_chunk(chunk))
}

/// 等待区增量段（固定宽度步长）的流迭代。
pub(crate) fn waiting_zone_delta_stream(
    bytes: &[u8],
) -> impl Iterator<Item = (WaitingZoneOrdinal, u64)> + '_ {
    bytes
        .as_chunks::<WAITING_ZONE_DELTA_BYTES>()
        .0
        .iter()
        .map(|chunk| {
            (
                WaitingZoneOrdinal::from_raw(read_u32(chunk, 0)),
                read_u64(chunk, 4),
            )
        })
}

/// Conflict eligibility 增量段（固定宽度步长）的流迭代。
pub(crate) fn conflict_eligibility_delta_stream(
    bytes: &[u8],
) -> impl Iterator<Item = ConflictEligibilityJournalDelta> + '_ {
    let (chunks, remainder) = bytes.as_chunks::<CONFLICT_ELIGIBILITY_DELTA_BYTES>();
    debug_assert!(remainder.is_empty());
    chunks.iter().map(|chunk| {
        let owner = VehicleHandle::new(read_u32(chunk, 0), read_u32(chunk, 4));
        let value = (chunk[8] == 1).then(|| {
            (
                ConflictOccurrenceJournalLocator::decode(&chunk[9..]),
                read_u64(chunk, 9 + CONFLICT_OCCURRENCE_JOURNAL_BYTES),
            )
        });
        ConflictEligibilityJournalDelta { owner, value }
    })
}

/// 构造变长 Conflict authority 增量段的迭代器。
pub(crate) fn conflict_authority_delta_stream(bytes: &[u8]) -> ConflictAuthorityJournalIter<'_> {
    ConflictAuthorityJournalIter { bytes, at: 0 }
}

/// 变长 Conflict authority 增量段迭代器：按头 + 单元段逐条前移。
pub(crate) struct ConflictAuthorityJournalIter<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Iterator for ConflictAuthorityJournalIter<'a> {
    type Item = ConflictAuthorityJournalDelta<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.at == self.bytes.len() {
            return None;
        }
        let header = self
            .bytes
            .get(self.at..self.at + CONFLICT_AUTHORITY_HEADER_BYTES)
            .expect("Conflict authority header within journal");
        let owner = VehicleHandle::new(read_u32(header, 0), read_u32(header, 4));
        let tag = header[8];
        let present = tag != 0;
        let acquired_tick = read_u64(header, 9);
        let cell_count = read_u32(header, 17) as usize;
        let cells_len = cell_count
            .checked_mul(CONFLICT_AUTHORITY_CELL_BYTES)
            .expect("Conflict authority cell length");
        let duties_len = (read_u32(header, CONFLICT_AUTHORITY_DUTY_COUNT_AT) as usize)
            .checked_mul(CLEARING_DUTY_BYTES)
            .expect("clearing duty length");
        let start = self.at + CONFLICT_AUTHORITY_HEADER_BYTES;
        let cells_start = start + window_bytes(tag);
        let windows = (tag >= 2).then(|| ClearanceWindows {
            original: decode_window(&self.bytes[start..cells_start]),
            tightest: (tag == 3)
                .then(|| decode_window(&self.bytes[start + WINDOW_BYTES..cells_start])),
        });
        let duties_start = cells_start + cells_len;
        let cells = self
            .bytes
            .get(cells_start..duties_start)
            .expect("Conflict authority cells within journal");
        let duties = self
            .bytes
            .get(duties_start..duties_start + duties_len)
            .expect("clearing duties within journal");
        self.at = duties_start + duties_len;
        debug_assert!(present || (cell_count == 0 && duties.is_empty()));
        Some(ConflictAuthorityJournalDelta {
            owner,
            windows,
            acquired_tick: present.then_some(acquired_tick),
            downstream_end: present.then(|| RelativeDownstreamEnd {
                relative_hop_offset: read_u32(header, 21),
                progress_mm: read_u32(header, 25),
            }),
            cells,
            duties,
        })
    }
}

/// 一条 Conflict authority 增量携带的腾让义务，由近及远。所需位置无法表示时为空。
pub(crate) fn clearing_duty_delta_stream(
    beneficiary: VehicleHandle,
    bytes: &[u8],
) -> impl ExactSizeIterator<Item = Option<ClearingDuty>> + '_ {
    let (chunks, remainder) = bytes.as_chunks::<CLEARING_DUTY_BYTES>();
    debug_assert!(remainder.is_empty());
    chunks.iter().map(move |chunk| {
        Some(ClearingDuty {
            beneficiary,
            vehicle: VehicleHandle::new(read_u32(chunk, 0), read_u32(chunk, 4)),
            required: crate::DownstreamRoutePoint::new(read_u32(chunk, 8), read_u32(chunk, 12), 0)?,
        })
    })
}

/// Conflict authority 单元增量段（固定宽度步长）的流迭代。
pub(crate) fn conflict_authority_cell_delta_stream(
    bytes: &[u8],
) -> impl ExactSizeIterator<Item = ConflictAuthorityCellJournalDelta> + '_ {
    let (chunks, remainder) = bytes.as_chunks::<CONFLICT_AUTHORITY_CELL_BYTES>();
    debug_assert!(remainder.is_empty());
    chunks
        .iter()
        .map(|chunk| ConflictAuthorityCellJournalDelta {
            locator: ConflictOccurrenceJournalLocator::decode(chunk),
            stage: chunk[CONFLICT_OCCURRENCE_JOURNAL_BYTES],
        })
}

/// Conflict lag 增量段（固定宽度步长）的流迭代。
pub(crate) fn conflict_lag_delta_stream(
    bytes: &[u8],
) -> impl Iterator<Item = ConflictLagJournalDelta> + '_ {
    let (chunks, remainder) = bytes.as_chunks::<CONFLICT_LAG_DELTA_BYTES>();
    debug_assert!(remainder.is_empty());
    chunks.iter().map(|chunk| {
        let address = crate::ConflictPassageAddress::new(
            laneflow_static_contract::ConflictZoneOrdinal::from_raw(read_u32(chunk, 4)),
            laneflow_static_contract::ParticipantStreamOrdinal::from_raw(read_u32(chunk, 0)),
            read_u32(chunk, 8),
        );
        let reference = match chunk[12] {
            0 => crate::ConflictLagReference::NoHistory,
            1 => crate::ConflictLagReference::ActualClear(read_u64(chunk, 13)),
            2 => crate::ConflictLagReference::CutoverFloor(read_u64(chunk, 13)),
            tag => panic!("unknown Conflict lag journal tag {tag}"),
        };
        ConflictLagJournalDelta { address, reference }
    })
}

pub(crate) fn handoff_window_stream(
    bytes: &[u8],
    revision: laneflow_static_contract::NetworkRevisionId,
) -> impl ExactSizeIterator<Item = crate::RouteHandoffOccurrence> + '_ {
    let (rows, remainder) = bytes.as_chunks::<HANDOFF_WINDOW_BYTES>();
    debug_assert!(remainder.is_empty());
    rows.iter().map(move |row| {
        use laneflow_static_contract::{RoadCorridorOrdinal, RoadSectionOrdinal};
        use laneflow_static_network::BoundaryOwner;
        let raw = read_u32(row, 5);
        let owner = match row[4] {
            1 => BoundaryOwner::Corridor(RoadCorridorOrdinal::from_raw(raw)),
            2 => BoundaryOwner::Section(RoadSectionOrdinal::from_raw(raw)),
            _ => unreachable!("unknown journal window owner"),
        };
        crate::RouteHandoffOccurrence {
            revision,
            source_index: read_u32(row, 0),
            owner,
            left_index: read_u32(row, 9),
            stations_mm: [read_u64(row, 13), read_u64(row, 21)],
        }
    })
}

fn read_u32_chunk(chunk: &[u8]) -> u32 {
    u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
}

/// 日志解码迭代器。编码器与解码器同源演进；格式漂移按内部不变量 panic。
pub(crate) struct RecordIter<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> RecordIter<'a> {
    /// 当前消费位置（记录边界字节偏移；空日志或耗尽时为写入字节数）。
    pub(crate) const fn offset(&self) -> usize {
        self.pos
    }
}

impl<'a> Iterator for RecordIter<'a> {
    type Item = JournalRecord<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.bytes.len() {
            return None;
        }
        let rest = &self.bytes[self.pos..];
        let tag = rest[0];
        let mut at = 1;
        let record = match tag {
            TAG_TICK => {
                let tick_index = read_u64(rest, at);
                at += 8;
                let time_ms = read_u64(rest, at);
                at += 8;
                let count = read_u32(rest, at) as usize;
                at += 4;
                let waiting_count = read_u32(rest, at) as usize;
                at += 4;
                let conflict_eligibility_count = read_u32(rest, at) as usize;
                at += 4;
                let conflict_authority_count = read_u32(rest, at) as usize;
                at += 4;
                let conflict_lag_count = read_u32(rest, at) as usize;
                at += 4;
                let entries_len = count * VEHICLE_DELTA_BYTES;
                let entries = rest
                    .get(at..at + entries_len)
                    .expect("tick entries within journal");
                at += entries_len;
                let waiting_len = waiting_count * WAITING_ZONE_DELTA_BYTES;
                let waiting_zones = rest
                    .get(at..at + waiting_len)
                    .expect("tick WaitingZone deltas within journal");
                at += waiting_len;
                let conflict_eligibility_len = conflict_eligibility_count
                    .checked_mul(CONFLICT_ELIGIBILITY_DELTA_BYTES)
                    .expect("Conflict eligibility journal length");
                let conflict_eligibility = rest
                    .get(at..at + conflict_eligibility_len)
                    .expect("tick Conflict eligibility within journal");
                at += conflict_eligibility_len;
                let authority_start = at;
                for _ in 0..conflict_authority_count {
                    let cell_count = read_u32(rest, at + 4 + 4 + 1 + 8) as usize;
                    let duty_count = read_u32(rest, at + CONFLICT_AUTHORITY_DUTY_COUNT_AT) as usize;
                    at += CONFLICT_AUTHORITY_HEADER_BYTES
                        + window_bytes(rest[at + 8])
                        + cell_count * CONFLICT_AUTHORITY_CELL_BYTES
                        + duty_count * CLEARING_DUTY_BYTES;
                }
                let conflict_authorities = rest
                    .get(authority_start..at)
                    .expect("tick Conflict authorities within journal");
                let conflict_lag_len = conflict_lag_count
                    .checked_mul(CONFLICT_LAG_DELTA_BYTES)
                    .expect("Conflict lag journal length");
                let conflict_lags = rest
                    .get(at..at + conflict_lag_len)
                    .expect("tick Conflict lags within journal");
                at += conflict_lag_len;
                JournalRecord::Tick {
                    tick_index,
                    time_ms,
                    entries,
                    waiting_zones,
                    conflict_eligibility,
                    conflict_authorities,
                    conflict_lags,
                }
            }
            TAG_ROUTE_REGISTERED | TAG_ROUTE_REGISTERED_WITH_HANDOFFS => {
                let command_cursor = read_u64(rest, at);
                at += 8;
                let slot = read_u32(rest, at);
                at += 4;
                let generation = read_u32(rest, at);
                at += 4;
                let count = read_u32(rest, at) as usize;
                at += 4;
                let edges_len = count * 4;
                let edges = rest.get(at..at + edges_len).expect("edges within journal");
                at += edges_len;
                let windows = if tag == TAG_ROUTE_REGISTERED_WITH_HANDOFFS {
                    let count = read_u32(rest, at) as usize;
                    at += 4;
                    let len = count * HANDOFF_WINDOW_BYTES;
                    let rows = &rest[at..at + len];
                    at += len;
                    rows
                } else {
                    &rest[at..at]
                };
                JournalRecord::RouteRegistered {
                    command_cursor,
                    slot,
                    generation,
                    edges,
                    windows,
                }
            }
            TAG_ROUTE_REMOVED => {
                let command_cursor = read_u64(rest, at);
                at += 8;
                let slot = read_u32(rest, at);
                at += 4;
                let recyclable = rest[at] == 1;
                at += 1;
                let generation_after = read_u32(rest, at);
                at += 4;
                JournalRecord::RouteRemoved {
                    command_cursor,
                    slot,
                    recyclable,
                    generation_after,
                }
            }
            TAG_VEHICLE_SPAWNED => {
                let command_cursor = read_u64(rest, at);
                at += 8;
                let vehicle = VehicleDelta::decode(rest.get(at..).expect("spawn delta present"));
                at += VEHICLE_DELTA_BYTES;
                JournalRecord::VehicleSpawned {
                    command_cursor,
                    vehicle,
                }
            }
            TAG_VEHICLE_REPLACED => {
                let command_cursor = read_u64(rest, at);
                at += 8;
                let old_slot = read_u32(rest, at);
                at += 4;
                let old_generation = read_u32(rest, at);
                at += 4;
                let order_index = read_u32(rest, at);
                at += 4;
                let vehicle = VehicleDelta::decode(rest.get(at..).expect("replace delta present"));
                at += VEHICLE_DELTA_BYTES;
                JournalRecord::VehicleReplaced {
                    command_cursor,
                    old_slot,
                    old_generation,
                    order_index,
                    vehicle,
                }
            }
            TAG_VEHICLE_PARKING_UPDATED | TAG_VEHICLE_PARKING_SPAWNED => {
                let command_cursor = read_u64(rest, at);
                at += 8;
                let vehicle = VehicleDelta::decode(rest.get(at..).expect("vehicle delta present"));
                at += VEHICLE_DELTA_BYTES;
                let route = RouteHandle::new(vehicle.route_index, vehicle.route_generation);
                let parking = ParkingBindingDelta::decode(
                    rest.get(at..).expect("parking delta present"),
                    route,
                );
                at += PARKING_BINDING_DELTA_BYTES;
                if tag == TAG_VEHICLE_PARKING_UPDATED {
                    JournalRecord::VehicleParkingUpdated {
                        command_cursor,
                        vehicle,
                        parking,
                    }
                } else {
                    JournalRecord::VehicleParkingSpawned {
                        command_cursor,
                        vehicle,
                        parking,
                    }
                }
            }
            TAG_VEHICLE_DESPAWNED => {
                let command_cursor = read_u64(rest, at);
                at += 8;
                let slot = read_u32(rest, at);
                at += 4;
                let generation = read_u32(rest, at);
                at += 4;
                let order_index = read_u32(rest, at);
                at += 4;
                let recyclable = rest[at] == 1;
                at += 1;
                let generation_after = read_u32(rest, at);
                at += 4;
                let waiting_release = WaitingMembershipReleaseDelta::decode(
                    rest.get(at..).expect("Waiting release delta present"),
                );
                at += WAITING_RELEASE_DELTA_BYTES;
                JournalRecord::VehicleDespawned {
                    command_cursor,
                    slot,
                    generation,
                    order_index,
                    recyclable,
                    generation_after,
                    waiting_release,
                }
            }
            other => panic!("unknown migration journal tag {other}"),
        };
        self.pos += at;
        Some(record)
    }
}

fn put_u8(out: &mut Vec<u8>, value: u8) {
    out.push(value);
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_u32_at(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    let chunk = bytes.get(at..at + 4).expect("u32 within record");
    read_u32_chunk(chunk)
}

fn read_u64(bytes: &[u8], at: usize) -> u64 {
    let chunk = bytes.get(at..at + 8).expect("u64 within record");
    u64::from_le_bytes([
        chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
    ])
}

impl crate::kernel::state::WorldState {
    /// 开启迁移增量日志（#513 C 部分）。只在切换事务 Prepare 边界调用：以
    /// 当前命令游标为覆盖区间下界，按字节上界一次预留 arena（此后日志开启期间
    /// 稳态 tick 写入预留空间、不新增分配）。已有在途日志时开启失败。
    pub(crate) fn arm_migration_journal(
        &mut self,
        byte_bound: u64,
    ) -> Result<(), MigrationJournalError> {
        if self.admin.migration_journal.is_some() {
            return Err(MigrationJournalError::AlreadyArmed);
        }
        let journal = MigrationDeltaJournal::arm(byte_bound, self.committed.command_cursor)?;
        self.admin.migration_epoch = self
            .admin
            .migration_epoch
            .checked_add(1)
            .expect("migration epoch fits u64");
        self.admin.migration_journal = Some(journal);
        Ok(())
    }

    /// 关闭并取回迁移增量日志（切换事务放弃或提交边界的收尾步骤）。
    pub(crate) fn disarm_migration_journal(&mut self) -> Option<MigrationDeltaJournal> {
        self.admin.migration_journal.take()
    }

    /// 世界级在途切换恢复入口：显式放弃已开启的迁移增量日志。
    ///
    /// 事务被静默丢弃、或以错世界结算（消耗形 `commit`/`abandon` 在
    /// [`crate::CutoverError::TransactionWorldMismatch`] 后丢弃事务对象）时，来源
    /// 世界会保持在途锁定（`InFlightTransaction`）且不再存在可结算的事务
    /// 对象——本入口即该状态下的唯一恢复手段：旧世界从当前状态继续步进，
    /// 零事件、无候选晋升。无在途事务时按 [`crate::CutoverError::NoInFlightTransaction`]
    /// 失败关闭。
    ///
    /// # Errors
    ///
    /// 无在途切换时返回 [`crate::CutoverError::NoInFlightTransaction`]。
    pub fn abandon_in_flight_cutover(&mut self) -> Result<(), crate::CutoverError> {
        if self.disarm_migration_journal().is_some() {
            Ok(())
        } else {
            Err(crate::CutoverError::NoInFlightTransaction)
        }
    }

    /// 已开启日志的只读视图（滞后、溢出与覆盖区间观测）。
    pub(crate) fn migration_journal(&self) -> Option<&MigrationDeltaJournal> {
        self.admin.migration_journal.as_ref()
    }

    /// 已开启迁移增量日志的统计快照；`None` = 无在途切换事务。宿主据此
    /// 观测追赶滞后（tick 距离）、字节占用与溢出，编排泵入节奏或在超限
    /// 前显式改用维护暂停模式重试。
    #[must_use]
    pub fn migration_journal_stats(
        &self,
    ) -> Option<crate::admin::migration_journal::MigrationJournalStats> {
        self.admin
            .migration_journal
            .as_ref()
            .map(|journal| journal.stats())
    }
}

impl crate::TrafficWorld {
    /// 世界级在途切换恢复入口：显式放弃已开启的迁移增量日志。
    ///
    /// 事务被静默丢弃、或以错世界结算（消耗形 `commit`/`abandon` 在
    /// [`crate::CutoverError::TransactionWorldMismatch`] 后丢弃事务对象）时，来源
    /// 世界会保持在途锁定（`InFlightTransaction`）且不再存在可结算的事务
    /// 对象——本入口即该状态下的唯一恢复手段：旧世界从当前状态继续步进，
    /// 零事件、无候选晋升。无在途事务时按 [`crate::CutoverError::NoInFlightTransaction`]
    /// 失败关闭。
    ///
    /// # Errors
    ///
    /// 无在途切换时返回 [`crate::CutoverError::NoInFlightTransaction`]。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn abandon_in_flight_cutover(&mut self) -> Result<(), crate::CutoverError> {
        self.execution.assert_usable();
        self.state.abandon_in_flight_cutover()
    }

    /// 已开启迁移增量日志的统计快照；`None` = 无在途切换事务。宿主据此
    /// 观测追赶滞后（tick 距离）、字节占用与溢出，编排泵入节奏或在超限
    /// 前显式改用维护暂停模式重试。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn migration_journal_stats(
        &self,
    ) -> Option<crate::admin::migration_journal::MigrationJournalStats> {
        self.execution.assert_usable();
        self.state.migration_journal_stats()
    }
}

#[cfg(test)]
mod tests {
    use laneflow_format::{FormatLimits, check_canonical_network_input};
    use laneflow_static_contract::{LaneEdgeOrdinal, ParkingSpaceOrdinal, VehicleProfileOrdinal};
    use laneflow_static_network::{
        SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
        build_shared_network_revision,
    };

    use super::*;
    use crate::{
        CommittedNetworkSource, RouteRegisterInput, TickInput, TrafficWorld, VehicleHandle,
        VehicleSpawnInput, WorldConfig,
    };

    const FULL_SPATIAL: &[u8] = include_bytes!(
        "../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
    );

    fn world() -> TrafficWorld {
        let input = check_canonical_network_input(FULL_SPATIAL, FormatLimits::HARD)
            .expect("checked canonical network input");
        let revision = build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::RetainAvailable,
                SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
            ),
        )
        .expect("shared network revision");
        let origin = *revision.canonical_origin();
        TrafficWorld::install(crate::WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&revision),
            revision: std::sync::Arc::clone(&revision),
            config: WorldConfig::try_new(crate::WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: CommittedNetworkSource::Published {
                reference: crate::PublishedLfcaReference::new(
                    "fixture://migration-journal",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .expect("non-empty fixture key"),
            },
            world_id: crate::WorldId::new(0),
            policy_selection: crate::test_policy::selection(&revision),
        })
        .expect("install")
    }

    /// 无路口、无停止线的首边 + 可行后继：与 tick.rs preview 同款选边法。
    fn preview_route(world: &mut TrafficWorld) -> RouteHandle {
        let traffic = world.traffic();
        let mut edges = Vec::new();
        let count = traffic.lane_edge_count();
        for raw in 0..count {
            let edge = LaneEdgeOrdinal::from_raw(raw);
            if traffic.relations().lane_edge_junction(edge).is_some() {
                continue;
            }
            if traffic.relations().stop_line_for_edge(edge).is_some() {
                continue;
            }
            edges.push(edge);
            if let Some(succ) = traffic
                .successors(edge)
                .and_then(|items| items.first().copied())
                && traffic.relations().stop_line_for_edge(succ).is_none()
            {
                edges.push(succ);
            }
            break;
        }
        world
            .register_route(RouteRegisterInput::new(edges))
            .expect("preview route")
    }

    fn decoded(world: &TrafficWorld) -> Vec<JournalRecord<'_>> {
        world
            .state
            .migration_journal()
            .expect("armed journal")
            .records_from(0)
            .collect()
    }

    fn sample_delta(slot: u32, generation: u32) -> VehicleDelta {
        VehicleDelta {
            slot,
            generation,
            profile: 0,
            class: 2,
            route_index: 4,
            route_generation: 9,
            route_edge_index: 1,
            progress_mm: 1_234,
            carry_um: 567,
            speed_mm_s: 8_900,
            length_mm: 4_500,
            status: VehicleStatus::Active,
            traversal_present: false,
            maneuver_entry_route_edge_index: 0,
            maneuver_path: 0,
            traversal_phase: 0,
            phase_gate: 0,
            membership_present: false,
            waiting_zone: 0,
            entry_gate: 0,
            release_gate: 0,
            admission_sequence: 0,
        }
    }

    #[test]
    fn records_from_resumes_at_record_boundary() {
        let mut journal = MigrationDeltaJournal::arm(4_096, 5).expect("arm");
        let delta = sample_delta(3, 1);
        journal.begin_tick(7, 700);
        journal.tick_entry(&delta);
        journal.finish_tick();
        journal.begin_tick(8, 800);
        journal.finish_tick();
        journal.record_route_removed(7, 2, true, 5);

        let full: Vec<_> = journal.records_from(0).collect();
        let mut head = journal.records_from(0);
        assert!(head.next().is_some());
        let offset = head.offset();
        let tail: Vec<_> = journal.records_from(offset).collect();
        assert_eq!(tail.len(), full.len() - 1);
        assert_eq!(tail.as_slice(), &full[1..]);
        // 耗尽后的偏移即写入字节数。
        let mut rest = journal.records_from(offset);
        while rest.next().is_some() {}
        assert_eq!(
            rest.offset(),
            usize::try_from(journal.stats().written_bytes).unwrap()
        );
    }

    #[test]
    fn registered_windows_round_trip_in_order_and_fit_the_byte_budget_atomically() {
        use laneflow_static_contract::{
            NetworkRevisionId, RoadCorridorOrdinal, RoadSectionOrdinal, Sha256Digest,
        };
        use laneflow_static_network::BoundaryOwner;
        let revision = NetworkRevisionId::from_digest(Sha256Digest::ZERO);
        let first = crate::RouteHandoffOccurrence {
            revision,
            source_index: 0,
            owner: BoundaryOwner::Corridor(RoadCorridorOrdinal::from_raw(19)),
            left_index: 2,
            stations_mm: [4_000, 6_000],
        };
        let second = crate::RouteHandoffOccurrence {
            source_index: 2,
            owner: BoundaryOwner::Section(RoadSectionOrdinal::from_raw(77)),
            ..first
        };
        let edges = [11, 12, 11, 12].map(LaneEdgeOrdinal::from_raw);
        let record_bytes = 21 + edges.len() * 4 + 4 + 2 * HANDOFF_WINDOW_BYTES;
        for budget in [record_bytes, record_bytes - 1] {
            let mut journal = MigrationDeltaJournal::arm(budget as u64, 0).unwrap();
            journal.record_route_registered(1, RouteHandle::new(0, 0), &edges, &[first, second]);
            if budget < record_bytes {
                assert!(journal.overflowed());
                assert_eq!(journal.written_bytes(), 0);
                assert_eq!(journal.record_count, 0);
                continue;
            }
            assert_eq!(journal.written_bytes(), record_bytes as u64);
            let mut records = journal.records_from(0);
            let Some(JournalRecord::RouteRegistered {
                windows,
                edges: encoded_edges,
                ..
            }) = records.next()
            else {
                panic!("expected registered route")
            };
            assert_eq!(
                raw_u32_stream(encoded_edges).collect::<Vec<_>>(),
                [11, 12, 11, 12]
            );
            assert_eq!(
                handoff_window_stream(windows, revision).collect::<Vec<_>>(),
                [first, second]
            );
            assert!(records.next().is_none());
        }
    }

    #[test]
    fn journal_record_roundtrip_all_kinds() {
        let mut journal = MigrationDeltaJournal::arm(4_096, 5).expect("arm");
        let delta = sample_delta(3, 1);
        journal.begin_tick(7, 700);
        journal.tick_entry(&delta);
        journal.finish_tick();
        journal.begin_tick(8, 800);
        journal.finish_tick();
        journal.record_route_registered(
            6,
            RouteHandle::new(2, 4),
            &[LaneEdgeOrdinal::from_raw(11), LaneEdgeOrdinal::from_raw(12)],
            &[],
        );
        journal.record_route_removed(7, 2, true, 5);
        journal.record_vehicle_spawned(8, sample_delta(6, 0));
        journal.record_vehicle_replaced(9, VehicleHandle::new(6, 0), 2, sample_delta(6, 1));
        journal.record_vehicle_parking_updated(
            10,
            sample_delta(6, 1),
            ParkingBindingDelta::new(None, None),
        );
        let mut parked = sample_delta(7, 0);
        parked.status = VehicleStatus::Parked;
        journal.record_vehicle_parking_spawned(
            11,
            parked,
            ParkingBindingDelta::new(
                Some(ParkingBinding::Occupied(ParkingTarget::ExplicitSpace(
                    ParkingSpaceOrdinal::from_raw(3),
                ))),
                None,
            ),
        );
        let waiting_release = WaitingMembershipReleaseDelta {
            present: true,
            waiting_zone: 13,
            maneuver_occurrence_index: 2,
            maneuver_path: 8,
            release_gate: 9,
            admission_sequence: 55,
        };
        journal.record_vehicle_despawned(12, VehicleHandle::new(7, 0), 3, true, 1, waiting_release);

        let records: Vec<_> = journal.records_from(0).collect();
        assert_eq!(records.len(), 9);
        let JournalRecord::Tick {
            tick_index,
            time_ms,
            entries,
            ..
        } = records[0]
        else {
            panic!("expected tick record");
        };
        assert_eq!((tick_index, time_ms), (7, 700));
        assert_eq!(entries.len(), VEHICLE_DELTA_BYTES);
        assert_eq!(VehicleDelta::decode(entries), delta);
        assert!(matches!(
            records[1],
            JournalRecord::Tick { tick_index: 8, time_ms: 800, entries, .. } if entries.is_empty()
        ));
        let JournalRecord::RouteRegistered {
            command_cursor,
            slot,
            generation,
            edges,
            windows,
        } = records[2]
        else {
            panic!("expected route record");
        };
        assert_eq!((command_cursor, slot, generation), (6, 2, 4));
        assert!(windows.is_empty());
        assert_eq!(raw_u32_stream(edges).collect::<Vec<_>>(), vec![11, 12]);
        assert_eq!(
            records[3],
            JournalRecord::RouteRemoved {
                command_cursor: 7,
                slot: 2,
                recyclable: true,
                generation_after: 5,
            }
        );
        assert!(matches!(
            records[4],
            JournalRecord::VehicleSpawned { command_cursor: 8, ref vehicle }
                if vehicle.slot == 6 && vehicle.generation == 0
        ));
        assert!(matches!(
            records[5],
            JournalRecord::VehicleReplaced { command_cursor: 9, old_slot: 6, old_generation: 0, order_index: 2, ref vehicle }
                if vehicle.generation == 1
        ));
        assert!(matches!(
            records[6],
            JournalRecord::VehicleParkingUpdated {
                command_cursor: 10,
                ref vehicle,
                parking: ParkingBindingDelta { binding: None, .. },
            } if vehicle.slot == 6 && vehicle.generation == 1
        ));
        assert!(matches!(
            records[7],
            JournalRecord::VehicleParkingSpawned {
                command_cursor: 11,
                ref vehicle,
                parking: ParkingBindingDelta {
                    binding: Some(ParkingBinding::Occupied(ParkingTarget::ExplicitSpace(space))),
                    ..
                },
            } if vehicle.slot == 7 && space.raw() == 3
        ));
        assert_eq!(
            records[8],
            JournalRecord::VehicleDespawned {
                command_cursor: 12,
                slot: 7,
                generation: 0,
                order_index: 3,
                recyclable: true,
                generation_after: 1,
                waiting_release,
            }
        );
        assert_eq!(journal.first_tick(), Some(7));
        assert_eq!(journal.last_tick(), Some(8));
        assert_eq!(journal.record_count(), 9);
        assert_eq!(journal.baseline_command_cursor(), 5);
        assert!(!journal.overflowed());
    }

    #[test]
    fn overflow_is_sticky_and_stops_writes() {
        let bound = u64::try_from(TICK_HEADER_BYTES).expect("bound fits u64");
        let mut journal = MigrationDeltaJournal::arm(bound, 0).expect("arm");
        journal.begin_tick(1, 100);
        journal.tick_entry(&sample_delta(0, 0));
        journal.finish_tick();
        assert!(journal.overflowed());
        assert_eq!(journal.written_bytes(), bound);
        assert_eq!(journal.record_count(), 1);
        // 粘性：后续记录全部丢弃，统计不再推进。
        journal.begin_tick(2, 200);
        journal.finish_tick();
        journal.record_vehicle_parking_updated(
            1,
            sample_delta(0, 0),
            ParkingBindingDelta::new(None, None),
        );
        assert_eq!(journal.record_count(), 1);
        assert_eq!(journal.last_tick(), Some(1));
    }

    #[test]
    fn armed_journal_captures_scripted_evolution() {
        let mut world = world();
        let route = preview_route(&mut world);
        let profile = world
            .profiles()
            .get(VehicleProfileOrdinal::from_raw(0))
            .expect("profile");
        // 前车按 tick.rs 先例保持安全间距，后车在日志开启期间生成。
        let first = world
            .spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    1_000 + profile.length_mm() + profile.min_gap_mm() + 2_000,
                    0,
                )
                .with_open_entrance(),
            )
            .expect("leader vehicle");
        // 基线 = 1 次路线注册 + 1 次生成。
        assert_eq!(world.command_cursor(), 2);
        world
            .state
            .arm_migration_journal(64 * 1_024)
            .expect("arm journal");

        world.step(TickInput::new(100)).expect("step");
        let second = world
            .spawn_parked_vehicle(
                crate::ParkedVehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    1_000,
                ),
                ParkingTarget::ExplicitSpace(ParkingSpaceOrdinal::from_raw(0)),
            )
            .expect("parked vehicle")
            .vehicle;
        // 停车后 second 不步进：本拍 TICK 只含 first 的条目。
        world.step(TickInput::new(100)).expect("step");
        let parked_tick_entries = {
            let records = decoded(&world);
            match records.last().expect("tick record") {
                JournalRecord::Tick { entries, .. } => entries.len() / VEHICLE_DELTA_BYTES,
                other => panic!("expected tick, got {other:?}"),
            }
        };
        let route_edges: Vec<_> = world.route_edges(route).expect("route").to_vec();
        let temp_route = world
            .register_route(RouteRegisterInput::new(route_edges))
            .expect("temp route");
        world.remove_route(temp_route).expect("remove");
        // 幂等重占不产生记录（无动态变化）。
        world
            .park_vehicle(
                second,
                ParkingTarget::ExplicitSpace(ParkingSpaceOrdinal::from_raw(0)),
            )
            .expect("idempotent re-occupy");
        // 强制完成 first 后原子替换。
        let index = usize::try_from(first.index()).expect("index");
        world
            .state
            .committed
            .vehicles
            .slot_mut(index)
            .state
            .as_mut()
            .expect("first")
            .status = VehicleStatus::Completed;
        world
            .replace_completed_vehicle(
                first,
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("replace");

        let records = decoded(&world);
        // 期望序：TICK, PARKING_SPAWNED, TICK, ROUTE_REGISTERED, ROUTE_REMOVED, VEHICLE_REPLACED。
        assert_eq!(records.len(), 6);
        assert!(matches!(
            records[0],
            JournalRecord::Tick {
                tick_index: 1,
                time_ms: 100,
                ..
            }
        ));
        assert!(matches!(
            records[1],
            JournalRecord::VehicleParkingSpawned {
                command_cursor: 3,
                ref vehicle,
                parking: ParkingBindingDelta {
                    binding: Some(ParkingBinding::Occupied(ParkingTarget::ExplicitSpace(space))),
                    ..
                },
            } if vehicle.slot == second.index() && space.raw() == 0
        ));
        assert!(matches!(
            records[2],
            JournalRecord::Tick {
                tick_index: 2,
                time_ms: 200,
                ..
            }
        ));
        assert_eq!(
            parked_tick_entries, 1,
            "parked vehicle excluded from tick entries"
        );
        assert!(matches!(
            records[3],
            JournalRecord::RouteRegistered {
                command_cursor: 4,
                ..
            }
        ));
        assert!(matches!(
            records[4],
            JournalRecord::RouteRemoved { command_cursor: 5, slot, .. } if slot == temp_route.index()
        ));
        assert!(matches!(
            records[5],
            JournalRecord::VehicleReplaced { command_cursor: 7, old_slot, order_index: 0, .. }
                if old_slot == first.index()
        ));
        let journal = world.state.migration_journal().expect("armed");
        assert_eq!(journal.baseline_command_cursor(), 2);
        assert_eq!(journal.first_tick(), Some(1));
        assert_eq!(journal.last_tick(), Some(2));
        assert!(!journal.overflowed());
    }

    #[test]
    fn tick_materializes_vehicle_delta_only_while_journal_is_armed() {
        let mut world = world();
        let route = preview_route(&mut world);
        let vehicle = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        VEHICLE_DELTA_MATERIALIZATIONS.set(0);
        world.step(TickInput::new(100)).unwrap();
        assert!(world.state.vehicle_state(vehicle).unwrap().progress_mm() > 1_000);
        assert_eq!(VEHICLE_DELTA_MATERIALIZATIONS.get(), 0, "unarmed tick");

        world.state.arm_migration_journal(4_096).unwrap();
        VEHICLE_DELTA_MATERIALIZATIONS.set(0);
        world.step(TickInput::new(100)).unwrap();
        assert_eq!(VEHICLE_DELTA_MATERIALIZATIONS.get(), 1, "armed tick");
        let records = decoded(&world);
        assert_eq!(records.len(), 1);
        let JournalRecord::Tick {
            entries,
            tick_index: 2,
            time_ms: 200,
            ..
        } = records[0]
        else {
            panic!("expected second tick frame");
        };
        assert_eq!(entries.len(), VEHICLE_DELTA_BYTES);
        let delta = VehicleDelta::decode(entries);
        let state = world.state.vehicle_state(vehicle).unwrap();
        assert_eq!(delta.slot, vehicle.index());
        assert_eq!(delta.generation, vehicle.generation());
        assert_eq!(delta.progress_mm, state.progress_mm());
        assert_eq!(delta.speed_mm_s, state.speed_mm_s());
        assert_eq!(delta.route_index, route.index());

        assert!(world.state.disarm_migration_journal().is_some());
        let before = world.state.vehicle_state(vehicle).unwrap();
        VEHICLE_DELTA_MATERIALIZATIONS.set(0);
        world.step(TickInput::new(100)).unwrap();
        assert_ne!(world.state.vehicle_state(vehicle).unwrap(), before);
        assert_eq!(VEHICLE_DELTA_MATERIALIZATIONS.get(), 0, "disarmed tick");
    }

    #[test]
    fn armed_and_unarmed_resource_ticks_preserve_state_and_outputs() {
        use crate::admin::cutover_migration::tests::{
            conflict_scale_revision, conflict_scale_world,
        };
        use crate::kernel::waiting::tests::multi_gate_world;

        let revision = conflict_scale_revision();
        for (mut unarmed, mut armed, delta_ms, waiting) in [
            (multi_gate_world(2), multi_gate_world(2), 100, true),
            (
                conflict_scale_world(std::sync::Arc::clone(&revision), 2),
                conflict_scale_world(std::sync::Arc::clone(&revision), 2),
                4,
                false,
            ),
        ] {
            armed.state.arm_migration_journal(1_024 * 1_024).unwrap();
            let mut saw_resource = false;
            for _ in 0..64 {
                VEHICLE_DELTA_MATERIALIZATIONS.set(0);
                unarmed.step(TickInput::new(delta_ms)).unwrap();
                assert_eq!(VEHICLE_DELTA_MATERIALIZATIONS.get(), 0);
                armed.step(TickInput::new(delta_ms)).unwrap();
                assert_eq!(
                    unarmed.capture_snapshot().unwrap(),
                    armed.capture_snapshot().unwrap()
                );
                assert_eq!(
                    unarmed.latest_waiting_decisions(),
                    armed.latest_waiting_decisions()
                );
                assert_eq!(
                    unarmed.latest_conflict_decisions(),
                    armed.latest_conflict_decisions()
                );
                assert_eq!(
                    unarmed.latest_transition_events(),
                    armed.latest_transition_events()
                );
                saw_resource |= unarmed.live_vehicles().iter().any(|handle| {
                    if waiting {
                        unarmed
                            .vehicle(*handle)
                            .unwrap()
                            .waiting_membership()
                            .is_some()
                    } else {
                        unarmed.conflict_reservation(*handle).is_some()
                    }
                });
                assert!(!armed.state.migration_journal().unwrap().overflowed());
            }
            assert!(saw_resource, "fixture must exercise the resource path");
        }
    }

    #[test]
    fn clearance_journal_roundtrip_charges_only_actual_windows_and_refuses_one_byte_short() {
        use laneflow_static_contract::{NetworkRevisionId, Sha256Digest, StableId128};
        let window = |value: u8, deadline_ms| ClearanceWindow {
            revision: NetworkRevisionId::from_digest(Sha256Digest::from_bytes([value; 32])),
            controller: StableId128::from_bytes([1; 16]),
            group: StableId128::from_bytes([2; 16]),
            phase: StableId128::from_bytes([3; 16]),
            yellow_start_ms: -400,
            yellow_end_ms: 100,
            deadline_ms,
        };
        let owner = VehicleHandle::new(5, 3);
        let end = RelativeDownstreamEnd {
            relative_hop_offset: 2,
            progress_mm: 17,
        };
        for count in 0..=2 {
            let windows = (count > 0).then_some(ClearanceWindows {
                original: window(6, 500),
                tightest: (count == 2).then_some(window(7, 300)),
            });
            let bytes = (TICK_HEADER_BYTES + CONFLICT_AUTHORITY_HEADER_BYTES + 104 * count) as u64;
            for bound in [bytes - 1, bytes] {
                let mut journal = MigrationDeltaJournal::arm(bound, 0).unwrap();
                journal.begin_tick(1, 100);
                journal.tick_conflict_authority(owner, 1, windows, end, std::iter::empty(), &[]);
                journal.finish_tick();
                if bound < bytes {
                    assert!(journal.overflowed());
                    continue;
                }
                assert!(!journal.overflowed());
                assert_eq!(journal.written_bytes(), bytes);
                let mut records = journal.records_from(0);
                let Some(JournalRecord::Tick {
                    conflict_authorities,
                    ..
                }) = records.next()
                else {
                    panic!("no tick")
                };
                assert!(records.next().is_none());
                let mut rows = conflict_authority_delta_stream(conflict_authorities);
                let row = rows.next().unwrap();
                assert_eq!(row.owner, owner);
                assert_eq!(row.windows, windows);
                assert_eq!(row.acquired_tick, Some(1));
                assert_eq!(row.downstream_end, Some(end));
                assert!(rows.next().is_none());
            }
        }
    }

    #[test]
    fn zero_change_step_still_emits_empty_tick() {
        let mut world = world();
        let route = preview_route(&mut world);
        world
            .spawn_parked_vehicle(
                crate::ParkedVehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    1_000,
                ),
                ParkingTarget::ExplicitSpace(ParkingSpaceOrdinal::from_raw(0)),
            )
            .expect("parked vehicle");
        world.state.arm_migration_journal(4_096).expect("arm");
        VEHICLE_DELTA_MATERIALIZATIONS.set(0);
        world.step(TickInput::new(100)).expect("step");
        assert_eq!(VEHICLE_DELTA_MATERIALIZATIONS.get(), 0);
        let records = decoded(&world);
        assert_eq!(records.len(), 1);
        assert!(matches!(
            records[0],
            JournalRecord::Tick { tick_index: 1, time_ms: 100, entries, .. } if entries.is_empty()
        ));
    }

    #[test]
    fn armed_steady_steps_do_not_grow_arena() {
        let mut world = world();
        let route = preview_route(&mut world);
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("vehicle");
        world.state.arm_migration_journal(4_096).expect("arm");
        let bound = 4_096_usize;
        for _ in 0..16 {
            world.step(TickInput::new(100)).expect("step");
            let journal = world.state.migration_journal().expect("armed");
            assert!(usize::try_from(journal.written_bytes()).expect("fits") <= bound);
        }
    }

    #[test]
    fn overflowed_journal_keeps_world_stepping() {
        let mut world = world();
        let route = preview_route(&mut world);
        let vehicle = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("vehicle");
        // 只够一条 TICK 头：首条 step 即溢出。
        world.state.arm_migration_journal(21).expect("arm");
        world
            .step(TickInput::new(100))
            .expect("step despite overflow");
        assert!(world.state.migration_journal().expect("armed").overflowed());
        let after_first = world
            .state
            .vehicle_state(vehicle)
            .expect("vehicle")
            .progress_mm();
        for _ in 0..4 {
            VEHICLE_DELTA_MATERIALIZATIONS.set(0);
            world
                .step(TickInput::new(100))
                .expect("world keeps stepping");
            assert_eq!(VEHICLE_DELTA_MATERIALIZATIONS.get(), 1);
        }
        assert!(world.state.migration_journal().expect("armed").overflowed());
        assert!(
            world
                .state
                .vehicle_state(vehicle)
                .expect("vehicle")
                .progress_mm()
                > after_first
        );
        assert_eq!(world.tick_index(), 5);
    }

    /// #706 增量 E3：journal 分配证据——开启日志时按字节上界一次预留 arena，
    /// 日志开启期间稳态 tick 的流式写入只进预留空间（容量不变 ⇒ 零分配/零再
    /// 分配）；溢出粘性停写同样不扩 arena、不回滚（语义见
    /// `overflowed_journal_keeps_world_stepping`）。
    #[test]
    fn armed_journal_steady_and_overflow_steps_do_not_grow_arena() {
        let make_world = world;
        let mut world = make_world();
        let route = preview_route(&mut world);
        world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                    .with_open_entrance(),
            )
            .expect("vehicle");
        world.state.arm_migration_journal(8 * 1_024).expect("arm");
        let capacity_before = world
            .state
            .migration_journal()
            .expect("armed")
            .retained_logical_bytes();
        for _ in 0..4 {
            world.step(TickInput::new(100)).expect("armed step");
        }
        let journal = world.state.migration_journal().expect("armed");
        assert!(
            journal.written_bytes() > 0,
            "日志开启期间稳态 tick 必须写入日志"
        );
        assert!(!journal.overflowed(), "8 KiB 上界不得在本场景溢出");
        assert_eq!(
            journal.retained_logical_bytes(),
            capacity_before,
            "日志开启期间的稳态写入必须留在预留 arena（容量不变 = 零分配）"
        );
        world.state.disarm_migration_journal();

        // 溢出测试分组：上界只够一条 TICK 头；首拍溢出后 arena 容量仍不变。
        let mut tiny = make_world();
        let route = preview_route(&mut tiny);
        tiny.spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 4_500, 0)
                .with_open_entrance(),
        )
        .expect("vehicle");
        tiny.state.arm_migration_journal(21).expect("arm tiny");
        let tiny_capacity = tiny
            .state
            .migration_journal()
            .expect("armed")
            .retained_logical_bytes();
        for _ in 0..3 {
            tiny.step(TickInput::new(100))
                .expect("step despite overflow");
        }
        let journal = tiny.state.migration_journal().expect("armed");
        assert!(journal.overflowed(), "21 字节上界首拍即溢出");
        assert_eq!(
            journal.retained_logical_bytes(),
            tiny_capacity,
            "溢出粘性停写不得扩 arena（零分配、不回滚）"
        );
    }

    #[test]
    fn arm_twice_fails_and_disarm_takes_journal() {
        let mut world = world();
        assert!(world.state.arm_migration_journal(4_096).is_ok());
        assert_eq!(
            world.state.arm_migration_journal(4_096).unwrap_err(),
            MigrationJournalError::AlreadyArmed
        );
        assert!(world.state.disarm_migration_journal().is_some());
        assert!(world.state.migration_journal().is_none());
        assert!(world.state.disarm_migration_journal().is_none());
    }
}
