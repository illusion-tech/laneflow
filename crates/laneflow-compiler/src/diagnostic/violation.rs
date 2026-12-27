#[cfg(doc)]
use super::payload::DiagnosticPayload;
/// 第一方道路编辑编制模型拒绝字段值的结构化原因。
///
/// 该诊断发生在来源 buffer 尚未建立时，因此不伪造 wire offset 或文本行列。字段路径由
/// [`DiagnosticPayload::InvalidRoadEditingInput`] 单独携带。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum RoadEditingInputViolation {
    /// 冲突通行段的保护范围未包含所属机动允许的车体。
    InsufficientPassageCoverage {
        /// 所属机动路径的稳定标识。
        path: laneflow_static_contract::ManeuverPathId,
        /// 未得到完整保护的冲突区。
        zone: laneflow_static_contract::ConflictZoneId,
        /// 首个失败的尺寸项目、实值与限值。
        violation: laneflow_static_contract::DimensionError,
    },
    /// token、显示键或来源文本违反统一文本规则。
    InvalidText(SourceTextViolation),
    /// owner-qualified 引用的 key component 数量与目标种类不一致。
    InvalidReferenceDepth {
        /// 目标种类要求的 key component 数量。
        expected: u8,
        /// 实际提供的 key component 数量。
        actual: u8,
    },
    /// 语义要求非空的集合没有成员。
    EmptyCollection,
    /// 单个语义集合超过其固定产品上限。
    CollectionTooLarge {
        /// 该集合允许的成员数上限。
        maximum: u64,
        /// 实际成员数。
        actual: u64,
    },
    /// 唯一集合或所有者向量中出现重复值。
    DuplicateValue,
    /// 浮点字段是 NaN 或正负无穷。
    NonFinite {
        /// 受检浮点值的原始 `f64` IEEE 754 位模式。
        value_bits: u64,
    },
    /// 浮点字段没有严格大于零。
    NotGreaterThanZero {
        /// 受检浮点值的原始 `f64` IEEE 754 位模式。
        value_bits: u64,
    },
    /// 浮点字段小于零。
    LessThanZero {
        /// 受检浮点值的原始 `f64` IEEE 754 位模式。
        value_bits: u64,
    },
    /// 浮点字段落在闭合规范范围之外。
    OutsideInclusiveRange {
        /// 越界浮点值的原始 `f64` IEEE 754 位模式。
        value_bits: u64,
        /// 包含下界的 `f64` IEEE 754 位模式。
        minimum_bits: u64,
        /// 包含上界的 `f64` IEEE 754 位模式。
        maximum_bits: u64,
    },
    /// 多个字段的组合违反闭合 variant 规则。
    InvalidCombination,
    /// 道路机动车型缺少指定构型必需的字段。
    MissingVehicleGeometryField,
    /// 提供的构型代码无法用于当前道路机动车几何求证。
    UnsupportedVehicleConfiguration {
        /// 来源中保留的原始构型代码。
        model: u8,
    },
}

