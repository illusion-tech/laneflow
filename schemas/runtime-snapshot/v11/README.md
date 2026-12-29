# Runtime Snapshot v11

本目录声明 LFRS 11，运行时状态版本为 9，确定性摘要版本为 12。读写、恢复和摘要的逐字段合同见运行时快照设计 [§2.1][snapshot-design] 和 [§2.2][snapshot-duties]。读方拒绝旧版本和混用的版本组合。

世界保存四项交通容量、固定步长、路权策略选择和换道驾驶配置。启用换道时，配置保存版本、跨度、反查容差和完整有序限速曲线。路线按源出现保存窗口与边界成员的稳定身份。车辆按源出现保存已提交轨迹、累计行程、交接阶段、获得刻度和仍持有的保护区间。

普通路口预约保存机动、Gate、passages 和相对于机动入口的下游终点。预约还保存授权时确定、尚未兑现的腾让义务：负有义务的车辆，以及它须到达的位置相对于它当前所在路段的出现偏移和边内进度，由近及远排列，没有时为空向量。恢复沿路线出现前向重建物理区间，再逐项核对腾让义务。车辆须保持 Waiting 遍历、成员和准入序号，以及 Conflict 的首次资格刻度、Clearing 预约和滞后历史。

受配时约束的预约在 `ConflictReservationBinding` 中保存越门时的 `original_window`。只有后续修订严格提前了期限才另存 `tightest_window`。每项是定长 104 字节的 `ClearanceWindow`。不受配时约束的预约两项均缺席。窗口字段、时间基准和恢复核对见[运行时快照 §2.4][snapshot-clearance]。

发布来源绑定 asset key、LFCA 摘要、字节长度和修订。编辑来源绑定编辑状态摘要、总字节长度和模块数。恢复时由宿主提供对应的来源、受检配置集和执行配置。

根表的 `profile_set_id` 记录捕获时的配置集标识。必需向量 `used_profiles` 按车型稳定标识严格升序，每款在用车型只记录一次，附内容摘要。世界没有引用车型时向量为空。恢复时核对表与实际引用完全相符，在宿主给定的 LFPS 中按稳定标识重新解析并逐款校验内容。只变更闲置车型允许冷恢复，精确回放还要求整份配置集的标识相同。确定性状态摘要纳入在用表，排除配置集标识和车型序号。见[参与者配置集与设计车辆][profiles] §5。

固定 flatc 25.12.19 的生成物由以下命令核对。

```text
cargo run --locked -p xtask -- check-runtime-snapshot-codegen --flatc <flatc>
```

[profiles]: ../../../docs/design/participant-profile-set.md
[snapshot-design]: ../../../docs/design/traffic-runtime-snapshot.md#21-任意位置换道与路口跟入预约的联合升版
[snapshot-duties]: ../../../docs/design/traffic-runtime-snapshot.md#22-腾让义务入档1898
[snapshot-clearance]: ../../../docs/design/traffic-runtime-snapshot.md#24-受配时约束的清空窗口
