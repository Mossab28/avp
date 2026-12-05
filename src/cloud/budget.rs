//! `[budget]` in avp.toml: what was made fast stays fast. Every CI speedup before this one decayed
//! in silence, slower week after week with nobody told (21/11). The server measures each budget as a
//! median over the last day, from what it records anyway (proofs with their timing and steps, full
//! suites, promotions, deploys), and when one is over it says so once a day (`budget.exceeded`, to
//! the webhooks of `[notify]` too) with the part of the chain that grew most against the week
//! before: the wait for a machine, the setup, a step, a shard, the full suite, the deploy. Those
//! parts are the names the records carry, never a list a person keeps. `avp stats` and AVP Live
//! show each budget.

use super::stats::{compute, machine_seconds, shard, Records, KINDS};
use crate::db::Db;
use crate::engine::Engine;
use crate::model::*;
use crate::stats::{tenth, Budget, Grew, Spread, Stats};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

const DAY: i64 = 24 * 3_600_000;

/// How often the server checks the budgets: a day's median moves slowly.
const EVERY: Duration = Duration::from_secs(600);

/// Checks every repo's budgets now and every 10 minutes, on a thread of its own.
pub(crate) fn start(engine: Engine) {
    std::thread::spawn(move || loop {
        let repos = engine.db().repos();
        for repo in repos.unwrap_or_default() {
            if let Err(e) = check(&engine, &repo.id, now_ms()) {
                eprintln!("{}: budgets not checked: {e:#}", repo.name);
            }
        }
        std::thread::sleep(EVERY);
    });
}

/// The repo's budgets at `now`: each one over that was not said in the last day is said, once.
pub fn check(e: &Engine, repo: &str, now: i64) -> Result<Vec<Budget>> {
    let limits = e.config(repo)?.budget.0;
    let measured = measure(e, repo, &limits, now)?;
    if !measured.iter().any(|b| b.over) {
        return Ok(measured);
    }
    let db = e.db();
    let said = db.events_of(repo, &["budget.exceeded"], now - DAY)?;
    for b in measured.iter().filter(|b| b.over) {
        if said.iter().any(|x| x.data["budget"] == b.name.as_str()) {
            continue;
        }
        let mut data = serde_json::json!({ "budget": b.name, "limit": b.limit, "figure": b.figure });
        if let Some(g) = &b.grew {
            data["part"] = g.part.clone().into();
            data["before"] = serde_json::json!(g.before);
            data["now"] = g.now.into();
        }
        e.emit_told(&db, repo, "budget.exceeded", None, data)?;
    }
    Ok(measured)
}

/// Each budget over the day before `until`, and when it is over, the part of its chain that grew
/// most against the 7 days before that day.
pub fn measure(e: &Engine, repo: &str, limits: &BTreeMap<String, f64>, until: i64) -> Result<Vec<Budget>> {
    if limits.is_empty() {
        return Ok(vec![]);
    }
    let (day, week) = {
        let db = e.db();
        (records(&db, repo, until - DAY, until)?, records(&db, repo, until - 8 * DAY, until - DAY)?)
    };
    let (today, before) = (Chain::of(&day, until - DAY, until), Chain::of(&week, until - 8 * DAY, until - DAY));
    Ok(limits
        .iter()
        .map(|(name, limit)| {
            let figure = today.figure(name).map(tenth);
            let over = figure.is_some_and(|f| f > *limit);
            Budget { name: name.clone(), limit: *limit, figure, over, grew: if over { today.grew(name, &before) } else { None } }
        })
        .collect())
}

fn records(db: &Db, repo: &str, since: i64, until: i64) -> Result<Records> {
    let mut landings = Vec::new();
    for l in db.landed_between(repo, since, until)? {
        let task = db.task(l.task.as_deref().unwrap_or_default())?;
        landings.push((l, task));
    }
    Ok(Records { landings, proofs: db.proof_times(repo, since, until)?, events: db.events_of(repo, &KINDS, since)? })
}

/// One window's figures: the budgets' (`avp stats`'), and each part of the chain's, a median in
/// seconds, or for the machine its minutes per landing.
struct Chain {
    stats: Stats,
    parts: BTreeMap<String, f64>,
    machine: BTreeMap<String, f64>,
}

