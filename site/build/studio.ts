/**
 * 只在 `npm run dev` 中有的页面，不随网站发布：把首页的街景拍成插图。用法见 README.md。
 */
import type { AstroIntegration } from 'astro';

export function studio(): AstroIntegration {
  return {
    name: 'laneflow:studio',
    hooks: {
      'astro:config:setup': ({ command, injectRoute }) => {
        if (command === 'dev') injectRoute({ pattern: '/studio', entrypoint: './src/studio/Studio.astro' });
      },
    },
  };
}
