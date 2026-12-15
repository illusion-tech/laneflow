//! 车道修复曲线不能发射时的报错。

use crate::{Error, RejectionCode};

/// 边界钳制的产生机制。报错时说明该端点切向由哪种机制产生，以区分 converter
/// 引入的弯（钳制均值或跟随）与源数据自身的 authored 折角。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClampSource {
    /// 两条路口内车道相接的候选目标（两侧端弦的角均值）。
    PairTarget,
    /// 路口内车道的端点跟随所接外部车道的端弦方向；记录该外部车道的 edge id。
    ExternalLane(String),
    /// 扇出端的全部候选角均值；记录参与的 pair（"a->b" 边序）。
    FanOutMean(Vec<String>),
    /// 独占端跟随对端钳制；记录对端 edge id。
    PartnerFollow(String),
}

impl std::fmt::Display for ClampSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PairTarget => f.write_str("pair target (angular mean of both end chords)"),
            Self::FanOutMean(pairs) => write!(
                f,
                "fan-out mean over maneuver boundary pairs [{}]",
                pairs.join(", ")
            ),
            Self::PartnerFollow(partner) => {
                write!(f, "follows the clamp of partner edge {partner:?}")
            }
            Self::ExternalLane(lane) => {
                write!(f, "follows the end direction of external lane {lane:?}")
            }
        }
    }
}

/// 跨段一端切向的来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TangentSource {
    /// 倒圆弧的预设切向。
    Fillet,
    /// 车道端点的边界钳制。
    Clamp(Option<ClampSource>),
    /// 车道端点的自然弦向，没有采用钳制。
    NaturalChord,
    /// 内部折点的 Catmull-Rom 切向。
    Interior,
}

impl std::fmt::Display for TangentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fillet => f.write_str("fillet arc tangent (prescribed)"),
            Self::Clamp(Some(source)) => write!(f, "boundary clamp ({source})"),
            Self::Clamp(None) => f.write_str("boundary clamp"),
            Self::NaturalChord => f.write_str("natural chord direction (no clamp accepted)"),
            Self::Interior => f.write_str("interior Catmull-Rom tangent"),
        }
    }
}

/// 报错文字里的坐标：`x, y, z`。
fn at<T: std::fmt::Display>([x, y, z]: &[T; 3]) -> String {
    format!("{x}, {y}, {z}")
}

/// 车道的修复曲线不能发射的原因。类别都是 [`RejectionCode::LaneNotEmittable`]。
///
/// 诊断清单的机制、预算裁决、转角和坐标直接取自这里的字段。
#[derive(Debug, thiserror::Error)]
pub enum CurveFault {
    #[error("spatial edge centerline must hold at least one point")]
    CenterlineEmpty,
    #[error("degenerate single-point centerline is not part of any maneuver path")]
    PointWithoutPath,
    #[error(
        "fillet arc deviates {gap_m:.3} m from the original corner at ({}), exceeding the {limit_m} m budget",
        at(.corner)
    )]
    FilletDeviation {
        gap_m: f64,
        corner: [f64; 3],
        limit_m: f64,
    },
    /// 一个跨段不能发射。`cause` 是几何裁决，`start` 和 `finish` 是两端切向的来源。
    #[error(
        "span {number}/{count} (chord {chord_m:.4} m) is not emittable: {cause}; \
         start tangent: {start}; finish tangent: {finish}"
    )]
    Span {
        number: usize,
        count: usize,
        chord_m: f64,
        start: TangentSource,
        finish: TangentSource,
        cause: Box<Error>,
    },
    #[error("repaired curve contains a zero-length span")]
    ZeroSpan,
    #[error(
        "repaired curve emits a degenerate canonical segment: quantized length \
         {length_m} m <= {floor_m} m at ({})",
        at(.quantized)
    )]
    DegenerateSegment {
        length_m: f32,
        floor_m: f32,
        quantized: [f32; 3],
    },
    #[error(
        "repaired curve exceeds the quantized weld budget: {turn_deg:.2} deg > {limit_deg:.2} deg \
         at ({}); local curvature is infeasible under the {profile_deg} deg full-angle \
         acceptance with f32 endpoint quantization",
        at(.quantized)
    )]
    WeldBudget {
        turn_deg: f64,
        limit_deg: f64,
        profile_deg: f64,
        quantized: [f32; 3],
    },
    /// 质量目标预检：弧长放不下两片，单片的转角又超限。不是硬预算无解的证明。
    #[error(
        "repaired curve curvature is infeasible under the quantized weld budget: \
         span arc {arc_m:.4} m (chord {chord_m:.4} m) turns {turn_deg:.2} deg > {limit_deg:.2} deg \
         at ({}); splitting finer would breach the {floor_m} m chord floor",
        at(.end)
    )]
    SpanTooShort {
        arc_m: f64,
        chord_m: f64,
        turn_deg: f64,
        limit_deg: f64,
        floor_m: f64,
        end: [f64; 3],
    },
    /// 质量目标预检：片数已被弦长下限压住，每片的转角仍超限。不是硬预算无解的证明。
    #[error(
        "repaired curve curvature is infeasible under the quantized weld budget: \
         {pieces:.0} pieces (chord floor) each turn {turn_deg:.2} deg > {limit_deg:.2} deg at ({})",
        at(.end)
    )]
    PiecesTooSharp {
        pieces: f64,
        turn_deg: f64,
        limit_deg: f64,
        end: [f64; 3],
    },
    #[error(
        "repaired curve requires pathological sampling density: {pieces:.0} pieces for a \
         {chord_m:.4} m chord at ({})",
        at(.end)
    )]
    SamplingDensity {
        pieces: f64,
        chord_m: f64,
        end: [f64; 3],
    },
    /// 等参数和等切向角两种划分都试过，没有合格的候选。
    #[error(
        "repaired curve sampling exhausted: {pieces} pieces breach the quantized weld budget \
         under uniform and tangent-angle partitions at ({}); last error: {last}",
        at(.end)
    )]
    SamplingExhausted {
        pieces: u32,
        end: [f64; 3],
        last: Box<Error>,
    },
    #[error("tangent-angle partition unavailable: near-zero turn or degenerate tangent")]
    TangentPartitionUnavailable,
}

