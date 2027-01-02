//! 借道右转的编制与重放。生成结果与宿主保留的来源一起使用，世界安装仍须受检绑定。

use super::*;
use crate::lir::{LirManeuverPath, LirUnit};
use crate::{CompileProfile, DiagnosticBundle, PortablePublicationCandidate};
use laneflow_static_contract::{BorrowedSteering, LaneEdgeId};
use std::sync::Arc;
pub use sweep::{Correspondence, PairProof, PathProof, Zone};

mod connected;
mod crest;
mod curve;
mod delivery;
mod plateau;
mod readback;
mod source;
mod streams;
mod sweep;
#[cfg(test)]
mod tests;

/// 编制中路口与策略所在模块的命名空间及来源键。
pub const DOCUMENT: &str = "borrowed-junction";
/// 两条连接车道与跨越许可所在的独立来源。
pub const CORRIDOR: &str = "borrowed-corridor";
use laneflow_format::borrowed_geometry::{RULE, TOOL};
type Result<T> = std::result::Result<T, Failure>;

/// 道路的行驶方向。坐标为规范框架的 (x,z)，长度用毫米。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heading {
    /// 沿 z 正向。
    North,
    /// 沿 x 正向。
    East,
    /// 沿 z 负向。
    South,
    /// 沿 x 负向。
    West,
}

impl Heading {
    fn vector(self) -> [f64; 2] {
        match self {
            Self::North => [0., 1.],
            Self::East => [1., 0.],
            Self::South => [0., -1.],
            Self::West => [-1., 0.],
        }
    }
}

/// 一侧道路的完整直线延续，多个机动引用同一进口就共用停止线。
#[derive(Clone, Debug, PartialEq)]
pub struct Road {
    /// 同一走廊的两个方向在全部边界同步分段。
    pub corridor: u32,
    /// 本端所属的路口。
    pub junction: u32,
    /// 进口停止线或出口起点的中心坐标。
    pub boundary_mm: [i32; 2],
    /// 车辆行驶方向。
    pub heading: Heading,
    /// 从边界向路口外可用的道路长度，止于相邻路口或来源端点。
    pub outside_mm: u32,
    /// 边界向路口内划作共用内部边的长度，零表示不另分段。
    pub internal_mm: u32,
    /// 外侧道路的限速。
    pub speed_mm_s: u32,
    /// 进口需保留的排队长度或出口至下游门前需保留的余量。
    pub reserve_mm: u32,
    /// 是否禁止移动本门。
    pub fixed: bool,
}

/// 作者指定的走法。引用从零开始的道路下标。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Movement {
    /// 进口。
    pub entry: usize,
    /// 出口。
    pub exit: usize,
    /// 直行或带两段回旋线的右转。
    pub shape: Shape,
    /// 不扩大道路上限的机动尺寸。
    pub vehicle: DesignVehicle,
    /// 路口内的限速。
    pub speed_mm_s: u32,
}

/// 工具能从道路重建的连续几何。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// 普通直行。
    Straight,
    /// 普通右转。计入几何和冲突检查，不签发借道转向条件。
    OrdinaryRight {
        /// 圆弧半径。
        radius_mm: u32,
        /// 单段回旋线长度。
        transition_mm: u32,
    },
    /// 借道右转。回旋线、圆弧、回旋线。两侧按相同水平长度过渡。
    Right {
        /// 圆弧半径。
        radius_mm: u32,
        /// 单段回旋线长度。
        transition_mm: u32,
        /// 末段回旋线后仍按转向条件验证的直线长度，按规范路线进度量取。零表示直接回正。
        straightening_mm: u32,
        /// 证明采用的实际后轴速度上限。
        verified_mm_s: u32,
    },
}

/// 闭合的平面矩形。路面是外边界减去全部障碍。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rectangle {
    /// x 和 z 的较小值。
    pub min: [i32; 2],
    /// x 和 z 的较大值。
    pub max: [i32; 2],
}

/// 相邻跨越、停车和出入轨迹在源侧及目标侧的包络。站位从各自边界向外增加。
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    /// 每一侧的道路、后轴最近和最远站位。横移须给两侧。
    pub sides: Vec<(usize, i32, i32)>,
    /// 含停车出入和重新入流的后轴中心轨迹包围盒。
    pub trace: Rectangle,
    /// 停车锚点或出入，其他情况为相邻跨越。
    pub parking: bool,
}

