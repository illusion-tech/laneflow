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
    'LaneFlow is an embeddable, engine-agnostic road traffic runtime and toolchain written in Rust. Watch it run live in your browser.',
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
    text: 'LaneFlow is a road traffic runtime and toolchain written in Rust. It decides how cars follow, stop and give way, and your engine draws them. The street you see here is LaneFlow running live in your browser.',
    start: 'Run it from source',
    verify: 'Check a run',
    scene: 'A signalled junction seen from above. Cars queue at the red light and move off on green.',
    sceneHelp: 'Drag or use the arrow keys to look around. Click a car to follow it.',
    still: 'The picture is a still image. The live demo needs JavaScript and WebAssembly.',
    scenery:
      'This page draws the buildings, trees, road markings and car bodies. They are not part of LaneFlow.',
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
    text: 'Pick a seed. The page simulates 100 cars for 96 seconds, which is 6,000 fixed steps, and hashes every car position, heading and speed and every signal along the way. It then compares the hash with the one from the native program.',
    seed: 'Seed',
    run: 'Run the check',
    plot: 'Chart of car positions over time in one eastbound lane. Lines go flat while cars wait at a red light.',
    plotNote:
      'Each line is one car in an eastbound lane. A flat line is a car waiting at a red light. A line that ends at a junction is a car moving into the next lane.',
    browser: 'Your browser',
    native: 'Native program',
    idle: 'Not checked yet',
    limits:
      'The native hash comes from the same source, computed when this site was built. The check covers this one scene in this browser. It is not a promise that every platform gives identical results.',
  },
  roles: {
    heading: ['LaneFlow runs the traffic.', 'Your engine runs the world.'],
    text: 'This page is a host like any other. It draws the road, the buildings and the cars. LaneFlow only supplies where each car is, which way it faces, how fast it moves, and the colour of each signal.',
    ours: {
      title: 'LaneFlow handles',
      items: [
        'Car following, braking and gaps',
        'Right of way at signals, waiting zones and conflict zones',
        'Reserving, entering and leaving parking spaces',
        'Snapshots, restore, and switching the road network mid-run',
      ],
    },
    yours: {
      title: 'Your engine handles',
      items: [
        'Who sets off, and when',
        'Which route each car takes, and how it is found',
        'Car models, road surfaces and cameras',
        'Creating, binding and removing entities',
      ],
    },
    codeLabel: 'Rust code for one frame',
    stepComment: '// Advance one fixed step',
    poseComment: '// Read the committed poses and place each car',
  },
  parts: {
    heading: ['How the parts fit'],
    text: 'The road network is checked before it runs. After that, everything shares one copy of it.',
    artifact: { title: 'Checked artifact', text: 'Your road network, compiled and checked.' },
    revision: {
      title: 'Shared network revision',
      text: 'One read-only network in memory, shared by every world that uses it.',
    },
    world: { title: 'TrafficWorld', text: 'Holds the cars and advances them one fixed step at a time.' },
    spatial: {
      title: 'SpatialSession',
      text: 'Optional. Turns committed traffic into positions and headings in space.',
    },
    host: { title: 'Your engine', text: 'Decides when to step, reads the result and draws it.' },
    more: { text: 'Architecture (Chinese only)', href: source('architecture') },
  },
  status: {
    heading: ['Where it stands'],
    text: 'LaneFlow has not reached 1.0 and has no release yet. It is source only for now, and its API and formats may change without notice.',
    now: {
      title: 'Available from source',
      items: [
        'Motor traffic on roads, with signals, right of way and parking',
        'Saving and restoring a running world, and switching its road network',
        'A reference adapter for Bevy 0.20',
        'Running without a window or an engine',
      ],
    },
    notYet: {
      title: 'Not available',
      items: [
        'Packages on crates.io',
        'Pedestrians, bicycles and rail',
        'Official adapters for other engines',
        'Browser support; the demo above is a single scene',
        'Professional traffic engineering analysis',
      ],
    },
    more: {
      text: 'Current capabilities and limits (Chinese only)',
      href: source('capabilities'),
    },
  },
  start: {
    heading: ['Run it from source'],
    text: 'You need Git and rustup. The repository pins its own Rust version. This opens the smallest Bevy example, with two cars on a road.',
    codeLabel: 'Commands to run the quickstart example',
    copy: 'Copy commands',
    links: [
      { text: 'More Bevy examples (Chinese only)', href: source('bevyExamples') },
      {
        text: 'Integrate without a window (Chinese only)',
        href: source('sourceIntegration'),
      },
    ],
  },
  footer: {
    license: 'LaneFlow is licensed under Apache-2.0.',
    links: [
      { text: 'Third-party notices', href: '/third-party-notices.txt' },
      { text: 'Source', href: repository },
      { text: 'Report a problem', href: `${repository}/issues` },
    ],
  },
};

