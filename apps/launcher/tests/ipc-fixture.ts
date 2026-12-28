// Model the raw Tauri response at the mock boundary. The repository fixture
// stores Annex B in Base64, but neither renderer receives that string.
export function ipcEvent(event: unknown, base64 = ""): ArrayBuffer {
  const meta = new TextEncoder().encode(JSON.stringify(event));
  const payload = atob(base64);
  const bytes = new Uint8Array(4 + meta.length + payload.length);
  new DataView(bytes.buffer).setUint32(0, meta.length, false);
  bytes.set(meta, 4);
  for (let i = 0; i < payload.length; ++i) bytes[4 + meta.length + i] = payload.charCodeAt(i);
  return bytes.buffer;
}
