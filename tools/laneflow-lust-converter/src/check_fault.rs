//! 校验阶段报错的类别。

use crate::{Error, RejectionCode};

macro_rules! check_faults {
    ($( $(#[$group:meta])* $stage:literal => $code:ident { $($kind:ident),+ $(,)? } )+) => {
        /// 校验阶段的一条报错没有通过的是哪一项校验。
        ///
        /// 每一类属于一个校验阶段，阶段名出现在报错文字里。同一类可以含有多条具体原因，
        /// 说明文字写明是哪一条；代码或测试需要区分时，拆成单独的类别。这里的名称只在
        /// crate 内部使用，可以改名。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum CheckFault {
            $($(
                #[allow(missing_docs)]
                $kind,
            )+)+
        }

        impl CheckFault {
            /// 报告里使用的稳定类别。
            #[must_use]
            pub const fn code(self) -> RejectionCode {
                match self {
                    $($(Self::$kind)|+ => RejectionCode::$code,)+
                }
            }

            /// 报错文字里的校验阶段名。
            #[must_use]
            pub const fn stage(self) -> &'static str {
                match self {
                    $($(Self::$kind)|+ => $stage,)+
                }
            }
        }
    };
}

check_faults! {
    // 来源目录与输出目录。
    "verify-source" => ConverterInvariant { SourceDirUnresolved }
    "anchor" => OutputTransaction { WorkingDirectoryUnavailable, OutputAtFilesystemRoot }
    "lock" => OutputTransaction { OutputLocked }
    "staging" => OutputTransaction { StagingPathOccupied }
    "publish" => OutputTransaction {
        BackupPathOccupied,
        OutputAnchorMoved,
        ManagedOutputNotRegular,
        RollbackIncomplete,
        MultipleStaleBackups,
        BackupUnowned,
        BackupEntrySymlink,
        BackupAmbiguous,
        PublishRecoveryIncomplete,
        BackupRecoveryIncomplete,
    }
    "cleanup" => OutputTransaction {
        StagingLeftBehind,
        BackupLeftBehind,
        RolledBackBackupLeftBehind,
    }

    // 编译与制品。
    "module input" => RoadEditingSource { ModuleInputInvalid }
    "S1 module input" => RoadEditingSource { RecoveryModuleInputInvalid }
    "road-editing source" => RoadEditingSource { RoadEditingSourceRejected }
    "compile" => CompilerRejected { CompilationRejected }
    "emit LFCA" => CompilerRejected { LfcaEmissionRejected }
    "post-emission" => CompilerRejected { LfcaPostCheckRejected }
    "portable provenance" => ConverterInvariant { ProvenanceInvalid }
    "regenerated LFCA geometry" => ConverterInvariant { RegeneratedGeometryChanged }

    // 读回核对。
    "junction regeneration scope" => ConverterInvariant {
        RegenerationScopeInconsistent,
        SourceConnectionUncovered,
    }
    "junction regeneration scope" => SourceTopology { LaneEndSharedByJunctions }
    "junction interaction trace" => InteractionPrecondition {
        TraceBindingInconsistent,
        PublishedChainMissing,
        ComparisonChainDiscontinuous,
        SourceSeamUnsupported,
    }
    "junction interaction readback" => InteractionPrecondition {
        ReadbackIncomplete,
        ReadbackChainDiscontinuous,
        AttachmentMismatch,
        PublishedSelfContact,
        PiecewiseWidthUnsupported,
        PairRejected,
    }
    "junction interaction readback" => ConnectionNearLane { ConnectionNearLane }
    "junction interaction readback" => ConnectionUnprotected { PairUnprotected }
    "junction interaction readback" => InteractionBudget { ReadbackBudget }
    "junction conflict passage" => ConflictPassage {
        PassageInputIncomplete,
        PassageSweepIncomplete,
        PassageVehicleInvalid,
        PassageGeometryInvalid,
        ContactMissing,
        ContactOutsideJunction,
        RemovedYieldContact,
        PassageReachesGate,
        PassageUnbounded,
        PassagePastExit,
        PassageExitRoomShort,
        PassageBlocksNextGate,
        PassageBudget,
    }

    "junction conflict readback" => ConverterInvariant {
        PublishedConflictMismatch,
        PublishedGateLevelMismatch,
    }

    // 制品读回后的车道校验。
    "lane readback" => LaneNewOverlap { LaneOverlapNew }

    // 形状恢复。
    "arrival recovery" => ConverterInvariant { ArrivalReadbackMismatch }
    "S1 qualification" => ConverterInvariant {
        PublishedIdentityMismatch,
        PublishedPathMismatch,
        PublishedGateMismatch,
        PublishedSignalMismatch,
        PublishedProgramMismatch,
        PublishedCountMismatch,
        PublishedGeometryMismatch,
        PublishedCutMismatch,
        RecoveryInputInconsistent,
    }
    "S1 qualification" => RecoveryExhausted {
        RecoveredShapeRejected,
        RecoveredShapeOutOfBounds,
        RecoveredGeometryInvalid,
        RecoveredShapeUnproven,
        RecoveredContactCreated,
        RecoveredOverlapNew,
        RecoveredMeetingsChanged,
        RecoveredCoverageChanged,
        RecoveredOrderUnproven,
        RecoveredOrderReversed,
    }
    "S1 qualification" => RecoveryBudget { RecoveredShapeBudget }
    "missing local neighbor" => RecoveryExhausted { LocalNeighborMissing }
    "maneuver branch meetings" => InteractionChangedMeetings { BranchMeetingsChanged }
    "strict branch readback" => InteractionChangedMeetings { StrictBranchChanged }

    // 路线与审计。
    "routes" => ConverterInvariant {
        NetworkUnreadable,
        CompiledRouteBindingInconsistent,
        SourceFragmentInvalid,
        GeneratedEdgeMismatch,
        RouteCatalogInvalid,
        RouteTerminalInvalid,
        PublishedArrivalMismatch,
    }
    "routes" => LaneNotEmittable { ArrivalCutsIncompatible, ArrivalGeometryRejected }
    "routes" => SourceDemand {
        VehicleRouteUnresolved,
        DepartureLaneForbidden,
        RouteConnectionMissing,
        RoadTransitionForbidden,
        CrossingRuleUnrepresented,
        LaneChangeUnmapped,
        NextGateBeforeClearance,
        ArrivalBeforeClearance,
        ArrivalStationUnmapped,
        ArrivalLaneUnreachable,
        ArrivalReferenceInvalid,
    }
    "route audit" => ConverterInvariant { AuditNetworkUnavailable, AuditRouteReleaseFailed }
    "route audit world" => ConverterInvariant { AuditWorldRejected, AuditPolicyMissing }
}

