/** 首页与上手页给出的命令。 */
import toolchainFile from '../../rust-toolchain.toml?raw';
import { repository } from './links';

const channel = /^channel = "(.+)"$/m.exec(toolchainFile)?.[1];
if (!channel) throw new Error('rust-toolchain.toml 中没有工具链版本');

/** 仓库钉住的 Rust 版本。 */
export const toolchain = channel;

/** 与首页演示同一份路网，默认 100 辆车。 */
export const windowed = `git clone ${repository}.git
cd laneflow
cargo run --locked -p laneflow-bevy --example corridor_traffic --features native-example`;

export const headless = 'cargo run --locked -p laneflow-runtime --example headless';

export const dependencies = `[dependencies]
${['format', 'runtime', 'spatial', 'static-contract', 'static-network']
  .map((name) => `laneflow-${name} = { path = "../laneflow/crates/laneflow-${name}" }`)
  .join('\n')}`;
