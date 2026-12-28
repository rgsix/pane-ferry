import assert from "node:assert/strict";
import test from "node:test";
import qrcode from "qrcode-generator";
import { pairingQr, pairingUri } from "../src/pairing-qr.ts";

test("pairing payload is one local URI with an optional, encoded address", () => {
  assert.equal(pairingUri("Ab_9-z", " 192.168.1.87:42424 "), "paneferry://pair?addr=192.168.1.87%3A42424&invite=Ab_9-z");
  assert.equal(pairingUri("Ab_9-z", "pc-1.local"), "paneferry://pair?addr=pc-1.local&invite=Ab_9-z");
  assert.equal(pairingUri("Ab_9-z", " "), "paneferry://pair?invite=Ab_9-z");
  for (const addr of ["host:0", "pc:65536", "pc:1:2", "0.0.0.0", "1.2.3.400", "host&x=y", "https://pc", "a\nb"])
    assert.equal(pairingUri("Ab_9-z", addr), null);
  for (const code of ["", "a\nb", "a&addr=pc", "a?=", "a+b"])
    assert.equal(pairingUri(code, "pc"), null);
});

test("multi-interface payload keeps up to four distinct extra IPv4 routes in preference order", () => {
  const primary = "192.168.1.87:42424";
  const candidates = [
    primary, "192.168.1.87", "office.local", "0.0.0.0", "224.0.0.1", "1.2.3.4:65536",
    "10.0.0.2&invite=other", "10.0.\n0.2", " 10.0.0.2:42424 ", "10.0.0.2", "10.0.0.2:42424",
    "10.0.0.2:5000", "172.16.0.3", "172.16.0.4", "172.16.0.5",
  ];
  assert.equal(pairingUri("fixture", primary, candidates),
    "paneferry://pair?addr=192.168.1.87%3A42424&addrs=10.0.0.2%3A42424%2C10.0.0.2%3A5000%2C172.16.0.3%2C172.16.0.4&invite=fixture");
  assert.equal(pairingUri("fixture", "", candidates), pairingUri("fixture", ""));
  assert.equal(pairingUri("fixture", primary, [primary, "192.168.1.87", "bad:0"]), pairingUri("fixture", primary));
  assert.equal(pairingUri("fixture", "bad:0", candidates), null);
});

test("SVG runs reproduce every multi-address QR module and leave a white four-module border", () => {
  const invitation = "fixture_only-".repeat(90);
  const address = "192.168.1.87:42424";
  const extras = ["10.0.0.2:42424", "172.16.0.3"];
  const qr = qrcode(0, "M");
  qr.addData(pairingUri(invitation, address, extras), "Byte");
  qr.make();
  const { size, path } = pairingQr(invitation, address, extras);
  assert.equal(size, qr.getModuleCount() + 8);
  const output = Array.from({length: size}, () => new Uint8Array(size));
  const runs = [...path.matchAll(/M(\d+) (\d+)h(\d+)v1H\1z/g)];
  assert.ok(runs.map(run => run[0]).join("") === path);
  for (const [, x, y, length] of runs) output[+y].fill(1, +x, +x + +length);
  for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
    const inside = x >= 4 && y >= 4 && x < size - 4 && y < size - 4;
    assert.equal(Boolean(output[y][x]), inside && qr.isDark(y - 4, x - 4));
  }
  assert.ok(pairingQr("x".repeat(2400), ""));
  assert.ok(pairingQr("x".repeat(2890), address, extras), "omit extras if only the original payload fits");
  assert.equal(pairingQr("x".repeat(3000), ""), null);
});
