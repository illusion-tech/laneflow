/**
 * 夜间的灯光。车灯、信号灯与店面照在地面上的光先汇总到一张俯视的纹理，路面、车身与墙面再从中读取；
 * 路灯由各材质的着色器逐点计算，见 shaders/scene.frag-lights.glsl。
 */
import {
  AdditiveBlending,
  BufferGeometry,
  type Color,
  DoubleSide,
  DynamicDrawUsage,
  Float32BufferAttribute,
  HalfFloatType,
  InstancedBufferAttribute,
  InstancedBufferGeometry,
  type IUniform,
  LinearFilter,
  Mesh,
  OrthographicCamera,
  PlaneGeometry,
  Scene,
  ShaderMaterial,
  type Texture,
  Vector2,
  type WebGLRenderer,
  WebGLRenderTarget,
} from 'three';
import { type Blocker, MAX_BLOCKERS } from './blockers';
import { glsl } from './glsl';
import { BUILDINGS, lampDefines, MAST_LAMPS, STREET_LAMPS } from './layout';
import type { CityUniforms } from './materials';
import carFragment from './shaders/car-light.frag.glsl?raw';
import carVertex from './shaders/car-light.vert.glsl?raw';
import groundMap from './shaders/ground-map.glsl?raw';
import flareFragment from './shaders/lamp-flare.frag.glsl?raw';
import flareVertex from './shaders/lamp-flare.vert.glsl?raw';
import hazeFragment from './shaders/lamp-haze.frag.glsl?raw';
import hazeVertex from './shaders/lamp-haze.vert.glsl?raw';
import shopFragment from './shaders/shop-light.frag.glsl?raw';
import shopVertex from './shaders/shop-light.vert.glsl?raw';
import signalFragment from './shaders/signal-light.frag.glsl?raw';
import signalVertex from './shaders/signal-light.vert.glsl?raw';
import type { CarView, NearSignal } from './traffic';
import type { LampPlaces } from './vehicle-models';

const MAP_WIDTH = 1_280;
const MAP_HEIGHT = 788;
const MAX_SIGNALS = 16;
/** 店面的光照到墙外这么远，单位为米。 */
const SHOP_REACH = 6.5;

