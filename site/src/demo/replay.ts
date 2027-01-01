/**
 * 首页的重放演示（docs/design/website.md §5.4）。轮廓是上一次运行，车辆是这一次运行，两次运行各自计算，逐车
 * 比较。访客移走一辆车之后，用相同的操作重放，车辆又与轮廓重合。第一次运行推进到固定的步数，再与原生程序比较哈希。
 */
import native from '../../../target/site/demo/native-digests.json';
import { Board, type BoardCar } from '../board/board';
import { JUNCTION_X } from '../street/layout';
import { onLanguageChange } from '../scripts/language';
import { FrameClock } from './clock';
import { Glide } from './glide';
import { pacer } from './pace';
import { element, onVisibility, prefersStill } from './page';
import { carsAt, compare, type Comparison, isRemovable, Run, STRIDE } from './run';
import { strings } from './strings';

/** 可以播放的长度，以保存的次数计，约 38 秒。 */
const LENGTH = 600;
/** 重放从第一次操作之前这么久开始，以保存的次数计，约 2.5 秒。 */
const LEAD = 40;
/** 拖动时间轴时，每帧最多推进这么多次。 */
const CHASE = 14;
/** 秒。 */
const REWIND = 1.1;
const REMOVAL = 0.42;
const ARRIVAL = 0.7;
/** 每帧用来核对的时间，单位为毫秒。 */
const CHECKING = 5;
const SHOWN_DIGITS = 16;
/** 点在车身之外这么多 CSS 像素以内，也算点中。 */
const REACH = 16;

type State = 'running' | 'match' | 'mismatch' | 'failed';

interface Leaving {
  readonly car: BoardCar;
  elapsed: number;
}

