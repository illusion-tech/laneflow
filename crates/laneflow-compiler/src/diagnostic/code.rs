/// 稳定诊断代码。
///
/// 对外稳定标识是 [`DiagnosticCode::as_str`] 返回的字符串，不是 Rust 枚举判别值。
/// 枚举为 `non_exhaustive`，调用方必须允许后续版本新增代码。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum DiagnosticCode {
    /// 路权策略未通过输入、绑定或静态语义闭合。
    InvalidPolicy,
    /// 第一方道路编辑编制模型的字段值或闭合构造非法。
    InvalidRoadEditingInput,
    /// size-prefixed 道路编辑来源的 framing、wire、版本或外部身份绑定非法。
    InvalidRoadEditingSource,
    /// 来源模块头字段违反文本或资源约束。
    InvalidSourceHeaderField,
    /// 导入命名空间不是合法外部 token。
    InvalidImportNamespace,
    /// 同一来源模块重复声明相同导入。
    DuplicateImport,
    /// 编译单元包含两个相同 authoring namespace 的模块。
    DuplicateModuleNamespace,
    /// 编译单元内两个模块或同一模块内两份文档声明相同 `sourceDocumentKey`。
    DuplicateSourceDocumentKey,
    /// 来源位置引用的文档未登记在拥有该语义记录的逻辑模块中。
    SourceDocumentOwnershipMismatch,
    /// 显式导入在完整编译单元中没有目标模块。
    UnknownImport,
    /// 一个或多个显式导入边形成循环。
    ImportCycle,
    /// 声明稳定键不是合法外部 token。
    InvalidDeclarationKey,
    /// 同一模块、同一实体种类重复声明稳定键。
    DuplicateDeclaration,
    /// 引用中显式模块命名空间不是合法外部 token。
    InvalidReferenceNamespace,
    /// 引用的目标声明键不是合法外部 token。
    InvalidReferenceKey,
    /// 跨模块引用没有对应的显式导入。
    UnimportedReferenceModule,
    /// 导入闭合后仍找不到引用的目标声明。
    UnknownReferenceTarget,
    /// Identity v1 的显式 ASCII 领域字段违反来源 token 规则。
    InvalidIdentityAsciiField,
    /// 车道图边长度不是满足当前契约的有限 `f64` 米值。
    InvalidLaneEdgeLength,
    /// 基础道路限速不是严格为正的有限 `f64` 米每秒值。
    InvalidLaneEdgeSpeedLimit,
    /// 同一车道图边重复列出相同下游目标。
    DuplicateLaneEdgeSuccessor,
    /// 道路区段或设施带使用未知或类别不匹配的物理设施 token。
    InvalidFacilityKind,
    /// 道路区段没有声明任何编制车道。
    EmptyRoadSectionLanes,
    /// 编制车道没有声明任何车道图边覆盖。
    EmptyAuthoringLaneEdgeChain,
    /// 同一编制车道覆盖链重复引用同一车道图边。
    DuplicateAuthoringLaneEdge,
    /// 道路走廊没有声明任何横断面成员。
    EmptyRoadCorridorElements,
    /// 同一道路走廊的有序横断面重复引用同一成员。
    DuplicateRoadCorridorElement,
    /// 必须进入横断面所有者树的实体没有任何道路走廊父项。
    MissingCrossSectionOwner,
    /// 横断面实体被多个道路走廊拥有。
    MultipleCrossSectionOwners,
    /// 道路走廊的参考道路区段不属于自身有序成员。
    InvalidCorridorReferenceSection,
    /// 编制车道覆盖链中的相邻车道图边没有直接连接。
    DisconnectedAuthoringLaneEdgeChain,
    /// 同一车道图边被多个编制车道覆盖。
    MultipleAuthoringLaneOwners,
    /// 编制车道引用的车道组不属于同一道路区段。
    LaneGroupParentMismatch,
    /// 车道组没有任何编制车道成员。
    EmptyLaneGroup,
    /// 路口没有任何通行流向成员。
    EmptyJunction,
    /// 通行流向没有任何机动路径成员。
    EmptyMovement,
    /// 机动路径完整边序列中的相邻边没有直接连接。
    DisconnectedManeuverPath,
    /// 两条机动路径声明了相同的完整遍历序列。
    DuplicateManeuverPathSequence,
    /// 同一内部边被不同路口排他声明。
    InternalEdgeJunctionConflict,
    /// 同一边同时被声明为路口内部边和任一路口的边界边。
    InternalBoundaryRoleConflict,
    /// 路口显式 approach/internal 集与路径角色或 section-derived 边界不闭合。
    JunctionEdgeSetMismatch,
    /// 机动门引用的转换下标不在拥有路径的合法范围内。
    ManeuverGateTransitionOutOfRange,
    /// 同一机动路径转换重复声明机动门。
    DuplicateManeuverGatePathTransition,
    /// 机动门停止线不位于转换的起始边末端。
    ManeuverGateStopLineMismatch,
    /// 同一车道图边重复声明停止线。
    DuplicateStopLineEdge,
    /// 停止线位于无法形成路径转换的终止边。
    OrphanStopLine,
    /// 非终止边上的停止线未被任何机动门引用。
    UnreferencedStopLine,
    /// 启用入口门的停止线存在没有机动路径覆盖的下游转换。
    MissingManeuverPathCoverage,
    /// 启用入口门的停止线存在没有入口机动门覆盖的候选路径。
    MissingManeuverGateCoverage,
    /// 等待区容量为零。
    InvalidWaitingZoneCapacity,
    /// 等待区引用的入口门或释放门不属于其声明路径。
    WaitingZoneGatePathMismatch,
    /// 等待区入口门没有严格早于释放门。
    InvalidWaitingZoneGateOrder,
    /// 同一机动路径上的两个等待区内部重叠或嵌套。
    OverlappingWaitingZones,
    /// 信号控制器没有任何信号组成员。
    EmptySignalControllerGroups,
    /// 信号控制器没有任何程序相位。
    EmptySignalControllerPhases,
    /// 信号控制器重复列出同一信号组。
    DuplicateSignalControllerGroup,
    /// 同一信号组被多个控制器拥有。
    SignalGroupMultipleControllers,
    /// 信号组没有控制器所有者。
    UnownedSignalGroup,
    /// 信号组没有被任何机动门使用。
    UnusedSignalGroup,
    /// 同一控制器内重复声明相位键。
    DuplicateSignalPhaseKey,
    /// 信号相位持续时间不在可移植正整数范围内。
    InvalidSignalPhaseDuration,
    /// 相位重复定义同一信号组状态。
    DuplicateSignalPhaseGroup,
    /// 相位状态引用不属于所属控制器的信号组。
    UnknownSignalPhaseGroup,
    /// 相位缺少所属控制器的信号组状态。
    MissingSignalPhaseGroup,
    /// 控制器相位周期累计值超过可移植范围。
    SignalCycleDurationOverflow,
    /// 控制器时间偏移不在可移植且小于周期的规范范围内。
    InvalidSignalControllerOffset,
    /// 停车位入口或出口锚点不位于车道图边的严格内部。
    InvalidParkingAnchorProgress,
    /// 停车位矩形几何字段违反有限性、范围或最小尺寸约束。
    InvalidParkingSpaceGeometry,
    /// 停车设施的虚拟容量与入口/出口集合不匹配。
    InvalidParkingFacilityVirtualPool,
    /// 同一停车设施的同一虚拟锚点角色包含重复的规范车道位置。
    DuplicateParkingFacilityVirtualAnchor,
    /// 停车设施既没有显式泊位成员，也没有虚拟容量。
    OrphanParkingFacility,
    /// 参与者类别的单继承链形成循环。
    ParticipantClassInheritanceCycle,
    /// 车辆配置的 IIDM 数值违反领域约束。
    InvalidVehicleProfileValue,
    /// 车辆配置的紧急减速度小于舒适减速度。
    InvalidVehicleProfileDecelerationOrder,
    /// 规范空间几何违反点、线段、长度绑定或覆盖完整性约束。
    InvalidSpatialGeometry,
    /// 不可遍历设施带的规范中心线违反点、长度或 frame 约束。
    InvalidFacilityBandGeometry,
    /// 前车分支成环，走多少圈都不会让开后车分支。
    DivergingBranchNeverClears,
    /// 求分流邻接关系时，搜索经过的边数超出操作资源预算。
    DivergingBranchSearchLimit,
    /// 准入规则没有声明任何参与者类别。
    EmptyAccessRuleParticipantClasses,
    /// 准入规则请求了首版尚未实现的能力。
    AccessCapabilityUnavailable,
    /// 准入规则的法规来源字段违反长度约束。
    InvalidAccessRegulationString,
    /// 同一编译单元中的法规来源法域或版本不一致；比较不看效果，同效果（含
    /// 双 allow）规则同样触发。
    AccessRegulationMismatch,
    /// 规范裁决后仍存在效果相反且完全并列的准入规则。
    AccessRuleAmbiguity,
    /// 编译器构造的规范身份字段不满足 Identity v1 登记表。
    InvalidCanonicalIdentity,
    /// 同一完整规范身份在编译单元中出现多次。
    DuplicateCanonicalIdentity,
    /// 不同完整规范身份派生出相同 StableId128。
    IdentityDigestCollision,
    /// 候选输入或阶段工作集超过显式编译资源配置档。
    CompileLimitExceeded,
    /// 编译器资源账本发现记账缺陷；这是编译器内部错误，换用配置档不能绕过。
    ResourceAccountingDefect,
}