impl CheckFault {
    /// 出具这一类报错，写明涉及的对象和说明文字。
    pub(crate) fn at<S: ToString>(
        self,
        subjects: impl IntoIterator<Item = S>,
        message: impl Into<String>,
    ) -> Error {
        Error::Validation {
            fault: self,
            subjects: subjects.into_iter().map(|s| s.to_string()).collect(),
            message: message.into(),
        }
    }

    /// 出具编译器拒绝输入的报错，保留编译器的诊断。
    pub(crate) fn diagnosed(
        self,
        diagnostics: laneflow_compiler::DiagnosticBundle,
        message: impl Into<String>,
    ) -> Error {
        Error::Compiler {
            fault: self,
            message: message.into(),
            diagnostics: Box::new(diagnostics),
        }
    }

    /// 出具这一类报错，没有具体对象。
    pub(crate) fn because(self, message: impl Into<String>) -> Error {
        self.at(std::iter::empty::<String>(), message)
    }
}

#[cfg(test)]
mod tests {
    use super::CheckFault;
    use crate::RejectionCode;

    #[test]
    fn a_check_fault_supplies_the_stage_name_the_category_and_the_objects() {
        let error = CheckFault::PassagePastExit.at(["m"], "maneuver \"m\": past the exit");
        assert_eq!(
            error.to_string(),
            "junction conflict passage validation failed: maneuver \"m\": past the exit"
        );
        assert_eq!(
            error.rejection(),
            (RejectionCode::ConflictPassage, vec!["m".to_owned()])
        );

        // 外层补充上下文之后，类别、对象和内层的校验仍可查到。
        let outer = error.in_model_context(|inner| format!("group 3: {inner}"));
        assert_eq!(
            outer.to_string(),
            "invalid SUMO network model: group 3: junction conflict passage validation failed: \
             maneuver \"m\": past the exit"
        );
        assert_eq!(
            outer.rejection(),
            (RejectionCode::ConflictPassage, vec!["m".to_owned()])
        );
        assert_eq!(
            outer.check_fault(),
            Some((CheckFault::PassagePastExit, vec!["m"]))
        );
    }

    #[test]
    fn one_stage_can_hold_categories_for_different_outcomes() {
        // 读回核对的前提不成立与额度用完属于同一阶段，报告里是两类。
        let [incomplete, budget] = [CheckFault::ReadbackIncomplete, CheckFault::ReadbackBudget];
        assert_eq!(incomplete.stage(), budget.stage());
        assert_eq!(incomplete.code(), RejectionCode::InteractionPrecondition);
        assert_eq!(budget.code(), RejectionCode::InteractionBudget);
    }
}