export class NightLights {
  /** 正对镜头的车灯与路灯的光晕。 */
  readonly flares: readonly Mesh[];
  /** 店面照在地面上的光。 */
  readonly shops: Mesh;
  readonly #haze = { value: new Vector2(1e4, 2e4) };
  readonly #target = new WebGLRenderTarget(MAP_WIDTH, MAP_HEIGHT, {
    type: HalfFloatType,
    minFilter: LinearFilter,
    magFilter: LinearFilter,
    depthBuffer: false,
  });
  readonly #scene = new Scene();
  readonly #camera = new OrthographicCamera(-1, 1, 1, -1, 0, 1);
  readonly #cars = instances();
  readonly #flares = new InstancedBufferGeometry();
  readonly #signals = instances();
  readonly #front: InstancedBufferAttribute;
  readonly #body: InstancedBufferAttribute;
  readonly #blockers: readonly InstancedBufferAttribute[];
  readonly #blocking: InstancedBufferAttribute;
  readonly #faces: InstancedBufferAttribute;
  readonly #area: InstancedBufferAttribute;
  readonly #tone: InstancedBufferAttribute;
  readonly #capacity: number;
  #count = 0;

  constructor(uniforms: CityUniforms, maxCars: number) {
    this.#capacity = maxCars;
    this.#front = perInstance(maxCars, 4);
    this.#body = perInstance(maxCars, 2);
    this.#blockers = Array.from({ length: MAX_BLOCKERS }, () => perInstance(maxCars, 4));
    this.#blocking = perInstance(maxCars, MAX_BLOCKERS);
    this.#faces = perInstance(maxCars, 4);
    this.#cars
      .setAttribute('front', this.#front)
      .setAttribute('body', this.#body)
      .setAttribute('blocking', this.#blocking);
    this.#blockers.forEach((attribute, index) => this.#cars.setAttribute(`blocker${index}`, attribute));
    this.#area = perInstance(MAX_SIGNALS, 4);
    this.#tone = perInstance(MAX_SIGNALS, 3);
    this.#signals.setAttribute('area', this.#area).setAttribute('tone', this.#tone);
    this.#gather(this.#cars, carVertex, carFragment);
    this.#gather(this.#signals, signalVertex, signalFragment);
    this.shops = this.#gather(shopFronts(), shopVertex, shopFragment, { cityLamps: uniforms.cityLamps });
    this.flares = [this.#carFlares(uniforms), this.#lampHaze(uniforms)];
  }

  get texture(): Texture {
    return this.#target.texture;
  }

  /** 雾从 `near` 开始，到 `far` 完全遮住。 */
  fog(near: number, far: number): void {
    this.#haze.value.set(near, far);
  }

  clear(): void {
    this.#count = 0;
  }

  addCar(car: CarView, length: number, lamps: LampPlaces, blockers: readonly Blocker[]): void {
    if (this.#count >= this.#capacity) return;
    const index = this.#count;
    this.#front.setXYZW(index, car.x, car.z, car.dx, car.dz);
    this.#body.setXY(index, length, car.brake);
    this.#blockers.forEach((attribute, order) => {
      const blocker = blockers[order];
      this.#blocking.setComponent(index, order, blocker?.share ?? 0);
      if (blocker) attribute.setXYZW(index, blocker.ahead, blocker.right, blocker.towardsX, blocker.towardsY);
    });
    this.#faces.setXYZW(index, lamps.front, lamps.height, lamps.side, lamps.tailHeight);
    this.#count += 1;
  }

  upload(signals: readonly NearSignal[], colors: readonly Color[]): void {
    signals.slice(0, MAX_SIGNALS).forEach(({ stop, light }, index) => {
      const color = colors[light];
      const [width, depth] = stop.dx ? [4, 5] : [5, 4];
      this.#area.setXYZW(index, stop.x - stop.dx * 1.2, stop.z - stop.dz * 1.2, width, depth);
      if (color) this.#tone.setXYZ(index, color.r, color.g, color.b);
    });
    this.#cars.instanceCount = this.#count;
    this.#flares.instanceCount = this.#count;
    this.#signals.instanceCount = Math.min(signals.length, MAX_SIGNALS);
    const cars = [this.#front, this.#body, this.#faces, this.#blocking, ...this.#blockers];
    for (const attribute of [...cars, this.#area, this.#tone]) attribute.needsUpdate = true;
  }

  /** 编译汇总灯光的着色器。 */
  async prepare(renderer: WebGLRenderer): Promise<void> {
    renderer.setRenderTarget(this.#target);
    await renderer.compileAsync(this.#scene, this.#camera);
  }

  draw(renderer: WebGLRenderer): void {
    renderer.setRenderTarget(this.#target);
    renderer.render(this.#scene, this.#camera);
  }

  #gather(
    geometry: BufferGeometry,
    vertex: string,
    fragment: string,
    uniforms: Record<string, IUniform> = {},
  ): Mesh {
    const material = new ShaderMaterial({
      uniforms,
      defines: { ...lampDefines },
      vertexShader: glsl(groundMap, vertex),
      fragmentShader: glsl(fragment),
      blending: AdditiveBlending,
      depthTest: false,
      depthWrite: false,
      transparent: true,
      side: DoubleSide,
    });
    const mesh = new Mesh(geometry, material);
    mesh.frustumCulled = false;
    this.#scene.add(mesh);
    return mesh;
  }

  /** 每辆车四个方片：左右前灯与左右尾灯。 */
  #carFlares(uniforms: CityUniforms): Mesh {
    const position: number[] = [];
    const corner: number[] = [];
    const index: number[] = [];
    [[1, 1], [1, -1], [-1, 1], [-1, -1]].forEach(([end = 1, side = 1], lamp) => {
      for (const [x = 0, y = 0] of [[-1, -1], [1, -1], [1, 1], [-1, 1]]) {
        position.push(x, y, 0);
        corner.push(end, side);
      }
      index.push(...[0, 1, 2, 0, 2, 3].map((vertex) => 4 * lamp + vertex));
    });
    this.#flares
      .setAttribute('position', new Float32BufferAttribute(position, 3))
      .setAttribute('corner', new Float32BufferAttribute(corner, 2))
      .setAttribute('front', this.#front)
      .setAttribute('body', this.#body)
      .setAttribute('faces', this.#faces)
      .setIndex(index);
    this.#flares.instanceCount = 0;
    return this.#glow(this.#flares, uniforms, flareVertex, flareFragment);
  }

  #lampHaze(uniforms: CityUniforms): Mesh {
    const lamps = [...STREET_LAMPS, ...MAST_LAMPS];
    const spots = new Float32Array(lamps.flatMap(({ x, z }) => [x, z]));
    const plane = new PlaneGeometry(2, 2);
    const geometry = new InstancedBufferGeometry();
    geometry
      .setIndex(plane.index)
      .setAttribute('position', plane.getAttribute('position'))
      .setAttribute('spot', new InstancedBufferAttribute(spots, 2));
    geometry.instanceCount = lamps.length;
    return this.#glow(geometry, uniforms, hazeVertex, hazeFragment);
  }

  #glow(geometry: BufferGeometry, uniforms: CityUniforms, vertex: string, fragment: string): Mesh {
    const { cityGround, cityModel, cityLamps } = uniforms;
    const material = new ShaderMaterial({
      uniforms: { cityGround, cityModel, cityLamps, haze: this.#haze },
      defines: { ...lampDefines },
      vertexShader: glsl(vertex),
      fragmentShader: glsl(fragment),
      blending: AdditiveBlending,
      premultipliedAlpha: true,
      transparent: true,
      depthWrite: false,
    });
    const mesh = new Mesh(geometry, material);
    mesh.frustumCulled = false;
    mesh.renderOrder = 4;
    return mesh;
  }
}

function instances(): InstancedBufferGeometry {
  const plane = new PlaneGeometry(1, 1);
  const geometry = new InstancedBufferGeometry();
  geometry.setIndex(plane.index).setAttribute('position', plane.getAttribute('position'));
  geometry.instanceCount = 0;
  return geometry;
}

function perInstance(count: number, size: number): InstancedBufferAttribute {
  return new InstancedBufferAttribute(new Float32Array(size * count), size).setUsage(DynamicDrawUsage);
}

/** 每栋楼四周一圈，内侧最亮。 */
function shopFronts(): BufferGeometry {
  const position: number[] = [];
  const tone: number[] = [];
  const ring = [[-1, -1], [1, -1], [1, 1], [-1, 1], [-1, -1]] as const;
  BUILDINGS.forEach(({ x, z, width, depth }, index) => {
    const color = (index + 1) % 3 ? [1, 0.74, 0.46] : [1, 0.88, 0.72];
    const corner = (out: number, [east, south]: readonly [number, number]): [number, number] => [
      x + east * (width / 2 - 0.6 + out),
      z + south * (depth / 2 - 0.6 + out),
    ];
    for (const [side, from] of ring.slice(0, -1).entries()) {
      const to = ring[side + 1] ?? from;
      const [a, b] = [corner(0, from), corner(0, to)];
      const [c, d] = [corner(SHOP_REACH, from), corner(SHOP_REACH, to)];
      for (const [[px, pz], alpha] of [[a, 1], [b, 1], [c, 0], [c, 0], [b, 1], [d, 0]] as const) {
        position.push(px, 0, pz);
        tone.push(...color, alpha);
      }
    }
  });
  return new BufferGeometry()
    .setAttribute('position', new Float32BufferAttribute(position, 3))
    .setAttribute('tone', new Float32BufferAttribute(tone, 4));
}
