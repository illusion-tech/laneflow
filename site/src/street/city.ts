/**
 * 整段旅程共用的一条街：首屏是切下来的沙盘，随滚动展开成街区，再沉入地下，只留下路网图。
 * 布景由页面绘制；车辆与信号灯的状态来自 LaneFlow。
 */
import {
  BackSide,
  BoxGeometry,
  type BufferGeometry,
  Color,
  DirectionalLight,
  DynamicDrawUsage,
  Fog,
  Group,
  HemisphereLight,
  InstancedMesh,
  type Material,
  Matrix4,
  Mesh,
  MeshBasicMaterial,
  MeshStandardMaterial,
  PlaneGeometry,
  PMREMGenerator,
  Quaternion,
  Scene,
  SphereGeometry,
  type Texture,
  Vector3,
  type WebGLRenderer,
} from 'three';
import { blockersOf } from './blockers';
import { CONTACT } from './buildings';
import { Fleet, MAX_CARS } from './fleet';
import { SignalBulbs, Trees } from './furniture';
import { type Area, drawn } from './geometry';
import { DISTRICT, MODEL, MODEL_CORNER } from './layout';
import { CityUniforms, GroundMaterial, plain, shadowOf, surface } from './materials';
import { NightLights } from './night';
import { kerbLines, ModelSide } from './roads';
import type { Scenery } from './scenery';
import { beforeToneMapping, DAY, NIGHT, type Palette, SIGNALS } from './themes';
import type { CarView, NearSignal } from './traffic';
import { Trail } from './trail';
import type { VehicleModels } from './vehicle-models';

const MAX_NEAR_SIGNALS = 16;
const UP = new Vector3(0, 1, 0);

/** 街景在旅程中某一刻的样子，除距离外都在 0 到 1 之间。 */
export interface CityShape {
  /** 0 是沙盘，1 是整片街区。 */
  readonly open: number;
  /** 楼房沉入地下的程度。 */
  readonly sink: number;
  /** 变成路网图的程度。 */
  readonly flat: number;
  /** 雾开始与完全遮住的距离。 */
  readonly near: number;
  readonly far: number;
}

export interface TrafficView {
  readonly cars: ReadonlyMap<number, CarView>;
  readonly signals: readonly NearSignal[];
}

export interface CarLook {
  /** 车辆出现时由 0 长到 1，途中略微超过。 */
  readonly size: number;
  /** 在画面上够大，需要精细模型。 */
  readonly isClose: boolean;
}