/// 虚拟停车设施的一处入口或出口。车头锚点不能替代后轴轨迹包络。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParkingPoint {
    /// 对应的停车出入包络下标。
    pub access: usize,
    /// 沿该道路从路口边界向外量取的车头站位。
    pub front_mm: u32,
}

/// 由作者明确绑定到已核对包络的虚拟停车设施。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParkingPool {
    /// 可同时占用的泊位数。
    pub capacity: u32,
    /// 允许驶入的位置。
    pub entries: Vec<ParkingPoint>,
    /// 允许重新入流的位置。
    pub exits: Vec<ParkingPoint>,
}

/// 单个控制器的周期配时，时间均为毫秒。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controller {
    /// 每组依次执行同样长的绿、黄、全红，其他组保持红。
    pub phases_ms: [u32; 3],
    /// 控制器周期内偏移，允许不对齐步长。
    pub offset_ms: u32,
}

/// 同一世界内的控制器、逐门引用和可选时间声明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    /// 控制器下标给出稳定身份。
    pub controllers: Vec<Controller>,
    /// 按机动顺序列出控制器下标和该控制器内的组号。两者均从零连续编号。
    pub path_groups: Vec<(u8, u8)>,
    /// 专项验证的最晚越门时间和清空上界。留空或按全部机动顺序提供。
    pub clearance: Vec<Clearance>,
    /// 所有控制器共用的固定步长。
    pub step_ms: u32,
}

impl Signal {
    fn groups(&self, controller: usize) -> usize {
        self.path_groups
            .iter()
            .filter_map(|&(id, g)| (usize::from(id) == controller).then_some(usize::from(g) + 1))
            .max()
            .unwrap_or(0)
    }

    fn cycle_ms(&self, id: usize) -> u64 {
        self.controllers[id]
            .phases_ms
            .into_iter()
            .map(u64::from)
            .sum::<u64>()
            * self.groups(id) as u64
    }

    fn controller_key(id: usize) -> String {
        format!("signal-{id}")
    }
    fn group_key(id: usize, group: usize) -> String {
        format!("go-{id}-{group}")
    }

    fn validate(&self, n: usize, budget: &mut Budget) -> Result<()> {
        let bad = || Failure::Missing("信号组、相位、偏移、步长或逐门配时依据");
        if self.step_ms == 0
            || self.controllers.is_empty()
            || self.controllers.len() > n
            || (!self.clearance.is_empty() && self.clearance.len() != n)
            || self.path_groups.len() != n
            || self
                .path_groups
                .iter()
                .any(|&(id, _)| usize::from(id) >= self.controllers.len())
        {
            return Err(bad());
        }
        for (id, c) in self.controllers.iter().enumerate() {
            let count = self.groups(id);
            if count == 0
                || count > n
                || !(0..count).all(|g| self.path_groups.contains(&(id as u8, g as u8)))
                || c.phases_ms
                    .iter()
                    .any(|&ms| ms == 0 || !ms.is_multiple_of(self.step_ms))
                || u64::from(c.offset_ms) >= self.cycle_ms(id)
            {
                return Err(bad());
            }
            budget.charge(0, 3 * (count as u64).pow(2))?;
        }
        Ok(())
    }
}

/// 同一步长与策略下，信号方案对合法入场、最不利减速及下游腾让给出的清空包络。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clearance {
    /// 从黄灯开始至最晚越门的上界。
    pub entry_ms: u32,
    /// 越门至车尾清空拍末的上界。
    pub clear_ms: u32,
    /// 该上界能覆盖的最大路程，含整车。
    pub distance_mm: u32,
    /// 越门拍末起，最不利减速、等待及下游腾让合计至多损失的完整拍数。
    pub lost_steps: u32,
    /// 扣除上述损失后，每个完整步长保证的最小路线进度，清空拍只需走完余量。
    pub progress_mm: u32,
}

/// 两个路口间共用的有向车道。下标指向同一段外部道路的两个端点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Connection {
    /// 上游路口的出口。
    pub exit: usize,
    /// 下游路口的进口。
    pub entry: usize,
}