impl CurveFault {
    /// 报告里使用的稳定类别。
    #[must_use]
    pub const fn code(&self) -> RejectionCode {
        RejectionCode::LaneNotEmittable
    }

    /// 这条报错里的几何裁决给出的坐标，按报错文字的写法。
    pub(crate) fn location(&self) -> Option<String> {
        match self {
            Self::DegenerateSegment { quantized, .. } | Self::WeldBudget { quantized, .. } => {
                Some(at(quantized))
            }
            Self::SpanTooShort { end, .. }
            | Self::PiecesTooSharp { end, .. }
            | Self::SamplingDensity { end, .. }
            | Self::SamplingExhausted { end, .. } => Some(at(end)),
            _ => None,
        }
    }

    /// 质量目标预检拒绝时的转角。采样候选用尽时，取最后一次试采样给出的转角。
    pub(crate) fn precheck_turn_deg(&self) -> Option<f64> {
        match self {
            Self::SpanTooShort { turn_deg, .. } | Self::PiecesTooSharp { turn_deg, .. } => {
                Some(*turn_deg)
            }
            Self::SamplingExhausted { last, .. } => last.curve_fault()?.precheck_turn_deg(),
            _ => None,
        }
    }
}

impl From<CurveFault> for Error {
    fn from(fault: CurveFault) -> Self {
        Self::Curve(Box::new(fault))
    }
}

#[cfg(test)]
mod tests {
    use super::{ClampSource, CurveFault, TangentSource};
    use crate::{Error, RejectionCode};

    #[test]
    fn a_span_fault_reads_as_one_line_and_keeps_the_verdict_in_fields() {
        let end = [4369.5, 0.0, 2193.25];
        let leaf = CurveFault::SpanTooShort {
            arc_m: 0.0539,
            chord_m: 0.053_88,
            turn_deg: 1.953,
            limit_deg: 1.9,
            floor_m: 0.105,
            end,
        };
        let exhausted = CurveFault::SamplingExhausted {
            pieces: 13,
            end: [4368.0, 0.0, 2193.5],
            last: Box::new(leaf.into()),
        };
        let error = Error::from(CurveFault::Span {
            number: 2,
            count: 2,
            chord_m: 1.648_31,
            start: TangentSource::Interior,
            finish: TangentSource::Clamp(Some(ClampSource::FanOutMean(vec!["a->b".to_owned()]))),
            cause: Box::new(exhausted.into()),
        });
        assert_eq!(
            error.to_string(),
            "invalid SUMO network model: span 2/2 (chord 1.6483 m) is not emittable: \
             invalid SUMO network model: repaired curve sampling exhausted: 13 pieces breach \
             the quantized weld budget under uniform and tangent-angle partitions at \
             (4368, 0, 2193.5); last error: invalid SUMO network model: repaired curve \
             curvature is infeasible under the quantized weld budget: span arc 0.0539 m \
             (chord 0.0539 m) turns 1.95 deg > 1.90 deg at (4369.5, 0, 2193.25); splitting \
             finer would breach the 0.105 m chord floor; start tangent: interior Catmull-Rom \
             tangent; finish tangent: boundary clamp (fan-out mean over maneuver boundary \
             pairs [a->b])"
        );
        assert_eq!(
            error.rejection(),
            (RejectionCode::LaneNotEmittable, Vec::new())
        );
        let Some(CurveFault::Span { cause, .. }) = error.curve_fault() else {
            panic!("the span keeps its fields");
        };
        let cause = cause.curve_fault().expect("sampling verdict");
        // 坐标取外层裁决，转角取最后一次试采样。
        assert_eq!(cause.location().as_deref(), Some("4368, 0, 2193.5"));
        assert_eq!(cause.precheck_turn_deg(), Some(1.953));
    }
}
