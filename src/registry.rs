//! The verdict registry: per repo and test, the last green verdict keyed by what the test read, so
//! that a step runs only the tests whose inputs changed (`{stale_tests}`) instead of all of them.
//!
//! Every CI speedup before this one rested on knowledge written by hand (lists of test files,
//! durations, path patterns) that nobody kept up, and decayed without a word. Nothing here is
//! written by a person: a step's runner says, per test, what it read (JSON lines in the folder
//! AVP_READS names; `registry_node.cjs` is Node's adapter), each proof and each suite feed the
//! registry as they end, and a test the registry would have skipped that goes red (`audit`, a
//! suite at night) makes it widen by itself and say so (`registry.missed`, `avp stats`).
//!
//! A test's key: the step's command, the image, the setup and every lockfile and `patches/` of the
//! tree, what the runner read outside any test (its config), then each file the test read (its
//! blob, or its absence), each folder it listed (the names in it: a file added there changes the
//! key), each path it looked for (there or not), and every file under the folders it read whole
//! (where it ran a program that is not traced, unless it said what it reads).

use crate::check::{CheckConfig, RegistryMode};
use crate::engine::Engine;
use crate::model::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Mutex;

/// The Node adapter, written beside the folders runners write in: NODE_OPTIONS="--require $AVP_READS_NODE".
pub const NODE_ADAPTER: &str = include_str!("registry_node.cjs");
/// After a miss, a test runs on every change until it is green on this many changed keys.
pub const WIDEN: u32 = 10;
/// The misses `avp stats` lists, the newest.
const MISSES_KEPT: usize = 50;

/// What one test read in one run.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Reads {
    pub files: BTreeSet<String>,
    /// Folders listed: the names in them are part of the key.
    pub dirs: BTreeSet<String>,
    /// Paths looked for (stat, access): whether they are there is part of the key.
    pub stats: BTreeSet<String>,
    /// Folders read whole: where a test ran a program that is not traced, or what it said it reads.
    pub under: BTreeSet<String>,
    /// The programs it ran that say nothing of what they read.
    pub spawned: BTreeSet<String>,
}

/// One test of a step's run: what it read and how it ended, when the runner said.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TestRun {
    pub reads: Reads,
    pub passed: Option<bool>,
    pub seconds: Option<f64>,
}

/// What a step's runner wrote into AVP_READS: each test's run, and what the runner read outside
/// any test (its config, the folders it searched for tests).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StepReads {
    pub tests: BTreeMap<String, TestRun>,
    pub runner: Reads,
}

/// One JSON object of AVP_READS (docs/GUIDE.md): several may name a test, and add up.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Line {
    test: Option<String>,
    files: Vec<String>,
    dirs: Vec<String>,
    stats: Vec<String>,
    spawned: Vec<Spawned>,
    inputs: Vec<String>,
    passed: Option<bool>,
    seconds: Option<f64>,
}

#[derive(Deserialize)]
struct Spawned {
    program: String,
    /// Where it ran, in the step's folder; None: outside it, where it reads nothing of the tree.
    cwd: Option<String>,
}

/// `p` as a path of the tree: relative to `root`, `.` for the root itself. None: outside it.
pub(crate) fn inside(root: &str, p: &str) -> Option<String> {
    let p = p.strip_prefix("file://").unwrap_or(p);
    let rel = if p.starts_with('/') {
        match p.strip_prefix(root)? {
            "" => "",
            rest => rest.strip_prefix('/')?,
        }
    } else {
        p
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(if parts.is_empty() { ".".into() } else { parts.join("/") })
}

/// What the runner of a step wrote in `dir`, its paths taken relative to `root` (the step's folder).
/// None: it wrote nothing, it does not report.
pub fn collect(dir: &Path, root: &Path) -> Option<StepReads> {
    let roots: Vec<String> = [Some(root.to_path_buf()), fs::canonicalize(root).ok()].into_iter().flatten().map(|r| r.to_string_lossy().trim_end_matches('/').to_string()).collect();
    let rel = |p: &str| roots.iter().find_map(|r| inside(r, p));
    let mut out = StepReads::default();
    let mut any = false;
    let mut inputs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut spawned: BTreeMap<String, Vec<Spawned>> = BTreeMap::new();
    for file in fs::read_dir(dir).ok()?.flatten() {
        let Ok(text) = fs::read_to_string(file.path()) else { continue };
        // One object per file, or one per line.
        let lines: Vec<Line> = match serde_json::from_str::<Line>(&text) {
            Ok(one) => vec![one],
            Err(_) => text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect(),
        };
        for l in lines {
            any = true;
            let Some(test) = l.test.as_deref().filter(|t| !t.is_empty()).map(|t| rel(t).unwrap_or_else(|| t.to_string())) else {
                out.runner.files.extend(l.files.iter().filter_map(|p| rel(p)));
                out.runner.dirs.extend(l.dirs.iter().filter_map(|p| rel(p)));
                continue;
            };
            let run = out.tests.entry(test.clone()).or_default();
            run.reads.files.extend(l.files.iter().filter_map(|p| rel(p)));
            run.reads.dirs.extend(l.dirs.iter().filter_map(|p| rel(p)));
            run.reads.stats.extend(l.stats.iter().filter_map(|p| rel(p)));
            // Red once in the run is red.
            run.passed = match (run.passed, l.passed) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (a, b) => b.or(a),
            };
            if let Some(s) = l.seconds {
                run.seconds = Some(run.seconds.unwrap_or(0.0) + s);
            }
            inputs.entry(test.clone()).or_default().extend(l.inputs.iter().filter_map(|p| rel(p).map(|r| if p.ends_with('/') { format!("{r}/") } else { r })));
            spawned.entry(test).or_default().extend(l.spawned);
        }
    }
    // A program that is not traced reads, for all AVP knows, everything under the folder it ran
    // in; what the test says it reads (`inputs`) takes the place of that.
    for (test, run) in out.tests.iter_mut() {
        let said = inputs.remove(test).unwrap_or_default();
        let ran = spawned.remove(test).unwrap_or_default();
        run.reads.spawned.extend(ran.iter().map(|s| s.program.clone()));
        if said.is_empty() {
            run.reads.under.extend(ran.iter().filter_map(|s| s.cwd.as_deref().and_then(|c| rel(c))));
        }
        for p in said {
            match p.strip_suffix('/') {
                Some(folder) => run.reads.under.insert(folder.to_string()),
                None => run.reads.files.insert(p),
            };
        }
    }
    out.tests.retain(|t, _| !t.is_empty());
    any.then_some(out)
}

