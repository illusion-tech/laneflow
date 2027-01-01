+++
schema_version = 1
id = "adr-0031"
kind = "adr"
status = "accepted"
revised_date = "2027-01-01"
summary = "规定列式运动正本与独立 SIMD 数值边界。"
scope = "规定列式运动正本与独立 SIMD 数值边界。"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/814", "https://github.com/illusion-tech/laneflow/issues/1925"]
related = ["design-traffic-runtime-columnar-execution"]
+++

# 0031 列式运动正本与独立 SIMD 数值边界

<a id="applicability"></a>
## 适用边界与依据

设计入口： [#814][issue-814]
关联设计： [列式批量执行][columnar-execution]

## 背景

#808 的四车 IIDM 研究未产生可重复整拍收益；#810 未能量化公共拆分成本。继续扩大临时批次不能消除逐车热状态、重复查询及完整对象往返搬运。维护者要求正式转向唯一列式正本、跨阶段共用输入、完整纵向 SIMD 和稀疏资源控制；这些是设计选择，尚无收益结论。

## 决策

1. 以活动池中的分块整数运动列为唯一已提交运动正本；稳定上下文和稀疏资源状态分离，非 Active 记录单独存放。`VehicleState` 按值组装，不保留完整影子对象。
2. 完整句柄、规范逻辑位置、物理行三坐标分离。物理执行可重组，规范消费、首错、资源和事件次序仍沿用 ADR 0030；新的行所有权与 attempt 有效性约束见详细设计。
3. P2/P5 按真正的消费者共用基础查询；提案仅在所有输入一致时复用，新增停止约束从未量化提案重新执行后续投影。数值及量化顺序沿用 ADR 0028，不放宽交通精度来换 SIMD 覆盖。
4. `laneflow-motion-kernel` 的 safe 切片接口隔离运行时 ISA 分发和 load/store。仅此 crate 采用窄 unsafe 例外：`unsafe_code = "allow"` 与 `unsafe_op_in_unsafe_fn = "forbid"`，所有不安全操作必须有显式 unsafe 块，源码中的单项或组级 lint 属性不得降低该约束；工作区及 Runtime 禁令保持。CPU/OS 特性、边界、尾部、独占和别名证明由该 crate 承担，后端不拥有交通正本。
5. Current/Next 只包含热运动字段。验证完整后发布 Next，稳定上下文不逐拍复制；生命周期、日志和资源仍按原子阶段合同准备/发布。
6. 运动行、行校验和跨块归并共用局部错误类型。P5 在生成和接纳中证明本次回报、身份绑定、规范顺序及统计完整。仅在需要资源行或特殊行时生成稀疏输出。有效位随块复制，不单独分发位图任务。活动上下文与置位一一对应、行绑定和覆盖关系一直保持到 P6 时，复用已有证明，省去物理行重读和提交前逐行复核。其余路径在提交前补足验证。失败只兑现更早的到达与完成义务，不发布部分位图。详见[列式批量执行 §4][columnar-execution]。

## 取舍与范围

值式内部访问会触及恢复、切换、占用和测试；公开 `vehicle()` 已返回值，快照编码和逻辑身份不因物理布局改变。若后续审计发现公开语义或格式变化，须回到 G1 明确版本轴，不能静默捎带。

新增 ISA 边界需要内存安全差异测试和 CodeQL；不把 CPU 名称当作可用性证明。先形成 A+B+C 组合再评价整拍净收益，P1/P3 批量化与 P4 扩展后续推进。无兼容双轨、全局 ISA 编译参数或 P4 组件并行前置。

本决策接受目标架构，不等于生产实施、整拍收益或城市认证完成。具体实验、证据和进度留在 Issue/PR。

[#1925][issue-1925] 将局部错误延伸到行校验与归并，随块复制有效位，按实际命中
分发稀疏填充。[#1946][pr-1946] 在本机合成负载上比较了填充与压紧的代价。
普通万车未见稳定整拍加速，局部结果不覆盖 #707 城市认证。最慢段耗时和评审
改动后的整拍复测仍由 #1925 跟踪。

[issue-814]: https://github.com/illusion-tech/laneflow/issues/814
[issue-1925]: https://github.com/illusion-tech/laneflow/issues/1925
[pr-1946]: https://github.com/illusion-tech/laneflow/pull/1946
[columnar-execution]: ../design/traffic-runtime-columnar-execution.md
