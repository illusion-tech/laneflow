// 整个页面换成另一幅画面：换主题与换语言。
uniform sampler2D before;
uniform sampler2D after;
uniform vec2 size;
varying vec2 at;

// 没有变形时这一点的颜色。
vec3 page(vec2 pixel) {
  vec2 place = pixel / size;
  float share = passed(pixel);
  vec3 old = texture2D(before, place).rgb;
  vec3 color = mix(old, texture2D(after, place).rgb, smoothstep(0.32, 0.68, share));
  return encoded(clamp(lit(color, share), 0.0, 1.0));
}
