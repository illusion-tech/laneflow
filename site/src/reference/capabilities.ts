/** 能力与限制页文案，摘自 docs/reference/capabilities.md。两种语言共用同一个结构，缺一段时类型检查失败。 */
import { source, type Language } from '../links';

/** 能力与限制文档中的一节。 */
const section = (anchor: string): string => `${source('capabilities')}#${anchor}`;

/** 每项能力的依据，两种语言相同。 */
const REFERENCES = {
  compile: section('编译与加载'),
  driving: section('车辆行为与路权'),
  parking: section('停车'),
  laneChange: section('登记窗口内的任意位置换道'),
  vehicles: section('参与者配置集与车辆准入'),
  snapshot: section('快照与恢复'),
  cutover: section('修订切换'),
  observation: section('观测'),
  parallel: section('单世界并行'),
  spatial: section('spatial'),
  bevy: section('bevy-接入'),
  headless: source('sourceIntegration'),
} as const;

type Reference = keyof typeof REFERENCES;
export const reference = (name: Reference): string => REFERENCES[name];

export interface Capability {
  readonly title: string;
  readonly text: string;
  /** 使用条件与做不到的事。 */
  readonly limit?: string;
  readonly reference: Reference;
  /** 示例页中可以看到这项能力的示例。 */
  readonly example?: 'culling' | 'junction' | 'cutover' | 'rest';
}

interface Group {
  readonly title: string;
  readonly items: readonly Capability[];
}

export interface CapabilitiesCopy {
  readonly title: string;
  readonly description: string;
  readonly heading: string;
  readonly lead: string;
  readonly note: string;
  readonly limit: string;
  readonly example: string;
  readonly reference: string;
  readonly groups: readonly Group[];
  readonly missing: { readonly heading: string; readonly items: readonly string[]; readonly text: string };
  readonly next: {
    readonly heading: string;
    readonly architecture: string;
    readonly examples: string;
    readonly document: string;
  };
}

