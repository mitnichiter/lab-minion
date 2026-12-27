#!/usr/bin/env python3
"""Materialize private Android inputs on an ephemeral GitHub-hosted runner."""
import base64
import binascii
import json
import os
from pathlib import Path
from urllib.parse import urlsplit


def required(name: str) -> str:
    value = os.environ.get(name, "")
    if not value.strip():
        raise SystemExit(f"Required GitHub secret {name} is missing.")
    return value


def private_write(path: Path, content: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "wb") as output:
        output.write(content)


def main() -> None:
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise SystemExit("Private CI inputs may only be prepared on a disposable GitHub-hosted runner.")
    try:
        config = json.loads(required("LABMINION_PROVISIONING_JSON"))
    except json.JSONDecodeError:
        raise SystemExit("Provisioning secret must contain valid JSON.") from None
    fields = ("base_url", "public_key", "bootstrap_code")
    if not isinstance(config, dict) or any(not isinstance(config.get(key), str) or not config[key].strip() for key in fields):
        raise SystemExit("Provisioning requires non-empty base_url, public_key and bootstrap_code strings.")
    url = urlsplit(config["base_url"])
    if url.scheme != "https" or not url.hostname or url.username or url.password:
        raise SystemExit("Provisioning base_url must be an HTTPS origin without embedded credentials.")
    try:
        keystore = base64.b64decode(required("LABMINION_ANDROID_KEYSTORE_BASE64"), validate=True)
    except (ValueError, binascii.Error):
        raise SystemExit("Android keystore secret must contain valid base64.") from None
    if not 1024 <= len(keystore) <= 65536:
        raise SystemExit("Android keystore secret has an unexpected size.")
    private_write(Path(".local/admin-provision.json"), json.dumps(config).encode("utf-8"))
    private_write(Path(".local/android-signing/admin-release.p12"), keystore)
    print("Prepared private provisioning and stable signing keystore; credentials are not logged.")


if __name__ == "__main__":
    main()
