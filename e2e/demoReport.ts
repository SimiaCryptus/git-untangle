import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import type { Page } from "@playwright/test";

export interface ReportEntry {
  kind: "note" | "command" | "screenshot";
  text: string;
  output?: string;
  imageRelPath?: string;
  alt?: string;
}

export interface ReportSection {
  title: string;
  status: "passed" | "failed" | "running";
  durationMs?: number;
  entries: ReportEntry[];
}

export class DemoReport {
  readonly demoDir: string;
  readonly screenshotsDir: string;
  readonly reportPath: string;
  readonly title: string;
  private sections: ReportSection[] = [];
  private activeSection: ReportSection | null = null;
  private screenshotIndex = 0;

  constructor(
    baseDir = path.resolve(import.meta.dirname, "..", "demo"),
    title = "git-scope Playwright E2E Demo Report",
  ) {
    this.demoDir = baseDir;
    this.screenshotsDir = path.join(this.demoDir, "screenshots");
    this.reportPath = path.join(this.demoDir, "report.md");
    this.title = title;
  }

  init(): void {
    rmSync(this.screenshotsDir, { recursive: true, force: true });
    mkdirSync(this.screenshotsDir, { recursive: true });
  }

  startSection(title: string): ReportSection {
    const section: ReportSection = {
      title,
      status: "running",
      entries: [],
    };
    this.sections.push(section);
    this.activeSection = section;
    return section;
  }

  endSection(status: "passed" | "failed", durationMs?: number): void {
    if (!this.activeSection) return;
    this.activeSection.status = status;
    this.activeSection.durationMs = durationMs;
    this.activeSection = null;
  }

  log(text: string): void {
    if (!this.activeSection) {
      this.startSection("General");
    }
    this.activeSection!.entries.push({ kind: "note", text });
  }

  logCommand(command: string, output?: string): void {
    if (!this.activeSection) {
      this.startSection("General");
    }
    this.activeSection!.entries.push({
      kind: "command",
      text: command,
      output: output?.trim(),
    });
  }

  async capture(
    page: Page,
    slug: string,
    narrative: string,
    options?: { fullPage?: boolean },
  ): Promise<string> {
    if (!this.activeSection) {
      this.startSection("General");
    }
    this.screenshotIndex += 1;
    const prefix = String(this.screenshotIndex).padStart(2, "0");
    const safeSlug = slug
      .replace(/[^a-zA-Z0-9_-]+/g, "-")
      .replace(/^-|-$/g, "");
    const filename = `${prefix}-${safeSlug}.png`;
    const absPath = path.join(this.screenshotsDir, filename);
    const relPath = `screenshots/${filename}`;

    await page.screenshot({
      path: absPath,
      fullPage: options?.fullPage ?? true,
    });

    this.activeSection!.entries.push({
      kind: "screenshot",
      text: narrative,
      imageRelPath: relPath,
      alt: narrative,
    });

    return absPath;
  }

  write(): string {
    mkdirSync(this.demoDir, { recursive: true });
    const lines: string[] = [];
    const now = new Date().toISOString();
    const total = this.sections.length;
    const passed = this.sections.filter((s) => s.status === "passed").length;
    const failed = this.sections.filter((s) => s.status === "failed").length;

    lines.push(`# ${this.title}`);
    lines.push("");
    lines.push(`- **Generated:** ${now}`);
    lines.push(
      `- **Tests:** ${passed}/${total} passed${failed > 0 ? `, ${failed} failed` : ""}`,
    );
    lines.push(`- **Screenshots:** ${this.screenshotIndex}`);
    lines.push("");

    for (const [idx, section] of this.sections.entries()) {
      const badge =
        section.status === "passed"
          ? "PASS"
          : section.status === "failed"
            ? "FAIL"
            : "RUNNING";
      const duration =
        section.durationMs !== undefined
          ? ` (${(section.durationMs / 1000).toFixed(1)}s)`
          : "";
      lines.push(`## ${idx + 1}. ${section.title}`);
      lines.push("");
      lines.push(`**Status:** ${badge}${duration}`);
      lines.push("");

      for (const entry of section.entries) {
        if (entry.kind === "note") {
          lines.push(`- ${entry.text}`);
        } else if (entry.kind === "command") {
          lines.push(`- Executed in GitScope terminal: \`${entry.text}\``);
          if (entry.output) {
            const snippet = entry.output.split("\n").slice(0, 12).join("\n");
            lines.push("");
            lines.push("  ```text");
            for (const outLine of snippet.split("\n")) {
              lines.push(`  ${outLine}`);
            }
            lines.push("  ```");
          }
        } else if (entry.kind === "screenshot" && entry.imageRelPath) {
          lines.push("");
          lines.push(`### ${entry.text}`);
          lines.push("");
          lines.push(`![${entry.alt ?? entry.text}](${entry.imageRelPath})`);
          lines.push("");
        }
      }

      lines.push("");
    }

    const content =
      lines.join("\n").replace(/\n{3,}/g, "\n\n").trimEnd() + "\n";
    writeFileSync(this.reportPath, content, "utf8");
    return this.reportPath;
  }
}
