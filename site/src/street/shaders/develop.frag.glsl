// 把场景的亮度压进屏幕的范围（与 three.js 的 Neutral 色调映射相同），叠加光晕，在空白处露出页面底色，
// 并在文字背后铺一层薄雾。
uniform sampler2D source;
uniform sampler2D glowNear;
uniform sampler2D glowMiddle;
uniform sampler2D glowFar;
uniform vec3 page;
uniform float mist;
// 横屏为 1，竖屏为 0：两种排版的文字位置不同。
uniform float wide;
uniform float bloom;
varying vec2 at;

const float SHOULDER = 0.76;

void main() {
  vec4 scene = texture2D(source, at);
  vec3 color = scene.rgb;
  if (bloom > 0.0) {
    color += (texture2D(glowNear, at).rgb * 0.5 + texture2D(glowMiddle, at).rgb * 0.38 +
      texture2D(glowFar, at).rgb * 0.3) * bloom;
  }

  float low = min(color.r, min(color.g, color.b));
  color -= low < 0.08 ? low - 6.25 * low * low : 0.04;
  float peak = max(color.r, max(color.g, color.b));
  if (peak >= SHOULDER) {
    float range = 1.0 - SHOULDER;
    float pressed = 1.0 - range * range / (peak + range - SHOULDER);
    color *= pressed / peak;
    color = mix(vec3(pressed), color, 1.0 / (0.15 * (peak - pressed) + 1.0));
  }
  color = max(color, 0.0) + page * (1.0 - min(scene.a, 1.0));

  float height = at.y + mix(0.06, 0.27, wide) * pow(1.0 - at.x, 1.4);
  gl_FragColor = vec4(mix(color, page, mist * smoothstep(0.46, mix(0.66, 0.78, wide), height)), 1.0);
}
