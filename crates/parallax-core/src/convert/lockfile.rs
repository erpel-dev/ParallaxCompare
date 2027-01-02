//! Lockfiles of package managers, as the list of packages they pin.
//!
//! A lockfile diff is mostly noise: resolved URLs, dependency lists of every
//! package, and layout changes when the tool's version changes (npm's lockfile
//! v1 → v3, pnpm 8 → 9). The "Dependencies" view reduces each file to one line per
//! package and version, sorted and without duplicates, with the source only when it
//! is not the ecosystem's default registry (a git checkout, a local path, another
//! registry), and its hash. So an update shows as one changed line
//! (`chalk 4.1.1  [sha512-…]` → `chalk 4.1.2  [sha512-…]`), a re-generated lockfile
//! with the same packages shows no change at all, and a package that was replaced
//! under the same version does.
//!
//! Files are recognised by their name: `package-lock.json`, `npm-shrinkwrap.json`
//! (v1 nested `dependencies`, v2/v3 `packages`), `yarn.lock` (v1 and Berry),
//! `pnpm-lock.yaml` (v5 to v9), `Cargo.lock`, `poetry.lock`, `uv.lock`,
//! `Pipfile.lock`, `composer.lock`, `Gemfile.lock`/`gems.locked`, `go.sum` and
//! Conan's `conan.lock` (Conan 2, and Conan 1's `graph_lock`). Conan packages keep
//! their recipe revision (`zlib 1.3#b3b7…`) and, for Conan 1, the package id;
//! tool, Python and config requirements are marked as such.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Deserialize;

use super::data::{YamlRef, yaml_document};
use crate::{Error, Result};

/// Which lockfile format a file name stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Npm,
    Yarn,
    Pnpm,
    Cargo,
    Poetry,
    Uv,
    Pipenv,
    Composer,
    Bundler,
    GoSum,
    Conan,
}

pub fn format_of(name: &str) -> Option<Format> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
    Some(match base.as_str() {
        "package-lock.json" | "npm-shrinkwrap.json" => Format::Npm,
        "yarn.lock" => Format::Yarn,
        "pnpm-lock.yaml" => Format::Pnpm,
        "cargo.lock" => Format::Cargo,
        "poetry.lock" => Format::Poetry,
        "uv.lock" => Format::Uv,
        "pipfile.lock" => Format::Pipenv,
        "composer.lock" => Format::Composer,
        "gemfile.lock" | "gems.locked" => Format::Bundler,
        "go.sum" => Format::GoSum,
        "conan.lock" => Format::Conan,
        _ => return None,
    })
}

/// A pinned package; `source` only when it is not the default registry, `hash`
/// when the lockfile has one (see [`fingerprint`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Package {
    name: String,
    version: String,
    source: Option<String>,
    hash: Option<String>,
}

fn pkg(name: impl Into<String>, version: impl Into<String>, source: Option<String>) -> Package {
    Package { name: name.into(), version: version.into(), source, hash: None }
}

impl Package {
    fn hashed(self, hashes: impl IntoIterator<Item = String>) -> Package {
        Package { hash: fingerprint(hashes), ..self }
    }
}

/// The hashes that pin a package's contents: a single one as it is, several (one per
/// file of a Python package) as their number and the SHA-256 over all of them. In
/// full, as two packages are the same only when all of it is.
fn fingerprint(hashes: impl IntoIterator<Item = String>) -> Option<String> {
    use sha2::{Digest, Sha256};
    let hashes: std::collections::BTreeSet<String> = hashes.into_iter().filter(|h| !h.is_empty()).collect();
    if hashes.len() < 2 {
        return hashes.into_iter().next();
    }
    let n = hashes.len();
    let all = Sha256::digest(hashes.into_iter().collect::<Vec<_>>().join("\n"));
    let hex: String = all.iter().map(|b| format!("{b:02x}")).collect();
    Some(format!("{n} hashes, sha256:{hex}"))
}

/// One line per package and version, sorted, with a header of counts.
pub fn dependencies(name: &str, data: &[u8]) -> Result<String> {
    let format = format_of(name).ok_or_else(|| Error::Unsupported(format!("{name} is not a known lockfile")))?;
    let (label, packages) = parse(format, data)?;
    let mut out = String::with_capacity(packages.len() * 32 + 200);
    let line = |out: &mut String, label: &str, value: &dyn std::fmt::Display| {
        let _ = writeln!(out, "{:<18} {value}", format!("{label}:"));
    };
    line(&mut out, "Lockfile", &label);
    line(&mut out, "Packages", &packages.len());
    let mut sources: BTreeMap<&str, usize> = BTreeMap::new();
    for p in &packages {
        let default = if format == Format::Conan { "host" } else { "registry" };
        let kind = p.source.as_deref().map_or(default, |s| s.split([':', ' ', '+']).next().unwrap_or(s));
        *sources.entry(kind).or_default() += 1;
    }
    if format == Format::Conan {
        let list: Vec<String> = sources.iter().map(|(k, n)| format!("{k} {n}")).collect();
        line(&mut out, "Requirements", &list.join(", "));
    } else if sources.len() > 1 || !sources.contains_key("registry") {
        let list: Vec<String> = sources.iter().map(|(k, n)| format!("{k} {n}")).collect();
        line(&mut out, "Sources", &list.join(", "));
    }
    out.push_str("\n=== Packages ===\n");
    for p in &packages {
        out.push_str(&p.name);
        out.push(' ');
        out.push_str(&p.version);
        if let Some(s) = &p.source {
            out.push_str("  (");
            out.push_str(s);
            out.push(')');
        }
        if let Some(hash) = &p.hash {
            let _ = write!(out, "  [{hash}]");
        }
        out.push('\n');
    }
    Ok(out)
}

