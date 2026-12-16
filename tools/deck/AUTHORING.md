# Authoring Russian Tutor cards

Cards are authored in TSV (tab-separated, UTF-8, **no tabs inside fields**).
`data/ru_core_content.tsv` holds ranks 1–50, `data/content/part_NN.tsv` the rest.
`tools/deck/build_deck.py` merges them with the frequency ranking into
`data/ru_core.tsv`, which is compiled into the firmware.

The audience is a **native Polish speaker** learning Russian from zero to
roughly B1. Polish is the only translation language. See ranks 1–50 in
`data/ru_core_content.tsv` for the reference style.

## Columns

| Column | Content |
|---|---|
| `bare` | Copy **exactly** from the input slice (it is the join key). |
| `pos` | Copy **exactly** from the input slice (`noun`/`verb`/`adj`/`other`). |
| `headword` | Usually **empty** (the dictionary form with stress is used). Fill only when a better learner headword exists, with an apostrophe after the stressed vowel: e.g. `до'лжен` for `должный`, `рад` for `рад`, a plural-only noun `де'ньги`. |
| `pos_pl` | Polish part of speech. **Leave empty for nouns and verbs** (filled from gender/aspect automatically) unless the input is wrong. Otherwise one of: `przym.` `przysł.` `zaim.` `przyim.` `spój.` `part.` `wykrz.` `liczeb.` `przym. krótki` `czas. ndk.` `czas. dk.` `rz. m` `rz. ż` `rz. n` `rz. lm`. |
| `pl` | Polish gloss: 1–3 senses, most common first, `;` between senses, ≤ 24 characters if at all possible (hard limit 32). |
| `ru` | Russian example sentence: natural, everyday, A1–B1, **2–7 words, ≤ 40 characters**, containing a form of the word (prefer the headword form). No stress marks needed – they are added automatically – **except** where `build_deck.py` reports ambiguity: then add an apostrophe after the stressed vowel (`до'ма`, `ру'ки`, `сто'ит`). |
| `pl_ex` | Natural Polish translation of `ru` (not word-for-word), ≤ 45 characters. |
| `note` | Optional, ≤ 60 characters, only if genuinely useful to a Pole: key irregular forms (`иду́, идёшь, иду́т`), aspect partner (`dk. сде'лать` / `ndk. де'лать`), government (`+ dopełniacz`), **false friends** (`≠ pol. zapomnieć (zapomnieć = забы'ть)`), misleading spelling/pronunciation (`czyt. [szto]`, `-ого czyt. [-owo]`). Russian words in notes: mark stress with an apostrophe. |

### Skipping artifacts

The ranking is automatic and contains some junk: forms of another lemma,
wrong homonyms (e.g. `уж` "grass snake" from the particle уж), proper names,
interjection noise, vulgarities. For those write a row with `pl` = `SKIP`
and the reason in `note` (other columns may be empty). Do **not** invent a
meaning just to fill the slot. If a word is real but its useful sense is a
different homonym, author the useful sense.

### Characters

Only Cyrillic, Polish letters (ąćęłńóśźż), ASCII punctuation and `„ ” « » – — …`.
No emoji, no other scripts, no `ё` → `е` replacement (write `ё` where it belongs).

### Content guidelines

- Prefer neutral everyday sentences. The corpus is film subtitles, so words
  like убить / полиция rank high; keep them, but with calm, useful examples.
- Show the word in its most useful construction (e.g. `нра́виться`: `Мне нра́вится э́тот фильм.`).
- For verbs, mention the aspect partner in `note` when it is common.
- Highlight Polish–Russian similarities and traps; that's this deck's selling point.

## Validating a part

```bash
python3 tools/deck/build_deck.py --content data/content/part_NN.tsv --out /tmp/part_NN_out.tsv
```

Fix every `MISSING:`/malformed line and every word listed under
`AMBIGUOUS STRESS` (mark it with an apostrophe in `ru`; words tagged
`(unknown)` are not in the dictionary and need a manual mark too), then
re-run until the output only lists intentional `SKIPPED:` rows.

## German and Italian decks

Same TSV format, files in `data/content_de/part_NN.tsv` / `data/content_it/part_NN.tsv`,
validated with `build_deck.py --lang de|it --content … --out …`. The learner
already knows these languages fairly well. So:

- **No stress marks, no pronunciation notes.** Apostrophes are literal
  (`l'amico`, `dell'acqua`); they are never turned into stress marks.
- `pos` is always `x` (copy it). **Always fill `pos_pl`** (same labels as above).
- **Nouns:** headword with the article: `der Tisch`, `die Frau`, `das Haus`;
  `il tavolo`, `la casa`, `l'amico (m)`, `lo zaino`. German plural in `note`
  (`Pl. die Tische`), Italian irregular plural only if irregular (`pl. le uova`).
- **Verbs:** infinitive. `note` only for genuinely useful irregularities
  (German: separable prefix, Perfekt with *sein*, strong forms like
  `ging – gegangen`; Italian: *essere* in passato prossimo, irregular
  participle `fatto`).
- **Adjectives/adverbs:** base form.
- `note` is optional and short. Prefer **false friends with Polish**
  (`≠ pol. …`), otherwise leave it empty.
- The input is a lemmatised subtitle frequency list, noisier than the Russian
  one. **SKIP**: inflected/participle forms whose lemma is a separate row
  (`gesagt`, `passiert`, `musst`, `fatto`, `stato`), article+preposition
  contractions (`zum`, `im`, `del`, `nella`) – mention them in the
  preposition's note instead – misspellings without accents
  (`perche`, `piu`, `cosi`, `gia`; the accented row exists), English words,
  names, pure interjections, vulgarities, and fragments (`s`, `jed`).
- If the automatic lemma is wrong but the underlying common word is useful
  and has no row of its own (e.g. `ancorare` really comes from the adverb
  *ancora*, `sonare` from *sono* → *essere* has its own row), either author
  the real word by setting `headword` (`ancora`) or SKIP it if the real word
  already has a row. Keep `bare`/`pos` unchanged in all cases.
