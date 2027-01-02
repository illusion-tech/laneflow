/**
 * 窄屏的菜单：按钮的玻璃向下抛出，胀开成菜单；收起时缩回按钮。菜单的打开、收起与焦点仍由浏览器的弹出层
 * 处理，这里只画玻璃；背后的画面或文字失效时，交还给样式绘制，菜单保持原样。
 */
import { finishWave } from './wave';
import { hasSystemColors, onSystemColors, prefersStill } from '../demo/page';
import { onThemeChange } from '../scripts/theme';
import { Spring } from '../street/spring';
import { onPicture } from './css';
import { isLiveBehind, LIVE_SHARE } from './live';
import { type Box, Surface } from './surface';

/** 菜单的圆角。 */
const CORNER = 30;
/** 文字开始出现与完全出现时，菜单高度占最终高度的比例。 */
const WORDS = [0.55, 0.96] as const;
/** 标出当前一项的透镜的高度，与它到菜单两侧的距离。 */
const ROW = 46;
const INSET = 12;

/** 抛出时先拉长再变宽；收起时四边一起回去。 */
type Side = 'x' | 'y' | 'width' | 'height';
type Feel = Readonly<Record<Side, readonly [stiffness: number, damping: number]>>;
const OPENING: Feel = { x: [150, 21], y: [170, 17.5], width: [150, 19], height: [185, 18.5] };
const CLOSING: Feel = { x: [330, 32], y: [330, 32], width: [330, 33], height: [330, 33] };
const SIDES: readonly Side[] = ['x', 'y', 'width', 'height'];

export class GlassMenu {
  readonly #menu: HTMLElement;
  readonly #button: HTMLElement;
  readonly #sheet = document.createElement('div');
  readonly #surface = new Surface();
  /** 中心的位置与大小。 */
  readonly #shape = { x: new Spring(0, 1, 1), y: new Spring(0, 1, 1), width: new Spring(0, 1, 1), height: new Spring(0, 1, 1) };
  readonly #lens = { y: new Spring(0, 240, 23), alpha: new Spring(0, 200, 28), lift: new Spring(0, 250, 25) };
  #isHeld = false;
  #isOpen = false;
  #hasFailed = false;
  /** 打开后的菜单。 */
  #panel: Box = { x: 0, y: 0, width: 0, height: 0 };
  #scrolled = 0;
  /** 画下文字时菜单自身的滚动位置。 */
  #readAt = 0;
  /** 背后的页面画好时的滚动位置；还没有画时为 `undefined`。 */
  #seenAt: number | undefined;
  /** 上一次画背后的页面用去的毫秒数，与下一次画它的定时器。 */
  #cost = 0;
  #pause = 0;
  #frame = 0;
  #last = 0;