/// Whether two lockfiles pin the same packages and versions, sources and hashes.
/// `None` when either is not readable.
pub fn same_packages(name: &str, left: &[u8], right: &[u8]) -> Option<bool> {
    let format = format_of(name)?;
    Some(parse(format, left).ok()?.1 == parse(format, right).ok()?.1)
}

/// The format label and the packages, sorted and deduplicated.
fn parse(format: Format, data: &[u8]) -> Result<(String, Vec<Package>)> {
    let text = || std::str::from_utf8(data).map_err(|_| bad("not UTF-8"));
    let (label, mut packages) = match format {
        Format::Npm => npm(data)?,
        Format::Yarn => yarn(text()?)?,
        Format::Pnpm => pnpm(data)?,
        Format::Cargo => ("Cargo.lock".into(), cargo(text()?)?),
        Format::Poetry => ("poetry.lock".into(), poetry(text()?)?),
        Format::Uv => ("uv.lock".into(), uv(text()?)?),
        Format::Pipenv => ("Pipfile.lock".into(), pipenv(data)?),
        Format::Composer => ("composer.lock".into(), composer(data)?),
        Format::Bundler => ("Gemfile.lock".into(), bundler(text()?)),
        Format::GoSum => ("go.sum".into(), go_sum(text()?)),
        Format::Conan => conan(data)?,
    };
    packages.sort_unstable();
    packages.dedup();
    Ok((label, packages))
}

fn bad(why: impl std::fmt::Display) -> Error {
    Error::Unsupported(format!("not a readable lockfile: {why}"))
}

// ---- npm ----

#[derive(Deserialize)]
struct NpmLock {
    #[serde(rename = "lockfileVersion", default)]
    version: u32,
    packages: Option<BTreeMap<String, NpmPackage>>,
    dependencies: Option<BTreeMap<String, NpmDependency>>,
}

#[derive(Deserialize)]
struct NpmPackage {
    name: Option<String>,
    version: Option<String>,
    resolved: Option<String>,
    integrity: Option<String>,
    #[serde(default)]
    link: bool,
}

#[derive(Deserialize)]
struct NpmDependency {
    version: Option<String>,
    resolved: Option<String>,
    integrity: Option<String>,
    dependencies: Option<BTreeMap<String, NpmDependency>>,
}

/// The source of an npm-style package when it is not the public registry.
fn npm_source(resolved: Option<&str>) -> Option<String> {
    let r = resolved?;
    let default = ["https://registry.npmjs.org/", "https://registry.yarnpkg.com/", "https://registry.npmjs.com/"];
    if default.iter().any(|d| r.starts_with(d)) {
        return None;
    }
    if r.starts_with("http://") || r.starts_with("https://") {
        // Another registry: its host is what matters, not the tarball path.
        let host = r.split('/').nth(2).unwrap_or(r);
        return Some(format!("registry {host}"));
    }
    Some(r.to_string())
}

fn npm(data: &[u8]) -> Result<(String, Vec<Package>)> {
    let lock: NpmLock = serde_json::from_slice(data).map_err(bad)?;
    let label = format!("package-lock.json v{}", lock.version.max(1));
    let mut out = Vec::new();
    if let Some(packages) = lock.packages {
        for (path, p) in packages {
            if path.is_empty() || p.link {
                continue;
            }
            let (name, source) = match path.rfind("node_modules/") {
                Some(i) => (path[i + "node_modules/".len()..].to_string(), npm_source(p.resolved.as_deref())),
                // A workspace folder.
                None => (p.name.clone().unwrap_or_else(|| path.clone()), Some(format!("workspace {path}"))),
            };
            out.push(pkg(name, p.version.unwrap_or_default(), source).hashed(p.integrity));
        }
    } else if let Some(deps) = lock.dependencies {
        fn walk(deps: BTreeMap<String, NpmDependency>, out: &mut Vec<Package>) {
            for (name, d) in deps {
                let source = npm_source(d.resolved.as_deref());
                out.push(pkg(name, d.version.unwrap_or_default(), source).hashed(d.integrity));
                if let Some(nested) = d.dependencies {
                    walk(nested, out);
                }
            }
        }
        walk(deps, &mut out);
    } else {
        return Err(bad("neither packages nor dependencies"));
    }
    Ok((label, out))
}

// ---- yarn ----

/// `@scope/name@^1.0` → `@scope/name`; the first `@` after the first character splits.
fn split_at_version(spec: &str) -> (&str, &str) {
    match spec.get(1..).and_then(|s| s.find('@')) {
        Some(i) => (&spec[..i + 1], &spec[i + 2..]),
        None => (spec, ""),
    }
}

fn unquote(s: &str) -> &str {
    s.trim().trim_matches('"')
}

