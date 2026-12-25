/** 页面引用的仓库地址。 */
import documents from './documents.json';

export type Language = 'en' | 'zh';

export const repository = 'https://github.com/illusion-tech/laneflow';

export const source = (document: keyof typeof documents): string =>
  `${repository}/blob/main/${documents[document]}`;
