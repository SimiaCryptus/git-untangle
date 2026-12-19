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
  inspectTangled:
    "Here is a single tangled commit that mixes authentication changes, metrics refactoring, and documentation updates.",
  runUntangle:
    "Run git untangle HEAD --no-llm to decompose the commit deterministically into an ordered DAG of atomic commits with zero network or API calls.",
  verifyEquivalence:
    "Inspect the generated branch graph and compare tree hashes to verify byte-for-byte final tree equivalence with the original commit.",
} as const;

defineEpisode(
  test,
  {
    slug: "02-deterministic-untangle",
    title: "Episode 2 — Deterministic Commit Decomposition",
    testTitle: "Episode 2: Decompose a tangled commit with git untangle --no-llm",
    narrationLines: Object.values(NARRATION),
    autoCursor: false,
  },
  async ({ page, demo, narrator, timeline, paced }) => {
    const ttyd = await startTtydTerminal({
      binDirs: [resolveUntangleBinDir()],
    });
    const repoDir = path.join(ttyd.workDir, "service-repo");
    seedTangledRepo(repoDir);

    try {
      await showIntroSplash(page, narrator, {
        badge: "Episode 2",
        title: "Deterministic Commit Untangling",
        subtitle:
          "Split a multi-concern commit into atomic commits while proving byte-for-byte tree equivalence.",
        commands: ["git show --stat HEAD", "git untangle HEAD --no-llm", "git log --graph"],
      });

      await openTtyd(page, ttyd.url);
      await runTerminalCommand(page, `cd "${repoDir}" && clear`, {
        paced: false,
        waitFor: /\$\s*$/,
      });

      await narrator.speakDuring(page, NARRATION.inspectTangled, async () => {
        await runTerminalCommand(page, "git log --oneline --stat -n 1", {
          paced,
          waitFor: /src\/metrics\.ts/,
        });
      });
      demo.logCommand("git log --oneline --stat -n 1");
      await demo.capture(page, "tangled-commit", "Single tangled commit touching auth, metrics, and docs.");

      await narrator.speakDuring(page, NARRATION.runUntangle, async () => {
        await runTerminalCommand(
          page,
          "git untangle HEAD --no-llm -b untangle/demo",
          {
            paced,
            waitFor: /untangle\/demo/,
          },
        );
      });
      demo.logCommand("git untangle HEAD --no-llm -b untangle/demo");
      timeline.mark("untangled");
      await demo.capture(
        page,
        "untangle-output",
        "Deterministic decomposition into atomic commits on untangle/demo.",
      );

      await narrator.speakDuring(page, NARRATION.verifyEquivalence, async () => {
        await runTerminalCommand(
          page,
          "git log --graph --oneline untangle/demo && test \"$(git rev-parse HEAD^{tree})\" = \"$(git rev-parse untangle/demo^{tree})\" && echo 'TREE EQUIVALENCE: EXACT MATCH'",
          {
            paced,
            waitFor: /TREE EQUIVALENCE: EXACT MATCH/,
          },
        );
      });
      demo.logCommand(
        "git log --graph --oneline untangle/demo && test \"$(git rev-parse HEAD^{tree})\" = \"$(git rev-parse untangle/demo^{tree})\"",
      );
      await demo.capture(
        page,
        "tree-equivalence",
        "Atomic commit graph and verified byte-for-byte tree equivalence.",
      );

      await showOutroSplash(page, narrator);
    } finally {
      await ttyd.stop();
    }
  },
);
