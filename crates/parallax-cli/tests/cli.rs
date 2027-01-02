#![allow(clippy::disallowed_methods)] // starts programs directly, outside the app
use std::fs;
use std::process::Command;

fn parallax(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_parallax")).args(args).arg("--color=never").output().unwrap();
    (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn folders_and_files() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    fs::write(a.path().join("x.txt"), "one\ntwo\nthree\n").unwrap();
    fs::write(b.path().join("x.txt"), "one\n2\nthree\n").unwrap();
    fs::write(b.path().join("new.txt"), "n").unwrap();
    let (code, out) = parallax(&[a.path().to_str().unwrap(), b.path().to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(out.contains("≠ x.txt"), "{out}");
    assert!(out.contains("→ new.txt"), "{out}");

    let (code, out) = parallax(&[a.path().join("x.txt").to_str().unwrap(), b.path().join("x.txt").to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(out.contains("@@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n"), "{out}");

    let (code, _) = parallax(&[a.path().to_str().unwrap(), a.path().to_str().unwrap()]);
    assert_eq!(code, 0);

    let (code, _) = parallax(&["/definitely/missing", a.path().to_str().unwrap()]);
    assert_eq!(code, 2);
}

#[test]
fn hunk_headers_follow_unified_diff() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    fs::write(&a, "1\n2\n3\n").unwrap();
    fs::write(&b, "1\n2\n3\n4\n").unwrap();
    let (_, out) = parallax(&[a.to_str().unwrap(), b.to_str().unwrap(), "-U", "0"]);
    assert!(out.contains("@@ -3,0 +4,1 @@\n+4\n"), "{out}");
    let (_, out) = parallax(&[b.to_str().unwrap(), a.to_str().unwrap(), "-U", "0"]);
    assert!(out.contains("@@ -4,1 +3,0 @@\n-4\n"), "{out}");
}

#[test]
fn unified_diff_preserves_unterminated_lines() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    for (before, after) in [("x\n", "x"), ("x", "x\n"), ("x", "x\ny\n"), ("x\ny\n", "x"), ("first\nend", "second\nend")]
    {
        fs::write(&a, before).unwrap();
        fs::write(&b, after).unwrap();
        let (code, diff) = parallax(&[a.to_str().unwrap(), b.to_str().unwrap()]);
        assert_eq!(code, 1, "{diff}");
        assert_eq!(diff.matches("\\ No newline at end of file").count(), 1, "{diff}");
        let (_, hunk) = diff.split_once("\n@@").unwrap();
        fs::write(dir.path().join("file.txt"), before).unwrap();
        fs::write(dir.path().join("result.patch"), format!("--- a/file.txt\n+++ b/file.txt\n@@{hunk}")).unwrap();
        // Compare the patch's bytes independently of Git for Windows' CRLF conversion.
        let result = Command::new("git")
            .args(["-c", "core.autocrlf=false", "-c", "core.eol=lf", "apply", "--no-index", "result.patch"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(result.status.success(), "{}\n{diff}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(fs::read(dir.path().join("file.txt")).unwrap(), after.as_bytes());
    }
}

#[cfg(unix)]
#[test]
fn direct_compare_distinguishes_symlinks_from_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    let (link, regular) = (dir.path().join("link"), dir.path().join("regular"));
    fs::write(dir.path().join("target"), "contents").unwrap();
    fs::write(&regular, "target").unwrap();
    std::os::unix::fs::symlink("target", &link).unwrap();
    let paths = [link.to_str().unwrap(), regular.to_str().unwrap()];
    let (code, output) = parallax(&paths);
    assert_eq!(code, 1, "{output}");
    assert!(output.contains("File types differ"), "{output}");
    let (code, output) = parallax(&[paths[0], paths[1], "--json"]);
    assert_eq!(code, 1, "{output}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&output).unwrap(),
        serde_json::json!({"identical": false, "kind": "type", "leftKind": "symlink", "rightKind": "file"})
    );
}

#[test]
fn dcm_odx_and_pdx_content_comparisons() {
    let fixture = |name: &str| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../parallax-core/tests/fixtures/automotive").join(name)
    };
    for (ext, formatted_suffix, expected) in [
        ("dcm", "reformatted", "Value: 850"),
        ("odx-d", "reformatted", "BIT-LENGTH"),
        ("pdx", "repacked", "diagnostics/engine.odx-d"),
    ] {
        let (left, same, changed) = (
            fixture(&format!("engine-v1.{ext}")),
            fixture(&format!("engine-v1-{formatted_suffix}.{ext}")),
            fixture(&format!("engine-v2.{ext}")),
        );
        let (code, out) = parallax(&[left.to_str().unwrap(), same.to_str().unwrap()]);
        assert_eq!(code, 0, "{ext}: {out}");
        let (code, out) = parallax(&[left.to_str().unwrap(), changed.to_str().unwrap()]);
        assert_eq!(code, 1, "{ext}: {out}");
        assert!(out.contains(expected), "{ext}: {out}");
        if ext != "pdx" {
            assert_eq!(parallax(&[left.to_str().unwrap(), same.to_str().unwrap(), "--raw"]).0, 1);
        }
    }
}

#[test]
fn score_configurations_definitions_and_flatbuffers() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../parallax-core/tests/fixtures/score");
    for prefix in ["communication", "launch", "logging", "parameters"] {
        let a = dir.join(format!("{prefix}-v1.json"));
        let b = dir.join(format!("{prefix}-reordered.json"));
        let c = dir.join(format!("{prefix}-v2.json"));
        assert_eq!(parallax(&[a.to_str().unwrap(), b.to_str().unwrap()]).0, 0, "{prefix}");
        assert_eq!(parallax(&[a.to_str().unwrap(), c.to_str().unwrap()]).0, 1, "{prefix}");
        assert_eq!(parallax(&[a.to_str().unwrap(), b.to_str().unwrap(), "--raw"]).0, 1, "{prefix}");
    }
    for ext in ["proto", "fidl", "fdepl", "rsl"] {
        let a = dir.join(format!("definitions-v1.{ext}"));
        let b = dir.join(format!("definitions-formatted.{ext}"));
        let c = dir.join(format!("definitions-v2.{ext}"));
        assert_eq!(parallax(&[a.to_str().unwrap(), b.to_str().unwrap()]).0, 0, "{ext}");
        assert_eq!(parallax(&[a.to_str().unwrap(), c.to_str().unwrap()]).0, 1, "{ext}");
    }
    let schema = dir.join("config.bfbs");
    let a = dir.join("data-v1.bin");
    for (name, expected) in
        [("data-repacked.bin", 0), ("data-size-prefixed.bin", 0), ("data-v2.bin", 1), ("data-unknown.bin", 2)]
    {
        let b = dir.join(name);
        let (code, text) = parallax(&[a.to_str().unwrap(), b.to_str().unwrap(), "--schema", schema.to_str().unwrap()]);
        assert_eq!(code, expected, "{name}: {text}");
    }
    assert_eq!(parallax(&[a.to_str().unwrap(), dir.join("data-repacked.bin").to_str().unwrap(), "--raw"]).0, 1);
}

/// Entries that could not be read make the exit status 2, also with --json, after
/// the result is printed.
#[test]
fn unreadable_entries_exit_with_2() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    fs::write(a.path().join("broken.zip"), "not a zip").unwrap();
    fs::write(b.path().join("broken.zip"), "not a zip either").unwrap();
    let (code, out) = parallax(&[a.path().to_str().unwrap(), b.path().to_str().unwrap()]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("1 errors"), "{out}");
    let (code, out) = parallax(&[a.path().to_str().unwrap(), b.path().to_str().unwrap(), "--json"]);
    assert_eq!(code, 2);
    assert!(out.contains("\"errors\":1"), "{out}");
}

#[test]
fn include_patterns() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    for (dir, text) in [(&a, "1"), (&b, "2")] {
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/Main.java"), "same").unwrap();
        fs::write(dir.path().join("src/notes.txt"), text).unwrap();
    }
    let (left, right) = (a.path().to_str().unwrap(), b.path().to_str().unwrap());
    assert_eq!(parallax(&[left, right]).0, 1);
    let (code, out) = parallax(&[left, right, "--include", "*.java"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("1 files compared"), "{out}");
}

fn merge(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_parallax")).arg("merge").args(args).output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code().unwrap(), text(&out.stdout), text(&out.stderr))
}

#[test]
fn three_way_merge() {
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    fs::write(p("base"), "a\nb\nc\nd\ne\n").unwrap();
    fs::write(p("local"), "a\nB\nc\nd\ne\n").unwrap();
    fs::write(p("remote"), "a\nb\nc\nd\nE\n").unwrap();
    let (code, out, _) = merge(&[&p("base"), &p("local"), &p("remote")]);
    assert_eq!((code, out.as_str()), (0, "a\nB\nc\nd\nE\n"));

    fs::write(p("remote"), "a\nX\nc\nd\ne\n").unwrap();
    let (code, _, err) = merge(&[
        &p("base"),
        &p("local"),
        &p("remote"),
        "-o",
        &p("out"),
        "-L",
        "mine",
        "-L",
        "old",
        "-L",
        "theirs",
        "--style",
        "diff3",
    ]);
    assert_eq!(code, 1);
    assert!(err.contains("1 conflict left"), "{err}");
    assert_eq!(
        fs::read_to_string(p("out")).unwrap(),
        "a\n<<<<<<< mine\nB\n||||||| old\nb\n=======\nX\n>>>>>>> theirs\nc\nd\ne\n"
    );

    fs::write(p("bin"), b"\0\x01").unwrap();
    assert_eq!(merge(&[&p("base"), &p("bin"), &p("remote")]).0, 2);
}

/// `--strategy mergiraf` takes mergiraf's result; a stand-in mergiraf here writes
/// the remote side with a marker line, so its output is recognisable.
#[cfg(unix)]
#[test]
fn syntax_strategy_uses_mergiraf() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    fs::write(
        p("mergiraf"),
        "#!/bin/sh\n[ \"$1\" = --version ] && { echo 'mergiraf 9.9.9'; exit 0; }\n\
         remote=$4; shift 4\nwhile [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n\
         { echo solved; cat \"$remote\"; } > \"$out\"\n",
    )
    .unwrap();
    fs::set_permissions(p("mergiraf"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(p("base.rs"), "a\n").unwrap();
    fs::write(p("local.rs"), "b\n").unwrap();
    fs::write(p("remote.rs"), "c\n").unwrap();
    let files = [p("base.rs"), p("local.rs"), p("remote.rs")];
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    assert_eq!(merge(&files).0, 1, "a conflict for the line merge");
    let (code, out, _) = merge(&[&files[..], &["--strategy", "mergiraf", "--mergiraf", &p("mergiraf")]].concat());
    assert_eq!((code, out.as_str()), (0, "solved\nc\n"));
    let (code, _, err) = merge(&[&files[..], &["--strategy", "mergiraf", "--mergiraf", &p("missing")]].concat());
    assert_eq!(code, 2);
    assert!(err.contains("cargo install mergiraf"), "{err}");
}

/// `--strategy syntax` merges struct fields both sides added with the built-in engine.
#[test]
fn syntax_strategy_is_built_in() {
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    fs::write(p("base.rs"), "struct C {\n    a: u8,\n}\n").unwrap();
    fs::write(p("local.rs"), "struct C {\n    a: u8,\n    b: u8,\n}\n").unwrap();
    fs::write(p("remote.rs"), "struct C {\n    a: u8,\n    c: u8,\n}\n").unwrap();
    let files = [p("base.rs"), p("local.rs"), p("remote.rs")];
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    assert_eq!(merge(&files).0, 1);
    let (code, out, _) = merge(&[&files[..], &["--strategy", "syntax"]].concat());
    assert_eq!((code, out.as_str()), (0, "struct C {\n    a: u8,\n    b: u8,\n    c: u8,\n}\n"));
}

/// Errors name the cause once, and a revision that names nothing is said plainly.
#[test]
fn errors_are_plain() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let out = Command::new(env!("CARGO_BIN_EXE_parallax")).arg(&missing).arg(dir.path()).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(err.matches("os error").count(), 1, "{err}");

    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git").current_dir(&repo).args(args).status().map(|s| s.success()).unwrap_or(false);
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q"]);
    fs::write(repo.join("a.txt"), "a").unwrap();
    git(&["add", "."]);
    git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "a"]);
    let at = |rev: &str| format!("{}@{rev}", repo.display());
    for (rev, why) in [("HEAD~5", "no such ancestor"), ("nosuch", "no branch, tag or commit")] {
        let out = Command::new(env!("CARGO_BIN_EXE_parallax")).arg(at(rev)).arg(at("HEAD")).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(&format!("no revision \"{rev}\"")) && err.contains(why), "{err}");
        assert!(!err.contains("delegate") && !err.contains("input="), "{err}");
    }
}

