/** 首屏街景的绘制：一块画布、一个镜头。只读取位姿与灯色，不推算车辆位置。 */
import { createBuildings, createMarkings, createTrees, JUNCTIONS, type Building, type Marking } from './scenery';
import { RED, YELLOW, type Car, type Point, type Scene } from './simulation';

const TILT = (20 * Math.PI) / 180;
const COS = Math.cos(TILT);
const SIN = Math.sin(TILT);
/** 俯视角造成的纵向压缩，以及高度方向的比例。 */
const FORESHORTEN = 0.6;
const LIFT = 0.8;
const CAR_WIDTH = 1.8;
const MAX_PIXEL_RATIO = 2;
/** 镜头可以移动到的范围（米）。 */
const REACH = { x: 380, z: 120 };
/** 点击处与车身中心相距不超过这么多像素时算点中。 */
const PICK_RADIUS = 34;

const HOME: Point = JUNCTIONS[1] ?? { x: 0, z: 0 };

const PALETTES = {
  light: {
    kerb: '#8fbfb7',
    road: '#4d566a',
    marking: '#eef2f4',
    roof: '#f4f8f7',
    sunnyWall: '#c4dedb',
    shadyWall: '#9ccac3',
    window: '#7fb5ad',
    crown: '#0f8b7d',
    crownTop: '#2aa596',
  },
  dark: {
    kerb: '#17544c',
    road: '#262e3b',
    marking: '#93a0b0',
    roof: '#1f6259',
    sunnyWall: '#164c45',
    shadyWall: '#103f39',
    window: '#f3cf6b',
    crown: '#0b4a42',
    crownTop: '#0e5a50',
  },
} as const;

/** 车身的顶面、亮侧与暗侧。 */
const PAINTS = [
  ['#f7f9fa', '#c9d2d8', '#aab6bf'],
  ['#3b82e0', '#2a62b0', '#1f4e91'],
  ['#f4c23d', '#c99a1f', '#a87f14'],
  ['#f7f9fa', '#c9d2d8', '#aab6bf'],
  ['#e4572e', '#b53f1d', '#933115'],
  ['#262f3d', '#1a212c', '#121820'],
] as const;

export interface CarView {
  readonly car: Car;
  readonly braking: boolean;
}

export interface StreetView {
  readonly cars: readonly CarView[];
  readonly signals: readonly number[];
  readonly followed: number | undefined;
}

type Pixel = readonly [number, number];

export class Street {
  readonly #canvas: HTMLCanvasElement;
  readonly #context: CanvasRenderingContext2D;
  readonly #scene: Scene;
  readonly #markings: readonly Marking[];
  readonly #buildings: readonly Building[];
  readonly #trees: readonly Point[];
  #camera: Point = HOME;
  #width = 0;
  #height = 0;
  #ratio = 1;
  #scale = 8;
  #originX = 0;
  #originY = 0;
  #wide = true;

  constructor(canvas: HTMLCanvasElement, scene: Scene) {
    const context = canvas.getContext('2d');
    if (!context) throw new Error('浏览器没有提供二维画布');
    this.#canvas = canvas;
    this.#context = context;
    this.#scene = scene;
    this.#markings = createMarkings(scene.lanes, scene.laneWidth);
    // 远处先画，近处后画。
    this.#buildings = createBuildings().sort((a, b) => depth(a) - depth(b));
    this.#trees = createTrees().sort((a, b) => depth(a) - depth(b));
    this.resize();
  }

