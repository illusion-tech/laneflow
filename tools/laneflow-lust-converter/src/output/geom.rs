//! 几何修复：SUMO 折线中心线 → Road Editing 曲线程序。
//!
//! 发布几何维持 Balanced2Deg，修复全部落在 converter 发射层，compiler 和 ADR 不动。
//! 外部车道和路口内车道各有一套画法（#1755）：
//!
//! 1. **外部车道逐个折点倒圆**（[`Corners::Rounded`]）：每个折点在它旁边用一段圆弧替换，
//!    圆弧两端与相邻弦相切，回切不超过相邻弦长的 45%。半径取折点处偏离不超过 35 mm 的
//!    最大值，转角约 13° 以上、这样的半径小于约 5 m 时按可发射的约 5 m 取
//!    （`road_fillet_radius_cap`），相邻弦放不下时按回切上限取更小的半径；折点紧邻车道端点、这样的回切放不下可发射的圆弧时，端弦上的
//!    回切可以用到端弦只剩一小段。切点之间严格沿来源弦，车道两端保持自己的端弦方向。转角
//!    不超过 1.2° 的折点原样保留。转角不超过 1.9°、相邻弦又放不下可发射圆弧的折点也
//!    原样保留，来源本身就是密集折线时属于这种情况。
//! 2. **路口内车道平滑重拟合**（[`Corners::Smoothed`]）：方向变化不超过 30° 的折点用
//!    Catmull-Rom 式切向构造 C1 连续的参考曲线，超过 30° 的按 r ≤ 5.0 m 倒圆。
//! 3. **路口内车道跟随外部车道的端向**（[`boundary_clamps`]）：路口内车道接外部车道的
//!    一端取外部车道的端弦方向；两条路口内车道相接处取两侧端弦的角均值。外部车道不因
//!    路口而改向。
//!
//! 两种画法都采样成致密的 Line 链发射：每弦转角 ≤ 1.2°、矢高 ≤ 1 cm、弦长下限 0.105 m，
//! 发射时按 f32 量化后的真实弦逐段预检 HIR 退化段下限（> 0.1 m）和 weld 全角预算
//! （≤ 1.95° < 2°）。
//!
//! 不直接发射三次 Bezier 段的原因：compiler 对 Bezier 的 candidate 验收含“端点切向
//! 对弦”的半角检查（Balanced2Deg 半角 1°，对齐参考 Smooth1Deg 半角 0.5°），细分端点经
//! f32 量化后，在 |坐标| 约 7000 的 LuST 全网上 ulp ≈ 0.49 mm，半径小于约 10 m 的弯道
//! 没有验收窗口，必然 ApproximationNotConverged。Line 段恒在 depth 0 验收，段间只做
//! 全角 weld 检查，致密折线在同样语义下稳定通过。
//!
//! 修复只动切向和内部形状：所有原始端点位置保持不变，maneuver 边界的位置连续性
//! （DiscontinuousJoin）不受影响。

use crate::ModelFault;
use std::collections::{HashMap, HashSet};

pub(crate) mod junction_curve;
pub(crate) mod junction_sweep;
pub(super) mod recovery;

use laneflow_compiler::{GeometryDirectionProfile, road_editing as re};

use crate::{
    Error, Result,
    curve_fault::{ClampSource, CurveFault, TangentSource},
    output::model::{ManeuverPath, SpatialEdge},
    source::{LUST_COMMIT, PINNED_SOURCE_FILES},
    sumo::SUMO_ID_PREFIX,
};

// ---------------------------------------------------------------------------
// 发射层不可行诊断清单（验收重划后的正式交付物，见 #253 G1 补充记录）
// ---------------------------------------------------------------------------

/// 单条 lane 的发射层不可行机制分类。
///
/// 分类规则（与清单渲染和验收测试锁定值一致）：失败 span 的两端切向均为
/// 倒圆预设 → 硬折角倒圆；任一端为边界钳制 → 边界钳制相关；否则 → 内部曲率。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InfeasibilityMechanism {
    HardCornerFillet,
    BoundaryClamp,
    InteriorCurvature,
}

impl InfeasibilityMechanism {
    pub fn label(self) -> &'static str {
        match self {
            InfeasibilityMechanism::HardCornerFillet => "硬折角倒圆",
            InfeasibilityMechanism::BoundaryClamp => "边界钳制相关",
            InfeasibilityMechanism::InteriorCurvature => "纯内部 CR",
        }
    }
}

/// 发射预算裁决（#253 G1 六条件之重新验收；R9 审计拆分）：
/// - `SamplerExhausted`：等 t 与等切向角划分均失败（R6 回溯轮取尽）。
/// - `PreCheckRejected`：质量目标预检拒绝——`CurveFault::SpanTooShort` 和
///   `CurveFault::PiecesTooSharp` 均由 0.105 m **采样质量目标**（非硬下限
///   0.1 m）驱动的候选搜索前预检产生，不构成硬预算无解证明（复审数值反例：
///   预检拒绝的曲线在原点两段划分后通过 sink 与 compiler，见
///   `quality_floor_precheck_is_not_proven_conflict` 与 `tests::witness`）。
///   该反例只否定「预检拒绝即无解」，不证明被拒车道可修：同一见证平移到
///   LuST 规范坐标域四角时量化 weld 超 2°，被 compiler 拒绝（#790 S0）。
/// - `ProvenBudgetConflict`：真必要条件证明。**审计结论：当前发射层无此
///   发射点**（两处候选均为质量目标预检），枚举保留以备未来真证明路径。
/// - `NotBudget`：非预算类失败。
///
/// 与「已归一化（stub 删焊处置记录）」「未支持-未评估（结构性 unsupported
/// fail-closed 于转换前，不进清单）」合为处置口径。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetOutcome {
    NotBudget,
    SamplerExhausted,
    PreCheckRejected,
    ProvenBudgetConflict,
}

impl BudgetOutcome {
    pub fn label(self) -> &'static str {
        match self {
            BudgetOutcome::NotBudget => "非预算裁决",
            BudgetOutcome::SamplerExhausted => "采样候选耗尽",
            BudgetOutcome::PreCheckRejected => "预算预检拒绝",
            BudgetOutcome::ProvenBudgetConflict => "已证预算冲突",
        }
    }
}

/// 一条不可行 lane 的确定性诊断记录。
#[derive(Clone, Debug, PartialEq)]
pub struct InfeasibilityDiagnosis {
    pub lane_id: String,
    /// SUMO 内车道（`sumo:` 前缀后的原始 id 以 `:` 开头）。
    pub is_internal: bool,
    /// 内车道路口 id（`sumo:-<j>_...` → `-<j>`）；非内车道或 id 无法解析为
    /// 整数路口（off-ramp 节点簇）时为 `None`。
    pub junction: Option<String>,
    pub mechanism: InfeasibilityMechanism,
    /// 发射预算裁决（采样候选耗尽 / 已证预算冲突 / 非预算类）。
    pub budget_outcome: BudgetOutcome,
    /// 失败跨段的位置与几何裁决。报错没有指明跨段时为 `None`。
    pub span: Option<SpanDiagnosis>,
}

/// 失败跨段的诊断字段，按清单的列给出。
#[derive(Clone, Debug, PartialEq)]
pub struct SpanDiagnosis {
    /// 跨段在车道内的序号，从 1 起，以及跨段总数。
    pub number: usize,
    pub count: usize,
    pub chord_m: f64,
    /// 质量目标预检给出的单片或平均转角。其余裁决没有这一项。
    pub turn_deg: Option<f64>,
    pub location: Option<String>,
    pub start: TangentSource,
    pub finish: TangentSource,
}

/// 总量基数的千分位分组渲染（清单文本形态与 pinned 基线一致）。
fn thousands_grouped(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.char_indices() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// 占比渲染（`{:.1}%` 口径）：分母为 0 时（通用输入可能没有内车道）
/// 不伪造百分比。
fn percent_of_total(part: usize, base: usize) -> String {
    if base == 0 {
        return "-".to_owned();
    }
    format!("{:.1}%", part as f64 / (base as f64 / 100.0))
}

/// 诊断清单的 junction 归属解析口径（junction 列与总量基数共用，#804
/// 事项 2）：LuST 内车道的 LaneFlow id 为 `sumo:` + `:<head>_<…>` 形态，
/// head 须可解析为整数（LuST junction 数值 id 命名习惯）；非数值 head 的
/// 内车道不归入任何 junction 统计。
pub(crate) fn internal_lane_junction(lane_id: &str) -> Option<String> {
    lane_id
        .strip_prefix(SUMO_ID_PREFIX)
        .filter(|rest| rest.starts_with(':'))
        .and_then(|rest| rest[1..].split('_').next())
        .filter(|head| head.parse::<i64>().is_ok())
        .map(str::to_owned)
}

/// 由 lane id 与发射层报错构造诊断记录（纯函数；收集由调用方持有，
/// 无跨转换全局状态）。`is_internal` 由调用方按正本元数据
/// （`SumoLane::function_internal`）解析（#253 Q6：id 前缀只是 LuST 命名习惯）。
pub(crate) fn classify_infeasible(
    lane_id: &str,
    error: &Error,
    is_internal: bool,
) -> InfeasibilityDiagnosis {
    let (verdict, span) = match error.curve_fault() {
        Some(CurveFault::Span {
            number,
            count,
            chord_m,
            start,
            finish,
            cause,
        }) => {
            let verdict = cause.curve_fault();
            let span = SpanDiagnosis {
                number: *number,
                count: *count,
                chord_m: *chord_m,
                turn_deg: verdict.and_then(CurveFault::precheck_turn_deg),
                location: verdict.and_then(CurveFault::location),
                start: start.clone(),
                finish: finish.clone(),
            };
            (verdict, Some(span))
        }
        verdict => (verdict, None),
    };
    let mechanism = match &span {
        Some(span) => match (&span.start, &span.finish) {
            (TangentSource::Fillet, TangentSource::Fillet) => {
                InfeasibilityMechanism::HardCornerFillet
            }
            (TangentSource::Clamp(_), _) | (_, TangentSource::Clamp(_)) => {
                InfeasibilityMechanism::BoundaryClamp
            }
            _ => InfeasibilityMechanism::InteriorCurvature,
        },
        None => InfeasibilityMechanism::InteriorCurvature,
    };
    let budget_outcome = match verdict {
        Some(CurveFault::SamplingExhausted { .. }) => BudgetOutcome::SamplerExhausted,
        // R9 审计：前两条是质量目标预检（见 sample_cubic 两处注释），不是硬预算无解
        // 证明。相邻弦转角超限由量化终检给出，不是预检；已验收的清单基线
        // （#253 G1）把它计入预检拒绝，固定来源上有 2 条，这里沿用。
        Some(
            CurveFault::SpanTooShort { .. }
            | CurveFault::PiecesTooSharp { .. }
            | CurveFault::WeldBudget { .. },
        ) => BudgetOutcome::PreCheckRejected,
        _ => BudgetOutcome::NotBudget,
    };
    InfeasibilityDiagnosis {
        lane_id: lane_id.to_owned(),
        is_internal,
        junction: internal_lane_junction(lane_id),
        mechanism,
        budget_outcome,
        span,
    }
}

/// 诊断模式的占位输出：为不可发射的 lane 构造首末点直连的占位程序，保持 LaneEdge
/// 全数在场、下游计数不级联。占位曲线不进入 compiler 验收（诊断模式下
/// compiler 阶段被跳过）；预检算术本身未被削弱，失败以上述诊断记录为准。
pub(crate) fn survey_fallback_program(points: &[Vec3]) -> Result<re::RoadEditingCurveProgram> {
    let first = points.first().copied().unwrap_or([0.0; 3]);
    let last = points.last().copied().unwrap_or(first);
    let chord = sub(last, first);
    let end = if norm(chord) > SAMPLE_MIN_CHORD_METERS {
        last
    } else {
        add(first, [DEGENERATE_SEGMENT_METERS, 0.0, 0.0])
    };
    Ok(re::RoadEditingCurveProgram::try_new(
        point3(first)?,
        vec![re::RoadEditingCurveSegment::line(point3(end)?)],
    )?)
}

/// 清单里失败跨段的各列：span、弦长、转角、坐标、两端切向。没有的列写 `?`。
fn span_columns(span: Option<&SpanDiagnosis>) -> [String; 6] {
    let Some(span) = span else {
        return std::array::from_fn(|_| "?".to_owned());
    };
    let or_unknown = |text: Option<String>| text.unwrap_or_else(|| "?".to_owned());
    [
        format!("{}/{}", span.number, span.count),
        format!("{:.4}", span.chord_m),
        or_unknown(span.turn_deg.map(|deg| format!("{deg:.2}"))),
        or_unknown(span.location.clone()),
        span.start.to_string(),
        span.finish.to_string(),
    ]
}

/// 诊断清单的来源声明：实际参与转换的输入 net XML 字节摘要与独立校验状态。
///
/// 摘要对**实际转换所依据的字节**求值（构造点即 xml 入口），清单不可能声称
/// 与输入不符的基线；`verified` 仅当输入经 `verify_source`（checkout revision +
/// pinned digest）走过时为 true。
///
/// 字段私有 + 受控构造器（#253 R2）：外部调用方无法自行构造
/// `verified = true` 的实例——已验证声明只能来自 `prepare_verified_lust_inputs`
/// 或 crate 内 pipeline 的 verify-source 路径，「调用方自我声明已验证」在
/// 类型层面不可能。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportSource {
    /// 实际转换输入的 SHA-256（`sha256:` 前缀十六进制）；入口未持有原始字节
    /// 时为 `None`（渲染标注「未知」）。
    net_digest: Option<String>,
    /// 输入是否经 `verify_source` 独立校验。
    verified: bool,
}

impl ReportSource {
    /// 未持有原始字节的入口（SumoNetwork 结构化入口）的诚实缺省：不声称已校验。
    /// 当前仅单测/fixture 消费；生产 pipeline 的来源声明走 `verified`。
    #[cfg(test)]
    pub fn unverified_unknown() -> Self {
        Self {
            net_digest: None,
            verified: false,
        }
    }

    /// XML 入口的诊断来源声明：实际输入字节摘要 + 未执行独立校验。
    /// 当前仅验收套件（迁入 crate 内的组合入口 helper）消费。
    #[cfg(test)]
    pub(crate) fn xml_unverified(net_digest: String) -> Self {
        Self {
            net_digest: Some(net_digest),
            verified: false,
        }
    }

    /// verify-source 走过的已验证声明（crate 内：pipeline 与
    /// `prepare_verified_lust_inputs`）。
    pub(crate) fn verified(net_digest: String) -> Self {
        Self {
            net_digest: Some(net_digest),
            verified: true,
        }
    }

    /// 实际转换输入的 SHA-256（`sha256:` 前缀十六进制），未持有时为 `None`。
    pub fn net_digest(&self) -> Option<&str> {
        self.net_digest.as_deref()
    }

    /// 输入是否经 `verify_source`（checkout revision + pinned digest）独立校验。
    pub fn is_verified(&self) -> bool {
        self.verified
    }
}

/// pinned 基线参照（`scenario/lust.net.xml`）；清单头以此标注比对目标，
/// 不声称输入即基线。
fn pinned_net_reference() -> (&'static str, &'static str) {
    let pinned = PINNED_SOURCE_FILES
        .iter()
        .find(|file| file.relative_path == "scenario/lust.net.xml")
        .expect("pinned lust.net.xml entry");
    (LUST_COMMIT, pinned.sha256_hex)
}

