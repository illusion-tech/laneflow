/** 首页文案。两种语言共用同一个结构，缺一段时类型检查失败。 */
import type { Language } from '../links';

interface Link {
  readonly text: string;
  readonly href: string;
}

interface Item {
  readonly title: string;
  readonly text: string;
}

interface List {
  readonly title: string;
  readonly items: readonly string[];
}

/** 每个元素是一个不希望在中间折行的短语。 */
type Heading = readonly string[];

export interface HomeCopy {
  readonly title: string;
  readonly description: string;
  readonly hero: {
    /** 滚动首屏时依次出现的三段文字，对应三个视角。 */
    readonly model: {
      readonly heading: Heading;
      readonly text: string;
      readonly start: string;
      readonly verify: string;
    };
    readonly street: { readonly heading: Heading; readonly text: string };
    readonly plan: { readonly heading: Heading; readonly text: string };
    readonly scene: string;
    readonly still: string;
    readonly hint: string;
    readonly scenery: string;
    readonly controls: {
      readonly label: string;
      readonly views: string;
      readonly view: readonly [string, string, string];
      readonly vehicles: string;
      readonly fast: string;
      readonly next: string;
      readonly loading: string;
    };
    readonly readout: { readonly vehicle: string; readonly position: string; readonly heading: string };
  };
  readonly same: {
    readonly heading: Heading;
    readonly text: string;
    readonly board: string;
    readonly last: string;
    readonly now: string;
    readonly tip: string;
    readonly timeline: string;
    readonly remove: string;
    readonly again: string;
    readonly shuffle: string;
    readonly hash: string;
    readonly browser: string;
    readonly native: string;
    readonly idle: string;
    readonly limits: string;
  };
  readonly roles: {
    /** 分隔线的名称，供读屏软件使用。 */
    readonly slider: string;
    readonly heading: Heading;
    readonly text: string;
    readonly ours: List;
    readonly yours: List;
  };
  readonly parts: {
    readonly heading: Heading;
    readonly text: string;
    readonly roads: Item;
    readonly artifact: Item;
    readonly revision: Item;
    readonly world: Item;
    readonly spatial: Item;
    readonly host: Item;
    readonly frame: string;
    readonly stepComment: string;
    readonly poseComment: string;
    readonly frameNote: string;
    readonly more: Link;
  };
  readonly status: {
    readonly heading: Heading;
    readonly text: string;
    readonly now: List;
    readonly notYet: List;
    readonly more: Link;
  };
  readonly start: {
    readonly heading: Heading;
    readonly text: string;
    readonly codeLabel: string;
    readonly more: Link;
  };
}

