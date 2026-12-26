// 一辆车的灯照在地面上的范围，俯视。front：前保险杠的位置与朝向；body：车长与刹车灯的亮度；
// blocker0 至 blocker3：前方的几辆车，各为车身中心与从中心指向车头的向量；blocking：各自挡光的程度。
attribute vec4 front;
attribute vec2 body;
attribute vec4 blocker0;
attribute vec4 blocker1;
attribute vec4 blocker2;
attribute vec4 blocker3;
attribute vec4 blocking;
varying vec2 vPoint;
flat varying vec2 vBody;
flat varying vec4 vBlocker[4];
flat varying vec4 vBlocking;

void main() {
  vBody = body;
  vBlocker[0] = blocker0;
  vBlocker[1] = blocker1;
  vBlocker[2] = blocker2;
  vBlocker[3] = blocker3;
  vBlocking = blocking;
  // 以前保险杠为原点，x 向前、y 向右。
  vPoint = vec2(mix(-body.x - 5.5, 40.0, position.x + 0.5), position.y * 26.0);
  gl_Position = onMap(front.xy + front.zw * vPoint.x + vec2(-front.w, front.z) * vPoint.y);
}
