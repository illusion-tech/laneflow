//! Identity v1 的闭合登记表。
//!
//! 本模块只登记稳定代码、字段顺序和字段编码，不负责拼接规范身份字节或计算 BLAKE3。
//! 编译器与线格式消费者共同消费该登记元数据；本模块不建立第二套 compiler 语义实现。
//! 枚举的数值以及 [`EntityKind::required_tags`] 返回的顺序均是
//! Identity v1 契约的一部分，不能按源码美观需要重新编号或排序。

/// Identity envelope 的固定四字节 ASCII 魔数。
pub const IDENTITY_MAGIC: [u8; 4] = *b"LFID";

/// Identity v1 的规范字节编码版本；改变 envelope 或字段编码规则时必须提升。
pub const IDENTITY_ENCODING_VERSION: u16 = 1;

/// Identity v1 的实体种类 / 字段标签登记表修订；登记项增删或身份字段变化时必须提升。
///
/// 修订 4：种类 `1..=24`、字段标签 `1..=35` 连续登记。
/// 此修订不进入身份原像；既有实体的稳定标识保持不变。
pub const IDENTITY_REGISTRY_REVISION: u16 = 4;

/// 拼接在规范身份字节之前的 Stable ID BLAKE3 输入域分离前缀。
///
/// 末尾 NUL 是常量自身的一部分，编码器不得按 C 字符串规则截断。
pub const STABLE_ID_DOMAIN_PREFIX: &[u8] = b"laneflow.stable-id.v1\0";

/// Identity v1 中实体的身份类别。
///
/// 类别决定身份来自普通来源声明，还是来自不应依赖可选领域角色的可寻址拓扑实体。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum EntityCategory {
    /// 由来源模块声明的实体。
    Declaration,
    /// 不依赖可选领域角色、可独立寻址的拓扑实体。
    AddressableTopologyEntity,
}

/// Identity v1 的实体种类登记表。
///
/// `repr(u16)` 数值进入规范身份 envelope。未知代码必须失败关闭，不能映射为相近种类。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u16)]
pub enum EntityKind {
    /// 道路走廊：组织方向性道路区段与非遍历设施带的横断面所有者。
    RoadCorridor = 1,
    /// 道路区段：道路走廊内具有方向和横断面成员关系的区段。
    RoadSection = 2,
    /// 编制车道：来源模块中具有稳定键、可展开为道路车道边的车道声明。
    AuthoringLane = 3,
    /// 车道图边：具有显式稳定边键、可独立寻址的基础遍历拓扑实体。
    LaneEdge = 4,
    /// 路口：组织通行流向和机动路径的静态路口声明。
    Junction = 5,
    /// 通行流向：从进口道到出口道的静态通行意图。
    Movement = 6,
    /// 机动路径：某通行流向内连接入口边、内部边和出口边的可遍历路径。
    ManeuverPath = 7,
    /// 机动门：绑定机动路径、用于空间准入和信号约束的静态门。
    ManeuverGate = 8,
    /// 等待区：绑定机动路径并表达等待容量、顺序或位置的静态区域。
    WaitingZone = 9,
    /// 停止线：表达车辆必须在其前满足通行约束的静态线。
    StopLine = 10,
    /// 信号组：面向一组门或通行意图输出信号指示的静态组。
    SignalGroup = 11,
    /// 信号控制器：产生信号相位和指示时间序列的静态控制程序。
    SignalController = 12,
    /// 信号相位：信号控制器内具有稳定键的阶段声明。
    SignalPhase = 13,
    /// 停车设施：可同时组织显式停车位与虚拟容量的停车设施实体。
    ParkingFacility = 14,
    /// 停车位：有排他占用、静态几何和 parked pose 的具体位置。
    ParkingSpace = 15,
    /// 车道组：道路区段内组织车道成员的静态分组。
    LaneGroup = 16,
    /// 设施带：道路走廊内不直接承担机动车遍历拓扑的设施横带。
    FacilityBand = 17,
    /// 参与者类别：数据声明、可继承的准入分类。
    ParticipantClass = 18,
    /// 准入规则：对参与者与目标施加允许、拒绝或约束效果的静态规则。
    AccessRule = 19,
    /// 车辆配置：冻结车辆运动与安全参数的静态配置。
    VehicleProfile = 20,
    /// 冲突区：多个参与者流可能发生空间冲突、需要运行时裁决的区域。
    ConflictZone = 21,
    /// 规范坐标框架：空间几何和位姿共享的稳定局部坐标框架。
    CanonicalFrame = 22,
    /// 参与者流：进入冲突裁决的有向参与者流。
    ParticipantStream = 23,
    /// 路权策略集：由一份法规身份固定含义的规则、依据和间隙参数集合。
    RightOfWayPolicySet = 24,
}

