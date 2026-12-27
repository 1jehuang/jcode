/**
 * Socket path resolution, mirroring `jcode-storage::runtime_dir` and
 * `jcode-harness-api::sockets`.
 *
 * The bridge and every client must resolve the same directory or nothing can
 * connect, so the rules here follow the Rust implementation exactly:
 *   1. `JCODE_RUNTIME_DIR` (if set and non-empty)
 *   2. `XDG_RUNTIME_DIR` (if set and non-empty)
 *   3. macOS: `getconf DARWIN_USER_TEMP_DIR` + `/jcode` (falling back to `/tmp/jcode-<euid>`)
 *   4. Other Unix: `/tmp/jcode-<euid>`
 *   5. Windows: `%TEMP%\jcode-<user>`
 *
 * On Unix, `TMPDIR` is never read.
 */

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

let cachedDarwinUserTempDir: string | null | undefined;

export interface RuntimeDirOptions {
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  euid?: () => number | undefined;
  darwinUserTempDir?: () => string | undefined;
  windowsTmpDir?: () => string;
}

export interface EnsurePrivateRuntimeDirOptions {
  platform?: NodeJS.Platform;
  expectedUid?: number;
}

function trimTrailingSlashes(value: string): string {
  let end = value.length;
  while (end > 1 && value.charCodeAt(end - 1) === 47 /* '/' */) {
    end -= 1;
  }
  return value.slice(0, end);
}

function queryDarwinUserTempDir(): string | undefined {
  if (cachedDarwinUserTempDir !== undefined) {
    return cachedDarwinUserTempDir ?? undefined;
  }
  try {
    const raw = execFileSync("/usr/bin/getconf", ["DARWIN_USER_TEMP_DIR"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
      timeout: 5000,
    });
    const cleaned = trimTrailingSlashes(raw.replace(/\0.*$/s, "").trim());
    if (cleaned.startsWith("/")) {
      cachedDarwinUserTempDir = cleaned;
      return cleaned;
    }
  } catch {
    // Fall back to /tmp/jcode-<euid> if getconf is unavailable or fails.
  }
  cachedDarwinUserTempDir = null;
  return undefined;
}

function resolveUnixEuid(override?: () => number | undefined): string {
  const value =
    override !== undefined
      ? override()
      : typeof process.geteuid === "function"
        ? process.geteuid()
        : typeof process.getuid === "function"
          ? process.getuid()
          : undefined;
  if (typeof value === "number" && Number.isInteger(value) && value >= 0) {
    return String(value);
  }
  try {
    const info = os.userInfo();
    if (typeof info.uid === "number" && info.uid >= 0) {
      return String(info.uid);
    }
  } catch {
    // Fall back only if OS uid lookup fails.
  }
  return "user";
}

function windowsUserDiscriminator(env: NodeJS.ProcessEnv): string {
  const raw = env.USERNAME ?? env.USER;
  return sanitize(raw ?? "user");
}

function sanitize(raw: string): string {
  const out = raw
    .split("")
    .filter((ch) => /[A-Za-z0-9\-_]/.test(ch))
    .slice(0, 64)
    .join("");
  return out === "" ? "user" : out;
}

/**
 * Resolve the runtime directory path using the canonical cross-platform rules
 * without touching the filesystem.
 */
export function resolveRuntimeDir(options: RuntimeDirOptions = {}): string {
  const env = options.env ?? process.env;
  const platform = options.platform ?? process.platform;

  const explicit = env.JCODE_RUNTIME_DIR;
  if (explicit) return explicit;
  const xdg = env.XDG_RUNTIME_DIR;
  if (xdg) return xdg;

  if (platform === "win32") {
    const tmp = options.windowsTmpDir ? options.windowsTmpDir() : os.tmpdir();
    return path.win32.join(tmp, `jcode-${windowsUserDiscriminator(env)}`);
  }

  if (platform === "darwin") {
    const base = options.darwinUserTempDir
      ? options.darwinUserTempDir()
      : queryDarwinUserTempDir();
    if (base) {
      const normalized = trimTrailingSlashes(base.replace(/\0.*$/s, "").trim());
      if (normalized.startsWith("/")) {
        return path.posix.join(normalized, "jcode");
      }
    }
  }

  return `/tmp/jcode-${resolveUnixEuid(options.euid)}`;
}

export function runtimeDir(): string {
  return resolveRuntimeDir();
}

