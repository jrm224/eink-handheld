#!/usr/bin/env python3
"""Rank German / Italian lemmas by corpus frequency.

Sources (in tools/deck/.cache, fetched by --fetch):
  * FrequencyWords {lang}_50k (MIT, OpenSubtitles 2018 word-form counts).
  * lemmatization-lists (M. Měchura, ODbL): form -> lemma tables.
    https://github.com/michmech/lemmatization-lists

A lemma's score is the sum of the counts of its forms. A form that is itself
a lemma counts only for that lemma; other ambiguous forms split their count.
Forms missing from the table count as their own lemma (function words).

Output: data/{lang}_lemmas_ranked.tsv
  rank, bare (lowercase key), accented (= lemma as written), pos (= "x"),
  extra, en, score, forms (top forms by count, ;-separated)
The column layout matches data/ru_lemmas_ranked.tsv so build_deck.py works
for every language.
"""

import argparse
import csv
import os
import sys
import urllib.request
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
CACHE = os.path.join(HERE, ".cache")
RAW = "https://raw.githubusercontent.com"


def fetch(lang):
    os.makedirs(CACHE, exist_ok=True)
    for name, url in [
        (f"{lang}_50k.txt", f"{RAW}/hermitdave/FrequencyWords/master/content/2018/{lang}/{lang}_50k.txt"),
        (f"lemmatization-{lang}.txt", f"{RAW}/michmech/lemmatization-lists/master/lemmatization-{lang}.txt"),
    ]:
        dst = os.path.join(CACHE, name)
        if not os.path.exists(dst):
            print(f"fetching {url}", file=sys.stderr)
            urllib.request.urlretrieve(url, dst)


def load_overrides(lang):
    res = {"drop": set(), "merge": {}}
    path = os.path.join(ROOT, "data", f"{lang}_lemma_overrides.tsv")
    if os.path.exists(path):
        for line in open(path, encoding="utf-8"):
            line = line.split("#", 1)[0].strip()
            if not line:
                continue
            p = line.split("\t")
            if p[0] == "drop":
                res["drop"].add(p[1])
            elif p[0] == "merge":
                res["merge"][p[1]] = p[2]
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("lang", choices=["de", "it"])
    ap.add_argument("--fetch", action="store_true")
    ap.add_argument("--top", type=int, default=1500)
    args = ap.parse_args()
    if args.fetch:
        fetch(args.lang)

    form2lemmas = defaultdict(set)
    display = {}  # lowercase lemma -> preferred spelling (e.g. "Haus")
    with open(os.path.join(CACHE, f"lemmatization-{args.lang}.txt"), encoding="utf-8-sig") as f:
        for line in f:
            parts = line.rstrip("\n\r").split("\t")
            if len(parts) != 2:
                continue
            lemma, form = parts[0].strip(), parts[1].strip()
            if not lemma or " " in lemma:
                continue
            key = lemma.lower()
            display.setdefault(key, lemma)
            form2lemmas[form.lower()].add(key)
            form2lemmas[key].add(key)

    scores = defaultdict(float)
    forms_of = defaultdict(list)
    with open(os.path.join(CACHE, f"{args.lang}_50k.txt"), encoding="utf-8") as f:
        for line in f:
            p = line.split()
            if len(p) != 2:
                continue
            form, c = p[0].lower(), int(p[1])
            if not form.isalpha():
                continue
            lemmas = form2lemmas.get(form) or {form}
            targets = [form] if form in lemmas else sorted(lemmas)
            for lem in targets:
                scores[lem] += c / len(targets)
                forms_of[lem].append((c, form))
            display.setdefault(form, form)

    ov = load_overrides(args.lang)
    for src, dst in ov["merge"].items():
        if src in scores:
            scores[dst] += scores.pop(src)
    for d in ov["drop"]:
        scores.pop(d, None)

    ranked = sorted(scores, key=lambda k: -scores[k])[: args.top]
    out = os.path.join(ROOT, "data", f"{args.lang}_lemmas_ranked.tsv")
    with open(out, "w", encoding="utf-8", newline="") as f:
        w = csv.writer(f, delimiter="\t", lineterminator="\n")
        w.writerow(["rank", "bare", "accented", "pos", "extra", "en", "score", "forms"])
        for r, k in enumerate(ranked, 1):
            top = ";".join(fm for _, fm in sorted(forms_of[k], reverse=True)[:6])
            w.writerow([r, k, display.get(k, k), "x", "", "", int(scores[k]), top])
    print(f"wrote {out} ({len(ranked)} lemmas)", file=sys.stderr)


if __name__ == "__main__":
    main()
