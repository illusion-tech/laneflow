// 铺满画面的方片。
varying vec2 at;

void main() {
  at = uv;
  gl_Position = vec4(position.xy, 0.0, 1.0);
}
