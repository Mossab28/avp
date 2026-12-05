//! The verdict registry for Rust, with no adapter to load. `cargo test` says which test binary it
//! runs ("Running tests/api.rs (target/debug/deps/api-1a2b)") and how each ended ("test result:"),
//! and rustc wrote beside each binary the source files that went into it (its dep-info, `.d`,
//! `include_str!` files included, not what a procedural macro reads). A test, here, is a test binary: a
//! crate's unit tests (`src/lib.rs`, `src/main.rs`) or a file right under `tests/`. It reads its own
//! sources and those of the workspace's crates it builds on, found through the path dependencies of
//! each Cargo.toml. `{stale_cargo}` gives the stale ones back to cargo as `-p`, `--lib`, `--test`.

use crate::registry::{Reads, StepReads, TestRun};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Whether `path` is the root of a cargo target that holds tests: a crate's library or binary, a
/// file (or a folder's main.rs) right under `tests/`. A module shared by tests (tests/common/mod.rs)
/// is not one: no binary of its own, it is among the sources of those that use it.
pub fn is_target(path: &str) -> bool {
    target_of(path).is_some()
}

/// What a target root is: its package's folder ("" at the root) and how cargo selects it.
#[derive(Debug, PartialEq)]
enum Target<'a> {
    Lib(&'a str),
    /// A binary: its package folder, and its name when the file says it (src/bin/<name>.rs).
    Bin(&'a str, Option<&'a str>),
    Test(&'a str, &'a str),
}

fn target_of(path: &str) -> Option<Target<'_>> {
    let parts: Vec<&str> = path.split('/').collect();
    let rs = |f: &str| f.strip_suffix(".rs").is_some_and(|s| !s.is_empty());
    Some(match parts.as_slice() {
        [.., "src", "lib.rs"] => Target::Lib(package(path, 2)),
        [.., "src", "main.rs"] => Target::Bin(package(path, 2), None),
        [.., "src", "bin", f] if rs(f) => Target::Bin(package(path, 3), Some(rs_stem(last(path, 1)))),
        [.., "src", "bin", _, "main.rs"] => Target::Bin(package(path, 4), Some(last(path, 2))),
        [.., "tests", f] if rs(f) => Target::Test(package(path, 2), rs_stem(last(path, 1))),
        [.., "tests", _, "main.rs"] => Target::Test(package(path, 3), last(path, 2)),
        _ => return None,
    })
}

/// `path` without its last `tail` components: the package's folder, "" at the root.
fn package(path: &str, tail: usize) -> &str {
    let mut p = path;
    for _ in 0..tail {
        p = p.rsplit_once('/').map_or("", |(d, _)| d);
    }
    p
}

/// The `n`th component of `path` from the end, 1 the last.
fn last(path: &str, n: usize) -> &str {
    path.rsplit('/').nth(n - 1).unwrap_or("")
}

fn rs_stem(f: &str) -> &str {
    f.strip_suffix(".rs").unwrap_or(f)
}

/// One test binary a run of `cargo test` reported: its root as cargo prints it (relative to its
/// package), the binary, and how it ended when a "test result:" line said.
#[derive(Debug, PartialEq)]
struct Ran {
    src: String,
    bin: String,
    passed: Option<bool>,
    seconds: Option<f64>,
}

fn ran<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<Ran> {
    let running = Regex::new(r"^\s*Running (?:unittests )?(\S+\.rs) \((.+)\)\s*$").unwrap();
    let result = Regex::new(r"^\s*test result: (ok|FAILED)\.(?:.*finished in ([0-9.]+)s)?").unwrap();
    let mut out: Vec<Ran> = Vec::new();
    // The last binary still waits for its result: a doc test's result is no binary's.
    let mut open = false;
    for raw in lines {
        let line = crate::check::strip_ansi(raw);
        if let Some(c) = running.captures(&line) {
            out.push(Ran { src: c[1].to_string(), bin: c[2].to_string(), passed: None, seconds: None });
            open = true;
        } else if line.trim_start().starts_with("Doc-tests ") {
            open = false;
        } else if let (true, Some(c)) = (open, result.captures(&line)) {
            if let Some(r) = out.last_mut() {
                r.passed = Some(&c[1] == "ok");
                r.seconds = c.get(2).and_then(|m| m.as_str().parse().ok());
            }
            open = false;
        }
    }
    out
}

