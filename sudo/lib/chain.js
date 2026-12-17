"use strict";

const process = require("node:process");
const { ApiPromise, WsProvider } = require("@polkadot/api");
const { apiName, normalize, storagePlan } = require("./diff");

function formatError(error) {
  if (error == null) return "Unknown error";
  if (typeof error === "string") return error || "Unknown error";
  if (typeof error.message === "string" && error.message.length > 0) return error.message;
  if (error.error) return formatError(error.error);
  if (typeof error.type === "string") {
    const details = [];
    if (error.code !== undefined) details.push(`code ${error.code}`);
    if (typeof error.reason === "string" && error.reason.length > 0) details.push(error.reason);
    return details.length ? `WebSocket ${error.type} (${details.join(": ")})` : `WebSocket ${error.type}`;
  }
  return String(error) || "Unknown error";
}

function isTransientChainError(error) {
  if (error == null) return false;
  if (!(error instanceof Error)) return true;
  const message = formatError(error);
  return /WebSocket|Timed out connecting|Unexpected server response:\s*5\d\d|ECONNRESET|ECONNREFUSED|ETIMEDOUT|EAI_AGAIN|ENOTFOUND|EPIPE|socket hang up|disconnected|not connected|retry after finalization/i.test(message);
}

async function connect(endpoint, timeoutMs = 60_000) {
  let timer;
  const provider = new WsProvider(endpoint, false);
  try {
    const apiPromise = ApiPromise.create({
      provider,
      noInitWarn: true,
      throwOnConnect: true,
    });
    // Start only after the API attaches listeners. This is a one-shot read.
    const connectPromise = provider.connect().then(() => new Promise(() => {}));
    apiPromise.catch(() => {});
    connectPromise.catch(() => {});
    return await Promise.race([
      apiPromise,
      connectPromise,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error(`Timed out connecting to ${endpoint}`)), timeoutMs);
      }),
    ]);
  } catch (error) {
    await provider.disconnect().catch(() => {});
    throw error instanceof Error && error.message ? error : new Error(formatError(error), { cause: error });
  } finally {
    clearTimeout(timer);
  }
}

async function readAt(api, blockHash) {
  const values = {};
  const errors = {};
  for (const entry of storagePlan()) {
    const pallet = api.query[apiName(entry.pallet)];
    const getter = pallet?.[apiName(entry.item)];
    if (typeof getter !== "function") {
      errors[entry.key] = `Missing live storage ${entry.pallet}.${entry.item}`;
      continue;
    }
    try {
      values[entry.key] = normalize((await getter.at(blockHash)).toPrimitive());
    } catch (error) {
      errors[entry.key] = formatError(error);
    }
  }
  return { values, errors };
}

async function finalizedContext(api) {
  const blockHash = (await api.rpc.chain.getFinalizedHead()).toHex();
  const [header, version] = await Promise.all([
    api.rpc.chain.getHeader(blockHash),
    api.rpc.state.getRuntimeVersion(blockHash),
  ]);
  const specVersion = version.specVersion.toNumber();
  if (specVersion !== api.runtimeVersion.specVersion.toNumber()) {
    throw new Error("Live call metadata and finalized block have different runtime versions; retry after finalization");
  }
  return {
    blockHash,
    blockNumber: header.number.toNumber(),
    genesisHash: api.genesisHash.toHex(),
    specVersion,
  };
}

async function withChain(endpoint, callback, options = {}) {
  const attempts = options.attempts ?? 4;
  const retryDelayMs = options.retryDelayMs ?? 2_000;
  const timeoutMs = options.timeoutMs;
  let lastError;
  for (let attempt = 1; attempt <= attempts; attempt++) {
    let api;
    try {
      api = await connect(endpoint, timeoutMs);
    } catch (error) {
      lastError = error;
      if (attempt === attempts) throw error;
      const delayMs = retryDelayMs * attempt;
      console.error(`Connection to ${endpoint} failed (attempt ${attempt}/${attempts}: ${formatError(error)}); retrying in ${delayMs}ms...`);
      await new Promise((resolve) => setTimeout(resolve, delayMs));
      continue;
    }
    try {
      return await callback(api);
    } catch (error) {
      lastError = error;
      if (attempt === attempts || !isTransientChainError(error)) throw error;
      const delayMs = retryDelayMs * attempt;
      console.error(`RPC read from ${endpoint} failed (attempt ${attempt}/${attempts}: ${formatError(error)}); retrying in ${delayMs}ms...`);
      await new Promise((resolve) => setTimeout(resolve, delayMs));
    } finally {
      await api.disconnect().catch(() => {});
    }
  }
  throw lastError;
}

// A WebSocket implementation can leave its RPC timeout interval alive if a
// failed handshake never emits close. These are one-shot CLIs: after awaited
// disconnect and flushing output, a failed invocation must actually exit.
async function runCli(main) {
  try {
    await main();
  } catch (error) {
    console.error(formatError(error));
    process.exitCode = 1;
  }
  if (process.exitCode) {
    await Promise.all([process.stdout, process.stderr].map((stream) =>
      new Promise((resolve) => stream.write("", resolve)),
    ));
    process.exit(process.exitCode);
  }
}

module.exports = { connect, finalizedContext, formatError, isTransientChainError, readAt, withChain, runCli };
