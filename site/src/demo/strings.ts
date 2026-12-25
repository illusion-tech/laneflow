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
  failed: 'The live demo could not run here. The picture is a still image.',
  pause: 'Pause',
  play: 'Play',
  progress: (tick, cars) => `Step ${tick.toLocaleString('en')}, ${cars} cars on the road`,
  running: 'Running',
  match: 'All 6,000 steps done. The two hashes are identical.',
  mismatch: (seed) => `All 6,000 steps done. The two hashes differ for seed ${seed}.`,
  checkFailed: 'The check could not run in this browser.',
  copied: 'Copied',
  copyFailed: 'Select the text to copy it',
  metres: (value) => `${value} m`,
  seconds: (value) => `${value} s`,
  redLight: (junction) => (junction === 0 ? 'Red, first junction' : 'Red, second junction'),
  sample: (seconds, metres, speed) => `${seconds.toFixed(1)} s, ${metres} m, ${speed} km/h`,
};

const zh: DemoStrings = {
  loading: '正在加载 LaneFlow',
  failed: '实时演示没有在这里运行起来，画面是一张静态图。',
  pause: '暂停',
  play: '播放',
  progress: (tick, cars) => `第 ${tick.toLocaleString('zh-CN')} 步，路上 ${cars} 辆车`,
  running: '正在运行',
  match: '6000 步全部走完，两个哈希完全相同。',
  mismatch: (seed) => `6000 步全部走完，种子 ${seed} 的两个哈希不同。`,
  checkFailed: '核对没有在这个浏览器里运行起来。',
  copied: '已复制',
  copyFailed: '请选中文字手动复制',
  metres: (value) => `${value} 米`,
  seconds: (value) => `${value} 秒`,
  redLight: (junction) => (junction === 0 ? '第一个路口红灯' : '第二个路口红灯'),
  sample: (seconds, metres, speed) => `${seconds.toFixed(1)} 秒，${metres} 米，${speed} km/h`,
};

export const strings: DemoStrings = document.documentElement.lang.startsWith('zh') ? zh : en;
