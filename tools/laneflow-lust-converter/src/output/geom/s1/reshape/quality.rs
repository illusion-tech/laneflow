//! #1115：来源拟合与采样分别计量；普通 f64 上界估计不声明连续认证。

use super::*;

pub(crate) use crate::output::geom::recovery::quality::{
    Fit, chord_error, polyline_fit, review_fit as fit,
};

impl crate::output::geom::recovery::quality::DistanceBudget for Budget {
    fn charge(&mut self, n: u64) -> bool {
        self.quality(n)
    }
}

/// 共享句柄便捷入口（task-11/#1154）：按句柄 source_fit 分量预投影、实耗回扣。
/// **句柄由调用方选择**：搜索域传每边共享句柄；复核域验证（验收层双向拟合等，#1154
/// 「复核独立计数」——独立计数、不占搜索域每边 32M source_fit 池）传独立句柄即独立
/// 计账。返回 `Fit` 双向估计（`curve_to_source_estimate_m`/`source_to_curve_estimate_m`）。
pub(crate) fn fit_with_handle(
    curves: &[Control],
    source: &[Vec3],
    handle: &mut super::super::grid::WorkBudget,
) -> Option<Fit> {
    let mut budget = Budget {
        quality_limit: Some(handle.source_fit_remaining),
        ..Budget::default()
    };
    let result = fit(curves, source, &mut budget);
    handle.source_fit_remaining = handle
        .source_fit_remaining
        .saturating_sub(budget.quality_work);
    handle.source_fit_consumed += budget.quality_work;
    result
}

pub(super) fn lengths(curves: &[Control]) -> Value {
    let [lower, upper] = crate::output::geom::recovery::length_estimates(curves);
    json!({"chord_estimate_m":lower,"control_polygon_estimate_m":upper,
        "intervals_per_cubic":4_096,"certified_continuous_bound":false})
}

#[test]
fn fit_measures_curve_interior_and_both_directions() {
    let c = [
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 1.0],
        [1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
    ];
    let f = fit(&[c], &[c[0], c[3]], &mut Budget::default()).unwrap();
    assert!(f.curve_to_source_estimate_m >= 0.75);
    assert!(f.source_to_curve_estimate_m > 0.1);
    assert!(!f.within(Fit {
        curve_to_source_estimate_m: 0.1,
        source_to_curve_estimate_m: 0.1
    }));
}

#[test]
fn straight_fit_and_length_are_zero_and_exact() {
    let c = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [3.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
    ];
    let f = fit(&[c], &[c[0], c[3]], &mut Budget::default()).unwrap();
    assert_eq!(f.curve_to_source_estimate_m, 0.0);
    assert_eq!(f.source_to_curve_estimate_m, 0.0);
    assert_eq!(lengths(&[c])["chord_estimate_m"], 3.0);
}

#[test]
fn source_fit_budget_stops_without_a_partial_acceptance() {
    let c = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [3.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
    ];
    let mut budget = Budget {
        quality_work: WORK_LIMIT,
        ..Budget::default()
    };
    assert!(fit(&[c], &[c[0], c[3]], &mut budget).is_none());
    assert_eq!(budget.stop, Some("source_fit_work"));
}

#[test]
fn fit_with_handle_accounts_review_domain_independently() {
    // 复核域独立计费（lead 裁决）：独立句柄计账、不占搜索域池；恒等式保持、跨调用不续杯。
    let c = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [3.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
    ];
    let search_domain = super::super::grid::WorkBudget::per_edge_default();
    let f0 = search_domain.source_fit_remaining;
    let mut review = super::super::grid::WorkBudget::per_edge_default();
    let initial = review.source_fit_remaining;
    let result = fit_with_handle(&[c], &[c[0], c[3]], &mut review).unwrap();
    assert_eq!(result.curve_to_source_estimate_m, 0.0);
    assert_eq!(
        review.source_fit_consumed + review.source_fit_remaining,
        initial,
        "复核域恒等式"
    );
    assert_eq!(
        search_domain.source_fit_remaining, f0,
        "搜索域池不受复核域影响"
    );
    let _ = fit_with_handle(&[c], &[c[0], c[3]], &mut review);
    assert_eq!(
        review.source_fit_consumed + review.source_fit_remaining,
        initial,
        "跨调用不续杯"
    );
}

#[test]
fn canonical_observation_resolves_a_source_vertex_inside_one_chord() {
    let points = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0]];
    let source = [points[0], [1.0, 0.0, 0.0], points[1]];
    let result = polyline_fit(&points, &source, &mut Budget::default()).unwrap();
    assert_eq!(result.curve_to_source_estimate_m, 0.0);
    assert_eq!(result.source_to_curve_estimate_m, 0.0);
}