/**
 * Ensure `dir` exists as a real, owner-only (`0700` on Unix) directory.
 *
 * Fails closed if `dir` is a symlink, is not a directory, or (on Unix) is
 * owned by another user. If owned by the current effective user with more
 * permissive mode bits, tightens permissions to `0700`.
 */
export function ensurePrivateRuntimeDir(
  dir: string = runtimeDir(),
  options: EnsurePrivateRuntimeDirOptions = {},
): string {
  if (!dir) {
    throw new Error("runtime directory path must not be empty");
  }

  const platform = options.platform ?? process.platform;
  if (platform === "win32") {
    try {
      const stats = fs.lstatSync(dir);
      if (stats.isSymbolicLink()) {
        throw new Error(`runtime directory must not be a symlink: ${dir}`);
      }
      if (!stats.isDirectory()) {
        throw new Error(`runtime directory path is not a directory: ${dir}`);
      }
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
      fs.mkdirSync(dir, { recursive: true });
    }
    return dir;
  }

  const trimmed = trimTrailingSlashes(dir);
  try {
    const stats = fs.lstatSync(trimmed);
    if (stats.isSymbolicLink()) {
      throw new Error(`runtime directory must not be a symlink: ${trimmed}`);
    }
    if (!stats.isDirectory()) {
      throw new Error(`runtime directory path is not a directory: ${trimmed}`);
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    fs.mkdirSync(trimmed, { recursive: true, mode: 0o700 });
  }

  const openFlags = fs.constants.O_RDONLY | fs.constants.O_DIRECTORY | fs.constants.O_NOFOLLOW;
  let fd: number;
  try {
    fd = fs.openSync(trimmed, openFlags);
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code === "ELOOP") {
      throw new Error(`runtime directory must not be a symlink: ${trimmed}`);
    }
    if (code === "ENOTDIR") {
      throw new Error(`runtime directory path is not a directory: ${trimmed}`);
    }
    throw error;
  }

  try {
    const verified = fs.fstatSync(fd);
    if (!verified.isDirectory()) {
      throw new Error(`runtime directory path is not a directory: ${trimmed}`);
    }

    const expectedUid =
      options.expectedUid ??
      (typeof process.geteuid === "function"
        ? process.geteuid()
        : typeof process.getuid === "function"
          ? process.getuid()
          : undefined);
    if (expectedUid !== undefined && verified.uid !== expectedUid) {
      throw new Error(
        `runtime directory ${trimmed} is owned by uid ${verified.uid}, expected ${expectedUid}`,
      );
    }

    if ((verified.mode & 0o777) !== 0o700) {
      fs.fchmodSync(fd, 0o700);
      const tightened = fs.fstatSync(fd);
      if (
        !tightened.isDirectory() ||
        (expectedUid !== undefined && tightened.uid !== expectedUid) ||
        (tightened.mode & 0o777) !== 0o700
      ) {
        throw new Error(`failed to tighten runtime directory permissions to 0700 on ${trimmed}`);
      }
    }
  } finally {
    fs.closeSync(fd);
  }

  return dir;
}

/**
 * Endpoint the SDK dials for a given socket path.
 *
 * On Unix that is the path itself. On Windows there is no socket file: the
 * bridge publishes a named pipe whose name is derived from the path, so a
 * client that dialled the path would find nothing there. This mirrors
 * `jcode-transport`'s derivation exactly, and the two are pinned together by a
 * test on each side.
 */
export function transportEndpoint(socketPath: string): string {
  if (process.platform !== "win32") return socketPath;

  // Same rule as the Rust side: a readable stem for diagnosis, plus a hash of
  // the normalized path so two different paths never collide.
  const stem =
    (path.parse(socketPath).name.match(/[A-Za-z0-9\-_]/g) ?? []).join("").slice(0, 32) || "jcode";
  const normalized = socketPath.replace(/\\/g, "/").toLowerCase();
  const hash = createHash("sha256").update(normalized).digest("hex").slice(0, 16);
  return `\\\\.\\pipe\\${stem}-${hash}`;
}

/** Path of the versioned harness API socket. `JCODE_API_SOCKET` overrides. */
export function apiSocketPath(): string {
  const custom = process.env.JCODE_API_SOCKET;
  return custom ? custom : path.join(runtimeDir(), "jcode-api.sock");
}

/** Path of the internal daemon socket. `JCODE_SOCKET` overrides. */
export function legacySocketPath(): string {
  const custom = process.env.JCODE_SOCKET;
  return custom ? custom : path.join(runtimeDir(), "jcode.sock");
}
