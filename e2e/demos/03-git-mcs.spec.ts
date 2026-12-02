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
    "Reviewing a 16-kilobyte bulk rename hides the one hand-written line that actually matters. Minimum Change Scripts separate mechanical refactors from human edits.",
  deriveMcs:
    "We run git mcs on HEAD to derive a compact shell script, inspect its compression stats, and verify that replaying it reproduces the exact Git tree.",
  inspectNote:
    "Back in History, the commit now displays an MCS compression badge, and the Commit Inspector Notes tab shows the syntax-highlighted sed script and tiny residual.",
  splitMcs:
    "Running git mcs split explodes the commit into an mcs body commit for the mechanical rename and an mcs residual commit for the hand-written edit.",
  inspectResidual:
    "Reviewers can skip the bulk rename completely and jump straight to the residual commit, seeing only the single hand-edited paragraph in README.",
  outro:
    "Because MCS scripts live in refs/notes/mcs, you can share them with teammates or replay the body onto another branch with git mcs apply.",
} as const;

let ep: EpisodeContext | undefined;
let rawVideoPath: string | undefined;
let passed = false;

test.beforeAll(async () => {
  ep = await setupEpisode({
    slug: "03-git-mcs",
    title: "Episode 3 — Compressing Bulk Refactors with Minimum Change Scripts (git mcs)",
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

test("Episode 3: Derive, verify, inspect, and split Minimum Change Scripts", async ({
  page,
}) => {
  if (!ep) throw new Error("Episode context not initialized");
  const { demo, narrator, scopeServer, model } = ep;
  const paced = narrator.enabled;
  narrator.start();
  await installDemoCursor(page, paced);

  await showIntroSplash(page, narrator, {
    badge: "Episode 3",
    title: "Minimum Change Scripts",
    subtitle:
      "Compress noisy bulk refactors into verifiable shell scripts and isolate the hand-written edits that actually need review.",
    commands: ["git mcs", "git mcs verify", "git mcs split", "refs/notes/mcs"],
    worktreeDir: ep.worktree.worktreeDir,
  });

  await page.goto(scopeServer.url);
  await expect(page.locator(".brand-view-pill")).toHaveText("History");
  const sedRow = page.locator(".commit-row", {
    hasText: "Bulk rename git-untangle to git-untangle-suite across docs",
  });
  await expect(sedRow).toBeVisible();

  await narrator.say(page, NARRATION.problem);
  await demo.capture(page, "noisy-bulk-rename", "Bulk rename commit spanning 8 documentation files before MCS compression.");

  await narrator.speakDuring(page, NARRATION.deriveMcs, async () => {
    await openNavAndClick(page, "Terminal", paced);
    const deriveOut = await runTerminalCommand(
      page,
      `git mcs HEAD --model ${model}`,
      paced,
    );
    demo.logCommand(`git mcs HEAD --model ${model}`, deriveOut);
    const statsOut = await runTerminalCommand(page, "git mcs show HEAD --stats", paced);
    demo.logCommand("git mcs show HEAD --stats", statsOut);
    const verifyOut = await runTerminalCommand(page, "git mcs verify HEAD", paced);
    demo.logCommand("git mcs verify HEAD", verifyOut);
  });
  await demo.capture(page, "terminal-mcs", "Deriving, inspecting compression stats, and verifying the Minimum Change Script.");

  await narrator.speakDuring(page, NARRATION.inspectNote, async () => {
    await openNavAndClick(page, "History", paced);
    await expect(sedRow).toBeVisible();
    const badge = sedRow.locator(".ref.mcs");
    await expect(badge).toBeVisible();
    await demoClick(page, sedRow, paced, 450);
    await demoClick(
      page,
      page.getByRole("tablist", { name: "Commit inspector tabs" }).getByRole("tab", { name: /Notes/ }),
      paced,
      500,
    );
    await expect(
      page.locator('.inspector-note-script[data-language="shell"] .monaco-editor'),
    ).toBeVisible();
  });
  await demo.capture(page, "history-mcs-note", "MCS badge and syntax-highlighted sed script in the Commit Inspector Notes tab.");

  await narrator.speakDuring(page, NARRATION.splitMcs, async () => {
    await openNavAndClick(page, "Terminal", paced);
    await demoClick(page, page.getByRole("button", { name: "Clear output" }), paced, 300);
    const splitOut = await runTerminalCommand(page, "git mcs split HEAD", paced);
    demo.logCommand("git mcs split HEAD", splitOut);
  });

  await narrator.speakDuring(page, NARRATION.inspectResidual, async () => {
    await openNavAndClick(page, "History", paced);
    const residualRow = page
      .locator(".commit-row", { hasText: "[mcs:residual]" })
      .first();
    await expect(residualRow).toBeVisible();
    await demoClick(page, residualRow, paced, 450);
    const inspectorTabs = page.getByRole("tablist", {
      name: "Commit inspector tabs",
    });
    await demoClick(page, inspectorTabs.getByRole("tab", { name: /Files/ }), paced, 450);
    await demoClick(
      page,
      page.locator(".inspector-files").getByRole("button", { name: /README\.md/ }),
      paced,
      500,
    );
    await expect(page.locator(".monaco-diff-editor")).toBeVisible();
    await demoClick(page, page.getByRole("button", { name: "Next change" }), paced, 500);
    await demoClick(page, inspectorTabs.getByRole("tab", { name: "Details" }), paced, 350);
  });
  await demo.capture(page, "mcs-split-residual", "Isolated mcs:residual commit showing only the single hand-edited line in README.md.");

  await narrator.say(page, NARRATION.outro, 300);
  await showOutroSplash(page, narrator);
});
