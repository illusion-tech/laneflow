/** 首页脚本的入口。没有脚本时，文字、导航与静态图仍然完整可读。 */
import { DigestCheck } from './check';
import { Hero } from './hero';
import { element, nextFrame } from './page';
import { strings } from './strings';

/** 先让浏览器画出首屏，再下载演示。 */
async function start(): Promise<void> {
  await nextFrame();
  await nextFrame();
  new DigestCheck(element(document, '[data-demo="check"]', HTMLElement)).start();
  await new Hero(element(document, '[data-demo="hero"]', HTMLElement)).start();
}

function connectCopyButton(): void {
  const button = element(document, '[data-part="copy"]', HTMLButtonElement);
  const text = element(document, '[data-part="commands"]', HTMLElement);
  const label = button.textContent;
  button.hidden = false;
  button.addEventListener('click', () => {
    navigator.clipboard.writeText(text.textContent.trim()).then(
      () => (button.textContent = strings.copied),
      () => (button.textContent = strings.copyFailed),
    );
    setTimeout(() => (button.textContent = label), 1_600);
  });
}

connectCopyButton();
void start();
