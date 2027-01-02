# Exploratory testing of 0.0.24, 2 January 2027

About 26 minutes with the v0.0.24 Linux release binary (commit `638b5fa`): random and damaged input, checked against other programs (`git`, `patch`, `diff`, Python and JavaScript parsers). The findings describe that version; [what was changed](#fixed) is at the end.

[repro.sh](repro.sh) shows the findings with the same numbers, except 15, 17 and 18: `bash repro.sh path/to/parallax`. With a build that has the fixes, it shows the new results.

## Wrong results and crashes

1. **One damaged `.dbc` file aborts a folder comparison.** Exit 101, and no result for any other file. A file ending in `VAL_` is enough (`values` in `convert/dbc.rs`, line 607); signals cut off after `@` panic near line 836. Cutting `powertrain-v1.dbc` at each of its 2,804 positions crashed 36 times.
2. **Git revisions hide files with `\` in their name.** `GitTreeFs::list` (`vfs/git.rs`, line 481) skips them without an error. A changed file is missing from the comparison and the exit status is 0, so a pull request can contain a change that the comparison does not show. On disk the same file is listed; archives read the `\` as a folder separator.
3. **Different JSON numbers are "same data" in a folder comparison.** Integers beyond 64 bits and decimals beyond double precision are compared after rounding (`convert/mod.rs`, line 1138), although the comment there says that numbers keep their spelling. Comparing the two files directly shows the difference.
4. **Paths over about 4,096 bytes are dropped without an error.** Two trees that differ only there give "0 files compared" and exit 0.
5. **Some image differences are not seen.** Later frames of GIF, WebP and APNG, later pages of TIFF and the low byte of 16-bit pixels are not compared: the files are ≈ similar, and a direct comparison says "identical pixels".

17. **Some damaged `.xls` files end the process.** Found while checking the fixes, and in 0.0.24 too. calamine allocates a sheet by its declared size or the positions of its cells without checking them (137 GB for one changed byte), and follows a sector table that loops until the memory is full. A failed allocation cannot be caught. Not in the script.

18. **A damaged `.class` file can ask for 8 GB or more.** Found while checking the fixes, and in 0.0.24 too. cafebabe reserves memory for as many entries as a switch statement says it has. Where the system does not grant that much at once, the process ends; otherwise the file is only reported as unreadable. Not in the script.

## To decide

6. **Lockfiles whose hashes differ are ≈ similar.** The README documents that packages and versions decide. The message "only order or formatting differ" is not true then, though, and another hash for the same version is what a replaced package looks like. Suggestion: report it as different. Seen with `package-lock.json`, `Cargo.lock` and `go.sum`.

## Smaller findings

7. **Minified JSON that is not strict has no diff in the CLI.** With a trailing comma, comments, several documents or a cut end it exits with 2. `file_view.rs` falls back to text for the apps; the CLI does not.
8. **`git difftool` without `--dir-diff` fails for added and deleted files**, because Git passes `/dev/null` and it is refused. Tested with the CLI.
9. **Bare repositories do not open through a relative path with `..`**: `"../.git/objects" wasn't a directory`.
10. **Deeply nested XML needs memory that grows with the square of its depth.** 70 KB took 1.3 GB; 140 KB failed with a 5 GB limit. Seen when comparing two files directly.
11. **`-x build/` excludes nothing**, and there is no warning. `-x build` works.
12. **Archive entries with unsafe paths (`../x`) and device files in tars are skipped silently.** Archives that differ only there compare as the same.
13. **The built-in syntax merge can drop a deletion.** One side deletes a function, the other renames and edits it: the result is clean and keeps the function. Git reports a conflict. Plain deletion against an edit is a conflict, as it should be.
14. **Two one-line text files take about 240 ms.** `is_xml_name` appears to load all syntax definitions for the decision; files that are recognised earlier, such as `.rs`, take 2 ms.
15. **Three front-end tests fail on a German system**: one unit test and two e2e tests expect `20,000` or `30,000`, and `toLocaleString()` gives `20.000`. They pass with `LC_ALL=en_US.UTF-8`.
16. **`-U 4294967296` shows no context**, as the number is cut to 32 bits. Separately, rewriting a tar drops the extended attributes of entries that did not change (not in the script).

## What held up in 0.0.24

- Line merges gave the same output as `git merge-file` in about 34,000 random cases, with both conflict styles that show the base.
- About 14,900 random sequences of copies and deletions in zip, tar and tar.gz left the expected contents, permissions and times, read back with Python.
- About 125,000 damaged files in folder comparisons caused no crash besides finding 1 (finding 17 needed more).
- `.gitignore` rules agreed with Git apart from unusual patterns such as `{a,b}` and `a\/`.
- Rust tests pass. Front-end tests pass with an English locale.
- Random keys and clicks in the web view, against the e2e stand-in backend, caused no page errors.

## Fixed

All but 13 and 18, with tests:

- **1** The DBC reader takes files cut anywhere. Any other reader that panics on a file now makes only that file different.
- **2** Such names are listed and compared. Names that cannot be part of a path (`..`, and `\` on Windows) make their folder an error.
- **3** Numbers are compared with every digit, also in the pretty-printed view, which rounded them too. Files where an object has a key twice are not "same data" as others.
- **4** An entry that cannot be looked at makes its folder an error (exit 2).
- **5** All frames, their timing and repetition, all pages, all sizes of icons and all bits are compared, also between files of different formats.
- **6** The hash is part of a package: another one makes the file different, and the *Dependencies* view shows it on the package's line.
- **7** The CLI falls back to the text or bytes, with a note on stderr.
- **8** The null device is an empty file with the other side's name.
- **9** Such paths are resolved before the repository is opened.
- **10** Indentation stops growing at 64 levels.
- **11** `build/` and `./build` mean `build`; `/build` is the one at the top.
- **12** These entries are listed, and an error when compared; they can be deleted, unless another entry is really named like the row. A name with `\` is not copied into an archive, where it would stand for another path. In tars, entries of an unknown type and names that are not valid UTF-8 are errors too.
- **14** XML names are recognised without loading the syntax definitions.
- **15** The tests no longer depend on the system's language.
- **16** A large context shows the whole file, and a rewritten tar keeps the attributes, also those for all entries (`git archive` writes the commit there), names as they are written, sizes that are in a record only (such entries were damaged before), and the data of hard links.

- **17** The container and the sizes are checked before calamine reads the file. About 385,000 damaged `.xls`, `.doc`, `.ppt` and `.dbc` files then caused no crash. A review found one more way past the check, a row of cells that is longer than a sheet; that is closed as well.

**13 is open**: the decision is made inside the merge engine (weave), and the apps only offer its result. Use `--strategy line` where that matters.

**18 is open**: it is best fixed in cafebabe, where limiting the reservation to the length of the code is a small change. Checking it beforehand would need a second reader for bytecode.

## Not tested

The desktop apps in a real window, Windows, live pull requests, remote repositories, and random writes to 7z.
