//! Proof workers, the server's side. With AVP_WORKERS=1 the server does not run a proof itself: it
//! queues the candidate, a `avp worker` (src/worker.rs) claims it and sends its steps back. One proof
//! per worker, so a proof never shares its machine with another one, and capacity is the number of
//! workers. If no worker claims a proof in time, or a worker goes silent, the server runs the proof
//! itself, as before, unless its proofs are strangers' code (AVP_SANDBOX): then only a sandboxed
//! worker gets one, and a proof none finished in time is red. Here too the drain (`POST /drain`), what the server's own machine asks before
//! it takes a new version, and `GET /work`, what an autoscaler follows.
//!
//! A worker says its version when it claims. One that says none, or is more than a release line
//! behind the server, gets no proof: on 18/11 a forgotten fleet of 0.4.16 workers kept claiming
//! Murmell's proofs three weeks after a move, ignoring settings and handing a step a password. A
//! worker that reads a repo's avp.toml as unknown where the server reads it gets none of that repo's
//! proofs again (`worker.outdated`), and the proof goes to another. `avp stats` lists the versions.

use crate::engine::Engine;
use crate::model::*;
use crate::server::{blocking, err, ok, R, S};
use crate::worker::{Claimed, Job};
use super::auth::token_user;
use anyhow::Result;
use axum::extract::{Path as P, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{mpsc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) fn routes() -> Router<Engine> {
    Router::new()
        .route("/work/claim", post(work_claim))
        .route("/work/{id}/result", post(work_result))
        .route("/work/{id}/alive", post(work_alive))
        .route("/work", get(work_depth))
        .route("/drain", get(drain_state).post(drain).delete(undrain))
}

/// Where a proof runs (the seam's `prove_away`): on a worker when the server has them, None when
/// it proves it itself, or when no worker answers in time. A speculative proof goes to a worker or
/// nowhere: the server does not spend itself on a guess.
/// Where the proof of `name` stands in the workers' queue, when the server has one.
pub(crate) fn progress(name: &str) -> Option<String> {
    dispatcher()?.progress(name)
}

pub(crate) fn prove_away(job: Job, speculative: bool) -> Result<Option<Vec<Step>>> {
    let Some(d) = dispatcher() else { return Ok(None) };
    let name = job.name.clone();
    // Listed until a worker claims it: a land the drain holds in the queue hears why.
    let _queued = crate::check::queued(&job.id, &name);
    if let Some(steps) = d.run(job) {
        return Ok(Some(steps));
    }
    anyhow::ensure!(!speculative, "no worker took the speculative proof");
    // The code of strangers runs in a sandboxed worker or nowhere: here, beside the server's data
    // and keys, a proof that outlived its wait (or a queue kept full on purpose) would read them.
    if sandboxed_only() {
        eprintln!("no sandboxed worker answered for {name}: red, never proven here");
        return Ok(Some(vec![Step { name: "worker".into(), command: String::new(), exit: 1, seconds: 0.0, output: "no sandboxed worker finished this proof in time (AVP_WORKER_CLAIM_S, AVP_WORKER_RUN_S): this server never runs a proof itself. `avp land` again queues it anew".into() }]));
    }
    // On AVP Cloud the code proven is a stranger's, and the server's machine holds every
    // organization's data: a job no worker took, that outran its time or lost its worker (all three
    // within a stranger's reach) is proven nowhere rather than here.
    anyhow::ensure!(!super::orgs::on(), "no worker proved {name}: none took it in time, it ran past AVP_WORKER_RUN_S, or it lost its worker 3 times. Land again; a proof that hangs its machine is red");
    eprintln!("no worker answered for {name}: proving here");
    Ok(None)
}

/// AVP_SANDBOX on the server (AVP Cloud's): its proofs are strangers' code, run only by workers that
/// say they run each job in a sandbox, never by the server itself.
fn sandboxed_only() -> bool {
    std::env::var("AVP_SANDBOX").is_ok_and(|v| !v.trim().is_empty())
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Job>,
    /// Claimed jobs and the last time their worker gave a sign of life.
    claimed: HashMap<String, (Instant, Job)>,
    replies: HashMap<String, mpsc::Sender<Vec<Step>>>,
    /// Claimed jobs whose tree is no longer the task's: their worker hears it at its next sign of
    /// life and stops.
    cancelled: HashSet<String>,
    /// When each job was queued, and first claimed: the proof's wait for a machine.
    queued_at: HashMap<String, Instant>,
    claimed_at: HashMap<String, Instant>,
    /// Where each claimed job stands, as its worker last said.
    phase: HashMap<String, String>,
    /// The version of the worker that claimed each job.
    claimed_by: HashMap<String, Version>,
    /// By repo, the newest worker version that read its settings as unknown: no worker at or below
    /// it gets that repo's jobs. Learned from the workers, kept in `worker_needs`.
    needs: HashMap<String, Version>,
}

/// What a proof stopped halfway gives back: one step, cancelled.
fn cancelled_steps() -> Vec<Step> {
    vec![Step { name: "cancelled".into(), command: String::new(), exit: crate::check::CANCELLED, seconds: 0.0, output: "cancelled: the task's files changed, a newer tree is being proven".into() }]
}

pub struct Dispatcher {
    q: Mutex<Queue>,
    cv: Condvar,
}

#[derive(Serialize)]
pub struct Depth {
    pub waiting: usize,
    pub running: usize,
    /// Workers wanted right now (waiting + running): what an autoscaler follows.
    pub demand: usize,
}

static DISPATCHER: OnceLock<Option<Dispatcher>> = OnceLock::new();

/// The queue, when the server runs with AVP_WORKERS=1.
pub fn dispatcher() -> Option<&'static Dispatcher> {
    DISPATCHER
        .get_or_init(|| (std::env::var("AVP_WORKERS").ok().as_deref() == Some("1")).then(|| Dispatcher { q: Mutex::new(Queue::default()), cv: Condvar::new() }))
        .as_ref()
}

