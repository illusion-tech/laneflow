// 地面上一点在车灯纹理中的位置。
vec4 onMap(vec2 place) {
  return vec4((place - CAR_LIGHT_AREA.xy) / CAR_LIGHT_AREA.zw * 2.0 - 1.0, 0.0, 1.0);
}
