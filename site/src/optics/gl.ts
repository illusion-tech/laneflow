/** WebGL2 的少量包装：一个铺满画布的片段着色器。首屏的街景另用 three.js。 */
import { glsl } from '../street/glsl';
import quad from './shaders/quad.vert.glsl?raw';

/** 着色器与街景共用，按 three.js 的写法书写，由这段开头换成 WebGL2 的写法。 */
const HEAD = `#version 300 es
precision highp float;
#define varying in
#define texture2D texture
out vec4 drawn;
#define gl_FragColor drawn
`;

type Value = number | readonly number[];

export class Pass {
  readonly canvas: HTMLCanvasElement;
  readonly #gl: WebGL2RenderingContext;
  readonly #program: WebGLProgram;
  readonly #places = new Map<string, WebGLUniformLocation | null>();
  readonly #textures = new Map<string, WebGLTexture>();
  readonly #bound = new Map<string, string>();
  /** 类型为一组数的参数，不能按长度当作向量。 */
  readonly #scalars = new Set<string>();
  #isChecked = false;

  /** 浏览器不支持 WebGL2 时抛出错误。着色器无法编译时，第一次 `draw` 抛出错误。 */
  constructor(canvas: HTMLCanvasElement, sources: readonly string[], options: WebGLContextAttributes) {
    const gl = canvas.getContext('webgl2', { antialias: false, depth: false, ...options });
    if (!gl) throw new Error('浏览器不支持 WebGL2');
    this.canvas = canvas;
    this.#gl = gl;
    const program = gl.createProgram();
    for (const [type, source] of [
      [gl.VERTEX_SHADER, quad],
      [gl.FRAGMENT_SHADER, HEAD + glsl(...sources)],
    ] as const) {
      const shader = gl.createShader(type);
      if (!shader) throw new Error('WebGL 上下文丢失');
      gl.shaderSource(shader, source.trim());
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    this.#program = program;
  }

  get isLost(): boolean {
    return this.#gl.isContextLost();
  }

  /** 编译是否已经完成；不支持查询的浏览器视为完成。 */
  get isReady(): boolean {
    const parallel = this.#gl.getExtension('KHR_parallel_shader_compile');
    return !parallel || Boolean(this.#gl.getProgramParameter(this.#program, parallel.COMPLETION_STATUS_KHR));
  }

  /** 把一张图放进名为 `name` 的纹理。`isLinear` 时取样得到线性的亮度，`isLayered` 时附带逐级缩小的画面。 */
  upload(name: string, image: TexImageSource, { isLinear = false, isLayered = false } = {}): void {
    const gl = this.#gl;
    const texture = this.#textures.get(name) ?? gl.createTexture();
    this.#textures.set(name, texture);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
    gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, true);
    gl.texImage2D(gl.TEXTURE_2D, 0, isLinear ? gl.SRGB8_ALPHA8 : gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, image);
    if (isLayered) gl.generateMipmap(gl.TEXTURE_2D);
    for (const [key, value] of [
      [gl.TEXTURE_MIN_FILTER, isLayered ? gl.LINEAR_MIPMAP_LINEAR : gl.LINEAR],
      [gl.TEXTURE_MAG_FILTER, gl.LINEAR],
      [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE],
      [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE],
    ] as const) {
      gl.texParameteri(gl.TEXTURE_2D, key, value);
    }
  }

  /** 把纹理 `from` 当作着色器中的 `name` 使用；默认两者同名。 */
  bind(name: string, from: string): void {
    this.#bound.set(name, from);
  }

  drop(name: string): void {
    const texture = this.#textures.get(name);
    if (!texture) return;
    this.#gl.deleteTexture(texture);
    this.#textures.delete(name);
  }

  /** `size` 省略时铺满画布，否则只画左下角的这么大。 */
  draw(uniforms: Readonly<Record<string, Value>>, size: readonly number[] = [this.canvas.width, this.canvas.height]): void {
    const gl = this.#gl;
    if (this.isLost) throw new Error('WebGL 上下文丢失');
    if (!this.#isChecked) this.#check();
    const [width = 0, height = 0] = size;
    gl.viewport(0, 0, width, height);
    gl.useProgram(this.#program);
    const names = this.#bound.size ? [...this.#bound] : [...this.#textures.keys()].map((name) => [name, name] as const);
    names.forEach(([name, from], unit) => {
      const texture = this.#textures.get(from);
      if (!texture) return;
      gl.activeTexture(gl.TEXTURE0 + unit);
      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.uniform1i(this.#place(name), unit);
    });
    for (const [name, value] of Object.entries(uniforms)) {
      const place = this.#place(name);
      if (typeof value === 'number') gl.uniform1f(place, value);
      else if (this.#scalars.has(name)) gl.uniform1fv(place, value);
      else if (value.length === 2) gl.uniform2fv(place, value);
      else if (value.length === 3) gl.uniform3fv(place, value);
      else gl.uniform4fv(place, value);
    }
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  #check(): void {
    const gl = this.#gl;
    if (!gl.getProgramParameter(this.#program, gl.LINK_STATUS)) {
      const logs = (gl.getAttachedShaders(this.#program) ?? []).map((shader) => gl.getShaderInfoLog(shader));
      throw new Error(`着色器无法编译：${logs.join('')}`);
    }
    const count = Number(gl.getProgramParameter(this.#program, gl.ACTIVE_UNIFORMS));
    for (let index = 0; index < count; index += 1) {
      const { name = '', type, size = 1 } = gl.getActiveUniform(this.#program, index) ?? {};
      if (type === gl.FLOAT && size > 1) this.#scalars.add(name.replace('[0]', ''));
    }
    this.#isChecked = true;
  }

  /** 归还显存，不等回收。 */
  dispose(): void {
    for (const texture of this.#textures.values()) this.#gl.deleteTexture(texture);
    this.#textures.clear();
    this.#gl.getExtension('WEBGL_lose_context')?.loseContext();
  }

  #place(name: string): WebGLUniformLocation | null {
    let place = this.#places.get(name);
    if (place === undefined) {
      place = this.#gl.getUniformLocation(this.#program, name);
      this.#places.set(name, place);
    }
    return place;
  }
}
