/** 架构页文案。两种语言共用同一个结构，缺一段时类型检查失败。 */
import type { Language } from '../links';

interface Item {
  readonly title: string;
  readonly text: string;
}

interface Duty {
  readonly topic: string;
  readonly host: string;
  readonly laneflow: string;
}

export interface ArchitectureCopy {
  readonly title: string;
  readonly description: string;
  readonly heading: string;
  readonly lead: string;
  readonly duties: {
    readonly heading: string;
    readonly text: string;
    readonly topic: string;
    readonly host: string;
    readonly rows: readonly Duty[];
  };
  readonly data: {
    readonly heading: string;
    readonly text: string;
    /** 五个阶段的名称，与图中的五列对应。 */
    readonly stages: readonly [string, string, string, string, string];
    readonly roads: Item;
    readonly vehicles: Item;
    readonly roadFile: Item;
    readonly vehicleFile: Item;
    readonly revision: Item;
    readonly profiles: Item;
    readonly world: Item;
    readonly poses: Item;
    readonly state: Item;
  };
  readonly step: {
    readonly heading: string;
    readonly text: string;
    /** 一次步进的五个阶段，与图中的五列对应。 */
    readonly phases: readonly [Item, Item, Item, Item, Item];
    readonly parallel: string;
    readonly serial: string;
    readonly threads: string;
    readonly timeline: string;
    readonly finished: string;
    readonly board: string;
    readonly note: string;
  };
  readonly rules: { readonly heading: string; readonly items: readonly Item[] };
  readonly crates: {
    readonly heading: string;
    readonly text: string;
    readonly rows: readonly { readonly names: readonly string[]; readonly text: string; readonly when: string }[];
  };
  readonly next: {
    readonly heading: string;
    readonly capabilities: string;
    readonly start: string;
    readonly document: string;
  };
}

