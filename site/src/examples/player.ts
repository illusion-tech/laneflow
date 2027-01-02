/**
 * 示例页的录屏。点了才下载，与页面同深浅；画面离开屏幕就暂停，同时只播放一段。播放时标出进行到哪
 * 一步、刚按下哪个键，点某一步从那里放起；画面不在屏幕上时，先滚回来再放。
 */
import { element, prefersStill } from '../demo/page';
import { onLanguageChange } from '../scripts/language';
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

/** 两段的位置相差不超过这么多秒，看不出接替。录屏每张画面放 0.032 秒。 */
const ALIGNED = 0.05;

/** 全页正在播放的一段。 */
let playing: HTMLVideoElement | undefined;

/** 移走一段录屏，没有下载完的不再下载。 */
function drop(clip: HTMLVideoElement | undefined): void {
  if (!clip) return;
  clip.pause();
  clip.removeAttribute('src');
  clip.load();
  clip.remove();
}

function connect(player: HTMLElement): void {
  const stage = element(player, '[data-part="stage"]', HTMLElement);
  const key = element(player, '[data-part="key"]', HTMLElement);
  const name = element(key, 'span', HTMLElement);
  const toggle = element(player, '[data-part="toggle"]', HTMLButtonElement);
  /** 指向浅色与深色两段录屏的链接。 */
  const clips = [...player.querySelectorAll<HTMLAnchorElement>('[data-part="clip"]')];
  const steps = [...player.querySelectorAll<HTMLButtonElement>('[data-part="step"]')];
  const starts = steps.map((step) => Number(step.dataset['at']));
  const presses = JSON.parse(player.dataset['presses'] ?? '[]') as readonly Press[];
  /** 已经有画面的一段。 */
  let shown: HTMLVideoElement | undefined;
  /** 正在载入的一段，有了画面就接替 `shown`。 */
  let coming: HTMLVideoElement | undefined;
  /** 还没有画面时，访客最后选中的位置，单位为秒。 */
  let chosen = 0;
  /** 访客要它放着。画面还没有载入，或正在滚回屏幕时，也以它为准。 */
  let isWanted = false;
  let isVisible = false;
  let hasFailed = false;
  let frame = 0;

  /** 控件此刻操作的一段：换外观时，新的一段有画面之前仍是原来的。 */
  const active = (): HTMLVideoElement | undefined => shown ?? coming;
  const position = (): number => shown?.currentTime ?? chosen;

  /** 模板里的文字随页面换语言，由脚本选用的要重新写入。 */
  const write = (): void => {
    const label = LABELS[player.dataset['state'] as State];
    if (label) toggle.ariaLabel = toggle.dataset[label] ?? '';
    if (!hasFailed) return;
    for (const clip of clips) {
      element(clip, '[data-part="label"]', HTMLElement).textContent = clip.dataset['failed'] ?? '';
    }
  };

  const show = (state: State): void => {
    player.dataset['state'] = state;
    write();
    toggle.hidden = !LABELS[state];
    if (toggle.hidden) return;
    // 刚按下的链接随即隐藏，键盘的焦点交给接替它的按钮。
    if (clips.some((clip) => clip === document.activeElement)) toggle.focus({ preventScroll: true });
  };

  const draw = (): void => {
    cancelAnimationFrame(frame);
    if (!shown) return;
    const now = shown.currentTime;
    const ends = [...starts.slice(1), shown.duration];
    steps.forEach((step, index) => {
      const [from = 0, to = 0] = [starts[index], ends[index]];
      step.style.setProperty('--done', String(Math.min(Math.max((now - from) / (to - from), 0), 1)));
      step.ariaCurrent = now >= from && now < to ? 'step' : null;
    });
    const pressed = presses.findLast(({ at }) => at <= now && now < at + KEY_SHOWN);
    if (pressed) name.textContent = pressed.key;
    key.toggleAttribute('data-shown', Boolean(pressed));
    if (!shown.paused) frame = requestAnimationFrame(draw);
  };

  /** 浏览器可能拒绝播放，例如手机的省电模式。画面停在原处，访客可以再按一次。 */
  const play = (clip: HTMLVideoElement): void => {
    clip.play().catch((error: unknown) => {
      const isRefused = error instanceof DOMException && error.name === 'NotAllowedError';
      if (!isRefused || clip !== active()) return;
      isWanted = false;
      show('paused');
    });
  };

  const fail = (): void => {
    chosen = position();
    isWanted = false;
    drop(shown);
    drop(coming);
    shown = coming = undefined;
    hasFailed = true;
    show('failed');
  };

  /** 载入与页面同深浅的一段，接着现在的位置。 */
  const load = (): void => {
    drop(coming);
    coming = undefined;
    const source = clips[isDark() ? 1 : 0]?.href ?? '';
    if (shown) shown.playbackRate = 1;
    // 外观换过去又换回来，原来的一段还在。
    if (shown?.src === source) return;
    const clip = document.createElement('video');
    clip.src = source;
    clip.muted = true;
    clip.playsInline = true;
    clip.addEventListener('loadedmetadata', () => {
      if (clip === coming) clip.currentTime = position();
    });
    clip.addEventListener('seeked', () => {
      // 载入期间又选了别的位置时，等最后一次跳转完成。
      if (clip !== coming || clip.seeking) return;
      const before = shown;
      // 等数据的时候原来的一段还在往前放。让它停在这一刻，新的一段跳到同一处再接替。
      if (before?.playbackRate && Math.abs(before.currentTime - clip.currentTime) > ALIGNED) {
        before.playbackRate = 0;
        clip.currentTime = before.currentTime;
        return;
      }
      shown = clip;
      coming = undefined;
      clip.dataset['ready'] = '';
      drop(before);
      if (isWanted && isVisible) play(clip);
      draw();
    });
    clip.addEventListener('play', () => {
      if (playing !== clip) playing?.pause();
      playing = clip;
    });
    clip.addEventListener('playing', () => {
      if (clip !== active()) return;
      show('playing');
      draw();
    });
    clip.addEventListener('pause', () => {
      if (clip !== active() || !clip.paused) return;
      isWanted = false;
      show(clip.ended ? 'ended' : 'paused');
    });
    clip.addEventListener('error', () => {
      if (clip === coming || clip === shown) fail();
    });
    coming = clip;
    stage.append(clip);
    if (shown) return;
    show('loading');
    // 手机可能只允许在点击的当时开始播放，不等下载完成。
    if (isWanted && isVisible) play(clip);
  };

  /** 开始或接着播放。画面不在屏幕上时先滚回来，看得到之后由下面的观察器开始。 */
  const start = (): void => {
    isWanted = true;
    stage.scrollIntoView({ block: 'nearest', behavior: prefersStill.matches ? 'auto' : 'smooth' });
    const clip = active();
    if (!clip) load();
    else if (isVisible) play(clip);
  };

  const playFrom = (at: number): void => {
    chosen = at;
    for (const clip of [shown, coming]) {
      if (clip && clip.readyState >= HTMLMediaElement.HAVE_METADATA) clip.currentTime = at;
    }
    start();
  };

  const turn = (): void => {
    const clip = active();
    // 按钮写着重播就从头放，不看 `ended`：放完后换外观，接替的一段可能还差一张画面才到结尾。
    if (player.dataset['state'] === 'ended') playFrom(0);
    else if (clip?.paused) start();
    else clip?.pause();
  };

  for (const clip of clips) {
    clip.addEventListener('click', (event) => {
      if (event.ctrlKey || event.metaKey || event.shiftKey) return;
      event.preventDefault();
      if (!active()) start();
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
    if (active()) load();
  });
  onLanguageChange(write);
  new IntersectionObserver((changes) => {
    // 页面忙时一次收到几个变化，以最后一个为准。
    isVisible = changes.at(-1)?.isIntersecting ?? false;
    const clip = active();
    if (!isVisible) clip?.pause();
    else if (isWanted && clip?.paused) play(clip);
  }).observe(stage);
}

for (const player of document.querySelectorAll<HTMLElement>('[data-part="player"]')) connect(player);
