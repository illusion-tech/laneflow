/**
 * 在当前页面中换语言，不重新载入，模拟继续运行：取来另一种语言的页面，把两份原文不同的地方换过去。
 * 脚本写入的内容不在原文中，由各自的脚本更新，见 `onLanguageChange`。
 */
const root = document.documentElement;
/** 等待新语言字体的时长上限，单位为毫秒。超过后先用系统字体。 */
const FONT_WAIT = 3_000;

export function isChinese(): boolean {
  return root.lang.startsWith('zh');
}

/** 页面在当前地址换了语言时通知。 */
export function onLanguageChange(notify: () => void): void {
  let shown = root.lang;
  new MutationObserver(() => {
    if (root.lang === shown) return;
    shown = root.lang;
    notify();
  }).observe(root, { attributeFilter: ['lang'] });
}

/** `run` 执行 `apply`，可以加上过渡；返回假表示现在不能就地换，按普通链接打开。 */
export function connectLanguageLink(link: HTMLAnchorElement, run: (apply: () => void) => boolean): void {
  const pages = new Map<string, Promise<Document>>();
  const page = (path: string): Promise<Document> => {
    const known = pages.get(path) ?? open(path);
    pages.set(path, known);
    return known;
  };
  const prepare = async (): Promise<readonly [Document, Document]> => {
    const both = await Promise.all([page(location.pathname), page(link.pathname)]);
    const [from, to] = both;
    if (build(from) !== build(document) || build(to) !== build(document)) throw new Error('网站已经更新');
    const text = to.body.textContent;
    const wait = new Promise((resolve) => setTimeout(resolve, FONT_WAIT));
    await Promise.race([document.fonts.load('16px "LaneFlow Sans"', text), wait]);
    return both;
  };

  // 指向链接时先准备好，点击后通常不必等待。失败的情形在点击时处理。
  for (const type of ['pointerenter', 'touchstart', 'focus']) {
    link.addEventListener(type, () => void prepare().catch(() => pages.clear()), { passive: true });
  }
  link.addEventListener('click', (event) => {
    if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    if (link.ariaBusy) return;
    const { href } = link;
    link.ariaBusy = 'true';
    prepare()
      .then(([from, to]) =>
        run(() => {
          carry(root, from.documentElement, to.documentElement);
          history.replaceState(null, '', href);
        }),
      )
      .catch((error: unknown) => {
        console.warn(error);
        return false;
      })
      .then((isDone) => {
        link.ariaBusy = null;
        if (!isDone) location.assign(href);
      });
  });
}

async function open(path: string): Promise<Document> {
  const response = await fetch(path);
  if (!response.ok) throw new Error(`${path} 的应答为 ${response.status}`);
  return new DOMParser().parseFromString(await response.text(), 'text/html');
}

/** 页面属于哪一次构建：提交，以及用到的脚本与样式。 */
function build(page: Document): string {
  const parts = page.querySelectorAll('script[src], link[rel="stylesheet"], footer a[href*="/commit/"]');
  return [...parts].map((part) => part.getAttribute('src') ?? part.getAttribute('href')).join(' ');
}

/** 把 `from` 与 `to` 的差别写进 `live`。`live` 中已被脚本改写、与 `from` 不同的地方保持不变。 */
function carry(live: Element, from: Element, to: Element): void {
  for (const name of new Set([...from.getAttributeNames(), ...to.getAttributeNames()])) {
    const [before, after] = [from.getAttribute(name), to.getAttribute(name)];
    if (before === after || live.getAttribute(name) !== before) continue;
    if (after === null) live.removeAttribute(name);
    else live.setAttribute(name, after);
  }
  const [shown, old, fresh] = [[...live.childNodes], [...from.childNodes], [...to.childNodes]] as const;
  if (old.length !== fresh.length || !isAlike(old, fresh)) {
    // 折行方式不同的标题与段落，整段替换。
    if (shown.length === old.length && old.every((node, index) => node.isEqualNode(shown[index] ?? null))) {
      live.replaceChildren(...fresh.map((node) => document.importNode(node, true)));
    }
    return;
  }
  // 脚本可能在末尾添加了元素。
  if (!isAlike(old, shown)) return;
  old.forEach((node, index) => {
    const [own, next] = [shown[index], fresh[index]];
    if (own instanceof Element && node instanceof Element && next instanceof Element) carry(own, node, next);
    else if (own instanceof Text && next && own.data === node.nodeValue) own.data = next.nodeValue ?? '';
  });
}

/** `nodes` 中的每个节点是否都与 `others` 中同一位置的节点同类。 */
function isAlike(nodes: readonly Node[], others: readonly Node[]): boolean {
  return nodes.every((node, index) => node.nodeName === others[index]?.nodeName);
}