// ---- keys ----

/// The names directly in `dir` of the tree: its files and its folders.
fn names_in<'a>(tree: &'a Tree, dir: &str) -> BTreeSet<&'a str> {
    let prefix = if dir == "." { String::new() } else { format!("{dir}/") };
    tree.range(prefix.clone()..).take_while(|(p, _)| p.starts_with(&prefix)).map(|(p, _)| p[prefix.len()..].split('/').next().unwrap_or("")).collect()
}

/// Whether the tree holds `path`, as a file or a folder.
fn holds(tree: &Tree, path: &str) -> bool {
    path == "." || tree.contains_key(path) || tree.range(format!("{path}/")..).next().is_some_and(|(p, _)| p.starts_with(&format!("{path}/")))
}

fn under<'a>(tree: &'a Tree, dir: &str) -> impl Iterator<Item = (&'a String, &'a Entry)> {
    let prefix = if dir == "." { String::new() } else { format!("{dir}/") };
    tree.range(prefix.clone()..).take_while(move |(p, _)| p.starts_with(&prefix))
}

/// The lockfiles of a tree, whatever the language: another one is another install.
fn lockfile(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(name, "pnpm-lock.yaml" | "package-lock.json" | "npm-shrinkwrap.json" | "yarn.lock" | "bun.lock" | "bun.lockb" | "Cargo.lock" | "poetry.lock" | "uv.lock" | "Pipfile.lock" | "go.sum" | "Gemfile.lock" | "composer.lock" | "pnpm-workspace.yaml" | ".npmrc") || path.starts_with("patches/")
}

/// What every test of a step hangs on beside its own reads: the command (as avp.toml writes it),
/// the image and the setup, the lockfiles and patches, what the runner read outside any test.
pub fn scope_print(cfg: &CheckConfig, template: &str, runner: &BTreeSet<String>, tree: &Tree) -> String {
    let mut h = blake3::Hasher::new();
    h.update(format!("registry 1\0{template}\0{:?}\0{:?}\0{:?}\0", cfg.image, cfg.setup, cfg.setup_links).as_bytes());
    for (path, e) in tree.iter().filter(|(p, _)| lockfile(p) || cfg.setup_keys.contains(p)) {
        h.update(format!("{path}\0{}\0", e.blob).as_bytes());
    }
    for path in runner {
        h.update(format!("r\0{path}\0{}\0", tree.get(path).map_or("-", |e| e.blob.as_str())).as_bytes());
    }
    h.finalize().to_hex().to_string()
}

/// A test's key on `tree`: the scope's print, then what it read as the tree holds it.
pub fn key(scope: &str, reads: &Reads, tree: &Tree) -> String {
    let mut h = blake3::Hasher::new();
    h.update(scope.as_bytes());
    for f in &reads.files {
        h.update(format!("\0f\0{f}\0{}", tree.get(f).map_or("-", |e| e.blob.as_str())).as_bytes());
    }
    for d in &reads.dirs {
        h.update(format!("\0d\0{d}\0").as_bytes());
        for n in names_in(tree, d) {
            h.update(format!("{n}/").as_bytes());
        }
    }
    for s in &reads.stats {
        h.update(format!("\0s\0{s}\0{}", holds(tree, s)).as_bytes());
    }
    for u in &reads.under {
        h.update(format!("\0u\0{u}\0").as_bytes());
        for (p, e) in under(tree, u) {
            h.update(format!("{p}\0{}\0", e.blob).as_bytes());
        }
    }
    h.finalize().to_hex().to_string()
}

/// The paths of `reads` whose part of the key differs between two trees: why a test is stale.
pub fn changed(reads: &Reads, before: &Tree, now: &Tree) -> Vec<String> {
    let mut out = Vec::new();
    out.extend(reads.files.iter().filter(|f| before.get(*f) != now.get(*f)).cloned());
    out.extend(reads.dirs.iter().filter(|d| names_in(before, d) != names_in(now, d)).map(|d| format!("{d}/ (listed)")));
    out.extend(reads.stats.iter().filter(|s| holds(before, s) != holds(now, s)).cloned());
    for u in &reads.under {
        let (a, b): (Vec<_>, Vec<_>) = (under(before, u).collect(), under(now, u).collect());
        if a != b {
            out.push(format!("{u}/ (read whole)"));
        }
    }
    out
}

// ---- the registry ----