/// 普通门上的一条流。按相交机动分区，借道关系由工具根据最终冲突区生成。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrdinaryStream {
    /// 所属普通机动下标。
    pub path: usize,
    /// 这条流承担的全部冲突区，以另一侧机动下标表示。
    pub partners: Vec<usize>,
    /// 其中需要让行的普通机动。目标为对方承担同一区的流。
    pub yield_to: Vec<usize>,
    /// 高于借道流的正优先级。
    pub priority: i32,
}

/// 借道编制输入。路口中心是原点，中央正方形等高，外接直路横断面水平。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plateau {
    /// 等高区半边长，单位为毫米。
    pub half_extent_mm: u32,
    /// 沿行车方向，每条 36 米外接道路的有符号高差，绝对值须为 1 至 60 毫米。
    pub rise_mm: i32,
}

/// 一次完整的作者调整。以指定路口为起点，明确列出所有相连路口和车道。
#[derive(Clone, Debug, PartialEq)]
pub struct Junction {
    /// 用于核对连通性的起始路口。
    pub id: u32,
    /// 全网设计车辆。
    pub design: NetworkVehicleDesign,
    /// 路网中各路口的全部进出口。
    pub roads: Vec<Road>,
    /// 连接车道。每个端点最多出现一次，空表表示单路口。
    pub connections: Vec<Connection>,
    /// 全部机动。顺序给出稳定的局部身份。
    pub paths: Vec<Movement>,
    /// 手工提供的连接线，键是机动下标。只接受本工具能由道路与转向参数独立重建的程序。
    /// 缺席的连接线由工具生成。两种来源共用全部编制、冲突和读回检查。
    pub authored_curves: std::collections::BTreeMap<usize, RoadEditingCurveProgram>,
    /// 可用路面。
    pub pavement: Rectangle,
    /// 路缘、隔离物、孔洞等禁入区域。
    pub obstacles: Vec<Rectangle>,
    /// 支承面 y = h x² / 2 中的 h，单位为每米，零为水平。
    pub grade_rate: f64,
    /// 用 LFRE 三维参考线重建进出口纵坡。不能与另给的二次支承面叠加。
    pub plateau: Option<Plateau>,
    /// 编制时已知的相邻窗口和设施。
    pub accesses: Vec<Access>,
    /// 可选的虚拟停车设施。只给出出入轨迹不自动生成停车设施。
    pub parking: Option<ParkingPool>,
    /// 明确要求编制为双向跨越许可的横移包络下标。两侧须按走向从左到右排列。
    pub crossing: Option<usize>,
    /// 单独编制到完整走廊文档的横移包络。两侧均须为相连路口的出口。
    pub corridor_crossing: Option<usize>,
    /// 独立双车道走廊在站位 50 米处的有符号高差，单位毫米。零表示水平。
    /// 非零时绝对值最多 24 毫米。两侧须等长，均为 100 米或均为 110 米。
    /// 坡段固定在 26 至 74 米之间。
    pub corridor_rise_mm: i32,
    /// 许可相位，缺席为无信号。
    pub signal: Option<Signal>,
    /// 按门划分普通流。不列出的普通门使用一条不让行的流。
    pub ordinary_streams: Vec<OrdinaryStream>,
    /// 按机动覆盖间隙。只允许对有让行目标的机动指定。
    pub gap_overrides: std::collections::BTreeMap<usize, [u32; 3]>,
    /// 默认的提前、滞后及缓冲毫秒数。不同机动独立引用。
    pub gaps_ms: [u32; 3],
    /// 后轴速度换算前预留的单拍速度变化量。
    pub speed_margin_mm_s: u32,
}

/// 缺口始终针对本轮最终几何，按道路和控制机动对报告。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortfall {
    /// 受影响道路。
    pub road: usize,
    /// 控制调整的机动对。单路径约束重复本路径下标。
    pub pair: [usize; 2],
    /// 还需后移或延伸的毫米数。
    pub need_mm: u64,
    /// 控制门的最早车头或出口的最晚车尾站位，相对于当前边界。
    pub bound_mm: i64,
    /// 作者是否固定了边界。
    pub fixed: bool,
}

impl Shortfall {
    // 同一侧只报最严的条件。缺口相等时用机动下标稳定选出控制对。
    fn check(mut needs: Vec<Self>) -> Result<()> {
        if needs.is_empty() {
            return Ok(());
        }
        needs.sort_by_key(|d| (d.road, std::cmp::Reverse(d.need_mm), d.pair));
        needs.dedup_by_key(|d| d.road);
        Err(Failure::Adjust(needs))
    }
}

