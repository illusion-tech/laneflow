/** 街道上的树、路灯与信号灯。 */
import {
  BoxGeometry,
  type BufferGeometry,
  type Color,
  CylinderGeometry,
  InstancedMesh,
  Matrix4,
  MeshBasicMaterial,
  type MeshDepthMaterial,
  type MeshStandardMaterial,
  SphereGeometry,
} from 'three';
import { anchored, box, merged } from './geometry';
import { hash } from './hash';
import {
  DIRECTIONS,
  KERB,
  LAMP_HEIGHT,
  type Lamp,
  MAIN_ROAD,
  MAST_LAMPS,
  SIDE_ROAD,
  STREET_LAMPS,
  TREES,
} from './layout';
import type { NearSignal } from './traffic';

export class Trees {
  readonly meshes: readonly [InstancedMesh, InstancedMesh];

  constructor(crown: MeshStandardMaterial, trunk: MeshStandardMaterial, shadow: MeshDepthMaterial) {
    const crowns = new InstancedMesh(new SphereGeometry(1, 26, 18).scale(1, 1.06, 1), crown, TREES.length);
    const trunks = new InstancedMesh(new CylinderGeometry(0.09, 0.13, 1, 8), trunk, TREES.length);
    const matrix = new Matrix4();
    TREES.forEach(([x, z, radius], index) => {
      const size = radius * (0.85 + 0.3 * hash(index, 9));
      const height = 1.7 + size * 0.5;
      matrix.makeScale(size, size, size).setPosition(x, KERB + height + size * 0.75, z);
      crowns.setMatrixAt(index, matrix);
      matrix.makeScale(1, height + 0.6, 1).setPosition(x, KERB + (height + 0.6) / 2, z);
      trunks.setMatrixAt(index, matrix);
    });
    this.meshes = [crowns, trunks];
    for (const mesh of this.meshes) {
      mesh.castShadow = true;
      mesh.frustumCulled = false;
      mesh.customDepthMaterial = shadow;
    }
  }
}

const MAST_HEIGHT = 6.2;
/** 信号灯杆立在路口对面：沿主路与支路行驶时到路口中心的距离，以及到路边的距离。 */
const MAST = { main: 9.9, side: 13.4, inset: 2.2 } as const;

/** 路口一个方向的一组红黄绿灯。 */
interface SignalHead {
  readonly dx: number;
  readonly dz: number;
  /** 对应的车道到道路中线的距离。 */
  readonly offset: number;
  readonly bulbs: readonly (readonly [number, number, number])[];
}

/** 灯杆、横臂、灯箱与路灯的发光面。 */
export function posts(): {
  poles: BufferGeometry;
  boxes: BufferGeometry;
  bulbs: BufferGeometry;
  heads: readonly SignalHead[];
} {
  const poles: BufferGeometry[] = [];
  const boxes: BufferGeometry[] = [];
  const bulbs: BufferGeometry[] = [];
  const heads: SignalHead[] = [];
  for (const { dx, dz } of DIRECTIONS) {
    const lanes = dx ? [1.75, 5.25, 8.75] : [1.75, 5.25];
    const along = dx ? MAST.main : MAST.side;
    const kerb = (dx ? MAIN_ROAD : SIDE_ROAD) + MAST.inset;
    // forward 沿行驶方向，right 向右。
    const at = (forward: number, right: number): [number, number] => [
      dx * forward - dz * right,
      dz * forward + dx * right,
    ];
    const across = (length: number, thickness: number): [number, number] =>
      dz ? [length, thickness] : [thickness, length];
    const [px, pz] = at(along, kerb);
    poles.push(new CylinderGeometry(0.11, 0.15, MAST_HEIGHT, 12).translate(px, KERB + MAST_HEIGHT / 2, pz));
    const arm = kerb - 1.1;
    const [ax, az] = at(along, 1.1 + arm / 2);
    const [armWidth, armDepth] = across(arm, 0.16);
    poles.push(box(ax, KERB + MAST_HEIGHT - 0.25, az, armWidth, 0.16, armDepth));
    for (const offset of lanes) {
      const base = KERB + MAST_HEIGHT - 0.62;
      const [hx, hz] = at(along - 0.2, offset);
      const [width, depth] = across(1.9, 0.3);
      boxes.push(box(hx, base, hz, width, 0.72, depth));
      const lights = [-1, 0, 1].map((place) => {
        const [x, z] = at(along - 0.38, offset + place * 0.58);
        return [x, base + 0.36, z] as const;
      });
      heads.push({ dx, dz, offset, bulbs: lights });
    }
  }
  const mast = (geometry: BufferGeometry): BufferGeometry => anchored(geometry.deleteAttribute('uv'), 0, 0);
  const allPoles = poles.map(mast);

  const lamp = (from: Lamp, reach: number, anchor: { x: number; z: number }): void => {
    const { pole, bulb } = streetLamp(from, reach);
    allPoles.push(...pole.map((part) => anchored(part.deleteAttribute('uv'), anchor.x, anchor.z)));
    bulbs.push(anchored(bulb.deleteAttribute('uv'), anchor.x, anchor.z));
  };
  for (const from of STREET_LAMPS) lamp(from, from.dz ? 1.7 : 2.1, from);
  for (const { x, z, east, south } of MAST_LAMPS) {
    const [px, pz] =
      east * south > 0
        ? [east * MAST.main, south * (MAIN_ROAD + MAST.inset)]
        : [east * (SIDE_ROAD + MAST.inset), south * MAST.side];
    const reach = Math.hypot(px - x, pz - z);
    lamp({ x, z, dx: (px - x) / reach, dz: (pz - z) / reach }, reach, { x: 0, z: 0 });
  }
  return { poles: merged(allPoles), boxes: merged(boxes.map(mast)), bulbs: merged(bulbs), heads };
}

