//! End-to-end tests: real folders, archives and Git repositories compared through the public API.
#![allow(clippy::disallowed_methods)] // starts programs directly, outside the app

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use parallax_core::compare::{self, CompareMode, CompareOptions, Control, Status};
use parallax_core::ops::{self, Removal};
use parallax_core::progress::Progress;
use parallax_core::source::{Source, SourceOptions, SourceSpec, open_pair};
use parallax_core::vfs::EntryKind;

fn copy(from: &Source, to: &Source, path: &str) -> parallax_core::Result<u64> {
    ops::copy(from, to, &[path.to_string()], &parallax_core::compare::Filter::none(), &Progress::default())
}

fn delete(source: &Source, path: &str) -> parallax_core::Result<()> {
    ops::delete(source, &[path.to_string()], Removal::Permanent, &Progress::default()).map(|_| ())
}

fn write(root: &Path, files: &[(&str, &str)]) {
    for (path, content) in files {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }
}

fn zip_bytes(files: &[(&str, &str)]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut buf);
    for (path, content) in files {
        zip.start_file(*path, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    buf.into_inner()
}

fn zip_raw(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut buf);
    for (path, content) in files {
        zip.start_file(*path, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap();
    buf.into_inner()
}

#[test]
fn pdx_packages_compare_diagnostics_and_keep_auxiliary_files() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let v1 = include_bytes!("fixtures/automotive/engine-v1.pdx");
    let repacked = include_bytes!("fixtures/automotive/engine-v1-repacked.pdx");
    let changed = include_bytes!("fixtures/automotive/engine-v2.pdx");
    assert_eq!(
        parallax_core::vfs::archive::detect_format("ENGINE.PDX"),
        Some(parallax_core::vfs::archive::ArchiveFormat::Zip)
    );
    let left = a.path().join("engine.pdx");
    let right = b.path().join("engine.pdx");
    fs::write(&left, v1).unwrap();
    fs::write(&right, repacked).unwrap();
    let opts = CompareOptions::default();
    let result = statuses(left.to_str().unwrap(), right.to_str().unwrap(), &opts);
    assert_eq!(status_of(&result, "diagnostics/engine.odx-d"), Status::Similar);
    assert_eq!(status_of(&result, "flash/payload.bin"), Status::Same);
    let inner = SourceSpec::parse(&format!("{}!/diagnostics/engine.odx-d", left.display()));
    let source = inner.open(SourceOptions::default()).unwrap();
    assert!(source.is_file().unwrap());
    let data = source.vfs.read(&source.path("")).unwrap();
    let view = parallax_core::convert::views_for("engine.odx-d", &data)[0];
    assert_eq!(view, parallax_core::convert::View::Diagnostics);

    fs::write(&right, changed).unwrap();
    let result = statuses(left.to_str().unwrap(), right.to_str().unwrap(), &opts);
    assert_eq!(status_of(&result, "diagnostics/engine.odx-d"), Status::Different);
    // A PDX is still an ordinary browsable archive; non-ODX payloads are compared too.
    fs::write(
        &right,
        zip_raw(&[
            ("index.xml", b"<CATALOG/>"),
            ("diagnostics/engine.odx-d", include_bytes!("fixtures/automotive/engine-v1.odx-d")),
            ("flash/payload.bin", &[0, 1, 2, 99]),
        ]),
    )
    .unwrap();
    let result = statuses(left.to_str().unwrap(), right.to_str().unwrap(), &opts);
    assert_eq!(status_of(&result, "flash/payload.bin"), Status::Different);
}

fn statuses(left: &str, right: &str, opts: &CompareOptions) -> Vec<(String, Status)> {
    let (l, r) = open_pair(&SourceSpec::parse(left), &SourceSpec::parse(right), SourceOptions::default(), false)
        .expect("sources open");
    let result = compare::compare(&l, &r, opts, &Control::default()).expect("compare runs");
    compare::flatten(&result.root)
}

#[test]
fn flatbuffers_sidecars_work_in_folders_archives_and_git_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("left");
    let b = dir.path().join("right");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let original = include_bytes!("fixtures/score/data-v1.bin");
    let repacked = include_bytes!("fixtures/score/data-repacked.bin");
    let changed = include_bytes!("fixtures/score/data-v2.bin");
    let schema = include_bytes!("fixtures/score/config.bfbs");
    for (folder, data) in [(&a, original.as_slice()), (&b, repacked.as_slice())] {
        fs::write(folder.join("config.bin"), data).unwrap();
        fs::write(folder.join("config.bfbs"), schema).unwrap();
    }
    let opts = CompareOptions::default();
    assert_eq!(status_of(&statuses(a.to_str().unwrap(), b.to_str().unwrap(), &opts), "config.bin"), Status::Similar);
    let bytes_only = CompareOptions { compare_contents: false, ..Default::default() };
    assert_eq!(
        status_of(&statuses(a.to_str().unwrap(), b.to_str().unwrap(), &bytes_only), "config.bin"),
        Status::Different
    );
    fs::write(b.join("config.bin"), changed).unwrap();
    assert_eq!(status_of(&statuses(a.to_str().unwrap(), b.to_str().unwrap(), &opts), "config.bin"), Status::Different);
    // The same bytes under another schema: other data, as in the file view.
    fs::write(b.join("config.bin"), original).unwrap();
    fs::write(b.join("config.bfbs"), include_bytes!("fixtures/score/config-expanded.bfbs")).unwrap();
    let only_bin = CompareOptions { includes: vec!["*.bin".into()], ..Default::default() };
    assert_eq!(
        status_of(&statuses(a.to_str().unwrap(), b.to_str().unwrap(), &only_bin), "config.bin"),
        Status::Different
    );
    fs::write(b.join("config.bfbs"), schema).unwrap();
    assert_eq!(status_of(&statuses(a.to_str().unwrap(), b.to_str().unwrap(), &only_bin), "config.bin"), Status::Same);

    let zip = |data: &[u8]| {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut cursor);
        for (name, data) in [("nested/config.bin", data), ("nested/config.bfbs", schema.as_slice())] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        cursor.into_inner()
    };
    let azip = dir.path().join("left.zip");
    let bzip = dir.path().join("right.zip");
    fs::write(&azip, zip(original)).unwrap();
    fs::write(&bzip, zip(repacked)).unwrap();
    assert_eq!(
        status_of(&statuses(azip.to_str().unwrap(), bzip.to_str().unwrap(), &opts), "nested/config.bin"),
        Status::Similar
    );
    let source =
        SourceSpec::parse(&format!("{}!/nested/config.bin", azip.display())).open(SourceOptions::default()).unwrap();
    let data = source.vfs.read(&source.root).unwrap();
    let views = parallax_core::convert::views_for_source(&source, "", "config.bin", &data, None);
    assert_eq!(views[0], parallax_core::convert::View::FlatbufferData);
    assert!(
        parallax_core::convert::render_source(views[0], &source, "", "config.bin", &data, None, Default::default())
            .unwrap()
            .contains("9007199254740993")
    );

    git(&a, &["init", "-q", "-b", "main"]);
    git(&a, &["add", "."]);
    git(&a, &["commit", "-q", "-m", "Original buffer"]);
    fs::write(a.join("config.bin"), repacked).unwrap();
    git(&a, &["add", "."]);
    git(&a, &["commit", "-q", "-m", "Repack buffer"]);
    assert_eq!(
        status_of(&statuses(&format!("{}@HEAD~1", a.display()), &format!("{}@HEAD", a.display()), &opts), "config.bin"),
        Status::Similar
    );
}

fn status_of(list: &[(String, Status)], path: &str) -> Status {
    list.iter().find(|(p, _)| p == path).unwrap_or_else(|| panic!("{path} missing in {list:?}")).1
}

#[test]
fn local_folders() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("same.txt", "x"), ("diff.txt", "one"), ("crlf.txt", "a\r\nb\r\n"), ("only/left.txt", "l")]);
    write(b.path(), &[("same.txt", "x"), ("diff.txt", "two"), ("crlf.txt", "a\nb\n"), ("right.txt", "r")]);
    let list = statuses(&a.path().display().to_string(), &b.path().display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "same.txt"), Status::Same);
    assert_eq!(status_of(&list, "diff.txt"), Status::Different);
    assert_eq!(status_of(&list, "crlf.txt"), Status::Similar);
    assert_eq!(status_of(&list, "only"), Status::LeftOnly);
    assert_eq!(status_of(&list, "only/left.txt"), Status::LeftOnly);
    assert_eq!(status_of(&list, "right.txt"), Status::RightOnly);
    // Folders sort before files.
    assert_eq!(list[0].0, "only");

    let strict = CompareOptions { ignore_line_endings: false, ..Default::default() };
    let list = statuses(&a.path().display().to_string(), &b.path().display().to_string(), &strict);
    assert_eq!(status_of(&list, "crlf.txt"), Status::Different);

    let quick = CompareOptions { mode: CompareMode::Quick, ..Default::default() };
    let list = statuses(&a.path().display().to_string(), &b.path().display().to_string(), &quick);
    assert_eq!(status_of(&list, "right.txt"), Status::RightOnly);
}

#[test]
fn zip_against_folder_and_nested_archives() {
    let dir = tempfile::tempdir().unwrap();
    let files = [("bin/app.txt", "v2"), ("readme.md", "hello")];
    fs::write(dir.path().join("release.zip"), zip_bytes(&files)).unwrap();
    let folder = dir.path().join("dist");
    write(&folder, &[("bin/app.txt", "v1"), ("readme.md", "hello")]);

    let zip = dir.path().join("release.zip").display().to_string();
    let list = statuses(&zip, &folder.display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "readme.md"), Status::Same);
    assert_eq!(status_of(&list, "bin/app.txt"), Status::Different);

    // A path inside the archive.
    let list = statuses(&format!("{zip}!/bin"), &folder.join("bin").display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "app.txt"), Status::Different);

    // An archive nested in a folder expands like a folder on both sides.
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("fonts.zip"), zip_bytes(&[("a.ttf", "A"), ("b.ttf", "B")])).unwrap();
    fs::write(right.join("fonts.zip"), zip_bytes(&[("a.ttf", "A"), ("b.ttf", "B2"), ("c.ttf", "C")])).unwrap();
    let list = statuses(&left.display().to_string(), &right.display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "fonts.zip"), Status::Different);
    assert_eq!(status_of(&list, "fonts.zip/a.ttf"), Status::Same);
    assert_eq!(status_of(&list, "fonts.zip/b.ttf"), Status::Different);
    assert_eq!(status_of(&list, "fonts.zip/c.ttf"), Status::RightOnly);
}

#[test]
fn seven_zip_and_tar() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    write(&src, &[("a/one.txt", "1"), ("two.txt", "2")]);
    sevenz_rust2::compress_to_path(&src, dir.path().join("pack.7z")).unwrap();

    let tar_gz = dir.path().join("pack.tar.gz");
    let enc = flate2::write::GzEncoder::new(fs::File::create(&tar_gz).unwrap(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(enc);
    tar.append_dir_all(".", &src).unwrap();
    tar.into_inner().unwrap().finish().unwrap();

    let other = dir.path().join("other");
    write(&other, &[("a/one.txt", "1"), ("two.txt", "changed")]);
    for archive in ["pack.7z", "pack.tar.gz"] {
        let path = dir.path().join(archive).display().to_string();
        let list = statuses(&path, &other.display().to_string(), &CompareOptions::default());
        assert_eq!(status_of(&list, "a/one.txt"), Status::Same, "{archive}");
        assert_eq!(status_of(&list, "two.txt"), Status::Different, "{archive}");
    }
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(repo)
        .output()
        .expect("git is installed");
    assert!(status.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&status.stderr));
}

fn make_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        &[
            ("src/cart.ts", "export const MAX = 50;\n"),
            ("src/catalog/list.ts", "list\n"),
            ("vendor/big/lib.js", "lib\n"),
            (".gitignore", "build/\n"),
        ],
    );
    fs::write(repo.join("assets.zip"), zip_bytes(&[("logo.svg", "<svg/>")])).unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "initial"]);
    git(repo, &["checkout", "-q", "-b", "feature"]);
    write(repo, &[("src/cart.ts", "export const MAX = 100;\n"), ("src/discount.ts", "d\n")]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "feature work"]);
    git(repo, &["checkout", "-q", "main"]);
    write(repo, &[("README.md", "main moved on\n")]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "main work"]);
    dir
}

#[test]
fn source_preview_resolves_local_git_shapes_and_preserves_scope_and_errors() {
    use parallax_core::source_preview::{PreviewKind, inspect, inspect_spec};

    let repo = make_repo();
    let path = repo.path().display().to_string();
    let folder = inspect(&path);
    assert_eq!(folder.kind, PreviewKind::Folder);
    assert!(folder.git_root.is_some());
    assert!(folder.git_subpath.is_empty());
    let file = inspect(&format!("{path}/src/cart.ts"));
    assert_eq!(file.kind, PreviewKind::File);
    assert_eq!(file.git_subpath, "src/cart.ts");
    assert!(file.git_root.is_some());
    let nested = inspect(&format!("{path}/src/catalog"));
    assert_eq!(nested.git_subpath, "src/catalog");

    for (subpath, is_file) in [("src/cart.ts", true), ("src/catalog", false), ("", false)] {
        let preview = inspect(&format!("{path}@main:{subpath}"));
        assert_eq!(preview.kind, PreviewKind::GitRev, "{:?}", preview.message);
        assert_eq!(preview.is_file, Some(is_file));
    }
    let missing = inspect(&format!("{path}@not-a-revision:src"));
    assert_eq!(missing.kind, PreviewKind::Error);
    assert!(missing.message.is_some());
    assert!(missing.git_root.is_some());
    assert!(matches!(missing.spec, Some(SourceSpec::GitRev { .. })));
    let inside_archive = inspect(&format!("{path}@main:assets.zip/logo.svg"));
    assert_eq!(inside_archive.kind, PreviewKind::GitRev);
    assert_eq!(inside_archive.is_file, None);
    let explicit =
        inspect_spec(SourceSpec::GitRev { repo: path, rev: "feature".into(), subpath: "src/cart.ts".into() });
    assert_eq!(explicit.kind, PreviewKind::GitRev);
    assert_eq!(explicit.is_file, Some(true));
}

#[test]
fn git_branches() {
    let dir = make_repo();
    let repo = dir.path().display().to_string();
    let left = SourceSpec::parse(&format!("{repo}@main"));
    let right = SourceSpec::parse(&format!("{repo}@feature"));
    let (l, r) = open_pair(&left, &right, SourceOptions::default(), false).unwrap();
    assert!(!l.info.writable);
    let result = compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap();
    let list = compare::flatten(&result.root);
    assert_eq!(status_of(&list, "src/cart.ts"), Status::Different);
    assert_eq!(status_of(&list, "src/discount.ts"), Status::RightOnly);
    assert_eq!(status_of(&list, "README.md"), Status::LeftOnly);
    // Unchanged folders are recognised by tree id and not walked.
    assert_eq!(status_of(&list, "vendor"), Status::Same);
    assert!(!list.iter().any(|(p, _)| p == "vendor/big"));
    assert_eq!(status_of(&list, "src/catalog"), Status::Same);
    assert!(result.summary.identical_subtrees >= 2);

    // ...and can be expanded on demand.
    let sub = compare::compare_path(&l, &r, "vendor", &CompareOptions::default(), &Control::default()).unwrap();
    assert_eq!(sub.root.children()[0].name(), "big");

    // Compared against the merge-base, main's own README change disappears.
    let (l, r) = open_pair(&left, &right, SourceOptions::default(), true).unwrap();
    assert_eq!(l.info.rev.as_deref(), Some("main (merge-base)"));
    let result = compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap();
    let list = compare::flatten(&result.root);
    assert!(!list.iter().any(|(p, _)| p == "README.md"));
    assert_eq!(status_of(&list, "src/cart.ts"), Status::Different);

    // Sub-folder syntax.
    let sub = SourceSpec::parse(&format!("{repo}@feature:src"));
    let (l, r) =
        open_pair(&SourceSpec::parse(&format!("{repo}@main:src")), &sub, SourceOptions::default(), false).unwrap();
    let list =
        compare::flatten(&compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap().root);
    assert_eq!(status_of(&list, "cart.ts"), Status::Different);

    // An archive stored in Git expands too.
    let entries = l.vfs.list("assets.zip").unwrap();
    assert_eq!(entries[0].name, "logo.svg");
    assert_eq!(l.vfs.stat("assets.zip").unwrap().kind, EntryKind::Archive);
}

