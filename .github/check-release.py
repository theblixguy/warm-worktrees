"""Check that the workspace crates and the optional release tag agree."""

import json
import subprocess
import sys

metadata = subprocess.check_output(
    ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]
)
packages = json.loads(metadata)["packages"]
version = packages[0]["version"]
for package in packages:
    name = package["name"]
    if package["version"] != version:
        raise SystemExit(f"Expected {name} to use version {version}, got {package['version']}.")
    for dependency in package["dependencies"]:
        if "path" in dependency and dependency["req"] != f"={version}":
            raise SystemExit(f"{name} must pin {dependency['name']} to ={version}.")

if len(sys.argv) > 1 and sys.argv[1] != f"v{version}":
    raise SystemExit(f"Expected tag v{version}, got {sys.argv[1]}.")
