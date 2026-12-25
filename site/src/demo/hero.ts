/** 首屏的实时演示：推进、镜头与控件（docs/design/website.md §5.3）。 */
import { FrameClock } from './clock';
import { element, nextFrame, onChoice, onVisibility, pressed, prefersStill } from './page';
import { Simulation, type Car, type Frame } from './simulation';
import { Street, type CarView } from './street';
import { strings } from './strings';

/** 开始显示之前先推进这么多拍，让画面里已经有车流。 */
const WARM_UP_TICKS = 1_600;
/** 每帧最多推进的拍数。设备跟不上时放慢，不堆积。 */
const MAX_TICKS_PER_FRAME = 12;
/** 刹车灯至少亮这么多拍，避免逐拍闪烁。 */
const BRAKE_LIGHT_TICKS = 12;
/** 单拍减速超过这个数值（米每秒）时亮刹车灯。 */
const BRAKING = 0.012;
/** 状态文字每隔这么多拍更新一次。 */
const STATUS_TICKS = 25;
const MAX_SEED = 4_294_967_295;

export class Hero {
  readonly #root: HTMLElement;
  readonly #canvas: HTMLCanvasElement;
  readonly #status: HTMLElement;
  readonly #progress: HTMLElement;
  readonly #play: HTMLButtonElement;
  readonly #home: HTMLButtonElement;
  readonly #vehicles: HTMLElement;
  readonly #seed: HTMLInputElement;
  /** 只在播放且访客看得见时走动。 */
  readonly #clock = new FrameClock((elapsed) => this.#tick(elapsed));
  /** 刹车灯亮到哪一拍，按车辆编号。 */
  readonly #brakes = new Map<number, number>();
  #simulation: Simulation | undefined;
  #street: Street | undefined;
  #previous: Frame | undefined;
  #current: Frame | undefined;
  #playing = !prefersStill.matches;
  #visible = false;
  #speed = 1;
  #followed: number | undefined;
  #pending = 0;
  #shownTick = 0;
  /** 每次重新装载加一，过时的装载据此放弃。 */
  #generation = 0;

  constructor(root: HTMLElement) {
    this.#root = root;
    this.#canvas = element(root, 'canvas', HTMLCanvasElement);
    this.#status = element(root, '[data-part="status"]', HTMLElement);
    this.#progress = element(root, '[data-part="progress"]', HTMLElement);
    this.#play = element(root, '[data-part="play"]', HTMLButtonElement);
    this.#home = element(root, '[data-part="home"]', HTMLButtonElement);
    this.#vehicles = element(root, '[data-part="vehicles"]', HTMLElement);
    this.#seed = element(root, '[data-part="seed"]', HTMLInputElement);
  }

  async start(): Promise<void> {
    this.#status.textContent = strings.loading;
    await this.#load();
    if (this.#simulation) this.#connect();
  }

  async #load(): Promise<void> {
    this.#generation += 1;
    const generation = this.#generation;
    /** 没有用上的新实例，或换下的旧实例；离开时释放。 */
    let unused: Simulation | undefined;
    try {
      const simulation = await Simulation.create(pressed(this.#vehicles), this.#readSeed());
      unused = simulation;
      for (let done = 0; done < WARM_UP_TICKS; done += 100) {
        if (generation !== this.#generation) return;
        simulation.advance(100);
        await nextFrame();
      }
      if (generation !== this.#generation) return;
      unused = this.#simulation;
      this.#simulation = simulation;
      this.#street ??= new Street(this.#canvas, simulation.scene);
      this.#followed = undefined;
      this.#brakes.clear();
      this.#pending = 0;
      this.#current = simulation.frame();
      this.#previous = this.#current;
      this.#root.dataset['state'] = 'live';
      this.#status.textContent = '';
      this.#refresh();
      this.#runClock();
    } catch (error) {
      if (generation === this.#generation) this.#fail(error);
    } finally {
      unused?.dispose();
    }
  }

  /** 停在静态图上，不自动重试；其余内容不受影响。 */
  #fail(error: unknown): void {
    console.error(error);
    this.#simulation?.dispose();
    this.#simulation = undefined;
    this.#current = undefined;
    this.#runClock();
    this.#root.dataset['state'] = 'failed';
    this.#progress.textContent = '';
    this.#status.textContent = strings.failed;
  }

  #connect(): void {
    this.#play.addEventListener('click', () => this.#setPlaying(!this.#playing));
    this.#setPlaying(this.#playing);
    prefersStill.addEventListener('change', () => {
      if (prefersStill.matches) this.#setPlaying(false);
    });
    onChoice(element(this.#root, '[data-part="speed"]', HTMLElement), (value) => {
      this.#speed = value;
    });
    onChoice(this.#vehicles, () => void this.#load());
    this.#seed.addEventListener('change', () => void this.#load());
    this.#home.addEventListener('click', () => {
      this.#followed = undefined;
      this.#street?.goHome();
      this.#refresh();
    });
    element(this.#root, '[data-part="follow"]', HTMLButtonElement).addEventListener('click', () => {
      this.#followed = this.#nextCar();
      const car = this.#current?.cars.find(({ id }) => id === this.#followed);
      if (car && !this.#playing) this.#street?.lookAt(car);
      this.#refresh();
    });
    this.#connectCanvas();
    onVisibility(this.#canvas, (visible) => {
      this.#visible = visible;
      this.#runClock();
    });
    new ResizeObserver(() => {
      this.#street?.resize();
      this.#refresh();
    }).observe(this.#canvas);
    matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => this.#refresh());
  }

  #connectCanvas(): void {
    const canvas = this.#canvas;
    let start: { x: number; y: number } | undefined;
    let dragged = false;
    canvas.addEventListener('pointerdown', (event) => {
      if (event.button !== 0) return;
      start = { x: event.clientX, y: event.clientY };
      dragged = false;
      canvas.setPointerCapture(event.pointerId);
    });
    canvas.addEventListener('pointermove', (event) => {
      if (!start) return;
      const [right, down] = [event.clientX - start.x, event.clientY - start.y];
      if (!dragged && Math.hypot(right, down) < 6) return;
      dragged = true;
      start = { x: event.clientX, y: event.clientY };
      this.#pan(right, down);
    });
    canvas.addEventListener('pointercancel', () => {
      start = undefined;
    });
    canvas.addEventListener('pointerup', (event) => {
      const clicked = start && !dragged;
      start = undefined;
      if (!clicked || !this.#current) return;
      const { left, top } = canvas.getBoundingClientRect();
      const cars = this.#views(this.#current);
      this.#followed = this.#street?.pick(event.clientX - left, event.clientY - top, cars);
      this.#refresh();
    });
    canvas.addEventListener('keydown', (event) => {
      // 带修饰键的方向键是浏览器或读屏软件的快捷键。
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      const step = {
        ArrowLeft: [60, 0],
        ArrowRight: [-60, 0],
        ArrowUp: [0, 60],
        ArrowDown: [0, -60],
      }[event.key];
      if (!step) return;
      event.preventDefault();
      this.#pan(step[0] ?? 0, step[1] ?? 0);
    });
  }

  #pan(right: number, down: number): void {
    this.#followed = undefined;
    this.#street?.pan(right, down);
    this.#refresh();
  }

  #setPlaying(playing: boolean): void {
    this.#playing = playing;
    this.#play.textContent = playing ? strings.pause : strings.play;
    this.#runClock();
    // 暂停时显示停在哪一步，不等下一次更新。
    this.#refresh();
  }