/// A clean index entry names the bytes Git stores, not those on disk: two
/// worktrees that check out the same blob in other encodings are different.
#[test]
fn worktree_blob_ids_do_not_hide_converted_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let mut roots = Vec::new();
    for (name, encoding) in [("le", "UTF-16LE"), ("be", "UTF-16BE")] {
        let repo = dir.path().join(name);
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "core.autocrlf", "false"]);
        fs::create_dir(repo.join("sub")).unwrap();
        fs::write(repo.join("sub/.gitattributes"), format!("*.txt working-tree-encoding={encoding}\n")).unwrap();
        let utf16: Vec<u8> = match encoding {
            "UTF-16LE" => "Test\n".encode_utf16().flat_map(u16::to_le_bytes).collect(),
            _ => "Test\n".encode_utf16().flat_map(u16::to_be_bytes).collect(),
        };
        let sample = repo.join("sub/t.txt");
        fs::write(&sample, utf16).unwrap();
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        fs::File::options().write(true).open(sample).unwrap().set_modified(past).unwrap();
        git(&repo, &["add", "sub/t.txt"]);
        git(&repo, &["commit", "-q", "-m", "one"]);
        roots.push(repo.display().to_string());
    }
    let (le, be) =
        (fs::read(format!("{}/sub/t.txt", roots[0])).unwrap(), fs::read(format!("{}/sub/t.txt", roots[1])).unwrap());
    assert!(le != be && le.len() == be.len());
    let opts = CompareOptions {
        includes: vec!["*.txt".into()],
        compare_contents: false,
        ignore_line_endings: false,
        ..CompareOptions::default()
    };
    assert_eq!(status_of(&statuses(&roots[0], &roots[1], &opts), "sub/t.txt"), Status::Different);
}

/// Two names that are not valid UTF-8 must not merge into one under a replacement
/// character, hiding a change: the folder is an error, in revisions and the index.
#[cfg(target_os = "linux")]
#[test]
fn git_names_that_are_not_utf8_are_errors() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    let sub = repo.join("sub");
    fs::create_dir(&sub).unwrap();
    let (bad, odd) = (std::ffi::OsStr::from_bytes(b"\x80.txt"), "\u{FFFD}.txt");
    fs::write(sub.join(bad), "one\n").unwrap();
    fs::write(sub.join(odd), "same\n").unwrap();
    fs::write(repo.join("ok.txt"), "ok\n").unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "one"]);
    fs::write(sub.join(bad), "two\n").unwrap();
    git(repo, &["commit", "-q", "-am", "two"]);
    let path = repo.display().to_string();
    for (left, right) in
        [(format!("{path}@HEAD~1"), format!("{path}@HEAD")), (format!("{path}@HEAD"), format!("{path}@~staged"))]
    {
        let list = statuses(&left, &right, &CompareOptions::default());
        assert_eq!(status_of(&list, "sub"), Status::Error, "{left} / {right}: {list:?}");
        assert_eq!(status_of(&list, "ok.txt"), Status::Same);
    }
}

/// Every byte of a symlink target counts, also those that are not UTF-8, and a
/// copy keeps them.
#[cfg(unix)]
#[test]
fn symlink_targets_keep_their_bytes() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    for (side, target) in [(&a, b"\x80"), (&b, b"\x81")] {
        fs::create_dir(side).unwrap();
        std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(target), side.join("link")).unwrap();
    }
    let (left, right) = (a.display().to_string(), b.display().to_string());
    assert_eq!(status_of(&statuses(&left, &right, &CompareOptions::default()), "link"), Status::Different);
    let (l, r) = open_pair(&SourceSpec::parse(&left), &SourceSpec::parse(&right), SourceOptions::default(), false)
        .expect("sources open");
    copy(&l, &r, "link").unwrap();
    assert_eq!(fs::read_link(b.join("link")).unwrap().into_os_string().into_vec(), b"\x80");
    assert_eq!(status_of(&statuses(&left, &right, &CompareOptions::default()), "link"), Status::Same);
}

/// A file copied out of a Git revision is executable exactly when Git says it
/// is, also when it replaces a file that was not (or was).
#[cfg(unix)]
#[test]
fn copying_from_a_revision_keeps_the_executable_bit() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (repo, out) = (dir.path().join("repo"), dir.path().join("out"));
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    write(&repo, &[("run.sh", "#!/bin/sh\necho new\n"), ("data.txt", "new\n")]);
    fs::set_permissions(repo.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    write(&out, &[("run.sh", "old\n"), ("data.txt", "old\n")]);
    fs::set_permissions(out.join("run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(out.join("data.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    let (from, to) = open_pair(
        &SourceSpec::parse(&format!("{}@HEAD", repo.display())),
        &SourceSpec::parse(&out.display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    copy(&from, &to, "run.sh").unwrap();
    copy(&from, &to, "data.txt").unwrap();
    let mode = |name: &str| fs::metadata(out.join(name)).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode("run.sh"), mode("data.txt")), (0o755, 0o644));
    assert_eq!(fs::read_to_string(out.join("run.sh")).unwrap(), "#!/bin/sh\necho new\n");
}

#[test]
fn git_worktree_against_revision() {
    let dir = make_repo();
    let repo = dir.path().display().to_string();
    // A tracked file inside an ignored folder stays visible, like in `git status`.
    write(dir.path(), &[("build/keep.txt", "tracked\n")]);
    git(dir.path(), &["add", "-f", "build/keep.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "force-add"]);
    write(dir.path(), &[("build/out.bin", "ignored"), ("src/catalog/list.ts", "edited\n")]);
    let (l, r) = open_pair(
        &SourceSpec::parse(&format!("{repo}@HEAD")),
        &SourceSpec::GitWorktree { repo: repo.clone() },
        SourceOptions::default(),
        false,
    )
    .unwrap();
    assert!(r.info.writable);
    let result = compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap();
    let list = compare::flatten(&result.root);
    assert_eq!(status_of(&list, "src/catalog/list.ts"), Status::Different);
    // With core.autocrlf (the Windows default) checked-out files may have CRLF.
    assert!(matches!(status_of(&list, "src/cart.ts"), Status::Same | Status::Similar));
    assert!(matches!(status_of(&list, "build/keep.txt"), Status::Same | Status::Similar));
    // Ignored files are compared too (marked as ignored); `.git` never is.
    assert_eq!(status_of(&list, "build/out.bin"), Status::RightOnly);
    assert!(!list.iter().any(|(p, _)| p.starts_with(".git/")));

    // A folder opened directly is shown completely, even when it is ignored itself.
    let (l, r) = open_pair(
        &SourceSpec::parse(&format!("{repo}@HEAD:build")),
        &SourceSpec::parse(&dir.path().join("build").display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    let list =
        compare::flatten(&compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap().root);
    assert_eq!(status_of(&list, "keep.txt"), Status::Same);
    assert_eq!(status_of(&list, "out.bin"), Status::RightOnly);
}

#[test]
fn copy_between_sides() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("dir/x.txt", "x"), ("y.txt", "y")]);
    let (l, r) = open_pair(
        &SourceSpec::parse(&a.path().display().to_string()),
        &SourceSpec::parse(&b.path().display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    assert_eq!(copy(&l, &r, "dir").unwrap(), 1);
    copy(&l, &r, "y.txt").unwrap();
    let list =
        compare::flatten(&compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap().root);
    assert!(list.iter().all(|(_, s)| *s == Status::Same), "{list:?}");
    delete(&r, "dir").unwrap();
    assert!(!b.path().join("dir").exists());
}

/// A `!` in a file or folder name is part of the name; only after an archive does it
/// lead inside it.
#[test]
fn exclamation_marks_in_names() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("x!y");
    write(&base, &[("hello!world.txt", "a"), ("other.txt", "b")]);
    fs::write(base.join("p.zip"), zip_bytes(&[("in/f.txt", "z")])).unwrap();
    let file = base.join("hello!world.txt").display().to_string();
    assert_eq!(SourceSpec::parse(&file), SourceSpec::Local { path: file.clone() });
    let inner = format!("{}!/in", base.join("p.zip").display());
    let (l, r) =
        open_pair(&SourceSpec::parse(&file), &SourceSpec::parse(&inner), SourceOptions::default(), false).unwrap();
    assert_eq!(l.vfs.read(&l.path("")).unwrap().to_vec(), b"a");
    assert!(r.stat("f.txt").is_ok());
    assert_eq!(SourceSpec::parse(&file).disk_path().unwrap().display().to_string(), file);
    assert_eq!(SourceSpec::parse(&inner).container_path().unwrap(), base.join("p.zip"));
}

/// A folder copied with file patterns active writes only what the comparison showed.
#[test]
fn copy_with_patterns() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("pkg/visible.txt", "same"), ("pkg/hidden.bin", "left"), ("pkg/.git/x", "left")]);
    write(b.path(), &[("pkg/visible.txt", "same"), ("pkg/hidden.bin", "right")]);
    let open = |p: &Path| SourceSpec::parse(&p.display().to_string());
    let (l, r) = open_pair(&open(a.path()), &open(b.path()), SourceOptions::default(), false).unwrap();
    let opts = CompareOptions { includes: vec!["*.txt".into()], ..Default::default() };
    let filter = compare::Filter::new(&opts).unwrap();
    ops::copy(&l, &r, &["pkg".to_string()], &filter, &Progress::default()).unwrap();
    assert_eq!(fs::read_to_string(b.path().join("pkg/hidden.bin")).unwrap(), "right");
    assert!(!b.path().join("pkg/.git").exists());
}

/// A folder is never copied into itself.
#[test]
fn copy_into_own_subfolder() {
    let a = tempfile::tempdir().unwrap();
    write(a.path(), &[("folder/file.txt", "x")]);
    let open = |p: &Path| SourceSpec::parse(&p.display().to_string());
    // The right side is the left's own subfolder: left/folder → left/folder/folder.
    let (l, r) = open_pair(&open(a.path()), &open(&a.path().join("folder")), SourceOptions::default(), false).unwrap();
    let err = copy(&l, &r, "folder").unwrap_err();
    assert!(err.to_string().contains("into itself"), "{err}");
    assert!(!a.path().join("folder/folder").exists());
}

/// Files that moved to another folder: compared and copied across paths, also into a zip.
#[test]
fn compare_and_copy_across_folders() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("cfg/config.json", "{\"a\": 1}"), ("src/util/s.rs", "x\r\n")]);
    write(b.path(), &[("lib/config.json", "{\"a\": 2}"), ("src/common/s.rs", "x\n")]);
    fs::write(b.path().join("pack.zip"), zip_bytes(&[("in/config.json", "old")])).unwrap();
    let spec = |p: &Path| SourceSpec::parse(&p.display().to_string());
    let (l, r) = open_pair(&spec(a.path()), &spec(b.path()), SourceOptions::default(), false).unwrap();
    let opts = CompareOptions { ignore_line_endings: false, compare_contents: false, ..CompareOptions::default() };
    let pair = |x: &str, y: &str, o: &CompareOptions| compare::compare_pair(&l, &r, x, y, o).unwrap().0;
    assert_eq!(pair("cfg/config.json", "lib/config.json", &opts), Status::Different);
    assert_eq!(pair("src/util/s.rs", "src/common/s.rs", &opts), Status::Different);
    let eol = CompareOptions { ignore_line_endings: true, ..opts.clone() };
    assert_eq!(pair("src/util/s.rs", "src/common/s.rs", &eol), Status::Similar);
    assert!(compare::compare_pair(&l, &r, "cfg", "lib", &opts).is_err(), "folders are not paired");

    ops::copy_file_as(&l, &r, "cfg/config.json", "lib/config.json", &Progress::default()).unwrap();
    assert_eq!(fs::read_to_string(b.path().join("lib/config.json")).unwrap(), "{\"a\": 1}");
    assert!(!b.path().join("cfg").exists(), "nothing is created at the source's path");
    assert_eq!(pair("cfg/config.json", "lib/config.json", &opts), Status::Same);
    assert!(ops::copy_file_as(&l, &r, "cfg", "lib", &Progress::default()).is_err());

    // Into an archive on the other side.
    let (l, z) =
        open_pair(&spec(a.path()), &spec(&b.path().join("pack.zip")), SourceOptions::default(), false).unwrap();
    ops::copy_file_as(&l, &z, "cfg/config.json", "in/config.json", &Progress::default()).unwrap();
    assert_eq!(compare::compare_pair(&l, &z, "cfg/config.json", "in/config.json", &opts).unwrap().0, Status::Same);
}

#[test]
fn copy_out_of_solid_and_non_solid_7z() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    write(&src, &[("a/one.txt", "1"), ("a/two.txt", "22"), ("b/three.txt", "333"), ("empty.txt", "")]);
    for solid in [true, false] {
        let archive = dir.path().join(format!("pack-{solid}.7z"));
        let mut writer = sevenz_rust2::ArchiveWriter::create(&archive).unwrap();
        if solid {
            writer.push_source_path(&src, |_| true).unwrap();
        } else {
            writer.push_source_path_non_solid(&src, |_| true).unwrap();
        }
        writer.finish().unwrap();

        let target = tempfile::tempdir().unwrap();
        let (l, r) = open_pair(
            &SourceSpec::parse(&archive.display().to_string()),
            &SourceSpec::parse(&target.path().display().to_string()),
            SourceOptions::default(),
            false,
        )
        .unwrap();
        for child in l.vfs.list(&l.path("")).unwrap() {
            copy(&l, &r, &child.name).unwrap();
        }
        assert_eq!(fs::read_to_string(target.path().join("b/three.txt")).unwrap(), "333");
        assert_eq!(fs::read(target.path().join("empty.txt")).unwrap(), b"");
        let list =
            compare::flatten(&compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap().root);
        assert_eq!(list.len(), 6, "{list:?}");
        assert!(list.iter().all(|(_, s)| *s == Status::Same), "solid: {solid}, {list:?}");
    }
}

#[test]
fn copy_into_folder_with_gitignore_updates_the_tree() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    write(&repo, &[(".gitignore", "*.log\n"), ("keep.txt", "old")]);
    let zip = dir.path().join("release.zip");
    fs::write(
        &zip,
        zip_bytes(&[("new/deep/a.txt", "a"), ("keep.txt", "new"), ("x.log", "log"), (".gitignore", "*.log\n")]),
    )
    .unwrap();
    let (l, r) = open_pair(
        &SourceSpec::parse(&zip.display().to_string()),
        &SourceSpec::parse(&repo.display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    let refresh = |path: &str| {
        compare::compare_path(&l, &r, path, &CompareOptions::default(), &Control::default()).unwrap().root.status
    };
    assert_eq!(refresh("new"), Status::LeftOnly);
    // A file in a folder that does not exist yet on the right.
    copy(&l, &r, "new/deep/a.txt").unwrap();
    assert_eq!(refresh("new"), Status::Same);
    copy(&l, &r, "keep.txt").unwrap();
    assert_eq!(refresh("keep.txt"), Status::Same);
    // What ignore rules match is compared too, marked as ignored.
    copy(&l, &r, "x.log").unwrap();
    assert!(repo.join("x.log").exists());
    let node = compare::compare_path(&l, &r, "x.log", &CompareOptions::default(), &Control::default()).unwrap().root;
    assert_eq!(node.status, Status::Same);
    assert!(node.right().unwrap().ignored);
    delete(&r, "new").unwrap();
    assert_eq!(refresh("new"), Status::LeftOnly);
    // Asked to, ignore rules hide what they match.
    let hide = SourceOptions { ignored: parallax_core::source::IgnoredFiles::Hide, ..SourceOptions::default() };
    let (l, r) = open_pair(
        &SourceSpec::parse(&zip.display().to_string()),
        &SourceSpec::parse(&repo.display().to_string()),
        hide,
        false,
    )
    .unwrap();
    let status = compare::compare_path(&l, &r, "x.log", &CompareOptions::default(), &Control::default()).unwrap();
    assert_eq!(status.root.status, Status::LeftOnly);
}

/// Ignored files and folders are listed, marked; ignored folders are read from
/// disk when listed, and follow changes like the rest.
#[test]
fn ignored_files_are_listed_and_marked() {
    use parallax_core::source::IgnoredFiles;
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, &[(".gitignore", "build/\n*.log\n"), ("src/a.rs", "a"), ("kept.log", "tracked")]);
    git(repo, &["add", "-A"]);
    git(repo, &["add", "-f", "kept.log"]);
    git(repo, &["commit", "-q", "-m", "init"]);
    write(repo, &[("build/out/a.o", "obj"), ("x.log", "log"), ("src/debug.log", "dbg")]);
    let path = repo.display().to_string();
    let open = |ignored| SourceSpec::parse(&path).open(SourceOptions { ignored, ..SourceOptions::default() }).unwrap();

    let source = open(IgnoredFiles::Mark);
    let vfs = &source.vfs;
    let marks = |dir: &str| {
        let mut list: Vec<(String, bool)> = vfs.list(dir).unwrap().into_iter().map(|e| (e.name, e.ignored)).collect();
        list.sort();
        list
    };
    let root = marks("");
    for (name, ignored) in
        [("build", true), ("x.log", true), ("kept.log", false), ("src", false), (".gitignore", false)]
    {
        assert!(root.contains(&(name.to_string(), ignored)), "{name}: {root:?}");
    }
    assert!(!root.iter().any(|(n, _)| n == ".git"));
    assert_eq!(marks("src"), [("a.rs".to_string(), false), ("debug.log".to_string(), true)]);
    assert_eq!(marks("build"), [("out".to_string(), true)]);
    assert_eq!(marks("build/out"), [("a.o".to_string(), true)]);
    assert!(vfs.stat("build/out/a.o").unwrap().ignored);
    assert_eq!(&*vfs.read("build/out/a.o").unwrap(), b"obj");

    // Changes inside and next to ignored folders.
    write(repo, &[("build/out/b.o", "b"), ("new.log", "n"), ("src/new.rs", "n")]);
    for p in ["build/out/b.o", "new.log", "src/new.rs"] {
        vfs.changed(p);
    }
    assert_eq!(marks("build/out").len(), 2);
    assert!(marks("").contains(&("new.log".to_string(), true)));
    assert!(marks("src").contains(&("new.rs".to_string(), false)));
    fs::remove_dir_all(repo.join("build")).unwrap();
    vfs.changed("build");
    assert!(!marks("").iter().any(|(n, _)| n == "build"));

    // Hidden, or the rules not read at all.
    let hidden = open(IgnoredFiles::Hide).vfs.list("").unwrap();
    assert!(!hidden.iter().any(|e| e.name == "x.log") && hidden.iter().any(|e| e.name == "kept.log"));
    let off = open(IgnoredFiles::Off).vfs.list("").unwrap();
    assert!(off.iter().any(|e| e.name == "x.log" && !e.ignored));
}

