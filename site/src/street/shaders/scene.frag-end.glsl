// 接在 three.js 的 opaque_fragment 之后。
#ifdef PLAN
{
  vec3 plan = planColor;
  if (cityNight > 0.5) plan += carLight(vPlace.xz) * 0.035;
  gl_FragColor.rgb = mix(gl_FragColor.rgb, plan, cityFlat);
}
#endif
#ifdef CUT
{
  float edge = edgeOf(vGround, cityGround, cityCorner);
  if (edge > 0.4) discard;
  gl_FragColor.a *= clamp(0.5 - edge / max(fwidth(edge), 1e-4), 0.0, 1.0);
}
#endif
