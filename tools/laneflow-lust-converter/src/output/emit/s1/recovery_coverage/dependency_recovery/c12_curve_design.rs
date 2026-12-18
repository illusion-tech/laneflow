//! #1136 流 A：C12 单缺边（`sumo::-10100_1_0`）的曲线/分段设计变量有限探索与完整分量验收。
//! 执行口径冻结于 `research/issue-1136-c12-curve-design/plan.md`，方法事实来源为
//! `research/issue-1115-failed-curve-design/design.md`；本模块不改生产采样、compiler
//! 配置档、原成功几何、拓扑与控制锚点。首弦全参数域排除只对原固定 cubic 成立，span 0
//! 末弦见证仅为局部问题存在性、与排除正交并存；不预设恢复，零恢复为有效结论
//! （plan §1/§6）。共同基线按六路协调章程 v2 经 E0 冻结交付读取（plan §5）。

use super::*;

/// plan §1/§6 冻结样本与段容量：C12 唯一缺边，原诊断 span 0/4 → s=4，临时程序 ≤385 点。
const EDGES: [(&str, usize); 1] = [("sumo::-10100_1_0", 4)];
/// plan §2：span 0/1 接缝为规定倒圆切点（span 0 末弦见证对应位置），合段跨过须逐候选记录。
const PRESCRIBED_FILLET_SEAM_AFTER_SPAN: usize = 0;

/// 分组从 span 0 起按组容量切块；span 0/1 落入同一组即合段跨过规定倒圆接缝。
fn crosses_prescribed_fillet_seam(group: &str, reference_cubics: usize) -> bool {
    // `reference` 为原参考链对照（保留全部分界），与 `keep` 同为不跨缝。
    let group_size = match group {
        "reference" | "keep" => 1,
        "pair" => 2,
        "whole" => reference_cubics,
        other => panic!("unknown seam group {other}"),
    };
    PRESCRIBED_FILLET_SEAM_AFTER_SPAN / group_size
        == (PRESCRIBED_FILLET_SEAM_AFTER_SPAN + 1) / group_size
}

#[test]
fn c12_fillet_seam_crossing_tracks_group_boundaries() {
    // s=4：reference/keep 保留全部分界不跨缝；pair/whole 合并 span 0/1 即跨规定倒圆接缝。
    assert!(!crosses_prescribed_fillet_seam("reference", 4));
    assert!(!crosses_prescribed_fillet_seam("keep", 4));
    assert!(crosses_prescribed_fillet_seam("pair", 4));
    assert!(crosses_prescribed_fillet_seam("whole", 4));
    assert!(!crosses_prescribed_fillet_seam("keep", 2));
    assert!(crosses_prescribed_fillet_seam("whole", 2));
}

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
