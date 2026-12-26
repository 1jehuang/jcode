import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { legacySocketPath, apiSocketPath, runtimeDir } from "../dist/index.js";

/**
 * The runtime dir places the daemon socket, so it must not depend on TMPDIR:
 * a client whose TMPDIR differs from the server's (a tool call, a script, a
 * user export) would dial a socket nobody listens on. These rules mirror
 * `jcode_storage::runtime_dir` (re-exported as
 * `jcode_harness_api::sockets::runtime_dir`).
 */

function withEnv<T>(env: Record<string, string | undefined>, body: () => T): T {
  const saved: Record<string, string | undefined> = {};
  for (const key of Object.keys(env)) {
    saved[key] = process.env[key];
    if (env[key] === undefined) delete process.env[key];
    else process.env[key] = env[key];
  }
  try {
    return body();
  } finally {
    for (const [key, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
}

const noOverrides = {
  JCODE_RUNTIME_DIR: undefined,
  XDG_RUNTIME_DIR: undefined,
  JCODE_SOCKET: undefined,
  JCODE_API_SOCKET: undefined,
};

function expectedPlatformDir(): string {
  if (process.platform === "darwin") {
    const temp = execFileSync("/usr/bin/getconf", ["DARWIN_USER_TEMP_DIR"], {
      encoding: "utf8",
    }).trim();
    return path.join(temp, "jcode");
  }
  return `/tmp/jcode-${process.geteuid!()}`;
}

test("runtime dir ignores TMPDIR", { skip: process.platform === "win32" }, () => {
  const elsewhere = fs.mkdtempSync(path.join(os.tmpdir(), "jcode-sdk-tmpdir-"));
  try {
    const dir = withEnv({ ...noOverrides, TMPDIR: elsewhere }, () => runtimeDir());
    assert.ok(!dir.startsWith(elsewhere), `runtime dir ${dir} follows TMPDIR`);
    assert.equal(dir, expectedPlatformDir());
    const unset = withEnv({ ...noOverrides, TMPDIR: undefined }, () => runtimeDir());
    const slashTmp = withEnv({ ...noOverrides, TMPDIR: "/tmp" }, () => runtimeDir());
    assert.equal(unset, dir);
    assert.equal(slashTmp, dir);
  } finally {
    fs.rmSync(elsewhere, { recursive: true, force: true });
  }
});

test("both sockets sit in the runtime dir", { skip: process.platform === "win32" }, () => {
  withEnv({ ...noOverrides, TMPDIR: "/tmp" }, () => {
    assert.equal(legacySocketPath(), path.join(expectedPlatformDir(), "jcode.sock"));
    assert.equal(apiSocketPath(), path.join(expectedPlatformDir(), "jcode-api.sock"));
    assert.ok(legacySocketPath().endsWith("/jcode/jcode.sock") || process.platform !== "darwin");
  });
});

test("explicit overrides still win in order", () => {
  withEnv({ ...noOverrides, XDG_RUNTIME_DIR: "/run/user/test-xdg" }, () => {
    assert.equal(runtimeDir(), "/run/user/test-xdg");
    withEnv({ JCODE_RUNTIME_DIR: "/run/user/test-explicit" }, () => {
      assert.equal(runtimeDir(), "/run/user/test-explicit");
    });
  });
});
