// 街景各材质共用的片元部分，开关见 scene.vert-head.glsl；PLAN 渐变为路网图的平涂颜色。
uniform vec4 cityGround;
uniform vec4 cityModel;
uniform float cityCorner;
uniform float cityFlat;
// 白天为 0，夜晚为 1。
uniform float cityNight;
// 路灯的亮度，随街景沉入地下而熄灭。
uniform float cityLamps;
// 车灯、信号灯与店面照在地面上的光，俯视。
uniform sampler2D cityCarLight;

#ifdef CUT
varying vec2 vGround;
#endif
#ifdef PLAN
uniform vec3 planColor;
#endif
#ifdef LIT
varying vec3 vPlace;
#endif

float edgeOf(vec2 point, vec4 area, float radius) {
  vec2 q = abs(point - area.xy) - area.zw + radius;
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

#ifdef LIT
const vec3 LAMP_COLOR = vec3(1.0, 0.75, 0.48);

vec3 carLight(vec2 place) {
  vec2 q = (place - CAR_LIGHT_AREA.xy) / CAR_LIGHT_AREA.zw;
  vec2 fade = smoothstep(vec2(0.0), vec2(0.05), q) * smoothstep(vec2(1.0), vec2(0.95), q);
  return texture2D(cityCarLight, q).rgb * fade.x * fade.y;
}

// 一盏路灯是否已经立起，条件与顶点部分的 grown 相同。
float standing(vec2 place) {
  vec2 onModel = cityModel.zw - abs(place - cityModel.xy);
  vec2 onGround = cityGround.zw - abs(place - cityGround.xy);
  return max(step(0.0, min(onModel.x, onModel.y)), smoothstep(12.0, 40.0, min(onGround.x, onGround.y)));
}

// 位于 lamp 的路灯照到 place 的亮度：路面上较均匀，水平线以上截光，26 米外为 0。
float lampLight(vec3 lamp, vec3 place, out vec3 towards) {
  vec3 offset = lamp - place;
  float square = dot(offset, offset);
  towards = offset;
  if (square > 676.0 || offset.y < 0.1) return 0.0;
  float distance_ = sqrt(square);
  float down = offset.y / distance_;
  float window = 1.0 - square * square / 456976.0;
  towards = offset / distance_;
  float spread = mix(1.0, min(1.0 / (down * down), 2.6), 0.22);
  return smoothstep(0.12, 0.5, down) * spread * window * window / (square + 14.0);
}
#endif

#ifdef BUILDING
flat varying vec4 vBlock;
flat varying vec2 vCentre;
varying vec3 vWall;

const float STOREY = 3.3;
const float PLINTH = 0.26;
const float GRID = 0.0;
const float SLAB = 1.0;
const float FIN = 2.0;

// 楼体的参数，打包方式见 buildings.ts。
struct Building {
  vec2 halfSize;
  // 第一扇窗到墙角的距离。
  float inset;
  float storeys;
  float seed;
  float style;
};

Building building() {
  float code = floor(vBlock.w + 0.5);
  float style = floor(code / 4096.0);
  code -= style * 4096.0;
  float storeys = floor(code / 64.0);
  return Building(vBlock.xy, vBlock.z, storeys, code - storeys * 64.0, style);
}

float dice(vec2 point) {
  vec3 q = fract(vec3(point.xyx) * 0.1031);
  q += dot(q, q.yzx + 33.33);
  return fract((q.x + q.y) * q.z);
}

// 圆角处的玻璃属于同一间转角房间：两面墙最边上的窗之外都是它。turn 是转角所在的方向。
bool isCornerRoom(Building b, vec2 place, out vec2 turn) {
  vec2 inside = place - vCentre;
  turn = vec2(inside.x < 0.0 ? -1.0 : 1.0, inside.y < 0.0 ? -1.0 : 1.0);
  return all(greaterThan(abs(inside), b.halfSize - b.inset));
}

// 转角房间的编号，接在四面墙之后。
float cornerFace(vec2 turn) {
  return 5.5 + turn.x + 0.5 * turn.y;
}

// 墙上一格房间的灯光，没有人的房间为黑。
vec3 roomLight(Building b, float side, float cell, float storey) {
  if (storey < 0.5) return mix(vec3(1.0, 0.74, 0.46), vec3(1.0, 0.88, 0.72), dice(vec2(b.seed, 4.0))) * 1.05;
  float whole = dice(vec2(b.seed * 3.7 + 1.0, storey * 5.3 + 2.0));
  float suite = floor(cell / (b.style == FIN ? 4.0 : 2.0));
  float occupied = dice(vec2(b.seed * 17.0 + suite * 1.7 + side * 41.0, storey * 9.1));
  float own = dice(vec2(cell * 3.1 + side * 13.0, storey * 7.7 + b.seed));
  bool homes = b.style == GRID;
  float on = step(occupied, homes ? 0.5 : mix(0.34, 0.97, whole));
  vec3 tint = homes
    ? mix(vec3(1.0, 0.62, 0.30), vec3(1.0, 0.80, 0.56), own)
    : mix(vec3(1.0, 0.84, 0.62), vec3(0.86, 0.93, 1.0), step(0.7, whole));
  return tint * on * mix(0.35, 1.0, own * 0.6 + whole * 0.4);
}

// 墙上一点属于哪一格窗，place 是它在这一格中的位置与离楼面的高度。返回一格的宽度。
float bay(Building b, vec3 wall, float side, out vec2 cell, out vec2 place) {
  float span = 2.0 * (side < 0.5 ? b.halfSize.x : b.halfSize.y) - 2.0 * b.inset;
  float count = floor(span / (b.style == FIN ? 1.25 : 3.2) + 0.5);
  if (b.style == FIN) count = floor(count / 3.0 + 0.01);
  float width = span / count;
  float along = (side < 0.5 ? wall.x - vCentre.x : wall.z - vCentre.y) + span * 0.5;
  float height = wall.y - PLINTH;
  cell = vec2(clamp(floor(along / width), 0.0, count - 1.0), floor(height / STOREY));
  place = vec2(along - cell.x * width, height - cell.y * STOREY);
  return width;
}
#endif
