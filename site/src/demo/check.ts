/** 首页的哈希核对：重新推进固定负载，与原生程序的结果比较（docs/design/website.md §5.4）。 */
import native from '../../../target/site/demo/native-digests.json';
import { onLanguageChange } from '../scripts/language';
import { onThemeChange } from '../scripts/theme';
import { element, nextFrame, onChoice, onVisibility, press, prefersStill } from './page';
import { Plot } from './plot';
import { Simulation } from './simulation';
import { strings } from './strings';

const TICKS_PER_FRAME = 50;
/** 每隔这么多拍在图上记录一次位置。 */
const SAMPLE_TICKS = 10;
/** 页面显示哈希的开头这么多位；比较时用全文。 */
const SHOWN_DIGITS = 16;

type State = 'running' | 'match' | 'mismatch' | 'failed';

const RESULTS: Readonly<Record<State, (seed: number) => string>> = {
  running: () => strings().running,
  match: () => strings().match,
  mismatch: (seed) => strings().mismatch(seed),
  failed: () => strings().checkFailed,
};

export class DigestCheck {
  readonly #root: HTMLElement;
  readonly #canvas: HTMLCanvasElement;
  readonly #seeds: HTMLElement;
  readonly #browser: HTMLElement;
  readonly #native: HTMLElement;
  readonly #result: HTMLElement;
  readonly #tooltip: HTMLElement;
  readonly #again: HTMLButtonElement;
  #plot: Plot | undefined;
  #seed: number = native.runs[0]?.seed ?? 0;
  #state: State | undefined;
  #visible = false;
  #resume: (() => void) | undefined;
  /** 每次重新运行加一，过时的运行据此停下。 */
  #generation = 0;

  constructor(root: HTMLElement) {
    this.#root = root;
    this.#canvas = element(root, 'canvas', HTMLCanvasElement);
    this.#seeds = element(root, '[data-part="seeds"]', HTMLElement);
    this.#browser = element(root, '[data-part="browser"]', HTMLElement);
    this.#native = element(root, '[data-part="native"]', HTMLElement);
    this.#result = element(root, '[data-part="result"]', HTMLElement);
    this.#tooltip = element(root, '[data-part="tooltip"]', HTMLElement);
    this.#again = element(root, '[data-part="again"]', HTMLButtonElement);
  }

  start(): void {
    element(this.#root, '[data-part="controls"]', HTMLElement).hidden = false;
    this.#showNative();
    onChoice(this.#seeds, (seed) => {
      this.#seed = seed;
      void this.#run();
    });
    this.#again.addEventListener('click', () => void this.#run());
    // 第一次看到图表时自动运行；减少动态效果时不显示空图表，等访客操作。
    if (!prefersStill.matches) this.#root.dataset['state'] = 'waiting';
    onVisibility(this.#canvas, (visible) => {
      this.#visible = visible;
      if (!visible) return;
      this.#wake();
      if (this.#generation === 0) void this.#run();
    });
    this.#connectPlot();
  }

  async #run(): Promise<void> {
    this.#generation += 1;
    const generation = this.#generation;
    // 让停在屏幕外的上一次运行醒来，发现自己过时后释放模拟。
    this.#wake();
    const seed = this.#seed;
    press(this.#seeds, seed);
    this.#showNative();
    this.#tooltip.hidden = true;
    this.#show('running');
    let simulation: Simulation | undefined;
    try {
      simulation = await Simulation.create(native.vehicles, seed);
      if (generation !== this.#generation) return;
      const plot = new Plot(this.#canvas, simulation.scene, (native.ticks * simulation.tickMs) / 1_000);
      this.#plot = plot;
      for (let tick = 0; tick < native.ticks; tick += SAMPLE_TICKS) {
        if (tick % TICKS_PER_FRAME === 0) {
          this.#browser.textContent = shorten(simulation.digest());
          if (!prefersStill.matches) plot.draw();
          if (!(await this.#nextVisibleFrame(generation))) return;
        }
        simulation.advance(SAMPLE_TICKS);
        const frame = simulation.frame();
        plot.record(frame, (frame.tick * simulation.tickMs) / 1_000);
      }
      plot.draw();
      const digest = simulation.digest();
      this.#browser.textContent = shorten(digest);
      this.#browser.title = digest;
      this.#show(digest === this.#expected(seed) ? 'match' : 'mismatch');
    } catch (error) {
      console.error(error);
      if (generation === this.#generation) this.#show('failed');
    } finally {
      simulation?.dispose();
    }
  }

  /** 等到访客能看到图表的下一帧。期间开始了另一次运行时返回假。 */
  async #nextVisibleFrame(generation: number): Promise<boolean> {
    while (generation === this.#generation) {
      if (this.#visible) {
        await nextFrame();
        if (this.#visible) break;
      } else {
        await new Promise<void>((resolve) => {
          this.#resume = resolve;
        });
      }
    }
    return generation === this.#generation;
  }

  #wake(): void {
    const resume = this.#resume;
    this.#resume = undefined;
    resume?.();
  }

  #expected(seed: number): string | undefined {
    return native.runs.find((run) => run.seed === seed)?.digest;
  }

  #showNative(): void {
    const digest = this.#expected(this.#seed) ?? '';
    this.#native.textContent = shorten(digest);
    this.#native.title = digest;
  }

  #show(state: State): void {
    this.#state = state;
    this.#root.dataset['state'] = state;
    this.#result.textContent = RESULTS[state](this.#seed);
  }

  #connectPlot(): void {
    this.#canvas.addEventListener('pointermove', (event) => {
      const { left, top, width } = this.#canvas.getBoundingClientRect();
      const hover = this.#plot?.hover(event.clientX - left, event.clientY - top);
      this.#tooltip.hidden = !hover;
      if (!hover) return;
      this.#tooltip.textContent = hover.text;
      const own = this.#tooltip.offsetWidth;
      this.#tooltip.style.left = `${Math.max(0, Math.min(width - own, hover.left - own / 2))}px`;
      this.#tooltip.style.top = `${Math.max(0, hover.top - 46)}px`;
    });
    this.#canvas.addEventListener('pointerleave', () => {
      this.#tooltip.hidden = true;
      this.#plot?.clearHover();
    });
    new ResizeObserver(() => {
      this.#plot?.resize();
      this.#plot?.draw();
    }).observe(this.#canvas);
    onThemeChange(() => this.#plot?.draw());
    onLanguageChange(() => {
      this.#tooltip.hidden = true;
      this.#plot?.clearHover();
      if (this.#state) this.#show(this.#state);
    });
  }
}

function shorten(digest: string): string {
  return digest.slice(0, SHOWN_DIGITS);
}
