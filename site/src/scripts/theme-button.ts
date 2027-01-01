/** 页首的主题按钮。没有脚本时按钮不起作用，因此由样式隐藏。 */
import { setLanguageTransition } from './language';
import { connectThemeButton, isDark, setThemeTransition } from './theme';

const prefersStill = matchMedia('(prefers-reduced-motion: reduce)');
const buttons = document.querySelectorAll<HTMLElement>('[data-part="theme"]');

/** 引力波在页面显示之后才下载；没有下载到时直接切换。 */
async function loadWave(): Promise<void> {
  const { prepareImages, waveChange } = await import('../optics/wave');
  setThemeTransition('page', (toDark, button, apply) => {
    if (prefersStill.matches) return false;
    void waveChange(button, apply, toDark);
    return true;
  });
  setLanguageTransition('page', (link, apply) => {
    if (prefersStill.matches) apply();
    else void waveChange(link, apply);
    return true;
  });
  for (const button of buttons) {
    for (const type of ['pointerenter', 'focus']) {
      button.addEventListener(type, () => void prepareImages(!isDark()), { passive: true });
    }
  }
}

for (const button of buttons) connectThemeButton(button);
addEventListener('load', () => setTimeout(() => void loadWave().catch(console.warn), 200), { once: true });
