//! 在浏览器里推进核对负载，与同一提交的原生结果比较。由 `xtask check-web-demo` 运行。
#![cfg(target_arch = "wasm32")]

use laneflow_web_demo::{VERIFY_SEEDS, VERIFY_TICKS, VERIFY_VEHICLES, WebCorridorDemo};
use wasm_bindgen::JsError;
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

wasm_bindgen_test_configure!(run_in_browser);

/// 原生程序给出的摘要，按 [`VERIFY_SEEDS`] 的顺序以逗号分隔。
const NATIVE_DIGESTS: Option<&str> = option_env!("LANEFLOW_WEB_DEMO_NATIVE_DIGESTS");

fn browser_digest(seed: u32) -> Result<String, JsError> {
    let mut demo = WebCorridorDemo::new(VERIFY_VEHICLES as f64, f64::from(seed))?;
    demo.advance(f64::from(VERIFY_TICKS))?;
    Ok(demo.trajectory_digest())
}

#[wasm_bindgen_test]
fn browser_digests_match_native() {
    let native: Vec<&str> = NATIVE_DIGESTS
        .expect("缺少原生摘要，请运行 `cargo run --locked -p xtask -- check-web-demo`")
        .split(',')
        .collect();
    assert_eq!(native.len(), VERIFY_SEEDS.len(), "native digest count");
    let mut failures = Vec::new();
    for (seed, native) in VERIFY_SEEDS.into_iter().zip(native) {
        match browser_digest(seed) {
            Ok(browser) if browser == native => {}
            Ok(browser) => failures.push(format!("种子 {seed}：浏览器 {browser}，原生 {native}")),
            Err(error) => failures.push(format!("种子 {seed}：{error:?}")),
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// 非整数与越界的参数必须报错，不能被静默截断成另一个负载。
#[wasm_bindgen_test]
fn invalid_arguments_are_rejected() {
    for (vehicles, seed) in [
        (f64::NAN, 0.0),
        (100.5, 0.0),
        (-100.0, 0.0),
        (100.0 + 4_294_967_296.0, 0.0),
        (49.0, 0.0),
        (201.0, 0.0),
        (100.0, -1.0),
        (100.0, 0.5),
    ] {
        assert!(
            WebCorridorDemo::new(vehicles, seed).is_err(),
            "vehicles {vehicles}, seed {seed}"
        );
    }
    let mut demo = WebCorridorDemo::new(100.0, 0.0).expect("valid demo");
    for ticks in [f64::NAN, f64::INFINITY, -1.0, 0.5] {
        assert!(demo.advance(ticks).is_err(), "ticks {ticks}");
    }
    assert!(
        demo.advance(1.0).is_ok(),
        "a rejected call leaves the demo usable"
    );
}
