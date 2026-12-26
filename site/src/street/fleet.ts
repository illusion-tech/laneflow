/** 路上的车辆：五款模型，各有近看与远看两档，成批绘制。 */
import {
  type BufferGeometry,
  Color,
  DynamicDrawUsage,
  InstancedBufferAttribute,
  InstancedMesh,
  type Matrix4,
  type MeshPhysicalMaterial,
  type Object3D,
} from 'three';
import { type CityUniforms, vehiclePaint } from './materials';
import type { CarView } from './traffic';
import type { VehicleModels } from './vehicle-models';

export const MAX_CARS = 220;
/** 每款车同时使用精细模型的数量上限。 */
const MAX_CLOSE = 26;
const WHEEL_RADIUS = 0.36;

class Batch {
  readonly mesh: InstancedMesh<BufferGeometry, MeshPhysicalMaterial>;
  readonly #motion: InstancedBufferAttribute;
  readonly #capacity: number;

  constructor(geometry: BufferGeometry, material: MeshPhysicalMaterial, capacity: number) {
    this.#capacity = capacity;
    this.#motion = new InstancedBufferAttribute(new Float32Array(3 * capacity), 3).setUsage(DynamicDrawUsage);
    geometry.setAttribute('motion', this.#motion);
    this.mesh = new InstancedMesh(geometry, material, capacity);
    this.mesh.instanceMatrix.setUsage(DynamicDrawUsage);
    // 事先建立颜色数组，着色器才会带上每辆车的颜色。
    this.mesh.setColorAt(0, new Color());
    this.mesh.count = 0;
    this.mesh.frustumCulled = false;
    this.mesh.castShadow = true;
    this.mesh.receiveShadow = true;
  }

  get isFull(): boolean {
    return this.mesh.count >= this.#capacity;
  }

  clear(): void {
    this.mesh.count = 0;
  }

  add({ rolled, steer, brake }: CarView, place: Matrix4, color: Color): void {
    const index = this.mesh.count;
    this.mesh.setMatrixAt(index, place);
    this.mesh.setColorAt(index, color);
    this.#motion.setXYZ(index, (rolled / WHEEL_RADIUS) % (2 * Math.PI), steer, brake);
    this.mesh.count += 1;
  }

  upload(): void {
    if (this.mesh.count === 0) return;
    this.mesh.instanceMatrix.needsUpdate = true;
    if (this.mesh.instanceColor) this.mesh.instanceColor.needsUpdate = true;
    this.#motion.needsUpdate = true;
  }
}

export class Fleet {
  readonly #batches: readonly (readonly Batch[])[];

  constructor(parent: Object3D, vehicles: VehicleModels, uniforms: CityUniforms) {
    this.#batches = vehicles.models.map((model) => {
      const material = vehiclePaint(uniforms, model, vehicles);
      return model.levels.map((geometry, level) => {
        const batch = new Batch(geometry, material, level === 0 ? MAX_CLOSE : MAX_CARS);
        parent.add(batch.mesh);
        return batch;
      });
    });
  }

  clear(): void {
    for (const batch of this.#batches.flat()) batch.clear();
  }

  add(car: CarView, place: Matrix4, color: Color, isClose: boolean): void {
    const [close, distant] = this.#batches[car.model] ?? [];
    const batch = isClose && close && !close.isFull ? close : distant;
    if (batch && !batch.isFull) batch.add(car, place, color);
  }

  upload(): void {
    for (const batch of this.#batches.flat()) batch.upload();
  }
}
