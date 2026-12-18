#!/usr/bin/env node
/**
 * Fail-at-end local & CI quality gate for Git Untangle + GitScope.
 *
 *   node scripts/check.mjs                       # run all gates
 *   node scripts/check.mjs --only fmt,test       # subset
 *   node scripts/check.mjs --skip gitscope:test  # skip specific gate(s)
 *   node scripts/check.mjs --fail-fast           # stop on first failure
 */
import { spawn } from 'node:child_process';
import { appendFileSync, existsSync, mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const gitscopeDir = path.join(root, 'gitscope');
const hasGitscopeModules = existsSync(path.join(gitscopeDir, 'node_modules'));

const { values: args } = parseArgs({
  options: {
    only: { type: 'string' },
    skip: { type: 'string' },
    'fail-fast': { type: 'boolean', default: false },
  },
});

const ALL_STEPS = [
  {
    name: 'fmt',
    cmd: 'cargo fmt --all -- --check',
    fix: 'cargo fmt --all',
  },
  {
    name: 'clippy',
    cmd: 'cargo clippy --all-targets -- -D warnings',
  },
  {
    name: 'test',
    cmd: 'cargo test --workspace',
  },
  {
    name: 'gitscope:typecheck',
    cwd: gitscopeDir,
    cmd: hasGitscopeModules ? 'npm run typecheck' : null,
    skipReason: hasGitscopeModules ? null : 'gitscope/node_modules not installed',
  },
  {
    name: 'gitscope:test',
    cwd: gitscopeDir,
    cmd: hasGitscopeModules ? 'npm test' : null,
    skipReason: hasGitscopeModules ? null : 'gitscope/node_modules not installed',
  },
];

const parseList = (val) =>
  val
    ? val
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean)
    : [];

const only = parseList(args.only);
const skip = parseList(args.skip);
const steps = ALL_STEPS.filter(
  (s) => (only.length === 0 || only.includes(s.name)) && !skip.includes(s.name)
);

function runStep(step) {
  if (!step.cmd) {
    console.log(`  SKIP: ${step.skipReason ?? 'not applicable'}`);
    return Promise.resolve({
      name: step.name,
      cmd: null,
      fix: step.fix ?? null,
      status: 'skip',
      reason: step.skipReason ?? null,
      code: 0,
      durationMs: 0,
    });
  }
  return new Promise((resolve) => {
    const start = performance.now();
    const child = spawn(step.cmd, {
      cwd: step.cwd ?? root,
      shell: true,
      env: process.env,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    child.stdout.on('data', (buf) => process.stdout.write(buf));
    child.stderr.on('data', (buf) => process.stderr.write(buf));
    child.on('close', (code) => {
      resolve({
        name: step.name,
        cmd: step.cmd,
        fix: step.fix ?? null,
        status: code === 0 ? 'pass' : 'fail',
        code: code ?? 1,
        durationMs: Math.round(performance.now() - start),
      });
    });
  });
}

const results = [];
for (const step of steps) {
  console.log(`\n==> [${step.name}] ${step.cmd ?? `(skipped: ${step.skipReason})`}`);
  const res = await runStep(step);
  results.push(res);
  if (args['fail-fast'] && res.status === 'fail') break;
}

const reportsDir = path.join(root, 'reports');
mkdirSync(reportsDir, { recursive: true });
writeFileSync(
  path.join(reportsDir, 'check-summary.json'),
  JSON.stringify({ generatedAt: new Date().toISOString(), results }, null, 2) + '\n',
  'utf8'
);

console.log('\n=== Check Summary ===');
for (const r of results) {
  const badge = r.status === 'pass' ? 'PASS' : r.status === 'skip' ? 'SKIP' : 'FAIL';
  const sec = (r.durationMs / 1000).toFixed(2);
  console.log(`  ${badge.padEnd(5)} ${r.name.padEnd(20)} (${sec}s)`);
}

if (process.env.GITHUB_STEP_SUMMARY) {
  const lines = [
    '## Git Untangle Quality Gate',
    '',
    '| Gate | Status | Duration |',
    '| :--- | :---: | ---: |',
    ...results.map(
      (r) =>
        `| \`${r.name}\` | ${r.status.toUpperCase()} | ${(r.durationMs / 1000).toFixed(2)}s |`
    ),
    '',
  ];
  appendFileSync(process.env.GITHUB_STEP_SUMMARY, lines.join('\n'), 'utf8');
}

const failed = results.filter((r) => r.status === 'fail');
if (failed.length > 0) {
  if (process.env.GITHUB_ACTIONS === 'true') {
    for (const f of failed) {
      console.log(`::error::Quality gate "${f.name}" failed (exit ${f.code})`);
    }
  }
  process.exit(1);
}
