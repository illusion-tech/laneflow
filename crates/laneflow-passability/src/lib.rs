//! 基于受检共享静态路网的车辆准静态通过性分析。
//!
//! 目前提供单走廊独立试算。工况结论只覆盖声明的整段运动，不能证明路网基本覆盖，
//! 也不签发编制提交、借道或运行时准入许可。

mod input;
mod margin;
mod motion;
mod request;

pub use input::{ActiveHeave, ClearVolume, Coupling, Key, Limits, Strategy, Travel, Trial};
pub use laneflow_static_network::vehicle::Cancellation;
pub use margin::{Constraint, Location, Minimum, Part, Verdict};
pub use motion::{Gap, MotionReport};
pub use request::{
    Condition, Decision, Error, Report, ReportLimit, Request, Search, TrialReport, analyze,
};