fn secs(var: &str, default: u64) -> Duration {
    Duration::from_secs(std::env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(default))
}

/// How long a shard of the full suite gives way to tasks' proofs before it is served in its turn.
const BACKGROUND_WAIT: Duration = Duration::from_secs(300);

impl Dispatcher {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.q.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues the job and waits for a worker's steps. A worker silent for AVP_WORKER_LOST_S
    /// (default 30: it beats every 2 s) loses the job, which goes back to the front of the queue;
    /// a worker can die mid-proof, or before its claim even reached it. None when nobody claimed
    /// it within AVP_WORKER_CLAIM_S (default 120), after 3 lost workers, or a minute past
    /// AVP_WORKER_RUN_S (default 2400) from its claim: the caller then proves it itself.
    pub fn run(&self, job: Job) -> Option<Vec<Step>> {
        let (claim_within, run_within, lost_after) = (secs("AVP_WORKER_CLAIM_S", 120), secs("AVP_WORKER_RUN_S", 2400), secs("AVP_WORKER_LOST_S", 30));
        let mut lost = 0;
        let (tx, rx) = mpsc::channel();
        let id = job.id.clone();
        {
            let mut q = self.lock();
            q.replies.insert(id.clone(), tx);
            q.queued_at.insert(id.clone(), Instant::now());
            q.waiting.push_back(job);
        }
        self.cv.notify_all();
        let start = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(steps) => return Some(steps),
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let mut q = self.lock();
                    if q.claimed.get(&id).map(|(t, _)| t.elapsed() > lost_after).unwrap_or(false) {
                        let (_, job) = q.claimed.remove(&id).unwrap();
                        lost += 1;
                        eprintln!("{id}: worker lost ({lost}), back in the queue");
                        q.waiting.push_front(job);
                        self.cv.notify_all();
                    }
                    let unclaimed = q.waiting.iter().any(|j| j.id == id);
                    // The worker's own time cap counts from its claim and kills the job there, its
                    // red steps on their way: the server waits for them a minute more.
                    let ran_out = q.claimed_at.get(&id).is_some_and(|t| t.elapsed() > run_within + Duration::from_secs(60));
                    if (unclaimed && start.elapsed() > claim_within) || lost >= 3 || ran_out {
                        q.waiting.retain(|j| j.id != id);
                        q.claimed.remove(&id);
                        q.replies.remove(&id);
                        q.queued_at.remove(&id);
                        q.claimed_at.remove(&id);
                        return None;
                    }
                }
            }
        }
    }

    /// Stops the proofs of `name` (a task) that prove another tree than `tree_hash`: a waiting one
    /// leaves the queue, a running one is let go here and its worker told to stop. Either way the
    /// caller waiting on it gets a cancelled step at once.
    pub fn cancel_other(&self, name: &str, tree_hash: &str) {
        let mut q = self.lock();
        let stale = |j: &Job| j.name == name && j.tree_hash != tree_hash;
        let waiting: Vec<String> = q.waiting.iter().filter(|j| stale(j)).map(|j| j.id.clone()).collect();
        let running: Vec<String> = q.claimed.iter().filter(|(_, (_, j))| stale(j)).map(|(id, _)| id.clone()).collect();
        q.waiting.retain(|j| !stale(j));
        for id in waiting.iter().chain(running.iter()) {
            q.claimed.remove(id);
            if let Some(tx) = q.replies.remove(id) {
                let _ = tx.send(cancelled_steps());
            }
        }
        q.cancelled.extend(running);
    }

    /// Stops the other jobs of `name` on `tree_hash`: one part of the proof is red, the rest of
    /// it no longer counts. Their callers get a cancelled step at once.
    pub fn cancel_tree(&self, name: &str, tree_hash: &str) {
        let mut q = self.lock();
        let moot = |j: &Job| j.name == name && j.tree_hash == tree_hash;
        let waiting: Vec<String> = q.waiting.iter().filter(|j| moot(j)).map(|j| j.id.clone()).collect();
        let running: Vec<String> = q.claimed.iter().filter(|(_, (_, j))| moot(j)).map(|(id, _)| id.clone()).collect();
        q.waiting.retain(|j| !moot(j));
        for id in waiting.iter().chain(running.iter()) {
            q.claimed.remove(id);
            if let Some(tx) = q.replies.remove(id) {
                let _ = tx.send(cancelled_steps());
            }
        }
        q.cancelled.extend(running);
    }

    /// The oldest waiting job this worker can run, waiting up to `wait` for one: a worker from
    /// before parts never gets one, it would run the whole proof, nor one older than its repo's
    /// settings need.
    pub fn claim(&self, wait: Duration, parts: bool, version: Version) -> Option<Job> {
        let deadline = Instant::now() + wait;
        let mut q = self.lock();
        loop {
            // A task's proof first: an agent waits on it, while the full suite is the net under
            // what already landed (Murmell, 05/11: its 14 shards took the 8 workers after each
            // landing, 64 % of the machine time). A shard waiting past BACKGROUND_WAIT is served
            // in its turn again, so a line busy with proofs still gets its verdict.
            let eligible = |j: &Job| (parts || j.part.is_none()) && q.needs.get(&j.repo).is_none_or(|n| version > *n);
            let background = |j: &Job| j.name.starts_with("line-") && q.queued_at.get(&j.id).is_none_or(|t| t.elapsed() < BACKGROUND_WAIT);
            let pick = q.waiting.iter().position(|j| eligible(j) && !background(j)).or_else(|| q.waiting.iter().position(eligible));
            if let Some(i) = pick {
                let job = q.waiting.remove(i).unwrap();
                q.claimed_at.entry(job.id.clone()).or_insert_with(Instant::now);
                q.claimed.insert(job.id.clone(), (Instant::now(), job.clone()));
                q.claimed_by.insert(job.id.clone(), version);
                return Some(job);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            q = self.cv.wait_timeout(q, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// A worker's sign of life on a job it runs: (still its own, to be stopped).
    pub fn alive(&self, id: &str, phase: Option<String>) -> (bool, bool) {
        let mut q = self.lock();
        if let Some(p) = phase.filter(|_| q.claimed.contains_key(id)) {
            q.phase.insert(id.to_string(), p);
        }
        if q.cancelled.remove(id) {
            return (false, true);
        }
        match q.claimed.get_mut(id) {
            Some(c) => {
                c.0 = Instant::now();
                (true, false)
            }
            None => (false, false),
        }
    }

    /// A worker's steps for a job. False when nobody waits for it any more (the server gave up
    /// and proved it itself).
    pub fn complete(&self, id: &str, steps: Vec<Step>, prep: Option<crate::check::Prep>) -> bool {
        let mut q = self.lock();
        let (queued, claimed) = (q.queued_at.remove(id), q.claimed_at.remove(id));
        if let Some((_, job)) = q.claimed.get(id) {
            let wait = match (queued, claimed) {
                (Some(a), Some(b)) => b.saturating_duration_since(a).as_secs_f64(),
                _ => 0.0,
            };
            crate::check::note_part(&job.name, &job.tree_hash, wait, &prep.unwrap_or_default());
        }
        q.claimed.remove(id);
        q.cancelled.remove(id);
        q.phase.remove(id);
        q.claimed_by.remove(id);
        match q.replies.remove(id) {
            Some(tx) => tx.send(steps).is_ok(),
            None => false,
        }
    }

    /// The worker that claimed `id` read its repo's settings as unknown: workers of its version and
    /// older get none of that repo's jobs from now on, and this one goes back to the front of the
    /// queue for a newer worker (or the server). The job's repo and the version it learned, once.
    pub fn misread(&self, id: &str) -> Option<(String, Version)> {
        let mut q = self.lock();
        let version = q.claimed_by.remove(id)?;
        let (_, job) = q.claimed.remove(id)?;
        q.phase.remove(id);
        let repo = job.repo.clone();
        q.waiting.push_front(job);
        let learned = q.needs.get(&repo).is_none_or(|n| version > *n);
        if learned {
            q.needs.insert(repo.clone(), version);
        }
        drop(q);
        self.cv.notify_all();
        learned.then_some((repo, version))
    }

    /// The repos whose waiting jobs a worker of `version` may not take, and the newest version that
    /// misread each one's settings.
    pub fn held_back(&self, version: Version) -> Vec<(String, Version)> {
        let q = self.lock();
        let repos: std::collections::BTreeSet<&String> = q.waiting.iter().map(|j| &j.repo).filter(|r| q.needs.get(*r).is_some_and(|n| version <= *n)).collect();
        repos.into_iter().map(|r| (r.clone(), q.needs[r])).collect()
    }

    /// The claimed job `id`, as it was handed out.
    pub fn job(&self, id: &str) -> Option<Job> {
        self.lock().claimed.get(id).map(|(_, j)| j.clone())
    }

    /// Where the proof of `name` (a task's id) stands in the queue: waiting for a machine behind
    /// so many jobs, or claimed and as far as its worker said. None when the queue does not hold it.
    pub fn progress(&self, name: &str) -> Option<String> {
        let q = self.lock();
        if let Some(ahead) = q.waiting.iter().position(|j| j.name == name) {
            return Some(match ahead {
                0 => "queued, next for a machine".into(),
                n => format!("queued ({n} ahead), waiting for a machine"),
            });
        }
        let (id, _) = q.claimed.iter().find(|(_, (_, j))| j.name == name)?;
        Some(q.phase.get(id).cloned().unwrap_or_else(|| "on a machine, preparing".into()))
    }

    pub fn depth(&self) -> Depth {
        let q = self.lock();
        Depth { waiting: q.waiting.len(), running: q.claimed.len(), demand: q.waiting.len() + q.claimed.len() }
    }
}

/// `GET /work`. Proofs count wherever they run: on workers, and in the server's own slots.
#[derive(Debug, serde::Serialize)]
pub struct Work {
    /// "off": the server proves everything itself (no AVP_WORKERS=1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workers: Option<String>,
    /// Proofs not started: in the workers' queue, or waiting for a slot here (or for the drain).
    pub waiting: usize,
    /// Proofs running: claimed by workers, or in the server's slots.
    pub running: usize,
    /// Workers wanted right now: the queue and what they run (what an autoscaler follows).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub demand: Option<usize>,
    /// Deploys AVP runs that are not over, running or waiting for their turn.
    pub deploys: usize,
    /// Those running: a restart cuts them. One that waits, the server that starts runs it.
    pub deploying: usize,
    /// The server starts no new work (`POST /drain`).
    pub draining: bool,
    /// When it drains, the seconds before the drain lifts by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drain_left_s: Option<u64>,
}

impl Engine {
    /// What the server has in hand (`GET /work`): what an autoscaler follows, and what a restart now
    /// would cut, which the server's updater waits for (server-update.sh drains, then waits for 0).
    pub fn work(&self) -> Result<Work> {
        let deploys = self.db().unfinished_deploys()?;
        let (waiting, running) = crate::check::local();
        let left = crate::check::draining();
        let mut work = Work {
            workers: None,
            waiting,
            running,
            demand: None,
            deploys: deploys.len(),
            deploying: deploys.iter().filter(|d| d.started_at.is_some()).count(),
            draining: left.is_some(),
            drain_left_s: left.map(|l| l.as_secs()),
        };
        match dispatcher() {
            Some(d) => {
                let q = d.depth();
                work.waiting += q.waiting;
                work.running += q.running;
                work.demand = Some(q.demand);
            }
            None => work.workers = Some("off".into()),
        }
        Ok(work)
    }
}

#[derive(Deserialize)]
struct Claim {
    #[serde(default)]
    wait_s: Option<u64>,
    /// The worker runs parts of a proof (AVP 0.4.7 and later).
    #[serde(default)]
    parts: bool,
    /// The worker runs each job in a sandbox (AVP_SANDBOX): docker or podman.
    #[serde(default)]
    sandbox: Option<String>,
    /// The worker's AVP version. A worker from before it was said sends none.
    #[serde(default)]
    version: Option<String>,
}
/// A worker asks for a proof to run; answers 204 after `wait_s` (at most 55 s) if there is none,
/// or while the server drains.
async fn work_claim(State(e): S, Json(req): Json<Claim>) -> R {
    let Some(d) = dispatcher() else { return Err(err(anyhow::anyhow!("workers are off on this server (AVP_WORKERS=1 turns them on)"))) };
    if let Some(refused) = unsandboxed(&req, sandboxed_only()) {
        return Err(err(anyhow::anyhow!(refused)));
    }
    let said = req.version.clone().unwrap_or_default();
    let version = match outdated(req.version.as_deref(), env!("CARGO_PKG_VERSION")) {
        Ok(v) => v,
        Err(why) => {
            // Before a job, and before its secrets: an outdated worker never sees them.
            let e2 = e.clone();
            blocking(move || Ok(seen(&e2, "", &said, false))).await?;
            return Err((StatusCode::UPGRADE_REQUIRED, Json(serde_json::json!({ "error": why }))).into_response());
        }
    };
    let wait = std::time::Duration::from_secs(req.wait_s.unwrap_or(25).min(55));
    let parts = req.parts;
    let got = blocking(move || {
        load_needs(&e, d);
        Ok(match claim_undrained(d, wait, parts, version) {
            Some(job) => {
                seen(&e, &job.repo, &said, true);
                Ok(with_secrets(&e, job))
            }
            None => Err(held_back(&e, d, version, &said)),
        })
    })
    .await?;
    match got {
        Ok(claimed) => ok(claimed),
        Err(None) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(Some(why)) => Err((StatusCode::UPGRADE_REQUIRED, Json(serde_json::json!({ "error": why }))).into_response()),
    }
}

/// An AVP version, `0.7.12`: what follows the third number (`-rc1`, ` (without the cloud
/// feature)`) is left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let mut n = s.trim().trim_start_matches('v').splitn(3, '.');
        let mut next = |all: bool| -> Option<u64> {
            let part = n.next()?;
            let digits: String = if all { part.to_string() } else { part.chars().take_while(char::is_ascii_digit).collect() };
            digits.parse().ok()
        };
        Some(Version(next(true)?, next(true)?, next(false)?))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The version a worker said, when this server (AVP `server`) hands it proofs; why not, otherwise.
/// The oldest it takes is derived from its own version, never written by hand: the release line
/// before its own (a 0.7 server takes 0.6 and 0.7 workers), which a rolling upgrade needs. A worker
/// that says no version is from before workers said it, older than that.
fn outdated(said: Option<&str>, server: &str) -> Result<Version, String> {
    let server = Version::parse(server).unwrap_or(Version(0, 0, 0));
    let oldest = Version(server.0, server.1.saturating_sub(1), 0);
    let upgrade = format!("Upgrade it to AVP {server}, as the server (its image, or install.sh): an outdated worker may ignore settings it does not know and hand a step what it should not");
    match said.filter(|s| !s.trim().is_empty()) {
        None => Err(format!("this worker does not say its version: it is from before workers said it, older than the {}.{} this server (AVP {server}) hands proofs to at least. {upgrade}", oldest.0, oldest.1)),
        Some(s) => match Version::parse(s) {
            Some(v) if v >= oldest => Ok(v),
            Some(v) => Err(format!("this worker runs AVP {v}, older than the {}.{} this server (AVP {server}) hands proofs to at least. {upgrade}", oldest.0, oldest.1)),
            None => Err(format!("this worker says its version is {s:?}, which is no AVP version. {upgrade}")),
        },
    }
}

/// Why a claim of `version` got nothing: the waiting jobs it may not take, when there are some.
fn held_back(e: &Engine, d: &Dispatcher, version: Version, said: &str) -> Option<String> {
    let held = d.held_back(version);
    let names: Vec<String> = held
        .iter()
        .map(|(repo, need)| {
            seen(e, repo, said, false);
            let name = e.db().repo(repo).map(|r| r.name).unwrap_or_else(|_| repo.clone());
            format!("{name} (a worker on AVP {need} read its avp.toml as unknown)")
        })
        .collect();
    (!names.is_empty()).then(|| format!("the proofs waiting here need a worker newer than this one (AVP {version}): {}. Upgrade it to AVP {}, as the server", names.join(", "), env!("CARGO_PKG_VERSION")))
}

/// Whether a worker's failed step is its reading of avp.toml: serde's words for a key or a value it
/// does not know, which a newer AVP added.
fn misread_settings(steps: &[Step]) -> bool {
    steps.iter().any(|s| s.name == "worker" && ["avp.toml", "trame.toml"].iter().any(|f| s.output.contains(f)) && ["unknown field", "unknown variant"].iter().any(|w| s.output.contains(w)))
}

/// The tables of what the workers said: their claims by day, repo and version (a refused one's repo
/// is empty when it was refused before any job), and what each repo's settings need.
fn tables(db: &crate::db::Db) -> Result<()> {
    db.conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS worker_claims (
           day INTEGER NOT NULL, repo TEXT NOT NULL, version TEXT NOT NULL, claims INTEGER NOT NULL DEFAULT 0,
           refused INTEGER NOT NULL DEFAULT 0, last_at INTEGER NOT NULL, PRIMARY KEY (day, repo, version)
         );
         CREATE TABLE IF NOT EXISTS worker_needs (repo TEXT PRIMARY KEY, above TEXT NOT NULL, at INTEGER NOT NULL);",
    )?;
    Ok(())
}

/// A claim of a worker that said `version` (empty: none), handed a job of `repo` or refused.
fn seen(e: &Engine, repo: &str, version: &str, handed: bool) {
    let now = now_ms();
    let db = e.db();
    let r = tables(&db).and_then(|()| {
        db.conn.execute(
            "INSERT INTO worker_claims (day, repo, version, claims, refused, last_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (day, repo, version) DO UPDATE SET claims = claims + ?4, refused = refused + ?5, last_at = ?6",
            rusqlite::params![now / 86_400_000, repo, version.trim(), i64::from(handed), i64::from(!handed), now],
        )?;
        Ok(())
    });
    if let Err(err) = r {
        eprintln!("a worker's claim not counted: {err:#}");
    }
}

/// What each repo's settings need, read once into the queue: a server that restarts keeps it.
fn load_needs(e: &Engine, d: &Dispatcher) {
    static LOADED: std::sync::Once = std::sync::Once::new();
    LOADED.call_once(|| {
        let db = e.db();
        let read = || -> Result<Vec<(String, String)>> {
            tables(&db)?;
            let mut st = db.conn.prepare("SELECT repo, above FROM worker_needs")?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        match read() {
            Ok(rows) => d.lock().needs.extend(rows.into_iter().filter_map(|(r, v)| Some((r, Version::parse(&v)?)))),
            Err(err) => eprintln!("what repos' settings need of workers not read: {err:#}"),
        }
    });
}

/// The versions of the workers that claimed proofs of `repo` (or were refused before any) over
/// the days of [since, until), the newest version first.
pub fn versions(db: &crate::db::Db, repo: &str, since: i64, until: i64) -> Result<Vec<crate::stats::WorkerVersion>> {
    tables(db)?;
    let mut st = db.conn.prepare(
        "SELECT version, SUM(claims), SUM(refused), MAX(last_at) FROM worker_claims WHERE (repo = ?1 OR repo = '') AND day >= ?2 AND day <= ?3 GROUP BY version",
    )?;
    let rows = st.query_map(rusqlite::params![repo, since / 86_400_000, (until - 1) / 86_400_000], |r| {
        Ok(crate::stats::WorkerVersion { version: r.get(0)?, claims: r.get::<_, i64>(1)? as usize, refused: r.get::<_, i64>(2)? as usize, last_at: r.get(3)? })
    })?;
    let mut all: Vec<crate::stats::WorkerVersion> = rows.collect::<rusqlite::Result<_>>()?;
    all.sort_by_key(|w| std::cmp::Reverse(Version::parse(&w.version)));
    Ok(all)
}

/// A repo's settings outgrew the workers of `version`: kept, said in an event (and to the webhooks).
fn outgrown(e: &Engine, repo: &str, version: Version, said: &str) -> Result<()> {
    let db = e.db();
    tables(&db)?;
    db.conn.execute(
        "INSERT INTO worker_needs (repo, above, at) VALUES (?1, ?2, ?3) ON CONFLICT (repo) DO UPDATE SET above = ?2, at = ?3",
        rusqlite::params![repo, version.to_string(), now_ms()],
    )?;
    let what: String = said.lines().find(|l| l.contains("unknown")).unwrap_or(said).chars().take(300).collect();
    eprintln!("{repo}: a worker on AVP {version} read avp.toml as unknown ({what}): no worker at or below it gets its proofs now");
    e.emit_told(&db, repo, "worker.outdated", None, serde_json::json!({ "version": version.to_string(), "server": env!("CARGO_PKG_VERSION"), "said": what }))
}

/// Why a worker that does not run its jobs in a sandbox gets none from a server whose proofs are
/// strangers' code.
fn unsandboxed(req: &Claim, only: bool) -> Option<String> {
    let said = req.sandbox.as_deref().is_some_and(|t| !t.trim().is_empty());
    (only && !said).then(|| "this server's proofs run only in a sandbox: start the worker with AVP_SANDBOX=docker (docs/GUIDE.md, \"Proofs in a sandbox\")".to_string())
}

/// The job with the values of the secrets its steps name, read from the store as it is handed
/// over, and the limits of its sandbox. A store that cannot be read sends none: the steps that name one say it did not reach them.
fn with_secrets(e: &Engine, job: Job) -> Claimed {
    let named = crate::check::read_config(&job.tree, &e.objects).map(|c| crate::check::secrets_named(&c.check, job.steps_override.as_deref(), job.part.as_ref())).unwrap_or_default();
    let secrets = if named.is_empty() {
        Default::default()
    } else {
        super::secrets::SecretStore::new(&e.data).values(&job.repo, &named).unwrap_or_else(|err| {
            eprintln!("{}: secrets not read: {err:#}", job.id);
            Default::default()
        })
    };
    // A sandboxed worker's limits are the server's to say (AVP_SANDBOX_*, AVP_WORKER_RUN_S).
    Claimed { job, secrets, limits: crate::check::Limits::from_env() }
}

/// The oldest job this worker can run, within `wait`, none while the server drains. It waits by
/// slices of a second, each one after a look at the drain: a drain that begins while a claim waits
/// lets that claim's job go within a second at most, a job that then runs and counts as running,
/// which the updater waits for.
fn claim_undrained(d: &Dispatcher, wait: std::time::Duration, parts: bool, version: Version) -> Option<Job> {
    let deadline = std::time::Instant::now() + wait;
    let left = || deadline.saturating_duration_since(std::time::Instant::now());
    while !left().is_zero() && crate::check::lifted_within(left()) {
        if let Some(job) = d.claim(left().min(std::time::Duration::from_secs(1)), parts, version) {
            crate::check::claimed(&job.id);
            return Some(job);
        }
    }
    None
}
#[derive(Deserialize)]
struct WorkResult {
    steps: Vec<Step>,
    /// Each step's whole log and artifacts, by `check::kept_key`: kept before the steps are handed
    /// on, so that the proof they make has them. A worker from before sends none.
    #[serde(default)]
    kept: HashMap<String, crate::check::KeptStep>,
    /// What the worker spent before the first step. A worker from before AVP 0.6.1 sends none.
    #[serde(default)]
    prep: Option<crate::check::Prep>,
}
async fn work_result(State(e): S, P(id): P<String>, Json(req): Json<WorkResult>) -> R {
    let Some(d) = dispatcher() else { return Err(err(anyhow::anyhow!("workers are off"))) };
    let kept = crate::check::Kept::new(&e.data);
    let accepted = blocking(move || {
        // Red because the worker does not know a setting the server reads: the worker's fault, not
        // the tree's. The proof goes to another worker, and this version gets none of the repo's.
        if misread_settings(&req.steps) && d.job(&id).is_some_and(|j| crate::check::read_config(&j.tree, &e.objects).is_ok()) {
            let said = req.steps.iter().find(|s| s.name == "worker").map(|s| s.output.clone()).unwrap_or_default();
            if let Some((repo, version)) = d.misread(&id) {
                outgrown(&e, &repo, version, &said)?;
            }
            return Ok(false);
        }
        for (key, step) in &req.kept {
            if let Err(err) = kept.put(key, step, None) {
                eprintln!("{id}: a step's log not kept: {err:#}");
            }
        }
        Ok(d.complete(&id, req.steps, req.prep))
    })
    .await?;
    ok(serde_json::json!({ "accepted": accepted }))
}
#[derive(Deserialize, Default)]
struct Alive {
    /// Where the proof stands (a worker from before says nothing).
    #[serde(default)]
    phase: Option<String>,
}
async fn work_alive(P(id): P<String>, body: Option<Json<Alive>>) -> R {
    let Some(d) = dispatcher() else { return Err(err(anyhow::anyhow!("workers are off"))) };
    let (alive, cancel) = d.alive(&id, body.map(|b| b.0.phase).unwrap_or_default());
    ok(serde_json::json!({ "alive": alive, "cancel": cancel }))
}
/// The proofs waiting and running, here and on workers, the deploys AVP runs, and whether the
/// server drains (see Engine::work).
async fn work_depth(State(e): S) -> R {
    ok(blocking(move || e.work()).await?)
}

#[derive(Deserialize)]
struct DrainQuery {
    /// How long the drain lasts at most, in minutes: 10 by default, 60 at most.
    minutes: Option<f64>,
    /// The task whose proof the asker waits for.
    task: Option<String>,
}

fn drain_answer(task: Option<&str>) -> R {
    let left = crate::check::draining();
    ok(serde_json::json!({ "draining": left.is_some(), "left_s": left.map(|l| l.as_secs()), "held": task.is_some_and(crate::check::held) }))
}

/// Whether the server drains, and with `?task=` whether that task's proof waits for it: what a land
/// that waits tells its agent.
async fn drain_state(Query(q): Query<DrainQuery>) -> R {
    drain_answer(q.task.as_deref())
}

/// The server starts no new work until `DELETE /drain`, the bound, or its restart: what runs ends,
/// what comes waits (see check::drain). Its own machine asks for it, before it takes a new version.
async fn drain(Query(q): Query<DrainQuery>, req: axum::extract::Request) -> R {
    from_host(&req)?;
    let minutes = q.minutes.unwrap_or(10.0);
    if !(minutes > 0.0 && minutes <= 60.0) {
        return Err(err(anyhow::anyhow!("minutes: more than 0, 60 at most")));
    }
    crate::check::drain(std::time::Duration::from_secs_f64(minutes * 60.0));
    eprintln!("draining for {minutes} min: no new work starts");
    drain_answer(None)
}

async fn undrain(req: axum::extract::Request) -> R {
    from_host(&req)?;
    crate::check::undrain();
    eprintln!("drain lifted: the work it held starts");
    drain_answer(None)
}

/// What only the server's own machine may ask (the drain stops everyone's proofs): a request from a
/// loopback address that no proxy forwarded (the one in front of a shared server runs on the same
/// machine, and says whom it forwards), one with the server's token, or one of a server admin's.
fn from_host(req: &axum::extract::Request) -> Result<(), Response> {
    if req.extensions().get::<super::auth::Who>().is_some_and(|w| matches!(w, super::auth::Who::Person(u) if u.admin)) {
        return Ok(());
    }
    let auth = req.headers().get("authorization").and_then(|v| v.to_str().ok());
    if std::env::var("AVP_TOKEN").ok().filter(|t| !t.is_empty()).is_some_and(|t| token_user(auth, &t).is_some()) {
        return Ok(());
    }
    let loopback = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().is_some_and(|c| c.0.ip().to_canonical().is_loopback());
    let forwarded = ["forwarded", "x-forwarded-for", "x-real-ip", "x-avp-user"].iter().any(|h| req.headers().contains_key(*h));
    if loopback && !forwarded {
        return Ok(());
    }
    Err((StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "only the server's own machine (127.0.0.1, no proxy) or its token may drain it" }))).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server whose proofs are strangers' code hands none to a worker that runs them on its machine.
    #[test]
    fn a_sandboxed_server_hands_proofs_to_sandboxed_workers_only() {
        let claim = |sandbox: Option<&str>| Claim { wait_s: None, parts: true, sandbox: sandbox.map(String::from), version: None };
        assert!(unsandboxed(&claim(None), true).unwrap().contains("AVP_SANDBOX=docker"));
        assert!(unsandboxed(&claim(Some(" ")), true).is_some());
        assert_eq!(unsandboxed(&claim(Some("docker")), true), None);
        assert_eq!(unsandboxed(&claim(None), false), None);
    }

    /// The 0.4.16 fleet of 18/11 gets nothing from a 0.7 server, nor a worker that says no version,
    /// and both hear why; the release line before the server's still claims (a rolling upgrade).
    #[test]
    fn an_outdated_worker_is_refused_and_told_why() {
        assert!(outdated(Some("0.4.16"), "0.7.12").unwrap_err().contains("runs AVP 0.4.16, older than the 0.6"));
        assert!(outdated(None, "0.7.12").unwrap_err().contains("Upgrade it to AVP 0.7.12"));
        assert!(outdated(Some("nightly"), "0.7.12").is_err());
        assert_eq!(outdated(Some("0.6.3"), "0.7.12"), Ok(Version(0, 6, 3)));
        assert_eq!(outdated(Some("0.7.13-rc1"), "0.7.12"), Ok(Version(0, 7, 13)));
    }

    /// A worker that reads a repo's avp.toml as unknown gives its job back: a newer worker takes it,
    /// and workers of that version get none of the repo's jobs again, with the reason.
    #[test]
    fn a_worker_that_misreads_the_settings_gives_way_to_a_newer_one() {
        let d = Dispatcher { q: Mutex::new(Queue::default()), cv: Condvar::new() };
        let job = Job { id: "j1".into(), repo: "r1".into(), tree: Default::default(), tree_hash: "h".into(), name: "task".into(), files: vec![], steps_override: None, part: None };
        d.lock().waiting.push_back(job);
        let (old, new) = (Version(0, 7, 12), Version(0, 7, 13));
        assert_eq!(d.claim(Duration::ZERO, true, old).map(|j| j.id).as_deref(), Some("j1"));
        let said = vec![Step { name: "worker".into(), command: String::new(), exit: 1, seconds: 0.1, output: "the worker could not run this proof: avp.toml: unknown field `budget`, expected one of `check`, `envs`".into() }];
        assert!(misread_settings(&said));
        assert_eq!(d.misread("j1"), Some(("r1".to_string(), old)), "learned once");
        assert!(d.claim(Duration::ZERO, true, old).is_none(), "not to the same version again");
        assert_eq!(d.held_back(old), vec![("r1".to_string(), old)]);
        assert_eq!(d.claim(Duration::ZERO, true, new).map(|j| j.id).as_deref(), Some("j1"), "a newer worker takes it");
        assert!(!misread_settings(&[Step { name: "tests".into(), output: "unknown field in a test's own toml, avp.toml".into(), ..said[0].clone() }]), "a step's own red is the tree's");
    }

    /// `avp stats` lists the versions that claimed in the window, the newest first, refusals
    /// counted beside them.
    #[test]
    fn the_versions_that_claimed_are_counted() {
        let dir = std::env::temp_dir().join(format!("avp-test-workers-{}", ulid::Ulid::new()));
        let e = Engine::open(&dir).unwrap();
        seen(&e, "r1", "0.7.12", true);
        seen(&e, "r1", "0.7.12", true);
        seen(&e, "", "", false);
        seen(&e, "", "0.4.16", false);
        seen(&e, "r2", "0.7.13", true);
        let now = now_ms();
        let all = versions(&e.db(), "r1", now - 7 * 86_400_000, now + 1).unwrap();
        let got: Vec<(&str, usize, usize)> = all.iter().map(|w| (w.version.as_str(), w.claims, w.refused)).collect();
        assert_eq!(got, vec![("0.7.12", 2, 0), ("0.4.16", 0, 1), ("", 0, 1)]);
        let text = crate::stats::text(&crate::stats::Stats { workers: all, ..Default::default() });
        assert!(text.contains("0.7.12 2 proofs; 0.4.16 0 proofs, 1 claim refused (outdated); unsaid (older) 0 proofs, 1 claim refused"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
