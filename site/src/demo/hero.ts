/** 首屏的实时模拟：装载、控件与播放（docs/design/website.md §5.3）。画面由 street/view.ts 绘制。 */
import { findStage, type Stage } from '../street/stage';
import type { Traffic } from '../street/traffic';
import type { StreetView } from '../street/view';
import { onPaint } from '../optics/paint';
import { onLanguageChange, setLanguageTransition } from '../scripts/language';
import { isDark, onThemeChange, setThemeTransition } from '../scripts/theme';
import { FrameClock } from './clock';
import { pacer } from './pace';
import { element, onVisibility, prefersStill } from './page';
import { type Frame, Simulation } from './simulation';
import { strings } from './strings';

/** 开始显示之前先推进这么多步，让画面里已经有车流。分段进行，期间页面仍可操作。 */
const WARM_UP_TICKS = 1_600;
/** 其中最后这么多步每批之后记录一帧，正在转弯的车由此得到车身的朝向。 */
const RECORDED_TICKS = 400;
const BATCH = 5;
/** 下载在整个进度中占的比例，其余是开始显示之前的推进。 */
const DOWNLOAD_SHARE = 0.9;
const SEED = 12;
const FAST = 4;
/** 每隔这么多步更新一次页面上记录的步数，供自动核对读取。 */
const MARK_TICKS = 25;

/** 依次为：街景已经出现、车流开始行驶、无法运行。 */
type State = 'open' | 'live' | 'failed';

interface Loaded {
  readonly simulation: Simulation;
  readonly past: readonly Frame[];
}

export class Hero {
  readonly #root: HTMLElement;
  readonly #stage: Stage;
  readonly #status: HTMLElement;
  readonly #play: HTMLButtonElement;
  readonly #rate: HTMLButtonElement;
  readonly #count: HTMLElement;
  readonly #progress: HTMLElement;
  readonly #percent: HTMLElement;
  /** 只在访客看得见时走动。 */
  readonly #clock = new FrameClock((elapsed) => this.#frame(elapsed));
  #view: StreetView | undefined;
  #traffic: Traffic | undefined;
  #isPlaying = !prefersStill.matches;
  #isFast = false;
  #isVisible = false;
  #markedTick = -MARK_TICKS;
  /** 两个文件各自收到的字节数，以及整个加载的进度，0 到 1。 */
  readonly #received = { vehicles: 0, simulation: 0 };
  #loaded = 0;
  /** 街景出现之前，访客选了这个视角。 */
  #wanted: number | undefined;
  /** 每次重新装载加一，过时的装载据此放弃。 */
  #generation = 0;

  constructor(root: HTMLElement) {
    this.#root = root;
    this.#stage = findStage(root);
    this.#status = element(root, '[data-part="status"]', HTMLElement);
    this.#play = element(root, '[data-part="play"]', HTMLButtonElement);
    this.#rate = element(root, '[data-part="rate"]', HTMLButtonElement);
    this.#count = element(root, '[data-part="count"]', HTMLElement);
    this.#progress = element(root, '[data-part="progress"]', HTMLElement);
    this.#percent = element(root, '[data-part="percent"]', HTMLElement);
  }

