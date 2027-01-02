/**
 * 单个时间步的慢放。车辆的位置取自真实的模拟（assets/board/steps.json，由 src/studio/ 生成），位移放大到看得清；
 * 线程的时间线只用于示意，长度不代表耗时。
 */
import recording from '../assets/board/steps.json';
import { Board, type BoardCar, type Spot } from '../board/board';
import { FrameClock } from '../demo/clock';
import { Glide } from '../demo/glide';
import { element, onChoice, onVisibility, prefersStill } from '../demo/page';
import { strings } from '../demo/strings';
import { onLanguageChange } from '../scripts/language';
import { onThemeChange } from '../scripts/theme';
import { BLOCKS, type Job, phaseAt, type Schedule, schedule, translate } from './schedule';

/** 每秒播放的长度，与 schedule.ts 的单位相同。 */
const SPEED = 3.1;
/** 提交之后停留的时间（秒），之后开始下一步。 */
const REST = 0.9;
/** 改变线程数时，时间线重新排列用的时间（秒）。 */
const REARRANGE = 0.7;
/** 车头越过停止线不到这么多米时，仍算停在线前。 */
const REACHED = 1;
const HEIGHT = { rows: 132, funnel: 44 } as const;

const [READ, PLAN, ARBITRATE, MOVE, COMMIT] = [0, 1, 2, 3, 4];

interface Car extends BoardCar {
  readonly block: number;
  readonly next: BoardCar;
  /** 前方的约束：前车的车尾或停止线。 */
  readonly limit: Spot | undefined;
}

interface Candidate {
  readonly car: Car;
  readonly isAdmitted: boolean;
}

interface State {
  readonly lights: readonly number[];
  readonly cars: readonly Car[];
  /** 等待裁决的车辆，按固定的次序。 */
  readonly candidates: readonly Candidate[];
}

const stops = recording.stops.map(([x = 0, z = 0, dx = 0, dz = 0]) => ({ x, z, dx, dz }));

const clamp = (value: number): number => Math.min(1, Math.max(0, value));
const ease = (value: number): number => value * value * (3 - 2 * value);
const mix = (from: number, to: number, share: number): number => from + (to - from) * share;

function carsOf(index: number): Map<number, BoardCar> {
  const rows = recording.states[index]?.cars ?? [];
  return new Map(
    rows.map(([id = 0, model = 0, x = 0, z = 0, dx = 1, dz = 0]) => [id, { id, model, x, z, dx, dz }] as const),
  );
}

function stateOf(index: number): State {
  const [now, after] = [carsOf(index), carsOf(index + 1)];
  const both = [...now.values()].filter(({ id }) => after.has(id)).sort((a, b) => a.z - b.z || a.x - b.x);
  const cars = both.map((car, order): Car => ({
    ...car,
    block: Math.floor((order * BLOCKS) / both.length),
    next: after.get(car.id) ?? car,
    limit: limitOf(car, both),
  }));
  // 排在停止线前第一位、即将驶入路口的车辆。
  const candidates = cars
    .filter((car) => stops.some((stop) => isAhead(car, stop, -REACHED, 26) && car.limit === stop))
    .sort((a, b) => a.id - b.id)
    .map((car) => ({ car, isAdmitted: Math.hypot(car.next.x - car.x, car.next.z - car.z) > 1.2 }));
  return { lights: recording.states[index]?.lights ?? [], cars, candidates };
}

/** 点在车辆正前方 `from` 到 `to` 米之间，且在同一条车道上。 */
function isAhead(car: BoardCar, { x, z }: Spot, from: number, to: number): boolean {
  const [dx, dz] = [x - car.x, z - car.z];
  const along = dx * car.dx + dz * car.dz;
  return along > from && along < to && Math.abs(dz * car.dx - dx * car.dz) < 1.2;
}

function limitOf(car: BoardCar, cars: readonly BoardCar[]): Spot | undefined {
  // 正在转向的车沿弧线行驶，直线量不出它与前车的距离。
  if (Math.max(Math.abs(car.dx), Math.abs(car.dz)) < 0.995) return undefined;
  const rears = cars
    .filter((other) => other.id !== car.id && isAhead(car, other, 1, 45) && other.dx * car.dx + other.dz * car.dz > 0.995)
    .map((other) => {
      const length = recording.lengths[other.model] ?? 5;
      return { x: other.x - other.dx * length, z: other.z - other.dz * length };
    });
  const lines = stops.filter((stop) => isAhead(car, stop, -REACHED, 45));
  const distance = ({ x, z }: Spot): number => Math.hypot(x - car.x, z - car.z);
  return [...rears, ...lines].sort((a, b) => distance(a) - distance(b))[0];
}

