// 街景各材质共用的顶点部分，按需启用：
// GROWS 从地面升起，锚点由 anchor 给出；GROWS_INSTANCED 的锚点是实例的位置；FADES 改为淡入；
// CUT 在地面边缘截断；LIT 接受夜间灯光；BUILDING 是楼体。
uniform vec4 cityGround;
uniform vec4 cityModel;
uniform float cityCorner;
uniform float citySink;

// 到圆角矩形边缘的距离，内部为负。
float edgeOf(vec2 point, vec4 area, float radius) {
  vec2 q = abs(point - area.xy) - area.zw + radius;
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

#ifdef GROWS
attribute vec2 anchor;
#endif
#ifdef CUT
varying vec2 vGround;
#endif
#ifdef LIT
varying vec3 vPlace;
#endif
#ifdef BUILDING
attribute vec4 block;
flat varying vec4 vBlock;
flat varying vec2 vCentre;
varying vec3 vWall;
#endif

// 一处布景升起的程度：沙盘上的一直都在，其余随地面展开升起；沉入地下时由外向内。
float grown(vec2 place) {
  float inside = step(edgeOf(place, cityModel, 0.0), 0.0);
  float reached = smoothstep(12.0, 40.0, -edgeOf(place, cityGround, cityCorner));
  float sinking = smoothstep(0.0, 1.0, citySink * 1.6 - min(length(place), 120.0) * 0.005);
  return max(inside, reached) * (1.0 - sinking);
}
