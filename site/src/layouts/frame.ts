/** 每个页面共用的导航与页脚文字。 */
import { repository, type Language } from '../links';

interface Link {
  readonly text: string;
  readonly href: string;
}

interface Frame {
  readonly lang: 'en' | 'zh-CN';
  readonly home: string;
  readonly skip: string;
  readonly label: string;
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
    nav: [
      { text: 'Integration', href: '/#roles' },
      { text: 'Determinism', href: '/#same' },
      { text: 'Status', href: '/#status' },
      { text: 'Get started', href: '/get-started/' },
      { text: 'GitHub', href: repository },
    ],
    license: 'Licensed under Apache-2.0',
    links: [
      { text: 'Third-party notices', href: '/third-party-notices.txt' },
      { text: 'Source code', href: repository },
      { text: 'Report an issue', href: `${repository}/issues` },
    ],
    built: (commit) => `Built from ${commit}`,
  },
  zh: {
    lang: 'zh-CN',
    home: '/zh/',
    skip: '跳到正文',
    label: '主导航',
    nav: [
      { text: '接入方式', href: '/zh/#roles' },
      { text: '确定性', href: '/zh/#same' },
      { text: '现状', href: '/zh/#status' },
      { text: '上手', href: '/zh/get-started/' },
      { text: 'GitHub', href: repository },
    ],
    license: '采用 Apache-2.0 许可证',
    links: [
      { text: '第三方声明', href: '/third-party-notices.txt' },
      { text: '源代码', href: repository },
      { text: '反馈问题', href: `${repository}/issues` },
    ],
    built: (commit) => `构建自 ${commit}`,
  },
};