/** 立在路缘外、伸向路面的一盏路灯。 */
function streetLamp({ x, z, dx, dz }: Lamp, reach: number): { pole: BufferGeometry[]; bulb: BufferGeometry } {
  const turn = Math.atan2(-dz, dx);
  const bar = (
    [cx, cy, cz]: readonly [number, number, number],
    [length, height, depth]: readonly [number, number, number],
  ): BufferGeometry => new BoxGeometry(length, height, depth).rotateY(turn).translate(cx, cy, cz);
  const height = LAMP_HEIGHT + 0.12;
  const post = new CylinderGeometry(0.055, 0.1, height, 8);
  return {
    pole: [
      post.translate(x + dx * reach, height / 2 + KERB, z + dz * reach),
      bar([x + (dx * reach) / 2, LAMP_HEIGHT + 0.22, z + (dz * reach) / 2], [reach, 0.09, 0.09]),
      bar([x, LAMP_HEIGHT + 0.17, z], [1.15, 0.11, 0.34]),
    ],
    bulb: bar([x, LAMP_HEIGHT + 0.1, z], [0.92, 0.05, 0.25]),
  };
}

/** 信号灯的三个灯面，只有亮着的一个有颜色。 */
export class SignalBulbs {
  readonly mesh: InstancedMesh;
  readonly #heads: readonly SignalHead[];
  readonly #off: Color;

  constructor(heads: readonly SignalHead[], off: Color) {
    this.#heads = heads;
    this.#off = off;
    this.mesh = new InstancedMesh(new SphereGeometry(0.23, 14, 10), new MeshBasicMaterial(), heads.length * 3);
    this.mesh.frustumCulled = false;
    const matrix = new Matrix4();
    heads.forEach(({ bulbs }, head) =>
      bulbs.forEach(([x, y, z], bulb) => this.mesh.setMatrixAt(3 * head + bulb, matrix.makeTranslation(x, y, z))),
    );
  }

  show(signals: readonly NearSignal[], colors: readonly Color[]): void {
    this.#heads.forEach(({ dx, dz, offset }, head) => {
      const signal = signals.find(
        ({ stop }) =>
          Math.round(stop.dx) === dx &&
          Math.round(stop.dz) === dz &&
          Math.abs(Math.abs(dx ? stop.z : stop.x) - offset) < 0.5,
      );
      for (let bulb = 0; bulb < 3; bulb += 1) {
        const color = signal?.light === bulb ? colors[bulb] : undefined;
        this.mesh.setColorAt(3 * head + bulb, color ?? this.#off);
      }
    });
    if (this.mesh.instanceColor) this.mesh.instanceColor.needsUpdate = true;
  }
}
