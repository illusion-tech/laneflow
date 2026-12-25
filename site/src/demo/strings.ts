/** 脚本运行中才会出现的文字；页面自带的文案在 src/home/copy.ts。 */
interface DemoStrings {
  readonly loading: string;
  readonly failed: string;
  readonly pause: string;
  readonly play: string;
  readonly progress: (tick: number, cars: number) => string;
  readonly running: string;
  readonly match: string;
  readonly mismatch: (seed: number) => string;
  readonly checkFailed: string;
  readonly copied: string;
  readonly copyFailed: string;
  readonly metres: (value: number) => string;
  readonly seconds: (value: number) => string;
  readonly redLight: (junction: number) => string;
  readonly sample: (seconds: number, metres: number, kilometresPerHour: number) => string;
}

const en: DemoStrings = {
  loading: 'Loading LaneFlow',
  failed: 'The live demo could not start. This is a still image.',
  pause: 'Pause',
  play: 'Play',
  progress: (tick, cars) => `Step ${tick.toLocaleString('en')}, ${cars} cars on the road`,
  running: 'Running',
  match: '6,000 steps done. The hashes match.',
  mismatch: (seed) => `6,000 steps done. The hashes do not match for seed ${seed}.`,
  checkFailed: 'The check could not finish.',
  copied: 'Copied',
  copyFailed: 'Could not copy. Select the text instead.',
  metres: (value) => `${value} m`,
  seconds: (value) => `${value} s`,
  redLight: (junction) => (junction === 0 ? 'Red at the first junction' : 'Red at the second junction'),
  sample: (seconds, metres, speed) => `${seconds.toFixed(1)} s, ${metres} m, ${speed} km/h`,
};

const zh: DemoStrings = {
  loading: '正在加载 LaneFlow',
  failed: '实时演示没能启动，当前是静态图。',
  pause: '暂停',
  play: '播放',
  progress: (tick, cars) => `第 ${tick.toLocaleString('zh-CN')} 步，路上 ${cars} 辆车`,
  running: '正在运行',
  match: '6000 步跑完，哈希完全一致。',
  mismatch: (seed) => `6000 步跑完，种子 ${seed} 的哈希不一致。`,
  checkFailed: '验证没能完成。',
  copied: '已复制',
  copyFailed: '复制失败，请手动选中',
  metres: (value) => `${value} 米`,
  seconds: (value) => `${value} 秒`,
  redLight: (junction) => (junction === 0 ? '第一个路口红灯' : '第二个路口红灯'),
  sample: (seconds, metres, speed) => `${seconds.toFixed(1)} 秒，${metres} 米，${speed} km/h`,
};

export const strings: DemoStrings = document.documentElement.lang.startsWith('zh') ? zh : en;
