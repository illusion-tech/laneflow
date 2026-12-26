/** 首页脚本的入口。没有脚本时，文字、导航与静态画面仍然完整可读。 */
import { DigestCheck } from './check';
import { Hero } from './hero';
import { element, nextFrame } from './page';

/** 先让浏览器画出首屏，再下载演示。 */
async function start(): Promise<void> {
  await nextFrame();
  await nextFrame();
  new DigestCheck(element(document, '[data-demo="check"]', HTMLElement)).start();
  const hero = new Hero(element(document, '[data-demo="hero"]', HTMLElement));
  try {
    await hero.start();
  } catch (error) {
    hero.fail(error);
  }
}

// 首页的脚本已经执行。脚本可用原由 scripts/early.ts 标明，它没有下载到时在这里补上，首屏才会换成滚动的排版。
const { dataset } = document.documentElement;
dataset['scripted'] = '';
dataset['street'] = 'loading';
void start();
