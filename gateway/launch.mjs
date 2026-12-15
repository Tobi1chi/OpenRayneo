process.env.VOICE = "1";
import { fileURLToPath } from "node:url";
process.argv[1] = fileURLToPath(new URL("./server.mjs", import.meta.url));
await import("./server.mjs");
