# RayneoGenUI · OpenRayneo

[简体中文](README.md) · [Agent Skill](https://github.com/Tobi1chi/OpenRayneo/tree/main/skills/openrayneo-display) · [Legacy companion apps](Legacy/README.en.md)

An Agent can draw on RayNeo iO glasses while you keep working. The phone runs an rApp built with the RayNeo SDK. A local gateway holds the cards, forwards data changes and restores the current view after pairing. The display works without a microphone or a model API key.

## Try the orbit example

Connect the glasses to a compatible RayNeo AI host. Keep the phone and computer on the same trusted LAN. Use Node.js 24.11 or later and uv.

```sh
npm ci
npm run check
npm run build
npx --no-install rapp verify build/RayneoGenUI.rpk --json
npm run gateway
```

Import the development package from `build/RayneoGenUI.rpk` in RayNeo DevTool. Open the rApp, scan the gateway QR code and verify the address and certificate. In another terminal, securely supply the gateway's session key through `OPENRAYNEO_KEY`. Keep the QR code and key private.

```sh
cd skills/openrayneo-display
uv run scripts/display.py status
uv run scripts/display.py define examples/saturn.json
uv run scripts/display.py present examples/orbit.json
```

The host animates the two satellites locally. Use the revision from the last response in `uv run scripts/display.py close orbit REV`. Turn the dial clockwise for the next card or counterclockwise for the previous one. The phone offers calibration. Voice input is disabled in this build.

The [drawing guide](skills/openrayneo-display/references/drawing.md) and [animation walkthrough](skills/openrayneo-display/references/animation.md) show how to create new layouts. The [protocol](docs/protocol.md) covers revisions and reconnects. The [runbook](docs/runbook.md) covers development and store preparation. Original macOS and Android projects and their own API skill are archived under [Legacy](Legacy/).
