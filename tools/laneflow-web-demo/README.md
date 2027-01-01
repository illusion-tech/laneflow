# 首页演示

官网首页的浏览器演示：在访客的浏览器里推进受保护转向走廊，输出车辆位姿与信号灯色，由页面
绘制。职责、接口要求与体积预算见[对外网站设计][website]第 5 节。

本 crate 是仓库内部工具，不发布，也不是 LaneFlow 的公开 API。它只核对一个场景在一个
浏览器里的结果，不表示浏览器是受支持的平台，也不改变 [ADR 0003][adr-0003] 与
[ADR 0028][adr-0028] 对确定性的承诺范围。

## 构建与核对

需要 `rust-toolchain.toml` 钉住的工具链、它的 `wasm32-unknown-unknown` 目标，以及与
`Cargo.lock` 中 `wasm-bindgen` 同版本的[命令行工具][wasm-bindgen-releases]（`wasm-bindgen` 与
`wasm-bindgen-test-runner`，放入 `PATH`）。核对另需 Chrome 与同版本的 ChromeDriver。

```powershell
rustup target add wasm32-unknown-unknown
cargo run --locked -p xtask -- build-web-demo
cargo run --locked -p xtask -- check-web-demo
```

`build-web-demo` 生成 `target/site/demo/` 并核对下载体积，其中：

- `laneflow_web_demo_bg.wasm`、`laneflow_web_demo.js` 与类型声明由 `wasm-bindgen` 生成，不入库；
- `native-digests.json` 是同一份源码的原生程序推进 6000 拍后的摘要，种子 0 到 4 各一个。

`check-web-demo` 先执行同样的构建，再在无界面 Chrome 中装载刚生成的模块，经下面的接口推进相同的
负载，逐个种子与原生摘要比较，不一致时给出种子与两个摘要。它同时核对返回的数组是副本、无效参数
会抛出错误。

## 页面接口

接口是 `CorridorDemo` 类，完整的方法与说明见生成的 `laneflow_web_demo.d.ts`：

| 成员                                          | 内容                                                                |
| --------------------------------------------- | ------------------------------------------------------------------- |
| `new CorridorDemo(车辆数, 种子)`              | 车辆数为 50 到 200；参数与操作相同时，过程相同                      |
| `advance(拍数)`                               | 推进整数拍，每拍 `tickMs` 毫秒                                      |
| `removeVehicle(编号)`                         | 移走一辆行驶中的车，此后不为它补充新车；从下一拍起输出中没有它      |
| `tick`                                        | 已提交的拍数                                                        |
| `vehicleIds()`、`vehicleStates()`             | 路上车辆的编号；每辆车的前杠中心 `x, z`、朝向 `x, z` 与速度         |
| `vehicleModels()`                             | 每辆车的车型，是 `modelNames()` 的下标                              |
| `modelNames()`、`modelLengths()`              | 各款车的名称与车身长度                                              |
| `signals()`                                   | 每条停止线的灯色：0 红、1 黄、2 绿                                  |
| `lanePoints()`、`laneStarts()`、`stopLines()` | 车道折线的点、每条折线的起点下标；停止线的位置 `x, z` 与方向 `x, z` |
| `laneWidth`                                   | 车道宽度                                                            |
| `trajectoryDigest()`                          | 从创建到当前拍的摘要，覆盖上面的全部输出                            |

- 路网与路线来自检入的走廊；五款车的尺寸与占比写在 `src/vehicles.rs`，创建实例时编制成参与者配置集。
- 坐标是规范坐标的 `x` 与 `z`，长度单位为米，速度单位为米每秒。所有数组都是副本。
- 车辆驶出后补充的新车使用新编号。页面在两拍之间插值时按编号配对，编号不同就不插值。
- 参数无效、路上没有要移走的车或推进失败时抛出错误。推进失败后该实例不再推进，页面须按失败处理。

[website]: ../../docs/design/website.md
[adr-0003]: ../../docs/adr/0003-runtime-tick-and-determinism.md
[adr-0028]: ../../docs/adr/0028-integer-millimeter-traffic-geometry.md
[wasm-bindgen-releases]: https://github.com/wasm-bindgen/wasm-bindgen/releases
