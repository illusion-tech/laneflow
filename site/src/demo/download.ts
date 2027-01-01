/**
 * 下载演示用到的大文件，并报告已经收到的字节数。`.wasm` 压缩传输，浏览器只给出解压后的数据，响应头中却是
 * 压缩后的大小，因此完整的大小在构建时写入脚本，见 astro.config.ts。
 */

/** 参数是到此刻为止收到的字节数。 */
export type OnBytes = (received: number) => void;

export async function download(url: string, onBytes: OnBytes): Promise<Response> {
  const response = await fetch(url);
  if (!response.ok || !response.body) throw new Error(`${url} 下载失败：${response.status}`);
  let received = 0;
  const counter = new TransformStream<Uint8Array<ArrayBuffer>, Uint8Array<ArrayBuffer>>({
    transform(chunk, controller) {
      received += chunk.byteLength;
      onBytes(received);
      controller.enqueue(chunk);
    },
  });
  // 保留内容类型，浏览器才能边下载边编译 `.wasm`。
  return new Response(response.body.pipeThrough(counter), {
    headers: { 'content-type': response.headers.get('content-type') ?? '' },
  });
}
