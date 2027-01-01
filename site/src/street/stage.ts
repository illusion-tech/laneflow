/** 首屏模板中，街景脚本要用到的元素。模板见 home/Journey.astro。 */
import { element } from '../demo/page';

export interface Stage {
  /** 整段旅程，滚动它推动镜头。 */
  readonly journey: HTMLElement;
  /** 停留在窗口中的画面。 */
  readonly stage: HTMLElement;
  /** 画面上的全部界面。 */
  readonly interface: HTMLElement;
  /** 页首在画面之外，但显示在画面上方，与它一起绘制。 */
  readonly header: HTMLElement;
  readonly canvas: HTMLCanvasElement;
  readonly copies: readonly [HTMLElement, HTMLElement, HTMLElement];
  /** 第三段文字的三块，按路网图的位置排开。 */
  readonly plan: { readonly heading: HTMLElement; readonly text: HTMLElement; readonly readout: HTMLElement };
  readonly dock: HTMLElement;
  readonly hint: HTMLElement;
  readonly views: readonly HTMLButtonElement[];
  readonly vehicles: HTMLInputElement;
  /** 加载时显示进度的横条。 */
  readonly bar: HTMLElement;
  /** 跟随车辆的标签，`card` 是引线上方的玻璃。 */
  readonly tag: {
    readonly root: HTMLElement;
    readonly card: HTMLElement;
    readonly speed: HTMLElement;
    readonly heading: HTMLElement;
  };
  /** 路网图上的读数。 */
  readonly readout: {
    readonly speed: HTMLElement;
    readonly vehicle: HTMLElement;
    readonly position: HTMLElement;
    readonly heading: HTMLElement;
  };
}

/** 数字一直在变化的两张标签：跟随车辆的与路网图上的读数。 */
export const LIVE_LABELS = '[data-part="tag"], [data-part="readout"]';

export function findStage(journey: HTMLElement): Stage {
  const part = (name: string): HTMLElement => element(journey, `[data-part="${name}"]`, HTMLElement);
  const buttons = (group: HTMLElement): HTMLButtonElement[] => [...group.querySelectorAll('button')];
  return {
    journey,
    stage: part('stage'),
    interface: part('interface'),
    header: element(document, '[data-part="header"]', HTMLElement),
    canvas: element(journey, 'canvas', HTMLCanvasElement),
    copies: [part('model-copy'), part('street-copy'), part('plan-copy')],
    plan: { heading: part('plan-heading'), text: part('plan-text'), readout: part('readout') },
    dock: part('dock'),
    hint: part('hint'),
    views: buttons(part('views')),
    vehicles: element(journey, '[data-part="vehicles"]', HTMLInputElement),
    bar: part('bar'),
    tag: {
      root: part('tag'),
      card: part('tag-card'),
      speed: part('tag-speed'),
      heading: part('tag-heading'),
    },
    readout: {
      speed: part('readout-speed'),
      vehicle: part('readout-vehicle'),
      position: part('readout-position'),
      heading: part('readout-heading'),
    },
  };
}
