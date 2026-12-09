#!/usr/bin/env python3
"""Package a tested Linux Bookworm CLI for the native runner architecture."""

import argparse
import gzip
import hashlib
import json
import os
import pathlib
import platform
import re
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]
ARCHITECTURES = {
    "x86_64": (62, "/lib64/ld-linux-x86-64.so.2", "544d4010f765adba2f996d292a7c7e17ba6e980e9e55752568d861fa292bd601"),
    "aarch64": (183, "/lib/ld-linux-aarch64.so.1", "6757e19ce30d85d3a0bcbdcbdd629812e31e1ccc6e19a996e04a30777df51a8a"),
}
ARCH = platform.machine()
if ARCH not in ARCHITECTURES:
    raise SystemExit("Unsupported release architecture")
ELF_MACHINE, LOADER, IMAGE_DIGEST = ARCHITECTURES[ARCH]
TARGET = f"{ARCH}-unknown-linux-gnu"
IMAGE = f"rust:1.100.1-bookworm@sha256:{IMAGE_DIGEST}"
INPUTS = (
    "LICENSE-APACHE", "LICENSE-MIT", "Cargo.lock",
    "examples/free-only/quotas.toml", "examples/free-only/provider-secrets.env.example",
    "docs/free-only.md", "docs/providers.md", "docs/travelmcp-integration.md",
    "docs/provider-contracts.md", "docs/release.md", "docs/domain-health.md",
    "docs/provider-expansion-a.md", "docs/provider-expansion-b.md",
    "docs/provider-extracted-documents.md", "docs/provider-limits.json", "docs/validation.md",
    "scripts/fixtures/README.md",
)


def command(*args):
    return subprocess.run(args, cwd=ROOT, check=True, capture_output=True,
                          text=True, timeout=60).stdout.strip()


def regular(path):
    if (not stat.S_ISREG(path.lstat().st_mode)
            or any(parent.is_symlink() for parent in path.parents)):
        raise ValueError(f"release input must be a regular file: {path.name}")
    return path


