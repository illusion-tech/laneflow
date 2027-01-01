import { prefersStill } from './page';

/** 秒。 */
const TIME = 0.48;

/**
 * 跟随指针的数值。在滑杆上点按时，从原处平滑地移到指针所在的位置；移动期间指针继续拖动，终点随之改变，到位后紧跟
 * 指针。
 */
export class Glide {
  /** 终点。拖动时直接改写。 */
  target = 0;
  /** 开始时与终点的距离。 */
  #lag = 0;
  #elapsed = TIME;

  start(from: number, target: number): void {
    this.target = target;
    this.#lag = from - target;
    this.#elapsed = prefersStill.matches ? TIME : 0;
  }

  stop(): void {
    this.#elapsed = TIME;
  }

  get isMoving(): boolean {
    return this.#elapsed < TIME;
  }

  step(seconds: number): number {
    this.#elapsed = Math.min(TIME, this.#elapsed + seconds);
    const share = this.#elapsed / TIME;
    return this.target + this.#lag * (1 - share * share * (3 - 2 * share));
  }
}
