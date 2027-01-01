/** 插图用到的道具：道路描述、车道、车辆的外框与坐标轴等，只在拍摄时摆进街景。 */
import { BufferGeometry, Color, CylinderGeometry, DoubleSide, Float32BufferAttribute, Group, Mesh, MeshBasicMaterial } from 'three';
import type { Point } from '../demo/simulation';
import type { City } from '../street/city';
import { type Area, flat, merged, rounded } from '../street/geometry';
import { KERB } from '../street/layout';
import { plain, surface } from '../street/materials';
import type { CarView } from '../street/traffic';

/** 摆放的车辆从这个编号开始，不与模拟中的车辆重复。 */
export const PLACED = 10_000;

/** 一条沿 `line` 铺开的带子，离地 `height`。 */
function ribbon(line: readonly Point[], width: number, height: number): BufferGeometry {
  const positions: number[] = [];
  const edge = line.map(({ x, z }, index) => {
    const before = line[Math.max(0, index - 1)] ?? { x, z };
    const after = line[Math.min(line.length - 1, index + 1)] ?? { x, z };
    const length = Math.hypot(after.x - before.x, after.z - before.z) || 1;
    const nx = (-(after.z - before.z) / length) * (width / 2);
    const nz = ((after.x - before.x) / length) * (width / 2);
    return [x + nx, z + nz, x - nx, z - nz] as const;
  });
  for (let index = 1; index < edge.length; index += 1) {
    const [a, b] = [edge[index - 1], edge[index]];
    if (!a || !b) continue;
    positions.push(a[0], height, a[1], b[0], height, b[1], a[2], height, a[3]);
    positions.push(a[2], height, a[3], b[0], height, b[1], b[2], height, b[3]);
  }
  return new BufferGeometry().setAttribute('position', new Float32BufferAttribute(positions, 3));
}

/** 道具摆进去时的布景。 */
export interface Stage {
  readonly city: City;
  readonly night: boolean;
  readonly lanes: readonly (readonly Point[])[];
  readonly stops: readonly { x: number; z: number; dx: number; dz: number }[];
  readonly cut: Area;
  readonly corner: number;
  readonly cars: readonly CarView[];
  /** 每种车型的车身长度。 */
  readonly lengths: readonly number[];
}

/** 近灰色可以映射到很亮；饱和的颜色太亮时会泛白。 */
const isGray = ({ r, g, b }: Color): boolean => Math.max(r, g, b) - Math.min(r, g, b) < 0.1;

/** 色调映射（develop.frag.glsl）之后接近给定颜色的场景颜色；饱和的颜色也适用。 */
function before(target: string): Color {
  const color = new Color(target);
  const peak = Math.min(Math.max(color.r, color.g, color.b), isGray(color) ? 0.985 : 0.88);
  if (peak > 0.76) color.multiplyScalar((0.76 + 0.24 ** 2 / (1 - peak) - 0.24) / Math.max(color.r, color.g, color.b));
  const low = Math.min(color.r, color.g, color.b);
  return color.addScalar(low < 0.04 ? Math.sqrt(low / 6.25) - low : 0.04);
}

function paint(city: City, color: string, opacity: number): MeshBasicMaterial {
  return plain(city.uniforms, ['CUT'], {
    color: before(color),
    opacity,
    transparent: true,
    depthWrite: false,
    side: DoubleSide,
  });
}

/** 一块薄玻璃，边缘较亮。 */
function sheet({ city, night, cut, corner }: Stage, y: number): Group {
  const group = new Group();
  const fill = new Mesh(flat(rounded(cut, corner), y), paint(city, night ? '#3a414c' : '#eef1f5', night ? 0.28 : 0.34));
  const outline = [...rounded(cut, corner, 12, 0.3)].map(([x, z]) => ({ x, z }));
  const first = outline[0];
  if (first) outline.push(first);
  const rim = new Mesh(ribbon(outline, 0.34, y + 0.01), paint(city, night ? '#8f98a6' : '#a9b0bb', 1));
  fill.renderOrder = -1;
  group.add(fill, rim);
  return group;
}