/// The source files a dep-info names: rustc writes each as a rule of its own, nothing after the
/// colon ("src/lib.rs:"), relative to where it ran (the workspace) or absolute.
fn sources(depinfo: &str) -> Vec<String> {
    depinfo.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.strip_suffix(':')).filter(|l| !l.is_empty()).map(|l| l.replace("\\ ", " ")).collect()
}

/// A package's Cargo.toml, read from the step's folder.
fn manifest(root: &Path, pkg: &str) -> Option<toml::Value> {
    fs::read_to_string(root.join(pkg).join("Cargo.toml")).ok()?.parse().ok()
}

/// `dir/rel` as a path of the tree, ".." resolved. None: outside it.
fn joined(dir: &str, rel: &str) -> Option<String> {
    let p = if dir.is_empty() || dir == "." { rel.to_string() } else { format!("{dir}/{rel}") };
    crate::registry::inside("", &p).map(|p| if p == "." { String::new() } else { p })
}

/// The packages of the tree `pkg` builds on through path dependencies, itself first: its
/// dependencies of every kind (dev ones are its tests'), then theirs, dev ones left out.
fn closure(root: &Path, pkg: &str) -> Vec<String> {
    let mut seen = vec![pkg.to_string()];
    let mut i = 0;
    while i < seen.len() {
        let here = seen[i].clone();
        let kinds: &[&str] = if i == 0 { &["dependencies", "dev-dependencies", "build-dependencies"] } else { &["dependencies", "build-dependencies"] };
        for dep in path_deps(root, &here, kinds) {
            if !seen.contains(&dep) {
                seen.push(dep);
            }
        }
        i += 1;
    }
    seen
}

/// The packages a manifest names by path in `kinds` (and under `[target.*]`), `{ workspace = true }`
/// resolved in the workspace's manifest.
fn path_deps(root: &Path, pkg: &str, kinds: &[&str]) -> Vec<String> {
    let Some(m) = manifest(root, pkg) else { return vec![] };
    let mut tables: Vec<&toml::Value> = kinds.iter().filter_map(|k| m.get(*k)).collect();
    if let Some(targets) = m.get("target").and_then(|t| t.as_table()) {
        tables.extend(targets.values().flat_map(|t| kinds.iter().filter_map(|k| t.get(*k))));
    }
    let workspace = workspace_of(root, pkg);
    let mut out = Vec::new();
    for (name, dep) in tables.iter().filter_map(|t| t.as_table()).flatten() {
        let found = match (dep.get("path").and_then(|p| p.as_str()), dep.get("workspace").and_then(|w| w.as_bool())) {
            (Some(path), _) => joined(pkg, path),
            (None, Some(true)) => workspace.as_ref().and_then(|(dir, m)| {
                let path = m.get("workspace")?.get("dependencies")?.get(name)?.get("path")?.as_str()?;
                joined(dir, path)
            }),
            _ => None,
        };
        out.extend(found);
    }
    out
}

/// The workspace `pkg` belongs to: the nearest folder above it (itself included) whose Cargo.toml
/// has a `[workspace]`, with that manifest.
fn workspace_of(root: &Path, pkg: &str) -> Option<(String, toml::Value)> {
    let mut dir = pkg.to_string();
    loop {
        if let Some(m) = manifest(root, &dir).filter(|m| m.get("workspace").is_some()) {
            return Some((dir, m));
        }
        if dir.is_empty() {
            return None;
        }
        dir = dir.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
    }
}

