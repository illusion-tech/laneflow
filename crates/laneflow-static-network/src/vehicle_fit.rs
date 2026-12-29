//! 给定受检参与者配置集和共享路网修订的尺寸试算。只读两份输入，不解析类别或绑定路线。

use laneflow_static_contract::{
    ConflictZoneId, DesignVehicle, DimensionCheck, DimensionError, LaneEdgeId, LaneEdgeKind,
    ManeuverPathId, ManeuverPathKind, ParticipantStreamId, ParticipantStreamKind, PassageCoverage,
    VehicleProfileId,
};

use crate::{CheckedParticipantProfileSet, SharedNetworkRevision};

/// 一条车道边或一条完整机动路径。两种目标各自按自身的最终上限判定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    /// 包括路口内部边。
    LaneEdge(LaneEdgeId),
    /// 路径自身可能比所经的每一条边都严。
    ManeuverPath {
        /// 机动路径的稳定标识。
        path: ManeuverPathId,
        /// 该车型在本路径的进口、全部内部边和出口上是否均符合尺寸范围。
        edges_fit: bool,
    },
}

/// 一项尺寸与道路声明的比较。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Dimension {
    /// 与绑定时相同的车型值、上下限和超限方向。
    pub check: DimensionCheck,
    /// 仅当路径进一步收紧此项时，保留收紧前由进出口推导的上限。
    pub tightened_from_mm: Option<u32>,
}

/// 一款车型与一个目标的尺寸试算，包含全部符合及超限项。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Row {
    /// 车型稳定标识。增删其他车型可能改变序号，不能用序号跨配置集定位。
    pub profile: VehicleProfileId,
    /// 被核对的边或机动路径。
    pub target: Target,
    /// 车宽、后轴到车头、后悬、总长，单位毫米。
    pub dimensions: [Dimension; 4],
}

impl Row {
    /// 按绑定顺序给出全部超限项。空序列只表示该目标的尺寸符合。
    /// 迭代器持有四项检查，可直接用 `report.rows().flat_map(|row| row.violations())`。
    pub fn violations(&self) -> impl Iterator<Item = DimensionError> + use<> {
        self.dimensions
            .map(|d| d.check)
            .into_iter()
            .filter_map(DimensionCheck::violation)
    }
}

/// 单侧冲突通行段的编制依据。同一参与者流在同一冲突区至多出现一次。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Passage {
    /// 所属参与者流。
    pub stream: ParticipantStreamId,
    /// 所属机动路径。
    pub path: ManeuverPathId,
    /// 所在冲突区。
    pub zone: ConflictZoneId,
    /// 原样保留该侧的来源、车宽上限和两个纵向闭区间，不附加总长上限。
    pub coverage: PassageCoverage,
}

/// 借用两份受检对象的试算报告。按需逐行计算，不分配车型与道路的笛卡尔积。
/// 两个迭代器直接借用输入，报告本身离开作用域后仍可继续遍历。
/// 不核对信号、类别、等待区和净空，也不推断完整路线能否绑定。
pub struct VehicleFitReport<'a> {
    profiles: &'a CheckedParticipantProfileSet,
    revision: &'a SharedNetworkRevision,
}

impl<'a> VehicleFitReport<'a> {
    /// 不要求已安装世界或已选路线，未使用的车型也参加试算。
    #[must_use]
    pub const fn new(
        profiles: &'a CheckedParticipantProfileSet,
        revision: &'a SharedNetworkRevision,
    ) -> Self {
        Self { profiles, revision }
    }

    /// 按车型稳定标识升序，每款先列全部边，再列全部路径，种类内按稳定标识升序。
    ///
    /// # Panics
    /// 仅当受检对象的内部不变量已失效，如路径缺少端点、身份或尺寸表缺行时触发。
    pub fn rows(&self) -> impl Iterator<Item = Row> + use<'a> {
        let identity = self.revision.identity();
        let traffic = self.revision.traffic();
        let min = traffic.vehicle_minimums();
        let lanes = identity.ordinals_by_stable_id::<LaneEdgeKind>();
        let paths = identity.ordinals_by_stable_id::<ManeuverPathKind>();
        let lane_design = move |edge| traffic.lane_design(edge).expect("checked lane design");

        self.profiles.profiles().iter().flat_map(move |profile| {
            let body = profile.dimensions();
            let row = move |target, design: DesignVehicle, derived: Option<DesignVehicle>| Row {
                profile: profile.id(),
                target,
                dimensions: design.dimension_checks(min, body).map(|check| Dimension {
                    check,
                    tightened_from_mm: derived
                        .map(|limits| limits.maximum_mm(check.field))
                        .filter(|&upper| upper > check.maximum_mm),
                }),
            };
            let edges = lanes.iter().map(move |edge| {
                let id = identity.stable_id(edge).expect("checked lane identity");
                row(Target::LaneEdge(id), lane_design(edge), None)
            });
            let maneuvers = paths.iter().map(move |path| {
                let sequence = traffic
                    .maneuvers()
                    .maneuver_path(path)
                    .expect("checked maneuver")
                    .edges();
                let entry = lane_design(*sequence.first().expect("checked entry"));
                let exit = lane_design(*sequence.last().expect("checked exit"));
                let target = Target::ManeuverPath {
                    path: identity.stable_id(path).expect("checked path identity"),
                    edges_fit: sequence
                        .iter()
                        .all(|&edge| lane_design(edge).admit(min, body).is_ok()),
                };
                let design = traffic.path_design(path).expect("checked path design");
                row(target, design, Some(entry.intersection(exit)))
            });
            edges.chain(maneuvers)
        })
    }

    /// 每条通行段只列一次，与车型数无关。按流稳定标识升序，流内沿用受检的
    /// 入口位置、出口位置、冲突区稳定标识顺序。单侧来源不代表整个冲突区的证明。
    ///
    /// # Panics
    /// 仅当受检路网的参与者流或稳定身份索引缺行时触发。
    pub fn passages(&self) -> impl Iterator<Item = Passage> + use<'a> {
        let identity = self.revision.identity();
        let conflict = self.revision.conflict();
        identity
            .ordinals_by_stable_id::<ParticipantStreamKind>()
            .iter()
            .flat_map(move |ordinal| {
                let view = conflict
                    .participant_stream(ordinal)
                    .expect("checked stream");
                let stream = identity
                    .stable_id(ordinal)
                    .expect("checked stream identity");
                let path = identity
                    .stable_id(view.maneuver_path())
                    .expect("checked path identity");
                view.passages().iter().map(move |passage| Passage {
                    stream,
                    path,
                    zone: identity
                        .stable_id(passage.conflict_zone())
                        .expect("checked zone identity"),
                    coverage: passage.coverage(),
                })
            })
    }
}
