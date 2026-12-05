// AVP's Node adapter for the verdict registry (docs/GUIDE.md, "Tests that run only when what they
// read changed"). A step turns it on with NODE_OPTIONS="--require $AVP_READS_NODE": every Node
// process of the step (the runner, its workers, the Node processes a test starts, which inherit
// NODE_OPTIONS) then writes into $AVP_READS, per test, the files it read, the folders it listed and
// the paths it looked for, one JSON per process and test. AVP keys each test's verdict by them.
//
// Which test reads: the one Vitest runs in this worker, the one a runner names with
// `globalThis.__avpReads.test(id)`, the one AVP_READS_TEST names (a child process inherits it), or
// the test file this process was started on (`node --test` starts one per file). Vitest imports a
// test's modules over RPC, not through fs: its worker's module list is read as each file ends.
// A program that is not Node (git, helm, a shell) writes nothing: it is listed in `spawned`, and AVP
// takes the test as reading everything under its folder, unless the test says what it reads
// (`globalThis.__avpReads.inputs("deploy/helm/")`).
'use strict';

const OUT = process.env.AVP_READS;

if (OUT && process.env.AVP_READS_ROOT && !globalThis.__avpReads) {
  const fs = require('fs');
  const path = require('path');
  const cp = require('child_process');
  // The step's folder as AVP names it, and as the system resolves it (macOS's /var is /private/var).
  const ROOTS = [path.resolve(process.env.AVP_READS_ROOT)];
  try { const r = fs.realpathSync(ROOTS[0]); if (r !== ROOTS[0]) ROOTS.push(r); } catch {}
  const ROOT = ROOTS[0];
  let threadId = 0;
  try { threadId = require('worker_threads').threadId; } catch {}
  // The originals: what this file writes is never a read.
  const raw = { openSync: fs.openSync, writeSync: fs.writeSync, realpathSync: fs.realpathSync.native || fs.realpathSync };
  const SELF = __filename;
  const TEST = /(^|[/.])(test|spec)\.[cm]?[jt]sx?$|_test\.[cm]?[jt]sx?$|(^|\/)test_[^/]*\.py$/;

  // A path the step's folder holds, relative to it; null for anything else (node_modules, the system).
  const real = new Map();
  const rel = (p) => {
    try {
      if (p instanceof URL) p = require('url').fileURLToPath(p);
      else if (Buffer.isBuffer(p)) p = p.toString();
      if (typeof p !== 'string' || p.startsWith('node:') || p.startsWith('\0')) return null;
      if (p.startsWith('file://')) p = require('url').fileURLToPath(p);
      p = path.resolve(p.split('?')[0]);
      // A workspace package is a link from node_modules to the folder's own sources.
      if (p.includes('/node_modules/')) {
        if (!real.has(p)) {
          let r = null;
          try { r = raw.realpathSync(p); } catch {}
          real.set(p, r);
        }
        p = real.get(p);
        if (!p || p.includes('/node_modules/')) return null;
      }
      const root = ROOTS.find((r) => p === r || p.startsWith(r + '/'));
      if (!root) return null;
      return p.slice(root.length + 1) || '.';
    } catch {
      return null;
    }
  };

  // Each read goes out as it happens, one JSON line, so that a worker its runner kills says all
  // it read: `{"test": id, "files": [path]}`. Each line once per process.
  let fd = null;
  const seen = new Set();
  const emit = (t, kind, value, key) => {
    const k = (t || '') + '\0' + kind + '\0' + key;
    if (seen.has(k)) return;
    seen.add(k);
    try {
      if (fd === null) fd = raw.openSync(path.join(OUT, `${process.pid}-${threadId}.jsonl`), 'a');
      raw.writeSync(fd, JSON.stringify({ test: t || null, [kind]: [value] }) + '\n');
    } catch {}
  };

  let named = null;
  let worker = null;
  const fromArgv = (() => {
    const main = process.argv[1] && rel(process.argv[1]);
    return main && TEST.test(main) ? main : null;
  })();
  const current = () => {
    if (named) return named;
    const w = globalThis.__vitest_worker__;
    if (w && w !== worker) watch(w);
    const f = w && w.filepath && rel(w.filepath);
    return f || process.env.AVP_READS_TEST || fromArgv || '';
  };
  const note = (kind, p, t = current()) => {
    const r = rel(p);
    if (r !== null) emit(t, kind, r, r);
  };

  // Vitest runs a test's modules itself (its module runner), from code its main process read: a
  // module counts for the file being run when the runner starts it, or when another asks for it.
  // In a worker that keeps its modules from one test file to the next (Vitest's `isolate: false`),
  // a file that imports a module an earlier file ran does not run that module's own imports again:
  // they count for it all the same, the whole tree under the module. Once per module and file.
  let modules = null;
  let creditedFor = null;
  const credited = new Set();
  // What a module read while it ran (a file its top level loads): read once, in the first file that
  // ran the module, and counted again for every file that imports it later. Modules running at the
  // same time all keep the read: one too many reruns a test, one too few would skip it.
  const evaluating = new Set();
  const sideReads = new WeakMap();
  const credit = (node) => {
    const t = current();
    if (t !== creditedFor) {
      creditedFor = t;
      credited.clear();
    }
    const stack = [node];
    while (stack.length) {
      const n = stack.pop();
      if (!n || typeof n !== 'object' || credited.has(n)) continue;
      credited.add(n);
      // A module's id may be a builtin (`fs`) or a virtual one: only a file counts.
      const f = n.file || n.id;
      if (typeof f === 'string' && (path.isAbsolute(f) || f.startsWith('file:'))) note('files', f, t);
      for (const [kind, p] of sideReads.get(n) || []) note(kind, p, t);
      if (modules && n.imports && typeof n.imports[Symbol.iterator] === 'function') {
        for (const id of n.imports) stack.push(Map.prototype.get.call(modules, id));
      }
    }
  };
  const track = (node) => {
    if (!node || typeof node !== 'object' || node.__avpReads) return;
    Object.defineProperty(node, '__avpReads', { value: true });
    const ran = () => credit(node);
    let promise = node.promise;
    if (promise || node.evaluated) ran();
    const running = (v) => {
      evaluating.add(node);
      const done = () => evaluating.delete(node);
      if (v && typeof v.then === 'function') v.then(done, done);
      else done();
    };
    Object.defineProperty(node, 'promise', { configurable: true, enumerable: true, get: () => promise, set: (v) => { if (v) { ran(); running(v); } promise = v; } });
    const importers = node.importers;
    if (importers && typeof importers.add === 'function') {
      const add = importers.add;
      Object.defineProperty(importers, 'add', { configurable: true, value(v) { ran(); return add.call(this, v); } });
    }
  };
  function watch(w) {
    worker = w;
    const map = w.evaluatedModules && w.evaluatedModules.idToModuleMap;
    if (map) modules = map;
    if (!map || map.__avpReads) return;
    Object.defineProperty(map, '__avpReads', { value: true });
    for (const node of Map.prototype.values.call(map)) track(node);
    const set = map.set;
    Object.defineProperty(map, 'set', { configurable: true, value(k, node) { track(node); return set.call(this, k, node); } });
  }
  // Vitest provides its state with defineProperty: watched from the moment it is there.
  const define = Object.defineProperty;
  Object.defineProperty = function (o, k, d) {
    const r = define.call(Object, o, k, d);
    if (k === '__vitest_worker__' && o === globalThis && d && d.value) watch(d.value);
    return r;
  };

  const wrap = (obj, name, kind, at = 0) => {
    const orig = obj && obj[name];
    if (typeof orig !== 'function') return;
    const w = function (...a) {
      note(kind, a[at]);
      for (const n of evaluating) {
        if (!sideReads.has(n)) sideReads.set(n, []);
        sideReads.get(n).push([kind, a[at]]);
      }
      return orig.apply(this, a);
    };
    Object.defineProperties(w, Object.getOwnPropertyDescriptors(orig));
    try { obj[name] = w; } catch {}
  };
  const READ = ['readFile', 'open', 'createReadStream', 'copyFile', 'cp', 'readlink', 'openAsBlob'];
  const LIST = ['readdir', 'opendir'];
  const LOOK = ['stat', 'lstat', 'access', 'exists', 'realpath', 'statfs'];
  for (const [names, kind] of [[READ, 'files'], [LIST, 'dirs'], [LOOK, 'stats']]) {
    for (const n of names) {
      wrap(fs, n, kind);
      wrap(fs, n + 'Sync', kind);
      wrap(fs.promises, n, kind);
    }
  }
  wrap(fs.realpathSync, 'native', 'stats');
  wrap(fs.realpath, 'native', 'stats');
  // A glob lists every folder it walks.
  for (const obj of [fs, fs.promises]) {
    for (const n of ['glob', 'globSync']) {
      const orig = obj[n];
      if (typeof orig !== 'function') continue;
      obj[n] = function (...a) {
        const opt = a[1] && typeof a[1] === 'object' ? a[1] : {};
        note('dirs', opt.cwd || process.cwd());
        return orig.apply(this, a);
      };
    }
  }

  // The processes a test starts: Node ones load this file again (NODE_OPTIONS is inherited) and
  // say what they read themselves, under the same test; any other program is named.
  const traced = (cmd, opt) => {
    const base = path.basename(String(cmd));
    const env = opt && opt.env;
    const node = cmd === process.execPath || base === 'node' || base === 'node.exe';
    return node && (!env || String(env.NODE_OPTIONS || '').includes(SELF));
  };
  for (const n of ['spawn', 'spawnSync', 'execFile', 'execFileSync', 'exec', 'execSync', 'fork']) {
    const orig = cp[n];
    if (typeof orig !== 'function') continue;
    cp[n] = function (...a) {
      try {
        const t = current();
        if (t) {
          process.env.AVP_READS_TEST = t;
          const opt = a.find((x) => x && typeof x === 'object' && !Array.isArray(x)) || {};
          const shell = n === 'exec' || n === 'execSync' || opt.shell;
          const cmd = shell ? String(a[0]).trim().split(/\s+/)[0] : String(a[0]);
          if (n !== 'fork' && (shell || !traced(cmd, opt))) {
            const cwd = rel(opt.cwd || process.cwd());
            // A program named by its path may be one of the folder's own scripts: a read too.
            const local = cmd.includes('/') ? rel(cmd) : null;
            const program = local || path.basename(cmd);
            emit(t, 'spawned', { program, cwd }, program + '\0' + cwd);
            if (local) note('files', cmd, t);
          }
        }
      } catch {}
      return orig.apply(this, a);
    };
    Object.defineProperties(cp[n], Object.getOwnPropertyDescriptors(orig));
  }
  try { require('module').syncBuiltinESMExports(); } catch {}

  // Modules Node itself loads (CommonJS reads through fs; ESM, from Node 22.15 on, through hooks).
  try {
    const m = require('module');
    if (typeof m.registerHooks === 'function') {
      m.registerHooks({ load(url, context, next) { note('files', url); return next(url, context); } });
    }
  } catch {}

  globalThis.__avpReads = {
    // The test this process runs from now on, for a runner the adapter does not know.
    test(id) {
      named = id ? rel(id) || String(id) : null;
    },
    // What the current test reads beside what is seen, instead of everything under the folder of a
    // program it starts that is not Node.
    inputs(...paths) {
      const t = current();
      for (const p of paths.flat()) {
        const r = rel(path.resolve(ROOT, String(p)));
        if (r !== null) {
          const v = String(p).endsWith('/') && r !== '.' ? r + '/' : r;
          emit(t, 'inputs', v, v);
        }
      }
    },
  };
}