const en: HomeCopy = {
  title: 'LaneFlow: road traffic for your engine',
  description:
    'LaneFlow is an embeddable, engine-agnostic road traffic runtime written in Rust. See it running live in your browser.',
  hero: {
    model: {
      heading: ['Road traffic', 'for your engine'],
      text: 'An embeddable, engine-agnostic traffic runtime written in Rust. It resolves car following, braking, signals and right of way in fixed steps, and gives your engine a pose for every vehicle.',
      start: 'Run it from source',
      verify: 'Verify it yourself',
    },
    street: {
      heading: ['Every vehicle,', 'solved every 16 ms'],
      text: 'Nothing here is prerecorded. The gap ahead, the speed limit, stop lines and right of way determine each vehicle’s next speed. Queues form at red and discharge on green. Select a vehicle to read its live speed.',
    },
    plan: {
      heading: ['LaneFlow runs the traffic.', 'Your engine runs the world.'],
      text: 'Take away the scenery and LaneFlow’s output remains: the pose and speed of every vehicle, and the state of every signal. Rendering, demand and routing stay with the host.',
    },
    scene: 'A signalized junction with live traffic. Vehicles queue at red and discharge on green.',
    still: 'This is a still image. The live simulation needs JavaScript, WebAssembly and WebGL 2.',
    hint: 'Scroll to enter the junction',
    scenery:
      'Vehicle motion and signals come from LaneFlow, running in your browser. The buildings, trees, lighting and vehicle models are drawn by this page and are not part of LaneFlow. The simulation gives the position of each front bumper, and this page works out which way the body points in a turn.',
    controls: {
      label: 'Simulation controls',
      views: 'View',
      view: ['Model', 'Street', 'Plan'],
      vehicles: 'Vehicles',
      fast: 'Four times speed',
      next: 'Select another vehicle',
      loading: 'Loading',
    },
    readout: { vehicle: 'Vehicle', position: 'Position', heading: 'Heading' },
  },
  same: {
    heading: ['Same inputs,', 'same traffic'],
    text: 'Given the same build, environment, initial state and inputs, every step comes out the same, so any defect can be replayed. Take a vehicle off the road and the traffic behind it departs from the last run. Replay the same action and every vehicle returns to its outline.',
    board: 'A junction seen from above. Outlines show where each vehicle was in the last run.',
    last: 'Last run',
    now: 'This run',
    tip: 'Tap to remove this vehicle',
    timeline: 'Timeline',
    remove: 'Remove a vehicle',
    again: 'Replay the same actions',
    shuffle: 'New traffic',
    hash: 'Trajectory hash at step 6,000',
    browser: 'Your browser',
    native: 'Native build',
    idle: 'Not run yet',
    limits:
      'The hash covers the state of every vehicle and signal at every step. The native value was computed from the same source when this site was built. This is one scene in one browser, not a guarantee across platforms.',
  },
  roles: {
    heading: ['A clear boundary', 'with the host'],
    slider: 'Drag to compare LaneFlow’s output with the rendered scene',
    text: 'The host decides when to step, which vehicles depart and which routes they take. LaneFlow solves the traffic and returns the result of each step.',
    ours: {
      title: 'LaneFlow',
      items: [
        'Car following, braking and headway control',
        'Signals, waiting zones and conflict-zone right of way',
        'Parking: reservation, entry and exit',
        'Snapshot, restore and live road-network switching',
      ],
    },
    yours: {
      title: 'Your engine',
      items: [
        'Demand: which vehicles depart, and when',
        'Routing: the path each vehicle takes',
        'Vehicle models, road surfaces and cameras',
        'Entity creation, binding and removal',
      ],
    },
  },
  parts: {
    heading: ['From road description', 'to per-frame poses'],
    text: 'Describe the road network in code, then compile and check it once. Any number of simulations can share the result. There is no visual editor, and map data such as OpenStreetMap cannot be imported directly.',
    roads: { title: 'Road description', text: 'Lanes, junctions, signals and parking, written in code.' },
    artifact: { title: 'Checked artifact', text: 'The compiled network, verified before use.' },
    revision: { title: 'Shared revision', text: 'The network in memory. Read-only, shared between simulations.' },
    world: { title: 'TrafficWorld', text: 'One simulation. Owns the vehicles and advances in fixed steps.' },
    spatial: { title: 'SpatialSession', text: 'Optional. Turns lane positions into poses in space.' },
    host: { title: 'Your engine', text: 'Decides when to step and renders the result.' },
    frame: 'One frame, in Rust',
    stepComment: '// Advance the traffic by 16 ms',
    poseComment: '// Place each vehicle at its committed pose',
    frameNote:
      'Each vehicle keeps the same handle from step to step, so it can be mapped to an entity in your engine. A vehicle that has finished its route or is parked in a garage has no pose, but it has not been removed.',
    more: { text: 'More on the architecture', href: '/architecture/' },
  },
  status: {
    heading: ['Current status'],
    text: 'LaneFlow is pre-1.0 and available from source only. APIs and formats can change without notice. It is not a traffic engineering analysis tool.',
    now: {
      title: 'Available',
      items: [
        'Motor traffic with signals, right of way and parking',
        'Snapshot and restore, and live road-network switching',
        'Reference adapter for Bevy 0.20',
        'Headless operation without an engine',
      ],
    },
    notYet: {
      title: 'Not available yet',
      items: [
        'A crates.io release',
        'Pedestrians, bicycles and rail',
        'Official adapters for other engines',
        'Official browser support (this page runs a single demo scene)',
      ],
    },
    more: { text: 'All capabilities and limits', href: '/capabilities/' },
  },
  start: {
    heading: ['Run it from source'],
    text: 'Requires Git and rustup. These commands open the same road in a Bevy window, with 100 vehicles by default.',
    codeLabel: 'Commands to run the windowed example',
    more: { text: 'More examples, headless use and engine integration', href: '/get-started/' },
  },
};