/// The name rustc gives a package's library: `[lib] name`, else the package's with `-` as `_`.
fn lib_name(m: &toml::Value) -> Option<String> {
    let named = m.get("lib").and_then(|l| l.get("name")).and_then(|n| n.as_str());
    named.map(String::from).or_else(|| m.get("package")?.get("name")?.as_str().map(|n| n.replace('-', "_")))
}

/// What the test binaries of a step's `cargo test` read, from its output and the dep-info beside
/// each binary, as the registry takes a runner's report. None: no cargo test ran here.
pub fn reads<'a>(lines: impl Iterator<Item = &'a str>, root: &Path) -> Option<StepReads> {
    let ran = ran(lines);
    if ran.is_empty() {
        return None;
    }
    let roots: Vec<String> = [Some(root.to_path_buf()), fs::canonicalize(root).ok()].into_iter().flatten().map(|r| r.to_string_lossy().trim_end_matches('/').to_string()).collect();
    let rel = |p: &Path| roots.iter().find_map(|r| crate::registry::inside(r, &p.to_string_lossy())).map(|p| if p == "." { String::new() } else { p });
    // Cargo prints a binary from where it ran: the step's folder, or a folder in it (`cd backend`).
    let folders: Vec<PathBuf> = std::iter::once(root.to_path_buf()).chain(subfolders(root, 2)).collect();
    let depinfo = |bin: &str| {
        let bin = bin.strip_suffix(".exe").unwrap_or(bin);
        let named = Path::new(bin);
        let found = if named.is_absolute() { Some(named.to_path_buf()) } else { folders.iter().map(|f| f.join(named)).find(|p| p.with_file_name(format!("{}.d", file_name(p))).is_file()) };
        found.map(|p| p.with_file_name(format!("{}.d", file_name(&p)))).filter(|d| d.is_file())
    };
    let mut out = StepReads::default();
    let mut libs: BTreeMap<(PathBuf, String), Vec<String>> = BTreeMap::new();
    for r in &ran {
        let Some(d) = depinfo(&r.bin) else { continue };
        let deps = d.parent().unwrap_or(root).to_path_buf();
        let own = sources(&fs::read_to_string(&d).unwrap_or_default());
        // Relative sources are the workspace's: the folder above `target`, or where cargo ran.
        let bases: Vec<PathBuf> = deps.ancestors().find(|a| a.file_name().is_some_and(|n| n == "target")).and_then(|t| t.parent()).map(Path::to_path_buf).into_iter().chain(folders.iter().cloned()).collect();
        let Some(base) = bases.iter().find(|b| own.iter().any(|s| s.ends_with(&r.src) && b.join(s).is_file())).or(bases.first()).cloned() else { continue };
        let in_tree = |s: &str| rel(&base.join(s));
        let files: Vec<String> = own.iter().filter_map(|s| in_tree(s)).collect();
        // The binary is the test: its root's path in the tree, the folder of its package before it.
        let Some(test) = files.iter().find(|f| f.ends_with(&r.src) && is_target(f)).cloned() else { continue };
        let pkg = test[..test.len() - r.src.len()].trim_end_matches('/').to_string();
        let mut reads = Reads { files: files.into_iter().collect(), ..Default::default() };
        for q in closure(root, &pkg) {
            let Some(m) = manifest(root, &q) else { continue };
            reads.files.insert(joined(&q, "Cargo.toml").unwrap_or_default());
            // A build script reads what it says to cargo, out of AVP's sight: the whole package.
            if root.join(&q).join("build.rs").is_file() {
                reads.under.insert(if q.is_empty() { ".".into() } else { q.clone() });
            }
            let Some(lib) = lib_name(&m) else { continue };
            let lib_files = libs.entry((deps.clone(), lib.clone())).or_insert_with(|| {
                let prefix = format!("{lib}-");
                let found = fs::read_dir(&deps).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&prefix) && e.file_name().to_string_lossy().ends_with(".d"));
                found.flat_map(|e| sources(&fs::read_to_string(e.path()).unwrap_or_default())).filter_map(|s| in_tree(&s)).collect()
            });
            // Only this package's own library: another crate of that name lives outside the tree.
            reads.files.extend(lib_files.iter().filter(|f| q.is_empty() || f.starts_with(&format!("{q}/"))).cloned());
        }
        let run = out.tests.entry(test).or_insert_with(|| TestRun { reads: Reads::default(), passed: None, seconds: None });
        run.reads.files.extend(reads.files);
        run.reads.under.extend(reads.under);
        run.passed = match (run.passed, r.passed) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (a, b) => b.or(a),
        };
        run.seconds = r.seconds.map(|s| s + run.seconds.unwrap_or(0.0)).or(run.seconds);
        if let Some((ws, _)) = workspace_of(root, &pkg) {
            // Cargo looks for its targets across the workspace: a new one there is this step's.
            out.runner.dirs.insert(if ws.is_empty() { ".".into() } else { ws });
        }
    }
    // What every test hangs on beside its own reads: the toolchain and cargo's settings.
    for f in ["rust-toolchain.toml", "rust-toolchain", ".cargo/config.toml", ".cargo/config"] {
        for ws in out.runner.dirs.clone() {
            let p = joined(if ws == "." { "" } else { &ws }, f).unwrap_or_default();
            if root.join(&p).is_file() {
                out.runner.files.insert(p);
            }
        }
    }
    (!out.tests.is_empty()).then_some(out)
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

