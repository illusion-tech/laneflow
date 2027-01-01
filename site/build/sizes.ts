/**
 * 首屏按收到的字节数显示加载进度（src/demo/download.ts），两个文件未经压缩的大小在构建时写入脚本。由插件
 * 读取，`npm run preview` 查看下载的构建结果时就不需要演示模块。
 */
import { statSync } from 'node:fs';
import type { Plugin } from 'vite';

const sizeOf = (path: string): string => String(statSync(new URL(path, import.meta.url)).size);

export function fileSizes(): Plugin {
  return {
    name: 'laneflow:sizes',
    config: () => ({
      define: {
        SIMULATION_BYTES: sizeOf('../../target/site/demo/laneflow_web_demo_bg.wasm'),
        VEHICLE_BYTES: sizeOf('../src/assets/vehicles.bin'),
      },
    }),
  };
}
