import type { ExecFileOptions, ExecFileSyncOptionsWithStringEncoding } from "node:child_process";

export declare const BINARY_PATH: string;

export declare function execThcapSync(
  args?: string[],
  options?: ExecFileSyncOptionsWithStringEncoding
): string;

export declare function execThcapJsonSync<T = unknown>(
  args?: string[],
  options?: ExecFileSyncOptionsWithStringEncoding
): T | null;

export declare function execThcapAsync(
  args?: string[],
  options?: ExecFileOptions
): Promise<{ stdout: string; stderr: string }>;