impl EntityKind {
    /// 按代码升序排列的 24 个可构造种类。
    pub const ALL: [Self; 24] = [
        Self::RoadCorridor,
        Self::RoadSection,
        Self::AuthoringLane,
        Self::LaneEdge,
        Self::Junction,
        Self::Movement,
        Self::ManeuverPath,
        Self::ManeuverGate,
        Self::WaitingZone,
        Self::StopLine,
        Self::SignalGroup,
        Self::SignalController,
        Self::SignalPhase,
        Self::ParkingFacility,
        Self::ParkingSpace,
        Self::LaneGroup,
        Self::FacilityBand,
        Self::ParticipantClass,
        Self::AccessRule,
        Self::VehicleProfile,
        Self::ConflictZone,
        Self::CanonicalFrame,
        Self::ParticipantStream,
        Self::RightOfWayPolicySet,
    ];

    /// 返回写入 Identity v1 envelope 的稳定 `u16` 种类代码。
    #[must_use]
    pub const fn code(self) -> u16 {
        self as u16
    }

    /// 解析已登记种类代码；未知或其他修订才定义的代码返回 `None`。
    #[must_use]
    pub const fn from_code(code: u16) -> Option<Self> {
        match code {
            1 => Some(Self::RoadCorridor),
            2 => Some(Self::RoadSection),
            3 => Some(Self::AuthoringLane),
            4 => Some(Self::LaneEdge),
            5 => Some(Self::Junction),
            6 => Some(Self::Movement),
            7 => Some(Self::ManeuverPath),
            8 => Some(Self::ManeuverGate),
            9 => Some(Self::WaitingZone),
            10 => Some(Self::StopLine),
            11 => Some(Self::SignalGroup),
            12 => Some(Self::SignalController),
            13 => Some(Self::SignalPhase),
            14 => Some(Self::ParkingFacility),
            15 => Some(Self::ParkingSpace),
            16 => Some(Self::LaneGroup),
            17 => Some(Self::FacilityBand),
            18 => Some(Self::ParticipantClass),
            19 => Some(Self::AccessRule),
            20 => Some(Self::VehicleProfile),
            21 => Some(Self::ConflictZone),
            22 => Some(Self::CanonicalFrame),
            23 => Some(Self::ParticipantStream),
            24 => Some(Self::RightOfWayPolicySet),
            _ => None,
        }
    }

    /// 道路实体的表序号，车型仅由 LFPS 构造，保留其身份种类代码。
    #[must_use]
    pub const fn network_table_index(self) -> Option<u32> {
        match self {
            Self::VehicleProfile => None,
            _ => Some(
                self.code() as u32
                    - if self.code() > Self::VehicleProfile.code() {
                        2
                    } else {
                        1
                    },
            ),
        }
    }

    /// revision 4 登记中的所有种类都可构造。
    #[must_use]
    pub const fn is_constructible(self) -> bool {
        true
    }

    /// 返回该实体种类的身份类别。
    #[must_use]
    pub const fn category(self) -> EntityCategory {
        match self {
            Self::LaneEdge => EntityCategory::AddressableTopologyEntity,
            _ => EntityCategory::Declaration,
        }
    }

