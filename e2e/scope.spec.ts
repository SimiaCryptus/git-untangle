import path from "node:path";
import { test, expect } from "@playwright/test";
import { DemoNarrator, DemoReport } from "@cognotik/e2e-demo-kit";
import {
  DEMO_ROOT,
  TOKENS_CSS_PATH,
  demoClick,
  demoType,
  gitIn,
  installDemoCursor,
  openNavAndClick,
  resolveConfiguredTheme,
  runTerminalCommand,
  showIntroSplash,
  showOutroSplash,
} from "./fixtures/demoHarness";
import {
  prepareDemoWorktree,
  resolveBinDir,
  startGitScope,
  startMockMcsLlmServer,
  type DemoWorktree,
  type MockLlmServer,
  type RunningScopeServer,
} from "./worktreeDemo";

const demo = new DemoReport({
  demoDir: DEMO_ROOT,
  demoRoot: DEMO_ROOT,
  title: "GitScope End-to-End Walkthrough",
  projectName: "git-untangle",
  tokensCssPath: TOKENS_CSS_PATH,
});
const narrator = new DemoNarrator();

const NARRATION = {
  intro:
    "Welcome to git scope. We are inspecting an isolated worktree with two messy commits: a tangled multi-concern commit and a bulk rename across eight documentation files.",
  untangleRun:
    "First, let us open the integrated terminal and run git untangle to decompose the tangled commit into independent atomic commits.",
  untangleHistory:
    "Back in the History view, the single tangled commit is now replaced by separate atomic commits in the graph, and we can inspect each diff cleanly in Monaco.",
  mcsRun:
    "Next, we run git mcs on the bulk rename commit to derive a Minimum Change Script, inspect its compression statistics, and verify that replaying it reproduces the exact tree.",
  mcsHistory:
    "Returning to History, the commit now carries an MCS compression badge, and the Notes tab displays the syntax-highlighted shell script alongside the tiny hand-edited residual.",
  mcsSplitRun:
    "Now we run git mcs split to separate the mechanical sed rename into an mcs body commit and isolate the hand-written edit into an mcs residual commit.",
  mcsSplitHistory:
    "In History, reviewers can skip the mechanical rename and jump straight to the residual commit, which contains only the single hand-edited note in README.",
  reviewRun:
    "Next, we start a git-native code review session from the terminal and attach a span-anchored review comment stored directly in git notes.",
  reviewHistory:
    "Activating the scope-demo review session loads the persisted review note and surfaces our comment right inside the History commit inspector.",
  chatReview:
    "Now let us switch to the Chat tab and launch an AI code review session. The assistant uses MCP review tools to inspect HEAD and persist inline comments.",
  reviewsTab:
    "Finally, we open the dedicated Reviews tab to browse the AI-authored inline comments with live Monaco code previews, plus one-click options to chat about the review or recollect it into a commit.",
  outro:
    "That completes the git scope end-to-end walkthrough: untangle, minimum change scripts, git-native reviews, and AI code review in one workspace.",
} as const;

let worktree: DemoWorktree | undefined;
let mockLlm: MockLlmServer | undefined;
let scopeServer: RunningScopeServer | undefined;
let rawVideoPath: string | undefined;
let demoPassed = false;
let mcsModel = process.env.GIT_SCOPE_DEMO_MODEL || "openai::demo-mcs";

test.beforeAll(async () => {
  demo.init();
  await narrator.prerender(Object.values(NARRATION));

  const binDir = resolveBinDir();
  worktree = prepareDemoWorktree();
  if (process.env.DEMO_THEME?.trim()) {
    gitIn(worktree.worktreeDir, [
      "config",
      "gitscope.theme",
      process.env.DEMO_THEME.trim(),
    ]);
  }
  demo.setTheme(resolveConfiguredTheme(worktree.worktreeDir));

  const extraEnv: Record<string, string> = {};
  if (!process.env.GIT_SCOPE_DEMO_MODEL) {
    mockLlm = await startMockMcsLlmServer();
    extraEnv.OPENAI_BASE_URL = mockLlm.baseUrl;
    extraEnv.OPENAI_API_KEY = "demo-local-key";
  }

  scopeServer = await startGitScope({
    worktreeDir: worktree.worktreeDir,
    binDir,
    extraEnv,
  });
});

test.beforeEach(({ }, testInfo) => {
  demo.startSection(testInfo.title);
});

