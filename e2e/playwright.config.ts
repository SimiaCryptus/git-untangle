import { existsSync } from "node:fs";
import { defineConfig } from "@playwright/test";

const hasSystemChrome = existsSync("/opt/google/chrome/chrome");

export default defineConfig({
  testDir: ".",
  testMatch: /.*\.spec\.ts$/,
  timeout: 180000,
  expect: {
    timeout: 30000,
  },
  use: {
    channel: !process.env.CI && hasSystemChrome ? "chrome" : undefined,
    viewport: { width: 1440, height: 1000 },
    trace: "retain-on-failure",
  },
  workers: 1,
});
