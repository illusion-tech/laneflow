// 信号灯映在停止线附近的颜色。area：中心与半宽、半深。
attribute vec4 area;
attribute vec3 tone;
varying vec2 vPoint;
varying vec3 vTone;

void main() {
  vPoint = position.xy * 2.0;
  vTone = tone;
  gl_Position = onMap(area.xy + vPoint * area.zw);
}
