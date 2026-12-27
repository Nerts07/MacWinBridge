"""Collects the licenses of all libraries inside Bridge into THIRD-PARTY.txt.

Run it after changing dependencies:  python scripts/third-party.py
"""
import json, pathlib, re, subprocess

root = pathlib.Path(__file__).resolve().parent.parent
targets = ["x86_64-pc-windows-msvc", "aarch64-apple-darwin", "x86_64-apple-darwin"]
crates = {}
for target in targets:
    out = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target], cwd=root, capture_output=True, check=True).stdout
    data = json.loads(out)
    used = {n["id"] for n in data["resolve"]["nodes"]}
    crates.update({p["id"]: p for p in data["packages"] if p["id"] in used and p["source"]})

texts, missing = {}, []
for p in sorted(crates.values(), key=lambda p: (p["name"], p["version"])):
    name = f'{p["name"]} {p["version"]} ({p["license"]})'
    files = [f for f in sorted(pathlib.Path(p["manifest_path"]).parent.iterdir()) if f.is_file() and re.match(r"(?i)(licen[sc]e|copying|notice|copyright|unlicense)", f.name)]
    if not files:
        missing.append(f'{name}  {p["repository"] or ""}')
    for f in files:
        text = f.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()
        texts.setdefault(text, []).append(name)

with open(root / "THIRD-PARTY.txt", "w", encoding="utf-8", newline="\n") as f:
    f.write("Bridge is built with the following open-source libraries. Thank you to everyone who wrote them.\n")
    for text, names in sorted(texts.items(), key=lambda t: t[1][0]):
        f.write("\n" + "=" * 100 + "\n" + "\n".join(dict.fromkeys(names)) + "\n" + "-" * 100 + "\n\n" + text + "\n")
    f.write("\n" + "=" * 100 + "\nThese name their license without including its text:\n" + "\n".join(missing) + "\n")
print(f"{len(crates)} libraries, {len(texts)} different texts, {len(missing)} without a text")