/// 道路编辑 authoring 几何在确定性 numeric freeze 中失败的闭合原因。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum RoadEditingNumericViolation {
    /// 派生出口与固定出口的三维距离未能证实在五毫米内；字段为 binary64 位模式。
    FixedEndConflict {
        /// 原线派生出口的三维坐标。
        derived: [u64; 3],
        /// 作者固定的出口坐标。
        fixed: [u64; 3],
        /// 距离的向外舍入下、上界。
        distance: [u64; 2],
    },
    /// 平顺入口的三维单位切向或水平曲率未能通过接缝门槛。
    SmoothEntryConflict {
        /// 两侧三维单位切向的 binary64 分量，退化时该侧为空。
        directions: [Option<[u64; 3]>; 2],
        /// 两侧水平曲率的 binary64 位模式，退化时该侧为空。
        curvatures: [Option<u64>; 2],
    },
    /// 中间标量或向量结果不是有限值。
    NonFinite,
    /// 冻结运算图命中零除数。
    DivisionByZero,
    /// 平方根输入落在定义域外。
    SquareRootDomain,
    /// source curve 的水平导数在一个确定点为零。
    HorizontalDerivativeZero,
    /// 有界 regularity walk 无法证明整段水平导数非零。
    HorizontalDerivativeNotProvenNonZero,
    /// 量化前坐标超出 canonical `f32` 领域。
    CoordinateOutOfRange,
    /// 深度、方向或误差门槛内无法形成接受的规范折线。
    ApproximationNotConverged,
    /// 两个不同的必需截面量化到同一走廊局部纳米站位。
    IndistinguishableStations,
    /// 开放共享里程的走廊缺少可发布的连续误差证明。
    StationMappingNotProven,
    /// corridor station 不在所选 alignment 区间内。
    StationOutOfRange,
    /// corridor、section、lane、edge 或 facility 的几何所有权不能闭合。
    GeometryTopologyMismatch,
    /// 同一 source curve 相邻 offset 段的端点间隙超过 canonical weld 门槛。
    SourceJoinGapExceeded,
    /// 规范折线包含退化段或不能形成正长度。
    DegenerateCanonicalSegment,
    /// 规范弦或跨边连接超过所选方向档。
    DirectionDiscontinuity,
    /// LaneEdge 冻结长度量化后越出 `100..=10_000_000` mm。
    LaneEdgeLengthOutOfRange,
}
/// size-prefixed 道路编辑来源在受检 reader 边界的闭合失败类别。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum RoadEditingSourceViolation {
    /// buffer 小于读取 size prefix、root offset 与 `LFRE` 所需的最小长度。
    TruncatedFraming,
    /// 四字节 size prefix 与实际尾部长度不完全相等。
    SizePrefixMismatch {
        /// size prefix 声明的字节数。
        declared: u64,
        /// buffer 实际尾部的字节数。
        actual: u64,
    },
    /// size-prefixed FlatBuffer 不带精确 `LFRE` file identifier。
    FileIdentifierMismatch,
    /// verifier 发现一般结构损坏、UTF-8、required field 或 union 不一致。
    MalformedWire,
    /// verifier 命中固定 schema 深度上限，或上限公式无法表示。
    VerifierDepthExceeded,
    /// verifier 命中固定 16 倍 apparent-size 上限，或上限公式无法表示。
    VerifierApparentSizeExceeded,
    /// wire table 数超过调用点剩余 Typed AST record 预算。
    VerifierTableBudgetExceeded,
    /// 来源格式版本与读取器要求的版本不一致。
    UnsupportedFormatVersion {
        /// reader 接受的唯一格式版本。
        expected: u32,
        /// buffer 实际携带的格式版本。
        actual: u32,
    },
    /// verified wire 内的 source-document key 与 wire 外 expected key 不同。
    SourceDocumentKeyMismatch,
    /// verifier 后的字段值违反与第一方 authoring model 共用的闭合语义规则。
    InvalidSemanticValue(RoadEditingInputViolation),
    /// authoring 曲线与 offset 几何不能按冻结数值契约形成规范折线。
    NumericFreeze(RoadEditingNumericViolation),
}

