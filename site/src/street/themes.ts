/** 街景在深浅两种主题下的颜色与光照。 */
import { Color } from 'three';

export interface Palette {
  readonly page: string;
  readonly road: string;
  readonly pavement: string;
  readonly plot: string;
  readonly facade: string;
  readonly core: string;
  readonly section: string;
  readonly marking: string;
  readonly tree: string;
  readonly pole: string;
  readonly sky: string;
  readonly earth: string;
  readonly sun: string;
  readonly sunPower: number;
  readonly skyPower: number;
  readonly reflections: number;
  /** 楼脚的接触阴影。 */
  readonly contact: number;
  /** 路网图中的颜色。 */
  readonly plan: { readonly road: string; readonly marking: string; readonly kerb: string };
  readonly cars: readonly string[];
  readonly chosen: string;
}

export const DAY: Palette = {
  page: '#fbfbfc',
  road: '#a3a7ae',
  pavement: '#e9eaeb',
  plot: '#dfe1e2',
  facade: '#f6f6f6',
  core: '#9aa2ad',
  section: '#d3d5d9',
  marking: '#ffffff',
  tree: '#dfe2e0',
  pole: '#80868f',
  sky: '#f3f6ff',
  earth: '#b9bdc6',
  sun: '#fff9f0',
  sunPower: 2.35,
  skyPower: 1.05,
  reflections: 0.38,
  contact: 0.3,
  plan: { road: '#eeeff1', marking: '#fbfbfc', kerb: '#d3d6da' },
  cars: ['#15181d', '#15181d', '#2b3038', '#ffffff', '#ffffff', '#0f8b7d', '#3478d4', '#8f97a3'],
  chosen: '#ff5a1f',
};

export const NIGHT: Palette = {
  page: '#08090b',
  road: '#383b40',
  pavement: '#5b5f66',
  plot: '#4b5055',
  facade: '#8d929a',
  core: '#14181d',
  section: '#1b1e23',
  marking: '#c4c9d0',
  tree: '#53645b',
  pole: '#5b616a',
  sky: '#8fa3c4',
  earth: '#0b0c0f',
  sun: '#aebfe0',
  sunPower: 0.5,
  skyPower: 0.3,
  reflections: 0.16,
  contact: 0.5,
  plan: { road: '#131519', marking: '#50565f', kerb: '#2c3037' },
  cars: ['#c9ced6', '#e8ebef', '#59616d', '#f4f5f7', '#2a2f37', '#17a392', '#4a8ff0', '#8d95a1'],
  chosen: '#f0440c',
};

/** 红、黄、绿，顺序与演示的灯色编号相同。 */
export const SIGNALS = [new Color('#ff3b30'), new Color('#ffb020'), new Color('#12c26b')] as const;

/** 色调映射（develop.frag.glsl）之后恰好等于给定颜色的场景颜色，只适用于这里的近灰色。 */
export function beforeToneMapping(target: string): Color {
  const color = new Color(target);
  const low = Math.min(color.r, color.g, color.b);
  if (low < 0.04) return color.addScalar(Math.sqrt(low / 6.25) - low);
  const value = (color.r + color.g + color.b) / 3;
  const range = 0.24;
  const pressed = value < 0.76 ? value : 0.76 + (range * range) / (1 - value) - range;
  return color.setScalar(pressed + 0.04);
}
