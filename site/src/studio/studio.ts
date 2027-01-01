/**
 * 摄影棚：从首页的街景切下一小块，按 shots.ts 中的机位拍成透明底的插图。页面上每张图一个按钮，点按后存成 PNG。
 */
import { DirectionalLight, HemisphereLight, NoToneMapping, PCFShadowMap, WebGLRenderer } from 'three';
import { pacer } from '../demo/pace';
import { carsAt, Run, STRIDE } from '../demo/run';
import { type Point, Simulation } from '../demo/simulation';
import { JourneyCamera, type Pose } from '../street/camera';
import { City, studio as lights } from '../street/city';
import type { Area } from '../street/geometry';
import { hash } from '../street/hash';
import { JUNCTION_X } from '../street/layout';
import { buildScenery } from '../street/scenery';
import { Screen } from '../street/screen';
import { type CarView, type NearSignal, Traffic } from '../street/traffic';
import { loadVehicleModels } from '../street/vehicle-models';
import { PLACED, PROPS } from './props';
import { type Placed, type Shot, SHOTS } from './shots';

/** 车辆的历史位置，以拍摄前的保存次数计，用来推算车身的朝向。 */
const PAST = 40;
/** 不透明度（0 到 255）高于它的是实物，不是影子。 */
const SOLID = 150;
/** 单步慢放所用的车流：车辆数、种子、起点、每次相隔的步数与次数。 */
const STEPS = [150, 1, 3_760, 24, 7] as const;
const models = loadVehicleModels(() => undefined);
const canvas = document.createElement('canvas');
const renderer = new WebGLRenderer({ canvas, alpha: true, antialias: false, preserveDrawingBuffer: true });
renderer.shadowMap.enabled = true;
renderer.shadowMap.type = PCFShadowMap;
renderer.toneMapping = NoToneMapping;
renderer.setClearColor(0, 0);
const environment = lights(renderer);

