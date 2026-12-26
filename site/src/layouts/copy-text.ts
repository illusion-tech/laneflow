/** 复制按钮上的文字，模板与脚本共用。 */
import type { Language } from '../links';

interface CopyText {
  readonly copy: string;
  readonly copied: string;
  readonly failed: string;
}

export const copyText: Readonly<Record<Language, CopyText>> = {
  en: { copy: 'Copy', copied: 'Copied', failed: 'Could not copy. Select the text instead.' },
  zh: { copy: '复制', copied: '已复制', failed: '复制失败，请手动选中' },
};
