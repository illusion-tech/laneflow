/**
 * 核对页面的重画（optics/paint.ts）：地址带有 `?painted` 时，按下 P 键，把重画的页面盖在原来的页面上，再按一次撤去。
 * 只在 `npm run dev` 中载入。
 */
import { loadBackdrops } from '../optics/css';
import { paint } from '../optics/paint';

let cover: HTMLCanvasElement | undefined;

async function toggle(): Promise<void> {
  if (cover) {
    cover.remove();
    cover = undefined;
    return;
  }
  await loadBackdrops(document.body);
  const canvas = document.createElement('canvas');
  const { clientWidth: width } = document.documentElement;
  paint(canvas, { x: 0, y: 0, width, height: innerHeight, ratio: devicePixelRatio });
  Object.assign(canvas.style, { position: 'fixed', inset: '0', zIndex: '99', width: `${width}px`, height: `${innerHeight}px` });
  document.body.append(canvas);
  cover = canvas;
}

if (new URLSearchParams(location.search).has('painted')) {
  addEventListener('keydown', ({ key }) => key.toLowerCase() === 'p' && void toggle());
}
