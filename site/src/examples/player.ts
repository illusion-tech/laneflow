/**
 * 示例页的录屏。点了才下载，与页面同深浅；画面离开屏幕就暂停，同时只播放一段。播放时标出进行到哪
 * 一步、刚按下哪个键，点某一步从那里放起。
 */
import { element } from '../demo/page';
import { isDark, onThemeChange } from '../scripts/theme';

interface Press {
  readonly at: number;
  readonly key: string;
}

type State = 'loading' | 'playing' | 'paused' | 'ended' | 'failed';

/** 按键停留在画面上的时间，单位为秒。 */
const KEY_SHOWN = 1.1;
/** 各状态下，画面上的按钮用模板里的哪一段文字；其余状态不显示它。 */
const LABELS: Readonly<Partial<Record<State, string>>> = { playing: 'pause', paused: 'resume', ended: 'again' };

/** 全页正在播放的一段。 */
let playing: HTMLVideoElement | undefined;

function connect(player: HTMLElement): void {
  const stage = element(player, '[data-part="stage"]', HTMLElement);
  const key = element(player, '[data-part="key"]', HTMLElement);
  const toggle = element(player, '[data-part="toggle"]', HTMLButtonElement);
  /** 指向浅色与深色两段录屏的链接。 */
  const clips = [...player.querySelectorAll<HTMLAnchorElement>('[data-part="clip"]')];
  const steps = [...player.querySelectorAll<HTMLButtonElement>('[data-part="step"]')];
  const starts = steps.map((step) => Number(step.dataset['at']));
  const presses = JSON.parse(player.dataset['presses'] ?? '[]') as readonly Press[];
  let video: HTMLVideoElement | undefined;
  let frame = 0;

  const show = (state: State): void => {
    player.dataset['state'] = state;
    const label = LABELS[state];
    toggle.hidden = !label;
    if (!label) return;
    toggle.ariaLabel = toggle.dataset[label] ?? '';
    // 刚按下的链接随即隐藏，键盘的焦点交给接替它的按钮。
    if (clips.some((clip) => clip === document.activeElement)) toggle.focus({ preventScroll: true });
  };

  const draw = (): void => {
    cancelAnimationFrame(frame);
    if (!video) return;
    const now = video.currentTime;
    const ends = [...starts.slice(1), video.duration];
    steps.forEach((step, index) => {
      const [from = 0, to = 0] = [starts[index], ends[index]];
      step.style.setProperty('--done', String(Math.min(Math.max((now - from) / (to - from), 0), 1)));
      step.ariaCurrent = now >= from && now < to ? 'step' : null;
    });
    const pressed = presses.findLast(({ at }) => at <= now && now < at + KEY_SHOWN);
    if (pressed) key.textContent = pressed.key;
    key.toggleAttribute('data-shown', Boolean(pressed));
    if (!video.paused) frame = requestAnimationFrame(draw);
  };

  /** 浏览器可能拒绝播放，例如手机的省电模式。画面停在原处，访客可以再按一次。 */
  const play = (target: HTMLVideoElement): void => {
    target.play().catch((error: unknown) => {
      const isRefused = error instanceof DOMException && error.name === 'NotAllowedError';
      if (isRefused && target === video) show('paused');
    });
  };

  /** 载入与页面同深浅的一段。`at` 省略时接着原来的一段；它先留在下面，新的一段有了画面再移走。 */
  const load = (at?: number): void => {
    const before = video;
    const next = document.createElement('video');
    next.src = clips[isDark() ? 1 : 0]?.href ?? '';
    next.muted = true;
    next.playsInline = true;
    next.addEventListener('loadedmetadata', () => {
      next.currentTime = at ?? before?.currentTime ?? 0;
    });
    next.addEventListener('seeked', () => {
      next.dataset['ready'] = '';
      before?.pause();
      before?.remove();
      draw();
    });
    next.addEventListener('play', () => {
      if (playing !== next) playing?.pause();
      playing = next;
    });
    next.addEventListener('playing', () => {
      if (next !== video) return;
      show('playing');
      draw();
    });
    next.addEventListener('pause', () => {
      if (next === video) show(next.ended ? 'ended' : 'paused');
    });
    next.addEventListener('error', () => {
      if (next !== video) return;
      next.remove();
      before?.remove();
      video = undefined;
      for (const clip of clips) {
        element(clip, '[data-part="label"]', HTMLElement).textContent = clip.dataset['failed'] ?? '';
      }
      show('failed');
    });
    video = next;
    stage.append(next);
    if (!before) show('loading');
    if (!before?.paused) play(next);
  };

  const playFrom = (at: number): void => {
    if (!video) return load(at);
    video.currentTime = at;
    play(video);
  };

  const turn = (): void => {
    if (!video) return;
    if (video.ended) playFrom(0);
    else if (video.paused) play(video);
    else video.pause();
  };

  for (const clip of clips) {
    clip.addEventListener('click', (event) => {
      if (event.ctrlKey || event.metaKey || event.shiftKey) return;
      event.preventDefault();
      if (!video) load(0);
    });
  }
  steps.forEach((step, index) => {
    step.disabled = false;
    step.addEventListener('click', () => playFrom(starts[index] ?? 0));
  });
  toggle.addEventListener('click', turn);
  stage.addEventListener('click', (event) => {
    if (event.target instanceof HTMLVideoElement) turn();
  });
  onThemeChange(() => {
    if (video) load();
  });
  new IntersectionObserver(([entry]) => {
    if (!entry?.isIntersecting) video?.pause();
  }).observe(stage);
}

for (const player of document.querySelectorAll<HTMLElement>('[data-part="player"]')) connect(player);
