# AVP guide

New to AVP? Start with [Your first 15 minutes](QUICKSTART.md), and [the concepts](CONCEPTS.md) for
the words this guide uses.

What the README leaves out: the checks, the environments, a person in the loop, AVP without
`avp up`.

## AVP and AVP Cloud

Every build of AVP carries all of it, the release binaries and `cargo build` alike, free for any
use, at work too. On one machine, its server (`avp up`, `avp serve`) answers 127.0.0.1; shared by
a team on a machine of yours ([A team server](#a-team-server)), it checks who asks. Either way it
has what a team leans on, each in its section:

| What a team leans on | Here |
|---|---|
| Proof workers on your own runners (`avp worker`, `AVP_WORKERS=1`) and the drain before an update | [Your checks, your environments](#your-checks-your-environments), [A team server](#a-team-server) |
| The full suite after each landing, its flaky reruns and reverts, `avp full` | [Your checks, your environments](#your-checks-your-environments), [Scheduled suites](#scheduled-suites) |
| Environments: `avp envs`, `avp promote`, `avp rollback`, deploys AVP runs, the GitHub bridge | [Your checks, your environments](#your-checks-your-environments), [Rollback](#rollback) |
| A person in the loop: `avp approve`, `avp refuse`, `avp landing`, `avp guard` | [A person in the loop](#a-person-in-the-loop) |
| Secrets for tests: `avp secret` | [Secrets for tests](#secrets-for-tests) |
| Proofs of strangers' code in a throwaway container: `AVP_SANDBOX` | [Proofs in a sandbox](#proofs-in-a-sandbox) |
| `avp stats` and the before and after, AVP Live | [Measure it](#measure-it) |
| Accounts and tokens: `avp user`, `avp token`, `avp whoami` | [A team server](#a-team-server) |
| Sign-up, organizations, plans and proof minutes: `avp org` (`AVP_CLOUD=1`) | [AVP Cloud: organizations and plans](#avp-cloud-organizations-and-plans) |

AVP Cloud is the same AVP, hosted: we run the server, its storage and the runners for a team.
Nothing in this guide needs it. Offering AVP to others that way is the one thing the license
reserves.

An avp built with `--no-default-features` is the small one, without the `cloud` feature (src/cloud/):
a verb of the table answers `<what> is left out of this avp: it was built without the cloud
feature`, and what avp.toml says of them (`[envs]`, `full`, `[[check.schedule]]`, `secrets`) is left
be. Run the release binaries, or a default `cargo build`, as the server.

## Your checks, your environments

`avp.toml` is yours to edit:

```toml
[check]
setup = "pnpm install --frozen-lockfile --prefer-offline"   # once per lockfile, kept between proofs
setup_keys = ["package.json", "pnpm-lock.yaml"]
setup_links = ["node_modules"]

[[check.steps]]
name = "typecheck"
run = "node_modules/.bin/tsc --noEmit -p ."

auto_skip = { after = 100, min_seconds = 5 }   # the default; `false` turns it off

[[check.steps]]
name = "tests"
run = "node_modules/.bin/vitest related --run --passWithNoTests --shard={shard} $(for f in {skip_files}; do printf -- '--exclude %s ' $f; done) {files}"
needs_files = true
split = 40                     # about 40 related test files per job, the jobs side by side

[[check.full_shards]]          # the whole suite, after each batch of landings, one job per shard
name = "web"
run = "pnpm --filter web test"

[[check.services]]             # up before the steps of each proof and shard, removed after
name = "db"
image = "postgres:16"          # by docker or podman; or `run = "<command>"`, without containers
ports = [5432]                 # each mapped to a free port of the machine, for this run only
ready = "pg_isready -U postgres"   # inside the container; or a port: ready = 5432
env = { POSTGRES_PASSWORD = "avp", DATABASE_URL = "postgres://postgres:avp@127.0.0.1:{port}/postgres" }

[envs.staging]
follow = "full"                # AVP promotes each position whose whole suite is green
deploy = { run = "./scripts/deploy.sh staging {git}" }   # AVP runs it itself, on the server

[envs.production]
after = "staging"              # only what staging serves
approvers = ["alice", "bob"]   # their promotion is the approval
deploy = { run = "./scripts/deploy.sh production {git}" }

[envs.preview]                 # or, while a team moves over, a workflow GitHub runs:
follow = "full"
deploy = { github_workflow = "deploy-preview.yml", inputs = { sha = "{git}" } }

[github]
repo = "acme/shop"             # where AVP's bridge dispatches that workflow and writes avp/full
```

A step with `split` runs as several jobs when the task reaches more related tests than one job's
share: AVP counts them through the imports, runs that many shares side by side with `{shard}` as
`i/n`, beside one job for the other steps, and stops every part as soon as one is red. The test
runner still decides which tests are related, so the proof runs the same tests, sooner.

A step with `parts` always runs as that many jobs, whatever the task touched: `parts = 8` with
`run = "cargo nextest run --partition count:{shard}"` (or Playwright's and jest's
`--shard={shard}`, or a script of yours that reads `i/n`) runs eight shares of the suite side by
side, each on a worker when there are workers, and the proof takes the longest share's time, not
their sum. It is for a suite no import graph cuts: Rust, Go, a browser suite.

Slow test files that never fail leave the proofs by themselves: a test file green in each of its
last `after` runs (proofs and full suites alike, 100 by default) whose median run takes
`min_seconds` or more (5) is left out of the proofs, and the step gets it in `{skip_files}`, the
paths space separated, as `{files}`: vitest takes each after `--exclude`, pytest after
`--deselect`, a script of yours reads them as arguments. The full suite still runs it. Red once in
a full suite (flaky included), it is back in the next proof, and leaves again only after `after`
green runs more. A task that writes the file itself runs it, however long it never failed. AVP
reads that from the lines test runners print for a file (vitest's `✓ path 340ms`, jest's `PASS
path (1.2 s)`); without a step that takes `{skip_files}`, nothing is left out. `avp tests` says
which files are out and since when; `avp stats` keeps watch ([Measure it](#measure-it)).
`auto_skip = false` turns it off. A server that starts reads the last 30 days of proofs again, in
the background: until then, every test runs.

Services are what the tests talk to: a database, a cache. AVP starts each `[[check.services]]`
before the steps of a proof or of a shard of the whole suite, on the machine that runs them (the
server or a worker), and stops and removes it after, green, red or cancelled. Each run gets its
own, on its own ports and with its own data: two proofs at once never share a database. A service
is an `image`, a container run by docker or podman (whichever the machine has), each of its `ports`
mapped to a free port of 127.0.0.1; or a `run` command, for a machine without containers, started
in the candidate's folder and stopped with what it started (keep it in the foreground), `{port}` a
free port and `{data}` an empty folder of its own: `run = "redis-server --port {port} --dir
{data}"`. Its `env` goes to the service and to every step, `{port}` (an image's first port,
`{port:6432}` another) and `{data}` filled in: it is how the tests find it.

`ready` says when a service is up: a command that exits 0 once it is (inside the container for an
image, where `pg_isready` and `redis-cli` are; in the candidate's folder for a `run` service), or
one of an image's ports, up once it answers. Without it, AVP waits for the service's first port. A
service not ready within `ready_s` seconds (60 by default) fails the run as the step `service
<name>`, with the reason and the last lines it printed, before any step runs. A shard of the whole
suite starts every service, unless it names those it needs: `services = ["db"]`, or `services = []`
for none.

A shard with a `matrix` runs once per value, each its own job: `matrix = { node = ["20", "22"] }` on
the shard `web` makes `web (node 20)` and `web (node 22)`, whose command reads the value as
`$MATRIX_NODE` (a key `node-version`, as `$MATRIX_NODE_VERSION`). With several keys, every
combination runs. A value is a string, a number or a boolean.

A shard that says what it reads does not run again on what it already ran green on:

```toml
[[check.full_shards]]
name = "web"
run = "pnpm --filter web test"
inputs = ["apps/web/", "packages/protocol/", "scripts/", "!**/*.md"]

[[check.full_shards]]
name = "lint"
run = "sh scripts/lint.sh {changed}"
inputs = ["**", "!docs/"]
```

`inputs` are written as guarded paths are (`dir/`, `*`, `**`, `?`), a `!` in front taking paths back
out, the last pattern that matches a path deciding. A position whose inputs are those of a position
where the shard ran green takes that run's verdict: the shard's output says `reused`, from which
position, and the suite waits for the other shards only. AVP adds what a shard reads without saying
so: its command, its matrix values, its services and secrets (their names), the setup and the files
that key it (`setup_keys`, every `package.json`), the image. A change to any of them and it runs.

`{changed}` in a shard's command is its inputs that changed since its last green run, for a tool
that judges each file alone (a linter, a scanner, a formatter): the run sets `AVP_CHANGED_SINCE` to
that run's position, and `{changed}` may then be empty (files only left). Without that variable the
shard runs whole and `{changed}` is empty: no green run yet, more than 500 files changed, its hours
are up. A script reads the variable, not the list, to know which.

A tool that judges each file alone still has files that say how it judges: its rules, its ignore
file, the script that runs it. Name them in `whole_when` (written as `inputs`): one of them changed,
added or gone, and the shard runs whole. Without it a new rule would only ever judge the files that
change after it: `whole_when = [".eslintrc*", ".semgrepignore", "scripts/lint.sh"]`.

What keeps it honest:

- A green run stands for `reuse_hours` (24 unless said, 168 at most), counted from the last time
  the shard ran on all its inputs. What no input says (a tool the machine updated, a service
  outside, a test that reads the date) is wrong for a day at most.
- Only a green at the first run stands. A flaky shard runs again on the next position, a red one too.
- `avp full` and the scheduled suites run every shard, whole. A red there where a green stood says
  so: `line.reuse_missed` names the shard, the position its green came from, and the files that
  changed since outside its inputs. One of them is an input it did not say.
- `reuse = "audit"` on a shard runs it on every position as before and only tells what `"on"` would
  have reused (`reusable` in the verdict's event) and missed (`line.reuse_missed`): how to find a
  shard's inputs on a real line before trusting them. `reuse = "off"`: as without inputs.
- A pattern that matches no file is a typo: the shard runs on every position and its output says
  which pattern. A shard with `artifacts` always runs.
- The proofs of tasks never reuse anything: what gates a landing runs.
- When a shard goes red twice, the bisection starts from the last position it ran green on, not
  from one that reused that green.

`avp stats` counts the shards reused, the machine minutes they would have taken, and the misses.

### Tests that run only when what they read changed

A shard's `inputs` are written by hand, for a whole shard. The verdict registry needs no one to write
anything: the runner of a step says, per test, what the test read, and AVP keeps each test's last
green verdict keyed by it. A step or a shard that takes `{stale_tests}` then runs only the tests
whose inputs changed:

```toml
[[check.full_shards]]
name = "web"
run = "cd apps/web && NODE_OPTIONS=\"--require $AVP_READS_NODE\" pnpm vitest run --passWithNoTests {stale_tests}"
registry = "audit"      # every test runs, AVP counts what "on" would skip; "on" runs the stale ones
```

A test's key is everything its verdict hangs on: each file it read (a file gone counts too), each
folder it listed (the names in it: a file added there changes the key), each path it looked for
(there or not), the step's command as avp.toml writes it, the image, the setup, every lockfile and
`patches/`, and what the runner read outside any test (its config: a change reruns every test of
the step). A test is stale when its key on the tree differs from its last green one, when it has
no green verdict (new, or red last time), or when a miss widened it; a test file no step knows yet,
in a folder the step's runner searched, is stale too. `{stale_tests}` is them, root-relative paths
space separated (vitest and jest take them as filters, pytest as arguments); `--passWithNoTests`
keeps vitest green when a new file is another runner's (AVP then leaves it to that one).

- `registry = "on"`: the stale tests run; none stale, the step or shard does not run (its output
  says `registry: every test ... has a green verdict`). Until the registry has seen one run of every
  test under the step's command, every test runs.
- `registry = "audit"`: every test runs (`{stale_tests}` is empty), and AVP counts what `on` would
  have skipped. A skipped test that went red is a miss.
- `registry = "impact"`, for a proof's step that finds its own tests (vitest related, by name):
  `{stale_tests}` adds, among the tests green under any step or shard of the registry, those whose
  inputs on the task's tree differ from every content they were green on: the tests the change
  reaches by what they read, imported or not (a test that reads a source file as text). A test with
  no green verdict (red at the head, never run) is left to the full suite: in every proof, a test
  red on the line would hold every task. The step always runs, needs no run of every test of its
  own, and a step with `split` counts them in its jobs. Not for a shard of the whole suite (`on`).
- `avp full` and `[[check.schedule]]` suites run every test of a shard in `on`, and audit it: the
  night watch.
- A miss is told (`registry.missed`, with the test and the step) and widens the registry by itself:
  the test runs on every change until it is green on 10 changed keys. `avp stats` counts misses and
  widened tests.
- Without `registry`, what a runner reports still goes into the registry: switching on later
  starts from what it learned.

Every proof and every suite feeds it as it ends, on the server or a worker. A verdict counts
wherever the same test meets the same content: green in a task's proof, under that step's command,
the test is green for the full shards that run it after the landing, and green in a full suite, it
is green for the next proofs. With every step and shard in `on`, the suite after a batch of landings
runs only what the batch's proofs did not run on the tree that landed. A step without `registry` lends
its verdicts all the same, as long as its runner reports what each test read. `avp stats` says what it
knows, what it would save (audit) or saved (on), and what it missed; `avp tests --reads <test>`
(`avp_test_reads`) says what a test reads, whether the head would run it, and which input changed.

How a runner reports: AVP gives each step `AVP_READS`, an empty folder, `AVP_READS_ROOT`, the step's
folder, and `AVP_READS_NODE`, the Node adapter. The runner writes JSON objects into files of
`AVP_READS` (any name; one object per line, or one per file); several may name one test, and add up:

```json
{"test": "apps/web/src/cart.test.ts", "files": ["apps/web/src/cart.ts"], "dirs": ["apps/web/fixtures"],
 "stats": ["apps/web/src/cart.tsx"], "spawned": [{"program": "helm", "cwd": "deploy"}],
 "inputs": ["deploy/chart/"], "passed": true, "seconds": 1.2}
```

`test` is the test's file, `null` for what the runner read outside any test; paths are
relative to `AVP_READS_ROOT` or absolute under it, anything else (node_modules, the system) is
left out, the lockfiles stand for it. `files` were read, `dirs` listed, `stats` looked for.
`spawned` names the programs a test ran that report nothing themselves, with the folder they ran in
(`null`: outside the step's folder, where they read nothing of the tree): AVP takes the test as
reading everything under that folder, unless it says what it reads in `inputs` (a folder ends with
`/`). `passed` and `seconds` are optional: AVP otherwise reads them from the runner's output (vitest's
`✓ path 340ms`, jest's `PASS path`), and a green step is green for each of its tests. A test file
printed more than once (a runner that runs its reds again, alone or at real time, after a first pass
that does not decide) takes its last line in a step that ends green, the runner settled it; in a step
that ends red, red once is red.

The Node adapter: `NODE_OPTIONS="--require $AVP_READS_NODE"` on the step's command. Every Node
process of the step loads it (the runner, its workers and threads, the Node processes a test starts),
and it reports fs reads, folder listings and lookups, the modules Vitest runs for each file, the
modules Node loads, and the programs started. It knows the test from Vitest's worker, from
`AVP_READS_TEST` (a child process inherits it), from the test file a process was started on (`node
--test`), or from a runner that calls `globalThis.__avpReads.test(id)`. With Vitest's `isolate: false`
(the code loaded once per worker), a file that imports a module an earlier file ran counts that
module's whole tree of imports, and what it read as it ran, as read. A program that is not Node
(git, helm, a shell script) is not seen: the test that started it reads everything under its folder,
unless it calls `globalThis.__avpReads?.inputs("deploy/helm/")`. Jest runs each file in a context
of its own that the adapter does not see into: its reads come with no test, and the registry keys
nothing (every test runs, as without it). What no read says (the date, the network, a service) is not in a key: `audit`, the
scheduled suites and the misses are how AVP finds out.

Rust needs no adapter. `cargo test` prints the test binary it runs (`Running tests/api.rs
(target/debug/deps/api-1a2b)`) and how it ended (`test result:`), and rustc wrote beside each binary
its dep-info, the source files that went into it (`include_str!` and `include_bytes!` files too; not
what a procedural macro reads, as `sqlx::migrate!` its folder: the audits and the full suite are how
AVP finds out). A step whose runner wrote nothing into `AVP_READS` and whose output has those lines reports
itself: each test binary is a test, named by its root (`crates/db/src/lib.rs` for a crate's unit tests,
`crates/db/tests/repo.rs` for a file of `tests/`), reading its own sources and those of every crate of
the workspace it builds on through a path dependency (dev ones for its own package only), with their
Cargo.toml. A crate with a `build.rs` counts as read whole: a build script reads what it tells cargo,
out of AVP's sight. `{stale_cargo}` gives the stale ones back to cargo as its selection:

```toml
[[check.steps]]
name = "cargo test"
run = "cargo test {stale_cargo}"   # -p db -p server --lib --test repo --test api, or nothing: all
registry = "on"
```

Cargo applies a selection to every package named, so a package's unit tests run when another's are
stale: more than needed, never less. The step must not pass `--quiet` (it hides the `Running` lines),
and cargo must build in the step's folder (a `cargo test` inside a container with the folder mounted
elsewhere names paths AVP cannot place: nothing is keyed, every test runs). Doc tests are not keyed:
a selection leaves them out, and they run whenever every test does (`audit`, `avp full`, the
scheduled suites).

A full suite, or one of its `full_shards`, that goes red runs once more on the same tree: a browser
that did not start or a test that fails under load is not the position's fault. Green the second
time, the position's full suite is flaky: it counts as green for `avp promote` and `follow`, never
as red. `avp log` says `Flaky`, the event `line.flaky` names the shard and the failing test lines of
the red run (the lines with FAIL, `×` or `✗`), and AVP Live marks the position apart and lists the
flaky tests of the last 7 days. Red twice is red. A task's proof never runs again: it gates a
landing, and a red there is the agent's to read.

A shard with a `retry` runs again only the test files its red names, not the whole shard:
`retry = "pnpm vitest run {files}"`, `{files}` being those files. A flaky test then costs its own
seconds instead of the shard's minutes. A red that names no test file (a crash, a browser that did
not start) runs the whole shard again, as without `retry`.

A suite run again by hand (`avp full`) on an older position gives its turn to a newer position
whose suite is waiting: the newer one holds it, and the event `line.full_covered` says so.

A full suite red twice after a landing does not leave the line red: with agents landing every few
minutes, the next ones would build on it. AVP finds the position that broke it. The batch is what
landed since the last position whose suite ran: one position, it is that one; several, AVP runs the
red shard on the positions in between, halving, down to the first red one. It takes that position
back as `avp revert` does, in a task of its own (person and agent `avp`) whose goal names the
position, the shard and the first failing lines, proven and landed like any other task. The event
`line.reverted` hands it back to the position's person and agent, with the failing output: `avp
events` shows it, `avp open` (and `avp_open`) says it for a day to the person and agent who landed
it and to any task opened on the paths it changed, and `avp show <position>` says it was reverted, by
which position, and why. The revert's full suite runs next, and environments that follow the full
suite take it once green: a red position, or one that landed after it before the revert, is never
promoted. A revert that changes a guarded path (avp.toml always is one) runs its proof under the
avp.toml it brings back and, green, stays open for a person's approval: `line.revert_failed` names
its task, `avp approve <task>` lands it as AVP's revert. Whoever approves a revert of avp.toml reads
its diff first (`avp diff <task>`): it takes back what that position changed in the checks,
environments and webhooks the line runs on. When the revert does not land green (a later position
builds on what it takes back, its lines changed again since), when the shard is red before the batch
too, or when the revert's own suite is red, AVP stops there: the line stays red for a person, as AVP
Live shows, and the event `line.revert_failed` says why. `[line] auto_revert = false` in avp.toml
turns it off.

Every proof starts from what a fresh checkout would hold: whatever an earlier proof wrote in its
folder is gone, save the setup's links and the folders `keep` names. `keep = ["target"]` (what
`avp up` writes for Cargo) works like a CI cache: the tool that builds a kept folder must know what
in it is stale.

Proofs run on the server, or on workers that claim them from a queue: start the server with
`AVP_WORKERS=1`, then `avp worker` on as many machines as you want. `GET /work` says how many proofs
wait and run (`waiting`, `running`: on workers and in the server's own slots), how many workers are
wanted (`demand`, what an autoscaler reads), and the deploys AVP runs (`deploys`, of which
`deploying` run now).

Before a server restarts on a new version, drain it: `curl -X POST http://127.0.0.1:7117/drain`, from
its own machine (not through the proxy in front of it), or with its `AVP_TOKEN`. It starts no new
proof nor deploy, what runs goes to its end, what comes waits, and `GET /work` says `draining: true`.
Restart it once `running` and `deploying` are 0: an `avp land` (or `avp_land`) that waited says so to
its agent while it waits, and asks again once the server answers, and a deploy that waited runs on
the server that starts. The drain lifts with `DELETE /drain`, at its bound (`?minutes=`, 10 by
default, 60 at most) and with the process.

A deploy is `run`, a command AVP carries out itself, or, as an option while a team moves over,
`github_workflow`, a workflow AVP's bridge dispatches on GitHub (below). With `run`, nothing of the
deploy needs GitHub: `avp import-ci` writes the commands of a CI's deploy job as one.

A `run` deploy, AVP carries out itself, on the server: it lays the promoted
position out in the environment's own folder (what `keep` names stays from one deploy to the next)
and runs the command there as it runs a proof's steps, `{position}` and `{git}` filled in. It sees
what a step sees (Security, below), and the variables `AVP_DEPLOY_ENV` names, comma separated, where
the server runs: `AVP_DEPLOY_ENV=KUBECONFIG,REGISTRY_TOKEN,AWS_PROFILE`. Those reach deploys only,
never a proof's step, a full suite or a worker's job; a credential can also come from a file of the
server's user (`~/.kube/config`). Each line the command prints is the deploy's progress in `avp envs`
and AVP Live. There, in the output AVP keeps and in the events, the value of each variable
`AVP_DEPLOY_ENV` passed reads `***` when it is longer than 6 characters. Exit 0 moves the
environment; anything else leaves it where it was, and the `env.failed` event and `avp envs` say
why. `avp promote` answers once the deploy is over, as `avp land` answers once its proof is, and
like it keeps the connection alive, so a proxy in between does not cut a long deploy; the output is
kept as a proof (`avp proof <id>`, the id is in the event). One deploy runs at a time per
environment: a promotion made while a deploy waits for its turn goes instead of it, so an
environment that follows the full suite is promoted at once to each newest green position, and
deploys the newest when the deploy before it is over. A deploy that prints nothing for
`AVP_DEPLOY_STALL_S` (15 minutes by default) is said stalled: its progress in `avp envs` and AVP
Live reads `stalled? nothing printed for 15 min, last: <its last line>`, and `env.stalled` goes to
the webhooks ([Notifications](#notifications)). It goes on: only a person knows whether a silent
migration is stuck.

A deploy's state lives in the server's database, so a restart of the server does not lose it. A
deploy that waited for its turn runs once the server is back. One that was running is cut: the
server records `env.interrupted` and runs it again from the start, once, since the environment is
still asked to serve that position. Cut a second time, it is left failed (`env.failed` says why):
promote again. **A deploy command must be safe to run twice**: the server may stop halfway through
it, and the second run starts on whatever the first one left (what `kubectl apply`, `helm upgrade
--install` or `terraform apply` do, and what a script that creates without checking does not).

A `github_workflow` deploy keeps GitHub for the deploy alone, for a team that does not move its
deploy yet: it is carried out by AVP's bridge to GitHub, inside `avp serve` when the
server has `AVP_GITHUB_BRIDGE=1` and a `GH_TOKEN` (or `GITHUB_TOKEN`) that may run the workflows,
approve their environments and write commit statuses. `[github] repo` names the repo on GitHub, and
`branch` the one workflows are dispatched on (the mirror's, `main` by default). At once when a full
suite ends or a position is promoted, and every 30 seconds for what it follows,
for each promotion still on its way, the bridge dispatches the workflow on that branch with its
`inputs` (`{git}` the position's commit, `{position}` its number; a position the mirror has not
written yet waits for its commit), finds its run and records it: `deploy.dispatched`, with the run's
page. A run waiting for the GitHub environment `approve_environment` names is approved in the name
of the person who promoted, with a comment that names the position: their promotion is the approval
(`approvers`). Then the bridge follows the run: the step it is at (waiting for a runner, waiting for
an approval, `deploy: helm upgrade`) is the deploy's progress in `avp envs` and AVP Live, with the
run's page. Green, the environment moves (`env.moved`). Anything else leaves it where it was, and
`env.failed` names the job that failed (`deploy-staging.yml: job "deploy" failed`). A server
restarted in the middle follows the run it had found, never dispatches it twice, and does not tell a
failure twice. A promotion from before the bridge started that has no run and is older than a deploy
is given (`AVP_FOLLOW_STUCK_S`, 30 minutes) is not dispatched: its step says to promote again.

An environment's `serves` is a URL that answers the commit it serves: `{"sha": "<commit>"}`, or the
commit alone. The bridge reads it every round, four times, and when the four agree (during a
rollout, old and new pods answer in turn) and a position of the line has that commit, the
environment moves there, whoever deployed it. With `serves`, a GitHub deploy's environment moves
once that URL answers the promoted commit, not when the run is green.

The bridge also writes the full suite's verdict of each position as the commit status `avp/full` on
its commit (`success` when green or flaky, `failure` when red): a workflow or a branch rule waits for
it. It keeps within GitHub's rate limits: once GitHub says the token's limit is spent, it asks
nothing more until the reset, and it writes 10 statuses a round at most. Without
`AVP_GITHUB_BRIDGE=1` it does nothing, for a server whose GitHub side runs elsewhere.

## Logs and artifacts

Each step's output is kept whole, as a CI keeps it: every line with the time it came since the step
started, as a terminal shows it (a progress bar drawn again with `\r`, in its last state). Past 4 MB,
its first megabyte and its last three are kept, the lines between counted. `avp proof <id>` prints
each step's log (no id: the last proof of this folder's task), `--step <name>` one step's, and
`--json` its lines as `[milliseconds, text]` with `first`, the line where it first fails: a
compiler's `error`, a runner's FAIL, `×` or `✗`, a panic, a traceback. AVP Live shows each step of a
proof folded, with its duration; the red one is open at its first failing line. The proof itself
still holds the end of each output, what `avp land` and `avp check` print.

```toml
[[check.steps]]
name = "tests"
run = "node_modules/.bin/vitest run --coverage"
artifacts = ["coverage/"]

[[check.full_shards]]
name = "e2e"
run = "pnpm exec playwright test"
artifacts = ["playwright-report/", "test-results/"]
```

What a step or a shard names in `artifacts` is packed once it has run, green or red, and kept with
the proof for 14 days: a coverage report, Playwright's traces and screenshots. Each path is a file or
a folder of the step's folder, relative and without `..` (an avp.toml that names another is refused),
and a link is never followed: nothing outside the folder is packed. A proof keeps 100 MB of files at
most (as much for each shard of the whole suite, and each job of a split step); `avp proof` names the
files past it and the paths the step did not make. `avp proof <id> --artifacts <dir>` downloads them,
a folder per step (`<dir>/tests/coverage/index.html`), unpacked by the machine's `tar`; AVP Live links
each step's pack, a `.tar.gz` (`GET /repos/<repo>/proofs/<id>/artifacts?step=<name>`). A worker sends
a step's log and artifacts back with its result and keeps none. A secret a step prints reads `***`
in its log, as in its output; a file it writes is packed as written. The routes: `GET
/repos/<repo>/proofs/<id>` says for each step how many lines its log holds (`log`) and what its
artifacts hold (`artifacts`); `.../log?step=<name>&window=<n>` gives its lines, `n` of them from just
before the first failing one when `window` is set.

An agent reads a red proof with the MCP tool `avp_proof`: the steps with their durations, then 60
lines of the red step's log from just before where it first fails (the end of a test run is its
summary, rarely the cause), and the artifacts kept, for a person to download. `step` reads another
step, `lines` more or fewer.

## Secrets for tests

Integration tests need keys: a payment sandbox key, an API test token. AVP keeps them per repo, on
the server, and hands each to the steps that name it:

```sh
avp secret set STRIPE_KEY < stripe-test-key.txt   # or: printf %s "$KEY" | avp secret set STRIPE_KEY
avp secret list                                   # names and dates, never a value
avp secret rm STRIPE_KEY
```

The value is read on stdin, never as an argument (process lists and shell histories keep those),
without the newline a file or `echo` ends it with; at a terminal it is typed unseen. It is 7
characters or more, else it could not be masked. The server keeps it encrypted in its data folder
(`secrets.json`, sealed with `secrets.key`, both 0600): back `secrets.key` up with the rest, without
it the values are set again. Each value is sealed with XChaCha20-Poly1305 (the RustCrypto
`chacha20poly1305` crate), under a random 24-byte nonce of its own, with the repo and the name as
associated data: a value changed, or moved to another name or repo, does not open. Values an
earlier server sealed with its own blake3 construction are resealed this way when it starts. No route
returns a value, and `avp secret` has `--json` like the rest. An agent reads the names and dates
with the MCP tool `avp_secrets`, to tell a person which one a red step is missing.

```toml
[check]
secrets = ["STRIPE_KEY"]          # every step and the whole suite get it

[[check.steps]]
name = "integration"
run = "pnpm test:integration"
secrets = ["SENDGRID_TEST_KEY"]   # this step only

[[check.full_shards]]
name = "e2e"
run = "pnpm test:e2e"
secrets = ["BROWSER_TOKEN"]       # this shard only
```

A step gets only the secrets `[check] secrets` and its own `secrets` name, as variables, on the
server or on a worker: the server sends their values with the job a worker claims, and the worker
writes them nowhere. A step that names one not set goes red and says how to set it, rather than
running without it. What a step prints of a value reads `***` in all AVP keeps and shows: the proof
(`avp proof`, `avp land`), the whole suite, the events, AVP Live; each line of a value written on
several (a key) too. Printed changed (encoded, cut), it shows. The names a step never gets stay
refused here too (`AVP_TOKEN`, `GH_TOKEN`, `GITHUB_TOKEN`, `AWS_*`, `CLAUDE_*`, `ANTHROPIC_*`,
`OPENAI_*`), and so are `AVP_*` and what AVP gives every step (`PATH`, `HOME`, `CI`...). The events
`secret.set` and `secret.removed` say who changed which name.

## Proofs in a sandbox

A worker that runs the code of strangers (AVP Cloud, or a server shared by several teams) starts
with `AVP_SANDBOX=docker` (or `podman`): each job, its setup and its steps run in a container of
their own, removed with all it holds when the job ends. Without `AVP_SANDBOX`, steps run on the
machine as they always did: a team's own runners need nothing of this.

```sh
AVP_SANDBOX=docker AVP_SANDBOX_IMAGE=node:22-bookworm \
AVP_SANDBOX_CPUS=2 AVP_SANDBOX_MEMORY=4g AVP_SANDBOX_PIDS=1024 AVP_SANDBOX_DISK=20g \
AVP_SERVER=https://avp.example.com AVP_TOKEN=... avp worker --data /srv/avp/w1/data
```

What a job gets:

- Its folder, read-write, and nothing else of the machine: no other job's folder, not the worker's
  objects, its token or its variables. The repo's setup cache (`setup_links`, `node_modules`) and its
  home (cargo's registry, pnpm's store, corepack) are mounted too, never shared with another repo,
  and never the line's own: a task's jobs run on a copy of them of their own, kept for its next
  proofs, and only a green run of the whole suite on the line saves its copy as the line's. A slot's
  folder and its `keep` folders (`target/`) go to the next job only if it is the same task's, or the
  line's; else they are laid out anew from the line's. A red or unfinished proof never writes what
  a later proof trusts.
- A read-only root, a `/tmp` of its own (a tmpfs, `AVP_SANDBOX_DISK` in size), a user that is not
  root (the worker's own uid, or `AVP_SANDBOX_USER=uid:gid`), no capability, no new privilege.
- The image `[check] image` names in avp.toml, else the worker's `AVP_SANDBOX_IMAGE`. Its `PATH` and
  tools are the image's: the worker's `PATH`, `HOME` or `CARGO_TARGET_DIR` mean nothing there, and
  `AVP_PROOF_ENV` passes only what it lists.
- Limits: `AVP_SANDBOX_CPUS`, `AVP_SANDBOX_MEMORY` (swap included), `AVP_SANDBOX_PIDS`,
  `AVP_SANDBOX_DISK` (its folder, measured every 15 s, and its `/tmp`), and the job's time,
  `AVP_WORKER_RUN_S` (2400 s by default). The server's values come with each job it hands over and
  come first; the worker's fill what the server leaves unsaid. A step that hits one fails and says
  which: `sandbox: the step was killed (SIGKILL), most likely at the job's memory limit,
  AVP_SANDBOX_MEMORY=4g`.
- Its secrets (`[check] secrets`, a step's `secrets`) only in the steps that name them, as without a
  sandbox: passed to the container by name, their values never on a command line.
- Its services (`[[check.services]]`) in its own network: a service's container joins the job's
  container's network, so `localhost:{port}` reaches it from a step as on a machine, and nothing is
  published on the worker. `{port}` is the service's own port there (two services of one job each
  need their own). A service's image starts as it wants (a database starts as root), with only the
  capabilities a database needs (`CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `SETGID`, `SETUID`,
  `NET_BIND_SERVICE`), no new privilege, no folder of the machine, and the job's limits. A service's
  `options`, `volumes`, `privileged`, `cap_add`, `user` or `network` in avp.toml are refused.
- With `AVP_SANDBOX_RUNTIME=runsc`, the job and its services run under gVisor, a kernel of their own
  in front of the machine's; a worker asked for a runtime docker lacks does not start.
- The internet (installs need it), and nothing else: never the cloud's metadata (169.254.169.254),
  the private ranges (10/8, 172.16/12, 192.168/16, 100.64/10), the worker's machine, nor mail
  (TCP 25, 465, 587).

The network is the machine's to close, once, as root: each job's network is a bridge named `avpj`
and 11 characters, and these rules drop what leaves one for a private address or the machine
itself, DNS aside (docker's resolver answers inside the container, podman's on the bridge):

```sh
iptables -t mangle -N AVP-SANDBOX 2>/dev/null; iptables -t mangle -F AVP-SANDBOX
iptables -t mangle -A AVP-SANDBOX -p udp --dport 53 -j RETURN
iptables -t mangle -A AVP-SANDBOX -p tcp --dport 53 -j RETURN
iptables -t mangle -A AVP-SANDBOX -p tcp -m multiport --dports 25,465,587 -j DROP
for net in 169.254.0.0/16 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 127.0.0.0/8; do
  iptables -t mangle -A AVP-SANDBOX -d $net -j DROP
done
iptables -t mangle -C PREROUTING -i avpj+ -j AVP-SANDBOX 2>/dev/null || iptables -t mangle -I PREROUTING -i avpj+ -j AVP-SANDBOX
iptables -C INPUT -i avpj+ -j DROP 2>/dev/null || iptables -I INPUT -i avpj+ -j DROP
iptables -C INPUT -i avpj+ -p udp --dport 53 -j ACCEPT 2>/dev/null || iptables -I INPUT -i avpj+ -p udp --dport 53 -j ACCEPT
```

In `mangle PREROUTING` they come before docker's and podman's own chains, which neither rewrites.
The networks are made without IPv6. As it starts, a sandboxed worker removes the containers and
networks an earlier run of it left, then starts a job's container and tries 169.254.169.254:80 from
it (and each `host:port` of `AVP_SANDBOX_PROBE`, comma separated: the server's private address); if
one answers, or the image has neither curl nor bash to try, it does not start. Nor does it start
without `AVP_SANDBOX_IMAGE`, as root without `AVP_SANDBOX_USER`, or when docker does not answer.
A server whose proofs are strangers' code says so with `AVP_SANDBOX=docker` itself: it hands them to
sandboxed workers only, and never proves one on its own machine (a proof no worker finished in time
is red). `tests/sandbox.sh`, run on a worker (Linux, docker, a user of the docker group), proves that
a job cannot read another's folder, cannot reach 169.254.169.254, leaves nothing a later job finds,
is stopped alone past its disk or its time, and leaves no container. docs/internal/SECURITY-AUDIT.md
("Proof isolation") is the threat model.

A worker that runs in a container itself (AVP Cloud's, `deploy/aws/files/scripts/worker-up.sh`)
reaches the machine's docker through its socket, and has its data folder mounted at the same path,
since the jobs' mounts name the machine's paths.

## Rollback

`avp rollback <env>` (`POST /repos/<repo>/envs/<env>/rollback`) takes an environment back to the
position it served before the one it serves now, through its deploy as `avp promote` does, and
answers as it does, once a `run` deploy is over.
It is recorded as a rollback in the environment's history: its `env.promoted` and `env.moved` events
say `"rollback": true` and the position it came `from`. A rollback is what an emergency needs at
once: the full suite and `after` are not asked again (that position passed them to be served), the
`approvers` are. A second rollback takes the environment back where the first one found it.

## Notifications

```toml
[notify]
webhooks = ["$AVP_NOTIFY_SLACK", "https://hooks.internal.example/avp"]
```

AVP posts a short JSON to each webhook when the full suite is red (on its retry too), a position is
reverted (by AVP, or by the landing of a person's `avp revert`), a task waits for a person's
approval, a deploy is done, failed or stalled (an environment with no deploy moves without a word):

```json
{"text": "app: the full suite is red on position 12 (Add Apple Pay), on its retry too. `avp proof proof_01...` says why.",
 "repo": "app", "event": "line.red", "position": 12, "task": "task_01...", "proof": "proof_01..."}
```

`text` is what Slack shows (Mattermost and Google Chat read it too, Discord at its `/slack` URL);
`event` is the kind of AVP event (`line.red`, `line.reverted`, `task.landed`,
`task.awaiting_approval`, `env.moved`, `env.failed`, `budget.exceeded`, `worker.outdated`), with `env` for the last two, and for
`line.reverted` `by` (the revert's position) and `shard` (the one that was red). Each post is tried
4 times over half a minute, on a thread of its own: a webhook that does not answer never holds the
line. A task that waits for a person is told once per proof, however many times its agent lands
again.

A webhook's URL often carries its token (a Slack URL is one). avp.toml is read by every task, the
mirror's git and AVP Live: put the URL in the server's environment instead, in a variable whose
name starts with `AVP_NOTIFY_`, and name that variable in avp.toml (`"$AVP_NOTIFY_SLACK"`); avp.toml
reaches no other variable. No proof's step sees it (no `AVP_*` does), it is in no event, and the
server's log names only the host of a webhook that failed.

## Scheduled suites

```toml
[[check.schedule]]
at = "02:00"          # UTC, every day
shards = ["e2e"]      # of [[check.full_shards]] (`full` for `full`); none: all of them
```

At that time AVP runs the full suite, or the shards named, on the head of the line, whatever landed:
what a nightly CI run catches (a date, a dependency, a service that changed under a green line). A
`line.scheduled` event says it started. It runs as any full suite does, its red shards once more,
and a red is the position's, as `line.red` (with `"scheduled": "02:00"`) and as a notification.
Some of the shards green say nothing of the whole: the position's full suite stays what it was. It
runs once a day, within the hour after `at`: a server down at that minute runs it once back, within
the hour.

## Your CI, as avp.toml

`avp import-ci` reads the CI a team already has, `.github/workflows/*.yml` and `.gitlab-ci.yml`,
and proposes the avp.toml that does its work:

```sh
avp import-ci            # prints it, then what it could not translate (--json for an agent)
avp import-ci --write    # writes avp.toml, or avp.imported.toml beside the one there is
avp import-ci --keep-github   # GitHub's deploy workflows stay there, dispatched by the bridge
```

- Each job a push or a pull request runs becomes a `[[check.full_shards]]`: its commands, its
  `services:` as `[[check.services]]` (a URL that named `localhost:5432` names the port AVP picks,
  `{port}`), its matrix as the shard's `matrix` where its commands read the value
  (`${{ matrix.shard }}` becomes `${MATRIX_SHARD}`). A matrix that only sets up the runner (a Node
  or Python version) runs once, on the machine that proves.
- From those jobs, the install becomes the setup, and the typecheck, the lint and the tests the
  proof, as `avp up` would write them: vitest and jest run the tests related to the task's files,
  Python tools run from the setup's virtualenv. End-to-end tests stay in the full suite. A command
  that only makes a folder or moves files (`mkdir -p test-out`) is no check, whatever its words.
- A check a job runs in `docker run` (runners with docker and nothing else) is a check too, by
  what the container runs (`sh -c "...; cargo test"`, a variable of the job such as `$FE_CMD`
  read for its value). The proof runs the CI's own `docker run`, with the variables it reads,
  without the `| tee` into a log folder of the job and without a network the job made for
  containers of its own: those are listed, to declare as `[[check.services]]`. The images go in
  the list at the top, and the machines that prove need docker (AVP Cloud's sandbox has none).
- GitLab's `rules: changes` (or `only: changes`) become the shard's `inputs`
  ([above](#your-checks-your-environments)): a green run stands until one of those paths changes.
  `{a,b}` is read, a pattern no file of the repo matches is left out and listed. What GitLab
  does that avp.toml has no place for is listed with the jobs that do it: runner `tags`, `needs`
  and their artifacts, `artifacts`, `resource_group`, `timeout`, `retry`, `cache`, `when:
  always`. A `.post` job and a `when: on_failure` one are left out: AVP tells a red suite itself.
- A deploy job (an `environment:`, or a name that says deploy) becomes `[envs.<name>]` with a `run`
  deploy AVP carries out itself: the job's shell steps in order, after those of the jobs it
  `needs`, a step with its own `working-directory` or `env` in a subshell, `${{ github.sha }}` (or
  a `sha` input) as `{git}`. The checkout, a runtime's setup and the caches need nothing there. A
  deploy job that uses another action (`aws-actions/configure-aws-credentials`, say) only GitHub
  runs it: it stays a `github_workflow` AVP's bridge dispatches with the promoted commit as its `sha`
  input, and the list names the action. `--keep-github` keeps every GitHub deploy so. A GitLab
  job's commands become a `run` deploy. One that ran on every push follows the full suite;
  production comes after staging.
- What a job reads that the CI keeps (`secrets.X` and `vars.X` on GitHub, a CI/CD variable on
  GitLab) becomes `secrets = ["X"]` on the shard and the step that read it
  ([Secrets for tests](#secrets-for-tests)). The values stay in the CI: what it prints ends with the
  `avp secret set X` a person runs once for each, the value on stdin (`secrets` in `--json`). A
  deploy's stay the server's (`AVP_DEPLOY_ENV`).
- A schedule (GitHub's `on.schedule`, GitLab's `only: schedules` or a rule on
  `$CI_PIPELINE_SOURCE == "schedule"`) becomes a `[[check.schedule]]` at the cron's hour and minute,
  UTC, with the shards of that workflow ([Scheduled suites](#scheduled-suites)). A schedule runs
  once a day, every day: a cron of several times a day, or of some days only, becomes its first time
  of the day, every day, and is listed. GitLab keeps a schedule's time out of the file: `at` is
  04:00, its every-day preset, until you put yours. A job that ran only on a clock is a shard like
  any other, run after each batch of landings too: listed as well.
- `actions/checkout`, `actions/setup-node`, `-python`, `-go`, `-java` and the caches have their
  AVP equivalent: the versions they set up are listed at the top of the file, for the machines that
  prove. Any other action, a GitLab `include`, a name a step never gets (`GITHUB_TOKEN`, `AWS_*`)
  is listed under "Not translated", one line each with what to do.

What it prints is an avp.toml as it stands, the list and the `avp secret set` lines in comments
after it. It writes over no file. `avp up` mentions it when the repo has a CI.

## AVP and a merge queue

A merge queue (GitHub merge queue, Bors, Mergify) and AVP want the same thing: a trunk that stays
green when many people land at once. They get there differently.

What a merge queue does well:

- It works with what you have: branches, pull requests, your CI as it is, human review.
- It tests the exact result of merging, one pull request on top of the next, so two green pull
  requests cannot make a red trunk.
- It runs your whole CI on each one. That is slower, and it is also the most complete check.
- It is a product people know, with support, and it does not ask a team to change how it works.

What AVP does differently:

- A task is proven in seconds, on the exact head of the line, while the agent is still writing:
  the proof starts as soon as the agent asks, and only the typecheck and the tests related to the
  change run (`[check]`). The whole suite runs once per batch of landings, after them.
- If the line moved under a task, AVP replays the task on the new head, and proves it again when
  it must. A rebase conflict is rare: only a change to the same lines of the same file ends in
  markers, which the agent settles, then lands again.
- There is no branch and no pull request. A task is a folder, a goal and a proof.
- Agents get an API made for them: the MCP server (`avp_open`, `avp_check`, `avp_land`,
  `avp_wait`, `avp_why`, and more), not a web page made for people.

The price: a proof is not the whole suite. A break the related tests miss is caught by the next
batch run, not before the landing. A merge queue that runs everything catches it first, but takes
minutes per pull request. Choose by what you want to wait for.

## Releases, hotfixes and long work

AVP keeps one line, the trunk. There is no release branch and no maintenance branch.

**A release** is a tag: `avp tag v1.2 41` names position 41 (Bisect, pick, tags, below). The
mirror writes every position as a git commit, with the trailers `AVP-Position` and `AVP-Task`, and
each tag as a git tag on its position's commit: a workflow keyed on tags builds the release as it
did. `avp show <position>` prints the commit of a position, once the mirror has written it. To
serve a position, `avp promote production v1.2` (or the position's number) moves an environment to
it: it needs a green full suite on that position, and `after` and `approvers` in `avp.toml` apply.

**A hotfix** is a task on the line. Open it, fix, land it: it is proven like any other task.
Then promote it, as above. Two things to know. The line is linear, so a hotfix carries every
landing before it: it cannot be cut from an older release. And the whole suite must be green on
its position before `avp promote` accepts it. In an emergency, `avp promote <env> <position>
--force` skips the full suite and the `after` rule; it does not skip `approvers`. `avp rollback
<env>` takes an environment back to what it served before, the same way.

**Long work** is a stack of tasks. A task is made for minutes; work that takes days is several
tasks, each one building on the one under it before that one lands, each proven on its own:

```sh
avp open --goal "Parser: the new syntax tree"                           # task_01k8...
avp open -C ../editor --goal "Editor reads the new tree" --on task_01k8   # another folder
avp land --stack                                                          # from ../editor
```

`--on` takes an open task's id, or the start of one. The new task stands on that task's work as it
is now, not on the head of the line: its folder holds both, and its writes go on top. It lands only
after the task under it: `avp land` answers `stacked` while that one is open, and `avp land --stack`
lands the whole stack, the bottom task first, each one proven on the head the one under it just
made. It lands what the server holds of each: changes still unsent in their folders stay there. The
first task that does not land stops the stack and the answer says which one and why; what landed
under it stays landed. A stack is as tall as the work needs.

When the task under it changes (its agent writes more, or it is replayed on a line that moved),
`avp refresh` replays the stacked task on its latest: its own changes merged on top, markers where
both changed the same lines, as a landing replays a task on the line. Once the task under it has
landed, the stacked task is a task like another: its land replays it on the head.

If the task under it is abandoned, or lands and is reverted, the stacked task stays open: it lands
its own changes without that work, and proves them again. Its agent hears of it
(`task.parent_abandoned`, `task.parent_reverted` in `avp events`, a line in `avp status`), and `avp
refresh` lays it out; what needed that work goes red until it comes back.

A stack shares its leases: a stacked task writes the files the task under it holds, under
`--policy strict` too, and takes nothing from it. `avp tasks` lists each stack together, a stacked
task right under the one it builds on, and so does AVP Live. Agents have `avp_open` with `on`,
`avp_land` with `stack`, and `avp_refresh`. `avp wait --task <id>` is for the other case: a task that
needs another's work on the line, without building on it before it lands.

**Waiting.** A red proof that comes from teammates' work not on the line yet is fixed by waiting,
not by editing: `avp land` lists the other open tasks, and names first the one that holds a file
the proof fails on. `avp wait --task <id>` (or `--path <file>`, as many as needed; `avp_wait` for
agents) blocks until those tasks have landed and those paths are on the line, then brings them into
the folder: land again.

**Tasks that need each other** land together. When the Customers tests need Invoices and the
Invoices tests need Customers, each proof is red alone, and each agent waiting on the other would
wait forever. The server knows who waits on whom while `avp wait` runs: when the task waited on
waits on the waiter in turn, or is red on a file the waiter holds, the wait answers at once, at any
length of cycle (A waits on B, B on C, C on A):

```sh
avp wait --task task_01k8...
# cycle: this task and task task_01k8... need each other (...): none lands alone, and waiting changes nothing.
# Land them together, proven as one position: `avp land --with task_01k8...` (avp_land with `with`). ...
avp land --with task_01k8...        # --with again for each other task of the cycle
```

`avp land --with <task>` merges this task's writes and those of each named open task (what the
server holds of each) on the head of the line, and proves them as one candidate. Green, they land
as one position, whose goal names every task, and each task is landed at it: its agent's `avp
land`, `avp wait` and `avp status` say so, and its folder becomes the line. A conflict or a red
lands nothing and changes no task: the answer says whose files are at fault, and each agent fixes
its own. A stacked task lands with the tasks under it. Both agents are told the cycle; whichever
lands first lands both, and the other's land says where. `avp wait --json` gives the cycle and the
command (`state`, `cycle`, `land`); agents have `avp_land` with `with`.

Work that already lives in a git branch comes in by its pull request. Run, from a checkout:

```sh
avp import-pr 123 --repo my-project --land
```

`import-pr` merges the change three-way onto the git commit of the task's base position, proves
it, and with `--land` lands it and closes the pull request with its position. Without `--land`
it stays an open task. If it conflicts with the line, the task is abandoned and the files are
named: merge the line into the branch, then import again. It needs `GH_TOKEN` and a mirror that
has written the base position. To take every pull request as it comes, see
[Git keeps coming in](#git-keeps-coming-in).

## Git keeps coming in

A team moves over in days, not at once. Meanwhile commits still reach `main` by Git (someone not
switched yet, a merge on GitHub), and pull requests keep coming (Dependabot, Renovate, outside
contributors). The server brings both into the line by itself when `avp.toml` says so:

```toml
[git]
remote = "https://github.com/acme/shop"   # the Git repo the server fetches from
follow = "main"                           # each new commit of main becomes a task
pull_requests = true                      # each open pull request too ("land": landed when green)
every = 60                                # seconds between two looks, the default
```

Nothing else has to run. The server keeps a clone of its own under its data folder. A private
repo on GitHub over https is fetched with `GH_TOKEN` from the server's environment, given to git in
its environment only; pull requests need `GH_TOKEN` in any case, to read, comment and close them.
Each change of what the follow does is a line in the server's log (`git shop: ...`).

**Commits.** Each first-parent commit of `main` the line does not have yet, oldest first, becomes a
task on the head, opened as the commit's author (its email) through the agent `git`, its subject as
the goal. Its change against its parent is merged three-way onto the head, as a landing merges: what
the line changed meanwhile stays. Then it is proven and landed like any task. A commit the line was
imported from, or one the mirror wrote, is never taken back in. When the line has not moved since
the commit's parent, the new position is that very commit: the mirror goes on from it.

A commit that does not land (a red proof, a conflict, `avp.toml` or a guarded path waiting for a
person) leaves its task open, and the commits after it wait for it: they build on it. `avp tasks`
shows it, through `git`. To settle it, run `avp import-git shop` from a checkout: it lays the waiting
task out under `~/avp` (or `--views`). Fix it there and `avp land`, or `avp abandon` to leave the
commit out. The next commits then come in.

**Pull requests.** Each open pull request that is not a draft becomes a task, as `avp import-pr`
makes one, and comes in again once updated (its earlier task, still open, is dropped). With
`pull_requests = "land"`, the green ones land at once. Otherwise they wait for a person: `avp
approve <task>` lands a green one. Once its task lands, the pull request gets the position as a
comment and is closed.

**The mirror.** When `main` got commits by Git that the line has taken in (landed, or left out by a
person), the mirror's next commit on `main` merges them: its push stays a fast-forward, and `main`
keeps its own history. Mirroring on `main` while following it is how a team keeps both ways open
during the move (MIGRATE.md, step 3). A commit not taken in yet still makes the push refuse
(`mirror.blocked`) until the follow brings it in.

The same from a checkout, without the server doing it:

```sh
avp import-git shop                          # once: the commits of HEAD the line does not have
avp import-git shop --follow main            # again and again: main fetched from origin every 60 s
avp import-pr --repo shop --follow           # open pull requests as they come (--land: landed when green)
```

On a server that names who is asking (`AVP_TOKEN`, a proxy), a task opened from a checkout is that
person's: only the server's own follow opens them as the commits' authors. `--json` gives an agent
each commit, its task and what became of it; `avp import-git` exits 2 when one is left open.

### `git push` lands

A person who still works with git pushes to the server as to GitHub, and the push is a landing:

```sh
git remote add avp https://<server>/acme/shop.git
git push avp main                    # main only: there are no branches (`git push avp feature:main` lands a branch's work)
```

The pushed commits go into a scratch repo; their tree, against the position the push started
from, becomes a task (its goal the last commit's message, its author the person who pushes, the
agent `git-push`), proven and landed as `avp land` does. git shows the proof under `remote:`. Green:
the push succeeds and prints the position and its URL, and the position's commit is the pushed
one (nothing to pull). Behind the head, it is replayed on it as any task is; `git pull` then
brings the position's commit. Red or in conflict: the push is refused with what failed, nothing
lands; fix, commit, push again. A push touching a guarded path waits for an approval: the refusal
names the task (`avp approve <task>`). Only the repo's writers push. A push to a repo that does
not exist yet, in your space or an organization of yours, creates it with its history imported,
one position per first-parent commit, as `avp import` does.

## A team server

A team server is the same avp on a machine the team reaches, with a key, and workers on your own
runners when one machine is not enough:

```sh
export AVP_TOKEN=$(openssl rand -hex 20)   # the server's key: without it, it listens on 127.0.0.1 alone
AVP_WORKERS=1 avp serve --listen 0.0.0.0:7117 --data /srv/avp   # a proxy in front gives it TLS
AVP_SERVER=https://avp.example.com AVP_TOKEN=... avp worker      # on each runner, one per proof at once
```

A worker is any machine with the project's tools that reaches the server: it claims a proof or a
shard of the full suite, runs its steps with the same code the server would, and sends them back;
one no worker claims in time, the server runs itself. Without `AVP_WORKERS=1` the server proves
everything itself. Give workers the server's `AVP_TOKEN` or an admin's own (below): a job carries
the secrets its steps name.

A worker says its version when it claims. The server hands no proof to a worker that says none (one
from before workers said it) nor to one more than a release line behind its own (a 0.7 server takes
0.6 and 0.7 workers, so a rolling upgrade goes on): the claim answers why, and the worker prints it.
A worker that reads a repo's avp.toml as unknown where the server reads it (a setting newer than
the worker) gives the proof back to another worker, or the server, rather than turning it red; from
then on, workers of that version get none of that repo's proofs (`worker.outdated`, to the
webhooks too). `avp stats` lists the versions of the workers that claimed in its window, with the
claims refused. Upgrade workers with the server: the same image, or install.sh.

Everyone runs `avp up` in their own checkout with `AVP_SERVER` set to the team's server, a plain
address, and the secret in `AVP_TOKEN`: their own token on a server with accounts (below), or the
server's one token with their name in `AVP_USER` (or `AVP_PERSON`). The client sends them as a
header, so the secret never sits in a URL that ends up in configs and logs. A name and password in
the URL still work. The repo is
already there and so is `avp.toml`: `avp up` only wires the coding agents it finds, and starts no
mirror, since the server mirrors its own line (`--mirror` to run one from a checkout anyway).

**People, tokens and roles.** A server without accounts trusts whoever reaches it: one token for
everyone, or a proxy that authenticates. To know who did what and limit who may do what, give each
person an account. The first `avp user add`, from the server's own machine or with its
`AVP_TOKEN`, turns accounts on:

```sh
avp user add ada --email ada@example.com --github ada-l  # the first person: an admin of the server
avp user add bob                         # prints bob's first token, once: hand it over
avp user role bob write --repo shop      # read, write, admin, or none
avp user list                            # the people, their roles, their tokens
avp user log                             # every change of people, tokens and roles: what, who, when
```

Each person then puts their own token in `AVP_TOKEN`. The person on a task, an approval or a
promotion is the token's, whatever `AVP_PERSON` says, and a request that carries no person's token
is refused.

```sh
avp token create --name laptop --expires 90d  # shown once, kept hashed: it goes in AVP_TOKEN
avp token list                                # yours that work: when each ends, when it was last used
avp token revoke tok_01...                    # stops it at once
avp whoami                                    # who the server takes you for, and your roles
```

| Role | May |
|---|---|
| `read` | read the line: `log`, `show`, `why`, `blame`, `envs`, `tasks`, AVP Live |
| `write` | that, and open, check and land tasks, approve or refuse one |
| `admin` | that, and guards, the landing rule, environments, secrets, the repo's roles |

A repo you have no role on answers as one that does not exist; whoever creates a repo is its
admin. An admin of the server (`--admin`, or `avp user admin <name>`) has every right:
the people, every repo, the workers (a worker's job carries the secrets its steps name). Promoting
and rolling back go per environment, in avp.toml:

```toml
[envs.production]
after = "staging"
promoters = ["ada", "bob"]   # the same list as `approvers`: their promotion is the approval
```

The people listed promote and roll back that environment whatever their role on the repo; an
environment that lists nobody is promoted by the repo's admins.

`AVP_TOKEN` on the server stays its own key, with every right: give it to its machines (workers, a
mirror), not to people. A request from the server's own machine (127.0.0.1, through no proxy) has
every right too: the way back in when the last admin's token is lost. A proxy in front keeps TLS
but drops its own password, since the token travels in the same header. Every change of people,
tokens and roles is an event: `user.added`, `user.removed`, `user.admin`, `token.created`,
`token.revoked` (`avp user log`), and `role.set` in the repo's events.

AVP Live asks a person to sign in on a server with accounts: with a token of theirs (the page keeps
a session of its own for 14 days, until Sign out), or with GitHub when the server has an OAuth app:
`AVP_GITHUB_CLIENT_ID` and `AVP_GITHUB_CLIENT_SECRET` in its environment, and
`https://<server>/auth/github/callback` as the app's callback URL. A GitHub login signs in the person
added with `--github <login>`.

## The website

The server serves a website of its own, from ui/ compiled into the binary: open its address in a
browser (`http://127.0.0.1:7117/` for `avp up`'s). On a server with accounts it asks a person to
sign up or sign in (email and password, GitHub, or a token), then shows:

| Page | What it shows |
|---|---|
| `/` | your organizations and repos; with none yet, the three commands (install, login, `avp up`) with this server filled in, as `/new` does |
| `/o/<org>` | an organization's repos, members and invitations, its plan, its proof minutes this month against the cap |
| `/r/<repo>` | the code at the head (`?at=<position>` for another), a file, its blame (`?view=blame`) and its history; a line number says why it is what it is |
| `/r/<repo>/line`, `/r/<repo>/p/<n>` | the line, and a position: goal, person, agent, proof, diff |
| `/r/<repo>/tasks`, `/r/<repo>/proofs` | open tasks, and the proofs with their steps, logs and timing |
| `/r/<repo>/envs`, `/r/<repo>/settings` | environments and deploys; roles, guarded paths, secrets' names, checks, the `git clone` URL |
| `/settings` | your roles and your tokens: make one for each machine, revoke one |

Every page reads the same routes the CLI and the agents do, behind the same gate: what a page shows,
`avp log`, `avp show`, `avp blame`, `avp why` and `avp tasks` say too, with `--json`. The site shows
the line and adds no verbs; AVP Live (`/live`) still shows it as it moves. A brand's design replaces
the one block of `--avp-*` tokens at the top of ui/site.css, nothing else.

## AVP Cloud: organizations and plans

`AVP_CLOUD=1` makes one server host many organizations that do not know each other: anyone may
make an account, an organization holds its repos and its members, and its plan says how many proof
minutes a month its repos may use. A team server without `AVP_CLOUD=1` has none of this and works as
in [A team server](#a-team-server).

```sh
AVP_CLOUD=1 AVP_SIGNUP=open AVP_TOKEN=... AVP_WORKERS=1 avp serve --listen 0.0.0.0:7117 --data /srv/avp
avp user add ops --admin           # from the server's own machine: an admin, before anyone signs up
```

**Accounts.** With `AVP_SIGNUP=open`, anyone signs up with a name, an email and a password (kept as
argon2id, 10 characters at least), or with GitHub when the server has an OAuth app (the GitHub login
becomes the account's name). One who signs up is never an admin of the server. An address may sign
up 5 times an hour and try 10 sign-ins in 10 minutes, then gets 429. Email addresses are not
verified yet: an invitation by email goes to whoever signed up with that address, so invite by name
where it matters.

```sh
avp user signup ada --email ada@example.com   # the password on stdin, or typed unseen: prints a token
avp user login ada                            # name or email, and the password: a token of 90 days
```

**Organizations.** A repo is its creator's own until they bring it into an organization; either way
it is private, reached only by those with a role on it. An org role gives the role on every repo of
the organization (`member`: write, `admin` and `owner`: admin), unless a role given on the repo
itself (`avp user role`) says otherwise.

```sh
avp org create acme                  # you are its owner, on the free plan
avp org invite acme bob              # by name or by email; --role member|admin|owner
avp org invites                      # bob: the invitations waiting for him
avp org accept inv_01...             # bob joins (--decline refuses)
avp org repo acme shop               # an admin of both brings the repo in: ada/shop becomes acme/shop
avp up --org acme                    # from a checkout: the repo acme/<folder name>, created there
avp org role acme bob admin          # member, admin, owner, or none (out)
avp org show acme                    # plan, members, repos, invitations unanswered
avp org log acme                     # every change: members, invitations, plan, repos
```

Only an owner makes an owner, and an organization keeps one at least. An organization's name is no
person's: a repo's space is named by one or the other, and a repo is said `<space>/<name>`, as on
GitHub. Its name is unique in its space alone: ada and bob may each have a `hello` (`ada/hello`,
`bob/hello`), and a second `hello` in one organization is refused (`acme/hello already exists`).
`--repo acme/shop`, `avp clone acme/shop`, `git clone https://<server>/acme/shop.git` and the routes
(`/repos/acme/shop/...`) all take that form, or the repo's id; a name alone is the person's repo of
that name when they have one, else the answer lists theirs to choose from. A view remembers the id.
A team server without `AVP_CLOUD=1` has no spaces: its repos keep their bare names, unique on it. A person sees, lists and reaches only the
repos and organizations they belong to, the rest answers as missing; objects too: one store holds
every organization's, and a hash known is no right to read one (a repo gives the objects it was
sent, its tasks wrote, or its line holds). The workers' queue (`/work`) is a server admin's.

**Plans and proof minutes.** An organization is on `free`, `team` or `enterprise`; a server admin
changes it (`avp org plan acme team`). Each calendar month (UTC), AVP meters the machine time of
every proof and full suite of the space's repos, as `avp stats` counts it: an organization's, or a
person's own space. `free` stops at `AVP_FREE_MINUTES` (2000 unless set): past it, a new proof
(`avp check`, `avp land`, `avp full`) is refused with 402 and what to do, the month's usage and cap
in the message, until the month ends or the plan changes. `avp status` says it while it lasts, so
landing never waits silently.

```sh
avp org usage acme      # the month's minutes, of proofs and of full suites, the cap, the seats
avp org usage           # the space of this view's repo
avp stats               # its last line: the same month and cap
```

Every change is an event: `org.created`, `org.member`, `org.invited`, `org.joined`, `org.declined`,
`org.plan`, `org.repo`, `user.password` (`avp org log`, and every organization's in `avp user log`).
The routes and their JSON, for a web page or an agent: [API.md](API.md).

**A repo's settings.** Its admins' (a server admin's too): the settings page of the website, `avp
repo ...` (`--json` for a script) and the `avp_repo` tool for an agent do the same through the same
routes, and each answer says what changed and what to do next. The server checks the role on every
one.

```sh
avp repo show                         # who reaches it, the tokens that do, what guards it
avp repo invite bob --role write      # by name or email, at once (they signed up); read|write|admin
avp repo role bob read                # change it; `avp repo rm bob` takes it away (the last admin stays)
avp repo token create --name ci --role read --expires 90d   # this repo alone, shown once
avp repo token revoke tok_01...
avp repo rename store                 # the old name keeps answering, `git clone` included
avp repo describe "The shop's API"
avp repo visibility public            # anyone reads and clones it; nobody writes without a role
avp repo transfer acme                # to your own space or an organization you administer
avp repo archive                      # read-only: tasks are refused, saying so; --off undoes it
avp repo delete --confirm shop        # missing at once, data gone after 7 days
avp repo restore                      # within those 7 days
avp repo log                          # who changed a setting, a role, a token, a guard, when
```

A token made for a repo reaches that repo alone, to read or to write and never beyond its person's
role there: it never changes settings nor approves a guarded change, which stay a person's. Its
person losing the role stops it too. Guarded paths, avp.toml always among them, are shown read-only
with who approves them (a person with write or admin).

## Diff, clone, save points

```sh
avp diff                     # what this task changes against the position it stands on
avp diff --head src/         # against the head of the line, only what is under src/
avp diff --stat              # each file with the lines it adds and removes
avp diff 41 42               # from position 41 to 42; `avp diff 41`: from 41 to this task
avp clone https://avp.example.com/shop   # the head in a new folder, on a machine with no checkout
avp clone acme/shop                      # AVP Cloud: the repo shop of acme, on the server logged in to
avp save "parser done, tests green"      # a save point in the task
avp saves                                # its save points
avp undo --to 1                          # back to one, or forward, by number or message
```

`avp diff` sends what the folder changed first, then prints the task's change as git prints a diff,
colored on a terminal (`git apply` takes it as it is): against the position the task stands on, or
with `--head` against the head of the line, where what landed since shows too, reversed. Paths after
the positions keep those files only (a folder: what is under it). `--stat` gives each file with its
lines added and removed, `--json` the files, their counts and their diffs. The MCP tool `avp_diff`
gives an agent the same diff, compact: one line of context, cut past 400 lines with the way to ask
for the rest.

`avp clone <server>/<repo> [dir]` (or `--server` and `--repo`) is for a machine with no git checkout
of the repo: a new laptop, a container, the sandbox an agent runs in. It lays the head out in a new
folder (the repo's name by default), makes it a view, and wires the coding agents it finds as `avp
up` wires a checkout. The files that takes (`.cursor/mcp.json`, `AGENTS.md`...) are named in
`.avp/exclude`, never sent as a task's writes, and `AVP_TOKEN` is kept outside the folder as `avp up`
keeps it. Then start an agent there, or `avp open`: the task opens in that folder.

A save point names a state of a task while it works. `avp save "<message>"` sends the folder's
changes, then numbers the state (1, 2, 3, with the sequence number of its last write); `avp saves`
lists them, `avp status` too. `avp undo --to <number or message>` takes the task to one, back or
forward: each file as the save had it, written again, and a file the save had not changed back to
the base. Nothing leaves the journal, so later saves stay reachable. When the task was replayed on
the line since (`avp refresh`, a land that met a conflict), the save is replayed too: its changes
merged with the line's, markers where both changed the same lines. Save points are kept with the
task and never land: the line gets the task whole. Agents have `avp_save`, and `avp_undo` with
`save`. They need the server, which keeps them: offline, `avp undo --path` and `avp undo` still work.

## Bisect, pick, tags

```sh
avp bisect --check "cargo test parser"      # the first position the check fails on
avp bisect --check "pnpm vitest run src/price.test.ts" --good 120 --bad 140
avp pick 42                                 # position 42's change, into the open task
avp tag v1.2                                # names the head; `avp tag v1.2 41` names position 41
avp tag -f v1.2 43                          # moves the name; `avp tag -d v1.2` deletes it
avp tags                                    # the tags, newest position first
avp promote production v1.2
```

`avp bisect` finds the position that broke something, as `git bisect run` does. The check is a
command, run by `sh -c` in a scratch folder of its own (under `$TMPDIR`), where each position is laid
out as a fresh checkout would hold it, with `$AVP_BISECT_POSITION` set: exit 0 says the position is
good, any other exit bad. It checks `--bad` first (the head by default), then `--good` (by default
the newest position below whose full suite is green, else 0; when the check fails there, position
0), then halves the positions in between, as AVP's own revert of a red full suite does, and names
the first bad one: its goal, its task, person and agent, its proof, the check's last lines. What the
ignore rules hide (a `target/`, a `node_modules/`) stays from one position to the next, so each
build starts warm; whatever else the check wrote is gone before the next. The folder is left on the
first bad position, to look at. A check that passes on the bad end, or fails on the good one, blames
nobody and says so. `--json` adds each position checked with its exit and time; agents have the MCP
tool `avp_bisect`.

`avp pick <position>` brings a position's change into the open task, as `git cherry-pick` does,
three ways, as a replay merges: a file the task holds as it was before the position takes the
position's version, one changed since gets the change merged in, and where both changed the same
lines it is laid out with conflict markers to settle, as after a replay. A file deleted on one side,
or binary, keeps the task's version and is named. It is how a change AVP took back
(`line.reverted`) comes back on the head with its fix: open a task, `avp pick 42`, fix, `avp land`,
proven like any other. What the folder changed is sent first, and the task's tree is laid out after.
Agents have `avp_pick`.

A tag names a position of the line: `avp tag v1.2` the head, `avp tag v1.2 41` position 41. A name
given stays where it is unless `-f` moves it; `-d` deletes it. A name is one git takes as a tag
(letters, digits, `.`, `_`, `-`, `/`, `+`), never a number alone, which reads as a position. `avp
log` shows each position's tags as `git log --decorate` does, `(tag: v1.2)`, AVP Live beside its
goal, and `avp promote <env> v1.2` promotes the position a tag names. The events `line.tagged` and
`line.untagged` say who named or deleted what; the routes are `GET` and `POST
/repos/<repo>/tags` (`{"name", "position", "force"}`) and `POST /repos/<repo>/tags/remove`.

The mirror writes each tag as a git tag on its position's commit, and pushes it after the branch,
so a release workflow keyed on tags (`on: push: tags: ['v*']`) runs as it did. A tag moved or
deleted on the line is moved or deleted in git on the next pass, from the commit AVP wrote it on
only (a push with `--force-with-lease`): a git tag of that name AVP did not write is left as it is,
and the mirror's output says so. The server remembers where each tag was written: a pass with
nothing new does nothing to git's tags.

## Measure it

`avp stats` prints a team's numbers on AVP over a window (the last 7 days by default), in the
README's words; `--json` gives them as JSON:

```sh
avp stats --since 48h          # or 7d, 2026-10-25, an RFC3339 time; --until the same way
avp stats --since 2026-10-25 --until 2026-10-27 --github acme/shop --before 2026-10-22..2026-10-24
```

What it reads, the server already records: each landing's time from its task's opening to the line
(to `main`), to the first full suite verdict on it or a later position, and to each environment
that serves it (to staging), median and p90; how long a task's proof takes (checking one change);
the machine minutes of proofs and full suites, on the server and on workers alike (a split step
counts each of its shares, a shard that ran twice counts twice); red proofs, tasks replayed
because the line moved and the conflicts handed back, red full suites, flaky reruns, reverts;
landings per agent and per person.

With `--github owner/name --before <from>..<to>` (`2026-10-22..2026-10-24` is the 22nd and the
23rd), it reads the window before AVP from GitHub's API with `GH_TOKEN`, which it never prints: the
pull requests merged in it (count, opened to merged median and p90), the job minutes of its Actions
runs (reruns included), and the share of runs of a workflow whose name or file says "deploy" that
were cancelled. Both columns come side by side, as the README's table; when the two windows do not
last as long, "more" and "less" compare per day. `--save` keeps that before on the server (its
numbers, never the token; a new save replaces it): AVP Live's Overview and Stats compare to it,
labeled "before AVP", `avp stats` adds it as a last row, and `GET /repos/{repo}/before` reads it.
Without it, AVP Live compares to the same window just before.

### Budgets

What was made fast stays fast only if someone hears when it is no longer. `[budget]` sets what must
hold, each a median over a day:

```toml
[budget]
proof_s = 60                  # a task's proof, end to end (its wait for a machine included)
to_staging_s = 300            # a landing to staging serving it: to_<env>_s for any environment
full_s = 400                  # a landing to its full suite's verdict
machine_min_per_landing = 2   # the proofs' and full suites' machine minutes over the landings
```

The server measures them every 10 minutes from what it records anyway. A budget over raises
`budget.exceeded` (to the webhooks of `[notify]` too) once a day, not at every landing, with its
figure and the part of the chain that grew most against the week before: the wait for a machine,
the setup, a step, a shard of the full suite, the full suite, the promotion after it, the deploy.
Those parts are the names the proofs, suites and deploys carry: no list to keep. `avp stats` shows
each budget as the last day of its window measures it, and AVP Live's Overview the ones over.

"Missed by the proof" counts the full suites red in the window: positions whose proof was green and
whose whole suite was not. It is the guard of `[check] auto_skip`: when it grows from the window as
long just before, `avp stats` says so, with how many test files are out of the proofs, and `avp
tests` names them.

`avp tests` (`GET /repos/{repo}/tests`, `--since` and `--until` as above, `--json`) lists the test
files that cost the most machine time, those red then green again (flaky), those that never failed
in 20 runs or more, and the files `auto_skip` leaves out of the proofs now, each with the time it
left and its green runs since.

"Verdict registry" ([Tests that run only when what they read changed](#tests-that-run-only-when-what-they-read-changed))
counts the tests it knows and those green on what they read; in `audit`, the test runs it would
not have run and the machine minutes they took; in `on`, those it did not run; and the misses, with
the tests a miss makes run on every change. `avp tests --reads <test>` (`GET
/repos/{repo}/registry?test=`, the MCP tool `avp_test_reads`) says what one test reads.

AVP Live and agents read the same numbers: `GET /repos/{repo}/stats?since=&until=` (each an RFC3339
time, a date, or `48h`) and the MCP tool `avp_stats`.

## Your agents

`avp up` wires each coding agent installed on the machine (its program on `PATH` or its folder in
your home) for this checkout, through the agent's own project config: Claude Code with `claude mcp
add` (local scope), Codex in `.codex/config.toml`, Cursor in `.cursor/mcp.json`, Gemini CLI in
`.gemini/settings.json`, Copilot in `.vscode/mcp.json` (VS Code) and `.github/mcp.json` (the CLI),
OpenCode in `opencode.json`, Qwen Code in `.qwen/settings.json`, Kiro in `.kiro/settings/mcp.json`,
Zed in `.zed/settings.json`, Amp in `.amp/settings.json`, Windsurf (Devin Desktop) in
`.devin/mcp_config.json`. A file you have is merged into, never written over, and every file AVP
writes stays out of `git status` (`.git/info/exclude`); a config git tracks is left as it is. Cline
reads only a global file: `avp up` prints the entry to add there. The rule goes where each agent
reads it: `AGENTS.md`, `GEMINI.md` for Gemini CLI unless its `context.fileName` names `AGENTS.md`,
and for Aider, which has no MCP, a rule in CLI form (`avp open`, `avp land`) its `.aider.conf.yml`
reads. A repo with its own `AGENTS.md` keeps it: the rule waits in `~/.avp/` for you to add it.

No config in the checkout holds the server's address: it may carry a password. `avp mcp` takes it
from its environment, or else from what `avp up` kept for the checkout in `~/.avp/checkouts/`,
readable by you only (with `AVP_TOKEN` when it was set). Some agents load a project's MCP config
only once you trust the folder (Codex, Gemini CLI, VS Code, Copilot CLI, Zed) or approve the server
(`amp mcp approve avp`). `avp agents` (`--json` too) lists each agent: wired, found but not wired
with the line that wires it, or not installed. The agent's own name (its MCP client's) is the
position's agent: `avp log` and AVP Live say cursor, gemini-cli, copilot.

### Subagents

Give one agent a big job and let it split the work among its subagents: they share the agent's
`avp mcp`, and each one is an agent like any other. Each subagent calls `avp_open` itself and gets
a task and a folder of its own; it passes that `task` to the other tools (with a single task open,
nothing to pass). With several open and no `task`, a tool lists them and acts on none. Their
proofs and lands run side by side: a long proof holds nobody else. Overlaps settle as between
separate agents, by leases and replays. What tests and tools leave in a folder (`__pycache__`,
`*.pyc`, `.pytest_cache`, `node_modules`, `.DS_Store`) is never sent, even without a `.gitignore`.

## Protect the mirror's branch

The mirror only fast-forwards: when its branch holds a commit AVP did not write, it refuses to
push, overwrites nothing, and the line keeps moving without it. The server records `mirror.blocked`
(the branch and the first foreign commit) and AVP Live shows a red alert until a later push
succeeds (`mirror.pushed`). Protect the branch on the remote (no direct pushes, no force pushes)
so that only AVP writes it; work that belongs in the line goes through `avp open` and `avp land`.

When it is blocked: look at the commit the alert names. If it should not be there, reset the branch
to the last commit AVP wrote (the `AVP-Position` trailers say which) and the next mirror pass
pushes again. If it holds work worth keeping, bring it in: `avp import-git <repo> --follow <branch>`
(or `[git] follow` on the server) takes it in as a task, and once it lands the mirror's next commit
merges it, without a reset ([Git keeps coming in](#git-keeps-coming-in)).

## Offline

A dropped Wi-Fi, a plane, a server restarting: AVP keeps going without its server, for a person
and for an agent alike, and lands what was done once the server answers again.

Each view keeps, outside the repo, a replica of what it laid out (`$AVP_HOME/<server>/<repo>/`,
`~/.avp/` by default): the objects of every tree it laid out, and the line's last 100 positions
(goal, person, agent, proof, and what each one changed), refreshed whenever the server answers.
Offline, `avp log` (and `log --path`), `avp show`, `avp why`, `avp blame`, `avp context` and `avp
tasks` answer from it, and say so once on their first line, with the position and time they are
as of (`--json` keeps the JSON alone on stdout and says it on stderr). A blame follows the file
back through the positions the replica keeps; a line older than those is marked `^`.

What changes something while the server does not answer goes to the view's outbox
(`.avp/outbox.json`), in order, and answers `offline: queued (N waiting), lands when the server
answers`: the writes of `avp sync`, `avp add` and `avp watch`, and `avp undo`, `goal`, `claim`,
`release`, `abandon` and `land`. Each file written is kept in the replica, so the outbox holds all
it needs. `avp open` offline opens a task of this machine's (`local_...`) on the position the
folder holds (in an empty folder, the newest position the replica keeps whole); it opens on the
server, under the server's id, when the outbox reaches it. Offline, `avp undo` takes one path back
to the task's base (`--path`) or every write back (no number): a sequence number is the server's.

Offline, `avp check` and `avp land` run avp.toml's proof steps on this machine, as the server runs
them (a folder of the replica's, the setup, what `keep` names), and say green or red. A red land is
not queued: it is the agent's to fix, exactly as online. A green one is queued and the task closes
in the folder, so the next one can open, offline too. The local proof is advice: the server proves
the task again before it lands it. A step that needs a secret the server keeps is red here.

The next command that reaches the server sends the outbox first, in order; `avp watch` and the MCP
server try every 5 seconds. A server that does not connect within 5 seconds is offline; once
connected, nothing cuts a request (a land waiting for its proof, a big download). A task opened
offline opens on the server on the position the folder held (`POST /repos/<repo>/tasks?base=<n>`,
any position of the line, refused if unknown), and its writes go as they were made. Its land then
replays it on what landed since, exactly as for a task the line moved under: proven, conflicts
handed back. A server from before `base` opens it on the head instead, and each write is merged
here with what the server's task holds (three ways where the line changed the file too, with
conflict markers where both changed the same lines). A land that does not go (a conflict, a red
proof on the server) brings its task back into the folder to fix, and what was queued after it
waits until it lands. An entry leaves the outbox only once the server took it: a flush that stops
keeps the rest, nothing in it is ever lost. `avp status` says online or offline, lists the outbox,
and says what the last flush sent and landed; it works with no task open too.

An entry the server refuses (a write to a task abandoned meanwhile, an open on a position it does
not hold) stops those after it, so nothing goes out of order. `avp status` and the MCP `avp_status`
say so in one line, with the commands to run. `avp outbox` lists every entry: its number, when it
was queued, what it does, why its last send failed. `avp outbox retry` sends them again now. `avp
outbox drop <n>...` takes entries out, asking nothing, and says what it dropped: an open of a task
of this machine's takes that task's entries with it, and what a dropped write wrote stays in the
folder, unsent again (the next sync sends it, `avp open` carries it into a new task). All three
take `--json`; the MCP tool `avp_outbox` does the same (`retry`, `drop`).

The MCP tools do the same: offline, each answer says so in its first line and the agent keeps
working, edits queued, `avp_check` and `avp_land` proven on the machine, `avp_open` opening a local
task. What a flush between two calls sent and landed is said at the start of the next answer.

## A person in the loop

```sh
avp landing proof_and_approval   # a green proof waits for a person
avp guard infra/ migrations/     # or only for these paths
avp approve task_…               # or: avp refuse task_… --why "rename it"
```

On AVP Cloud an approval is a person's, never a token's (not even yours, which your agent holds):
give it with the Approve button on the task's page, or `avp approve`, which asks your password in the terminal.

## Without `avp up`

```sh
avp serve --data ~/.avp-data &
cd my-project && avp init my-project
avp open --goal "price: thin space before €" --scope src/price.ts
avp land
avp import-git my-project --history 200                          # from a Git checkout
avp mirror --repo my-project --branch avp/line --remote origin   # back to Git
```

`avp mirror --branch main --deliver pull_request` reaches `main` by a pull request instead of a
push: the commits go to `avp/main`, and one pull request to `main`, already green (the status
`avp/proof`), carries them; see [MIGRATE.md](MIGRATE.md#3-main-becomes-the-mirror).

`avp mcp` keeps a journal of what agents do with it (`~/.local/state/avp/mcp.jsonl`): which
client, which tool, how long, what came back. It is how we know agents reach for AVP by themselves.

## Install

`install.sh` puts the binary of the latest release in `~/.local/bin` (macOS and Linux, x86_64 and
arm64), or builds it with cargo when there is no release for your machine. From source:
`cargo install --git https://github.com/Mossab28/avp`.

## Security

- `avp serve` listens on `127.0.0.1`. To share a server, either set `AVP_TOKEN` on it (clients
  then set the same `AVP_TOKEN`, and `AVP_USER` says who they are),
  or keep it on `127.0.0.1` behind a proxy that authenticates and sets `X-Avp-User`. It refuses to
  listen anywhere else without one of the two, unless `AVP_INSECURE=1` says the network is yours.
  Accounts (A team server, above) give each person a token of their own and a role per repo: the
  server keeps only a token's hash, and AVP Live a session cookie of its own (HttpOnly, SameSite,
  Secure behind HTTPS), never the token.
- A proof runs the steps and the services of the `avp.toml` in the task's tree, on the machine that proves it, like
  a CI configuration in a pull request. On a shared server, `avp guard avp.toml` makes any task
  that changes it wait for a person. Workers that prove the code of people you do not trust run each job
  in a container of its own (`AVP_SANDBOX`, Proofs in a sandbox, above).
- A step runs without the machine's secrets: it sees only what a build needs (`PATH`, `HOME`,
  `LANG`, `LC_*`, `TERM`, `TMPDIR`, `USER`, `SHELL`, `CARGO_HOME`, `RUSTUP_HOME`,
  `CARGO_TARGET_DIR`, `XDG_CACHE_HOME`, `COREPACK_HOME`, `npm_config_store_dir`), plus `CI=true`.
  Nor the server's own settings: a server run with `AVP_CHECK_SLOTS=1` would hand it to the
  project's tests. Name what else your steps need in `AVP_PROOF_ENV`, comma separated, where the
  proofs run (the server, the workers): `AVP_PROOF_ENV=HTTPS_PROXY,NODE_OPTIONS`. No `AVP_*`
  reaches a step unless listed there. `AVP_TOKEN`, `GH_TOKEN`, `GITHUB_TOKEN`, `AWS_*`,
  `CLAUDE_*`, `ANTHROPIC_*` and `OPENAI_*` never do, even listed. A key the tests need is better
  kept by AVP (`avp secret set`, Secrets for tests, above): per repo, set without a restart, and
  only to the steps that name it.
- A secret for tests reaches code a task can change (a test file the step runs), and that code may
  print it changed or send it away: keep test keys there, never production ones. Changing which
  steps get one means changing avp.toml, which waits for a person. Who may claim a worker's job
  (the server's token, or an admin of the server) receives the values its steps name with it.
- A deploy's credentials go in `AVP_DEPLOY_ENV`, not `AVP_PROOF_ENV`: what it names reaches `run`
  deploys only, never a proof's step, a full suite or a worker's job, even when `AVP_PROOF_ENV`
  names it too. The names steps never get (`AWS_*`, `GH_TOKEN`...) reach a deploy when listed
  there; `AVP_TOKEN` never does, even listed. In what AVP keeps and streams of a deploy's output
  (`avp proof`, the events, `avp envs`, AVP Live), each of their values longer than 6 characters
  reads `***`. A shorter one, or one the deploy prints changed (encoded, cut), shows: a deploy
  should not print its credentials.
- The bridge's `GH_TOKEN` stays on the server: it goes to GitHub in a header, never into an event,
  an error, a step or a full suite. A `run` deploy gets it only when `AVP_DEPLOY_ENV` names it.
- A `run` deploy runs on the server the command of the line's avp.toml, which no task changes
  without a person's approval, in the promoted tree: a script that command calls is a file of the
  tree, which tasks change like any other, and it runs with what `AVP_DEPLOY_ENV` lists. `avp
  guard scripts/` puts it behind a person too.
- Every path a tree holds is checked, on the server and in the client that lays it out: nothing is
  written outside the task's folder.

AVP itself is developed through AVP: its own avp.toml proves every change with the release build and
the unit tests, and runs the end-to-end tests once it lands.
