import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  apiSocketPath,
  ensurePrivateRuntimeDir,
  legacySocketPath,
  resolveRuntimeDir,
  runtimeDir,
} from "../dist/index.js";

test("resolveRuntimeDir precedence: JCODE_RUNTIME_DIR > XDG_RUNTIME_DIR > platform default", () => {
  assert.equal(
    resolveRuntimeDir({
      platform: "darwin",
      env: {
        JCODE_RUNTIME_DIR: "/custom/runtime",
        XDG_RUNTIME_DIR: "/xdg/runtime",
        TMPDIR: "/tmp/ignored",
      },
      darwinUserTempDir: () => "/var/folders/xx/yy/T/",
    }),
    "/custom/runtime",
  );

  assert.equal(
    resolveRuntimeDir({
      platform: "darwin",
      env: {
        JCODE_RUNTIME_DIR: "",
        XDG_RUNTIME_DIR: "/xdg/runtime",
        TMPDIR: "/tmp/ignored",
      },
      darwinUserTempDir: () => "/var/folders/xx/yy/T/",
    }),
    "/xdg/runtime",
  );
});

test("resolveRuntimeDir on macOS uses DARWIN_USER_TEMP_DIR/jcode and ignores TMPDIR", () => {
  const first = resolveRuntimeDir({
    platform: "darwin",
    env: { TMPDIR: "/tmp" },
    euid: () => 501,
    darwinUserTempDir: () => "/var/folders/ab/cd/T/\n",
  });
  const second = resolveRuntimeDir({
    platform: "darwin",
    env: { TMPDIR: "/var/tmp" },
    euid: () => 501,
    darwinUserTempDir: () => "/var/folders/ab/cd/T/",
  });

  assert.equal(first, "/var/folders/ab/cd/T/jcode");
  assert.equal(second, "/var/folders/ab/cd/T/jcode");
});

test("resolveRuntimeDir on macOS falls back to /tmp/jcode-<euid> when confstr fails", () => {
  const resolved = resolveRuntimeDir({
    platform: "darwin",
    env: { TMPDIR: "/var/tmp/custom", USER: "alice" },
    euid: () => 501,
    darwinUserTempDir: () => undefined,
  });
  assert.equal(resolved, "/tmp/jcode-501");
});

test("resolveRuntimeDir on non-macOS Unix ignores TMPDIR and uses /tmp/jcode-<euid>", () => {
  const a = resolveRuntimeDir({
    platform: "linux",
    env: { TMPDIR: "/tmp/a", USER: "alice" },
    euid: () => 1000,
  });
  const b = resolveRuntimeDir({
    platform: "linux",
    env: { TMPDIR: "/tmp/b", USER: "bob" },
    euid: () => 1000,
  });
  assert.equal(a, "/tmp/jcode-1000");
  assert.equal(b, "/tmp/jcode-1000");
});

test("resolveRuntimeDir preserves Windows behavior untouched", () => {
  const resolved = resolveRuntimeDir({
    platform: "win32",
    env: { USERNAME: "Jeremy" },
    windowsTmpDir: () => "C:\\Users\\Jeremy\\AppData\\Local\\Temp",
  });
  assert.equal(resolved, "C:\\Users\\Jeremy\\AppData\\Local\\Temp\\jcode-Jeremy");
});

test("live macOS runtimeDir ignores process.env.TMPDIR", { skip: process.platform !== "darwin" }, () => {
  const saved = {
    JCODE_RUNTIME_DIR: process.env.JCODE_RUNTIME_DIR,
    XDG_RUNTIME_DIR: process.env.XDG_RUNTIME_DIR,
    TMPDIR: process.env.TMPDIR,
    JCODE_API_SOCKET: process.env.JCODE_API_SOCKET,
    JCODE_SOCKET: process.env.JCODE_SOCKET,
  };
  try {
    delete process.env.JCODE_RUNTIME_DIR;
    delete process.env.XDG_RUNTIME_DIR;
    delete process.env.JCODE_API_SOCKET;
    delete process.env.JCODE_SOCKET;

    const darwinBase = execFileSync("/usr/bin/getconf", ["DARWIN_USER_TEMP_DIR"], {
      encoding: "utf8",
    })
      .trim()
      .replace(/\/+$/, "");
    const expected = path.posix.join(darwinBase, "jcode");

    process.env.TMPDIR = "/tmp";
    const first = runtimeDir();
    const firstApi = apiSocketPath();
    const firstLegacy = legacySocketPath();

    process.env.TMPDIR = "/var/tmp";
    const second = runtimeDir();
    const secondApi = apiSocketPath();
    const secondLegacy = legacySocketPath();

    assert.equal(first, expected);
    assert.equal(second, expected);
    assert.equal(firstApi, path.join(expected, "jcode-api.sock"));
    assert.equal(secondApi, firstApi);
    assert.equal(firstLegacy, path.join(expected, "jcode.sock"));
    assert.equal(secondLegacy, firstLegacy);
  } finally {
    for (const [key, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
});

test("ensurePrivateRuntimeDir creates 0700, tightens permissive owned dir, and fails closed", {
  skip: process.platform === "win32",
}, () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "jcode-sdk-rt-test-"));
  try {
    const created = path.join(root, "nested", "runtime");
    ensurePrivateRuntimeDir(created);
    assert.equal(fs.lstatSync(created).mode & 0o777, 0o700);

    // Tightens permissive owned directory back to 0700.
    fs.chmodSync(created, 0o755);
    ensurePrivateRuntimeDir(created);
    assert.equal(fs.lstatSync(created).mode & 0o777, 0o700);

    // Rejects symlink (with and without trailing slash) without mutating target.
    const target = path.join(root, "target");
    fs.mkdirSync(target, { mode: 0o755 });
    fs.chmodSync(target, 0o755);
    const link = path.join(root, "link");
    fs.symlinkSync(target, link);
    assert.throws(() => ensurePrivateRuntimeDir(link), /symlink/);
    assert.throws(() => ensurePrivateRuntimeDir(`${link}/`), /symlink/);
    assert.equal(fs.lstatSync(target).mode & 0o777, 0o755);

    // Rejects regular file.
    const file = path.join(root, "file");
    fs.writeFileSync(file, "x");
    assert.throws(() => ensurePrivateRuntimeDir(file), /not a directory/);

    // Rejects foreign UID ownership without mutating target permissions.
    const foreignUid = (process.geteuid?.() ?? 0) + 1;
    assert.throws(
      () => ensurePrivateRuntimeDir(target, { expectedUid: foreignUid }),
      /owned by uid/,
    );
    assert.equal(fs.lstatSync(target).mode & 0o777, 0o755);

    // Rejects empty path.
    assert.throws(() => ensurePrivateRuntimeDir(""), /empty/);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
