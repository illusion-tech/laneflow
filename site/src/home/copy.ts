/** 首页文案。两种语言共用同一个结构，缺一段时类型检查失败。 */
import { source, type Language } from '../links';

interface Link {
  readonly text: string;
  readonly href: string;
}

interface Item {
  readonly title: string;
  readonly text: string;
}

export interface HomeCopy {
  readonly title: string;
  readonly description: string;
  readonly hero: {
    /** 每个元素是一个不希望在中间折行的短语。 */
    readonly heading: readonly string[];
    readonly text: string;
    readonly start: string;
    readonly verify: string;
    readonly scene: string;
    readonly sceneHelp: string;
    readonly still: string;
    readonly scenery: string;
    readonly controls: {
      readonly label: string;
      readonly speed: string;
      readonly vehicles: string;
      readonly seed: string;
      readonly follow: string;
      readonly home: string;
    };
  };
  readonly same: {
    readonly heading: readonly string[];
    readonly text: string;
    readonly seed: string;
    readonly run: string;
    readonly plot: string;
    readonly plotNote: string;
    readonly browser: string;
    readonly native: string;
    readonly idle: string;
    readonly limits: string;
  };
  readonly roles: {
    readonly heading: readonly string[];
    readonly text: string;
    readonly ours: { readonly title: string; readonly items: readonly string[] };
    readonly yours: { readonly title: string; readonly items: readonly string[] };
  };
  readonly parts: {
    readonly heading: readonly string[];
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
    readonly heading: readonly string[];
    readonly text: string;
    readonly now: { readonly title: string; readonly items: readonly string[] };
    readonly notYet: { readonly title: string; readonly items: readonly string[] };
    readonly more: Link;
  };
  readonly start: {
    readonly heading: readonly string[];
    readonly text: string;
    readonly codeLabel: string;
    readonly more: Link;
  };
}

