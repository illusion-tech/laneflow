/**
 * 首屏的画面：滚动推动镜头，从沙盘落到街口，再升到路网图。页面上的文字与控件由浏览器排版，
 * 玻璃、阴影与换主题的过渡由这里绘制。
 */
import { NoToneMapping, PCFShadowMap, WebGLRenderer } from 'three';
import { pacer } from '../demo/pace';
import { clamp, JourneyCamera, mix, type Pose, type Poses, smooth, stageAt, VIEW_SPOTS } from './camera';
import { City, type CityShape, studio, type TrafficView } from './city';
import { hash } from './hash';
import { type FrozenGlass, Panes } from './panes';
import { buildScenery } from './scenery';
import { Screen } from './screen';
import type { Stage } from './stage';
import { JUNCTION_X } from './layout';
import type { CarView, Traffic } from './traffic';
import { type LiveLabel, PageTurn } from './turning';
import type { VehicleModels } from './vehicle-models';

/** 画面像素占屏幕像素的比例与阴影贴图的边长。设备跟不上时逐级下降。 */
const QUALITY = [
  { share: 1, shadow: 4_096 },
  { share: 0.8, shadow: 2_048 },
  { share: 0.62, shadow: 1_024 },
  { share: 0.5, shadow: 1_024 },
  { share: 0.25, shadow: 512 },
] as const;
/** 一帧超过这个时长（秒）算慢；慢帧累计到上限就降一级。 */
const SLOW_FRAME = 0.024;
const SLOW_LIMIT = 45;
/** 降级后，一帧的平均时长至少要缩短到原来的这个比例，才算有用。 */
const HELPFUL = 0.85;
/** 车身在屏幕上超过这么多像素时使用精细模型。 */
const CLOSE_PIXELS = 90;
const CAR_LENGTH = 5;
/** 标签的高度（含引线）与宽度，单位为像素；左边缘在引线左侧这么远。 */
const TAG = { height: 104, width: 112, inset: 22 };
/**
 * 车辆到来时从路口向外依次出现：离路口每远 1 米晚 `perMetre` 秒，再加上至多 `scatter` 秒的先后不一，每辆历时
 * `growth` 秒。
 */
const ARRIVAL = { perMetre: 0.007, scatter: 0.35, growth: 0.55 } as const;
/** 全部车辆都已出现的时刻。 */
const ARRIVED = ARRIVAL.perMetre * 250 + ARRIVAL.scatter + ARRIVAL.growth;
/** 不超过这个宽度时按手机排版，与样式中的断点相同。 */
const PHONE = 760;
/** 又矮又宽的窗口按横屏排版：文字在左，画面在右。与样式中的断点相同。 */
const LOW = matchMedia('(max-height: 599.98px) and (min-width: 560px)');

/** 标签不碰到文字的范围：在 `left` 右侧，且在 `top` 以下。 */
interface Clearance {
  readonly left: number;
  readonly top: number;
}

/** 三个机位中不随窗口改变的部分。 */
const MODEL = { x: 0, y: 0, z: -3, azimuth: -24, elevation: 34, fov: 13 };
const STREET = { x: 9, y: 5, z: -4, azimuth: -37.8, elevation: 12.8, height: 46, fov: 34 };
const PLAN = { x: 0, y: 0, z: 0, azimuth: 0, elevation: 89.9, fov: 9 };

interface Drag {
  readonly x: number;
  readonly y: number;
  readonly spin: number;
}

interface Travel {
  readonly from: number;
  readonly to: number;
  readonly seconds: number;
  passed: number;
}

const NO_TRAFFIC: TrafficView = { cars: new Map(), signals: [] };

export interface ViewOptions {
  readonly isNight: boolean;
  readonly prefersStill: MediaQueryList;
}

/** 打开画布。浏览器不支持 WebGL 2 时在这里抛出错误，此时还没有开始下载演示。 */
export function openCanvas(canvas: HTMLCanvasElement): WebGLRenderer {
  const renderer = new WebGLRenderer({ canvas, antialias: false, powerPreference: 'high-performance' });
  renderer.shadowMap.enabled = true;
  renderer.shadowMap.type = PCFShadowMap;
  // 色调映射由 develop.frag.glsl 完成。
  renderer.toneMapping = NoToneMapping;
  renderer.setClearColor(0, 0);
  return renderer;
}

