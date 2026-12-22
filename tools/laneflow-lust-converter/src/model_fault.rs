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
        LaneWidthInvalid,
    }
    /// 来源文件的结构或取值。
    SourceDocument {
        LocationAnchorMismatch,
        VerifiedFileMissing,
        VerifiedFileNotUtf8,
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
        SignalAspectUnsupported,
        SignalsWithoutController,
        SourceSignalEvidence,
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
        MaterialRearOverhang,
        MaterialFrontOverhang,
        MaterialGroundClearance,
        MaterialSteeringAngle,
        MaterialSteeringRate,
        VehicleGeometryMissing,
        VehicleBodyInvalid,
    }
    /// 接点位置保不住来源的到达站位或窗口站位。
    AttachmentUnavailable {
        ArrivalRangeInvalid,
        AttachmentLosesArrival,
        AttachmentInvalid,
        StopLineWouldMove,
    }
    /// 重新生成的路口没有为全部机动取得连接。
    ConnectionMissing {
        ConnectionsUnqualified,
    }
    /// 须补占用互斥的机动受来源信号控制。
    OccupancyAtSignal {
        ExclusionAtSignal,
    }
    /// 来源的让行义务还没有门位与间隙方案。
    SourceYieldWithoutPlan {
        YieldObligationsWithoutPlan,
        SourceYieldUnqualified,
        YieldObligationsCyclic,
    }
    /// 局部试编选择的路口或机动不成立。
    TrialSelection {
        TrialYieldEvidenceMissing,
        TrialExcludesYieldManeuver,
        TrialContinuationUnqualified,
        TrialWithoutYield,
        TrialScopeInvalid,
        TrialSignalUsersMissing,
    }
    /// 来源让行与同一路口的信号没有分开。
    SourceYieldAtSignal {
        EntryStopConflict,
        YieldConflictAtSignal,
    }
    /// 来源请求行缺失或无法绑定。
    SourceRequestUnbound {
        SourceRequestEvidence,
    }
    /// 来源的续行不能用现有的门表达。
    SourceContinuation {
        ContinuationUnbound,
        ContinuationNeedsBothStages,
        ContinuationStagesMerged,
        ContinuationApproachDiffers,
        ContinuationOccupiedUnprotected,
    }
    /// 连接内部没有可设内部机动门的位置。
    InteriorGate {
        InteriorGateUnavailable,
    }
    /// 让行等候与同车道排队成环。
    YieldDeadlock {
        YieldWaitsCyclic,
    }
    /// 许可绿没有可执行的相位准入。
    SourcePermissiveGreen {
        PermissiveGreenUnqualified,
    }
    /// 车道的发布几何不能发射。
    LaneNotEmittable {
        LaneLengthDiverges,
    }
    /// 形状恢复没有找到可用的候选。
    RecoveryExhausted {
        RecoveryComponentRejected,
        RecoveryComponentUnsupported,
        RecoveryCandidateMissing,
        RecoveryPoolRejected,
        PairedNeedsNeighbors,
        PairingUnavailable,
    }
    /// 形状恢复用完了搜索额度。
    RecoveryBudget {
        AssignmentBudget,
        RecoveryCandidateBudget,
        RecoveryPoolUndecided,
        PairingBudget,
        BudgetPartitions,
        BudgetSourceFit,
        BudgetSampling,
        BudgetTangentScan,
        BudgetAdjacentCoordinates,
        BudgetInternalAllocation,
        BudgetMetricChords,
        BudgetSharedTurn,
        BudgetStopsCombined,
        BudgetArrivalFit,
        BudgetRankedTurn,
        PairedBudgetReviews,
        PairedBudgetPartitions,
        ReviewBudgetSourceFit,
        ReviewBudgetCandidateSlots,
        S1Budget,
        S1Exhausted,
    }
    /// 让行冲突通道。
    ConflictPassage {
        ConflictGateInvalid,
        PublishedPassagesChanged,
    }
    /// 门前的车道放不下车辆。
    GateStorage {
        GateStorageShort,
    }
    /// 发布的连接没有通过路面与扫掠核验。
    ConnectorCertification {
        ConnectorOffSurface,
    }
    /// 发布的换道窗口相对来源站位有增减，或无法证明。
    LaneChangeWindowChanged {
        LaneChangeWindowLost,
        LaneChangeWindowAdded,
        LaneChangeWindowUnproven,
    }
    /// 转换器自身的一致性检查，或调用方式不成立。
    ConverterInvariant {
        JunctionWithoutMovement,
        MovementWithoutManeuver,
        StubManifestUnreadable,
        PinnedEntryMissing,
        SurveyNeedsRegeneration,
        AssessmentJunctionUnknown,
        RegenerationNeedsExecutable,
        RegenerationManeuverDuplicate,
        RegenerationManeuverForeign,
        RegenerationCoverageIncomplete,
        EndpointPlanMissing,
        SharedLaneGeometryMissing,
        SharedLaneLengthMissing,
        InjectedFailure,
        LaneCenterlineMissing,
        RecoveryProgramsDisagree,
        RecoveryResultUnstable,
        MovementIdPrefix,
        ManeuverMovementUnknown,
        ManeuverGateRepeated,
        SignalPhaseIdPrefix,
        GateManeuverUnknown,
        StopLineUnresolved,
        StrictParticipantMissing,
        StrictSelectionMissing,
        HeadingEndpointChanged,
        ArchivePathInvalid,
        ArchivePathDuplicate,
        ArchiveSizeOverflow,
        ArchiveOctalField,
        RegenerationPlanInconsistent,
        ReplacementMissing,
        ReplacementDuplicate,
        ReplacementWithoutManeuver,
        SweepSurfaceMissing,
        PublishedReadbackIncomplete,
        YieldPolicyInconsistent,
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
            cause: None,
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
