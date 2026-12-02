import { execFileSync } from "node:child_process";
import { chmodSync, mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { expect, type Page } from "@playwright/test";
import { DemoReport } from "../demoReport";
import { DemoNarrator } from "../narrator";
import {
  prepareDemoWorktree,
  REPO_ROOT,
  resolveBinDir,
  startGitScope,
  type DemoWorktree,
  type MockLlmServer,
  type RunningScopeServer,
} from "../worktreeDemo";
import { startScenarioMockLlmServer } from "./mockLlm";
import { demoClick, demoSelect, demoType, installDemoCursor } from "./uiMotion";
import {
  resolveConfiguredTheme,
  showIntroSplash,
  showOutroSplash,
  type IntroSplashOptions,
  type OutroSplashOptions,
} from "./splash";

export {
  demoClick,
  demoSelect,
  demoType,
  installDemoCursor,
  resolveConfiguredTheme,
  showIntroSplash,
  showOutroSplash,
  type IntroSplashOptions,
  type OutroSplashOptions,
};

export const SERIES_DIR = path.join(REPO_ROOT, "demo", "series");

export function gitIn(cwd: string, args: string[]): string {
  return execFileSync("git", ["-C", cwd, ...args], {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  }).trim();
}

export async function openNavAndClick(
  page: Page,
  label: string,
  paced = false,
): Promise<void> {
  await demoClick(
    page,
    page.getByRole("button", { name: "Toggle navigation" }),
    paced,
    450,
  );
  const escaped = label.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  await demoClick(
    page,
    page
      .locator(".floating-nav")
      .getByRole("button", { name: new RegExp(`^${escaped}(\\s+\\d+)?$`) }),
    paced,
    400,
  );
}

export async function runTerminalCommand(
  page: Page,
  command: string,
  paced = false,
): Promise<string> {
  const entries = page.locator(".terminal-output > div");
  const beforeCount = await entries.count();
  await demoType(
    page,
    page.getByRole("textbox", { name: "Git command", exact: true }),
    command,
    paced,
    350,
  );
  await demoClick(
    page,
    page.getByRole("button", { name: "Run command" }),
    paced,
    250,
  );
  await expect(entries).toHaveCount(beforeCount + 1, { timeout: 60000 });
  const output = (await entries.last().locator("pre").textContent()) ?? "";
  expect(
    output,
    `Terminal command failed: ${command}\nOutput: ${output}`,
  ).not.toContain("Command failed — see error message.");
  if (paced) {
    await page.waitForTimeout(550);
  }
  return output;
}

export interface EpisodeWorktreeExtras {
  /** Create a diverged branch `feature/telemetry` for branch comparison / apply demos */
  featureBranch?: boolean;
  /** Leave an unstaged modification in README.md for Working files demo */
  dirtyWorkingFile?: boolean;
  /** Create a staged file for `git chat commit` demo */
  stagedFile?: boolean;
  /** Create a conflicting branch `conflict/config-port` for `git chat mergetool` */
  conflictBranch?: boolean;
  /** Install a sample executable pre-commit hook and repo untangle.* config */
  sampleHookAndConfig?: boolean;
  /** Set a repository review rubric in git config */
  reviewRubric?: string;
}

export interface EpisodeContext {
  slug: string;
  title: string;
  model: string;
  demo: DemoReport;
  narrator: DemoNarrator;
  worktree: DemoWorktree;
  mockLlm?: MockLlmServer;
  scopeServer: RunningScopeServer;
  stopAll: (passed: boolean, rawVideoPath?: string) => Promise<void>;
}

export async function setupEpisode(options: {
  slug: string;
  title: string;
  narrationLines: readonly string[];
  extras?: EpisodeWorktreeExtras;
}): Promise<EpisodeContext> {
  const episodeDir = path.join(SERIES_DIR, options.slug);
  const demo = new DemoReport(episodeDir, options.title);
  const narrator = new DemoNarrator();

  demo.init();
  await narrator.prerender(options.narrationLines);

  const binDir = resolveBinDir();
  const worktree = prepareDemoWorktree();
  const wd = worktree.worktreeDir;

  if (process.env.DEMO_THEME?.trim()) {
    gitIn(wd, ["config", "gitscope.theme", process.env.DEMO_THEME.trim()]);
  }
  demo.setTheme(resolveConfiguredTheme(wd));

  if (options.extras?.featureBranch) {
    // Create a side branch from baseOid with a focused commit
    gitIn(wd, ["branch", "feature/telemetry", worktree.baseOid]);
    gitIn(wd, ["checkout", "feature/telemetry"]);
    mkdirSync(path.join(wd, "src"), { recursive: true });
    writeFileSync(
      path.join(wd, "src", "metrics.rs"),
      "pub fn emit_metric(name: &str, value: u64) {\n    let _ = (name, value);\n}\n",
      "utf8",
    );
    gitIn(wd, ["add", "src/metrics.rs"]);
    gitIn(wd, ["commit", "-m", "feat: add lightweight metrics helper"]);
    gitIn(wd, ["checkout", worktree.branch]);
  }

  if (options.extras?.conflictBranch) {
    gitIn(wd, ["branch", "conflict/config-port", worktree.tangledOid]);
    gitIn(wd, ["checkout", "conflict/config-port"]);
    mkdirSync(path.join(wd, "config"), { recursive: true });
    writeFileSync(
      path.join(wd, "config", "demo.toml"),
      "[demo]\nmode = \"conflict-branch\"\nport = 8080\nretries = 3\n",
      "utf8",
    );
    gitIn(wd, ["add", "config/demo.toml"]);
    gitIn(wd, ["commit", "-m", "chore: bump demo port to 8080 and add retries"]);
    gitIn(wd, ["checkout", worktree.branch]);
    mkdirSync(path.join(wd, "config"), { recursive: true });
    writeFileSync(
      path.join(wd, "config", "demo.toml"),
      "[demo]\nmode = \"main-branch\"\nport = 7878\n",
      "utf8",
    );
    gitIn(wd, ["add", "config/demo.toml"]);
    gitIn(wd, ["commit", "-m", "chore: pin demo port to 7878"]);
  }

  if (options.extras?.reviewRubric) {
    gitIn(wd, ["config", "untangle.reviewRubric", options.extras.reviewRubric]);
  }

  if (options.extras?.sampleHookAndConfig) {
    gitIn(wd, ["config", "untangle.verifyCommand", "cargo check --quiet"]);
    gitIn(wd, ["config", "untangle.mcsAllowTools", "sed,awk,jq,ast-grep"]);
    const hooksDir = gitIn(wd, ["rev-parse", "--git-path", "hooks"]);
    const absHooksDir = path.isAbsolute(hooksDir)
      ? hooksDir
      : path.resolve(wd, hooksDir);
    mkdirSync(absHooksDir, { recursive: true });
    const preCommitPath = path.join(absHooksDir, "pre-commit");
    writeFileSync(
      preCommitPath,
      "#!/usr/bin/env sh\n# Sample repository pre-commit hook\necho \"Running pre-commit checks...\"\n",
      "utf8",
    );
    chmodSync(preCommitPath, 0o755);
  }

  if (options.extras?.stagedFile) {
    mkdirSync(path.join(wd, "docs"), { recursive: true });
    writeFileSync(
      path.join(wd, "docs", "release-checklist.md"),
      "# Release Checklist\n\n- Verify `git untangle` tree equivalence\n- Verify `git mcs` compression notes\n",
      "utf8",
    );
    gitIn(wd, ["add", "docs/release-checklist.md"]);
  }

  if (options.extras?.dirtyWorkingFile) {
    writeFileSync(
      path.join(wd, "docs", "working-note.md"),
      "# Working Note\n\nDrafting interactive inspection notes in GitScope.\n",
      "utf8",
    );
  }

  const model = process.env.GIT_SCOPE_DEMO_MODEL || "openai::demo-model";
  const extraEnv: Record<string, string> = {};
  let mockLlm: MockLlmServer | undefined;
  if (!process.env.GIT_SCOPE_DEMO_MODEL) {
    mockLlm = await startScenarioMockLlmServer();
    extraEnv.OPENAI_BASE_URL = mockLlm.baseUrl;
    extraEnv.OPENAI_API_KEY = "demo-local-key";
  }

  const scopeServer = await startGitScope({
    worktreeDir: wd,
    binDir,
    extraEnv,
  });

  return {
    slug: options.slug,
    title: options.title,
    model,
    demo,
    narrator,
    worktree,
    mockLlm,
    scopeServer,
    stopAll: async (passed: boolean, rawVideoPath?: string) => {
      try {
        if (passed && narrator.enabled && rawVideoPath) {
          const composed = narrator.composeVideo(
            rawVideoPath,
            demo.demoDir,
            "video",
          );
          demo.setVideo({
            videoRelPath: path.basename(composed.videoPath),
            srtRelPath: path.basename(composed.srtPath),
            vttRelPath: path.basename(composed.vttPath),
            ttsProvider: composed.provider,
            durationSec: composed.durationSec,
            cueCount: composed.cueCount,
          });
        }
      } finally {
        narrator.cleanup();
        demo.write();
        await scopeServer.stop();
        await mockLlm?.stop();
        worktree.cleanup();
      }
    },
  };
}