    /// 返回用于规范文本表示和诊断的稳定 ASCII slug。
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::RoadCorridor => "corridor",
            Self::RoadSection => "section",
            Self::AuthoringLane => "lane",
            Self::LaneEdge => "lane-edge",
            Self::Junction => "junction",
            Self::Movement => "movement",
            Self::ManeuverPath => "path",
            Self::ManeuverGate => "gate",
            Self::WaitingZone => "waiting-zone",
            Self::StopLine => "stop-line",
            Self::SignalGroup => "signal-group",
            Self::SignalController => "signal-controller",
            Self::SignalPhase => "signal-phase",
            Self::ParkingFacility => "parking-facility",
            Self::ParkingSpace => "parking-space",
            Self::LaneGroup => "lane-group",
            Self::FacilityBand => "facility-band",
            Self::ParticipantClass => "participant-class",
            Self::AccessRule => "access-rule",
            Self::VehicleProfile => "vehicle-profile",
            Self::ConflictZone => "conflict-zone",
            Self::CanonicalFrame => "canonical-frame",
            Self::ParticipantStream => "participant-stream",
            Self::RightOfWayPolicySet => "right-of-way-policy-set",
        }
    }

    /// 返回构造该实体 Identity v1 原像时必需的字段标签规范序列。
    ///
    /// 返回顺序就是编码顺序；调用者不得排序、去重，也不得从 source map 补入缺失字段。
    #[must_use]
    pub const fn required_tags(self) -> &'static [FieldTag] {
        match self {
            Self::RoadCorridor => &[FieldTag::AuthoringNamespaceId, FieldTag::CorridorKey],
            Self::RoadSection => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::SectionKey,
                FieldTag::RoadCorridorStableId,
            ],
            Self::AuthoringLane => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::LaneKey,
                FieldTag::RoadSectionStableId,
            ],
            Self::LaneEdge => &[FieldTag::AuthoringNamespaceId, FieldTag::LaneEdgeKey],
            Self::Junction => &[FieldTag::AuthoringNamespaceId, FieldTag::JunctionKey],
            Self::Movement => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::MovementKey,
                FieldTag::DirectedEntryApproachKey,
                FieldTag::DirectedExitApproachKey,
                FieldTag::JunctionStableId,
            ],
            Self::ManeuverPath => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::PathKey,
                FieldTag::MovementStableId,
                FieldTag::EntryEdgeStableId,
                FieldTag::ExitEdgeStableId,
            ],
            Self::ManeuverGate => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::ManeuverPathStableId,
                FieldTag::GateKey,
            ],
            Self::WaitingZone => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::ManeuverPathStableId,
                FieldTag::WaitingZoneKey,
            ],
            Self::StopLine => &[FieldTag::AuthoringNamespaceId, FieldTag::StopLineKey],
            Self::SignalGroup => &[FieldTag::AuthoringNamespaceId, FieldTag::SignalGroupKey],
            Self::SignalController => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::SignalControllerKey,
            ],
            Self::SignalPhase => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::SignalControllerStableId,
                FieldTag::PhaseKey,
            ],
            Self::ParkingFacility => {
                &[FieldTag::AuthoringNamespaceId, FieldTag::ParkingFacilityKey]
            }
            Self::ParkingSpace => &[FieldTag::AuthoringNamespaceId, FieldTag::ParkingSpaceKey],
            Self::LaneGroup => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::LaneGroupKey,
                FieldTag::RoadSectionStableId,
            ],
            Self::FacilityBand => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::FacilityBandKey,
                FieldTag::RoadCorridorStableId,
            ],
            Self::ParticipantClass => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::ParticipantClassKey,
            ],
            Self::AccessRule => &[FieldTag::AuthoringNamespaceId, FieldTag::AccessRuleKey],
            Self::VehicleProfile => &[FieldTag::AuthoringNamespaceId, FieldTag::VehicleProfileKey],
            Self::ConflictZone => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::ConflictZoneKey,
                FieldTag::JunctionStableId,
            ],
            Self::CanonicalFrame => &[FieldTag::AuthoringNamespaceId, FieldTag::CanonicalFrameKey],
            Self::ParticipantStream => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::ParticipantStreamKey,
                FieldTag::JunctionStableId,
            ],
            Self::RightOfWayPolicySet => &[
                FieldTag::AuthoringNamespaceId,
                FieldTag::RightOfWayPolicySetKey,
            ],
        }
    }
}

/// Identity v1 字段值的规范编码类别。
///
/// 该枚举只描述值载荷；字段标签、长度和 envelope 仍由 Identity v1 编码规则约束。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FieldEncoding {
    /// 受 Identity v1 文本规则约束的 ASCII 字节。
    Ascii,
    /// 恰好 16 字节的原始 `StableId128`。
    StableId128,
}