/// 不返回部分制品。下标均指本次输入。
#[derive(Debug)]
pub enum Failure {
    /// 来源缺少首版所需资料或不能唯一求高。
    Missing(&'static str),
    /// 跨路口、错接、非法道路或重复路径。
    Topology(usize),
    /// 给定道路不容纳连续转向。
    Geometry(usize),
    /// 需要作者调整。列出各门及出口仍有的不足。
    Adjust(Vec<Shortfall>),
    /// 无法证明车身外包满足路面、障碍或出入净空。含路径、区间和保守外扩量（毫米）。
    Intrusion(usize, [i64; 2], u64),
    /// 已指定编制的横移包络与路面外界或禁入区无法证明分离。两项下标均指作者输入。
    CrossingClearance {
        /// 相邻跨越窗口。
        access: usize,
        /// 接触的禁入矩形。空值表示路面外界。
        obstacle: Option<usize>,
    },
    /// 同路径跟入或分流、汇入无法证明分离。
    Following([usize; 2]),
    /// 连接道路的指定端缺少覆盖默认车型的机动。
    ConnectionCoverage(usize),
    /// 两个路口的机动在给定的后轴站位区间内无法证明分离。
    CrossJunction([usize; 2], [[i64; 2]; 2]),
    /// 门间净空不足，依次为上、下游机动，两端道路及缺少的毫米数。
    GateSpace([usize; 2], [usize; 2], u64),
    /// 上游窗口、队列或下游净空不足。含道路和缺少的毫米数。
    Space(usize, u64),
    /// 同步切分后的道路段无法编译或放不下进口、出口跟车所需的车身及余量。
    ShortSection {
        /// 需要调整的道路。
        road: usize,
        /// 按行驶方向给出两端截面在道路主轴上的坐标。
        stations_mm: [i64; 2],
        /// 产生这两个截面的道路下标。截面重合时保留一条来源。
        cut_by: [usize; 2],
        /// 在现有切分下，为满足保守长度要求还需增加的毫米数。
        need_mm: u64,
    },
    /// 机动、换算后的速度上界及允许速度，单位为毫米每秒。
    Speed(usize, u64, u32),
    /// 门的配时不足。含路径和不足毫秒数。
    Timing(usize, u64),
    /// 声明的每拍最低进度与限速不相容。含路径、边、声明和按限速可走的整毫米数。
    Progress(usize, LaneEdgeId, u32, u64),
    /// 本次工作已使用的额度和中断时的道路或机动下标。
    Budget(u64, usize),
    /// 作者资料、工具依据、规范几何或制品绑定失效。
    Stale,
    /// 两轮之间移动了固定的道路边界。
    Fixed(usize),
    /// 反复使用同一版尚有缺口的作者输入。
    Cycle(usize),
    /// 中途放入未清空的路径。含路径与最远的清空点。
    Unreserved(usize, i64),
    /// 来源或编译器拒绝。
    Compile(DiagnosticBundle),
    /// 三件套发射失败。
    Emit(crate::PortableEmissionError),
    /// LFCA、LFSM 或 LFSD 读回失败。
    Read(laneflow_format::PostEmissionCheckError),
}

impl From<DiagnosticBundle> for Failure {
    fn from(value: DiagnosticBundle) -> Self {
        Self::Compile(value)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(item) => write!(f, "编制资料不满足要求，{item}"),
            Self::Topology(i) => write!(f, "道路或机动 {i} 的连接关系无效"),
            Self::Geometry(i) => write!(f, "机动 {i} 的几何或尺寸条件不成立"),
            Self::Adjust(needs) => {
                write!(f, "有 {} 处边界需要调整", needs.len())?;
                for d in needs {
                    let fixed = if d.fixed { "（已固定）" } else { "" };
                    write!(
                        f,
                        "，道路 {}{fixed} 因机动对 {:?} 还差 {} 毫米",
                        d.road, d.pair, d.need_mm
                    )?;
                }
                Ok(())
            }
            Self::Intrusion(i, range, mm) => {
                write!(
                    f,
                    "机动 {i} 在站位 {range:?} 毫米处的车身外包未证净空，外包分离还需 {mm} 毫米"
                )
            }
            Self::CrossingClearance { access, obstacle } => match obstacle {
                Some(i) => write!(f, "横移窗口 {access} 的车身外包与禁入区 {i} 未证分离"),
                None => write!(f, "横移窗口 {access} 的车身外包未证位于路面内"),
            },
            Self::Following(pair) => write!(f, "机动对 {pair:?} 缺少跟车分离证明"),
            Self::ConnectionCoverage(road) => write!(f, "连接道路 {road} 缺少覆盖默认车型的机动"),
            Self::CrossJunction(pair, ranges) => {
                write!(f, "跨路口机动对 {pair:?} 在 {ranges:?} 毫米处未证分离")
            }
            Self::GateSpace(pair, roads, mm) => write!(
                f,
                "机动对 {pair:?} 经道路 {roads:?} 的门间净空还差 {mm} 毫米"
            ),
            Self::Space(road, mm) => write!(f, "道路 {road} 可用空间还差 {mm} 毫米"),
            Self::ShortSection {
                road,
                stations_mm,
                cut_by,
                need_mm,
            } => write!(
                f,
                "道路 {road} 由道路 {cut_by:?} 在 {stations_mm:?} 毫米处切分，段长还差 {need_mm} 毫米，请拉开截面或对齐后重编"
            ),
            Self::Speed(i, got, limit) => write!(
                f,
                "机动 {i} 的后轴速度上界 {got} 毫米每秒超出验证限速 {limit} 毫米每秒"
            ),
            Self::Timing(i, ms) => write!(f, "机动 {i} 的配时依据还差 {ms} 毫秒"),
            Self::Progress(i, edge, got, limit) => write!(
                f,
                "机动 {i} 在边 {edge:?} 上每拍承诺 {got} 毫米，限速只允许 {limit} 毫米"
            ),
            Self::Budget(used, i) => {
                write!(f, "已用 {used} 个工作单位，剩余额度不足以核对下标 {i}")
            }
            Self::Stale => f.write_str("编制依据或读回制品与当前路口不符"),
            Self::Fixed(i) => write!(f, "道路 {i} 的固定边界发生变动"),
            Self::Cycle(n) => write!(f, "下标 {n} 处重复使用了之前的路口输入"),
            Self::Unreserved(i, end) => {
                write!(f, "机动 {i} 的车尾尚未清空站位 {end} 毫米，无预约不能放入")
            }
            Self::Compile(e) => write!(f, "道路编译失败，{e}"),
            Self::Emit(e) => write!(f, "制品发射失败，{e:?}"),
            Self::Read(e) => write!(f, "发射后核对失败，{e:?}"),
        }
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Compile(e) => Some(e),
            _ => None,
        }
    }
}

