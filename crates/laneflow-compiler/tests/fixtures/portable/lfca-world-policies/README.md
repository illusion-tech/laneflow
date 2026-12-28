# 显式世界策略 fixture

`expected.lfca` 提供同一共享静态路网内的两份策略，交换 stream priority、让行目标和 Gate 禁止项。
`signal.lfca` 加入明确右转方向与圆灯，`overflow.lfca` 用于所选策略间隙溢出的失败关闭。
三者由 `compiler/policy_tests/w3_shared_policy.rs` 经正式 Road Editing 输入生成。

`full-spatial.lfca`、`.lfsm`、`.lfsd` 在现有完整空间拓扑上加入一个显式测试策略，
由 `compiler/portable_fixture_tests.rs` 经正式 Synthetic 输入生成。策略明确覆盖两个
信号 Gate 及两个无信号 conflict Gate/stream，并与原 Access 的合成测试法规身份
`CN-test / 2026-01` 相容。该字符串是不透明的测试版本，不是 Runtime 公历或真实法规依据。

`full-spatial.lfps` 由同一测试独立编制，包含车型 `standard-car`，按稳定标识引用
路网中的 `passenger-car` 类别。LFPS 1 不参与 LFCA 13 的路网修订派生。

从仓库根运行 `cargo run --locked -p xtask -- format-derived --write` 可重生成；
`format-derived --check` 只检查不写入。Synthetic 贡献来源包含调用行列，修改来源后
应先格式化再生成。
