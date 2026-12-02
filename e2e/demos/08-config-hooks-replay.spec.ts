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
  intro:
    "Configure models, verification commands, MCS tool allowlists, and Git hooks visually in GitScope—while keeping credentials safely isolated in environment variables.",
  configView:
    "Opening the Config view surfaces repository and global git settings side by side, including untangle.verifyCommand and untangle.mcsAllowTools.",
  hooksView:
    "Switching to the Git Hooks category lets you inspect, edit, or toggle repository hooks like pre-commit directly from the UI.",
  cassetteReplay:
    "Back in the terminal, you can verify effective git config precedence and record or replay LLM cassettes for completely deterministic, offline CI runs.",
} as const;

let ep: EpisodeContext | undefined;
let rawVideoPath: string | undefined;
let passed = false;

test.beforeAll(async () => {
  ep = await setupEpisode({
    slug: "08-config-hooks-replay",
    title: "Episode 8 — Workspace Config, Hooks & Deterministic LLM Replay",
    narrationLines: Object.values(NARRATION),
    extras: {
      sampleHookAndConfig: true,
    },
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

test("Episode 8: GitScope Config UI, Git Hooks manager, and deterministic cassette replay", async ({
  page,
}) => {
  if (!ep) throw new Error("Episode context not initialized");
  const { demo, narrator, scopeServer } = ep;
  const paced = narrator.enabled;
  narrator.start();
  await installDemoCursor(page, paced);

  await showIntroSplash(page, narrator, {
    badge: "Episode 8",
    title: "Config, Hooks & Replay",
    subtitle:
      "Manage repository settings and Git hooks visually in GitScope, and record LLM cassettes for deterministic CI.",
    commands: ["Config UI", "Git Hooks", "git config", "--record-llm / --replay-llm"],
    worktreeDir: ep.worktree.worktreeDir,
  });

  await page.goto(scopeServer.url);
  await expect(page.locator(".brand-view-pill")).toHaveText("History");
  await narrator.say(page, NARRATION.intro);

  await narrator.speakDuring(page, NARRATION.configView, async () => {
    await openNavAndClick(page, "Config", paced);
    await expect(page.locator(".brand-view-pill")).toHaveText("Config");
    await demoClick(page, page.getByRole("button", { name: /Untangle Pipeline/i }), paced, 500);
    await expect(page.getByText("cargo check --quiet").first()).toBeVisible({
      timeout: 15000,
    });
  });
  await demo.capture(page, "config-view", "GitScope Config view displaying untangle.* settings and MCS tool allowlist.");

  await narrator.speakDuring(page, NARRATION.hooksView, async () => {
    await demoClick(page, page.getByRole("button", { name: /Git Hooks/i }).first(), paced, 500);
    await expect(page.getByText("pre-commit").first()).toBeVisible({
      timeout: 15000,
    });
    await demoClick(page, page.getByText("pre-commit").first(), paced, 500);
  });
  await demo.capture(page, "hooks-view", "GitScope Hooks manager inspecting the repository pre-commit hook.");

  await narrator.speakDuring(page, NARRATION.cassetteReplay, async () => {
    await openNavAndClick(page, "Terminal", paced);
    const cfgOut = await runTerminalCommand(
      page,
      "git config --local --get-regexp ^untangle\\.",
      paced,
    );
    expect(cfgOut).toContain("untangle.verifycommand");
    demo.logCommand("git config --local --get-regexp ^untangle\\.", cfgOut);

    const untangleOut = await runTerminalCommand(
      page,
      "git untangle HEAD~1 --no-llm --record-llm /tmp/demo-cassette.jsonl",
      paced,
    );
    demo.logCommand(
      "git untangle HEAD~1 --no-llm --record-llm /tmp/demo-cassette.jsonl",
      untangleOut,
    );
  });
  await demo.capture(page, "terminal-config-cassette", "Verifying local untangle.* config and recording a deterministic cassette.");

  await showOutroSplash(page, narrator);
});