/// A repo's registry, kept by the server in `<data>/registry/<repo>.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Registry {
    /// By scope: a step's name, or a shard's of the whole suite.
    pub scopes: BTreeMap<String, Scope>,
    /// What the audits and the runs counted, by UTC day (days since 1970).
    pub days: BTreeMap<i64, Day>,
    /// The latest misses, newest last.
    pub misses: Vec<Miss>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Scope {
    /// Files the runner read outside any test and no test read (its config): in every key.
    pub runner: BTreeSet<String>,
    /// Folders the runner listed outside any test: a new test file under one belongs to it.
    pub runner_dirs: BTreeSet<String>,
    pub tests: BTreeMap<String, Test>,
    /// When a run of every test was last seen (in `audit`, or a whole run in `on`), and the command
    /// it ran: until one is, under the command the step has now, its tests are not all known.
    pub whole_at: Option<i64>,
    pub whole_template: String,
    /// The command of its last run, whole or not: what another step's plan keys its verdicts with.
    pub template: String,
    /// Test files `{stale_tests}` named that the runner did not run (another runner's).
    pub not_mine: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Test {
    /// What it read in its last run.
    pub reads: Reads,
    /// Its last run was green: the key it had, the tree and when.
    pub green: Option<Green>,
    /// Runs left that it runs whatever its key, after a miss.
    pub widen: u32,
    pub runs: u64,
    /// Its last run's seconds (the step's spread over its tests when the runner says nothing).
    pub seconds: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Green {
    pub key: String,
    pub tree: String,
    pub at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Day {
    /// Test runs of a step in `audit` (or of a whole run of one in `on`), those the registry would
    /// have skipped, their seconds and all the seconds.
    pub audited: u64,
    pub would_skip: u64,
    pub would_skip_s: f64,
    pub audited_s: f64,
    /// Tests a step in `on` did not run, and their seconds when they last ran.
    pub skipped: u64,
    pub skipped_s: f64,
    /// Test runs of a step in `on`.
    pub ran: u64,
    pub misses: u64,
}

/// A test the registry would have skipped that went red.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Miss {
    pub at: i64,
    pub scope: String,
    pub test: String,
    /// The proof's task, or the position of the suite.
    pub task: Option<String>,
    pub position: Option<i64>,
}

static REGISTRIES: Mutex<BTreeMap<String, Registry>> = Mutex::new(BTreeMap::new());

fn file_of(data: &Path, repo: &str) -> std::path::PathBuf {
    data.join("registry").join(format!("{repo}.json"))
}

/// `f` of the repo's registry, read from disk the first time; `save`: written back after.
fn with<T>(data: &Path, repo: &str, save: bool, f: impl FnOnce(&mut Registry) -> T) -> T {
    let mut all = REGISTRIES.lock().unwrap_or_else(|p| p.into_inner());
    let id = format!("{}\0{repo}", data.display());
    let r = all.entry(id).or_insert_with(|| fs::read(file_of(data, repo)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default());
    let out = f(r);
    if save {
        let path = file_of(data, repo);
        let tmp = path.with_extension(format!("{}.tmp", ulid::Ulid::new()));
        let written = fs::create_dir_all(path.parent().unwrap()).and_then(|_| fs::write(&tmp, serde_json::to_vec(r).unwrap_or_default())).and_then(|_| fs::rename(&tmp, &path));
        if let Err(e) = written {
            eprintln!("the registry of {repo} not saved: {e}");
        }
    }
    out
}

fn today(at: i64) -> i64 {
    at.div_euclid(86_400_000)
}

/// How a run takes a step whose tests the registry keys.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub scope: String,
    pub mode: RegistryMode,
    /// The scope's print on the tree, as `scope_print`.
    pub print: String,
    /// The tests whose key changed on this tree, that have no green verdict, that a miss widened,
    /// and the new test files. None: the registry does not know the step's tests yet (no whole
    /// run seen), and every test runs.
    pub stale: Option<BTreeSet<String>>,
    /// The known tests of the tree it would not run, and their seconds.
    pub fresh: usize,
    pub fresh_s: f64,
    /// A run of every test whatever the mode (a suite a person or a schedule started): it audits.
    pub whole: bool,
}

impl Plan {
    /// What `{stale_tests}` is in the command: the stale tests in `on` and `impact`, nothing (every
    /// test) else.
    pub fn stale_tests(&self) -> Option<Vec<String>> {
        match (&self.stale, self.mode, self.whole) {
            (Some(s), RegistryMode::On | RegistryMode::Impact, false) => Some(s.iter().cloned().collect()),
            _ => None,
        }
    }

    /// In `on`, nothing is stale: the step need not run. A step in `impact` runs its own tests anyway.
    pub fn nothing_to_run(&self) -> bool {
        self.mode == RegistryMode::On && self.stale_tests().is_some_and(|s| s.is_empty())
    }

    /// What the run's output says first.
    pub fn note(&self) -> Option<String> {
        match (self.mode, &self.stale, self.whole) {
            (RegistryMode::Off, _, _) => None,
            (RegistryMode::Impact, Some(s), _) => Some(format!("registry: {} tests the change reaches by what they read (or with no green verdict) run beside the step's own, of {} it knows\n", s.len(), s.len() + self.fresh)),
            (_, None, _) => Some("registry: no run of every test of this step seen yet: they all run, and the registry learns what each reads\n".into()),
            (RegistryMode::On, Some(s), false) if s.is_empty() => Some(format!("registry: every test of this step ({}) has a green verdict on what it reads here: none ran\n", self.fresh)),
            (RegistryMode::On, Some(s), false) => Some(format!("registry: {} stale tests ran, {} with a green verdict on what they read did not\n", s.len(), self.fresh)),
            (_, Some(s), _) => Some(format!("registry (audit): every test runs; `on` would have run {} and skipped {}\n", s.len(), self.fresh)),
        }
    }
}

/// The registry's plan for the step `scope` (its command `template`) on `tree`.
pub fn plan(e: &Engine, repo: &str, cfg: &CheckConfig, scope: &str, template: &str, mode: RegistryMode, whole: bool, tree: &Tree) -> Plan {
    with(&e.data, repo, false, |r| {
        let empty = Scope::default();
        let s = r.scopes.get(scope).unwrap_or(&empty);
        let print = scope_print(cfg, template, &s.runner, tree);
        let mut plan = Plan { scope: scope.to_string(), mode, print, whole, ..Default::default() };
        if mode == RegistryMode::Off || (mode != RegistryMode::Impact && (s.whole_at.is_none() || s.whole_template != template)) {
            return plan;
        }
        // A verdict is a verdict: a test green on this very content under another step or shard
        // (each keyed under its own command) is green here too. The proof's verdicts spare the full
        // suite after the landing, and the suite's spare the next proof the tests another task's
        // landing made stale. Measured on Murmell (03/12/2026): kept apart, the suite after each
        // batch ran again what the batch's proofs had just run green on the same tree.
        // A step that only feeds the registry (no `registry`) lends its verdicts too: the proof's
        // tests need not have run whole for the suite to borrow them.
        let others: Vec<(String, &Scope)> = r.scopes.iter().filter(|(name, o)| name.as_str() != scope && !o.template.is_empty()).map(|(_, o)| (scope_print(cfg, &o.template, &o.runner, tree), o)).collect();
        let green_elsewhere = |test: &str| others.iter().any(|(print, o)| o.tests.get(test).is_some_and(|ot| ot.widen == 0 && ot.green.as_ref().is_some_and(|g| g.key == key(print, &ot.reads, tree))));
        let mut stale = BTreeSet::new();
        // `impact`: the tests green somewhere, under whichever step or shard ran them, whose inputs
        // differ here from every content they were green on: the change reaches them. One with no
        // green verdict (red at the head, never run) is the full suite's: in every proof, a test
        // red on the line would hold every task. A test file nobody ran yet is left to the step's
        // own way of finding its tests (a new one is among the task's files).
        if mode == RegistryMode::Impact {
            let mut greens: BTreeMap<&String, (bool, f64)> = BTreeMap::new();
            let scopes = std::iter::once((plan.print.clone(), s)).chain(others.iter().map(|(p, o)| (p.clone(), *o)));
            for (print, o) in scopes {
                for (test, t) in o.tests.iter().filter(|(test, _)| tree.contains_key(*test)) {
                    if let Some(g) = &t.green {
                        let here = greens.entry(test).or_insert((false, t.seconds));
                        here.0 |= g.key == key(&print, &t.reads, tree);
                    }
                }
            }
            for (test, (same, seconds)) in greens {
                if same {
                    plan.fresh += 1;
                    plan.fresh_s += seconds;
                } else {
                    stale.insert(test.clone());
                }
            }
            plan.stale = Some(stale);
            return plan;
        }
        for (test, t) in s.tests.iter().filter(|(test, _)| tree.contains_key(*test)) {
            let fresh = t.widen == 0 && (t.green.as_ref().is_some_and(|g| g.key == key(&plan.print, &t.reads, tree)) || green_elsewhere(test));
            if fresh {
                plan.fresh += 1;
                plan.fresh_s += t.seconds;
            } else {
                stale.insert(test.clone());
            }
        }
        // A test file no step knows yet, where this step's runner looks for its tests (or in the
        // package of its tests, for a runner that says nothing of where it looks).
        let known: BTreeSet<&String> = r.scopes.values().flat_map(|s| s.tests.keys()).collect();
        let tests: Vec<String> = s.tests.keys().cloned().collect();
        let code = |p: &str| [".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts", ".py", ".rs", ".go", ".rb"].iter().any(|x| p.ends_with(x));
        // A step whose tests are cargo's test binaries gains a new target (a crate, a file of
        // tests/), not a module its tests share (tests/common/mod.rs), which is no binary of its own.
        let cargo = !s.tests.is_empty() && s.tests.keys().all(|t| crate::registry_cargo::is_target(t));
        let new_test = |p: &str| if cargo { crate::registry_cargo::is_target(p) } else { crate::check::is_test_file(p) && code(p) };
        for (path, _) in tree.iter().filter(|(p, _)| new_test(p) && !known.contains(p) && !s.not_mine.contains(*p)) {
            let looked = match s.runner_dirs.is_empty() {
                true => crate::check::same_package(path, &tests),
                false => ancestors(path).any(|d| s.runner_dirs.contains(d)),
            };
            if looked {
                stale.insert(path.clone());
            }
        }
        plan.stale = Some(stale);
        plan
    })
}

/// The folders above `path`, the nearest first, `.` last.
fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(i, _)| &path[..i]).collect::<Vec<_>>().into_iter().rev().chain(std::iter::once("."))
}