/// 诊断清单总量基数（#804 事项 2）：占比与总量声明的分母由调用方按实际
/// 输入网络统计传入——pinned LuST 输入下取值与基线一致（渲染逐字节不变），
/// 通用输入下不再冒用 pinned 常量。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SurveyBaseCounts {
    /// 输入网络的 SUMO 内车道（`function="internal"`）总数。
    pub internal_lanes: usize,
    /// 输入网络的 authored 边（非 internal）车道总数。
    pub external_lanes: usize,
    /// 输入网络内车道的属主 junction 总数（与清单 junction 列同一解析
    /// 口径，见 `internal_lane_junction`）。该口径是 LuST 命名约定，
    /// 仅对 pinned LuST 字节输入渲染；其他输入的清单不给出 junction
    /// 计数（范围诚实，#804 评审）。
    pub junctions_with_internal_lanes: usize,
}

/// 确定性诊断清单（验收重划后的正式交付物，见 #253 G1 补充记录）：
/// 同一输入下两次运行的 `rendered` 逐字节一致。
#[derive(Clone, Debug, PartialEq)]
pub struct InfeasibilityReport {
    pub entries: Vec<InfeasibilityDiagnosis>,
    /// 逐字节稳定的 Markdown 渲染（诊断清单交付格式）。
    pub rendered: String,
}

impl InfeasibilityReport {
    /// 普查锁定计数口径（#253 验收锚点）：当前仅验收套件消费。
    #[cfg(test)]
    pub fn total(&self) -> usize {
        self.entries.len()
    }

    /// 普查锁定计数口径：当前仅验收套件消费。
    #[cfg(test)]
    pub fn internal_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_internal).count()
    }

    /// 普查锁定计数口径：当前仅验收套件消费。
    #[cfg(test)]
    pub fn external_count(&self) -> usize {
        self.entries.iter().filter(|e| !e.is_internal).count()
    }

    /// 普查锁定计数口径：当前仅验收套件消费。
    #[cfg(test)]
    pub fn outcome_count(&self, outcome: BudgetOutcome) -> usize {
        self.entries
            .iter()
            .filter(|e| e.budget_outcome == outcome)
            .count()
    }

    /// 内车道子集的机制计数（普查锁定的口径；authored 边不计入）。
    /// 当前仅验收套件消费。
    #[cfg(test)]
    pub fn internal_mechanism_count(&self, mechanism: InfeasibilityMechanism) -> usize {
        self.entries
            .iter()
            .filter(|e| e.is_internal && e.mechanism == mechanism)
            .count()
    }

    /// 普查锁定计数口径：当前仅验收套件消费。
    #[cfg(test)]
    pub fn junction_count(&self) -> usize {
        self.entries
            .iter()
            .filter_map(|e| e.junction.as_ref())
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }

    /// 由诊断记录渲染确定性 Markdown 清单；`weld_records` 为 stub 删焊处置
    /// 记录（已归一化类），渲染为附录随清单落出（G1 可追溯）。`base` 为总量
    /// 基数（#804 事项 2）：占比分母按实际输入网络统计传入，pinned LuST
    /// 输入下与基线逐字节一致。
    pub fn render(
        entries: Vec<InfeasibilityDiagnosis>,
        source: ReportSource,
        weld_records: &[crate::convert::junction::StubWeldRecord],
        base: SurveyBaseCounts,
        direction: GeometryDirectionProfile,
    ) -> Self {
        let internal = entries.iter().filter(|e| e.is_internal).count();
        let external = entries.len() - internal;
        let internal_mechanism = |m: InfeasibilityMechanism| {
            entries
                .iter()
                .filter(|e| e.is_internal && e.mechanism == m)
                .count()
        };
        let hard = internal_mechanism(InfeasibilityMechanism::HardCornerFillet);
        let clamp = internal_mechanism(InfeasibilityMechanism::BoundaryClamp);
        let cr = internal_mechanism(InfeasibilityMechanism::InteriorCurvature);
        let junctions = entries
            .iter()
            .filter_map(|e| e.junction.as_ref())
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let mut out = String::new();
        out.push_str("# LuST 发射层不可行诊断清单\n\n");
        let (pinned_commit, pinned_digest) = pinned_net_reference();
        // junction 统计口径（LuST 数值 id 命名约定）的适用选择子：输入字节
        // 即 pinned LuST（net digest 相等）。选择子是输入字节身份，与来源
        // 校验状态无关（#804 评审）——未验证入口喂 pinned 字节同样适用。
        let is_pinned_input =
            source.net_digest() == Some(format!("sha256:{pinned_digest}").as_str());
        out.push_str(&format!(
            "- 基线参照：pinned LuST v2.0 @ `{pinned_commit}`；`scenario/lust.net.xml`

              pinned digest `sha256:{pinned_digest}`。
"
        ));
        match source.net_digest() {
            Some(digest) => out.push_str(&format!(
                "- 本次转换输入 net XML 摘要：`{digest}`（对实际参与转换的字节求值）。
"
            )),
            None => out.push_str(
                "- 本次转换输入 net XML 摘要：未知（入口未持有原始字节）。
",
            ),
        }
        match source.net_digest() {
            Some(digest) => {
                let pinned = format!("sha256:{pinned_digest}");
                if digest == pinned {
                    out.push_str(
                        "- 与 pinned 比对：一致（输入为 pinned 基线字节）。
",
                    );
                } else {
                    out.push_str(
                        "- 与 pinned 比对：不一致（输入不是 pinned 基线字节）。
",
                    );
                }
            }
            None => out.push_str(
                "- 与 pinned 比对：未知（无输入摘要）。
",
            ),
        }
        if source.is_verified() {
            out.push_str(
                "- 来源校验：verify-source 已通过（checkout revision + pinned digest）。
",
            );
        } else {
            out.push_str(
                "- 来源校验：未执行独立 verify-source；输入摘要针对实际转换的字节，\
                 verify-source 校验磁盘 checkout（见 `laneflow_lust_converter::verify_source`），\
                 两者互补，未校验输入不声称已校验。
",
            );
        }
        out.push_str("- 语义：发射层（CR 平滑 + 边界钳制 + 倒圆 + 采样）在本套验收常数\n");
        out.push_str("  （Balanced2Deg 全角 2°、HIR 退化段 0.1 m、发射弦长下限 0.105 m、\n");
        out.push_str("  f32 端点量化）下无法给出可发射几何的 lane 全集；逐条含 span、弦长、\n");
        out.push_str("  单片/均转角、坐标、切向来源与机制分类。\n");
        if direction == GeometryDirectionProfile::Compact5Deg {
            out.push_str("- 本次恢复和交付选用 Compact5Deg 全角 5°。上述诊断记录原始 2° 发射的失败，最终恢复以整分量编译和 LFCA 读回为准。\n");
        }
        out.push_str(
            "- 生成：converter 诊断模式（`TopologyConvertOptions::emit_infeasibility_report`）；\n",
        );
        out.push_str("  同一基线下两次运行本清单逐字节一致。\n\n");
        out.push_str("## 总量\n\n");
        out.push_str("| 类别 | 不可行 | 基数 | 占比 |\n| --- | ---: | ---: | ---: |\n");
        out.push_str(&format!(
            "| SUMO 内车道（自动生成） | {internal} | {} | {} |\n",
            thousands_grouped(base.internal_lanes),
            percent_of_total(internal, base.internal_lanes)
        ));
        out.push_str(&format!(
            "| authored 边（external） | {external} | {} | {} |\n",
            thousands_grouped(base.external_lanes),
            percent_of_total(external, base.external_lanes)
        ));
        let total_lanes = base.internal_lanes + base.external_lanes;
        out.push_str(&format!(
            "| **合计** | **{}** | {} | {} |\n\n",
            entries.len(),
            thousands_grouped(total_lanes),
            percent_of_total(entries.len(), total_lanes)
        ));
        let exhausted = entries
            .iter()
            .filter(|e| e.budget_outcome == BudgetOutcome::SamplerExhausted)
            .count();
        let proven = entries
            .iter()
            .filter(|e| e.budget_outcome == BudgetOutcome::ProvenBudgetConflict)
            .count();
        let precheck = entries
            .iter()
            .filter(|e| e.budget_outcome == BudgetOutcome::PreCheckRejected)
            .count();
        out.push_str(&format!(
            "- 发射预算裁决分布（G1 重新验收口径；采样候选耗尽 = 等 t 与等切向角划分均失败；\
             预算预检拒绝 = 0.105 m 采样质量目标的候选搜索前预检，非硬预算无解证明（R9 审计）；\
             已证预算冲突 = 真必要条件证明，当前发射层无此发射点）：采样候选耗尽 {exhausted}、\
             预算预检拒绝 {precheck}、已证预算冲突 {proven}、非预算类 {}。
",
            entries.len() - exhausted - precheck - proven
        ));
        if is_pinned_input || base.internal_lanes == 0 {
            // pinned 字节输入（或无内车道）：数值 id 口径（与清单 junction
            // 列同口径），基线字节锁定。
            out.push_str(&format!(
                "- 内车道不可行遍布 **{junctions} 个 junction**（XML 有内车道的 junction 共 {} 个）。
",
                thousands_grouped(base.junctions_with_internal_lanes)
            ));
        } else {
            // 非 pinned 字节输入：junction 统计口径是 LuST 命名约定，对
            // 其他输入可能失真——不给出计数，声明不适用（范围诚实，#804
            // 评审）。
            out.push_str(
                "- 内车道 junction 统计按 LuST 数值 id 口径，仅 pinned LuST 输入适用；本输入不适用。\n",
            );
        }
        out.push_str(&format!(
            "- 内车道失败机制分布（两端均倒圆 → 硬折角倒圆；任一端边界钳制 → 边界钳制相关；\
             否则 → 纯内部 CR；authored 边不计入）：硬折角倒圆 {hard}、边界钳制相关 {clamp}、\
             纯内部 CR {cr}。

"
        ));
        out.push_str("## 全量清单（逐条诊断）\n\n");
        out.push_str("| # | lane | 类别 | junction | 机制 | 预算裁决 | span | chord(m) | 单片/均转(°) | 坐标 | start 切向 | finish 切向 |\n");
        out.push_str(
            "| ---: | --- | --- | --- | --- | --- | --- | ---: | ---: | --- | --- | --- |\n",
        );
        for (index, e) in entries.iter().enumerate() {
            let i = index + 1;
            let [span, chord, turn, coord, start, finish] = span_columns(e.span.as_ref());
            let cls = if e.is_internal {
                "SUMO 内车道"
            } else {
                "authored 边"
            };
            let junction =
                e.junction
                    .as_deref()
                    .unwrap_or(if e.is_internal { "(节点簇)" } else { "-" });
            out.push_str(&format!(
                "| {i} | `{}` | {cls} | {junction} | {} | {} | {span} | {chord} | {turn} | ({coord}) | {start} | {finish} |\n",
                e.lane_id,
                e.mechanism.label(),
                e.budget_outcome.label(),
            ));
        }
        let welded = weld_records
            .iter()
            .filter(|record| {
                record.disposition == crate::convert::junction::StubWeldDisposition::Welded
            })
            .count();
        out.push_str("\n## 点状 stub 删焊处置（已归一化 / 拒绝保留）\n\n");
        out.push_str(&format!(
            "规则版本 `{}`（G1 issuecomment-5901846033 六条件）；阈值（实际常量）：\
             位移 ≤ {} m、形状局部性 ≤ {} m、共享 join 间隙 ≤ {} m。焊接为全局入口端点改写，\
             共享入口关联穿越已逐条重验；拒绝保留类不删 stub、原始连接走正常穿越。\
             共 {} 条（已归一化 {} / 拒绝保留 {}）。\n\n",
            crate::convert::junction::STUB_WELD_RULE_VERSION,
            crate::convert::junction::STUB_WELD_MAX_DISPLACEMENT_M,
            crate::convert::junction::STUB_WELD_MAX_LOCALITY_M,
            crate::convert::junction::STUB_WELD_JOIN_GAP_M,
            weld_records.len(),
            welded,
            weld_records.len() - welded
        ));
        out.push_str("| stub lane | 入口 | 出口 | junction | 位移(m) | span(m) | shape长(m) | 局部性(m) | 受控 | 共享穿越 | 处置 |\n");
        out.push_str("| --- | --- | --- | --- | ---: | ---: | ---: | ---: | --- | ---: | --- |\n");
        for record in weld_records {
            out.push_str(&format!(
                "| `{}` | `{}` | `{}` | `{}` | {:.4} | {:.4} | {:.4} | {:.4} | {} | {} | {} |\n",
                record.stub_lane_id,
                record.entry_lane_id,
                record.exit_lane_id,
                record.junction_id,
                record.displacement_m,
                record.span_m,
                record.shape_len_m,
                record.locality_m,
                if record.controlled { "是" } else { "否" },
                record.shared_traversal_count,
                record.disposition.label(),
            ));
        }
        out.push_str(
            "\n未支持-未评估：结构性 unsupported（如 stub 门控未过、控制语义检查）\
                      fail-closed 于转换之前，不产生清单条目。\n",
        );
        Self {
            entries,
            rendered: out,
        }
    }
}

/// 零长内部 lane 的合成微段长度（米）：取采样弦长下限（> HIR 冻结的
/// 0.1 m 退化段下限，`SPATIAL_MIN_SEGMENT_LENGTH_METERS`），方向取边界钳制，
/// 方向连续性由构造保证。
const DEGENERATE_SEGMENT_METERS: f64 = SAMPLE_MIN_CHORD_METERS;

/// 路口内车道的软/硬折点分界（度）：≤ 30° 视为连接曲线的取样点，走平滑；> 30° 走倒圆。
/// 外部车道不分软硬，见 [`Corners`]。
const SOFT_KINK_MAX_DEG: f64 = 30.0;
/// 倒圆半径上限（米，G1 修订冻结值）。
const FILLET_RADIUS_MAX_METERS: f64 = 5.0;
/// 倒圆单点最大偏离预算（米，G1 修订 issuecomment-5853823447：「偏离原折点
/// ≤ 5.0 m」）。半径选值受其约束 r ≤ 5/(sec(θ/2)−1)，构造出的 cubic 另做
/// 数值校验（#253 R7）。
///
/// 口径：预算在**参考 cubic** 上以本常量强制执行（终检取 cubic 到原折点的
/// 最近距离）。最终量化折线因 f32 端点量化可在参考值上叠加 ≤ 约 0.5 mm 的
/// 量化噪声（120° 参考 cubic 实测 gap 5.000 m → 量化折线 5.000255 m，
/// |坐标| ~7300 时 ulp ≈ 0.49 mm）——这是验收算术的固有粒度，不视为预算
/// 违反；若未来要求预算约束离散终态，需在选值时预留量化余量。
const FILLET_DEVIATION_MAX_METERS: f64 = 5.0;
/// 偏离校验数值扫描的均匀采样数（构造期一次，确定性）。
const FILLET_DEVIATION_SAMPLES: usize = 256;
/// 单侧回切占相邻弦长比例上限，防止相邻倒圆互相吞没中间弦。
const FILLET_CUTBACK_FRACTION: f64 = 0.45;
/// 外部车道上转角不超过这个值的折点原样保留为折线顶点：它本身就是合格的规范折线接点。
/// 转角在这个值和 [`WELD_SAFE_TURN_RAD`] 之间时，放得下圆弧就倒圆，放不下也原样保留。
const JOINT_MAX_TURN_RAD: f64 = SAMPLE_MAX_TURN_RAD;
/// 外部车道折点处的圆弧离来源折点的目标距离（米）：在这个距离内半径取得尽量大，车道
/// 方向的变化尽量平缓。比到达位置的 50 mm 上限少 15 mm，留给圆弧采样成直线段的矢高
/// （[`SAMPLE_MAX_SAGITTA_METERS`]）和坐标量化。
const ROAD_FILLET_DEVIATION_METERS: f64 = 0.035;
/// 外部车道倒圆圆弧每一段的最短弧长（米）：比采样弦长下限多 1%，留给弧长估计的误差。
const ROAD_FILLET_PIECE_METERS: f64 = 1.01 * SAMPLE_MIN_CHORD_METERS;
/// 直线判定阈值（弧度）：两端切向与弦的方向差均小于此值时直接发单条 `Line`。
const STRAIGHT_EPS_RAD: f64 = 1e-6;
/// 钳制方向与弦方向夹角超过 90° 时放弃钳制（回退自然弦向），避免 Bezier 打圈。
const CLAMP_GUARD_RAD: f64 = std::f64::consts::FRAC_PI_2;