/// 含未稳定轮次的确定性计数。工作覆盖生成、区间、路径对及读回。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// 成功和失败的尝试数。
    pub iterations: u64,
    /// 借道候选总数。
    pub candidates: u64,
    /// 已枚举的无序路径对数，含自身及原来分离的对。
    pub pairs: u64,
    /// 累计工作量。
    pub work: u64,
}

struct Budget {
    limit: u64,
    counts: Counts,
}
impl Budget {
    fn charge(&mut self, path: usize, n: u64) -> Result<()> {
        if self.limit - self.counts.work < n {
            return Err(Failure::Budget(self.counts.work, path));
        }
        self.counts.work += n;
        Ok(())
    }
}

pub(crate) struct Declarations(Vec<(String, LaneEdgeId, BorrowedSteering)>);

impl Declarations {
    pub(super) fn by_key(&self, key: &str) -> Option<BorrowedSteering> {
        self.0.iter().find(|(k, ..)| k == key).map(|t| t.2)
    }

    pub(crate) fn on_path(
        &self,
        lir: &LirUnit,
        path: &LirManeuverPath,
    ) -> Option<BorrowedSteering> {
        let edges = &lir.maneuver_path_edges[path.edges.as_usize_range()];
        self.0
            .iter()
            .find(|(_, turn, _)| {
                edges
                    .iter()
                    .any(|e| lir.lane_edges[e.index()].stable_id == *turn)
            })
            .map(|t| t.2)
    }
}

