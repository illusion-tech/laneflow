/** 路面、人行道、标线与沙盘的侧面。 */
import {
  BufferAttribute,
  BufferGeometry,
  DoubleSide,
  Float32BufferAttribute,
  Mesh,
  MeshBasicMaterial,
  type MeshStandardMaterial,
  type Vector4,
} from 'three';
import { type Area, type Corners, flat, merged, type Point, rounded, solid } from './geometry';
import { DIRECTIONS, DISTRICT, KERB, KERB_RADIUS, LANE, MAIN_ROAD, SIDE_ROAD } from './layout';

/** 标线略高于路面，避免与路面重叠闪烁。 */
const PAINT_HEIGHT = 0.012;
/** 标线的半宽。 */
const LINE = 0.06;
/** 人行道外沿到地块的距离。 */
const PAVEMENT = 4.2;

export function roadSurface(): BufferGeometry {
  return flat(rounded(DISTRICT, 0), 0);
}

/** 四个街角的人行道与地块。 */
export function corners(): { pavement: BufferGeometry; plots: BufferGeometry } {
  const { west, east, north, south } = DISTRICT;
  const r = KERB_RADIUS;
  const blocks: readonly (readonly [Area, Corners])[] = [
    [{ west, east: -SIDE_ROAD, north, south: -MAIN_ROAD }, [0, 0, r, 0]],
    [{ west: SIDE_ROAD, east, north, south: -MAIN_ROAD }, [0, 0, 0, r]],
    [{ west, east: -SIDE_ROAD, north: MAIN_ROAD, south }, [0, r, 0, 0]],
    [{ west: SIDE_ROAD, east, north: MAIN_ROAD, south }, [r, 0, 0, 0]],
  ];
  const inner = (area: Area): Area => ({
    west: area.west === west ? west : area.west + PAVEMENT,
    east: area.east === east ? east : area.east - PAVEMENT,
    north: area.north === north ? north : area.north + PAVEMENT,
    south: area.south === south ? south : area.south - PAVEMENT,
  });
  return {
    pavement: merged(
      blocks.map(([area, radii]) => solid(area, radii, { base: 0, height: KERB, bevel: 0.03, curve: 10 })),
    ),
    plots: merged(blocks.map(([area]) => solid(inner(area), 3, { base: KERB, height: 0.1, bevel: 0.02 }))),
  };
}

export function markings(): BufferGeometry {
  const parts: BufferGeometry[] = [];
  const strip = (ax: number, az: number, bx: number, bz: number): void => {
    const area = {
      west: Math.min(ax, bx),
      east: Math.max(ax, bx),
      north: Math.min(az, bz),
      south: Math.max(az, bz),
    };
    parts.push(flat(rounded(area, 0), PAINT_HEIGHT));
  };
  for (const side of [-1, 1]) {
    const farX = side < 0 ? -DISTRICT.west : DISTRICT.east;
    const farZ = side < 0 ? -DISTRICT.north : DISTRICT.south;
    // 双向之间的双实线。
    for (const offset of [-0.16, 0.16]) {
      strip(side * 10.9, offset - LINE, side * farX, offset + LINE);
      strip(offset - LINE, side * 14.4, offset + LINE, side * farZ);
    }
    // 同向车道之间，靠近停止线的一段是实线，其余是虚线。
    for (const z of [-2 * LANE, -LANE, LANE, 2 * LANE]) {
      const solidLength = Math.sign(z) === -side ? 28 : 0;
      if (solidLength) strip(side * 10.9, z - LINE, side * (10.9 + solidLength), z + LINE);
      for (let x = 13.9 + solidLength; x < farX - 3; x += 6) strip(side * x, z - LINE, side * (x + 2.4), z + LINE);
    }
    for (const x of [-LANE, LANE]) {
      const solidLength = Math.sign(x) === side ? 22 : 0;
      if (solidLength) strip(x - LINE, side * 14.4, x + LINE, side * (14.4 + solidLength));
      for (let z = 17.4 + solidLength; z < farZ - 3; z += 6) strip(x - LINE, side * z, x + LINE, side * (z + 2.4));
    }
    // 人行横道。
    for (let z = -9.9; z < 10; z += 1.1) strip(side * 7.35, z, side * 10.1, z + 0.5);
    for (let x = -6.4; x < 6.4; x += 1.1) strip(x, side * 10.85, x + 0.5, side * 13.6);
  }
  for (const { dx, dz } of DIRECTIONS) {
    const lanes = dx ? MAIN_ARROWS : SIDE_ARROWS;
    for (const back of [20, 42]) {
      for (const [offset, kind] of lanes) {
        const start = (dx ? 10.5 : 14) + back;
        const x = -dx * start - dz * offset;
        const z = -dz * start + dx * offset;
        parts.push(arrow(kind).rotateY(Math.atan2(-dz, dx)).translate(x, PAINT_HEIGHT, z));
      }
    }
  }
  return merged(parts);
}

type Arrow = 'left' | 'ahead' | 'right';
/** 每条车道的导向箭头，从道路中线向外。 */
const MAIN_ARROWS: readonly (readonly [number, Arrow])[] = [
  [1.75, 'left'],
  [5.25, 'ahead'],
  [8.75, 'right'],
];
const SIDE_ARROWS: readonly (readonly [number, Arrow])[] = [
  [1.75, 'left'],
  [5.25, 'right'],
];