/// 路口显式边集合与路径角色闭包不一致的原因。
///
/// 全部变体只在 `Compiler::compile` 的 HIR 路口阶段产生；显式 approach/internal
/// 集合仅来自道路编辑来源，Synthetic Junction 的两个集合为空，不会触发。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum JunctionEdgeSetViolation {
    /// 显式声明的路口 approach 边不是任何道路区段车道链的成员边
    /// （`Compiler::compile`）。
    ApproachNotSectionDerived,
    /// 显式声明的路口 internal 边同时是某道路区段车道链的成员边
    /// （`Compiler::compile`）。
    InternalIsSectionDerived,
    /// 路口存在显式边集合时，机动路径在路口的边界位边（首/末位）未被声明为
    /// approach（`Compiler::compile`）。
    BoundaryNotDeclaredApproach,
    /// 路口存在显式边集合时，机动路径的内部位边未被声明为 internal
    /// （`Compiler::compile`）。
    InternalNotDeclared,
    /// 显式声明的 internal 边没有被同路口的任何机动路径实际使用
    /// （`Compiler::compile`）。
    DeclaredInternalUnused,
    /// 显式声明的 approach 边被某条机动路径当作内部边使用；内部边声明按车道边
    /// 全局索引比对，不限于同一路径或同一路口（`Compiler::compile`）。
    ApproachClaimedInternal,
    /// 显式声明的 internal 边在车道图中携带后继；路口内部边必须无后继
    /// （`Compiler::compile`）。
    InternalHasSuccessors,
    /// 显式声明的 internal 边被其它边的后继列表引用，且该边已在被内部使用的
    /// 同一路口声明；未在该路口声明或未被任何路径使用的目标边不触发，引用边自身为已声明
    /// 且在其被内部使用的同一路口声明的显式 internal 边（由
    /// `InternalHasSuccessors` 报告）时也不触发——已声明但未被路径使用的引用边
    /// 仍会触发本变体，并伴随 `DeclaredInternalUnused` 与 `InternalHasSuccessors`
    /// （`Compiler::compile`）。
    InternalReferencedBySuccessor,
}

/// 求不出一对分支让开位置的原因（`Compiler::compile`）。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum DivergingBranchFailure {
    /// 前车分支再次驶入自己走过的边，仍没有让开后车分支。
    NeverClears,
    /// 搜索经过的边数超出操作资源预算。
    SearchLimitExceeded {
        /// 预算允许经过的边数。
        limit: u64,
        /// 超出时已经过的边数。
        observed: u64,
    },
}

/// 诊断严重程度。数值顺序同时是规范排序顺序。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
#[non_exhaustive]
pub enum DiagnosticSeverity {
    /// 当前阶段不能提交输出。
    Error = 1,
    /// 输出仍可提交，但调用方应向作者展示的问题。
    Warning = 2,
    /// 不改变成功与否的补充说明。
    Note = 3,
}

/// 来源模块头中由调用方提供的字段。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum SourceHeaderField {
    /// 声明身份使用的 authoring namespace。
    AuthoringNamespaceId,
    /// 与机器路径无关的来源文档键。
    SourceDocumentKey,
    /// 生成器构建标识。
    GeneratorBuildId,
    /// 来源链展示文本。
    Provenance,
}

impl SourceHeaderField {
    /// 返回诊断载荷使用的稳定 lowerCamelCase 字段名。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AuthoringNamespaceId => "authoringNamespaceId",
            Self::SourceDocumentKey => "sourceDocumentKey",
            Self::GeneratorBuildId => "generatorBuildId",
            Self::Provenance => "provenance",
        }
    }
}

/// 等待区诊断中发生约束失败的门角色。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum WaitingZoneGateRole {
    /// 界定等待区起点的入口门。
    Entry,
    /// 界定等待区终点的释放门。
    Release,
}

/// 停车锚点诊断中发生约束失败的连接角色。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum ParkingAnchorRole {
    /// 驶入并提交停车动作前到达的入口锚点。
    Entry,
    /// 离开停车位后重新接入车道图的出口锚点。
    Exit,
    /// 虚拟容量准入池使用的入口锚点。
    VirtualEntry,
    /// 虚拟容量准入池使用的出口锚点。
    VirtualExit,
}

impl ParkingAnchorRole {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::Exit => "exit",
            Self::VirtualEntry => "virtual entry",
            Self::VirtualExit => "virtual exit",
        }
    }
}

