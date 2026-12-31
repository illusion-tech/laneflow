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
      'Seven Bevy example programs covering view-based pose extraction, junction diagnostics, live road-network switching, parking and continuous traffic, with recordings, source code and commands.',
    heading: 'Examples',
    lead: 'This page collects seven example programs built with Bevy. All images and recordings are rendered directly by the programs.',
    start: {
      before: 'Before running them locally, clone the repository and install the required tools as described in ',
      link: 'Get started',
      after: '.',
    },
    keys: 'All example windows share the same controls: scroll to zoom, left-drag to pan, right-drag to orbit, and N to switch between light and dark.',
    shows: {
      culling: {
        title: 'View-based pose extraction',
        text: 'A city district with 20 junctions and about 500 vehicles. Every vehicle is simulated at every step; poses are extracted and rendered only for those in view.',
        steps: [
          {
            title: 'The view follows the camera',
            text: 'The view is updated from the camera every frame, and poses are extracted only for the vehicles inside it.',
          },
          {
            title: 'Freeze the view and zoom out',
            text: 'Vehicles outside the orange frame are still fully simulated, including car following, signals and right of way.',
          },
          {
            title: 'Unfreeze the view',
            text: 'Vehicles that return to view are rendered at their current simulated poses.',
          },
        ],
      },
      junction: {
        title: 'Junction diagnostics',
        text: 'Four vehicles pass through a signalized junction with a left-turn waiting zone. The diagnostic overlay reads runtime state only and does not affect vehicle behavior.',
        steps: [
          {
            title: 'A vehicle stops in the waiting zone',
            text: 'A left-turning vehicle enters the waiting zone inside the junction and stops until it is released.',
          },
          {
            title: 'Press F2 to show the cause',
            text: 'The overlay marks the path ahead, the waiting zone, and the stop line constraining the vehicle. The left-turn signal controlling that line is red.',
          },
          {
            title: 'Released on green, next vehicle selected',
            text: 'After the left-turning vehicle clears the junction, the overlay switches to another stopped vehicle. The boxes on its path are the conflict zones ahead.',
          },
        ],
      },
      cutover: {
        title: 'Live road-network switching',
        text: 'Road changes do not require a restart. When the new network takes effect, vehicles already on the road keep their identity, position and speed, and continue driving.',
        steps: [
          { title: 'Initial network', text: 'Four vehicles circulate around the block.' },
          {
            title: 'Side road added',
            text: 'The road on the north side is realigned and connected to a side road leading to a campus. A new vehicle enters it.',
          },
          {
            title: 'Side road removed',
            text: 'Once the vehicle has reached the campus and the side road is clear, the original network is restored. While a vehicle remains on the side road, the switch is rejected.',
          },
        ],
      },
    },
    rest: 'More examples',
    others: {
      quickstart: {
        title: 'Minimal integration',
        text: 'One signalized junction and ten vehicles. It has the least code of the seven and is the recommended starting point for integrating LaneFlow into a Bevy project.',
      },
      corridorTraffic: {
        title: 'Continuous traffic',
        text: 'The same road as on the homepage. Vehicles that complete the route re-enter at the start. The default is 100 vehicles; the command below sets 200.',
      },
      parkingLifecycle: {
        title: 'Parking and departure',
        text: 'Six vehicles on a city street. Two park at the curb and two in a garage, and all four depart after a period of time. Press 2 to follow a curbside vehicle or 3 to follow one that uses the garage.',
      },
      roadCrossSection: {
        title: 'Road cross sections',
        text: 'A curve with a median and a guardrail, without traffic. Use the left and right arrow keys to move the orange section line and inspect the boundaries of each lane.',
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
      failed: 'Recording failed to load. Retry',
    },
  },
  zh: {
    title: '示例 | LaneFlow',
    description: '七个基于 Bevy 的示例程序，涵盖按视野提取位姿、路口通行诊断、运行中切换路网、停车与连续车流，附录屏、源代码与运行命令。',
    heading: '示例',
    lead: '本页收录七个基于 Bevy 开发的示例程序。所有画面和录屏均由示例程序直接渲染。',
    start: { before: '在本地运行前，请先按照', link: '上手页', after: '克隆仓库并安装所需工具。' },
    keys: '各示例的窗口操作一致：滚轮缩放，左键拖动平移，右键拖动旋转，N 键切换深浅外观。',
    shows: {
      culling: {
        title: '按视野提取位姿',
        text: '城区路网包含 20 个路口、约 500 辆车。全部车辆持续参与交通计算，仅对视野内的车辆提取位姿并渲染。',
        steps: [
          { title: '视野随镜头更新', text: 'Bevy 适配器每帧只提取镜头视野内车辆的位姿。' },
          {
            title: '冻结视野，拉远镜头',
            text: '橙框以外的车辆仍在完整参与跟驰、信号和路权计算。',
          },
          { title: '解除冻结', text: '恢复渲染的车辆直接采用当前时刻的位姿。' },
        ],
      },
      junction: {
        title: '路口通行诊断',
        text: '四辆车通过一个设有信号灯和左转等待区的路口。诊断图层以只读方式呈现运行时的通行判定。',
        steps: [
          { title: '车辆停在等待区', text: '左转车辆驶入路口内的等待区，停车等待放行。' },
          {
            title: '按 F2 显示停车原因',
            text: '图层标出前方路径、所在等待区，以及约束该车的停止线。该停止线对应的左转信号为红灯。',
          },
          {
            title: '绿灯放行，切换诊断对象',
            text: '左转车辆驶离后，诊断对象切换为另一辆停车等待的车辆。路径上的方框为其即将通过的冲突区。',
          },
        ],
      },
      cutover: {
        title: '运行中切换路网',
        text: '道路改线不需要重启模拟。在途车辆会保留原有的身份、位置和速度并在新路网上继续行驶。',
        steps: [
          { title: '初始路网', text: '四辆车沿街区环路行驶。' },
          {
            title: '新增支路',
            text: '北侧道路改线后新增了一条通往园区的支路。一辆新车随后经由支路驶入园区。',
          },
          {
            title: '移除支路',
            text: '支路清空后即可切换回原路网。LaneFlow 会拒绝移除仍有车辆行驶的道路。',
          },
        ],
      },
    },
    rest: '更多示例',
    others: {
      quickstart: {
        title: '最小接入示例',
        text: '接入 Bevy 的三个步骤全部集中在同一个源文件中。建议从这个示例开始阅读源代码。',
      },
      corridorTraffic: {
        title: '连续车流',
        text: '该示例与首页演示使用同一份路网。驶完全程的车辆会从起点重新进入道路以保持车流连续。以下命令将车辆数从默认的 100 辆提高到 200 辆。',
      },
      parkingLifecycle: {
        title: '停车与驶离',
        text: '六辆车中有四辆会在路侧车位或车库完成从预约到驶离的完整停车流程。按 2 和 3 可以分别跟随路侧停车与车库停车的车辆。',
      },
      roadCrossSection: {
        title: '道路横断面',
        text: '该示例根据路网中的横断面数据绘制一段带有中央分隔带和护栏的弯道。左右方向键可以沿道路移动剖线并显示该处各车道的边界。',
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
      failed: '录屏加载失败，点击重试',
    },
  },
};
