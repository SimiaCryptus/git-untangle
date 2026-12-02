import { test, expect } from "@playwright/test";
import {
  demoClick,
  installDemoCursor,
  openNavAndClick,
  runTerminalCommand,
  setupEpisode,
  showIntroSplash,
  showOutroSplash,
  type EpisodeContext,
} from "../fixtures/demoHarness";

const NARRATION = {
  problem:
    "Ever inherit a tangled commit that mixes docs, configuration, and source code? Reviewing or cherry-picking it is painful.",
  runUntangle:
    "In GitScope's terminal, we run git untangle in deterministic no-LLM mode to decompose the commit into atomic operations and install non-destructive git replace refs.",
  verifyOutput:
    "Git untangle parses each file into independent change items, builds a dependency DAG, verifies exact final tree equivalence, and emits both an untangle branch and a replace ref.",
  inspectDag:
    "Back in History, the single tangled commit is transparently exploded into separate atomic commits. Clicking Add demo_telemetry.rs shows its clean, isolated diff in Monaco.",
  outro:
    "Your original commit SHA stays untouched, while reviewers get a clean atomic history they can inspect or verify with intermediate builds.",
} as const;

let ep: EpisodeContext | undefined;
let rawVideoPath: string | undefined;
let passed = false;

test.beforeAll(async () => {
  ep = await setupEpisode({
    slug: "02-git-untangle",
    title: "Episode 2 — Untangling a Monster Commit with git untangle",
    narrationLines: Object.values(NARRATION),
  });
});

test.beforeEach(({}, testInfo) => {
  ep?.demo.startSection(testInfo.title);
});

test.afterEach(async ({ page }, testInfo) => {
  const video = page.video();
  if (video) {
    rawVideoPath = await video.path();
  }
  passed = testInfo.status === "passed";
  ep?.demo.endSection(passed ? "passed" : "failed", testInfo.duration);
});

test.afterAll(async () => {
  await ep?.stopAll(passed, rawVideoPath);
});

test("Episode 2: Untangling a monster commit into atomic DAG commits via refs/replace", async ({
  page,
}) => {
  if (!ep) throw new Error("Episode context not initialized");
  const { demo, narrator, scopeServer } = ep;
  const paced = narrator.enabled;
  narrator.start();
  await installDemoCursor(page, paced);

  await showIntroSplash(page, narrator, {
    badge: "Episode 2",
    title: "Untangling a Monster Commit",
    subtitle:
      "Decompose tangled multi-concern commits into a verified DAG of atomic operations with non-destructive refs/replace.",
    commands: ["git untangle", "--no-llm", "--emit branch,replace", "--verify"],
    worktreeDir: ep.worktree.worktreeDir,
  });

  await page.goto(scopeServer.url);
  await expect(page.locator(".brand-view-pill")).toHaveText("History");

  const tangledRow = page.locator(".commit-row", {
    hasText: "Tangled: add scope guide, demo config, and telemetry helper",
  });
  await expect(tangledRow).toBeVisible();
  const initialCount = await page.locator(".commit-row").count();

  await narrator.speakDuring(page, NARRATION.problem, async () => {
    await demoClick(page, tangledRow, paced, 450);
    const inspectorTabs = page.getByRole("tablist", {
      name: "Commit inspector tabs",
    });
    await demoClick(page, inspectorTabs.getByRole("tab", { name: /Files/ }), paced, 500);
    await expect(page.locator(".inspector-files")).toContainText("demo_telemetry.rs");
  });
  await demo.capture(page, "tangled-commit", "Tangled commit mixing docs, config, and Rust source in one commit.");

  const untangleCmd = "git untangle HEAD~1 --no-llm --emit branch,replace";
  const untangleOut = await narrator.speakDuring(
    page,
    NARRATION.runUntangle,
    async () => {
      await openNavAndClick(page, "Terminal", paced);
      await expect(page.getByRole("heading", { name: "Git terminal" })).toBeVisible();
      return runTerminalCommand(page, untangleCmd, paced);
    },
  );
  demo.logCommand(untangleCmd, untangleOut);
  await narrator.say(page, NARRATION.verifyOutput);
  await demo.capture(page, "terminal-untangle", "Terminal output from git untangle emitting atomic branch and refs/replace.");

  await narrator.speakDuring(page, NARRATION.inspectDag, async () => {
    await openNavAndClick(page, "History", paced);
    await expect(page.locator(".brand-view-pill")).toHaveText("History");
    const afterCount = await page.locator(".commit-row").count();
    expect(afterCount).toBeGreaterThan(initialCount);

    const atomicRow = page.locator(".commit-row", {
      hasText: "Add demo_telemetry.rs: add_file",
    });
    await expect(atomicRow).toBeVisible();
    await demoClick(page, atomicRow, paced, 450);
    const inspectorTabs = page.getByRole("tablist", {
      name: "Commit inspector tabs",
    });
    await demoClick(page, inspectorTabs.getByRole("tab", { name: /Files/ }), paced, 450);
    await demoClick(
      page,
      page.locator(".inspector-files").getByRole("button", { name: /demo_telemetry\.rs/ }),
      paced,
      500,
    );
    await expect(page.locator(".monaco-diff-editor")).toBeVisible();
    await demoClick(page, inspectorTabs.getByRole("tab", { name: "Details" }), paced, 350);
  });
  await demo.capture(page, "untangled-history", "Exploded atomic commits in History with isolated diff in Monaco.");

  await narrator.say(page, NARRATION.outro, 300);
  await showOutroSplash(page, narrator);
});