const en: HomeCopy = {
  title: 'LaneFlow: road traffic for your engine',
  description:
    'LaneFlow is an embeddable, engine-agnostic road traffic runtime and toolchain written in Rust. See it running live in your browser.',
  hero: {
    heading: ['Road traffic', 'for your engine'],
    text: 'LaneFlow is a road traffic runtime and toolchain written in Rust. It works out how cars follow, brake and yield, and leaves the drawing to your engine. This street is running live in your browser.',
    start: 'Run it from source',
    verify: 'Verify it yourself',
    scene: 'A junction with traffic lights, seen from above. Cars queue at red and pull away on green.',
    sceneHelp: 'Drag or use the arrow keys to look around. Click a car to follow it.',
    still: 'This is a still image. The live demo needs JavaScript and WebAssembly.',
    scenery:
      'The buildings, trees, road markings and car bodies are drawn by this page, not by LaneFlow.',
    controls: {
      label: 'Demo controls',
      speed: 'Speed',
      vehicles: 'Cars',
      seed: 'Seed',
      follow: 'Follow a car',
      home: 'Back to the junction',
    },
  },
  same: {
    heading: ['Same seed,', 'same traffic'],
    text: 'With the same version, environment, starting state and inputs, you get the same traffic every time, so a bug can be replayed. Pick a seed, run 6,000 steps in your browser, and see if the hash matches the native build.',
    seed: 'Seed',
    run: 'Run the check',
    plot: 'Time-space chart of one eastbound lane. Each line is a car, and lines go flat at red lights.',
    plotNote:
      'Each line is a car in one eastbound lane. Flat means it is waiting at a red light. A line that ends at a junction is a car changing lanes.',
    browser: 'Your browser',
    native: 'Native build',
    idle: 'Not run yet',
    limits:
      'The hash covers every car and every signal at every step. The native hash comes from the same source, computed when this site was built. This is one scene in one browser, not a promise for every platform.',
  },
  roles: {
    heading: ['LaneFlow runs the traffic.', 'Your engine runs the world.'],
    text: 'On this page, LaneFlow supplies the position, heading and speed of each car and the color of each signal. The page draws the rest.',
    ours: {
      title: 'LaneFlow handles',
      items: [
        'Following, braking and keeping distance',
        'Right of way at signals, waiting zones and conflict zones',
        'Parking: reserving a space, pulling in, pulling out',
        'Snapshots and restore, and switching road networks mid-run',
      ],
    },
    yours: {
      title: 'Your engine handles',
      items: [
        'Which cars set off, and when',
        'Routing: which way each car goes',
        'Car models, road surfaces and cameras',
        'Creating, binding and removing entities',
      ],
    },
  },
  parts: {
    heading: ['How it fits together'],
    text: 'Describe your roads in code, then compile and check them once. Any number of simulations can share the result. There is no visual editor, and maps such as OpenStreetMap cannot be imported directly.',
    roads: { title: 'Your roads', text: 'Lanes, junctions, signals and parking, described in code.' },
    artifact: { title: 'Checked artifact', text: 'The compiled road network, checked for errors.' },
    revision: {
      title: 'Shared network revision',
      text: 'The same network, loaded into memory. Read-only.',
    },
    world: { title: 'TrafficWorld', text: 'One simulation. Holds the cars and moves them in fixed steps.' },
    spatial: {
      title: 'SpatialSession',
      text: 'Optional. Gives each car a position and heading in space.',
    },
    host: { title: 'Your engine', text: 'Decides when to step, then draws the result.' },
    frame: 'One frame, in Rust',
    stepComment: '// Advance the traffic by 16 ms',
    poseComment: '// Place each car at its new pose',
    frameNote:
      'Each car has a handle that stays the same from step to step. Use it to find your entity. A car that has finished its route or is parked in a garage has no pose, but it has not been removed.',
    more: { text: 'Architecture (Chinese only)', href: source('architecture') },
  },
  status: {
    heading: ['Where it stands'],
    text: 'LaneFlow is pre-1.0 and available from source only. Expect the API and formats to change without notice. It does not do professional traffic engineering analysis.',
    now: {
      title: 'Works today',
      items: [
        'Motor traffic with signals, right of way and parking',
        'Saving and restoring a running simulation',
        'Switching road networks mid-run',
        'A reference adapter for Bevy 0.20',
        'Running headless, without an engine',
      ],
    },
    notYet: {
      title: 'Not available',
      items: [
        'A crates.io release',
        'Pedestrians, bicycles or rail',
        'Official adapters for other engines',
        'Official browser support (the demo above is just one scene)',
      ],
    },
    more: {
      text: 'All capabilities and limits (Chinese only)',
      href: source('capabilities'),
    },
  },
  start: {
    heading: ['Run it from source'],
    text: 'With Git and rustup installed, these commands open the road from the top of this page in a Bevy window, with 100 cars on it.',
    codeLabel: 'Commands to run the windowed example',
    more: { text: 'More examples, headless use and connecting your engine', href: '/get-started/' },
  },
};

