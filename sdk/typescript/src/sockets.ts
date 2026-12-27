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
  /**
   * When `false` (explicit `JCODE_RUNTIME_DIR` / `XDG_RUNTIME_DIR`), refuse
   * pre-existing permissive directories instead of silently `fchmod`ing them.
   * Defaults to `true` for jcode-managed directories and subdirectories.
   */
  allowChmodExisting?: boolean;
}

export interface ValidateRuntimeSocketOptions {
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  expectedUid?: number;
  runtimeRoot?: string;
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

function resolveExpectedUid(override?: number): number | undefined {
  return (
    override ??
    (typeof process.geteuid === "function"
      ? process.geteuid()
      : typeof process.getuid === "function"
        ? process.getuid()
        : undefined)
  );
}

function openDirNofollow(target: string): number {
  const openFlags = fs.constants.O_RDONLY | fs.constants.O_DIRECTORY | fs.constants.O_NOFOLLOW;
  try {
    return fs.openSync(target, openFlags);
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code === "ELOOP") {
      throw new Error(`runtime directory must not be a symlink: ${target}`);
    }
    if (code === "ENOTDIR") {
      // macOS returns ENOTDIR (not ELOOP) when O_DIRECTORY | O_NOFOLLOW hits a symlink.
      try {
        if (fs.lstatSync(target).isSymbolicLink()) {
          throw new Error(`runtime directory must not be a symlink: ${target}`);
        }
      } catch (lstatError) {
        if (lstatError instanceof Error && /symlink/.test(lstatError.message)) {
          throw lstatError;
        }
      }
      throw new Error(`runtime directory path is not a directory: ${target}`);
    }
    throw error;
  }
}

function relativeRuntimeSubpath(target: string, root: string, platform: NodeJS.Platform): string[] | undefined {
  if (platform === "win32") {
    const rel = path.win32.relative(root, target);
    if (rel === "") return [];
    if (rel.startsWith("..") || path.win32.isAbsolute(rel)) return undefined;
    return rel.split(/[\\/]+/).filter(Boolean);
  }
  const trimmedTarget = trimTrailingSlashes(target);
  const trimmedRoot = trimTrailingSlashes(root);
  if (trimmedTarget === trimmedRoot) return [];
  const prefix = trimmedRoot === "/" ? "/" : `${trimmedRoot}/`;
  if (!trimmedTarget.startsWith(prefix)) return undefined;
  const rel = trimmedTarget.slice(prefix.length);
  const parts = rel.split("/").filter((part) => part !== "" && part !== ".");
  if (parts.includes("..")) {
    throw new Error(`runtime subdirectory contains disallowed path component: ${target}`);
  }
  return parts;
}