#[cfg(unix)]
#[test]
fn symlinks_compare_by_target() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, &[("real/a.txt", "a"), ("other.txt", "o")]);
    symlink("real", repo.join("dir-link")).unwrap();
    symlink("other.txt", repo.join("file-link")).unwrap();
    // A link to a parent folder must not be walked (it would never end).
    symlink("..", repo.join("real/up")).unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "links"]);

    let spec = repo.display().to_string();
    let (l, r) = open_pair(
        &SourceSpec::parse(&format!("{spec}@HEAD")),
        &SourceSpec::GitWorktree { repo: spec.clone() },
        SourceOptions::default(),
        false,
    )
    .unwrap();
    let result = compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap();
    assert_eq!(result.root.status, Status::Same, "{:?}", compare::flatten(&result.root));
    assert_eq!(r.vfs.stat("dir-link").unwrap().kind, EntryKind::Symlink);

    // Plain folders (no .gitignore snapshot) treat links the same way.
    let copy = tempfile::tempdir().unwrap();
    write(copy.path(), &[("real/a.txt", "a"), ("other.txt", "o")]);
    symlink("real", copy.path().join("dir-link")).unwrap();
    symlink("elsewhere.txt", copy.path().join("file-link")).unwrap();
    let list = statuses(&spec, &copy.path().display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "dir-link"), Status::Same);
    assert_eq!(status_of(&list, "file-link"), Status::Different);
    assert_eq!(status_of(&list, "real/up"), Status::LeftOnly);

    // Copying recreates the link instead of writing its target as a file.
    let (l, r) = open_pair(
        &SourceSpec::parse(&spec),
        &SourceSpec::parse(&copy.path().display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    self::copy(&l, &r, "file-link").unwrap();
    assert_eq!(fs::read_link(copy.path().join("file-link")).unwrap(), Path::new("other.txt"));
}

fn docx(text: &str, minute: u8) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut buf);
    let time = zip::DateTime::from_date_and_time(2026, 1, 1, 12, minute, 0).unwrap();
    let opts = zip::write::SimpleFileOptions::default().last_modified_time(time);
    zip.start_file("word/document.xml", opts).unwrap();
    let xml = format!(
        r#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p><w:p><w:r><w:t xml:space="preserve">A &amp; B</w:t></w:r></w:p></w:body></w:document>"#
    );
    zip.write_all(xml.as_bytes()).unwrap();
    zip.finish().unwrap();
    buf.into_inner()
}

fn png(compression: image::codecs::png::CompressionType, red: u8) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([red, 10, 10, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    let encoder =
        image::codecs::png::PngEncoder::new_with_quality(&mut out, compression, image::codecs::png::FilterType::Sub);
    img.write_with_encoder(encoder).unwrap();
    out.into_inner()
}

#[test]
fn documents_and_images_compare_by_content() {
    use image::codecs::png::CompressionType::{Best, Fast};
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    fs::write(a.path().join("same.docx"), docx("Hello", 1)).unwrap();
    fs::write(b.path().join("same.docx"), docx("Hello", 2)).unwrap();
    fs::write(a.path().join("changed.docx"), docx("Hello", 1)).unwrap();
    fs::write(b.path().join("changed.docx"), docx("Hallo", 1)).unwrap();
    fs::write(a.path().join("same.png"), png(Fast, 200)).unwrap();
    fs::write(b.path().join("same.png"), png(Best, 200)).unwrap();
    fs::write(a.path().join("changed.png"), png(Fast, 200)).unwrap();
    fs::write(b.path().join("changed.png"), png(Fast, 201)).unwrap();
    assert_ne!(fs::read(a.path().join("same.png")).unwrap(), fs::read(b.path().join("same.png")).unwrap());

    let (pa, pb) = (a.path().display().to_string(), b.path().display().to_string());
    let list = statuses(&pa, &pb, &CompareOptions::default());
    assert_eq!(status_of(&list, "same.docx"), Status::Similar);
    assert_eq!(status_of(&list, "changed.docx"), Status::Different);
    assert_eq!(status_of(&list, "same.png"), Status::Similar);
    assert_eq!(status_of(&list, "changed.png"), Status::Different);

    let bytes_only = CompareOptions { compare_contents: false, ..Default::default() };
    let list = statuses(&pa, &pb, &bytes_only);
    assert_eq!(status_of(&list, "same.docx"), Status::Different);

    // The document view shows the text, entities decoded.
    let text = parallax_core::convert::render(
        parallax_core::convert::View::Document,
        "a.docx",
        &fs::read(a.path().join("same.docx")).unwrap(),
    )
    .unwrap();
    assert_eq!(text, "Hello\nA & B\n");
}

/// An archive of the given type holding `files`.
fn archive_bytes(kind: &str, files: &[(&str, &str)]) -> Vec<u8> {
    use std::io::Write as _;
    if kind == "zip" {
        return zip_bytes(files);
    }
    if kind.starts_with("7z") {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), files);
        let mut writer = sevenz_rust2::ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
        if kind == "7z" {
            writer.push_source_path(dir.path(), |_| true).unwrap();
        } else {
            writer.push_source_path_non_solid(dir.path(), |_| true).unwrap();
        }
        return writer.finish().unwrap().into_inner();
    }
    let mut tar = tar::Builder::new(Vec::new());
    for (path, content) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, path, content.as_bytes()).unwrap();
    }
    let raw = tar.into_inner().unwrap();
    match kind {
        "tar" => raw,
        "tar.gz" => {
            let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(&raw).unwrap();
            enc.finish().unwrap()
        }
        "tar.bz2" => {
            let mut enc = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            enc.write_all(&raw).unwrap();
            enc.finish().unwrap()
        }
        "tar.xz" => {
            let mut enc = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
            enc.write_all(&raw).unwrap();
            enc.finish().unwrap()
        }
        "tar.zst" => ruzstd::encoding::compress_to_vec(&raw[..], ruzstd::encoding::CompressionLevel::Fastest),
        _ => unreachable!(),
    }
}

/// With `open_archives` off, archives are compared as files and opened on request.
#[test]
fn archives_on_demand() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let same = zip_bytes(&[("x.txt", "1")]);
    let outer = |inner: &[u8], text: &str| {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut buf);
        zip.start_file("lib/inner.jar", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(inner).unwrap();
        zip.start_file("readme.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
        zip.finish().unwrap();
        buf.into_inner()
    };
    fs::write(a.path().join("same.zip"), &same).unwrap();
    fs::write(b.path().join("same.zip"), &same).unwrap();
    fs::write(a.path().join("app.zip"), outer(&zip_bytes(&[("c.class", "old")]), "r")).unwrap();
    fs::write(b.path().join("app.zip"), outer(&zip_bytes(&[("c.class", "new")]), "r")).unwrap();
    fs::write(a.path().join("only.zip"), &same).unwrap();
    let open = |p: &Path| SourceSpec::parse(&p.display().to_string());
    let (l, r) = open_pair(&open(a.path()), &open(b.path()), SourceOptions::default(), false).unwrap();
    let opts = CompareOptions { open_archives: false, ..Default::default() };
    let result = compare::compare(&l, &r, &opts, &Control::default()).unwrap();
    let node = |name: &str| result.root.children().iter().find(|c| c.name() == name).unwrap();
    assert!(node("same.zip").unexpanded() && node("same.zip").status == Status::Same);
    assert!(node("app.zip").unexpanded() && node("app.zip").status == Status::Different);
    assert!(node("only.zip").unexpanded() && node("only.zip").status == Status::LeftOnly);
    assert_eq!(result.summary.files, 3);
    // Opened: its entries, with the nested archive closed again.
    let app = compare::compare_path(&l, &r, "app.zip", &opts, &Control::default()).unwrap().root;
    assert_eq!(app.status, Status::Different);
    let lib = app.children().iter().find(|c| c.name() == "lib").unwrap();
    assert!(lib.children()[0].unexpanded() && lib.children()[0].status == Status::Different);
    let inner = compare::compare_path(&l, &r, "app.zip/lib/inner.jar", &opts, &Control::default()).unwrap().root;
    assert_eq!(inner.children()[0].status, Status::Different);
    // Patterns that need to look inside open the archives.
    let txt = CompareOptions { includes: vec!["*.txt".into()], ..opts.clone() };
    let result = compare::compare(&l, &r, &txt, &Control::default()).unwrap();
    assert!(!node_of(&result.root, "app.zip").unexpanded());
}

/// A compare reports the folders it listed and the entries it finished as it goes.
#[test]
fn partial_results() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("d/x.txt", "1"), ("d/e/f/g/deep.txt", "1"), ("top.txt", "a")]);
    write(b.path(), &[("d/x.txt", "2"), ("d/e/f/g/deep.txt", "1")]);
    let open = |p: &Path| SourceSpec::parse(&p.display().to_string());
    let (l, r) = open_pair(&open(a.path()), &open(b.path()), SourceOptions::default(), false).unwrap();
    let control = Control::with_partial();
    compare::compare(&l, &r, &CompareOptions::default(), &control).unwrap();
    let partial = control.take_partial().unwrap();
    let dirs: Vec<&str> = partial.listed.iter().map(|l| l.dir.as_str()).collect();
    assert!(dirs.contains(&"") && dirs.contains(&"d/e/f") && !dirs.contains(&"d/e/f/g"), "{dirs:?}");
    let status = |p: &str| partial.done.iter().find(|f| f.path == p).map(|f| f.status);
    assert_eq!(status("top.txt"), Some(Status::LeftOnly));
    assert_eq!(status("d/x.txt"), Some(Status::Different));
    assert_eq!(status("d/e/f/g"), Some(Status::Same));
    assert_eq!(status("d/e/f/g/deep.txt"), None);
    assert!(control.take_partial().is_none());
}

fn node_of<'a>(root: &'a compare::Node, name: &str) -> &'a compare::Node {
    root.children().iter().find(|c| c.name() == name).unwrap()
}

/// A tar hard link has the content of the file it names from the archive root.
#[test]
fn tar_hard_links() {
    let dir = tempfile::tempdir().unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    let data = b"actual shared file data\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    tar.append_data(&mut header, "original.txt", &data[..]).unwrap();
    let mut link = tar::Header::new_gnu();
    link.set_entry_type(tar::EntryType::Link);
    link.set_size(0);
    tar.append_link(&mut link, "nested/alias.txt", "original.txt").unwrap();
    fs::write(dir.path().join("links.tar"), tar.into_inner().unwrap()).unwrap();
    write(
        &dir.path().join("plain"),
        &[("original.txt", "actual shared file data\n"), ("nested/alias.txt", "actual shared file data\n")],
    );
    let (l, r) = open_pair(
        &SourceSpec::parse(&dir.path().join("links.tar").display().to_string()),
        &SourceSpec::parse(&dir.path().join("plain").display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    let list =
        compare::flatten(&compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap().root);
    assert!(list.iter().all(|(_, s)| *s == Status::Same), "{list:?}");
    // Copied out, the link is a file with that content.
    copy(&l, &r, "nested").unwrap();
    let alias = dir.path().join("plain/nested/alias.txt");
    assert!(!fs::symlink_metadata(&alias).unwrap().file_type().is_symlink());
    assert_eq!(fs::read(&alias).unwrap(), data);
}

#[test]
fn copy_into_and_delete_from_archives() {
    for kind in ["zip", "7z", "7z-non-solid", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst"] {
        let dir = tempfile::tempdir().unwrap();
        let ext = kind.trim_end_matches("-non-solid");
        let archive = dir.path().join(format!("pack.{ext}"));
        let original =
            [("a/one.txt", "1"), ("a/two.txt", "22"), ("keep.txt", "k"), ("gone/x.txt", "x"), ("empty.txt", "")];
        fs::write(&archive, archive_bytes(kind, &original)).unwrap();
        let folder = dir.path().join("folder");
        write(
            &folder,
            &[
                ("a/one.txt", "1"),
                ("a/two.txt", "changed"),
                ("new/deep/n.txt", "n"),
                ("other.txt", "o"),
                ("empty.txt", ""),
            ],
        );

        let spec = |p: &Path| SourceSpec::parse(&p.display().to_string());
        let (l, r) = open_pair(&spec(&archive), &spec(&folder), SourceOptions::default(), false).unwrap();
        let opts = CompareOptions::default();
        let refresh = |path: &str| compare::compare_path(&l, &r, path, &opts, &Control::default()).unwrap().root.status;
        assert!(l.info.writable, "{kind}");
        assert_eq!(copy(&r, &l, "a/two.txt").unwrap(), 1, "{kind}");
        assert_eq!(refresh("a/two.txt"), Status::Same, "{kind}");
        // An empty file first, then folders: see the 7z header check below.
        copy(&r, &l, "empty.txt").unwrap();
        assert_eq!(copy(&r, &l, "new").unwrap(), 1, "{kind}");
        assert_eq!(refresh("new"), Status::Same, "{kind}");
        delete(&l, "gone").unwrap();
        delete(&l, "keep.txt").unwrap();

        // A fresh look at the file on disk.
        let list = statuses(&archive.display().to_string(), &folder.display().to_string(), &opts);
        let expect = [
            ("a/one.txt", Status::Same),
            ("a/two.txt", Status::Same),
            ("new/deep/n.txt", Status::Same),
            ("other.txt", Status::RightOnly),
        ];
        for (path, status) in expect {
            assert_eq!(status_of(&list, path), status, "{kind}: {path}");
        }
        assert!(!list.iter().any(|(p, _)| p.starts_with("gone") || p == "keep.txt"), "{kind}: {list:?}");
        assert_eq!(status_of(&list, "empty.txt"), Status::Same, "{kind}");
        if ext == "7z" {
            // 7-Zip rejects the header when a folder follows the last empty file, since
            // sevenz-rust2 then writes the empty-file vector too short.
            let data = fs::read(&archive).unwrap();
            let parsed =
                sevenz_rust2::Archive::read(&mut std::io::Cursor::new(&data[..]), &sevenz_rust2::Password::empty())
                    .unwrap();
            let without_data: Vec<_> = parsed.files.iter().filter(|f| !f.has_stream).collect();
            assert!(without_data.iter().any(|f| !f.is_directory), "{kind}: the empty file has no data");
            assert!(!without_data.last().unwrap().is_directory, "{kind}: {}", without_data.last().unwrap().name);
        }
        let leftovers: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(leftovers.len(), 2, "{kind}: temporary files left: {leftovers:?}");
    }
}

#[test]
fn write_into_nested_archives() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    write(&left, &[("lib/x.txt", "x")]);
    let inner = archive_bytes("tar.gz", &[("x.txt", "old")]);
    let outer = {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut buf);
        zip.start_file("readme.md", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"hi").unwrap();
        zip.start_file("lib.tar.gz", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(&inner).unwrap();
        zip.finish().unwrap();
        buf.into_inner()
    };
    let right = dir.path().join("right");
    fs::create_dir_all(&right).unwrap();
    fs::write(right.join("bundle.zip"), outer).unwrap();
    // Left: a folder named like the right side's nested archive path.
    fs::create_dir_all(left.join("bundle.zip")).unwrap();
    fs::rename(left.join("lib"), left.join("bundle.zip/lib.tar.gz")).unwrap();

    let spec = |p: &Path| SourceSpec::parse(&p.display().to_string());
    let (l, r) = open_pair(&spec(&left), &spec(&right), SourceOptions::default(), false).unwrap();
    copy(&l, &r, "bundle.zip/lib.tar.gz/x.txt").unwrap();
    let list = statuses(&left.display().to_string(), &right.display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "bundle.zip/lib.tar.gz/x.txt"), Status::Same);
    assert_eq!(status_of(&list, "bundle.zip/readme.md"), Status::RightOnly);
}