export class Replay {
  readonly #root: HTMLElement;
  readonly #board: Board;
  readonly #clock = new FrameClock((elapsed) => {
    try {
      this.#frame(elapsed / 1_000);
    } catch (error) {
      this.#fail(error);
    }
  });
  readonly #verdict: HTMLElement;
  readonly #count: HTMLElement;
  readonly #result: HTMLElement;
  readonly #outcome: HTMLElement;
  readonly #browser: HTMLElement;
  readonly #native: HTMLElement;
  readonly #play: HTMLButtonElement;
  readonly #remove: HTMLButtonElement;
  readonly #again: HTMLButtonElement;
  readonly #shuffle: HTMLButtonElement;
  readonly #scrub: HTMLInputElement;
  readonly #track: HTMLElement;
  readonly #tip: HTMLElement;
  #stops: readonly { x: number; z: number; dx: number; dz: number }[] = [];
  #state: State | undefined;
  #seed = 0;
  #last: Run | undefined;
  #now: Run | undefined;
  #at = 0;
  /** 时间轴正在移向的位置，移动由 `#glide` 缓动。 */
  #target: number | undefined;
  readonly #glide = new Glide();
  #isHeld = false;
  #rewind: { readonly from: number; readonly to: number; elapsed: number; readonly done: () => void } | undefined;
  #isPlaying = false;
  #isVisible = false;
  /** 正在准备下一次运行，暂时不接受操作。 */
  #isBusy = true;
  #age = 0;
  #generation = 0;
  /** 还没有核对完的第一次运行。 */
  #checked: Run | undefined;
  #leaving: Leaving[] = [];
  /** 重放中已经淡出过的车。 */
  readonly #gone = new Set<string>();
  #hovered: number | undefined;
  #suggested: number | undefined;
  #hasTried = false;
  #compared: { readonly now: Run; readonly last: Run; readonly at: number; readonly size: number; readonly result: Comparison } | undefined;
  #progress = 0;
  #told: readonly [Comparison | undefined, number] = [undefined, 0];

  constructor(root: HTMLElement) {
    const part = <T extends HTMLElement>(name: string, type: abstract new () => T): T =>
      element(root, `[data-part="${name}"]`, type);
    this.#root = root;
    this.#verdict = part('verdict', HTMLElement);
    this.#count = part('count', HTMLElement);
    this.#result = part('result', HTMLElement);
    this.#outcome = part('outcome', HTMLElement);
    this.#browser = part('browser', HTMLElement);
    this.#native = part('native', HTMLElement);
    this.#play = part('play', HTMLButtonElement);
    this.#remove = part('remove', HTMLButtonElement);
    this.#again = part('again', HTMLButtonElement);
    this.#shuffle = part('shuffle', HTMLButtonElement);
    this.#scrub = part('scrub', HTMLInputElement);
    this.#track = part('track', HTMLElement);
    this.#tip = part('tip', HTMLElement);
    this.#board = new Board(element(root, '.board', HTMLElement), () => this.#draw());
    this.#scrub.max = String(LENGTH);
  }

  start(): void {
    for (const part of this.#root.querySelectorAll<HTMLElement>('[data-part="controls"], [data-part="verdict"]')) part.hidden = false;
    this.#showNative();
    this.#setPlaying(!prefersStill.matches);
    this.#play.addEventListener('click', () => {
      if (this.#at >= LENGTH) void this.#replay();
      else this.#setPlaying(!this.#isPlaying);
    });
    this.#remove.addEventListener('click', () => this.#suggested !== undefined && void this.#take(this.#suggested));
    this.#again.addEventListener('click', () => this.#now?.removals.length && void this.#replay());
    this.#shuffle.addEventListener('click', () => {
      this.#seed = (this.#seed + 1) % native.runs.length;
      this.#showNative();
      this.#setPlaying(true);
      void this.#prepare();
    });
    this.#scrub.addEventListener('input', () => {
      this.#target = this.#scrub.valueAsNumber;
      if (this.#isHeld) this.#glide.target = this.#target;
      else this.#glide.start(this.#at, this.#target);
      this.#isHeld = true;
      this.#markLive();
    });
    for (const type of ['change', 'pointerup', 'pointercancel'] as const) this.#scrub.addEventListener(type, () => (this.#isHeld = false));
    const { canvas } = this.#board;
    canvas.addEventListener('pointermove', (event) => this.#hover(event.pointerType === 'mouse' ? this.#carAt(event) : undefined));
    canvas.addEventListener('pointerleave', () => this.#hover(undefined));
    canvas.addEventListener('click', (event) => {
      const id = this.#carAt(event);
      if (id !== undefined) void this.#take(id);
    });
    onLanguageChange(() => {
      this.#label();
      this.#say();
      if (this.#state === 'failed') return;
      this.#tell(...this.#told);
      if (this.#result.textContent) this.#result.textContent = element(this.#verdict, 'span', HTMLElement).textContent;
    });
    // 画面滚出屏幕之后，下方的控件仍可以操作，因此按整块演示判断。
    onVisibility(element(this.#root, '.replay', HTMLElement), (isVisible) => {
      this.#isVisible = isVisible;
      this.#clock.run(isVisible && this.#state !== 'failed');
      this.#markLive();
      if (isVisible && this.#generation === 0) void this.#prepare();
    });
    // 快要滚动到时先完成第一次运行。
    new IntersectionObserver(
      ([entry], observer) => {
        if (!entry?.isIntersecting) return;
        observer.disconnect();
        if (this.#generation === 0) void this.#prepare();
      },
      { rootMargin: '70% 0px' },
    ).observe(this.#board.root);
  }

  // ---- 运行

  /** 第一次运行：推进到固定的步数，与原生程序比较，其中开头的一段留作轮廓。 */
  async #prepare(): Promise<void> {
    const isCurrent = this.#begin('running');
    this.#progress = 0;
    this.#release();
    this.#browser.textContent = '…';
    try {
      const first = await Run.create(native.vehicles, this.#seed, []);
      if (!isCurrent()) return first.dispose();
      const { scene } = first.simulation;
      this.#board.lengths = scene.models.map(({ length }) => length);
      this.#stops = scene.stopLines.map((stop) => ({ ...stop, x: stop.x - JUNCTION_X }));
      this.#last = first;
      this.#at = 0;
      const pause = pacer();
      while (first.reached < LENGTH) {
        first.advance();
        this.#progress = first.reached / LENGTH;
        await pause();
        if (!isCurrent()) return;
      }
      const now = await Run.create(native.vehicles, this.#seed, []);
      if (!isCurrent()) return now.dispose();
      this.#now = now;
      this.#checked = first;
      this.#age = 0;
      this.#finish();
    } catch (error) {
      if (isCurrent()) this.#fail(error);
    }
  }

  /** 播放的同时继续推进第一次运行，到固定的步数后核对哈希。每帧只用一小段时间，不影响画面。 */
  #check(): void {
    const run = this.#checked;
    if (!run || this.#isBusy) return;
    const started = performance.now();
    while (run.simulation.tick < native.ticks && performance.now() - started < CHECKING) run.advance(false);
    if (run.simulation.tick < native.ticks) return;
    const digest = run.simulation.digest();
    this.#browser.textContent = shorten(digest);
    this.#browser.title = digest;
    this.#checked = undefined;
    if (run !== this.#last) run.dispose();
    this.#show(digest === native.runs[this.#seed]?.digest ? 'match' : 'mismatch');
  }

  /** 用相同的操作重放。刚才的运行成为轮廓。 */
  async #replay(): Promise<void> {
    const before = this.#now;
    if (this.#isBusy || !before) return;
    const isCurrent = this.#begin();
    const first = before.removals[0];
    const to = first ? Math.max(0, first.tick / STRIDE - LEAD) : 0;
    if (this.#last !== this.#checked) this.#last?.dispose();
    this.#last = before;
    this.#now = undefined;
    this.#leaving = [];
    this.#setPlaying(true);
    try {
      // 画面回到起点之前，新的运行即使已经就绪也不接受操作。
      const [now] = await Promise.all([this.#runTo(before.removals, to, isCurrent), this.#rewindTo(to)]);
      if (!now) return;
      if (!isCurrent()) return now.dispose();
      this.#rewind = undefined;
      this.#now = now;
      this.#finish();
    } catch (error) {
      if (isCurrent()) this.#fail(error);
    }
  }

  /** 画面平稳地退回 `to`，到达之后完成。中途开始另一次运行时也完成。 */
  #rewindTo(to: number): Promise<void> {
    return new Promise((done) => {
      this.#rewind = { from: this.#at, to, elapsed: prefersStill.matches ? REWIND : 0, done };
    });
  }

  /** 此刻移走车辆时，操作记录在哪一次保存。移走的车到下一次保存才消失，因此最后一次保存不能再移走。 */
  get #moment(): number | undefined {
    const at = Math.ceil(this.#at);
    return this.#isBusy || !this.#now || at >= LENGTH ? undefined : at;
  }

  /** 移走一辆车。时间轴停在过去时，从那一刻重新推进，只保留到那一刻为止的操作。 */
  async #take(id: number): Promise<void> {
    const at = this.#moment;
    const now = this.#now;
    if (at === undefined || !now || !isRemovable(now, this.#at, id)) return;
    const car = carsAt(now, this.#at).get(id);
    this.#hasTried = true;
    this.#hover(undefined);
    this.#target = undefined;
    let isCurrent = (): boolean => true;
    let changed: Run | undefined = now;
    try {
      if (at < now.reached) {
        isCurrent = this.#begin();
        changed = await this.#runTo(now.removals.filter(({ tick }) => tick <= at * STRIDE), at, isCurrent);
        if (!changed) return;
      }
      const isRemoved = changed.remove(id);
      // 成功移走之后才换成新的运行，否则原来的操作全部保留。
      if (changed !== now) {
        (isRemoved ? now : changed).dispose();
        if (isRemoved) this.#now = changed;
        this.#finish();
      }
      if (!isRemoved) return;
      if (car && !prefersStill.matches) this.#leaving.push({ car, elapsed: 0 });
      this.#setPlaying(true);
      this.#label();
    } catch (error) {
      if (changed !== now) changed?.dispose();
      if (isCurrent()) this.#fail(error);
    }
  }

  async #runTo(removals: Run['removals'], to: number, isCurrent: () => boolean): Promise<Run | undefined> {
    const run = await Run.create(native.vehicles, this.#seed, removals);
    const pause = pacer();
    try {
      while (isCurrent() && run.reached < to) {
        run.advance();
        await pause();
      }
    } catch (error) {
      run.dispose();
      throw error;
    }
    if (isCurrent()) return run;
    run.dispose();
    return undefined;
  }

  /** 开始准备一次运行，期间不接受操作。返回的函数说明它有没有过时。 */
  #begin(state?: State): () => boolean {
    this.#generation += 1;
    const generation = this.#generation;
    this.#isBusy = true;
    this.#target = undefined;
    this.#rewind?.done();
    this.#rewind = undefined;
    if (state) this.#show(state);
    this.#label();
    return () => generation === this.#generation;
  }

  #finish(): void {
    this.#isBusy = false;
    this.#markLive();
    this.#label();
  }

  /** 停止播放并说明没有结果，不自动重试。正在准备的运行随之过时。 */
  #fail(error: unknown): void {
    console.error(error);
    this.#begin();
    this.#release();
    this.#clock.run(false);
    this.#hover(undefined);
    this.#tip.removeAttribute('data-shown');
    this.#show('failed');
    this.#draw();
    this.#markLive();
  }

  #release(): void {
    for (const run of new Set([this.#now, this.#last, this.#checked])) run?.dispose();
    this.#now = undefined;
    this.#last = undefined;
    this.#checked = undefined;
  }

  // ---- 每一帧

  #frame(seconds: number): void {
    const [last, now] = [this.#last, this.#now];
    this.#age += seconds;
    for (const leaving of this.#leaving) leaving.elapsed += seconds;
    this.#leaving = this.#leaving.filter(({ elapsed }) => elapsed < REMOVAL);
    if (this.#rewind) {
      const { from, to, done } = this.#rewind;
      this.#rewind.elapsed = Math.min(REWIND, this.#rewind.elapsed + seconds);
      const share = this.#rewind.elapsed / REWIND;
      this.#at = from + (to - from) * share * share * (3 - 2 * share);
      if (share === 1) done();
    } else if (last && now && !this.#isBusy) {
      const wanted = this.#target !== undefined ? this.#glide.step(seconds) : (this.#isPlaying ? this.#at + (seconds * 1_000) / (STRIDE * now.simulation.tickMs) : this.#at);
      const to = Math.min(LENGTH, wanted);
      for (let count = 0; count < CHASE && now.reached < to; count += 1) now.advance();
      while (last.samples.length - 1 < Math.min(to, now.reached)) last.advance();
      this.#follow(now);
      this.#at = Math.min(to, now.reached, last.samples.length - 1);
      if (this.#target !== undefined && this.#at === to && !this.#glide.isMoving && !this.#isHeld) {
        this.#target = undefined;
        this.#markLive();
      }
      if (this.#at >= LENGTH && this.#isPlaying && this.#target === undefined) this.#setPlaying(false);
    }
    this.#check();
    this.#suggest();
    if (this.#moment === undefined) this.#hover(undefined);
    if (this.#remove.ariaDisabled !== String(this.#suggested === undefined)) this.#label();
    this.#draw();
  }

  /** 重放中按记录移走的车，播放到那一刻时同样淡出。 */
  #follow(run: Run): void {
    if (prefersStill.matches) return;
    for (const { tick, id } of run.removals) {
      const at = tick / STRIDE;
      if (this.#at <= at || this.#at - at > 1.5 || this.#leaving.some(({ car }) => car.id === id)) continue;
      if (!this.#isPlaying || this.#gone.has(`${this.#generation}:${id}`)) continue;
      const car = carsAt(run, at).get(id);
      this.#gone.add(`${this.#generation}:${id}`);
      if (car && run.reached > at) this.#leaving.push({ car, elapsed: 0 });
    }
  }

  #comparison(): Comparison | undefined {
    const [now, last] = [this.#now, this.#last];
    if (!now || !last || this.#rewind) return undefined;
    const at = Math.min(Math.round(this.#at), now.reached, last.samples.length - 1);
    const known = this.#compared;
    const size = now.removals.length;
    if (known && known.now === now && known.last === last && known.at === at && known.size === size) return known.result;
    const [mine, other] = [now.samples[at], last.samples[at]];
    if (!mine || !other) return undefined;
    const result = compare(mine, other, new Set(now.removals.map(({ id }) => id)));
    this.#compared = { now, last, at, size, result };
    return result;
  }

  #draw(): void {
    const board = this.#board;
    const [last, now] = [this.#last, this.#now];
    const context = board.clear();
    const shown = now ?? last;
    if (!shown || !last) return;
    board.signals(this.#stops, shown.samples[Math.min(Math.floor(this.#at), shown.samples.length - 1)]?.signals ?? []);
    const outlines = carsAt(last, Math.min(this.#at, last.samples.length - 1));
    const cars = now && !this.#rewind ? carsAt(now, Math.min(this.#at, now.reached)) : outlines;
    const comparison = this.#comparison();
    const isMoved = (id: number): boolean => comparison?.moved.has(id) ?? false;
    const [same, off] = [board.colour('--trace'), board.colour('--accent')];
    const arriving = Math.min(1, Math.max(0, (this.#age - ARRIVAL) / ARRIVAL));

    // 轮廓与它的车分开之后，两者之间连一条线。
    context.lineWidth = Math.max(0.16, 1.2 / board.metre);
    context.strokeStyle = off;
    for (const [id, outline] of outlines) {
      const car = cars.get(id);
      if (!car || !isMoved(id) || !board.isInView(outline, 8)) continue;
      const [a, b] = [board.middleOf(outline), board.middleOf(car)];
      const distance = Math.hypot(a.x - b.x, a.z - b.z);
      if (distance < 0.4 || distance > 46) continue;
      context.globalAlpha = 0.8;
      context.beginPath();
      context.moveTo(a.x, a.z);
      context.lineTo(b.x, b.z);
      context.stroke();
    }
    context.globalAlpha = 1;
    for (const [id, outline] of outlines) {
      const isOff = isMoved(id) || (now !== undefined && !this.#rewind && !cars.has(id));
      board.outline(outline, isOff ? off : same, { fill: isOff ? 0.16 : 0 });
    }
    const removed = new Set(this.#leaving.map(({ car }) => car.id));
    for (const [id, car] of cars) if (!removed.has(id)) board.car(car, { alpha: this.#isBusy && !now ? 1 : arriving || (now ? 0 : 1) });
    for (const { car, elapsed } of this.#leaving) {
      const share = elapsed / REMOVAL;
      board.car(car, { alpha: 1 - share ** 2, size: 1 + 0.5 * share });
      const { x, z } = board.middleOf(car);
      context.globalAlpha = 1 - share;
      context.strokeStyle = off;
      context.lineWidth = 0.3;
      context.beginPath();
      context.arc(x, z, 2 + 7 * share, 0, Math.PI * 2);
      context.stroke();
      context.globalAlpha = 1;
    }
    const pointed = this.#hovered === undefined ? undefined : cars.get(this.#hovered);
    if (pointed) board.outline(pointed, board.colour('--ink'), { gap: 0.95, width: 0.3 });
    this.#showTip(cars);
    this.#tell(comparison, cars.size);
  }

  // ---- 选车

  #hover(id: number | undefined): void {
    if (this.#hovered === id) return;
    this.#hovered = id;
    this.#board.canvas.style.cursor = id === undefined ? '' : 'pointer';
  }

  #carAt(event: MouseEvent): number | undefined {
    const now = this.#now;
    if (!now || this.#moment === undefined) return undefined;
    const spot = this.#board.spotAt(event);
    const reach = REACH / this.#board.metre;
    let nearest: { readonly id: number; readonly distance: number } | undefined;
    for (const [id, car] of carsAt(now, this.#at)) {
      const middle = this.#board.middleOf(car);
      const [x, z] = [spot.x - middle.x, spot.z - middle.z];
      const along = Math.max(0, Math.abs(x * car.dx + z * car.dz) - 2.5);
      const across = Math.max(0, Math.abs(z * car.dx - x * car.dz) - 0.95);
      const distance = Math.hypot(along, across);
      if (distance < reach && distance < (nearest?.distance ?? Infinity)) nearest = { id, distance };
    }
    return nearest && isRemovable(now, this.#at, nearest.id) ? nearest.id : undefined;
  }

  /** 建议移走的车：画面中排在前面、后方跟车最多的一辆。选定之后不变，直到它离开。 */
  #suggest(): void {
    const now = this.#now;
    if (!now || this.#moment === undefined) return void (this.#suggested = undefined);
    const cars = carsAt(now, this.#at);
    const old = this.#suggested !== undefined && isRemovable(now, this.#at, this.#suggested) ? cars.get(this.#suggested) : undefined;
    if (old && this.#board.isInView(old, -4)) return;
    let best = -1;
    this.#suggested = undefined;
    for (const [id, car] of cars) {
      if (!this.#board.isInView(car, -5) || !isRemovable(now, this.#at, id)) continue;
      let score = 0;
      for (const other of cars.values()) {
        const [x, z] = [car.x - other.x, car.z - other.z];
        const behind = x * car.dx + z * car.dz;
        if (behind > 2 && behind < 45 && Math.abs(z * car.dx - x * car.dz) < 1.2) score += 1;
      }
      score -= Math.hypot(car.x, car.z) / 60;
      if (score > best) [best, this.#suggested] = [score, id];
    }
  }

  // ---- 界面

  #showTip(cars: ReadonlyMap<number, BoardCar>): void {
    const car = this.#suggested === undefined ? undefined : cars.get(this.#suggested);
    const isShown = Boolean(car) && !this.#hasTried && !this.#isBusy && this.#age > 2;
    this.#tip.toggleAttribute('data-shown', isShown);
    if (!car || !isShown) return;
    const { left, top } = this.#board.pixelOf(this.#board.middleOf(car));
    this.#tip.style.translate = `${left.toFixed(1)}px ${top.toFixed(1)}px`;
  }

  #tell(comparison: Comparison | undefined, count: number): void {
    this.#told = [comparison, count];
    const { preparing, rewinding, same, moved, removed, step } = strings().replay;
    const state = !comparison ? 'busy' : comparison.moved.size ? 'moved' : comparison.removed ? 'removed' : 'same';
    const text = !comparison
      ? this.#rewind
        ? rewinding
        : preparing(Math.round(this.#progress * 100))
      : state === 'moved'
        ? moved(comparison.moved.size)
        : state === 'removed'
          ? removed(comparison.removed)
          : same(comparison.count || count);
    if (this.#verdict.dataset['verdict'] !== state) {
      this.#verdict.dataset['verdict'] = state;
      if (comparison) this.#result.textContent = text;
    }
    write(element(this.#verdict, 'span', HTMLElement), text);
    write(this.#count, step(Math.round(this.#at * STRIDE)));
    if (this.#target === undefined) this.#scrub.value = String(this.#at);
    this.#track.style.setProperty('--share', (this.#at / LENGTH).toFixed(4));
    this.#scrub.ariaValueText = this.#count.textContent;
  }

  #setPlaying(isPlaying: boolean): void {
    this.#isPlaying = isPlaying;
    if (isPlaying) this.#target = undefined;
    this.#markLive();
    this.#label();
  }

  /** 画面正在变化时，上面的玻璃每帧重画。 */
  #markLive(): void {
    const isMoving = this.#isVisible && this.#state !== 'failed' && (this.#isPlaying || this.#isBusy || this.#target !== undefined);
    for (const backdrop of [this.#board.root, this.#track]) backdrop.toggleAttribute('data-moving', isMoving);
  }

  #label(): void {
    const { pause, play } = strings();
    this.#play.ariaLabel = this.#isPlaying ? pause : play;
    this.#play.ariaPressed = String(this.#isPlaying);
    const hasRemoved = Boolean(this.#now?.removals.length);
    this.#root.toggleAttribute('data-changed', hasRemoved);
    // 键盘焦点可能正在按钮上，用 disabled 会让它丢失。
    this.#remove.ariaDisabled = String(this.#moment === undefined || this.#suggested === undefined);
    this.#again.ariaDisabled = String(this.#isBusy || !hasRemoved);
    // 移走车辆之后，下一步是重放。
    this.#remove.dataset['glass'] = hasRemoved ? 'bar' : 'ink';
    this.#again.dataset['glass'] = hasRemoved ? 'ink' : 'bar';
    this.#scrub.disabled = this.#isBusy;
  }

  #showNative(): void {
    const digest = native.runs[this.#seed]?.digest ?? '';
    this.#native.textContent = shorten(digest);
    this.#native.title = digest;
  }

  #show(state: State): void {
    this.#state = state;
    this.#root.dataset['state'] = state;
    this.#say();
  }

  /** 核对的结果。 */
  #say(): void {
    const { checkFailed, replay } = strings();
    const outcome = this.#state === 'match' ? replay.match : this.#state === 'mismatch' ? replay.mismatch(this.#seed) : '';
    write(this.#outcome, outcome);
    if (this.#state !== 'failed') return;
    this.#result.textContent = checkFailed;
    this.#browser.textContent = '—';
    this.#verdict.dataset['verdict'] = 'busy';
    write(element(this.#verdict, 'span', HTMLElement), checkFailed);
    for (const part of this.#root.querySelectorAll<HTMLElement>('[data-part="controls"]')) part.hidden = true;
  }
}

function shorten(digest: string): string {
  return digest.slice(0, SHOWN_DIGITS);
}

function write(element: HTMLElement, text: string): void {
  if (element.textContent !== text) element.textContent = text;
}
