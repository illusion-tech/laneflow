/** 逐帧计时。每次开始都重新取时间基准，停下期间经过的时间不计入。 */
export class FrameClock {
  readonly #onFrame: (elapsed: number) => void;
  #request: number | undefined;
  #then: number | undefined;

  constructor(onFrame: (elapsed: number) => void) {
    this.#onFrame = onFrame;
  }

  run(running: boolean): void {
    if (!running) {
      if (this.#request !== undefined) cancelAnimationFrame(this.#request);
      this.#request = undefined;
    } else if (this.#request === undefined) {
      this.#then = undefined;
      this.#request = requestAnimationFrame(this.#frame);
    }
  }

  readonly #frame = (now: number): void => {
    this.#request = requestAnimationFrame(this.#frame);
    const elapsed = now - (this.#then ?? now);
    this.#then = now;
    this.#onFrame(elapsed);
  };
}