/// The plan of each step of avp.toml on `tree`, by name.
pub fn step_plans(e: &Engine, repo: &str, cfg: &CheckConfig, tree: &Tree) -> BTreeMap<String, Plan> {
    cfg.steps.iter().map(|s| (s.name.clone(), plan(e, repo, cfg, &s.name, &s.run, s.registry, false, tree))).collect()
}

/// The registry takes a step that ran (its runner's reads, out of the kept store), under `plan`.
#[allow(clippy::too_many_arguments)]
pub fn observe_step(e: &Engine, repo: &str, cfg: &CheckConfig, template: &str, plan: &Plan, tree: &Tree, tree_hash: &str, step: &Step, at: At) {
    if step.exit == crate::check::CANCELLED {
        return;
    }
    if let Some(reads) = crate::check::Kept::new(&e.data).take_reads(&crate::check::kept_key(step)) {
        observe(e, repo, cfg, template, plan, tree, tree_hash, step, &reads, at);
    }
}

/// Where a run happened, for the events it causes.
#[derive(Clone, Copy, Debug, Default)]
pub struct At<'a> {
    pub task: Option<&'a str>,
    pub position: Option<i64>,
}

/// What a run in `on` leaves out, counted once per plan (a step cut in shares runs several jobs).
pub fn skipped(e: &Engine, repo: &str, plan: &Plan) {
    if plan.mode != RegistryMode::On || plan.stale_tests().is_none() || plan.fresh == 0 {
        return;
    }
    with(&e.data, repo, true, |r| {
        let d = r.days.entry(today(now_ms())).or_default();
        d.skipped += plan.fresh as u64;
        d.skipped_s += plan.fresh_s;
    })
}

