//! 来源文件内容不符合转换器约定时的报错。

use crate::RejectionCode;

/// 精确十进制运算中溢出的那一步。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecimalStep {
    Subtraction,
    Addition,
    Midpoint,
    Rescale,
    Pow10,
}

impl std::fmt::Display for DecimalStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Subtraction => "subtraction",
            Self::Addition => "addition",
            Self::Midpoint => "midpoint",
            Self::Rescale => "rescale",
            Self::Pow10 => "pow10",
        })
    }
}

/// 来源文件的内容不符合转换器的约定。
///
/// 每个变体写明是哪一条约定和涉及的对象。类别见 [`SourceFault::code`]。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceFault {
    #[error("expected root <net>, found <{found}>")]
    UnexpectedRoot { found: String },
    #[error(
        "duplicate junction id {id:?}: earlier declaration type={earlier_type:?} conflicts with this one"
    )]
    DuplicateJunction { id: String, earlier_type: String },
    #[error(
        "duplicate tlLogic id {id:?}: earlier declaration type={earlier_type:?} conflicts with this one"
    )]
    DuplicateTlLogic { id: String, earlier_type: String },
    #[error(
        "duplicate edge id {id:?}: earlier declaration function={earlier_internal:?} conflicts with this one"
    )]
    DuplicateEdge { id: String, earlier_internal: bool },
    #[error("duplicate lane id {id:?} declared on multiple (edge, index) addresses")]
    DuplicateLane { id: String },
    #[error("SUMO network contains no <lane> elements")]
    NoLanes,
    #[error("SUMO network missing <location>")]
    LocationMissing,
    #[error("SUMO network declares multiple <location> elements")]
    LocationRepeated,
    #[error("lane {id:?} shape must contain at least two points")]
    LaneShapeTooShort { id: String },
    #[error("junction {junction:?} shape: {reason}")]
    JunctionShape { junction: String, reason: String },
    #[error("connection {from_edge:?}->{to_edge:?} must set both @tl and @linkIndex or neither")]
    ConnectionSignalHalfSet { from_edge: String, to_edge: String },
    #[error("tlLogic {id:?} has no <phase> children")]
    TlLogicWithoutPhases { id: String },
    #[error("tll.static.xml contains no <tlLogic> elements")]
    NoStaticTlLogics,
    #[error("duplicate tlLogic id {id:?} in tll.static.xml")]
    DuplicateStaticTlLogic { id: String },
    #[error("<{element}> missing required attribute @{attribute}")]
    AttributeMissing { element: String, attribute: String },
    #[error("expected comma-separated pair, got {raw:?}")]
    NotPair { raw: String },
    #[error("expected four comma-separated decimals, got {raw:?}")]
    NotQuad { raw: String },
    #[error("invalid u32 for {field}: {raw:?}")]
    NotU32 { field: String, raw: String },

    #[error("vtypes file contains no <vType> elements")]
    NoVTypes,
    #[error("duplicate vType id {id:?}")]
    DuplicateVType { id: String },
    #[error("vType {id}: missing value for {key}")]
    VTypeParameterWithoutValue { id: String, key: String },
    #[error("vType {id}: duplicate geometry field {key}")]
    VTypeGeometryRepeated { id: String, key: String },

    #[error("DUE source_file_ordinal must be 0..=2, got {ordinal}")]
    DueFileOrdinal { ordinal: u8 },
    #[error("DUE vehicle ordinal overflowed u64")]
    DueVehicleOrdinalOverflow,
    #[error("DUE vehicle {vehicle:?} declares multiple inline <route> elements")]
    DueRouteRepeated { vehicle: String },
    #[error("DUE vehicle {vehicle:?} route has no edges")]
    DueRouteEmpty { vehicle: String },

    #[error("parking polygon count overflows u64")]
    ParkingCountOverflow,

    #[error("exact decimal token must not be empty")]
    DecimalEmpty,
    #[error("invalid exact decimal token {token:?}")]
    DecimalCharacters { token: String },
    #[error("invalid exact decimal integer part in {token:?}")]
    DecimalIntegerPart { token: String },
    #[error("invalid exact decimal fractional part in {token:?}")]
    DecimalFractionalPart { token: String },
    #[error("exact decimal fractional scale too large in {token:?}")]
    DecimalScaleTooLarge { token: String },
    #[error("exact decimal magnitude overflow in {token:?}")]
    DecimalMagnitude { token: String },
    #[error("exact decimal {step} overflowed i128")]
    DecimalOverflow { step: DecimalStep },
    #[error("internal exact decimal rescale requested a smaller scale")]
    DecimalRescaleSmaller,
    #[error("failed to convert exact decimal {text:?} to binary64: {reason}")]
    DecimalNotBinary64 { text: String, reason: String },
    #[error("duration/offset must be a strictly positive exact decimal")]
    DurationNotPositive,
    #[error("duration/offset millisecond conversion overflowed")]
    DurationOverflow,
    #[error("duration/offset {value} is not an exact integer number of milliseconds")]
    DurationNotWholeMillis { value: String },
    #[error("duration/offset millisecond value does not fit in u64")]
    DurationTooLarge,
    #[error("offset must not be negative")]
    OffsetNegative,
}

