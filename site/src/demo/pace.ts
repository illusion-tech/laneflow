/** 把装载时较重的工作切成小段，段与段之间留给浏览器响应点按、滚动与绘制。 */

/** 一段连续工作的时长，单位为毫秒。不超过 48 毫秒时，访客感觉不到停顿。 */
const SHORTEST = 12;
const LONGEST = 48;

/** 在两步工作之间调用。这一段还没有用完时立即返回，否则先让出主线程。 */
export type Pause = () => Promise<void>;

/** 每一段与上一次让出的时间一样长：绘制较慢的设备上，装载仍能得到约一半的时间，不会迟迟不能完成。 */
export function pacer(): Pause {
  let started = performance.now();
  let slice = SHORTEST;
  return async () => {
    const ended = performance.now();
    if (ended - started < slice) return;
    await new Promise((resolve) => setTimeout(resolve));
    started = performance.now();
    slice = Math.min(Math.max(started - ended, SHORTEST), LONGEST);
  };
}
