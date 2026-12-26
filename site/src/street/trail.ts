/** 选中的车刚刚驶过的路线，画成地面上一条渐淡的线。 */
import { BufferAttribute, BufferGeometry, Color, Mesh, type MeshBasicMaterial } from 'three';
import type { CarView } from './traffic';

const POINTS = 110;
const HALF_WIDTH = 0.16;
/** 路线从车尾附近开始，相邻两点至少相隔这么远，单位为米。 */
const BEHIND = 4.4;
const SPACING = 0.45;
const COLOR = new Color(1, 0.1, 0.015);

interface Point {
  readonly x: number;
  readonly z: number;
  /** 向右的单位向量。 */
  readonly nx: number;
  readonly nz: number;
}

export class Trail {
  readonly mesh: Mesh<BufferGeometry, MeshBasicMaterial>;
  readonly #position = new BufferAttribute(new Float32Array(POINTS * 6), 3);
  readonly #color = new BufferAttribute(new Float32Array(POINTS * 8), 4);
  #path: Point[] = [];
  #id: number | undefined;

  constructor(material: MeshBasicMaterial) {
    const index: number[] = [];
    for (let point = 0; point + 1 < POINTS; point += 1) {
      const a = 2 * point;
      index.push(a, a + 1, a + 2, a + 2, a + 1, a + 3);
    }
    const geometry = new BufferGeometry()
      .setAttribute('position', this.#position)
      .setAttribute('color', this.#color)
      .setIndex(index);
    this.mesh = new Mesh(geometry, material);
    this.mesh.frustumCulled = false;
    this.mesh.renderOrder = 2;
  }

  follow(car: CarView | undefined): void {
    if (car?.id !== this.#id) {
      this.#path = [];
      this.#id = car?.id;
    }
    if (!car) {
      this.mesh.geometry.setDrawRange(0, 0);
      return;
    }
    const tail: Point = { x: car.x - car.dx * BEHIND, z: car.z - car.dz * BEHIND, nx: -car.dz, nz: car.dx };
    const last = this.#path.at(-1);
    if (!last || Math.hypot(tail.x - last.x, tail.z - last.z) > SPACING) this.#path.push(tail);
    if (this.#path.length > POINTS - 1) this.#path.shift();

    const points = [...this.#path, tail];
    points.forEach(({ x, z, nx, nz }, index) => {
      const share = index / points.length;
      const [ox, oz] = [nx * HALF_WIDTH, nz * HALF_WIDTH];
      this.#position.setXYZ(2 * index, x + ox, 0.05, z + oz);
      this.#position.setXYZ(2 * index + 1, x - ox, 0.05, z - oz);
      const alpha = share * share * 0.85;
      for (const side of [0, 1]) this.#color.setXYZW(2 * index + side, COLOR.r, COLOR.g, COLOR.b, alpha);
    });
    this.mesh.geometry.setDrawRange(0, 6 * (points.length - 1));
    this.#position.needsUpdate = true;
    this.#color.needsUpdate = true;
  }
}
