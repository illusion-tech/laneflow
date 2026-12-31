/**
 * 街景的布局。原点是首页展示的路口，`x` 向东、`z` 向南，单位为米。道路的宽度与演示的路网一致，
 * 其余都是布景，不参与模拟。
 */
import type { Area } from './geometry';

/** 路口在演示坐标中的位置。 */
export const JUNCTION_X = 200;
/** 东西向主路与南北向支路的半宽。 */
export const MAIN_ROAD = 10.5;
export const SIDE_ROAD = 7;
export const LANE = 3.5;
export const KERB = 0.16;
/** 人行道转角的半径。右转时后轮走在内侧，半径再小，轴距最长的厢式货车就会压上路缘。 */
export const KERB_RADIUS = 7.5;

/** 首屏的沙盘，与铺开后的整片街区。 */
export const MODEL: Area = { west: -78, east: 78, north: -46, south: 38 };
export const MODEL_CORNER = 5;
export const DISTRICT: Area = { west: -230, east: 190, north: -150, south: 150 };

/** 从路口出发的四个方向。 */
export const DIRECTIONS = [
  { dx: 1, dz: 0 },
  { dx: -1, dz: 0 },
  { dx: 0, dz: 1 },
  { dx: 0, dz: -1 },
] as const;

/** 住宅是方格窗，办公楼是横向的板，商业楼是竖向的鳍。 */
export type Style = 'grid' | 'slab' | 'fin';

export interface Building {
  readonly x: number;
  readonly z: number;
  readonly width: number;
  readonly depth: number;
  readonly storeys: number;
  readonly style: Style;
  readonly corner?: number;
}

const building = (
  style: Style,
  [x, z]: readonly [number, number],
  [width, depth]: readonly [number, number],
  storeys: number,
  corner?: number,
): Building => ({ x, z, width, depth, storeys, style, corner });

export const BUILDINGS: readonly Building[] = [
  // 沙盘上
  building('grid', [-29, -31], [24, 18], 6),
  building('slab', [-60, -30], [22, 20], 4, 2.4),
  building('slab', [26, -30.5], [21, 19], 6, 3),
  building('fin', [56, -31], [23, 18], 8),
  building('slab', [57, 27], [26, 12], 2, 1.4),
  building('grid', [-65, 28], [18, 11], 2),
  // 四周的街区
  building('grid', [-132, -34], [34, 24], 7),
  building('fin', [-94, -33], [28, 22], 6),
  building('fin', [-23, -64], [18, 18], 7),
  building('grid', [92, -33], [28, 22], 7),
  building('slab', [132, -35], [36, 24], 9, 3),
  building('grid', [26, -66], [22, 24], 9),
  building('grid', [-24, -96], [20, 34], 10),
  building('slab', [25, -106], [20, 32], 7),
  building('grid', [-60, -76], [34, 28], 12),
  building('slab', [64, -80], [32, 30], 14, 4),
  building('fin', [108, -82], [34, 30], 10),
  building('slab', [-108, -80], [34, 30], 9),
  building('grid', [100, 34], [34, 22], 5),
  building('fin', [142, 34], [30, 22], 7),
];

/** 每棵树的位置与树冠半径。 */
export const TREES: readonly (readonly [x: number, z: number, radius: number])[] = [
  ...avenue(-13.2),
  ...avenue(13.2),
  // 西南角的小公园
  [-40, 22, 2.1],
  [-34, 29, 2.4],
  [-28, 21.5, 1.8],
  [-24, 31, 2.2],
  [-17, 25, 1.9],
  [-41, 32, 1.7],
  // 东南角
  [17, 23, 1.9],
  [23, 30, 2.3],
  [31, 22, 2],
  [36, 31, 2.1],
  // 楼间
  [-44.5, -24, 1.7],
  [-44.5, -36, 1.9],
  [41, -38, 1.8],
  [41, -23, 1.6],
  // 支路两侧
  [12.2, -40, 1.6],
  [-12.6, -40, 1.6],
  [11, -52, 1.6],
  [-11, -52, 1.6],
  [11, -64, 1.6],
  [-11, -64, 1.6],
  [11, 46, 1.6],
  [-11, 46, 1.6],
];

function avenue(z: number): [number, number, number][] {
  const trees: [number, number, number][] = [];
  for (let x = -148; x <= 148; x += 10) if (Math.abs(x) > 17) trees.push([x, z, 1.6]);
  return trees;
}

/** 路灯的排列。着色器按同一组数值计算每一点附近的灯，见 `lampDefines`。 */
const LAMPS = {
  height: 8.1,
  step: 27,
  main: { start: -140, end: 150, gap: 17, offset: 9.8 },
  side: { start: 29, count: 5, offset: 5.9 },
  /** 信号灯杆上的灯。 */
  mast: { x: 6.4, z: 8.7 },
} as const;

export const LAMP_HEIGHT = LAMPS.height;

export interface Lamp {
  readonly x: number;
  readonly z: number;
  /** 从灯头指向灯杆的方向。 */
  readonly dx: number;
  readonly dz: number;
}

/** 沿路的灯：主路两侧成对，支路两侧交错。 */
export const STREET_LAMPS: readonly Lamp[] = [...mainLamps(), ...sideLamps()];

/** 四根信号灯杆上的灯。 */
export const MAST_LAMPS = [-1, 1].flatMap((east) =>
  [-1, 1].map((south) => ({ x: east * LAMPS.mast.x, z: south * LAMPS.mast.z, east, south })),
);

function mainLamps(): Lamp[] {
  const { start, end, gap, offset } = LAMPS.main;
  const lamps: Lamp[] = [];
  for (let x = start; x < end; x += LAMPS.step) {
    if (Math.abs(x) > gap) for (const dz of [-1, 1]) lamps.push({ x, z: dz * offset, dx: 0, dz });
  }
  return lamps;
}

function sideLamps(): Lamp[] {
  const { start, count, offset } = LAMPS.side;
  return [-1, 1].flatMap((south) =>
    Array.from({ length: count }, (_, index) => {
      const dx = (index % 2 ? -1 : 1) * south;
      return { x: dx * offset, z: south * (start + LAMPS.step * index), dx, dz: 0 };
    }),
  );
}

/** 车灯纹理覆盖的地面：西北角与宽、深。 */
export const CAR_LIGHT_AREA = { x: -104, z: -74, width: 208, depth: 128 } as const;

const real = (value: number): string => value.toFixed(3);

/** 着色器中的同一组常量。 */
export const lampDefines: Readonly<Record<string, string>> = {
  LAMP_HEIGHT: real(LAMPS.height),
  LAMP_STEP: real(LAMPS.step),
  LAMP_MAIN_START: real(LAMPS.main.start),
  LAMP_MAIN_END: real(LAMPS.main.end),
  LAMP_MAIN_GAP: real(LAMPS.main.gap),
  LAMP_MAIN_OFFSET: real(LAMPS.main.offset),
  LAMP_SIDE_START: real(LAMPS.side.start),
  LAMP_SIDE_COUNT: real(LAMPS.side.count),
  LAMP_SIDE_OFFSET: real(LAMPS.side.offset),
  LAMP_MAST_X: real(LAMPS.mast.x),
  LAMP_MAST_Z: real(LAMPS.mast.z),
  CAR_LIGHT_AREA: `vec4(${[CAR_LIGHT_AREA.x, CAR_LIGHT_AREA.z, CAR_LIGHT_AREA.width, CAR_LIGHT_AREA.depth].map(real).join(', ')})`,
};
