#!/usr/bin/env python3
"""Builds src/table.bin: how each Chinese character is read, its simplified form, and the
one-byte class the scan looks at first.

    table/make.py <dir with the sources> <text files to count characters in>...

Sources, downloaded by hand:
  Unihan_Readings.txt   https://www.unicode.org/Public/UCD/latest/ucd/Unihan.zip (Unicode-3.0)
  TSCharacters.txt      https://github.com/BYVoid/OpenCC (Apache-2.0)

What both ask to be said is in NOTICE at the root of the repository.
"""
import collections, re, struct, sys, unicodedata
from pathlib import Path

FIRST, LAST = 0x3400, 0x9FFF
src = Path(sys.argv[1])

def plain(p):
    """A reading without its tone: lǜ -> lv"""
    p = unicodedata.normalize("NFD", p.strip().lower()).replace("u\u0308", "v")
    return "".join(c for c in p if "a" <= c <= "z")

# What can be typed as one syllable; the lists also have 瓩 as qianwa and a few hums
SYLLABLE = re.compile(
    "(?:[bpmf]|[dtnlgkhjqxrzcsyw]|[zcs]h)?"
    "(?:a|o|e|ai|ei|ao|ou|an|en|ang|eng|ong|i|ia|ie|iao|iu|ian|in|iang|ing|iong"
    "|u|ua|uo|uai|ui|uan|un|uang|ue|v|ve|er)")

columns = collections.defaultdict(dict)
for line in (src / "Unihan_Readings.txt").read_text("utf-8").splitlines():
    if line.startswith("U+"):
        c, column, value = line.split("\t")
        if column in ("kMandarin", "kXHC1983", "kTGHZ2013", "kHanyuPinyin"):
            # A dictionary's readings come behind its page: 0117.100:chán,chàn 0207.100:dān
            parts = [r for v in value.split() for r in v.split(":")[-1].split(",")]
            columns[column][int(c[2:], 16)] = [r for r in dict.fromkeys(map(plain, parts)) if SYLLABLE.fullmatch(r)]
mandarin, modern, standard, wide = (columns[c] for c in ("kMandarin", "kXHC1983", "kTGHZ2013", "kHanyuPinyin"))
simple = {}
for line in (src / "TSCharacters.txt").read_text("utf-8").splitlines():
    if line and not line.startswith("#"):
        a, b = line.split("\t")
        b = b.split(" ")[0]
        if len(a) == 1 and FIRST <= ord(a) <= LAST and FIRST <= ord(b) <= LAST:
            simple[ord(a)] = ord(b)

readings = {}
for c in range(FIRST, LAST + 1):
    # The commonest reading first; the wide list has centuries of them, so only where the others have none.
    r = list(dict.fromkeys(mandarin.get(c, []) + modern.get(c, []) + standard.get(c, []))) or wide.get(c, [])[:1]
    if r:
        readings[c] = r
for a, b in simple.items():  # 乾 is written 干 from here on, and still read qian
    if r := list(dict.fromkeys(readings.get(b, []) + readings.get(a, []))):
        readings[b] = r
# 吕 is lü, typed lv; some type lu
for c, r in readings.items():
    readings[c] = list(dict.fromkeys(r + [x.replace("v", "u") for x in r if "v" in x and x not in ("lve", "nve")]))

freq = collections.Counter()
for f in sys.argv[2:]:
    freq.update(ord(ch) for ch in Path(f).read_text("utf-8", "ignore"))
for a, b in simple.items():
    freq[b] += freq.pop(a, 0)
canon = [c for c in readings if simple.get(c, c) == c]

syllables = sorted({s for r in readings.values() for s in r})
sid = {s: i for i, s in enumerate(syllables)}
sets = sorted({tuple(sid[s] for s in r) for r in readings.values()})
setid = {s: i for i, s in enumerate(sets)}

# Classes: 0 end, 1 break, 2..37 a-z0-9, 38..47 other scripts, 48..255 characters
FIRST_CLASS, OWN, POOL = 48, 56, 12
klass = {}
many = sorted((c for c in canon if len(readings[c]) > 1), key=lambda c: -freq[c])
for i, c in enumerate(many[:OWN]):
    klass[c] = FIRST_CLASS + i
load_ = [0] * POOL
for c in many[OWN:]:  # the rest of those with several readings share a few
    i = load_.index(min(load_)); load_[i] += freq[c] + 1
    klass[c] = FIRST_CLASS + OWN + i
weight = collections.Counter()
for c in canon:
    if len(readings[c]) == 1:
        weight[readings[c][0]] += freq[c] + 1
left, group = 256 - FIRST_CLASS - OWN - POOL, [[s] for s in sorted(weight)]
while len(group) > left:  # merge the lightest neighbours that start alike
    i = min((i for i in range(len(group) - 1) if group[i][0][0] == group[i + 1][0][0]),
            key=lambda i: sum(weight[s] for s in group[i] + group[i + 1]))
    group[i:i + 2] = [group[i] + group[i + 1]]
of = {s: FIRST_CLASS + OWN + POOL + i for i, g in enumerate(group) for s in g}
for c in canon:
    klass.setdefault(c, of.get(readings[c][0]))

out = bytearray()
names = "".join(s.ljust(6) for s in syllables).encode()
out += struct.pack("<HHHH", FIRST, LAST, len(syllables), len(sets)) + names
for s in sets:
    assert len(s) <= 7, s
    out += struct.pack("<B7H", len(s), *(s + (0,) * (7 - len(s))))
for c in range(FIRST, LAST + 1):
    b = simple.get(c, c)
    out += struct.pack("<HHB", b, setid[tuple(sid[s] for s in readings[c])] if c in readings else 0xFFFF, klass.get(b, 47))
Path(__file__).with_name("..").joinpath("src/table.bin").resolve().write_bytes(out)
total = sum(freq[c] for c in canon) or 1
print(f"{len(out)} bytes, {len(syllables)} syllables, {len(sets)} sets, {len(many)} characters read more than one way "
      f"({sum(freq[c] for c in many) / total:.0%} of the text)")
print("own class:", "".join(map(chr, many[:OWN])))
for ch in "灰度重庆行长会还单": print(ch, readings[ord(ch)], klass[ord(ch)], end="  ")
