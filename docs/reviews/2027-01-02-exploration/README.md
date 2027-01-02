# Exploratory testing of 0.0.24, 2 January 2027

About 26 minutes with the v0.0.24 Linux release binary (commit `638b5fa`): random and damaged input, checked against other programs (`git`, `patch`, `diff`, Python and JavaScript parsers). Nothing is fixed here.

[repro.sh](repro.sh) shows the findings with the same numbers, except 15: `bash repro.sh path/to/parallax`.

## Wrong results and crashes

1. **One damaged `.dbc` file aborts a folder comparison.** Exit 101, and no result for any other file. A file ending in `VAL_` is enough (`values` in `convert/dbc.rs`, line 607); signals cut off after `@` panic near line 836. Cutting `powertrain-v1.dbc` at each of its 2,804 positions crashed 36 times.
2. **Git revisions hide files with `\` in their name.** `GitTreeFs::list` (`vfs/git.rs`, line 481) skips them without an error. A changed file is missing from the comparison and the exit status is 0, so a pull request can contain a change that the comparison does not show. On disk the same file is listed; archives read the `\` as a folder separator.
3. **Different JSON numbers are "same data" in a folder comparison.** Integers beyond 64 bits and decimals beyond double precision are compared after rounding (`convert/mod.rs`, line 1138), although the comment there says that numbers keep their spelling. Comparing the two files directly shows the difference.
4. **Paths over about 4,096 bytes are dropped without an error.** Two trees that differ only there give "0 files compared" and exit 0.
5. **Some image differences are not seen.** Later frames of GIF, WebP and APNG, later pages of TIFF and the low byte of 16-bit pixels are not compared: the files are ≈ similar, and a direct comparison says "identical pixels".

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

## What held up

- Line merges gave the same output as `git merge-file` in about 34,000 random cases, with both conflict styles that show the base.
- About 14,900 random sequences of copies and deletions in zip, tar and tar.gz left the expected contents, permissions and times, read back with Python.
- About 125,000 damaged files in folder comparisons caused no crash besides finding 1.
- `.gitignore` rules agreed with Git apart from unusual patterns such as `{a,b}` and `a\/`.
- Rust tests pass. Front-end tests pass with an English locale.
- Random keys and clicks in the web view, against the e2e stand-in backend, caused no page errors.

## Not tested

The desktop apps in a real window, Windows, live pull requests, remote repositories, and random writes to 7z.