/// The run of a step is over: what its runner reported goes into the registry, keyed on `tree`. A
/// test the plan would have skipped (`audit`, a whole run) that went red is a miss: it is told, and
/// the test runs from now on until it is green on `WIDEN` changed keys.
#[allow(clippy::too_many_arguments)]
pub fn observe(e: &Engine, repo: &str, cfg: &CheckConfig, template: &str, plan: &Plan, tree: &Tree, tree_hash: &str, step: &Step, reads: &StepReads, at: At) {
    if reads.tests.is_empty() {
        return;
    }
    let now = now_ms();
    let printed = crate::testcost::files_in(&step.output);
    let red_named: BTreeSet<String> = if step.exit != 0 { crate::check::failed_files(&step.output, tree).into_iter().collect() } else { BTreeSet::new() };
    // A test file printed more than once: a runner that runs its reds again (alone, at real time)
    // after a first pass that does not decide, as Murmell's tests without isolation (03/12/2026:
    // 15 files red only there never had a green verdict, and a whole run told 17 misses that were
    // none). A step that ends green settled them: the last line is the test's verdict. One that
    // ends red keeps red once as red.
    let named = |test: &str| {
        let lines: Vec<&(String, f64, bool)> = printed.iter().filter(|(p, _, _)| test == p || test.ends_with(&format!("/{p}"))).collect();
        match step.exit {
            0 => lines.last().copied(),
            _ => lines.iter().find(|l| !l.2).or(lines.first()).copied(),
        }
    };
    let spread = step.seconds / reads.tests.len() as f64;
    let ran_whole = plan.stale_tests().is_none();
    let missed = with(&e.data, repo, true, |r| {
        let s = r.scopes.entry(plan.scope.clone()).or_default();
        // What the runner alone read: no test of the step read it.
        let by_tests: BTreeSet<&String> = s.tests.values().flat_map(|t| &t.reads.files).chain(reads.tests.values().flat_map(|t| &t.reads.files)).collect();
        let runner: BTreeSet<String> = reads.runner.files.iter().filter(|f| !by_tests.contains(f)).cloned().collect();
        if !runner.is_empty() || ran_whole {
            s.runner = runner;
        }
        s.runner_dirs.extend(reads.runner.dirs.iter().cloned());
        let print = scope_print(cfg, template, &s.runner, tree);
        let mut missed = Vec::new();
        let (mut audited, mut would, mut would_s, mut all_s) = (0, 0, 0.0, 0.0);
        for (test, run) in &reads.tests {
            let line = named(test);
            let passed = run.passed.or(line.map(|l| l.2)).or(if red_named.contains(test) { Some(false) } else if step.exit == 0 { Some(true) } else { None });
            let seconds = run.seconds.or(line.map(|l| l.1).filter(|s| *s > 0.0)).unwrap_or(spread);
            let t = s.tests.entry(test.clone()).or_default();
            let k = key(&print, &run.reads, tree);
            if let Some(stale) = plan.stale.as_ref().filter(|_| plan.mode == RegistryMode::Audit || plan.whole) {
                audited += 1;
                all_s += seconds;
                if !stale.contains(test) {
                    would += 1;
                    would_s += seconds;
                    if passed == Some(false) {
                        missed.push(test.clone());
                        t.widen = WIDEN;
                    }
                }
            }
            match passed {
                Some(true) => {
                    // Green on another key than its last green: one of the runs a miss asks for.
                    if t.widen > 0 && t.green.as_ref().is_none_or(|g| g.key != k) && !missed.contains(test) {
                        t.widen -= 1;
                    }
                    t.green = Some(Green { key: k, tree: tree_hash.to_string(), at: now });
                }
                _ => t.green = None,
            }
            t.reads = run.reads.clone();
            t.runs += 1;
            t.seconds = seconds;
            s.not_mine.remove(test);
        }
        // Named by `{stale_tests}`, run green, and the runner never ran it: another runner's file
        // (a step cut in shares runs each test in one of them only).
        if let (Some(asked), 0, false) = (plan.stale_tests(), step.exit, template.contains("{shard}")) {
            for t in asked.iter().filter(|t| !reads.tests.contains_key(*t) && !s.tests.contains_key(*t)) {
                s.not_mine.insert(t.clone());
            }
        }
        s.template = template.to_string();
        if ran_whole && step.exit == 0 && plan.mode != RegistryMode::Off {
            s.whole_at = Some(now);
            s.whole_template = template.to_string();
        }
        s.tests.retain(|t, _| tree.contains_key(t) || reads.tests.contains_key(t));
        let d = r.days.entry(today(now)).or_default();
        d.audited += audited;
        d.would_skip += would;
        d.would_skip_s += would_s;
        d.audited_s += all_s;
        d.misses += missed.len() as u64;
        if plan.mode == RegistryMode::On && !plan.whole {
            d.ran += reads.tests.len() as u64;
        }
        for test in &missed {
            r.misses.push(Miss { at: now, scope: plan.scope.clone(), test: test.clone(), task: at.task.map(String::from), position: at.position });
        }
        let over = r.misses.len().saturating_sub(MISSES_KEPT);
        r.misses.drain(..over);
        missed
    });
    for test in missed {
        let data = serde_json::json!({
            "scope": plan.scope, "test": test, "position": at.position, "widened": WIDEN,
            "note": format!("the registry would have skipped {test}, and it went red: it runs on every change from now on, until it is green on {WIDEN} changed inputs; `avp tests --reads {test}` says what it reads"),
        });
        if let Err(err) = e.db.lock().unwrap_or_else(|p| p.into_inner()).emit(repo, "registry.missed", at.task, Some(&test), data) {
            eprintln!("registry.missed of {repo}: {err:#}");
        }
    }
}

// ---- what it says ----

/// `avp stats`: what the registry covers and would save, and what it missed.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RegistryStats {
    /// Tests the registry knows, those with a green verdict, and the steps they belong to.
    pub tests: usize,
    pub green: usize,
    pub scopes: usize,
    /// In the window: test runs audited, those it would have skipped, the machine minutes they took.
    pub audited: u64,
    pub would_skip: u64,
    pub would_save_minutes: f64,
    pub audited_minutes: f64,
    /// Tests a step in `on` did not run, the minutes it saved, and the tests it ran.
    pub skipped: u64,
    pub saved_minutes: f64,
    pub ran: u64,
    /// Red tests it would have skipped, and the tests a miss makes run on every change.
    pub misses: u64,
    pub widened: usize,
    pub last_misses: Vec<Miss>,
}