const zh: HomeCopy = {
  lang: 'zh-CN',
  path: '/zh/',
  title: 'LaneFlow：把道路交通嵌进你的引擎',
  description:
    'LaneFlow 是用 Rust 写的道路交通运行时与工具链，可以嵌入你的程序，不依赖特定引擎。打开首页，就能看到它在你的浏览器里实时运行。',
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
    heading: ['把道路交通', '嵌进你的引擎'],
    text: 'LaneFlow 是用 Rust 写的道路交通运行时与工具链。车怎么跟、怎么停、谁先走，由它决定；画面交给你的引擎。你看到的这个路口，正在你的浏览器里实时运行。',
    start: '从源码运行',
    verify: '核对一次运行',
    scene: '俯瞰一个信号路口：车辆在红灯前排队，绿灯时驶过。',
    sceneHelp: '拖动或按方向键移动画面，点一辆车可以跟随它。',
    still: '画面是一张静态图。实时演示需要 JavaScript 与 WebAssembly。',
    scenery: '楼房、树木、路面标线与车身由本页绘制，不属于 LaneFlow。',
    controls: {
      label: '演示控制',
      speed: '速度',
      vehicles: '车辆',
      seed: '种子',
      follow: '跟随一辆车',
      home: '回到路口',
    },
  },
  same: {
    heading: ['同一个种子，', '每次都是同一段车流'],
    text: '选一个种子，本页会从头模拟 100 辆车的 96 秒，也就是 6000 个固定步，把每一步全部车辆的位置、朝向、速度和灯色累加成一个哈希，再与原生程序的结果比较。',
    seed: '种子',
    run: '开始核对',
    plot: '一条东向车道上各辆车的位置随时间变化的图。车辆等红灯时，线条变平。',
    plotNote:
      '每条线是东向车道上的一辆车。线条变平，是车停在红灯前；线条在路口结束，是车驶入了旁边的车道。',
    browser: '你的浏览器',
    native: '原生程序',
    idle: '尚未核对',
    limits:
      '原生结果来自同一份源码，在构建本站时算出。这里只核对这一个场景在这个浏览器里的结果，不表示所有平台都会得到相同的结果。',
  },
  roles: {
    heading: ['LaneFlow 管交通，', '你的引擎管世界'],
    text: '这个页面就是一个宿主：道路、楼房和车身都由网页自己画。LaneFlow 只给出每辆车的位置、朝向与速度，以及每盏灯的颜色。',
    ours: {
      title: 'LaneFlow 负责',
      items: [
        '跟车、制动和车间距',
        '信号灯、等待区和冲突区的路权',
        '车位的预约、停入和离场',
        '快照、恢复，以及运行中切换路网',
      ],
    },
    yours: {
      title: '你的引擎负责',
      items: [
        '谁在什么时候出发',
        '每辆车走哪条路线，路线怎样找',
        '车辆模型、路面外观和镜头',
        '实体的创建、绑定和移除',
      ],
    },
    codeLabel: '一帧的 Rust 代码',
    stepComment: '// 推进一个固定步',
    poseComment: '// 读取已提交的位姿，摆放每辆车',
  },
  parts: {
    heading: ['各部分怎样配合'],
    text: '路网先经过检查才能运行，之后所有使用者共享同一份。',
    artifact: { title: '受检制品', text: '编译并检查过的路网。' },
    revision: { title: '共享路网修订', text: '内存中的一份只读路网，由使用它的所有世界共享。' },
    world: { title: 'TrafficWorld', text: '保存车辆，每次推进一个固定步。' },
    spatial: { title: 'SpatialSession', text: '可选。把已提交的交通状态换算成空间中的位置与朝向。' },
    host: { title: '你的引擎', text: '决定何时推进，读取结果并画出来。' },
    more: { text: '架构说明', href: source('architecture') },
  },
  status: {
    heading: ['目前的状态'],
    text: 'LaneFlow 还没有到 1.0，也还没有发布版本，目前只能从源码使用。接口与格式可能直接调整。',
    now: {
      title: '从源码可用',
      items: [
        '道路机动车交通，包括信号、路权和停车',
        '保存和恢复运行状态，运行中切换路网',
        'Bevy 0.20 参考适配器',
        '不开窗口、不接引擎也能运行',
      ],
    },
    notYet: {
      title: '不提供',
      items: [
        'crates.io 上的包',
        '行人、自行车与轨道交通',
        '其他引擎的正式适配器',
        '浏览器平台支持，上面的演示只是一个场景',
        '专业交通工程分析',
      ],
    },
    more: { text: '当前能力与限制', href: source('capabilities') },
  },
  start: {
    heading: ['从源码运行'],
    text: '需要 Git 与 rustup，Rust 版本由仓库指定。下面的命令打开最小的 Bevy 示例：两辆车沿车道行驶。',
    codeLabel: '运行 quickstart 示例的命令',
    copy: '复制命令',
    links: [
      { text: '更多 Bevy 示例', href: source('bevyExamples') },
      { text: '无窗口接入', href: source('sourceIntegration') },
    ],
  },
  footer: {
    license: 'LaneFlow 以 Apache-2.0 许可证发布。',
    links: [
      { text: '第三方声明', href: '/third-party-notices.txt' },
      { text: '源码', href: repository },
      { text: '反馈问题', href: `${repository}/issues` },
    ],
  },
};

export const copy: Readonly<Record<Language, HomeCopy>> = { en, zh };
