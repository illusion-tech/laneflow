//! #1111：固定四条真实边的诊断与校准。

use super::*;

mod closure;
mod cohort2_coverage;
mod coverage;
mod e1_diagnosis;
mod experiment;
mod float_roundtrip;
mod resource_boundary;
pub(super) mod shared_baseline;
mod signal_diag_2;
mod witness_guided_search;

const EDGES: [&str; 4] = [
    "sumo::-10004_5_1",
    "sumo::-7348_3_0",
    "sumo::-16502_0_0",
    "sumo::-28860_3_0",
];

#[test]
fn reached_chord_reuse_preserves_calibrated_positive_candidates() {
    let inputs: Value = serde_json::from_str(include_str!(
        "../../../../../../tests/fixtures/issue-1107-inputs.json"
    ))
    .unwrap();
    let reference: Value = serde_json::from_str(include_str!(
        "../../../../../../tests/fixtures/issue-1111-positive-calibration.json"
    ))
    .unwrap();
    for &id in &EDGES[..2] {
        let search = sampler::grid::search(&measurement::input(&inputs[id]));
        let candidates: Value =
            serde_json::from_str(&recovery::candidates(&search).to_string()).unwrap();
        assert_eq!(
            candidates, reference["edges"][id]["candidates"],
            "same BFS representatives"
        );
        assert_eq!(search.candidates.len(), 8);
        assert!(
            search.report["counts"]["previously_reached_chords_skipped"]
                .as_u64()
                .unwrap()
                > 0
        );
    }
}
