/**
 * 站内各页插图的拍摄参数。名称就是文件名，`art/` 中的每张另有浅色与深色两份。拍摄方法见 site/README.md。
 */
import type { Pose } from '../street/camera';
import type { Area } from '../street/geometry';

/** 摆放的一辆车：前保险杠的位置与车头方向（度，0 为向东，顺时针）。 */
export interface Placed {
  readonly x: number;
  readonly z: number;
  readonly turn?: number;
  readonly model?: number;
  readonly tint?: number;
  readonly steer?: number;
  readonly chosen?: boolean;
  /** 停着的车，不开灯。 */
  readonly parked?: boolean;
}

export interface Shot {
  /** 切下的范围，单位为米，以路口的中心为原点。 */
  readonly cut: Area;
  readonly corner: number;
  readonly camera: Partial<Pose>;
  /** 拍摄时画面的大小与像素比；存图时缩小到 `width`。 */
  readonly size: readonly [number, number];
  readonly ratio: number;
  readonly width: number;
  /** 影子在图片边缘这么多像素之内淡出，看不出图片的边界。 */
  readonly fade?: number;
  /** 隐藏的部分，名称见 City。 */
  readonly hide: readonly string[];
  /** 首屏镜头的阶段，见 street/camera.ts；0 是沙盘，1 是街口。 */
  readonly stage?: number;
  readonly flat?: number;
  readonly sink?: number;
  /** 模拟的车辆数、种子与时刻；不给时只有摆放的车。 */
  readonly traffic?: { readonly vehicles: number; readonly seed: number; readonly tick: number };
  readonly cars?: readonly Placed[];
  /** 另外摆进去的东西，见 props.ts；`y` 是离地的高度。 */
  readonly props?: readonly { readonly name: string; readonly y?: number }[];
  /** 路灯的亮度。 */
  readonly lamps?: number;
  /** 深色的一份把天光加亮的倍数。 */
  readonly nightSky?: number;
  /** 深色的一份改用的车辆。 */
  readonly nightCars?: readonly Placed[];
}

const SCENERY = ['facade', 'core', 'contact', 'trees', 'poles', 'boxes', 'bulbs', 'lights', 'haze'];
const GROUND = ['road', 'pavement', 'plots', 'markings', 'kerbs', 'side', 'under'];
/** 只看路面与车道时隐藏的部分。 */
const BARE = [...SCENERY, 'cars', 'kerbs', 'flares'];
const SHADES = ['shade', 'glow'];

const traffic = { vehicles: 200, seed: 1, tick: 4_000 };

/** 整个沙盘。 */
const MODEL: Area = { west: -78, east: 78, north: -46, south: 38 };
/** 路口一带。 */
const block = {
  cut: { west: -45, east: 44, north: -43, south: 33 },
  corner: 5,
  camera: { azimuth: -32, elevation: 34, height: 90, fov: 12, x: 0, y: 3, z: -4.5 },
  size: [920, 680],
  ratio: 2.4,
  width: 1_376,
  fade: 70,
} as const;

/** 街口的视角，与首页的首屏相同。 */
const street = {
  cut: MODEL,
  corner: 5,
  stage: 1,
  traffic,
  camera: { x: 9, y: 5, z: -4, azimuth: -37.8, elevation: 12.8, height: 50, fov: 34, screenX: 800, screenY: 520 },
  size: [1_600, 900],
  ratio: 1.5,
  width: 2_000,
} as const;

const SQUARE: Area = { west: -21, east: 21, north: -19, south: 19 };
const small = { size: [640, 440], ratio: 2.4, width: 960, fade: 130, corner: 3 } as const;
const aim = { azimuth: -32, elevation: 33, fov: 12, x: 0, y: 0, z: 0 } as const;

/** 停车场一排车位的第 `index` 个，车头朝南或朝北。 */
const parked = (index: number, isSouth: boolean, model: number, tint: number): Placed => ({
  parked: true,
  x: -40.65 + index * 2.7,
  z: isSouth ? 34.4 : 17.9,
  turn: isSouth ? 90 : -90,
  model,
  tint,
});

/** 俯视的车辆拼图：每行一种车型，每列一种颜色，格子的大小与 board/board.ts 一致。 */
const SHEET = { models: 5, width: 7, height: 3, scale: 12 } as const;
function sheet(colours: readonly number[]): Placed[] {
  return Array.from({ length: SHEET.models }, (_, model) =>
    colours.map((colour, column) => ({
      x: column * SHEET.width + 6.2,
      z: model * SHEET.height + 1.5,
      model,
      tint: (colour + 0.5) / 8,
    })),
  ).flat();
}
const above = { corner: 0.01, width: 0, ratio: 6 } as const;
const [wide, high] = [5 * SHEET.width, SHEET.models * SHEET.height];

