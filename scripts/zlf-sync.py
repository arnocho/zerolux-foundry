#!/usr/bin/env python3
"""Runs inside the build container. Reads a tar stream of the sources on stdin, extracts it under
ROOT keeping modification times, then removes files of the synced folders that the stream no longer
holds, so a file deleted on the host is deleted here too. Cargo.lock is kept."""
import os, sys, tarfile
root, tops = sys.argv[1], sys.argv[2:]
seen = set()
with tarfile.open(fileobj=sys.stdin.buffer, mode="r|") as stream:
    for member in stream:
        parts = member.name.split("/")
        if member.name.startswith("/") or ".." in parts:
            continue
        seen.add(os.path.normpath(member.name))
        stream.extract(member, root, filter="data")
for top in tops:
    for folder, _, files in os.walk(os.path.join(root, top)):
        for name in files:
            rel = os.path.relpath(os.path.join(folder, name), root)
            if rel not in seen and name != "Cargo.lock":
                os.remove(os.path.join(root, rel))
