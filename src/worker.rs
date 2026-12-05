//! `avp worker`: the worker's side of proof workers, a client of the API as any verb is. A server
//! started with AVP_WORKERS=1 does not run a proof itself: it queues the candidate, a `avp worker`
//! (any machine that reaches the server: your own runners) claims it, lays it out with the same
//! code, runs the same steps and sends the steps back. What a step leaves beside its output (its
//! whole log, its artifacts) goes back with the steps. The queue is the server's
//! (src/cloud/workers.rs); a server built without the cloud feature answers that workers are left
//! out of it, and the worker stops there.

use crate::check::{Kept, KeptStep, Workspace};
use crate::client::Client;
use crate::model::*;
use crate::objects::Objects;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

/// One proof to run: the candidate tree in full, so a worker needs nothing else but its blobs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub repo: String,
    pub tree: Tree,
    pub tree_hash: Hash,
    /// Whose proof it is: the task id, or `line-N` for a shard of the whole suite.
    pub name: String,
    pub files: Vec<String>,
    pub steps_override: Option<String>,
    /// One part of a task's proof, when its steps run as several jobs side by side. Only a
    /// worker that says it knows parts claims such a job.
    #[serde(default)]
    pub part: Option<crate::check::Part>,
}

/// A job as a worker claims it: with the values of the secrets its steps name (`[check] secrets`),
/// which the server adds as it hands the job over and never keeps in the queue. The worker gives
/// them to those steps and writes them nowhere. A worker from before secrets reads a plain job.
#[derive(Serialize, Deserialize)]
pub struct Claimed {
    #[serde(flatten)]
    pub job: Job,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, String>,
    /// What the job may use of a sandboxed worker (AVP_SANDBOX): the server's say, before the
    /// worker's own. A worker without a sandbox runs the steps as they are.
    #[serde(default, skip_serializing_if = "crate::check::Limits::is_empty")]
    pub limits: crate::check::Limits,
}