test.afterEach(async ({ page }, testInfo) => {
  const video = page.video();
  if (video) {
    rawVideoPath = await video.path();
  }
  demoPassed = testInfo.status === "passed";
  demo.endSection(
    demoPassed ? "passed" : "failed",
    testInfo.duration,
  );
});

test.afterAll(async () => {
  try {
    if (demoPassed && narrator.enabled && rawVideoPath) {
      const composed = narrator.composeVideo(rawVideoPath, demo.demoDir, "demo");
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
    await scopeServer?.stop();
    await mockLlm?.stop();
    worktree?.cleanup();
  }
});

test("git scope end-to-end demo: untangle, mcs, mcs split, and review on an isolated worktree", async ({
  page,
}) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => {
    errors.push(e.message);
    console.log("PAGE ERROR", e.message);
  });

  if (!scopeServer || !worktree) {
    throw new Error("Demo environment failed to initialize");
  }

  const paced = narrator.enabled;
  narrator.start();
  await installDemoCursor(page, paced);

  await showIntroSplash(page, narrator, {
    badge: "Suite Overview",
    title: "git-untangle & GitScope",
    subtitle:
      "End-to-end walkthrough of commit untangling, Minimum Change Scripts, Git-native code reviews, and MCP-powered AI review.",
    commands: ["git untangle", "git mcs", "git review", "git chat review", "git scope"],
    worktreeDir: worktree.worktreeDir,
  });

  demo.log(
    `Prepared isolated linked git worktree on branch \`${worktree.branch}\` based on \`${worktree.baseOid.slice(0, 7)}\`.`,
  );
  demo.log(
    `Added case-study commits: tangled multi-concern commit \`${worktree.tangledOid.slice(0, 7)}\` and sed-compressible bulk rename \`${worktree.sedRefactorOid.slice(0, 7)}\`.`,
  );

  // 1. Open git-scope and inspect the initial History view
  await page.goto(scopeServer.url);
  await expect(page.locator(".brand-view-pill")).toHaveText("History");
  await expect(
    page.locator(".commit-row", {
      hasText: "Bulk rename git-untangle to git-untangle-suite across docs",
    }),
  ).toBeVisible();
  await expect(
    page.locator(".commit-row", {
      hasText: "Tangled: add scope guide, demo config, and telemetry helper",
    }),
  ).toBeVisible();
  await expect(page.locator(".monaco-diff-editor")).toBeVisible();

  const initialCommitCount = await page.locator(".commit-row").count();
  expect(initialCommitCount).toBeGreaterThanOrEqual(3);

  await narrator.say(page, NARRATION.intro);

  await demo.capture(
    page,
    "initial-history",
    "Initial git-scope History UI on the prepared worktree showing the tangled commit and sed-generated bulk-rename commit.",
  );

  // 2. Demo `git untangle` in the GitScope UI terminal, then inspect the untangled DAG in History
  const untangleCmd = "git untangle HEAD~1 --no-llm --emit branch,replace";
  const untangleOut = await narrator.speakDuring(
    page,
    NARRATION.untangleRun,
    async () => {
      await openNavAndClick(page, "Terminal", paced);
      await expect(
        page.getByRole("heading", { name: "Git terminal" }),
      ).toBeVisible();
      return runTerminalCommand(page, untangleCmd, paced);
    },
  );
  demo.logCommand(untangleCmd, untangleOut);

  await demo.capture(
    page,
    "terminal-git-untangle",
    "GitScope Terminal after running `git untangle HEAD~1 --no-llm --emit branch,replace` to decompose the tangled commit.",
  );

  await narrator.speakDuring(
    page,
    NARRATION.untangleHistory,
    async () => {
      await openNavAndClick(page, "History", paced);
      await expect(page.locator(".brand-view-pill")).toHaveText("History");

      // The single tangled commit is replaced by multiple atomic commits via `refs/replace/`
      const postUntangleCount = await page.locator(".commit-row").count();
      expect(postUntangleCount).toBeGreaterThan(initialCommitCount);
      demo.log(
        `History UI refreshed after \`git untangle\`: visible commits grew from ${initialCommitCount} to ${postUntangleCount} via \`refs/replace/\` and the emitted untangle branch.`,
      );

      // Click one of the exploded atomic commits to inspect its focused diff
      const atomicRow = page.locator(".commit-row", {
        hasText: "Add demo_telemetry.rs: add_file",
      });
      await expect(atomicRow).toBeVisible();
      await demoClick(page, atomicRow, paced, 450);
      const inspectorTabs = page.getByRole("tablist", {
        name: "Commit inspector tabs",
      });
      await demoClick(page, inspectorTabs.getByRole("tab", { name: /Files/ }), paced, 400);
      await demoClick(
        page,
        page.locator(".inspector-files").getByRole("button", { name: /demo_telemetry\.rs/ }),
        paced,
        500,
      );
      await expect(page.locator(".monaco-diff-editor")).toBeVisible();
      await demoClick(page, inspectorTabs.getByRole("tab", { name: "Details" }), paced, 350);
    },
  );
  const inspectorTabs = page.getByRole("tablist", {
    name: "Commit inspector tabs",
  });
  demo.log(
    "Selected untangled atomic commit `Add demo_telemetry.rs` in History UI and verified its isolated diff in Monaco.",
  );

  await demo.capture(
    page,
    "history-after-untangle",
    "History UI after `git untangle`, displaying the exploded atomic commits in the DAG and inspecting an atomic diff.",
  );

  // 3. Demo `git mcs` on the sed-compressible commit in the GitScope UI terminal, then examine the MCS badge & script note in History
  const mcsDeriveCmd = `git mcs HEAD --model ${mcsModel}`;
  const mcsStatsCmd = "git mcs show HEAD --stats";
  const mcsVerifyCmd = "git mcs verify HEAD";

  await narrator.speakDuring(
    page,
    NARRATION.mcsRun,
    async () => {
      await openNavAndClick(page, "Terminal", paced);
      await demoClick(page, page.getByRole("button", { name: "Clear output" }), paced, 300);

      const mcsDeriveOut = await runTerminalCommand(page, mcsDeriveCmd, paced);
      demo.logCommand(mcsDeriveCmd, mcsDeriveOut);

      const mcsStatsOut = await runTerminalCommand(page, mcsStatsCmd, paced);
      demo.logCommand(mcsStatsCmd, mcsStatsOut);

      const mcsVerifyOut = await runTerminalCommand(page, mcsVerifyCmd, paced);
      demo.logCommand(mcsVerifyCmd, mcsVerifyOut);
    },
  );

  await demo.capture(
    page,
    "terminal-git-mcs",
    "GitScope Terminal after deriving, inspecting stats for, and verifying the Minimum Change Script (`git mcs`) on the sed-generated commit.",
  );

  let badgeText = "";
  await narrator.speakDuring(
    page,
    NARRATION.mcsHistory,
    async () => {
      await openNavAndClick(page, "History", paced);
      const sedCommitRow = page.locator(".commit-row", {
        hasText: "Bulk rename git-untangle to git-untangle-suite across docs",
      });
      await expect(sedCommitRow).toBeVisible();
      const mcsBadge = sedCommitRow.locator(".ref.mcs");
      await expect(mcsBadge).toBeVisible();
      badgeText = (await mcsBadge.textContent()) ?? "";
      expect(badgeText).toMatch(/^MCS \d+(\.\d+)?%$/);

      await demoClick(page, sedCommitRow, paced, 450);
      await expect(page.locator(".inspector-body .pill.mcs")).toHaveText(
        badgeText,
      );

      const notesTab = page
        .getByRole("tablist", { name: "Commit inspector tabs" })
        .getByRole("tab", { name: /Notes/ });
      await expect(notesTab).toBeVisible();
      await demoClick(page, notesTab, paced, 500);
      await expect(
        page.locator(
          '.inspector-note-script[data-language="shell"] .monaco-editor',
        ),
      ).toBeVisible();
    },
  );

  demo.log(
    `Verified History UI displays \`${badgeText}\` compression badge on the commit row, Commit Inspector pill, and syntax-highlighted shell script in the Notes tab.`,
  );

  await demo.capture(
    page,
    "history-mcs-badge-and-note",
    `History UI showing the \`${badgeText}\` badge and syntax-highlighted MCS script (sed body + residual) in the Commit Inspector Notes tab.`,
  );

  // 4. Demo `git mcs split` in the GitScope UI terminal, then examine `mcs:body` and `mcs:residual` in History
  const mcsSplitCmd = "git mcs split HEAD";
  const mcsSplitOut = await narrator.speakDuring(
    page,
    NARRATION.mcsSplitRun,
    async () => {
      await openNavAndClick(page, "Terminal", paced);
      await demoClick(page, page.getByRole("button", { name: "Clear output" }), paced, 300);
      return runTerminalCommand(page, mcsSplitCmd, paced);
    },
  );
  demo.logCommand(mcsSplitCmd, mcsSplitOut);

  await demo.capture(
    page,
    "terminal-git-mcs-split",
    "GitScope Terminal after running `git mcs split HEAD` to separate the mechanical `sed` body from the hand-edited residual.",
  );

  const residualRow = page
    .locator(".commit-row", { hasText: "[mcs:residual]" })
    .first();
  const bodyRow = page
    .locator(".commit-row", { hasText: "[mcs:body]" })
    .first();

  await narrator.speakDuring(
    page,
    NARRATION.mcsSplitHistory,
    async () => {
      await openNavAndClick(page, "History", paced);
      await expect(residualRow).toBeVisible();
      await expect(bodyRow).toBeVisible();

      // Inspect the residual commit: only the single hand-edited line in README.md
      await demoClick(page, residualRow, paced, 450);
      await demoClick(page, inspectorTabs.getByRole("tab", { name: /Files/ }), paced, 400);
      await demoClick(
        page,
        page.locator(".inspector-files").getByRole("button", { name: /README\.md/ }),
        paced,
        500,
      );
      await expect(page.locator(".monaco-diff-editor")).toBeVisible();
      // Jump directly to the single hand-edited residual hunk at the bottom of README.md
      await demoClick(page, page.getByRole("button", { name: "Next change" }), paced, 500);
      await demoClick(page, inspectorTabs.getByRole("tab", { name: "Details" }), paced, 350);
    },
  );
  demo.log(
    "Verified `git mcs split` produced `mcs:body` (mechanical sed rename) and `mcs:residual` (hand-edited README note) in the History UI.",
  );

  await demo.capture(
    page,
    "history-after-mcs-split",
    "History UI after `git mcs split`, showing `mcs:residual` and `mcs:body` commits with the isolated hand-edited residual diff.",
  );

  // 5. Demo `git review` in the GitScope UI terminal, then inspect the review session in History
  const reviewStartCmd = "git review start scope-demo";
  const reviewAddCmd =
    'git review add -p README.md --span 1:1-3:1 -m "Verified suite branding migration and clean MCS residual."';
  const reviewShowCmd = "git review show HEAD";

  await narrator.speakDuring(
    page,
    NARRATION.reviewRun,
    async () => {
      await openNavAndClick(page, "Terminal", paced);
      await demoClick(page, page.getByRole("button", { name: "Clear output" }), paced, 300);

      const reviewStartOut = await runTerminalCommand(page, reviewStartCmd, paced);
      demo.logCommand(reviewStartCmd, reviewStartOut);

      const reviewAddOut = await runTerminalCommand(page, reviewAddCmd, paced);
      demo.logCommand(reviewAddCmd, reviewAddOut);

      const reviewShowOut = await runTerminalCommand(page, reviewShowCmd, paced);
      demo.logCommand(reviewShowCmd, reviewShowOut);
    },
  );

  await demo.capture(
    page,
    "terminal-git-review",
    "GitScope Terminal after starting review session `scope-demo` and attaching a span-anchored comment via `git review`.",
  );

  await narrator.speakDuring(
    page,
    NARRATION.reviewHistory,
    async () => {
      // Reload to ensure review sessions persisted in refs/notes/review/*.json are loaded fresh
      await page.reload();
      await expect(page.locator(".brand-view-pill")).toHaveText("History");

      // Activate `scope-demo` from the Reviews tab, then inspect it in History
      await openNavAndClick(page, "Reviews", paced);
      await expect(page.locator(".review-tab-sessions-panel")).toBeVisible();
      const scopeDemoItem = page.locator(".review-tab-session-item", {
        hasText: "scope-demo",
      });
      await expect(scopeDemoItem).toBeVisible({ timeout: 15000 });
      await expect(scopeDemoItem).toContainText("1");
      await demoClick(page, scopeDemoItem, paced, 400);
      await demoClick(page, page.getByRole("button", { name: "Activate", exact: true }), paced, 400);

      await openNavAndClick(page, "History", paced);
      await expect(page.locator(".brand-view-pill")).toHaveText("History");
      await expect(page.locator(".review-active-banner")).toContainText(
        "refs/notes/review/scope-demo.json",
      );
      await expect(page.locator(".review-active-banner")).toContainText(
        "Comments (1)",
      );

      await demoClick(page, residualRow, paced, 400);
      const inspectorNotesTab = page
        .getByRole("tablist", { name: "Commit inspector tabs" })
        .getByRole("tab", { name: /Notes/ });
      await expect(inspectorNotesTab).toBeVisible();
      await demoClick(page, inspectorNotesTab, paced, 450);
      await expect(page.locator(".inspector-note-text")).toContainText(
        "Verified suite branding migration and clean MCS residual.",
      );
    },
  );

  demo.log(
    "Activated `scope-demo` review session in History UI and verified the span-anchored review comment persisted at `refs/notes/review/scope-demo.json`.",
  );

  await demo.capture(
    page,
    "history-review-session",
    "History UI with the active `scope-demo` review session showing the review comment created from the terminal via `git review`.",
  );

  // 6. Demo `git chat review` in the Chat tab to perform an AI code review via MCP tools
  await narrator.speakDuring(
    page,
    NARRATION.chatReview,
    async () => {
      await openNavAndClick(page, "Chat", paced);
      await expect(
        page.getByRole("heading", { name: "New Git Chat Session" }),
      ).toBeVisible();

      await demoClick(page, page.locator(".chat-mode-card", { hasText: "Code Review" }), paced, 350);
      await demoType(page, page.getByLabel(/Review Session/), "ai-code-review", paced, 250);
      await demoType(page, page.getByLabel(/Target Commit \/ Revision/), "HEAD", paced, 250);
      await demoType(page, page.getByLabel(/Model/), mcsModel, paced, 250);
      await demoType(
        page,
        page.getByLabel(/Optional Initial Prompt/),
        "Review HEAD and attach inline comments to the ai-code-review session.",
        paced,
        300,
      );

      await demoClick(page, page.getByRole("button", { name: "Start Chat Session" }), paced, 400);

      await expect(page.locator(".chat-msg.assistant").last()).toContainText(
        "ai-code-review",
        { timeout: 60000 },
      );
      await expect(page.locator(".chat-tool-card").first()).toBeVisible({
        timeout: 30000,
      });
    },
  );

  demo.log(
    "Launched `git chat review` in the Chat tab, ran MCP review tools (`review_start_session` and `review_add_comment`), and generated the `ai-code-review` session on `HEAD`.",
  );

  await demo.capture(
    page,
    "chat-code-review",
    "GitScope Chat in `git chat review` mode performing an MCP-backed code review and persisting inline comments into `refs/notes/review/ai-code-review.json`.",
  );

  // 7. Browse the newly created review in the dedicated Reviews tab
  await narrator.speakDuring(
    page,
    NARRATION.reviewsTab,
    async () => {
      await openNavAndClick(page, "Reviews", paced);
      await expect(page.locator(".review-tab-sessions-panel")).toBeVisible();

      const aiReviewItem = page.locator(".review-tab-session-item", {
        hasText: "ai-code-review",
      });
      await expect(aiReviewItem).toBeVisible({ timeout: 15000 });
      await demoClick(page, aiReviewItem, paced, 450);

      await expect(
        page.getByRole("heading", { name: /Comments · ai-code-review/ }),
      ).toBeVisible();
      await expect(
        page.getByRole("button", { name: "Chat about this review" }),
      ).toBeVisible();
      await expect(
        page.getByRole("button", { name: "Recollect into commit" }),
      ).toBeVisible();

      const reviewCommentsList = page.locator(".review-tab-comments");
      await expect(reviewCommentsList).toContainText("README.md");
      await expect(reviewCommentsList).toContainText(
        "docs/scope-walkthrough.md",
      );
      const reviewCards = page.locator(".review-tab-comment-card");
      await expect(reviewCards).toHaveCount(2);

      // Click the second comment to browse its code preview in Monaco
      await demoClick(page, reviewCards.nth(1), paced, 550);
      await expect(
        page.locator(".review-tab-preview-body .monaco-editor"),
      ).toBeVisible();
    },
  );

  demo.log(
    "Opened the dedicated Reviews tab, selected `ai-code-review`, browsed both AI-authored inline comments with live Monaco code previews, and verified the Recollect and embedded Chat quick link controls.",
  );

  await demo.capture(
    page,
    "reviews-tab-browse",
    "Dedicated Reviews tab browsing the `ai-code-review` session created via Chat, showing inline comment cards, Monaco file preview, Recollect control, and the quick link to chat about the review.",
  );

  await narrator.say(page, NARRATION.outro, 400);
  await showOutroSplash(page, narrator);

  expect(errors).toEqual([]);
});