  get atHome(): boolean {
    return Math.hypot(this.#camera.x - HOME.x, this.#camera.z - HOME.z) < 10;
  }

  goHome(): void {
    this.#camera = HOME;
  }

  /** 按屏幕像素拖动画面。 */
  pan(right: number, down: number): void {
    const x = right / this.#scale;
    const z = down / this.#scale / FORESHORTEN;
    this.lookAt({ x: this.#camera.x - (x * COS - z * SIN), z: this.#camera.z - (x * SIN + z * COS) });
  }

  lookAt(point: Point): void {
    this.#camera = {
      x: Math.max(-REACH.x, Math.min(REACH.x, point.x)),
      z: Math.max(-REACH.z, Math.min(REACH.z, point.z)),
    };
  }

  /** 每帧向目标靠近一部分。 */
  approach(point: Point): void {
    this.lookAt({
      x: this.#camera.x + (point.x - this.#camera.x) * 0.12,
      z: this.#camera.z + (point.z - this.#camera.z) * 0.12,
    });
  }

  distanceTo(point: Point): number {
    return Math.hypot(point.x - this.#camera.x, point.z - this.#camera.z);
  }

  resize(): void {
    const { width, height } = this.#canvas.getBoundingClientRect();
    this.#ratio = Math.min(devicePixelRatio || 1, MAX_PIXEL_RATIO);
    this.#width = width;
    this.#height = height;
    this.#canvas.width = Math.round(width * this.#ratio);
    this.#canvas.height = Math.round(height * this.#ratio);
    // 宽屏时文字叠在左侧，路口画在右侧偏下；窄屏时画布单独一块。
    this.#wide = width > 760;
    this.#scale = this.#wide ? Math.max(6.6, Math.min(9.5, width / 150)) : 5.2;
    this.#originX = width * (this.#wide ? 0.7 : 0.6);
    this.#originY = height * (this.#wide ? 0.66 : 0.52);
  }

  /** 距离画布内一点最近的车辆编号。 */
  pick(x: number, y: number, cars: readonly CarView[]): number | undefined {
    let nearest = PICK_RADIUS;
    let id: number | undefined;
    for (const { car } of cars) {
      const [carX, carY] = this.#project(this.#along(car, this.#scene.vehicleLength / 2), 0.8);
      const distance = Math.hypot(carX - x, carY - y);
      if (distance < nearest) {
        nearest = distance;
        id = car.id;
      }
    }
    return id;
  }

  draw(view: StreetView): void {
    if (this.#width === 0) return;
    const palette = PALETTES[matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'];
    this.#useScreen();
    this.#context.clearRect(0, 0, this.#width, this.#height);
    this.#useGround();
    this.#drawRoads(palette);
    this.#drawSignals(view.signals);
    this.#useScreen();
    for (const tree of this.#trees) this.#drawTree(tree, palette);
    for (const building of this.#buildings) this.#drawBuilding(building, palette);
    const cars = [...view.cars].sort((a, b) => depth(a.car) - depth(b.car));
    for (const { car, braking } of cars) this.#drawCar(car, braking);
    const followed = cars.find(({ car }) => car.id === view.followed);
    if (followed) this.#drawSpeed(followed.car);
  }

  #project(point: Point, height = 0): Pixel {
    const x = point.x - this.#camera.x;
    const z = point.z - this.#camera.z;
    return [
      this.#originX + (x * COS + z * SIN) * this.#scale,
      this.#originY + (z * COS - x * SIN) * this.#scale * FORESHORTEN - height * this.#scale * LIFT,
    ];
  }

  #useScreen(): void {
    this.#context.setTransform(this.#ratio, 0, 0, this.#ratio, 0, 0);
  }

  /** 让画布直接以米为单位绘制地面。 */
  #useGround(): void {
    const scale = this.#ratio * this.#scale;
    const [x, y] = this.#project({ x: 0, z: 0 });
    this.#context.setTransform(
      scale * COS,
      -scale * SIN * FORESHORTEN,
      scale * SIN,
      scale * COS * FORESHORTEN,
      x * this.#ratio,
      y * this.#ratio,
    );
  }

  #drawRoads(palette: (typeof PALETTES)[keyof typeof PALETTES]): void {
    const context = this.#context;
    context.lineCap = 'butt';
    context.lineJoin = 'round';
    for (const [colour, width] of [
      [palette.kerb, this.#scene.laneWidth + 5],
      [palette.road, this.#scene.laneWidth + 0.2],
    ] as const) {
      context.strokeStyle = colour;
      context.lineWidth = width;
      context.beginPath();
      for (const lane of this.#scene.lanes) {
        lane.forEach((point, index) =>
          index === 0 ? context.moveTo(point.x, point.z) : context.lineTo(point.x, point.z),
        );
      }
      context.stroke();
    }
    context.fillStyle = palette.road;
    for (const { x, z } of JUNCTIONS) context.fillRect(x - 8, z - 9, 16, 18);

    context.lineWidth = 0.16;
    for (const { from, to, kind } of this.#markings) {
      context.strokeStyle = kind === 'lane' ? palette.marking : '#f4c23d';
      context.setLineDash(kind === 'lane' ? [3, 5] : []);
      const length = Math.hypot(to.x - from.x, to.z - from.z);
      const [nx, nz] = [-(to.z - from.z) / length, (to.x - from.x) / length];
      context.beginPath();
      for (const offset of kind === 'lane' ? [0] : [-0.18, 0.18]) {
        context.moveTo(from.x + nx * offset, from.z + nz * offset);
        context.lineTo(to.x + nx * offset, to.z + nz * offset);
      }
      context.stroke();
    }
    context.setLineDash([]);
  }

  #drawSignals(signals: readonly number[]): void {
    const context = this.#context;
    const half = this.#scene.laneWidth / 2 - 0.15;
    context.lineWidth = 0.8;
    this.#scene.stopLines.forEach(({ x, z, dx, dz }, index) => {
      const signal = signals[index];
      context.strokeStyle = signal === RED ? '#ff5646' : signal === YELLOW ? '#ffc53d' : '#3fe08f';
      context.beginPath();
      context.moveTo(x - dz * half, z + dx * half);
      context.lineTo(x + dz * half, z - dx * half);
      context.stroke();
    });
  }

  #drawTree(tree: Point, palette: (typeof PALETTES)[keyof typeof PALETTES]): void {
    // 宽屏时标题叠在路口左后方，那里不画树。
    if (this.#wide && tree.x > 60 && tree.x < 180 && tree.z < -24) return;
    const [x, y] = this.#project(tree);
    if (!this.#visible(x, y, 40)) return;
    const size = this.#scale;
    this.#ellipse(x + size * 0.8, y, size * 2, size * 1.1, '#0003');
    this.#ellipse(x, y - size * 2, size * 2, size * 2, palette.crown);
    this.#ellipse(x - size * 0.5, y - size * 2.6, size * 1.2, size * 1.2, palette.crownTop);
  }

  #drawBuilding(building: Building, palette: (typeof PALETTES)[keyof typeof PALETTES]): void {
    const { x, z, width, depth: length, height } = building;
    if (!this.#visible(...this.#project({ x: x + width / 2, z: z + length / 2 }), 260)) return;
    const front = z + length;
    this.#fill(
      [
        this.#project({ x, z: front }),
        this.#project({ x: x + width, z: front }),
        this.#project({ x: x + width + height * 0.35, z: front + 2 }),
        this.#project({ x: x + height * 0.35, z: front + 2 }),
      ],
      '#0002',
    );
    this.#box(
      [
        { x, z },
        { x: x + width, z },
        { x: x + width, z: front },
        { x, z: front },
      ],
      [0, height],
      [palette.roof, palette.sunnyWall, palette.shadyWall],
    );
    const context = this.#context;
    context.strokeStyle = palette.window;
    context.lineWidth = Math.max(1, this.#scale * 0.18);
    context.beginPath();
    for (let level = 2.6; level < height - 1; level += 3.2) {
      context.moveTo(...this.#project({ x: x + 1.2, z: front }, level));
      context.lineTo(...this.#project({ x: x + width - 1.2, z: front }, level));
    }
    context.stroke();
  }

  #drawCar(car: Car, braking: boolean): void {
    const [x, y] = this.#project(car);
    if (!this.#visible(x, y, 60)) return;
    const length = this.#scene.vehicleLength;
    const half = CAR_WIDTH / 2;
    const [top, sunny, shady] = PAINTS[car.id % PAINTS.length] ?? PAINTS[0];
    const shadow = this.#footprint(car, -0.1, length + 0.1, half + 0.25);
    this.#fill(
      shadow.map((corner) => this.#project({ x: corner.x + 0.4, z: corner.z + 0.3 })),
      '#0004',
    );
    this.#box(this.#footprint(car, 0, length, half), [0.25, 1], [top, sunny, shady]);
    this.#box(this.#footprint(car, 1.35, length - 0.5, half - 0.18), [1, 1.55], [top, '#24303d', '#18212c']);
    if (!braking) return;
    const rear = this.#along(car, length);
    const context = this.#context;
    context.strokeStyle = '#ff4a3a';
    context.lineWidth = this.#scale * 0.3;
    context.beginPath();
    context.moveTo(...this.#project({ x: rear.x + car.dz * half, z: rear.z - car.dx * half }, 0.75));
    context.lineTo(...this.#project({ x: rear.x - car.dz * half, z: rear.z + car.dx * half }, 0.75));
    context.stroke();
  }

  #drawSpeed(car: Car): void {
    const context = this.#context;
    const [x, y] = this.#project(this.#along(car, this.#scene.vehicleLength / 2), 3.4);
    const text = `${Math.round(car.speed * 3.6)} km/h`;
    context.font = '600 16px system-ui, sans-serif';
    const width = context.measureText(text).width + 20;
    context.fillStyle = '#ffffff';
    context.beginPath();
    context.roundRect(x - width / 2, y - 30, width, 28, 5);
    context.fill();
    context.fillStyle = '#17212b';
    context.textBaseline = 'middle';
    context.fillText(text, x - width / 2 + 10, y - 15);
  }

  /** 从前杠中心沿车身向后若干米的点。 */
  #along(car: Car, distance: number): Point {
    return { x: car.x - car.dx * distance, z: car.z - car.dz * distance };
  }

  #footprint(car: Car, front: number, back: number, half: number): Point[] {
    const corner = (distance: number, side: number): Point => {
      const { x, z } = this.#along(car, distance);
      return { x: x - car.dz * side, z: z + car.dx * side };
    };
    return [corner(front, half), corner(front, -half), corner(back, -half), corner(back, half)];
  }

  /** 画一个直立的盒子：只画朝向镜头的侧面，再画顶面。 */
  #box(
    base: readonly Point[],
    [bottom, top]: readonly [number, number],
    [roof, sunny, shady]: readonly [string, string, string],
  ): void {
    const centreX = base.reduce((sum, { x }) => sum + x, 0) / base.length;
    const centreZ = base.reduce((sum, { z }) => sum + z, 0) / base.length;
    base.forEach((from, index) => {
      const to = base[(index + 1) % base.length] ?? from;
      const outX = (from.x + to.x) / 2 - centreX;
      const outZ = (from.z + to.z) / 2 - centreZ;
      if (outZ * COS - outX * SIN <= 0) return;
      this.#fill(
        [
          this.#project(from, bottom),
          this.#project(to, bottom),
          this.#project(to, top),
          this.#project(from, top),
        ],
        outX * COS + outZ * SIN > 0 ? shady : sunny,
      );
    });
    this.#fill(
      base.map((point) => this.#project(point, top)),
      roof,
    );
  }

  #fill(points: readonly Pixel[], colour: string): void {
    const context = this.#context;
    context.fillStyle = colour;
    context.beginPath();
    points.forEach((point, index) => (index === 0 ? context.moveTo(...point) : context.lineTo(...point)));
    context.closePath();
    context.fill();
  }

  #ellipse(x: number, y: number, radiusX: number, radiusY: number, colour: string): void {
    const context = this.#context;
    context.fillStyle = colour;
    context.beginPath();
    context.ellipse(x, y, radiusX, radiusY, 0, 0, Math.PI * 2);
    context.fill();
  }

  #visible(x: number, y: number, margin: number): boolean {
    return x > -margin && x < this.#width + margin && y > -margin && y < this.#height + margin;
  }
}

/** 数值越大离镜头越近。 */
function depth({ x, z }: Point): number {
  return z * COS - x * SIN;
}