/// `avp worker`: claim a proof, fetch the blobs this machine lacks, run it with the same code
/// the server would, send the steps back, again. Errors become a failed step, never a lost job.
pub fn work(client: &Client, data: &Path) -> Result<()> {
    let objects = Objects::open(&data.join("objects"))?;
    // AVP_SANDBOX: strangers' code runs here. All of the sandbox, its firewall checked, or nothing.
    let sandbox = crate::check::Sandbox::from_env(data)?;
    if let Some(sb) = &sandbox {
        sb.sweep();
        sb.probe(data)?;
        eprintln!("avp worker: each proof in a {} sandbox of its own, from {} unless avp.toml names an image", sb.tool, sb.image);
    }
    eprintln!("avp worker: claiming proofs from {}", client.shown());
    // Asked to stop (a scale-down, a deploy): the file $AVP_WORKER_STOP appears, the worker claims
    // nothing more and leaves once the proof in hand is delivered. A container's stop hook turns
    // its SIGTERM into that file.
    let stop = std::env::var("AVP_WORKER_STOP").ok().map(std::path::PathBuf::from);
    loop {
        if stop.as_ref().is_some_and(|p| p.exists()) {
            eprintln!("avp worker: asked to stop, no proof in hand: leaving");
            return Ok(());
        }
        // Said, so that a server whose proofs are strangers' code hands none to a worker without one,
        // and none to a worker older than what the server and the repo's settings need.
        let claimed: Option<Claimed> = match client.post_maybe("/work/claim", &serde_json::json!({ "wait_s": 25, "parts": true, "sandbox": sandbox.as_ref().map(|s| s.tool), "version": env!("CARGO_PKG_VERSION") })) {
            Ok(j) => j,
            // A server built without the cloud has no queue: claiming again will not make one.
            Err(e) if crate::client::cloud_only(&e) => return Err(e),
            Err(e) => {
                eprintln!("claim: {e:#}");
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        let Some(Claimed { job, secrets, limits }) = claimed else { continue };
        let started = Instant::now();
        let fetched = std::cell::Cell::new(0.0f64);
        let prep = std::cell::Cell::new(None);
        let run = || -> Result<Vec<Step>> {
            // A worker that just started (a node scaled up) lacks the whole tree: by batches.
            let missing: Vec<String> = job.tree.values().map(|e| e.blob.clone()).filter(|b| !objects.has(b)).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
            for chunk in missing.chunks(200) {
                for bytes in fetch_objects(client, &job.repo, chunk)? {
                    objects.put(&bytes)?;
                }
            }
            if !missing.is_empty() {
                eprintln!("{}: {} blobs fetched", job.id, missing.len());
            }
            fetched.set(started.elapsed().as_secs_f64());
            let ws = Workspace::new(data, &job.repo).with_secrets(secrets.clone()).with_sandbox(sandbox.as_ref().map(|s| s.for_job(limits.clone())));
            let steps = ws.check(&objects, &job.tree, &job.tree_hash, &job.name, &job.files, job.steps_override.as_deref(), job.part.as_ref())?.0;
            let p = crate::check::take_prep();
            prep.set(Some(crate::check::Prep { prep_s: p.prep_s + fetched.get(), ..p }));
            Ok(steps)
        };
        let done = std::sync::atomic::AtomicBool::new(false);
        let steps = std::thread::scope(|scope| {
            // A sign of life every 2 s while the proof runs, or the server gives the job away; its
            // answer is also how the worker hears that the proof is no longer wanted.
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    // With where the proof stands, which its task's status shows.
                    let beat = client.post::<serde_json::Value>(&format!("/work/{}/alive", job.id), &serde_json::json!({ "phase": crate::check::phase(&job.name) }));
                    // The task's files changed: this tree is not worth finishing.
                    if beat.is_ok_and(|b| b["cancel"].as_bool() == Some(true)) {
                        crate::check::cancel_other(&job.name, "");
                        eprintln!("{}: cancelled by the server", job.id);
                    }
                    for _ in 0..4 {
                        if done.load(std::sync::atomic::Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
            });
            let r = run();
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            r
        });
        let steps = steps.unwrap_or_else(|e| vec![Step { name: "worker".into(), command: String::new(), exit: 1, seconds: started.elapsed().as_secs_f64(), output: format!("the worker could not run this proof: {e:#}") }]);
        let verdict = if steps.iter().any(|s| s.exit == crate::check::CANCELLED) { "cancelled" } else if steps.iter().any(|s| s.exit != 0) { "red" } else { "green" };
        // Out of this machine's store before it is sent: the server keeps them from now on.
        let kept: BTreeMap<String, KeptStep> = steps.iter().map(crate::check::kept_key).filter_map(|k| Kept::new(data).take(&k).map(|s| (k, s))).collect();
        if let Err(e) = client.post::<serde_json::Value>(&format!("/work/{}/result", job.id), &serde_json::json!({ "steps": steps, "kept": kept, "prep": prep.get() })) {
            eprintln!("{}: result not delivered: {e:#}", job.id);
        }
        eprintln!("{} {verdict} in {:.0}s", job.id, started.elapsed().as_secs_f64());
    }
}

/// A batch of blobs, asked again when the answer does not arrive whole. A connection cut in the
/// middle of a download (a proxy, a server restarting, the network) is the machine, not the tree:
/// on Murmell's line, 1/11, it turned two shards of position 633 red before their retry, which
/// read as a flaky test that did not exist. Four tries over about 15 s; what still fails is red.
fn fetch_objects(client: &Client, repo: &str, hashes: &[String]) -> Result<Vec<Vec<u8>>> {
    let mut wait = Duration::from_secs(1);
    for _ in 0..3 {
        match client.get_objects(repo, hashes) {
            Ok(blobs) => return Ok(blobs),
            Err(e) => {
                eprintln!("objects: {e:#}, asked again in {}s", wait.as_secs());
                std::thread::sleep(wait);
                wait *= 2;
            }
        }
    }
    client.get_objects(repo, hashes)
}