class Moment {
  readonly #board: Board;
  readonly #lanes: HTMLElement;
  readonly #context: CanvasRenderingContext2D;
  readonly #scrub: HTMLInputElement;
  readonly #play: HTMLButtonElement;
  readonly #items: readonly HTMLElement[];
  readonly #clock = new FrameClock((elapsed) => this.#frame(Math.min(0.1, elapsed / 1_000)));
  readonly #states = recording.states.slice(1).map((_, index) => stateOf(index));
  #state = 0;
  #schedule = schedule(4);
  #before: Schedule | undefined;
  #rearranged = REARRANGE;
  #at = 0;
  #rested = 0;
  #isHeld = false;
  /** 点按时间线或阶段之后，移到那里的过程。 */
  readonly #glide = new Glide();
  #isPlaying = !prefersStill.matches;
  #isVisible = false;
  #phase = -1;
  #width = 1;

  constructor(root: HTMLElement) {
    this.#lanes = element(root, '[data-part="lanes"]', HTMLElement);
    const context = element(this.#lanes, 'canvas', HTMLCanvasElement).getContext('2d');
    if (!context) throw new Error('浏览器没有提供二维画布');
    this.#context = context;
    this.#scrub = element(root, '[data-part="scrub"]', HTMLInputElement);
    this.#items = [...root.querySelectorAll<HTMLElement>('[data-part="phase"]')];
    this.#play = element(root, '[data-part="play"]', HTMLButtonElement);
    const tools = element(root, '[data-part="tools"]', HTMLElement);
    for (const part of [this.#lanes, tools]) part.hidden = false;
    root.dataset['live'] = '';
    this.#board = new Board(element(root, '.board', HTMLElement), () => this.#draw());
    this.#board.lengths = recording.lengths;
    this.#board.isPlain = true;

    this.#label();
    onLanguageChange(() => {
      this.#label();
      this.#draw();
    });
    this.#play.addEventListener('click', () => {
      this.#isPlaying = !this.#isPlaying;
      this.#label();
    });
    onChoice(element(tools, '[data-part="threads"]', HTMLElement), (count) => {
      const next = schedule(count);
      this.#glide.stop();
      this.#before = this.#schedule;
      this.#at = translate(this.#at, this.#schedule, next);
      this.#schedule = next;
      this.#rearranged = prefersStill.matches ? REARRANGE : 0;
      this.#draw();
    });
    const scrub = this.#scrub;
    // 按住期间的第一次改变从原处移过去，之后紧跟指针。
    let isFollowing = false;
    scrub.addEventListener('pointerdown', () => (this.#isHeld = true));
    for (const type of ['pointerup', 'pointercancel'] as const) {
      scrub.addEventListener(type, () => {
        this.#isHeld = false;
        isFollowing = false;
      });
    }
    scrub.addEventListener('input', () => {
      this.#moveTo(scrub.valueAsNumber * this.#schedule.end, isFollowing);
      isFollowing = this.#isHeld;
    });
    this.#items.forEach((item, phase) => {
      const button = element(item, 'button', HTMLButtonElement);
      button.disabled = false;
      button.addEventListener('click', () => this.#moveTo(this.#schedule.phases[phase]?.start ?? 0));
    });
    new ResizeObserver(() => this.#measure()).observe(this.#lanes);
    onThemeChange(() => this.#draw());
    // 暂停时也要用网页字体重画线程的编号。
    void document.fonts.ready.then(() => this.#draw());
    onVisibility(root, (isVisible) => {
      this.#isVisible = isVisible;
      this.#clock.run(isVisible);
      this.#markLive();
    });
    this.#measure();
  }

  /** 画面正在变化时，上面的玻璃每帧重画。 */
  #markLive(): void {
    const isMoving = this.#isVisible && (this.#isPlaying || this.#glide.isMoving || this.#rearranged < REARRANGE);
    for (const backdrop of [this.#lanes, this.#board.root]) backdrop.toggleAttribute('data-moving', isMoving);
  }

  #label(): void {
    const { pause, play } = strings();
    this.#play.ariaLabel = this.#isPlaying ? pause : play;
    this.#play.ariaPressed = String(this.#isPlaying);
  }

  #moveTo(at: number, isFollowing = false): void {
    if (isFollowing) this.#glide.target = at;
    else this.#glide.start(this.#at, at);
    this.#rested = 0;
    if (this.#glide.isMoving) return;
    this.#at = at;
    this.#draw();
  }

  #measure(): void {
    const ratio = Math.min(devicePixelRatio || 1, 2.5);
    const { canvas } = this.#context;
    this.#width = this.#lanes.clientWidth;
    canvas.width = Math.round(canvas.clientWidth * ratio);
    canvas.height = Math.round(canvas.clientHeight * ratio);
    this.#context.setTransform(ratio, 0, 0, ratio, 0, 0);
    this.#draw();
  }

  #frame(seconds: number): void {
    this.#markLive();
    if (!this.#isPlaying && !this.#glide.isMoving && this.#rearranged === REARRANGE) return;
    this.#rearranged = Math.min(REARRANGE, this.#rearranged + seconds);
    if (this.#glide.isMoving) this.#at = this.#glide.step(seconds);
    else if (this.#isPlaying && !this.#isHeld) this.#at = Math.min(this.#schedule.end, this.#at + seconds * SPEED);
    if (this.#at >= this.#schedule.end && this.#isPlaying && !this.#isHeld) {
      this.#rested += seconds;
      if (this.#rested >= REST) {
        this.#rested = 0;
        this.#at = 0;
        this.#state = (this.#state + 1) % this.#states.length;
      }
    }
    this.#draw();
  }

  #draw(): void {
    const phase = Math.max(0, phaseAt(this.#at, this.#schedule));
    if (phase !== this.#phase) {
      this.#phase = phase;
      this.#items.forEach((item, index) => item.toggleAttribute('data-current', index === phase));
    }
    this.#drawBoard(phase);
    this.#drawLanes(phase);
    if (!this.#isHeld) this.#scrub.value = String(this.#at / this.#schedule.end);
    this.#scrub.ariaValueText = this.#items[phase]?.querySelector('button')?.textContent.trim() ?? '';
  }

  /** 一项工作完成的比例。 */
  #done({ start, end }: Job): number {
    return clamp((this.#at - start) / (end - start));
  }

  #thread(index: number): string {
    return this.#board.colour(`--thread-${index + 1}`);
  }

  // ---- 路口

  #drawBoard(phase: number): void {
    const state = this.#states[this.#state];
    const board = this.#board;
    const context = board.clear();
    if (!state) return;
    const [ink, page] = [board.colour('--ink'), board.colour('--page')];
    const jobs = new Map(this.#schedule.jobs.map((job) => [job.phase * 100 + job.block, job] as const));
    const job = (of: number, block: number): Job | undefined => jobs.get(of * 100 + block);
    const share = (of: number, block: number): number => {
      const found = job(of, block);
      return found ? this.#done(found) : 0;
    };
    const committed = ease(share(COMMIT, 0));
    const shown = 1 - committed;

    // 裁决：冲突区。
    const arbitrated = share(ARBITRATE, 0);
    const isArbitrating = phase === ARBITRATE;
    const zone = isArbitrating ? Math.min(1, arbitrated * 8, (1 - arbitrated) * 8 + 0.25) : 0.25 * Number(phase > ARBITRATE) * shown;
    if (zone > 0) {
      context.beginPath();
      context.roundRect(-7, -10.5, 14, 21, 2);
      context.globalAlpha = 0.12 * zone;
      context.fillStyle = ink;
      context.fill();
      context.globalAlpha = 0.8 * zone;
      context.strokeStyle = ink;
      context.lineWidth = Math.max(0.16, 1.2 / board.metre);
      context.setLineDash([0.9, 0.9]);
      context.stroke();
      context.setLineDash([]);
    }
    context.globalAlpha = 1;
    board.signals(stops, state.lights);

    for (const car of state.cars) {
      const planned = share(PLAN, car.block);
      if (planned > 0 && car.limit && shown > 0) this.#drawLimit(car, car.limit, ease(planned), (phase > PLAN ? 0.55 : 1) * shown, job(PLAN, car.block), planned < 1);
    }
    for (const car of state.cars) {
      const moved = share(MOVE, car.block);
      if (moved <= 0) continue;
      const by = job(MOVE, car.block);
      board.outline(between(car, car.next, ease(moved)), this.#thread(by?.thread ?? 0), { alpha: shown, fill: 0.14 });
    }
    for (const car of state.cars) {
      board.car(between(car, car.next, committed));
      // 正在由哪个线程计算。
      for (const of of [READ, PLAN]) {
        const by = job(of, car.block);
        const now = by ? this.#done(by) : 0;
        if (!by || now <= 0 || (phase !== of && now >= 1)) continue;
        board.outline(car, this.#thread(by.thread), { alpha: now < 1 ? 1 : 0.5, fill: now < 1 ? 0.34 : 0 });
      }
      const read = share(READ, car.block);
      if (read > 0 && shown > 0) this.#drawPoint(between(car, car.next, committed), ease(read), shown, ink, page);
    }

    if (arbitrated > 0 && shown > 0 && phase >= ARBITRATE) {
      const { candidates } = state;
      const order = arbitrated * (candidates.length + 0.6);
      candidates.forEach(({ car, isAdmitted }, index) => {
        const progress = clamp(order - index);
        if (progress > 0) this.#drawVerdict(car, index + 1, isAdmitted, ease(progress), isArbitrating ? 1 : 0.9 * shown);
      });
    }
  }

  /** 读取：在车道上标出车头的位置。 */
  #drawPoint({ x, z }: Spot, share: number, alpha: number, ink: string, page: string): void {
    const { context } = this.#board;
    context.globalAlpha = alpha * share;
    context.beginPath();
    context.arc(x, z, 0.62 + 2 * (1 - share), 0, Math.PI * 2);
    context.fillStyle = page;
    context.fill();
    context.beginPath();
    context.arc(x, z, 0.38, 0, Math.PI * 2);
    context.fillStyle = ink;
    context.fill();
    context.globalAlpha = 1;
  }

  /** 规划：从车头量到前车的车尾或停止线。 */
  #drawLimit(car: Car, limit: Spot, share: number, alpha: number, job: Job | undefined, isNow: boolean): void {
    const { context, metre } = this.#board;
    const end = { x: mix(car.x, limit.x, share), z: mix(car.z, limit.z, share) };
    context.globalAlpha = alpha;
    context.strokeStyle = isNow || this.#phase === PLAN ? this.#thread(job?.thread ?? 0) : this.#board.colour('--ink');
    context.lineWidth = Math.max(0.2, 1.6 / metre);
    context.beginPath();
    context.moveTo(car.x, car.z);
    context.lineTo(end.x, end.z);
    context.moveTo(end.x - car.dz * 0.9, end.z + car.dx * 0.9);
    context.lineTo(end.x + car.dz * 0.9, end.z - car.dx * 0.9);
    context.stroke();
    context.globalAlpha = 1;
  }

  /** 裁决：编号是处理的次序，颜色是结果。 */
  #drawVerdict(car: Car, order: number, isAdmitted: boolean, share: number, alpha: number): void {
    const board = this.#board;
    const { context } = board;
    const { x, z } = board.middleOf(car);
    const radius = Math.max(1.5, 10 / board.metre) * (1.5 - 0.5 * share);
    const colour = board.colour(isAdmitted ? '--trace' : '--stop');
    board.outline(car, colour, { alpha: alpha * share, fill: 0.14 });
    context.globalAlpha = alpha * share;
    context.fillStyle = colour;
    context.beginPath();
    context.arc(x, z, radius, 0, Math.PI * 2);
    context.fill();
    context.fillStyle = board.colour('--page');
    context.font = `700 ${radius * 1.25}px 'LaneFlow Sans', system-ui, sans-serif`;
    context.textAlign = 'center';
    context.textBaseline = 'middle';
    context.fillText(String(order), x, z + radius * 0.08);
    context.globalAlpha = 1;
  }

  // ---- 时间线

  /** 时间线左侧给线程的编号留出位置，按一个线程时的长度排满整行。 */
  #drawLanes(phase: number): void {
    const context = this.#context;
    const { clientWidth: width, clientHeight: height } = context.canvas;
    context.clearRect(0, 0, width, height);
    const board = this.#board;
    const share = ease(this.#rearranged / REARRANGE);
    const [before, now] = [this.#before ?? this.#schedule, this.#schedule];
    const gutter = this.#gutter;
    const unit = (width - gutter - 2) / schedule(1).end;
    const rows = mix(before.threads, now.threads, share);
    const pitch = HEIGHT.rows / rows;
    const thick = Math.min(pitch * 0.72, 34);
    const [ink, soft, line] = [board.colour('--ink'), board.colour('--soft'), board.colour('--line')];
    const left = (time: number): number => gutter + time * unit;
    const middle = (row: number): number => pitch * (row + 0.5);

    // 每个线程一行。
    context.font = "600 13px 'LaneFlow Sans', system-ui, sans-serif";
    context.textBaseline = 'middle';
    for (let row = 0; row < Math.ceil(rows); row += 1) {
      context.globalAlpha = clamp(rows - row);
      context.fillStyle = line;
      context.beginPath();
      context.roundRect(gutter, middle(row) - thick / 2, width - gutter, thick, thick / 2);
      context.globalAlpha *= 0.5;
      context.fill();
      context.globalAlpha = clamp(rows - row);
      context.fillStyle = soft;
      context.textAlign = 'left';
      context.fillText(String(row + 1), 2, middle(row) + 1);
    }

    now.jobs.forEach((job, index) => {
      const old = before.jobs[index] ?? job;
      const [x0, x1] = [left(mix(old.start, job.start, share)), left(mix(old.end, job.end, share))];
      const y = middle(mix(old.thread, job.thread, share));
      const isSerial = job.phase === ARBITRATE || job.phase === COMMIT;
      const done = this.#done(job);
      const colour = isSerial ? ink : this.#thread(job.thread);
      const inset = Math.min(1, (x1 - x0) / 6);
      const box = [x0 + inset, y - thick / 2, Math.max(1.5, x1 - x0 - inset * 2), thick] as const;
      context.beginPath();
      context.roundRect(...box, Math.min(thick / 2, 7));
      context.fillStyle = colour;
      context.globalAlpha = 0.24;
      context.fill();
      if (done <= 0) return;
      context.save();
      context.clip();
      context.globalAlpha = 1;
      context.fillRect(box[0], box[1], box[2] * done, box[3]);
      context.restore();
    });

    // 全部完成的时刻。线程越多，它越靠左。
    const finish = left(mix(before.end, now.end, share));
    context.globalAlpha = 1;
    context.strokeStyle = ink;
    context.lineWidth = 1.5;
    context.beginPath();
    context.moveTo(finish + 7, 2);
    context.lineTo(finish + 7, HEIGHT.rows - 2);
    context.stroke();
    context.fillStyle = ink;
    context.textAlign = 'left';
    const label = this.#lanes.dataset['finished'] ?? '';
    if (finish + 20 + context.measureText(label).width < width) context.fillText(label, finish + 16, middle(0) + 1);

    // 每个阶段连到下方对应的说明。
    const [top, bottom] = [HEIGHT.rows + 4, HEIGHT.rows + HEIGHT.funnel];
    now.phases.forEach((span, index) => {
      const old = before.phases[index] ?? span;
      const [a, b] = [left(mix(old.start, span.start, share)), left(mix(old.end, span.end, share))];
      const column = (width + this.#columnGap) / now.phases.length;
      const [c, d] = [column * index, column * (index + 1) - this.#columnGap];
      const bend = (top + bottom) / 2;
      const isCurrent = index === phase;
      context.globalAlpha = isCurrent ? 1 : 0.45;
      context.fillStyle = line;
      context.beginPath();
      context.moveTo(a, top);
      context.bezierCurveTo(a, bend, c, bend, c, bottom);
      context.lineTo(d, bottom);
      context.bezierCurveTo(d, bend, b, bend, b, top);
      context.fill();
      context.fillStyle = isCurrent ? ink : line;
      context.fillRect(c, bottom - 3, d - c, 3);
      context.fillRect(a, top - 3, b - a, 3);
    });
    context.globalAlpha = 1;
    const at = left(this.#at);
    this.#lanes.style.setProperty('--at', `${at.toFixed(1)}px`);
    this.#lanes.style.setProperty('--from', `${gutter}px`);
    this.#lanes.style.setProperty('--length', `${(now.end * unit).toFixed(1)}px`);
  }

  get #gutter(): number {
    return 22;
  }

  get #columnGap(): number {
    return this.#width > 760 ? 28 : 6;
  }
}

function between(from: BoardCar, to: BoardCar, share: number): BoardCar {
  if (share <= 0) return from;
  const [dx, dz] = [mix(from.dx, to.dx, share), mix(from.dz, to.dz, share)];
  const length = Math.hypot(dx, dz) || 1;
  return { ...from, x: mix(from.x, to.x, share), z: mix(from.z, to.z, share), dx: dx / length, dz: dz / length };
}

for (const root of document.querySelectorAll<HTMLElement>('[data-part="moment"]')) new Moment(root);