#[test]
fn git_revisions_stay_read_only() {
    let repo = make_repo();
    let other = tempfile::tempdir().unwrap();
    write(other.path(), &[("new.txt", "n")]);
    let (l, r) = open_pair(
        &SourceSpec::parse(&format!("{}@main", repo.path().display())),
        &SourceSpec::parse(&other.path().display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    assert!(!l.info.writable);
    assert!(matches!(copy(&r, &l, "new.txt"), Err(parallax_core::Error::Unsupported(_))));
}

#[test]
fn zip_rewrite_keeps_entries_as_stored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pack.zip");
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut buf);
    // Info-ZIP's Unix UID/GID field, which the `zip` tool writes for every entry.
    let mut options = zip::write::FullFileOptions::default();
    options.add_extra_field(0x7875, [1, 4, 0, 0, 0, 0, 4, 0, 0, 0, 0], false).unwrap();
    zip.start_file("old.txt", options).unwrap();
    zip.write_all(b"old").unwrap();
    zip.set_comment("release 1").unwrap();
    zip.finish().unwrap();
    fs::write(&path, buf.into_inner()).unwrap();
    let folder = dir.path().join("folder");
    write(&folder, &[("new.txt", "new")]);

    let (l, r) = open_pair(
        &SourceSpec::parse(&path.display().to_string()),
        &SourceSpec::parse(&folder.display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    copy(&r, &l, "new.txt").unwrap();

    let mut zip = zip::ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
    assert_eq!(zip.comment(), b"release 1");
    let old = zip.by_name("old.txt").unwrap();
    let extra = old.extra_data().unwrap_or_default();
    assert!(extra.windows(2).any(|w| w == [0x75, 0x78]), "{extra:?}");
    drop(old);
    assert_eq!(std::io::read_to_string(zip.by_name("new.txt").unwrap()).unwrap(), "new");
}

#[test]
fn cancelled_copy_into_an_archive_leaves_it_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("pack.zip");
    fs::write(&zip, zip_bytes(&[("a.txt", "a")])).unwrap();
    let before = fs::read(&zip).unwrap();
    let folder = dir.path().join("folder");
    write(&folder, &[("b.txt", "b"), ("c/d.txt", "d")]);
    let (l, r) = open_pair(
        &SourceSpec::parse(&zip.display().to_string()),
        &SourceSpec::parse(&folder.display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    let progress = Progress::default();
    progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let paths = ["b.txt".to_string(), "c".to_string()];
    assert!(matches!(
        ops::copy(&r, &l, &paths, &compare::Filter::none(), &progress),
        Err(parallax_core::Error::Cancelled)
    ));
    assert_eq!(fs::read(&zip).unwrap(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2, "no temporary file left");

    // Not cancelled: both paths go in, with one rewrite counted by the progress.
    let progress = Progress::default();
    assert_eq!(ops::copy(&r, &l, &paths, &compare::Filter::none(), &progress).unwrap(), 2);
    let list = statuses(&zip.display().to_string(), &folder.display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "c/d.txt"), Status::Same);
    let done = progress.done.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(done, progress.total.load(std::sync::atomic::Ordering::Relaxed));
}

#[cfg(target_os = "linux")]
#[test]
fn delete_moves_to_the_trash() {
    let dir = tempfile::tempdir().unwrap();
    // A trash of its own, on the same file system as the files.
    // SAFETY: no other test reads XDG_DATA_HOME.
    unsafe { std::env::set_var("XDG_DATA_HOME", dir.path().join("data")) };
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    write(&a, &[("x.txt", "x")]);
    write(&b, &[("x.txt", "x"), ("folder/y.txt", "y")]);
    let (_, r) = open_pair(
        &SourceSpec::parse(&a.display().to_string()),
        &SourceSpec::parse(&b.display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    let paths = ["x.txt".to_string(), "folder".to_string()];
    let not_trashed = ops::delete(&r, &paths, Removal::Trash, &Progress::default()).unwrap();
    assert!(not_trashed.is_empty());
    assert!(!b.join("x.txt").exists() && !b.join("folder").exists());
    let trashed: Vec<_> =
        fs::read_dir(dir.path().join("data/Trash/files")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(trashed.len(), 2, "{trashed:?}");
}

#[test]
fn refresh_sees_changes_made_outside() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("pack.zip");
    fs::write(&zip, zip_bytes(&[("a.txt", "a")])).unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    write(&repo, &[("a.txt", "a")]);
    let (l, r) = open_pair(
        &SourceSpec::parse(&zip.display().to_string()),
        &SourceSpec::parse(&repo.display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    let compare_all =
        || compare::flatten(&compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap().root);
    assert_eq!(status_of(&compare_all(), "a.txt"), Status::Same);

    // Another program replaces the archive and adds a file to the folder.
    fs::write(&zip, zip_bytes(&[("a.txt", "changed")])).unwrap();
    write(&repo, &[("new.txt", "n")]);
    l.vfs.changed(&l.path(""));
    r.vfs.changed(&r.path(""));
    let list = compare_all();
    assert_eq!(status_of(&list, "a.txt"), Status::Different);
    assert_eq!(status_of(&list, "new.txt"), Status::RightOnly);
}

/// Java classes that differ only in debug info are "similar", also inside jars.
#[test]
fn java_classes_and_jars() {
    let fixture =
        |name: &str| fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/java").join(name)).unwrap();
    let (v1, shifted, v2, item) = (
        fixture("OrderService-v1.class"),
        fixture("OrderService-v1-shifted.class"),
        fixture("OrderService-v2.class"),
        fixture("OrderService-Item.class"),
    );
    let dir = tempfile::tempdir().unwrap();
    let class = "com/example/shop/OrderService.class";
    let item_class = "com/example/shop/OrderService$Item.class";
    fs::write(dir.path().join("app-1.0.jar"), zip_raw(&[(class, &v1), (item_class, &item)])).unwrap();
    fs::write(dir.path().join("app-1.0-rebuilt.jar"), zip_raw(&[(class, &shifted), (item_class, &item)])).unwrap();
    fs::write(dir.path().join("app-1.1.jar"), zip_raw(&[(class, &v2), (item_class, &item)])).unwrap();
    let jar = |name: &str| dir.path().join(name).display().to_string();

    let rebuilt = statuses(&jar("app-1.0.jar"), &jar("app-1.0-rebuilt.jar"), &CompareOptions::default());
    assert_eq!(status_of(&rebuilt, class), Status::Similar);
    assert_eq!(status_of(&rebuilt, item_class), Status::Same);
    let changed = statuses(&jar("app-1.0.jar"), &jar("app-1.1.jar"), &CompareOptions::default());
    assert_eq!(status_of(&changed, class), Status::Different);

    let reason = parallax_core::convert::content_equal("OrderService.class", &v1, &shifted);
    assert_eq!(reason, Some("same code, only debug info or constant pool layout differ"));
    let without_rules = CompareOptions { compare_contents: false, ..CompareOptions::default() };
    let rebuilt = statuses(&jar("app-1.0.jar"), &jar("app-1.0-rebuilt.jar"), &without_rules);
    assert_eq!(status_of(&rebuilt, class), Status::Different);
}

#[test]
fn file_history_and_git_location() {
    let dir = make_repo();
    let repo = dir.path();
    write(repo, &[("src/cart.ts", "export const MAX = 75;\n")]);
    git(repo, &["commit", "-q", "-am", "raise the limit"]);
    let git_repo = parallax_core::vfs::git::GitRepo::discover(repo).unwrap();

    let log = git_repo.file_log("HEAD", "src/cart.ts", 50, 1000).unwrap();
    let summaries: Vec<&str> = log.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(summaries, ["raise the limit", "initial"]);
    // Commits on another branch count from there; the limit applies.
    let log = git_repo.file_log("feature", "src/cart.ts", 50, 1000).unwrap();
    assert_eq!(log.iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["feature work", "initial"]);
    assert_eq!(git_repo.file_log("HEAD", "src/cart.ts", 1, 1000).unwrap().len(), 1);
    assert!(git_repo.file_log("HEAD", "missing.txt", 50, 1000).unwrap().is_empty());

    // A file in the working tree is found in its repository.
    let local = SourceSpec::Local { path: repo.join("src/cart.ts").display().to_string() };
    let at = local.git_location().unwrap();
    assert_eq!(at.path, "src/cart.ts");
    assert_eq!(at.rev, None);
    assert_eq!(fs::canonicalize(&at.repo).unwrap(), fs::canonicalize(repo).unwrap());
    let rev = SourceSpec::parse(&format!("{}@feature:src/cart.ts", repo.display()));
    assert_eq!(rev.git_location().unwrap().rev.as_deref(), Some("feature"));

    // Branch names complete after `repo@`.
    let done = parallax_core::source::complete(&format!("{}@fe", repo.display()), 10);
    let texts: Vec<_> = done.iter().map(|c| c.text.clone()).collect();
    assert_eq!(texts, [format!("{}@feature", repo.display())]);
    assert_eq!(done[0].kind, parallax_core::source::CompletionKind::Ref);
}

fn pair(left: &Path, right: &Path) -> (Source, Source) {
    open_pair(
        &SourceSpec::parse(&left.display().to_string()),
        &SourceSpec::parse(&right.display().to_string()),
        SourceOptions::default(),
        false,
    )
    .unwrap()
}

/// The same file on both sides: one folder opened twice, or a hard link. Copying
/// it must not truncate it (large files are read through a memory map).
#[test]
fn copying_a_file_onto_itself_keeps_it() {
    let a = tempfile::tempdir().unwrap();
    let big = vec![b'A'; 512 * 1024];
    fs::write(a.path().join("big.bin"), &big).unwrap();
    fs::write(a.path().join("small.txt"), "small").unwrap();
    let (l, r) = pair(a.path(), a.path());
    copy(&l, &r, "big.bin").unwrap();
    copy(&l, &r, "small.txt").unwrap();
    assert_eq!(fs::read(a.path().join("big.bin")).unwrap(), big);
    assert_eq!(fs::read_to_string(a.path().join("small.txt")).unwrap(), "small");

    #[cfg(unix)]
    {
        let b = tempfile::tempdir().unwrap();
        fs::hard_link(a.path().join("big.bin"), b.path().join("big.bin")).unwrap();
        let (l, r) = pair(a.path(), b.path());
        copy(&l, &r, "big.bin").unwrap();
        assert_eq!(fs::read(a.path().join("big.bin")).unwrap(), big);
    }
}

/// A symlink on the destination side is replaced by the copied file; the file it
/// points to stays as it is.
#[cfg(unix)]
#[test]
fn copying_over_a_symlink_replaces_the_link() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(a.path().join("link"), "new content").unwrap();
    fs::write(outside.path().join("outside.txt"), "DO NOT OVERWRITE").unwrap();
    std::os::unix::fs::symlink(outside.path().join("outside.txt"), b.path().join("link")).unwrap();
    let (l, r) = pair(a.path(), b.path());
    assert_eq!(copy(&l, &r, "link").unwrap(), 1);
    assert_eq!(fs::read_to_string(outside.path().join("outside.txt")).unwrap(), "DO NOT OVERWRITE");
    assert!(!fs::symlink_metadata(b.path().join("link")).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(b.path().join("link")).unwrap(), "new content");
}

#[cfg(unix)]
#[test]
fn copying_keeps_the_executable_bit() {
    use std::os::unix::fs::PermissionsExt;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("tools/script.sh", "#!/bin/sh\n"), ("tools/notes.txt", "x")]);
    fs::set_permissions(a.path().join("tools/script.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(a.path().join("tools/notes.txt"), fs::Permissions::from_mode(0o640)).unwrap();
    let (l, r) = pair(a.path(), b.path());
    copy(&l, &r, "tools").unwrap();
    let mode = |p: &str| fs::metadata(b.path().join(p)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode("tools/script.sh"), 0o755);
    assert_eq!(mode("tools/notes.txt"), 0o640);
    // Over an existing file too.
    fs::write(a.path().join("tools/script.sh"), "#!/bin/sh\necho\n").unwrap();
    copy(&l, &r, "tools/script.sh").unwrap();
    assert_eq!(mode("tools/script.sh"), 0o755);
}

/// Two different payloads with the same CRC32 and size: by default the stored CRC32
/// settles it (fast, without decompressing); verifying compares the bytes, inside
/// zips and against a plain file.
#[test]
fn equal_crc32_with_and_without_verifying() {
    let a: &[u8] = &[0x13, 0x51, 0x7a, 0x08, 0xbf, 0xc8, 0xc2, 0x63];
    let b: &[u8] = &[0x5d, 0xfc, 0xf5, 0x23, 0x46, 0x54, 0x0e, 0xd9];
    assert_eq!(crc32fast::hash(a), crc32fast::hash(b));
    let dir = tempfile::tempdir().unwrap();
    let (left, right) = (dir.path().join("l.zip"), dir.path().join("r.zip"));
    fs::write(&left, zip_raw(&[("payload.bin", a)])).unwrap();
    fs::write(&right, zip_raw(&[("payload.bin", b)])).unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("payload.bin"), b).unwrap();
    let (left, right, folder) = (left.display().to_string(), right.display().to_string(), folder.display().to_string());

    let trusting = CompareOptions::default();
    assert_eq!(status_of(&statuses(&left, &right, &trusting), "payload.bin"), Status::Same);

    let verifying = CompareOptions { verify_checksums: true, ..Default::default() };
    assert_eq!(status_of(&statuses(&left, &right, &verifying), "payload.bin"), Status::Different);
    assert_eq!(status_of(&statuses(&left, &folder, &verifying), "payload.bin"), Status::Different);
    // Equal data with an equal CRC is still the same.
    assert_eq!(status_of(&statuses(&right, &folder, &verifying), "payload.bin"), Status::Same);
}

/// A stored zip entry with one byte of its data changed and its CRC32 left as it
/// was: what a damaged backup archive looks like.
fn damaged_zip(files: &[(&str, &[u8])], damage: &str) -> Vec<u8> {
    damaged_zip_at(files, damage, 0)
}

/// As [`damaged_zip`], changing the byte at `offset` in the entry's data.
fn damaged_zip_at(files: &[(&str, &[u8])], damage: &str, offset: usize) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut buf);
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (path, content) in files {
        zip.start_file(*path, stored).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap();
    let mut bytes = buf.into_inner();
    let content = files.iter().find(|(p, _)| *p == damage).unwrap().1;
    let at = bytes.windows(content.len()).position(|w| w == content).unwrap();
    bytes[at + offset] ^= 0x20;
    bytes
}

/// Verifying checks every archive entry against the CRC32 its archive stores:
/// two copies damaged alike are equal to each other, but both are reported, and
/// so is a damaged entry on one side only. Without verifying, the stored CRC32
/// settles equality and the result says so.
#[test]
fn verifying_finds_damaged_archive_entries() {
    let payload: &[u8] = b"backup payload, long enough to find again";
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).display().to_string();
    let damaged = damaged_zip(&[("data.bin", payload), ("only.bin", b"one-sided entry")], "data.bin");
    fs::write(path("a.zip"), &damaged).unwrap();
    fs::write(path("b.zip"), &damaged).unwrap();
    fs::write(path("healthy.zip"), zip_raw(&[("data.bin", payload)])).unwrap();
    let one_sided = damaged_zip(&[("data.bin", payload), ("only.bin", b"one-sided entry")], "only.bin");
    fs::write(path("one-sided.zip"), &one_sided).unwrap();

    let trusting = CompareOptions::default();
    assert_eq!(status_of(&statuses(&path("a.zip"), &path("b.zip"), &trusting), "data.bin"), Status::Same);
    assert_eq!(status_of(&statuses(&path("a.zip"), &path("healthy.zip"), &trusting), "data.bin"), Status::Same);

    let verifying = CompareOptions { verify_checksums: true, ..Default::default() };
    assert_eq!(status_of(&statuses(&path("a.zip"), &path("b.zip"), &verifying), "data.bin"), Status::Error);
    // Against a healthy copy it is not the same: damaged (read to its end) or
    // different (where a long entry stops at the first differing byte).
    let against_healthy = status_of(&statuses(&path("a.zip"), &path("healthy.zip"), &verifying), "data.bin");
    assert!(matches!(against_healthy, Status::Error | Status::Different), "{against_healthy:?}");
    let list = statuses(&path("one-sided.zip"), &path("healthy.zip"), &verifying);
    assert_eq!(status_of(&list, "data.bin"), Status::Same);
    assert_eq!(status_of(&list, "only.bin"), Status::Error);
    // The message names the damage.
    let (l, r) = open_pair(
        &SourceSpec::parse(&path("a.zip")),
        &SourceSpec::parse(&path("b.zip")),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    let result = compare::compare(&l, &r, &verifying, &Control::default()).unwrap();
    let node = result.root.children().iter().find(|n| n.name() == "data.bin").unwrap();
    assert!(node.message().unwrap().contains("does not match the CRC32"), "{:?}", node.message());
    assert_eq!(result.summary.errors, 1);
}

/// Content comparison ignores permissions and times; with `compare_metadata`
/// (for backups) a file with equal content but other permissions or another
/// modification time is different, and says why.
/// An archive inside an archive, compared as a file (archives left closed, as
/// the app does): verifying checks it against the outer archive's CRC32 too, on
/// both sides and on one side only.
#[test]
fn verifying_checks_nested_archives_compared_as_files() {
    let inner = zip_raw(&[("doc.txt", b"inner document, long enough to stand out")]);
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).display().to_string();
    let damaged = damaged_zip_at(&[("inner.zip", &inner), ("x.txt", b"x")], "inner.zip", 40);
    fs::write(path("a.zip"), &damaged).unwrap();
    fs::write(path("b.zip"), &damaged).unwrap();
    fs::write(path("c.zip"), zip_raw(&[("x.txt", b"x")])).unwrap();
    let lazy = CompareOptions { open_archives: false, ..Default::default() };
    assert_eq!(status_of(&statuses(&path("a.zip"), &path("b.zip"), &lazy), "inner.zip"), Status::Same);
    let verifying = CompareOptions { verify_checksums: true, ..lazy };
    assert_eq!(status_of(&statuses(&path("a.zip"), &path("b.zip"), &verifying), "inner.zip"), Status::Error);
    assert_eq!(status_of(&statuses(&path("a.zip"), &path("c.zip"), &verifying), "inner.zip"), Status::Error);
}

/// A text entry whose bytes differ only in a byte order mark is read whole to
/// compare its text; with verifying, that read is checked too, so a damaged
/// entry is not taken as similar.
#[test]
fn verifying_checks_whole_reads_after_a_stream_comparison() {
    // Longer than what a stream comparison reads before stopping at the first
    // difference (the mark), so only the whole read reaches the end.
    let text = "the same text in both, but for the byte order mark\n".repeat(400);
    let with_bom = [&b"\xEF\xBB\xBF"[..], text.replacen("mark", "marK", 1).as_bytes()].concat();
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).display().to_string();
    // Damage turns "marK" into "mark": the text matches, the stored CRC32 does not.
    let at = with_bom.windows(4).position(|w| w == b"marK").unwrap() + 3;
    fs::write(path("bom.zip"), damaged_zip_at(&[("t.txt", &with_bom)], "t.txt", at)).unwrap();
    fs::write(path("plain.zip"), zip_raw(&[("t.txt", text.as_bytes())])).unwrap();
    assert_eq!(
        status_of(&statuses(&path("bom.zip"), &path("plain.zip"), &CompareOptions::default()), "t.txt"),
        Status::Similar
    );
    let verifying = CompareOptions { verify_checksums: true, ..Default::default() };
    assert_eq!(status_of(&statuses(&path("bom.zip"), &path("plain.zip"), &verifying), "t.txt"), Status::Error);
}

#[cfg(unix)]
#[test]
fn permissions_and_times_count_when_asked() {
    use std::os::unix::fs::PermissionsExt;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("run.sh", "#!/bin/sh\n"), ("data.txt", "same")]);
    write(b.path(), &[("run.sh", "#!/bin/sh\n"), ("data.txt", "same")]);
    fs::set_permissions(a.path().join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(b.path().join("run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for (dir, offset) in [(a.path(), 0), (b.path(), 1)] {
        // One second apart: within the tolerance.
        let file = fs::File::options().write(true).open(dir.join("data.txt")).unwrap();
        file.set_modified(when + std::time::Duration::from_secs(offset)).unwrap();
    }
    let (left, right) = (a.path().display().to_string(), b.path().display().to_string());
    let plain = statuses(&left, &right, &CompareOptions::default());
    assert_eq!(status_of(&plain, "run.sh"), Status::Same);
    let backup = CompareOptions { compare_metadata: true, ..Default::default() };
    let list = statuses(&left, &right, &backup);
    assert_eq!(status_of(&list, "run.sh"), Status::Different);
    assert_eq!(status_of(&list, "data.txt"), Status::Same);
    // Ten seconds apart: different.
    let file = fs::File::options().write(true).open(b.path().join("data.txt")).unwrap();
    file.set_modified(when + std::time::Duration::from_secs(10)).unwrap();
    let (l, r) =
        open_pair(&SourceSpec::parse(&left), &SourceSpec::parse(&right), SourceOptions::default(), false).unwrap();
    let result = compare::compare(&l, &r, &backup, &Control::default()).unwrap();
    let message = |name: &str| {
        let node = result.root.children().iter().find(|n| n.name() == name).unwrap();
        (node.status, node.message().map(str::to_string))
    };
    assert_eq!(message("run.sh"), (Status::Different, Some("same content, but other permissions".into())));
    assert_eq!(message("data.txt"), (Status::Different, Some("same content, but another modification time".into())));

    // An archive left closed is compared as a file, its permissions too.
    let zip = zip_bytes(&[("x.txt", "x")]);
    for (dir, mode) in [(a.path(), 0o644), (b.path(), 0o600)] {
        fs::write(dir.join("pack.zip"), &zip).unwrap();
        fs::set_permissions(dir.join("pack.zip"), fs::Permissions::from_mode(mode)).unwrap();
    }
    let closed = CompareOptions { open_archives: false, ..Default::default() };
    assert_eq!(status_of(&statuses(&left, &right, &closed), "pack.zip"), Status::Same);
    let closed_backup = CompareOptions { compare_metadata: true, ..closed };
    let result = compare::compare(&l, &r, &closed_backup, &Control::default()).unwrap();
    let node = result.root.children().iter().find(|n| n.name() == "pack.zip").unwrap();
    assert_eq!((node.status, node.message()), (Status::Different, Some("same content, but other permissions")));
}

#[cfg(unix)]
#[test]
fn a_symlink_is_not_a_file_with_its_target_as_content() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("real.txt", a.path().join("link")).unwrap();
    fs::write(b.path().join("link"), "real.txt").unwrap();
    let list = statuses(&a.path().display().to_string(), &b.path().display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "link"), Status::Different);
}