export class City {
  readonly scene = new Scene();
  readonly background = new Color();
  readonly night: NightLights;
  readonly uniforms = new CityUniforms();
  readonly #ground = {
    road: new GroundMaterial(this.uniforms),
    pavement: new GroundMaterial(this.uniforms),
    plot: new GroundMaterial(this.uniforms),
    marking: new GroundMaterial(this.uniforms, {
      polygonOffset: true,
      polygonOffsetFactor: -2,
      polygonOffsetUnits: -2,
    }),
  };
  readonly #materials = {
    facade: surface(this.uniforms, ['GROWS', 'BUILDING'], { roughness: 0.8 }),
    core: surface(this.uniforms, ['GROWS', 'BUILDING', 'ROOMS'], { roughness: 0.35 }),
    pole: surface(this.uniforms, ['GROWS'], { roughness: 0.5 }),
    signalBox: surface(this.uniforms, ['GROWS'], { roughness: 0.5, color: '#16181c' }),
    tree: surface(this.uniforms, ['GROWS_INSTANCED']),
    trunk: surface(this.uniforms, ['GROWS_INSTANCED'], { roughness: 0.5 }),
    section: new MeshStandardMaterial({ roughness: 0.92 }),
    bulb: plain(this.uniforms, ['GROWS']),
    buildingContact: plain(this.uniforms, ['GROWS', 'FADES'], {
      vertexColors: true,
      transparent: true,
      depthWrite: false,
    }),
  };
  readonly #growsShadow = shadowOf(this.uniforms, 'GROWS');
  readonly #side = new ModelSide(this.#materials.section);
  readonly #kerbs = kerbLines();
  readonly #trees: Trees;
  readonly #buildingContact: Mesh;
  readonly #bulbs: SignalBulbs;
  readonly #stopBars: InstancedMesh<BoxGeometry, MeshBasicMaterial>;
  readonly #stopGlow: InstancedMesh<BufferGeometry, MeshBasicMaterial>;
  readonly #carContact: InstancedMesh<BufferGeometry, MeshBasicMaterial>;
  readonly #modelShadow: Mesh<BufferGeometry, MeshBasicMaterial>;
  /** 车辆模型下载完之前没有车辆。 */
  #fleet: Fleet | undefined;
  #models: VehicleModels['models'] = [];
  readonly #trail: Trail;
  readonly #sky = new HemisphereLight();
  readonly #sun = new DirectionalLight();
  readonly #fog = new Fog(0, 1e4, 2e4);
  readonly #corner: number;
  #palette: Palette = DAY;
  #carColors: readonly Color[] = [];
  #chosenColor = new Color();

  /** `model` 是沙盘从街区中切下的范围，`corner` 是它的圆角半径。 */
  constructor({ ground: shapes, blocks, posts }: Scenery, model: Area = MODEL, corner = MODEL_CORNER) {
    this.#corner = corner;
    const { cityModel, cityCarLight } = this.uniforms;
    cityModel.value.set(
      (model.west + model.east) / 2,
      (model.north + model.south) / 2,
      (model.east - model.west) / 2,
      (model.south - model.north) / 2,
    );
    const ground = this.#ground;
    const materials = this.#materials;

    this.#place(shapes.road, ground.road.material, { name: 'road', casts: false });
    this.#place(shapes.pavement, ground.pavement.material, { name: 'pavement', casts: false });
    this.#place(shapes.plots, ground.plot.material, { name: 'plots', casts: false });
    this.#place(shapes.markings, ground.marking.material, { name: 'markings', casts: false });
    this.#kerbs.frustumCulled = false;
    this.#side.mesh.name = 'side';
    this.#kerbs.name = 'kerbs';
    this.scene.add(this.#side.mesh, this.#kerbs);

    this.#place(blocks.facade, materials.facade, { name: 'facade' });
    this.#place(blocks.core, materials.core, { name: 'core' });
    this.#buildingContact = this.#place(blocks.contact, materials.buildingContact, { name: 'contact', casts: false, receives: false });
    this.#buildingContact.renderOrder = 1;

    this.#trees = new Trees(materials.tree, materials.trunk, shadowOf(this.uniforms, 'GROWS_INSTANCED'));
    for (const mesh of this.#trees.meshes) mesh.name = 'trees';
    this.scene.add(...this.#trees.meshes);

    this.#place(posts.poles, materials.pole, { name: 'poles' });
    this.#place(posts.boxes, materials.signalBox, { name: 'boxes' });
    this.#place(posts.bulbs, materials.bulb, { name: 'bulbs', casts: false, receives: false });
    this.#bulbs = new SignalBulbs(posts.heads, new Color('#2a2d33'));
    this.#bulbs.mesh.name = 'lights';
    this.scene.add(this.#bulbs.mesh);

    this.#stopBars = new InstancedMesh(new BoxGeometry(1, 1, 1), new MeshBasicMaterial(), MAX_NEAR_SIGNALS);
    this.#stopGlow = new InstancedMesh(
      onGround(1, 1),
      new MeshBasicMaterial({ map: softSpot(), transparent: true, depthWrite: false, opacity: 0.62 }),
      MAX_NEAR_SIGNALS,
    );
    this.#stopGlow.renderOrder = 2;
    // 车身下的阴影，沿车长方向以车长为单位，绘制时按每辆车的长度拉伸；宽度为米。
    this.#carContact = new InstancedMesh(
      onGround(1.33, 3.3).translate(-0.5, 0.02, 0),
      plain(this.uniforms, ['CUT'], {
        color: 0,
        alphaMap: carShadow(),
        transparent: true,
        depthWrite: false,
      }),
      MAX_CARS,
    );
    this.#carContact.renderOrder = 1;
    this.#carContact.instanceMatrix.setUsage(DynamicDrawUsage);
    [this.#stopBars.name, this.#stopGlow.name, this.#carContact.name] = ['stops', 'glow', 'shade'];
    for (const mesh of [this.#stopBars, this.#stopGlow, this.#carContact]) mesh.frustumCulled = false;
    this.scene.add(this.#stopBars, this.#stopGlow, this.#carContact);

    this.night = new NightLights(this.uniforms, MAX_CARS);
    cityCarLight.value = this.night.texture;
    this.night.flares.forEach((flare, index) => (flare.name = index ? 'haze' : 'flares'));
    this.scene.add(...this.night.flares);

    this.#trail = new Trail(
      plain(this.uniforms, ['CUT'], { vertexColors: true, transparent: true, depthWrite: false }),
    );
    this.scene.add(this.#trail.mesh);

    this.#modelShadow = new Mesh(
      onGround(420, 300),
      new MeshBasicMaterial({
        color: 0,
        alphaMap: modelShadow(cityModel.value.z, cityModel.value.w),
        transparent: true,
        depthWrite: false,
        fog: false,
      }),
    );
    this.#modelShadow.position.set(cityModel.value.x, -3.45, cityModel.value.y);
    this.#modelShadow.renderOrder = -1;
    this.#modelShadow.name = 'under';
    this.scene.add(this.#modelShadow);

    this.#addLight();
    this.wear(false);
  }

  /** 车辆放进街景之前，由 `prepare` 编译它们的着色器，街景不因此停顿。 */
  async addVehicles(vehicles: VehicleModels, prepare: (group: Group) => Promise<void>): Promise<void> {
    const group = new Group();
    group.name = 'cars';
    const fleet = new Fleet(group, vehicles, this.uniforms);
    await prepare(group);
    this.#models = vehicles.models;
    this.#fleet = fleet;
    this.scene.add(group);
  }

  /** 阴影贴图的边长。 */
  set shadowSize(size: number) {
    const { shadow } = this.#sun;
    if (shadow.mapSize.x === size) return;
    shadow.mapSize.set(size, size);
    shadow.map?.dispose();
    shadow.map = null;
  }

  wear(isNight: boolean): void {
    const palette = isNight ? NIGHT : DAY;
    this.#palette = palette;
    const [ground, materials] = [this.#ground, this.#materials];
    ground.road.material.color.set(palette.road);
    ground.road.material.roughness = isNight ? 0.56 : 0.92;
    ground.pavement.material.color.set(palette.pavement);
    ground.plot.material.color.set(palette.plot);
    ground.marking.material.color.set(palette.marking);
    materials.facade.color.set(palette.facade);
    materials.core.color.set(palette.core);
    materials.section.color.set(palette.section);
    materials.tree.color.set(palette.tree);
    materials.trunk.color.set(palette.pole);
    materials.pole.color.set(palette.pole);
    if (isNight) materials.bulb.color.setRGB(9, 6.6, 4);
    else materials.bulb.color.set('#eceef1');
    materials.buildingContact.opacity = palette.contact / CONTACT;

    const page = beforeToneMapping(palette.page);
    this.background.set(palette.page);
    this.#fog.color.copy(page);
    ground.road.plan.copy(beforeToneMapping(palette.plan.road));
    ground.marking.plan.copy(beforeToneMapping(palette.plan.marking));
    ground.pavement.plan.copy(page);
    ground.plot.plan.copy(page);
    this.#kerbs.material.color.copy(beforeToneMapping(palette.plan.kerb));

    this.#sky.color.set(palette.sky);
    this.#sky.groundColor.set(palette.earth);
    this.#sun.color.set(palette.sun);
    this.#carContact.material.opacity = isNight ? 0.8 : 0.42;
    this.uniforms.cityNight.value = Number(isNight);
    this.uniforms.headlights.value = Number(isNight);
    this.#stopGlow.visible = !isNight;
    for (const flare of this.night.flares) flare.visible = isNight;
    this.#carColors = palette.cars.map((color) => new Color(color));
    this.#chosenColor = new Color(palette.chosen);
  }

  shape({ open, sink, flat, near, far }: CityShape): void {
    const uniforms = this.uniforms;
    const model = uniforms.cityModel.value;
    const eased = open * open * (3 - 2 * open);
    const mix = (from: number, to: number): number => from + (to - from) * eased;
    const ground = uniforms.cityGround.value.set(
      mix(model.x, (DISTRICT.west + DISTRICT.east) / 2),
      mix(model.y, (DISTRICT.north + DISTRICT.south) / 2),
      mix(model.z, (DISTRICT.east - DISTRICT.west) / 2),
      mix(model.w, (DISTRICT.south - DISTRICT.north) / 2),
    );
    const corner = mix(this.#corner, 1);
    uniforms.cityCorner.value = corner;
    uniforms.citySink.value = sink;
    uniforms.cityFlat.value = flat;

    const isNight = this.#isNight;
    this.#side.mesh.visible = open < 0.999;
    if (this.#side.mesh.visible) this.#side.fit(ground, corner);
    this.#modelShadow.visible = open < 0.5;
    this.#modelShadow.material.opacity = (isNight ? 0.9 : 0.3) * Math.max(0, 1 - open * 2.4);
    this.#kerbs.visible = flat > 0.01;
    this.#kerbs.material.opacity = flat;
    this.#bulbs.mesh.visible = sink < 0.35;
    this.#buildingContact.visible = sink < 1;
    for (const mesh of this.#trees.meshes) mesh.visible = sink < 1;

    this.#fog.near = near;
    this.#fog.far = far;
    this.night.fog(near, far);
    const { skyPower, sunPower, reflections } = this.#palette;
    this.#sky.intensity = skyPower * (1 + (isNight ? 2.6 : -0.3) * flat);
    this.#sun.intensity = sunPower * (1 + (isNight ? 3.2 : -0.5) * flat);
    this.scene.environmentIntensity = reflections * (1 - 0.5 * flat);
    uniforms.cityLamps.value = isNight ? Math.max(0, 1 - sink * 1.7) : 0;
  }

  /** 画出此刻的车流；`lookAt` 决定每辆车的样子。 */
  update({ cars, signals }: TrafficView, chosen: CarView | undefined, lookAt: (car: CarView) => CarLook): void {
    const isNight = this.#isNight;
    const ground = this.uniforms.cityGround.value;
    const all = [...cars.values()];
    const visible = all
      .filter(({ x, z }) => Math.abs(x - ground.x) < ground.z + 5 && Math.abs(z - ground.y) < ground.w + 5)
      .slice(0, MAX_CARS);
    const [place, position, turn, scale] = [new Matrix4(), new Vector3(), new Quaternion(), new Vector3()];
    this.#fleet?.clear();
    this.night.clear();
    visible.forEach((car, index) => {
      position.set(car.x, 0, car.z);
      turn.setFromAxisAngle(UP, Math.atan2(-car.dz, car.dx));
      const { size, isClose } = lookAt(car);
      scale.set(this.#lengthOf(car) * size, 1, size);
      this.#carContact.setMatrixAt(index, place.compose(position, turn, scale));
      place.compose(position, turn, scale.setScalar(size));
      const color = this.#carColors[Math.floor(car.tint * this.#carColors.length)] ?? this.#chosenColor;
      this.#fleet?.add(car, place, car === chosen ? this.#chosenColor : color, isClose);
      // 车辆还在出现时，车灯没有打开。
      if (isNight && size >= 1 && Math.abs(car.x) < 140) this.#lightCar(car, all);
    });
    this.#fleet?.upload();
    this.#carContact.count = visible.length;
    this.#carContact.instanceMatrix.needsUpdate = true;
    this.#showSignals(signals);
    if (isNight) this.night.upload(signals, SIGNALS);
    this.#trail.follow(chosen);
  }

  get #isNight(): boolean {
    return this.#palette === NIGHT;
  }

  #lightCar(car: CarView, all: readonly CarView[]): void {
    const model = this.#models[car.model];
    if (!model) return;
    this.night.addCar(
      car,
      model.length,
      model.lamps,
      blockersOf(car, all, (other) => this.#lengthOf(other)),
    );
  }

  #lengthOf({ model }: CarView): number {
    return this.#models[model]?.length ?? 0;
  }

  #showSignals(signals: readonly NearSignal[]): void {
    const place = new Matrix4();
    const near = signals.slice(0, MAX_NEAR_SIGNALS);
    near.forEach(({ stop, light }, index) => {
      const color = SIGNALS[light] ?? SIGNALS[0];
      const { x, z, dx, dz } = stop;
      const [barWidth, barDepth] = dx ? [0.5, 3] : [3, 0.5];
      place.makeScale(barWidth, 0.05, barDepth).setPosition(x - dx * 0.28, 0.02, z - dz * 0.28);
      this.#stopBars.setMatrixAt(index, place);
      this.#stopBars.setColorAt(index, color);
      const [glowWidth, glowDepth] = dx ? [4.4, 5.2] : [5.2, 4.4];
      place.makeScale(glowWidth, 1, glowDepth).setPosition(x - dx * 0.6, 0.035, z - dz * 0.6);
      this.#stopGlow.setMatrixAt(index, place);
      this.#stopGlow.setColorAt(index, color);
    });
    for (const mesh of [this.#stopBars, this.#stopGlow]) {
      mesh.count = near.length;
      mesh.instanceMatrix.needsUpdate = true;
      if (mesh.instanceColor) mesh.instanceColor.needsUpdate = true;
    }
    this.#bulbs.show(signals, SIGNALS);
  }

  /** 会从地面升起的布景带有锚点，阴影须用同样的方式升起。 */
  #place(
    geometry: BufferGeometry,
    material: Material,
    { name = '', casts = true, receives = true }: { name?: string; casts?: boolean; receives?: boolean } = {},
  ): Mesh {
    const mesh = new Mesh(geometry, material);
    mesh.name = name;
    mesh.castShadow = casts;
    mesh.receiveShadow = receives;
    mesh.frustumCulled = false;
    if (geometry.hasAttribute('anchor')) mesh.customDepthMaterial = this.#growsShadow;
    this.scene.add(mesh);
    return mesh;
  }

  #addLight(): void {
    const sun = this.#sun;
    sun.position.set(-78, 82, -50);
    sun.castShadow = true;
    const { shadow } = sun;
    const reach = 112;
    shadow.camera.left = -reach;
    shadow.camera.bottom = -reach;
    shadow.camera.right = reach;
    shadow.camera.top = reach;
    shadow.camera.near = 10;
    shadow.camera.far = 320;
    shadow.bias = -0.0004;
    shadow.normalBias = 0.06;
    shadow.radius = 4;
    shadow.intensity = 0.9;
    this.scene.add(this.#sky, sun);
    this.scene.fog = this.#fog;
  }
}

function onGround(width: number, depth: number): BufferGeometry {
  return new PlaneGeometry(width, depth).rotateX(-Math.PI / 2);
}

function softSpot(): Texture {
  return drawn((context, width, height) => {
    const [x, y] = [width / 2, height / 2];
    const light = context.createRadialGradient(x, y, 0, x, y, x);
    light.addColorStop(0, 'rgb(255 255 255 / 0.75)');
    light.addColorStop(0.4, 'rgb(255 255 255 / 0.25)');
    light.addColorStop(1, 'rgb(255 255 255 / 0)');
    context.fillStyle = light;
    context.fillRect(0, 0, width, height);
  });
}

/** 车底的接触阴影，白色为不透明。 */
function carShadow(): Texture {
  return drawn((context, width, height) => {
    context.fillRect(0, 0, width, height);
    context.shadowColor = '#fff';
    context.shadowBlur = 18;
    context.shadowOffsetX = 2 * width;
    context.fillStyle = '#fff';
    context.beginPath();
    context.roundRect(width * 0.15 - 2 * width, height * 0.26, width * 0.7, height * 0.48, 12);
    context.fill();
  });
}

/** 沙盘投在页面上的影子，白色为不透明。 */
function modelShadow(halfWidth: number, halfDepth: number): Texture {
  return drawn(
    (context, width, height) => {
      context.fillRect(0, 0, width, height);
      for (const [blur, alpha, right, down] of [[34, 0.8, 10, 26], [9, 0.75, 2, 4]] as const) {
        context.shadowColor = `rgb(255 255 255 / ${alpha})`;
        context.shadowBlur = 2 * blur;
        context.shadowOffsetX = 2 * width;
        context.fillStyle = '#fff';
        context.beginPath();
        context.roundRect(
          width / 2 - 2 * halfWidth + right - 2 * width,
          height / 2 - 2 * halfDepth + down,
          4 * halfWidth,
          4 * halfDepth,
          12,
        );
        context.fill();
      }
    },
    840,
    600,
  );
}

/** 车漆与玻璃映出的环境：一间有几块灯板的摄影棚。 */
export function studio(renderer: WebGLRenderer): Texture {
  const scene = new Scene();
  const walls = new MeshBasicMaterial({ color: new Color(0.42, 0.44, 0.48), side: BackSide });
  scene.add(new Mesh(new SphereGeometry(60, 24, 16), walls));
  const panels: readonly (readonly [x: number, y: number, z: number, w: number, h: number, d: number, power: number])[] =
    [
      [0, 30, 0, 26, 0.5, 14, 9],
      [-30, 14, -12, 0.5, 10, 30, 4],
      [26, 10, 18, 0.5, 8, 22, 2.2],
      [0, -30, 0, 90, 0.5, 90, 0.25],
    ];
  for (const [x, y, z, width, height, depth, power] of panels) {
    const material = new MeshBasicMaterial({ color: new Color().setScalar(power) });
    const panel = new Mesh(new BoxGeometry(width, height, depth), material);
    panel.position.set(x, y, z);
    scene.add(panel);
  }
  const generator = new PMREMGenerator(renderer);
  const { texture } = generator.fromScene(scene, 0.035);
  generator.dispose();
  return texture;
}
