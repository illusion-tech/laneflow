// 接在 three.js 的 begin_vertex 之后。
#ifdef BUILDING
vBlock = block;
vCentre = anchor;
vWall = transformed;
#endif

#if defined(GROWS) || defined(GROWS_INSTANCED)
{
  #ifdef GROWS
  float up = grown(anchor);
  #else
  float up = grown(instanceMatrix[3].xz);
  #endif
  #if defined(FADES)
  vColor.a *= up;
  #elif defined(GROWS)
  transformed.y = mix(-1.6, transformed.y, up);
  #else
  float scaleY = instanceMatrix[1][1];
  float baseY = instanceMatrix[3][1];
  transformed.y = (mix(-1.6, scaleY * transformed.y + baseY, up) - baseY) / scaleY;
  #endif
  // 还没有升起的部分移到看不见的地方。
  if (up < 0.004) transformed = vec3(0.0, -900.0, 0.0);
}
#endif

#ifdef PLAN
// 地面伸到边缘之外的部分收回到边缘。它带有极细的长条，长条上插值出的位置误差很大，只靠逐像素截断
// 会在沙盘之外留下零星的点。
{
  vec2 reach = cityGround.zw + 0.5;
  transformed.xz = clamp(transformed.xz, cityGround.xy - reach, cityGround.xy + reach);
}
#endif

#if defined(CUT) || defined(LIT)
{
  vec4 place = vec4(transformed, 1.0);
  #ifdef USE_INSTANCING
  place = instanceMatrix * place;
  #endif
  #ifdef CUT
  vGround = place.xz;
  #endif
  #ifdef LIT
  vPlace = place.xyz;
  #endif
}
#endif
