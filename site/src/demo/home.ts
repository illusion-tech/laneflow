/** 首页脚本的入口。没有脚本时，文字、导航与静态图仍然完整可读。 */
import { DigestCheck } from './check';
import { Hero } from './hero';
import { element, nextFrame } from './page';

/** 先让浏览器画出首屏，再下载演示。 */
async function start(): Promise<void> {
  await nextFrame();
  await nextFrame();
  new DigestCheck(element(document, '[data-demo="check"]', HTMLElement)).start();
  await new Hero(element(document, '[data-demo="hero"]', HTMLElement)).start();
}

void start();
