import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { createDemoHarness } from "@cognotik/e2e-demo-kit";

export const REPO_ROOT = path.resolve(import.meta.dirname, "..", "..");

export function resolveUntangleBinDir(): string {
  const releaseDir = path.join(REPO_ROOT, "target", "release");
  if (existsSync(path.join(releaseDir, "git-untangle"))) return releaseDir;
  const debugDir = path.join(REPO_ROOT, "target", "debug");
  if (existsSync(path.join(debugDir, "git-untangle"))) return debugDir;
  throw new Error(
    `git-untangle binary not found in ${releaseDir} or ${debugDir}. Run \`cargo build\` first.`,
  );
}

export const harness = createDemoHarness({
  projectName: "git-untangle",
  brandLabel: "git-untangle · Atomic Commit DAGs",
  repoRoot: REPO_ROOT,
  repoUrl: "https://github.com/SimiaCryptus/git-untangle",
  installCmd:
    "curl -fsSL https://raw.githubusercontent.com/SimiaCryptus/git-untangle/main/install.sh | sh",
  defaultTheme: "dark",
  startServer: async () => ({
    url: "about:blank",
    port: 0,
    stop: async () => {},
  }),
});

export const {
  DEMO_ROOT,
  SERIES_DIR,
  setupEpisode,
  defineEpisode,
  showIntroSplash,
  showOutroSplash,
  buildSeriesIndex,
} = harness;

function gitIn(cwd: string, args: string[]): string {
  return execFileSync("git", ["-C", cwd, ...args], {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Demo Developer",
      GIT_AUTHOR_EMAIL: "dev@example.com",
      GIT_COMMITTER_NAME: "Demo Developer",
      GIT_COMMITTER_EMAIL: "dev@example.com",
    },
  }).trim();
}

/** Seed a repository whose HEAD commit tangles three independent concerns. */
export function seedTangledRepo(dir: string): void {
  mkdirSync(path.join(dir, "src"), { recursive: true });
  mkdirSync(path.join(dir, "docs"), { recursive: true });

  writeFileSync(
    path.join(dir, "src", "auth.ts"),
    [
      "export interface Session {",
      "  userId: string;",
      "  expiresAt: number;",
      "}",
      "",
      "export function isExpired(session: Session, now: number): boolean {",
      "  return now >= session.expiresAt;",
      "}",
      "",
    ].join("\n"),
    "utf8",
  );
  writeFileSync(
    path.join(dir, "src", "metrics.ts"),
    [
      "export class Counter {",
      "  private count = 0;",
      "  inc(): number {",
      "    this.count += 1;",
      "    return this.count;",
      "  }",
      "}",
      "",
    ].join("\n"),
    "utf8",
  );
  writeFileSync(
    path.join(dir, "docs", "ARCHITECTURE.md"),
    "# Architecture\n\nInitial overview.\n",
    "utf8",
  );

  gitIn(dir, ["init", "-b", "main"]);
  gitIn(dir, ["add", "."]);
  gitIn(dir, ["commit", "-m", "Initial baseline"]);

  // Tangled commit mixing auth refresh tokens, metrics labels, and docs
  writeFileSync(
    path.join(dir, "src", "auth.ts"),
    [
      "export interface Session {",
      "  userId: string;",
      "  expiresAt: number;",
      "  refreshToken?: string;",
      "}",
      "",
      "export function isExpired(session: Session, now: number): boolean {",
      "  return now >= session.expiresAt;",
      "}",
      "",
      "export function canRefresh(session: Session): boolean {",
      "  return Boolean(session.refreshToken && session.refreshToken.length > 0);",
      "}",
      "",
    ].join("\n"),
    "utf8",
  );
  writeFileSync(
    path.join(dir, "src", "metrics.ts"),
    [
      "export class Counter {",
      "  private count = 0;",
      "  constructor(public readonly name: string) {}",
      "  inc(delta = 1): number {",
      "    this.count += delta;",
      "    return this.count;",
      "  }",
      "  reset(): void {",
      "    this.count = 0;",
      "  }",
      "}",
      "",
    ].join("\n"),
    "utf8",
  );
  writeFileSync(
    path.join(dir, "docs", "ARCHITECTURE.md"),
    [
      "# Architecture",
      "",
      "Initial overview.",
      "",
      "## Sessions",
      "Sessions support optional refresh tokens via `canRefresh()`.",
      "",
      "## Telemetry",
      "Counters carry a metric name and support `reset()`.",
      "",
    ].join("\n"),
    "utf8",
  );

  gitIn(dir, ["add", "."]);
  gitIn(dir, ["commit", "-m", "WIP: auth refresh + metrics refactor + docs"]);
}
