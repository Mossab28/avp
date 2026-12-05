//! The verdict registry: a step whose runner says what each test read (`$AVP_READS`) runs, in
//! `on`, only the tests whose inputs changed, none when nothing they read did, and a new test file;
//! in `audit` it runs them all, and a red one the registry would have skipped is told and widened.

use avp::engine::{Engine, LandOutcome};
use avp::model::*;
use std::path::Path;

/// A runner as the docs describe one: each test file lists the files it reads, and fails when one of
/// them, or `src/hidden.txt` (which it reads without saying), holds "red". It writes a JSON line
/// per test into $AVP_READS, and logs the tests it ran into $LOG.
const RUNNER: &str = r#"set -u
if [ $# -eq 0 ]; then set -- t/*.test.js; echo '{"test":null,"dirs":["t"]}' >> "$AVP_READS/runner.jsonl"; fi
bad=0
for t in "$@"; do
  echo "$t" >> "$LOG"
  files=$(tr '\n' ' ' < "$t")
  ok=true
  for f in $files src/hidden.txt; do grep -q red "$f" 2>/dev/null && ok=false; done
  list=$(for f in $t $files; do printf '"%s",' "$f"; done)
  printf '{"test":"%s","files":[%s],"passed":%s}\n' "$t" "${list%,}" "$ok" >> "$AVP_READS/runner.jsonl"
  [ $ok = true ] || bad=1
done
exit $bad
"#;

struct Repo {
    e: Engine,
    id: String,
    log: std::path::PathBuf,
    dir: std::path::PathBuf,
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn repo(mode: &str) -> Repo {
    avp::check::set_check_slots(16);
    let dir = std::env::temp_dir().join(format!("avp-registry-{}", ulid::Ulid::new()));
    let e = Engine::open(&dir.join("data")).unwrap();
    let log = dir.join("ran");
    let toml = format!("[check]\nauto_skip = false\n[[check.steps]]\nname = \"tests\"\nregistry = \"{mode}\"\nrun = \"LOG='{}' sh run.sh {{stale_tests}}\"\n", log.display());
    let id = e.create_repo("app", LeasePolicy::Advisory).unwrap().id;
    let files = [("avp.toml", toml.as_str()), ("run.sh", RUNNER), ("t/a.test.js", "src/a.txt\n"), ("t/b.test.js", "src/b.txt\n"), ("src/a.txt", "a\n"), ("src/b.txt", "b\n"), ("src/hidden.txt", "\n")];
    let entries = files.map(|(p, c)| ImportEntry { path: p.into(), blob: e.objects.put(c.as_bytes()).unwrap(), mode: 0o100644 });
    e.import(&id, &entries, "imported").unwrap();
    Repo { e, id, log, dir }
}

impl Repo {
    /// Lands a task that writes `path`: the tests its proof ran, and whether it landed.
    fn land(&self, path: &str, text: &str) -> (Vec<String>, bool) {
        let before = ran(&self.log).len();
        let t = self.e.open_task(&self.id, OpenTask { goal: format!("write {path}"), actor: Actor::default(), scope: vec![], transcript: None }).unwrap();
        self.e.write(&t.id, PutWrite { path: path.into(), kind: WriteKind::Put, blob: Some(self.e.objects.put(text.as_bytes()).unwrap()), mode: 0o100644 }).unwrap();
        let landed = matches!(self.e.land(&t.id).unwrap(), LandOutcome::Landed(_));
        (ran(&self.log)[before..].to_vec(), landed)
    }
}

fn ran(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log).unwrap_or_default().lines().map(String::from).collect()
}

#[test]
fn a_proof_runs_only_the_tests_whose_inputs_changed() {
    let r = repo("on");
    assert_eq!(r.land("src/a.txt", "a2\n"), (vec!["t/a.test.js".into(), "t/b.test.js".into()], true), "nothing known yet: every test runs");
    assert_eq!(r.land("src/b.txt", "b2\n"), (vec!["t/b.test.js".into()], true));
    assert_eq!(r.land("docs/x.md", "x\n"), (vec![], true), "nothing a test reads changed: none runs");
    let docs = r.e.db.lock().unwrap().head(&r.id).unwrap().unwrap().task.unwrap();
    let proof = r.e.db.lock().unwrap().last_proof(&docs).unwrap().unwrap();
    assert!(proof.steps[0].output.starts_with("registry: every test of this step has a green verdict"), "{:?}", proof.steps);
    assert_eq!(r.land("t/c.test.js", "src/a.txt\n"), (vec!["t/c.test.js".into()], true), "a new test file runs");
    let s = avp::registry::stats(&r.e.data, &r.id, 0, now_ms() + 1).unwrap();
    assert_eq!((s.tests, s.green, s.misses), (3, 3, 0));
    // Two tests in the first run, then one, none, one; skipped: one, two, two.
    assert_eq!((s.ran, s.skipped), (4, 5), "{s:?}");
}

/// Rust with no adapter: cargo's own output and dep-info key each test binary, and `{stale_cargo}`
/// hands the stale ones back to a real `cargo test`. `app` builds on `core` through a path dependency.
#[test]
fn a_cargo_proof_runs_only_the_test_binaries_a_change_reaches() {
    avp::check::set_check_slots(16);
    let dir = std::env::temp_dir().join(format!("avp-registry-cargo-{}", ulid::Ulid::new()));
    let e = Engine::open(&dir.join("data")).unwrap();
    let toml = "[check]\nauto_skip = false\nkeep = [\"target\"]\n[[check.steps]]\nname = \"cargo test\"\nregistry = \"on\"\nrun = \"CARGO_TARGET_DIR=target cargo test --offline {stale_cargo}\"\n";
    let files = [
        ("avp.toml", toml),
        ("Cargo.toml", "[workspace]\nmembers = [\"core\", \"app\"]\nresolver = \"2\"\n"),
        ("core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("core/src/lib.rs", "pub fn one() -> u32 { 1 }\n#[cfg(test)]\nmod t { #[test] fn one() { assert_eq!(super::one(), 1) } }\n"),
        ("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore = { path = \"../core\" }\n"),
        ("app/src/lib.rs", "pub fn two() -> u32 { core::one() + 1 }\n"),
        ("app/tests/api.rs", "#[test]\nfn two() { assert_eq!(app::two(), 2) }\n"),
    ];
    let id = e.create_repo("crates", LeasePolicy::Advisory).unwrap().id;
    let entries = files.map(|(p, c)| ImportEntry { path: p.into(), blob: e.objects.put(c.as_bytes()).unwrap(), mode: 0o100644 });
    e.import(&id, &entries, "imported").unwrap();
    let land = |path: &str, text: &str| {
        let t = e.open_task(&id, OpenTask { goal: format!("write {path}"), actor: Actor::default(), scope: vec![], transcript: None }).unwrap();
        e.write(&t.id, PutWrite { path: path.into(), kind: WriteKind::Put, blob: Some(e.objects.put(text.as_bytes()).unwrap()), mode: 0o100644 }).unwrap();
        assert!(matches!(e.land(&t.id).unwrap(), LandOutcome::Landed(_)), "{path} did not land");
        let proof = e.db.lock().unwrap().last_proof(&t.id).unwrap().unwrap();
        let ran: Vec<String> = proof.steps[0].output.lines().filter_map(|l| l.trim().strip_prefix("Running ")).map(|l| l.split(" (").next().unwrap().replace("unittests ", "")).collect();
        ran
    };
    assert_eq!(land("app/tests/api.rs", "#[test]\nfn two() { assert_eq!(app::two(), 2) }\n// again\n").len(), 3, "nothing known yet: every binary runs");
    assert_eq!(land("app/tests/api.rs", "#[test]\nfn two() { assert_eq!(app::two(), 2) }\n// once more\n"), ["tests/api.rs"]);
    assert_eq!(land("docs/notes.md", "x\n"), Vec::<String>::new(), "nothing a binary was built from changed: none runs");
    let mut all = land("core/src/lib.rs", "pub fn one() -> u32 { 2 - 1 }\n#[cfg(test)]\nmod t { #[test] fn one() { assert_eq!(super::one(), 1) } }\n");
    all.sort();
    assert_eq!(all, ["src/lib.rs", "src/lib.rs", "tests/api.rs"], "core reaches app's binaries through the path dependency");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn audit_runs_every_test_and_tells_a_red_it_would_have_skipped() {
    let r = repo("audit");
    assert_eq!(r.land("src/a.txt", "a2\n").0.len(), 2);
    assert_eq!(r.land("src/a.txt", "a3\n").0.len(), 2, "audit runs them all");
    // b reads src/hidden.txt and never says so: `on` would have skipped it, and it goes red.
    let (tests, landed) = r.land("src/hidden.txt", "red\n");
    assert_eq!((tests.len(), landed), (2, false));
    let events = r.e.events_for(&r.id, None, 0, 1000).unwrap();
    let missed: Vec<&Event> = events.iter().filter(|e| e.kind == "registry.missed").collect();
    assert_eq!(missed.iter().map(|e| e.data["test"].as_str().unwrap()).collect::<Vec<_>>(), ["t/a.test.js", "t/b.test.js"], "{missed:?}");
    assert!(missed[0].data["note"].as_str().unwrap().contains("until it is green on 10 changed inputs"));
    let s = avp::registry::stats(&r.e.data, &r.id, 0, now_ms() + 1).unwrap();
    assert_eq!((s.misses, s.widened), (2, 2));
    assert!(s.would_skip >= 1 && s.audited >= 4, "{s:?}");
    let head = r.e.db.lock().unwrap().head(&r.id).unwrap().unwrap();
    let tree = r.e.objects.get_tree(&head.tree).unwrap();
    let cfg = avp::check::read_config(&tree, &r.e.objects).unwrap().check;
    let why = avp::registry::inputs_of(&r.e, &r.id, "t/b.test.js", Some(&tree), &cfg);
    assert_eq!(why.scopes.len(), 1);
    assert!(why.scopes[0].reads.files.contains("src/b.txt") && why.scopes[0].stale_on_head && why.scopes[0].widen == 10, "{why:?}");
}