export class StreetView {
  readonly #stage: Stage;
  readonly #prefersStill: MediaQueryList;
  readonly #renderer: WebGLRenderer;
  readonly #screen: Screen;
  readonly #city: City;
  readonly #camera = new JourneyCamera();
  readonly #panes: Panes;
  /** 车辆与模拟下载完之前为 `undefined`，此时只有街景。 */
  #traffic: Traffic | undefined;
  /** 加载的进度，0 到 1，在车流出现之前显示。 */
  progress = 0;
  /** 这一场车流开始显示以来的时间，单位为秒。 */
  #sinceArrival = 0;
  /** 着色器已经编译好，可以绘制。 */
  #isPrepared = false;
  #width = 1;
  /** 画面的高度，以及其中露在窗口里的高度。手机浏览器的工具栏展开时，画面的底部被遮住。 */
  #height = 1;
  #shown = 1;
  #poses: Poses;
  /** 沙盘与街口两个视角中，标签可以出现的范围；下方到底部控件为止。 */
  #clear: readonly [Clearance, Clearance] = [
    { left: 0, top: 0 },
    { left: 0, top: 0 },
  ];
  #dockTop = 0;
  /** 安排版面时读数的高度；它出现之前是 0。 */
  #readoutHeight = 0;
  #quality = 0;
  #slowness = 0;
  /** 一帧的平均时长（秒）。 */
  #pace = 0;
  /** 最近一次有效降级时的级别与平均时长；不再调整后为 `undefined`。 */
  #trial: { readonly from: number; readonly pace: number } | undefined = { from: 0, pace: Infinity };
  #pixelRatio = 0;
  /** 停用时一并取消对页面的监听。 */
  readonly #listening = new AbortController();
  readonly #sizes: ResizeObserver;

  /** 平滑后的滚动量与对应的旅程阶段。 */
  #scrolled = 0;
  #at = 0;
  #travel: Travel | undefined;
  #sway = { azimuth: 0, elevation: 0 };
  #swayTarget = { azimuth: 0, elevation: 0 };
  #spin = 0;
  #drag: Drag | undefined;

  #isNight: boolean;
  #turn: PageTurn | undefined;
  /** 换语言之前的机位与玻璃，波浪结束后不再需要。 */
  #before: { readonly poses: Poses; readonly glass: FrozenGlass } | undefined;
  #shape: CityShape | undefined;
  #chosen: CarView | undefined;
  #chosenId: number | undefined;
  /** 这辆车是访客挑的，而不是自动选中的。 */
  #isPicked = false;
  #tagAlpha = 0;
  #frame = 0;
  /** 上一次画面的依据；没有变化时不重画。 */
  #drawn = '';
  #settledFrames = 0;

  /** 先建好没有车辆的街景。较重的工作分段进行，着色器在后台编译，期间页面仍可操作。 */
  static async create(stage: Stage, renderer: WebGLRenderer, options: ViewOptions): Promise<StreetView> {
    const pause = pacer();
    const city = new City(await buildScenery(pause));
    await pause();
    city.scene.environment = studio(renderer);
    await pause();
    const view = new StreetView(stage, renderer, city, options);
    try {
      await view.#prepare();
    } catch (error) {
      view.dispose();
      throw error;
    }
    return view;
  }

  private constructor(stage: Stage, renderer: WebGLRenderer, city: City, options: ViewOptions) {
    this.#stage = stage;
    this.#renderer = renderer;
    this.#city = city;
    this.#prefersStill = options.prefersStill;
    this.#isNight = options.isNight;
    this.#screen = new Screen(renderer);
    this.#panes = new Panes(stage, this.#screen);
    this.#poses = this.#layOut();
    this.#wear(this.#isNight);
    this.#scrolled = this.#readScroll();
    this.#sizes = new ResizeObserver(() => {
      if (stage.stage.clientWidth !== this.#width || stage.stage.clientHeight !== this.#height) this.#refit();
      // 读数随车流出现，在那之前量不出它的高度。
      else if (stage.plan.readout.offsetHeight !== this.#readoutHeight) this.#reveal();
    });
    this.#connect();
  }

  async #prepare(): Promise<void> {
    this.#aim();
    await this.#screen.prepare(this.#city.scene, this.#camera.camera);
    await this.#city.night.prepare(this.#renderer);
    await this.#screen.preparePasses();
    this.#isPrepared = true;
  }

  async addVehicles(models: VehicleModels): Promise<void> {
    await this.#city.addVehicles(models, async (group) => {
      for (const texture of [models.color, models.surface]) this.#renderer.initTexture(texture);
      await this.#screen.prepare(group, this.#camera.camera, this.#city.scene);
    });
  }

  /** 放入一场模拟，或换成另一场，例如改变车辆数之后。 */
  set traffic(traffic: Traffic) {
    this.#traffic = traffic;
    this.#sinceArrival = 0;
    this.#chosenId = undefined;
    this.#drawn = '';
  }

  /** 平稳地滚动到三个视角之一。 */
  go(view: number): void {
    const { journey } = this.#stage;
    const spot = VIEW_SPOTS[view] ?? 0;
    const to = journey.offsetTop + spot * (journey.offsetHeight - this.#height);
    if (this.#prefersStill.matches) {
      scrollTo({ top: to, behavior: 'instant' });
      return;
    }
    const seconds = 0.9 + 2.2 * Math.abs(spot - this.#readScroll());
    this.#travel = { from: scrollY, to, seconds, passed: 0 };
  }

  /** 换到画面中的下一辆车。 */
  chooseNext(): void {
    const inView = [...this.#cars.values()].filter((car) => this.#isInView(car, true));
    const later = inView.filter(({ id }) => id > (this.#chosenId ?? -1));
    const next = [...(later.length > 0 ? later : inView)].sort((a, b) => a.id - b.id)[0];
    if (next) this.#pickCar(next.id);
  }

  /** 不带过渡地换主题。 */
  setNight(isNight: boolean): void {
    if (this.#turn?.toDark === isNight) return;
    this.#finishTurn();
    this.#isNight = isNight;
    this.#wear(isNight);
    this.#drawn = '';
  }

  /** 让波浪从 `button` 扩散开来，经过之处换成新的主题。正在换时返回假。 */
  turnTheme(toDark: boolean, button: HTMLElement, apply: () => void): boolean {
    if (this.#turn || this.#prefersStill.matches) return false;
    this.#turn = this.#turnFrom(button, apply, toDark);
    this.#isNight = toDark;
    return true;
  }

  /** 让波浪从 `link` 扩散开来，经过之处换成另一种语言。减少动态效果时直接换。 */
  turnLanguage(link: HTMLElement, apply: () => void): void {
    this.#finishTurn();
    if (this.#prefersStill.matches) {
      apply();
      this.frame(0, 0);
      return;
    }
    this.#before = { poses: this.#poses, glass: this.#panes.freeze() };
    this.#turn = this.#turnFrom(link, apply);
  }

  /** 页面已经换了语言：文字的行数可能不同，沙盘随之移动。 */
  relabel(): void {
    this.#poses = this.#compose();
    this.#drawn = '';
    if (!this.#before) this.#panes.settle();
  }

  #turnFrom(source: HTMLElement, apply: () => void, toDark?: boolean): PageTurn {
    const { left, top, width, height } = source.getBoundingClientRect();
    const origin = this.#stage.stage.getBoundingClientRect();
    return new PageTurn(this.#stage, this.#screen, {
      x: left + width / 2 - origin.left,
      y: top + height / 2 - origin.top,
      toDark,
      stage: this.#at,
      apply,
    });
  }

  /** 画一帧。`rate` 是模拟的播放速度，暂停为 0。 */
  frame(seconds: number, rate: number): void {
    if (this.#pixelRatio !== devicePixelRatio) this.#resize();
    else if (this.#stage.interface.clientHeight !== this.#shown) this.#reveal();
    this.#traffic?.step(seconds, rate);
    const isArriving = this.#traffic !== undefined && this.#sinceArrival < ARRIVED;
    if (isArriving) this.#sinceArrival = this.#prefersStill.matches ? ARRIVED : this.#sinceArrival + seconds;
    this.#moveScroll(seconds);
    this.#aim();
    if (this.#prefersStill.matches) this.#panes.settle();
    const alphas = this.#showCopies();
    this.#chosen = this.#choose();
    this.#showLabels(seconds);
    if (this.#turn?.advance(seconds, this.#at, this.#liveLabel())) this.#finishTurn();
    const hasMoved = this.#panes.update(seconds, {
      copies: alphas,
      tag: this.#tagAlpha,
      view: this.#view,
      isNight: this.#isNight,
      wasNight: this.#wasNight,
      progress: this.#traffic ? undefined : this.progress,
    });
    // 车流出现之前，街景只随镜头变化；这时进度条在走，只重画玻璃。
    const isRunning = this.#traffic !== undefined && rate > 0;
    if (this.#turn) this.#drawTurn();
    else if (isRunning || isArriving || this.#hasChanged()) this.#draw();
    else if (hasMoved) this.#screen.redrawGlass();
    if (!this.#turn && isRunning) this.#adaptQuality(seconds);
  }

  /** 立刻按此刻的样子重画，时间不前进。 */
  redraw(): void {
    this.#drawn = '';
    this.frame(0, 0);
  }

  /** 停止绘制，把页面交还给默认的排版。 */
  dispose(): void {
    this.#finishTurn();
    this.#listening.abort();
    this.#sizes.disconnect();
    this.#panes.dispose();
    this.#renderer.dispose();
    const { copies, plan, tag, hint } = this.#stage;
    for (const element of [...copies, ...Object.values(plan), tag.root, tag.card, hint]) element.removeAttribute('style');
    copies.forEach((copy) => copy.removeAttribute('data-faded'));
    plan.readout.removeAttribute('data-compact');
  }

  get #cars(): ReadonlyMap<number, CarView> {
    return (this.#traffic ?? NO_TRAFFIC).cars;
  }

  get #isPhone(): boolean {
    return this.#width <= PHONE;
  }

  get #isLow(): boolean {
    return LOW.matches;
  }

  /** 换主题的波浪还没有经过的地方是否为夜晚。 */
  get #wasNight(): boolean {
    return this.#turn?.toDark === undefined ? this.#isNight : !this.#isNight;
  }

  /** 换语言期间，机位平稳地移到新的位置。 */
  get #currentPoses(): Poses {
    if (!this.#before || !this.#turn) return this.#poses;
    return between(this.#before.poses, this.#poses, smooth(0, 1, this.#turn.progress));
  }

  /** 当前最接近的视角。 */
  get #view(): number {
    return Math.round(this.#at);
  }

  #aim(): void {
    this.#shape = this.#camera.move(this.#currentPoses, this.#at, { ...this.#sway, spin: this.#spin });
  }

  // ---- 排版

  #resize(): void {
    this.#finishTurn();
    this.#poses = this.#layOut();
    this.#panes.settle();
    this.#drawn = '';
  }

  /** 浏览器的工具栏正在收起或展开：控件随窗口的底边移动，画面的大小不变，只重新安排机位。 */
  #reveal(): void {
    this.#finishTurn();
    this.#poses = this.#compose();
    this.#drawn = '';
  }

  /** 改变画布的大小会清空它，因此立刻重画，不露出后面的静态画面。 */
  #refit(): void {
    this.#resize();
    if (this.#isPrepared) this.frame(0, 0);
  }

  #layOut(): Poses {
    const { stage } = this.#stage;
    const [w, h] = [stage.clientWidth, stage.clientHeight];
    this.#width = w;
    this.#height = h;
    this.#pixelRatio = devicePixelRatio;
    const { share, shadow } = QUALITY[this.#quality] ?? QUALITY[0];
    const ratio = Math.max(0.5, Math.min(devicePixelRatio, 2) * share);
    this.#renderer.setPixelRatio(ratio);
    this.#renderer.setSize(w, h, false);
    this.#screen.resize(w, h, ratio);
    this.#city.shadowSize = this.#isPhone ? Math.min(shadow, 2_048) : shadow;
    return this.#compose();
  }

  /** 按窗口大小与文字的位置安排三个机位。 */
  #compose(): Poses {
    this.#shown = this.#stage.interface.clientHeight;
    this.#camera.resize(this.#width, this.#shown, this.#height);
    this.#dockTop = this.#stage.dock.offsetTop;
    const poses = this.#isLow ? this.#composeLow() : this.#composeTall();
    this.#readoutHeight = this.#stage.plan.readout.offsetHeight;
    return poses;
  }

  /** 文字在上，画面在下。 */
  #composeTall(): Poses {
    const { copies } = this.#stage;
    const [w, h, isPhone] = [this.#width, this.#shown, this.#isPhone];
    // 沙盘放在首屏文字与底部控件之间。
    const bottomOf = (element: HTMLElement): number => element.offsetTop + element.offsetHeight;
    const copyBottom = bottomOf(copies[0]);
    this.#clear = [
      { left: 0, top: Math.max(h * 0.42, copyBottom + TAG.height + 20) },
      { left: 0, top: Math.max(h * 0.5, bottomOf(copies[1]) + TAG.height) },
    ];
    const top = copyBottom + (isPhone ? 6 : -26);
    const room = this.#dockTop - 14 - top;
    const byWidth = (w * (isPhone ? 1.5 : 0.95)) / (isPhone ? 128 : 172);
    const byHeight = (room / (isPhone ? 106 : 104)) * 1.06;
    const pixelsPerMetre = Math.max(Math.min(byWidth, byHeight), 2.4);
    const model: Pose = {
      ...MODEL,
      azimuth: isPhone ? -32 : -24,
      elevation: isPhone ? 40 : 34,
      height: h / pixelsPerMetre,
      screenX: w / 2,
      screenY: top + room / 2 + 10,
    };
    if (w > h) this.#spreadMist(0.27, 0.46, 0.78);
    else this.#spreadMist(0.06, 0.46, 0.66);
    const street: Pose = {
      ...STREET,
      ...(isPhone ? { x: 1.5, azimuth: -34, elevation: 15, height: 52, fov: 46 } : {}),
      screenX: w * (isPhone ? 0.5 : 0.55),
      screenY: h * (w > h ? 0.67 : 0.63),
    };
    // 路网图中，路口落在页面栏目的分界处，文字排在它的四角。
    const gutter = isPhone ? 20 : Math.max(24, w / 2 - 640);
    const scale = isPhone ? 5.6 : Math.max(6.8, Math.min(w / 150, h / 92));
    const plan: Pose = {
      ...PLAN,
      height: h / scale,
      screenX: isPhone ? w * 0.8 : gutter + (w - 2 * gutter) * 0.69,
      screenY: h * (isPhone ? 0.56 : 0.53),
    };
    this.#placePlanCopy(plan, scale, gutter);
    return [model, street, plan];
  }

  /** 手机横放等高度不足的窗口：文字在左，画面在右。 */
  #composeLow(): Poses {
    const { copies, header, plan: { heading, text, readout } } = this.#stage;
    const [w, h] = [this.#width, this.#shown];
    const top = header.offsetHeight;
    const beside = (element: HTMLElement): Clearance => ({
      left: element.offsetLeft + element.offsetWidth + TAG.inset,
      top: top + TAG.height,
    });
    this.#clear = [beside(copies[0]), beside(copies[1])];
    const room = this.#dockTop - top;
    const pixelsPerMetre = Math.min((w * 0.52) / 172, room / 98);
    const model: Pose = {
      ...MODEL,
      height: h / pixelsPerMetre,
      screenX: w * 0.73,
      screenY: top + room / 2 + 6,
    };
    const street: Pose = { ...STREET, screenX: w * 0.72, screenY: h * 0.66 };
    this.#spreadMist(0.62, 0.46, 0.78);
    // 路网图中，路口靠近右下角，文字在它的左上方，读数在右上方。
    const gutter = copies[0].offsetLeft;
    const scale = h / 74;
    readout.removeAttribute('data-compact');
    place(readout, { left: 0, top: 0 });
    const plan: Pose = {
      ...PLAN,
      height: h / scale,
      screenX: w - gutter - Math.max(readout.offsetWidth, 180) - 14 - 7 * scale,
      screenY: h * 0.72,
    };
    const width = plan.screenX - 7 * scale - gutter - 20;
    place(heading, { left: gutter, top, width });
    place(text, { left: gutter, top: top + heading.offsetHeight + 10, width });
    place(readout, { left: plan.screenX + 7 * scale + 14, top });
    return [model, street, plan];
  }

  /** 薄雾的形状按窗口的高度给出，换算成占整个画面的比例。参数的含义见 develop.frag.glsl。 */
  #spreadMist(lift: number, low: number, high: number): void {
    const share = this.#shown / this.#height;
    const fromTop = (height: number): number => 1 - (1 - height) * share;
    this.#screen.develop.uniforms.mistShape.value.set(lift * share, fromTop(low), fromTop(high));
  }

  #placePlanCopy({ screenX, screenY }: Pose, scale: number, gutter: number): void {
    const { heading, text, readout } = this.#stage.plan;
    const west = screenX - 7 * scale;
    const east = screenX + 7 * scale;
    const north = screenY - 10.5 * scale;
    const south = screenY + 10.5 * scale;
    if (this.#isPhone) {
      const { offsetTop: top } = this.#stage.copies[0];
      place(heading, { left: gutter, top, width: west - gutter - 8 });
      const textTop = top + heading.offsetHeight + 12;
      place(text, { left: gutter, top: textTop, width: west - gutter - 12 });
      // 读数排在正文与底部控件之间；小屏手机上放不下时只留车速。
      const bottom = this.#dockTop - 12;
      readout.removeAttribute('data-compact');
      const isTight = textTop + text.offsetHeight + readout.offsetHeight > bottom;
      readout.toggleAttribute('data-compact', isTight);
      place(readout, { left: gutter, top: Math.min(south + 14, bottom - readout.offsetHeight) });
      return;
    }
    place(heading, { left: gutter, top: 90, width: west - gutter - 28, height: north - 120 });
    place(text, { left: gutter, top: south + 34, width: west - gutter - 56 });
    // 先回到左上角，量出它不受挤压时的大小。
    place(readout, { left: 0, top: 0 });
    place(readout, {
      left: Math.min(east + 34, this.#width - gutter - Math.max(readout.offsetWidth, 180)),
      top: Math.max(96, north - 34 - readout.offsetHeight),
    });
  }

  // ---- 滚动与访客的动作

  #connect(): void {
    const { stage, canvas, copies } = this.#stage;
    const { signal } = this.#listening;
    for (const type of ['wheel', 'touchstart', 'keydown'] as const) {
      addEventListener(type, () => (this.#travel = undefined), { passive: true, signal });
    }
    // 首屏的链接在离开之后只是变淡，用键盘移到它们时回到首屏。
    const returnToModel = (): void => {
      if (this.#at > 0.1) this.go(0);
    };
    copies[0].addEventListener('focusin', returnToModel, { signal });
    stage.addEventListener('pointermove', (event) => this.#follow(event), { signal });
    canvas.addEventListener('pointerdown', (event) => this.#grab(event), { signal });
    canvas.addEventListener('pointerup', (event) => this.#release(event), { signal });
    addEventListener('pointercancel', () => (this.#drag = undefined), { signal });
    this.#sizes.observe(stage);
    this.#sizes.observe(this.#stage.plan.readout);
    // 网页字体载入后，文字的高度可能改变。
    void document.fonts.ready.then(() => signal.aborted || this.#refit());
  }

  /** 镜头随鼠标轻微转动；按住时左右拖动，转动的幅度更大。 */
  #follow({ clientX, clientY, pointerType }: PointerEvent): void {
    if (pointerType === 'mouse') {
      const { left, top } = this.#stage.stage.getBoundingClientRect();
      this.#swayTarget = {
        azimuth: ((clientX - left) / this.#width - 0.5) * -0.11,
        elevation: ((clientY - top) / this.#height - 0.5) * 0.06,
      };
    }
    if (this.#drag) this.#spin = clamp(this.#drag.spin - (clientX - this.#drag.x) * 0.004, -0.8, 0.8);
  }

  #grab({ button, clientX, clientY, pointerId, pointerType }: PointerEvent): void {
    if (button !== 0) return;
    this.#drag = { x: clientX, y: clientY, spin: this.#spin };
    if (pointerType === 'mouse') this.#stage.canvas.setPointerCapture(pointerId);
  }

  /** 没有拖动的一次点击是在挑选车辆。 */
  #release({ clientX, clientY }: PointerEvent): void {
    const drag = this.#drag;
    this.#drag = undefined;
    if (!drag || Math.hypot(clientX - drag.x, clientY - drag.y) >= 6) return;
    const { left, top } = this.#stage.stage.getBoundingClientRect();
    this.#pick(clientX - left, clientY - top);
  }

  /** 选中离点击处最近的车。 */
  #pick(x: number, y: number): void {
    let nearest = this.#view === 1 ? 60 : 34;
    for (const car of this.#cars.values()) {
      const place = this.#camera.project(car);
      const distance = Math.hypot(place.x - x, place.y - y);
      if (distance >= nearest || !this.#isInView(car, true)) continue;
      nearest = distance;
      this.#pickCar(car.id);
    }
  }

  #pickCar(id: number): void {
    this.#chosenId = id;
    this.#isPicked = true;
  }

  #readScroll(): number {
    const { top, height } = this.#stage.journey.getBoundingClientRect();
    return clamp(-top / Math.max(1, height - this.#height));
  }

  #moveScroll(seconds: number): void {
    const travel = this.#travel;
    if (travel) {
      travel.passed += seconds / travel.seconds;
      const share = clamp(travel.passed);
      const eased = share < 0.5 ? 4 * share ** 3 : 1 - (2 - 2 * share) ** 3 / 2;
      scrollTo({ top: travel.from + (travel.to - travel.from) * eased, behavior: 'instant' });
      if (share >= 1) this.#travel = undefined;
    }
    const target = this.#readScroll();
    if (this.#prefersStill.matches) {
      // 减少动态效果时直接停在最近的视角，镜头不移动。
      this.#scrolled = target;
      this.#at = Math.round(stageAt(target));
      this.#sway = { azimuth: 0, elevation: 0 };
      return;
    }
    this.#scrolled = approach(this.#scrolled, target, seconds * 9);
    this.#at = stageAt(this.#scrolled);
    this.#sway = {
      azimuth: approach(this.#sway.azimuth, this.#swayTarget.azimuth, seconds * 4),
      elevation: approach(this.#sway.elevation, this.#swayTarget.elevation, seconds * 4),
    };
  }

  // ---- 文字与标签

  /** 三段文字随阶段淡入淡出，返回各自的不透明度。 */
  #showCopies(): readonly number[] {
    const at = this.#at;
    const alphas = [
      1 - smooth(0.03, 0.24, at),
      smooth(0.8, 0.97, at) * (1 - smooth(1.03, 1.2, at)),
      smooth(1.84, 1.98, at),
    ];
    this.#stage.copies.forEach((copy, index) => {
      const alpha = alphas[index] ?? 0;
      copy.style.opacity = String(alpha);
      copy.toggleAttribute('data-faded', alpha < 0.5);
      // 第三段按路网图的位置排开，不随滚动上移。
      const shift = index === 2 ? 0 : (1 - alpha) * 26 * (at < index ? 1 : -1);
      copy.style.transform = shift ? `translateY(${shift}px)` : '';
    });
    this.#stage.hint.style.opacity = String(1 - smooth(0.01, 0.08, at));
    this.#stage.views.forEach((button, index) => {
      const pressed = String(index === this.#view);
      if (button.getAttribute('aria-pressed') !== pressed) button.setAttribute('aria-pressed', pressed);
    });
    return alphas;
  }

  /** 显示读数的那辆车：访客选中的，或路口前正在行驶的一辆。 */
  #choose(): CarView | undefined {
    const cars = this.#cars;
    const current = this.#chosenId === undefined ? undefined : cars.get(this.#chosenId);
    if (current && this.#isInView(current, this.#isPicked)) return current;
    let best: CarView | undefined;
    let least = Infinity;
    for (const car of cars.values()) {
      const toJunction = -(car.x * car.dx + car.z * car.dz);
      const score = Math.abs(toJunction - 30) + hash(car.id, 5) * 8 + (car.speed < 2 ? 60 : 0);
      if (toJunction <= 4 || score >= least || !this.#isInView(car, false)) continue;
      least = score;
      best = car;
    }
    this.#chosenId = best?.id;
    this.#isPicked = false;
    return best;
  }

  /** 车辆是否在画面中，且标签不会盖住文字或控件。自动选车时，范围再收窄到画面中部。 */
  #isInView(car: CarView, isPicked: boolean): boolean {
    if (car.x < -76 || car.x > 76 || car.z < -44 || car.z > 36 || this.#sizeOf(car) < 1) return false;
    const { x, y, isAhead } = this.#camera.project(car);
    const w = this.#width;
    if (!isAhead || x < 14 || x > w - 14 || y > this.#dockTop) return false;
    if (this.#view === 2) return y > 10;
    const isModel = this.#view === 0;
    const { left, top } = this.#clear[isModel ? 0 : 1];
    if (x < left || y <= top) return false;
    if (isPicked) return true;
    return isModel ? x > 24 && x < w - 130 : x > w * (this.#isPhone ? 0.07 : 0.3) && x < w - 150;
  }

  #showLabels(seconds: number): void {
    const { tag, readout } = this.#stage;
    const car = this.#chosen;
    this.#tagAlpha = approach(this.#tagAlpha, car ? 1 - smooth(1.5, 1.8, this.#at) : 0, seconds * 10);
    tag.root.style.opacity = String(this.#tagAlpha);
    if (!car) return;
    const { x, y } = this.#camera.project(car);
    tag.root.style.transform = `translate(${x}px, ${y}px)`;
    // 靠近画面边缘时，标签沿引线向内移。
    const left = clamp(x - TAG.inset, 8, this.#width - TAG.width - 8);
    tag.card.style.left = `${left - x}px`;
    const speed = String(Math.round(car.speed * 3.6));
    // 正北为 0°，顺时针增加。
    const heading = `${Math.round((Math.atan2(car.course.dx, -car.course.dz) * 180) / Math.PI + 360) % 360}°`;
    write(tag.speed, `${speed} km/h`);
    write(tag.heading, heading);
    write(readout.speed, speed);
    write(readout.vehicle, `#${car.id}`);
    write(readout.position, `${(car.x + JUNCTION_X).toFixed(1)}, ${car.z.toFixed(1)}`);
    write(readout.heading, heading);
  }

  // ---- 绘制

  /** 暂停时，镜头、标签与窗口都没有变化就不再重画。阴影要多画几帧才会更新完。 */
  #hasChanged(): boolean {
    const { azimuth, elevation } = this.#sway;
    const numbers = [this.#at, azimuth, elevation, this.#spin, this.#tagAlpha, this.#chosenId ?? -1];
    const drawn = numbers.map((value) => value.toFixed(4)).join(' ');
    this.#settledFrames = drawn === this.#drawn ? this.#settledFrames + 1 : 0;
    this.#drawn = drawn;
    return this.#settledFrames < 4;
  }

  #draw(): void {
    this.#prepareShadows();
    this.#populate();
    if (this.#isNight) this.#city.night.draw(this.#renderer);
    this.#screen.draw(this.#city.scene, this.#camera.camera);
  }

  #drawTurn(): void {
    if (this.#before) {
      this.#drawRelaid(this.#before.glass);
      return;
    }
    this.#prepareShadows();
    const { shadowMap } = this.#renderer;
    const { autoUpdate } = shadowMap;
    this.#screen.drawTurning(this.#city.scene, this.#camera.camera, (after) => {
      const isNight = after === this.#isNight;
      this.#wear(isNight);
      this.#populate();
      if (isNight) this.#city.night.draw(this.#renderer);
      // 两种主题的阴影相同，第二遍沿用。
      shadowMap.autoUpdate = autoUpdate && !after;
    });
    shadowMap.autoUpdate = autoUpdate;
  }

  #drawRelaid(before: FrozenGlass): void {
    this.#prepareShadows();
    this.#populate();
    if (this.#isNight) this.#city.night.draw(this.#renderer);
    this.#panes.moveTag(before);
    this.#screen.drawRelaid(this.#city.scene, this.#camera.camera, before.layout);
  }

  #liveLabel(): LiveLabel {
    return this.#at > 1.82
      ? { element: this.#stage.plan.readout, alpha: 1 }
      : { element: this.#stage.tag.root, alpha: this.#tagAlpha };
  }

  #finishTurn(): void {
    const turn = this.#turn;
    if (!turn) return;
    this.#turn = undefined;
    this.#before = undefined;
    turn.finish();
    this.#wear(this.#isNight);
    this.#drawn = '';
  }

  /** 把旅程此刻的样子与车流写进街景。 */
  #populate(): void {
    if (this.#shape) this.#city.shape(this.#shape);
    this.#city.update(this.#traffic ?? NO_TRAFFIC, this.#chosen, (car) => {
      const length = this.#camera.pixelsPerMetre(car) * CAR_LENGTH * this.#screen.ratio;
      return { size: this.#sizeOf(car), isClose: length > CLOSE_PIXELS };
    });
  }

  #sizeOf({ id, x, z }: CarView): number {
    if (this.#sinceArrival >= ARRIVED) return 1;
    const delay = Math.min(Math.hypot(x, z), 250) * ARRIVAL.perMetre + hash(id, 7) * ARRIVAL.scatter;
    const share = clamp((this.#sinceArrival - delay) / ARRIVAL.growth) - 1;
    // 略微超过原来的大小再回来。
    return 1 + share ** 3 * 2.2 + share ** 2 * 1.2;
  }

  #wear(isNight: boolean): void {
    this.#city.wear(isNight);
    this.#screen.develop.uniforms.page.value.copy(this.#city.background);
    this.#screen.develop.uniforms.bloom.value = Number(isNight);
    if (!this.#turn) this.#screen.glass.uniforms.nights.value.setScalar(Number(isNight));
  }

  /** 设备较慢时每三帧更新一次阴影。 */
  #prepareShadows(): void {
    const { shadowMap } = this.#renderer;
    this.#frame += 1;
    shadowMap.autoUpdate = this.#quality < 2;
    shadowMap.needsUpdate = this.#frame % 3 === 0;
    const mist = smooth(0.55, 0.95, this.#at) * (1 - smooth(1.05, 1.4, this.#at));
    this.#screen.develop.uniforms.mist.value = mist;
  }

  /**
   * 一直跟不上时降低画面的精细程度。慢也可能与画面无关，例如省电模式把刷新率限制为 30 帧：
   * 连降两级仍不见快，就恢复原来的级别，不再调整。
   */
  #adaptQuality(seconds: number): void {
    if (!this.#trial) return;
    this.#pace = this.#pace > 0 ? this.#pace + (seconds - this.#pace) * 0.2 : seconds;
    const isSlow = seconds > SLOW_FRAME;
    // 特别慢的帧更快促成降级。
    this.#slowness = isSlow ? this.#slowness + (seconds < 0.1 ? 1 : 15) : Math.max(0, this.#slowness - 0.5);
    if (this.#slowness <= SLOW_LIMIT) return;
    this.#slowness = 0;
    if (this.#pace < this.#trial.pace * HELPFUL) this.#trial = { from: this.#quality, pace: this.#pace };
    if (this.#quality - this.#trial.from >= 2) {
      this.#quality = this.#trial.from;
      this.#trial = undefined;
    } else if (this.#quality < QUALITY.length - 1) {
      this.#quality += 1;
    } else {
      this.#trial = undefined;
      return;
    }
    this.#pace = 0;
    this.#refit();
  }
}

/** 两组机位之间的过渡。 */
function between([a, b, c]: Poses, [x, y, z]: Poses, share: number): Poses {
  const pose = (from: Pose, to: Pose): Pose => {
    const keys = Object.keys(to) as (keyof Pose)[];
    return Object.fromEntries(keys.map((key) => [key, mix(from[key], to[key], share)])) as unknown as Pose;
  };
  return [pose(a, x), pose(b, y), pose(c, z)];
}

/** 以指数方式接近目标；`amount` 越大越快。足够近时直接到达，画面才能停下来。 */
function approach(value: number, target: number, amount: number): number {
  const next = value + (target - value) * (1 - Math.exp(-amount));
  return Math.abs(target - next) < 1e-5 ? target : next;
}

function place(
  element: HTMLElement,
  { left, top, width, height }: { left: number; top: number; width?: number; height?: number },
): void {
  const { style } = element;
  style.left = `${left}px`;
  style.top = `${top}px`;
  style.width = width === undefined ? '' : `${width}px`;
  style.height = height === undefined ? '' : `${height}px`;
}

/** 文字没有变化时不写入，避免无谓的重排。 */
function write(element: HTMLElement, text: string): void {
  if (element.textContent !== text) element.textContent = text;
}