const screen = new Screen(renderer);
// 透明底：不铺页面的底色，保留画面自己的不透明度；光晕超出沙盘的部分按亮度计入。
screen.develop.fragmentShader = screen.develop.fragmentShader
  .replace(/color = max\(color, 0\.0\) \+ page[^;]*;/, 'color = max(color, 0.0);')
  .replace(/gl_FragColor = vec4\(mix\(color, page[\s\S]*?1\.0\);/, 'gl_FragColor = vec4(color, clamp(scene.a, 0.0, 1.0));');
screen.glass.fragmentShader = `
uniform sampler2D street;
varying vec2 at;
void main() {
  vec4 color = texture2D(street, at);
  float alpha = max(color.a, max(color.r, max(color.g, color.b)));
  gl_FragColor = vec4(alpha > 0.0 ? color.rgb / alpha : vec3(0.0), alpha);
  #include <colorspace_fragment>
  gl_FragColor.rgb *= alpha;
}`;

/** 演示中各车型的长度，以及车道与停止线，换算到以路口为原点的坐标。 */
const network = Simulation.create(50, 1).then((simulation) => {
  const { lanes, models, stopLines } = simulation.scene;
  simulation.dispose();
  return {
    lengths: models.map(({ length }) => length),
    lanes: lanes.map((lane) => lane.map(({ x, z }) => ({ x: x - JUNCTION_X, z }))),
    stops: stopLines.map((stop) => ({ ...stop, x: stop.x - JUNCTION_X })),
  };
});

const cities = new Map<string, Promise<City>>();

/** 切出一块街景。 */
async function cityOf(cut: Area, corner: number): Promise<City> {
  const city = new City(await buildScenery(pacer()), cut, corner);
  city.scene.environment = environment;
  await city.addVehicles(await models, async () => undefined);
  return city;
}

async function trafficOf({ vehicles, seed, tick }: NonNullable<Shot['traffic']>): Promise<Traffic> {
  const simulation = await Simulation.create(vehicles, seed);
  simulation.advance(tick - PAST * 2);
  const past = Array.from({ length: PAST }, () => {
    simulation.advance(2);
    return simulation.frame();
  });
  return new Traffic(simulation, past, (await models).models.map(({ axles }) => axles));
}

function placed({ x, z, turn = 0, model = 0, tint = 0, steer = 0 }: Placed, index: number): CarView {
  const angle = (turn * Math.PI) / 180;
  const course = { dx: Math.cos(angle), dz: Math.sin(angle) };
  return { id: PLACED + index, model, tint, x, z, ...course, course, speed: 0, brake: 0, rolled: hash(index, 3), steer };
}

async function shoot(shot: Shot, night: boolean): Promise<void> {
  const { cut, corner, size, ratio, hide } = shot;
  const cast = (night ? shot.nightCars : undefined) ?? shot.cars ?? [];
  // 灯都关着时，夜里的天光要加得更亮才看得清。
  const sky = night ? (shot.nightSky ?? (shot.lamps === 0 ? 3.4 : 1.35)) : 1;
  const key = JSON.stringify([cut, corner]);
  let pending = cities.get(key);
  if (!pending) cities.set(key, (pending = cityOf(cut, corner)));
  const city = await pending;
  const [w, h] = size;
  renderer.setPixelRatio(ratio);
  renderer.setSize(w, h, false);
  screen.resize(w, h, ratio);
  city.shadowSize = 4_096;
  city.wear(night);
  screen.develop.uniforms.bloom.value = Number(night);

  const camera = new JourneyCamera();
  camera.resize(w, h, h);
  const pose: Pose = {
    x: 0, y: 0, z: 0, azimuth: -32, elevation: 34, height: 60, fov: 12, screenX: w / 2, screenY: h / 2, ...shot.camera,
  };
  const shape = camera.move([pose, pose, pose], shot.stage ?? 0, { azimuth: 0, elevation: 0, spin: 0 });
  city.shape({ ...shape, flat: shot.flat ?? shape.flat, sink: shot.sink ?? shape.sink });
  if (shot.lamps !== undefined) city.uniforms.cityLamps.value = shot.lamps;
  for (const light of city.scene.children) {
    if (light instanceof HemisphereLight || light instanceof DirectionalLight) light.intensity *= sky;
    // 夜空的蓝色加亮之后太浓，换成灰色。
    if (light instanceof HemisphereLight && sky > 2) light.color.set('#a6a9b0');
  }

  const cars = new Map<number, CarView>();
  const parked = new Set<CarView>();
  let signals: readonly NearSignal[] = [];
  let chosen: CarView | undefined;
  if (shot.traffic) {
    const traffic = await trafficOf(shot.traffic);
    for (const [id, car] of traffic.cars) cars.set(id, car);
    ({ signals } = traffic);
    traffic.dispose();
  }
  cast.forEach((spot, index) => {
    const car = placed(spot, index);
    cars.set(car.id, car);
    if (spot.chosen) chosen = car;
    if (spot.parked) parked.add(car);
  });

  const around = { city, night, cut, corner, cars: [...cars.values()], ...(await network) };
  const props = (shot.props ?? []).map(({ name, y = 0 }) => {
    const prop = PROPS[name]?.(around);
    if (!prop) throw new Error(`没有道具 ${name}`);
    prop.position.y = y;
    return prop;
  });
  if (props.length) city.scene.add(...props);
  for (const mesh of city.scene.children) if (hide.includes(mesh.name)) mesh.visible = false;
  if (parked.size) city.uniforms.headlights.value = 0;
  signals = signals.filter(({ stop: { x, z } }) => x > cut.west && x < cut.east && z > cut.north && z < cut.south);
  // 还没有长到原来大小的车不开灯。
  city.update({ cars, signals }, chosen, (car) => ({ size: parked.has(car) ? 0.999 : 1, isClose: true }));
  for (const mesh of city.scene.children) if (hide.includes(mesh.name)) mesh.visible = false;
  city.night.shops.visible = !hide.includes('facade');
  if (night) city.night.draw(renderer);
  // 阴影要先画一遍。
  screen.draw(city.scene, camera.camera);
  screen.draw(city.scene, camera.camera);
  for (const mesh of city.scene.children) mesh.visible = true;
  city.wear(night);
  city.scene.remove(...props);
}

/** 按名称拍一张，缩小到最终的大小。`-light` 与 `-dark` 结尾表示主题。 */
async function picture(name: string): Promise<Blob> {
  const [, key = '', theme] = /^(.*)-(light|dark)$/.exec(name) ?? [];
  const shot = SHOTS[key];
  if (!shot) throw new Error(`没有插图 ${name}`);
  await shoot(shot, theme === 'dark');
  const { width, fade } = shot;
  const print = new OffscreenCanvas(width, Math.round((width * canvas.height) / canvas.width));
  const context = print.getContext('2d');
  if (!context) throw new Error('浏览器没有提供二维画布');
  context.imageSmoothingQuality = 'high';
  context.drawImage(canvas, 0, 0, print.width, print.height);
  if (fade) fadeShadows(context, fade);
  return print.convertToBlob({ type: 'image/png' });
}

/** 半透明的影子在图片的边缘淡出。实物不受影响。 */
function fadeShadows(context: OffscreenCanvasRenderingContext2D, reach: number): void {
  const { width, height } = context.canvas;
  const image = context.getImageData(0, 0, width, height);
  const share = (at: number, length: number): number => Math.min(1, at / reach, (length - 1 - at) / reach);
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      const index = (y * width + x) * 4 + 3;
      const alpha = image.data[index] ?? 0;
      if (alpha <= SOLID) image.data[index] = alpha * share(x, width) * share(y, height);
    }
  }
  context.putImageData(image, 0, 0);
}