const zh: HomeCopy = {
  title: 'LaneFlow：可嵌入的道路交通运行时',
  description:
    'LaneFlow 是用 Rust 编写的道路交通运行时与工具链，可以嵌入你的程序，不绑定引擎。打开首页，看它在浏览器里实时运行。',
  hero: {
    heading: ['让车流', '在你的引擎里', '跑起来'],
    text: 'LaneFlow 是用 Rust 编写的道路交通运行时与工具链。车怎么跟、在哪停、谁先走，都由它算；画面交给你的引擎。眼前这个路口正在你的浏览器里实时运行。',
    start: '从源码运行',
    verify: '亲自验证',
    scene: '俯视一个红绿灯路口：红灯时车辆排队，绿灯时依次通过。',
    sceneHelp: '拖动画面或按方向键移动视角，点一辆车就能跟着它走。',
    still: '当前是静态图，实时演示需要 JavaScript 和 WebAssembly。',
    scenery: '楼房、树木、标线和车身是网页自己画的，不属于 LaneFlow。',
    controls: {
      label: '演示控制',
      speed: '倍速',
      vehicles: '车辆数',
      seed: '种子',
      follow: '跟随车辆',
      home: '回到路口',
    },
  },
  same: {
    heading: ['同一个种子，', '同一段车流'],
    text: '只要版本、运行环境、初始状态和输入不变，每次跑出的车流都一样，bug 也就能重现。选一个种子，在浏览器里跑完 6000 步，看哈希是否与原生程序一致。',
    seed: '种子',
    run: '开始验证',
    plot: '一条东向车道的时空图。每条线是一辆车，等红灯时线条变平。',
    plotNote:
      '每条线是东向车道上的一辆车。线条变平，是在等红灯；在路口断开，是换到了旁边的车道。',
    browser: '你的浏览器',
    native: '原生程序',
    idle: '尚未验证',
    limits:
      '哈希涵盖每一步所有车辆和信号灯的状态。原生程序用的是同一份源码，哈希在构建本站时算好。这里只验证一个场景、一个浏览器，不代表所有平台都一致。',
  },
  roles: {
    heading: ['LaneFlow 管交通，', '你的引擎管世界'],
    text: '就拿这个网页来说：车在哪、朝哪开、开多快，灯是什么颜色，由 LaneFlow 给出；画面全是网页自己画的。',
    ours: {
      title: 'LaneFlow 负责',
      items: [
        '跟车、刹车、保持车距',
        '信号灯、等待区和冲突区的路权',
        '停车：预约车位、驶入、驶离',
        '保存快照、恢复现场，运行中切换路网',
      ],
    },
    yours: {
      title: '你的引擎负责',
      items: [
        '发车：哪些车、什么时候走',
        '路线规划：每辆车走哪条路',
        '车辆模型、路面外观和镜头',
        '创建、绑定和移除实体',
      ],
    },
  },
  parts: {
    heading: ['从路网到画面'],
    text: '先用代码描述道路，编译、检查一次，就能供多场模拟共用。目前没有图形编辑器，也不能直接导入 OpenStreetMap 这类地图。',
    roads: { title: '你的道路', text: '用代码写出车道、路口、信号灯和车位。' },
    artifact: { title: '受检制品', text: '编译好、通过检查的路网。' },
    revision: { title: '共享路网修订', text: '装进内存的路网，只读。' },
    world: { title: 'TrafficWorld', text: '一场模拟。管理所有车辆，按固定步长推进。' },
    spatial: { title: 'SpatialSession', text: '可选。算出每辆车在空间中的位置和朝向。' },
    host: { title: '你的引擎', text: '决定何时推进，再把结果画出来。' },
    frame: '一帧的 Rust 代码',
    stepComment: '// 让交通往前走 16 毫秒',
    poseComment: '// 取出每辆车的位姿，摆进场景',
    frameNote:
      '每辆车的句柄始终不变，用它来找对应的实体。走完路线或停进车库的车没有位姿，但并没有被移除。',
    more: { text: '架构说明', href: source('architecture') },
  },
  status: {
    heading: ['现在能做什么'],
    text: 'LaneFlow 还没到 1.0，目前只能从源码使用，接口和格式随时可能改动。它不做专业的交通工程分析。',
    now: {
      title: '已经可用',
      items: [
        '机动车交通，包括信号灯、路权和停车',
        '保存和恢复运行状态，运行中切换路网',
        'Bevy 0.20 参考适配器',
        '不开窗口、不接引擎也能运行',
      ],
    },
    notYet: {
      title: '目前没有',
      items: [
        'crates.io 上的发布包',
        '行人、自行车和轨道交通',
        '其他引擎的官方适配器',
        '浏览器正式支持（上面的演示只是一个场景）',
      ],
    },
    more: { text: '全部能力与限制', href: source('capabilities') },
  },
  start: {
    heading: ['从源码运行'],
    text: '装好 Git 和 rustup，运行下面的命令，就能在 Bevy 窗口里打开页首的那段路，有 100 辆车。',
    codeLabel: '运行带窗口示例的命令',
    more: { text: '更多示例、无窗口运行和接入引擎', href: '/zh/get-started/' },
  },
};

export const copy: Readonly<Record<Language, HomeCopy>> = { en, zh };