impl Chain {
    fn of(r: &Records, since: i64, until: i64) -> Self {
        let stats = compute("", since, until, r);
        let mut samples: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        let mut machine: BTreeMap<String, f64> = BTreeMap::new();
        let mut add = |part: String, s: f64| samples.entry(part).or_default().push(s);
        // A proof with no task is a full suite's, or a deploy's: the deploy's event names it.
        let deploys: BTreeSet<&str> = r.events.iter().filter(|e| e.kind.starts_with("env.")).filter_map(|e| e.data["proof"].as_str()).collect();
        for p in &r.proofs {
            let full = p.task.is_none();
            if full && deploys.contains(p.id.as_str()) {
                continue;
            }
            if let Some(t) = &p.timing {
                add("wait for a machine".into(), t.wait_s);
                add("setup".into(), t.prep_s);
            }
            let one = Proof { steps: vec![], ..p.clone() };
            for s in &p.steps {
                let part = if full { format!("shard {}", shard(&s.name)) } else { format!("step {}", s.name) };
                add(part.clone(), s.seconds);
                *machine.entry(part).or_default() += machine_seconds(&Proof { steps: vec![s.clone()], ..one.clone() }, full);
            }
        }
        // A promotion to the deploy that served it, and the full suite's verdict to that promotion.
        let within = |e: &Event| e.at >= since && e.at < until;
        let mut events: Vec<&Event> = r.events.iter().collect();
        events.sort_by_key(|e| (e.at, e.id));
        for (i, p) in events.iter().enumerate().filter(|(_, e)| e.kind == "env.promoted" && within(e)) {
            let (env, position) = (p.data["env"].as_str().unwrap_or(""), p.data["position"].as_i64().unwrap_or(i64::MAX));
            if let Some(moved) = events[i..].iter().find(|e| e.kind == "env.moved" && e.data["env"] == env && e.data["position"].as_i64().is_some_and(|m| m >= position)) {
                add(format!("deploy to {env}"), (moved.at - p.at) as f64 / 1000.0);
            }
            if let Some(green) = events[..i].iter().rev().find(|e| matches!(e.kind.as_str(), "line.green" | "line.flaky") && e.data["position"].as_i64() == Some(position)) {
                add(format!("promotion to {env}"), (p.at - green.at) as f64 / 1000.0);
            }
        }
        let mut parts: BTreeMap<String, f64> = samples.into_iter().filter_map(|(k, v)| Some((k, Spread::of(v).median_s?))).collect();
        if let Some(m) = stats.landed_to_full.median_s {
            parts.insert("full suite".into(), m);
        }
        let landings = stats.landings.max(1) as f64;
        let machine = machine.into_iter().map(|(k, s)| (k, s / 60.0 / landings)).collect();
        Chain { stats, parts, machine }
    }

    /// The figure a budget measures, None when the window had none.
    fn figure(&self, name: &str) -> Option<f64> {
        let s = &self.stats;
        match name {
            "proof_s" => s.proof_total.median_s.or(s.proof_duration.median_s),
            "full_s" => s.landed_to_full.median_s,
            "machine_min_per_landing" => (s.landings > 0).then(|| s.machine_minutes.total / s.landings as f64),
            _ => s.envs.get(env_of(name)?)?.landed_to_served.median_s,
        }
    }

    /// The part of budget `name`'s chain that grew most since `before`.
    fn grew(&self, name: &str, before: &Chain) -> Option<Grew> {
        let env = env_of(name);
        let belongs = |part: &str| match name {
            "proof_s" => part == "wait for a machine" || part == "setup" || part.starts_with("step "),
            "full_s" => part.starts_with("shard ") || part == "full suite",
            "machine_min_per_landing" => true,
            _ => part.starts_with("shard ") || part == "full suite" || env.is_some_and(|e| part == format!("deploy to {e}") || part == format!("promotion to {e}")),
        };
        let (now, was) = if name == "machine_min_per_landing" { (&self.machine, &before.machine) } else { (&self.parts, &before.parts) };
        let (part, _, v) = now.iter().filter(|(p, _)| belongs(p)).map(|(part, v)| (part, *v - was.get(part).copied().unwrap_or(0.0), *v)).max_by(|a, b| a.1.total_cmp(&b.1))?;
        Some(Grew { part: part.clone(), before: was.get(part).copied().map(tenth), now: tenth(v) })
    }
}

