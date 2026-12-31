# laneflow-format

LaneFlow 可移植对象的线格式 crate。它检查并编码 `LFCA`、`LFSM`、`LFSD`、`LFCP` 和 `LFPS`，不拥有编译器语义或交通运行时。

## 职责与边界

当前只承认 LFCA / LFSM / LFSD 组合 `13/13/11`，以及 LFCP 2、LFPS 1。`check_canonical_network_input` 对一份已经通过宿主准入的 LFCA 重算 digest、精确长度和 `NetworkRevisionId`，得到 `CheckedCanonicalNetworkInput`。这是共享静态路网修订的唯一构建输入。

`check_profile_set_input` 单独检查 LFPS 的车型身份、行序、参数和配置集标识。受检视图提供原件摘要、长度和逐行内容摘要，供构建可共享的参与者配置集。类别由使用方对照具体路网解析。

检查分层是：对象框架、附录登记形状、不依赖外部对象的直接值域，然后才是上述受检路网输入。更早的视图不证明跨表引用、语义差异完备性或发布真实性。共享修订建成之后不再借用输入字节。

本 crate 不做完整路网语义闭包，不构造 `TrafficWorld` 或 `SpatialSession`，也不判定宿主是否信任一份发布。

## 最小使用入口

运行时接入分别检查 LFCA 与 LFPS，在世界安装时核对类别引用。无窗口示例的调用顺序见[从源码接入无窗口交通运行时][source-integration]。

只持有最终 LFCA 字节时，调用 `check_canonical_network_input`。同时持有 LFCA / LFSM / LFSD 时，用 `check_post_emission_bundle` 闭合 digest、长度、修订和跨对象绑定，再视需要取出其中的受检 LFCA。

普通 LFCA 值域检查拒绝借道声明。完整性复核调用 `check_network_for_attestation`，
共享路网构建还须核对独立的 LFBG 几何结果。它不改变 LFCA、LFCP 或世界快照。

## 主要约束与限制

- `FormatLimits::HARD` 是格式安全天花板，也是仓库示例的用法。它不是推荐给任意不受信路网的安全预算；调用方只能收紧，不能放大天花板。
- 发布来源安装到 `TrafficWorld` 时，严格拒绝条件是 `NetworkRevisionId` 不一致。digest / length 差异只用于来源审计。这个判据在运行时，不在本 crate 的线格式检查里。
- 写入接口保证框架、登记形状和通用数值约束。跨表闭包和跨对象绑定仍由发射端的已验证输入以及后继检查负责。
- 默认构建是 `no_std` 核心：检查、编码与受检输入只处理调用方交给它的字节或对象来源，不做文件 I/O。
- 可选 `std` feature 提供本地 staged 对象适配器：把编码结果写入私有临时文件，封存后以只读映射重新借用。映射的 unsafe 边界在 `laneflow-format-mmap`。安装、rename、no-replace、目录耐久与 manifest 等发布事务由宿主负责，本 crate 不实现。
- 线格式对象不是存档，也不是共享修订。

## 示例与验证

无窗口示例用 `FormatLimits::HARD` 检查检入的走廊 LFCA 和 LFPS。线格式自身的向量和拒绝面在本 crate 的测试里。

```powershell
cargo test --locked -p laneflow-format
cargo run --locked -p laneflow-runtime --example headless
```

## 深入阅读

- [从源码接入无窗口交通运行时][source-integration]
- [可移植规范制品][portable-artifact]
- [后发射检查][post-emission]
- [当前能力与限制 · 编译与加载][capabilities-compile]

[source-integration]: ../../docs/guides/source-integration.md
[portable-artifact]: ../../docs/design/portable-canonical-artifact.md
[post-emission]: ../../docs/design/compiler-post-emission-check-and-minimal-publication-closure.md
[capabilities-compile]: ../../docs/reference/capabilities.md#编译与加载
