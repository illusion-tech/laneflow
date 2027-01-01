/** 脚本运行中才会出现的文字；页面自带的文案在 src/home/copy.ts。 */
import { isChinese } from '../scripts/language';

interface DemoStrings {
  readonly loading: string;
  readonly failed: string;
  readonly pause: string;
  readonly play: string;
  readonly checkFailed: string;
  readonly replay: {
    readonly preparing: (percent: number) => string;
    readonly rewinding: string;
    readonly same: (count: number) => string;
    readonly moved: (count: number) => string;
    readonly removed: (count: number) => string;
    readonly step: (value: number) => string;
    /** 与原生程序的哈希比较的结果。 */
    readonly match: string;
    readonly mismatch: (seed: number) => string;
  };
}

const en: DemoStrings = {
  loading: 'Loading the simulation',
  failed: 'The live simulation is unavailable. This is a still image.',
  pause: 'Pause',
  play: 'Play',
  checkFailed: 'The simulation could not run.',
  replay: {
    preparing: (percent) => `Finishing the first run, ${percent}%`,
    rewinding: 'Rewinding',
    same: (count) => `All ${count} vehicles match the last run`,
    moved: (count) => (count === 1 ? '1 vehicle differs from the last run' : `${count} vehicles differ from the last run`),
    removed: (count) => (count === 1 ? '1 vehicle removed' : `${count} vehicles removed`),
    step: (value) => `Step ${value.toLocaleString('en')}`,
    match: 'Match',
    mismatch: (seed) => `Mismatch, seed ${seed}`,
  },
};

const zh: DemoStrings = {
  loading: '正在加载模拟',
  failed: '实时模拟无法运行，当前是静态画面。',
  pause: '暂停',
  play: '播放',
  checkFailed: '模拟未能运行。',
  replay: {
    preparing: (percent) => `正在完成第一次运行 ${percent}%`,
    rewinding: '正在回到起点',
    same: (count) => `${count} 辆车与上一次完全重合`,
    moved: (count) => `${count} 辆车偏离上一次的位置`,
    removed: (count) => `已移走 ${count} 辆车`,
    step: (value) => `第 ${value.toLocaleString('en')} 步`,
    match: '一致',
    mismatch: (seed) => `不一致，种子 ${seed}`,
  },
};

/** 当前语言的文字。页面可以就地换语言，因此每次使用时再取。 */
export const strings = (): DemoStrings => (isChinese() ? zh : en);
