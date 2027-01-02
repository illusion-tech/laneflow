//! 基于受检共享静态路网的车辆准静态通过性分析。
//!
//! 路网清单核对与几何裁决独立。不能据此签发编制提交、借道或运行时准入许可。

mod budget;
mod control;
mod coverage;
mod input;
mod margin;
mod motion;
mod request;
mod reuse;
mod scope;
mod windows;

pub use budget::{RequestLimits, Resource};
pub use control::{Exclusion, Knot, SearchSummary, Witness};
pub use coverage::{
    Coverage, CoverageRow, FullNetwork, Journey, Link, RequiredSequence, Requirement, SurfaceIssue,
    Target, Via, Visit, basic_requirements,
};
pub use input::{
    ActiveBody, ClearVolume, Coupling, Domain, Key, Limits, Modes, Phase, Schedule, State,
    Strategy, Travel, Trial, VehicleBasis,
};
pub use laneflow_static_network::vehicle::Cancellation;
pub use margin::{Constraint, Location, Minimum, Part, Verdict};
pub use motion::{Axis, Gap, MotionReport, VolumeGap};
pub use request::{
    Condition, Confirmation, ConfirmationReason, Decision, Error, GapExclusion, Prepared,
    ReducedScope, Report, ReportLimit, Request, Search, TrialReport, analyze, analyze_affected,
    prepare,
};
pub use reuse::{Action, Baseline, BoundsSide, Execution, Fallback, Update};
pub use scope::{Envelope, Selection};
pub use windows::{WindowKind, WindowMode, WindowReport, WindowStep};

#[cfg(test)]
extern crate self as laneflow_passability;
#[cfg(test)]
mod allocation_tests;
#[cfg(test)]
#[path = "tests/support/mod.rs"]
mod fixture;