  #runClock(): void {
    this.#clock.run(this.#playing && this.#visible && this.#simulation !== undefined);
  }

  #tick(elapsed: number): void {
    const simulation = this.#simulation;
    if (!simulation) return;
    this.#pending += (elapsed * this.#speed) / simulation.tickMs;
    if (this.#pending > MAX_TICKS_PER_FRAME) this.#pending = MAX_TICKS_PER_FRAME;
    const ticks = Math.floor(this.#pending);
    this.#pending -= ticks;
    try {
      if (ticks > 0) this.#advance(simulation, ticks);
    } catch (error) {
      this.#fail(error);
      return;
    }
    this.#followCar();
    this.#refresh();
  }

  /** 留下最后两拍的位姿，供两拍之间插值。 */
  #advance(simulation: Simulation, ticks: number): void {
    if (ticks > 1) {
      simulation.advance(ticks - 1);
      this.#previous = simulation.frame();
    } else {
      this.#previous = this.#current;
    }
    simulation.advance(1);
    this.#current = simulation.frame();
    const { tick } = this.#current;
    // 离开的车辆不会再用到自己的记录，到期就删。
    for (const [id, until] of this.#brakes) {
      if (until <= tick) this.#brakes.delete(id);
    }
    const speeds = new Map(this.#previous?.cars.map((car) => [car.id, car.speed]));
    for (const { id, speed } of this.#current.cars) {
      if ((speeds.get(id) ?? speed) - speed > BRAKING) {
        this.#brakes.set(id, tick + BRAKE_LIGHT_TICKS);
      }
    }
  }

  /** 按编号配对前后两拍；编号没有出现过的车辆不插值。 */
  #views(current: Frame): CarView[] {
    const earlier = new Map(this.#previous?.cars.map((car) => [car.id, car]));
    return current.cars.map((car) => ({
      car: between(earlier.get(car.id) ?? car, car, this.#pending),
      braking: car.speed < 0.3 || this.#brakes.has(car.id),
    }));
  }

  #refresh(): void {
    const [street, current] = [this.#street, this.#current];
    if (!street || !current) return;
    street.draw({ cars: this.#views(current), signals: current.signals, followed: this.#followed });
    const away = !street.atHome;
    this.#home.hidden = !away;
    this.#root.toggleAttribute('data-away', away);
    // 每秒更新几次就够，数字不必逐帧跳动。
    if (!this.#playing || Math.abs(current.tick - this.#shownTick) >= STATUS_TICKS) {
      this.#shownTick = current.tick;
      this.#progress.textContent = strings.progress(current.tick, current.cars.length);
    }
  }

  #followCar(): void {
    const car = this.#current?.cars.find(({ id }) => id === this.#followed);
    if (car) this.#street?.approach(car);
    else this.#followed = undefined;
  }

  /** 跟随按钮：离镜头最近、正在行驶的另一辆车。 */
  #nextCar(): number | undefined {
    const street = this.#street;
    if (!street) return undefined;
    return this.#current?.cars
      .filter(({ id, speed }) => id !== this.#followed && speed > 3)
      .sort((a, b) => street.distanceTo(a) - street.distanceTo(b))[0]?.id;
  }

  #readSeed(): number {
    const seed = Math.min(MAX_SEED, Math.max(0, Math.trunc(Number(this.#seed.value) || 0)));
    this.#seed.value = String(seed);
    return seed;
  }
}

function between(from: Car, to: Car, share: number): Car {
  const mix = (a: number, b: number): number => a + (b - a) * share;
  const [dx, dz] = [mix(from.dx, to.dx), mix(from.dz, to.dz)];
  const length = Math.hypot(dx, dz) || 1;
  return { ...to, x: mix(from.x, to.x), z: mix(from.z, to.z), dx: dx / length, dz: dz / length };
}