const zh: HomeCopy = {
  title: 'LaneFlow：可嵌入的道路交通运行时',
  description:
    'LaneFlow 是使用 Rust 编写的道路交通运行时，可嵌入、引擎无关。打开首页，查看它在浏览器中实时运行。',
  hero: {
    model: {
      heading: ['让车流在你的', '引擎里跑起来'],
      text: '可嵌入、引擎无关的道路交通运行时，使用 Rust 编写。以固定步长计算跟驰、制动、信号与路权，向引擎输出每辆车的位姿。',
      start: '从源码运行',
      verify: '亲自验证',
    },
    street: {
      heading: ['跟驰、制动、起步，', '每 16 毫秒求解一次'],
      text: '画面没有预录动画。每辆车的下一步速度，由前车间距、限速、停止线与冲突区路权共同决定。红灯前形成排队，绿灯后依次消散。点选车辆，可查看实时速度。',
    },
    plan: {
      heading: ['交通交给 LaneFlow，', '世界留给你的引擎'],
      text: '隐去街景，留下的就是 LaneFlow 的输出：每辆车的位置、朝向与速度，每组信号灯的状态。渲染、发车与路线规划由你的引擎负责。',
    },
    scene: '实时运行的信号灯路口：红灯前车辆排队，绿灯后依次驶离。',
    still: '当前是静态画面。实时模拟需要 JavaScript、WebAssembly 与 WebGL 2。',
    hint: '向下滚动，进入路口',
    scenery:
      '车辆的运动与信号灯由 LaneFlow 在你的浏览器中实时计算。楼房、树木、光照与车辆模型由本页面绘制，不属于 LaneFlow。模拟给出每辆车前保险杠的位置，转向时车身的朝向由本页面推算。',
    controls: {
      label: '模拟控制',
      views: '视角',
      view: ['沙盘', '街口', '路网'],
      vehicles: '车辆',
      fast: '四倍速',
      next: '选择另一辆车',
      loading: '正在加载模拟',
    },
    readout: { vehicle: '车辆', position: '位置', heading: '朝向' },
  },
  same: {
    heading: ['相同的输入，', '相同的车流'],
    text: '版本、运行环境、初始状态与输入相同时，每一步的计算结果都相同，出现过的问题因此可以完整重放。移走一辆车，后方的车流随即偏离上一次的轨迹；重放相同的操作，所有车辆又会与轮廓重合。',
    board: '俯视的路口，轮廓标出每辆车在上一次运行中的位置。',
    last: '上一次运行',
    now: '这一次运行',
    tip: '点按移走这辆车',
    timeline: '时间轴',
    remove: '移走一辆车',
    again: '重放相同的操作',
    shuffle: '更换车流',
    hash: '第 6,000 步的轨迹哈希',
    browser: '你的浏览器',
    native: '原生程序',
    idle: '尚未运行',
    limits:
      '哈希涵盖每一步所有车辆与信号灯的状态。原生程序的哈希由同一份源码在构建本站时算出。这里只验证了一个场景与一种浏览器，不代表所有平台都一致。',
  },
  roles: {
    heading: ['与你的引擎', '分工明确'],
    slider: '拖动分隔线，对比 LaneFlow 的输出与引擎渲染的画面',
    text: '你的引擎决定推进时机、车辆的出发时间和行驶路线，LaneFlow 负责交通计算并返回每一步的结果。',
    ours: {
      title: 'LaneFlow',
      items: [
        '跟驰、制动与车间距控制',
        '信号灯、等待区与冲突区路权',
        '停车：车位预约、驶入与驶离',
        '快照与恢复，运行中切换路网',
      ],
    },
    yours: {
      title: '你的引擎',
      items: [
        '发车：哪些车辆出发，何时出发',
        '路线规划：每辆车的行驶路线',
        '车辆模型、路面与镜头',
        '实体的创建、绑定与移除',
      ],
    },
  },
  parts: {
    heading: ['从道路描述', '到每一帧的位姿'],
    text: '路网由代码描述，经过一次编译和检查后可供多个模拟共享。目前没有图形编辑器，也不能直接导入 OpenStreetMap 等地图数据。',
    roads: { title: '道路描述', text: '用代码定义车道、路口、信号灯与车位。' },
    artifact: { title: '受检制品', text: '编译后的路网，使用前已通过检查。' },
    revision: { title: '共享路网修订', text: '加载到内存的只读路网，可供多个模拟共享。' },
    world: { title: 'TrafficWorld', text: '管理单个模拟中的全部车辆，并按固定步长推进。' },
    spatial: { title: 'SpatialSession', text: '可选，把车道上的位置换算为空间位姿。' },
    host: { title: '你的引擎', text: '决定何时推进，并渲染结果。' },
    frame: '一帧的 Rust 代码',
    stepComment: '// 推进 16 毫秒',
    poseComment: '// 取出每辆车已提交的位姿，写入场景',
    frameNote:
      '每辆车的句柄在各步之间保持不变，可用来对应引擎中的实体。走完路线或停入车库的车辆没有位姿，但并未被移除。',
    more: { text: '架构说明', href: '/zh/architecture/' },
  },
  status: {
    heading: ['当前状态'],
    text: 'LaneFlow 尚未发布 1.0，目前只能从源码使用，接口与格式可能随时变更。它不是交通工程分析工具。',
    now: {
      title: '已可用',
      items: [
        '机动车交通，包括信号灯、路权与停车',
        '快照与恢复，运行中切换路网',
        'Bevy 0.20 参考适配器',
        '不依赖引擎的无窗口运行',
      ],
    },
    notYet: {
      title: '尚未提供',
      items: [
        'crates.io 发布包',
        '行人、自行车与轨道交通',
        '其他引擎的官方适配器',
        '浏览器正式支持（本页只运行一个演示场景）',
      ],
    },
    more: { text: '全部能力与限制', href: '/zh/capabilities/' },
  },
  start: {
    heading: ['从源码运行'],
    text: '需要 Git 与 rustup。执行以下命令，即可在 Bevy 窗口中打开同一段道路，默认 100 辆车。',
    codeLabel: '运行带窗口示例的命令',
    more: { text: '更多示例、无窗口运行与引擎接入', href: '/zh/get-started/' },
  },
};

export const copy: Readonly<Record<Language, HomeCopy>> = { en, zh };
