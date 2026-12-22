#!/usr/bin/env python3
"""Provision the pinned upstream patch data into the generated mods asset directory."""

import argparse
import hashlib
from pathlib import Path
import tarfile
from urllib.request import urlopen


REVISION = "c6b535df8e9e157a91fa0f82ff7ab5872749cd73"
REPOSITORY = "https://github.com/rfandango/azahar-rf"
ASSET_PATH = "src/android/app/src/main/assets/bundled_mods/"
# Digest of sorted paths and SHA-256 blob hashes from the pinned git tree.
ASSET_DIGEST = "7dd0498ef4238517be95f4d0ff88b7df914f2fa69431fd7c5bdb18cdedd9cd19"

# The 13 games listed in the upstream README, including regional releases.
TITLE_IDS = {"00040000" + suffix for group in (
    "0015CD00 0018F100 0018F200",  # Dragon Quest VIII
    "00072000 0009F100 000A0500",  # Fire Emblem: Awakening
    "00030100 00030200",          # Kid Icarus: Uprising
    "0017C600 00183600",          # Kirby: Planet Robobot (Korea and worldwide)
    "00030600 00030700 00030800 00030A00 0008B400",  # Mario Kart 7
    "001BB200 001BFB00 001BFC00",  # Metroid: Samus Returns
    "0007AD00 0007AE00 0007AF00 000B8900",  # New Super Mario Bros. 2
    "00053F00 00054000 00054100 00089D00 00089E00",  # Super Mario 3D Land
    "000EC300 000EC400",          # Zelda: A Link Between Worlds
    "00125500 00125600 00185D00",  # Zelda: Majora's Mask 3D
    "00033500 00033600 0008F800",  # Zelda: Ocarina of Time 3D
    "000FD500",                   # Theatrhythm Final Fantasy: Curtain Call
    "0F700000 0F700200",          # Xenoblade Chronicles 3D
) for suffix in group.split()}
MOD_IDS = {"fps60", "fps120", "wide169", "widefade", "freecam", "nolod"}


def selected(name):
    parts = name.split("/")
    return name == "LICENSE.txt" or (
        len(parts) == 3 and parts[0] in TITLE_IDS and parts[1] in MOD_IDS
        and parts[2] in {"mod.ini", "code.ips", "code_rev0.ips", "code_pr.ips"}
    )


def read_local(source):
    files = {"LICENSE.txt": (source / "LICENSE.txt").read_bytes()}
    root = source / ASSET_PATH
    for path in root.rglob("*"):
        name = path.relative_to(root).as_posix()
        if path.is_file() and selected(name):
            files[name] = path.read_bytes()
    return files


def fetch():
    files = {}
    url = f"https://codeload.github.com/rfandango/azahar-rf/tar.gz/{REVISION}"
    with urlopen(url, timeout=120) as response, tarfile.open(fileobj=response, mode="r|gz") as archive:
        for member in archive:
            if not member.isfile():
                continue
            name = member.name.partition("/")[2]
            if name.startswith(ASSET_PATH):
                name = name[len(ASSET_PATH):]
            elif name != "LICENSE.txt":
                continue
            if selected(name):
                files[name] = archive.extractfile(member).read()
    return files


def provision(output, source):
    files = read_local(source) if source else fetch()
    digest = hashlib.sha256()
    for name, data in sorted(files.items()):
        # A Windows checkout may have translated upstream LF text to CRLF.
        if name.endswith((".txt", ".ini")):
            data = files[name] = data.replace(b"\r\n", b"\n")
        digest.update(name.encode() + b"\0" + hashlib.sha256(data).digest())
    if digest.hexdigest() != ASSET_DIGEST:
        raise SystemExit("Pinned upstream patch data failed verification.")

    for title_id in sorted(TITLE_IDS):
        options = sorted(name.split("/")[1] for name in files
                         if name.startswith(title_id + "/") and name.endswith("/mod.ini"))
        if not options:
            raise SystemExit(f"Missing patch options for {title_id}")
        files[f"{title_id}/options.txt"] = ("\n".join(options) + "\n").encode()

    files["ATTRIBUTION.txt"] = (
        "Bundled patch data and manifests from Azahar RF (rfandango and contributors).\n"
        "Distributed under GNU GPL version 3. See LICENSE.txt.\n"
        f"Corresponding upstream source: {REPOSITORY}/tree/{REVISION}\n"
        f"Original assets: {REPOSITORY}/tree/{REVISION}/{ASSET_PATH}\n"
    ).encode()
    # This directory contains generated assets only. Unexpected files indicate a wrong path
    # or an older asset layout and should be removed by the build's normal clean step.
    unexpected = [path for path in output.rglob("*") if path.is_file()
                  and path.relative_to(output).as_posix() not in files]
    if unexpected:
        raise SystemExit("Unexpected files in generated mods directory. Clean the build and retry.")
    for name, data in sorted(files.items()):
        path = output / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True, help="generated mods asset directory")
    parser.add_argument("--source", type=Path, help="local checkout of the pinned upstream source")
    args = parser.parse_args()
    provision(args.output, args.source)