fn yarn(text: &str) -> Result<(String, Vec<Package>)> {
    if text.contains("\n__metadata:") || text.starts_with("__metadata:") {
        return yarn_berry(text);
    }
    let mut out = Vec::new();
    #[derive(Default)]
    struct Block {
        name: String,
        version: Option<String>,
        resolved: Option<String>,
        integrity: Option<String>,
    }
    let mut current: Option<Block> = None;
    let flush = |current: &mut Option<Block>, out: &mut Vec<Package>| {
        if let Some(Block { name, version: Some(version), resolved, integrity }) = current.take() {
            // The part after `#` is the SHA-1 of a tarball, or the commit of a Git source.
            let (url, hash) = match resolved.as_deref().map(|r| r.split_once('#').unwrap_or((r, ""))) {
                Some((url, hash)) => (Some(url), hash.to_string()),
                None => (None, String::new()),
            };
            out.push(pkg(name, version, npm_source(url)).hashed([integrity.unwrap_or_default(), hash]));
        }
    };
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        if !line.starts_with(' ') {
            flush(&mut current, &mut out);
            let first = line.trim_end_matches(':').split(", ").next().unwrap_or_default();
            let (name, _) = split_at_version(unquote(first));
            current = Some(Block { name: name.to_string(), ..Block::default() });
        } else if let Some(cur) = current.as_mut()
            && line.starts_with("  ")
            && !line.starts_with("   ")
        {
            if let Some(v) = line.trim_start().strip_prefix("version ") {
                cur.version = Some(unquote(v).to_string());
            } else if let Some(r) = line.trim_start().strip_prefix("resolved ") {
                cur.resolved = Some(unquote(r).to_string());
            } else if let Some(i) = line.trim_start().strip_prefix("integrity ") {
                cur.integrity = Some(unquote(i).to_string());
            }
        }
    }
    flush(&mut current, &mut out);
    if out.is_empty() && !text.contains("yarn lockfile") {
        return Err(bad("no entries"));
    }
    Ok(("yarn.lock v1".into(), out))
}

fn yarn_berry(text: &str) -> Result<(String, Vec<Package>)> {
    let doc = yaml_document(text.as_bytes()).ok_or_else(|| bad("not readable as YAML"))?;
    let root = doc.root();
    let version = root.get("__metadata").and_then(|m| m.get("version")).and_then(YamlRef::as_str);
    let mut out = Vec::new();
    for (key, entry) in root.entries() {
        if key == "__metadata" {
            continue;
        }
        let resolution = entry.get("resolution").and_then(YamlRef::as_str).unwrap_or_else(|| key.clone());
        let (name, reference) = split_at_version(&resolution);
        let version = entry.get("version").and_then(YamlRef::as_str).unwrap_or_default();
        let source = match reference.split_once(':') {
            Some(("npm", _)) | None => None,
            Some((protocol, rest)) => Some(format!("{protocol}:{}", rest.split("::").next().unwrap_or(rest))),
        };
        out.push(pkg(name, version, source).hashed(entry.get("checksum").and_then(YamlRef::as_str)));
    }
    Ok((format!("yarn.lock (Berry, v{})", version.unwrap_or_else(|| "?".into())), out))
}

// ---- pnpm ----

fn pnpm(data: &[u8]) -> Result<(String, Vec<Package>)> {
    let doc = yaml_document(data).ok_or_else(|| bad("not readable as YAML"))?;
    let root = doc.root();
    let version = root.get("lockfileVersion").and_then(YamlRef::as_str).ok_or_else(|| bad("no lockfileVersion"))?;
    let old = version.split('.').next().and_then(|v| v.parse::<u32>().ok()).is_some_and(|v| v < 6);
    let mut out = Vec::new();
    for (key, entry) in root.get("packages").into_iter().flat_map(YamlRef::entries) {
        let key = key.strip_prefix('/').unwrap_or(&key);
        // Peer dependency suffixes: `(react@18.2.0)` since v6, `_react@18.2.0` before.
        let key = key.split('(').next().unwrap_or(key);
        let (name, version) = if old {
            match key.rsplit_once('/') {
                Some((name, version)) => (name, version.split('_').next().unwrap_or(version)),
                None => (key, ""),
            }
        } else {
            split_at_version(key)
        };
        let resolution = entry.get("resolution");
        let source = resolution
            .and_then(|r| r.get("tarball").or(r.get("repo")).or(r.get("directory")))
            .and_then(YamlRef::as_str)
            .and_then(|s| npm_source(Some(&s)));
        let version = entry.get("version").and_then(YamlRef::as_str).unwrap_or_else(|| version.to_string());
        let hash = resolution.and_then(|r| r.get("integrity").or(r.get("commit"))).and_then(YamlRef::as_str);
        out.push(pkg(name, version, source).hashed(hash));
    }
    Ok((format!("pnpm-lock.yaml v{version}"), out))
}

// ---- Rust and Python (TOML) ----

#[derive(Deserialize)]
struct TomlLock<P> {
    #[serde(default = "Vec::new")]
    package: Vec<P>,
}

#[derive(Deserialize)]
struct CargoPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

#[derive(Deserialize)]
struct CargoMetadata {
    #[serde(default)]
    metadata: BTreeMap<String, toml::Value>,
}

fn cargo(text: &str) -> Result<Vec<Package>> {
    let lock: TomlLock<CargoPackage> = toml::from_str(text).map_err(|e| bad(e.message()))?;
    // Cargo before 1.41 keeps the checksums in a table of their own, as
    // `"checksum serde 1.0.0 (registry+https://…)" = "…"`.
    let old: Option<CargoMetadata> = toml::from_str(text).ok();
    let old = old.map(|o| o.metadata).unwrap_or_default();
    Ok(lock
        .package
        .into_iter()
        .map(|p| {
            let source = match p.source.as_deref() {
                Some("registry+https://github.com/rust-lang/crates.io-index" | "sparse+https://index.crates.io/") => {
                    None
                }
                Some(s) => Some(s.to_string()),
                None => Some("path".to_string()),
            };
            let checksum = p.checksum.or_else(|| {
                let key = format!("checksum {} {} ({})", p.name, p.version, p.source.as_deref()?);
                old.get(&key)?.as_str().filter(|sum| *sum != "<none>").map(str::to_string)
            });
            pkg(p.name, p.version, source).hashed(checksum)
        })
        .collect())
}

