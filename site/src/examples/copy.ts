/** 示例页文案。两种语言共用同一个结构，缺一段时类型检查失败。 */
import type { Language } from '../links';
import type { ClipName } from './clips';

interface Item {
  readonly title: string;
  readonly text: string;
}

interface Show extends Item {
  /** 与录屏的三步对应。 */
  readonly steps: readonly [Item, Item, Item];
}

export type OtherName = 'quickstart' | 'corridorTraffic' | 'parkingLifecycle' | 'roadCrossSection';

interface GalleryCopy {
  readonly title: string;
  readonly description: string;
  readonly heading: string;
  readonly lead: string;
  readonly start: { readonly before: string; readonly link: string; readonly after: string };
  readonly keys: string;
  readonly shows: Readonly<Record<ClipName, Show>>;
  readonly rest: string;
  readonly others: Readonly<Record<OtherName, Item>>;
  readonly source: string;
  readonly command: (example: string) => string;
  readonly player: {
    readonly play: string;
    readonly seconds: (count: number) => string;
    readonly pause: string;
    readonly resume: string;
    readonly again: string;
    readonly failed: string;
  };
}

export const copy: Readonly<Record<Language, GalleryCopy>> = {
  en: {
    title: 'Examples | LaneFlow',
    description:
      'Seven small Bevy programs, each showing one thing LaneFlow can do, with recordings, source code and the command to run them.',
    heading: 'Examples',
    lead: 'Seven small programs built with Bevy, each showing one thing LaneFlow can do. The recordings are the programs themselves, running.',
    start: { before: 'To run them yourself, clone the repository and install the tools listed in ', link: 'Get started', after: '.' },
    keys: 'Every window works the same way: scroll to zoom, drag with the left button to pan and with the right to orbit, press N to switch between light and dark.',
    shows: {
      culling: {
        title: 'Draw only the cars in view',
        text: 'This city district has 20 junctions and about 500 cars. They all keep driving, but poses are extracted only for the cars in view. The rest are not drawn.',
        steps: [
          { title: 'The view follows the camera', text: 'Wherever it points, the cars there are drawn.' },
          {
            title: 'Freeze the view, then pull back',
            text: 'The orange frame marks the frozen view. The roads outside look empty, but the cars there are still driving.',
          },
          {
            title: 'Follow the camera again',
            text: 'Cars appear all over the district, each where it has got to by now.',
          },
        ],
      },
      junction: {
        title: 'See why a car has stopped',
        text: 'Four cars cross a junction with traffic lights and a waiting area for left turns. The overlay only reads the simulation. It never changes how a car drives.',
        steps: [
          { title: 'A car stops mid-junction', text: 'It is turning left, pulls into the waiting area and stays there.' },
          {
            title: 'F2 shows the reason',
            text: 'It marks the path ahead, the waiting area and the stop line holding the car: its light is still red.',
          },
          {
            title: 'Green, and on to the next car',
            text: 'The first car leaves, and the marks move to another one that has stopped. The boxes on its path are the conflict zones it will cross.',
          },
        ],
      },
      cutover: {
        title: 'Change the road while cars drive',
        text: 'Rerouting a road does not mean restarting the simulation. When the new network takes over, every car keeps its identity, position and speed and drives on.',
        steps: [
          { title: 'The block as it was', text: 'Four cars circle the block.' },
          {
            title: 'A side road opens',
            text: 'The north side is realigned and gains a side road into a campus. A new car drives in.',
          },
          {
            title: 'The side road closes',
            text: 'The car has reached the campus and the side road is empty, so the old network can return. With a car still on it, the switch is refused.',
          },
        ],
      },
    },
    rest: 'Four more',
    others: {
      quickstart: {
        title: 'The shortest integration',
        text: 'A small junction with traffic lights, and ten cars. Start here when you add LaneFlow to your own Bevy project.',
      },
      corridorTraffic: {
        title: 'Continuous traffic',
        text: 'The road from the homepage. A car that reaches the end starts again. The default is 100 cars, and this command puts out 200.',
      },
      parkingLifecycle: {
        title: 'Parking and leaving',
        text: 'Six cars on a city street. Some park at the curb, others in a garage, and after a while they pull out again. Press 2 or 3 to follow one.',
      },
      roadCrossSection: {
        title: 'Road cross sections',
        text: 'A bend with a median and a guardrail, and no traffic. Move the orange line with the left and right arrow keys to see where each lane begins and ends.',
      },
    },
    source: 'View source',
    command: (example) => `Command to run ${example}`,
    player: {
      play: 'Play recording',
      seconds: (count) => `${count} s`,
      pause: 'Pause',
      resume: 'Resume',
      again: 'Play again',
      failed: 'Could not load. Try again',
    },
  },
  zh: {
    title: '示例 | LaneFlow',
    description: '七个用 Bevy 写的小程序，各演示 LaneFlow 的一个用法，附录屏、源代码和运行命令。',
    heading: '示例',
    lead: '七个用 Bevy 写的小程序，各演示 LaneFlow 的一个用法。录屏就是它们运行时的画面。',
    start: { before: '想自己运行，先按', link: '上手页', after: '克隆仓库、装好工具。' },
    keys: '窗口里的操作都一样：滚轮缩放，左键平移，右键旋转，按 N 切换深浅外观。',
    shows: {
      culling: {
        title: '只画看得见的车',
        text: '这片城区有 20 个路口、约 500 辆车。所有车都在行驶，但只提取视野内车辆的位姿，其余的车不画。',
        steps: [
          { title: '视野跟着镜头', text: '镜头看到哪里，就画哪里的车。' },
          {
            title: '固定视野，拉远镜头',
            text: '橙框是固定下来的视野。框外的路看上去空着，其实车都还在开。',
          },
          { title: '恢复跟随', text: '整片城区的车都出现了，各自已经开到新的位置。' },
        ],
      },
      junction: {
        title: '看一辆车为什么停着',
        text: '四辆车通过一个有信号灯和待转区的路口。诊断只读取模拟的状态，不会影响任何一辆车。',
        steps: [
          { title: '车停在路口中间', text: '这辆车要左转，驶入待转区后停了下来。' },
          {
            title: '按 F2 看原因',
            text: '标出它前方的路径、所在的待转区，还有拦住它的停止线：左转灯还是红的。',
          },
          { title: '绿灯亮起，换看下一辆', text: '左转的车走了，标记移到另一辆停着的车上。路上的方框是它要经过的冲突区。' },
        ],
      },
      cutover: {
        title: '改了路，车照样开',
        text: '修路、改线不用重启模拟。换上新路网时，路上的车保留身份、位置和速度，接着往前开。',
        steps: [
          { title: '原来的街区', text: '四辆车绕着街区行驶。' },
          {
            title: '修通支路',
            text: '北侧的路改了线，多出一条通往园区的支路，一辆新车开了进去。',
          },
          { title: '拆掉支路', text: '车已经开进园区，支路空了，路网换回原样。支路上还有车时，切换会被拒绝。' },
        ],
      },
    },
    rest: '另外四个',
    others: {
      quickstart: {
        title: '最短的接入代码',
        text: '一个带信号灯的小路口，十辆车。想接进自己的 Bevy 项目，从它读起。',
      },
      corridorTraffic: {
        title: '持续的车流',
        text: '首页上的那段路。车跑完全程后从起点重新出发，默认 100 辆，这条命令放 200 辆。',
      },
      parkingLifecycle: {
        title: '停车与离场',
        text: '六辆车在街上行驶，有的停到路边，有的开进车库，过一会儿再开出来。按 2 或 3 跟着其中一辆。',
      },
      roadCrossSection: {
        title: '道路横断面',
        text: '一段带分隔带和护栏的弯道，没有车。用左右方向键移动橙色的剖线，看每条车道从哪里开始，到哪里结束。',
      },
    },
    source: '查看源代码',
    command: (example) => `运行 ${example} 的命令`,
    player: {
      play: '播放录屏',
      seconds: (count) => `${count} 秒`,
      pause: '暂停',
      resume: '继续',
      again: '重播',
      failed: '没有下载到，点此重试',
    },
  },
};
