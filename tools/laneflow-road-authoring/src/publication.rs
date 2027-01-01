use std::sync::Arc;

use laneflow_compiler::{
    PortableObjectCandidate, PortablePublicationCandidate, PortablePublicationProvenance,
    build_portable_publication_descriptor, road_editing::RoadEditingModuleInput,
};
use laneflow_passability::{Condition, Confirmation, Decision, GapExclusion, Report};
use laneflow_static_network::SharedNetworkRevision;

use crate::{Authoring, Error, Review};

/// 两种确认分别按当前报告行序传入，默认均为空。排除只收窄覆盖范围。
#[derive(Clone, Copy, Debug, Default)]
pub struct Consent<'a> {
    pub exclusions: &'a [GapExclusion<'a>],
    pub confirmations: &'a [Confirmation<'a>],
}

/// 同时发布的来源、修订、三对象、LFCP 描述符和原判断依据。
pub struct Publication<'a> {
    review: &'a Review<'a>,
    descriptor: PortableObjectCandidate,
    condition: Condition,
    decision: Decision,
    consent: Consent<'a>,
}

impl<'a> Publication<'a> {
    #[must_use]
    pub fn modules(&self) -> &'a [RoadEditingModuleInput<'a>] {
        self.review.candidate.modules
    }

    #[must_use]
    pub fn network(&self) -> &'a Arc<SharedNetworkRevision> {
        &self.review.candidate.network
    }

    #[must_use]
    pub fn objects(&self) -> &'a PortablePublicationCandidate {
        &self.review.candidate.objects
    }

    #[must_use]
    pub fn descriptor(&self) -> &PortableObjectCandidate {
        &self.descriptor
    }

    #[must_use]
    pub fn report(&self) -> &'a Report<'a> {
        &self.review.report
    }

    #[must_use]
    pub fn condition(&self) -> Condition {
        self.condition
    }

    /// 保留原判断。已确认继续的发布仍显示 `Confirm`，原报告仍列出所有未证项。
    #[must_use]
    pub fn decision(&self) -> Decision {
        self.decision
    }

    #[must_use]
    pub fn consent(&self) -> Consent<'a> {
        self.consent
    }
}

impl<'published> Authoring<'published> {
    /// 只调整当前结果处理条件，沿用原报告。
    ///
    /// # Errors
    /// 已过期或取消的报告不能更改当前请求的条件。关闭时改选阻止条件会撤销本次查询。
    pub fn set_condition(
        &mut self,
        review: &Review<'_>,
        condition: Condition,
    ) -> Result<(), Error> {
        self.check_current(review)?;
        if matches!(
            review.report.request(),
            laneflow_passability::Request::Disabled
        ) && condition != Condition::ReportOnly
        {
            self.cancel_pending();
            return Err(Error::Analysis(
                laneflow_passability::Error::DisabledCondition,
            ));
        }
        self.condition = condition;
        Ok(())
    }

    /// 预览当前提交条件。此判断不能代替提交时的复核。
    ///
    /// # Errors
    /// 请求过期、已取消、条件非法或排除项不属于本次报告时拒绝。
    pub fn assess(
        &self,
        review: &Review<'_>,
        exclusions: &[GapExclusion<'_>],
    ) -> Result<Decision, Error> {
        self.check_current(review)?;
        let report = review.report();
        let network = review.candidate.network();
        let request = report.request();
        if exclusions.is_empty() {
            report.assess(network, request, self.condition)
        } else {
            report
                .assess_excluding(network, request, self.condition, exclusions)
                .map(|scope| scope.decision())
        }
        .map_err(Error::Analysis)
    }

    /// 提交到本工具的发布位置。必须在下一步交给宿主执行原有的认证或切换检查。
    ///
    /// # Errors
    /// 复核、继续确认或发布描述符构造失败时，来源、活动修订和报告一起保留原值。
    pub fn publish(
        &mut self,
        review: &'published Review<'published>,
        consent: Consent<'published>,
        publisher: &PortablePublicationProvenance,
    ) -> Result<&Publication<'published>, Error> {
        let decision = self.assess(review, consent.exclusions)?;
        match decision {
            Decision::Block => return Err(Error::Blocked),
            Decision::Confirm => {
                if consent.confirmations.is_empty() {
                    return Err(Error::ConfirmationRequired);
                }
                if !review
                    .report
                    .confirmations()
                    .eq(consent.confirmations.iter().copied())
                {
                    return Err(Error::InvalidConfirmation);
                }
            }
            Decision::Continue | Decision::Warn if !consent.confirmations.is_empty() => {
                return Err(Error::InvalidConfirmation);
            }
            Decision::Continue | Decision::Warn => {}
        }
        let candidate = review.candidate;
        let descriptor = build_portable_publication_descriptor(
            candidate.objects.clone(),
            publisher,
            candidate.format,
        )
        .map_err(Error::Publication)?;
        self.check_current(review)?;
        self.pending = None;
        self.candidate = None;
        Ok(self.published.insert(Publication {
            review,
            descriptor,
            decision,
            condition: self.condition,
            consent,
        }))
    }
}