/// A file of a Python package, with its hash.
#[derive(Deserialize)]
struct HashedFile {
    /// Its name (Poetry) or where it is downloaded (uv).
    #[serde(default, alias = "url")]
    file: String,
    #[serde(default)]
    hash: String,
}

impl HashedFile {
    fn name(&self) -> &str {
        self.file.rsplit('/').next().unwrap_or(&self.file)
    }

    /// The hash with the file it belongs to.
    fn labelled(&self) -> String {
        if self.hash.is_empty() { String::new() } else { format!("{} {}", self.name(), self.hash).trim().to_string() }
    }
}

#[derive(Deserialize)]
struct PoetryPackage {
    name: String,
    version: String,
    source: Option<BTreeMap<String, toml::Value>>,
    #[serde(default)]
    files: Vec<HashedFile>,
}

/// Where Poetry before 1.3 lists the files of all packages.
#[derive(Deserialize)]
struct PoetryFiles {
    metadata: Option<PoetryMetadata>,
}

#[derive(Deserialize)]
struct PoetryMetadata {
    #[serde(default)]
    files: BTreeMap<String, Vec<HashedFile>>,
    /// Before Poetry 1.0: the hashes without the files.
    #[serde(default)]
    hashes: BTreeMap<String, Vec<String>>,
}

/// The version that a file of `package` is of, by its name (`foo-1.0-py3-none-any.whl`,
/// `foo-1.0.tar.gz`): the longest that fits, as `1.0` fits `foo-1.0.1.tar.gz` too.
/// `None` when the name does not tell.
fn version_of_file<'v>(package: &str, file: &str, versions: &[&'v str]) -> Option<&'v str> {
    // In file names, `-`, `_` and `.` in the name of the package are exchangeable.
    let is_mark = |c: char| matches!(c, '-' | '_' | '.');
    let mut rest = file;
    for part in package.split(is_mark).filter(|part| !part.is_empty()) {
        rest = rest.trim_start_matches(is_mark);
        let (head, tail) = rest.split_at_checked(part.len())?;
        if !head.eq_ignore_ascii_case(part) {
            return None;
        }
        rest = tail;
    }
    let rest = rest.strip_prefix('-')?;
    let fits = |v: &&&str| rest.strip_prefix(**v).is_some_and(|after| after.starts_with(['-', '.']));
    versions.iter().filter(fits).max_by_key(|v| v.len()).copied()
}

fn poetry(text: &str) -> Result<Vec<Package>> {
    let lock: TomlLock<PoetryPackage> = toml::from_str(text).map_err(|e| bad(e.message()))?;
    let old: Option<PoetryFiles> = toml::from_str(text).ok();
    let (old_files, old_hashes) = old.and_then(|o| o.metadata).map(|m| (m.files, m.hashes)).unwrap_or_default();
    let mut versions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in &lock.package {
        versions.entry(p.name.clone()).or_default().push(p.version.clone());
    }
    Ok(lock
        .package
        .into_iter()
        .map(|p| {
            let source = p.source.map(|s| {
                let get = |k: &str| s.get(k).and_then(toml::Value::as_str).unwrap_or_default().to_string();
                let rev = get("resolved_reference");
                let rev = if rev.is_empty() { get("reference") } else { rev };
                let mut s = format!("{} {}", get("type"), get("url"));
                if !rev.is_empty() {
                    s = format!("{s}#{rev}");
                }
                s
            });
            // The old tables are by name only. Files whose version is not clear count
            // for every version of the package.
            let all: Vec<&str> = versions[&p.name].iter().map(String::as_str).collect();
            let of_this = |f: &&HashedFile| version_of_file(&p.name, f.name(), &all).is_none_or(|v| v == p.version);
            let files = old_files.get(&p.name).into_iter().flatten().filter(of_this).chain(&p.files);
            let hashes: Vec<String> =
                files.map(HashedFile::labelled).chain(old_hashes.get(&p.name).into_iter().flatten().cloned()).collect();
            pkg(p.name, p.version, source).hashed(hashes)
        })
        .collect())
}

#[derive(Deserialize)]
struct UvPackage {
    name: String,
    version: Option<String>,
    source: Option<BTreeMap<String, toml::Value>>,
    sdist: Option<HashedFile>,
    #[serde(default)]
    wheels: Vec<HashedFile>,
}

fn uv(text: &str) -> Result<Vec<Package>> {
    let lock: TomlLock<UvPackage> = toml::from_str(text).map_err(|e| bad(e.message()))?;
    Ok(lock
        .package
        .into_iter()
        .map(|p| {
            let source = p.source.and_then(|s| {
                let (kind, value) = s.iter().next()?;
                let value = value.as_str().map_or_else(|| value.to_string(), str::to_string);
                (!(kind == "registry" && value == "https://pypi.org/simple")).then(|| format!("{kind} {value}"))
            });
            let files = p.sdist.into_iter().chain(p.wheels);
            pkg(p.name, p.version.unwrap_or_default(), source).hashed(files.map(|f| f.labelled()))
        })
        .collect())
}

