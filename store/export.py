# /// script
# dependencies = ["Pillow>=11", "jsonschema>=4.20"]
# ///
"""Prepare RayNeo Park bilingual store packages. Never upload or sign."""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from datetime import date
from pathlib import Path
from zipfile import ZipFile

from jsonschema import Draft202012Validator
from PIL import Image

ROOT = Path(__file__).resolve().parent
PROJECT = ROOT.parent
SKILLS = ROOT / ".tools/package/skills"
ICONS = ROOT / "icons"
PUBLIC = PROJECT / "developer-public.spki.der"
FEATURES = ("window", "monitor", "build")
LANGUAGES = ("zh", "en")
APP_FIELDS = ("packageName", "appName", "icon", "categoryName", "versionName", "versionCode")


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def write(path, data):
    path.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def prepare_frames(lang, category, fuse):
    frames = ROOT / "preview-frames" / lang
    seen = set()
    for i, feature in enumerate(FEATURES, 1):
        path = frames / f"{feature}.png"
        if not path.is_file():
            yield f"缺少合成帧 {path.relative_to(ROOT)}"
            continue
        with Image.open(path) as image:
            if (image.size != (540, 220) or image.mode != "RGBA"
                    or image.getchannel("A").getextrema() != (0, 255)):
                yield f"{path.name} 需要 540×220 RGBA 透明底和可见内容"
                continue
            pixels = image.tobytes()
            if pixels in seen:
                yield f"同一语言的镜端截图重复 {path.name}"
                continue
            seen.add(pixels)
        if fuse:
            subprocess.run([
                sys.executable, str(SKILLS / "rayneo-ops/scripts/fuse_detail.py"),
                "--screenshot", str(path), "--store-category", category,
                "--out", str(ROOT / "detail" / lang / f"{i:02d}_{{w}}x{{h}}.png"),
            ], check=True)


