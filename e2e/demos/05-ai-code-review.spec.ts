import { test, expect } from "@playwright/test";
import {
  demoClick,
  demoType,
  installDemoCursor,
  openNavAndClick,
  setupEpisode,
  showIntroSplash,
  showOutroSplash,
  type EpisodeContext,
} from "../fixtures/demoHarness";

const NARRATION = {
  intro:
    "Run an AI reviewer that reads your diff or entire codebase against your team's rubric and writes real span-anchored Git review notes.",
  launchChat:
    "In GitScope Chat, we pick Code Review mode, name the session ai-code-review, target HEAD, and start the session.",
  mcpTools:
    "The assistant calls MCP review tools to load the repository rubric, open the session, and persist inline comments directly into git notes.",
  browseReviews:
    "Switching to the Reviews tab shows both AI-authored findings grouped by file, with live Monaco previews highlighting the exact commented lines.",
  chatFollowUp:
    "Clicking Chat about this review jumps straight back into an embedded chat pre-loaded with the review context—and from the CLI you can also pass dash-dash-full to audit an entire commit snapshot.",
} as const;

let ep: EpisodeContext | undefined;
let rawVideoPath: string | undefined;
let passed = false;

test.beforeAll(async () => {
  ep = await setupEpisode({
    slug: "05-ai-code-review",
    title: "Episode 5 — AI Code Reviews & Full-Codebase Audits (git chat review)",
    narrationLines: Object.values(NARRATION),
    extras: {
      reviewRubric:
        "Check documentation clarity, CLI flag consistency, and clean separation of concerns.",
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

test("Episode 5: AI code review via MCP tools, Reviews tab inspection, and chat handoff", async ({
  page,
}) => {
  if (!ep) throw new Error("Episode context not initialized");
  const { demo, narrator, scopeServer, model } = ep;
  const paced = narrator.enabled;
  narrator.start();
  await installDemoCursor(page, paced);

  await showIntroSplash(page, narrator, {
    badge: "Episode 5",
    title: "AI Code Reviews & Audits",
    subtitle:
      "Run rubric-guided AI code reviews via MCP tools that persist span-anchored comments directly into Git notes.",
    commands: ["git chat review", "--full", "untangle.reviewRubric", "Reviews tab"],
    worktreeDir: ep.worktree.worktreeDir,
  });

  await page.goto(scopeServer.url);
  await expect(page.locator(".brand-view-pill")).toHaveText("History");
  await narrator.say(page, NARRATION.intro);

  await narrator.speakDuring(page, NARRATION.launchChat, async () => {
    await openNavAndClick(page, "Chat", paced);
    await expect(
      page.getByRole("heading", { name: "New Git Chat Session" }),
    ).toBeVisible();
    await demoClick(page, page.locator(".chat-mode-card", { hasText: "Code Review" }), paced, 350);
    await demoType(page, page.getByLabel(/Review Session/), "ai-code-review", paced, 250);
    await demoType(page, page.getByLabel(/Target Commit \/ Revision/), "HEAD", paced, 250);
    await demoType(page, page.getByLabel(/Model/), model, paced, 250);
    await demoType(
      page,
      page.getByLabel(/Optional Initial Prompt/),
      "Review HEAD against our rubric and attach inline comments.",
      paced,
      300,
    );
    await demoClick(page, page.getByRole("button", { name: "Start Chat Session" }), paced, 400);
  });

  await narrator.speakDuring(page, NARRATION.mcpTools, async () => {
    await expect(page.locator(".chat-msg.assistant").last()).toContainText(
      "ai-code-review",
      { timeout: 60000 },
    );
    await expect(page.locator(".chat-tool-card").first()).toBeVisible({
      timeout: 30000,
    });
  });
  await demo.capture(page, "chat-ai-review", "GitScope Chat executing MCP review tools and persisting inline comments.");

  await narrator.speakDuring(page, NARRATION.browseReviews, async () => {
    await openNavAndClick(page, "Reviews", paced);
    await expect(page.locator(".review-tab-sessions-panel")).toBeVisible();
    const item = page.locator(".review-tab-session-item", {
      hasText: "ai-code-review",
    });
    await expect(item).toBeVisible({ timeout: 15000 });
    await demoClick(page, item, paced, 450);
    await expect(page.locator(".review-tab-comment-card")).toHaveCount(2);
    await demoClick(page, page.locator(".review-tab-comment-card").nth(1), paced, 550);
    await expect(
      page.locator(".review-tab-preview-body .monaco-editor"),
    ).toBeVisible();
  });
  await demo.capture(page, "reviews-ai-findings", "Reviews tab displaying AI-authored comments with live Monaco preview.");

  await narrator.speakDuring(page, NARRATION.chatFollowUp, async () => {
    await demoClick(page, page.getByRole("button", { name: "Chat about this review" }), paced, 500);
    await expect(page.locator(".brand-view-pill")).toHaveText("Chat");
  });
  await demo.capture(page, "chat-about-review", "One-click handoff from Reviews tab back into Chat.");

  await showOutroSplash(page, narrator);
});
