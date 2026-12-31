/**
 * 三段录屏的参数。录制时原样交给示例（见 site/README.md），页面据此算出每一步从第几秒开始、何时
 * 按了哪个键。
 */
import cullingDark from '../assets/examples/culling-dark.mp4?url';
import cullingDarkStill from '../assets/examples/culling-dark.webp';
import cullingLight from '../assets/examples/culling-light.mp4?url';
import cullingLightStill from '../assets/examples/culling-light.webp';
import cutoverDark from '../assets/examples/cutover-dark.mp4?url';
import cutoverDarkStill from '../assets/examples/cutover-dark.webp';
import cutoverLight from '../assets/examples/cutover-light.mp4?url';
import cutoverLightStill from '../assets/examples/cutover-light.webp';
import junctionDark from '../assets/examples/junction-dark.mp4?url';
import junctionDarkStill from '../assets/examples/junction-dark.webp';
import junctionLight from '../assets/examples/junction-light.mp4?url';
import junctionLightStill from '../assets/examples/junction-light.webp';

/** 录屏每秒 62.5 拍，与示例的实际速度相同。 */
const TICK_SECONDS = 0.016;

interface Recording {
  readonly example: string;
  /** 从哪一拍录到哪一拍。 */
  readonly ticks: readonly [number, number];
  /** 在哪一拍按下哪个键。从起点起每 2 拍一张画面，这一拍须有画面，示例会核对。 */
  readonly presses: readonly (readonly [number, string])[];
  /** 三步各从哪一拍开始。 */
  readonly steps: readonly [number, number, number];
}

const recordings = {
  culling: {
    example: 'culling_extraction',
    ticks: [2600, 3350],
    presses: [[2726, 'F'], [2760, '2'], [3100, 'F']],
    steps: [2600, 2726, 3100],
  },
  junction: {
    example: 'junction_debug',
    ticks: [1560, 2360],
    presses: [[1690, 'F2']],
    steps: [1560, 1690, 2126],
  },
  cutover: {
    example: 'revision_cutover',
    ticks: [100, 1300],
    presses: [[200, 'C'], [1130, 'C']],
    steps: [100, 200, 1130],
  },
} as const satisfies Record<string, Recording>;

export type ClipName = keyof typeof recordings;

const files = {
  culling: {
    light: { video: cullingLight, still: cullingLightStill },
    dark: { video: cullingDark, still: cullingDarkStill },
  },
  junction: {
    light: { video: junctionLight, still: junctionLightStill },
    dark: { video: junctionDark, still: junctionDarkStill },
  },
  cutover: {
    light: { video: cutoverLight, still: cutoverLightStill },
    dark: { video: cutoverDark, still: cutoverDarkStill },
  },
} as const;

/** 页面用到的录屏信息，时刻以秒计。 */
export function clip(name: ClipName) {
  const { ticks, presses, steps }: Recording = recordings[name];
  const at = (tick: number): number => Math.round((tick - ticks[0]) * TICK_SECONDS * 100) / 100;
  return {
    ...files[name],
    seconds: Math.round(at(ticks[1])),
    presses: presses.map(([tick, key]) => ({ at: at(tick), key })),
    steps: steps.map(at),
  };
}
