//! LFRE 道路编制工具。只有当前完整报告满足提交条件后才生成发布描述符。
//! 提交只更换工具内的发布。宿主负责持久化、认证和运行时修订切换。
//!
//! 普通编制默认只做原有检查，调用方无需构造工况。
//!
//! ```no_run
//! use laneflow_compiler::{PortablePublicationProvenance, road_editing::RoadEditingModuleInput};
//! use laneflow_road_authoring::{Authoring, BuildOptions, Consent, Error, Validation};
//!
//! fn compile_roads(
//!     inputs: &[RoadEditingModuleInput<'_>],
//!     options: BuildOptions<'_>,
//!     publisher: &PortablePublicationProvenance,
//! ) -> Result<(), Error> {
//!     let mut tool = Authoring::default();
//!     let candidate = tool.prepare(inputs, options)?;
//!     let review = tool.start(&candidate, Validation::default())?.run()?;
//!     let publication = tool.publish(&review, Consent::default(), publisher)?;
//!     assert_eq!(publication.objects().network_revision(), candidate.network().network_revision());
//!     Ok(())
//! }
//! ```

mod candidate;
mod publication;

use std::{fmt, num::NonZeroUsize, sync::Arc};

pub use candidate::{BuildOptions, Candidate};
use laneflow_compiler::{DiagnosticBundle, PortableEmissionError, PortablePublicationError};
use laneflow_format::FormatError;
use laneflow_passability::{
    Baseline, Cancellation, Condition, Error as AnalysisError, FullNetwork, Report, Request,
    RequestLimits, Selection, prepare,
};
use laneflow_static_network::{BuildError, SharedNetworkRevision};
pub use publication::{Consent, Publication};

#[derive(Debug)]
pub enum Error {
    Compile(DiagnosticBundle),
    Base(FormatError),
    Emit(PortableEmissionError),
    Publication(PortablePublicationError),
    Build(BuildError),
    Analysis(AnalysisError),
    Stale,
    Blocked,
    ConfirmationRequired,
    InvalidConfirmation,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compile(e) => write!(f, "道路编译失败，诊断为 {:?}", e.diagnostics()),
            Self::Base(e) => write!(f, "差异基线预检失败 {e:?}"),
            Self::Emit(e) => write!(f, "候选发射失败 {e:?}"),
            Self::Publication(e) => write!(f, "制品检查或描述符生成失败 {e:?}"),
            Self::Build(e) => write!(f, "共享路网构建失败 {e:?}"),
            Self::Analysis(e) => write!(f, "通过性请求失败 {e}"),
            Self::Stale => f.write_str("候选、基线或请求已过期"),
            Self::Blocked => f.write_str("报告未满足提交条件"),
            Self::ConfirmationRequired => f.write_str("须明确确认当前报告列出的未证工况"),
            Self::InvalidConfirmation => f.write_str("确认与当前报告的工况及原因不符"),
        }
    }
}
impl std::error::Error for Error {}

/// 编制只接受带有基本覆盖清单的请求。独立行程试算留在分析包。
#[derive(Clone, Copy, Debug, Default)]
pub enum Scope<'a> {
    #[default]
    Disabled,
    Full(&'a FullNetwork<'a>),
    Selected(&'a Selection<'a>),
    Affected(&'a FullNetwork<'a>),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Validation<'a> {
    pub scope: Scope<'a>,
    pub condition: Condition,
}

/// 一个发布位置。调用方保留当前发布借用的来源、候选、清单、报告及明确确认。
/// 每次提交同时撤销待处理工作，故同一候选只可能对应编制时的那一份发布基线。
#[derive(Default)]
pub struct Authoring<'published> {
    published: Option<Publication<'published>>,
    candidate: Option<Arc<SharedNetworkRevision>>,
    pending: Option<Arc<Cancellation>>,
    condition: Condition,
}

/// 可交给后台执行的单次查询。只在受影响范围下借用既有报告。
pub struct Job<'a, 'base> {
    candidate: &'a Candidate<'a>,
    scope: Scope<'a>,
    baseline: Option<Baseline<'base>>,
    stop: Arc<Cancellation>,
}

