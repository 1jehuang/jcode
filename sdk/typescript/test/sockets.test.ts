import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  HarnessError,
  apiSocketPath,
  ensureExplicitRuntimeDir,
  ensurePrivateRuntimeDir,
  ensureRuntimeSubdir,
  legacySocketPath,
  resolveRuntimeDir,
  runtimeDir,
  unixSocketTransport,
  validateRuntimeSocketPath,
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

test(
  "ensureExplicitRuntimeDir creates missing 0700, refuses permissive existing dirs (0775/0755) without chmod, and accepts 0700",
  { skip: process.platform === "win32" },
  () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), "jcode-sdk-explicit-rt-"));
    try {
      const fresh = path.join(root, "fresh");
      ensureExplicitRuntimeDir(fresh);
      assert.equal(fs.lstatSync(fresh).mode & 0o777, 0o700);

      const writable = path.join(root, "writable");
      fs.mkdirSync(writable, { mode: 0o775 });
      fs.chmodSync(writable, 0o775);
      assert.throws(
        () => ensureExplicitRuntimeDir(writable),
        /insecure permissions 0775.*chmod 700/,
      );
      assert.equal(
        fs.lstatSync(writable).mode & 0o777,
        0o775,
        "explicit runtime dir permissions must not be silently mutated",
      );

      const owned0755 = path.join(root, "owned-0755");
      fs.mkdirSync(owned0755, { mode: 0o755 });
      fs.chmodSync(owned0755, 0o755);
      assert.throws(
        () => ensureExplicitRuntimeDir(owned0755),
        /insecure permissions 0755.*chmod 700/,
      );
      assert.equal(
        fs.lstatSync(owned0755).mode & 0o777,
        0o755,
        "owned 0755 explicit dir must be rejected without silently chmodding",
      );

      const owned0700 = path.join(root, "owned-0700");
      fs.mkdirSync(owned0700, { mode: 0o700 });
      fs.chmodSync(owned0700, 0o700);
      ensureExplicitRuntimeDir(owned0700);
      assert.equal(fs.lstatSync(owned0700).mode & 0o777, 0o700);
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  },
);

test(
  "ensureRuntimeSubdir and validateRuntimeSocketPath fail closed on symlinks, permissive dirs, and foreign uid",
  { skip: process.platform === "win32" },
  async () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), "jcode-sdk-subdir-rt-"));
    try {
      const runtime = path.join(root, "rt");
      const outside = path.join(root, "outside");
      fs.mkdirSync(outside, { mode: 0o755 });
      fs.chmodSync(outside, 0o755);

      // Creates nested 0700 subdirs cleanly.
      const nested = path.join(runtime, "a", "b");
      ensureRuntimeSubdir(nested, { runtimeRoot: runtime, managedDefault: false });
      assert.equal(fs.lstatSync(runtime).mode & 0o777, 0o700);
      assert.equal(fs.lstatSync(path.join(runtime, "a")).mode & 0o777, 0o700);
      assert.equal(fs.lstatSync(nested).mode & 0o777, 0o700);

      // Rejects symlinked intermediate subdirectory without touching target.
      const evilSub = path.join(runtime, "evil-sub");
      fs.symlinkSync(outside, evilSub);
      assert.throws(
        () =>
          ensureRuntimeSubdir(path.join(evilSub, "leaf"), {
            runtimeRoot: runtime,
            managedDefault: false,
          }),
        /symlink/,
      );
      assert.equal(fs.lstatSync(outside).mode & 0o777, 0o755);
      assert.ok(!fs.existsSync(path.join(outside, "leaf")));

      // Client-side validation allows non-existent runtime root (no creation) and valid 0700 tree.
      const missing = path.join(root, "missing");
      validateRuntimeSocketPath(path.join(missing, "jcode-api.sock"), { runtimeRoot: missing });
      assert.ok(!fs.existsSync(missing));
      validateRuntimeSocketPath(path.join(nested, "jcode-api.sock"), { runtimeRoot: runtime });

      // Client-side validation rejects symlink subdir, permissive root, and foreign uid.
      assert.throws(
        () =>
          validateRuntimeSocketPath(path.join(evilSub, "jcode-api.sock"), {
            runtimeRoot: runtime,
          }),
        /symlink/,
      );
      assert.throws(
        () =>
          validateRuntimeSocketPath(path.join(outside, "jcode-api.sock"), {
            runtimeRoot: outside,
          }),
        /insecure permissions 0755/,
      );
      const foreignUid = (process.geteuid?.() ?? 0) + 1;
      assert.throws(
        () =>
          validateRuntimeSocketPath(path.join(runtime, "jcode-api.sock"), {
            runtimeRoot: runtime,
            expectedUid: foreignUid,
          }),
        /owned by uid/,
      );

      // unixSocketTransport and validateRuntimeSocketPath fail closed on explicit 0755 and 0775 JCODE_RUNTIME_DIR.
      const writableRt = path.join(root, "writable-rt");
      fs.mkdirSync(writableRt, { mode: 0o775 });
      fs.chmodSync(writableRt, 0o775);
      const savedRt = process.env.JCODE_RUNTIME_DIR;
      try {
        process.env.JCODE_RUNTIME_DIR = writableRt;
        await assert.rejects(
          () => unixSocketTransport(path.join(writableRt, "jcode-api.sock")),
          (err: unknown) =>
            err instanceof HarnessError &&
            err.code === "connect_failed" &&
            /unsafe runtime directory/.test(err.message),
        );

        process.env.JCODE_RUNTIME_DIR = outside;
        assert.throws(
          () => validateRuntimeSocketPath(path.join(outside, "jcode-api.sock")),
          /insecure permissions 0755.*chmod 700/,
        );
        await assert.rejects(
          () => unixSocketTransport(path.join(outside, "jcode-api.sock")),
          (err: unknown) =>
            err instanceof HarnessError &&
            err.code === "connect_failed" &&
            /unsafe runtime directory/.test(err.message),
        );
        assert.equal(
          fs.lstatSync(outside).mode & 0o777,
          0o755,
          "client validation must not mutate explicit 0755 runtime dir mode",
        );
      } finally {
        if (savedRt === undefined) delete process.env.JCODE_RUNTIME_DIR;
        else process.env.JCODE_RUNTIME_DIR = savedRt;
      }
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  },
);