// ---- Pipenv and Composer (JSON) ----

#[derive(Deserialize)]
struct PipfileLock {
    #[serde(default)]
    default: BTreeMap<String, PipfileEntry>,
    #[serde(default)]
    develop: BTreeMap<String, PipfileEntry>,
}

#[derive(Deserialize)]
struct PipfileEntry {
    version: Option<String>,
    git: Option<String>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    path: Option<String>,
    file: Option<String>,
    #[serde(default)]
    hashes: Vec<String>,
}

fn pipenv(data: &[u8]) -> Result<Vec<Package>> {
    let lock: PipfileLock = serde_json::from_slice(data).map_err(bad)?;
    Ok(lock
        .default
        .into_iter()
        .chain(lock.develop)
        .map(|(name, e)| {
            let version = e.version.as_deref().map(|v| v.trim_start_matches("==").to_string()).unwrap_or_default();
            let source = match (e.git, e.path, e.file) {
                (Some(git), _, _) => {
                    Some(format!("git {git}{}", e.reference.map(|r| format!("#{r}")).unwrap_or_default()))
                }
                (_, Some(path), _) => Some(format!("path {path}")),
                (_, _, Some(file)) => Some(format!("file {file}")),
                _ => None,
            };
            pkg(name, version, source).hashed(e.hashes)
        })
        .collect())
}

#[derive(Deserialize)]
struct ComposerLock {
    #[serde(default)]
    packages: Vec<ComposerPackage>,
    #[serde(rename = "packages-dev", default)]
    packages_dev: Vec<ComposerPackage>,
}

#[derive(Deserialize)]
struct ComposerPackage {
    name: String,
    version: String,
    source: Option<ComposerSource>,
    dist: Option<ComposerSource>,
}

#[derive(Deserialize)]
struct ComposerSource {
    reference: Option<String>,
    shasum: Option<String>,
}

fn composer(data: &[u8]) -> Result<Vec<Package>> {
    let lock: ComposerLock = serde_json::from_slice(data).map_err(bad)?;
    Ok(lock
        .packages
        .into_iter()
        .chain(lock.packages_dev)
        .map(|p| {
            // Releases are pinned by their commit as well: a tag can be moved.
            let [source, dist] = [&p.source, &p.dist].map(|s| s.as_ref().and_then(|s| s.reference.clone()));
            let commit = source.clone().or_else(|| dist.clone());
            let mut hashes: Vec<String> = match (source, dist) {
                // Usually the same commit; otherwise it counts which is which.
                (Some(source), Some(dist)) if source == dist => vec![source],
                (source, dist) => {
                    source.map(|s| format!("source {s}")).into_iter().chain(dist.map(|d| format!("dist {d}"))).collect()
                }
            };
            let sum = p.dist.and_then(|d| d.shasum).filter(|sum| !sum.is_empty());
            hashes.extend(sum.map(|sum| format!("sha1 {sum}")));
            // A branch (`dev-main`) is shown with its commit.
            let commit = commit.filter(|_| p.version.starts_with("dev-"));
            let version = match commit {
                Some(c) => format!("{}#{}", p.version, c.get(..12).unwrap_or(&c)),
                None => p.version,
            };
            pkg(p.name, version, None).hashed(hashes)
        })
        .collect())
}

// ---- Bundler and Go (line formats) ----

fn bundler(text: &str) -> Vec<Package> {
    let mut out = Vec::new();
    let (mut section, mut remote, mut revision) = ("", String::new(), String::new());
    for line in text.lines() {
        if !line.starts_with(' ') {
            section = line.trim();
            remote.clear();
            revision.clear();
            continue;
        }
        if !matches!(section, "GEM" | "GIT" | "PATH" | "PLUGIN SOURCE") {
            continue;
        }
        if let Some(r) = line.strip_prefix("  remote: ") {
            remote = r.trim().to_string();
        } else if let Some(r) = line.strip_prefix("  revision: ") {
            revision = r.trim().to_string();
        } else if let Some(spec) = line.strip_prefix("    ").filter(|s| !s.starts_with(' '))
            && let Some((name, version)) = spec.split_once(" (")
        {
            let source = match section {
                "GEM" if remote.trim_end_matches('/') == "https://rubygems.org" => None,
                "GIT" => Some(format!("git {remote}#{}", revision.get(..12).unwrap_or(&revision))),
                "PATH" => Some(format!("path {remote}")),
                _ => Some(format!("remote {remote}")),
            };
            out.push(pkg(name, version.trim_end_matches(')'), source));
        }
    }
    // Bundler 2.6 and later: `  rack (3.2.7) sha256=…`.
    let mut sums: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    for line in text.lines().skip_while(|l| l.trim_end() != "CHECKSUMS").skip(1).take_while(|l| l.starts_with(' ')) {
        if let Some((name, (version, sum))) =
            line.trim().split_once(" (").and_then(|(name, rest)| Some((name, rest.split_once(')')?)))
        {
            sums.insert((name, version), sum.trim());
        }
    }
    out.into_iter()
        .map(|p| {
            let sum = sums.get(&(p.name.as_str(), p.version.as_str())).map(|s| s.to_string());
            p.hashed(sum)
        })
        .collect()
}