/// Identity v1 revision 4 的连续字段标签登记表。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u16)]
pub enum FieldTag {
    /// 实体来源命名空间的标识；实体稳定键在该命名空间内声明。
    AuthoringNamespaceId = 1,
    /// 道路走廊的来源命名空间内稳定键。
    CorridorKey = 2,
    /// 道路区段的来源命名空间内稳定键。
    SectionKey = 3,
    /// 编制车道的来源命名空间内稳定键。
    LaneKey = 4,
    /// 车道图边的显式稳定边键。
    LaneEdgeKey = 5,
    /// 路口的来源命名空间内稳定键。
    JunctionKey = 6,
    /// 机动路径的来源命名空间内稳定键。
    PathKey = 7,
    /// 通行流向的来源命名空间内稳定键。
    MovementKey = 8,
    /// 通行流向进口道的来源命名空间内稳定键。
    DirectedEntryApproachKey = 9,
    /// 通行流向出口道的来源命名空间内稳定键。
    DirectedExitApproachKey = 10,
    /// 机动路径所属通行流向的稳定标识。
    MovementStableId = 11,
    /// 机动路径入口边的稳定标识。
    EntryEdgeStableId = 12,
    /// 机动路径出口边的稳定标识。
    ExitEdgeStableId = 13,
    /// 机动门或等待区所属机动路径的稳定标识。
    ManeuverPathStableId = 14,
    /// 机动门的来源命名空间内稳定键。
    GateKey = 15,
    /// 等待区的来源命名空间内稳定键。
    WaitingZoneKey = 16,
    /// 停止线的来源命名空间内稳定键。
    StopLineKey = 17,
    /// 信号组的来源命名空间内稳定键。
    SignalGroupKey = 18,
    /// 信号控制器的来源命名空间内稳定键。
    SignalControllerKey = 19,
    /// 信号相位所属信号控制器的稳定标识。
    SignalControllerStableId = 20,
    /// 信号相位的来源命名空间内稳定键。
    PhaseKey = 21,
    /// 停车设施的来源命名空间内稳定键。
    ParkingFacilityKey = 22,
    /// 冲突区的来源命名空间内稳定键。
    ConflictZoneKey = 23,
    /// 停车位的来源命名空间内稳定键。
    ParkingSpaceKey = 24,
    /// 车道组的来源命名空间内稳定键。
    LaneGroupKey = 25,
    /// 设施带的来源命名空间内稳定键。
    FacilityBandKey = 26,
    /// 参与者类别的来源命名空间内稳定键。
    ParticipantClassKey = 27,
    /// 准入规则的来源命名空间内稳定键。
    AccessRuleKey = 28,
    /// 车辆配置的来源命名空间内稳定键。
    VehicleProfileKey = 29,
    /// 参与者流的来源命名空间内稳定键。
    ParticipantStreamKey = 30,
    /// 规范坐标框架的来源命名空间内稳定键。
    CanonicalFrameKey = 31,
    /// 编制车道或车道组所属道路区段的稳定标识。
    RoadSectionStableId = 32,
    /// 道路区段或设施带所属道路走廊的稳定标识。
    RoadCorridorStableId = 33,
    /// 通行流向、冲突区或参与者流所属路口的稳定标识。
    JunctionStableId = 34,
    /// 路权策略集的来源命名空间内稳定键。
    RightOfWayPolicySetKey = 35,
}

impl FieldTag {
    /// 按代码升序排列的 35 个字段标签。
    pub const ALL: [Self; 35] = [
        Self::AuthoringNamespaceId,
        Self::CorridorKey,
        Self::SectionKey,
        Self::LaneKey,
        Self::LaneEdgeKey,
        Self::JunctionKey,
        Self::PathKey,
        Self::MovementKey,
        Self::DirectedEntryApproachKey,
        Self::DirectedExitApproachKey,
        Self::MovementStableId,
        Self::EntryEdgeStableId,
        Self::ExitEdgeStableId,
        Self::ManeuverPathStableId,
        Self::GateKey,
        Self::WaitingZoneKey,
        Self::StopLineKey,
        Self::SignalGroupKey,
        Self::SignalControllerKey,
        Self::SignalControllerStableId,
        Self::PhaseKey,
        Self::ParkingFacilityKey,
        Self::ConflictZoneKey,
        Self::ParkingSpaceKey,
        Self::LaneGroupKey,
        Self::FacilityBandKey,
        Self::ParticipantClassKey,
        Self::AccessRuleKey,
        Self::VehicleProfileKey,
        Self::ParticipantStreamKey,
        Self::CanonicalFrameKey,
        Self::RoadSectionStableId,
        Self::RoadCorridorStableId,
        Self::JunctionStableId,
        Self::RightOfWayPolicySetKey,
    ];