pub fn stats(data: &Path, repo: &str, since: i64, until: i64) -> Option<RegistryStats> {
    let have = file_of(data, repo).exists() || REGISTRIES.lock().unwrap_or_else(|p| p.into_inner()).contains_key(&format!("{}\0{repo}", data.display()));
    if !have {
        return None;
    }
    Some(with(data, repo, false, |r| {
        let tests = || r.scopes.values().flat_map(|s| s.tests.values());
        let mut s = RegistryStats { tests: tests().count(), green: tests().filter(|t| t.green.is_some()).count(), scopes: r.scopes.len(), widened: tests().filter(|t| t.widen > 0).count(), ..Default::default() };
        let (mut would_s, mut all_s, mut saved_s) = (0.0, 0.0, 0.0);
        for (_, d) in r.days.range(today(since)..=today(until - 1)) {
            s.audited += d.audited;
            s.would_skip += d.would_skip;
            would_s += d.would_skip_s;
            all_s += d.audited_s;
            s.skipped += d.skipped;
            saved_s += d.skipped_s;
            s.ran += d.ran;
            s.misses += d.misses;
        }
        (s.would_save_minutes, s.audited_minutes, s.saved_minutes) = (crate::stats::tenth(would_s / 60.0), crate::stats::tenth(all_s / 60.0), crate::stats::tenth(saved_s / 60.0));
        s.last_misses = r.misses.iter().filter(|m| m.at >= since && m.at < until).rev().take(5).cloned().collect();
        s
    }))
}

/// `avp tests --reads <test>`: what a test reads, step by step, and whether it is stale on the head.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TestInputs {
    pub test: String,
    pub scopes: Vec<ScopeInputs>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ScopeInputs {
    pub scope: String,
    pub reads: Reads,
    /// RFC3339 of its last green run; None: its last run was not green.
    pub green_at: Option<String>,
    /// Whether the head of the line would run it, and the inputs that changed since its green.
    pub stale_on_head: bool,
    pub changed: Vec<String>,
    pub widen: u32,
    pub runs: u64,
    pub seconds: f64,
}

pub fn inputs_of(e: &Engine, repo: &str, test: &str, head: Option<&Tree>, cfg: &CheckConfig) -> TestInputs {
    let found = with(&e.data, repo, false, |r| r.scopes.iter().filter_map(|(name, s)| s.tests.get(test).map(|t| (name.clone(), s.runner.clone(), t.clone()))).collect::<Vec<_>>());
    let mut out = TestInputs { test: test.to_string(), scopes: vec![] };
    for (scope, runner, t) in found {
        let template = cfg.steps.iter().find(|s| s.name == scope).map(|s| s.run.clone()).or_else(|| cfg.shards().into_iter().find(|s| s.name == scope).map(|s| s.run)).unwrap_or_default();
        let (mut stale, mut changed) = (true, vec![]);
        if let (Some(tree), Some(g)) = (head, &t.green) {
            stale = t.widen > 0 || g.key != key(&scope_print(cfg, &template, &runner, tree), &t.reads, tree);
            if let Ok(before) = e.objects.get_tree(&g.tree) {
                changed = self::changed(&t.reads, &before, tree);
            }
        }
        out.scopes.push(ScopeInputs { scope, green_at: t.green.as_ref().map(|g| crate::stats::rfc3339(g.at)), stale_on_head: stale, changed, widen: t.widen, runs: t.runs, seconds: t.seconds, reads: t.reads });
    }
    out
}