fn go_sum(text: &str) -> Vec<Package> {
    // module, version → whether the module's code (not only its go.mod) is listed, and the hashes.
    let mut modules: BTreeMap<(&str, &str), (bool, Vec<String>)> = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(module), Some(version)) = (parts.next(), parts.next()) else { continue };
        let (version, code) = match version.strip_suffix("/go.mod") {
            Some(v) => (v, false),
            None => (version, true),
        };
        let (has_code, hashes) = modules.entry((module, version)).or_default();
        *has_code |= code;
        if let Some(hash) = parts.next() {
            hashes.push(format!("{}{hash}", if code { "" } else { "go.mod " }));
        }
    }
    modules
        .into_iter()
        .map(|((m, v), (code, hashes))| pkg(m, v, (!code).then(|| "go.mod only".to_string())).hashed(hashes))
        .collect()
}

// ---- Conan ----

/// A Conan reference `name/version@user/channel#revision%timestamp` as name and
/// the rest without the timestamp, with `:package_id` when given.
fn conan_ref(reference: &str, package_id: Option<&str>, kind: Option<&str>) -> Option<Package> {
    let reference = reference.split('%').next().unwrap_or(reference);
    let (name, version) = reference.split_once('/')?;
    let version = match package_id {
        Some(id) => format!("{version}:{id}"),
        None => version.to_string(),
    };
    Some(pkg(name, version, kind.map(str::to_string)))
}

