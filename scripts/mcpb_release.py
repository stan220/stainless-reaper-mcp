#!/usr/bin/env python3
"""Build release .mcpb bundles and sync server.json metadata for the Official MCP Registry."""

import argparse
import hashlib
import json
import sys
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
REPO_URL = "https://github.com/stan220/stainless-reaper-mcp"

PLATFORMS = (
    ("linux-x86_64", "stainless-reaper-mcp-linux-x86_64", "stainless-reaper-mcp"),
    ("macos", "stainless-reaper-mcp-macos", "stainless-reaper-mcp"),
    ("windows-x86_64", "stainless-reaper-mcp-windows-x86_64.exe", "stainless-reaper-mcp.exe"),
)


def mcpb_filename(platform: str) -> str:
    return f"stainless-reaper-mcp-{platform}.mcpb"


def sha256_of(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def build_manifest(version: str, entry_point: str) -> bytes:
    manifest = {
        "manifest_version": "0.3",
        "name": "stainless-reaper-mcp",
        "display_name": "Stainless REAPER MCP",
        "version": version,
        "description": "Fast Rust MCP server for REAPER with full ReaScript API access and native audio analysis",
        "author": {"name": "stan220", "url": "https://github.com/stan220"},
        "homepage": REPO_URL,
        "license": "MIT",
        "server": {
            "type": "binary",
            "entry_point": entry_point,
            "mcp_config": {
                "command": f"${{__dirname}}/{entry_point}",
                "args": [],
                "env": {},
            },
        },
    }
    return (json.dumps(manifest, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def cmd_build(version: str, dist_dir: Path) -> int:
    dist_dir.mkdir(parents=True, exist_ok=True)
    for platform, src_name, arc_name in PLATFORMS:
        src = dist_dir / src_name
        if not src.is_file():
            raise SystemExit(f"Missing release binary for {platform}: {src}")
        out = dist_dir / mcpb_filename(platform)
        manifest_bytes = build_manifest(version, arc_name)
        unix_mode = 0o100644 if arc_name.endswith(".exe") else 0o100755
        with zipfile.ZipFile(out, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
            info_bin = zipfile.ZipInfo(arc_name, date_time=(1980, 1, 1, 0, 0, 0))
            info_bin.compress_type = zipfile.ZIP_DEFLATED
            info_bin.external_attr = (unix_mode | 0o20) << 16
            zf.writestr(info_bin, src.read_bytes())
            info_m = zipfile.ZipInfo("manifest.json", date_time=(1980, 1, 1, 0, 0, 0))
            info_m.compress_type = zipfile.ZIP_DEFLATED
            info_m.external_attr = 0o100644 << 16
            zf.writestr(info_m, manifest_bytes)
        print(f"Built {out.name} ({out.stat().st_size} bytes)")
    return 0


def cmd_sync(version: str, mcpb_dir: Path) -> int:
    server_json_path = REPO_ROOT / "server.json"
    data = json.loads(server_json_path.read_text(encoding="utf-8"))
    hashes = {}
    for platform, _, _ in PLATFORMS:
        fpath = mcpb_dir / mcpb_filename(platform)
        if not fpath.is_file():
            raise SystemExit(f"Missing .mcpb file for hash sync: {fpath}")
        hashes[platform] = sha256_of(fpath)

    packages = data.get("packages")
    if not isinstance(packages, list) or len(packages) != len(PLATFORMS):
        raise SystemExit(f"Unexpected packages list in server.json (expected {len(PLATFORMS)} packages)")

    for pkg in packages:
        ident = pkg.get("identifier", "")
        matched = None
        for platform, _, _ in PLATFORMS:
            if ident.endswith(f"/{mcpb_filename(platform)}"):
                matched = platform
                break
        if matched is None:
            raise SystemExit(f"Unrecognized package identifier in server.json: {ident}")
        pkg["identifier"] = f"{REPO_URL}/releases/download/v{version}/{mcpb_filename(matched)}"
        pkg["fileSha256"] = hashes[matched]

    data["version"] = version
    server_json_path.write_text(
        json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(f"server.json updated to version {version}")
    for platform in hashes:
        print(f"  {platform}: {hashes[platform]}")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    p_build = sub.add_parser("build", help="Build .mcpb bundles from dist binaries")
    p_build.add_argument("--version", required=True)
    p_build.add_argument("--dist", type=Path, required=True)
    p_sync = sub.add_parser("sync", help="Sync server.json version, URLs and SHA-256 from .mcpb files")
    p_sync.add_argument("--version", required=True)
    p_sync.add_argument("--mcpb-dir", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "build":
        return cmd_build(args.version, args.dist)
    return cmd_sync(args.version, args.mcpb_dir)


if __name__ == "__main__":
    sys.exit(main())
