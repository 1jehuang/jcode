/** NDJSON line framing over a byte stream. */

import { StringDecoder } from "node:string_decoder";

/**
 * A complete NDJSON line failed to parse.
 *
 * The decoder throws this instead of the raw JSON.parse error so callers can
 * still deliver frames that were decoded before the malformed line in the same
 * chunk. A decode error means the stream is no longer trustworthy; discard the
 * decoder rather than continuing to use it.
 */
export class NdjsonDecodeError extends Error {
  /** Frames decoded before the malformed line, in wire order. */
  readonly frames: unknown[];

  constructor(cause: unknown, frames: unknown[]) {
    const detail = cause instanceof Error ? cause.message : String(cause);
    super(`invalid NDJSON frame: ${detail}`, { cause });
    this.name = "NdjsonDecodeError";
    this.frames = frames;
  }
}

/**
 * Incremental newline-delimited JSON decoder.
 *
 * Sockets can split both UTF-8 characters and JSON lines across chunks. Keep
 * incomplete characters and lines until more bytes arrive. Blank lines are
 * skipped, matching the Rust reader.
 */
export class NdjsonDecoder {
  private readonly utf8 = new StringDecoder("utf8");
  private buffer = "";

  push(chunk: Buffer | string): unknown[] {
    // A string is already decoded, so flush pending bytes before appending it.
    this.buffer += typeof chunk === "string" ? this.utf8.end() + chunk : this.utf8.write(chunk);
    const out: unknown[] = [];
    let index = this.buffer.indexOf("\n");
    while (index !== -1) {
      const line = this.buffer.slice(0, index).trim();
      this.buffer = this.buffer.slice(index + 1);
      if (line !== "") {
        try {
          out.push(JSON.parse(line));
        } catch (error) {
          // Drop the corrupt tail: the connection is failing, and a later
          // push() must not resume from the middle of a malformed stream.
          this.buffer = "";
          throw new NdjsonDecodeError(error, out);
        }
      }
      index = this.buffer.indexOf("\n");
    }
    return out;
  }
}

export function encodeFrame(frame: unknown): string {
  return `${JSON.stringify(frame)}\n`;
}
