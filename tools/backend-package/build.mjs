// The distributed guest uses canonical source paths on every build machine.
// usage: build.mjs <backend>, the crate flick-backend-<backend>
import { spawnSync } from "node:child_process";
import { readFileSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { guestEnvironment, nativeEnvironment } from "./environment.mjs";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const backend = process.argv[2];
if (!/^[a-z]+$/.test(backend ?? "")) throw new Error("usage: build.mjs <backend>");
const channel = /^channel = "([^"]+)"/m.exec(readFileSync(join(root, "rust-toolchain.toml"), "utf8"))?.[1];
if (!channel) throw new Error("rust-toolchain.toml must pin a compiler channel");
const cargoHome = resolve(process.env.CARGO_HOME ?? join(homedir(), ".cargo"));

const fromPath = (name) => {
  for (const dir of (process.env.PATH ?? "").split(delimiter)) {
    const candidate = join(dir, name);
    try {
      if (statSync(candidate).isFile()) return candidate;
    } catch {}
  }
  return null;
};

const tool = (name) => {
  const viaRustup = spawnSync("rustup", ["which", "--toolchain", channel, name], { cwd: root, encoding: "utf8" });
  if (!viaRustup.error && viaRustup.status === 0) return viaRustup.stdout.trim();
  const direct = fromPath(name);
  if (!direct) throw new Error(`cannot locate pinned ${name} (rustup unavailable and not on PATH)`);
  return direct;
};

const cargo = tool("cargo");
const rustc = tool("rustc");
const version = spawnSync(rustc, ["-vV"], { cwd: root, encoding: "utf8" });
if (version.error) throw version.error;
if (version.status !== 0) throw new Error(version.stderr || "cannot inspect the pinned rustc");
if (!version.stdout.includes(`release: ${channel}`)) {
  throw new Error(`pinned rustc channel ${channel} required, got:\n${version.stdout}`);
}
const native = nativeEnvironment({ root, cargo, rustc, environment: process.env });
const bootstrap = spawnSync(cargo, ["build", "--locked", "-p", "flick-component-build", "--bin", "flick-guest-rustc"], { cwd: root, env: native, stdio: "inherit" });
if (bootstrap.error) throw bootstrap.error;
if (bootstrap.status !== 0) process.exit(bootstrap.status ?? 1);
const wrapper = join(native.CARGO_TARGET_DIR, "debug", `flick-guest-rustc${process.platform === "win32" ? ".exe" : ""}`);
const env = guestEnvironment({ root, cargoHome, cargo, rustc, wrapper, rustcVersion: version.stdout, environment: process.env });
for (const [command, extra] of [["build", ["--release"]], ["clippy", ["--", "-D", "warnings"]]]) {
  const result = spawnSync(cargo, [command, "-p", `flick-backend-${backend}`, "--features", "guest", "--target", "wasm32-unknown-unknown", ...extra], { cwd: root, env, stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}
