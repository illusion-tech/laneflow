// 首层店面照到人行道上的光，离墙越远越暗。
attribute vec4 tone;
varying vec4 vTone;

void main() {
  vTone = tone;
  gl_Position = onMap(position.xz);
}