/// A symlink copied into a 7z archive is read back as a symlink and copied out as one.
#[cfg(unix)]
#[test]
fn symlinks_survive_a_round_trip_through_7z() {
    for kind in ["7z", "7z-non-solid"] {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("pack.7z");
        fs::write(&archive, archive_bytes(kind, &[("keep.txt", "k")])).unwrap();
        let src = dir.path().join("src");
        write(&src, &[("real.txt", "real")]);
        std::os::unix::fs::symlink("real.txt", src.join("link")).unwrap();
        std::os::unix::fs::symlink("missing", src.join("dangling")).unwrap();
        let (s, z) = pair(&src, &archive);
        copy(&s, &z, "link").unwrap();
        copy(&s, &z, "dangling").unwrap();
        let (_, z) = pair(&src, &archive);
        assert_eq!(z.stat("link").unwrap().kind, EntryKind::Symlink, "{kind}");
        assert_eq!(z.stat("keep.txt").unwrap().kind, EntryKind::File, "{kind}");
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        let (z, o) = pair(&archive, &out);
        copy(&z, &o, "link").unwrap();
        copy(&z, &o, "dangling").unwrap();
        assert_eq!(fs::read_link(out.join("link")).unwrap(), Path::new("real.txt"), "{kind}");
        assert_eq!(fs::read_link(out.join("dangling")).unwrap(), Path::new("missing"), "{kind}");
    }
}

/// A zip with data in front of it, like a self-extracting archive (`cat stub zip`):
/// opened by detecting where the archive starts.
#[test]
fn zips_with_data_in_front_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut data = vec![b'M'; 4096];
    data.extend(zip_bytes(&[("a/x.txt", "x"), ("y.txt", "y")]));
    fs::write(dir.path().join("sfx.zip"), data).unwrap();
    fs::write(dir.path().join("plain.zip"), zip_bytes(&[("a/x.txt", "x"), ("y.txt", "y")])).unwrap();
    let list = statuses(
        &dir.path().join("sfx.zip").display().to_string(),
        &dir.path().join("plain.zip").display().to_string(),
        &CompareOptions::default(),
    );
    assert_eq!(status_of(&list, "a/x.txt"), Status::Same, "{list:?}");
    assert_eq!(status_of(&list, "y.txt"), Status::Same, "{list:?}");
}

/// Entries inside zips are compared as streams: differences, line endings and
/// equal entries with different CRC32 (stored vs re-encoded) come out as before.
#[test]
fn zip_entries_compare_as_streams() {
    let dir = tempfile::tempdir().unwrap();
    let body: String = (0..20_000).map(|i| format!("line {i}\n")).collect();
    let crlf = body.replace('\n', "\r\n");
    let mut changed_late = body.clone();
    changed_late.push_str("one more\n");
    let left = zip_bytes(&[("lf.txt", &body), ("late.txt", &body), ("same.txt", &body)]);
    let right = zip_bytes(&[("lf.txt", &crlf), ("late.txt", &changed_late), ("same.txt", &body)]);
    fs::write(dir.path().join("l.zip"), left).unwrap();
    fs::write(dir.path().join("r.zip"), right).unwrap();
    let (l, r) = (dir.path().join("l.zip").display().to_string(), dir.path().join("r.zip").display().to_string());
    let list = statuses(&l, &r, &CompareOptions::default());
    assert_eq!(status_of(&list, "lf.txt"), Status::Similar);
    assert_eq!(status_of(&list, "late.txt"), Status::Different);
    assert_eq!(status_of(&list, "same.txt"), Status::Same);
    let strict = CompareOptions { ignore_line_endings: false, ..Default::default() };
    assert_eq!(status_of(&statuses(&l, &r, &strict), "lf.txt"), Status::Different);
    // Against a folder: the plain file on one side, the zip entry streamed on the other.
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("lf.txt"), &crlf).unwrap();
    fs::write(folder.join("same.txt"), &body).unwrap();
    let list = statuses(&l, &folder.display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "lf.txt"), Status::Similar);
    assert_eq!(status_of(&list, "same.txt"), Status::Same);
}

/// Include patterns: only matching files are compared and listed, folders without
/// any are left out, and a matching folder takes everything in it.
#[test]
fn include_patterns_select_files() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(
        a.path(),
        &[
            ("src/Main.java", "class Main {}"),
            ("src/util/Helper.JAVA", "x"),
            ("src/readme.txt", "a"),
            ("docs/guide.md", "a"),
            ("tools/hello_world.c", "a"),
            ("gen/out.txt", "a"),
        ],
    );
    write(
        b.path(),
        &[
            ("src/Main.java", "class Main { }"),
            ("src/util/Helper.JAVA", "x"),
            ("src/readme.txt", "b"),
            ("docs/guide.md", "b"),
            ("tools/hello_world.c", "b"),
            ("gen/out.txt", "b"),
        ],
    );
    let (l, r) = (a.path().display().to_string(), b.path().display().to_string());
    let opts = CompareOptions { includes: vec!["*.java".into(), "*hello*w*c".into()], ..Default::default() };
    let list = statuses(&l, &r, &opts);
    let paths: Vec<&str> = list.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(
        paths,
        ["src", "src/util", "src/util/Helper.JAVA", "src/Main.java", "tools", "tools/hello_world.c"],
        "{list:?}"
    );
    assert_eq!(status_of(&list, "src/util/Helper.JAVA"), Status::Same);
    assert_eq!(status_of(&list, "tools/hello_world.c"), Status::Different);
    // A pattern with a slash matches the path; a matching folder takes all it holds.
    let opts = CompareOptions { includes: vec!["src/*.txt".into(), "gen".into()], ..Default::default() };
    let list = statuses(&l, &r, &opts);
    let paths: Vec<&str> = list.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(paths, ["gen", "gen/out.txt", "src", "src/readme.txt"], "{list:?}");
}

/// Paths that name something outside the compared folders are refused by the
/// operations themselves, not only by the UI that built them.
#[test]
fn operations_cannot_leave_the_compared_folders() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    write(&a, &[("file.txt", "left"), ("sub/inside.txt", "in")]);
    write(&b, &[("file.txt", "right")]);
    fs::write(dir.path().join("outside.txt"), "untouched").unwrap();

    let open = |p: &Path| {
        SourceSpec::Local { path: p.display().to_string() }.open(SourceOptions::default()).expect("source opens")
    };
    let (left, right) = (open(&a), open(&b));

    for path in ["../outside.txt", "sub/../../outside.txt", "/etc/passwd"] {
        assert!(ops::delete(&left, &[path.to_string()], Removal::Permanent, &Progress::default()).is_err(), "{path}");
        assert!(copy(&left, &right, path).is_err(), "{path}");
        assert!(left.vfs.read(&left.path(path)).is_err(), "{path}");
        assert!(left.vfs.local_path(&left.path(path)).is_none(), "{path}");
    }
    // The folder itself is not an entry to copy or delete.
    assert!(ops::delete(&left, &[String::new()], Removal::Permanent, &Progress::default()).is_err());
    assert!(copy(&left, &right, "").is_err());

    assert_eq!(fs::read_to_string(dir.path().join("outside.txt")).unwrap(), "untouched");
    assert!(a.join("file.txt").exists() && a.join("sub/inside.txt").exists());
    // Legitimate paths still work.
    assert!(copy(&left, &right, "sub/inside.txt").unwrap() == 1);
    assert!(b.join("sub/inside.txt").exists());
    assert!(ops::delete(&right, &["sub/inside.txt".into()], Removal::Permanent, &Progress::default()).is_ok());
}

/// The same for archives: a member name cannot be used as a path into the folder
/// that holds the archive.
#[test]
fn archive_operations_cannot_leave_the_archive() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("a.zip");
    fs::write(&archive, zip_bytes(&[("in.txt", "x"), ("dir/nested.txt", "y")])).unwrap();
    let spec = SourceSpec::Local { path: archive.display().to_string() };
    let source = spec.open(SourceOptions::default()).expect("archive opens");
    for path in ["../outside.txt", "dir/../../outside.txt", "/etc/passwd"] {
        assert!(source.vfs.read(&source.path(path)).is_err(), "{path}");
        assert!(source.vfs.stat(&source.path(path)).is_err(), "{path}");
    }
    assert!(ops::delete(&source, &[String::new()], Removal::Permanent, &Progress::default()).is_err());
}

/// A member name too deep to create is skipped instead of overflowing the stack,
/// and ordinary nesting still works.
#[test]
fn deeply_nested_archive_members_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep.tar");
    let mut tar = tar::Builder::new(fs::File::create(&path).unwrap());
    let append = |tar: &mut tar::Builder<fs::File>, name: &str, body: &str| {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, body.as_bytes()).unwrap();
    };
    append(&mut tar, "dir/file.txt", "fine");
    append(&mut tar, &format!("{}leaf.txt", "a/".repeat(5000)), "deep");
    append(&mut tar, &format!("{}leaf.txt", "b/".repeat(100)), "deeper but listed");
    tar.finish().unwrap();
    drop(tar);

    let spec = SourceSpec::Local { path: path.display().to_string() };
    let source = spec.open(SourceOptions::default()).expect("the archive opens");
    let root = source.vfs.list(&source.path("")).expect("the root lists");
    let names: Vec<&str> = root.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"dir") && names.contains(&"b"), "{names:?}");
    assert_eq!(&*source.vfs.read(&source.path("dir/file.txt")).unwrap(), b"fine");
    let ok = format!("{}leaf.txt", "b/".repeat(100));
    assert_eq!(&*source.vfs.read(&source.path(&ok)).unwrap(), b"deeper but listed");
}

