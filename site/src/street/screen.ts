/** 街景画好之后的各道工序：色调与光晕、玻璃、换主题或语言的波浪与随之而来的变形。 */
import {
  type Camera,
  Color,
  HalfFloatType,
  type IUniform,
  LinearFilter,
  Mesh,
  type Object3D,
  OrthographicCamera,
  PlaneGeometry,
  Scene,
  ShaderMaterial,
  type Texture,
  Vector2,
  Vector3,
  Vector4,
  type WebGLRenderer,
  WebGLRenderTarget,
} from 'three';
import { glsl } from './glsl';
import bend from './shaders/bend.frag.glsl?raw';
import blur from './shaders/blur.frag.glsl?raw';
import bright from './shaders/bright.frag.glsl?raw';
import develop from './shaders/develop.frag.glsl?raw';
import encode from '../optics/shaders/encode.glsl?raw';
import front from '../optics/shaders/front.glsl?raw';
import glassShape from '../optics/shaders/glass.glsl?raw';
import glow from '../optics/shaders/glow.glsl?raw';
import pull from '../optics/shaders/pull.glsl?raw';
import glass from './shaders/glass.frag.glsl?raw';
import merge from './shaders/merge.frag.glsl?raw';
import quad from './shaders/quad.vert.glsl?raw';

/** 同时显示的玻璃块数上限。 */
export const MAX_PANES = 12;

/** 光晕由近到远的三层，各为画面边长的几分之一。 */
const GLOWS = [4, 9, 22] as const;

type Target = WebGLRenderTarget;

function target(options: ConstructorParameters<typeof WebGLRenderTarget>[2] = {}): Target {
  return new WebGLRenderTarget(4, 4, {
    type: HalfFloatType,
    minFilter: LinearFilter,
    magFilter: LinearFilter,
    depthBuffer: false,
    ...options,
  });
}

function list<T>(count: number, make: () => T): T[] {
  return Array.from({ length: count }, make);
}

function pass<Uniforms extends Record<string, IUniform>>(
  uniforms: Uniforms,
  fragment: string,
  defines: Record<string, string> = {},
): ShaderMaterial & { uniforms: Uniforms } {
  const material = new ShaderMaterial({
    uniforms,
    defines,
    vertexShader: glsl(quad),
    fragmentShader: fragment,
    depthTest: false,
    depthWrite: false,
  });
  return material as ShaderMaterial & { uniforms: Uniforms };
}

const texture = (from?: Target): IUniform<Texture | null> => ({ value: from?.texture ?? null });

/** 全部玻璃的位置与样子，即 `Screen.glass` 中随排版变化的参数。 */
function glassLayout() {
  return {
    paneCount: { value: 0 },
    paneBox: { value: list(MAX_PANES, () => new Vector4()) },
    paneLook: { value: list(MAX_PANES, () => new Vector4()) },
    paneTint: { value: list(MAX_PANES, () => new Color()) },
    paneNextTint: { value: list(MAX_PANES, () => new Color()) },
    paneNextAmount: { value: list(MAX_PANES, () => 0) },
    lensBox: { value: [new Vector4(), new Vector4(), new Vector4()] as const },
    lensLook: { value: [new Vector4(), new Vector4(), new Vector4()] as const },
    wordsBox: { value: new Vector4() },
    track: { value: new Vector4() },
    trackFill: { value: 0 },
  };
}

export type GlassLayout = ReturnType<typeof glassLayout>;

export class Screen {
  /** 每个 CSS 像素对应的画面像素。 */
  ratio = 1;
  /** 画面的大小，单位为 CSS 像素。 */
  width = 1;
  height = 1;
  readonly #renderer: WebGLRenderer;
  readonly #scene = target({ samples: 4, depthBuffer: true });
  readonly #street = target();
  readonly #before = target();
  readonly #after = target();
  readonly #page = target();
  /** 磨砂玻璃背后的画面，先缩到二分之一，再缩到六分之一。 */
  readonly #soft = { near: [target(), target()], far: [target(), target()] } as const;
  readonly #glows = GLOWS.map((share) => ({ share, main: target(), spare: target() }));
  readonly #camera = new OrthographicCamera(-1, 1, 1, -1, 0, 1);
  readonly #quad = new Mesh(new PlaneGeometry(2, 2));
  readonly #flat = new Scene();

