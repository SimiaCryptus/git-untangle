import path from "node:path";
import { test } from "@playwright/test";
import {
  defineEpisode,
  resolveUntangleBinDir,
  seedTangledRepo,
  showIntroSplash,
  showOutroSplash,
} from "../fixtures/demoHarness";
import {
  openTtyd,
  runTerminalCommand,
  startTtydTerminal,
} from "../fixtures/ttydHelper";

const NARRATION = {
  startReview:
    "git review stores structured code review sessions directly in Git notes under refs/notes/review, keeping reviews versioned and portable with the repository.",
  addComments:
    "Attach inline review comments anchored to specific file paths and line spans on HEAD.",
  showAndVerify:
    "Display all comments attached to the commit, validate the review notes against the schema, and close the active session cleanly.",
} as const;

defineEpisode(
  test,
  {
    slug: "03-git-review-notes",
    title: "Episode 3 — Git-Native Code Reviews (git review)",
    testTitle: "Episode 3: Create, annotate, inspect, and verify a git review session",
    narrationLines: Object.values(NARRATION),
    autoCursor: false,
  },
  async ({ page, demo, narrator, timeline, paced }) => {
    const ttyd = await startTtydTerminal({
      binDirs: [resolveUntangleBinDir()],
    });
    const repoDir = path.join(ttyd.workDir, "review-repo");
    seedTangledRepo(repoDir);

    try {
      await showIntroSplash(page, narrator, {
        badge: "Episode 3",
        title: "Git-Native Code Reviews",
        subtitle:
          "Attach line-anchored review comments in refs/notes/review and validate them with git review.",
        commands: ["git review start", "git review add", "git review show", "git review verify"],
      });

      await openTtyd(page, ttyd.url);
      await runTerminalCommand(page, `cd "${repoDir}" && clear`, {
        paced: false,
        waitFor: /\$\s*$/,
      });

      await narrator.speakDuring(page, NARRATION.startReview, async () => {
        await runTerminalCommand(page, "git review start security-audit", {
          paced,
          waitFor: /security-audit/,
        });
      });
      demo.logCommand("git review start security-audit");
      await demo.capture(page, "review-start", "Starting a named review session in Git notes.");

      await narrator.speakDuring(page, NARRATION.addComments, async () => {
        await runTerminalCommand(
          page,
          "git review add -p src/auth.ts --span 11:1-13:1 -m 'Ensure refreshToken is rotated on each use.'",
          {
            paced,
            waitFor: /\$\s*$/,
          },
        );
      });
      demo.logCommand(
        "git review add -p src/auth.ts --span 11:1-13:1 -m 'Ensure refreshToken is rotated on each use.'",
      );
      timeline.mark("review-comment-added");
      await demo.capture(page, "review-add", "Adding a line-anchored review comment.");

      await narrator.speakDuring(page, NARRATION.showAndVerify, async () => {
        await runTerminalCommand(
          page,
          "git review show HEAD && git review verify && git review end",
          {
            paced,
            waitFor: /refreshToken/,
          },
        );
      });
      demo.logCommand("git review show HEAD && git review verify && git review end");
      await demo.capture(
        page,
        "review-show-verify",
        "Displaying attached review notes, validating schema, and ending the session.",
      );

      await showOutroSplash(page, narrator);
    } finally {
      await ttyd.stop();
    }
  },
);
