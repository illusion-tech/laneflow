// 正对镜头的车灯：一个小亮点加柔和的光晕，会被前面的物体挡住。
// corner：属于前灯（1）还是尾灯（-1），左侧还是右侧；body：车长与刹车灯的亮度；
// faces：这款车前灯的前后、高度与横向位置，尾灯的高度。
attribute vec2 corner;
attribute vec4 front;
attribute vec2 body;
attribute vec4 faces;
uniform vec4 cityGround;
// 雾开始与完全遮住的距离。
uniform vec2 haze;
varying vec2 vPoint;
varying vec3 vTone;

void main() {
  vPoint = position.xy;
  bool ahead = corner.x > 0.0;
  vec2 heading = front.zw;
  vec2 place = front.xy + heading * (ahead ? faces.x : -body.x) + vec2(-heading.y, heading.x) * corner.y * faces.z;
  vec3 lamp = vec3(place.x, ahead ? faces.y : faces.w, place.y);
  vec3 eye = cameraPosition - lamp;
  float away = length(eye);
  eye /= away;

  float facing = dot(vec3(heading.x, 0.0, heading.y), eye) * corner.x;
  float seen = smoothstep(0.05, 0.9, facing);
  vec2 inside = step(abs(place - cityGround.xy), cityGround.zw);
  vTone = ahead ? vec3(1.0, 0.95, 0.86) * 3.4 : vec3(1.0, 0.05, 0.02) * mix(0.5, 2.6, body.y);
  vTone *= seen * (1.0 - smoothstep(haze.x, haze.y, away)) * inside.x * inside.y;

  float smallest = away * tan(0.5 / projectionMatrix[1][1]) * 0.024;
  float size = max(ahead ? 0.85 : 0.55 + 0.35 * body.y, smallest) * (0.5 + 0.5 * seen);
  vec4 point = viewMatrix * vec4(lamp + eye * 0.45, 1.0);
  point.xy += vPoint * size;
  gl_Position = seen > 0.0 ? projectionMatrix * point : vec4(2.0, 2.0, 2.0, 1.0);
}
