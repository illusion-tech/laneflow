// 一辆车的灯照在地面上的范围，俯视。front：前保险杠的位置与朝向；reach：到前方遮挡物的距离与它的横向位置、
// 车长、刹车灯的亮度。
attribute vec4 front;
attribute vec4 reach;
varying vec2 vPoint;
varying vec4 vReach;

void main() {
  vReach = reach;
  // 以前保险杠为原点，x 向前、y 向右。
  vPoint = vec2(mix(-reach.z - 5.5, 40.0, position.x + 0.5), position.y * 26.0);
  gl_Position = onMap(front.xy + front.zw * vPoint.x + vec2(-front.w, front.z) * vPoint.y);
}
