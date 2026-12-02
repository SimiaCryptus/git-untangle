import { test, expect } from "@playwright/test";
import {
  demoClick,
  demoType,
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
    "Beyond code review, git chat gives you purpose-built MCP assistants for history archaeology, scoped diff review, commit drafting, and merge conflict resolution.",
  logChat:
    "First, we launch History Log mode in GitScope Chat to ask when telemetry was added. The assistant queries the MCP log server and summarizes the exact commits.",
  diffChat:
    "Next, we run git chat diff from the terminal to get a concise, volume-limited explanation of a branch diff without flooding the model context.",
  commitDraft:
    "For staged changes, git chat commit inspects the pending files and drafts a clean conventional commit message in dry-run mode.",
  mergetool:
    "Finally, when a merge conflict hits, git chat mergetool inspects both sides via MCP, combines the conflicting settings cleanly, and stages the resolved file.",
} as const;

let ep: EpisodeContext | undefined;
let rawVideoPath: string | undefined;
let passed = false;

test.beforeAll(async () => {
  ep = await setupEpisode({
    slug: "06-git-chat-workflows",
    title: "Episode 6 — Everyday AI Git Workflows: Log, Diff, Commit & Mergetool",
    narrationLines: Object.values(NARRATION),
    extras: {
      conflictBranch: true,
      stagedFile: true,
    },
  });
});

test.beforeEach(({ }, testInfo) => {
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

test("Episode 6: git chat log, diff, commit, and mergetool workflows", async ({
  page,
}) => {
  if (!ep) throw new Error("Episode context not initialized");
  const { demo, narrator, scopeServer, model } = ep;
  const paced = narrator.enabled;
  narrator.start();
  await installDemoCursor(page, paced);

  await showIntroSplash(page, narrator, {
    badge: "Episode 6",
    title: "Everyday AI Git Workflows",
    subtitle:
      "Purpose-built MCP assistants for history archaeology, scoped diff reviews, commit drafting, and merge conflicts.",
    commands: ["git chat log", "git chat diff", "git chat commit", "git chat mergetool"],
  });

  await page.goto(scopeServer.url);
  await expect(page.locator(".brand-view-pill")).toHaveText("History");
  await narrator.say(page, NARRATION.intro);

  // 1. `git chat log` via GitScope Chat UI
  await narrator.speakDuring(page, NARRATION.logChat, async () => {
    await openNavAndClick(page, "Chat", paced);
    await expect(
      page.getByRole("heading", { name: "New Git Chat Session" }),
    ).toBeVisible();
    await demoClick(page, page.locator(".chat-mode-card", { hasText: "History / Log" }), paced, 350);
    await demoType(page, page.getByLabel(/Model/), model, paced, 250);
    await demoType(
      page,
      page.getByLabel(/Optional Initial Prompt/),
      "When was telemetry added and on which branch?",
      paced,
      300,
    );
    await demoClick(page, page.getByRole("button", { name: "Start Chat Session" }), paced, 400);
    await expect(page.locator(".chat-msg.assistant").last()).toContainText(
      "demo_telemetry.rs",
      { timeout: 60000 },
    );
  });
  await demo.capture(page, "chat-log", "GitScope Chat in History / Log mode answering codebase archaeology questions via MCP.");

  // 2. `git chat diff` via Terminal
  await narrator.speakDuring(page, NARRATION.diffChat, async () => {
    await openNavAndClick(page, "Terminal", paced);
    const diffCmd = `git chat --model ${model} --prompt "Summarize this diff" diff HEAD~2..HEAD`;
    const diffOut = await runTerminalCommand(page, diffCmd, paced);
    demo.logCommand(diffCmd, diffOut);
  });
  await demo.capture(page, "terminal-chat-diff", "Scoped diff summary via git chat diff.");

  // 3. `git chat commit --dry-run` via Terminal
  await narrator.speakDuring(page, NARRATION.commitDraft, async () => {
    await demoClick(page, page.getByRole("button", { name: "Clear output" }), paced, 300);
    const commitCmd = `git chat --model ${model} commit --dry-run`;
    const commitOut = await runTerminalCommand(page, commitCmd, paced);
    demo.logCommand(commitCmd, commitOut);
  });
  await demo.capture(page, "terminal-chat-commit", "AI-drafted conventional commit message via git chat commit --dry-run.");

  // 4. `git chat mergetool` on a real merge conflict via Terminal
  await narrator.speakDuring(page, NARRATION.mergetool, async () => {
    await demoClick(page, page.getByRole("button", { name: "Clear output" }), paced, 300);
    await runTerminalCommand(page, "git reset HEAD docs/release-checklist.md", paced);
    const entries = page.locator(".terminal-output > div");
    const before = await entries.count();
    await demoType(
      page,
      page.getByRole("textbox", { name: "Git command", exact: true }),
      "git merge conflict/config-port",
      paced,
      300,
    );
    await demoClick(page, page.getByRole("button", { name: "Run command" }), paced, 250);
    await expect(entries).toHaveCount(before + 1, { timeout: 30000 });

    const mergeToolCmd = `git chat --model ${model} --prompt "Resolve all conflicts and stage" mergetool`;
    const mergeOut = await runTerminalCommand(page, mergeToolCmd, paced);
    demo.logCommand(mergeToolCmd, mergeOut);
  });
  await demo.capture(page, "terminal-chat-mergetool", "MCP-driven merge conflict resolution via git chat mergetool.");

  await showOutroSplash(page, narrator);
});