    /// 返回写入规范身份字节的稳定 `u16` 字段代码。
    #[must_use]
    pub const fn code(self) -> u16 {
        self as u16
    }

    /// 解析已登记字段代码；未知代码返回 `None`。
    #[must_use]
    pub const fn from_code(code: u16) -> Option<Self> {
        match code {
            1 => Some(Self::AuthoringNamespaceId),
            2 => Some(Self::CorridorKey),
            3 => Some(Self::SectionKey),
            4 => Some(Self::LaneKey),
            5 => Some(Self::LaneEdgeKey),
            6 => Some(Self::JunctionKey),
            7 => Some(Self::PathKey),
            8 => Some(Self::MovementKey),
            9 => Some(Self::DirectedEntryApproachKey),
            10 => Some(Self::DirectedExitApproachKey),
            11 => Some(Self::MovementStableId),
            12 => Some(Self::EntryEdgeStableId),
            13 => Some(Self::ExitEdgeStableId),
            14 => Some(Self::ManeuverPathStableId),
            15 => Some(Self::GateKey),
            16 => Some(Self::WaitingZoneKey),
            17 => Some(Self::StopLineKey),
            18 => Some(Self::SignalGroupKey),
            19 => Some(Self::SignalControllerKey),
            20 => Some(Self::SignalControllerStableId),
            21 => Some(Self::PhaseKey),
            22 => Some(Self::ParkingFacilityKey),
            23 => Some(Self::ConflictZoneKey),
            24 => Some(Self::ParkingSpaceKey),
            25 => Some(Self::LaneGroupKey),
            26 => Some(Self::FacilityBandKey),
            27 => Some(Self::ParticipantClassKey),
            28 => Some(Self::AccessRuleKey),
            29 => Some(Self::VehicleProfileKey),
            30 => Some(Self::ParticipantStreamKey),
            31 => Some(Self::CanonicalFrameKey),
            32 => Some(Self::RoadSectionStableId),
            33 => Some(Self::RoadCorridorStableId),
            34 => Some(Self::JunctionStableId),
            35 => Some(Self::RightOfWayPolicySetKey),
            _ => None,
        }
    }

