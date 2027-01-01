"""Build an adjacent Game/Save launcher without embedding or editing game data."""
import argparse
import plistlib
import re
import shutil
import subprocess
import tempfile
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path, help="Directory containing Game/")
    parser.add_argument("runtime", type=Path, help="Native yu-cli or krkrsdl2 executable")
    parser.add_argument("--id", required=True, help="Unique ASCII game identifier")
    parser.add_argument("--icon", type=Path, help="Optional local .icns file")
    args = parser.parse_args()
    root = args.folder.resolve()
    engine = {"yu-cli": "yuris", "krkrsdl2": "krkr"}.get(args.runtime.name)
    if not engine or not args.runtime.is_file():
        parser.error("Expected an existing yu-cli or krkrsdl2 binary")
    if not re.fullmatch(r"[a-zA-Z0-9-]+", args.id):
        parser.error("Use letters, digits and hyphens for --id")
    if not (root / "Game").is_dir() or (engine == "krkr" and not (root / "Game/data.xp3").is_file()):
        parser.error("Missing Game directory or Kirikiri data.xp3")
    if args.icon and (not args.icon.is_file() or args.icon.suffix != ".icns"):
        parser.error("Expected a local .icns file")
    dest = root / (root.name + ".app")
    if dest.exists() or dest.is_symlink():
        parser.error(f"Refusing to replace {dest}")

    def run(*cmd):
        subprocess.run(cmd, check=True)

    with tempfile.TemporaryDirectory(dir=root) as tmp:
        app = Path(tmp) / dest.name
        mac = app / "Contents/MacOS"
        mac.mkdir(parents=True)
        info = dict(CFBundleName=root.name, CFBundleIdentifier="local.portable." + args.id,
                    CFBundleExecutable="Launcher", CFBundleVersion="1", CFBundlePackageType="APPL",
                    NSHighResolutionCapable=True, PortableEngine=engine)
        if args.icon:
            resources = app / "Contents/Resources"
            resources.mkdir()
            shutil.copyfile(args.icon, resources / "GameIcon.icns")
            info["CFBundleIconFile"] = "GameIcon.icns"
        (app / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
        binary = mac / args.runtime.name
        shutil.copy(args.runtime, binary)
        run("xcrun", "swiftc", "-O", Path(__file__).with_name("Portable.swift"), "-o", mac / "Launcher")
        run("codesign", "--force", "--sign", "-", binary)
        run("codesign", "--force", "--sign", "-", app)
        run("codesign", "--verify", "--strict", "--deep", app)
        app.rename(dest)
    print(dest)


if __name__ == "__main__":
    main()