/** 架构页单步慢放所用的车流：从 `tick` 起每隔 `every` 步取一次状态，共 `count` 次。存为 assets/board/steps.json。 */
async function steps(vehicles: number, seed: number, tick: number, every: number, count: number): Promise<Blob> {
  const run = await Run.create(vehicles, seed, []);
  while (run.reached < tick / STRIDE) run.advance(run.reached > tick / STRIDE - 60);
  const { scene } = run.simulation;
  const near = ({ x, z }: Point): boolean => Math.abs(x) < 84 && z > -52 && z < 44;
  const round = (value: number): number => Math.round(value * 100) / 100;
  const stops = scene.stopLines.map((stop, index) => ({ ...stop, x: stop.x - JUNCTION_X, index })).filter(near);
  const states = [];
  for (let state = 0; state < count; state += 1) {
    const cars = [...carsAt(run, run.samples.length - 1).values()].filter(near);
    states.push({
      lights: stops.map(({ index }) => run.samples.at(-1)?.signals[index] ?? 0),
      cars: cars.map(({ id, model, x, z, dx, dz }) => [id, model, round(x), round(z), round(dx), round(dz)]),
    });
    for (let step = 0; step < every; step += STRIDE) run.advance();
  }
  run.dispose();
  const recording = JSON.stringify({
    lengths: scene.models.map(({ length }) => round(length)),
    stops: stops.map(({ x, z, dx, dz }) => [round(x), round(z), round(dx), round(dz)]),
    states,
  });
  return new Blob([`${recording}\n`], { type: 'application/json' });
}

// ---- 页面：每个文件一个按钮

const files: Readonly<Record<string, () => Promise<Blob>>> = {
  ...Object.fromEntries(
    Object.keys(SHOTS).flatMap((key) =>
      ['light', 'dark'].map((theme) => [`${key}-${theme}.png`, () => picture(`${key}-${theme}`)] as const),
    ),
  ),
  'steps.json': () => steps(...STEPS),
};
for (const [name, make] of Object.entries(files)) {
  const button = document.createElement('button');
  button.textContent = name;
  button.addEventListener('click', () => {
    button.disabled = true;
    void make()
      .then((blob) => {
        const link = document.createElement('a');
        link.href = URL.createObjectURL(blob);
        link.download = name;
        link.click();
        URL.revokeObjectURL(link.href);
      })
      .finally(() => (button.disabled = false));
  });
  document.body.append(button);
}