/// A zip entry whose header claims a size no comparison needs is refused before
/// anything is allocated for it.
#[test]
fn zip_entries_claiming_huge_sizes_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge.zip");
    let mut bytes = zip_bytes(&[("a.txt", "small")]);
    // Set the uncompressed size to 4 GiB in the local and the central header.
    let patch = |bytes: &mut Vec<u8>, signature: [u8; 4], at: usize| {
        let start = bytes.windows(4).position(|w| w == signature).expect("header found");
        bytes[start + at..start + at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    };
    patch(&mut bytes, [0x50, 0x4b, 0x03, 0x04], 22);
    patch(&mut bytes, [0x50, 0x4b, 0x01, 0x02], 24);
    fs::write(&path, &bytes).unwrap();

    let spec = SourceSpec::Local { path: path.display().to_string() };
    let source = spec.open(SourceOptions::default()).expect("the archive opens");
    // Listing reads only headers; reading the entry is refused.
    let error = source.vfs.read(&source.path("a.txt")).unwrap_err().to_string();
    assert!(error.contains("entries are decompressed up to 2048 MiB"), "{error}");
}

/// A compressed tar that expands past the limit is refused instead of being
/// decompressed into memory or into the temporary file.
#[test]
fn tars_that_expand_too_far_are_refused() {
    use flate2::write::GzEncoder;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bomb.tar.gz");
    let mut tar = tar::Builder::new(GzEncoder::new(fs::File::create(&path).unwrap(), flate2::Compression::best()));
    let mut header = tar::Header::new_gnu();
    // Zeros inside a single member: 300 MiB, over the 256 MiB floor.
    let size = 300u64 << 20;
    header.set_size(size);
    header.set_mode(0o644);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    use std::io::Read as _;
    tar.append_data(&mut header, "zeros.bin", std::io::repeat(0).take(size)).unwrap();
    tar.into_inner().unwrap().finish().unwrap();

    // The archive is entered on the first listing, and refused there.
    let spec = SourceSpec::Local { path: path.display().to_string() };
    let source = spec.open(SourceOptions::default()).expect("the source opens");
    let error = match source.vfs.list(&source.path("")) {
        Ok(_) => panic!("the archive is refused"),
        Err(e) => e.to_string(),
    };
    assert!(error.contains("expands to more than"), "{error}");
}

/// Two sources with the same archive open: an edit through the second keeps the
/// edit made through the first, although the second read the archive before it.
#[test]
fn two_sources_writing_one_archive_keep_both_edits() {
    use parallax_core::vfs::{Change, Data};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.zip");
    fs::write(&path, zip_bytes(&[("a.txt", "ORIGINAL A"), ("b.txt", "ORIGINAL B")])).unwrap();
    let open = || SourceSpec::parse(&path.display().to_string()).open(SourceOptions::default()).unwrap();
    let (first, second) = (open(), open());
    // Both read the archive first.
    first.vfs.read(&first.path("a.txt")).unwrap();
    second.vfs.read(&second.path("b.txt")).unwrap();
    let put = |s: &Source, p: &str, text: &str| {
        let change =
            Change::Put { path: s.path(p), kind: EntryKind::File, data: Data::from_vec(text.into()), mtime: None };
        s.vfs.apply(vec![change], &Progress::default()).unwrap();
    };
    put(&first, "a.txt", "FIRST EDIT");
    put(&second, "b.txt", "SECOND EDIT");
    let fresh = open();
    let read = |p: &str| String::from_utf8(fresh.vfs.read(&fresh.path(p)).unwrap().to_vec()).unwrap();
    assert_eq!((read("a.txt").as_str(), read("b.txt").as_str()), ("FIRST EDIT", "SECOND EDIT"));
}

/// An archive replaced as a whole, by another source or another program, is read
/// again before an entry is saved into it, also when the new archive has the same
/// size and modification time: saving one entry keeps the others as they are now.
#[test]
fn entries_saved_into_a_replaced_archive_keep_the_new_contents() {
    use parallax_core::vfs::{Change, Data};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("target.zip");
    let old = zip_bytes(&[("a.txt", "OLD A"), ("b.txt", "OLD B")]);
    let new = zip_bytes(&[("a.txt", "NEW A"), ("b.txt", "NEW B")]);
    assert_eq!(old.len(), new.len());
    let open =
        |p: &std::path::Path| SourceSpec::parse(&p.display().to_string()).open(SourceOptions::default()).unwrap();
    let read = |p: &str| {
        let fresh = open(&path);
        String::from_utf8(fresh.vfs.read(&fresh.path(p)).unwrap().to_vec()).unwrap()
    };
    let put = |s: &Source, p: &str, data: &[u8]| {
        let change =
            Change::Put { path: s.path(p), kind: EntryKind::File, data: Data::from_vec(data.into()), mtime: None };
        s.vfs.apply(vec![change], &Progress::default()).unwrap();
    };
    let mtime = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let set_mtime = || fs::File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();

    // Replaced through the folder holding it, as a folder comparison copies it.
    fs::write(&path, &old).unwrap();
    set_mtime();
    let entry = open(&path);
    entry.vfs.read(&entry.path("a.txt")).unwrap();
    let folder = open(dir.path());
    put(&folder, "target.zip", &new);
    set_mtime();
    put(&entry, "a.txt", b"MY A");
    assert_eq!((read("a.txt").as_str(), read("b.txt").as_str()), ("MY A", "NEW B"));

    // Replaced by another program, with the same size and modification time.
    fs::write(&path, &old).unwrap();
    set_mtime();
    let entry = open(&path);
    entry.vfs.read(&entry.path("a.txt")).unwrap();
    fs::write(&path, &new).unwrap();
    set_mtime();
    put(&entry, "a.txt", b"MY A");
    assert_eq!((read("a.txt").as_str(), read("b.txt").as_str()), ("MY A", "NEW B"));
}

/// Files of the working tree that the index records as unchanged carry their blob
/// id, so a comparison with a revision settles them without reading; a changed
/// file never does, even with its old size and modification time restored.
#[test]
fn unchanged_tracked_files_carry_their_index_id() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    // The test requires a repository that does not convert its working-tree bytes.
    git(repo, &["config", "core.autocrlf", "false"]);
    fs::write(repo.join(".git/no-attributes"), "").unwrap();
    git(repo, &["config", "core.attributesFile", repo.join(".git/no-attributes").to_str().unwrap()]);
    write(repo, &[("a.txt", "one\n"), ("b.txt", "two\n"), ("sub/c.txt", "three\n")]);
    // Older than the index, so not racily clean.
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    for f in ["a.txt", "b.txt", "sub/c.txt"] {
        fs::File::options().write(true).open(repo.join(f)).unwrap().set_modified(past).unwrap();
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "init"]);
    // Same size, other content. On Unix even with the old modification time restored,
    // as the change time and inode still tell; Windows (and Git there) has only the
    // modification time and size, which an ordinary edit changes.
    fs::write(repo.join("b.txt"), "TWO\n").unwrap();
    if cfg!(unix) {
        fs::File::options().write(true).open(repo.join("b.txt")).unwrap().set_modified(past).unwrap();
    }

    let path = repo.display().to_string();
    for spec in [SourceSpec::GitWorktree { repo: path.clone() }, SourceSpec::parse(&path)] {
        let source = spec.open(SourceOptions::default()).unwrap();
        let id = |p: &str| source.vfs.stat(&source.path(p)).unwrap().quick_id;
        assert!(id("a.txt").is_some() && id("sub/c.txt").is_some(), "{spec:?}");
        assert!(id("b.txt").is_none(), "a changed file has no index id: {spec:?}");
    }
    let (l, r) = open_pair(
        &SourceSpec::parse(&format!("{path}@HEAD")),
        &SourceSpec::parse(&path),
        SourceOptions::default(),
        false,
    )
    .unwrap();
    let list =
        compare::flatten(&compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap().root);
    assert_eq!(status_of(&list, "a.txt"), Status::Same);
    assert_eq!(status_of(&list, "sub/c.txt"), Status::Same);
    assert_eq!(status_of(&list, "b.txt"), Status::Different);
}

#[test]
fn unicode_globs_match_characters_and_fold_case() {
    use parallax_core::compare::{Excludes, Includes};
    let one = Includes::new(&["?.txt".into()]).unwrap();
    for name in ["é.txt", "中.txt", "😀.txt", "Ä.TXT", "a\n.txt"] {
        assert_eq!(one.covers(name), name != "a\n.txt", "{name:?}");
    }
    assert!(!Includes::new(&["??.txt".into()]).unwrap().covers("é.txt"));
    assert!(Includes::new(&["ä.txt".into()]).unwrap().covers("Ä.TXT"));
    for (pattern, yes, no) in [
        ("[ä-ö].txt", "Ö.TXT", "z.txt"),
        ("*.{java,kt}", "Main.KT", "Main.rs"),
        ("src/?.txt", "src/中.txt", "src/sub/a.txt"),
        (r"literal\?.txt", "literal?.txt", "literalX.txt"),
        (r"back\\x.txt", r"back\x.txt", "backx.txt"),
        ("?.txt", "\n.txt", "ab.txt"),
    ] {
        let matcher = Includes::new(&[pattern.into()]).unwrap();
        assert!(matcher.covers(yes), "{pattern:?} / {yes:?}");
        assert!(!matcher.covers(no), "{pattern:?} / {no:?}");
    }
    let excludes = Excludes::new(&["ä.txt".into(), "?.bin".into()]).unwrap();
    assert!(!excludes.matches("Ä.TXT", "Ä.TXT"), "excludes remain case sensitive");
    assert!(excludes.matches("中.bin", "中.bin"));
}

#[test]
fn filtered_git_shortcuts_and_incremental_refresh_obey_patterns() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("root.txt", "same"), ("sub/inner.txt", "same"), ("existing.bin", "hidden")]);
    git(a.path(), &["init", "-q"]);
    git(a.path(), &["add", "."]);
    git(a.path(), &["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "base"]);
    let rev = format!("{}@HEAD", a.path().display());
    let opts = CompareOptions { includes: vec!["missing*.txt".into()], ..Default::default() };
    assert!(statuses(&rev, &rev, &opts).is_empty());
    let opts = CompareOptions { includes: vec!["*.txt".into()], ..Default::default() };
    assert_eq!(statuses(&rev, &rev, &opts).len(), 3);
    write(b.path(), &[("root.txt", "same"), ("sub/inner.txt", "same")]);
    let (left, right) = pair(a.path(), b.path());
    let refresh = |p| compare::refresh_path(&left, &right, p, &opts, &Control::default()).unwrap();
    assert!(refresh("existing.bin").is_none());
    write(b.path(), &[("new.bin", "new"), ("sub/new.txt", "shown")]);
    assert!(refresh("new.bin").is_none());
    assert!(refresh("sub/new.txt").is_some());
    fs::remove_file(a.path().join("sub/inner.txt")).unwrap();
    fs::remove_dir_all(b.path().join("sub")).unwrap();
    left.vfs.changed(&left.path("sub"));
    right.vfs.changed(&right.path("sub"));
    assert!(refresh("sub").is_none(), "empty filtered folders disappear");
    let excluded = CompareOptions { excludes: vec!["sub".into()], ..opts };
    assert!(compare::refresh_path(&left, &right, "sub/inner.txt", &excluded, &Control::default()).unwrap().is_none());
}

#[test]
fn filtered_parent_copy_includes_matching_archives_as_whole_files() {
    use parallax_core::compare::Filter;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("wrapper/normal.txt", "new"), ("wrapper/hidden.bin", "left")]);
    write(b.path(), &[("wrapper/normal.txt", "old"), ("wrapper/hidden.bin", "right")]);
    let matching = zip_bytes(&[("keep.txt", "new"), ("hidden.bin", "included atomically")]);
    fs::write(a.path().join("wrapper/bundle.zip"), &matching).unwrap();
    fs::write(a.path().join("wrapper/no-match.zip"), zip_bytes(&[("only.bin", "hidden")])).unwrap();
    fs::write(a.path().join("wrapper/excluded.zip"), &matching).unwrap();
    let (left, right) = pair(a.path(), b.path());
    let opts =
        CompareOptions { includes: vec!["*.txt".into()], excludes: vec!["excluded.zip".into()], ..Default::default() };
    let filter = Filter::new(&opts).unwrap();
    let count = ops::copy(&left, &right, &["wrapper".into()], &filter, &Progress::default()).unwrap();
    assert_eq!(count, 2);
    assert_eq!(fs::read(b.path().join("wrapper/bundle.zip")).unwrap(), matching);
    assert_eq!(fs::read_to_string(b.path().join("wrapper/hidden.bin")).unwrap(), "right");
    assert!(!b.path().join("wrapper/no-match.zip").exists());
    assert!(!b.path().join("wrapper/excluded.zip").exists());
    // The same traversal when the target itself is inside an archive.
    let target = b.path().join("target.zip");
    fs::write(&target, zip_bytes(&[("wrapper/hidden.bin", "right")])).unwrap();
    let target = SourceSpec::parse(target.to_str().unwrap()).open(SourceOptions::default()).unwrap();
    ops::copy(&left, &target, &["wrapper".into()], &filter, &Progress::default()).unwrap();
    assert_eq!(&*target.vfs.read(&target.path("wrapper/bundle.zip")).unwrap(), matching.as_slice());
    assert!(target.stat("wrapper/no-match.zip").is_err());
}

/// 7z archives complete like zip files: marked as archives, entered with `!/`,
/// listed from their header, nested archives included.
#[test]
fn completion_enters_7z_archives() {
    use parallax_core::source::{CompletionKind, complete};
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    write(&src, &[("lib/a.txt", "a"), ("readme.md", "r")]);
    fs::write(src.join("inner.zip"), zip_bytes(&[("deep.txt", "d")])).unwrap();
    sevenz_rust2::compress_to_path(&src, dir.path().join("pack.7z")).unwrap();

    let root = format!("{}/", dir.path().display());
    let found = complete(&format!("{root}pa"), 10);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, CompletionKind::Archive);
    assert!(found[0].detail.as_deref().unwrap().starts_with("7z · "), "{:?}", found[0].detail);

    let texts = |text: String| complete(&text, 10).into_iter().map(|c| (c.text, c.kind)).collect::<Vec<_>>();
    let pack = format!("{root}pack.7z");
    assert_eq!(
        texts(format!("{pack}!/")),
        [
            (format!("{pack}!/lib/"), CompletionKind::Dir),
            (format!("{pack}!/inner.zip/"), CompletionKind::Archive),
            (format!("{pack}!/readme.md"), CompletionKind::File),
        ]
    );
    assert_eq!(texts(format!("{pack}!/lib/")), [(format!("{pack}!/lib/a.txt"), CompletionKind::File)]);
    assert_eq!(texts(format!("{pack}!/inner.zip/")), [(format!("{pack}!/inner.zip/deep.txt"), CompletionKind::File)]);
    // What it completes to opens as a source.
    let source = SourceSpec::parse(&format!("{pack}!/inner.zip/deep.txt")).open(SourceOptions::default()).unwrap();
    assert_eq!(&*source.vfs.read(&source.root).unwrap(), b"d");
}

#[test]
fn filtered_copy_prunes_empty_subtrees_and_keeps_destination_matching_archives() {
    use parallax_core::compare::Filter;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[("wrapper/normal.txt", "new"), ("wrapper/hidden/deep/secret.bin", "hidden")]);
    write(b.path(), &[("wrapper/normal.txt", "old")]);
    fs::create_dir_all(a.path().join("wrapper/keep-empty")).unwrap();
    let source_zip = zip_bytes(&[("hidden.bin", "source")]);
    fs::write(a.path().join("wrapper/bundle.zip"), &source_zip).unwrap();
    fs::write(b.path().join("wrapper/bundle.zip"), zip_bytes(&[("hidden.bin", "target"), ("keep.txt", "target only")]))
        .unwrap();
    let (left, right) = pair(a.path(), b.path());
    let options = CompareOptions { includes: vec!["*.txt".into(), "keep-empty".into()], ..Default::default() };
    let filter = Filter::new(&options).unwrap();
    let compared = compare::compare(&left, &right, &options, &Control::default()).unwrap();
    assert!(compare::flatten(&compared.root).iter().any(|f| f.0 == "wrapper/bundle.zip"));
    assert_eq!(ops::copy(&left, &right, &["wrapper".into()], &filter, &Progress::default()).unwrap(), 2);
    assert_eq!(fs::read(b.path().join("wrapper/bundle.zip")).unwrap(), source_zip);
    assert!(!b.path().join("wrapper/hidden").exists());
    assert!(b.path().join("wrapper/keep-empty").is_dir());

    // A copy into an archive uses the same pruned plan, including empty folders.
    let zip = b.path().join("target.zip");
    fs::write(&zip, zip_raw(&[("wrapper/bundle.zip", &zip_bytes(&[("keep.txt", "target only")]))])).unwrap();
    let target = SourceSpec::parse(zip.to_str().unwrap()).open(SourceOptions::default()).unwrap();
    ops::copy(&left, &target, &["wrapper".into()], &filter, &Progress::default()).unwrap();
    assert!(target.stat("wrapper/hidden").is_err());
    assert!(target.stat("wrapper/keep-empty").is_ok());
    // Explicit selection still copies an otherwise filtered empty directory.
    ops::copy(&left, &right, &["wrapper/hidden/deep".into()], &filter, &Progress::default()).unwrap();
    assert!(b.path().join("wrapper/hidden/deep").is_dir());
    assert!(!b.path().join("wrapper/hidden/deep/secret.bin").exists());
}