/// 停车位矩形几何诊断中的受检字段。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum ParkingGeometryField {
    /// 相对入口边中心线的横向偏移，单位为米。
    LateralOffsetMeters,
    /// 相对入口边正向切线的朝向偏移，单位为弧度。
    HeadingOffsetRadians,
    /// 沿停车朝向的泊位长度，单位为米。
    LengthMeters,
    /// 垂直停车朝向的泊位宽度，单位为米。
    WidthMeters,
}

impl ParkingGeometryField {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::LateralOffsetMeters => "lateralOffsetMeters",
            Self::HeadingOffsetRadians => "headingOffsetRadians",
            Self::LengthMeters => "lengthMeters",
            Self::WidthMeters => "widthMeters",
        }
    }
}

/// 停车位矩形几何字段的结构化失败原因。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum ParkingGeometryViolation {
    /// 输入为 NaN 或正负无穷。
    NotFinite,
    /// 有限输入无法量化到毫米。
    QuantizeFailed,
    /// 量化后的毫米值落在闭包之外。
    OutsideClosedMillimetreRange {
        /// 包含下限，单位为毫米。
        min_mm: u32,
        /// 包含上限，单位为毫米。
        max_mm: u32,
        /// 量化后的实际值，单位为毫米。
        actual_mm: u32,
    },
    /// 量化后横向偏移绝对值落在闭包之外。
    AbsoluteOutsideClosedMillimetreRange {
        /// 绝对值包含下限，单位为毫米。
        min_abs_mm: u32,
        /// 绝对值包含上限，单位为毫米。
        max_abs_mm: u32,
        /// 量化后的绝对值，单位为毫米。
        actual_abs_mm: u32,
    },
    /// 量化并折叠后的朝向不在 `-π <= x < π`。
    OutsideHalfOpenRange {
        /// 包含下界的 `f32` IEEE 754 位模式。
        minimum_inclusive_bits: u32,
        /// 排他上界的 `f32` IEEE 754 位模式。
        maximum_exclusive_bits: u32,
    },
}

/// 规范空间点诊断中使用的坐标轴。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum SpatialAxis {
    /// 规范坐标系的 X 轴。
    X,
    /// 规范坐标系的 Y 轴。
    Y,
    /// 规范坐标系的 Z 轴。
    Z,
}

impl SpatialAxis {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::X => "x",
            Self::Y => "y",
            Self::Z => "z",
        }
    }
}

