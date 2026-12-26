/** 街景的材质：在 three.js 的标准材质中加入升起、截断、夜间灯光与路网图。 */
import {
  Color,
  DoubleSide,
  MeshBasicMaterial,
  MeshDepthMaterial,
  MeshPhysicalMaterial,
  MeshStandardMaterial,
  type Texture,
  Vector3,
  Vector4,
  type WebGLProgramParametersWithUniforms,
} from 'three';
import { glsl } from './glsl';
import { lampDefines } from './layout';
import sceneFragmentEnd from './shaders/scene.frag-end.glsl?raw';
import sceneFragmentHead from './shaders/scene.frag-head.glsl?raw';
import sceneLights from './shaders/scene.frag-lights.glsl?raw';
import sceneVertexBody from './shaders/scene.vert-body.glsl?raw';
import sceneVertexHead from './shaders/scene.vert-head.glsl?raw';
import vehicleClearcoat from './shaders/vehicle.frag-clearcoat.glsl?raw';
import vehicleColor from './shaders/vehicle.frag-color.glsl?raw';
import vehicleEmissive from './shaders/vehicle.frag-emissive.glsl?raw';
import vehicleFragmentHead from './shaders/vehicle.frag-head.glsl?raw';
import vehicleMetalness from './shaders/vehicle.frag-metalness.glsl?raw';
import vehicleRoughness from './shaders/vehicle.frag-roughness.glsl?raw';
import vehicleVertexBody from './shaders/vehicle.vert-body.glsl?raw';
import vehicleVertexHead from './shaders/vehicle.vert-head.glsl?raw';
import type { VehicleModel, VehicleModels } from './vehicle-models';

/** 全部材质共用的着色器参数，含义见 shaders/scene.*.glsl。 */
export class CityUniforms {
  /** 中心与半宽、半深。 */
  readonly cityGround = { value: new Vector4(0, 0, 1, 1) };
  readonly cityModel = { value: new Vector4(0, 0, 1, 1) };
  readonly cityCorner = { value: 0 };
  readonly citySink = { value: 0 };
  readonly cityFlat = { value: 0 };
  readonly cityNight = { value: 0 };
  readonly cityLamps = { value: 0 };
  readonly cityCarLight: { value: Texture | null } = { value: null };
  readonly headlights = { value: 0 };
}

/** 材质启用的部分，名称与着色器中的开关相同。 */
type Feature = 'GROWS' | 'GROWS_INSTANCED' | 'FADES' | 'CUT' | 'LIT' | 'PLAN' | 'BUILDING' | 'ROOMS';

type Shader = WebGLProgramParametersWithUniforms;
type CityMaterial = MeshStandardMaterial | MeshBasicMaterial | MeshDepthMaterial;

const vertexHead = glsl(sceneVertexHead);
const vertexBody = glsl(sceneVertexBody);
const fragmentHead = glsl(sceneFragmentHead);
const fragmentLights = glsl(sceneLights);
const fragmentEnd = glsl(sceneFragmentEnd);

function enable(material: CityMaterial, features: readonly Feature[]): void {
  const lit = features.includes('LIT') ? lampDefines : {};
  material.defines = { ...material.defines, ...lit };
  for (const feature of features) material.defines[feature] = '';
}

function insert(source: string, chunk: string, after: string): string {
  const place = `#include <${chunk}>`;
  if (!source.includes(place)) throw new Error(`three.js 的着色器缺少 ${chunk}`);
  return source.replace(place, `${place}\n${after}`);
}

function replaceChunk(source: string, chunk: string, by: string): string {
  const place = `#include <${chunk}>`;
  if (!source.includes(place)) throw new Error(`three.js 的着色器缺少 ${chunk}`);
  return source.replace(place, by);
}

function addCity(shader: Shader, uniforms: CityUniforms, isLit: boolean): void {
  Object.assign(shader.uniforms, uniforms);
  shader.vertexShader = `${vertexHead}\n${insert(shader.vertexShader, 'begin_vertex', vertexBody)}`;
  let fragment = shader.fragmentShader;
  if (isLit) fragment = insert(fragment, 'lights_fragment_end', fragmentLights);
  if (fragment.includes('#include <opaque_fragment>')) {
    fragment = insert(fragment, 'opaque_fragment', fragmentEnd);
  }
  shader.fragmentShader = `${fragmentHead}\n${fragment}`;
}

