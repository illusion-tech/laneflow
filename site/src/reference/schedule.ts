/** 单步慢放的时间安排：五个阶段依次进行，可以并行的阶段分成许多块，空闲的线程依次领取。长度只用于示意。 */

/** 一个阶段：块数与每块的长度。只有一块的阶段由一个线程计算。 */
const PHASES = [
  { blocks: 8, length: 1.3 },
  { blocks: 8, length: 2.1 },
  { blocks: 1, length: 7 },
  { blocks: 8, length: 2.4 },
  { blocks: 1, length: 4 },
] as const;
/** 两个阶段之间的间隔。 */
const GAP = 0.9;
export const BLOCKS = 8;

export interface Job {
  readonly phase: number;
  readonly block: number;
  readonly thread: number;
  readonly start: number;
  readonly end: number;
}

export interface Span {
  readonly start: number;
  readonly end: number;
}

export interface Schedule {
  readonly threads: number;
  readonly jobs: readonly Job[];
  readonly phases: readonly Span[];
  readonly end: number;
}

/** 各块的用时略有出入，与实际的车流一样。 */
const unevenness = (phase: number, block: number): number => 0.78 + 0.44 * (((block * 7 + phase * 5) % 11) / 10);

export function schedule(threads: number): Schedule {
  const jobs: Job[] = [];
  const phases: Span[] = [];
  let now = 0;
  PHASES.forEach(({ blocks, length }, phase) => {
    const free = Array.from({ length: blocks === 1 ? 1 : threads }, () => now);
    for (let block = 0; block < blocks; block += 1) {
      const start = Math.min(...free);
      const thread = free.indexOf(start);
      const end = start + length * (blocks === 1 ? 1 : unevenness(phase, block));
      free[thread] = end;
      jobs.push({ phase, block, thread, start, end });
    }
    const end = Math.max(...free);
    phases.push({ start: now, end });
    now = end + GAP;
  });
  return { threads, jobs, phases, end: now - GAP };
}

/** 换成另一个线程数时，停在同一个阶段的同一处。 */
export function translate(at: number, from: Schedule, to: Schedule): number {
  const phase = phaseAt(at, from);
  const [a, b] = [from.phases[phase], to.phases[phase]];
  if (!a || !b) return 0;
  return b.start + ((b.end - b.start) * Math.min(at - a.start, a.end - a.start)) / (a.end - a.start);
}

export function phaseAt(at: number, { phases }: Schedule): number {
  return phases.findLastIndex(({ start }) => at >= start);
}
