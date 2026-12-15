import QR from "qrcode";
import fs from "node:fs";
import { mount } from "../src/protocol.ts";
const input = JSON.parse(
  fs.readFileSync(process.argv[2] ?? "gateway/card.json", "utf8"),
);
const card = mount({ ...input, rev: 0, seq: 0 });
await QR.toFile(
  process.argv[3] ?? "card.png",
  JSON.stringify({ type: "ui.mount", ...card }),
  { width: 900, margin: 5 },
);