#[test]
fn include_patterns_preserve_literal_boundary_spaces_and_escaped_alternatives() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(a.path(), &[(" leading.txt", "a"), ("a,b.txt", "a"), ("a.txt", "a"), ("b.txt", "a"), ("c.txt", "a")]);
    let (left, right) = pair(a.path(), b.path());
    for (pattern, expected) in [(" leading.txt", vec![" leading.txt"]), (r"{a\,b,c}.txt", vec!["a,b.txt", "c.txt"])] {
        let opts = CompareOptions { includes: vec![pattern.into()], ..Default::default() };
        let result = compare::compare(&left, &right, &opts, &Control::default()).unwrap();
        let paths: Vec<_> = compare::flatten(&result.root).into_iter().map(|f| f.0).collect();
        assert_eq!(paths, expected);
    }
    #[cfg(unix)]
    {
        write(a.path(), &[("trailing.txt ", "a"), ("   ", "spaces")]);
        for name in ["trailing.txt ", "   "] {
            let opts = CompareOptions { includes: vec![name.into()], ..Default::default() };
            let result = compare::compare(&left, &right, &opts, &Control::default()).unwrap();
            assert_eq!(compare::flatten(&result.root).len(), 1);
        }
    }
}

#[test]
fn member_invalidation_reopens_all_nested_indexes_of_an_externally_replaced_archive() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("outer.zip");
    let initial_inner = zip_bytes(&[("a.txt", "old A"), ("b.txt", "old B")]);
    let replacement_inner = zip_bytes(&[("a.txt", "EXT A"), ("b.txt", "EXT B")]);
    let initial = zip_raw(&[("one.zip", &initial_inner), ("two.zip", &initial_inner)]);
    let replacement = zip_raw(&[("one.zip", &replacement_inner), ("two.zip", &replacement_inner)]);
    fs::write(&zip, initial).unwrap();
    let source =
        SourceSpec::parse(&format!("{}!/one.zip/a.txt", zip.display())).open(SourceOptions::default()).unwrap();
    assert_eq!(&*source.vfs.read(&source.path("")).unwrap(), b"old A");
    let sibling = source.root.replace("one.zip/a.txt", "two.zip/b.txt");
    assert_eq!(&*source.vfs.read(&sibling).unwrap(), b"old B");
    let stamp = fs::metadata(&zip).unwrap().modified().unwrap();
    let temp = dir.path().join("replacement.zip");
    fs::write(&temp, replacement).unwrap();
    fs::OpenOptions::new().write(true).open(&temp).unwrap().set_modified(stamp).unwrap();
    // Remove first for platforms where rename does not replace existing files.
    fs::remove_file(&zip).unwrap();
    fs::rename(&temp, &zip).unwrap();
    source.vfs.changed(&source.path(""));
    assert_eq!(&*source.vfs.read(&source.path("")).unwrap(), b"EXT A");
    assert_eq!(&*source.vfs.read(&sibling).unwrap(), b"EXT B");
}

/// Parent links must not redirect any part of a copy outside the destination.
#[test]
fn copying_refuses_destination_parent_links_that_escape_the_root() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(a.path(), &[("sub/file.txt", "new content"), ("sub/new/deep.txt", "new")]);
    write(outside.path(), &[("file.txt", "DO NOT OVERWRITE")]);
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), b.path().join("sub")).unwrap();
    #[cfg(windows)]
    {
        // Junctions need no developer mode or elevation, unlike Windows symlinks.
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(b.path().join("sub"))
            .arg(outside.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    let (l, r) = pair(a.path(), b.path());
    for selected in ["sub", "sub/file.txt", "sub/new/deep.txt"] {
        let error = copy(&l, &r, selected).unwrap_err().to_string();
        assert!(!error.is_empty());
        assert_eq!(fs::read_to_string(outside.path().join("file.txt")).unwrap(), "DO NOT OVERWRITE");
        assert!(!outside.path().join("new").exists());
    }
    assert!(ops::copy_file_as(&l, &r, "sub/file.txt", "sub/file.txt", &Progress::default()).is_err());
    assert!(ops::copy_file_as(&l, &r, "sub/file.txt", "sub/created/deep.txt", &Progress::default()).is_err());
    assert!(!outside.path().join("created").exists());
    assert_eq!(fs::read_to_string(outside.path().join("file.txt")).unwrap(), "DO NOT OVERWRITE");
    // A normal nested destination still works after the unsafe link is removed.
    #[cfg(unix)]
    fs::remove_file(b.path().join("sub")).unwrap();
    #[cfg(windows)]
    fs::remove_dir(b.path().join("sub")).unwrap();
    assert_eq!(copy(&l, &r, "sub").unwrap(), 2);
    assert_eq!(fs::read_to_string(b.path().join("sub/new/deep.txt")).unwrap(), "new");
}

#[cfg(unix)]
#[test]
fn copying_a_symlink_cannot_escape_through_a_destination_parent() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(a.path(), &[("sub/file.txt", "source")]);
    write(outside.path(), &[("link", "DO NOT REMOVE")]);
    std::os::unix::fs::symlink("file.txt", a.path().join("sub/link")).unwrap();
    std::os::unix::fs::symlink(outside.path(), b.path().join("sub")).unwrap();
    let (l, r) = pair(a.path(), b.path());
    assert!(copy(&l, &r, "sub/link").is_err());
    assert_eq!(fs::read_to_string(outside.path().join("link")).unwrap(), "DO NOT REMOVE");
}

/// The same text in UTF-8 and in UTF-16 with a byte order mark is similar, as
/// the text view shows it, on disk and inside archives; without a mark, or
/// comparing by bytes, it is not.
#[test]
fn text_that_differs_only_in_encoding_is_similar() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("left"), dir.path().join("right"));
    let text = "Grüße\r\nzweite Zeile\n";
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
    utf8_bom.extend_from_slice(text.as_bytes());
    write(&a, &[("u16.txt", text), ("bom.txt", text), ("lf.txt", text), ("changed.txt", text)]);
    fs::create_dir_all(&b).unwrap();
    fs::write(b.join("u16.txt"), &utf16).unwrap();
    fs::write(b.join("bom.txt"), &utf8_bom).unwrap();
    let mut lf_bom = vec![0xEF, 0xBB, 0xBF];
    lf_bom.extend_from_slice(text.replace("\r\n", "\n").as_bytes());
    fs::write(b.join("lf.txt"), &lf_bom).unwrap();
    let mut changed = vec![0xFF, 0xFE];
    changed.extend("Grüsse\r\nzweite Zeile\n".encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(b.join("changed.txt"), &changed).unwrap();
    let (l, r) = (a.to_str().unwrap(), b.to_str().unwrap());
    let opts = CompareOptions::default();
    let result = statuses(l, r, &opts);
    for name in ["u16.txt", "bom.txt", "lf.txt"] {
        assert_eq!(status_of(&result, name), Status::Similar, "{name}");
    }
    assert_eq!(status_of(&result, "changed.txt"), Status::Different);
    let strict = CompareOptions { ignore_line_endings: false, ..Default::default() };
    assert_eq!(status_of(&statuses(l, r, &strict), "lf.txt"), Status::Different);
    let bytes_only = CompareOptions { compare_contents: false, ..Default::default() };
    assert_eq!(status_of(&statuses(l, r, &bytes_only), "u16.txt"), Status::Different);

    // Inside archives, compared as streams.
    let zip = |data: &[u8]| {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut cursor);
        zip.start_file("t.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
        zip.finish().unwrap();
        cursor.into_inner()
    };
    let (azip, bzip) = (dir.path().join("a.zip"), dir.path().join("b.zip"));
    fs::write(&azip, zip(text.as_bytes())).unwrap();
    fs::write(&bzip, zip(&utf16)).unwrap();
    assert_eq!(status_of(&statuses(azip.to_str().unwrap(), bzip.to_str().unwrap(), &opts), "t.txt"), Status::Similar);
}

/// Entries of a zip that share a name are an error, not one of them compared,
/// with or without verification.
#[test]
fn repeated_zip_entries_are_not_compared() {
    let dir = tempfile::tempdir().unwrap();
    let zip = |first: &str| {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut cursor);
        // The writer refuses a repeated name: written apart, then renamed in place.
        for (name, data) in [("config.txt", first), ("config.tx_", "same")] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let mut bytes = cursor.into_inner();
        while let Some(at) = bytes.windows(10).position(|w| w == b"config.tx_") {
            bytes[at + 9] = b't';
        }
        bytes
    };
    let (a, b) = (dir.path().join("a.zip"), dir.path().join("b.zip"));
    fs::write(&a, zip("AAA")).unwrap();
    fs::write(&b, zip("BBB")).unwrap();
    for verify in [false, true] {
        let opts = CompareOptions { verify_checksums: verify, ..Default::default() };
        let result = statuses(a.to_str().unwrap(), b.to_str().unwrap(), &opts);
        assert_eq!(status_of(&result, "config.txt"), Status::Error, "verify: {verify}");
    }
}

/// A symlink's target is a path: line endings in it count.
#[cfg(unix)]
#[test]
fn symlink_targets_compare_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    std::os::unix::fs::symlink("alpha\nbeta", a.join("link")).unwrap();
    std::os::unix::fs::symlink("alpha\r\nbeta", b.join("link")).unwrap();
    let result = statuses(a.to_str().unwrap(), b.to_str().unwrap(), &CompareOptions::default());
    assert_eq!(status_of(&result, "link"), Status::Different);
}

/// A name that is not valid UTF-8 makes its folder an error: shown lossily it
/// could merge with another name and hide a change.
#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_utf8_are_errors() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    for (side, data) in [(&a, "x"), (&b, "y")] {
        fs::create_dir_all(side.join("sub")).unwrap();
        fs::write(side.join("sub").join(std::ffi::OsStr::from_bytes(b"\xff.dat")), data).unwrap();
        fs::write(side.join("sub").join("\u{fffd}.dat"), "same").unwrap();
        fs::write(side.join("ok.txt"), "same").unwrap();
    }
    let result = statuses(a.to_str().unwrap(), b.to_str().unwrap(), &CompareOptions::default());
    assert_eq!(status_of(&result, "sub"), Status::Error);
    assert_eq!(status_of(&result, "ok.txt"), Status::Same);
}

/// The folder compare decides by name alone whether a file may be "similar"
/// (`has_content_rule`), before reading it; what the content says is decided
/// elsewhere, by the data. Every fixture whose data has such a rule must be
/// covered by its name (or, without an extension, be small enough to have its
/// start looked at), or the rule never runs for files of differing size.
#[test]
fn content_rules_by_name_cover_the_rules_by_data() {
    fn files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
            if entry.is_dir() { files(&entry, out) } else { out.push(entry) }
        }
    }
    let mut all = Vec::new();
    files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"), &mut all);
    assert!(all.len() > 50, "{} fixtures", all.len());
    let mut missing = Vec::new();
    let mut with_rule = 0;
    for path in all {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let data = fs::read(&path).unwrap();
        // A file has the same content as itself wherever content is defined.
        if parallax_core::convert::content_equal(&name, &data, &data).is_some() {
            with_rule += 1;
            if !parallax_core::convert::has_content_rule(&name)
                && !parallax_core::convert::may_sniff_content_rule(&name, data.len() as u64)
            {
                missing.push(name);
            }
        }
    }
    assert!(with_rule > 20, "{with_rule} fixtures with a content rule");
    assert_eq!(missing, Vec::<String>::new());
}

/// After changes on disk, the kept result is updated where the changes are. It
/// must then hold what a fresh comparison holds, also with include patterns: a
/// folder left without matching files goes, unless a pattern names the folder.
#[test]
fn incremental_refresh_agrees_with_a_fresh_comparison() {
    use parallax_core::tree;
    for (includes, folder_stays) in [(vec!["*.txt"], false), (vec!["*.txt", "folder"], true), (vec![], true)] {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        for side in [&a, &b] {
            write(side, &[("folder/deep/a.txt", "same"), ("folder/deep/skip.bin", "same"), ("keep/k.txt", "same")]);
        }
        write(&b, &[("keep/k.txt", "changed")]);
        let opts = CompareOptions { includes: includes.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        let open = || {
            open_pair(
                &SourceSpec::parse(a.to_str().unwrap()),
                &SourceSpec::parse(b.to_str().unwrap()),
                SourceOptions::default(),
                false,
            )
            .unwrap()
        };
        let (l, r) = open();
        let mut root = compare::compare(&l, &r, &opts, &Control::default()).unwrap().root;
        assert!(tree::find(&root, "folder/deep/a.txt").is_some(), "{includes:?}");
        // The files go on both sides, their folders stay; one file changes back.
        for side in [&a, &b] {
            fs::remove_file(side.join("folder/deep/a.txt")).unwrap();
        }
        write(&b, &[("keep/k.txt", "same")]);
        let changed = ["folder/deep/a.txt".to_string(), "keep/k.txt".to_string()];
        for path in &changed {
            l.vfs.changed(&l.path(path));
            r.vfs.changed(&r.path(path));
        }
        assert!(tree::refresh_changed(&mut root, &l, &r, &changed, &opts).unwrap());
        let (l, r) = open();
        let fresh = compare::compare(&l, &r, &opts, &Control::default()).unwrap().root;
        assert_eq!(compare::flatten(&root), compare::flatten(&fresh), "{includes:?}");
        assert_eq!(tree::find(&root, "folder").is_some(), folder_stays, "{includes:?}");
        assert_eq!(tree::find(&root, "keep").unwrap().status, Status::Same, "{includes:?}");
    }
}

/// A damaged file is a file that differs, and the other files are still compared.
#[test]
fn a_damaged_file_does_not_end_the_comparison() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(a.path(), &[("a.dbc", "BU_: A\n"), ("main.c", "1")]);
    write(b.path(), &[("a.dbc", "BU_: A\nVAL_"), ("main.c", "2")]);
    let list = statuses(&a.path().display().to_string(), &b.path().display().to_string(), &CompareOptions::default());
    assert_eq!(status_of(&list, "a.dbc"), Status::Different);
    assert_eq!(status_of(&list, "main.c"), Status::Different);
}

/// A `\` is an ordinary character in a name in Git: left out, a change would go unseen.
#[test]
#[cfg(unix)]
fn git_names_with_a_backslash_are_compared() {
    let dir = make_repo();
    let repo = dir.path();
    write(
        repo,
        &[("sub/a\\b.sh", "old"), ("sub/\\lead", "old"), ("sub/same.txt", "s"), ("\\top", "old"), ("x\\..\\y", "old")],
    );
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", "names"]);
    write(repo, &[("sub/a\\b.sh", "new"), ("\\top", "new"), ("x\\..\\y", "new")]);
    git(repo, &["add", "-A"]);
    let at = |rev: &str| format!("{}@{rev}", repo.display());
    let opts = CompareOptions::default();
    let staged = statuses(&at("HEAD"), &at(parallax_core::versions::STAGED), &opts);
    assert_eq!(status_of(&staged, "sub/a\\b.sh"), Status::Different);
    git(repo, &["commit", "-qm", "change"]);
    let list = statuses(&at("HEAD~1"), &at("HEAD"), &opts);
    assert_eq!(status_of(&list, "sub/a\\b.sh"), Status::Different);
    assert_eq!(status_of(&list, "\\top"), Status::Different);
    assert_eq!(status_of(&list, "x\\..\\y"), Status::Different);
    assert_eq!(status_of(&list, "sub/\\lead"), Status::Same);
    assert_eq!(status_of(&list, "sub/same.txt"), Status::Same);
    let clean = statuses(&at("HEAD"), &repo.display().to_string(), &opts);
    assert_eq!(status_of(&clean, "sub/a\\b.sh"), Status::Same);
}

/// A bare repository reached through `..`, as `../repo.git@v1` from a folder next to it.
#[test]
fn bare_repositories_open_through_a_parent_folder() {
    let dir = make_repo();
    let out = tempfile::tempdir().unwrap();
    let bare = out.path().join("bare.git");
    git(dir.path(), &["clone", "-q", "--bare", ".", &bare.display().to_string()]);
    fs::create_dir(out.path().join("next")).unwrap();
    let spec = format!("{}@HEAD", out.path().join("next/../bare.git").display());
    SourceSpec::parse(&spec).open(SourceOptions::default()).expect("opens");
}