/// A line break or tab in a name is shown as a symbol, on one line.
#[cfg(unix)]
#[test]
fn control_characters_in_names_are_visible() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::write(a.path().join("new\nline.txt"), "x").unwrap();
    fs::write(b.path().join("tab\there.txt"), "x").unwrap();
    let (_, out) = parallax(&[a.path().to_str().unwrap(), b.path().to_str().unwrap()]);
    assert!(out.contains("← new␊line.txt") && out.contains("→ tab␉here.txt"), "{out}");
}

/// A merge result that cannot be written in full leaves the previous output as it was.
#[cfg(target_os = "linux")]
#[test]
fn failed_merge_write_keeps_previous_output() {
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    let text = "a line of text to merge\n".repeat(64); // 1.5 KB, over the 512-byte limit below
    for n in ["base", "local", "remote"] {
        fs::write(p(n), &text).unwrap();
    }
    fs::write(p("out"), "previous result\n").unwrap();
    // Ignore SIGXFSZ so that writing past the limit fails with EFBIG instead of killing.
    let out = Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 1; exec \"$0\" merge \"$@\""])
        .args([env!("CARGO_BIN_EXE_parallax"), &p("base"), &p("local"), &p("remote"), "-o", &p("out")])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(fs::read_to_string(p("out")).unwrap(), "previous result\n");
    let leftovers: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(leftovers.len(), 4, "no temporary file is left behind: {leftovers:?}");
}