export const architecture: Readonly<Record<Language, ArchitectureCopy>> = {
  en: {
    title: 'Architecture | LaneFlow',
    description:
      'What the host does and what LaneFlow does, how a road description becomes live traffic, and what happens in one fixed step.',
    heading: 'Architecture',
    lead: 'LaneFlow is a set of Rust libraries that run inside the host process. They compute vehicle motion, signals and right of way.',
    duties: {
      heading: 'What each side does',
      text: 'The host decides what should happen. LaneFlow checks whether it can happen and works out the traffic.',
      topic: 'Area',
      host: 'Host',
      rows: [
        {
          topic: 'Roads',
          host: 'Writes or generates the description of the road network.',
          laneflow: 'Compiles the description and checks its connections, geometry, signals and right of way.',
        },
        {
          topic: 'Vehicle types',
          host: 'Supplies the dimensions and car-following parameters of each type.',
          laneflow: 'Checks that a vehicle fits every road and turn on its route.',
        },
        {
          topic: 'Trips',
          host: 'Decides when each vehicle departs, where it goes and which route it takes.',
          laneflow: 'Checks that the route is connected and open to the vehicle, and refuses to place vehicles on top of each other.',
        },
        {
          topic: 'Time',
          host: 'Decides how many steps to run each frame, and when to pause or fast-forward.',
          laneflow: 'Advances the whole world by one fixed step at a time.',
        },
        {
          topic: 'Parking',
          host: 'Picks a space or a garage for the vehicle.',
          laneflow: 'Keeps track of reservations and occupancy, and checks for approaching traffic before a vehicle pulls out.',
        },
        {
          topic: 'Rendering',
          host: 'Creates the entities and draws vehicles, roads and signals.',
          laneflow: 'Provides the poses of vehicles that are driving or parked in a space, and the state of every signal.',
        },
        {
          topic: 'Road changes',
          host: 'Compiles the new network and starts the switch.',
          laneflow: 'Checks that every vehicle can carry on, then switches the whole network at once.',
        },
        {
          topic: 'Saved games',
          host: 'Stores the snapshot along with the road and vehicle files.',
          laneflow: 'Produces the snapshot and restores the world from it.',
        },
      ],
    },
    data: {
      heading: 'From road description to live traffic',
      text: 'The compiler writes a road file only when the description passes every check, and the static network library builds the shared road network from that file. The host has to verify the network against the road file before its first use. Vehicle types live in a file of their own, so changing them does not mean recompiling the roads.',
      stages: ['Describe', 'Compile', 'Load', 'Run', 'Output'],
      roads: { title: 'Road description', text: 'Lanes, junctions, signals and right of way, in code or LFRE' },
      vehicles: { title: 'Vehicle types', text: 'Classes, dimensions and car-following parameters' },
      roadFile: { title: 'Road file', text: 'LFCA, compiled and checked' },
      vehicleFile: { title: 'Vehicle file', text: 'LFPS, compiled and checked' },
      revision: { title: 'Shared road network', text: 'Read-only, in memory, verified by the host before use' },
      profiles: { title: 'Vehicle type set', text: 'Read-only, in memory' },
      world: { title: 'TrafficWorld', text: 'Vehicles, routes, signals and right of way of one simulation' },
      poses: { title: 'Poses in 3D', text: 'From SpatialSession, which is optional' },
      state: { title: 'Traffic state', text: 'Signals, parking and traffic observations' },
    },
    step: {
      heading: 'One fixed step',
      text: 'Every step starts from the complete state committed by the step before it. Results do not depend on the number of threads.',
      phases: [
        { title: 'Read', text: 'Index where every vehicle is, from the last committed state.' },
        { title: 'Plan', text: 'Work out each vehicle’s desired speed and the stop lines it has to respect.' },
        { title: 'Arbitrate', text: 'Decide, in one fixed order, which vehicles may enter waiting zones and conflict zones.' },
        { title: 'Move', text: 'Compute the new speed and position of each vehicle under those decisions.' },
        { title: 'Commit', text: 'All new states take effect together. If anything fails, the step is discarded.' },
      ],
      parallel: 'Parallel',
      serial: 'One thread',
      threads: 'Threads',
      timeline: 'Progress through the step',
      finished: 'Step complete',
      board: 'A junction seen from above, with the vehicles each phase is working on.',
      note: 'The host sets the number of threads. Vehicle positions come from a recorded simulation, with the motion of one step exaggerated. The timeline is a diagram: it shows which work runs in parallel, not measured times.',
    },
    rules: {
      heading: 'What you can rely on',
      items: [
        {
          title: 'Precision is the same everywhere',
          text: 'Positions along a lane are stored in whole millimetres and speeds in millimetres per second, so precision does not drop far from the origin.',
        },
        {
          title: 'Worlds share one network',
          text: 'Several worlds can use the same road network in memory while each advances on its own.',
        },
        {
          title: '3D geometry is optional',
          text: 'A server that draws nothing can leave the geometry for 3D poses out of memory.',
        },
        {
          title: 'Commands never half apply',
          text: 'When LaneFlow refuses a command, the world stays exactly as it was before the call.',
        },
      ],
    },
    crates: {
      heading: 'Pick the libraries you need',
      text: 'The runtime depends on neither the geometry library nor any engine.',
      rows: [
        {
          names: ['laneflow-runtime', 'laneflow-static-network'],
          text: 'The traffic world, and the loader for compiled files.',
          when: 'Always',
        },
        {
          names: ['laneflow-format', 'laneflow-static-contract'],
          text: 'File format checks and the identifier types the other libraries share.',
          when: 'Always',
        },
        { names: ['laneflow-spatial'], text: 'Vehicle poses in 3D space.', when: 'To draw vehicles' },
        { names: ['laneflow-bevy'], text: 'The adapter for Bevy 0.20.', when: 'With Bevy' },
        { names: ['laneflow-compiler'], text: 'The compiler for road descriptions and vehicle types.', when: 'To build networks' },
      ],
    },
    next: {
      heading: 'Read next',
      capabilities: 'Capabilities and limits',
      start: 'Connect your engine',
      document: 'Full architecture reference (Chinese only)',
    },
  },
  zh: {
    title: '架构 | LaneFlow',
    description: '应用与 LaneFlow 的职责划分、从道路描述到交通模拟的数据流程，以及单个时间步的计算过程。',
    heading: '架构',
    lead: 'LaneFlow 以 Rust 库的形式集成到应用中，负责计算车辆运动、信号灯状态和路权。',
    duties: {
      heading: '应用与 LaneFlow 的职责划分',
      text: '应用提出交通需求，LaneFlow 负责校验并完成交通计算。',
      topic: '事项',
      host: '应用',
      rows: [
        {
          topic: '路网',
          host: '编写或生成道路描述。',
          laneflow: '编译道路描述，并校验其中的道路连接、几何、信号控制和路权规则。',
        },
        {
          topic: '车型',
          host: '提供各款车型的尺寸和跟驰参数。',
          laneflow: '检查车型是否满足路线上所有路段和转向的通行要求。',
        },
        {
          topic: '出行',
          host: '决定每辆车的出发时刻、目的地和路线。',
          laneflow: '检查路线的连通性和通行权限，并拒绝会造成车辆重叠的生成请求。',
        },
        {
          topic: '时间推进',
          host: '决定每帧推进的步数，并控制暂停和快进。',
          laneflow: '以固定步长更新所有车辆和信号灯的状态。',
        },
        {
          topic: '停车',
          host: '为车辆指定车位或车库。',
          laneflow: '管理车位的预约和占用，并在车辆离场前检查后方来车。',
        },
        {
          topic: '渲染',
          host: '创建实体并渲染车辆、道路和信号灯。',
          laneflow: '提供行驶中和停放在车位上的车辆位姿，以及每组信号灯的状态。',
        },
        {
          topic: '路网切换',
          host: '编译新路网并发起切换。',
          laneflow: '确认所有车辆都能在新路网上继续行驶后完成整体切换。',
        },
        {
          topic: '存档',
          host: '保存快照以及对应的路网文件和车型文件。',
          laneflow: '生成快照，并从快照恢复完整的交通状态。',
        },
      ],
    },
    data: {
      heading: '从道路描述到交通模拟',
      text: '编译器对道路描述进行完整检查后生成路网文件，静态路网库再将其构建为共享路网。应用需要在首次使用前认证共享路网与路网文件一致。车型参数独立编译，调整车型时无需重新编译路网。',
      stages: ['编制', '编译', '加载', '运行', '输出'],
      roads: { title: '道路描述', text: '车道、路口、信号与路权规则，支持 LFRE 格式' },
      vehicles: { title: '车型参数', text: '类别、尺寸与跟驰参数' },
      roadFile: { title: '路网文件', text: 'LFCA 格式，通过检查的路网数据' },
      vehicleFile: { title: '车型文件', text: 'LFPS 格式，通过检查的车型数据' },
      revision: { title: '共享路网', text: '内存中的只读数据，使用前由应用认证' },
      profiles: { title: '车型配置集', text: '内存中的只读车型数据' },
      world: { title: 'TrafficWorld', text: '车辆、路线、信号和路权的实时状态' },
      poses: { title: '三维位姿', text: '由可选的空间模块根据车道位置计算' },
      state: { title: '交通状态', text: '信号灯状态、停车占用和交通观测数据' },
    },
    step: {
      heading: '单个时间步的计算流程',
      text: 'LaneFlow 在每个时间步根据上一步的完整状态求解新状态，并行计算与串行计算的结果严格一致。',
      phases: [
        { title: '读取', text: '根据上一步的状态建立车辆位置索引。' },
        { title: '规划', text: '计算每辆车的期望速度和停止线约束。' },
        { title: '裁决', text: '按固定顺序裁决车辆能否进入等待区和冲突区。' },
        { title: '运动', text: '根据裁决结果计算每辆车的新速度和新位置。' },
        { title: '提交', text: '所有新状态同时生效，计算失败时保持上一步的状态不变。' },
      ],
      parallel: '并行计算',
      serial: '单线程计算',
      threads: '线程数',
      timeline: '时间步的进度',
      finished: '完成',
      board: '俯视的路口，标出各阶段正在计算的车辆。',
      note: '线程数由应用指定。车辆位置取自实际模拟，单步位移经过放大；时间线用于说明各项工作的并行关系，不代表实测耗时。',
    },
    rules: {
      heading: '设计保证',
      items: [
        {
          title: '精度与坐标无关',
          text: '车辆的车道位置和速度分别以整数毫米和整数毫米每秒存储，远离坐标原点时精度保持不变。',
        },
        {
          title: '多个模拟共享路网',
          text: '多个相互独立的模拟可以共享内存中的同一份路网数据。',
        },
        {
          title: '按需加载三维几何',
          text: '无需渲染的服务器可以不加载用于计算三维位姿的几何数据，以减少内存占用。',
        },
        {
          title: '命令具有原子性',
          text: '被拒绝的命令不会改变任何模拟状态。',
        },
      ],
    },
    crates: {
      heading: '按需选用的库',
      text: '交通运行时独立于空间几何库和任何引擎。',
      rows: [
        {
          names: ['laneflow-runtime', 'laneflow-static-network'],
          text: '交通模拟，以及路网文件和车型文件的加载。',
          when: '必需',
        },
        {
          names: ['laneflow-format', 'laneflow-static-contract'],
          text: '文件格式校验和各库共用的标识类型。',
          when: '必需',
        },
        { names: ['laneflow-spatial'], text: '车辆三维位姿的计算。', when: '渲染车辆时' },
        { names: ['laneflow-bevy'], text: 'Bevy 0.20 适配器。', when: '使用 Bevy 时' },
        { names: ['laneflow-compiler'], text: '道路描述和车型参数的编译器。', when: '编制路网时' },
      ],
    },
    next: {
      heading: '延伸阅读',
      capabilities: '能力与限制',
      start: '接入你的引擎',
      document: '完整的架构说明',
    },
  },
};