/// `ConflictZoneRegion` 从编制 binary64 输入冻结为规范 binary32 ring 时的失败原因。
///
/// 全部变体由 `Compiler::compile` 的 HIR 冲突区环冻结产生；冲突区区域仅由道路编辑
/// 来源声明，经 `add_road_editing_module` 进入编译单元。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum ConflictZoneRegionViolation {
    /// 环点数超过固定上限；LFRE 来源的超限环在 `add_road_editing_module` 预检
    /// 即以 `CollectionTooLarge` 拒绝，正常输入不触达本变体（`Compiler::compile`）。
    PointCountExceeded {
        /// 环点数的固定上限。
        maximum: u32,
        /// 实际环点数。
        actual: u32,
    },
    /// 某编制点的指定轴坐标为 NaN 或无穷，含冲突区 region 的 `min_y`/`max_y`
    /// 高度界（此时以 `u32::MAX` 哨兵下标报告）；LFRE 预检已拒绝非有限高度界与
    /// 环点，正常输入不触达本变体（`Compiler::compile`）。
    NonFiniteAuthoringCoordinate {
        /// 违规环点在环中的零基下标；高度界失败时为 `u32::MAX` 哨兵。
        point_index: u32,
        /// 坐标为非有限值的轴。
        axis: SpatialAxis,
        /// 受检坐标的原始 `f64` IEEE 754 位模式。
        value_bits: u64,
    },
    /// 某编制点的指定轴坐标落在规范点分量闭包之外，含冲突区 region 的
    /// `min_y`/`max_y` 高度界（以 `u32::MAX` 哨兵下标报告）；LFRE 预检已按同一
    /// 闭包拒绝越界值，正常输入不触达本变体（`Compiler::compile`）。
    AuthoringCoordinateOutOfRange {
        /// 违规环点在环中的零基下标；高度界失败时为 `u32::MAX` 哨兵。
        point_index: u32,
        /// 坐标越界的轴。
        axis: SpatialAxis,
        /// 越界坐标的原始 `f64` IEEE 754 位模式。
        value_bits: u64,
    },
    /// 高度区间两端量化到 binary32 后不再保持 `min < max`
    /// （`Compiler::compile`）。
    QuantizedHeightOrder {
        /// 量化后高度下界的 `f32` IEEE 754 位模式。
        min_y_bits: u32,
        /// 量化后高度上界的 `f32` IEEE 754 位模式。
        max_y_bits: u32,
    },
    /// 两个编制点量化后完全重合（`Compiler::compile`）。
    DuplicateQuantizedPoint {
        /// 占据该量化位置的环点零基下标之一（相等点排序无下标决胜，不保证
        /// 最早源出现）。
        first_index: u32,
        /// 与其重合的另一环点零基下标；同上，无源序保证。
        duplicate_index: u32,
    },
    /// 量化后有向面积为零，环退化；面积检查先于自交检查，自交但有向面积为零的
    /// 环按本变体报告（`Compiler::compile`）。
    NonPositiveArea,
    /// 环不是简单多边形：非相邻边相交，或共线顶点不严格介于两邻点之间；两类
    /// 同时命中时报共线顶点的边下标（`Compiler::compile`）。
    SelfIntersection {
        /// 相交边对中第一条边的零基下标。
        first_edge: u32,
        /// 相交边对中第二条边的零基下标。
        second_edge: u32,
    },
}

