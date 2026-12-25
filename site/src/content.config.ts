import { defineCollection } from 'astro:content';
import { docsLoader } from '@astrojs/starlight/loaders';
import { docsSchema } from '@astrojs/starlight/schema';

// 文档页从第二批开始加入；首页不使用 Starlight 的模板。
export const collections = {
  docs: defineCollection({ loader: docsLoader(), schema: docsSchema() }),
};