pub fn inputs_text(t: &TestInputs) -> String {
    if t.scopes.is_empty() {
        return format!("{}: the registry has seen no run of it. A step reports what its tests read when its runner writes into $AVP_READS (Node: NODE_OPTIONS=\"--require $AVP_READS_NODE\"), see the guide", t.test);
    }
    let mut out = String::new();
    for s in &t.scopes {
        let r = &s.reads;
        out.push_str(&format!("{} in {}: {} files read, {} folders listed, {} paths looked for{}\n", t.test, s.scope, r.files.len(), r.dirs.len(), r.stats.len(), if r.under.is_empty() { String::new() } else { format!(", read whole: {}", r.under.iter().cloned().collect::<Vec<_>>().join(", ")) }));
        if !r.spawned.is_empty() {
            out.push_str(&format!("  ran {} (not traced: {})\n", r.spawned.iter().cloned().collect::<Vec<_>>().join(", "), if r.under.is_empty() { "it said what it reads" } else { "everything under where it ran counts" }));
        }
        let state = match (&s.green_at, s.stale_on_head) {
            (None, _) => "its last run was not green: it runs".to_string(),
            (Some(at), false) => format!("green {at}, and nothing it reads changed since: the head would not run it"),
            (Some(at), true) if s.widen > 0 => format!("green {at}; a miss makes it run on every change ({} green runs on changed inputs to go)", s.widen),
            (Some(at), true) => format!("green {at}; stale on the head: {}", if s.changed.is_empty() { "the step's command, setup, lockfiles or the runner's config changed".to_string() } else { s.changed.iter().take(10).cloned().collect::<Vec<_>>().join(", ") }),
        };
        out.push_str(&format!("  {state}\n"));
        for f in r.files.iter().take(40) {
            out.push_str(&format!("  {f}\n"));
        }
        if r.files.len() > 40 {
            out.push_str(&format!("  ... and {} more (--json lists them all)\n", r.files.len() - 40));
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> Tree {
        files.iter().map(|(p, b)| (p.to_string(), Entry { blob: b.to_string(), mode: 0o100644 })).collect()
    }

    #[test]
    fn a_verdict_counts_under_another_step_on_the_same_content() {
        let dir = std::env::temp_dir().join(format!("avp-registry-shared-{}", ulid::Ulid::new()));
        let e = Engine::open(&dir.join("data")).unwrap();
        let cfg = CheckConfig::default();
        let reads = Reads { files: ["t/a.test.js".into(), "src/a.txt".into()].into(), ..Default::default() };
        let green = |template: &str, t: &Tree| Test { reads: reads.clone(), green: Some(Green { key: key(&scope_print(&cfg, template, &BTreeSet::new(), t), &reads, t), tree: String::new(), at: 1 }), ..Default::default() };
        let scope = |template: &str, t: &Tree| Scope { tests: [("t/a.test.js".to_string(), green(template, t))].into(), whole_at: Some(1), whole_template: template.into(), template: template.into(), ..Default::default() };
        let landed = tree(&[("t/a.test.js", "ta"), ("src/a.txt", "2")]);
        with(&e.data, "r", false, |r| {
            // The suite last saw src/a.txt at 1; the task's proof, a step that only feeds the
            // registry (never run whole), ran the test on what landed.
            r.scopes.insert("proof".into(), Scope { whole_at: None, whole_template: String::new(), ..scope("run proof", &landed) });
            r.scopes.insert("suite".into(), scope("run suite", &tree(&[("t/a.test.js", "ta"), ("src/a.txt", "1")])));
        });
        let stale_on = |t: &Tree| plan(&e, "r", &cfg, "suite", "run suite", RegistryMode::On, false, t).stale.unwrap();
        assert!(stale_on(&landed).is_empty(), "green under the proof's step on this very content");
        assert_eq!(stale_on(&tree(&[("t/a.test.js", "ta"), ("src/a.txt", "3")])), ["t/a.test.js".to_string()].into(), "content neither step saw");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_test_its_runner_ran_again_takes_its_last_verdict_in_a_green_step() {
        let dir = std::env::temp_dir().join(format!("avp-registry-again-{}", ulid::Ulid::new()));
        let e = Engine::open(&dir.join("data")).unwrap();
        let cfg = CheckConfig::default();
        let t = tree(&[("t/a.test.js", "ta"), ("src/a.txt", "1")]);
        let reads = StepReads { tests: [("t/a.test.js".to_string(), TestRun { reads: Reads { files: ["t/a.test.js".into(), "src/a.txt".into()].into(), ..Default::default() }, ..Default::default() })].into(), ..Default::default() };
        // Red in a first pass without isolation, green again alone: what Murmell's runner prints.
        let output = " ❯ t/a.test.js (2 tests | 1 failed) 40ms\n FAIL  t/a.test.js > shares a timer\n== red the fast way, again isolated\n ✓ t/a.test.js (2 tests) 9ms\n";
        let run = |exit: i32| {
            // An audit: the plan would have skipped it, so a red would be a miss.
            let plan = Plan { scope: "s".into(), mode: RegistryMode::Audit, stale: Some(BTreeSet::new()), ..Default::default() };
            let step = Step { name: "s".into(), command: "run".into(), exit, seconds: 1.0, output: output.into() };
            observe(&e, "r", &cfg, "run", &plan, &t, "h", &step, &reads, At::default());
            with(&e.data, "r", false, |r| (r.scopes["s"].tests["t/a.test.js"].green.is_some(), r.misses.len()))
        };
        assert_eq!(run(0), (true, 0), "a green step settled it: green, and no miss");
        assert_eq!(run(1), (false, 1), "a red step keeps red once as red");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn impact_names_every_known_test_the_change_reaches_and_the_step_still_runs() {
        let dir = std::env::temp_dir().join(format!("avp-registry-impact-{}", ulid::Ulid::new()));
        let e = Engine::open(&dir.join("data")).unwrap();
        let cfg = CheckConfig::default();
        let head = tree(&[("t/a.test.js", "ta"), ("t/b.test.js", "tb"), ("t/red.test.js", "tr"), ("t/new.test.js", "tn"), ("src/a.ts", "1"), ("src/b.ts", "1")]);
        // a reads src/a.ts as text (no import leads to it), b reads src/b.ts: both green in the suite.
        let test = |src: &str, t: &Tree| {
            let reads = Reads { files: [src.to_string()].into(), ..Default::default() };
            Test { green: Some(Green { key: key(&scope_print(&cfg, "suite", &BTreeSet::new(), t), &reads, t), tree: String::new(), at: 1 }), reads, ..Default::default() }
        };
        with(&e.data, "r", false, |r| {
            let red = Test { reads: Reads { files: ["src/a.ts".into()].into(), ..Default::default() }, ..Default::default() };
            let tests = [("t/a.test.js".to_string(), test("src/a.ts", &head)), ("t/b.test.js".to_string(), test("src/b.ts", &head)), ("t/red.test.js".to_string(), red)].into();
            r.scopes.insert("engine (1)".into(), Scope { tests, whole_at: Some(1), whole_template: "suite".into(), template: "suite".into(), ..Default::default() });
        });
        let mut task = head.clone();
        task.insert("src/a.ts".into(), Entry { blob: "2".into(), mode: 0o100644 });
        // The proof's step never ran every test of its own: `on` knows nothing, `impact` borrows.
        let impact = |t: &Tree| plan(&e, "r", &cfg, "related", "related {stale_tests}", RegistryMode::Impact, false, t);
        assert_eq!(plan(&e, "r", &cfg, "related", "related {stale_tests}", RegistryMode::On, false, &task).stale, None);
        assert_eq!(impact(&task).stale_tests(), Some(vec!["t/a.test.js".to_string()]), "the one green before that reads what the task changed; not the one red at the head, nor the new file nobody ran");
        let none = impact(&head);
        assert_eq!(none.stale_tests(), Some(vec![]));
        assert!(!none.nothing_to_run(), "the step runs its own tests anyway");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_key_moves_with_what_the_test_read_and_nothing_else() {
        let t = tree(&[("src/a.ts", "1"), ("src/b.ts", "2"), ("fixtures/x.txt", "3"), ("docs/c.md", "4")]);
        let reads = Reads { files: ["src/a.ts".into()].into(), dirs: ["fixtures".into()].into(), stats: ["src/a.tsx".into()].into(), ..Default::default() };
        let k = key("s", &reads, &t);
        let with = |p: &str, b: &str| {
            let mut t = t.clone();
            t.insert(p.into(), Entry { blob: b.into(), mode: 0o100644 });
            key("s", &reads, &t)
        };
        assert_eq!(with("src/b.ts", "9"), k, "a file it did not read");
        assert_eq!(with("docs/d.md", "9"), k, "a file in a folder it did not list");
        assert_ne!(with("src/a.ts", "9"), k, "a file it read");
        assert_ne!(with("fixtures/y.txt", "9"), k, "a file added to a folder it listed");
        assert_ne!(with("src/a.tsx", "9"), k, "a path it looked for, now there");
        assert_ne!(key("other command", &reads, &t), k);
        let whole = Reads { under: ["docs".into()].into(), ..Default::default() };
        assert_ne!(key("s", &whole, &t), key("s", &whole, &tree(&[("docs/c.md", "5")])), "a folder read whole");
    }

    #[test]
    fn reads_are_lines_per_test_paths_in_the_folder_and_untraced_programs_read_their_folder() {
        let dir = std::env::temp_dir().join(format!("avp-reads-{}", ulid::Ulid::new()));
        fs::create_dir_all(&dir).unwrap();
        let root = Path::new("/work/slot-0");
        fs::write(dir.join("1-0.jsonl"), [
            r#"{"test":"src/a.test.ts","files":["/work/slot-0/src/a.ts","/usr/lib/node.so"]}"#,
            r#"{"test":"src/a.test.ts","dirs":["src/fixtures"],"spawned":[{"program":"helm","cwd":"deploy"}]}"#,
            r#"{"test":"/work/slot-0/src/b.test.ts","spawned":[{"program":"git","cwd":null}],"inputs":["deploy/chart/"],"passed":false}"#,
            r#"{"test":null,"files":["vitest.config.ts"],"dirs":["src"]}"#,
        ].join("\n")).unwrap();
        fs::write(dir.join("other.json"), r#"{"test": "src/c.test.ts", "files": ["./src/../src/c.ts"], "passed": true, "seconds": 1.5}"#).unwrap();
        let r = collect(&dir, root).unwrap();
        let a = &r.tests["src/a.test.ts"];
        assert_eq!(a.reads.files, ["src/a.ts".to_string()].into());
        assert_eq!(a.reads.under, ["deploy".to_string()].into(), "helm ran in deploy/: all of it counts");
        let b = &r.tests["src/b.test.ts"];
        assert_eq!((b.reads.under.clone(), b.passed), (["deploy/chart".to_string()].into(), Some(false)), "what it said it reads, not its folder");
        assert_eq!((r.tests["src/c.test.ts"].reads.files.clone(), r.tests["src/c.test.ts"].seconds), (["src/c.ts".to_string()].into(), Some(1.5)));
        assert_eq!((r.runner.files.clone(), r.runner.dirs.clone()), (["vitest.config.ts".to_string()].into(), ["src".to_string()].into()));
        fs::remove_dir_all(&dir).unwrap();
        assert!(collect(&dir, root).is_none(), "no folder: the runner does not report");
    }

    /// The Node adapter under `node --test`, which starts one process per test file: what the file
    /// read, listed and ran is its own. A machine without Node skips it.
    #[test]
    fn a_file_that_imports_a_module_an_earlier_file_ran_reads_all_it_pulled_in() {
        if std::process::Command::new("node").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("avp-node-noisolate-{}", ulid::Ulid::new()));
        let (reads, adapter, tree) = (root.join("reads"), root.join("node.cjs"), root.join("tree"));
        fs::create_dir_all(tree.join("src")).unwrap();
        fs::create_dir_all(&reads).unwrap();
        fs::write(&adapter, NODE_ADAPTER).unwrap();
        fs::write(tree.join("src/side.txt"), "x").unwrap();
        // A Vitest worker that keeps its modules between files (isolate: false): t/a.test.js runs
        // src/m.js, which reads src/side.txt as it runs and imports src/n.js; t/b.test.js then
        // imports src/m.js, already run, and runs nothing again.
        fs::write(tree.join("run.js"), r#"
const root = process.cwd();
const map = new Map();
const w = { filepath: root + '/t/a.test.js', evaluatedModules: { idToModuleMap: map } };
Object.defineProperty(globalThis, '__vitest_worker__', { value: w, configurable: true, writable: true });
const mod = (id) => ({ id, file: root + '/src/' + id, importers: new Set(), imports: new Set() });
const m = mod('m.js'), n = mod('n.js');
map.set('m.js', m);
map.set('n.js', n);
let done;
m.promise = new Promise((r) => (done = r));
require('fs').readFileSync(root + '/src/side.txt');
m.imports.add('n.js');
n.promise = Promise.resolve();
done();
setTimeout(() => {
  w.filepath = root + '/t/b.test.js';
  m.importers.add(w.filepath);
}, 10);
"#).unwrap();
        let out = std::process::Command::new("node")
            .arg("run.js")
            .current_dir(&tree)
            .env("AVP_READS", &reads)
            .env("AVP_READS_ROOT", &tree)
            .env("NODE_OPTIONS", format!("--require {}", adapter.display()))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let r = collect(&reads, &tree).unwrap();
        let b = &r.tests["t/b.test.js"].reads;
        for f in ["src/m.js", "src/n.js", "src/side.txt"] {
            assert!(b.files.contains(f), "{f} in {b:?}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_node_adapter_says_what_each_test_file_read() {
        if std::process::Command::new("node").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("avp-node-reads-{}", ulid::Ulid::new()));
        let (reads, adapter) = (root.join("reads"), root.join("node.cjs"));
        let tree = root.join("tree");
        fs::create_dir_all(tree.join("t")).unwrap();
        fs::create_dir_all(tree.join("src")).unwrap();
        fs::create_dir_all(&reads).unwrap();
        fs::write(&adapter, NODE_ADAPTER).unwrap();
        fs::write(tree.join("src/a.txt"), "a").unwrap();
        fs::write(tree.join("t/a.test.js"), "const fs = require('fs'); fs.readFileSync('src/a.txt'); fs.readdirSync('src'); require('child_process').execFileSync('true', { cwd: 'src' });\n").unwrap();
        fs::write(tree.join("t/b.test.js"), "require('fs').existsSync('src/b.txt');\n").unwrap();
        let out = std::process::Command::new("node")
            .args(["--test", "t/a.test.js", "t/b.test.js"])
            .current_dir(&tree)
            .env("AVP_READS", &reads)
            .env("AVP_READS_ROOT", &tree)
            .env("NODE_OPTIONS", format!("--require {}", adapter.display()))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        let r = collect(&reads, &tree).unwrap();
        let a = &r.tests["t/a.test.js"].reads;
        assert!(a.files.contains("src/a.txt") && a.dirs.contains("src") && a.under.contains("src") && a.spawned.contains("true"), "{a:?}");
        let b = &r.tests["t/b.test.js"].reads;
        assert!(b.stats.contains("src/b.txt") && !b.files.contains("src/a.txt"), "{b:?}");
        fs::remove_dir_all(&root).unwrap();
    }
}
