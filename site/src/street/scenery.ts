/** 布景的几何体：只在装载时建一次，不随车流、主题与窗口改变。 */
import type { Pause } from '../demo/pace';
import { buildings } from './buildings';
import { posts } from './furniture';
import { corners, markings, roadSurface } from './roads';

export type Scenery = Awaited<ReturnType<typeof buildScenery>>;

/** 整片街区的顶点很多，分段建好，期间页面仍可操作。 */
export async function buildScenery(pause: Pause) {
  const ground = { road: roadSurface(), ...corners(), markings: markings() };
  const blocks = await buildings(pause);
  await pause();
  return { ground, blocks, posts: posts() };
}
