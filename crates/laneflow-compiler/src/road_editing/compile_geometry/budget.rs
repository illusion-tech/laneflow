use crate::SourceLocation;
use crate::declaration::{
    AuthoringCurveCubicPointSpans, AuthoringCurveProgramDeclaration,
    AuthoringCurveSegmentDeclaration, AuthoringCurveSegmentPointSpans, CanonicalPoint3F32Input,
    CompiledGeometrySourceRange, CurvePointRole, RoadAlignmentDeclaration,
};
use crate::road_editing::geometry::{NumericFreezeError, NumericFreezeKind};

pub(super) struct GeometryScratchBudget {
    pub(super) limit: u64,
    pub(super) live_headroom: u64,
    pub(super) station_bytes: u64,
    /// 已由候选 retained base 预收费、但仍属于本阶段私有暂存区的输入 backing。
    pub(super) stage_base: u64,
    pub(super) live: u64,
    pub(super) peak: u64,
}

impl GeometryScratchBudget {
    pub(super) fn new(
        limit: u64,
        stage_base: u64,
        live_headroom: u64,
    ) -> Result<Self, GeometryCompilationError> {
        if stage_base > limit {
            return Err(GeometryCompilationError::ScratchLimit {
                limit,
                observed: stage_base,
            });
        }
        Ok(Self {
            limit,
            live_headroom,
            stage_base,
            station_bytes: 0,
            live: stage_base,
            peak: stage_base,
        })
    }

    pub(super) fn reserve<T>(&mut self, count: usize) -> Result<(), GeometryCompilationError> {
        let bytes = capacity_bytes::<T>(count).ok_or(GeometryCompilationError::ScratchLimit {
            limit: self.limit,
            observed: u64::MAX,
        })?;
        self.reserve_bytes(bytes)
    }

    pub(super) fn reserve_bytes(&mut self, bytes: u64) -> Result<(), GeometryCompilationError> {
        let observed = self.live.saturating_add(bytes);
        if observed > self.limit {
            return Err(GeometryCompilationError::ScratchLimit {
                limit: self.limit,
                observed,
            });
        }
        let observed_live = observed
            .saturating_sub(self.stage_base)
            .saturating_add(self.station_bytes);
        if observed_live > self.live_headroom {
            return Err(GeometryCompilationError::LiveLimit {
                limit: self.live_headroom,
                observed: observed_live,
            });
        }
        self.live = observed;
        self.peak = self.peak.max(self.live);
        Ok(())
    }

    pub(super) fn release<T>(&mut self, count: usize) {
        let bytes = capacity_bytes::<T>(count).expect("previously reserved scratch capacity");
        self.release_bytes(bytes);
    }

    pub(super) fn release_bytes(&mut self, bytes: u64) {
        self.live = self
            .live
            .checked_sub(bytes)
            .expect("scratch release matches a live reservation");
    }

    pub(super) fn remaining_capacity<T>(&self) -> u64 {
        let size = u64::try_from(core::mem::size_of::<T>()).unwrap_or(u64::MAX);
        debug_assert_ne!(size, 0, "geometry scratch never reserves zero-sized types");
        self.limit.saturating_sub(self.live) / size
    }

    pub(super) fn dynamic_live(&self) -> u64 {
        self.live
            .checked_sub(self.stage_base)
            .expect("stage base remains live for the whole geometry compilation")
            .saturating_add(self.station_bytes)
    }

    pub(super) fn dynamic_peak(&self) -> u64 {
        self.peak
            .checked_sub(self.stage_base)
            .expect("stage base remains live for the whole geometry compilation")
    }
}

pub(super) fn capacity_bytes<T>(count: usize) -> Option<u64> {
    u64::try_from(core::mem::size_of::<T>())
        .ok()
        .and_then(|size| {
            u64::try_from(count)
                .ok()
                .and_then(|count| size.checked_mul(count))
        })
}

pub(super) fn alignment_input_scratch_bytes(
    alignments: &[RoadAlignmentDeclaration],
) -> Option<u64> {
    alignments.iter().try_fold(
        capacity_bytes::<RoadAlignmentDeclaration>(alignments.len())?,
        |total, alignment| {
            // cubic 段的 point_spans 是 Box<AuthoringCurveCubicPointSpans>，指针已含在
            // AuthoringCurveSegmentDeclaration 尺寸内，此处按 cubic 段数补记 pointee，
            // 与 admission 侧 sizing 保持同一口径。
            let cubic_count = alignment
                .reference_line
                .segments
                .iter()
                .filter(|segment| {
                    matches!(
                        segment.point_spans,
                        AuthoringCurveSegmentPointSpans::CubicBezier(_)
                    )
                })
                .count();
            total
                .checked_add(capacity_bytes::<AuthoringCurveSegmentDeclaration>(
                    alignment.reference_line.segments.len(),
                )?)?
                .checked_add(capacity_bytes::<AuthoringCurveCubicPointSpans>(
                    cubic_count,
                )?)
        },
    )
}

/// 几何编译的资源用量：输出点数、来源范围数与 scratch/live 峰值。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::road_editing) struct GeometryCompilationUsage {
    pub(in crate::road_editing) station_bytes: u64,
    pub(in crate::road_editing) output_point_count: u64,
    pub(in crate::road_editing) output_source_range_count: u64,
    pub(in crate::road_editing) peak_scratch_bytes: u64,
    /// 不含调用方、既有 builder 与候选非几何 retained base 的几何工作峰值。
    pub(in crate::road_editing) peak_output_and_scratch_bytes: u64,
}

