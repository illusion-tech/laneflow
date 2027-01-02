# laneflow-road-authoring

这个 Rust 工具库从一组完整的 LFRE 道路编辑模块编制路网。在提交到工具的发布位置前，
调用方可以要求[车辆准静态通过性分析][design]。默认关闭。分析使用已受检的同一份路网，
切换车型、载荷和策略无需重新编译。普通编译入口与直接接入运行时的宿主仍按各自原有合同工作。

## 从来源到发布

1. 为一个发布位置创建 `Authoring::default()`。用 `RoadEditingModuleInput` 逐模块提供文档键和
   LFRE 字节，向 `prepare` 传入完整模块清单和 `BuildOptions`。明确给出编译限额、编译器来源、
   格式上限和建网选项。首次发射使用创世基线，后续使用上一次成功发布的 LFCA。
2. `prepare` 完成准入、编译、发射、成套检查和共享静态路网构建。用返回的
   `Candidate::network()` 只读查询，按[分析包说明][analysis]准备清单。若本次关闭验证，可省去清单。
3. `start` 固定本次候选、验证范围和提交条件。调用 `Job::run` 取得 `Review`，可在作用域线程中执行。
   默认串行。需要限制整个请求的额度或指定线程数上限时，改用 `Job::run_with(limits, workers)`。
   查看 `review.report()` 中的工况、运动明细、覆盖缺口、预留、执行量和复用情况。
   若预检返回 `Error::Analysis(AnalysisError::Budget(resource))`，本次没有可提交的报告。
4. `assess` 预览判断。需要时单独确认覆盖排除或继续条件。仅更改结果处理可用 `set_condition`
   重判原报告。更改验证策略、目标、额度或范围时重新 `start`。
5. 向 `publish` 提交原 `Review`、`Consent` 与发布者来源。工具复核条件，通过编译器从同一套
   制品构造 LFCP，再检查取消信号。成功时，`published()` 返回的
   `Publication` 持有受检修订、LFCA、LFSM、LFSD、LFCP 和提交判断。`publish` 同时返回
   `Receipt`，用 `publication()` 访问同一份发布，用 `modules()`、`report()` 和 `consent()`
   取回原来源、报告和确认。保留回执期间，调用方须保留本次候选、来源、清单、报告及确认。

例如，已经有 `candidate`、该候选的全量清单 `plan` 和发布者来源 `publisher` 时，
以下调用只允许所有目标均已证通过、覆盖完整的候选提交。

```rust
use laneflow_passability::Condition;
use laneflow_road_authoring::{Consent, Scope, Validation};

let validation = Validation {
    scope: Scope::Full(&plan),
    condition: Condition::RequirePass,
};
let review = tool.start(&candidate, validation)?.run()?;
let receipt = tool.publish(&review, Consent::default(), &publisher)?;
let publication = receipt.publication();
```

## 选择范围和条件

- `Validation::default()` 选择 `Scope::Disabled` 和 `Condition::ReportOnly`。报告只记未执行，
  不读车队、轨迹或旧验证报告。关闭时选择其他条件会拒绝请求。
- `Scope::Full` 从候选重列基本覆盖。每一组车型和载荷可以独立选择固定参考姿态或可变车体姿态。
- `Scope::Selected` 按走廊稳定身份和车型载荷选择完整行程。独立试算缺少基本覆盖清单，
  只能交给分析包查询。
- `Scope::Affected { plan: &plan, previous: Some(&receipt) }` 要求完整新清单和该位置最后一次
  成功发布的回执。另一位置或更早的回执会被拒绝，即使路网修订相同。没有保留回执时传
  `previous: None`，照常使用已发布的 LFCA 生成差异，验证退回全量。旧报告范围不完整也会
  退回全量并说明原因。重新清点覆盖，复用的失败和未证项仍参与判断。

三种启用范围都要求 `Trial::basis` 为 `VehicleBasis::Declared`。假设车型只能单独试算，
不能通过缩小选择范围或复用旧报告进入发布清单。

`ReportOnly` 允许附带失败或未证的完整报告发布。`BlockOnFailure` 遇到已证失败就阻止，
其余结果可能需要提示或确认。`RequirePass` 要求剩余范围全部已证通过。
`Decision::Warn` 允许继续，调用方应展示未证和覆盖缺口。`Decision::Block` 不能用确认放行。

- **继续确认**。遇到 `Decision::Confirm`，按 `Report::confirmations()` 的原行顺序逐项展示
  工况、策略、核对规则版本和具体原因。先查看原行的 `surface_issue`。有缺面记录时显示边和
  原行程区间，整程没有运动明细。其余情况可用 `Confirmation::index` 在 `Report::motions` 中
  查看未查范围。调用方明确同意后，
  才把对应的原行和原因放入 `Consent::confirmations`。缺项、重复、错序、错因或使用别份报告
  均拒绝。成功后原判断仍为 `Confirm`，未证仍为未证。
- **覆盖排除**。将本次报告的原缺口行、排除理由和规则版本按行序放入 `Consent::exclusions`。
  预览与发布使用同一清单。排除只收窄声明范围，不能删除工况或抵消失败。

## 编辑、取消和宿主边界

同一个 `Authoring` 可以在循环内连续编制和发布。无需复用验证时，各次编辑的局部变量可在
循环末尾释放。要复用时，只需把上一份回执及其借用的输入保留到本次求证结束。新 `Review`
不再借用旧回执，旧的确认和排除也不会迁移。宿主如需在编辑失败后查看上次完整依据，应保留
回执至新发布成功或自行持久化。见[编辑循环与回执测试][tests]。

重新 `prepare` 或 `discard` 即作废旧候选。重新 `start` 即作废旧查询，即使修订号和请求内容相同。
可在运行前取得 `Job::cancellation()`，并在提交前调用 `cancel()`。
预览和发布共用此信号，逐行复查提交条件、覆盖排除和继续确认，长理由分块检查。请求无效、分配失败、取消、迟到、
未满足条件或描述符生成失败均保留上一份发布。已完成的发布不会因事后取消而撤销。

发布位置仅在进程内生效。宿主仍须执行持久化、认证、安装或修订切换的原有检查。
运行时拒绝切换时，原世界继续使用原来源和修订。工具的发布与世界切换是两次独立提交。
当前工具每次从完整来源编制候选，受影响范围仅节省验证工作。

[端到端用例][tests]从 LFRE 写入开始，覆盖条件矩阵、跨修订复用、宿主安装与切换。
[运行中世界用例][live]在车辆越过入口并持有冲突预约时发起查询，逐次对照世界快照、路面、
事件、裁决和预约，再与对照世界同步运行至预约释放。运行 `cargo test --locked -p laneflow-road-authoring` 复核。

[额度复算][calibration]使用一次完整编制的候选，在同一中段按 300 条横向偏移和 18 种车型
生成 5,400 个工况。先等额预留，再把两组车型的实测峰值分别向上取到 2 的整数次幂，
另按原峰值、少一项和总量超限复验。
特意保留两端的覆盖缺口。计数只代表这份输入。逻辑字节不衡量进程峰值，求证次数不衡量耗时。

```text
cargo test --locked -p laneflow-road-authoring --test authoring calibration::compare_5400_reservations -- --exact --ignored --nocapture
```

[calibration]: tests/calibration/mod.rs
[analysis]: ../../crates/laneflow-passability/README.md
[design]: ../../docs/design/vehicle-quasi-static-passability.md
[tests]: tests/authoring.rs
[live]: tests/live_world/mod.rs