type Vec3 = [f64; 3];

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: Vec3, s: f64) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm(a: Vec3) -> f64 {
    dot(a, a).sqrt()
}

/// 单位化；近零向量返回 `None`。
fn unit(a: Vec3) -> Option<Vec3> {
    let len = norm(a);
    (len > 1e-12).then(|| scale(a, 1.0 / len))
}

/// 两个单位向量的夹角（弧度）。
fn angle_rad(u: Vec3, v: Vec3) -> f64 {
    libm::acos(dot(u, v).clamp(-1.0, 1.0))
}

/// 角均值：单位向量和的方向。近对径（和近零）时回退到 `fallback`。
fn mean_dir(a: Vec3, b: Vec3, fallback: Vec3) -> Vec3 {
    unit(add(a, b)).unwrap_or(fallback)
}

fn point3(value: Vec3) -> Result<re::RoadEditingPoint3> {
    Ok(re::RoadEditingPoint3::try_new(
        value[0], value[1], value[2],
    )?)
}

// ---------------------------------------------------------------------------
// 路口内车道的端向钳制
// ---------------------------------------------------------------------------

/// maneuver 边界端点切向钳制表，按 LaneEdge id 索引。
#[derive(Default)]
pub(crate) struct BoundaryClamps {
    /// 首点切向钳制（单位方向）。
    start: HashMap<String, Vec3>,
    /// 末点切向钳制（单位方向）。
    finish: HashMap<String, Vec3>,
    /// 首点钳制的产生机制（fail-closed 诊断用）。
    start_source: HashMap<String, ClampSource>,
    /// 末点钳制的产生机制（fail-closed 诊断用）。
    finish_source: HashMap<String, ClampSource>,
    /// 外部车道首点所接路口内车道的端弦方向（多条时取角均值）。
    junction_start: HashMap<String, Vec3>,
    /// 外部车道末点所接路口内车道的端弦方向（多条时取角均值）。
    junction_finish: HashMap<String, Vec3>,
}

impl BoundaryClamps {
    pub(crate) fn at_start(&self, edge_id: &str) -> Option<Vec3> {
        self.start.get(edge_id).copied()
    }

    pub(crate) fn at_finish(&self, edge_id: &str) -> Option<Vec3> {
        self.finish.get(edge_id).copied()
    }

    /// 外部车道首点所接路口内车道的方向。外部车道自身不因它改向；共享走廊据此判断
    /// 车道端部能否留在走廊内。
    pub(crate) fn junction_at_start(&self, edge_id: &str) -> Option<Vec3> {
        self.junction_start.get(edge_id).copied()
    }

    /// 外部车道末点所接路口内车道的方向，含义同 [`Self::junction_at_start`]。
    pub(crate) fn junction_at_finish(&self, edge_id: &str) -> Option<Vec3> {
        self.junction_finish.get(edge_id).copied()
    }

    pub(crate) fn source_at_start(&self, edge_id: &str) -> Option<&ClampSource> {
        self.start_source.get(edge_id)
    }

