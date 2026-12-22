#!/usr/bin/env python3
"""Validate grammar lessons and compile them for the firmware.

Input:  data/grammar_src/<lang>/NN_slug.tsv   (see tools/deck/GRAMMAR.md)
Output: data/grammar_<lang>.tsv               (consumed by crates/handheld-ui/build.rs)

Output rows (tab-separated): `T title level`, `R line` (`R` alone = page
break), `C prompt answer options reason`, `F prompt answer - reason`.
Russian text is stress-marked automatically.
"""

import argparse
import glob
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

FORMS = set()
LANG = ""
ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
ACUTE = "\u0301"
ALLOWED_EXTRA = set("→–—„”«»…·")


def length(s):
    # "→" is drawn as "->" on the device.
    return len(s.replace(ACUTE, "").replace("'", "")) + s.count("→")


def check_chars(s, where, errors):
    for ch in s:
        if ch.isalpha() or ch.isdigit() or ch in " .,!?;:()-'\"/+=*%_" or ch == ACUTE or ch in ALLOWED_EXTRA:
            continue
        errors.append(f"{where}: unexpected character {ch!r}")
        return


import re

WORD = re.compile(r"[^\W\d_]+(?:'[^\W\d_]+)*'?", re.UNICODE)
CACHE = os.path.join(os.path.dirname(os.path.abspath(__file__)), ".cache")


def known_forms(lang):
    """Every word form we accept in options: dictionary forms + frequency lists."""
    forms = set()
    freq = os.path.join(CACHE, f"{lang}_50k.txt")
    if os.path.exists(freq):
        for line in open(freq, encoding="utf-8"):
            w = line.split(" ")[0].strip().lower()
            if w:
                forms.add(w)
    if lang == "ru":
        import rank_lemmas as rl

        for lem in rl.load_lemmas():
            for fm in lem["forms"]:
                forms.add(rl.bare(fm).lower())
    else:
        path = os.path.join(CACHE, f"lemmatization-{lang}.txt")
        for line in open(path, encoding="utf-8-sig"):
            for w in line.strip().split("\t"):
                forms.add(w.lower())
    return forms


def unknown_words(text, forms, allowed=()):
    """Words in `text` that are not real forms (apostrophe elisions like l', dell' allowed).
    Hints in parentheses are skipped; in Russian, Latin-script (Polish) words too."""
    bad = []
    text = re.sub(r"\([^)]*\)", " ", text)
    if LANG == "ru":
        text = text.replace("'", "")  # apostrophe = stress mark
    for w in WORD.findall(text.replace(ACUTE, "")):
        lw = w.lower()
        if lw in allowed or (LANG == "ru" and not re.search("[а-яё]", lw)):
            continue
        if lw in forms or lw.replace("ё", "е") in forms:
            continue
        parts = [p for p in re.split(r"'", lw) if p]
        if all(p in forms or (p + "'") in forms or len(p) <= 1 for p in parts) or lw in forms:
            continue
        bad.append(w)
    return bad


