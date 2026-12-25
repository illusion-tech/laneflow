/** 首页文案。两种语言共用同一个结构，缺一段时类型检查失败。 */
import documents from './documents.json';

export type Language = 'en' | 'zh';

interface Link {
  readonly text: string;
  readonly href: string;
}

interface Item {
  readonly title: string;
  readonly text: string;
}

export interface HomeCopy {
  readonly lang: 'en' | 'zh-CN';
  readonly path: string;
  readonly title: string;
  readonly description: string;
  readonly skip: string;
  readonly nav: {
    readonly label: string;
    readonly items: readonly Link[];
    readonly other: Link & { readonly lang: string };
  };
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
    readonly codeLabel: string;
    readonly stepComment: string;
    readonly poseComment: string;
  };
  readonly parts: {
    readonly heading: readonly string[];
    readonly text: string;
    readonly artifact: Item;
    readonly revision: Item;
    readonly world: Item;
    readonly spatial: Item;
    readonly host: Item;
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
    readonly copy: string;
    readonly links: readonly Link[];
  };
  readonly footer: {
    readonly license: string;
    readonly links: readonly Link[];
  };
}

export const repository = 'https://github.com/illusion-tech/laneflow';

const source = (document: keyof typeof documents): string =>
  `${repository}/blob/main/${documents[document]}`;

export const quickstart = `git clone ${repository}.git
cd laneflow
cargo run --locked -p laneflow-bevy --example quickstart --features native-example`;

