/** 会略微超过目标再回来的弹簧，用在应当像液体的部件上。 */
export class Spring {
  value: number;
  target: number;
  velocity = 0;
  #stiffness: number;
  #damping: number;

  constructor(value: number, stiffness: number, damping: number) {
    this.value = value;
    this.target = value;
    this.#stiffness = stiffness;
    this.#damping = damping;
  }

  /** 换一种手感，位置与速度不变。 */
  tune(stiffness: number, damping: number): void {
    this.#stiffness = stiffness;
    this.#damping = damping;
  }

  step(seconds: number): number {
    const longest = 0.008;
    for (let left = Math.min(seconds, 0.064); left > 0; left -= longest) {
      const step = Math.min(left, longest);
      const pull = (this.target - this.value) * this.#stiffness;
      this.velocity += (pull - this.velocity * this.#damping) * step;
      this.value += this.velocity * step;
    }
    return this.value;
  }

  jump(value: number): void {
    this.value = value;
    this.target = value;
    this.velocity = 0;
  }
}