  readonly #size = { value: new Vector2(1, 1) };
  /** 波前的圆心、半径与宽度；宽度为 0 时没有波浪。 */
  readonly wave = { value: new Vector4(0, 0, 0, 0) };
  readonly beat = { value: 0 };
  /** 玻璃此刻的排版，每一帧由 panes.ts 写入。 */
  readonly layout = glassLayout();

  readonly develop = pass(
    {
      source: texture(this.#scene),
      glowNear: texture(this.#glows[0]?.main),
      glowMiddle: texture(this.#glows[1]?.main),
      glowFar: texture(this.#glows[2]?.main),
      page: { value: new Color() },
      mist: { value: 0 },
      mistShape: { value: new Vector3() },
      bloom: { value: 0 },
    },
    glsl(develop),
  );
  readonly glass = pass(
    {
      street: texture(this.#street),
      frosted: texture(this.#soft.far[0]),
      size: this.#size,
      ratio: { value: 1 },
      nights: { value: new Vector2() },
      wave: this.wave,
      beat: this.beat,
      words: texture(),
      ...this.layout,
    },
    glsl(front, encode, glassShape, glass),
    { PANES: String(MAX_PANES) },
  );
  readonly merge = pass(
    {
      before: texture(this.#before),
      after: texture(this.#after),
      size: this.#size,
      wave: this.wave,
      beat: this.beat,
      dusk: { value: 1 },
      isClear: { value: 0 },
    },
    glsl(front, glow, merge),
  );
  readonly bend = pass(
    {
      street: texture(this.#page),
      wordsBefore: texture(),
      wordsAfter: texture(),
      label: texture(),
      labelBox: { value: new Vector4(0, 0, 1, 1) },
      labelAlpha: { value: 0 },
      size: this.#size,
      wave: this.wave,
      beat: this.beat,
      pull: { value: 0 },
      reach: { value: 1 },
    },
    glsl(front, encode, bend, pull),
  );
  readonly #bright = pass({ source: texture(this.#scene), pixel: { value: new Vector2() } }, glsl(bright));
  readonly #blur = pass({ source: texture(), pixel: { value: new Vector2() } }, glsl(blur));

  constructor(renderer: WebGLRenderer) {
    this.#renderer = renderer;
    this.#quad.frustumCulled = false;
    this.#flat.add(this.#quad);
  }

  resize(width: number, height: number, ratio: number): void {
    this.width = width;
    this.height = height;
    this.ratio = ratio;
    const pixels: readonly [number, number] = [Math.round(width * ratio), Math.round(height * ratio)];
    this.#scene.setSize(...pixels);
    this.#street.setSize(...pixels);
    const shrink = (item: Target, share: number): void =>
      item.setSize(Math.max(2, Math.round(width / share)), Math.max(2, Math.round(height / share)));
    for (const item of this.#soft.near) shrink(item, 2);
    for (const item of this.#soft.far) shrink(item, 6);
    for (const { share, main, spare } of this.#glows) {
      shrink(main, share);
      shrink(spare, share);
    }
    this.#size.value.set(...pixels);
    this.glass.uniforms.ratio.value = ratio;
  }

  /**
   * 编译 `scene` 用到的着色器。显卡驱动在后台编译，期间页面仍可操作；不提前编译，第一次绘制就会一直等到全部完成。
   * `within` 是它将要放入的场景，默认是它自己。
   */
  async prepare(scene: Object3D, camera: Camera, within?: Scene): Promise<void> {
    this.#renderer.setRenderTarget(this.#scene);
    await this.#renderer.compileAsync(scene, camera, within);
  }

  /** 编译各道工序的着色器，不含只在换主题或语言时使用的。 */
  async preparePasses(): Promise<void> {
    const compile = (material: ShaderMaterial, to: Target | null): Promise<unknown> => {
      this.#quad.material = material;
      this.#renderer.setRenderTarget(to);
      return this.#renderer.compileAsync(this.#flat, this.#camera);
    };
    await Promise.all([
      ...[this.develop, this.#bright, this.#blur].map((material) => compile(material, this.#street)),
      compile(this.glass, null),
    ]);
  }

  /** 把元素的位置写成着色器使用的中心与半宽、半高；`grow` 让它绕中心缩放。 */
  box(to: Vector4, left: number, top: number, width: number, height: number, grow = 1): void {
    const { ratio } = this;
    to.set(
      (left + width / 2) * ratio,
      (this.height - top - height / 2) * ratio,
      (width / 2) * ratio * grow,
      (height / 2) * ratio * grow,
    );
  }

  draw(scene: Scene, camera: Camera): void {
    this.#shoot(scene, camera, this.#street);
    this.#drawGlass(null);
  }

  /** 街景没有变化，只有玻璃在移动时使用，省去绘制街景。 */
  redrawGlass(): void {
    this.#run(this.glass, null);
  }

  /** 换主题时，同一帧先后按两种主题画一遍；`dress` 在每一遍之前换好布景。 */
  drawTurning(scene: Scene, camera: Camera, dress: (after: boolean) => void): void {
    this.#prepareTurning();
    dress(false);
    this.#shoot(scene, camera, this.#before);
    dress(true);
    this.#shoot(scene, camera, this.#after);
    this.#run(this.merge, this.#street);
    this.#drawGlass(this.#page);
    this.#run(this.bend, null);
  }

  /** 换语言时街景不变，只把玻璃按换之前的排版 `before` 与现在的排版各画一遍。 */
  drawRelaid(scene: Scene, camera: Camera, before: GlassLayout): void {
    this.#prepareTurning();
    this.#shoot(scene, camera, this.#street);
    Object.assign(this.glass.uniforms, before);
    this.#drawGlass(this.#before);
    Object.assign(this.glass.uniforms, this.layout);
    this.#run(this.glass, this.#after);
    this.#run(this.merge, this.#page);
    this.#run(this.bend, null);
  }

  /** 波浪结束，释放只在这期间使用的画面。 */
  releaseTurning(): void {
    for (const item of [this.#before, this.#after, this.#page]) {
      item.dispose();
      item.setSize(4, 4);
    }
  }

  #prepareTurning(): void {
    const { width, height } = this.#street;
    for (const item of [this.#before, this.#after, this.#page]) item.setSize(width, height);
  }

  #shoot(scene: Scene, camera: Camera, to: Target): void {
    this.#renderer.setRenderTarget(this.#scene);
    this.#renderer.render(scene, camera);
    if (this.develop.uniforms.bloom.value > 0) this.#glow();
    this.#run(this.develop, to);
  }

  #drawGlass(to: Target | null): void {
    const { near, far } = this.#soft;
    this.#soften(this.#street, near[1], near[0]);
    this.#soften(near[0], far[1], far[0]);
    this.#run(this.glass, to);
  }

  #glow(): void {
    const [near, middle, far] = this.#glows;
    if (!near || !middle || !far) return;
    this.#bright.uniforms.pixel.value.set(0.5 / near.main.width, 0.5 / near.main.height);
    this.#run(this.#bright, near.main);
    this.#soften(near.main, near.spare, near.main);
    this.#soften(near.main, middle.spare, middle.main);
    this.#soften(middle.main, far.spare, far.main);
    this.#soften(far.main, far.spare, far.main);
  }

  /** 先横后竖的高斯模糊。 */
  #soften(from: Target, between: Target, to: Target): void {
    const { source, pixel } = this.#blur.uniforms;
    source.value = from.texture;
    pixel.value.set(1 / between.width, 0);
    this.#run(this.#blur, between);
    source.value = between.texture;
    pixel.value.set(0, 1 / to.height);
    this.#run(this.#blur, to);
  }

  #run(material: ShaderMaterial, to: Target | null): void {
    this.#quad.material = material;
    this.#renderer.setRenderTarget(to);
    this.#renderer.render(this.#flat, this.#camera);
  }
}