/// 一次借道编制的所有来源及三件套。重放时连同文档的有无逐项比较。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrialObjects<'a> {
    /// 含全网通行段绑定的主文档。
    pub main: &'a [u8],
    /// 含连接走廊及其完整许可的文档。
    pub corridor: Option<&'a [u8]>,
    /// 依次为 LFCA、LFSM 和 LFSD。
    pub artifacts: [&'a [u8]; 3],
}

pub(super) struct Sources {
    main: OwnedRoadEditingSourceBuffer,
    corridor: Option<OwnedRoadEditingSourceBuffer>,
}

impl Sources {
    fn extra(&self) -> Result<Option<RoadEditingModuleInput<'_>>> {
        self.corridor
            .as_ref()
            .map(|c| {
                RoadEditingModuleInput::try_new(CORRIDOR, c.as_bytes(), None)
                    .map_err(|_| Failure::Stale)
            })
            .transpose()
    }
}

/// 完整重放通过的编制结果。交付时按精确身份配套保存规范路网和几何文件。
pub struct Trial {
    source: Sources,
    limits: CompileProfile,
    output: PortablePublicationCandidate,
    proof: sweep::Protection,
    counts: Counts,
    design: NetworkVehicleDesign,
    signal: Option<Signal>,
}

impl Trial {
    /// 与最终来源模块一致的工具标识和规则版本。
    #[must_use]
    pub const fn provenance(&self) -> (&'static str, u32) {
        (TOOL, RULE)
    }

    /// 独立核对最终门线、读回限速、时间声明与相位预算。不会改变编制或重放结果。
    /// 仍须由调用方按实际车型、下游条件和合法命令证明最低进度。
    ///
    /// # Errors
    /// 有受保护信号门但缺少声明、声明不能覆盖最终距离、限速或时间不足。
    pub fn verify_timing(&self) -> Result<()> {
        if let Some(signal) = &self.signal {
            for (i, path) in self.paths().iter().enumerate() {
                if path.clear_mm > 0 {
                    signal.check_clearance(i, path)?;
                }
            }
        }
        Ok(())
    }

    /// 与重放来源绑定的信号及可选的时间声明。
    #[must_use]
    pub fn signal(&self) -> Option<&Signal> {
        self.signal.as_ref()
    }

    /// 同一轮的 LFRE、LFCA、LFSM 和 LFSD。
    #[must_use]
    pub fn objects(&self) -> TrialObjects<'_> {
        TrialObjects {
            main: self.source.main.as_bytes(),
            corridor: self
                .source
                .corridor
                .as_ref()
                .map(OwnedRoadEditingSourceBuffer::as_bytes),
            artifacts: [
                self.output.canonical_artifact().bytes(),
                self.output.source_map().bytes(),
                self.output.semantic_diff().bytes(),
            ],
        }
    }

    /// 最终每条走法的站位与转向证明。
    #[must_use]
    pub fn paths(&self) -> &[PathProof] {
        &self.proof.paths
    }

    /// 需要共同保护的路径对。
    #[must_use]
    pub fn zones(&self) -> &[Zone] {
        &self.proof.zones
    }

    /// 所有逐对依据，含自身及从未分配通行段的组合。
    #[must_use]
    pub fn pairs(&self) -> &[PairProof] {
        &self.proof.pairs
    }

    /// 所有轮次累计的计数。
    #[must_use]
    pub fn counts(&self) -> Counts {
        self.counts
    }

    /// 精确匹配一次完整走法，返回作者输入中的机动下标。
    ///
    /// # Errors
    /// 缺少首尾边、混接、重复登记或只有部分序列时拒绝。
    pub fn occurrence(&self, edges: &[LaneEdgeId]) -> Result<usize> {
        let mut matches = self
            .paths()
            .iter()
            .enumerate()
            .filter(|(_, p)| p.maneuver_edges() == edges);
        let (i, _) = matches.next().ok_or(Failure::Stale)?;
        if matches.next().is_some() {
            return Err(Failure::Topology(i));
        }
        Ok(i)
    }

    /// 核对一次完整机动出现的无预约放入位置。车头相对停止线，等于零尚未越门。
    /// 仅核对通行权，宿主仍须检查车辆、车距及路线其余出现。
    ///
    /// # Errors
    /// 非法路径、超出已证明的车长或车头越门但车尾尚未清空时拒绝。
    pub fn check_unreserved(&self, path: usize, head_mm: i64, length_mm: u32) -> Result<()> {
        let p = self.paths().get(path).ok_or(Failure::Topology(path))?;
        let min = self.design.minimums;
        if u64::from(length_mm) < u64::from(min.front_mm) + u64::from(min.rear_mm)
            || length_mm > p.max_length_mm
        {
            return Err(Failure::Geometry(path));
        }
        if head_mm > 0 && p.clear_mm > 0 && head_mm - i64::from(length_mm) < p.clear_mm {
            return Err(Failure::Unreserved(path, p.clear_mm));
        }
        Ok(())
    }
}