    pub(crate) fn source_at_finish(&self, edge_id: &str) -> Option<&ClampSource> {
        self.finish_source.get(edge_id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Side {
    Start,
    Finish,
}

/// 折线首/末端的非零弦方向（跳过重复点）；全部退化时返回 `None`。
fn end_chord_dir(points: &[Vec3], side: Side) -> Option<Vec3> {
    match side {
        Side::Start => points.windows(2).find_map(|w| unit(sub(w[1], w[0]))),
        Side::Finish => points.windows(2).rev().find_map(|w| unit(sub(w[1], w[0]))),
    }
}

/// 从 maneuver 路径的完整边序列收集边界钳制。
///
/// 外部车道（路径的入口边和出口边）不设钳制：两端保持自身端弦方向，不因所接的路口
/// 改向。钳制只落在路口内车道的端点上。对每个有序相邻对 (a, b)，候选目标为：
/// - 一侧是外部车道：该外部车道在接点处的端弦方向；
/// - 两侧都是路口内车道：a 末弦与 b 首弦的角均值；
/// - 两侧都是外部车道：没有目标，两条车道各自保持原方向。
///
/// 随后对路口内车道的每个端点：
/// - 扇出端（出现在多个对中）：钳制 = 全部候选的角均值；
/// - 独占端（只出现在一个对中）：跟随对端钳制值（对端扇出时）或候选目标（对端独占或
///   是外部车道时），保证每一对的两侧方向严格相等，边界跳变 ≈ 0。
pub(crate) fn boundary_clamps(
    paths: &[ManeuverPath],
    curve_by_edge: &HashMap<&str, &SpatialEdge>,
) -> Result<BoundaryClamps> {
    // 1. 去重后的有序相邻对。
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut external: HashSet<&str> = HashSet::new();
    for path in paths {
        external.insert(path.entry_edge_id.as_str());
        external.insert(path.exit_edge_id.as_str());
        let mut chain: Vec<&str> = Vec::with_capacity(path.internal_edge_ids.len() + 2);
        chain.push(path.entry_edge_id.as_str());
        chain.extend(path.internal_edge_ids.iter().map(String::as_str));
        chain.push(path.exit_edge_id.as_str());
        for window in chain.windows(2) {
            if seen.insert((window[0], window[1])) {
                pairs.push((window[0], window[1]));
            }
        }
    }

    // 2. 每个对的候选目标方向。
    let chord = |edge_id: &str, side: Side| -> Result<Option<Vec3>> {
        let spatial = curve_by_edge.get(edge_id).ok_or_else(|| {
            ModelFault::LaneCenterlineMissing.at(
                [edge_id.to_string()],
                format!("maneuver path edge {edge_id:?} has no spatial centerline"),
            )
        })?;
        Ok(end_chord_dir(&spatial.centerline.points, side))
    };
    let mut targets: Vec<Option<Vec3>> = Vec::with_capacity(pairs.len());
    let mut junction_sides: HashMap<(&str, Side), Vec3> = HashMap::new();
    for &(a, b) in &pairs {
        let ua = chord(a, Side::Finish)?;
        let ub = chord(b, Side::Start)?;
        // 外部车道端点记下对侧车道的端弦方向，同一端接多条时累加，最后取单位方向。
        for (end, facing) in [((a, Side::Finish), ub), ((b, Side::Start), ua)] {
            if let Some(facing) = facing.filter(|_| external.contains(end.0)) {
                let sum = junction_sides.entry(end).or_insert([0.0; 3]);
                *sum = add(*sum, facing);
            }
        }
        targets.push(match (external.contains(a), external.contains(b)) {
            (true, true) => None,
            // 外部车道自身没有弦向（全部点重合）时，退回路口内车道的弦向。
            (true, false) => ua.or(ub),
            (false, true) => ub.or(ua),
            // 一侧零长（如 LuST 的 15 条点状内部 lane）时没有自有弦向，
            // 取非零侧弦向为目标——零长边的合成微段将沿该方向发出，边界自然对齐。
            (false, false) => match (ua, ub) {
                (Some(ua), Some(ub)) => Some(mean_dir(ua, ub, ub)),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            },
        });
    }

    // 3. 路口内车道的端点 → 对索引。
    let mut ends: HashMap<(String, Side), Vec<usize>> = HashMap::new();
    for (index, &(a, b)) in pairs.iter().enumerate() {
        if !external.contains(a) {
            ends.entry((a.to_owned(), Side::Finish))
                .or_default()
                .push(index);
        }
        if !external.contains(b) {
            ends.entry((b.to_owned(), Side::Start))
                .or_default()
                .push(index);
        }
    }

    // 4. 扇出端先定：全部候选的角均值。
    let mut clamp_of: HashMap<(String, Side), Vec3> = HashMap::new();
    let mut source_of: HashMap<(String, Side), ClampSource> = HashMap::new();
    for (key, pair_indices) in &ends {
        if pair_indices.len() > 1 {
            let dirs: Vec<Vec3> = pair_indices
                .iter()
                .filter_map(|&index| targets[index])
                .collect();
            if let Some(first) = dirs.first().copied() {
                let sum = dirs.iter().skip(1).fold(first, |acc, d| add(acc, *d));
                clamp_of.insert(key.clone(), unit(sum).unwrap_or(first));
                source_of.insert(
                    key.clone(),
                    ClampSource::FanOutMean(
                        pair_indices
                            .iter()
                            .map(|&index| {
                                let (a, b) = pairs[index];
                                format!("{a}->{b}")
                            })
                            .collect(),
                    ),
                );
            }
        }
    }

    // 5. 独占端跟随：对端扇出则取对端钳制（严格相等），否则取候选目标。
    for (key, pair_indices) in &ends {
        if pair_indices.len() != 1 || clamp_of.contains_key(key) {
            continue;
        }
        let index = pair_indices[0];
        let (a, b) = pairs[index];
        let partner = match key.1 {
            Side::Start => (a.to_owned(), Side::Finish),
            Side::Finish => (b.to_owned(), Side::Start),
        };
        let from_partner = clamp_of.get(&partner).copied();
        let value = from_partner.or(targets[index]);
        if let Some(dir) = value {
            clamp_of.insert(key.clone(), dir);
            // 跟随对端时继承对端已解析的产生机制（对端值已定，其机制描述同样
            // 适用于本端），诊断信息直接指向根因（如共享边界的扇出均值）。
            source_of.insert(
                key.clone(),
                match from_partner {
                    Some(_) => source_of
                        .get(&partner)
                        .cloned()
                        .unwrap_or(ClampSource::PartnerFollow(partner.0)),
                    None if external.contains(partner.0.as_str()) => {
                        ClampSource::ExternalLane(partner.0)
                    }
                    None => ClampSource::PairTarget,
                },
            );
        }
    }

    let mut clamps = BoundaryClamps::default();
    for ((edge_id, side), sum) in junction_sides {
        if let Some(dir) = unit(sum) {
            match side {
                Side::Start => clamps.junction_start.insert(edge_id.to_owned(), dir),
                Side::Finish => clamps.junction_finish.insert(edge_id.to_owned(), dir),
            };
        }
    }
    for ((edge_id, side), dir) in clamp_of {
        let source = source_of.remove(&(edge_id.clone(), side));
        match side {
            Side::Start => {
                clamps.start.insert(edge_id.clone(), dir);
                if let Some(source) = source {
                    clamps.start_source.insert(edge_id, source);
                }
            }
            Side::Finish => {
                clamps.finish.insert(edge_id.clone(), dir);
                if let Some(source) = source {
                    clamps.finish_source.insert(edge_id, source);
                }
            }
        }
    }
    Ok(clamps)
}

// ---------------------------------------------------------------------------
// 单条中心线的曲线修复（折点的两种画法）
// ---------------------------------------------------------------------------

/// 折点的处理方式，由来源折线的性质决定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Corners {
    /// 外部车道：来源折线是道路走向，弦本身是直线。每个折点在两侧各回切一小段，
    /// 中间画圆弧；回切点之间严格沿来源弦。
    Rounded,
    /// 路口内车道：来源折线是连接曲线的取样点。不超过 30° 的折点由平滑曲线穿过，
    /// 更大的折点倒圆。
    Smoothed,
}

impl Corners {
    pub(crate) fn of(external_lane: bool) -> Self {
        if external_lane {
            Self::Rounded
        } else {
            Self::Smoothed
        }
    }
}

#[derive(Clone)]
struct Node {
    point: Vec3,
    /// 预设切向（单位方向）：倒圆切点和原样保留的折线顶点使用；平滑穿过的折点为
    /// `None`（取 CR 方向）。
    prescribed: Option<Vec3>,
}

struct Span {
    from: Node,
    to: Node,
    /// 倒圆弧段的控制柄长度；非弧段为 `None`。
    arc_handle: Option<f64>,
}

/// 修复一条中心线并发射为 Road Editing 曲线程序。
///
/// `clamp_start` / `clamp_finish` 为首/末点的边界切向钳制（单位方向），
/// `clamp_start_source` / `clamp_finish_source` 为对应的产生机制（仅 fail-closed
/// 诊断用，不影响几何）。原始端点位置一律保持不变。
/// `repair_curve` 的计量返回：修复后的曲线程序 + **量化规范弧长**（发射时
/// 按 HIR 同一算术逐弦累计的 f32 弦长 f64 总和——即 compiler 验收与弧长
/// 派生将看到的值）。
#[derive(Clone, Debug)]
pub(crate) struct RepairedCurve {
    pub(crate) program: re::RoadEditingCurveProgram,
    pub(crate) quantized_arc_meters: f64,
}

pub(crate) fn repair_curve(
    points: &[Vec3],
    corners: Corners,
    clamp_start: Option<Vec3>,
    clamp_finish: Option<Vec3>,
    clamp_start_source: Option<&ClampSource>,
    clamp_finish_source: Option<&ClampSource>,
) -> Result<RepairedCurve> {
    // 去重相邻重复点（SUMO shape 偶发）。
    let mut pts: Vec<Vec3> = Vec::with_capacity(points.len());
    for &p in points {
        if pts.last().is_none_or(|&last| norm(sub(p, last)) > 1e-9) {
            pts.push(p);
        }
    }
    let Some((&first, rest)) = pts.split_first() else {
        return Err(CurveFault::CenterlineEmpty.into());
    };
    if rest.is_empty() {
        // 真实 LuST 有 15 条零长内部 lane（shape 两点相同）。compiler 不接受空
        // segments，沿 maneuver 边界的钳制方向合成一段微段；不在任何路径中的
        // 零长边没有钳制来源，属于病态数据，fail-closed。
        let dir = match (clamp_start, clamp_finish) {
            (Some(start), Some(finish)) => mean_dir(start, finish, finish),
            (Some(only), None) | (None, Some(only)) => only,
            (None, None) => {
                return Err(CurveFault::PointWithoutPath.into());
            }
        };
        let end = add(first, scale(dir, DEGENERATE_SEGMENT_METERS));
        let arc = f64::from(quantized_chord_meters(
            quantize_vec3(first),
            quantize_vec3(end),
        ));
        return Ok(RepairedCurve {
            program: re::RoadEditingCurveProgram::try_new(
                point3(first)?,
                vec![re::RoadEditingCurveSegment::line(point3(end)?)],
            )?,
            quantized_arc_meters: arc,
        });
    }

    let spans = repair_spans(&pts, corners)?;

    // 逐段发射：所有曲线统一采样为致密折线（Line 链）。
    //
    // 为什么不发 Bezier：compiler 对 Bezier 的 candidate 验收含"端点切向 vs 弦"
    // 半角检查（Balanced2Deg 半角 1°，对齐参考 Smooth1Deg 半角 0.5°），细分端点
    // 经 f32 量化——在 |坐标| ~7000 的 LuST 全网上 ulp ≈ 0.49mm，半径 < ~10m 的
    // 弯道在"几何对齐所需深度"处弦长已短到量化噪声超过半角预算，验收窗口不存在，
    // 必然 ApproximationNotConverged（实测 r≈4.3m 弯道在 5cm/2° 档 depth 6-8 处
    // 量化噪声 0.6-2.5° 淹没 1° 预算）。Line 段恒在 depth 0 验收，段间只做全角
    // weld 检查（2°），致密采样（切向转角 ≤ 1.2°/弦 + 矢高 ≤ 1cm + 弦长下限
    // 0.105m）并在发射时按量化后的真实弦做 weld 预检，可稳定通过。
    let mut sink = EmissionSink::new(first);
    for (j, span) in spans.iter().enumerate() {
        #[cfg(test)]
        sampling_observation::outer_span(j, spans.len());
        // 外部车道上相邻倒圆之间剩下的直线可能不足一条规范弦：不单独发射，并入后一段的首弦。
        // 来源自己的短弦（两端是原样保留的折点）照常发射。
        if corners == Corners::Rounded
            && span.arc_handle.is_none()
            && norm(sub(span.to.point, span.from.point)) < SAMPLE_MIN_CHORD_METERS
            && j > 0
            && spans[j - 1].arc_handle.is_some()
            && spans
                .get(j + 1)
                .is_some_and(|next| next.arc_handle.is_some())
        {
            continue;
        }
        emit_sampled_span(j, span, clamp_start, clamp_finish, &spans, &mut sink).map_err(
            |error| {
                // fail-closed 诊断：报出失败跨段的位置与两端切向的产生机制，
                // 以区分 converter 引入的弯（边界钳制均值/跟随）与源数据自身的
                // authored 折角；几何裁决数字（弦长/转角/片数）在内层错误里。
                let chord = norm(sub(span.to.point, span.from.point));
                Error::from(CurveFault::Span {
                    number: j + 1,
                    count: spans.len(),
                    chord_m: chord,
                    start: tangent_source(&spans, j, Side::Start, clamp_start, clamp_start_source),
                    finish: tangent_source(
                        &spans,
                        j,
                        Side::Finish,
                        clamp_finish,
                        clamp_finish_source,
                    ),
                    cause: Box::new(error),
                })
            },
        )?;
    }
    Ok(RepairedCurve {
        program: re::RoadEditingCurveProgram::try_new(point3(first)?, sink.segments)?,
        quantized_arc_meters: sink.total_arc_meters,
    })
}

fn repair_spans(pts: &[Vec3], corners: Corners) -> Result<Vec<Span>> {
    // 弦与折点角。
    let n = pts.len();
    let chords: Vec<Vec3> = pts.windows(2).map(|w| sub(w[1], w[0])).collect();
    let chord_lens: Vec<f64> = chords.iter().map(|c| norm(*c)).collect();
    let chord_units: Vec<Vec3> = chords
        .iter()
        .zip(&chord_lens)
        .map(|(c, l)| scale(*c, 1.0 / l))
        .collect();

    // 构建段序列。外部车道的每个折点都倒圆；路口内车道只倒圆硬折点，其余由平滑曲线穿过。
    let round_above = match corners {
        Corners::Rounded => JOINT_MAX_TURN_RAD,
        Corners::Smoothed => SOFT_KINK_MAX_DEG.to_radians(),
    };
    let mut spans: Vec<Span> = Vec::with_capacity(n);
    let mut prev = Node {
        point: pts[0],
        prescribed: None,
    };
    for i in 1..n - 1 {
        let v = pts[i];
        let u = chord_units[i - 1];
        let w = chord_units[i];
        let theta = angle_rad(u, w);
        if theta > round_above {
            let d_limit = FILLET_CUTBACK_FRACTION * chord_lens[i - 1].min(chord_lens[i]);
            let radius_cap = match corners {
                Corners::Rounded => road_fillet_radius_cap(theta),
                Corners::Smoothed => FILLET_RADIUS_MAX_METERS,
            };
            let mut radius = fillet_radius(theta, d_limit, radius_cap);
            if corners == Corners::Rounded && !road_fillet_emittable(radius, theta) {
                // 折点紧邻车道端点：端弦的另一头没有折点，回切可以用到端弦只剩一小段。
                // 只在 45% 的回切放不下可发射的圆弧时放宽，已能发射的折点不变。
                let room = |chord: usize| {
                    if chord == 0 || chord == n - 2 {
                        chord_lens[chord] - ROAD_FILLET_PIECE_METERS
                    } else {
                        FILLET_CUTBACK_FRACTION * chord_lens[chord]
                    }
                };
                radius = radius.max(fillet_radius(theta, room(i - 1).min(room(i)), radius_cap));
            }
            // 外部车道上相邻弦太短、放不下可发射的圆弧，而转角仍在单个接头的方向预算内：
            // 原样保留折点（来源本身就是一条密集折线）。
            let kept_as_joint = corners == Corners::Rounded
                && theta <= WELD_SAFE_TURN_RAD
                && radius * theta < road_fillet_pieces(theta) * SAMPLE_MIN_CHORD_METERS;
            if radius > 1e-6 && !kept_as_joint {
                let mut d = radius * libm::tan(theta * 0.5);
                let mut t1 = add(v, scale(u, -d));
                let mut t2 = add(v, scale(w, d));
                // 圆弧的三次 Bezier 拟合：控制柄 (4/3)·r·tan(θ/4)，端点严格相切。
                let mut handle = (4.0 / 3.0) * radius * libm::tan(theta * 0.25);
                // 偏离预算终检（#253 R7）：cubic 弧到原折点的最近距离（切削
                // 深度，理想值 r·(sec(θ/2)−1)）。注意不是 max|p−v|——那量到的
                // 是回切端点距离 r·tan(θ/2)（恒更大），等于复现 tan 帽误拒。
                let mut gap = fillet_corner_gap(t1, t2, handle, u, w, v);
                if gap > FILLET_DEVIATION_MAX_METERS + 1e-9 {
                    // 恰界（θ=120°、r=5.0 时理想切削深度恰 5.000 m）：cubic 拟合
                    // 偏差可使实测略超预算。固定 θ 下深度 ≈ r·(sec(θ/2)−1) 对 r
                    // 线性，按预算比例回缩一次再终检（确定性）；仍超才 fail-closed。
                    radius *= FILLET_DEVIATION_MAX_METERS / gap;
                    d = radius * libm::tan(theta * 0.5);
                    t1 = add(v, scale(u, -d));
                    t2 = add(v, scale(w, d));
                    handle = (4.0 / 3.0) * radius * libm::tan(theta * 0.25);
                    gap = fillet_corner_gap(t1, t2, handle, u, w, v);
                }
                if gap > FILLET_DEVIATION_MAX_METERS + 1e-9 {
                    return Err(CurveFault::FilletDeviation {
                        gap_m: gap,
                        corner: v,
                        limit_m: FILLET_DEVIATION_MAX_METERS,
                    }
                    .into());
                }
                let n1 = Node {
                    point: t1,
                    prescribed: Some(u),
                };
                let n2 = Node {
                    point: t2,
                    prescribed: Some(w),
                };
                spans.push(Span {
                    from: prev,
                    to: n1.clone(),
                    arc_handle: None,
                });
                spans.push(Span {
                    from: n1,
                    to: n2.clone(),
                    arc_handle: Some(handle),
                });
                prev = n2;
                continue;
            }
            // 弦长过短无法倒圆：保留原折点，由 compiler 对该病态数据亮诊断。
        }
        // 外部车道上未倒圆的折点原样保留，两侧各沿自己的弦；路口内车道取 CR 方向。
        let (arrive, leave) = match corners {
            Corners::Rounded => (Some(u), Some(w)),
            Corners::Smoothed => (None, None),
        };
        spans.push(Span {
            from: prev,
            to: Node {
                point: v,
                prescribed: arrive,
            },
            arc_handle: None,
        });
        prev = Node {
            point: v,
            prescribed: leave,
        };
    }
    spans.push(Span {
        from: prev,
        to: Node {
            point: pts[n - 1],
            prescribed: None,
        },
        arc_handle: None,
    });

    Ok(spans)
}

/// 采样发射的最大切向转角（弧度/弦）：1.2°。
///
/// 预算推导（全部针对 f32 量化后的规范弦，与 compiler 的验收算术一致）：
/// 段间 weld 全角预算 2°（Balanced2Deg 全角，`validate_canonical_polyline` 与
/// maneuver 边界 `check_spatial_direction` 同为该值）；量化噪声最坏
/// ≈ 0.7mm/弦长（|坐标| ~7300 时 ulp ≈ 0.49mm，两端点反向取整），
/// 在 0.105m 下限弦上约 0.67°。1.2° + 0.67° = 1.87° < 2°，留 0.13° 余量。
const SAMPLE_MAX_TURN_RAD: f64 = 1.2_f64 * std::f64::consts::PI / 180.0;
/// 采样矢高上限（米）：保证发射折线贴合修复曲线（远小于 5cm 精度档）。
const SAMPLE_MAX_SAGITTA_METERS: f64 = 0.01;
/// 采样弦长下限（米）：0.105。HIR 冻结拒绝长度 ≤ 0.1 m 的规范段
/// （`DegenerateSegment`，严格小于等于），f32 量化对弦长的扰动 ≤ 0.7mm，
/// 0.105 留出 25 倍余量。细分到该弦长仍未满足转角/矢高标准时按原样验收
/// （继续细分只会让量化噪声吃掉方向预算），由发射时的量化 weld 校验检查量化后的方向预算。
const SAMPLE_MIN_CHORD_METERS: f64 = 0.105;
/// 发射时量化 weld 校验的方向预算（弧度）：1.95°，compiler 全角 2° 之下仅留
/// 0.05° 余量（覆盖 acos 与 cos² 比较在最后一位上的判定差）。取值依据：
/// 倒圆半径上限 5.0m 在下限弦 0.105m 上的几何转角 1.202° + 最坏量化噪声
/// 0.67° = 1.87°，必须稳过；量化后仍超预算即该处几何在本套验收常数下不可行
/// （曲率半径低于可行阈值，最坏情形约 4.7m），fail-closed 报精确位置，而不是
/// 让 compiler 在深处报 ApproximationNotConverged / DirectionDiscontinuity。
const WELD_MAX_TURN_RAD: f64 = 1.95_f64 * std::f64::consts::PI / 180.0;
/// 弦长下限区的单片安全转角（弧度）：1.9°。细分到弦长下限仍不满足 1.2°
/// 质量标准时，单片转角 ≤ 1.9° 才允许发射（sink 量化终检预算 1.95°）；
/// 超过即判定该处几何在本套验收常数下不可行，fail-closed。
const WELD_SAFE_TURN_RAD: f64 = 1.9_f64 * std::f64::consts::PI / 180.0;
/// 单段等分片数上限（防御病态输入）。
const SAMPLE_MAX_PIECES: u32 = 2048;
/// 等 t 初始候选失败后的等切向角回溯轮数（R6 复审；0 = 禁用回溯的归因
/// 对照，正常路径为 1：一轮等角重划分，与初始候选合计 ≤2 轮有界回溯）。
const SAMPLE_BACKTRACK_ROUNDS: u32 = 1;
/// HIR 冻结的退化段下限（米）：`SPATIAL_MIN_SEGMENT_LENGTH_METERS`，
/// 长度 ≤ 该值的规范段被拒绝。发射时按同一算术（f32 差分 + hypot）预检。
const QUANTIZED_MIN_SEGMENT_METERS: f32 = 0.1;

/// 倒圆半径选值（#253 R7）：半径上限、回切上限、偏离预算三者取最小。
///
/// 偏离预算的度量是弧矢高 r·(sec(θ/2)−1) ≤ 5.0 m（G1「偏离原折点
/// ≤ 5.0 m」），**不是**切点距离 r·tan(θ/2)——后者在 θ<180° 恒大于前者，
/// 用作约束会把 θ∈(约 94°, 134°) 的合规弯误压到 weld 容量可行半径下限
/// （≈3.19 m）之下（复审修正）。sec 界随 θ→180° 自然趋 0，无解边界在
/// 5/(sec(θ/2)−1) 低于可行下限处（约 θ ≳ 134°）。
fn fillet_radius(theta_rad: f64, cutback_limit: f64, radius_cap: f64) -> f64 {
    (cutback_limit / libm::tan(theta_rad * 0.5))
        .min(radius_cap)
        .min(corner_cut_radius(theta_rad, FILLET_DEVIATION_MAX_METERS))
}

/// 外部车道倒圆的半径上限，取下面两个半径中较大的一个：
///
/// - 折点处离来源折点 [`ROAD_FILLET_DEVIATION_METERS`] 的半径。转角越小，它越大。
/// - 可发射的半径：不小于 5 m，且圆弧能分成每段转角不超过 [`SAMPLE_MAX_TURN_RAD`]、
///   每段不短于 [`ROAD_FILLET_PIECE_METERS`] 的若干段。转角约 13° 以上时它更大，折点处的
///   偏离随转角增大。5 m 圆弧在下限弦上每段恰好转 1.2°，转角不是 1.2° 的整数倍时分出的
///   段数少一段，每段转角随之变大，所以按段数放大半径。
fn road_fillet_radius_cap(theta_rad: f64) -> f64 {
    let emittable = FILLET_RADIUS_MAX_METERS
        .max(road_fillet_pieces(theta_rad) * ROAD_FILLET_PIECE_METERS / theta_rad);
    emittable.max(corner_cut_radius(theta_rad, ROAD_FILLET_DEVIATION_METERS))
}

/// 圆弧到折点的距离恰为 `deviation` 的倒圆半径：deviation/(sec(θ/2)−1)。
fn corner_cut_radius(theta_rad: f64, deviation: f64) -> f64 {
    // 等于 deviation·cos(θ/2)/(1−cos(θ/2))；用 1−cos x = 2 sin²(x/2) 避免小角相消。
    let quarter_sin = libm::sin(theta_rad * 0.25);
    deviation * libm::cos(theta_rad * 0.5) / (2.0 * (quarter_sin * quarter_sin))
}

/// 这个半径的圆弧按采样弦长下限分段后，每段转角是否都在量化后的方向预算内。
fn road_fillet_emittable(radius: f64, theta_rad: f64) -> bool {
    (radius * theta_rad / SAMPLE_MIN_CHORD_METERS).floor() * WELD_SAFE_TURN_RAD >= theta_rad
}

/// 外部车道倒圆的圆弧至少分成的段数：每段转角不超过 [`SAMPLE_MAX_TURN_RAD`]。
fn road_fillet_pieces(theta_rad: f64) -> f64 {
    (theta_rad / SAMPLE_MAX_TURN_RAD).ceil()
}

/// 倒圆 cubic（t1→t2，端点切向 u/w，控制柄 handle）到原折点 v 的最近距离
/// （切削深度）：均匀参数扫描 + 谷值附近一轮加密（确定性数值校验）。
///
/// 理想圆弧的闭合式为 r·(sec(θ/2)−1)，即 G1「偏离原折点 ≤ 5.0 m」的度量。
/// 必须取弧到折点的**最小**距离：取 max|p−v| 会量到回切端点距离
/// r·tan(θ/2)（θ<180° 恒更大），等于把回切距离当偏离预算，复现 tan 帽误拒。
fn fillet_corner_gap(t1: Vec3, t2: Vec3, handle: f64, u: Vec3, w: Vec3, v: Vec3) -> f64 {
    let c1 = add(t1, scale(u, handle));
    let c2 = sub(t2, scale(w, handle));
    let mut best_t = 0.0;
    let mut best = f64::INFINITY;
    for k in 0..=FILLET_DEVIATION_SAMPLES {
        let t = k as f64 / FILLET_DEVIATION_SAMPLES as f64;
        let d = norm(sub(cubic_at(t1, c1, c2, t2, t), v));
        if d < best {
            best = d;
            best_t = t;
        }
    }
    let refine = |k: usize, n: usize| (best_t + (k as f64 / n as f64 - 0.5) * 0.02).clamp(0.0, 1.0);
    let window = (0..=16).map(|k| refine(k, 16));
    for t in window {
        best = best.min(norm(sub(cubic_at(t1, c1, c2, t2, t), v)));
    }
    best
}

/// 发射水槽：持有已发射的 Line 链，并在每段入链前按 compiler 的验收算术
/// （端点 f32 量化 → 弦长 / 相邻弦全角）做确定性预检。
///
/// compiler 侧对应检查：
/// - HIR 冻结 `DegenerateSegment`：量化后弦长 ≤ 0.1 m 拒绝（spatial_freeze.rs）；
/// - road editing `DirectionDiscontinuity`：相邻量化弦全角 > 2°（Balanced2Deg）
///   拒绝（validate_canonical_polyline）。
///
/// 预检逐位复刻这两条（f32 差分 + hypot / f64 促升后夹角），失败即 fail-closed
/// 报量化坐标与实测值——该处几何在本套验收常数下不可行，诚实亮诊断。
struct EmissionSink {
    segments: Vec<re::RoadEditingCurveSegment>,
    /// 上一条已发射弦的量化终点（即程序量化首点或上一段终点）。
    prev_point: [f32; 3],
    /// 上一条已发射弦的量化方向（f64 促升）。
    prev_dir: Option<Vec3>,
    /// 已发射规范弦的累计弧长（f32 弦长促升 f64 求和）：compiler 看到的
    /// 规范折线弧长即此值；随 checkpoint/restore 同步快照与回滚。
    total_arc_meters: f64,
}

/// 发射回溯检查点：记录已发射段数与链尾状态，O(1) 快照/回滚。
#[derive(Clone)]
struct SinkCheckpoint {
    segments_len: usize,
    prev_point: [f32; 3],
    prev_dir: Option<Vec3>,
    total_arc_meters: f64,
}

impl EmissionSink {
    fn new(start: Vec3) -> Self {
        Self {
            segments: Vec::new(),
            prev_point: quantize_vec3(start),
            prev_dir: None,
            total_arc_meters: 0.0,
        }
    }

    /// O(1) 快照：只记录段数与链尾，回滚靠 truncate（划分回溯轮用）。
    fn checkpoint(&self) -> SinkCheckpoint {
        SinkCheckpoint {
            segments_len: self.segments.len(),
            prev_point: self.prev_point,
            prev_dir: self.prev_dir,
            total_arc_meters: self.total_arc_meters,
        }
    }

    fn restore(&mut self, checkpoint: &SinkCheckpoint) {
        self.segments.truncate(checkpoint.segments_len);
        self.prev_point = checkpoint.prev_point;
        self.prev_dir = checkpoint.prev_dir;
        self.total_arc_meters = checkpoint.total_arc_meters;
    }

    fn push(&mut self, end: Vec3) -> Result<()> {
        self.push_for_profile(end, GeometryDirectionProfile::Balanced2Deg)
    }

    fn push_for_profile(&mut self, end: Vec3, profile: GeometryDirectionProfile) -> Result<()> {
        let quantized = quantize_vec3(end);
        let delta = [
            f64::from(quantized[0]) - f64::from(self.prev_point[0]),
            f64::from(quantized[1]) - f64::from(self.prev_point[1]),
            f64::from(quantized[2]) - f64::from(self.prev_point[2]),
        ];
        // 与 HIR 冻结同一算术：f32 差分 + hypot。
        let length_f32 = quantized_chord_meters(self.prev_point, quantized);
        if length_f32 <= QUANTIZED_MIN_SEGMENT_METERS {
            return Err(CurveFault::DegenerateSegment {
                length_m: length_f32,
                floor_m: QUANTIZED_MIN_SEGMENT_METERS,
                quantized,
            }
            .into());
        }
        let direction = unit(delta).expect("nonzero chord after length check");
        if let Some(prev) = self.prev_dir {
            let turn = angle_rad(prev, direction);
            let max_turn = match profile {
                GeometryDirectionProfile::Balanced2Deg => WELD_MAX_TURN_RAD,
                _ => (profile.max_runtime_direction_jump_degrees() - 0.05).to_radians(),
            };
            if turn > max_turn {
                return Err(CurveFault::WeldBudget {
                    turn_deg: turn.to_degrees(),
                    limit_deg: max_turn.to_degrees(),
                    profile_deg: profile.max_runtime_direction_jump_degrees(),
                    quantized,
                }
                .into());
            }
        }
        // 弧长计量只随成功发射累计（失败路径在上游 return，不回溯污染）。
        self.total_arc_meters += f64::from(length_f32);
        self.segments
            .push(re::RoadEditingCurveSegment::line(point3(end)?));
        self.prev_point = quantized;
        self.prev_dir = Some(direction);
        Ok(())
    }
}

/// 端点量化：与 compiler `quantize_point` 同一语义（`as f32` 收缩）。
fn quantize_vec3(p: Vec3) -> [f32; 3] {
    [p[0] as f32, p[1] as f32, p[2] as f32]
}

/// 量化弦长：与 HIR 冻结同一算术（f32 端点差分 + hypot）。
fn quantized_chord_meters(from: [f32; 3], to: [f32; 3]) -> f32 {
    hypot_f32(hypot_f32(to[0] - from[0], to[1] - from[1]), to[2] - from[2])
}

/// 提升到 `f64` 求值再收窄，与编译器一致；`libm::hypotf` 的中间舍入会改变末位。
pub(crate) fn hypot_f32(x: f32, y: f32) -> f32 {
    libm::hypot(f64::from(x), f64::from(y)) as f32
}

/// 将一个逻辑段（直线 / CR 平滑 / 倒圆弧 / 钳制边界）采样发射为 Line 链。
fn emit_sampled_span(
    j: usize,
    span: &Span,
    clamp_start: Option<Vec3>,
    clamp_finish: Option<Vec3>,
    spans: &[Span],
    sink: &mut EmissionSink,
) -> Result<()> {
    match span_curve(j, span, clamp_start, clamp_finish, spans)? {
        SpanCurve::Line(_a, b, _direction) => {
            #[cfg(test)]
            if s1::reshape::capture_line_if_active(_a, b, _direction) {
                return Ok(());
            }
            sink.push(b)
        }
        SpanCurve::Cubic(BezierSpan {
            a,
            c1,
            c2,
            b,
            dir_a,
            dir_b,
        }) => {
            #[cfg(test)]
            if let Some(result) = s1::sample_if_active(j, [a, c1, c2, b, dir_a, dir_b], sink) {
                return result;
            }
            sample_cubic(a, c1, c2, b, dir_a, dir_b, sink)
        }
    }
}

enum SpanCurve {
    Line(Vec3, Vec3, Vec3),
    Cubic(BezierSpan),
}

fn span_curve(
    j: usize,
    span: &Span,
    clamp_start: Option<Vec3>,
    clamp_finish: Option<Vec3>,
    spans: &[Span],
) -> Result<SpanCurve> {
    let a = span.from.point;
    let b = span.to.point;
    let cv = sub(b, a);
    let Some(cu) = unit(cv) else {
        // 防御：零长段不应出现（去重与倒圆守卫下）；链式语义下静默跳过会
        // 破坏段间位置连续性，fail-closed。
        return Err(CurveFault::ZeroSpan.into());
    };
    let len = norm(cv);
    let (dir_a, dir_b) = if span.arc_handle.is_some() {
        (
            span.from.prescribed.expect("arc start tangent"),
            span.to.prescribed.expect("arc end tangent"),
        )
    } else {
        (
            tangent_dir(spans, j, Side::Start, clamp_start, cu),
            tangent_dir(spans, j, Side::Finish, clamp_finish, cu),
        )
    };
    if angle_rad(dir_a, cu) < STRAIGHT_EPS_RAD && angle_rad(dir_b, cu) < STRAIGHT_EPS_RAD {
        return Ok(SpanCurve::Line(a, b, cu));
    }
    // 弧段使用倒圆构造时算好的圆弧控制柄 (4/3)·r·tan(θ/4)（端点严格相切、
    // 曲率≈1/r）；其余段用 L/3 的 CR 式控制柄。
    let handle = span.arc_handle.unwrap_or(len / 3.0);
    let c1 = add(a, scale(dir_a, handle));
    let c2 = sub(b, scale(dir_b, handle));
    Ok(SpanCurve::Cubic(BezierSpan {
        a,
        c1,
        c2,
        b,
        dir_a,
        dir_b,
    }))
}

/// 段 `j` 起点（`Side::Start`）或终点（`Side::Finish`）的切向。
///
/// 优先级：边界钳制（过 90° 守卫）→ 倒圆预设切向 → 端点自然弦向 /
/// 内部折点 CR 方向（前后节点的中心差分）。
fn tangent_dir(spans: &[Span], j: usize, side: Side, clamp: Option<Vec3>, chord: Vec3) -> Vec3 {
    let node = match side {
        Side::Start => &spans[j].from,
        Side::Finish => &spans[j].to,
    };
    if let Some(dir) = node.prescribed {
        return dir;
    }
    let at_end = match side {
        Side::Start => j == 0,
        Side::Finish => j + 1 == spans.len(),
    };
    if at_end {
        if let Some(dir) = clamp
            && angle_rad(dir, chord) <= CLAMP_GUARD_RAD
        {
            return dir;
        }
        return chord;
    }
    // CR 中心差分：(P_next - P_prev) 方向。
    let (prev_point, next_point) = match side {
        Side::Start => (spans[j - 1].from.point, spans[j].to.point),
        Side::Finish => (spans[j].from.point, spans[j + 1].to.point),
    };
    unit(sub(next_point, prev_point)).unwrap_or(chord)
}

/// 段端点切向的来源（与 `tangent_dir` 同一优先级；仅诊断用）。
fn tangent_source(
    spans: &[Span],
    j: usize,
    side: Side,
    clamp: Option<Vec3>,
    clamp_source: Option<&ClampSource>,
) -> TangentSource {
    let node = match side {
        Side::Start => &spans[j].from,
        Side::Finish => &spans[j].to,
    };
    if node.prescribed.is_some() {
        return TangentSource::Fillet;
    }
    let at_end = match side {
        Side::Start => j == 0,
        Side::Finish => j + 1 == spans.len(),
    };
    if !at_end {
        return TangentSource::Interior;
    }
    let chord = unit(sub(spans[j].to.point, spans[j].from.point));
    let guard_ok = match (clamp, chord) {
        (Some(dir), Some(chord)) => angle_rad(dir, chord) <= CLAMP_GUARD_RAD,
        _ => false,
    };
    if guard_ok {
        TangentSource::Clamp(clamp_source.cloned())
    } else {
        TangentSource::NaturalChord
    }
}

/// 三次 Bezier 在 t 处的点（弧长估计用）。
fn cubic_at(a: Vec3, c1: Vec3, c2: Vec3, b: Vec3, t: f64) -> Vec3 {
    let mt = 1.0 - t;
    let (w0, w1, w2, w3) = (mt * mt * mt, 3.0 * mt * mt * t, 3.0 * mt * t * t, t * t * t);
    [
        w0 * a[0] + w1 * c1[0] + w2 * c2[0] + w3 * b[0],
        w0 * a[1] + w1 * c1[1] + w2 * c2[1] + w3 * b[1],
        w0 * a[2] + w1 * c1[2] + w2 * c2[2] + w3 * b[2],
    ]
}

/// 跨段容量的确定性弧长估计：16 段内接折线累加。内接折线必不超过曲线真
/// 弧长，方向保守——#253 R6：整段端点弦长会系统性低估弧长（90° 圆弧
/// chord/arc ≈ 0.90），把可行几何误判为不可行。
fn cubic_arc_len(a: Vec3, c1: Vec3, c2: Vec3, b: Vec3) -> f64 {
    const SEGMENTS: usize = 16;
    let mut len = 0.0;
    let mut prev = a;
    for k in 1..=SEGMENTS {
        let p = cubic_at(a, c1, c2, b, k as f64 / SEGMENTS as f64);
        len += norm(sub(p, prev));
        prev = p;
    }
    len
}

/// de Casteljau 细分采样三次 Bezier 为 Line 链。
///
/// 片数按局部几何一次选定（质量目标 × 弧长容量下界），初始候选为等 t 参数
/// 划分；局部失败时回溯一轮做等切向角重划分（见 emit_angle_pieces），两轮
/// 都找不到合格候选报 `CurveFault::SamplingExhausted`，不与已证预算冲突混同。
fn sample_cubic_impl(
    a: Vec3,
    c1: Vec3,
    c2: Vec3,
    b: Vec3,
    dir_a: Vec3,
    dir_b: Vec3,
    sink: &mut EmissionSink,
) -> Result<()> {
    let chord = sub(b, a);
    let turn = angle_rad(dir_a, dir_b);
    // 矢高估计：控制点到弦的最大距离（控制多边形保守上界）。
    let chord_len = norm(chord);
    let sagitta = if chord_len > 1e-12 {
        let cu = scale(chord, 1.0 / chord_len);
        let height = |p: Vec3| {
            let ap = sub(p, a);
            let along = dot(ap, cu);
            let perp = sub(ap, scale(cu, along));
            norm(perp)
        };
        height(c1).max(height(c2))
    } else {
        0.0
    };
    if turn <= SAMPLE_MAX_TURN_RAD && sagitta <= SAMPLE_MAX_SAGITTA_METERS {
        return sink.push(b);
    }
    // 质量目标所需片数（矢高随片数平方收缩）；弦长下限允许的最大片数。
    let n_quality = (turn / SAMPLE_MAX_TURN_RAD)
        .ceil()
        .max((sagitta / SAMPLE_MAX_SAGITTA_METERS).sqrt().ceil());
    // 容量按弧长估计（而非整段端点弦长，见 cubic_arc_len）。
    let span_len = cubic_arc_len(a, c1, c2, b);
    let n_floor = (span_len / SAMPLE_MIN_CHORD_METERS).floor();
    if n_floor < 2.0 {
        // R9 审计（质量目标预检，非硬预算证明）：n_floor 按 0.105 m 采样质量
        // 目标取整，硬下限是 0.1 m（sink/HIR 退化段）——floor(arc/0.105) < 2
        // 不排除「两段各 ≥0.1 m 且 ≤1.9°」的合法划分（复审数值反例：
        // arc 0.2066 m 预检拒绝，原点两段量化弦 0.1033 m > 0.1、weld
        // 1.8495° < 1.95°，sink 与 compiler 均通过；LuST 坐标量级下同一划分
        // 可超 2°，见 `tests::witness`）。此处报 `SpanTooShort` 仅宣告
        // 质量目标预检拒绝，清单分类为 PreCheckRejected。单片在安全转角内
        // 仍发射（sink 量化终检），否则 fail-closed 报精确位置。
        if turn <= WELD_SAFE_TURN_RAD {
            return sink.push(b);
        }
        return Err(CurveFault::SpanTooShort {
            arc_m: span_len,
            chord_m: chord_len,
            turn_deg: turn.to_degrees(),
            limit_deg: WELD_SAFE_TURN_RAD.to_degrees(),
            floor_m: SAMPLE_MIN_CHORD_METERS,
            end: b,
        }
        .into());
    }
    let n = n_quality.min(n_floor);
    if n > f64::from(SAMPLE_MAX_PIECES) {
        return Err(CurveFault::SamplingDensity {
            pieces: n,
            chord_m: chord_len,
            end: b,
        }
        .into());
    }
    if n < n_quality && turn / n > WELD_SAFE_TURN_RAD {
        // R9 审计（质量目标预检，非硬预算证明）：n 被 floor(arc/0.105) 压住，
        // 0.105 是采样质量目标而非硬下限 0.1——「n 片每片超 1.9°」不证明
        // 硬预算无解（0.1 m 硬下限允许更多片）。分类为 PreCheckRejected。
        return Err(CurveFault::PiecesTooSharp {
            pieces: n,
            turn_deg: (turn / n).to_degrees(),
            limit_deg: WELD_SAFE_TURN_RAD.to_degrees(),
            end: b,
        }
        .into());
    }
    // 候选划分序列（R6 复审）：round 0 等 t 初始候选（R6 初修路径，既有
    // 行为字节级不变）；round 1..=SAMPLE_BACKTRACK_ROUNDS 等切向角重划分——
    // 等 t 划分与非均匀曲率错配会让个别片切向超 1.9°（r=3.26 m 90° 倒圆
    // 48 片局部 1.9349°），而等切向角 48 片每片恰 1.875° 全预算内。轮数取尽
    // 仍失败报 `SamplingExhausted`，不与已证预算冲突混同；0 禁用回溯
    // （均匀划分的归因对照）。完全确定：固定轮次、固定容差、无随机/时钟。
    let n = n as u32;
    let span = BezierSpan {
        a,
        c1,
        c2,
        b,
        dir_a,
        dir_b,
    };
    let checkpoint = sink.checkpoint();
    for round in 0..=SAMPLE_BACKTRACK_ROUNDS {
        let result = if round == 0 {
            emit_uniform_pieces(&span, n, sink)
        } else {
            emit_angle_pieces(&span, n, sink)
        };
        match result {
            Ok(()) => return Ok(()),
            Err(error) => {
                sink.restore(&checkpoint);
                if round == SAMPLE_BACKTRACK_ROUNDS {
                    return Err(CurveFault::SamplingExhausted {
                        pieces: n,
                        end: b,
                        last: Box::new(error),
                    }
                    .into());
                }
            }
        }
    }
    unreachable!("loop returns by round {}", SAMPLE_BACKTRACK_ROUNDS);
}

#[cfg(not(test))]
use sample_cubic_impl as sample_cubic;

#[cfg(test)]
pub(crate) mod sampling_observation;

#[cfg(test)]
pub(crate) mod s1;

#[cfg(test)]
fn sample_cubic(
    a: Vec3,
    c1: Vec3,
    c2: Vec3,
    b: Vec3,
    dir_a: Vec3,
    dir_b: Vec3,
    sink: &mut EmissionSink,
) -> Result<()> {
    let call = sampling_observation::enter([a, c1, c2, b, dir_a, dir_b], sink);
    let result = sample_cubic_impl(a, c1, c2, b, dir_a, dir_b, sink);
    sampling_observation::finish(call, &result);
    result
}

/// 一段待采样的三次 Bezier 及其两端切向（束参数，避开 too_many_arguments）。
struct BezierSpan {
    a: Vec3,
    c1: Vec3,
    c2: Vec3,
    b: Vec3,
    dir_a: Vec3,
    dir_b: Vec3,
}

/// 等 t 参数切 n 片（de Casteljau），逐片递归重估：非均匀曲率下该片可
/// 自适应加密。sample_cubic 的初始候选划分。不用递归二分：二分网格（弦长
/// 逐次减半）会跨过"弦长下限 0.105m 与 weld 全角预算夹出的可行窗口"——
/// 例如 r=4.5m 倒圆的可行弦长窗口 (0.1, ~0.14]m，二分序列 …0.397 → 0.199
/// → 0.099 恰好全部落在窗外。等 n 切分可命中任意窗口；非均匀曲率造成的
/// 单片超差由递归重估（每片重新走一遍 sample_cubic，含一轮等角回溯）处理。
fn emit_uniform_pieces(span: &BezierSpan, n: u32, sink: &mut EmissionSink) -> Result<()> {
    let mut rem = (span.a, span.c1, span.c2, span.dir_a);
    for k in 1..n {
        let t = 1.0 / f64::from(n - k + 1);
        let lerp = |p: Vec3, q: Vec3| add(p, scale(sub(q, p), t));
        let p01 = lerp(rem.0, rem.1);
        let p12 = lerp(rem.1, rem.2);
        let p23 = lerp(rem.2, span.b);
        let p012 = lerp(p01, p12);
        let p123 = lerp(p12, p23);
        let p0123 = lerp(p012, p123);
        // 分裂点切向：de Casteljau 第二层的差分方向。
        let dir_split = unit(sub(p123, p012)).unwrap_or(rem.3);
        // 逐片递归重估：非均匀曲率下该片可自适应加密。
        sample_cubic(rem.0, p01, p012, p0123, rem.3, dir_split, sink)?;
        // 剩余右子曲线：de Casteljau (p0123, p123, p23, b)。
        rem = (p0123, p123, p23, dir_split);
    }
    sample_cubic(rem.0, rem.1, rem.2, span.b, rem.3, span.dir_b, sink)
}

/// 等切向角重划分回溯轮：对 cubic 切向做密集累计角扫描，
/// 按累计切向角等分选切分参数（确定性），de Casteljau 切 n 片后逐片走
/// 常规采样。片数与初始候选相同（受 n_floor 约束），只重排参数分布。
fn emit_angle_pieces(span: &BezierSpan, n: u32, sink: &mut EmissionSink) -> Result<()> {
    let params = tangent_angle_split_params(span, n)
        .ok_or_else(|| Error::from(CurveFault::TangentPartitionUnavailable))?;
    let mut rem = (span.a, span.c1, span.c2, span.dir_a);
    let mut prev_t = 0.0_f64;
    for &t in &params[1..params.len() - 1] {
        // 参数是绝对量（原 cubic 的 t）；剩余子曲线的局部切分比例需按
        // 剩余参数长度归一（等 t 路径的 t 本来就是局部比例，无需此步）。
        let dt = (t - prev_t) / (1.0 - prev_t);
        let lerp = |p: Vec3, q: Vec3| add(p, scale(sub(q, p), dt));
        let p01 = lerp(rem.0, rem.1);
        let p12 = lerp(rem.1, rem.2);
        let p23 = lerp(rem.2, span.b);
        let p012 = lerp(p01, p12);
        let p123 = lerp(p12, p23);
        let p0123 = lerp(p012, p123);
        let dir_split = unit(sub(p123, p012)).unwrap_or(rem.3);
        sample_cubic(rem.0, p01, p012, p0123, rem.3, dir_split, sink)?;
        rem = (p0123, p123, p23, dir_split);
        prev_t = t;
    }
    sample_cubic(rem.0, rem.1, rem.2, span.b, rem.3, span.dir_b, sink)
}

/// 等切向角切分参数：均匀参数扫描切向角并累计，按累计角等分（k/n 目标）
/// 线性插值出切分参数（固定 512 点扫描，确定性；无随机/时钟）。
fn tangent_angle_split_params(span: &BezierSpan, n: u32) -> Option<Vec<f64>> {
    const SCAN: usize = 512;
    let mut prev_dir = unit(cubic_tangent_at(span.a, span.c1, span.c2, span.b, 0.0))?;
    let mut cumulative = vec![0.0_f64; SCAN + 1];
    for k in 1..=SCAN {
        let dir = unit(cubic_tangent_at(
            span.a,
            span.c1,
            span.c2,
            span.b,
            k as f64 / SCAN as f64,
        ))
        .unwrap_or(prev_dir);
        cumulative[k] = cumulative[k - 1] + angle_rad(prev_dir, dir);
        prev_dir = dir;
    }
    let total = cumulative[SCAN];
    if total <= 1e-12 {
        return None;
    }
    let mut params = vec![0.0_f64; n as usize + 1];
    *params.last_mut().expect("n + 1 entries") = 1.0;
    let mut scan = 0_usize;
    for (k, slot) in params.iter_mut().enumerate().take(n as usize).skip(1) {
        let target = total * k as f64 / n as f64;
        while scan + 1 < cumulative.len() && cumulative[scan + 1] < target {
            scan += 1;
        }
        let t = if cumulative[scan + 1] > cumulative[scan] {
            let f = (target - cumulative[scan]) / (cumulative[scan + 1] - cumulative[scan]);
            (scan as f64 + f) / SCAN as f64
        } else {
            scan as f64 / SCAN as f64
        };
        *slot = t.clamp(0.0, 1.0);
    }
    Some(params)
}

/// 三次 Bezier 在 t 处的切向（导数方向，未归一）。
fn cubic_tangent_at(a: Vec3, c1: Vec3, c2: Vec3, b: Vec3, t: f64) -> Vec3 {
    let mt = 1.0 - t;
    let w0 = 3.0 * mt * mt;
    let w1 = 6.0 * mt * t;
    let w2 = 3.0 * t * t;
    [
        w0 * (c1[0] - a[0]) + w1 * (c2[0] - c1[0]) + w2 * (b[0] - c2[0]),
        w0 * (c1[1] - a[1]) + w1 * (c2[1] - c1[1]) + w2 * (b[1] - c2[1]),
        w0 * (c1[2] - a[2]) + w1 * (c2[2] - c1[2]) + w2 * (b[2] - c2[2]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    mod road_lanes;
    mod s0f;
    mod witness;

    fn pt(x: f64, y: f64) -> Vec3 {
        [x, y, 0.0]
    }

    /// 失败跨段的几何裁决。
    fn span_cause(error: &Error) -> &CurveFault {
        match error.curve_fault() {
            Some(CurveFault::Span { cause, .. }) => cause.curve_fault().expect("curve verdict"),
            _ => panic!("not a span failure: {error}"),
        }
    }

    fn seg_ends(program: &re::RoadEditingCurveProgram) -> usize {
        program.segments().len()
    }

    #[test]
    fn road_fillet_radius_follows_the_corner_deviation_until_the_arc_would_not_emit() {
        // 约 13° 以下按折点处偏离 35 mm 取；更大的转角按段数取：段数是转角除以 1.2° 向上
        // 取整，半径是段数乘 0.106 m 再除以转角，且不小于 5 m。
        let radius = |degrees: f64| road_fillet_radius_cap(degrees.to_radians());
        for (degrees, expected) in [
            (1.21, 627.787),
            (5., 36.738),
            (10., 9.163),
            (15.7, 5.418),
            (30., 5.063),
            (30.01, 5.264),
            (120., 5.063),
        ] {
            assert!(
                (radius(degrees) - expected).abs() < 0.001,
                "{degrees}: {}",
                radius(degrees)
            );
        }
        // 每段的转角都不超过 1.2°，每段都不短于采样弦长下限。
        for tenths in 13..1_200 {
            let theta = (f64::from(tenths) / 10.).to_radians();
            let pieces = road_fillet_pieces(theta);
            assert!(theta / pieces <= SAMPLE_MAX_TURN_RAD * (1. + 1e-12));
            assert!(radius(theta.to_degrees()) * theta / pieces >= SAMPLE_MIN_CHORD_METERS);
        }
        // 折点处的偏离到 13° 都是 35 mm，在约 15.6° 越过到达点的 50 mm 上限。
        let depth =
            |degrees: f64| radius(degrees) * (1. / libm::cos(degrees.to_radians() * 0.5) - 1.);
        for degrees in 2..=13 {
            assert!((depth(f64::from(degrees)) - ROAD_FILLET_DEVIATION_METERS).abs() < 1e-9);
        }
        assert!(depth(15.6) < 0.05 && depth(15.7) > 0.05);
    }

    #[test]
    fn straight_polyline_stays_line_segments() {
        let points = [pt(0.0, 0.0), pt(10.0, 0.0), pt(20.0, 0.0)];
        let program = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect("repair")
            .program;
        assert_eq!(seg_ends(&program), 2);
        for segment in program.segments() {
            assert!(matches!(
                segment.geometry(),
                re::RoadEditingCurveSegmentGeometry::Line { .. }
            ));
        }
    }

    #[test]
    fn soft_bend_becomes_sampled_polyline() {
        // 10°/弦的 90° 圆弧采样：全部软折点 → CR 参考曲线按 ≤1.2°/弦致密采样。
        let mut points = vec![pt(0.0, 0.0)];
        for k in 1..=9 {
            let a = (k as f64 * 10.0).to_radians();
            points.push(pt(10.0 * libm::sin(a), 10.0 * (1.0 - libm::cos(a))));
        }
        let program = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect("repair")
            .program;
        // 90° 总转角按 1.2°/弦采样：段数应远多于原折点链（9），且全部为 Line。
        assert!(seg_ends(&program) > 40, "expected dense sampling");
        let mut prev: Vec3 = {
            let start = program.start();
            [start.x(), start.y(), start.z()]
        };
        let mut prev_dir: Option<Vec3> = None;
        for segment in program.segments() {
            let re::RoadEditingCurveSegmentGeometry::Line { end } = segment.geometry() else {
                panic!("sampled emission must be all-Line");
            };
            let b: Vec3 = [end.x(), end.y(), end.z()];
            let chord = sub(b, prev);
            assert!(
                norm(chord) > 0.1,
                "sampled chord must clear the HIR degenerate-segment minimum"
            );
            let dir = unit(chord).expect("nonzero chord");
            if let Some(before) = prev_dir {
                let jump = angle_rad(before, dir).to_degrees();
                assert!(jump < 1.5, "chord-to-chord jump {jump} deg too large");
            }
            prev_dir = Some(dir);
            prev = b;
        }
        // 端点保持原位。
        assert!((prev[0] - points[9][0]).abs() < 1e-9);
        assert!((prev[1] - points[9][1]).abs() < 1e-9);
    }

    #[test]
    fn hard_corner_gets_bounded_fillet() {
        // 90° 硬角，两侧弦足够长：r 取满 5.0 m，回切 d = r·tan(45°) = 5.0。
        let points = [pt(0.0, 0.0), pt(20.0, 0.0), pt(20.0, 20.0)];
        let program = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect("repair")
            .program;
        // 倒圆弧经采样后为多段 Line；弧段终点 T2 = V + w·d = (20, 5) 必须是
        // 某个采样弦的端点（采样在弧段边界处对齐）。
        let has_t2 = program.segments().iter().any(|segment| {
            let re::RoadEditingCurveSegmentGeometry::Line { end } = segment.geometry() else {
                return false;
            };
            (end.x() - 20.0).abs() < 1e-9 && (end.y() - FILLET_RADIUS_MAX_METERS).abs() < 1e-9
        });
        assert!(has_t2, "fillet arc must end at T2=(20, 5)");
        assert!(seg_ends(&program) > 3, "fillet arc must be densely sampled");
    }

    #[test]
    fn fillet_radius_bounded_by_short_chords() {
        // 90° 硬角，引出弦 10 m：d ≤ 0.45·10 = 4.5 < 5.0 上限 → r = 4.5，
        // 仍高于量化 weld 的可行半径阈值（最坏约 4.7m 以下的典型区），采样可通过。
        let points = [pt(0.0, 0.0), pt(20.0, 0.0), pt(20.0, 10.0)];
        let program = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect("repair")
            .program;
        let has_t2 = program.segments().iter().any(|segment| {
            let re::RoadEditingCurveSegmentGeometry::Line { end } = segment.geometry() else {
                return false;
            };
            (end.x() - 20.0).abs() < 1e-6 && (end.y() - 4.5).abs() < 1e-6
        });
        assert!(has_t2, "fillet arc must end at T2=(20, 4.5)");
    }

    #[test]
    fn tight_fillet_fails_closed_with_precise_error() {
        // 90° 硬角但引出弦只有 4 m：d ≤ 1.8 → r = 1.8。该半径在 2° 全角 +
        // f32 量化 + 0.1m 退化段下限的验收常数下不可行（下限弦转角 3.3°），
        // 发射时的量化 weld 预检必须 fail-closed 并报出方向预算，而不是把
        // 病态几何交给 compiler 在深处冻结。
        let points = [pt(0.0, 0.0), pt(20.0, 0.0), pt(20.0, 4.0)];
        let err = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect_err("tight fillet must fail");
        assert!(
            matches!(span_cause(&err), CurveFault::PiecesTooSharp { .. }),
            "{err}"
        );
    }

    #[test]
    fn clamped_two_point_edge_bends_toward_clamp() {
        // 2 点边 + 末端钳制偏离弦向：采样折线，末弦方向趋近钳制方向；
        // 钳制与弦共线：单条 Line。
        let points = [pt(0.0, 0.0), pt(10.0, 0.0)];
        let tilt = unit([1.0, 0.1, 0.0]).expect("unit");
        let program = repair_curve(&points, Corners::Smoothed, None, Some(tilt), None, None)
            .expect("repair")
            .program;
        assert!(seg_ends(&program) >= 1);
        let re::RoadEditingCurveSegmentGeometry::Line { end } =
            program.segments().last().expect("last").geometry()
        else {
            panic!("sampled emission must be all-Line");
        };
        // 端点位置不变；末弦与钳制的夹角应显著小于原弦与钳制的夹角（5.7°）。
        assert!((end.x() - 10.0).abs() < 1e-9 && end.y().abs() < 1e-9);
        let program = repair_curve(
            &points,
            Corners::Smoothed,
            None,
            Some([1.0, 0.0, 0.0]),
            None,
            None,
        )
        .expect("repair")
        .program;
        assert_eq!(seg_ends(&program), 1);
        assert!(matches!(
            program.segments()[0].geometry(),
            re::RoadEditingCurveSegmentGeometry::Line { .. }
        ));
    }

    #[test]
    fn clamp_guard_rejects_opposite_direction() {
        // 钳制与弦近对径（> 90°）：回退自然弦向，保持 Line。
        let points = [pt(0.0, 0.0), pt(10.0, 0.0)];
        let program = repair_curve(
            &points,
            Corners::Smoothed,
            None,
            Some([-1.0, 0.0, 0.0]),
            None,
            None,
        )
        .expect("repair")
        .program;
        assert!(matches!(
            program.segments()[0].geometry(),
            re::RoadEditingCurveSegmentGeometry::Line { .. }
        ));
    }

    #[test]
    fn arc_capacity_uses_arc_length_not_chord() {
        // #253 R6 复审反例：r=3.5 m 90° 倒圆 cubic。整段端点弦长 4.9497 m →
        // 旧容量 47 片误拒（90/47 = 1.915° > 1.9°）；弧长 5.4978 m → 52 片，
        // 逐片 ≤1.8°，可行。两种弦长下限语义：0.105 m 是采样质量目标（尽力），
        // 个别片可落到其下；0.1 m 是 sink/HIR 退化段硬下限，必须全片满足
        // （Python 镜像：52 片最短量化弦 ≈ 0.103352 m，落在这两限之间）。
        let a = [16.5, 0.0, 0.0];
        let b = [20.0, 0.0, 3.5];
        let h = (4.0 / 3.0) * 3.5 * libm::tan(std::f64::consts::FRAC_PI_8);
        let c1 = add(a, scale([1.0, 0.0, 0.0], h));
        let c2 = sub(b, scale([0.0, 0.0, 1.0], h));
        let mut sink = EmissionSink::new(a);
        sample_cubic(a, c1, c2, b, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], &mut sink)
            .expect("arc-length capacity must emit the R6 counterexample");
        // 从发射出的 Line 链复核：片数、逐片量化前几何转角与量化弦长。
        assert!(
            sink.segments.len() >= 50,
            "expected at least 50 pieces, got {}",
            sink.segments.len()
        );
        let mut prev = a;
        let mut prev_dir: Option<Vec3> = None;
        let mut max_turn = 0.0_f64;
        let mut min_chord = f64::INFINITY;
        for segment in &sink.segments {
            let re::RoadEditingCurveSegmentGeometry::Line { end } = segment.geometry() else {
                panic!("sampled emission must be all-Line");
            };
            let next = [end.x(), end.y(), end.z()];
            let chord = sub(next, prev);
            min_chord = min_chord.min(norm(chord));
            let dir = unit(chord).expect("nonzero chord");
            if let Some(before) = prev_dir {
                max_turn = max_turn.max(angle_rad(before, dir).to_degrees());
            }
            prev_dir = Some(dir);
            prev = next;
        }
        assert!(max_turn <= 1.95, "peak piece turn {max_turn}");
        assert!(
            min_chord > 0.1,
            "every quantized chord must clear the HIR 0.1 m degenerate floor, got {min_chord}"
        );
    }

    #[test]
    fn tangent_angle_partition_rescues_r326_counterexample() {
        // #253 R6 复审反例：r=3.26 m 90° 倒圆 cubic（a=(20−r,0,0)、b=(20,0,r)）。
        // 16 段弧长估计 5.1195 m → 48 片；等 t 48 片的局部片切向 1.9349° > 1.9°
        // 被误拒（递归落到 n_floor<2 单弦回退）；等切向角 48 片每片恰 1.875°，
        // 量化最短弦 0.10583 m > 0.105 m、最大 weld 角 1.8766° < 1.95°，全预算内。
        // 回溯轮必须放行，且逐片几何转角 ≤ 1.9°。
        let r = 3.26;
        let a = [20.0 - r, 0.0, 0.0];
        let b = [20.0, 0.0, r];
        let h = (4.0 / 3.0) * r * libm::tan(std::f64::consts::FRAC_PI_8);
        let c1 = add(a, scale([1.0, 0.0, 0.0], h));
        let c2 = sub(b, scale([0.0, 0.0, 1.0], h));
        let mut sink = EmissionSink::new(a);
        sample_cubic(a, c1, c2, b, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], &mut sink)
            .expect("tangent-angle backtrack must emit the r=3.26 counterexample");
        assert!(
            sink.segments.len() >= 48,
            "expected at least 48 pieces, got {}",
            sink.segments.len()
        );
        let mut prev = a;
        let mut prev_dir: Option<Vec3> = None;
        let mut max_turn = 0.0_f64;
        for segment in &sink.segments {
            let re::RoadEditingCurveSegmentGeometry::Line { end } = segment.geometry() else {
                panic!("sampled emission must be all-Line");
            };
            let next = [end.x(), end.y(), end.z()];
            let dir = unit(sub(next, prev)).expect("nonzero chord");
            if let Some(before) = prev_dir {
                max_turn = max_turn.max(angle_rad(before, dir).to_degrees());
            }
            prev_dir = Some(dir);
            prev = next;
        }
        assert!(
            max_turn <= 1.9,
            "tangent-angle pieces must stay within the 1.9 deg safe turn, got {max_turn}"
        );
    }

    #[test]
    fn fillet_radius_respects_deviation_budget() {
        // #253 R7：偏离预算约束 r ≤ 5/(sec(θ/2)−1)（弧矢高；G1「偏离原折点
        // ≤ 5.0 m」）。回切不绑定（big）时 90°/100°/120° 取满半径上限 5.0
        // （120° 恰界：sec60°−1 = 1，r = 5 的矢高恰 5.000 m），150° 压至
        // 5/(sec75°−1) = 1.746。约束不是切点距离 r·tan(θ/2)——后者恒更严，
        // 会把 θ∈(约 94°, 134°) 的合规弯误压到 weld 容量下限之下。
        let big = 1.0e9;
        let near = |a: f64, b: f64| (a - b).abs() < 1e-3;
        assert!(near(
            fillet_radius(std::f64::consts::FRAC_PI_2, big, FILLET_RADIUS_MAX_METERS),
            5.0
        ));
        assert!(near(
            fillet_radius(100.0_f64.to_radians(), big, FILLET_RADIUS_MAX_METERS),
            5.0
        ));
        assert!(near(
            fillet_radius(120.0_f64.to_radians(), big, FILLET_RADIUS_MAX_METERS),
            5.0
        ));
        assert!(near(
            fillet_radius(150.0_f64.to_radians(), big, FILLET_RADIUS_MAX_METERS),
            1.7460
        ));
    }

    #[test]
    fn wide_corner_fillet_fails_closed_within_deviation_budget() {
        // #253 R7：150° 硬角在偏离预算下半径被压至 1.746 m，倒圆在量化 weld
        // 预算内不可行 → fail-closed（旧行为 r=5 可发射但偏离原折点 14.3 m，
        // 违反 G1「偏离原折点 ≤ 5.0 m」）。
        // 25 m 邻弦：回切上限 (0.45·25/tan75° ≈ 3.01) 高于偏离预算
        // (5/(sec75°−1) ≈ 1.746)，确保压半径的是偏离预算本身。
        let c150 = 150.0_f64.to_radians();
        let points = [
            pt(0.0, 0.0),
            pt(25.0, 0.0),
            pt(25.0 + 25.0 * libm::cos(c150), 25.0 * libm::sin(c150)),
        ];
        let err = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect_err("150 deg fillet must fail closed");
        assert!(
            matches!(span_cause(&err), CurveFault::PiecesTooSharp { .. }),
            "{err}"
        );
    }

    #[test]
    fn deviation_capped_fillet_still_emits() {
        // 100°（25 m 邻弦）：复审修正的正向锁定——半径取满 5.0（旧 tan 帽
        // 会误压至 4.196），切削深度 5·(sec50°−1) ≈ 2.779 m 远在预算内，倒圆
        // 发射。min-gap 锁定排除 tan 帽回归（tan 帽下 min-gap ≈ 2.332）。
        let c100 = 100.0_f64.to_radians();
        let points = [
            pt(0.0, 0.0),
            pt(25.0, 0.0),
            pt(25.0 + 25.0 * libm::cos(c100), 25.0 * libm::sin(c100)),
        ];
        let program = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect("100 deg fillet emits within budget")
            .program;
        // 倒圆几何（原 lane 两个端点除外）到原折点的最近距离：切削深度。
        let corner = [25.0, 0.0, 0.0];
        let start = program.start();
        let mut min_gap = f64::INFINITY;
        let mut prev: Vec3 = [start.x(), start.y(), start.z()];
        for (index, segment) in program.segments().iter().enumerate() {
            let re::RoadEditingCurveSegmentGeometry::Line { end } = segment.geometry() else {
                panic!("sampled emission must be all-Line");
            };
            let next: Vec3 = [end.x(), end.y(), end.z()];
            // 首段起点是原 lane 起点，不属于倒圆几何。
            if index > 0 {
                min_gap = min_gap.min(norm(sub(prev, corner)));
            }
            prev = next;
        }
        assert!(
            (2.75..=2.85).contains(&min_gap),
            "cut depth {min_gap} m must match r=5.0 (tan cap would give ~2.332)"
        );
        assert!(min_gap <= FILLET_DEVIATION_MAX_METERS + 1e-9);
    }

    #[test]
    fn boundary_corner_fillet_keeps_full_radius() {
        // 120° 恰界（25 m 邻弦）：半径取满 5.0，理想切削深度恰 5.000 m，
        // cubic 实测不越预算（不回缩），T2 = V + w·5·tan60° = (25−4.330127, 7.5)
        // 必须作为采样弦端点出现——锁定「恰界放行、半径不被回缩」。
        let c120 = 120.0_f64.to_radians();
        let points = [
            pt(0.0, 0.0),
            pt(25.0, 0.0),
            pt(25.0 + 25.0 * libm::cos(c120), 25.0 * libm::sin(c120)),
        ];
        let program = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect("120 deg boundary fillet emits at full radius")
            .program;
        let d = FILLET_RADIUS_MAX_METERS * libm::tan(c120 * 0.5);
        let has_t2 = program.segments().iter().any(|segment| {
            let re::RoadEditingCurveSegmentGeometry::Line { end } = segment.geometry() else {
                return false;
            };
            let expected_x = 25.0 + libm::cos(c120) * d;
            let expected_y = libm::sin(c120) * d;
            (end.x() - expected_x).abs() < 1e-6 && (end.y() - expected_y).abs() < 1e-6
        });
        assert!(
            has_t2,
            "fillet arc must end at T2 at full radius (no shrink)"
        );
    }

    #[test]
    fn fillet_corner_gap_matches_sagitta_model() {
        // 切削深度（cubic 到原折点最近距离）对理想弧闭合式 r·(sec(θ/2)−1) 的
        // 数值校验；同时锁 gap < 回切距离 r·tan(θ/2)（排除 max|p−v| 语义回归）。
        let near = |a: f64, b: f64| (a - b).abs() < 1e-3;
        let gap_at = |theta_deg: f64, r: f64| {
            let theta = theta_deg.to_radians();
            let d = r * libm::tan(theta * 0.5);
            let u = unit([1.0, 0.0, 0.0]).expect("unit");
            let w = [libm::cos(theta), 0.0, libm::sin(theta)];
            let v = [0.0, 0.0, 0.0];
            let t1 = add(v, scale(u, -d));
            let t2 = add(v, scale(w, d));
            let handle = (4.0 / 3.0) * r * libm::tan(theta * 0.25);
            fillet_corner_gap(t1, t2, handle, u, w, v)
        };
        let ideal = |theta_deg: f64, r: f64| {
            let half = theta_deg.to_radians() * 0.5;
            r * (libm::cos(half).recip() - 1.0)
        };
        for (theta, r) in [(90.0, 5.0), (120.0, 5.0), (150.0, 1.7460)] {
            let gap = gap_at(theta, r);
            assert!(
                near(gap, ideal(theta, r)),
                "gap {gap} != ideal {} at theta={theta} r={r}",
                ideal(theta, r)
            );
            assert!(
                gap < r * libm::tan(theta.to_radians() * 0.5),
                "gap must be cut depth, not cutback distance"
            );
        }
    }

    #[test]
    fn deviation_budget_makes_wide_corners_infeasible_not_violating() {
        // 140°（25 m 邻弦）：偏离预算 r ≤ 5/(sec70°−1) = 2.599，低于 weld 容量
        // 可行半径下限（≈3.19 m），两预算无交——fail-closed 必须是发射层拒绝，
        // 而不是发出一个偏离原折点 >5 m 的倒圆。sec 界下无解边界在
        // 5/(sec(θ/2)−1) < 3.19 m 处，即 θ ≳ 134°。
        let c140 = 140.0_f64.to_radians();
        let points = [
            pt(0.0, 0.0),
            pt(25.0, 0.0),
            pt(25.0 + 25.0 * libm::cos(c140), 25.0 * libm::sin(c140)),
        ];
        let err = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect_err("140 deg fillet is infeasible under the joint budgets");
        assert!(
            matches!(span_cause(&err), CurveFault::PiecesTooSharp { .. }),
            "{err}"
        );
    }

    #[test]
    fn infeasible_span_error_names_tangent_sources() {
        // LuST #253 全网失败的等价缩影：尾弦短、边界钳制与 CR 切向夹角大，
        // 尾段扫掠角超出弦长下限片数 × 安全转角的容量。fail-closed 错误必须
        // 报出失败跨段的位置与两端切向的产生机制（区分 converter 引入的弯与
        // 源数据自身的 authored 折角）。折点保持软折（< 30°），让失败落在
        // 钳制尾段而非倒圆弧段。
        let points = [pt(0.0, 0.0), pt(2.0, 0.5), pt(2.448, 0.876)];
        let sweep_clamp = unit([-0.1736, 0.9848, 0.0]).expect("unit"); // 100°
        let source = ClampSource::FanOutMean(vec!["sibling->exit".to_owned()]);
        let err = repair_curve(
            &points,
            Corners::Smoothed,
            None,
            Some(sweep_clamp),
            None,
            Some(&source),
        )
        .expect_err("overloaded trailing span must fail");
        let Some(CurveFault::Span {
            number: 2,
            count: 2,
            start: TangentSource::Interior,
            finish: TangentSource::Clamp(Some(ClampSource::FanOutMean(pairs))),
            cause,
            ..
        }) = err.curve_fault()
        else {
            panic!("unexpected failure: {err}");
        };
        assert_eq!(pairs, &["sibling->exit".to_owned()]);
        assert!(
            matches!(cause.curve_fault(), Some(CurveFault::PiecesTooSharp { .. })),
            "{err}"
        );
    }

    #[test]
    fn duplicate_points_are_deduplicated() {
        let points = [pt(0.0, 0.0), pt(0.0, 0.0), pt(10.0, 0.0)];
        let program = repair_curve(&points, Corners::Smoothed, None, None, None, None)
            .expect("repair")
            .program;
        assert_eq!(seg_ends(&program), 1);
    }

    /// 唯一跨段因 `cause` 不能发射，两端都是内部折点切向。
    fn failed_span(cause: CurveFault) -> Error {
        CurveFault::Span {
            number: 1,
            count: 1,
            chord_m: 1.0,
            start: TangentSource::Interior,
            finish: TangentSource::Interior,
            cause: Box::new(cause.into()),
        }
        .into()
    }

    fn exhausted() -> CurveFault {
        CurveFault::SamplingExhausted {
            pieces: 2,
            end: [1.0, 0.0, 2.0],
            last: Box::new(CurveFault::TangentPartitionUnavailable.into()),
        }
    }

    #[test]
    fn classify_distinguishes_budget_outcomes() {
        // G1 六条件之重新验收：清单逐条如实区分「采样候选耗尽」与「已证预算
        // 冲突」，其余失败为非预算类。R9：两条质量目标预检都归预检拒绝，不冒充
        // 已证预算冲突（ProvenBudgetConflict 审计后当前无发射点）。
        let end = [1.0, 0.0, 2.0];
        for (cause, expected, turn) in [
            (exhausted(), BudgetOutcome::SamplerExhausted, "?"),
            (
                CurveFault::SpanTooShort {
                    arc_m: 0.11,
                    chord_m: 0.11,
                    turn_deg: 1.93,
                    limit_deg: 1.9,
                    floor_m: 0.105,
                    end,
                },
                BudgetOutcome::PreCheckRejected,
                "1.93",
            ),
            (
                CurveFault::PiecesTooSharp {
                    pieces: 3.0,
                    turn_deg: 2.5,
                    limit_deg: 1.9,
                    end,
                },
                BudgetOutcome::PreCheckRejected,
                "2.50",
            ),
            (
                CurveFault::WeldBudget {
                    turn_deg: 2.1,
                    limit_deg: 1.95,
                    profile_deg: 2.0,
                    quantized: [1.0, 0.0, 2.0],
                },
                BudgetOutcome::PreCheckRejected,
                "?",
            ),
            (
                CurveFault::DegenerateSegment {
                    length_m: 0.05,
                    floor_m: 0.1,
                    quantized: [1.0, 0.0, 2.0],
                },
                BudgetOutcome::NotBudget,
                "?",
            ),
        ] {
            let found = classify_infeasible("sumo::-1000_2_0", &failed_span(cause), true);
            assert_eq!(found.budget_outcome, expected);
            assert_eq!(found.mechanism, InfeasibilityMechanism::InteriorCurvature);
            assert_eq!(
                span_columns(found.span.as_ref()),
                [
                    "1/1",
                    "1.0000",
                    turn,
                    "1, 0, 2",
                    "interior Catmull-Rom tangent",
                    "interior Catmull-Rom tangent",
                ]
            );
        }

        // 倒圆偏离在分段之前就失败，没有跨段可报。
        let fillet = CurveFault::FilletDeviation {
            gap_m: 5.1,
            corner: end,
            limit_m: 5.0,
        };
        let found = classify_infeasible("sumo::-1000_2_0", &fillet.into(), true);
        assert_eq!(found.budget_outcome, BudgetOutcome::NotBudget);
        assert_eq!(found.span, None);
        assert_eq!(span_columns(None), ["?"; 6]);
    }

    #[test]
    fn classify_reads_the_mechanism_from_the_failed_span_ends() {
        use InfeasibilityMechanism::{BoundaryClamp, HardCornerFillet, InteriorCurvature};
        use TangentSource::{Clamp, Fillet, Interior, NaturalChord};

        for (start, finish, expected) in [
            (Fillet, Fillet, HardCornerFillet),
            (Fillet, Clamp(None), BoundaryClamp),
            (
                Clamp(Some(ClampSource::PairTarget)),
                Interior,
                BoundaryClamp,
            ),
            (Fillet, Interior, InteriorCurvature),
            (NaturalChord, NaturalChord, InteriorCurvature),
        ] {
            let error = CurveFault::Span {
                number: 1,
                count: 2,
                chord_m: 1.0,
                start,
                finish,
                cause: Box::new(exhausted().into()),
            };
            let found = classify_infeasible("sumo::-1000_2_0", &error.into(), true);
            assert_eq!(found.mechanism, expected);
        }
    }

    #[test]
    fn quality_floor_precheck_is_not_proven_conflict() {
        // R9 复审数值反例：L/3 控制柄 cubic（起止切向夹角 3.7°，16 段弧长
        // 估计 0.206646828 m → n_floor = floor(0.2066/0.105) = 1 < 2）。预检
        // 拒绝它，但同曲线在原点按 t = 0.5 两段划分时量化弦 0.103318997 m
        // > 0.1 m、中间 weld 1.849517822° < 1.95°，sink、compiler 边内硬门与
        // 完整路径编译均通过（`tests::witness` S0-A/B）。故诊断分类必须是
        // PreCheckRejected，不得标 ProvenBudgetConflict。该见证依赖坐标量级：
        // 平移到 LuST 规范坐标域四角时 weld 2.16–2.17° > 2°（S0-C），不能据此
        // 推断被预检拒绝的 LuST 车道可修。
        let a = [0.0, 0.0, 0.0];
        let c1 = [0.06887035952165224, 0.0, 0.0];
        let c2 = [0.1377765790067887, 0.0, 0.002225658258883879];
        let b = [0.20650338640946556, 0.0, 0.006670021529027181];
        let dir_a = [1.0, 0.0, 0.0];
        let dir_b = unit([b[0] - c2[0], b[1] - c2[1], b[2] - c2[2]]).expect("unit");
        let mut sink = EmissionSink::new(a);
        let error = sample_cubic(a, c1, c2, b, dir_a, dir_b, &mut sink)
            .expect_err("quality-floor precheck rejects the counterexample");
        assert!(
            matches!(error.curve_fault(), Some(CurveFault::SpanTooShort { .. })),
            "{error}"
        );
        // 走实际清单分类路径（跨段包装与发射层一致）。
        let error = CurveFault::Span {
            number: 1,
            count: 1,
            chord_m: 0.2065,
            start: TangentSource::Interior,
            finish: TangentSource::Interior,
            cause: Box::new(error),
        }
        .into();
        let diagnosis = classify_infeasible("sumo::counterexample_0", &error, true);
        assert_eq!(
            diagnosis.budget_outcome,
            BudgetOutcome::PreCheckRejected,
            "quality-target precheck must not be labelled proven conflict"
        );
        assert_ne!(
            diagnosis.budget_outcome,
            BudgetOutcome::ProvenBudgetConflict
        );
    }

    #[test]
    fn render_includes_weld_records_and_outcome_column() {
        // G1 可追溯 + 四类口径：清单渲染含预算裁决列、发射预算裁决分布、
        // stub 删焊处置记录附录与「未支持-未评估」说明。
        let entries = vec![classify_infeasible(
            "sumo::lane_0",
            &failed_span(exhausted()),
            true,
        )];
        let records = vec![crate::convert::junction::StubWeldRecord {
            rule_version: crate::convert::junction::STUB_WELD_RULE_VERSION,
            disposition: crate::convert::junction::StubWeldDisposition::Welded,
            stub_lane_id: ":J_0_0".to_owned(),
            entry_lane_id: "west_0".to_owned(),
            exit_lane_id: "east_0".to_owned(),
            junction_id: "J".to_owned(),
            entry_end_m: [6806.88, 5727.52],
            weld_target_m: [6806.90, 5727.53],
            displacement_m: 0.0224,
            span_m: 0.3105,
            shape_len_m: 0.3105,
            locality_m: 0.0,
            controlled: true,
            shared_traversal_count: 0,
            shared_traversals: Vec::new(),
            blocked_by: None,
            detail: String::new(),
        }];
        let report = InfeasibilityReport::render(
            entries,
            ReportSource::unverified_unknown(),
            &records,
            SurveyBaseCounts {
                internal_lanes: 1,
                external_lanes: 0,
                junctions_with_internal_lanes: 0,
            },
            GeometryDirectionProfile::Balanced2Deg,
        );
        assert!(report.rendered.contains("| 机制 | 预算裁决 | span |"));
        assert!(report.rendered.contains("采样候选耗尽"));
        assert!(report.rendered.contains("- 发射预算裁决分布"));
        assert!(
            report
                .rendered
                .contains("## 点状 stub 删焊处置（已归一化 / 拒绝保留）")
        );
        assert!(
            report
                .rendered
                .contains("| `:J_0_0` | `west_0` | `east_0` | `J` |")
        );
        assert!(report.rendered.contains("未支持-未评估"));
    }

    #[test]
    fn render_totals_take_base_counts_from_caller() {
        // #804 事项 2：总量基数来自参数而非硬编码 pinned 常量——pinned 取值下
        // 渲染形态与基线一致（千分位分组、占比口径）；分母为 0 不伪造百分比；
        // junction 统计仅 pinned 字节输入适用（选择子是输入字节身份，与来源
        // 校验状态无关）。
        let (_, pinned_digest) = pinned_net_reference();
        let pinned = || format!("sha256:{pinned_digest}");
        let entries = vec![classify_infeasible(
            "sumo::lane_0",
            &failed_span(exhausted()),
            true,
        )];
        let report = InfeasibilityReport::render(
            entries,
            ReportSource::verified(pinned()),
            &[],
            SurveyBaseCounts {
                internal_lanes: 15_953,
                external_lanes: 8_622,
                junctions_with_internal_lanes: 1_942,
            },
            GeometryDirectionProfile::Balanced2Deg,
        );
        assert!(
            report
                .rendered
                .contains("| SUMO 内车道（自动生成） | 1 | 15,953 | 0.0% |")
        );
        assert!(
            report
                .rendered
                .contains("| authored 边（external） | 0 | 8,622 | 0.0% |")
        );
        assert!(
            report
                .rendered
                .contains("| **合计** | **1** | 24,575 | 0.0% |")
        );
        assert!(
            report
                .rendered
                .contains("（XML 有内车道的 junction 共 1,942 个）")
        );

        // 未验证入口喂 pinned 字节：digest 相等即适用数值 id 口径
        let unverified_pinned_bytes = InfeasibilityReport::render(
            Vec::new(),
            ReportSource::xml_unverified(pinned()),
            &[],
            SurveyBaseCounts {
                internal_lanes: 15_953,
                external_lanes: 8_622,
                junctions_with_internal_lanes: 1_942,
            },
            GeometryDirectionProfile::Balanced2Deg,
        );
        assert!(
            unverified_pinned_bytes
                .rendered
                .contains("（XML 有内车道的 junction 共 1,942 个）"),
            "分母只随输入字节身份，不随来源校验状态变化"
        );

        // 非 pinned 字节输入（含复用 LuST 锚点但重新命名的 fixture 形态）：
        // junction 统计不适用，不给出计数
        let non_pinned = InfeasibilityReport::render(
            Vec::new(),
            ReportSource::xml_unverified("sha256:00".to_owned()),
            &[],
            SurveyBaseCounts {
                internal_lanes: 2,
                external_lanes: 3,
                junctions_with_internal_lanes: 0,
            },
            GeometryDirectionProfile::Balanced2Deg,
        );
        assert!(non_pinned.rendered.contains("本输入不适用"));

        let zero_base = InfeasibilityReport::render(
            Vec::new(),
            ReportSource::unverified_unknown(),
            &[],
            SurveyBaseCounts {
                internal_lanes: 0,
                external_lanes: 0,
                junctions_with_internal_lanes: 0,
            },
            GeometryDirectionProfile::Balanced2Deg,
        );
        assert!(
            zero_base
                .rendered
                .contains("| SUMO 内车道（自动生成） | 0 | 0 | - |"),
            "分母为 0 不得伪造百分比"
        );
    }

    #[test]
    fn degenerate_centerline_synthesizes_micro_segment_along_clamps() {
        let points = [pt(5.0, 5.0), pt(5.0, 5.0)];
        let repaired = repair_curve(
            &points,
            Corners::Smoothed,
            Some([1.0, 0.0, 0.0]),
            Some([1.0, 0.0, 0.0]),
            None,
            None,
        )
        .expect("repair");
        // 计量弧长：合成微段的量化弦长即 DEGENERATE_SEGMENT_METERS（两端点
        // 落在 f32 网格上，量化无损失）。
        assert!((repaired.quantized_arc_meters - DEGENERATE_SEGMENT_METERS).abs() < 1e-6);
        let program = repaired.program;
        assert_eq!(seg_ends(&program), 1);
        let re::RoadEditingCurveSegmentGeometry::Line { end } = program.segments()[0].geometry()
        else {
            panic!("micro segment must be a line");
        };
        assert!((end.x() - 5.0 - DEGENERATE_SEGMENT_METERS).abs() < 1e-9);
        assert!((end.y() - 5.0).abs() < 1e-9);
        // 不在任何 maneuver 路径中的零长边：fail-closed。
        assert!(repair_curve(&points, Corners::Smoothed, None, None, None, None).is_err());
    }
}
