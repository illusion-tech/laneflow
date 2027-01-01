//! 浏览器接口。所有数组都是副本，页面不持有指向模块内存的视图。

use wasm_bindgen::JsError;
use wasm_bindgen::prelude::wasm_bindgen;

use crate::corridor::{CorridorDemo, TICK_MS};

/// 一次走廊演示。相同的车辆数与种子得到相同的过程。
#[wasm_bindgen(js_name = CorridorDemo)]
pub struct WebCorridorDemo(CorridorDemo);

#[wasm_bindgen(js_class = CorridorDemo)]
impl WebCorridorDemo {
    /// 装载走廊并放入车辆。
    ///
    /// # Errors
    ///
    /// 车辆数或种子不是 32 位无符号整数、车辆数超出场景允许的范围，或场景无法装载时抛出错误。
    #[wasm_bindgen(constructor)]
    pub fn new(vehicles: f64, seed: f64) -> Result<Self, JsError> {
        let vehicles = whole_number("车辆数", vehicles)? as usize;
        let seed = u64::from(whole_number("种子", seed)?);
        Ok(Self(CorridorDemo::new(vehicles, seed)?))
    }

    /// 推进整数拍。
    ///
    /// # Errors
    ///
    /// 拍数不是 32 位无符号整数，或任一拍失败时抛出错误；推进失败后本实例不再推进。
    pub fn advance(&mut self, ticks: f64) -> Result<(), JsError> {
        Ok(self.0.advance(whole_number("拍数", ticks)?)?)
    }

    /// 移走一辆行驶中的车，此后也不为它补充新车；从下一拍起输出中不再有它。
    ///
    /// # Errors
    ///
    /// 编号不是 32 位无符号整数，或路上没有这辆车时抛出错误，模拟不受影响。
    #[wasm_bindgen(js_name = removeVehicle)]
    pub fn remove_vehicle(&mut self, id: f64) -> Result<(), JsError> {
        Ok(self.0.remove_vehicle(whole_number("车辆编号", id)?)?)
    }

    /// 固定步长（毫秒）。
    #[wasm_bindgen(getter, js_name = tickMs)]
    #[must_use]
    pub fn tick_ms(&self) -> f64 {
        TICK_MS as f64
    }

    /// 已提交的拍数。
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn tick(&self) -> f64 {
        self.0.tick() as f64
    }

    /// 从创建到当前拍全部输出的摘要，64 位十六进制文本。
    #[wasm_bindgen(js_name = trajectoryDigest)]
    #[must_use]
    pub fn trajectory_digest(&self) -> String {
        self.0.trajectory_digest()
    }

    /// 全部车道折线的点，依次为 `x, z`（米）。
    #[wasm_bindgen(js_name = lanePoints)]
    #[must_use]
    pub fn lane_points(&self) -> Vec<f32> {
        self.0.scene().lane_points.clone()
    }

    /// 每条折线在车道点中的起点下标（按点计），末尾另有总点数。
    #[wasm_bindgen(js_name = laneStarts)]
    #[must_use]
    pub fn lane_starts(&self) -> Vec<u32> {
        self.0.scene().lane_starts.clone()
    }

    /// 停止线，每条依次为 `x, z, 方向 x, 方向 z`；顺序与 `signals()` 相同。
    #[wasm_bindgen(js_name = stopLines)]
    #[must_use]
    pub fn stop_lines(&self) -> Vec<f32> {
        self.0.scene().stop_lines.clone()
    }

    /// 绘制路面用的车道宽度（米）。
    #[wasm_bindgen(getter, js_name = laneWidth)]
    #[must_use]
    pub fn lane_width(&self) -> f32 {
        self.0.scene().lane_width_m
    }

    /// 各款车的名称，与首页车辆模型的名称相同。
    #[wasm_bindgen(js_name = modelNames)]
    #[must_use]
    pub fn model_names(&self) -> Vec<String> {
        let names = &self.0.scene().model_names;
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// 各款车的车身长度（米）；顺序与 `modelNames()` 相同。
    #[wasm_bindgen(js_name = modelLengths)]
    #[must_use]
    pub fn model_lengths(&self) -> Vec<f32> {
        self.0.scene().model_lengths_m.clone()
    }

    /// 路上每辆车的编号。车辆驶出后补充的新车使用新编号。
    #[wasm_bindgen(js_name = vehicleIds)]
    #[must_use]
    pub fn vehicle_ids(&self) -> Vec<u32> {
        self.0.frame().vehicle_ids.clone()
    }

    /// 每辆车的车型，是 `modelNames()` 的下标；顺序与 `vehicleIds()` 相同。
    #[wasm_bindgen(js_name = vehicleModels)]
    #[must_use]
    pub fn vehicle_models(&self) -> Vec<u8> {
        self.0.frame().vehicle_models.clone()
    }

    /// 每辆车依次为前杠中心 `x, z`（米）、朝向 `x, z` 与速度（米每秒）；顺序与
    /// `vehicleIds()` 相同。
    #[wasm_bindgen(js_name = vehicleStates)]
    #[must_use]
    pub fn vehicle_states(&self) -> Vec<f32> {
        self.0.frame().vehicle_states.clone()
    }

    /// 每条停止线的灯色：0 红、1 黄、2 绿。
    #[must_use]
    pub fn signals(&self) -> Vec<u8> {
        self.0.frame().signals.clone()
    }
}

/// JavaScript 的数值直接传给整数参数会被静默截断，这里先核对。
fn whole_number(name: &str, value: f64) -> Result<u32, JsError> {
    if value.trunc() == value && (0.0..=f64::from(u32::MAX)).contains(&value) {
        Ok(value as u32)
    } else {
        Err(JsError::new(&format!(
            "{name}必须是 0 到 {} 的整数，实际为 {value}",
            u32::MAX
        )))
    }
}
