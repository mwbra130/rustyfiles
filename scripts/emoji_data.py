"""Build the offline emoji list and CLDR text from .emoji/data.

    python scripts/emoji_data.py
    python scripts/emoji_data.py --check   # compare without writing
"""
import argparse
import json
from pathlib import Path
import zlib

ROOT = Path(__file__).resolve().parents[1]
DATA = ROOT / ".emoji" / "data"
APP = ROOT / "crates" / "rf-app"
DEST = APP / "assets" / "emoji"
GROUPS = ("Smileys & Emotion", "People & Body", "Animals & Nature", "Food & Drink",
          "Travel & Places", "Activities", "Objects", "Symbols", "Flags")

# A mixed pair can spell out two people where the base is a single character.
PAIRS = {
    "🫱‍🫲": "🤝", "👩‍🤝‍👩": "👭", "👩‍🤝‍👨": "👫", "👨‍🤝‍👨": "👬",
    "🧑‍❤‍🧑": "💑", "🧑‍❤‍💋‍🧑": "💏",
    "🧑‍🐰‍🧑": "👯", "👩‍🐰‍👩": "👯‍♀", "👨‍🐰‍👨": "👯‍♂",
    "🧑‍\U0001faef‍🧑": "🤼", "👩‍\U0001faef‍👩": "🤼‍♀", "👨‍\U0001faef‍👨": "🤼‍♂",
}


def key(text):
    return text.replace("\ufe0f", "")


def parse_list(lines):
    version = group = None
    subgroup = -1
    rows = {}
    for line in lines:
        if line.startswith("# Version: "):
            version = line.split()[-1]
        elif line.startswith("# group: "):
            group = line[9:].strip()
            subgroup = -1
        elif line.startswith("# subgroup: "):
            subgroup += 1
        elif line.strip() and not line.startswith("#"):
            points, status = line.partition("#")[0].split(";")
            if status.strip() != "fully-qualified":
                continue
            sequence = "".join(chr(int(p, 16)) for p in points.split())
            if not sequence or subgroup < 0 or key(sequence) in rows:
                raise ValueError(f"Invalid or duplicate emoji: {line}")
            rows[key(sequence)] = (sequence, GROUPS.index(group), subgroup)
    if not version or not rows:
        raise ValueError("Missing Unicode version or emoji list")
    return version, rows


def list_body(rows):
    ids = {k: i for i, k in enumerate(rows)}
    lines = []
    for k, (sequence, group, subgroup) in rows.items():
        base = "".join(c for c in k if not 0x1f3fb <= ord(c) <= 0x1f3ff)
        family = ids[PAIRS.get(base, base)]
        link = "" if family == ids[k] else f"\t{family}"
        lines.append(f"{sequence}\t{group}\t{subgroup}{link}\n")
    return "".join(lines).encode()


def sources(tag):
    # The Serbian script-specific files contain only identity metadata.
    overrides = {"nb-NO": "no", "sr-Cyrl": "sr", "zh-Hans": "zh", "zh-Hant": "zh-Hant"}
    if tag in overrides:
        return [overrides[tag]]
    parent = tag.split("-")[0]
    if tag in ("pt-PT", "es-419", "en-GB") or (DATA / "cldr" / f"{tag}.json").exists():
        return [tag] if parent in (tag, "en") else [tag, parent]
    return [parent]


def terms(values):
    result = []
    for value in values:
        if any(c in value for c in "\t\r\n"):
            raise ValueError(f"Invalid annotation: {value!r}")
        value = value.strip()
        if value and value not in ("↑↑↑", "∅∅∅"):
            result.append(value)
    return result


def annotations(code):
    found = {}
    for suffix, section in [("", "annotations"), (".derived", "annotationsDerived")]:
        path = DATA / "cldr" / f"{code}{suffix}.json"
        if suffix and not path.exists():
            continue
        entries = json.loads(path.read_text(encoding="utf-8"))[section].get("annotations", {})
        for sequence, fields in entries.items():
            names = terms(fields.get("tts", []))
            entry = (names[0] if names else "", terms(fields.get("default", [])))
            if found.setdefault(key(sequence), entry) != entry:
                raise ValueError(f"Conflicting CLDR entries for {sequence} in {path}")
    return found


def resolve(k, tables):
    name, words = "", []
    for table in tables:
        n, w = table.get(k, ("", []))
        name, words = name or n, words or w
    return name, words


def text_row(name, words, english=("", ())):
    # Both languages are searched. An empty name borrows the English display name.
    en, keywords = english
    seen = {s.casefold() for s in (name, en, *keywords)}
    fields = [name if name != en else ""]
    for word in words:
        if word.casefold() not in seen:
            fields.append(word)
            seen.add(word.casefold())
    return "\t".join(fields) + "\n"


def generate():
    version, rows = parse_list((DATA / "emoji-test.txt").read_text(encoding="utf-8").splitlines())
    body = list_body(rows)
    identity = f"{version}\t{len(rows)}\t{zlib.crc32(body):08x}"

    def pack(tag, data):
        return zlib.compress(f"emoji1\t{tag}\t{identity}\n".encode() + data, 9)

    files = {"list.zlib": pack("list", body),
             "unicode-license.txt": (DATA / "unicode-license.txt").read_bytes()}
    tags = {"tr", "en"} | {p.stem for p in (APP / "locales").glob("*.json") if not p.stem.startswith("_")}
    english = annotations("en")
    print(f"Unicode {version}, {len(rows)} emoji, {len(tags)} languages")
    print("locale  CLDR         names  keywords (rows before English fallback)   bytes")
    for tag in sorted(tags):
        codes = sources(tag)
        tables = [english] if tag == "en" else [annotations(code) for code in codes]
        names = keywords = 0
        lines = []
        for k in rows:
            name, words = resolve(k, tables)
            names += bool(name)
            keywords += bool(words)
            if tag == "en" and not name:
                raise ValueError(f"No English name for {k}")
            lines.append(text_row(name, words) if tag == "en" else text_row(name, words, english[k]))
        packed = pack(tag, "".join(lines).encode())
        files[f"{tag}.zlib"] = packed
        print(f"{tag:7} {'/'.join(codes):12} {names:5}  {keywords:8} {len(packed):36}")
    print(f"List {len(files['list.zlib'])} bytes, total including license {sum(map(len, files.values()))} bytes")
    # Keep the table beside its inputs so builds sharing a target directory always use this copy.
    entries = "".join(f'    ("{tag}", include_bytes!("{tag}.zlib")),\n' for tag in sorted(tags | {"list"}))
    files["files.rs"] = f"// Refresh with scripts/emoji_data.py\n&[\n{entries}]\n".encode()
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    check = parser.parse_args().check
    files = generate()
    if not check:
        DEST.mkdir(parents=True, exist_ok=True)
    stale = {p.name for p in DEST.glob("*.zlib")} - files.keys()
    for filename, data in files.items():
        path = DEST / filename
        if check:
            if not path.exists() or path.read_bytes() != data:
                stale.add(filename)
        else:
            path.write_bytes(data)
    if stale:
        raise SystemExit("Outdated emoji files: " + ", ".join(sorted(stale)))


if __name__ == "__main__":
    main()
