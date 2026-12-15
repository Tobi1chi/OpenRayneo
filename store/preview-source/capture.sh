#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
target=${1:-"$root/store/preview-frames"}
mkdir -p "$target"/{zh,en}
target=$(cd "$target" && pwd)
cd "$root"
id=$(node -p "require('./manifest.json').package")
work=$(mktemp -d "${TMPDIR:-/tmp}/openrayneo-preview.XXXXXX")
trap 'cd "$root" && trash "$work"' EXIT

cp -R store/.tools/package/preview "$work/preview"
cp store/preview-source/glasses-main.ts src/layout.ts "$work/preview/feature/src/"
cp -R skills/openrayneo-display/examples "$work/preview/feature/src/examples"
cd "$work/preview"
# Keep Chromium on local fonts, including the phone scaffold that capture also loads.
sed -i.bak '/^@import url("https:\/\/fonts.googleapis.com/d' shared/tokens/{phone,glasses}.css
npm ci --no-audit --no-fund --registry=https://registry.npmjs.org/
npm install --no-save --no-audit --no-fund --registry=https://registry.npmjs.org/ playwright@1.58.2
PLAYWRIGHT_SKIP_BROWSER_GC=1 npx --no-install playwright install --only-shell chromium
npm run resolve -- --asset app_screenshot
npm run resolve -- --asset phone_screenshot
for feature in build monitor window; do
  export VITE_FEATURE="$feature"
  args=(--app-id "$id" --feature "$feature" --out-root "$work")
  uv run --with pillow==13.0.0 npm run capture -- "${args[@]}" --lang zh
  uv run --with pillow==13.0.0 npm run capture -- "${args[@]}" --lang en --skip-build
done

cd "$work/产出/$id/glasses"
for feature in build monitor window; do
  file="${id}_${feature}_540x220.png"
  cp "$file" "$target/zh/$feature.png"
  cp "en/$file" "$target/en/$feature.png"
done
