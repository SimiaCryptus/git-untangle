import { test, expect, type Page } from "@playwright/test";
import { DemoReport } from "./demoReport";
import {
  prepareDemoWorktree,
  resolveBinDir,
  startGitScope,
  startMockMcsLlmServer,
  type DemoWorktree,
  type MockLlmServer,
  type RunningScopeServer,
} from "./worktreeDemo";

const demo = new DemoReport();

let worktree: DemoWorktree | undefined;
let mockLlm: MockLlmServer | undefined;
let scopeServer: RunningScopeServer | undefined;
let mcsModel = process.env.GIT_SCOPE_DEMO_MODEL || "openai::demo-mcs";

test.beforeAll(async () => {
  demo.init();

  const binDir = resolveBinDir();
  worktree = prepareDemoWorktree();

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

test.beforeEach(({}, testInfo) => {
  demo.startSection(testInfo.title);
});

test.afterEach(({}, testInfo) => {
  demo.endSection(
    testInfo.status === "passed" ? "passed" : "failed",
    testInfo.duration,
  );
});

test.afterAll(async () => {
  demo.write();
  await scopeServer?.stop();
  await mockLlm?.stop();
  worktree?.cleanup();
});

async function openNavAndClick(page: Page, label: string) {
  await page.getByRole("button", { name: "Toggle navigation" }).click();
  await page
    .locator(".floating-nav")
    .getByRole("button", { name: label, exact: true })
    .click();
}

async function runTerminalCommand(page: Page, command: string): Promise<string> {
  const entries = page.locator(".terminal-output > div");
  const beforeCount = await entries.count();
  await page.getByLabel("Git command").fill(command);
  await page.getByRole("button", { name: "Run command" }).click();
  await expect(entries).toHaveCount(beforeCount + 1, { timeout: 60000 });
  const output = (await entries.last().locator("pre").textContent()) ?? "";
  expect(
    output,
    `Terminal command failed: ${command}\nOutput: ${output}`,
  ).not.toContain("Command failed — see error message.");
  return output;
}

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

  demo.log(
    `Prepared isolated linked git worktree on branch \`${worktree.branch}\` based on \`${worktree.baseOid.slice(0, 7)}\`.`,
  );
  demo.log(
    `Added case-study commits: tangled multi-concern commit \`${worktree.tangledOid.slice(0, 7)}\` and sed-compressible bulk rename \`${worktree.sedRefactorOid.slice(0, 7)}\`.`,
  );

  // 1. Open git-scope and inspect the initial History view
  await page.goto(scopeServer.url);
  await expect(page.getByRole("heading", { name: "History" })).toBeVisible();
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

  await demo.capture(
    page,
    "initial-history",
    "Initial git-scope History UI on the prepared worktree showing the tangled commit and sed-generated bulk-rename commit.",
  );

  // 2. Demo `git untangle` in the GitScope UI terminal, then inspect the untangled DAG in History
  await openNavAndClick(page, "Terminal");
  await expect(
    page.getByRole("heading", { name: "Git terminal" }),
  ).toBeVisible();

  const untangleCmd = "git untangle HEAD~1 --no-llm --emit branch,replace";
  const untangleOut = await runTerminalCommand(page, untangleCmd);
  demo.logCommand(untangleCmd, untangleOut);

  await demo.capture(
    page,
    "terminal-git-untangle",
    "GitScope Terminal after running `git untangle HEAD~1 --no-llm --emit branch,replace` to decompose the tangled commit.",
  );

  await openNavAndClick(page, "History");
  await expect(page.getByRole("heading", { name: "History" })).toBeVisible();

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
  await atomicRow.click();
  const inspectorTabs = page.getByRole("tablist", {
    name: "Commit inspector tabs",
  });
  await inspectorTabs.getByRole("tab", { name: /Files/ }).click();
  await page
    .locator(".inspector-files")
    .getByRole("button", { name: /demo_telemetry\.rs/ })
    .click();
  await expect(page.locator(".monaco-diff-editor")).toBeVisible();
  await inspectorTabs.getByRole("tab", { name: "Details" }).click();
  demo.log(
    "Selected untangled atomic commit `Add demo_telemetry.rs` in History UI and verified its isolated diff in Monaco.",
  );

  await demo.capture(
    page,
    "history-after-untangle",
    "History UI after `git untangle`, displaying the exploded atomic commits in the DAG and inspecting an atomic diff.",
  );

  // 3. Demo `git mcs` on the sed-compressible commit in the GitScope UI terminal, then examine the MCS badge & script note in History
  await openNavAndClick(page, "Terminal");
  await page.getByRole("button", { name: "Clear output" }).click();

  const mcsDeriveCmd = `git mcs HEAD --model ${mcsModel}`;
  const mcsDeriveOut = await runTerminalCommand(page, mcsDeriveCmd);
  demo.logCommand(mcsDeriveCmd, mcsDeriveOut);

  const mcsStatsCmd = "git mcs show HEAD --stats";
  const mcsStatsOut = await runTerminalCommand(page, mcsStatsCmd);
  demo.logCommand(mcsStatsCmd, mcsStatsOut);

  const mcsVerifyCmd = "git mcs verify HEAD";
  const mcsVerifyOut = await runTerminalCommand(page, mcsVerifyCmd);
  demo.logCommand(mcsVerifyCmd, mcsVerifyOut);

  await demo.capture(
    page,
    "terminal-git-mcs",
    "GitScope Terminal after deriving, inspecting stats for, and verifying the Minimum Change Script (`git mcs`) on the sed-generated commit.",
  );

  await openNavAndClick(page, "History");
  const sedCommitRow = page.locator(".commit-row", {
    hasText: "Bulk rename git-untangle to git-untangle-suite across docs",
  });
  await expect(sedCommitRow).toBeVisible();
  const mcsBadge = sedCommitRow.locator(".ref.mcs");
  await expect(mcsBadge).toBeVisible();
  const badgeText = (await mcsBadge.textContent()) ?? "";
  expect(badgeText).toMatch(/^MCS \d+(\.\d+)?%$/);

  await sedCommitRow.click();
  await expect(page.locator(".inspector-body .pill.mcs")).toHaveText(badgeText);

  const notesTab = page
    .getByRole("tablist", { name: "Commit inspector tabs" })
    .getByRole("tab", { name: /Notes/ });
  await expect(notesTab).toBeVisible();
  await notesTab.click();
  await expect(
    page.locator('.inspector-note-script[data-language="shell"] .monaco-editor'),
  ).toBeVisible();

  demo.log(
    `Verified History UI displays \`${badgeText}\` compression badge on the commit row, Commit Inspector pill, and syntax-highlighted shell script in the Notes tab.`,
  );

  await demo.capture(
    page,
    "history-mcs-badge-and-note",
    `History UI showing the \`${badgeText}\` badge and syntax-highlighted MCS script (sed body + residual) in the Commit Inspector Notes tab.`,
  );

  // 4. Demo `git mcs split` in the GitScope UI terminal, then examine `mcs:body` and `mcs:residual` in History
  await openNavAndClick(page, "Terminal");
  await page.getByRole("button", { name: "Clear output" }).click();

  const mcsSplitCmd = "git mcs split HEAD";
  const mcsSplitOut = await runTerminalCommand(page, mcsSplitCmd);
  demo.logCommand(mcsSplitCmd, mcsSplitOut);

  await demo.capture(
    page,
    "terminal-git-mcs-split",
    "GitScope Terminal after running `git mcs split HEAD` to separate the mechanical `sed` body from the hand-edited residual.",
  );

  await openNavAndClick(page, "History");
  const residualRow = page
    .locator(".commit-row", { hasText: "[mcs:residual]" })
    .first();
  const bodyRow = page
    .locator(".commit-row", { hasText: "[mcs:body]" })
    .first();
  await expect(residualRow).toBeVisible();
  await expect(bodyRow).toBeVisible();

  // Inspect the residual commit: only the single hand-edited line in README.md
  await residualRow.click();
  await inspectorTabs.getByRole("tab", { name: /Files/ }).click();
  await page
    .locator(".inspector-files")
    .getByRole("button", { name: /README\.md/ })
    .click();
  await expect(page.locator(".monaco-diff-editor")).toBeVisible();
  // Jump directly to the single hand-edited residual hunk at the bottom of README.md
  await page.getByRole("button", { name: "Next change" }).click();
  await inspectorTabs.getByRole("tab", { name: "Details" }).click();
  demo.log(
    "Verified `git mcs split` produced `mcs:body` (mechanical sed rename) and `mcs:residual` (hand-edited README note) in the History UI.",
  );

  await demo.capture(
    page,
    "history-after-mcs-split",
    "History UI after `git mcs split`, showing `mcs:residual` and `mcs:body` commits with the isolated hand-edited residual diff.",
  );

  // 5. Demo `git review` in the GitScope UI terminal, then inspect the review session in History
  await openNavAndClick(page, "Terminal");
  await page.getByRole("button", { name: "Clear output" }).click();

  const reviewStartCmd = "git review start scope-demo";
  const reviewStartOut = await runTerminalCommand(page, reviewStartCmd);
  demo.logCommand(reviewStartCmd, reviewStartOut);

  const reviewAddCmd =
    'git review add -p README.md --span 1:1-3:1 -m "Verified suite branding migration and clean MCS residual."';
  const reviewAddOut = await runTerminalCommand(page, reviewAddCmd);
  demo.logCommand(reviewAddCmd, reviewAddOut);

  const reviewShowCmd = "git review show HEAD";
  const reviewShowOut = await runTerminalCommand(page, reviewShowCmd);
  demo.logCommand(reviewShowCmd, reviewShowOut);

  await demo.capture(
    page,
    "terminal-git-review",
    "GitScope Terminal after starting review session `scope-demo` and attaching a span-anchored comment via `git review`.",
  );

  await openNavAndClick(page, "History");
  // Reload to ensure review sessions persisted in refs/notes/review/*.json are loaded fresh
  await page.reload();
  await expect(page.getByRole("heading", { name: "History" })).toBeVisible();

  // Activate the `scope-demo` review session discovered from refs/notes/review/scope-demo.json
  await page
    .locator(".topbar")
    .getByRole("button", { name: /^Review/ })
    .click();
  const reviewDialog = page.getByRole("dialog", { name: "Review session" });
  await expect(reviewDialog).toBeVisible();
  const scopeDemoRow = reviewDialog.locator(".review-session-row", {
    hasText: "scope-demo",
  });
  await expect(scopeDemoRow).toBeVisible();
  await expect(scopeDemoRow).toContainText("1 comment");
  await scopeDemoRow.getByRole("button", { name: "Activate" }).click();

  await expect(page.locator(".review-active-banner")).toContainText(
    "refs/notes/review/scope-demo.json",
  );
  await expect(page.locator(".review-active-banner")).toContainText(
    "Comments (1)",
  );

  await residualRow.click();
  const inspectorNotesTab = page
    .getByRole("tablist", { name: "Commit inspector tabs" })
    .getByRole("tab", { name: /Notes/ });
  await expect(inspectorNotesTab).toBeVisible();
  await inspectorNotesTab.click();
  await expect(page.locator(".inspector-note-text")).toContainText(
    "Verified suite branding migration and clean MCS residual.",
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
  await openNavAndClick(page, "Chat");
  await expect(
    page.getByRole("heading", { name: "New Git Chat Session" }),
  ).toBeVisible();

  await page.locator(".chat-mode-card", { hasText: "Code Review" }).click();
  await page.getByLabel(/Review Session/).fill("ai-code-review");
  await page.getByLabel(/Target Commit \/ Revision/).fill("HEAD");
  await page.getByLabel(/Model/).fill(mcsModel);
  await page
    .getByLabel(/Optional Initial Prompt/)
    .fill(
      "Review HEAD and attach inline comments to the ai-code-review session.",
    );

  await page.getByRole("button", { name: "Start Chat Session" }).click();

  await expect(
    page.locator(".chat-msg.assistant").last(),
  ).toContainText("ai-code-review", { timeout: 60000 });
  await expect(page.locator(".chat-tool-card").first()).toBeVisible({
    timeout: 30000,
  });

  demo.log(
    "Launched `git chat review` in the Chat tab, ran MCP review tools (`review_start_session` and `review_add_comment`), and generated the `ai-code-review` session on `HEAD`.",
  );

  await demo.capture(
    page,
    "chat-code-review",
    "GitScope Chat in `git chat review` mode performing an MCP-backed code review and persisting inline comments into `refs/notes/review/ai-code-review.json`.",
  );

  // 7. Browse the newly created review in the dedicated Reviews tab
  await openNavAndClick(page, "Reviews");
  await expect(
    page.locator(".review-tab-sidebar").getByRole("heading", { name: "Reviews" }),
  ).toBeVisible();

  const aiReviewItem = page.locator(".review-tab-session-item", {
    hasText: "ai-code-review",
  });
  await expect(aiReviewItem).toBeVisible({ timeout: 15000 });
  await aiReviewItem.click();

  await expect(
    page.locator(".review-tab-header").getByRole("heading", {
      name: "ai-code-review",
    }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Chat about this review" }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Recollect into commit" }),
  ).toBeVisible();

  const reviewCards = page.locator(".review-tab-comment-card");
  await expect(reviewCards).toHaveCount(2);
  await expect(reviewCards.nth(0)).toContainText("README.md");
  await expect(reviewCards.nth(1)).toContainText("docs/scope-walkthrough.md");

  // Click the second comment to browse its code preview in Monaco
  await reviewCards.nth(1).click();
  await expect(page.locator(".review-tab-preview-head")).toContainText(
    "docs/scope-walkthrough.md",
  );
  await expect(
    page.locator(".review-tab-preview-body .monaco-editor"),
  ).toBeVisible();

  demo.log(
    "Opened the dedicated Reviews tab, selected `ai-code-review`, browsed both AI-authored inline comments with live Monaco code previews, and verified the Recollect and embedded Chat quick link controls.",
  );

  await demo.capture(
    page,
    "reviews-tab-browse",
    "Dedicated Reviews tab browsing the `ai-code-review` session created via Chat, showing inline comment cards, Monaco file preview, Recollect control, and the quick link to chat about the review.",
  );

  expect(errors).toEqual([]);
});
