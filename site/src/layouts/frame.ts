/** 每个页面共用的导航与页脚文字。 */
import { repository, source, type Language } from '../links';

interface Link {
  readonly text: string;
  readonly href: string;
}

interface Frame {
  readonly lang: 'en' | 'zh-CN';
  readonly home: string;
  readonly skip: string;
  readonly label: string;
  /** 窄屏上打开导航的按钮，以及指向仓库的图标。 */
  readonly menu: string;
  readonly repository: string;
  readonly theme: string;
  readonly nav: readonly Link[];
  readonly license: string;
  readonly links: readonly Link[];
  /** 本页由哪个提交构建。 */
  readonly built: (commit: string) => string;
}

export const frame: Readonly<Record<Language, Frame>> = {
  en: {
    lang: 'en',
    home: '/',
    skip: 'Skip to content',
    label: 'Main',
    menu: 'Menu',
    repository: 'LaneFlow on GitHub',
    theme: 'Switch between light and dark',
    nav: [
      { text: 'Home', href: '/' },
      { text: 'Get started', href: '/get-started/' },
      { text: 'Examples', href: '/examples/' },
      { text: 'Architecture', href: '/architecture/' },
      { text: 'Capabilities', href: '/capabilities/' },
    ],
    license: 'Licensed under Apache-2.0',
    links: [
      { text: 'Get started', href: '/get-started/' },
      { text: 'Examples', href: '/examples/' },
      { text: 'Architecture', href: '/architecture/' },
      { text: 'Capabilities', href: '/capabilities/' },
      { text: 'Docs (Chinese only)', href: source('documentation') },
      { text: 'Source code', href: repository },
      { text: 'Report an issue', href: `${repository}/issues` },
      { text: 'Third-party notices', href: '/third-party-notices.txt' },
    ],
    built: (commit) => `Built from ${commit}`,
  },
  zh: {
    lang: 'zh-CN',
    home: '/zh/',
    skip: '跳到正文',
    label: '主导航',
    menu: '菜单',
    repository: 'GitHub 上的 LaneFlow',
    theme: '切换深色与浅色',
    nav: [
      { text: '首页', href: '/zh/' },
      { text: '上手', href: '/zh/get-started/' },
      { text: '示例', href: '/zh/examples/' },
      { text: '架构', href: '/zh/architecture/' },
      { text: '能力', href: '/zh/capabilities/' },
    ],
    license: '采用 Apache-2.0 许可证',
    links: [
      { text: '上手', href: '/zh/get-started/' },
      { text: '示例', href: '/zh/examples/' },
      { text: '架构', href: '/zh/architecture/' },
      { text: '能力', href: '/zh/capabilities/' },
      { text: '文档', href: source('documentation') },
      { text: '源代码', href: repository },
      { text: '反馈问题', href: `${repository}/issues` },
      { text: '第三方声明', href: '/third-party-notices.txt' },
    ],
    built: (commit) => `构建自 ${commit}`,
  },
};