impl SourceFault {
    /// 报告里使用的类别：数值不能按精确十进制处理，或文件的结构与取值不符合约定。
    #[must_use]
    pub const fn code(&self) -> RejectionCode {
        match self {
            Self::DecimalEmpty
            | Self::DecimalCharacters { .. }
            | Self::DecimalIntegerPart { .. }
            | Self::DecimalFractionalPart { .. }
            | Self::DecimalScaleTooLarge { .. }
            | Self::DecimalMagnitude { .. }
            | Self::DecimalOverflow { .. }
            | Self::DecimalRescaleSmaller
            | Self::DecimalNotBinary64 { .. }
            | Self::DurationNotPositive
            | Self::DurationOverflow
            | Self::DurationNotWholeMillis { .. }
            | Self::DurationTooLarge
            | Self::OffsetNegative => RejectionCode::SourceNumber,
            _ => RejectionCode::SourceDocument,
        }
    }

    /// 涉及的来源对象的标识。没有具体对象的变体返回空。
    #[must_use]
    pub fn subjects(&self) -> Vec<String> {
        match self {
            Self::DuplicateJunction { id, .. }
            | Self::DuplicateTlLogic { id, .. }
            | Self::DuplicateEdge { id, .. }
            | Self::DuplicateLane { id }
            | Self::LaneShapeTooShort { id }
            | Self::TlLogicWithoutPhases { id }
            | Self::DuplicateStaticTlLogic { id }
            | Self::DuplicateVType { id }
            | Self::VTypeParameterWithoutValue { id, .. }
            | Self::VTypeGeometryRepeated { id, .. } => vec![id.clone()],
            Self::JunctionShape { junction, .. } => vec![junction.clone()],
            Self::ConnectionSignalHalfSet { from_edge, to_edge } => {
                vec![from_edge.clone(), to_edge.clone()]
            }
            Self::DueRouteRepeated { vehicle } | Self::DueRouteEmpty { vehicle } => {
                vec![vehicle.clone()]
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DecimalStep, SourceFault};
    use crate::{Error, RejectionCode};

    #[test]
    fn a_source_fault_reads_as_a_model_error_and_carries_its_category_and_objects() {
        let error = Error::from(SourceFault::DuplicateLane {
            id: "a_0".to_owned(),
        });
        assert_eq!(
            error.to_string(),
            "invalid SUMO network model: duplicate lane id \"a_0\" declared on multiple (edge, index) addresses"
        );
        assert_eq!(
            error.rejection(),
            (RejectionCode::SourceDocument, vec!["a_0".to_owned()])
        );

        let number = Error::from(SourceFault::DecimalOverflow {
            step: DecimalStep::Midpoint,
        });
        assert_eq!(
            number.to_string(),
            "invalid SUMO network model: exact decimal midpoint overflowed i128"
        );
        assert_eq!(
            number.rejection(),
            (RejectionCode::SourceNumber, Vec::new())
        );
    }
}