impl Junction {
    fn validate(&self, budget: &mut Budget) -> Result<()> {
        self.design
            .validate()
            .map_err(|_| Failure::Missing("设计车辆"))?;
        budget.charge(
            0,
            1 + self.obstacles.len() as u64 + self.accesses.len() as u64,
        )?;
        let valid = |r: &Rectangle| (0..2).all(|d| r.min[d] < r.max[d]);
        if self.paths.is_empty()
            || self.paths.len() > laneflow_format::borrowed_geometry::MAX_PATHS
            || self.authored_curves.len() > self.paths.len()
            || self.roads.len() > 64
            || self.connections.len() > self.roads.len() / 2
            || !valid(&self.pavement)
            || self.obstacles.iter().any(|r| !valid(r))
        {
            return Err(Failure::Missing("路网规模或路面范围"));
        }
        self.check_streams(budget)?;
        for (&i, curve) in &self.authored_curves {
            let count = curve.segments().len();
            budget.charge(i, 1 + count as u64)?;
            if i >= self.paths.len() || count > 5 {
                return Err(Failure::Geometry(i));
            }
        }
        if let Some(signal) = &self.signal {
            signal.validate(self.paths.len(), budget)?;
        }
        if let Some(pool) = &self.parking {
            if pool.capacity == 0 || pool.entries.is_empty() || pool.exits.is_empty() {
                return Err(Failure::Missing("停车容量或进出锚点"));
            }
            budget.charge(0, pool.entries.len() as u64 + pool.exits.len() as u64)?;
        }
        for (i, r) in self.roads.iter().enumerate() {
            if (self.connections.is_empty() && r.junction != self.id)
                || r.outside_mm == 0
                || r.outside_mm > 1_000_000
                || r.internal_mm > 1_000_000
                || r.boundary_mm.iter().any(|x| x.unsigned_abs() > 1_000_000)
            {
                return Err(Failure::Topology(i));
            }
        }
        for a in &self.accesses {
            if !valid(&a.trace)
                || a.sides.len() != if a.parking { 1 } else { 2 }
                || (!a.parking && a.sides[0].0 == a.sides[1].0)
            {
                return Err(Failure::Missing("停车锚点或横移两侧窗口"));
            }
            for &(r, start, end) in &a.sides {
                let road = self.roads.get(r).ok_or(Failure::Topology(r))?;
                if start < 0 || start > end {
                    return Err(Failure::Topology(r));
                }
                let sign = if self.paths.iter().any(|p| p.entry == r) {
                    -1
                } else {
                    1
                };
                for station in [start, end] {
                    for d in 0..2 {
                        let x = i64::from(road.boundary_mm[d])
                            + sign * i64::from(station) * road.heading.vector()[d] as i64;
                        if x < i64::from(a.trace.min[d]) || x > i64::from(a.trace.max[d]) {
                            return Err(Failure::Missing("锚点未在轨迹内"));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn attempt(&self, limits: &CompileProfile, budget: &mut Budget) -> Result<Trial> {
        let surface = curve::Surface::new(self)?;
        let layout = source::Layout::build(self, surface, budget)?;
        let limits = layout.profile(limits.clone());
        let mut proof = None;
        // 草案只建立真实的规范进度。第二遍必须使用写入全部保护、信号和策略后的来源。
        loop {
            let source = layout.write(self, proof.as_ref(), &limits)?;
            let (output, native) = readback::compile(&layout, &limits, &source, budget)?;
            let routes = readback::read(
                self,
                &layout,
                output.canonical_artifact().bytes(),
                &native,
                proof.as_ref(),
                budget,
            )?;
            let current = sweep::prove(self, surface, &layout, &routes, budget)?;
            if let Some(previous) = proof {
                if previous != current {
                    return Err(Failure::Stale);
                }
                return Ok(Trial {
                    source,
                    limits,
                    output,
                    proof: current,
                    counts: budget.counts,
                    design: self.design,
                    signal: self.signal.clone(),
                });
            }
            proof = Some(current);
        }
    }
}

/// 按作者提供的先后次序重编完整路口。不能自动移动边界或复用前一轮已分离的结论。
/// 工作预算同时受编译档的冲突净空工作量上限限制。各次编译还执行自身的全部资源检查。
///
/// # Errors
/// 任一轮资料不完整、固定边界移动、重复、工作量耗尽或最终未稳定均不返回制品。
pub fn verify(rounds: &[Junction], limits: &CompileProfile, work: u64) -> Result<Trial> {
    use crate::limits::OperationResourceDimension::ConflictClearanceWorkUnits;
    let mut budget = Budget {
        limit: work.min(limits.operation_budget().get(ConflictClearanceWorkUnits)),
        counts: Counts::default(),
    };
    let mut seen = std::collections::BTreeSet::new();
    for (n, j) in rounds.iter().enumerate() {
        budget.counts.iterations += 1;
        j.validate(&mut budget)?;
        if !seen.insert(j.digest()) {
            return Err(Failure::Cycle(n));
        }
        if n > 0 {
            let prev = &rounds[n - 1];
            if prev.id != j.id
                || prev.roads.len() != j.roads.len()
                || prev.connections != j.connections
                || prev
                    .roads
                    .iter()
                    .zip(&j.roads)
                    .any(|(a, b)| a.junction != b.junction)
            {
                return Err(Failure::Missing("调整前后的道路身份"));
            }
            for (r, (a, b)) in prev.roads.iter().zip(&j.roads).enumerate() {
                if a.fixed
                    && (!b.fixed
                        || a.boundary_mm != b.boundary_mm
                        || a.heading != b.heading
                        || a.corridor != b.corridor)
                {
                    return Err(Failure::Fixed(r));
                }
            }
        }
        let result = j.attempt(limits, &mut budget);
        if n + 1 == rounds.len() {
            return result;
        }
        match result {
            Ok(_)
            | Err(
                Failure::Adjust(_)
                | Failure::Space(..)
                | Failure::ConnectionCoverage(_)
                | Failure::GateSpace(..)
                | Failure::CrossJunction(..)
                | Failure::ShortSection { .. }
                | Failure::Speed(..)
                | Failure::Intrusion(..)
                | Failure::CrossingClearance { .. }
                | Failure::Following(_)
                | Failure::Geometry(_),
            ) => {}
            Err(e) => return Err(e),
        }
    }
    Err(Failure::Missing("作者输入"))
}

/// 只从完整生成条件和存档保留的 LFRE 模块重建借道几何与本次差异基线。
/// 模块顺序不影响结果，既不要求保存上一次的 LFCA，也不读取其借道结果。
///
/// # Errors
/// 缺失、重复、多余或与生成条件不符的文档，或重编和连续验证不通过时拒绝。
pub fn replay_modules<'a>(
    j: &Junction,
    modules: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    limits: &CompileProfile,
    work: u64,
) -> Result<Trial> {
    let mut main = None;
    let mut corridor = None;
    for (key, bytes) in modules {
        match key {
            DOCUMENT if main.is_none() => main = Some(bytes),
            CORRIDOR if corridor.is_none() => corridor = Some(bytes),
            _ => return Err(Failure::Stale),
        }
    }
    let main = main.ok_or(Failure::Stale)?;
    let trial = verify(std::slice::from_ref(j), limits, work)?;
    let emitted = trial.objects();
    if emitted.main != main || emitted.corridor != corridor {
        return Err(Failure::Stale);
    }
    Ok(trial)
}

/// 由完整作者输入独立重编并核对全部 LFRE、LFCA、LFSM 及 LFSD 字节。
///
/// # Errors
/// 任一旧对象与当前完整结果不一致，或本次重算失败时拒绝。
pub fn replay(
    j: &Junction,
    objects: TrialObjects<'_>,
    limits: &CompileProfile,
    work: u64,
) -> Result<Trial> {
    let trial = verify(std::slice::from_ref(j), limits, work)?;
    if trial.objects() != objects {
        return Err(Failure::Stale);
    }
    Ok(trial)
}