impl DiagnosticCode {
    /// 返回跨渲染语言稳定的代码字符串。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidPolicy => "LF-COMP-POLICY",
            Self::InvalidRoadEditingInput => "LF-COMP-ROAD-EDITING-INPUT",
            Self::InvalidRoadEditingSource => "LF-COMP-ROAD-EDITING-SOURCE",
            Self::InvalidSourceHeaderField => "LF-COMP-SOURCE-HEADER-FIELD",
            Self::InvalidImportNamespace => "LF-COMP-IMPORT-NAMESPACE",
            Self::DuplicateImport => "LF-COMP-DUPLICATE-IMPORT",
            Self::DuplicateModuleNamespace => "LF-COMP-DUPLICATE-MODULE-NAMESPACE",
            Self::DuplicateSourceDocumentKey => "LF-COMP-DUPLICATE-SOURCE-DOCUMENT-KEY",
            Self::SourceDocumentOwnershipMismatch => "LF-COMP-SOURCE-DOCUMENT-OWNERSHIP-MISMATCH",
            Self::UnknownImport => "LF-COMP-UNKNOWN-IMPORT",
            Self::ImportCycle => "LF-COMP-IMPORT-CYCLE",
            Self::InvalidDeclarationKey => "LF-COMP-DECLARATION-KEY",
            Self::DuplicateDeclaration => "LF-COMP-DUPLICATE-DECLARATION",
            Self::InvalidReferenceNamespace => "LF-COMP-REFERENCE-NAMESPACE",
            Self::InvalidReferenceKey => "LF-COMP-REFERENCE-KEY",
            Self::UnimportedReferenceModule => "LF-COMP-UNIMPORTED-REFERENCE-MODULE",
            Self::UnknownReferenceTarget => "LF-COMP-UNKNOWN-REFERENCE-TARGET",
            Self::InvalidIdentityAsciiField => "LF-COMP-IDENTITY-ASCII-FIELD",
            Self::InvalidLaneEdgeLength => "LF-COMP-LANE-EDGE-LENGTH",
            Self::InvalidLaneEdgeSpeedLimit => "LF-COMP-LANE-EDGE-SPEED-LIMIT",
            Self::DuplicateLaneEdgeSuccessor => "LF-COMP-DUPLICATE-LANE-EDGE-SUCCESSOR",
            Self::InvalidFacilityKind => "LF-COMP-FACILITY-KIND",
            Self::EmptyRoadSectionLanes => "LF-COMP-EMPTY-ROAD-SECTION-LANES",
            Self::EmptyAuthoringLaneEdgeChain => "LF-COMP-EMPTY-AUTHORING-LANE-EDGE-CHAIN",
            Self::DuplicateAuthoringLaneEdge => "LF-COMP-DUPLICATE-AUTHORING-LANE-EDGE",
            Self::EmptyRoadCorridorElements => "LF-COMP-EMPTY-ROAD-CORRIDOR-ELEMENTS",
            Self::DuplicateRoadCorridorElement => "LF-COMP-DUPLICATE-ROAD-CORRIDOR-ELEMENT",
            Self::MissingCrossSectionOwner => "LF-COMP-MISSING-CROSS-SECTION-OWNER",
            Self::MultipleCrossSectionOwners => "LF-COMP-MULTIPLE-CROSS-SECTION-OWNERS",
            Self::InvalidCorridorReferenceSection => "LF-COMP-CORRIDOR-REFERENCE-SECTION",
            Self::DisconnectedAuthoringLaneEdgeChain => {
                "LF-COMP-DISCONNECTED-AUTHORING-LANE-EDGE-CHAIN"
            }
            Self::MultipleAuthoringLaneOwners => "LF-COMP-MULTIPLE-AUTHORING-LANE-OWNERS",
            Self::LaneGroupParentMismatch => "LF-COMP-LANE-GROUP-PARENT-MISMATCH",
            Self::EmptyLaneGroup => "LF-COMP-EMPTY-LANE-GROUP",
            Self::EmptyJunction => "LF-COMP-EMPTY-JUNCTION",
            Self::EmptyMovement => "LF-COMP-EMPTY-MOVEMENT",
            Self::DisconnectedManeuverPath => "LF-COMP-DISCONNECTED-MANEUVER-PATH",
            Self::DuplicateManeuverPathSequence => "LF-COMP-DUPLICATE-MANEUVER-PATH-SEQUENCE",
            Self::InternalEdgeJunctionConflict => "LF-COMP-INTERNAL-EDGE-JUNCTION-CONFLICT",
            Self::InternalBoundaryRoleConflict => "LF-COMP-INTERNAL-BOUNDARY-ROLE-CONFLICT",
            Self::JunctionEdgeSetMismatch => "LF-COMP-JUNCTION-EDGE-SET-MISMATCH",
            Self::ManeuverGateTransitionOutOfRange => {
                "LF-COMP-MANEUVER-GATE-TRANSITION-OUT-OF-RANGE"
            }
            Self::DuplicateManeuverGatePathTransition => {
                "LF-COMP-DUPLICATE-MANEUVER-GATE-PATH-TRANSITION"
            }
            Self::ManeuverGateStopLineMismatch => "LF-COMP-MANEUVER-GATE-STOP-LINE-MISMATCH",
            Self::DuplicateStopLineEdge => "LF-COMP-DUPLICATE-STOP-LINE-EDGE",
            Self::OrphanStopLine => "LF-COMP-ORPHAN-STOP-LINE",
            Self::UnreferencedStopLine => "LF-COMP-UNREFERENCED-STOP-LINE",
            Self::MissingManeuverPathCoverage => "LF-COMP-MISSING-MANEUVER-PATH-COVERAGE",
            Self::MissingManeuverGateCoverage => "LF-COMP-MISSING-MANEUVER-GATE-COVERAGE",
            Self::InvalidWaitingZoneCapacity => "LF-COMP-WAITING-ZONE-CAPACITY",
            Self::WaitingZoneGatePathMismatch => "LF-COMP-WAITING-ZONE-GATE-PATH-MISMATCH",
            Self::InvalidWaitingZoneGateOrder => "LF-COMP-WAITING-ZONE-GATE-ORDER",
            Self::OverlappingWaitingZones => "LF-COMP-OVERLAPPING-WAITING-ZONES",
            Self::EmptySignalControllerGroups => "LF-COMP-EMPTY-SIGNAL-CONTROLLER-GROUPS",
            Self::EmptySignalControllerPhases => "LF-COMP-EMPTY-SIGNAL-CONTROLLER-PHASES",
            Self::DuplicateSignalControllerGroup => "LF-COMP-DUPLICATE-SIGNAL-CONTROLLER-GROUP",
            Self::SignalGroupMultipleControllers => "LF-COMP-SIGNAL-GROUP-MULTIPLE-CONTROLLERS",
            Self::UnownedSignalGroup => "LF-COMP-UNOWNED-SIGNAL-GROUP",
            Self::UnusedSignalGroup => "LF-COMP-UNUSED-SIGNAL-GROUP",
            Self::DuplicateSignalPhaseKey => "LF-COMP-DUPLICATE-SIGNAL-PHASE-KEY",
            Self::InvalidSignalPhaseDuration => "LF-COMP-SIGNAL-PHASE-DURATION",
            Self::DuplicateSignalPhaseGroup => "LF-COMP-DUPLICATE-SIGNAL-PHASE-GROUP",
            Self::UnknownSignalPhaseGroup => "LF-COMP-UNKNOWN-SIGNAL-PHASE-GROUP",
            Self::MissingSignalPhaseGroup => "LF-COMP-MISSING-SIGNAL-PHASE-GROUP",
            Self::SignalCycleDurationOverflow => "LF-COMP-SIGNAL-CYCLE-DURATION-OVERFLOW",
            Self::InvalidSignalControllerOffset => "LF-COMP-SIGNAL-CONTROLLER-OFFSET",
            Self::InvalidParkingAnchorProgress => "LF-COMP-PARKING-ANCHOR-PROGRESS",
            Self::InvalidParkingSpaceGeometry => "LF-COMP-PARKING-SPACE-GEOMETRY",
            Self::InvalidParkingFacilityVirtualPool => "LF-COMP-PARKING-FACILITY-VIRTUAL-POOL",
            Self::DuplicateParkingFacilityVirtualAnchor => {
                "LF-COMP-DUPLICATE-PARKING-VIRTUAL-ANCHOR"
            }
            Self::OrphanParkingFacility => "LF-COMP-ORPHAN-PARKING-FACILITY",
            Self::ParticipantClassInheritanceCycle => "LF-COMP-PARTICIPANT-CLASS-CYCLE",
            Self::InvalidVehicleProfileValue => "LF-COMP-VEHICLE-PROFILE-VALUE",
            Self::InvalidVehicleProfileDecelerationOrder => {
                "LF-COMP-VEHICLE-PROFILE-DECELERATION-ORDER"
            }
            Self::InvalidSpatialGeometry => "LF-COMP-SPATIAL-GEOMETRY",
            Self::InvalidFacilityBandGeometry => "LF-COMP-FACILITY-BAND-GEOMETRY",
            Self::DivergingBranchNeverClears => "LF-COMP-DIVERGING-BRANCH-NEVER-CLEARS",
            Self::DivergingBranchSearchLimit => "LF-COMP-DIVERGING-BRANCH-SEARCH-LIMIT",
            Self::EmptyAccessRuleParticipantClasses => "LF-COMP-EMPTY-ACCESS-RULE-CLASSES",
            Self::AccessCapabilityUnavailable => "LF-COMP-ACCESS-CAPABILITY-UNAVAILABLE",
            Self::InvalidAccessRegulationString => "LF-COMP-ACCESS-REGULATION-STRING",
            Self::AccessRegulationMismatch => "LF-COMP-ACCESS-REGULATION-MISMATCH",
            Self::AccessRuleAmbiguity => "LF-COMP-ACCESS-RULE-AMBIGUITY",
            Self::InvalidCanonicalIdentity => "LF-COMP-INVALID-CANONICAL-IDENTITY",
            Self::DuplicateCanonicalIdentity => "LF-COMP-DUPLICATE-CANONICAL-IDENTITY",
            Self::IdentityDigestCollision => "LF-COMP-IDENTITY-DIGEST-COLLISION",
            Self::CompileLimitExceeded => "LF-COMP-RESOURCE-LIMIT",
            Self::ResourceAccountingDefect => "LF-COMP-RESOURCE-ACCOUNTING",
        }
    }
}