const en: HomeCopy = {
  lang: 'en',
  path: '/',
  title: 'LaneFlow: road traffic for your engine',
  description:
    'LaneFlow is an embeddable, engine-agnostic road traffic runtime and toolchain written in Rust. See it running live in your browser.',
  skip: 'Skip to content',
  nav: {
    label: 'Main',
    items: [
      { text: 'Determinism', href: '#same' },
      { text: 'Integration', href: '#roles' },
      { text: 'Status', href: '#status' },
      { text: 'Get started', href: '#start' },
      { text: 'GitHub', href: repository },
    ],
    other: { text: '中文', href: '/zh/', lang: 'zh-CN' },
  },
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
    text: 'Given the same version, environment, starting state and inputs, LaneFlow produces the same traffic every time, so you can replay a bug or compare test runs. Pick a seed, run 6,000 steps in your browser, and see if the hash matches the native build.',
    seed: 'Seed',
    run: 'Run the check',
    plot: 'Time-space chart of one eastbound lane. Each line is a car, and lines go flat at red lights.',
    plotNote:
      'Each line is a car in one eastbound lane. It goes flat while the car waits at a red light, and ends at a junction if the car moves over to the next lane.',
    browser: 'Your browser',
    native: 'Native build',
    idle: 'Not run yet',
    limits:
      'The run puts 100 cars on the road for 96 seconds. The hash covers the position, heading and speed of every car and the state of every signal, at every step. The native hash was computed from the same source when this site was built. This is one scene in one browser, not a promise of identical results on every platform.',
  },
  roles: {
    heading: ['LaneFlow runs the traffic.', 'Your engine runs the world.'],
    text: 'Take this page. LaneFlow tells it where each car is, which way it points, how fast it is going, and what color each signal is. The page draws everything you see.',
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
    codeLabel: 'Rust code for one frame',
    stepComment: '// Advance the traffic by 16 ms',
    poseComment: '// Place each car at its new pose',
  },
  parts: {
    heading: ['How it fits together'],
    text: 'A road network is compiled and checked once, then shared by every simulation that uses it.',
    artifact: { title: 'Checked artifact', text: 'Your road network, compiled and checked.' },
    revision: {
      title: 'Shared network revision',
      text: 'The same network in memory, read-only.',
    },
    world: { title: 'TrafficWorld', text: 'One simulation. Holds the cars and moves them in fixed steps.' },
    spatial: {
      title: 'SpatialSession',
      text: 'Optional. Gives each car a position and heading in space.',
    },
    host: { title: 'Your engine', text: 'Decides when to step, then draws the result.' },
    more: { text: 'Architecture (Chinese only)', href: source('architecture') },
  },
  status: {
    heading: ['Where it stands'],
    text: 'LaneFlow is pre-1.0 and has no release yet. You can use it from source, but expect the API and formats to change without notice. It is not a tool for professional traffic engineering analysis.',
    now: {
      title: 'Works today',
      items: [
        'Motor traffic with signals, right of way and parking',
        'Saving and restoring a running simulation',
        'Switching road networks mid-run',
        'A reference adapter for Bevy 0.20',
        'Running headless, with no engine at all',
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
    text: 'With Git and rustup installed, these commands open the smallest Bevy example: two cars on a road. rustup picks the right Rust version for you.',
    codeLabel: 'Commands to run the quickstart example',
    copy: 'Copy commands',
    links: [
      { text: 'More Bevy examples (Chinese only)', href: source('bevyExamples') },
      {
        text: 'Running headless (Chinese only)',
        href: source('sourceIntegration'),
      },
    ],
  },
  footer: {
    license: 'Licensed under Apache-2.0',
    links: [
      { text: 'Third-party notices', href: '/third-party-notices.txt' },
      { text: 'Source code', href: repository },
      { text: 'Report an issue', href: `${repository}/issues` },
    ],
  },
};

const zh: HomeCopy = {
  lang: 'zh-CN',
  path: '/zh/',
  title: 'LaneFlow：可嵌入的道路交通运行时',
  description:
    'LaneFlow 是用 Rust 编写的道路交通运行时与工具链，可以嵌入你的程序，不绑定引擎。打开首页，看它在浏览器里实时运行。',
  skip: '跳到正文',
  nav: {
    label: '主导航',
    items: [
      { text: '确定性', href: '#same' },
      { text: '接入方式', href: '#roles' },
      { text: '现状', href: '#status' },
      { text: '上手', href: '#start' },
      { text: 'GitHub', href: repository },
    ],
    other: { text: 'English', href: '/', lang: 'en' },
  },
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
    text: '只要版本、运行环境、初始状态和输入不变，LaneFlow 每次跑出的车流都一样：bug 能重现，测试能比对。选一个种子，在你的浏览器里跑完 6000 步，看哈希是否与原生程序一致。',
    seed: '种子',
    run: '开始验证',
    plot: '一条东向车道的时空图。每条线是一辆车，等红灯时线条变平。',
    plotNote:
      '每条线是东向车道上的一辆车。线条变平，是在等红灯；在路口断开，是换到了旁边的车道。',
    browser: '你的浏览器',
    native: '原生程序',
    idle: '尚未验证',
    limits:
      '模拟的是 100 辆车行驶 96 秒，哈希涵盖每一步所有车辆的位置、朝向、速度，以及信号灯的状态。原生程序用的是同一份源码，哈希在构建本站时算好。这里只验证一个场景、一个浏览器，不代表所有平台的结果都一致。',
  },
  roles: {
    heading: ['LaneFlow 管交通，', '你的引擎管世界'],
    text: '就拿这个网页来说，LaneFlow 只告诉它每辆车在哪、朝哪开、开多快，每盏灯是什么颜色；你看到的画面，全是网页自己画的。',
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
    codeLabel: '每一帧的 Rust 代码',
    stepComment: '// 让交通往前走 16 毫秒',
    poseComment: '// 取出每辆车的位姿，摆进场景',
  },
  parts: {
    heading: ['从路网到画面'],
    text: '路网先编译、检查，再装进内存，供一场或多场模拟共用。',
    artifact: { title: '受检制品', text: '编译好、通过检查的路网。' },
    revision: { title: '共享路网修订', text: '装进内存的路网，只读。' },
    world: { title: 'TrafficWorld', text: '一场模拟。管理所有车辆，按固定步长推进。' },
    spatial: { title: 'SpatialSession', text: '可选。算出每辆车在空间中的位置和朝向。' },
    host: { title: '你的引擎', text: '决定何时推进，再把结果画出来。' },
    more: { text: '架构说明', href: source('architecture') },
  },
  status: {
    heading: ['现在能做什么'],
    text: 'LaneFlow 还没到 1.0，也没有正式发布，目前只能从源码使用，接口和格式随时可能改动。它不是专业的交通工程分析工具。',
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
    text: '装好 Git 和 rustup，运行下面的命令，就能看到最小的 Bevy 示例：两辆车沿路行驶。rustup 会自动选用合适的 Rust 版本。',
    codeLabel: '运行 quickstart 示例的命令',
    copy: '复制命令',
    links: [
      { text: '更多 Bevy 示例', href: source('bevyExamples') },
      { text: '无窗口接入教程', href: source('sourceIntegration') },
    ],
  },
  footer: {
    license: '采用 Apache-2.0 许可证',
    links: [
      { text: '第三方声明', href: '/third-party-notices.txt' },
      { text: '源代码', href: repository },
      { text: '反馈问题', href: `${repository}/issues` },
    ],
  },
};

export const copy: Readonly<Record<Language, HomeCopy>> = { en, zh };
