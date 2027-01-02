#!/usr/bin/env bash
# Reproduces the findings in README.md, with the same numbers.
# Usage: repro.sh PATH_TO_PARALLAX
# Works in a new temporary folder. Needs git and python3, and Pillow for finding 5.
set -u
P=$(realpath "$1"); W=$(mktemp -d); trap 'rm -rf "$W"' EXIT; cd "$W" || exit 1
run() { timeout 20 "$P" "$@" 2>&1 | grep -v '^$' | tail -4 | cut -c1-150; echo "   -> exit ${PIPESTATUS[0]}"; }
new() { rm -rf l r; mkdir l r; echo; echo "## $1"; }
g() { git -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false "$@"; }

new "1 a damaged DBC aborts the folder comparison"
echo a > l/main.c; echo b > r/main.c
printf 'VERSION ""\nBU_: A\n' > l/a.dbc; printf 'VERSION ""\nBU_: A\nVAL_' > r/a.dbc; run l r

new "2 Git revisions hide names with a backslash"
git init -q -b m g; (cd g && echo 1 > 'a\b' && g add -A && g commit -qm 1 && echo 2 > 'a\b' && g commit -qam 2); run g@HEAD~1 g@HEAD

new "3 different JSON numbers are the same data"
echo '{"id":18446744073709551616}' > l/a.json; echo '{"id":18446744073709551617}' > r/a.json; run l r

new "4 paths over 4096 bytes are dropped"
for s in l r; do python3 - $s <<'PY'
import os, sys
side = sys.argv[1]; os.chdir(side)
for _ in range(70): os.mkdir("d" * 60); os.chdir("d" * 60)
open("f", "w").write(side)
PY
done; run l r

new "5 image differences that are not seen"
if python3 -c 'import PIL' 2>/dev/null; then python3 - <<'PY'
from PIL import Image
def frames(side, name, last, **k):
    a = [Image.new("RGB", (8, 8), c) for c in ("red", last)]
    a[0].save(f"{side}/{name}", save_all=True, append_images=a[1:], **k)
for side, last, grey in (("l", "blue", 1000), ("r", "green", 1001)):
    frames(side, "frames.gif", last, duration=50); frames(side, "pages.tif", last)
    frames(side, "frames.png", last); frames(side, "frames.webp", last, lossless=True)
    Image.new("I;16", (8, 8), grey).save(f"{side}/grey16.png")
PY
"$P" l r | grep -v '^$'; echo "   -> exit ${PIPESTATUS[0]}"; else echo "   skipped: needs Pillow"; fi

new "6 lockfile with another hash"
for s in l r; do printf 'golang.org/x/text v0.3.0 h1:%s=\n' $s > $s/go.sum; done; run l r

new "7 minified JSON that is not strict"
for s in l r; do python3 -c "print('{\"$s\":1,\"x\":\"' + 'x' * 9000 + '\",}', end='')" > $s/a.json; done; run l/a.json r/a.json

new "8 /dev/null, as git difftool passes it"; echo a > r/f; run /dev/null r/f

new "9 bare repository through .."
git clone -q --bare g b.git; mkdir sub; (cd sub && run ../b.git@HEAD~1 ../b.git@HEAD)

new "10 nested XML, memory"
for s in l r; do python3 -c "n=10000; print('<a>'*n + '$s' + '</a>'*n, end='')" > $s/a.xml; done
echo "   $(wc -c < l/a.xml) bytes: $("$P" --stats l/a.xml r/a.xml 2>&1 >/dev/null | tail -1)"

new "11 exclude with a trailing slash"
mkdir l/build r/build; echo 1 > l/build/o; echo 2 > r/build/o; run -x build/ l r

new "12 unsafe archive entries are skipped silently"
python3 - <<'PY'
import io, tarfile
for side in "lr":
    with tarfile.open(f"{side}.tar", "w") as t:
        for name, data in (("ok", b"1"), ("../x", side.encode())):
            i = tarfile.TarInfo(name); i.size = len(data); t.addfile(i, io.BytesIO(data))
PY
run l.tar r.tar

new "13 syntax merge: deleted here, renamed and edited there"
z='function z() {\n  q();\n}\n'
printf "function pay() {\n  charge(10);\n  log();\n}\n\n$z" > b.js; printf "$z" > l.js
printf "function payNow() {\n  charge(99);\n  log();\n}\n\n$z" > r.js
run merge --strategy syntax b.js l.js r.js | tail -1; git merge-file -p l.js b.js r.js > /dev/null 2>&1; echo "   git merge-file -> exit $?"

new "14 time for two one-line files"
echo a > l/a.txt; echo b > r/a.txt; "$P" --stats l/a.txt r/a.txt 2>&1 >/dev/null | tail -1

new "16 context of 2^32 lines"; seq 9 > l/f; seq 9 | sed s/5/x/ > r/f; run -U 4294967296 l/f r/f