/** 朝 +x 的导向箭头。 */
function arrow(kind: Arrow): BufferGeometry {
  const bar = (east: number): BufferGeometry => flat(rounded({ west: -2.4, east, north: -0.09, south: 0.09 }, 0), 0);
  const polygon = (points: readonly Point[]): BufferGeometry => flat(points, 0);
  if (kind === 'left') {
    return merged([
      bar(0.7),
      polygon([[0.52, 0.09], [0.52, -0.7], [0.72, -0.7], [0.72, 0.09]]),
      polygon([[0.05, -0.6], [0.62, -1.5], [1.2, -0.6]]),
    ]);
  }
  const ahead = [bar(1.1), polygon([[1, -0.42], [2.5, 0], [1, 0.42]])];
  if (kind === 'ahead') return merged(ahead);
  return merged([
    ...ahead,
    polygon([[-0.9, -0.09], [-0.7, -0.09], [-0.7, 0.72], [-0.9, 0.72]]),
    polygon([[-1.35, 0.62], [-0.25, 0.62], [-0.8, 1.45]]),
  ]);
}

/** 路网图中沿路缘的细线。 */
export function kerbLines(): Mesh<BufferGeometry, MeshBasicMaterial> {
  const positions: number[] = [];
  const width = 0.055;
  const height = 0.3;
  const steps = 14;
  for (const east of [-1, 1]) {
    for (const south of [-1, 1]) {
      const line: (readonly [number, number])[] = [[east * SIDE_ROAD, south * DISTRICT.south]];
      for (let step = 0; step <= steps; step += 1) {
        const angle = ((step / steps) * Math.PI) / 2;
        line.push([
          east * (SIDE_ROAD + KERB_RADIUS * (1 - Math.cos(angle))),
          south * (MAIN_ROAD + KERB_RADIUS * (1 - Math.sin(angle))),
        ]);
      }
      line.push([east < 0 ? DISTRICT.west : DISTRICT.east, south * MAIN_ROAD]);
      line.slice(1).forEach(([bx, bz], index) => {
        const [ax, az] = line[index] ?? [bx, bz];
        const length = Math.hypot(bx - ax, bz - az);
        const nx = (-(bz - az) / length) * width;
        const nz = ((bx - ax) / length) * width;
        const quad = [
          [ax + nx, az + nz],
          [ax - nx, az - nz],
          [bx + nx, bz + nz],
          [bx + nx, bz + nz],
          [ax - nx, az - nz],
          [bx - nx, bz - nz],
        ] as const;
        for (const [x, z] of quad) positions.push(x, height, z);
      });
    }
  }
  const geometry = new BufferGeometry().setAttribute('position', new Float32BufferAttribute(positions, 3));
  const material = new MeshBasicMaterial({ transparent: true, side: DoubleSide, depthWrite: false });
  const mesh = new Mesh(geometry, material);
  mesh.renderOrder = 1;
  return mesh;
}

/** 沙盘的侧面，随地面展开而改变，因此每次重新计算。 */
export class ModelSide {
  static readonly #STEPS = 14;
  static readonly #COLUMNS = 4 * (ModelSide.#STEPS + 1);
  readonly mesh: Mesh<BufferGeometry, MeshStandardMaterial>;
  readonly #position: BufferAttribute;
  readonly #normal: BufferAttribute;

  constructor(material: MeshStandardMaterial) {
    const vertices = (ModelSide.#COLUMNS + 1) * 4;
    this.#position = new BufferAttribute(new Float32Array(3 * vertices), 3);
    this.#normal = new BufferAttribute(new Float32Array(3 * vertices), 3);
    const index: number[] = [];
    for (let column = 0; column < ModelSide.#COLUMNS; column += 1) {
      for (const row of [0, 2]) {
        const a = column * 4 + row;
        const b = a + 4;
        index.push(a, b, a + 1, a + 1, b, b + 1);
      }
    }
    const geometry = new BufferGeometry()
      .setAttribute('position', this.#position)
      .setAttribute('normal', this.#normal)
      .setIndex(index);
    this.mesh = new Mesh(geometry, material);
    this.mesh.frustumCulled = false;
  }

  /** `ground` 是中心与半宽、半深。每一列自上而下是一道斜边与一面直壁。 */
  fit(ground: Vector4, corner: number): void {
    const steps = ModelSide.#STEPS;
    const edge = 0.14;
    const slope = 0.86;
    let vertex = 0;
    const put = (x: number, y: number, z: number, nx: number, ny: number, nz: number): void => {
      this.#position.setXYZ(vertex, x, y, z);
      this.#normal.setXYZ(vertex, nx, ny, nz);
      vertex += 1;
    };
    for (let column = 0; column <= ModelSide.#COLUMNS; column += 1) {
      const place = column % ModelSide.#COLUMNS;
      const quarter = Math.floor(place / (steps + 1));
      const angle = ((quarter + (place % (steps + 1)) / steps) * Math.PI) / 2;
      const [c, s] = [Math.cos(angle), Math.sin(angle)];
      const east = quarter === 0 || quarter === 3 ? 1 : -1;
      const south = quarter < 2 ? 1 : -1;
      const x = ground.x + east * (ground.z - corner) + c * corner;
      const z = ground.y + south * (ground.w - corner) + s * corner;
      put(x - c * edge, 0.005, z - s * edge, c * 0.5, slope, s * 0.5);
      put(x, -edge, z, c * 0.5, slope, s * 0.5);
      put(x, -edge, z, c, 0, s);
      put(x, -3.4, z, c, 0, s);
    }
    this.#position.needsUpdate = true;
    this.#normal.needsUpdate = true;
  }
}