def parse(path, errors):
    """Returns (title, level, rule_lines, items) for one topic file."""
    title = level = None
    # `ok <word>` rows: real forms missing from the dictionaries (verified by hand).
    allowed = {l.split("\t")[1].strip().lower().replace("'", "") if LANG == "ru" else l.split("\t")[1].strip().lower()
               for l in open(path, encoding="utf-8").read().splitlines() if l.startswith("ok\t")}
    rules, items, pages = [], [], 1
    page_lines = 0
    for n, raw in enumerate(open(path, encoding="utf-8").read().splitlines(), 1):
        if not raw.strip():
            continue
        f = raw.split("\t")
        kind, where = f[0], f"{os.path.basename(path)}:{n}"
        for x in f[1:]:
            check_chars(x, where, errors)
        if kind == "choice" and FORMS:
            f2 = f + [""] * (5 - len(f))
            texts = [f2[2]] + [o for o in f2[3].split(";")]
            for t in texts:
                for w in unknown_words(t.replace("___", " "), FORMS, allowed):
                    errors.append(f"{where}: not a real word form: {w!r} (options and sentences must use real words)")
        if kind == "topic":
            if len(f) < 3:
                errors.append(f"{where}: topic needs title and level")
                continue
            title, level = f[1].strip(), f[2].strip()
            if length(title) > 22:
                errors.append(f"{where}: title longer than 22 chars")
            if level not in ("A1", "A2", "B1"):
                errors.append(f"{where}: level must be A1/A2/B1")
        elif kind == "rule":
            line = f[1] if len(f) > 1 else ""
            if length(line) > 27:
                errors.append(f"{where}: rule line longer than 27 chars ({length(line)}): {line}")
            page_lines += 1
            if page_lines > 9:
                errors.append(f"{where}: more than 9 rule lines on a page")
            rules.append(line)
        elif kind == "page":
            pages += 1
            page_lines = 0
            rules.append(None)
        elif kind == "ok":
            pass
        elif kind in ("choice", "flip"):
            f += [""] * (5 - len(f))
            prompt, answer, extra, reason = f[1].strip(), f[2].strip(), f[3].strip(), f[4].strip()
            if length(prompt) > 40:
                errors.append(f"{where}: sentence longer than 40 chars")
            if length(reason) > 60:
                errors.append(f"{where}: reason longer than 60 chars")
            if kind == "choice":
                opts = [o.strip() for o in extra.split(";") if o.strip()]
                if "___" not in prompt:
                    errors.append(f"{where}: choice sentence needs ___")
                if not 1 <= len(opts) <= 3:
                    errors.append(f"{where}: choice needs 1-3 wrong options")
                if answer in opts or len(set(opts)) != len(opts):
                    errors.append(f"{where}: duplicate option")
                for o in [answer] + opts:
                    if length(o) > 12:
                        errors.append(f"{where}: option longer than 12 chars: {o}")
            elif length(answer) > 30:
                errors.append(f"{where}: flip answer longer than 30 chars")
            items.append([kind, prompt, answer, extra, reason])
        else:
            errors.append(f"{where}: unknown row type {kind!r}")
    if title is None:
        errors.append(f"{path}: missing topic row")
    if pages > 3:
        errors.append(f"{path}: more than 3 rule pages")
    if not rules:
        errors.append(f"{path}: no rule lines")
    if not 6 <= len(items) <= 12:
        errors.append(f"{path}: {len(items)} items (want 8-10, allowed 6-12)")
    if sum(i[0] == "choice" for i in items) < 4:
        errors.append(f"{path}: want at least 5 choice items (4 minimum)")
    return title, level, rules, items


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lang", required=True, choices=["ru", "de", "it"])
    ap.add_argument("--check", nargs="*", help="only validate these files")
    args = ap.parse_args()
    files = args.check or sorted(glob.glob(os.path.join(ROOT, "data", "grammar_src", args.lang, "*.tsv")))
    errors, ambiguous = [], set()
    global FORMS, LANG
    LANG = args.lang
    FORMS = known_forms(args.lang)
    stress = lambda s: s  # noqa: E731
    if args.lang == "ru":
        import build_deck as bd

        smap = bd.build_stress_map()
        stress = lambda s: bd.stress_sentence(s, smap, ambiguous) if s else s  # noqa: E731
    out = []
    for path in files:
        title, level, rules, items = parse(path, errors)
        out.append(["T", stress(title or "?"), level or "A1"])
        for line in rules:
            out.append(["R"] if line is None else ["R", stress(line)])
        for kind, prompt, answer, extra, reason in items:
            code = {"choice": "C", "flip": "F"}[kind]
            if kind == "choice":
                extra = ";".join(stress(o.strip()) for o in extra.split(";") if o.strip())
            out.append([code, stress(prompt), stress(answer), extra or "-", stress(reason)])
    for e in errors:
        print("ERROR:", e)
    if ambiguous:
        print("AMBIGUOUS STRESS:", ", ".join(sorted(ambiguous)))
    print(f"{len(files)} topic(s), {sum(r[0] in 'CF' for r in out)} items, {len(errors)} error(s)")
    if not args.check and not errors:
        with open(os.path.join(ROOT, "data", f"grammar_{args.lang}.tsv"), "w", encoding="utf-8") as f:
            for row in out:
                f.write("\t".join(row) + "\n")
    sys.exit(1 if errors else 0)


if __name__ == "__main__":
    main()
