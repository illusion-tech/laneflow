//! 在浏览器里装载实际发布的模块，经生成的接口核对它。
//!
//! 由 `xtask check-web-demo` 运行：测试服务器的根目录就是 `target/site/demo/`，下面导入的是
//! 首页将要导入的同一个文件。本测试不链接演示 crate，只经过公开接口。
#![cfg(target_arch = "wasm32")]

use js_sys::{Array, Float32Array, Uint8Array, Uint32Array};
use serde_json::Value;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

wasm_bindgen_test_configure!(run_in_browser);

#[wasm_bindgen(raw_module = "/laneflow_web_demo.js")]
extern "C" {
    /// 装载同目录下的 `laneflow_web_demo_bg.wasm`。
    #[wasm_bindgen(js_name = default, catch)]
    async fn init() -> Result<JsValue, JsValue>;

    type CorridorDemo;
    #[wasm_bindgen(constructor, catch)]
    fn new(vehicles: f64, seed: f64) -> Result<CorridorDemo, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn advance(this: &CorridorDemo, ticks: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(method, getter, js_name = tickMs)]
    fn tick_ms(this: &CorridorDemo) -> f64;
    #[wasm_bindgen(method, getter)]
    fn tick(this: &CorridorDemo) -> f64;
    #[wasm_bindgen(method, getter, js_name = laneWidth)]
    fn lane_width(this: &CorridorDemo) -> f64;
    #[wasm_bindgen(method, js_name = modelNames)]
    fn model_names(this: &CorridorDemo) -> Array;
    #[wasm_bindgen(method, js_name = modelLengths)]
    fn model_lengths(this: &CorridorDemo) -> Float32Array;
    #[wasm_bindgen(method, js_name = trajectoryDigest)]
    fn trajectory_digest(this: &CorridorDemo) -> String;
    #[wasm_bindgen(method, js_name = lanePoints)]
    fn lane_points(this: &CorridorDemo) -> Float32Array;
    #[wasm_bindgen(method, js_name = laneStarts)]
    fn lane_starts(this: &CorridorDemo) -> Uint32Array;
    #[wasm_bindgen(method, js_name = stopLines)]
    fn stop_lines(this: &CorridorDemo) -> Float32Array;
    #[wasm_bindgen(method, js_name = vehicleIds)]
    fn vehicle_ids(this: &CorridorDemo) -> Uint32Array;
    #[wasm_bindgen(method, js_name = vehicleModels)]
    fn vehicle_models(this: &CorridorDemo) -> Uint8Array;
    #[wasm_bindgen(method, js_name = vehicleStates)]
    fn vehicle_states(this: &CorridorDemo) -> Float32Array;
    #[wasm_bindgen(method)]
    fn signals(this: &CorridorDemo) -> Uint8Array;
}

/// 与模块一起发布的 `native-digests.json` 的内容，身份与种子集合已由 xtask 核对。
const NATIVE_DIGESTS: Option<&str> = option_env!("LANEFLOW_WEB_DEMO_NATIVE_DIGESTS");

fn browser_digest(vehicles: f64, seed: f64, ticks: f64) -> Result<String, JsValue> {
    let demo = CorridorDemo::new(vehicles, seed)?;
    demo.advance(ticks)?;
    Ok(demo.trajectory_digest())
}

#[wasm_bindgen_test]
async fn published_module_matches_native() {
    let native: Value = serde_json::from_str(
        NATIVE_DIGESTS
            .expect("缺少原生摘要，请运行 `cargo run --locked -p xtask -- check-web-demo`"),
    )
    .expect("native digests are JSON");
    let number = |value: &Value| value.as_f64().expect("numeric field");
    let (vehicles, ticks) = (number(&native["vehicles"]), number(&native["ticks"]));
    init().await.expect("published module loads");

    let mut failures = Vec::new();
    for run in native["runs"].as_array().expect("native runs") {
        let seed = number(&run["seed"]);
        let native = run["digest"].as_str().expect("native digest");
        match browser_digest(vehicles, seed, ticks) {
            Ok(browser) if browser == native => {}
            Ok(browser) => failures.push(format!("种子 {seed}：浏览器 {browser}，原生 {native}")),
            Err(error) => failures.push(format!("种子 {seed}：{error:?}")),
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[wasm_bindgen_test]
async fn arrays_are_copies_with_the_documented_shape() {
    init().await.expect("published module loads");
    let demo = CorridorDemo::new(100.0, 0.0).expect("valid demo");
    assert_eq!((demo.tick(), demo.tick_ms()), (0.0, 16.0));
    assert!(demo.lane_width() > 0.0);
    let names = demo.model_names();
    assert!(names.length() > 0 && names.iter().all(|name| name.is_string()));
    assert_eq!(demo.model_lengths().length(), names.length());
    let starts = demo.lane_starts().to_vec();
    assert_eq!(starts.first(), Some(&0));
    assert_eq!(
        starts.last().map(|end| end * 2),
        Some(demo.lane_points().length())
    );
    assert_eq!(demo.stop_lines().length(), demo.signals().length() * 4);
    assert_eq!(demo.vehicle_ids().length(), 100);
    let models = demo.vehicle_models().to_vec();
    assert_eq!(models.len(), 100);
    assert!(
        models
            .iter()
            .all(|model| u32::from(*model) < names.length())
    );

    // 推进不改变已经取出的数组，改写取出的数组也不影响之后的读取。
    let before = demo.vehicle_states();
    assert_eq!(before.length(), 100 * 5);
    let snapshot = before.to_vec();
    demo.advance(60.0).expect("valid ticks");
    assert_eq!(demo.tick(), 60.0);
    assert_eq!(before.to_vec(), snapshot);
    let after = demo.vehicle_states().to_vec();
    assert_ne!(after, snapshot);
    demo.vehicle_states().fill(0.0, 0, 5);
    demo.signals().fill(9, 0, 1);
    assert_eq!(demo.vehicle_states().to_vec(), after);
    assert!(demo.signals().to_vec().iter().all(|aspect| *aspect <= 2));
}

/// 非整数与越界的参数必须抛出错误，不能被静默截断成另一个负载。
#[wasm_bindgen_test]
async fn invalid_arguments_throw() {
    init().await.expect("published module loads");
    let is_error = |error: &JsValue| error.is_instance_of::<js_sys::Error>();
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
        let error = CorridorDemo::new(vehicles, seed).err();
        assert!(
            error.as_ref().is_some_and(is_error),
            "vehicles {vehicles}, seed {seed}"
        );
    }
    let demo = CorridorDemo::new(100.0, 0.0).expect("valid demo");
    for ticks in [f64::NAN, f64::INFINITY, -1.0, 0.5] {
        let error = demo.advance(ticks).err();
        assert!(error.as_ref().is_some_and(is_error), "ticks {ticks}");
    }
    assert_eq!(demo.tick(), 0.0);
    demo.advance(1.0)
        .expect("a rejected call leaves the demo usable");
}
