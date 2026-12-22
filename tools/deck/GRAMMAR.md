# Authoring grammar lessons

Grammar lessons live in `data/grammar_src/<lang>/NN_slug.tsv` (one topic per
file, `NN` = order in the course, A1 → B1). `tools/deck/build_grammar.py`
validates them, adds Russian stress marks and writes `data/grammar_<lang>.tsv`,
which is compiled into the firmware.

The learner is a **native Polish speaker**. All explanations are in Polish.
Every lesson starts from what a Pole already knows and focuses on what is
**different** (Russian cases map almost 1:1 to Polish; German/Italian articles
have no Polish counterpart; Italian tenses vs the Polish aspect…).

The screen is 200×200 px: about **27 characters per line** for rule text.
A lesson takes 3–5 minutes.

## File format

TSV, UTF-8, no tabs inside fields, one row per line, first field = row type:

| Row | Fields | Limits |
|---|---|---|
| `topic` | title (Polish), level (`A1`/`A2`/`B1`) | title ≤ 22 chars |
| `rule` | one line of the rule screen | ≤ 27 chars; ≤ 9 `rule` lines per page |
| `page` | (none) — starts a new rule page | 1–3 pages per lesson |
| `choice` | sentence with `___`, correct option, wrong options (`;`-separated, 1–3), reason (Polish) | sentence ≤ 40 chars, each option ≤ 12 chars, reason ≤ 60 chars |
| `judge` | sentence, `ok` or `bad`, the corrected sentence (only for `bad`), reason | sentence ≤ 40 chars, reason ≤ 60 chars |
| `flip` | prompt, answer, (empty), reason (optional) | prompt ≤ 40, answer ≤ 30 chars |
| `ok` | a real word form the dictionaries lack (verified) | — |

- 8–10 items per lesson, at least 5 `choice`, at least 1 `judge`.
- Options must be **unambiguous**: exactly one correct in context.
- **Never invent words.** Every option and every word of a `judge`
  sentence must be a **real, existing form** that is simply wrong in this
  context: another case, person, gender, tense or a similar real word
  (e.g. `книге`/`книгой` instead of `книгу`; `machte`/`machen` instead of
  `gemacht`; `andate`/`vanno` instead of `andiamo`). No
  "learner-error" pseudo-forms like *gesieht*, *vedito*, *городы*. Learning
  should only ever show words that exist. The validator checks every option
  and judge sentence against dictionaries; if it flags a word that really
  exists (rare compound or clitic form), double-check it and declare it with
  an `ok<TAB>word` row in that file. Hints in parentheses are not checked.
- Use only everyday A1–B1 vocabulary, ideally words from the language's deck
  (`data/<lang>_core.tsv`).
- Rule tables: one row per line, columns separated with ` – ` or spaces,
  e.g. `кни́га → кни́гу` or `der → den (Akk.)`.
- Reasons are short and concrete: `w (dokąd?) + biernik`, `sein: ruch z A do B`.
- Russian: no stress marks needed (added automatically); where the build
  reports `AMBIGUOUS STRESS`, add an apostrophe after the stressed vowel
  (`ру'ки`). Use `ё` where it belongs.
- Characters: target-language letters, Polish letters, ASCII punctuation,
  `→ – — „ ” « » …`. No emoji.

## Example (Russian)

```
topic	Biernik (кого? что?)	A1
rule	Jak w polskim: dopełnienie
rule	po czasowniku = biernik.
rule	Rodzaj żeński: -а → -у,
rule	-я → -ю.
rule	кни́га → кни́гу
rule	Męski/nijaki nieżywotny
rule	= mianownik: стол → стол.
page
rule	Żywotne męskie = dopełniacz:
rule	брат → бра́та
choice	Я читаю ___.	книгу	книга;книге;книгой	czytam co? – biernik: -а → -у
judge	Я вижу брат.	bad	Я вижу брата.	osoba (męski żywotny): biernik = dopełniacz
flip	мама → biernik	маму		-а → -у
```

## Validating

```bash
python3 tools/deck/build_grammar.py --lang ru            # all topics
python3 tools/deck/build_grammar.py --lang ru --check data/grammar_src/ru/05_x.tsv
```

Fix every reported error and `AMBIGUOUS STRESS` word, then re-run until clean.