/// 固定原候选、原始请求与整份报告，不能由外部拼装或更改。
pub struct Review<'a> {
    candidate: &'a Candidate<'a>,
    report: Report<'a>,
    stop: Arc<Cancellation>,
}

impl<'a> Review<'a> {
    #[must_use]
    pub fn report(&self) -> &Report<'a> {
        &self.report
    }
}

impl<'a> Job<'a, '_> {
    /// 仅取消本次查询。计算完成后、提交之前仍可取消。
    #[must_use]
    pub fn cancellation(&self) -> Arc<Cancellation> {
        Arc::clone(&self.stop)
    }

    /// 只读求证。结果返回时，编制工具还须检查请求是否仍然有效。
    ///
    /// # Errors
    /// 清单无效、分析失败或查询取消时不返回部分结果。
    pub fn run(self) -> Result<Review<'a>, Error> {
        self.run_with(RequestLimits::MAX, NonZeroUsize::MIN)
    }

    /// 降低本次请求的总额或指定执行线程上限。全部工况共享一次预检，默认入口串行执行。
    ///
    /// # Errors
    /// 输入、额度、线程或取消检查失败时，不交付可提交的部分结果。
    pub fn run_with(
        self,
        limits: RequestLimits,
        workers: NonZeroUsize,
    ) -> Result<Review<'a>, Error> {
        let request = match self.scope {
            Scope::Disabled => Request::Disabled,
            Scope::Full(plan) | Scope::Affected(plan) => Request::Full(plan),
            Scope::Selected(selection) => Request::Selected(selection),
        };
        let prepared = prepare(self.candidate.network(), request, limits, &self.stop)
            .map_err(Error::Analysis)?;
        let report = if matches!(self.scope, Scope::Affected(_)) {
            prepared.run_affected(self.baseline, workers)
        } else {
            prepared.run(workers)
        }
        .map_err(Error::Analysis)?;
        Ok(Review {
            candidate: self.candidate,
            report,
            stop: self.stop,
        })
    }
}

impl<'published> Authoring<'published> {
    #[must_use]
    pub fn published(&self) -> Option<&Publication<'published>> {
        self.published.as_ref()
    }

    fn cancel_pending(&mut self) {
        if let Some(stop) = self.pending.take() {
            stop.cancel();
        }
    }

    /// 放弃当前编辑及其查询，保留上一次发布。
    pub fn discard(&mut self) {
        self.cancel_pending();
        self.candidate = None;
    }

    /// 对当前受检候选发起一次查询。即使清单或修订号相同，旧查询也随之失效。
    ///
    /// # Errors
    /// 拒绝其他编制位置、过期候选和关闭验证时的阻止条件。
    pub fn start<'a>(
        &mut self,
        candidate: &'a Candidate<'a>,
        validation: Validation<'a>,
    ) -> Result<Job<'a, 'published>, Error> {
        self.check_candidate(candidate)?;
        self.cancel_pending();
        if matches!(validation.scope, Scope::Disabled)
            && validation.condition != Condition::ReportOnly
        {
            return Err(Error::Analysis(AnalysisError::DisabledCondition));
        }
        let baseline = if matches!(validation.scope, Scope::Affected(_)) {
            self.published.as_ref().map(|previous| Baseline {
                network: previous.network(),
                report: previous.report(),
            })
        } else {
            None
        };
        let stop = Arc::new(Cancellation::default());
        self.pending = Some(Arc::clone(&stop));
        self.condition = validation.condition;
        Ok(Job {
            candidate,
            scope: validation.scope,
            baseline,
            stop,
        })
    }

    fn check_candidate(&self, candidate: &Candidate<'_>) -> Result<(), Error> {
        if !self
            .candidate
            .as_ref()
            .is_some_and(|n| Arc::ptr_eq(n, &candidate.network))
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn check_current(&self, review: &Review<'_>) -> Result<(), Error> {
        self.check_candidate(review.candidate)?;
        if !self
            .pending
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &review.stop))
        {
            return Err(Error::Stale);
        }
        if review.stop.is_cancelled() {
            return Err(Error::Analysis(AnalysisError::Cancelled));
        }
        Ok(())
    }
}
