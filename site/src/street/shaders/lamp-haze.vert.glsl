// 每盏路灯周围的薄光，从下方看最亮。
attribute vec2 spot;
uniform vec4 cityGround;
uniform vec4 cityModel;
uniform float cityLamps;
uniform vec2 haze;
varying vec2 vPoint;
varying float vPower;

void main() {
  vPoint = position.xy;
  vec3 lamp = vec3(spot.x, LAMP_HEIGHT, spot.y);
  vec3 eye = cameraPosition - lamp;
  float away = length(eye);
  eye /= away;
  vec2 onModel = cityModel.zw - abs(spot - cityModel.xy);
  vec2 onGround = cityGround.zw - abs(spot - cityGround.xy);
  float standing = max(step(0.0, min(onModel.x, onModel.y)), smoothstep(12.0, 40.0, min(onGround.x, onGround.y)));
  vPower = standing * cityLamps * mix(1.0, 0.3, smoothstep(0.0, 0.6, eye.y)) * (1.0 - smoothstep(haze.x, haze.y, away));
  vec4 point = viewMatrix * vec4(lamp + eye * 0.4, 1.0);
  point.xy += vPoint * 2.6;
  gl_Position = projectionMatrix * point;
}
