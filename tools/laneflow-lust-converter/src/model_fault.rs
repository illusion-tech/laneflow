//! 转换阶段报错的类别。

use crate::{Error, RejectionCode};

macro_rules! model_faults {
    ($( $(#[$group:meta])* $code:ident { $($kind:ident),+ $(,)? } )+) => {
        /// 转换阶段的一条报错违反的是哪一条约定。
        ///
        /// 测试按它和涉及的对象断言，不匹配说明文字。报告里使用的稳定类别见
        /// [`ModelFault::code`]；这里的名称只在 crate 内部使用，可以改名。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ModelFault {
            $($(
                #[allow(missing_docs)]
                $kind,
            )+)+
        }

        impl ModelFault {
            /// 报告里使用的稳定类别。
            #[must_use]
            pub const fn code(self) -> RejectionCode {
                match self {
                    $($(Self::$kind)|+ => RejectionCode::$code,)+
                }
            }
        }
    };
}

model_faults! {
    /// 来源路网的连接、内部车道或路口归属。
    SourceTopology {
        ConnectionEdgeUnknown,
        ConnectionEndpointInternal,
        ConnectionViaUnknown,
        ConnectionViaNotInternal,
        ConnectionLaneUnknown,
        ConnectionMappingAmbiguous,
        PointStubWithContinuation,
        PointStubWeldConflict,
        PointStubInChain,
        ManeuverDuplicate,
        ManeuverIdCollision,
        ManeuverDisconnected,
        ManeuverCycle,
        MovementIdCollision,
        ChainLaneNotInternal,
        ChainCycle,
        ChainAmbiguous,
        ChainTooDeep,
        ChainTerminalLaneMismatch,
        ChainTerminalMissing,
        LaneShapeEmpty,
        LaneAddressDuplicate,
        LaneLengthNotPositive,
        LaneSpeedNotPositive,
        EdgeJunctionMissing,
        JunctionOwnerMismatch,
        JunctionUnknown,
        JunctionCannotOwn,
        InternalLaneOrphan,
        InternalLanesSpanOwners,
        InternalLaneOwnerDisagrees,
        InternalLaneOwnerConflict,
        IntLaneNotInternal,
        NestedJunctionConflict,
        ApproachLaneUnknown,
        ApproachStripInvalid,
        JunctionNamespaceMissing,
        SourceJunctionMissing,
        SourceContourMissing,
        ArrivalLaneLengthInvalid,
    }
    /// 来源文件的结构或取值。
    SourceDocument {
        LocationAnchorMismatch,
    }
    /// 来源信号方案与受控连接。
    SourceSignal {
        StubStillStopLine,
        StubStillGated,
        SignalProgramsWithoutLinks,
        SignalProgramSetsDiffer,
        SignalControllerUnbound,
        SignalControllerUnknown,
        SignalLinkIndexDuplicate,
        SignalLinkIndexMissing,
        SignalLinkLaneUnknown,
        SignalLinkInternal,
        SignalLinkWithoutManeuver,
        SignalProgramNotStatic,
        SignalStateWidths,
        SignalStateCharacter,
        SignalStateTooShort,
        StopLineDestinationUnknown,
        StopLineConnectionWithoutManeuver,
    }
    /// 来源的车辆、车型或路线。
    SourceDemand {
        RouteEmpty,
        RouteStartUnknown,
        RouteWithoutLanePath,
        RouteHopMissing,
        RouteHopAmbiguous,
        RouteEdgeUnknown,
        RouteEdgeInternal,
        RouteLaneMissing,
        PopulationCandidateCount,
        PopulationTooSmall,
        VehicleIdDuplicate,
        VehicleIdEmpty,
        VehicleTypeUnknown,
        VehicleDepartPosition,
        VehicleRouteMissing,
        VehicleArrival,
        VTypeClassUnexpected,
        VTypeNotPinned,
        VTypeClassBus,
        VTypeDuplicate,
        VTypeMissing,
        VTypeGeometryFieldMissing,
        VTypeGeometryFieldInvalid,
        VTypeGeometryConfiguration,
        MaterialRowUnexpected,
        MaterialRowDuplicate,
        MaterialRowMissing,
        MaterialExplicitGeometry,
        MaterialLengthDiffers,
        MaterialGeometryInvalid,
        MaterialPhysicalMargin,
    }
    /// 接点位置保不住来源的到达站位或窗口站位。
    AttachmentUnavailable {
        ArrivalRangeInvalid,
        AttachmentLosesArrival,
        AttachmentLosesStation,
    }
    /// 重新生成的路口没有为全部机动取得连接。
    ConnectionMissing {
        ConnectionsUnqualified,
    }
    /// 来源的让行义务还没有门位与间隙方案。
    SourceYieldWithoutPlan {
        YieldObligationsWithoutPlan,
    }
    /// 局部试编选择的路口或机动不成立。
    TrialSelection {
        TrialYieldEvidenceMissing,
        TrialExcludesYieldManeuver,
        TrialContinuationUnqualified,
        TrialWithoutYield,
    }
    /// 转换器自身的一致性检查，或调用方式不成立。
    ConverterInvariant {
        JunctionWithoutMovement,
        MovementWithoutManeuver,
        StubManifestUnreadable,
        PinnedEntryMissing,
        SurveyNeedsRegeneration,
        RegenerationNeedsExecutable,
        RegenerationManeuverDuplicate,
        RegenerationManeuverForeign,
        RegenerationCoverageIncomplete,
        EndpointPlanMissing,
        SharedLaneGeometryMissing,
        SharedLaneLengthMissing,
        InjectedFailure,
    }
}

impl ModelFault {
    /// 出具这一类报错，写明涉及的对象和说明文字。
    pub(crate) fn at<S: ToString>(
        self,
        subjects: impl IntoIterator<Item = S>,
        text: impl Into<String>,
    ) -> Error {
        Error::Model {
            fault: self,
            subjects: subjects.into_iter().map(|s| s.to_string()).collect(),
            text: text.into(),
        }
    }

    /// 出具这一类报错，没有具体对象。
    pub(crate) fn because(self, text: impl Into<String>) -> Error {
        self.at(std::iter::empty::<String>(), text)
    }
}

#[cfg(test)]
mod tests {
    use super::ModelFault;
    use crate::RejectionCode;

    #[test]
    fn a_model_fault_reads_as_a_model_error_and_carries_its_category_and_objects() {
        let error =
            ModelFault::ChainCycle.at(["a_0"], "internal connection chain cycles at \"a_0\"");
        assert_eq!(
            error.to_string(),
            "invalid SUMO network model: internal connection chain cycles at \"a_0\""
        );
        assert_eq!(
            error.rejection(),
            (RejectionCode::SourceTopology, vec!["a_0".to_owned()])
        );
        assert_eq!(
            error.model_fault(),
            Some((ModelFault::ChainCycle, vec!["a_0"]))
        );

        // 另行登记的类别优先，原类别仍可查到。
        let reclassified = ModelFault::ConnectionsUnqualified
            .because("qualified 1/2")
            .rejected(RejectionCode::ConnectionMissing, ["m"]);
        assert_eq!(
            reclassified.rejection(),
            (RejectionCode::ConnectionMissing, vec!["m".to_owned()])
        );
        assert_eq!(
            reclassified.model_fault().map(|(fault, _)| fault),
            Some(ModelFault::ConnectionsUnqualified)
        );
    }
}
