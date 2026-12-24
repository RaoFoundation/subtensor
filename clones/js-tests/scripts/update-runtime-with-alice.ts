import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { Keyring } from "@polkadot/api";
import { blake2AsHex } from "@polkadot/util-crypto";

import { connectApi } from "../lib/api.js";
import { createTempLogger } from "../lib/file-log.js";
import { runMain } from "../lib/run.js";

const WS_ENDPOINT = process.env.WS_ENDPOINT ?? "ws://127.0.0.1:9944";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
// clones/js-tests/scripts -> monorepo root
const REPO_ROOT = path.resolve(__dirname, "..", "..", "..");
const DEFAULT_WASM_PATH = path.join(
  REPO_ROOT,
  "target",
  "release",
  "wbuild",
  "node-subtensor-runtime",
  "node_subtensor_runtime.compact.compressed.wasm"
);
const WASM_PATH = process.env.RUNTIME_WASM_PATH ?? DEFAULT_WASM_PATH;

// DEFAULT_BLOCK_SIZE_LIMIT in sc-basic-authorship; our node does not change it. A
// block author never includes a larger transaction, and nobody reports an error.
const BLOCK_SIZE_LIMIT = 4 * 1024 * 1024 + 512;
// Room for the signature, the block header and the inherents.
const BLOCK_OVERHEAD = 1024;
const FINALIZE_TIMEOUT_MS = 5 * 60 * 1000;

const keyring = new Keyring({ type: "sr25519" });
const alice = keyring.addFromUri("//Alice");
const logger = createTempLogger("runtime-update-alice.log");
logger.captureConsole();

function formatDispatchError(api, error) {
  if (!error.isModule) {
    return error.toString();
  }

  const decoded = api.registry.findMetaError(error.asModule);
  return `${decoded.section}.${decoded.name}: ${decoded.docs.join(" ")}`;
}

async function submitAndWait(api, signer, tx, label) {
  return new Promise<any>((resolve, reject) => {
    let unsubscribe;
    let settled = false;

    const finish = (fn, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timeout);
      unsubscribe?.();
      fn(value);
    };
    const timeout = setTimeout(
      () => finish(reject, new Error(`${label} was not finalized within 5 minutes`)),
      FINALIZE_TIMEOUT_MS
    );

    tx.signAndSend(signer, ({ status, events, dispatchError }) => {
      if (dispatchError) {
        finish(reject, new Error(`${label} failed: ${formatDispatchError(api, dispatchError)}`));
        return;
      }

      if (status.isInBlock || status.isFinalized) {
        for (const { event } of events) {
          if (event.section === "system" && event.method === "ExtrinsicFailed") {
            const [error] = event.data;
            finish(reject, new Error(`${label} failed: ${formatDispatchError(api, error)}`));
            return;
          }
          // Sudo itself succeeds when the call inside it fails.
          if (event.section === "sudo" && event.method === "Sudid") {
            const [result] = event.data;
            if (result.isErr) {
              finish(reject, new Error(`${label} failed: ${formatDispatchError(api, result.asErr)}`));
              return;
            }
          }
        }
      }

      if (status.isFinalized) {
        finish(resolve, status.asFinalized.toString());
      }
    })
      .then((unsub) => {
        unsubscribe = unsub;
      })
      .catch((error) => finish(reject, error));
  });
}

async function connect() {
  return connectApi(WS_ENDPOINT, { log: console.log });
}

function assertFitsIntoBlock(size) {
  const limit = BLOCK_SIZE_LIMIT - BLOCK_OVERHEAD;
  if (size <= limit) return;
  const message =
    `the runtime has ${size} bytes, ${size - limit} more than fit into a block (${limit}). ` +
    "No block author would include this upgrade. Make the runtime smaller. " +
    "Release builds are about 8% smaller than this build.";
  console.log(`::error title=Runtime too big::${message}`);
  throw new Error(message);
}

async function main() {
  await logger.start();
  assert.ok(fs.existsSync(WASM_PATH), `runtime wasm not found: ${WASM_PATH}`);
  const wasm = fs.readFileSync(WASM_PATH);
  assertFitsIntoBlock(wasm.length);

  let api = await connect();

  try {
    assert.ok(api.tx.sudo?.sudo, "Sudo.sudo is not available in runtime metadata");
    assert.ok(api.tx.system?.setCode, "System.setCode is not available in runtime metadata");

    const sudoKey = await api.query.sudo.key();
    assert.equal(
      sudoKey.toString(),
      alice.address,
      `Alice is not the sudo key; sudo key is ${sudoKey.toString()}`
    );

    const before = await api.rpc.state.getRuntimeVersion();

    console.log("endpoint:", WS_ENDPOINT);
    console.log("sudo:", alice.address);
    console.log("runtime before:", before.specName.toString(), before.specVersion.toString());
    console.log("wasm:", WASM_PATH);
    console.log("wasm bytes:", wasm.length);

    const code = `0x${wasm.toString("hex")}`;
    let blockHash;
    try {
      blockHash = await submitAndWait(
        api,
        alice,
        api.tx.sudo.sudo(api.tx.system.setCode(code)),
        "runtime upgrade"
      );
    } catch (error) {
      if (!String(error).includes("system.SpecVersionNeedsToIncrease")) throw error;
      // For example a pull request labeled no-spec-version-bump. The regressions
      // still have to test its runtime and not mainnet's.
      console.log("spec_version is not newer: replacing the runtime without running its migrations");
      blockHash = await submitAndWait(
        api,
        alice,
        api.tx.sudo.sudo(api.tx.system.setCodeWithoutChecks(code)),
        "runtime replacement"
      );
    }

    console.log("runtime upgrade finalized in block:", blockHash);

    await api.disconnect();
    api = await connect();

    const after = await api.rpc.state.getRuntimeVersion();
    console.log("runtime after:", after.specName.toString(), after.specVersion.toString());
    const codeHash = await api.rpc.state.getStorageHash("0x3a636f6465");
    assert.equal(codeHash.toHex(), blake2AsHex(wasm), `the clone does not run ${WASM_PATH}`);
  } finally {
    await api.disconnect();
  }
}

runMain(main, logger);