/** 画面中没有、为插图另外做的东西。 */
export const PROPS: Readonly<Record<string, (set: Stage) => Group>> = {
  /** 道路描述：车道中心线、节点与停止线。 */
  drawing(set) {
    const { city, night, lanes, stops } = set;
    const group = sheet(set, 0);
    const line = paint(city, night ? '#7db2f7' : '#2160b5', 1);
    for (const lane of lanes) group.add(new Mesh(ribbon(lane, 0.28, 0.05), line));
    const dot = paint(city, night ? '#e9eef6' : '#123a72', 1);
    for (const lane of lanes) {
      for (const end of [lane[0], lane.at(-1)]) {
        if (end) group.add(new Mesh(new CylinderGeometry(0.42, 0.42, 0.06, 20).translate(end.x, 0.08, end.z), dot));
      }
    }
    const stop = paint(city, night ? '#ff7a45' : '#ff5a1f', 1);
    for (const { x, z, dx, dz } of stops) {
      const half = 1.45;
      group.add(
        new Mesh(ribbon([{ x: x - dz * half, z: z + dx * half }, { x: x + dz * half, z: z - dx * half }], 0.5, 0.09), stop),
      );
    }
    return group;
  },
  /** 受检制品：每条车道的通行面。 */
  lanes({ city, night, lanes }) {
    const group = new Group();
    const band = paint(city, night ? '#35c2ae' : '#0f8b7d', night ? 0.3 : 0.26);
    const core = paint(city, night ? '#35c2ae' : '#0b7568', 0.95);
    for (const lane of lanes) {
      group.add(new Mesh(ribbon(lane, 2.7, 0.05), band), new Mesh(ribbon(lane, 0.16, 0.07), core));
    }
    return group;
  },
  sheet: (set) => sheet(set, 0),
  /** 一辆车与前车之间的距离：两端各有一道短横。 */
  gap({ city, night, cars, lengths }) {
    const group = new Group();
    const ink = paint(city, night ? '#ff7a45' : '#ff5a1f', 1);
    const [from, to] = [0, 1].map((index) => cars.find(({ id }) => id === PLACED + index));
    if (!from || !to) return group;
    const end = to.x - to.dx * (lengths[to.model] ?? 5);
    group.add(new Mesh(ribbon([{ x: from.x + 0.5, z: from.z }, { x: end - 0.5, z: from.z }], 0.26, 0.1), ink));
    for (const x of [from.x + 0.5, end - 0.5]) {
      group.add(new Mesh(ribbon([{ x, z: from.z - 1 }, { x, z: from.z + 1 }], 0.26, 0.1), ink));
    }
    return group;
  },
  /** 一片停车场：铺在地块上的路面与车位线。 */
  lot({ city, night }) {
    const group = new Group();
    const lot: Area = { west: -43, east: -17, north: 17, south: 35 };
    const asphalt = surface(city.uniforms, ['CUT'], { color: night ? '#383b40' : '#a3a7ae' });
    const white = surface(city.uniforms, ['CUT'], { color: night ? '#c4c9d0' : '#ffffff' });
    const base = KERB + 0.11;
    const ground = new Mesh(flat(rounded(lot, 1.2), base), asphalt);
    const way = new Mesh(flat(rounded({ west: -33.4, east: -26.6, north: 10.2, south: 18 }, 0), base - 0.002), asphalt);
    const lines = [
      ...[0, 1].flatMap((row) =>
        Array.from({ length: 10 }, (_, index) => {
          const x = -42 + index * 2.7;
          const z = row ? 29.6 : 17.4;
          return row || index < 3 || index > 6 ? flat(rounded({ west: x - 0.06, east: x + 0.06, north: z, south: z + 5.2 }, 0), base + 0.01) : undefined;
        }),
      ),
    ].filter((line) => line !== undefined);
    group.add(ground, way, new Mesh(merged(lines), white));
    for (const mesh of group.children) mesh.receiveShadow = true;
    return group;
  },
  /** 位姿：前保险杠处的三根坐标轴。 */
  axes({ city, cars, cut }) {
    const group = new Group();
    const colors = ['#ff5a1f', '#0f8b7d', '#3478d4'].map(
      (color) => plain(city.uniforms, [], { color: before(color) }),
    );
    for (const { x, z, dx, dz } of cars) {
      if (x < cut.west + 1 || x > cut.east - 1 || z < cut.north + 1 || z > cut.south - 1) continue;
      const pole = (): BufferGeometry => new CylinderGeometry(0.11, 0.11, 2.6, 12).translate(0, 1.3, 0);
      const tip = (): BufferGeometry => new CylinderGeometry(0, 0.36, 0.9, 16).translate(0, 3, 0);
      const turn = Math.atan2(-dz, dx);
      const axis = [
        (shape: BufferGeometry) => shape.rotateZ(-Math.PI / 2).rotateY(turn),
        (shape: BufferGeometry) => shape,
        (shape: BufferGeometry) => shape.rotateX(Math.PI / 2).rotateY(turn),
      ];
      axis.forEach((along, index) => {
        for (const shape of [pole(), tip()]) {
          const mesh = new Mesh(along(shape).translate(x, 0.2, z), colors[index]);
          mesh.renderOrder = 9;
          group.add(mesh);
        }
      });
    }
    return group;
  },
  /** LaneFlow 的输出：车道中心线，每辆车的外框与速度。 */
  state({ city, night, lanes, cars, lengths }) {
    const group = new Group();
    const lane = paint(city, night ? '#6d7480' : '#9aa1ab', 0.55);
    for (const line of lanes) group.add(new Mesh(ribbon(line, 0.1, 0.05), lane));
    const fill = paint(city, night ? '#35c2ae' : '#17a392', night ? 0.34 : 0.5);
    const edge = paint(city, night ? '#5fe0cd' : '#0b7568', 1);
    const fast = paint(city, night ? '#ff7a45' : '#ff5a1f', 1);
    for (const { x, z, dx, dz, model, speed } of cars) {
      const length = lengths[model] ?? 5;
      const at = (back: number, side: number): Point => ({ x: x - dx * back - dz * side, z: z - dz * back + dx * side });
      const outline = [at(0, 0.95), at(length, 0.95), at(length, -0.95), at(0, -0.95), at(0, 0.95)];
      group.add(new Mesh(ribbon([at(0, 0), at(length, 0)], 1.9, 0.08), fill));
      for (let side = 1; side < outline.length; side += 1) {
        const [a, b] = [outline[side - 1], outline[side]];
        if (a && b) group.add(new Mesh(ribbon([a, b], 0.18, 0.1), edge));
      }
      if (speed > 0.5) group.add(new Mesh(ribbon([at(0, 0), at(-speed * 0.9, 0)], 0.36, 0.12), fast));
    }
    return group;
  },
};
