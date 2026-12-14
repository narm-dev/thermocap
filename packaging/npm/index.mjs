import { execFile, execFileSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

/** Absolute path to the prebuilt Apple Silicon `thcap` binary. */
export const BINARY_PATH = path.join(__dirname, "bin", "thcap");

export function execThcapSync(args = [], options = {}) {
  return execFileSync(BINARY_PATH, args, {
    encoding: "utf8",
    ...options,
  });
}

export function execThcapJsonSync(args = [], options = {}) {
  const withJson = args.includes("--json") ? args : [...args, "--json"];
  const out = execThcapSync(withJson, options).trim();
  return out ? JSON.parse(out) : null;
}

export function execThcapAsync(args = [], options = {}) {
  return new Promise((resolve, reject) => {
    execFile(BINARY_PATH, args, { encoding: "utf8", ...options }, (err, stdout, stderr) => {
      if (err) {
        err.stdout = stdout;
        err.stderr = stderr;
        reject(err);
        return;
      }
      resolve({ stdout, stderr });
    });
  });
}
