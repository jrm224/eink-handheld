#!/usr/bin/env python3
"""Rank Russian lemmas by corpus frequency.

Sources (downloaded into tools/deck/.cache by --fetch):
  * OpenRussian dictionary CSVs (CC BY-SA 4.0): lemmas, stress-marked forms,
    part of speech, English glosses, full inflection tables.
    https://github.com/Badestrand/russian-dictionary
  * FrequencyWords ru_50k (MIT, OpenSubtitles 2018 word-form counts).
    https://github.com/hermitdave/FrequencyWords

A lemma's score is the sum of the counts of all its inflected forms. A form
shared by several lemmas (e.g. "его", "что") has its count split between them.

Output: data/ru_lemmas_ranked.tsv
  rank, bare, accented (U+0301 stress), pos, aspect/gender, en, forms (accented, ;-sep)
"""

import argparse
import csv
import os
import re
import sys
import urllib.request
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
CACHE = os.path.join(HERE, ".cache")
OUT = os.path.join(ROOT, "data", "ru_lemmas_ranked.tsv")

RAW = "https://raw.githubusercontent.com"
SOURCES = {
    "nouns.csv": f"{RAW}/Badestrand/russian-dictionary/master/nouns.csv",
    "verbs.csv": f"{RAW}/Badestrand/russian-dictionary/master/verbs.csv",
    "adjectives.csv": f"{RAW}/Badestrand/russian-dictionary/master/adjectives.csv",
    "others.csv": f"{RAW}/Badestrand/russian-dictionary/master/others.csv",
    "ru_50k.txt": f"{RAW}/hermitdave/FrequencyWords/master/content/2018/ru/ru_50k.txt",
}

# Columns that hold inflected forms, per file.
NON_FORM_COLS = {
    "bare", "accented", "translations_en", "translations_de", "gender", "partner",
    "animate", "indeclinable", "sg_only", "pl_only", "aspect", "comparative", "superlative",
}

STRESS = "\u0301"


def fetch():
    os.makedirs(CACHE, exist_ok=True)
    for name, url in SOURCES.items():
        dst = os.path.join(CACHE, name)
        if os.path.exists(dst):
            continue
        print(f"fetching {url}", file=sys.stderr)
        urllib.request.urlretrieve(url, dst)


def to_combining(accented: str) -> str:
    """OpenRussian marks stress with an apostrophe after the vowel."""
    return accented.replace("'", STRESS)


def bare(form: str) -> str:
    return form.replace("'", "").replace(STRESS, "").strip().lower()


def split_forms(cell: str):
    for part in re.split(r"[,;/]", cell or ""):
        part = part.strip().strip("*()").strip()
        if part and " " not in part:
            yield part


def load_lemmas():
    lemmas = []
    for fname, pos in [("nouns.csv", "noun"), ("verbs.csv", "verb"),
                       ("adjectives.csv", "adj"), ("others.csv", "other")]:
        with open(os.path.join(CACHE, fname), encoding="utf-8") as f:
            reader = csv.DictReader(f, delimiter="\t")
            for order, row in enumerate(reader):
                b = (row.get("bare") or "").strip()
                if not b or " " in b or not re.search("[а-яё]", b.lower()):
                    continue
                forms = {row.get("accented") or b}
                for col, val in row.items():
                    if col is not None and col not in NON_FORM_COLS and isinstance(val, str):
                        forms.update(split_forms(val))
                extra = row.get("aspect") or row.get("gender") or ""
                lemmas.append({
                    "bare": b.lower(),
                    "accented": to_combining((row.get("accented") or b).strip()),
                    "pos": pos,
                    "extra": extra.strip(),
                    "en": (row.get("translations_en") or "").strip(),
                    "forms": sorted({to_combining(x) for x in forms}),
                    "order": order,
                })
    return lemmas


def load_overrides():
    """data/ru_lemma_overrides.tsv: `drop<TAB>bare<TAB>pos|*` or `merge<TAB>src<TAB>dst`."""
    res = {"drop": set(), "merge": {}}
    path = os.path.join(ROOT, "data", "ru_lemma_overrides.tsv")
    if not os.path.exists(path):
        return res
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.split("#", 1)[0].strip()
            if not line:
                continue
            parts = line.split("\t")
            if parts[0] == "drop":
                res["drop"].add((parts[1], parts[2] if len(parts) > 2 else "*"))
            elif parts[0] == "merge":
                res["merge"][parts[1]] = parts[2]
    return res


def load_freq():
    freq = {}
    with open(os.path.join(CACHE, "ru_50k.txt"), encoding="utf-8") as f:
        for line in f:
            parts = line.split()
            if len(parts) == 2:
                freq[parts[0].lower()] = int(parts[1])
    return freq


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--fetch", action="store_true", help="download sources first")
    ap.add_argument("--top", type=int, default=1500)
    args = ap.parse_args()
    if args.fetch:
        fetch()

    lemmas = load_lemmas()
    freq = load_freq()

    owners = defaultdict(set)
    for i, lem in enumerate(lemmas):
        for fm in lem["forms"]:
            owners[bare(fm)].add(i)

    overrides = load_overrides()
    by_bare = defaultdict(list)
    for i, lem in enumerate(lemmas):
        by_bare[lem["bare"]].append(i)

    scores = defaultdict(float)
    for form, idxs in owners.items():
        c = freq.get(form, 0)
        if not c:
            continue
        # A form that is itself a lemma's dictionary form belongs to that
        # lemma (e.g. "мой" -> мой, not the imperative of мыть).
        own = [i for i in idxs if lemmas[i]["bare"] == form]
        targets = own or list(idxs)
        for i in targets:
            scores[i] += c / len(targets)

    # Merge (e.g. меня -> я) and drop rank artifacts.
    for src, dst in overrides["merge"].items():
        for i in by_bare.get(src, []):
            if dst in by_bare and i in scores:
                scores[by_bare[dst][0]] += scores.pop(i)
    for key in overrides["drop"]:
        for i in by_bare.get(key[0], []):
            if key[1] in ("*", lemmas[i]["pos"]):
                scores.pop(i, None)

    # The same bare lemma can appear in several files (e.g. "что" as other/
    # pronoun); keep the highest-scoring entry per (bare, pos).
    best = {}
    for i, s in scores.items():
        key = (lemmas[i]["bare"], lemmas[i]["pos"])
        if key not in best or s > scores[best[key]]:
            best[key] = i
    ranked = sorted(best.values(), key=lambda i: -scores[i])[: args.top]

    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8", newline="") as f:
        w = csv.writer(f, delimiter="\t", lineterminator="\n")
        w.writerow(["rank", "bare", "accented", "pos", "extra", "en", "score", "forms"])
        for r, i in enumerate(ranked, 1):
            lem = lemmas[i]
            w.writerow([r, lem["bare"], lem["accented"], lem["pos"], lem["extra"],
                        lem["en"], int(scores[i]), ";".join(lem["forms"])])
    print(f"wrote {OUT} ({len(ranked)} lemmas)", file=sys.stderr)


if __name__ == "__main__":
    main()
