/**
 * Socket path resolution, following `jcode_storage::runtime_dir` (re-exported
 * as `jcode_harness_api::sockets::runtime_dir`), the one definition.
 *
 * The bridge and every client must resolve the same directory or nothing can
 * connect, so the rules here follow the Rust function exactly, and
 * `test/sockets.test.ts` pins them against `jcode debug socket-path`. TMPDIR is
 * never read: it differs between processes of the same user, and a client
 * that followed it would dial a socket nobody listens on. The SDK only dials,
 * it creates no directory.
 */

import { execFileSync } from "node:child_process";
import os from "node:os";
import path from "node:path";
import { createHash } from "node:crypto";

let darwinUserTempDir: string | undefined;

/** `getconf DARWIN_USER_TEMP_DIR`, the per-user temp dir, read once. */
function darwinTempDir(): string {
  if (darwinUserTempDir === undefined) {
    const out = execFileSync("/usr/bin/getconf", ["DARWIN_USER_TEMP_DIR"], {
      encoding: "utf8",
    }).trim();
    if (out === "") {
      throw new Error("getconf DARWIN_USER_TEMP_DIR printed nothing");
    }
    darwinUserTempDir = out;
  }
  return darwinUserTempDir;
}

export function runtimeDir(): string {
  const explicit = process.env.JCODE_RUNTIME_DIR;
  if (explicit) return explicit;
  const xdg = process.env.XDG_RUNTIME_DIR;
  if (xdg) return xdg;
  if (process.platform === "darwin") return path.join(darwinTempDir(), "jcode");
  if (process.platform === "win32") {
    return path.join(os.tmpdir(), `jcode-${userDiscriminator()}`);
  }
  return `/tmp/jcode-${process.geteuid!()}`;
}

/** Windows only: the Rust side names the dir after USERNAME or USER. */
function userDiscriminator(): string {
  return sanitize(process.env.USERNAME ?? process.env.USER ?? "user");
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
  return process.env.JCODE_API_SOCKET ?? path.join(runtimeDir(), "jcode-api.sock");
}

/** Path of the internal daemon socket. `JCODE_SOCKET` overrides. */
export function legacySocketPath(): string {
  return process.env.JCODE_SOCKET ?? path.join(runtimeDir(), "jcode.sock");
}