/// 规范空间几何的结构化失败原因。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum SpatialGeometryViolation {
    /// 冲突区环冻结失败，内嵌精确原因（`Compiler::compile`；区域仅来自道路编辑
    /// 来源）。
    InvalidConflictZoneRegion(ConflictZoneRegionViolation),
    /// 同一冲突区被两份区域声明引用（跨模块；同模块重复已被 LFRE 预检拒绝；
    /// `Compiler::compile`，区域仅来自道路编辑来源）。
    DuplicateConflictZoneRegion,
    /// 折线或环的输入点数低于固定下限；正常输入不可达——`add_canonical_frame`
    /// 预检与 LFRE 预检均已拒绝过短输入，本变体为编译侧防御性保留
    /// （`Compiler::compile`）。
    InsufficientPoints {
        /// 折线或环要求的最少点数。
        minimum: u32,
        /// 实际输入点数。
        actual: u32,
    },
    /// 某点的指定轴坐标为 NaN 或无穷（`add_canonical_frame` 预检直接报告；
    /// 编译侧点表冻结的同名分支为防御性保留——两条来源的输入均已保证有限，
    /// `Compiler::compile`）。
    NonFiniteCoordinate {
        /// 违规点在点表中的零基下标。
        point_index: u32,
        /// 坐标为非有限值的轴。
        axis: SpatialAxis,
        /// 受检坐标的原始 `f32` IEEE 754 位模式。
        value_bits: u32,
    },
    /// 某点的指定轴坐标落在规范点分量闭包之外（`add_canonical_frame` 预检直接
    /// 报告；编译侧同名分支为防御性保留——LFRE 点表量化前已按同一闭包受检，
    /// `Compiler::compile`）。
    CoordinateOutOfRange {
        /// 违规点在点表中的零基下标。
        point_index: u32,
        /// 坐标越界的轴。
        axis: SpatialAxis,
        /// 越界坐标的原始 `f32` IEEE 754 位模式。
        value_bits: u32,
        /// 包含下界的 `f32` IEEE 754 位模式。
        minimum_bits: u32,
        /// 包含上界的 `f32` IEEE 754 位模式。
        maximum_bits: u32,
    },
    /// 同一 LaneEdge 被两条车道边几何绑定（`add_canonical_frame` 与
    /// `Compiler::compile` 的 HIR 空间阶段均可达）。
    DuplicateEdgeBinding,
    /// 编译单元已携带车道边几何时，某个 LaneEdge 没有任何几何绑定
    /// （`Compiler::compile` 的 HIR 空间阶段）。
    MissingEdgeBinding,
    /// 已编译 authoring 几何没有携带产生其点表的配置档；正常输入不可达——
    /// synthetic 模块不含编译几何、LFRE 模块在准入时必携带配置档，本变体为
    /// 编译侧防御性保留（`Compiler::compile`）。
    MissingGeometryProfiles,
    /// 同一编译单元内两个已编译 authoring 模块使用了不同配置档。
    GeometryProfileMismatch {
        /// 既有模块几何配置档的精度档代码。
        expected_accuracy_code: u8,
        /// 既有模块几何配置档的方向档代码。
        expected_direction_code: u8,
        /// 冲突模块几何配置档的精度档代码。
        actual_accuracy_code: u8,
        /// 冲突模块几何配置档的方向档代码。
        actual_direction_code: u8,
    },
    /// 已编译点表既没有显式 frame，也不能从合法机动路径推导 frame；机动路径的
    /// 边界边（entry/exit）没有任何几何绑定时同样报告（`Compiler::compile` 的
    /// HIR 空间阶段）。
    MissingCanonicalFrame,
    /// 同一机动路径的 entry 与 exit 没有解析到同一 frame。
    ManeuverPathFrameMismatch,
    /// 共享 internal edge 的 frame 指派与机动路径推导的 frame 冲突：含多条路径
    /// 推导出不同 frame，以及 internal edge 显式绑定的 frame 与路径推导 frame
    /// 不同（`Compiler::compile` 的 HIR 空间阶段）。
    InternalEdgeFrameConflict,
    /// 某 segment 长度小于等于最短 segment 门槛（`Compiler::compile` 的点表
    /// 冻结）。
    DegenerateSegment {
        /// 退化采样段在段表中的零基下标。
        segment_index: u32,
        /// 该段长度的 `f32` IEEE 754 位模式，单位为米。
        length_bits: u32,
        /// 最短段门槛的 `f32` IEEE 754 位模式，单位为米。
        minimum_bits: u32,
    },
    /// 某 segment 单位切向的水平投影长度低于下限，无法支撑正交 frame
    /// （`Compiler::compile` 的点表冻结）。
    DegenerateProjectedUp {
        /// 违规采样段在段表中的零基下标。
        segment_index: u32,
        /// 单位切向水平投影长度的 `f32` IEEE 754 位模式。
        projected_up_bits: u32,
        /// 投影长度下限的 `f32` IEEE 754 位模式。
        minimum_bits: u32,
    },
    /// `f32` 弧长累计溢出或不再严格递增（`Compiler::compile` 的点表冻结）。
    ArcLengthAccumulationFailed {
        /// 累计失败发生的采样段零基下标。
        segment_index: u32,
        /// 失败时累计弧长的 `f32` IEEE 754 位模式，单位为米。
        accumulated_bits: u32,
        /// 当前段长度的 `f32` IEEE 754 位模式，单位为米。
        segment_length_bits: u32,
    },
    /// 声明长度与冻结折线弧长之差超出绝对/相对容差的较大者（`Compiler::compile` 的点表冻结）。
    LengthMismatch {
        /// 准入长度的位模式（synthetic 为 `length_mm / 1_000.0` 换算、道路编辑为
        /// 观测值回读），非源输入的原始字面。
        expected_length_bits: u64,
        /// 冻结折线弧长的 `f32` 位模式（米）；区间端附近的量化可使其越过
        /// 允许区间。
        geometry_length_bits: u32,
        /// 各容差之和的原始 `f64` IEEE 754 位模式，单位为米。
        tolerance_bits: u64,
    },
    /// 相邻关系的两条边解析到不同规范 frame（`Compiler::compile` 的 HIR 空间
    /// 连接校验）。
    ConnectedEdgesUseDifferentFrames,
    /// 前驱边末点与后继边首点的距离超过 join 容差（`Compiler::compile` 的 HIR
    /// 空间连接校验）。
    DiscontinuousJoin {
        /// 前驱末点与后继首点距离的位模式（米；`f32` 计算后提升 `f64` 存储）。
        distance_bits: u64,
        /// join 容差的位模式（米；`f32` 常量提升存储）。
        tolerance_bits: u64,
    },
    /// 相连 edge 最终 `f32` 首尾弦超过所选方向档；仅当任一侧边来自携带几何配置
    /// 档的已编译模块时检查（`Compiler::compile` 的 HIR 空间连接校验）。
    DirectionDiscontinuity {
        /// 前后弦按最大绝对分量缩放后的点积原始 `f64` IEEE 754 位模式（非单位
        /// 向量点积）。
        dot_bits: u64,
        /// 判据左侧（点积平方）的原始 `f64` IEEE 754 位模式。
        lhs_bits: u64,
        /// 判据右侧（方向档余弦平方加权的范数积）的原始 `f64` IEEE 754 位模式。
        rhs_bits: u64,
    },
}