/// `staging` of `to_staging_s`.
fn env_of(name: &str) -> Option<&str> {
    name.strip_prefix("to_")?.strip_suffix("_s").filter(|e| !e.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    fn proof(id: &str, task: Option<&str>, at: i64, wait: f64, steps: &[(&str, f64)]) -> Proof {
        let steps = steps.iter().map(|(n, s)| Step { name: n.to_string(), command: String::new(), exit: 0, seconds: *s, output: String::new() }).collect::<Vec<Step>>();
        let total = wait + steps.iter().map(|s| s.seconds).sum::<f64>();
        let timing = task.map(|_| ProofTiming { wait_s: wait, prep_s: 2.0, total_s: total + 2.0, ..Default::default() });
        Proof { id: id.into(), task: task.map(String::from), base_position: 0, candidate_tree: String::new(), files: vec![], steps, verdict: Verdict::Green, blamed: vec![], created_at: at, timing }
    }

    /// The day's proofs wait 40 s for a machine where the week's waited 1 s: proof_s is over, and
    /// what grew is named from the records, with no list of parts written anywhere.
    #[test]
    fn a_budget_over_names_the_part_of_the_chain_that_grew() {
        let t0 = 1_793_000_000_000;
        let week = Records { proofs: vec![proof("a", Some("t"), t0 - 3 * DAY, 1.0, &[("build", 10.0), ("tests", 20.0)])], ..Default::default() };
        let day = Records { proofs: vec![proof("b", Some("t"), t0 - 60 * MIN, 40.0, &[("build", 11.0), ("tests", 20.0)])], ..Default::default() };
        let (today, before) = (Chain::of(&day, t0 - DAY, t0), Chain::of(&week, t0 - 8 * DAY, t0 - DAY));
        assert_eq!(today.figure("proof_s"), Some(73.0));
        let g = today.grew("proof_s", &before).unwrap();
        assert_eq!((g.part.as_str(), g.before, g.now), ("wait for a machine", Some(1.0), 40.0));
        let full = Records { proofs: vec![proof("f", None, t0 - 60 * MIN, 0.0, &[("web", 300.0), ("daemon (flaky: x)", 90.0)])], ..Default::default() };
        let g = Chain::of(&full, t0 - DAY, t0).grew("machine_min_per_landing", &before).unwrap();
        assert_eq!((g.part.as_str(), g.before), ("shard web", None), "a shard is a part of the machine's chain too");
    }

    /// Over, a budget is said once a day, not at every check; a budget within says nothing.
    #[test]
    fn a_budget_over_is_said_once_a_day() {
        let dir = std::env::temp_dir().join(format!("avp-test-budget-{}", ulid::Ulid::new()));
        let e = Engine::open(&dir).unwrap();
        let r = e.create_repo("app", LeasePolicy::Advisory).unwrap().id;
        let toml = "[budget]\nproof_s = 30\nfull_s = 600\n";
        e.import(&r, &[ImportEntry { path: "avp.toml".into(), blob: e.objects.put(toml.as_bytes()).unwrap(), mode: 0o100644 }], "imported").unwrap();
        let now = now_ms();
        e.db().insert_proof(&r, &proof("p1", Some("t"), now - 10 * MIN, 50.0, &[("tests", 5.0)])).unwrap();
        let measured = check(&e, &r, now).unwrap();
        let b = measured.iter().find(|b| b.name == "proof_s").unwrap();
        assert!(b.over && b.figure == Some(57.0), "{b:?}");
        assert_eq!(b.grew.as_ref().map(|g| g.part.as_str()), Some("wait for a machine"));
        assert!(!measured.iter().find(|b| b.name == "full_s").unwrap().over, "no full suite: nothing to say");
        check(&e, &r, now + 5 * MIN).unwrap();
        let said = e.db().events_of(&r, &["budget.exceeded"], 0).unwrap();
        assert_eq!(said.len(), 1, "once, not at every check");
        assert_eq!((said[0].data["budget"].as_str(), said[0].data["part"].as_str()), (Some("proof_s"), Some("wait for a machine")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