/// What lies deeper than the system lets a path reach is an error, not left out.
#[test]
#[cfg(target_os = "linux")]
fn entries_with_paths_too_long_are_errors() {
    use cap_std::{ambient_authority, fs::Dir};
    let dir = tempfile::tempdir().unwrap();
    for side in ["l", "r"] {
        fs::create_dir(dir.path().join(side)).unwrap();
        let mut at = Dir::open_ambient_dir(dir.path().join(side), ambient_authority()).unwrap();
        for _ in 0..45 {
            let name = "d".repeat(100);
            at.create_dir(&name).unwrap();
            at = at.open_dir(&name).unwrap();
        }
        at.write("f", side).unwrap();
    }
    let path = |side: &str| SourceSpec::parse(&dir.path().join(side).display().to_string());
    let (l, r) = open_pair(&path("l"), &path("r"), SourceOptions::default(), false).unwrap();
    let result = compare::compare(&l, &r, &CompareOptions::default(), &Control::default()).unwrap();
    assert!(result.summary.errors > 0, "{:?}", result.summary);
    // `remove_dir_all` of the test folder needs no long paths.
}

/// Entries that are not compared are listed, and reading them fails: left out,
/// archives that differ in them would look the same.
#[test]
fn archive_entries_that_cannot_be_compared_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let tar = |name: &str, evil: &str| {
        let mut builder = tar::Builder::new(Vec::new());
        let mut add = |path: &str, kind: tar::EntryType, data: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_entry_type(kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append(&header, data).unwrap();
        };
        add("ok", tar::EntryType::Regular, b"1");
        add("../up", tar::EntryType::Regular, evil.as_bytes());
        add("dev/null", tar::EntryType::Char, b"");
        if evil == "1" {
            add("../dir/", tar::EntryType::Directory, b"");
        }
        let path = dir.path().join(name);
        fs::write(&path, builder.into_inner().unwrap()).unwrap();
        path.display().to_string()
    };
    let list = statuses(&tar("a.tar", "1"), &tar("b.tar", "2"), &CompareOptions::default());
    assert_eq!(status_of(&list, "ok"), Status::Same);
    assert_eq!(status_of(&list, "(..)/up"), Status::Error);
    assert_eq!(status_of(&list, "dev/null"), Status::Error);
    assert_eq!(status_of(&list, "(..)/dir"), Status::Error);
    let zip = dir.path().join("a.zip");
    fs::write(&zip, zip_bytes(&[("ok", "1"), ("../up", "1")])).unwrap();
    let source = SourceSpec::parse(&zip.display().to_string()).open(SourceOptions::default()).unwrap();
    assert!(source.vfs.read(&source.path("(..)/up")).is_err());
    // An unsafe folder is an error too, also against one that really has that name.
    let folder = |name: &str| {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut buf);
        zip.add_directory(name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.finish().unwrap();
        let path = dir.path().join(format!("{}.zip", name.len()));
        fs::write(&path, buf.into_inner()).unwrap();
        path.display().to_string()
    };
    let list = statuses(&folder("../evil"), &folder("(..)/evil"), &CompareOptions::default());
    assert_eq!(status_of(&list, "(..)/evil"), Status::Error);
    // One row for two entries: neither is deleted or replaced.
    let both = dir.path().join("both.zip");
    fs::write(&both, zip_bytes(&[("../x", "1"), ("(..)/x", "2"), ("ok", "1")])).unwrap();
    let before = fs::read(&both).unwrap();
    let other = dir.path().join("other");
    write(&other, &[("(..)/x", "3")]);
    let spec = |p: &Path| SourceSpec::parse(&p.display().to_string());
    let (l, r) = open_pair(&spec(&other), &spec(&both), SourceOptions::default(), false).unwrap();
    assert!(r.vfs.read(&r.path("(..)/x")).is_err());
    assert!(delete(&r, "(..)/x").unwrap_err().to_string().contains("several entries"));
    assert!(copy(&l, &r, "(..)/x").is_err());
    assert_eq!(fs::read(&both).unwrap(), before);
    // Otherwise such a row can be deleted, like an entry that really has that name.
    delete(&source, "(..)/up").unwrap();
    let mut names: Vec<String> = zip::ZipArchive::new(fs::File::open(&zip).unwrap())
        .unwrap()
        .file_names()
        .map(|n| n.unwrap().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["ok"]);
    fs::write(&zip, zip_bytes(&[("ok", "1"), ("(..)/real", "1"), ("a/../x", "1"), ("a/b", "1")])).unwrap();
    source.vfs.changed("");
    delete(&source, "(..)/real").unwrap();
    delete(&source, "a").unwrap();
    let names: Vec<String> = zip::ZipArchive::new(fs::File::open(&zip).unwrap())
        .unwrap()
        .file_names()
        .map(|n| n.unwrap().into_owned())
        .collect();
    assert_eq!(names, ["ok"], "the folder goes with what is listed in it");
}

/// Rewriting a tar keeps the extended attributes of the entries that stay.
#[test]
fn tar_rewrite_keeps_extended_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.tar");
    let mut builder = tar::Builder::new(Vec::new());
    builder.append_pax_extensions([("SCHILY.xattr.user.k", &b"v\x00w"[..])]).unwrap();
    for name in ["keep".to_string(), "n".repeat(150), "gone".into()] {
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o640);
        builder.append_data(&mut header, &name, &b"1"[..]).unwrap();
    }
    fs::write(&path, builder.into_inner().unwrap()).unwrap();
    let source = SourceSpec::parse(&path.display().to_string()).open(SourceOptions::default()).unwrap();
    delete(&source, "gone").unwrap();
    let mut archive = tar::Archive::new(fs::File::open(&path).unwrap());
    let mut seen = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let attributes: Vec<(String, Vec<u8>)> = entry
            .pax_extensions()
            .unwrap()
            .into_iter()
            .flatten()
            .map(|r| r.unwrap())
            .map(|r| (r.key().unwrap().to_string(), r.value_bytes().to_vec()))
            .collect();
        seen.push((entry.path().unwrap().display().to_string(), attributes));
    }
    let kept = vec![("SCHILY.xattr.user.k".to_string(), b"v\x00w".to_vec())];
    assert_eq!(seen, [("keep".to_string(), kept), ("n".repeat(150), Vec::new())]);
}

/// The header that `git archive` writes the commit into, and attributes for all
/// entries, survive a rewrite.
#[test]
fn tar_rewrite_keeps_global_headers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.tar");
    let record = b"52 comment=0123456789012345678901234567890123456789\n";
    let mut builder = tar::Builder::new(Vec::new());
    let mut global = tar::Header::new_ustar();
    global.set_path("pax_global_header").unwrap();
    global.set_entry_type(tar::EntryType::XGlobalHeader);
    global.set_size(record.len() as u64);
    global.set_cksum();
    builder.append(&global, &record[..]).unwrap();
    for name in ["keep", "gone"] {
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        builder.append_data(&mut header, name, &b"1"[..]).unwrap();
    }
    fs::write(&path, builder.into_inner().unwrap()).unwrap();
    let source = SourceSpec::parse(&path.display().to_string()).open(SourceOptions::default()).unwrap();
    assert_eq!(source.vfs.list(&source.path("")).unwrap().len(), 2, "the header is no file");
    delete(&source, "gone").unwrap();
    let mut archive = tar::Archive::new(fs::File::open(&path).unwrap());
    let mut entries = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut data).unwrap();
        entries.push((entry.header().entry_type(), data));
    }
    assert_eq!(entries, [(tar::EntryType::XGlobalHeader, record.to_vec()), (tar::EntryType::Regular, b"1".to_vec())]);
}

/// A `\\` in a name separates folders in an archive: the entry would come back as
/// another one, so it is not written, and the archive stays as it is.
#[test]
#[cfg(unix)]
fn names_that_archives_cannot_hold_are_not_copied() {
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (dir.path().join("from"), dir.path().join("to.zip"));
    write(&from, &[("dir/a\\..\\b", "1"), ("dir/ok", "1"), ("two/a\\b", "1")]);
    fs::write(&to, zip_bytes(&[("in", "1")])).unwrap();
    let spec = |p: &Path| SourceSpec::parse(&p.display().to_string());
    let (l, r) = open_pair(&spec(&from), &spec(&to), SourceOptions::default(), false).unwrap();
    let before = fs::read(&to).unwrap();
    for folder in ["dir", "two"] {
        let error = copy(&l, &r, folder).unwrap_err().to_string();
        assert!(error.contains("cannot be stored"), "{error}");
    }
    assert_eq!(fs::read(&to).unwrap(), before);
    // Another folder takes them.
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    let (l, r) = open_pair(&spec(&from), &spec(&other), SourceOptions::default(), false).unwrap();
    assert_eq!(copy(&l, &r, "dir").unwrap(), 2);
    assert!(other.join("dir/a\\..\\b").is_file());
}

/// Attributes for all entries of a tar do not change what is written anew.
#[test]
fn global_tar_attributes_are_not_those_of_new_entries() {
    let dir = tempfile::tempdir().unwrap();
    let (folder, path) = (dir.path().join("l"), dir.path().join("a.tar"));
    write(&folder, &[("old", "22"), ("new", "333")]);
    let records = b"13 mtime=555\n13 uname=bob\n";
    let mut builder = tar::Builder::new(Vec::new());
    let mut global = tar::Header::new_ustar();
    global.set_path("pax_global_header").unwrap();
    global.set_entry_type(tar::EntryType::XGlobalHeader);
    global.set_size(records.len() as u64);
    global.set_cksum();
    builder.append(&global, &records[..]).unwrap();
    for name in ["keep", "old"] {
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        builder.append_data(&mut header, name, &b"1"[..]).unwrap();
    }
    fs::write(&path, builder.into_inner().unwrap()).unwrap();
    let spec = |p: &Path| SourceSpec::parse(&p.display().to_string());
    let (l, r) = open_pair(&spec(&folder), &spec(&path), SourceOptions::default(), false).unwrap();
    for name in ["old", "new"] {
        copy(&l, &r, name).unwrap();
    }
    let mut archive = tar::Archive::new(fs::File::open(&path).unwrap());
    let mut own = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        if entry.header().entry_type().is_pax_global_extensions() {
            continue;
        }
        let (name, mtime) = (entry.path().unwrap().display().to_string(), entry.header().mtime().unwrap());
        let records = entry.pax_extensions().unwrap().into_iter().flatten().map(|r| r.unwrap());
        let records: Vec<String> = records.map(|r| format!("{}={}", r.key().unwrap(), r.value().unwrap())).collect();
        own.push((name, records == [format!("mtime={mtime}"), "uname=".into()]));
    }
    assert_eq!(own, [("keep".to_string(), false), ("old".to_string(), true), ("new".to_string(), true)]);
}

/// A tar with the bytes of each name and its type as given, which `tar` itself refuses.
fn raw_tar(entries: &[(&[u8], u8, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, kind, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name);
        header.set_entry_type(tar::EntryType::new(*kind));
        header.set_size(data.len() as u64);
        header.set_mode(0o640);
        header.set_mtime(77);
        header.set_cksum();
        builder.append(&header, *data).unwrap();
    }
    builder.into_inner().unwrap()
}

/// Entries that lead out of a tar stay as they are when something else changes.
#[test]
fn a_tar_with_unsafe_names_can_be_changed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.tar");
    let long = format!("../{}", "n".repeat(150));
    let mut builder =
        tar::Builder::new(raw_tar(&[(b"ok", b'0', b"1"), (b"../x", b'0', b"out"), (b"/abs", b'0', b"abs")]));
    builder.append_pax_extensions([("path", long.as_bytes())]).unwrap();
    let mut data = builder.into_inner().unwrap();
    // The archives one after the other, without the end of the first ones.
    let first = raw_tar(&[(b"ok", b'0', b"1"), (b"../x", b'0', b"out"), (b"/abs", b'0', b"abs")]).len() - 1024;
    data.drain(first..first + 1024);
    data.truncate(data.len() - 1024);
    data.extend(raw_tar(&[(b"../short", b'0', b"long"), (b"../y", b'0', b"y")]));
    fs::write(&path, data).unwrap();
    let names = || -> Vec<(String, u64, u64)> {
        let mut archive = tar::Archive::new(fs::File::open(&path).unwrap());
        let entries = archive.entries().unwrap().map(|e| e.unwrap());
        entries.map(|e| (e.path().unwrap().display().to_string(), e.size(), e.header().mtime().unwrap())).collect()
    };
    let entry = |name: &str, size: u64| (name.to_string(), size, 77);
    assert_eq!(names(), [entry("ok", 1), entry("../x", 3), entry("/abs", 3), entry(&long, 4), entry("../y", 1)]);
    let source = SourceSpec::parse(&path.display().to_string()).open(SourceOptions::default()).unwrap();
    delete(&source, "ok").unwrap();
    assert_eq!(names(), [entry("../x", 3), entry("/abs", 3), entry(&long, 4), entry("../y", 1)]);
    delete(&source, "(..)/x").unwrap();
    assert_eq!(names(), [entry("/abs", 3), entry(&long, 4), entry("../y", 1)]);
    delete(&source, "abs").unwrap();
    assert_eq!(names(), [entry(&long, 4), entry("../y", 1)]);
}

/// Nothing that a tar holds is left out without a word.
#[test]
fn unusual_tar_entries_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let tar = |name: &str, entries: &[(&[u8], u8, &[u8])]| {
        let path = dir.path().join(name);
        fs::write(&path, raw_tar(entries)).unwrap();
        path.display().to_string()
    };
    let opts = CompareOptions::default();
    let list = statuses(&tar("a.tar", &[(b"z", b'Z', b"1")]), &tar("b.tar", &[(b"z", b'Z', b"2")]), &opts);
    assert_eq!(status_of(&list, "z"), Status::Error);
    let (a, b) = (
        tar("c.tar", &[(b"\xff", b'0', b"1"), (b"ok", b'0', b"1")]),
        tar("d.tar", &[(b"\xfe", b'0', b"1"), (b"ok", b'0', b"1")]),
    );
    let list = statuses(&a, &b, &opts);
    assert_eq!(status_of(&list, "\u{fffd}"), Status::Error);
    assert_eq!(status_of(&list, "ok"), Status::Same);
    let source = SourceSpec::parse(&a).open(SourceOptions::default()).unwrap();
    assert!(delete(&source, "\u{fffd}").is_err(), "which entry is not clear");
    // What belongs to the archive, and the folders of incremental backups.
    let label = tar("e.tar", &[(b"label", b'V', b""), (b"d", b'D', b"Yf\0\0"), (b"d/f", b'0', b"1")]);
    let plain = tar("f.tar", &[(b"d/f", b'0', b"1")]);
    assert_eq!(statuses(&label, &plain, &opts), [("d".to_string(), Status::Same), ("d/f".to_string(), Status::Same)]);
}

/// A size can be in a record before the entry, with none in its header, and a hard
/// link can hold the data of its file: both are whole after a rewrite.
#[test]
fn tar_rewrite_keeps_sizes_in_records_and_links_with_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.tar");
    let mut data = Vec::new();
    let mut add = |name: &str, kind: u8, size: u64, content: &[u8]| {
        let mut header = tar::Header::new_ustar();
        header.set_path(name).unwrap();
        header.set_entry_type(tar::EntryType::new(kind));
        header.set_size(size);
        header.set_mode(0o644);
        if kind == b'1' {
            header.set_link_name("foo").unwrap();
        }
        header.set_cksum();
        data.extend_from_slice(header.as_bytes());
        data.extend_from_slice(content);
        data.resize(data.len().next_multiple_of(512), 0);
    };
    add("records", b'x', 9, b"9 size=5\n");
    add("foo", b'0', 0, b"hello");
    add("link", b'1', 5, b"hello");
    add("gone", b'0', 1, b"1");
    add("last", b'0', 1, b"2");
    data.resize(data.len() + 1024, 0);
    fs::write(&path, data).unwrap();
    let source = SourceSpec::parse(&path.display().to_string()).open(SourceOptions::default()).unwrap();
    delete(&source, "gone").unwrap();
    let mut archive = tar::Archive::new(fs::File::open(&path).unwrap());
    let mut seen = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let mut content = String::new();
        std::io::Read::read_to_string(&mut entry, &mut content).unwrap();
        seen.push((entry.path().unwrap().display().to_string(), entry.header().size().unwrap(), content));
    }
    let entry = |name: &str, content: &str| (name.to_string(), content.len() as u64, content.to_string());
    assert_eq!(seen, [entry("foo", "hello"), entry("link", "hello"), entry("last", "2")]);
}