/** 布景的材质。受光的材质都接受夜间灯光。 */
export function surface(
  uniforms: CityUniforms,
  features: readonly Feature[],
  options: ConstructorParameters<typeof MeshStandardMaterial>[0] = {},
): MeshStandardMaterial {
  const material = new MeshStandardMaterial({ roughness: 0.92, metalness: 0, ...options });
  enable(material, ['LIT', ...features]);
  // 半透明的边缘由多重采样平滑。
  if (features.includes('CUT')) material.alphaToCoverage = true;
  material.onBeforeCompile = (shader) => addCity(shader, uniforms, true);
  return material;
}

/** 铺在地面上的材质，`plan` 是它在路网图中的颜色。 */
export class GroundMaterial {
  readonly plan = new Color();
  readonly material: MeshStandardMaterial;

  constructor(uniforms: CityUniforms, options: ConstructorParameters<typeof MeshStandardMaterial>[0] = {}) {
    this.material = surface(uniforms, ['CUT', 'PLAN'], options);
    const planColor = { value: this.plan };
    this.material.onBeforeCompile = (shader) => {
      shader.uniforms['planColor'] = planColor;
      addCity(shader, uniforms, true);
    };
  }
}

/** 不受光照影响的材质。 */
export function plain(
  uniforms: CityUniforms,
  features: readonly Feature[],
  options: ConstructorParameters<typeof MeshBasicMaterial>[0] = {},
): MeshBasicMaterial {
  const material = new MeshBasicMaterial(options);
  enable(material, features);
  material.onBeforeCompile = (shader) => addCity(shader, uniforms, false);
  return material;
}

/** 投射阴影时使用，与可见的布景一同升起。 */
export function shadowOf(uniforms: CityUniforms, feature: 'GROWS' | 'GROWS_INSTANCED'): MeshDepthMaterial {
  const material = new MeshDepthMaterial();
  enable(material, [feature]);
  material.onBeforeCompile = (shader) => addCity(shader, uniforms, false);
  return material;
}

const vehicleVertex = { head: glsl(vehicleVertexHead), body: glsl(vehicleVertexBody) };
const vehicleFragment = {
  head: glsl(vehicleFragmentHead),
  color: glsl(vehicleColor),
  roughness: glsl(vehicleRoughness),
  metalness: glsl(vehicleMetalness),
  emissive: glsl(vehicleEmissive),
  clearcoat: glsl(vehicleClearcoat),
};

/** 一款车的材质。各款车共用着色器，只有轮心不同。 */
export function vehiclePaint(
  uniforms: CityUniforms,
  { hubs }: VehicleModel,
  { color, surface: table }: VehicleModels,
): MeshPhysicalMaterial {
  const material = new MeshPhysicalMaterial({
    map: color,
    roughnessMap: table,
    metalnessMap: table,
    roughness: 1,
    metalness: 1,
    clearcoat: 1,
    clearcoatRoughness: 0.14,
    // 模型只保留了外壳，从车窗与轮拱能看到它的背面。
    side: DoubleSide,
    shadowSide: DoubleSide,
  });
  enable(material, ['LIT', 'CUT']);
  material.alphaToCoverage = true;
  const wheelHubs = { value: hubs.map((hub) => new Vector3().copy(hub)) };
  material.onBeforeCompile = (shader) => {
    shader.uniforms['wheelHubs'] = wheelHubs;
    addCity(shader, uniforms, true);
    addVehicle(shader);
  };
  return material;
}

function addVehicle(shader: Shader): void {
  let vertex = insert(shader.vertexShader, 'beginnormal_vertex', 'objectNormal = turnWheel(objectNormal, false);');
  vertex = insert(vertex, 'begin_vertex', vehicleVertex.body);
  shader.vertexShader = `${vehicleVertex.head}\n${vertex}`;
  let fragment = replaceChunk(shader.fragmentShader, 'color_fragment', vehicleFragment.color);
  fragment = replaceChunk(fragment, 'roughnessmap_fragment', vehicleFragment.roughness);
  fragment = replaceChunk(fragment, 'metalnessmap_fragment', vehicleFragment.metalness);
  fragment = replaceChunk(fragment, 'emissivemap_fragment', vehicleFragment.emissive);
  fragment = replaceChunk(fragment, 'lights_physical_fragment', vehicleFragment.clearcoat);
  shader.fragmentShader = `${vehicleFragment.head}\n${fragment}`;
}
