/** 时空图：一条东向车道上每辆车的位置随时间变化，红灯时段画在停止线旁。 */
import { RED, type Frame, type Scene } from './simulation';
import { strings } from './strings';

/** 画哪条车道：东向中间一条，两个路口都有停止线。 */
const LANE_Z = 5.25;
const LANE_TOLERANCE = 0.3;
/** 横轴之外，车道从 x = -400 米到 400 米。 */
const LANE_START = -400;
const LANE_METRES = 800;
const MARGIN = { left: 64, right: 14, top: 14, bottom: 38 };
const HOVER_RADIUS = 26;
/** 图上只标注持续这么久（秒）的红灯。 */
const LABELLED_RED_SECONDS = 8;
const FONT = '13.5px system-ui, sans-serif';

interface Sample {
  readonly time: number;
  readonly x: number;
  readonly speed: number;
}

interface Trace {
  readonly samples: Sample[];
}

interface Red {
  readonly from: number;
  to: number;
}

export interface Hover {
  readonly text: string;
  readonly left: number;
  readonly top: number;
}

export class Plot {
  readonly #canvas: HTMLCanvasElement;
  readonly #context: CanvasRenderingContext2D;
  readonly #colour: (name: string) => string;
  readonly #seconds: number;
  readonly #stops: readonly { readonly index: number; readonly x: number; readonly reds: Red[] }[];
  readonly #traces: Trace[] = [];
  #open = new Map<number, Trace>();
  #width = 0;
  #height = 0;
  #hover: { readonly trace: Trace; readonly sample: Sample } | undefined;

  constructor(canvas: HTMLCanvasElement, scene: Scene, seconds: number) {
    const context = canvas.getContext('2d');
    if (!context) throw new Error('浏览器没有提供二维画布');
    this.#canvas = canvas;
    this.#context = context;
    this.#seconds = seconds;
    this.#colour = (name) => resolveColour(canvas, name);
    this.#stops = scene.stopLines
      .map((line, index) => ({ ...line, index, reds: [] }))
      .filter((line) => line.dx > 0.9 && Math.abs(line.z - LANE_Z) < LANE_TOLERANCE)
      .sort((a, b) => a.x - b.x);
    this.resize();
  }

  resize(): void {
    const { width, height } = this.#canvas.getBoundingClientRect();
    const ratio = Math.min(devicePixelRatio || 1, 2);
    this.#width = width;
    this.#height = height;
    this.#canvas.width = Math.round(width * ratio);
    this.#canvas.height = Math.round(height * ratio);
    this.#context.setTransform(ratio, 0, 0, ratio, 0, 0);
  }

  /** 记录一次采样。车辆离开这条车道后，它的线到此为止。 */
  record(frame: Frame, time: number): void {
    const open = new Map<number, Trace>();
    for (const car of frame.cars) {
      if (car.dx < 0.99 || Math.abs(car.z - LANE_Z) > LANE_TOLERANCE) continue;
      let trace = this.#open.get(car.id);
      if (!trace) {
        trace = { samples: [] };
        this.#traces.push(trace);
      }
      trace.samples.push({ time, x: car.x, speed: car.speed });
      open.set(car.id, trace);
    }
    this.#open = open;
    for (const { index, reds } of this.#stops) {
      if (frame.signals[index] !== RED) continue;
      const last = reds.at(-1);
      if (last && time - last.to < 0.2) last.to = time;
      else reds.push({ from: time, to: time });
    }
  }