/// 几何编译的封闭预算：站行字节、点数、scratch 与 live 余量上限。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::road_editing) struct GeometryCompilationBudget {
    #[cfg(test)]
    pub(in crate::road_editing) shared_surface_jets: bool,
    pub(in crate::road_editing) station_row_byte_limit: u64,
    pub(in crate::road_editing) point_limit: u64,
    pub(in crate::road_editing) scratch_limit: u64,
    pub(in crate::road_editing) live_headroom: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CurveSizing {
    pub(super) point_count: usize,
    pub(super) source_range_count: usize,
}

/// 几何编译失败原因：数值冻结错误、scratch 超限或 live 字节超限。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::road_editing) enum GeometryCompilationError {
    Constraint(Box<(crate::RoadEditingNumericViolation, SourceLocation)>),
    StationCollision(Box<(SourceLocation, SourceLocation)>),
    Numeric {
        error: NumericFreezeError,
        source: Option<SourceLocation>,
    },
    ScratchLimit {
        limit: u64,
        observed: u64,
    },
    LiveLimit {
        limit: u64,
        observed: u64,
    },
}

impl From<NumericFreezeError> for GeometryCompilationError {
    fn from(value: NumericFreezeError) -> Self {
        Self::Numeric {
            error: value,
            source: None,
        }
    }
}

impl GeometryCompilationError {
    pub(super) fn with_numeric_source(self, source: SourceLocation) -> Self {
        match self {
            Self::Numeric {
                error,
                source: None,
            } => Self::Numeric {
                error,
                source: Some(source),
            },
            other => other,
        }
    }

    /// 数值错误优先落到 walk 层证明的 segment/point 级保留位置；证明不到时回退到
    /// declaration 级 span（诚实降级）。
    pub(super) fn with_curve_numeric_source(
        self,
        program: &AuthoringCurveProgramDeclaration,
        fallback: SourceLocation,
    ) -> Self {
        match self {
            Self::Numeric {
                error,
                source: None,
            } => Self::Numeric {
                source: Some(resolve_curve_error_site(error, program).unwrap_or(fallback)),
                error,
            },
            other => other,
        }
    }
}

/// 把 walk 层归因的 NumericErrorSite 解析回保留的 SourceLocation：
/// 起点角色对应 `… → CurveProgram.0 → Vec3F64.x`，segment 内 point 角色对应
/// `… → CurveSegment.1 → union variant → point field → Vec3F64.x`，仅 segment ordinal
/// 对应 segment span `[CurveSegment.1]`；site 为空或 ordinal 越界时返回 `None`。
pub(super) fn resolve_curve_error_site(
    error: NumericFreezeError,
    program: &AuthoringCurveProgramDeclaration,
) -> Option<SourceLocation> {
    let site = error.site();
    match (site.segment_ordinal, site.point_role) {
        (None, Some(CurvePointRole::Start)) => Some(program.start_span.clone()),
        (Some(segment_ordinal), Some(point_role)) => program
            .segments
            .get(usize::try_from(segment_ordinal).ok()?)?
            .point_spans
            .role(point_role)
            .cloned(),
        (Some(segment_ordinal), None) => program
            .segments
            .get(usize::try_from(segment_ordinal).ok()?)
            .map(|segment| segment.span.clone()),
        (None, _) => None,
    }
}

pub(super) fn remaining_points(limit: u64, used: u64) -> Result<u64, NumericFreezeError> {
    limit.checked_sub(used).ok_or(NumericFreezeError::from(
        NumericFreezeKind::GeometryPointLimit,
    ))
}

pub(super) fn charge_points(
    limit: u64,
    used: u64,
    additional: usize,
) -> Result<u64, NumericFreezeError> {
    let additional = u64::try_from(additional)
        .map_err(|_| NumericFreezeError::from(NumericFreezeKind::GeometryPointLimit))?;
    let total = used
        .checked_add(additional)
        .ok_or(NumericFreezeError::from(
            NumericFreezeKind::GeometryPointLimit,
        ))?;
    if total > limit {
        return Err(NumericFreezeError::from(
            NumericFreezeKind::GeometryPointLimit,
        ));
    }
    Ok(total)
}

pub(super) fn charge_source_ranges(
    limit: u64,
    used: u64,
    additional: usize,
) -> Result<u64, GeometryCompilationError> {
    let additional =
        u64::try_from(additional).map_err(|_| GeometryCompilationError::LiveLimit {
            limit,
            observed: u64::MAX,
        })?;
    used.checked_add(additional)
        .ok_or(GeometryCompilationError::LiveLimit {
            limit,
            observed: u64::MAX,
        })
}

pub(super) fn check_live_limit(
    limit: u64,
    scratch_bytes: u64,
    point_count: u64,
    source_range_count: u64,
) -> Result<u64, GeometryCompilationError> {
    let observed = scratch_bytes
        .saturating_add(
            u64::try_from(core::mem::size_of::<CanonicalPoint3F32Input>())
                .unwrap_or(u64::MAX)
                .saturating_mul(point_count),
        )
        .saturating_add(
            u64::try_from(core::mem::size_of::<CompiledGeometrySourceRange>())
                .unwrap_or(u64::MAX)
                .saturating_mul(source_range_count),
        );
    if observed > limit {
        return Err(GeometryCompilationError::LiveLimit { limit, observed });
    }
    Ok(observed)
}