impl WaitingZoneGateRole {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Entry => "entryGate",
            Self::Release => "releaseGate",
        }
    }
}

/// 来源文本字段的有类型失败原因。
///
/// 所有位置与长度都按 UTF-8 原始字节计；ASCII 校验失败后不会把字符索引误报为字节
/// 索引。枚举保持结构化数据，显示文本不是机器契约。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum SourceTextViolation {
    /// 必填字段为空。
    Empty,
    /// UTF-8 字节数超过所选资源配置档的单字符串上限。
    TooLong {
        /// 允许的 UTF-8 字节数上限。
        limit: u64,
        /// 实际观测的 UTF-8 字节数。
        observed: u64,
    },
    /// 指定零基字节位置不是 ASCII。
    NonAscii {
        /// 首个非 ASCII 字节的零基字节位置。
        byte_index: u64,
    },
    /// token 首字节不是 ASCII 字母或数字。
    InvalidFirstByte {
        /// 实际出现的首字节。
        byte: u8,
    },
    /// token 在指定零基位置包含不在允许集合内的 ASCII 字节。
    InvalidTokenByte {
        /// 违规字节在 token 内的零基字节位置。
        byte_index: u64,
        /// 不在允许集合内的 ASCII 字节。
        byte: u8,
    },
    /// 可见文本包含控制字节；空格不属于此错误。
    ControlByte {
        /// 控制字节的零基字节位置。
        byte_index: u64,
        /// 实际出现的控制字节。
        byte: u8,
    },
    /// 来源键包含为限定引用保留的 `::` 分隔符。
    ReservedDelimiter {
        /// `::` 分隔符首字节的零基字节位置。
        byte_index: u64,
    },
}

/// 首版静态准入编译明确拒绝的能力。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum AccessCapability {
    /// 以 `FacilityBand` 作为准入目标。
    FacilityBandTarget,
    /// 带时段窗口的动态准入规则。
    TimeWindows,
}

/// 准入规则组合裁决所在的独立平面。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum AccessPlane {
    /// 车道图边以及展开到边的车道组/道路区段规则。
    Edge,
    /// 保持机动路径身份、不展平为边的规则。
    ManeuverPath,
}

/// 法规来源中受长度约束的字段。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum AccessRegulationField {
    /// 法域。
    Jurisdiction,
    /// 法规版本。
    Version,
    /// 可选来源说明。
    Source,
}