  /** 先显示没有车辆的街景，此时已可浏览三个视角；车辆与模拟下载完后，车流再出现。 */
  async start(): Promise<void> {
    this.#say();
    this.#setPlaying(this.#isPlaying);
    onLanguageChange(() => {
      this.#say();
      this.#namePlay();
      this.#view?.relabel();
    });
    const { canvas, views } = this.#stage;
    views.forEach((button, view) => {
      button.addEventListener('click', () => {
        this.#wanted = view;
        this.#view?.go(view);
      });
    });
    // three.js 较大，首屏显示之后才下载。
    const [{ openCanvas, StreetView }, { Traffic }, { checkModels, loadVehicleModels }] = await Promise.all([
      import('../street/view'),
      import('../street/traffic'),
      import('../street/vehicle-models'),
    ]);
    const renderer = openCanvas(canvas);
    canvas.addEventListener('webglcontextlost', () => this.fail(new Error('WebGL 上下文丢失')));
    const arriving = Promise.all([
      loadVehicleModels((received) => this.#receive('vehicles', received)),
      Simulation.download((received) => this.#receive('simulation', received)),
    ]);
    // 街景还在准备时就下载失败的，由后面的等待报告。
    arriving.catch(() => undefined);

    const view = await StreetView.create(this.#stage, renderer, { isNight: isDark(), prefersStill });
    if (this.#hasFailed) {
      view.dispose();
      return;
    }
    this.#view = view;
    this.#connect();
    view.setNight(isDark());
    view.progress = this.#loaded;
    view.frame(0, 0);
    this.#show('open');
    if (this.#wanted !== undefined) view.go(this.#wanted);
    this.#runClock();

    const [models] = await arriving;
    const [loaded] = await Promise.all([this.#load(), view.addVehicles(models)]);
    if (this.#hasFailed) loaded?.simulation.dispose();
    if (this.#hasFailed || !loaded) return;
    checkModels(models.models, loaded.simulation.scene.models);
    const axles = models.models.map((model) => model.axles);
    const toTraffic = ({ simulation, past }: Loaded): Traffic => new Traffic(simulation, past, axles);
    this.#connectTraffic(toTraffic);
    this.#replace(toTraffic(loaded));
    this.#root.dataset['state'] = 'live';
    this.#show('live');
    this.#say();
  }

  /** 停在静态画面上，不自动重试；其余内容不受影响。 */
  fail(error: unknown): void {
    console.error(error);
    if (this.#hasFailed) return;
    this.#generation += 1;
    setThemeTransition('street', undefined);
    this.#clock.run(false);
    this.#view?.dispose();
    this.#view = undefined;
    this.#traffic?.dispose();
    this.#traffic = undefined;
    this.#root.dataset['state'] = 'failed';
    this.#keepPlace(() => this.#show('failed'));
    this.#say();
  }

  /** 画面上的说明：正在加载，或无法显示。 */
  #say(): void {
    const { loading, failed } = strings();
    const isLive = this.#root.dataset['state'] === 'live';
    this.#status.textContent = isLive ? '' : this.#hasFailed ? failed : loading;
  }

  /** 街景铺满窗口。 */
  get #fillsWindow(): boolean {
    const { top, bottom } = this.#stage.stage.getBoundingClientRect();
    return this.#isVisible && top < 1 && bottom > innerHeight - 1;
  }

  get #hasFailed(): boolean {
    return this.#root.dataset['state'] === 'failed';
  }

  /** 页首在首屏之外，但外观由首屏决定，因此写在整个页面上。 */
  #show(state: State): void {
    document.documentElement.dataset['street'] = state;
  }

  /** 首屏不再需要滚动的高度。访客已经读到下面时，保持正在读的内容不动。 */
  #keepPlace(change: () => void): void {
    const next = this.#root.nextElementSibling;
    const before = next?.getBoundingClientRect().top ?? 0;
    const { style } = document.documentElement;
    style.overflowAnchor = 'none';
    change();
    const after = next?.getBoundingClientRect().top ?? 0;
    if (before < innerHeight) scrollBy({ top: after - before, behavior: 'instant' });
    else if (scrollY > 0) scrollTo({ top: 0, behavior: 'instant' });
    style.overflowAnchor = '';
  }

  #receive(file: 'vehicles' | 'simulation', received: number): void {
    this.#received[file] = received;
    this.#showProgress();
  }

  /** `warmedUp` 是开始显示之前的推进已经完成的比例。 */
  #showProgress(warmedUp = 0): void {
    const { vehicles, simulation } = this.#received;
    const received = Math.min(1, (vehicles + simulation) / (VEHICLE_BYTES + SIMULATION_BYTES));
    this.#loaded = DOWNLOAD_SHARE * received + (1 - DOWNLOAD_SHARE) * warmedUp;
    if (this.#view) this.#view.progress = this.#loaded;
    const percent = `${Math.floor(100 * this.#loaded)}`;
    if (this.#progress.ariaValueNow === percent) return;
    this.#progress.ariaValueNow = percent;
    this.#progress.style.setProperty('--loaded', `${percent}%`);
    this.#percent.textContent = `${percent}%`;
  }

  /** 建立一场新的模拟。期间又开始了另一次装载时返回 `undefined`。 */
  async #load(): Promise<Loaded | undefined> {
    this.#generation += 1;
    const generation = this.#generation;
    const simulation = await Simulation.create(Number(this.#stage.vehicles.value), SEED);
    const past: Frame[] = [];
    const pause = pacer();
    try {
      for (let done = 0; done < WARM_UP_TICKS && generation === this.#generation; done += BATCH) {
        simulation.advance(BATCH);
        if (done >= WARM_UP_TICKS - RECORDED_TICKS) past.push(simulation.frame());
        this.#showProgress(done / WARM_UP_TICKS);
        await pause();
      }
    } catch (error) {
      simulation.dispose();
      throw error;
    }
    if (generation === this.#generation) return { simulation, past };
    simulation.dispose();
    return undefined;
  }

  /** 街景出现时就可以使用的部分。 */
  #connect(): void {
    onVisibility(this.#stage.stage, (visible) => {
      this.#isVisible = visible;
      this.#runClock();
    });
    onThemeChange(() => this.#view?.setNight(isDark()));
    setThemeTransition('street', (toDark, button, apply) => {
      return this.#fillsWindow && (this.#view?.turnTheme(toDark, button, apply) ?? false);
    });
    // 首屏只剩一部分时，由整页的引力波过渡，画面须在同一刻重画才能取到。
    onPaint(() => this.#isVisible && this.#view?.redraw());
    setLanguageTransition('street', (link, apply) => {
      if (!this.#fillsWindow || !this.#view) return false;
      this.#view.turnLanguage(link, apply);
      return true;
    });
  }

  /** 车流出现时才可以使用的部分。 */
  #connectTraffic(toTraffic: (loaded: Loaded) => Traffic): void {
    const { vehicles } = this.#stage;
    const next = element(this.#root, '[data-part="next"]', HTMLButtonElement);
    for (const control of [this.#play, this.#rate, vehicles, next]) control.disabled = false;
    next.addEventListener('click', () => this.#view?.chooseNext());
    this.#play.addEventListener('click', () => this.#setPlaying(!this.#isPlaying));
    prefersStill.addEventListener('change', () => {
      if (prefersStill.matches) this.#setPlaying(false);
    });
    this.#rate.addEventListener('click', () => {
      this.#isFast = !this.#isFast;
      this.#rate.setAttribute('aria-pressed', String(this.#isFast));
    });
    this.#count.textContent = vehicles.value;
    vehicles.addEventListener('input', () => (this.#count.textContent = vehicles.value));
    vehicles.addEventListener('change', () => {
      this.#load().then(
        (loaded) => loaded && this.#replace(toTraffic(loaded)),
        (error: unknown) => this.fail(error),
      );
    });
  }

  #replace(traffic: Traffic): void {
    if (!this.#view) {
      traffic.dispose();
      return;
    }
    this.#view.traffic = traffic;
    this.#traffic?.dispose();
    this.#traffic = traffic;
    this.#mark();
  }

  #setPlaying(isPlaying: boolean): void {
    this.#isPlaying = isPlaying;
    this.#namePlay();
    this.#play.toggleAttribute('data-paused', !isPlaying);
    this.#mark();
  }

  #namePlay(): void {
    this.#play.setAttribute('aria-label', this.#isPlaying ? strings().pause : strings().play);
  }

  #runClock(): void {
    this.#clock.run(this.#isVisible && this.#view !== undefined);
  }

  #frame(elapsed: number): void {
    const rate = this.#isPlaying ? (this.#isFast ? FAST : 1) : 0;
    try {
      this.#view?.frame(elapsed / 1_000, rate);
    } catch (error) {
      this.fail(error);
      return;
    }
    if (Math.abs((this.#traffic?.tick ?? 0) - this.#markedTick) >= MARK_TICKS) this.#mark();
  }

  #mark(): void {
    if (!this.#traffic) return;
    this.#markedTick = this.#traffic.tick;
    this.#root.dataset['tick'] = String(this.#markedTick);
  }
}