fn conan(data: &[u8]) -> Result<(String, Vec<Package>)> {
    let root: serde_json::Value = serde_json::from_slice(data).map_err(bad)?;
    let version = root.get("version").and_then(|v| v.as_str()).unwrap_or("?");
    let strings = |v: Option<&serde_json::Value>| -> Vec<String> {
        v.and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    };
    let mut packages = Vec::new();
    let Some(lock) = root.get("graph_lock") else {
        // Conan 2: lists of references by kind.
        if root.get("requires").is_none() {
            return Err(bad("no requires"));
        }
        for (key, kind) in [
            ("requires", None),
            ("build_requires", Some("build")),
            ("python_requires", Some("python")),
            ("config_requires", Some("config")),
        ] {
            packages.extend(strings(root.get(key)).iter().filter_map(|r| conan_ref(r, None, kind)));
        }
        return Ok((format!("conan.lock v{version} (Conan 2)"), packages));
    };
    // Conan 1: a graph of nodes; the consumer has a path instead of a recipe.
    let nodes = lock.get("nodes").and_then(|n| n.as_object()).ok_or_else(|| bad("no nodes"))?;
    let tools: Vec<String> = nodes.values().flat_map(|n| strings(n.get("build_requires"))).collect();
    for (id, node) in nodes {
        if node.get("path").is_some() {
            continue;
        }
        let Some(reference) = node.get("ref").and_then(|r| r.as_str()) else { continue };
        let build = node.get("context").and_then(|c| c.as_str()) == Some("build") || tools.contains(id);
        let package_id = node.get("package_id").and_then(|p| p.as_str());
        packages.extend(conan_ref(reference, package_id, build.then_some("build")));
        packages.extend(strings(node.get("python_requires")).iter().filter_map(|r| conan_ref(r, None, Some("python"))));
    }
    Ok((format!("conan.lock v{version} (Conan 1)"), packages))
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! fixture {
        ($name:literal) => {
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/lockfile/", $name))
        };
    }

    /// The view without the hashes at the ends of its lines.
    fn unhashed(name: &str, data: &[u8]) -> String {
        let view = dependencies(name, data).unwrap();
        view.lines().map(|l| format!("{}\n", l.split("  [").next().unwrap())).collect()
    }

    fn packages(name: &str, data: &[u8]) -> String {
        unhashed(name, data).split("=== Packages ===\n").nth(1).unwrap().to_string()
    }

    const NPM: &str = "@types/node 20.11.0\nansi-styles 4.3.0\nchalk 4.1.2\ncolor-convert 2.0.1\ncolor-name 1.1.4\nhas-flag 4.0.0\nleft-pad 1.3.0\nms 2.1.3\nsupports-color 7.2.0\nundici-types 5.26.5\n";

    #[test]
    fn npm_yarn_and_pnpm_agree() {
        assert_eq!(packages("package-lock.json", fixture!("npm-v3/package-lock.json")), NPM);
        assert_eq!(packages("package-lock.json", fixture!("npm-v2/package-lock.json")), NPM);
        assert_eq!(packages("package-lock.json", fixture!("npm-v1/package-lock.json")), NPM);
        assert_eq!(packages("yarn.lock", fixture!("yarn-v1/yarn.lock")), NPM);
        assert_eq!(packages("pnpm-lock.yaml", fixture!("pnpm-v9/pnpm-lock.yaml")), NPM);
        assert_eq!(packages("pnpm-lock.yaml", fixture!("pnpm-v6/pnpm-lock.yaml")), NPM);
        assert_eq!(packages("pnpm-lock.yaml", fixture!("pnpm-v5/pnpm-lock.yaml")), NPM);
        let berry = unhashed("yarn.lock", fixture!("yarn-berry/yarn.lock"));
        assert!(berry.starts_with("Lockfile:          yarn.lock (Berry, v8)\n"), "{berry}");
        assert!(berry.contains("\ndemo 0.0.0-use.local  (workspace:.)\n"), "{berry}");
        for line in NPM.lines() {
            assert!(berry.contains(&format!("\n{line}\n")), "{line}\n{berry}");
        }
        let header = dependencies("package-lock.json", fixture!("npm-v3/package-lock.json")).unwrap();
        assert!(header.starts_with("Lockfile:          package-lock.json v3\nPackages:          10\n\n"), "{header}");
    }

    #[test]
    fn an_update_shows_as_changed_lines() {
        let (a, b) = (
            packages("package-lock.json", fixture!("npm-v3/package-lock.json")),
            packages("package-lock.json", fixture!("npm-v3-updated/package-lock.json")),
        );
        let removed: Vec<&str> = a.lines().filter(|l| !b.lines().any(|m| m == *l)).collect();
        let added: Vec<&str> = b.lines().filter(|l| !a.lines().any(|m| m == *l)).collect();
        assert_eq!(removed, ["ms 2.1.3"]);
        assert_eq!(added, ["debug 4.3.4", "ms 2.1.2"]);
    }

    #[test]
    fn similar_when_versions_match() {
        let (v2, v3) = (fixture!("npm-v2/package-lock.json"), fixture!("npm-v3/package-lock.json"));
        assert_eq!(same_packages("package-lock.json", v2, v3), Some(true));
        assert_eq!(same_packages("package-lock.json", v3, fixture!("npm-v3-updated/package-lock.json")), Some(false));
        assert_eq!(same_packages("package-lock.json", v3, b"{"), None);
    }

    #[test]
    fn other_ecosystems() {
        let c = unhashed("Cargo.lock", fixture!("cargo/Cargo.lock"));
        assert!(c.contains("\nlocaldep 0.3.0  (path)\n") && c.contains("\nserde 1.0."), "{c}");
        assert!(c.contains("Sources:           path 2, registry "), "{c}");
        let p = unhashed("poetry.lock", fixture!("poetry/poetry.lock"));
        assert!(p.contains("\nrequests 2.32.3\n") && p.contains("\nattrs 26.1.0\n"), "{p}");
        let u = unhashed("uv.lock", fixture!("uv/uv.lock"));
        assert!(u.contains("\nrequests 2.32.3\n") && u.contains("\ndemo 0.1.0  (virtual .)\n"), "{u}");
        let pe = unhashed("Pipfile.lock", fixture!("pipenv/Pipfile.lock"));
        assert!(pe.contains("\nrequests 2.32.3\n") && pe.contains("\npytest "), "{pe}");
        let co = unhashed("composer.lock", fixture!("composer/composer.lock"));
        assert!(co.contains("\npsr/log 3.") && co.contains("\nmonolog/monolog 3."), "{co}");
        let g = unhashed("Gemfile.lock", fixture!("bundler/Gemfile.lock"));
        assert!(g.contains("\nnokogiri 1.19.4-x86_64-linux-gnu\n") && g.contains("\nrack 3."), "{g}");
        let go = unhashed("go.sum", fixture!("go/go.sum"));
        assert!(go.contains("\ngithub.com/google/uuid v1.6.0\n"), "{go}");
        assert_eq!(
            packages("go.sum", b"a v1 h1:x\na v1/go.mod h1:y\nb v2/go.mod h1:z\n"),
            "a v1\nb v2  (go.mod only)\n"
        );
    }

    #[test]
    fn another_hash_for_the_same_version_differs() {
        let sri = |hash: &str| {
            format!(
                r#"{{"lockfileVersion":3,"packages":{{"node_modules/ms":{{"version":"2.1.3","integrity":"{hash}"}}}}}}"#
            )
        };
        let yarn = |tail: &str| format!("# yarn lockfile v1\n\nms@^2:\n  version \"2.1.3\"\n  {tail}\n");
        let cases: Vec<(&str, String, String)> = vec![
            ("package-lock.json", sri("sha512-AAAA"), sri("sha512-BBBB")),
            ("yarn.lock", yarn("integrity sha512-AAAA"), yarn("integrity sha512-BBBB")),
            (
                "yarn.lock",
                yarn("resolved \"https://registry.yarnpkg.com/ms/-/ms-2.1.3.tgz#aaaa\""),
                yarn("resolved \"https://registry.yarnpkg.com/ms/-/ms-2.1.3.tgz#bbbb\""),
            ),
            ("go.sum", "a v1 h1:x\na v1/go.mod h1:y\n".into(), "a v1 h1:x\na v1/go.mod h1:z\n".into()),
        ];
        let cargo = |sum: &str| {
            let source = "registry+https://github.com/rust-lang/crates.io-index";
            let package = format!("[[package]]\nname = \"ms\"\nversion = \"1.0.0\"\nsource = \"{source}\"\n");
            let old = format!("{package}\n[metadata]\n\"checksum ms 1.0.0 ({source})\" = \"{sum}\"\n");
            (old, format!("{package}checksum = \"{sum}\"\n"))
        };
        // The last digit of a long hash counts, and a checksum may be in either place.
        let sums = ["a".repeat(64), "a".repeat(63) + "b"].map(|sum| cargo(&sum));
        assert_eq!(same_packages("Cargo.lock", sums[0].0.as_bytes(), sums[0].1.as_bytes()), Some(true));
        let composer = |source: &str, dist: &str| {
            format!(
                r#"{{"packages":[{{"name":"a/b","version":"1.0","source":{{"reference":"{source}"}},"dist":{{"reference":"{dist}"}}}}]}}"#
            )
        };
        let poetry = |hash: &str| {
            format!("[[package]]\nname = \"foo\"\nversion = \"1.0\"\n\n[metadata.hashes]\nfoo = [\"{hash}\"]\n")
        };
        let cases = cases.into_iter().chain([
            ("Cargo.lock", sums[0].0.clone(), sums[1].0.clone()),
            ("Cargo.lock", sums[0].1.clone(), sums[1].1.clone()),
            ("composer.lock", composer("c1", "c1"), composer("c1", "c2")),
            ("composer.lock", composer("c1", "c2"), composer("c2", "c1")),
            ("poetry.lock", poetry("aaaa"), poetry("bbbb")),
        ]);
        for (name, a, b) in &cases.collect::<Vec<_>>() {
            assert_eq!(same_packages(name, a.as_bytes(), a.as_bytes()), Some(true), "{name}");
            assert_eq!(same_packages(name, a.as_bytes(), b.as_bytes()), Some(false), "{name}");
            let (va, vb) = (dependencies(name, a.as_bytes()).unwrap(), dependencies(name, b.as_bytes()).unwrap());
            let changed = va.lines().zip(vb.lines()).filter(|(x, y)| x != y).count();
            assert_eq!(changed, 1, "the view shows it, on the line of the package: {va}{vb}");
        }
        // In real lockfiles: one digit of one hash changed.
        for (name, data, hash) in [
            ("Cargo.lock", &fixture!("cargo/Cargo.lock")[..], "checksum = \""),
            ("poetry.lock", fixture!("poetry/poetry.lock"), "sha256:"),
            ("uv.lock", fixture!("uv/uv.lock"), "sha256:"),
            ("Pipfile.lock", fixture!("pipenv/Pipfile.lock"), "default\": {\n"),
            ("composer.lock", fixture!("composer/composer.lock"), "\"reference\": \""),
            ("Gemfile.lock", fixture!("bundler/Gemfile.lock"), "aarch64-linux-gnu) sha256="),
            ("pnpm-lock.yaml", fixture!("pnpm-v9/pnpm-lock.yaml"), "integrity: sha512-"),
            ("yarn.lock", fixture!("yarn-berry/yarn.lock"), "checksum: "),
            ("go.sum", fixture!("go/go.sum"), "h1:"),
        ] {
            let text = std::str::from_utf8(data).unwrap();
            let mut at = text.find(hash).unwrap_or_else(|| panic!("{name}: {hash}")) + hash.len();
            if name == "Pipfile.lock" {
                at += text[at..].find("sha256:").unwrap() + "sha256:".len();
            }
            let mut other = data.to_vec();
            // The last digit: nothing of a hash may be left out.
            at += data[at..].iter().position(|c| !c.is_ascii_alphanumeric() && !b"+/".contains(c)).unwrap() - 1;
            other[at] = if other[at] == b'0' { b'1' } else { b'0' };
            assert_eq!(same_packages(name, data, &other), Some(false), "{name}");
        }
    }

    /// Poetry moved the files of all packages from one table to each package.
    #[test]
    fn poetry_files_are_of_their_version() {
        let package =
            |version: &str, files: &str| format!("[[package]]\nname = \"foo\"\nversion = \"{version}\"\n{files}\n");
        let file = |name: &str, hash: &str| format!("{{file = \"{name}\", hash = \"sha256:{hash}\"}}");
        let (one, patch) = (file("foo-1.0.tar.gz", "aa"), file("foo-1.0.1-py3-none-any.whl", "bb"));
        let old = package("1.0", "") + &package("1.0.1", "") + &format!("[metadata.files]\nfoo = [{one}, {patch}]\n");
        let new = package("1.0", &format!("files = [{one}]")) + &package("1.0.1", &format!("files = [{patch}]"));
        assert_eq!(same_packages("poetry.lock", old.as_bytes(), new.as_bytes()), Some(true));
        let of = |package: &str, file: &str| version_of_file(package, file, &["2.0", "1.0", "1.0.1"]);
        assert_eq!(of("foo-1.0", "foo-1.0-2.0.tar.gz"), Some("2.0"), "the package is named like a version");
        assert_eq!(of("My.Pkg", "my_pkg-1.0.1-py3-none-any.whl"), Some("1.0.1"));
        assert_eq!(of("foo", "foo-3.0.tar.gz"), None);
        assert_eq!(of("foo", "other-1.0.tar.gz"), None);
        let swapped = package("1.0", &format!("files = [{patch}]")) + &package("1.0.1", &format!("files = [{one}]"));
        assert_eq!(same_packages("poetry.lock", new.as_bytes(), swapped.as_bytes()), Some(false));
    }

    #[test]
    fn detection_and_damaged_input() {
        assert_eq!(format_of("x/y/Cargo.lock"), Some(Format::Cargo));
        assert_eq!(format_of("package.json"), None);
        assert_eq!(format_of("my-yarn.lock"), None);
        for (name, data) in [
            ("package-lock.json", &fixture!("npm-v3/package-lock.json")[..]),
            ("Cargo.lock", fixture!("cargo/Cargo.lock")),
            ("pnpm-lock.yaml", fixture!("pnpm-v9/pnpm-lock.yaml")),
            ("yarn.lock", fixture!("yarn-berry/yarn.lock")),
            ("composer.lock", fixture!("composer/composer.lock")),
            ("conan.lock", fixture!("conan2/conan.lock")),
            ("conan.lock", fixture!("conan1/conan.lock")),
        ] {
            for n in [0, 1, 7, data.len() / 3, data.len() - 1] {
                let _ = dependencies(name, &data[..n]);
            }
            let _ = dependencies(name, b"\x00\xff garbage");
        }
        assert!(dependencies("Cargo.lock", b"[[package]]\nname = 1\n").is_err());
    }
}
