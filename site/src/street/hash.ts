/** 由编号得到 0 到 1 之间固定的数，用来分配外形与颜色。只影响外观。 */
export function hash(id: number, salt = 0): number {
  let value = Math.imul(id ^ (salt * 0x9e3779b1), 0x85ebca6b);
  value = Math.imul(value ^ (value >>> 13), 0xc2b2ae35);
  return ((value ^ (value >>> 16)) >>> 0) / 4_294_967_296;
}
