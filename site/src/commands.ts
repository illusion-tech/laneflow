/** 首页与上手页给出的命令与代码。 */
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

/** 一帧中宿主要做的事。注释随语言不同。 */
export const frameCode = (comments: { readonly stepComment: string; readonly poseComment: string }): string =>
  `${comments.stepComment}
world.step(TickInput::new(16))?;

${comments.poseComment}
cars.clear();
inputs.clear();
for (index, (car, source)) in world.committed_pose_sources().enumerate() {
    cars.push(car);
    inputs.push(PoseInput::from_source(PoseRecordId::new(index as u32), source));
}
spatial.extract_pose_batch(token, &inputs, &mut poses)?;
for (car, record) in cars.iter().zip(poses.records()) {
    place(car, record.pose());
}`;