def verify_release(rpk, app, public_key=PUBLIC, icon=ICONS / "linear.png"):
    # SDK validates the package signature against the supplied DER public key.
    subprocess.run(["node", "--input-type=module", "-e", """
import {createPublicKey} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {verifyPackage} from './node_modules/@rayneo/rapp-pack/signer/packageSignature.mjs';
const [rpk, der] = process.argv.slice(1);
const key = readFileSync(der);
const publicKey = createPublicKey({key, format:'der', type:'spki'});
if (!publicKey.export({format:'der', type:'spki'}).equals(key)) throw Error('公钥应仅含一把 DER SPKI 公钥');
const {metadata} = verifyPackage(readFileSync(rpk), {publicKey});
if (metadata.signingPurpose !== 'application') throw Error('需要 app-release 签名');
""", str(rpk), str(public_key)], cwd=PROJECT, check=True)
    with ZipFile(rpk) as package:
        manifest = json.loads(package.read("manifest.json"))
        if manifest["package"] != app["packageName"] or manifest["version"] != (
            f"{app['versionName']}+{app['versionCode']}"
        ):
            raise SystemExit("签名包与商店应用标识或版本不符")
        if (manifest["icon"] != "res/app_icon.png"
                or package.read(manifest["icon"]) != icon.read_bytes()):
            raise SystemExit("签名包内图标与 linear.png 不符，请更新图标后重新构建")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("check", "fuse", "export"), default="check", nargs="?")
    parser.add_argument("--rpk", type=Path, default=PROJECT / "build/signed" / f"{PROJECT.name}.rpk")
    args = parser.parse_args()
    schema_path = SKILLS / "rayneo-export/references/export.schema.json"
    if not schema_path.exists():
        raise SystemExit("请先按 store/README.md 准备官方 @rayneo/rapp-skills@1.0.0")
    schema = read(schema_path)
    cards_schema = {"$defs": schema["$defs"], "$ref": "#/$defs/CardsFile"}
    drafts = {}
    problems = []
    today = date.today()
    source = read(PROJECT / "manifest.json")
    for lang in LANGUAGES:
        folder = ROOT / lang
        manifest, cards = read(folder / "manifest.json"), read(folder / "cards.json")
        app = manifest["app"]
        manifest["exportId"] = f"{app['packageName']}_{app['versionName']}_{today:%Y%m%d}"
        Draft202012Validator(schema).validate(manifest)
        Draft202012Validator(cards_schema).validate(cards)
        if (manifest.get("locale") != lang or app["privacy"] != "privacy.md"
                or app["screenshots"] != [f"screenshot_{n:02d}.png" for n in range(1, 4)]):
            problems.append(f"{lang} 语种、隐私政策或三张配图文件名与扁平导出约定不符")
        if not any(card["cardType"] == 2 for card in cards["cards"]):
            problems.append(f"{lang} 缺少开发者故事")
        for card in cards["cards"]:
            for ref in card["apps"]:
                if any(ref.get(k) != app[k] for k in APP_FIELDS):
                    problems.append(f"{lang} 故事卡应用信息与清单不符")
        if (app["packageName"] != source["package"]
                or f"{app['versionName']}+{app['versionCode']}" != source["version"]):
            problems.append(f"{lang} 商店清单与工程包名或版本不符")
        if args.action == "export" and (ROOT / "export" / lang / manifest["exportId"]).exists():
            problems.append(f"{lang} 本日已导出该版本，请先移走旧导出目录")
        problems.extend(prepare_frames(lang, app["categoryName"], args.action == "fuse"))
        for n in range(1, 4):
            detail = ROOT / "detail" / lang / f"{n:02d}_676x420.png"
            if not detail.is_file() or Image.open(detail).size != (676, 420):
                problems.append(f"缺少 676×420 详情图 {detail.relative_to(ROOT)}，请运行 fuse")
        drafts[lang] = manifest, cards
    print("中英 manifest 和 cards 草稿符合官方 JSON Schema。")
    if args.action != "fuse":
        for filename, size in (("store.png", 256), ("linear.png", 60)):
            icon = ICONS / filename
            if not icon.is_file() or Image.open(icon).size != (size, size):
                problems.append(f"缺少 {size}×{size} 图标 {filename}")
        builtin = PROJECT / "res/app_icon.png"
        if (source["icon"] != "res/app_icon.png" or not builtin.is_file()
                or not (ICONS / "linear.png").is_file()
                or builtin.read_bytes() != (ICONS / "linear.png").read_bytes()):
            problems.append("工程尚未使用相同的 res/app_icon.png 线性图标")
        name = os.getenv("STORE_DEVELOPER_NAME", "").strip()
        contact = os.getenv("STORE_CONTACT", "").strip()
        if not name:
            problems.append("缺少认证主体显示名 STORE_DEVELOPER_NAME")
        if not contact:
            problems.append("缺少公开隐私联系方式 STORE_CONTACT")
        if not args.rpk.is_file():
            problems.append(f"缺少正式签名包 {args.rpk}")
        if not PUBLIC.is_file():
            problems.append(f"缺少签名公钥 {PUBLIC}")
        if args.rpk.is_file() and PUBLIC.is_file() and (ICONS / "linear.png").is_file():
            verify_release(args.rpk.resolve(), drafts["zh"][0]["app"])
    if problems:
        raise SystemExit("\n".join(problems))
    if args.action != "export":
        return
    stage = Path(tempfile.mkdtemp(prefix="package-", dir=ROOT / ".tools"))
    try:
        package_locales(stage, drafts, name, contact, today, args.rpk)
    finally:
        subprocess.run(["trash", str(stage)], check=True)


def package_locales(stage, drafts, name, contact, today, signed_package):
    for lang, (manifest, cards) in drafts.items():
        app = manifest["app"]
        app["developerName"] = name
        policy = (ROOT / lang / "privacy.md").read_text(encoding="utf-8")
        policy = policy.replace("{{DEVELOPER_NAME}}", name).replace("{{CONTACT}}", contact)
        policy = policy.replace("{{UPDATE_DATE}}", today.isoformat())
        if "{{" in policy:
            raise SystemExit(f"{lang} 隐私政策中有尚未填写的字段")
        target = stage / lang
        target.mkdir()
        write(target / "manifest.json", manifest)
        write(target / "cards.json", cards)
        (target / "privacy.md").write_text(policy, encoding="utf-8")
        shutil.copyfile(PUBLIC, target / PUBLIC.name)
        rpk = target / f"{app['packageName']}_{app['versionName']}.rpk"
        shutil.copyfile(signed_package, rpk)
        shutil.copyfile(ICONS / "linear.png", target / "icon_override.png")
        shutil.copyfile(ICONS / "store.png", target / "icon_store.png")
        for i, filename in enumerate(app["screenshots"], 1):
            shutil.copyfile(ROOT / "detail" / lang / f"{i:02d}_676x420.png", target / filename)
        verify_release(rpk, app, target / PUBLIC.name, target / "icon_override.png")
    published = {}
    try:
        for lang, (manifest, _) in drafts.items():
            target = ROOT / "export" / lang / manifest["exportId"]
            target.parent.mkdir(parents=True, exist_ok=True)
            published[lang] = (stage / lang).rename(target)
    except OSError:
        for lang, target in published.items():
            target.rename(stage / lang)
        raise
    print(*published.values(), sep="\n")


if __name__ == "__main__":
    main()
