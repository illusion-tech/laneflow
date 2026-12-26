// 沿一个方向的高斯模糊；pixel 是这个方向上一个像素的大小。
uniform sampler2D source;
uniform vec2 pixel;
varying vec2 at;

void main() {
  vec3 color = texture2D(source, at).rgb * 0.1964;
  color += (texture2D(source, at + pixel * 1.4117).rgb + texture2D(source, at - pixel * 1.4117).rgb) * 0.2969;
  color += (texture2D(source, at + pixel * 3.2941).rgb + texture2D(source, at - pixel * 3.2941).rgb) * 0.0944;
  color += (texture2D(source, at + pixel * 5.1764).rgb + texture2D(source, at - pixel * 5.1764).rgb) * 0.0104;
  gl_FragColor = vec4(color, 1.0);
}