export const capabilities: Readonly<Record<Language, CapabilitiesCopy>> = {
  en: {
    title: 'Capabilities and limits | LaneFlow',
    description:
      'What LaneFlow can do today and under which conditions: driving, junctions, parking, road networks, saved state and engine integration.',
    heading: 'Capabilities and limits',
    lead: 'LaneFlow simulates motor traffic: car following, signals, right of way, lane changes and parking.',
    note: 'LaneFlow is pre-1.0. APIs and file formats can change at any time.',
    limit: 'Limits',
    example: 'Example',
    reference: 'Reference',
    groups: [
      {
        title: 'Driving',
        items: [
          {
            title: 'Following and braking',
            text: 'Each step, a vehicle’s speed follows from the gap ahead, the speed limit and the next stop line. Braking starts early for stops that are known in advance.',
            limit: 'When a reason to stop appears suddenly, a vehicle may brake harder than its type allows.',
            reference: 'driving',
            example: 'rest',
          },
          {
            title: 'Lane changes',
            text: 'The host requests a lane change. LaneFlow checks the traffic in the target lane and the clearance around the vehicle, then grants or refuses it.',
            limit: 'Only between adjacent lanes in the same direction, on stretches registered with the route. Vehicles do not change lanes or overtake on their own.',
            reference: 'laneChange',
          },
          {
            title: 'Vehicle types and access',
            text: 'Roads can restrict which classes of vehicle may enter and how large they may be. A vehicle that does not qualify cannot take a route through them.',
            limit: 'No restrictions by time of day, and no articulated vehicles or trailers.',
            reference: 'vehicles',
          },
        ],
      },
      {
        title: 'Junctions',
        items: [
          {
            title: 'Signals',
            text: 'Signal controllers run fixed-time cycles, each with its own phases and offset.',
            limit: 'No actuated or adaptive control, and no flashing signals.',
            reference: 'driving',
            example: 'junction',
          },
          {
            title: 'Right of way',
            text: 'Protected and permissive turns, right turns on red, and yielding at junctions without signals. The rules come from a policy chosen when the world is created.',
            limit: 'Only conflicts between motor vehicles are considered. Right turn on red covers one Chinese rule: vehicles may turn on a round red light after giving way, but not on a red arrow or where the turn is prohibited.',
            reference: 'driving',
            example: 'junction',
          },
          {
            title: 'Waiting zones',
            text: 'Vehicles can queue in a zone inside the junction until they are released. The road network sets how many each zone holds.',
            reference: 'driving',
            example: 'junction',
          },
        ],
      },
      {
        title: 'Parking',
        items: [
          {
            title: 'Spaces and garages',
            text: 'LaneFlow handles reservation, entry, parking and departure. A garage only needs a capacity, entrances and exits.',
            limit: 'The host picks the space; a full garage does not send vehicles elsewhere. Reversing into a space and driving inside a garage are not simulated.',
            reference: 'parking',
            example: 'rest',
          },
        ],
      },
      {
        title: 'Road networks',
        items: [
          {
            title: 'Authoring and checks',
            text: 'Write road descriptions in code, or generate them as LFRE files with another tool. The compiler reports where each problem is.',
            limit: 'There is no visual editor, and maps such as OpenStreetMap cannot be imported directly.',
            reference: 'compile',
          },
          {
            title: 'Live switching',
            text: 'Vehicles on the road keep their identity, their speed and their progress along the lane when the world moves to a new network.',
            limit: 'If a single vehicle cannot carry on, or has not fully left the lane it is changing from, the switch is refused and the old network stays. Where a lane changes shape, vehicles on it may appear to jump.',
            reference: 'cutover',
            example: 'cutover',
          },
        ],
      },
      {
        title: 'State',
        items: [
          {
            title: 'Save and restore',
            text: 'The whole world can be saved between any two steps and picked up again from there.',
            limit: 'Restoring needs the same road network and the same parameters for every vehicle type in use. Snapshots from older format versions cannot be read.',
            reference: 'snapshot',
          },
          {
            title: 'Repeatable results',
            text: 'The same build, environment, initial state and inputs give the same result at every step, with any number of threads.',
            limit: 'Results may differ between processors, so they cannot be relied on for lockstep multiplayer.',
            reference: 'parallel',
          },
          {
            title: 'Traffic observation',
            text: 'Export the vehicle count, the occupied length and the sum of speeds for every stretch of lane, and use them to work out average speeds and weigh routes.',
            limit: 'Counts and speeds go to the lane where the front of the vehicle is. LaneFlow does not include a pathfinding algorithm.',
            reference: 'observation',
          },
        ],
      },
      {
        title: 'Integration',
        items: [
          {
            title: 'Without an engine',
            text: 'The traffic runtime depends on no engine and can run in a server or a test.',
            reference: 'headless',
          },
          {
            title: 'Multithreading',
            text: 'One world can use several threads. The host sets how many.',
            limit: 'Right of way is still decided on one thread. There are no certified performance figures yet.',
            reference: 'parallel',
          },
          {
            title: 'Poses',
            text: 'For vehicles that are driving or parked in a space: the 3D position of the front bumper, the direction of travel and the up direction of the road.',
            limit: 'A vehicle that has finished its route or is parked in a garage has no pose, but it has not been removed. The host works out which way the body points in a turn. One coordinate frame reaches about 16 km from its origin on each axis; larger networks need several.',
            reference: 'spatial',
            example: 'culling',
          },
          {
            title: 'Bevy adapter',
            text: 'The reference adapter for Bevy 0.20 drives the fixed steps, maps vehicles to entities and extracts poses.',
            limit: 'One LaneFlow session per app. The simulation pauses while the network is switched.',
            reference: 'bevy',
            example: 'rest',
          },
        ],
      },
    ],
    missing: {
      heading: 'Not supported yet',
      items: [
        'Pedestrians, bicycles and rail',
        'A crates.io release with a stable API',
        'Official adapters for engines other than Bevy',
        'The browser as a supported platform',
      ],
      text: 'LaneFlow is not a tool for traffic engineering analysis.',
    },
    next: {
      heading: 'Read next',
      architecture: 'Architecture',
      examples: 'Examples',
      document: 'Full reference (Chinese only)',
    },
  },
  zh: {
    title: '能力与限制 | LaneFlow',
    description: 'LaneFlow 在行驶、路口、停车、路网、状态和引擎集成方面已经实现的能力，以及每项能力的使用条件。',
    heading: '能力与限制',
    lead: 'LaneFlow 目前支持模拟机动车的跟驰、换道、路口通行和停车。',
    note: 'LaneFlow 尚未发布 1.0 版本，接口和文件格式随时可能变更。',
    limit: '限制',
    example: '示例',
    reference: '依据',
    groups: [
      {
        title: '行驶',
        items: [
          {
            title: '跟驰与制动',
            text: 'LaneFlow 根据前车间距、道路限速和前方停止线计算车速，使车辆在需要停车时提前制动。',
            limit: '需要紧急停车时，车辆的减速度可能超出车型上限。',
            reference: 'driving',
            example: 'rest',
          },
          {
            title: '换道',
            text: '应用发起换道请求后，LaneFlow 根据目标车道的来车和车身周围的净空决定是否允许换道。',
            limit: '换道仅限于路线预先登记的路段和同向相邻车道。车辆不会自主换道或超车。',
            reference: 'laneChange',
          },
          {
            title: '车型与通行限制',
            text: '道路可以限制通行车辆的类别和尺寸，不符合条件的车辆无法使用经过该道路的路线。',
            limit: '暂不支持分时段限行、铰接车和挂车。',
            reference: 'vehicles',
          },
        ],
      },
      {
        title: '路口',
        items: [
          {
            title: '信号灯',
            text: '信号控制器按固定配时循环运行，并可分别设置相位和相位差。',
            limit: '暂不支持感应控制、自适应控制和闪烁灯态。',
            reference: 'driving',
            example: 'junction',
          },
          {
            title: '路权',
            text: '支持保护型转向、许可型转向、红灯右转和无信号路口让行，具体规则由创建模拟时选定的路权策略决定。',
            limit: '仅处理机动车之间的冲突。红灯右转目前仅支持中国的圆形红灯规则：车辆让行后可以右转，但右转箭头为红灯或设有右转禁令时不得通行。',
            reference: 'driving',
            example: 'junction',
          },
          {
            title: '等待区',
            text: '车辆可以在路口内的等待区排队等候放行，等待区的容量由路网设定。',
            reference: 'driving',
            example: 'junction',
          },
        ],
      },
      {
        title: '停车',
        items: [
          {
            title: '车位与车库',
            text: 'LaneFlow 管理停车的预约、驶入、停放和驶离流程。定义车库时只需提供容量和出入口。',
            limit: '车位由应用指定，车库满位时不会自动改派。暂不支持模拟倒车入位和车库内部的行驶过程。',
            reference: 'parking',
            example: 'rest',
          },
        ],
      },
      {
        title: '路网',
        items: [
          {
            title: '编制与检查',
            text: '道路描述可以用代码编写，也可以由外部工具以 LFRE 格式生成。编译器会指出每处错误在道路描述中的位置。',
            limit: '暂不提供图形编辑器，也不支持直接导入 OpenStreetMap 等地图数据。',
            reference: 'compile',
          },
          {
            title: '路网切换',
            text: '模拟运行期间可以切换到新路网，在途车辆的身份、速度和在当前车道上的行驶进度保持不变。',
            limit: '换道车辆尚未完全驶离原车道，或有车辆无法在新路网上继续行驶时，LaneFlow 会拒绝切换并继续使用原路网。车道形状改变时，车辆的显示位置可能发生跳变。',
            reference: 'cutover',
            example: 'cutover',
          },
        ],
      },
      {
        title: '状态',
        items: [
          {
            title: '快照与恢复',
            text: '应用可以在任意两个时间步之间保存完整的交通状态，并从保存的时刻恢复模拟。',
            limit: '恢复时使用的路网和在用车型的参数必须与保存时一致。快照格式升级后无法读取旧版本的快照。',
            reference: 'snapshot',
          },
          {
            title: '结果可复现',
            text: '在程序版本、运行环境、初始状态和输入均相同的条件下，每个时间步的计算结果严格一致，且与并行线程数无关。',
            limit: '不同处理器的计算结果可能存在差异，因此不适用于依赖帧同步的多人联机。',
            reference: 'parallel',
          },
          {
            title: '交通观测',
            text: 'LaneFlow 提供每段车道的车辆数、车身占用长度和车速总和，可用于计算平均车速和规划路线。',
            limit: '车辆数和车速总和按车头所在的车道统计。LaneFlow 不包含寻路算法。',
            reference: 'observation',
          },
        ],
      },
      {
        title: '集成',
        items: [
          {
            title: '无引擎运行',
            text: '交通运行时独立于任何引擎，可以直接在服务器或测试程序中运行。',
            reference: 'headless',
          },
          {
            title: '多线程',
            text: '单个模拟可以使用多个线程并行计算，线程数由应用指定。',
            limit: '路权裁决由单线程完成。目前尚无经过认证的性能数据。',
            reference: 'parallel',
          },
          {
            title: '空间位姿',
            text: '对于行驶中和停放在车位上的车辆，LaneFlow 提供前保险杠的三维坐标、行驶方向和上方向。',
            limit: '走完路线或停入车库的车辆没有位姿，但并未被移除。车辆转向时的车身朝向由应用推算。单个坐标系在各轴上覆盖原点两侧各约 16 千米，更大的路网需要使用多个坐标系。',
            reference: 'spatial',
            example: 'culling',
          },
          {
            title: 'Bevy 适配器',
            text: 'Bevy 0.20 参考适配器负责驱动模拟、维护车辆与实体的对应关系并提取车辆位姿。',
            limit: '每个 Bevy App 仅支持一个 LaneFlow 会话，路网切换期间模拟会暂停。',
            reference: 'bevy',
            example: 'rest',
          },
        ],
      },
    ],
    missing: {
      heading: '尚未支持',
      items: ['行人、自行车和轨道交通', 'crates.io 发布包和稳定的接口', 'Bevy 以外的官方引擎适配器', '浏览器平台的正式支持'],
      text: 'LaneFlow 不适用于专业的交通工程分析。',
    },
    next: {
      heading: '延伸阅读',
      architecture: '架构',
      examples: '示例',
      document: '完整的能力与限制文档',
    },
  },
};