  constructor(menu: HTMLElement, button: HTMLElement) {
    this.#menu = menu;
    this.#button = button;
    this.#sheet.className = 'menu-glass';
    this.#sheet.popover = 'manual';
    this.#sheet.ariaHidden = 'true';
    this.#sheet.append(this.#surface.canvas);
    button.parentElement?.append(this.#sheet);
    // 下载完成时菜单可能已经打开，这一次仍由样式绘制。
    if (!this.#isShown) menu.dataset['live'] = '';
    button.addEventListener('pointerdown', () => {
      if (!this.#isShown && this.#isUsable) this.#try(() => this.#look());
    });
    // 玻璃先于菜单打开，菜单的文字才会显示在它上面。
    button.addEventListener('click', () => {
      if (!this.#isShown && this.#isUsable && !this.#sheet.matches(':popover-open')) this.#sheet.showPopover();
    });
    menu.addEventListener('beforetoggle', ({ newState }) => (newState === 'open' ? this.#open() : this.#close()));
    menu.addEventListener('scroll', () => this.#wake(), { passive: true });
    for (const type of ['pointerover', 'pointerdown', 'pointerout', 'focusin'] as const) {
      menu.addEventListener(type, (event) => this.#mark(type === 'pointerout' ? null : event.target));
    }
    menu.addEventListener('pointerdown', () => this.#hold(true));
    for (const type of ['pointerup', 'pointercancel'] as const) addEventListener(type, () => this.#hold(false), { passive: true });
    // 按在首屏的滑块上时，浏览器不会收起弹出层。
    addEventListener('pointerdown', ({ target }) => {
      if (this.#isOpen && target instanceof Node && !menu.contains(target) && !button.contains(target)) menu.hidePopover();
    });
    addEventListener('scroll', this.#follow, { passive: true });
    addEventListener('resize', () => menu.hidePopover());
    onPicture(() => this.#renew());
    onThemeChange(() => this.#release());
    onSystemColors(() => this.#release());
  }

  get #isShown(): boolean {
    return this.#menu.matches(':popover-open');
  }

  get #isUsable(): boolean {
    return !prefersStill.matches && !hasSystemColors() && !this.#hasFailed;
  }

  /** 无法绘制时收起玻璃，菜单改由样式绘制。 */
  #try(run: () => void): void {
    try {
      run();
    } catch (error) {
      console.error(error);
      this.#hasFailed = true;
      this.#release();
    }
  }

  /** 撤去玻璃，按钮复原。打开着的菜单由样式绘制到收起为止，下次打开时再画玻璃。 */
  #release(): void {
    cancelAnimationFrame(this.#frame);
    this.#frame = 0;
    this.#isOpen = false;
    this.#rest();
    if (this.#isShown || !this.#isUsable) delete this.#menu.dataset['live'];
    else this.#menu.dataset['live'] = '';
  }

  /** 画下背后的页面。按下按钮时就画，松手后打开才不会停顿。 */
  #look(): void {
    const start = performance.now();
    const width = Math.min(innerWidth, 460);
    const area = { x: innerWidth - width, y: 0, width, height: Math.min(innerHeight, 560) };
    this.#surface.area = area;
    const { style } = this.#surface.canvas;
    style.left = `${area.x}px`;
    style.top = `${area.y}px`;
    style.width = `${area.width}px`;
    style.height = `${area.height}px`;
    const hidden = new Set<Element>([this.#menu, this.#sheet, this.#button]);
    this.#surface.look(area, (element) => hidden.has(element));
    this.#seenAt = scrollY;
    this.#cost = performance.now() - start;
  }

  /** 背后的页面变化之后重画它。 */
  #renew(): void {
    if (this.#seenAt === undefined) return;
    this.#try(() => {
      // 显存被收回后，文字也已经丢失，不能只补画背后的页面。
      if (this.#surface.isBlank) this.#release();
      else this.#look();
    });
    this.#wake();
  }

  #open(): void {
    if (!this.#sheet.matches(':popover-open')) {
      delete this.#menu.dataset['live'];
      return;
    }
    finishWave();
    this.#menu.dataset['live'] = 'opening';
    this.#try(() => {
      if (this.#seenAt !== scrollY || this.#surface.isBlank) this.#look();
    });
    if (this.#hasFailed) return;
    const from = boxOf(this.#button);
    const wasMoving = this.#isOpen || this.#frame;
    this.#isOpen = true;
    this.#scrolled = scrollY;
    this.#button.dataset['thrown'] = '';
    requestAnimationFrame(() => {
      if (!this.#isOpen) return;
      this.#panel = boxOf(this.#menu);
      this.#try(() => this.#read());
      if (this.#hasFailed) return;
      if (!wasMoving) this.#each((spring, side) => spring.jump(centred(from)[side]));
      this.#each((spring, side) => {
        spring.tune(...OPENING[side]);
        spring.target = centred(this.#panel)[side];
      });
      // 按下时积蓄的劲道，让它先向下拉长。
      this.#shape.height.velocity = 900;
      this.#shape.y.velocity = 620;
      this.#lens.alpha.jump(0);
      this.#mark(null);
      this.#lens.y.jump(this.#lens.y.target);
      this.#wake();
    });
  }

  #close(): void {
    if (!this.#isOpen) {
      if (this.#isUsable) this.#menu.dataset['live'] = '';
      return;
    }
    this.#try(() => this.#refresh());
    if (this.#hasFailed) return;
    this.#isOpen = false;
    this.#menu.dataset['live'] = '';
    this.#each((spring, side) => {
      spring.tune(...CLOSING[side]);
      spring.target = centred(boxOf(this.#button))[side];
    });
    this.#wake();
  }

  /** 即将由画布显示文字时，画下此刻的样子，与可以点按的链接一致；菜单可能滚动过，也可能换了语言。 */
  #refresh(): void {
    if (this.#menu.dataset['live'] === 'open' || this.#menu.scrollTop !== this.#readAt) this.#read();
  }

  #read(): void {
    const { dataset } = this.#menu;
    // 隐去的文字要先显示出来才能画下。
    dataset['live'] = 'open';
    this.#surface.read(this.#panel, this.#menu);
    dataset['live'] = 'opening';
    this.#readAt = this.#menu.scrollTop;
  }

  /** 收回按钮之后，由按钮自己的玻璃接替。 */
  #rest(): void {
    delete this.#button.dataset['thrown'];
    if (this.#sheet.matches(':popover-open')) this.#sheet.hidePopover();
    this.#seenAt = undefined;
  }

  /** 透镜移到指向的一项；没有指向时在当前页上。 */
  #mark(target: EventTarget | null): void {
    const link = (target instanceof Element && target.closest('a')) || this.#menu.querySelector('[aria-current]');
    this.#lens.alpha.target = link ? 1 : 0;
    if (link instanceof HTMLElement) this.#lens.y.target = link.offsetTop + link.offsetHeight / 2;
    this.#wake();
  }

  #hold(isHeld: boolean): void {
    if (this.#isHeld === isHeld) return;
    this.#isHeld = isHeld;
    this.#wake();
  }

  /** 页面滚动时收起菜单，背后的画面跟着移动。 */
  readonly #follow = (): void => {
    if (this.#seenAt === undefined) return;
    this.#surface.shift(0, this.#seenAt - scrollY);
    this.#seenAt = scrollY;
    if (this.#isOpen && Math.abs(scrollY - this.#scrolled) > 24) this.#menu.hidePopover();
    this.#wake();
  };

  #each(run: (spring: Spring, side: Side) => void): void {
    for (const side of SIDES) run(this.#shape[side], side);
  }

  #wake(): void {
    if (this.#frame || this.#seenAt === undefined || !this.#sheet.matches(':popover-open')) return;
    this.#last = performance.now();
    this.#frame = requestAnimationFrame(this.#step);
  }

  readonly #step = (now: number): void => {
    this.#frame = 0;
    const seconds = Math.max(0, now - this.#last) / 1_000;
    this.#last = now;
    const springs = [...Object.values(this.#shape), ...Object.values(this.#lens)];
    // 换到另一项的途中与按住时，透镜浮起来。
    const { y: row, lift } = this.#lens;
    lift.target = this.#isHeld ? 1 : Math.abs(row.target - row.value) > 5 ? 0.9 : 0;
    for (const spring of springs) spring.step(seconds);
    const { x, y, width, height } = this.#shape;
    const isSettled = springs.every((spring) => Math.abs(spring.target - spring.value) < (spring === lift ? 2e-3 : 0.12) && Math.abs(spring.velocity) < 3);
    const isBack = !this.#isOpen && Math.abs(height.target - height.value) < 3 && Math.abs(y.target - y.value) < 3;
    if (isBack) {
      this.#rest();
      return;
    }
    this.#try(() => {
      // 显存被收回后，背后的画面与文字都已经丢失。
      if (this.#surface.isBlank) this.#release();
      else this.#draw(x.value, y.value, Math.max(12, width.value), Math.max(12, height.value));
    });
    if (this.#seenAt === undefined) return;
    clearTimeout(this.#pause);
    if (!isSettled) this.#frame = requestAnimationFrame(this.#step);
    else if (isLiveBehind([this.#menu])) this.#pause = window.setTimeout(() => this.#renew(), this.#cost / LIVE_SHARE);
  };

  #draw(x: number, y: number, width: number, height: number): void {
    const panel = this.#panel;
    const grown = height / panel.height;
    const spread = smooth(0.55, 1, width / panel.width);
    const radius = Math.min(width, height) / 2;
    const words = smooth(WORDS[0], WORDS[1], grown) * smooth(0.5, 0.9, width / panel.width);
    // 文字完全出现后交给浏览器显示，可以选中，也不会随画布变糊。
    const lift = Math.min(1, Math.max(0, this.#lens.lift.value)) * smooth(0.9, 1, words);
    const isShown = this.#isOpen && words > 0.995 && lift < 0.004;
    if (this.#isOpen) {
      if (isShown) this.#menu.dataset['live'] = 'open';
      else this.#refresh();
    }
    const scale = 1 + 0.07 * (1 - words);
    const middle = centred(panel);
    const [dx, dy] = [x - middle.x, y - middle.y];
    this.#surface.draw(
      [{ x: x - width / 2, y: y - height / 2, width, height, radius: radius + (Math.min(CORNER, radius) - radius) * spread, look: 'sheet' }],
      {
        x: panel.x + INSET - 4 * lift + dx,
        y: panel.y + this.#lens.y.value - (this.#isOpen ? this.#menu.scrollTop : this.#readAt) - (ROW + 8 * lift) / 2 + dy,
        width: panel.width - INSET * 2 + 8 * lift,
        height: ROW + 8 * lift,
        alpha: Math.max(0, this.#lens.alpha.value) * words,
        day: 0.35,
        night: 0.2,
        lift,
      },
      isShown ? undefined : { ...panel, x: panel.x + dx, y: panel.y + dy, alpha: words, blur: (1 - words) * 3.4, scale },
    );
  }
}

function boxOf(element: Element): Box {
  const { x, y, width, height } = element.getBoundingClientRect();
  return { x, y, width, height };
}

function centred({ x, y, width, height }: Box): Readonly<Record<Side, number>> {
  return { x: x + width / 2, y: y + height / 2, width, height };
}

function smooth(from: number, to: number, value: number): number {
  const share = Math.min(1, Math.max(0, (value - from) / (to - from)));
  return share * share * (3 - 2 * share);
}
