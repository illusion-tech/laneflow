//! #1131 流 A：C29+C17 失败边的曲线/分段设计变量有限探索与完整组合验收。
//! 执行口径冻结于 `research/issue-1131-curve-design-c29-c17/plan.md`，方法事实来源为
//! `research/issue-1115-failed-curve-design/design.md`；本模块不改生产采样、compiler
//! 配置档、原成功几何、拓扑与控制锚点。计划与冻结实现不一致时停止该处执行并重新授权，
//! 不得单向迁就（plan §7）。三条未决边的定位是有限设计变量探索：零恢复、族耗尽、
//! 预算停止分别保存，均不写可行或不可行结论（plan §6）。

use super::*;

/// plan §1/§6 冻结样本与段容量表：顺序即搜索顺序，`s` 为原修复参考链实际 cubic 数。
const EDGES: [(&str, usize); 4] = [
    ("sumo:--30452_0", 3),
    ("sumo::-20112_0_0", 4),
    ("sumo::-10564_3_0", 2),
    ("sumo::-10564_6_0", 3),
];

#[test]
fn curve_capacity_parameterization_keeps_the_frozen_six_default() {
    assert_eq!(sampler::reshape::policy()["reference_cubics_max"], 6);
    for (id, max_curves) in EDGES {
        assert_eq!(
            sampler::reshape::policy_with_curve_cap(max_curves)["reference_cubics_max"],
            json!(max_curves),
            "{id} curve capacity"
        );
    }
}