  draw(): void {
    if (this.#width === 0) return;
    const context = this.#context;
    context.clearRect(0, 0, this.#width, this.#height);
    context.font = FONT;
    this.#drawAxes();
    context.lineJoin = 'round';
    const line = this.#colour('--trace');
    for (const trace of this.#traces) this.#drawTrace(trace, line, 1.7);
    if (this.#hover) {
      this.#drawTrace(this.#hover.trace, this.#colour('--panel'), 6);
      this.#drawTrace(this.#hover.trace, this.#colour('--accent'), 3);
    }
    this.#stops.forEach(({ x, reds }, junction) => this.#drawReds(x, reds, junction));
    if (this.#hover) {
      const { time, x } = this.#hover.sample;
      context.fillStyle = this.#colour('--accent');
      context.beginPath();
      context.arc(this.#left(time), this.#top(x), 5, 0, Math.PI * 2);
      context.fill();
    }
  }

  /** 高亮离指针最近的一辆车，返回提示文字与位置。 */
  hover(x: number, y: number): Hover | undefined {
    let nearest = HOVER_RADIUS;
    this.#hover = undefined;
    for (const trace of this.#traces) {
      for (const sample of trace.samples) {
        const distance = Math.hypot(this.#left(sample.time) - x, this.#top(sample.x) - y);
        if (distance < nearest) {
          nearest = distance;
          this.#hover = { trace, sample };
        }
      }
    }
    this.draw();
    if (!this.#hover) return undefined;
    const { time, x: position, speed } = this.#hover.sample;
    return {
      text: strings().sample(time, Math.round(position - LANE_START), Math.round(speed * 3.6)),
      left: this.#left(time),
      top: this.#top(position),
    };
  }

  clearHover(): void {
    this.#hover = undefined;
    this.draw();
  }

  #left(time: number): number {
    return MARGIN.left + ((this.#width - MARGIN.left - MARGIN.right) * time) / this.#seconds;
  }

  #top(x: number): number {
    const height = this.#height - MARGIN.top - MARGIN.bottom;
    return this.#height - MARGIN.bottom - (height * (x - LANE_START)) / LANE_METRES;
  }

  #drawAxes(): void {
    const context = this.#context;
    context.lineWidth = 1;
    context.strokeStyle = this.#colour('--line');
    context.fillStyle = this.#colour('--soft');
    context.textAlign = 'right';
    context.textBaseline = 'middle';
    for (let metres = 0; metres <= LANE_METRES; metres += 200) {
      const y = this.#top(LANE_START + metres);
      context.beginPath();
      context.moveTo(MARGIN.left, y);
      context.lineTo(this.#width - MARGIN.right, y);
      context.stroke();
      context.fillText(strings().metres(metres), MARGIN.left - 10, y);
    }
    context.textBaseline = 'top';
    const step = this.#width < 560 ? 24 : 12;
    for (let seconds = 0; seconds <= this.#seconds; seconds += step) {
      context.textAlign = seconds === 0 ? 'left' : seconds === this.#seconds ? 'right' : 'center';
      context.fillText(strings().seconds(seconds), this.#left(seconds), this.#height - MARGIN.bottom + 12);
    }
  }

  #drawTrace({ samples }: Trace, colour: string, width: number): void {
    const context = this.#context;
    context.strokeStyle = colour;
    context.lineWidth = width;
    context.beginPath();
    samples.forEach(({ time, x }, index) =>
      index === 0
        ? context.moveTo(this.#left(time), this.#top(x))
        : context.lineTo(this.#left(time), this.#top(x)),
    );
    context.stroke();
  }

  #drawReds(x: number, reds: readonly Red[], junction: number): void {
    const context = this.#context;
    const y = this.#top(x);
    context.strokeStyle = this.#colour('--stop');
    context.lineWidth = 5;
    context.beginPath();
    for (const { from, to } of reds) {
      context.moveTo(this.#left(from), y);
      context.lineTo(this.#left(to), y);
    }
    context.stroke();
    const labelled = reds.find(({ from, to }) => to - from > LABELLED_RED_SECONDS);
    if (!labelled) return;
    const text = strings().redLight(junction);
    const left = this.#left(labelled.from);
    context.textAlign = 'left';
    context.textBaseline = 'bottom';
    context.fillStyle = this.#colour('--panel');
    context.fillRect(left + 2, y - 25, context.measureText(text).width + 8, 19);
    context.fillStyle = this.#colour('--ink');
    context.fillText(text, left + 6, y - 7);
  }
}

/** 画布不认识 CSS 变量，借元素的 `color` 取得当前主题下的实际颜色。 */
function resolveColour(canvas: HTMLCanvasElement, name: string): string {
  canvas.style.color = `var(${name})`;
  return getComputedStyle(canvas).color;
}
