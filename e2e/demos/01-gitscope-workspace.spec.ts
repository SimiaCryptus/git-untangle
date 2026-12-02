import { test, expect } from "@playwright/test";
import {
  demoClick,
  demoSelect,
  installDemoCursor,
  openNavAndClick,
  setupEpisode,
  showIntroSplash,
  showOutroSplash,
  type EpisodeContext,
} from "../fixtures/demoHarness";

const NARRATION = {
  intro:
    "Welcome to GitScope, a dockable visual Git workspace built for deep repository inspection. Every commit, diff, and file is immediately interactive.",
  layouts:
    "Switch between Columns, Stacked, and Default layouts in one click, or float the Commit Inspector into its own window and dock it right back.",
  diffAndFile:
    "Step directly between diff hunks with Next change, toggle between Diff and full File mode, and focus the commit graph on a single file's history.",
  compareBranches:
    "Compare branches right inside the same History view to inspect ahead and behind commits side by side.",
  workingFiles:
    "Finally, open Working files from the floating navigation menu to inspect live unstaged edits alongside your repository tree.",
} as const;

let ep: EpisodeContext | undefined;
let rawVideoPath: string | undefined;
let passed = false;

test.beforeAll(async () => {
  ep = await setupEpisode({
    slug: "01-gitscope-workspace",
    title: "Episode 1 — Meet GitScope: Dockable Visual Git Inspection",
    narrationLines: Object.values(NARRATION),
    extras: {
      featureBranch: true,
      dirtyWorkingFile: true,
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

test("Episode 1: Meet GitScope — dockable panels, diff/file viewer, branch compare, and working files", async ({
  page,
}) => {
  if (!ep) throw new Error("Episode context not initialized");
  const { demo, narrator, scopeServer } = ep;
  const paced = narrator.enabled;
  narrator.start();
  await installDemoCursor(page, paced);

  await showIntroSplash(page, narrator, {
    badge: "Episode 1",
    title: "Meet GitScope",
    subtitle:
      "A dockable visual Git workspace for exploring commit graphs, diffs, branch comparisons, and live working files.",
    commands: ["git scope", "History", "Compare branches", "Working files"],
    worktreeDir: ep.worktree.worktreeDir,
  });

  await page.goto(scopeServer.url);
  await expect(page.locator(".brand-view-pill")).toHaveText("History");
  await expect(page.locator(".commit-row").first()).toBeVisible();
  await expect(page.locator(".monaco-diff-editor")).toBeVisible();

  await narrator.say(page, NARRATION.intro);
  await demo.capture(page, "history-overview", "GitScope History workspace with Commit Graph, Commit Inspector, and Monaco diff editor.");

  await narrator.speakDuring(page, NARRATION.layouts, async () => {
    await demoClick(page, page.locator(".dock-preset-btn", { hasText: "Columns" }), paced, 650);
    await demoClick(page, page.locator(".dock-preset-btn", { hasText: "Default" }), paced, 500);
    await demoClick(page, page.getByRole("button", { name: "Float Commit inspector" }), paced, 800);
    await expect(page.locator(".dock-floating-window")).toHaveCount(1);
    await demoClick(page, page.getByRole("button", { name: "Dock Commit inspector" }).first(), paced, 500);
    await expect(page.locator(".dock-floating-window")).toHaveCount(0);
  });
  demo.log("Demonstrated Columns/Default layout presets and floating/docking the Commit Inspector.");

  await narrator.speakDuring(page, NARRATION.diffAndFile, async () => {
    await demoClick(page, page.getByRole("button", { name: "Next change" }), paced, 600);
    await demoClick(
      page,
      page.getByRole("group", { name: "File viewer mode" }).getByRole("button", { name: "File" }),
      paced,
      700,
    );
    await expect(page.getByLabel("Read-only code")).toBeVisible();
    await demoClick(
      page,
      page.getByRole("group", { name: "File viewer mode" }).getByRole("button", { name: "Diff" }),
      paced,
      500,
    );
    await expect(page.locator(".monaco-diff-editor")).toBeVisible();
    await demoClick(page, page.getByRole("button", { name: "Focus file history" }), paced, 750);
    await expect(page.locator(".path-filter-banner")).toBeVisible();
    await demoClick(page, page.getByRole("button", { name: "Clear filter" }), paced, 400);
  });
  await demo.capture(page, "diff-and-file-focus", "Monaco Diff/File viewer with hunk navigation and file history focus.");

  await narrator.speakDuring(page, NARRATION.compareBranches, async () => {
    await demoClick(
      page,
      page.getByRole("group", { name: "History mode" }).getByRole("button", { name: "Compare branches" }),
      paced,
      450,
    );
    await expect(page.getByLabel("Base branch")).toBeVisible();
    await expect(page.getByLabel("Compare branch")).toBeVisible();
    await demoSelect(page, page.getByLabel("Base branch"), "feature/telemetry", paced, 600);
    await expect(page.locator(".compare-summary")).toBeVisible();
  });
  await demo.capture(page, "compare-branches", "Compare branches mode inspecting demo/scope-case-study against feature/telemetry.");

  await narrator.speakDuring(page, NARRATION.workingFiles, async () => {
    await openNavAndClick(page, "Working files", paced);
    await expect(page.locator(".brand-view-pill")).toHaveText("Working files");
    await expect(page.getByText("working-note.md").first()).toBeVisible();
  });
  await demo.capture(page, "working-files", "Working files view displaying live unstaged workspace edits.");

  await showOutroSplash(page, narrator);
});