def digest(path):
    with regular(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def inspect_binary(binary):
    regular(binary)
    with binary.open("rb") as stream:
        header = stream.read(20)
    if (len(header) != 20 or header[:6] != b"\x7fELF\x02\x01"
            or struct.unpack_from("<H", header, 16)[0] not in (2, 3)
            or struct.unpack_from("<H", header, 18)[0] != ELF_MACHINE):
        raise ValueError("release binary must match the native Linux little-endian ELF architecture")
    versions = command("readelf", "--version-info", "--wide", str(binary))
    requirements = sorted({tuple(map(int, value.split(".")))
                           for value in re.findall(r"\bGLIBC_([0-9]+(?:\.[0-9]+)+)\b", versions)})
    if not requirements or requirements[-1] > (2, 36):
        found = ".".join(map(str, requirements[-1])) if requirements else "unknown"
        raise ValueError(f"release requires GLIBC {found}; Bookworm release ceiling is 2.36")
    if f"Requesting program interpreter: {LOADER}" not in command(
            "readelf", "--program-headers", "--wide", str(binary)):
        raise ValueError("unexpected Linux GNU dynamic loader")
    needed = sorted(re.findall(r"\(NEEDED\).*?\[([^\]]+)\]",
                               command("readelf", "--dynamic", "--wide", str(binary))))
    supported = {"libc.so.6", "libgcc_s.so.1", "libm.so.6", "libpthread.so.0",
                 "libdl.so.2", "librt.so.1", pathlib.Path(LOADER).name}
    if set(needed) - supported:
        raise ValueError("release has a runtime dependency outside libc6/libgcc-s1")
    return {"format": "ELF64", "architecture": ARCH, "target": TARGET,
            "maximum_required_glibc": ".".join(map(str, requirements[-1])),
            "needed_libraries": needed, "sha256": digest(binary)}


def validate_examples():
    config = tomllib.loads(regular(ROOT / "examples/free-only/quotas.toml").read_text())
    if config.get("allow_paid") is not False:
        raise ValueError("sample must explicitly disable payment")
    for account in config["accounts"]:
        if (account.get("enabled", False) or account.get("hard_cap_verified", False)
                or "limit" in account or "initial_remaining" in account):
            raise ValueError("sample account must be disabled without a verified balance")
    for route in config["routes"]:
        if route.get("enabled", False) or "max_units" in route:
            raise ValueError("sample route must be disabled without a cost ceiling")
    example = regular(ROOT / "examples/free-only/provider-secrets.env.example").read_text()
    if any(line.strip() and not line.lstrip().startswith("#") for line in example.splitlines()):
        raise ValueError("credential example must contain comments only")


def checksums(folder, names):
    (folder / "SHA256SUMS").write_text("".join(
        f"{digest(folder / name)}  {name}\n" for name in sorted(names)), encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=pathlib.Path)
    parser.add_argument("--output", type=pathlib.Path, default=ROOT / "dist")
    parser.add_argument("--check-binary", action="store_true")
    args = parser.parse_args()
    binary = args.binary.absolute()
    binary_info = inspect_binary(binary)
    if args.check_binary:
        print(json.dumps(binary_info, indent=2))
        return
    sha = command("git", "rev-parse", "--verify", "HEAD")
    workflow_commit = os.environ.get("GITHUB_SHA", "")
    if (not re.fullmatch(r"[0-9a-f]{40}", sha) or os.environ.get("SOURCE_COMMIT") != sha
            or not re.fullmatch(r"[0-9a-f]{40}", workflow_commit)):
        raise ValueError("release checkout must equal SOURCE_COMMIT and record its workflow commit")
    if os.environ.get("GITHUB_REPOSITORY") != "todaysday/gottem":
        raise ValueError("release packaging is restricted to todaysday/gottem")
    if command("git", "status", "--porcelain", "--untracked-files=no"):
        raise ValueError("release checkout has tracked modifications")
    tracked = set(command("git", "ls-tree", "-r", "--name-only", "HEAD").splitlines())
    if not set((*INPUTS, "scripts/package-release.py")) <= tracked:
        raise ValueError("release inputs must belong to the recorded source commit")
    if os.environ.get("BUILD_IMAGE") != IMAGE:
        raise ValueError("release must use the pinned Bookworm image")
    rustc, cargo = command("rustc", "--version", "--verbose"), command("cargo", "--version")
    if not rustc.startswith("rustc 1.100.1 ") or "host: " + TARGET not in rustc:
        raise ValueError("release compiler must be Rust 1.100.1 for the native Linux architecture")
    version = tomllib.loads((ROOT / "crates/gottem-cli/Cargo.toml").read_text())["package"]["version"]
    if command(str(binary), "--version") != f"gottem {version}":
        raise ValueError("binary version does not match CLI source")
    validate_examples()
    for name in INPUTS:
        regular(ROOT / name)
    output = args.output.absolute()
    if output.is_symlink() or output.exists() or any(p.is_symlink() for p in output.parents):
        raise ValueError("release output must be a new directory without symlinks")
    run_id, attempt = os.environ.get("GITHUB_RUN_ID", ""), os.environ.get("GITHUB_RUN_ATTEMPT", "")
    if not run_id.isdecimal() or not attempt.isdecimal():
        raise ValueError("release requires a GitHub Actions run identity")
    epoch = int(command("git", "show", "-s", "--format=%ct", "HEAD"))
    output.mkdir(parents=True)
    stem = f"gottem-free-pool-{sha[:12]}-{TARGET}"
    provenance = {
        "schema_version": 1, "kind": "unsigned_build_record",
        "repository": "todaysday/gottem", "commit": sha, "source_date_epoch": epoch,
        "workflow_commit": workflow_commit,
        "tag": f"free-pool-{sha}", "target": TARGET, "cli_version": version,
        "build_image": IMAGE, "rustc": rustc, "cargo": cargo,
        "build_command": "cargo build --release --locked -p gottem-cli --no-default-features",
        "cargo_lock_sha256": digest(ROOT / "Cargo.lock"), "binary": binary_info,
        "workflow": ".github/workflows/release-free-pool.yml",
        "run_url": f"https://github.com/todaysday/gottem/actions/runs/{run_id}/attempts/{attempt}",
        "checks": ["cargo fmt --all -- --check", "selected Rust suites with locked dependencies",
                   "real CLI smoke with fixture DNS and loopback-only connections"],
    }
    provenance_text = json.dumps(provenance, indent=2, sort_keys=True) + "\n"
    readme = f"""# Gottem free pool prerelease ({sha[:12]})

Source: https://github.com/todaysday/gottem/commit/{sha}
Automation: https://github.com/todaysday/gottem/commit/{workflow_commit}

Linux {ARCH}, Debian Bookworm build, Rust 1.100.1, GNU libc required:
{binary_info['maximum_required_glibc']} or newer (release ceiling 2.36).
Runtime packages: libc6, libgcc-s1, ca-certificates.

Download both archives and their accompanying metadata, then run `sha256sum --check SHA256SUMS`.
Extract `{stem}.tar.gz`, enter its directory, and verify its internal
`SHA256SUMS` too. Install with `install -m 0755 gottem /usr/local/bin/gottem`.
Run `gottem --version` to check installation.

The archive includes project MIT/Apache licenses, Cargo.lock, setup documentation,
disabled quota/credential examples, provenance and checksums. Dependency license
terms remain those of their respective upstream packages.

Every account and route in the example is disabled. Verify recurring free plan
limits, hard caps, remaining quota, reset schedule and per-attempt ceilings before
enabling accounts. Keep secrets separate, including through NAME_FILE, and mount
persistent quota/domain state. See docs/free-only.md and docs/providers.md.
TravelMCP setup: docs/travelmcp-integration.md.

Built with --no-default-features. Paid plans and one-off trials are ineligible
for free-only mode. Extracted-document routes preserve their explicit JSON format.
This archive contains one Linux GNU architecture only; other platforms require a separate artifact.

provenance.json is an unsigned build record, not a cryptographic attestation.
It records source and automation commits, compiler, immutable image, lockfile and binary hashes,
ABI requirements and workflow run. CI runs formatting, selected Rust tests and
the actual CLI against loopback fixtures, without live provider requests.
"""
    with tempfile.TemporaryDirectory(prefix="gottem-release-") as staging:
        payload = pathlib.Path(staging) / stem
        payload.mkdir()
        for name in INPUTS:
            destination = payload / name
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, destination)
        shutil.copyfile(binary, payload / "gottem")
        (payload / "RELEASE-README.md").write_text(readme, encoding="utf-8")
        (payload / "provenance.json").write_text(provenance_text, encoding="utf-8")
        members = (*INPUTS, "gottem", "RELEASE-README.md", "provenance.json")
        checksums(payload, members)
        archive = output / f"{stem}.tar.gz"
        with archive.open("wb") as raw:
            with gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=epoch) as compressed:
                with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as tar:
                    for name in sorted((*members, "SHA256SUMS")):
                        path = regular(payload / name)
                        info = tar.gettarinfo(str(path), arcname=f"{stem}/{name}")
                        info.uid = info.gid = 0
                        info.uname = info.gname = "root"
                        info.mtime = epoch
                        info.mode = 0o755 if name == "gottem" else 0o644
                        with path.open("rb") as stream:
                            tar.addfile(info, stream)
    provenance_name = f"provenance-{TARGET}.json"
    readme_name = f"RELEASE-README-{TARGET}.md"
    (output / provenance_name).write_text(provenance_text, encoding="utf-8")
    (output / readme_name).write_text(readme, encoding="utf-8")
    checksums(output, (archive.name, provenance_name, readme_name))
    print(json.dumps({"archive": archive.name, "tag": provenance["tag"],
                      "sha256": digest(archive)}, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        raise SystemExit(f"Cannot package release: {error}") from error
