import qrcode from "qrcode-generator";

// Keep editable QR addresses in the IPv4/host[:port] subset accepted by Android.
export function validPairingAddress(address: string): boolean {
  const [host, port = "42424", ...rest] = address.split(":");
  if (rest.length || !host || host.length > 253 || !/^[0-9]{1,5}$/.test(port) ||
      Number(port) < 1 || Number(port) > 65535) return false;
  const labels = host.split(".");
  if (!labels.every(label => /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/.test(label))) return false;
  if (/[A-Za-z-]/.test(host)) return true;
  return labels.length === 4 && labels.every(label => String(Number(label)) === label && Number(label) <= 255) &&
    host !== "0.0.0.0" && host !== "255.255.255.255" && (Number(labels[0]) < 224 || Number(labels[0]) > 239);
}

function routeKey(address: string): string {
  const [host, port = "42424"] = address.split(":");
  return `${host}:${Number(port)}`;
}

export function pairingUri(invitation: string, address: string, extraAddresses: readonly string[] = []): string | null {
  const addr = address.trim();
  if (!/^[A-Za-z0-9_-]+$/.test(invitation) || (addr && !validPairingAddress(addr))) return null;
  if (!addr) return `paneferry://pair?invite=${invitation}`;

  // Only the editable primary address can be a hostname. Extra routes never require DNS.
  const seen = new Set([routeKey(addr)]);
  const extras: string[] = [];
  for (const raw of extraAddresses) {
    const candidate = raw.trim();
    if (!/^[0-9.:]+$/.test(candidate) || !validPairingAddress(candidate)) continue;
    const key = routeKey(candidate);
    if (seen.has(key)) continue;
    seen.add(key);
    extras.push(candidate);
    if (extras.length === 4) break;
  }
  const addrs = extras.length ? `&addrs=${encodeURIComponent(extras.join(","))}` : "";
  return `paneferry://pair?addr=${encodeURIComponent(addr)}${addrs}&invite=${invitation}`;
}

// Only geometry leaves this function. Never bind the URI to a link, image URL or HTML.
export function pairingQr(invitation: string, address: string, extraAddresses: readonly string[] = []) {
  let payload = pairingUri(invitation, address, extraAddresses);
  // Maximum byte-mode capacities of version 40. Keep the text fallback for larger invitations.
  if (payload && payload.length > 2953 && extraAddresses.length) payload = pairingUri(invitation, address);
  if (!payload || payload.length > 2953) return null;
  const qr = qrcode(0, payload.length <= 2331 ? "M" : "L");
  qr.addData(payload, "Byte");
  qr.make();
  const count = qr.getModuleCount();
  const margin = 4;
  const runs: string[] = [];
  for (let y = 0; y < count; y++) {
    let x = 0;
    while (x < count) {
      if (!qr.isDark(y, x)) { x++; continue; }
      const start = x++;
      while (x < count && qr.isDark(y, x)) x++;
      runs.push(`M${start + margin} ${y + margin}h${x - start}v1H${start + margin}z`);
    }
  }
  return { size: count + margin * 2, path: runs.join("") };
}
