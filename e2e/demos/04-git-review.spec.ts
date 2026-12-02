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
    "Keep code reviews inside Git itself—portable, offline, span-anchored, and stored as JSON notes that travel alongside your commits.",
  cliCreate:
    "In the terminal, we start a named review session called api-audit, attach two span-anchored comments to README and the walkthrough guide, and verify every span against HEAD.",
  reviewsTab:
    "Opening the Reviews tab loads the persisted session from refs/notes/review/api-audit.json, complete with grouped comments and live Monaco code previews.",
  activateHistory:
    "Activating the session overlays an active review banner in History and surfaces our comments right inside the Commit Inspector Notes tab.",
  outro:
    "From the Reviews tab you can also recollect review notes into a commit or open a follow-up AI chat about any finding.",
} as const;

let ep: EpisodeContext | undefined;
let rawVideoPath: string | undefined;
let passed = false;

test.beforeAll(async () => {
  ep = await setupEpisode({
    slug: "04-git-review",
    title: "Episode 4 — Git-Native Code Reviews Stored in Git Notes (git review)",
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

test("Episode 4: Git-native span-anchored review sessions in CLI, Reviews tab, and History", async ({
  page,
}) => {
  if (!ep) throw new Error("Episode context not initialized");
  const { demo, narrator, scopeServer } = ep;
  const paced = narrator.enabled;
  narrator.start();
  await installDemoCursor(page, paced);

  await showIntroSplash(page, narrator, {
    badge: "Episode 4",
    title: "Git-Native Code Reviews",
    subtitle:
      "Portable, offline, span-anchored review comments stored directly in Git notes and browsed live in GitScope.",
    commands: ["git review start", "git review add", "git review verify", "refs/notes/review/*"],
    worktreeDir: ep.worktree.worktreeDir,
  });

  await page.goto(scopeServer.url);
  await expect(page.locator(".brand-view-pill")).toHaveText("History");
  await narrator.say(page, NARRATION.intro);

  await narrator.speakDuring(page, NARRATION.cliCreate, async () => {
    await openNavAndClick(page, "Terminal", paced);
    const sOut = await runTerminalCommand(page, "git review start api-audit", paced);
    demo.logCommand("git review start api-audit", sOut);

    const c1 =
      'git review add -p README.md --span 1:1-3:1 -m "Confirm suite name is updated in the main heading."';
    demo.logCommand(c1, await runTerminalCommand(page, c1, paced));

    const c2 =
      'git review add -p docs/scope-walkthrough.md --span 1:1-4:1 -m "Walkthrough steps match the current CLI."';
    demo.logCommand(c2, await runTerminalCommand(page, c2, paced));

    const vOut = await runTerminalCommand(page, "git review verify", paced);
    demo.logCommand("git review verify", vOut);
  });
  await demo.capture(page, "terminal-git-review", "Creating and verifying span-anchored review comments via git review.");

  await narrator.speakDuring(page, NARRATION.reviewsTab, async () => {
    await page.reload();
    await expect(page.locator(".brand-view-pill")).toHaveText("History");
    await openNavAndClick(page, "Reviews", paced);
    await expect(page.locator(".review-tab-sessions-panel")).toBeVisible();
    const item = page.locator(".review-tab-session-item", {
      hasText: "api-audit",
    });
    await expect(item).toBeVisible({ timeout: 15000 });
    await demoClick(page, item, paced, 450);
    await expect(page.locator(".review-tab-comment-card")).toHaveCount(2);
    await demoClick(page, page.locator(".review-tab-comment-card").nth(1), paced, 550);
    await expect(
      page.locator(".review-tab-preview-body .monaco-editor"),
    ).toBeVisible();
  });
  await demo.capture(page, "reviews-tab-browse", "Reviews tab browsing api-audit comments with live Monaco preview.");

  await narrator.speakDuring(page, NARRATION.activateHistory, async () => {
    await demoClick(page, page.getByRole("button", { name: "Activate", exact: true }), paced, 450);
    await openNavAndClick(page, "History", paced);
    await expect(page.locator(".review-active-banner")).toContainText(
      "refs/notes/review/api-audit.json",
    );
    await expect(page.locator(".review-active-banner")).toContainText(
      "Comments (2)",
    );
    await demoClick(
      page,
      page.getByRole("tablist", { name: "Commit inspector tabs" }).getByRole("tab", { name: /Notes/ }),
      paced,
      500,
    );
    await expect(page.locator(".inspector-note-text")).toContainText(
      "Confirm suite name is updated",
    );
  });
  await demo.capture(page, "history-active-review", "History view showing active review banner and persisted review notes.");

  await narrator.say(page, NARRATION.outro, 300);
  await showOutroSplash(page, narrator);
});