/// Bytes the encoding cannot read survive a merge that leaves them alone, and a
/// merge that would have to decode them is refused instead of changing them.
#[test]
fn merge_keeps_bytes_it_cannot_decode() {
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    let odd: &[u8] = b"\xff\xfeA\x00X"; // UTF-16LE: BOM, "A", half a code unit
    for n in ["base", "local", "remote"] {
        fs::write(p(n), odd).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_parallax"))
        .args(["merge", &p("base"), &p("local"), &p("remote")])
        .output()
        .unwrap();
    assert_eq!((out.status.code(), out.stdout.as_slice()), (Some(0), odd));

    let remote: Vec<u8> = "\u{feff}B\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
    fs::write(p("remote"), remote).unwrap();
    fs::write(p("base"), b"\xff\xfeC\x00").unwrap();
    let (code, _, err) = merge(&[&p("base"), &p("local"), &p("remote")]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("the local version has bytes its encoding cannot read"), "{err}");
}

fn json_of(out: &str) -> serde_json::Value {
    serde_json::from_str(out).unwrap_or_else(|e| panic!("not JSON ({e}): {out:?}"))
}

/// `--strict-eol` counts for two files as it does for two folders, in JSON too.
#[test]
fn direct_compare_honours_strict_eol() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    fs::write(&a, "x\n").unwrap();
    fs::write(&b, "x\r\n").unwrap();
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
    assert_eq!(parallax(&[a, b]).0, 0);
    let (code, out) = parallax(&[a, b, "--strict-eol"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("only in line endings"), "{out}");
    let (code, out) = parallax(&[a, b, "--strict-eol", "--json"]);
    assert_eq!((code, &json_of(&out)["identical"]), (1, &serde_json::Value::Bool(false)));
    assert_eq!(json_of(&parallax(&[a, b, "--json"]).1)["identical"], true);
}

/// Every direct comparison prints one JSON document with `--json`.
#[test]
fn direct_compare_json_is_always_json() {
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    fs::write(p("t.txt"), "ab").unwrap();
    fs::write(p("b.bin"), b"\0\x01").unwrap();
    let (code, out) = parallax(&[&p("t.txt"), &p("t.txt"), "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json_of(&out)["identical"], true);
    let (code, out) = parallax(&[&p("t.txt"), &p("b.bin"), "--json"]);
    assert_eq!(code, 1);
    let value = json_of(&out);
    assert_eq!((value["kind"].as_str(), value["identical"].as_bool()), (Some("binary"), Some(false)));
}

/// With `--metadata`, permissions count for files whose content is only similar too.
#[cfg(unix)]
#[test]
fn direct_metadata_compare_covers_similar_files() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    fs::write(&a, "x\n").unwrap();
    fs::write(&b, "x\r\n").unwrap();
    fs::set_permissions(&a, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&b, fs::Permissions::from_mode(0o644)).unwrap();
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
    assert_eq!(parallax(&[a, b]).0, 0);
    let (code, out) = parallax(&[a, b, "--metadata"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("other permissions"), "{out}");
}

#[test]
fn firmware_images_are_compared_by_symbol() {
    let fixture =
        |name: &str| format!("{}/../parallax-core/tests/fixtures/firmware/{name}", env!("CARGO_MANIFEST_DIR"));
    let (code, out) = parallax(&[&fixture("v1/ecu.hex"), &fixture("v2/ecu.hex")]);
    assert_eq!(code, 1);
    assert!(out.starts_with("Comparing as: Firmware by symbol\n"), "{out}");
    let summary = out.lines().nth(1).unwrap();
    assert!(summary.contains("KL_IgnitionAdvance (1 byte)") && summary.contains("1 added: Can_BusOff"), "{summary}");
    assert!(out.contains("-  KL_IgnitionAdvance+0000 │") && out.contains("+  KL_IgnitionAdvance+0000 │"), "{out}");

    // Without a file beside them, by address; or with the symbols that are named.
    let dir = tempfile::tempdir().unwrap();
    let copy = |name: &str| {
        let to = dir.path().join(name.replace('/', "-"));
        std::fs::copy(fixture(name), &to).unwrap();
        to.to_string_lossy().into_owned()
    };
    let (l, r) = (copy("v1/ecu.hex"), copy("v2/ecu.hex"));
    assert!(parallax(&[&l, &r]).1.starts_with("Comparing as: Firmware address map\n"));
    let (v1, v2) = (fixture("v1/ecu.elf"), fixture("v2/ecu.map"));
    let (code, out) = parallax(&[&l, &r, "--symbols", &v1, "--right-symbols", &v2, "--json"]);
    let json = json_of(&out);
    assert_eq!((code, &json["view"]), (1, &"Firmware by symbol".into()));
    assert!(json["summary"].as_str().unwrap().contains("Can_BusOff"), "{}", json["summary"]);
    assert_eq!(parallax(&[&l, &r, "--symbols", &l]).0, 2);

    // A file that is named is read, on either side and also for identical images.
    for flag in ["--symbols", "--left-symbols", "--right-symbols"] {
        assert_eq!(parallax(&[&l, &r, flag, "missing.elf"]).0, 2, "{flag}");
        assert_eq!(parallax(&[&l, &l, flag, "missing.elf", "--json"]).0, 2, "{flag}");
    }
    assert_eq!(parallax(&[&l, &l, "--symbols", &v1]).0, 0);
    assert_eq!(parallax(&[&l, &l, "--left-symbols", &v1, "--right-symbols", &fixture("v2/ecu.elf")]).0, 1);

    // The two images can have different formats.
    let (code, out) = parallax(&[&fixture("v1/ecu.hex"), &fixture("v2/ecu.s19")]);
    assert_eq!(code, 1);
    assert!(out.starts_with("Comparing as: Firmware by symbol\n") && out.contains("1 added: Can_BusOff"), "{out}");

    // Bytes without a symbol that only moved are a difference.
    let (code, out) = parallax(&[&fixture("edge/base/ecu.hex"), &fixture("edge/moved/ecu.hex")]);
    assert_eq!(code, 1);
    assert!(out.contains("+(start of .payload) │ 0x00003000"), "{out}");
    assert_eq!(parallax(&[&v1, &v2, "--symbols", &v1]).0, 2);

    // A map of a linker that is not known does not get in the way.
    std::fs::write(dir.path().join("v1-ecu.map"), "IAR ELF Linker").unwrap();
    std::fs::write(dir.path().join("v2-ecu.map"), "IAR ELF Linker").unwrap();
    let (code, out) = parallax(&[&l, &r]);
    assert_eq!(code, 1);
    assert!(out.starts_with("Comparing as: Firmware address map\n"), "{out}");
}

#[test]
fn arxml_details_can_be_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let write = |side: &str, uuid: &str, refs: [&str; 2], length: u32| {
        let folder = dir.path().join(side);
        std::fs::create_dir_all(&folder).unwrap();
        let refs: String = refs.iter().map(|r| format!("<I-SIGNAL-REF DEST=\"I-SIGNAL\">{r}</I-SIGNAL-REF>")).collect();
        let text = format!(
            "<AUTOSAR><!--{side}--><I-SIGNAL-GROUP UUID=\"{uuid}\"><SHORT-NAME>G</SHORT-NAME><ADMIN-DATA><LANGUAGE>{side}</LANGUAGE></ADMIN-DATA><I-SIGNAL-REFS>{refs}</I-SIGNAL-REFS><LENGTH>{length}</LENGTH></I-SIGNAL-GROUP></AUTOSAR>"
        );
        std::fs::write(folder.join("system.arxml"), text).unwrap();
        folder.to_string_lossy().into_owned()
    };
    let (l, r) = (write("l", "1", ["/S/A", "/S/B"], 8), write("r", "2", ["/S/B", "/S/A"], 8));
    let files = |side: &str| format!("{side}/system.arxml");
    assert_eq!(parallax(&[&l, &r]).0, 1);
    // Each detail alone is not enough: the others still differ.
    for detail in ["uuids", "admin-data", "comments", "reference-order", "uuids,admin-data,comments"] {
        assert_eq!(parallax(&[&l, &r, "--arxml-ignore", detail]).0, 1, "{detail}");
        assert_eq!(parallax(&[&files(&l), &files(&r), "--arxml-ignore", detail]).0, 1, "{detail}");
    }
    for all in ["all", "uuids,admin-data,comments,reference-order"] {
        assert_eq!(parallax(&[&l, &r, "--arxml-ignore", all]).0, 0);
        assert_eq!(parallax(&[&files(&l), &files(&r), "--arxml-ignore", all]).0, 0);
    }
    let r = write("r", "2", ["/S/B", "/S/A"], 16);
    let (code, out) = parallax(&[&files(&l), &files(&r), "--arxml-ignore", "all", "-U0"]);
    assert_eq!(code, 1);
    let changed: Vec<_> =
        out.lines().filter(|l| l.starts_with(['-', '+']) && !l.starts_with("---") && !l.starts_with("+++")).collect();
    assert_eq!(changed.len(), 2, "{out}");
}

#[cfg(target_os = "linux")]
#[test]
fn failed_arxml_report_keeps_previous_output() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("model.arxml");
    let report = dir.path().join("report.html");
    fs::write(&input, "<AUTOSAR/>").unwrap();
    fs::write(&report, "previous report").unwrap();
    // The HTML page exceeds the file size limit even for an empty project.
    let out = Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 1; exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_parallax"))
        .args([&input, &input])
        .args(["--arxml-project", "--report"])
        .arg(&report)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(fs::read_to_string(report).unwrap(), "previous report");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn arxml_projects_are_compared_as_one_model() {
    let dir = tempfile::tempdir().unwrap();
    let signal = |name: &str, length: u32| {
        format!("<I-SIGNAL><SHORT-NAME>{name}</SHORT-NAME><LENGTH>{length}</LENGTH></I-SIGNAL>")
    };
    let write = |side: &str, file: &str, package: &str, elements: &[String]| {
        let path = dir.path().join(side).join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let elements = elements.concat();
        fs::write(
            path,
            format!(
                "<AUTOSAR><AR-PACKAGES><AR-PACKAGE><SHORT-NAME>{package}</SHORT-NAME><ELEMENTS>{elements}</ELEMENTS></AR-PACKAGE></AR-PACKAGES></AUTOSAR>"
            ),
        )
        .unwrap();
    };
    let side = |s: &str| dir.path().join(s).to_str().unwrap().to_string();
    let compare = |l: &str, r: &str, more: &[&str]| {
        parallax(&[&[side(l).as_str(), side(r).as_str(), "--arxml-project"], more].concat())
    };
    write("l", "all.arxml", "P", &[signal("Speed", 8), signal("Diag", 64), signal("Door", 2)]);
    // Spread over other files: another tree, the same model.
    write("split", "all.arxml", "P", &[signal("Speed", 8), signal("Door", 2)]);
    write("split", "sub/diag.arxml", "P", &[signal("Diag", 64)]);
    assert_eq!(parallax(&[&side("l"), &side("split")]).0, 1);
    let (code, out) = compare("l", "split", &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("⇄ /P/Diag  I-SIGNAL  [all.arxml → sub/diag.arxml]"), "{out}");
    assert!(out.contains("same model") && !out.contains("/P/Speed"), "{out}");
    assert!(compare("l", "split", &["--all"]).1.contains("= /P/Speed"));
    // One file against the files it was split into.
    let (code, out) = parallax(&[&side("l/all.arxml"), &side("split"), "--arxml-project"]);
    assert_eq!(code, 0, "{out}");

    // A changed, a moved and a new element.
    write("r", "all.arxml", "P", &[signal("Speed", 16), signal("Door", 2), signal("Rain", 1)]);
    write("r", "diag.arxml", "Q", &[signal("Diag", 64)]);
    let (code, out) = compare("l", "r", &["-U0"]);
    assert_eq!(code, 1);
    for part in [
        "≠ /P/Speed  I-SIGNAL  [all.arxml]\n",
        "      -LENGTH: 8\n      +LENGTH: 16\n",
        "⇄ /Q/Diag  I-SIGNAL  [all.arxml → diag.arxml]  moved from /P/Diag",
        "→ /P/Rain  I-SIGNAL  [all.arxml]",
        "1 same, 1 changed, 1 moved, 0 renamed, 0 with only references following a move, 0 left only, 1 right only",
    ] {
        assert!(out.contains(part), "{part}\n{out}");
    }
    let (code, out) = compare("l", "r", &["--json"]);
    let value = json_of(&out);
    assert_eq!((code, value["identical"].as_bool(), value["summary"]["changed"].as_u64()), (1, Some(false), Some(1)));
    let moved = &value["elements"][2];
    assert_eq!((moved["leftPath"].as_str(), moved["rightPath"].as_str()), (Some("/P/Diag"), Some("/Q/Diag")));
    assert_eq!(moved["rightFiles"][0], "diag.arxml");
    assert_eq!(value["elements"][1]["differences"].as_str(), Some("LENGTH 8 → 16"), "{value}");
    // The same as a file, next to the usual output.
    let report = dir.path().join("report.CSV");
    let (code, out) = compare("l", "r", &["--report", report.to_str().unwrap()]);
    assert_eq!((code, out.contains("≠ /P/Speed")), (1, true));
    let text = fs::read_to_string(&report).unwrap();
    assert!(text.contains("Moved,/Q/Diag,I-SIGNAL,,,/P/Diag,all.arxml,diag.arxml"), "{text}");
    assert_eq!(compare("l", "r", &["--report", "report.txt"]).0, 2);
    assert_eq!(parallax(&[&side("l"), &side("r"), "--report", report.to_str().unwrap()]).0, 2);
    // A package that moved with all its elements is one line.
    write("q", "all.arxml", "Q", &[signal("Speed", 8), signal("Diag", 64), signal("Door", 2)]);
    let out = compare("l", "q", &[]).1;
    assert!(out.contains("⇄ /P → /Q  3 elements\n") && !out.contains("/Q/Diag"), "{out}");
    assert!(compare("l", "q", &["--all"]).1.contains("⇄ /Q/Diag"));
    // The usual patterns choose the files.
    assert_eq!(compare("split", "l", &["-x", "sub"]).0, 1);

    // Files that cannot be read make the result incomplete, not equal.
    fs::write(dir.path().join("split/broken.arxml"), "<AUTOSAR>").unwrap();
    let (code, out) = compare("l", "split", &[]);
    assert_eq!(code, 2);
    assert!(out.contains("! broken.arxml (right): ARXML"), "{out}");
    let value = json_of(&compare("l", "split", &["--json"]).1);
    assert_eq!((&value["problems"][0]["path"], &value["identical"]), (&"broken.arxml".into(), &false.into()));
    for side in ["bad", "worse"] {
        fs::create_dir(dir.path().join(side)).unwrap();
        fs::write(dir.path().join(side).join("broken.arxml"), "<AUTOSAR>").unwrap();
    }
    let (code, out) = compare("bad", "worse", &["--json"]);
    assert_eq!((code, json_of(&out)["identical"].as_bool()), (2, Some(false)));
    // A single file has no relative path. The report still identifies its side.
    write("conflict", "dup.arxml", "P", &[signal("A", 1), signal("A", 2)]);
    let (code, out) =
        compare("bad/broken.arxml", "conflict/dup.arxml", &["--json", "--report", report.to_str().unwrap()]);
    assert_eq!(code, 2);
    assert!(json_of(&out)["problems"][0]["path"].as_str().unwrap().ends_with("broken.arxml"));
    let csv = fs::read_to_string(&report).unwrap();
    assert!(csv.lines().any(|s| s.starts_with("Not read,") && s.contains("broken.arxml")));
    assert!(csv.lines().any(|s| s.starts_with("Defined differently,") && s.contains("dup.arxml")));
    // Nor is a comparison of nothing, or one with options it would not follow.
    fs::create_dir(dir.path().join("none")).unwrap();
    assert_eq!(compare("none", "none", &[]).0, 2);
    for option in ["--raw", "--quick", "--ignore-case", "--metadata"] {
        assert_eq!(compare("l", "split", &[option]).0, 2, "{option}");
    }
}

/// `git difftool` passes the null device for a file that one side does not have.
#[test]
fn the_null_device_is_an_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.txt");
    std::fs::write(&file, "x\n").unwrap();
    let null = if cfg!(windows) { "nul" } else { "/dev/null" };
    let (code, out) = parallax(&[null, file.to_str().unwrap()]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("@@ -0,0 +1,1 @@\n+x\n"), "{out}");
    let (code, out) = parallax(&[file.to_str().unwrap(), null]);
    assert!(code == 1 && out.contains("-x\n"), "{out}");
    assert_eq!(parallax(&[null, null]).0, 0);
}

/// A file its view cannot read is compared as it is, as in the apps.
#[test]
fn unreadable_views_fall_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str, data: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, data).unwrap();
        path.display().to_string()
    };
    // Minified, so that it is shown re-indented, but with a trailing comma.
    let json = |n: u32| format!("{{\"n\":{n},\"x\":\"{}\",}}", "x".repeat(20_000));
    let (a, b) = (path("a.json", json(1).as_bytes()), path("b.json", json(2).as_bytes()));
    let (code, out) = parallax(&[&a, &b]);
    assert!(code == 1 && out.contains("-{\"n\":1") && out.contains("+{\"n\":2"), "{code}");
    assert_eq!(json_of(&parallax(&["--json", &a, &b]).1)["identical"], false);
    let (a, b) = (path("a.png", b"\x89PNG\r\n\x1a\nxx"), path("b.png", b"\x89PNG\r\n\x1a\nyyy"));
    let (code, out) = parallax(&[&a, &b]);
    assert!(code == 1 && out.contains("Binary files differ (10 vs 11 bytes)"), "{code} {out}");
}

#[test]
fn a_huge_context_shows_the_whole_file() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    std::fs::write(&a, "1\n2\n3\n").unwrap();
    std::fs::write(&b, "1\nx\n3\n").unwrap();
    for context in ["4294967295", "4294967296"] {
        let (_, out) = parallax(&["-U", context, a.to_str().unwrap(), b.to_str().unwrap()]);
        assert!(out.contains("@@ -1,3 +1,3 @@"), "{context}: {out}");
    }
}