function ensureSingleDirUnix(
  dir: string,
  expectedUid: number | undefined,
  allowChmodExisting: boolean,
): void {
  const trimmed = trimTrailingSlashes(dir);
  let createdNow = false;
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
    createdNow = true;
  }

  const fd = openDirNofollow(trimmed);
  try {
    const verified = fs.fstatSync(fd);
    if (!verified.isDirectory()) {
      throw new Error(`runtime directory path is not a directory: ${trimmed}`);
    }
    if (expectedUid !== undefined && verified.uid !== expectedUid) {
      throw new Error(
        `runtime directory ${trimmed} is owned by uid ${verified.uid}, expected ${expectedUid}`,
      );
    }

    const mode = verified.mode & 0o777;
    if (mode !== 0o700) {
      if (!createdNow && !allowChmodExisting) {
        if ((mode & 0o022) !== 0 || (mode & 0o700) !== 0o700) {
          throw new Error(
            `explicit runtime directory ${trimmed} has insecure permissions ${mode.toString(8).padStart(4, "0")}; set mode 0700 (chmod 0700) or unset JCODE_RUNTIME_DIR/XDG_RUNTIME_DIR`,
          );
        }
        return;
      }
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
}

/**
 * Ensure `dir` exists as a real, owner-only (`0700` on Unix) directory.
 *
 * Fails closed if `dir` is a symlink, is not a directory, or (on Unix) is
 * owned by another user. When `allowChmodExisting` is `true` (default, for
 * jcode-managed directories), tightens permissive owned dirs via `fchmod(0o700)`;
 * when `false` (for explicit `JCODE_RUNTIME_DIR`/`XDG_RUNTIME_DIR`), refuses
 * pre-existing permissive directories without mutating their permissions.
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

  ensureSingleDirUnix(
    dir,
    resolveExpectedUid(options.expectedUid),
    options.allowChmodExisting ?? true,
  );
  return dir;
}

/**
 * Ensure an explicitly configured runtime directory (`JCODE_RUNTIME_DIR` or
 * `XDG_RUNTIME_DIR`) is safe: creates it with `0700` if missing, and refuses
 * pre-existing permissive directories without mutating permissions.
 */
export function ensureExplicitRuntimeDir(
  dir: string,
  options: Omit<EnsurePrivateRuntimeDirOptions, "allowChmodExisting"> = {},
): string {
  return ensurePrivateRuntimeDir(dir, { ...options, allowChmodExisting: false });
}

/**
 * Ensure `dir` (equal to or under the runtime root) exists with fail-closed
 * `0700` owner checks on the runtime root and every intermediate subdirectory.
 */
export function ensureRuntimeSubdir(
  dir: string,
  options: ValidateRuntimeSocketOptions & { managedDefault?: boolean } = {},
): string {
  const platform = options.platform ?? process.platform;
  const env = options.env ?? process.env;
  const root = options.runtimeRoot ?? resolveRuntimeDir({ env, platform });
  const managedDefault =
    options.managedDefault ?? !(env.JCODE_RUNTIME_DIR || env.XDG_RUNTIME_DIR);
  const segments = relativeRuntimeSubpath(dir, root, platform);
  if (segments === undefined) {
    throw new Error(`path ${dir} is not inside runtime directory ${root}`);
  }

  ensurePrivateRuntimeDir(root, {
    platform,
    expectedUid: options.expectedUid,
    allowChmodExisting: managedDefault,
  });

  let current = platform === "win32" ? root : trimTrailingSlashes(root);
  for (const segment of segments) {
    current = platform === "win32" ? path.win32.join(current, segment) : path.posix.join(current, segment);
    ensurePrivateRuntimeDir(current, {
      platform,
      expectedUid: options.expectedUid,
      allowChmodExisting: true,
    });
  }
  return dir;
}

/**
 * Client-side fail-closed validation before connecting to a socket path.
 *
 * When `socketPath` sits inside the resolved runtime directory (directly or in
 * a subdirectory), verifies via `O_NOFOLLOW` + `fstatSync` that the runtime
 * root and every existing intermediate subdirectory are real directories owned
 * by the current effective user with no group/other permissions (`mode & 0o077 === 0`).
 *
 * Returns quietly if the runtime directory does not exist yet so normal dial
 * error reporting (`ENOENT`) is preserved.
 */
export function validateRuntimeSocketPath(
  socketPath: string,
  options: ValidateRuntimeSocketOptions = {},
): void {
  const platform = options.platform ?? process.platform;
  const env = options.env ?? process.env;
  const parent = platform === "win32" ? path.win32.dirname(socketPath) : path.posix.dirname(socketPath);
  const root = options.runtimeRoot ?? resolveRuntimeDir({ env, platform });
  const segments = relativeRuntimeSubpath(parent, root, platform);
  if (segments === undefined) {
    return;
  }

  if (platform === "win32") {
    let current = root;
    const dirsToCheck = [current];
    for (const segment of segments) {
      current = path.win32.join(current, segment);
      dirsToCheck.push(current);
    }
    for (const candidate of dirsToCheck) {
      try {
        const stats = fs.lstatSync(candidate);
        if (stats.isSymbolicLink()) {
          throw new Error(`runtime directory must not be a symlink: ${candidate}`);
        }
        if (!stats.isDirectory()) {
          throw new Error(`runtime directory path is not a directory: ${candidate}`);
        }
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === "ENOENT") return;
        throw error;
      }
    }
    return;
  }

  const expectedUid = resolveExpectedUid(options.expectedUid);
  const managedDefault =
    options.runtimeRoot === undefined
      ? !(env.JCODE_RUNTIME_DIR || env.XDG_RUNTIME_DIR)
      : true;
  let current = trimTrailingSlashes(root);
  const dirsToCheck: Array<{ candidate: string; disallowMask: number }> = [
    { candidate: current, disallowMask: managedDefault ? 0o077 : 0o022 },
  ];
  for (const segment of segments) {
    current = path.posix.join(current, segment);
    dirsToCheck.push({ candidate: current, disallowMask: 0o077 });
  }

  for (const { candidate, disallowMask } of dirsToCheck) {
    let fd: number;
    try {
      fd = openDirNofollow(candidate);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") return;
      throw error;
    }
    try {
      const stats = fs.fstatSync(fd);
      if (!stats.isDirectory()) {
        throw new Error(`runtime directory path is not a directory: ${candidate}`);
      }
      if (expectedUid !== undefined && stats.uid !== expectedUid) {
        throw new Error(
          `refusing to connect inside runtime directory ${candidate} owned by uid ${stats.uid}, expected ${expectedUid}`,
        );
      }
      const mode = stats.mode & 0o777;
      if ((mode & disallowMask) !== 0) {
        throw new Error(
          `refusing to connect inside runtime directory ${candidate} with insecure permissions ${mode.toString(8).padStart(4, "0")}`,
        );
      }
    } finally {
      fs.closeSync(fd);
    }
  }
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