    /// 返回登记表中的稳定 lowerCamelCase 字段名，供描述符和诊断使用。
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AuthoringNamespaceId => "authoringNamespaceId",
            Self::CorridorKey => "corridorKey",
            Self::SectionKey => "sectionKey",
            Self::LaneKey => "laneKey",
            Self::LaneEdgeKey => "laneEdgeKey",
            Self::JunctionKey => "junctionKey",
            Self::PathKey => "pathKey",
            Self::MovementKey => "movementKey",
            Self::DirectedEntryApproachKey => "directedEntryApproachKey",
            Self::DirectedExitApproachKey => "directedExitApproachKey",
            Self::MovementStableId => "movementStableId",
            Self::EntryEdgeStableId => "entryEdgeStableId",
            Self::ExitEdgeStableId => "exitEdgeStableId",
            Self::ManeuverPathStableId => "maneuverPathStableId",
            Self::GateKey => "gateKey",
            Self::WaitingZoneKey => "waitingZoneKey",
            Self::StopLineKey => "stopLineKey",
            Self::SignalGroupKey => "signalGroupKey",
            Self::SignalControllerKey => "signalControllerKey",
            Self::SignalControllerStableId => "signalControllerStableId",
            Self::PhaseKey => "phaseKey",
            Self::ParkingFacilityKey => "parkingFacilityKey",
            Self::ConflictZoneKey => "conflictZoneKey",
            Self::ParkingSpaceKey => "parkingSpaceKey",
            Self::LaneGroupKey => "laneGroupKey",
            Self::FacilityBandKey => "facilityBandKey",
            Self::ParticipantClassKey => "participantClassKey",
            Self::AccessRuleKey => "accessRuleKey",
            Self::VehicleProfileKey => "vehicleProfileKey",
            Self::ParticipantStreamKey => "participantStreamKey",
            Self::CanonicalFrameKey => "canonicalFrameKey",
            Self::RoadSectionStableId => "roadSectionStableId",
            Self::RoadCorridorStableId => "roadCorridorStableId",
            Self::JunctionStableId => "junctionStableId",
            Self::RightOfWayPolicySetKey => "rightOfWayPolicySetKey",
        }
    }

    /// 返回该字段值在 Identity v1 中必须采用的编码类别。
    #[must_use]
    pub const fn encoding(self) -> FieldEncoding {
        match self {
            Self::MovementStableId
            | Self::EntryEdgeStableId
            | Self::ExitEdgeStableId
            | Self::ManeuverPathStableId
            | Self::SignalControllerStableId
            | Self::RoadSectionStableId
            | Self::RoadCorridorStableId
            | Self::JunctionStableId => FieldEncoding::StableId128,
            _ => FieldEncoding::Ascii,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_v1_constants_match_contract() {
        assert_eq!(IDENTITY_MAGIC, *b"LFID");
        assert_eq!(IDENTITY_ENCODING_VERSION, 1);
        assert_eq!(IDENTITY_REGISTRY_REVISION, 4);
        assert_eq!(STABLE_ID_DOMAIN_PREFIX, b"laneflow.stable-id.v1\0");
    }

    #[test]
    fn entity_registry_matches_identity_v1_contract() {
        let expected = [
            (EntityKind::RoadCorridor, "corridor", &[1, 2][..]),
            (EntityKind::RoadSection, "section", &[1, 3, 33][..]),
            (EntityKind::AuthoringLane, "lane", &[1, 4, 32][..]),
            (EntityKind::LaneEdge, "lane-edge", &[1, 5][..]),
            (EntityKind::Junction, "junction", &[1, 6][..]),
            (EntityKind::Movement, "movement", &[1, 8, 9, 10, 34][..]),
            (EntityKind::ManeuverPath, "path", &[1, 7, 11, 12, 13][..]),
            (EntityKind::ManeuverGate, "gate", &[1, 14, 15][..]),
            (EntityKind::WaitingZone, "waiting-zone", &[1, 14, 16][..]),
            (EntityKind::StopLine, "stop-line", &[1, 17][..]),
            (EntityKind::SignalGroup, "signal-group", &[1, 18][..]),
            (
                EntityKind::SignalController,
                "signal-controller",
                &[1, 19][..],
            ),
            (EntityKind::SignalPhase, "signal-phase", &[1, 20, 21][..]),
            (
                EntityKind::ParkingFacility,
                "parking-facility",
                &[1, 22][..],
            ),
            (EntityKind::ParkingSpace, "parking-space", &[1, 24][..]),
            (EntityKind::LaneGroup, "lane-group", &[1, 25, 32][..]),
            (EntityKind::FacilityBand, "facility-band", &[1, 26, 33][..]),
            (
                EntityKind::ParticipantClass,
                "participant-class",
                &[1, 27][..],
            ),
            (EntityKind::AccessRule, "access-rule", &[1, 28][..]),
            (EntityKind::VehicleProfile, "vehicle-profile", &[1, 29][..]),
            (EntityKind::ConflictZone, "conflict-zone", &[1, 23, 34][..]),
            (EntityKind::CanonicalFrame, "canonical-frame", &[1, 31][..]),
            (
                EntityKind::ParticipantStream,
                "participant-stream",
                &[1, 30, 34][..],
            ),
            (
                EntityKind::RightOfWayPolicySet,
                "right-of-way-policy-set",
                &[1, 35][..],
            ),
        ];

        assert_eq!(EntityKind::ALL.len(), 24);
        assert_eq!(EntityKind::ALL.len(), expected.len());
        for (index, kind) in EntityKind::ALL.into_iter().enumerate() {
            assert_eq!(kind.code(), u16::try_from(index + 1).unwrap());
            assert!(kind.is_constructible());
            let (expected_kind, slug, required_tag_codes) = expected[index];
            assert_eq!(kind, expected_kind);
            assert_eq!(EntityKind::from_code(kind.code()), Some(kind));
            assert_eq!(kind.slug(), slug);
            assert!(kind.slug().bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
            }));
            assert_eq!(kind.required_tags().len(), required_tag_codes.len());
            for (tag, expected_code) in kind.required_tags().iter().zip(required_tag_codes) {
                assert_eq!(tag.code(), *expected_code);
            }
        }
        assert_eq!(EntityKind::from_code(0), None);
        assert_eq!(EntityKind::from_code(25), None);
        assert_eq!(EntityKind::from_code(u16::MAX), None);
        assert_eq!(
            EntityKind::LaneEdge.category(),
            EntityCategory::AddressableTopologyEntity
        );
        assert!(
            EntityKind::ALL
                .into_iter()
                .filter(|kind| *kind != EntityKind::LaneEdge)
                .all(|kind| kind.category() == EntityCategory::Declaration)
        );
    }

    #[test]
    fn required_tags_are_registered_and_strictly_increasing() {
        for kind in EntityKind::ALL {
            let tags = kind.required_tags();
            assert!(!tags.is_empty(), "{}", kind.slug());
            for tag in tags {
                assert_eq!(FieldTag::from_code(tag.code()), Some(*tag));
            }
            assert!(
                tags.windows(2).all(|pair| pair[0].code() < pair[1].code()),
                "{}",
                kind.slug()
            );
        }
    }

    #[test]
    fn field_registry_matches_identity_v1_contract() {
        let expected = [
            (1, "authoringNamespaceId", FieldEncoding::Ascii),
            (2, "corridorKey", FieldEncoding::Ascii),
            (3, "sectionKey", FieldEncoding::Ascii),
            (4, "laneKey", FieldEncoding::Ascii),
            (5, "laneEdgeKey", FieldEncoding::Ascii),
            (6, "junctionKey", FieldEncoding::Ascii),
            (7, "pathKey", FieldEncoding::Ascii),
            (8, "movementKey", FieldEncoding::Ascii),
            (9, "directedEntryApproachKey", FieldEncoding::Ascii),
            (10, "directedExitApproachKey", FieldEncoding::Ascii),
            (11, "movementStableId", FieldEncoding::StableId128),
            (12, "entryEdgeStableId", FieldEncoding::StableId128),
            (13, "exitEdgeStableId", FieldEncoding::StableId128),
            (14, "maneuverPathStableId", FieldEncoding::StableId128),
            (15, "gateKey", FieldEncoding::Ascii),
            (16, "waitingZoneKey", FieldEncoding::Ascii),
            (17, "stopLineKey", FieldEncoding::Ascii),
            (18, "signalGroupKey", FieldEncoding::Ascii),
            (19, "signalControllerKey", FieldEncoding::Ascii),
            (20, "signalControllerStableId", FieldEncoding::StableId128),
            (21, "phaseKey", FieldEncoding::Ascii),
            (22, "parkingFacilityKey", FieldEncoding::Ascii),
            (23, "conflictZoneKey", FieldEncoding::Ascii),
            (24, "parkingSpaceKey", FieldEncoding::Ascii),
            (25, "laneGroupKey", FieldEncoding::Ascii),
            (26, "facilityBandKey", FieldEncoding::Ascii),
            (27, "participantClassKey", FieldEncoding::Ascii),
            (28, "accessRuleKey", FieldEncoding::Ascii),
            (29, "vehicleProfileKey", FieldEncoding::Ascii),
            (30, "participantStreamKey", FieldEncoding::Ascii),
            (31, "canonicalFrameKey", FieldEncoding::Ascii),
            (32, "roadSectionStableId", FieldEncoding::StableId128),
            (33, "roadCorridorStableId", FieldEncoding::StableId128),
            (34, "junctionStableId", FieldEncoding::StableId128),
            (35, "rightOfWayPolicySetKey", FieldEncoding::Ascii),
        ];

        assert_eq!(FieldTag::ALL.len(), expected.len());
        for (index, (tag, (code, name, encoding))) in
            FieldTag::ALL.into_iter().zip(expected).enumerate()
        {
            assert_eq!(code, u16::try_from(index + 1).unwrap());
            assert_eq!(tag.code(), code);
            assert_eq!(FieldTag::from_code(tag.code()), Some(tag));
            assert_eq!(tag.name(), name);
            assert_eq!(tag.encoding(), encoding);
        }
        assert_eq!(FieldTag::from_code(0), None);
        assert_eq!(FieldTag::from_code(36), None);
        assert_eq!(FieldTag::from_code(u16::MAX), None);
    }
}
