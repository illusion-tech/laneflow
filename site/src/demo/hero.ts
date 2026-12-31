/** 首屏的实时模拟：装载、控件与播放（docs/design/website.md §5.3）。画面由 street/view.ts 绘制。 */
import { findStage, type Stage } from '../street/stage';
import type { Traffic } from '../street/traffic';
import type { StreetView } from '../street/view';
import { connectLanguageLink, onLanguageChange } from '../scripts/language';
import { isDark, onThemeChange, setThemeTransition } from '../scripts/theme';
import { FrameClock } from './clock';
import { element, nextFrame, onVisibility, prefersStill } from './page';
import { type Frame, Simulation } from './simulation';
import { strings } from './strings';

/** 开始显示之前先推进这么多步，让画面里已经有车流。分批进行，不阻塞页面。 */
const WARM_UP_TICKS = 1_600;
const WARM_UP_BATCH = 100;
/** 其中最后这么多步每隔几步记录一帧，正在转弯的车由此得到车身的朝向。 */
const RECORDED_TICKS = 400;
const RECORDED_STEP = 5;
const SEED = 12;
const FAST = 4;
/** 每隔这么多步更新一次页面上记录的步数，供自动核对读取。 */
const MARK_TICKS = 25;

type State = 'live' | 'failed';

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
  /** 只在访客看得见时走动。 */
  readonly #clock = new FrameClock((elapsed) => this.#frame(elapsed));
  #view: StreetView | undefined;
  #traffic: Traffic | undefined;
  #isPlaying = !prefersStill.matches;
  #isFast = false;
  #isVisible = false;
  #markedTick = -MARK_TICKS;
  /** 每次重新装载加一，过时的装载据此放弃。 */
  #generation = 0;

  constructor(root: HTMLElement) {
    this.#root = root;
    this.#stage = findStage(root);
    this.#status = element(root, '[data-part="status"]', HTMLElement);
    this.#play = element(root, '[data-part="play"]', HTMLButtonElement);
    this.#rate = element(root, '[data-part="rate"]', HTMLButtonElement);
    this.#count = element(root, '[data-part="count"]', HTMLElement);
  }

  async start(): Promise<void> {
    this.#status.textContent = strings().loading;
    // three.js 与车辆模型较大，首屏显示之后才下载。
    const [{ StreetView }, { Traffic }, { checkModels, loadVehicleModels }] = await Promise.all([
      import('../street/view'),
      import('../street/traffic'),
      import('../street/vehicle-models'),
    ]);
    const [models, loaded] = await Promise.all([loadVehicleModels(), this.#load()]);
    if (!loaded) return;
    checkModels(models.models, loaded.simulation.scene.models);
    const axles = models.models.map((model) => model.axles);
    const toTraffic = ({ simulation, past }: Loaded): Traffic => new Traffic(simulation, past, axles);
    const traffic = toTraffic(loaded);
    this.#traffic = traffic;
    this.#stage.canvas.addEventListener('webglcontextlost', () => this.fail(new Error('WebGL 上下文丢失')));
    this.#view = new StreetView(this.#stage, models, traffic, {
      isNight: isDark(),
      prefersStill,
    });
    this.#connect(toTraffic);
    this.#view.frame(0, 0);
    this.#mark();
    this.#show('live', '');
    this.#runClock();
  }

  /** 停在静态画面上，不自动重试；其余内容不受影响。 */
  fail(error: unknown): void {
    console.error(error);
    if (this.#root.dataset['state'] === 'failed') return;
    this.#generation += 1;
    setThemeTransition(undefined);
    this.#clock.run(false);
    this.#view?.dispose();
    this.#view = undefined;
    this.#traffic?.dispose();
    this.#traffic = undefined;
    this.#keepPlace(() => this.#show('failed', strings().failed));
  }

  #show(state: State, status: string): void {
    this.#root.dataset['state'] = state;
    // 页首在首屏之外，但外观由首屏决定。
    document.documentElement.dataset['street'] = state;
    this.#status.textContent = status;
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

  /** 建立一场新的模拟。期间又开始了另一次装载时返回 `undefined`。 */
  async #load(): Promise<Loaded | undefined> {
    this.#generation += 1;
    const generation = this.#generation;
    const simulation = await Simulation.create(Number(this.#stage.vehicles.value), SEED);
    const past: Frame[] = [];
    try {
      for (let done = 0; done < WARM_UP_TICKS; done += WARM_UP_BATCH) {
        if (generation !== this.#generation) break;
        if (done < WARM_UP_TICKS - RECORDED_TICKS) simulation.advance(WARM_UP_BATCH);
        else {
          for (let ticks = 0; ticks < WARM_UP_BATCH; ticks += RECORDED_STEP) {
            simulation.advance(RECORDED_STEP);
            past.push(simulation.frame());
          }
        }
        await nextFrame();
      }
    } catch (error) {
      simulation.dispose();
      throw error;
    }
    if (generation === this.#generation) return { simulation, past };
    simulation.dispose();
    return undefined;
  }

  #connect(toTraffic: (loaded: Loaded) => Traffic): void {
    const { vehicles, views, stage } = this.#stage;
    this.#setPlaying(this.#isPlaying);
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
    views.forEach((button, view) => button.addEventListener('click', () => this.#view?.go(view)));
    element(this.#root, '[data-part="next"]', HTMLElement).addEventListener('click', () => this.#view?.chooseNext());
    onVisibility(stage, (visible) => {
      this.#isVisible = visible;
      this.#runClock();
    });
    onThemeChange(() => this.#view?.setNight(isDark()));
    setThemeTransition((toDark, button, apply) => {
      const isShown = this.#isVisible && this.#view !== undefined;
      return isShown && (this.#view?.turnTheme(toDark, button, apply) ?? false);
    });
    onLanguageChange(() => this.#namePlay());
    const link = element(this.#stage.header, 'a[hreflang]', HTMLAnchorElement);
    connectLanguageLink(link, (apply) => {
      if (!this.#isVisible || !this.#view) return false;
      this.#view.turnLanguage(link, apply);
      return true;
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
