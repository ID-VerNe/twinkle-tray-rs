"""Generate SHA256SUMS, update.json, and optional Ed25519 signature for a release.

Outputs inside --dist-dir:
  - SHA256SUMS
  - update.json (matches tt-updater UpdateManifest schema)
  - SHA256SUMS.sig (only when UPDATE_SIGNING_KEY env var is set)

The optional UPDATE_SIGNING_KEY environment variable accepts a PKCS#8 PEM
Ed25519 private key. When unset or empty, manifest generation succeeds without
signing so automated releases work out of the box.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import sys
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import quote

DEFAULT_REPO = "twinkle-tray-rs/twinkle-tray-rs"
SIGNING_CONTEXT = "twinkle-tray-rs release "


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sign_sums(version: str, sums: str, pem: str) -> str:
    try:
        from cryptography.exceptions import InvalidSignature
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    except ImportError as exc:
        raise SystemExit(
            "UPDATE_SIGNING_KEY is set, but 'cryptography' is not installed"
        ) from exc

    key = serialization.load_pem_private_key(pem.encode("utf-8"), password=None)
    if not isinstance(key, Ed25519PrivateKey):
        raise SystemExit("UPDATE_SIGNING_KEY must be an Ed25519 private key")

    message = f"{SIGNING_CONTEXT}{version}\n{sums}".encode("utf-8")
    signature = key.sign(message)
    try:
        key.public_key().verify(signature, message)
    except InvalidSignature as exc:  # pragma: no cover - defensive self-check
        raise SystemExit(f"generated signature failed verification: {exc}") from exc
    return base64.b64encode(signature).decode("ascii")


def discover_assets(dist: Path, version: str) -> list[Path]:
    expected = dist / f"twinkle-tray-rs-{version}-portable-x64.zip"
    if expected.is_file():
        assets = [expected]
        for extra in sorted(dist.iterdir()):
            if (
                extra.is_file()
                and extra != expected
                and extra.suffix.lower() in {".zip", ".exe"}
            ):
                assets.append(extra)
        return assets

    candidates = sorted(
        p for p in dist.iterdir() if p.is_file() and p.suffix.lower() in {".zip", ".exe"}
    )
    if not candidates:
        raise SystemExit(f"missing release asset: {expected}")
    return candidates


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--version", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--dist-dir", required=True)
    parser.add_argument("--notes-file", default="")
    parser.add_argument("--repo", default="")
    args = parser.parse_args()

    dist = Path(args.dist_dir)
    if not dist.is_dir():
        raise SystemExit(f"dist directory not found: {dist}")

    repo = args.repo.strip() or os.environ.get("GITHUB_REPOSITORY", "").strip() or DEFAULT_REPO
    assets_paths = discover_assets(dist, args.version)

    base_url = f"https://github.com/{repo}/releases/download/{quote(args.tag)}/"
    sum_lines: list[str] = []
    manifest_assets: list[dict[str, object]] = []
    for asset in assets_paths:
        digest = sha256_file(asset)
        size = asset.stat().st_size
        sum_lines.append(f"{digest}  {asset.name}\n")
        manifest_assets.append(
            {
                "name": asset.name,
                "url": base_url + quote(asset.name),
                "sha256": digest,
                "size": size,
            }
        )

    sums = "".join(sum_lines)
    (dist / "SHA256SUMS").write_text(sums, encoding="utf-8", newline="\n")

    notes = ""
    if args.notes_file:
        notes_path = Path(args.notes_file)
        if notes_path.is_file():
            notes = notes_path.read_text(encoding="utf-8").strip()

    manifest: dict[str, object] = {
        "version": args.version,
        "tag": args.tag,
        "published_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "notes": notes,
        "assets": manifest_assets,
    }

    pem = os.environ.get("UPDATE_SIGNING_KEY", "").strip()
    if pem:
        sig_b64 = sign_sums(args.version, sums, pem)
        (dist / "SHA256SUMS.sig").write_text(sig_b64 + "\n", encoding="utf-8", newline="\n")
        manifest["signed"] = {"sums": sums, "sig": sig_b64}

    (dist / "update.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
        newline="\n",
    )

    signed_note = "signed" if pem else "unsigned"
    print(
        f"generated update.json ({signed_note}) for {args.tag}: "
        f"{len(manifest_assets)} asset(s)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
