#!/usr/bin/env python3
"""Merge the frequency ranking with authored card content into the deck.

Inputs:
  data/ru_lemmas_ranked.tsv   (tools/deck/rank_lemmas.py)
  data/ru_core_content.tsv    (authored ranks 1-50: Polish gloss, example, note)
  data/content/part_*.tsv     (authored ranks 51+, see tools/deck/AUTHORING.md)
Output:
  data/ru_core.tsv            (consumed by crates/handheld-ui/build.rs)

Example sentences are stress-marked automatically from OpenRussian's
inflection tables. Words whose stress is ambiguous (e.g. ру́ки / руки́) are
reported; mark them by hand in the content file with an apostrophe after the
stressed vowel (ру'ки).
"""

import csv
import os
import re
import sys
from collections import defaultdict

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rank_lemmas as rl  # noqa: E402

ROOT = rl.ROOT
RANKED = os.path.join(ROOT, "data", "ru_lemmas_ranked.tsv")
CONTENT = os.path.join(ROOT, "data", "ru_core_content.tsv")
OUT = os.path.join(ROOT, "data", "ru_core.tsv")

ACUTE = "\u0301"
VOWELS = set("аеёиоуыэюяАЕЁИОУЫЭЮЯ")
TOKEN = re.compile(r"[А-Яа-яЁё'\u0301]+")


def stress_pos(accented: str):
    """Index (in the bare string) of the stressed vowel, or None."""
    i = accented.find(ACUTE)
    return None if i <= 0 else i - 1


def build_stress_map():
    m = defaultdict(set)
    for lem in rl.load_lemmas():
        for fm in lem["forms"]:
            p = stress_pos(fm)
            if p is not None:
                m[rl.bare(fm)].add(p)
    return m


def vowel_count(s):
    return sum(ch in VOWELS for ch in s)


def stress_word(tok, smap, ambiguous):
    tok = tok.replace("'", ACUTE)
    if ACUTE in tok or "ё" in tok.lower() or vowel_count(tok) <= 1:
        return tok
    pos = smap.get(tok.lower())
    if pos and len(pos) == 1:
        p = next(iter(pos))
        return tok[: p + 1] + ACUTE + tok[p + 1:]
    ambiguous.add(tok.lower() if pos else tok.lower() + " (unknown)")
    return tok


def stress_sentence(text, smap, ambiguous):
    def repl(m):
        return stress_word(m.group(0), smap, ambiguous)

    # Hyphenated words (по-русски) are looked up whole first, then per part.
    out = []
    for chunk in re.split(r"(\s+)", text):
        whole = chunk.strip(".,!?;:«»„”\"()…")
        if "-" in whole and whole.lower() in smap and len(smap[whole.lower()]) == 1:
            out.append(chunk.replace(whole, stress_word(whole, smap, ambiguous)))
        else:
            out.append(TOKEN.sub(repl, chunk))
    return "".join(out)


FIELDS = ["bare", "pos", "headword", "pos_pl", "pl", "ru", "pl_ex", "note"]

POS_PL = {"noun": {"m": "rz. m", "f": "rz. ż", "n": "rz. n", "pl": "rz. lm"},
          "verb": {"imperfective": "czas. ndk.", "perfective": "czas. dk."},
          "adj": {}, "other": {}}


def main():
    import argparse
    import glob
    ap = argparse.ArgumentParser()
    ap.add_argument("--lang", default="ru", choices=["ru", "de", "it"])
    ap.add_argument("--content", nargs="+", help="content TSV file(s)")
    ap.add_argument("--out")
    args = ap.parse_args()
    data = os.path.join(ROOT, "data")
    if args.lang == "ru":
        default_content = [CONTENT] + sorted(glob.glob(os.path.join(data, "content", "part_*.tsv")))
        ranked_path = RANKED
        smap = build_stress_map()
    else:
        # No stress marks: apostrophes are real (l'amico) and must stay.
        default_content = sorted(glob.glob(os.path.join(data, f"content_{args.lang}", "part_*.tsv")))
        ranked_path = os.path.join(data, f"{args.lang}_lemmas_ranked.tsv")
        smap = None
    args.content = args.content or default_content
    args.out = args.out or os.path.join(data, f"{args.lang}_core.tsv")

    def stress(text, amb):
        return stress_sentence(text, smap, amb) if smap is not None else text

    ranked = {}
    with open(ranked_path, encoding="utf-8") as f:
        for row in csv.DictReader(f, delimiter="\t"):
            ranked[(row["bare"], row["pos"])] = row

    rows, ambiguous, missing, skipped, seen = [], set(), [], [], set()
    for path in args.content:
      with open(path, encoding="utf-8") as f:
        for c in csv.DictReader(f, delimiter="\t", fieldnames=FIELDS):
            if c["bare"] == "bare" or not c["bare"]:
                continue  # header / blank
            key = (c["bare"], c["pos"])
            if key in seen:
                missing.append(f"{c['bare']} ({c['pos']}) duplicated")
                continue
            seen.add(key)
            if (c["pl"] or "").strip() == "SKIP":
                skipped.append(f"{c['bare']}: {c['note']}")
                continue
            bad = [k for k in ("pl", "ru", "pl_ex") if not (c[k] or "").strip()]
            if bad or None in c:
                missing.append(f"{c['bare']} ({c['pos']}) malformed row (empty {bad} or extra columns)")
                continue
            r = ranked.get(key)
            if r is None:
                missing.append(f"{c['bare']} ({c['pos']}) not in ranking")
                continue
            if smap is not None:
                head = c["headword"].replace("'", ACUTE) if c["headword"] else r["accented"]
            else:
                head = c["headword"] or r["accented"]
            pos_pl = c["pos_pl"] or POS_PL.get(r["pos"], {}).get(r["extra"], "przym." if r["pos"] == "adj" else "")
            if smap is None:
                # Aspect labels only make sense for Russian.
                pos_pl = pos_pl.replace("czas. ndk.", "czas.").replace("czas. dk.", "czas.")
            rows.append([int(r["rank"]), head, pos_pl, c["pl"],
                         stress(c["ru"], ambiguous), c["pl_ex"],
                         stress(c["note"], set()) if c["note"] else ""])

    rows.sort()
    # The same headword authored twice (e.g. perche / perché both ranked).
    by_head = {}
    for row in rows:
        k = row[1].replace(ACUTE, "").lower()
        if k in by_head:
            print(f"WARNING: duplicate headword {row[1]!r}: ranks {by_head[k]} and {row[0]} "
                  "(fine for homographs, otherwise SKIP one)", file=sys.stderr)
        else:
            by_head[k] = row[0]
    with open(args.out, "w", encoding="utf-8", newline="") as f:
        w = csv.writer(f, delimiter="\t", lineterminator="\n")
        w.writerow(["rank", "headword", "pos", "pl", "ru", "pl_ex", "note"])
        w.writerows(rows)

    print(f"wrote {args.out} ({len(rows)} cards, {len(skipped)} skipped)", file=sys.stderr)
    for sk in skipped:
        print("SKIPPED:", sk, file=sys.stderr)
    for m in missing:
        print("MISSING:", m, file=sys.stderr)
    if ambiguous:
        print("AMBIGUOUS STRESS (mark with ' in content):", ", ".join(sorted(ambiguous)), file=sys.stderr)


if __name__ == "__main__":
    main()
