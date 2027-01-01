/** 引力波随时间的变化。首屏的街景与其他页面使用同一组数值。 */

/** 整个过程的时长，单位为秒；期间滚动页面会加快结束。 */
export const DURATION = 1.9;
export const HURRIED = 5;

export interface Span {
  /** 波浪的圆心与画面的大小，单位为 CSS 像素。 */
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

export interface Front {
  readonly radius: number;
  /** 波前的宽度。 */
  readonly band: number;
  readonly beat: number;
  /** 引力把画面拉动的距离，与它影响的范围。 */
  readonly pull: number;
  readonly reach: number;
}

function smooth(from: number, to: number, value: number): number {
  const share = Math.min(1, Math.max(0, (value - from) / (to - from)));
  return share * share * (3 - 2 * share);
}

/** `share` 是已经过去的时间在整个过程中的比例。 */
export function frontAt(share: number, { x, y, width, height }: Span): Front {
  const farthest = Math.hypot(Math.max(x, width - x), Math.max(y, height - y));
  const band = Math.max(260, height * 0.62);
  const eased = share < 0.5 ? 2 * share * share : 1 - 2 * (1 - share) ** 2;
  const strongest = Math.min(116, 0.075 * Math.hypot(width, height));
  return {
    radius: (share + (eased - share) * 0.6) * (farthest + band * 1.2),
    band,
    beat: share * 5,
    // 引力开始时迅速聚起，之后随波浪远去一直减弱，中途不回弹。
    pull: strongest * smooth(0, 0.2, share) * (1 - smooth(0.45, 1, share)),
    reach: Math.max(120, height * 0.2),
  };
}
