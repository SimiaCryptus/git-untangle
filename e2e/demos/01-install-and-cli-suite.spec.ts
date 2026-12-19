import { test } from "@playwright/test";
import {
  defineEpisode,
  resolveUntangleBinDir,
  showIntroSplash,
  showOutroSplash,
} from "../fixtures/demoHarness";
import {
  openTtyd,
  runTerminalCommand,
  startTtydTerminal,
} from "../fixtures/ttydHelper";

const NARRATION = {
  intro:
    "git-untangle ships a suite of native Git subcommands: git untangle, git review, git mcs, git chat, and git mcp.",
  binaries:
    "Once installed onto your PATH, Git discovers every git-* binary automatically so you can invoke them as first-class Git subcommands.",
  untangleHelp:
    "Run git untangle --help to inspect deterministic decomposition, verification, and emit options.",
  reviewMcsHelp:
    "Inspect git review and git mcs to see Git-notes-backed code reviews and Minimum Change Scripts.",
} as const;

defineEpisode(
  test,
  {
    slug: "01-install-and-cli-suite",
    title: "Episode 1 — Install & CLI Suite Overview",
    testTitle: "Episode 1: Verify git-untangle binaries and Git subcommand discovery",
    narrationLines: Object.values(NARRATION),
    autoCursor: false,
  },
  async ({ page, demo, narrator, timeline, paced }) => {
    const ttyd = await startTtydTerminal({
      binDirs: [resolveUntangleBinDir()],
    });

    try {
      await showIntroSplash(page, narrator, {
        badge: "Episode 1",
        title: "Install & CLI Suite Overview",
        subtitle:
          "Verify git-untangle, git-review, git-mcs, git-chat, and git-mcp as native Git subcommands.",
        commands: ["git untangle --version", "git untangle --help", "git review --help"],
      });

      await openTtyd(page, ttyd.url);
      await narrator.say(page, NARRATION.intro);

      await narrator.speakDuring(page, NARRATION.binaries, async () => {
        await runTerminalCommand(
          page,
          "git untangle --version && git review --version && git mcs --version",
          {
            paced,
            waitFor: /git-mcs/,
          },
        );
      });
      demo.logCommand("git untangle --version && git review --version && git mcs --version");
      await demo.capture(page, "cli-versions", "Native Git subcommand discovery for git-untangle tools.");

      await narrator.speakDuring(page, NARRATION.untangleHelp, async () => {
        await runTerminalCommand(page, "git-untangle --help | head -n 22", {
          paced,
          waitFor: /--no-llm/,
        });
      });
      demo.logCommand("git-untangle --help");
      timeline.mark("untangle-help");
      await demo.capture(page, "untangle-help", "git-untangle usage and key options.");

      await narrator.speakDuring(page, NARRATION.reviewMcsHelp, async () => {
        await runTerminalCommand(page, "git-review --help | head -n 18", {
          paced,
          waitFor: /refs\/notes\/review/,
        });
      });
      demo.logCommand("git-review --help");
      await demo.capture(page, "review-help", "git review subcommands backed by Git notes.");

      await showOutroSplash(page, narrator);
    } finally {
      await ttyd.stop();
    }
  },
);