export const SHOTS: Readonly<Record<string, Shot>> = {
  // 首页：从道路描述到最终画面的六个阶段
  'build-1': { ...block, props: [{ name: 'sheet' }, { name: 'drawing' }], lamps: 0, hide: [...BARE, ...GROUND] },
  'build-2': { ...block, props: [{ name: 'lanes' }], lamps: 0, hide: [...BARE, 'markings'] },
  'build-3': { ...block, lamps: 0, hide: BARE },
  'build-4': { ...block, traffic, lamps: 0, props: [{ name: 'state' }], hide: [...BARE, ...SHADES] },
  'build-5': { ...block, traffic, lamps: 0, props: [{ name: 'state' }, { name: 'axes' }], hide: [...BARE, ...SHADES] },
  'build-6': { ...block, traffic, hide: ['kerbs'] },

  // 首页：LaneFlow 的输出与引擎的画面
  'split-scene': { ...street, hide: ['kerbs'] },
  'split-state': { ...street, sink: 1, flat: 1, props: [{ name: 'state' }], hide: [...SCENERY, ...SHADES, 'cars', 'flares'] },

  // 架构页：页首的四层，另两层用 build-1 与 build-3
  'layer-state': {
    ...block,
    traffic,
    lamps: 0,
    props: [{ name: 'sheet' }, { name: 'state' }],
    hide: [...SCENERY, ...GROUND, ...SHADES, 'cars', 'flares'],
  },
  'layer-scene': { ...block, traffic, props: [{ name: 'sheet' }], hide: GROUND },

  // 能力页：每组能力一块小沙盘
  'tile-driving': {
    ...small,
    cut: { west: 24, east: 66, north: -13.5, south: 13.5 },
    camera: { ...aim, x: 45, height: 35 },
    traffic: { vehicles: 120, seed: 3, tick: 2_600 },
    props: [{ name: 'gap' }],
    hide: ['kerbs', 'trees', 'lights'],
    cars: [
      { x: 43, z: 5.25, model: 0, chosen: true },
      { x: 58, z: 5.25, model: 1, tint: 0.4 },
      { x: 33, z: 1.75, model: 2, tint: 0.1 },
      { x: 63.5, z: 1.75, model: 0, tint: 0.7 },
      { x: 50, z: 8.75, model: 3, tint: 0.5 },
    ],
  },
  'tile-junctions': { ...small, cut: SQUARE, camera: { ...aim, y: 1, height: 41 }, traffic, hide: ['kerbs', 'trees'] },
  'tile-parking': {
    ...small,
    cut: { west: -46, east: -12, north: 0, south: 37 },
    camera: { ...aim, x: -29, z: 19, height: 38 },
    props: [{ name: 'lot' }],
    hide: ['kerbs', 'trees', 'lights'],
    cars: [
      { x: -30, z: 25.5, turn: 62, steer: 0.35, model: 0, chosen: true },
      parked(0, true, 0, 0.1),
      parked(1, true, 1, 0.5),
      parked(2, true, 3, 0.7),
      parked(4, true, 1, 0.3),
      parked(5, true, 0, 0.9),
      parked(7, true, 3, 0),
      parked(8, true, 0, 0.6),
      parked(0, false, 1, 0.6),
      parked(1, false, 0, 0.8),
      parked(7, false, 0, 0.2),
      parked(8, false, 1, 0.45),
      { x: -17, z: 8.7, model: 1, tint: 0.6 },
      { x: -36, z: 5.2, model: 0, tint: 0.2 },
    ],
  },
  'tile-networks': {
    ...small,
    cut: SQUARE,
    camera: { ...aim, y: 6, height: 49 },
    lamps: 0,
    props: [{ name: 'sheet', y: 13 }, { name: 'drawing', y: 13 }],
    hide: BARE,
  },
  'tile-state': {
    ...small,
    cut: SQUARE,
    camera: { ...aim, y: 6, height: 49 },
    traffic,
    props: [{ name: 'sheet', y: 13 }, { name: 'state', y: 13 }],
    hide: ['trees', 'poles', 'boxes', 'bulbs', 'lights', 'haze', 'kerbs'],
  },
  'tile-integration': {
    ...small,
    cut: { west: 11, east: 45, north: -43, south: -1 },
    camera: { ...aim, x: 28, y: 9, z: -22, height: 55 },
    traffic,
    hide: ['kerbs', 'lights', 'boxes'],
  },

  // 俯视的路口（board/）：底图与车辆
  ground: {
    ...above,
    cut: MODEL,
    width: 3_120,
    camera: { x: 0, y: 0, z: -4, azimuth: 0, elevation: 89.9, height: 84, fov: 6 },
    size: [156 * 7, 84 * 7],
    hide: ['cars', 'kerbs', 'flares', 'boxes', 'poles', 'lights'],
  },
  cars: {
    ...above,
    cut: MODEL,
    width: 840,
    lamps: 0,
    nightSky: 2,
    camera: { x: wide / 2, y: 0, z: high / 2, azimuth: 0, elevation: 89.9, height: high, fov: 2 },
    size: [wide * SHEET.scale, high * SHEET.scale],
    hide: [...SCENERY, ...GROUND, ...SHADES, 'flares'],
    cars: sheet([0, 3, 5, 6, 7]),
    nightCars: sheet([0, 2, 5, 6, 7]),
  },
};