/// The folders under `root`, `depth` levels down, but those no cargo runs from.
fn subfolders(root: &Path, depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut level = vec![root.to_path_buf()];
    for _ in 0..depth {
        let mut next = Vec::new();
        for dir in &level {
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if e.file_type().is_ok_and(|t| t.is_dir()) && !name.starts_with('.') && !matches!(name.as_str(), "target" | "node_modules") {
                    next.push(e.path());
                }
            }
        }
        out.extend(next.iter().cloned());
        level = next;
    }
    out
}

/// `{stale_cargo}`: the stale tests as `cargo test`'s selection, `-p <package>` for each package
/// with one, then `--lib`, `--bin <name>`, `--test <name>`. Cargo applies the selection to every
/// package named, so a library runs when another package's is stale: more than needed, never less.
/// Paths that are no cargo target (another runner's) are left out; none left, it is empty and every
/// test runs.
pub fn selection(stale: &[String], root: &Path) -> String {
    let (mut packages, mut flags) = (BTreeSet::new(), BTreeSet::new());
    for path in stale {
        let Some(t) = target_of(path) else { continue };
        let pkg = match t {
            Target::Lib(p) | Target::Bin(p, _) | Target::Test(p, _) => p,
        };
        let Some(m) = manifest(root, pkg) else { continue };
        let Some(name) = m.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str()) else { continue };
        // A target a manifest names itself ([[test]], [[bin]]) goes by that name.
        let declared = |kind: &str, file: &str| m.get(kind).and_then(|v| v.as_array()).and_then(|a| a.iter().find(|t| t.get("path").and_then(|p| p.as_str()).is_some_and(|p| p.trim_start_matches("./") == file))).and_then(|t| t.get("name")?.as_str()).map(String::from);
        let file = &path[if pkg.is_empty() { 0 } else { pkg.len() + 1 }..];
        let flag = match t {
            Target::Lib(_) => "--lib".to_string(),
            Target::Bin(_, n) => format!("--bin {}", declared("bin", file).or(n.map(String::from)).unwrap_or_else(|| name.to_string())),
            Target::Test(_, n) => format!("--test {}", declared("test", file).unwrap_or_else(|| n.to_string())),
        };
        packages.insert(format!("-p {name}"));
        flags.insert(flag);
    }
    packages.into_iter().chain(flags).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace as cargo leaves it after `cargo test`: `app` depends on `core` by path (through the
    /// workspace), its test reads a data file, and the dep-info files rustc wrote.
    fn workspace(root: &Path) {
        let write = |p: &str, s: &str| {
            let p = root.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, s).unwrap();
        };
        write("Cargo.toml", "[workspace]\nmembers = [\"core\", \"app\"]\n[workspace.dependencies]\ncore = { path = \"core\" }\n");
        write("core/Cargo.toml", "[package]\nname = \"my-core\"\n[lib]\nname = \"core\"\n");
        write("core/src/lib.rs", "");
        write("core/src/parse.rs", "");
        write("app/Cargo.toml", "[package]\nname = \"app\"\n[dependencies]\ncore = { workspace = true }\n[[test]]\nname = \"e2e\"\npath = \"tests/end.rs\"\n");
        write("app/src/lib.rs", "");
        write("app/tests/api.rs", "");
        write("app/tests/end.rs", "");
        write("app/data/rows.sql", "");
        write("docs/readme.md", "");
        write("target/debug/deps/core-1.d", "target/debug/deps/libcore-1.rlib: core/src/lib.rs core/src/parse.rs\n\ncore/src/lib.rs:\ncore/src/parse.rs:\n");
        write("target/debug/deps/app-2.d", "target/debug/deps/app-2: app/src/lib.rs\n\napp/src/lib.rs:\n");
        write("target/debug/deps/api-3.d", "target/debug/deps/api-3: app/tests/api.rs app/tests/../data/rows.sql\n\napp/tests/api.rs:\napp/tests/../data/rows.sql:\n");
    }

    #[test]
    fn a_test_binary_reads_its_sources_and_the_workspace_crates_under_it() {
        let dir = std::env::temp_dir().join(format!("avp-cargo-reads-{}", ulid::Ulid::new()));
        workspace(&dir);
        let output = "   Compiling app v0.1.0\n     Running unittests src/lib.rs (target/debug/deps/app-2)\n\nrunning 3 tests\ntest result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.25s\n\n     Running tests/api.rs (target/debug/deps/api-3)\ntest api::rows ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.50s\n   Doc-tests app\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
        let r = reads(output.lines(), &dir).unwrap();
        let api = &r.tests["app/tests/api.rs"];
        assert_eq!(api.passed, Some(false));
        assert_eq!(api.seconds, Some(1.5));
        for f in ["app/tests/api.rs", "app/data/rows.sql", "app/src/lib.rs", "core/src/parse.rs", "app/Cargo.toml", "core/Cargo.toml"] {
            assert!(api.reads.files.contains(f), "{f} missing from {:?}", api.reads.files);
        }
        assert!(!api.reads.files.iter().any(|f| f.starts_with("docs/")));
        assert_eq!(r.tests["app/src/lib.rs"].passed, Some(true));
        assert!(r.runner.dirs.contains("."), "a new target anywhere in the workspace is this step's");
        assert_eq!(reads("test result: ok. 1 passed".lines(), &dir), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_tests_become_cargos_selection() {
        let dir = std::env::temp_dir().join(format!("avp-cargo-select-{}", ulid::Ulid::new()));
        workspace(&dir);
        let stale = ["app/tests/api.rs", "app/tests/end.rs", "core/src/lib.rs", "app/tests/common/mod.rs", "web/a.test.ts"].map(String::from);
        assert_eq!(selection(&stale, &dir), "-p app -p my-core --lib --test api --test e2e");
        assert_eq!(selection(&["web/a.test.ts".to_string()], &dir), "");
        let _ = fs::remove_dir_all(&dir);
        assert!(!is_target("app/tests/common/mod.rs") && is_target("app/src/bin/tool.rs") && is_target("src/main.rs"));
    }
}
