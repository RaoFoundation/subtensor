import assert from "node:assert/strict";

import { Keyring } from "@polkadot/api";

import { connectApi } from "../lib/api.js";
import { createTempLogger } from "../lib/file-log.js";

const WS_ENDPOINT = process.env.WS_ENDPOINT ?? "ws://127.0.0.1:9944";
const BLOCK_PRODUCTION_POLL_MS = 1_000;
const RUN_ID = process.env.PROXY_FILTER_RUN_ID ?? `run${Date.now()}p${process.pid}`;
const FUND_SOURCE_URI = process.env.PROXY_FILTER_FUND_SOURCE_URI ?? "//Alice";
const FUND_AMOUNT = BigInt(process.env.PROXY_FILTER_FUND_AMOUNT ?? "5000000000000");

const PROXY_TYPES = ["NonFungible", "SwapHotkey", "NonTransfer", "Owner", "Validate", "Weights"];

const keyring = new Keyring({ type: "sr25519" });
const fundSource = keyring.addFromUri(FUND_SOURCE_URI);
const real = keyring.addFromUri(`//ProxyFilterSecurity//${RUN_ID}//real`);
const delegate = keyring.addFromUri(`//ProxyFilterSecurity//${RUN_ID}//delegate`);
const dummyHotkey = keyring.addFromUri(`//ProxyFilterSecurity//${RUN_ID}//dummy-hotkey`);
const replacementHotkey = keyring.addFromUri(`//ProxyFilterSecurity//${RUN_ID}//replacement-hotkey`);
const ZERO_HASH = `0x${"00".repeat(32)}`;
const logger = createTempLogger("test-proxy-filter-security-regressions.log");
logger.captureConsole();

let api;

// PROTECTED_REGRESSION: proxy-filter-security-regressions; changes require explicit human approval.
async function main() {
  await logger.start();
  api = await connectApi(WS_ENDPOINT, { log: console.log });

  try {
    await assertMetadataAvailable();
    await waitForBlockProduction();

    const chain = await api.rpc.system.chain();
    const runtimeVersion = await api.rpc.state.getRuntimeVersion();
    const startHeader = await api.rpc.chain.getHeader();
    console.log("chain:", chain.toString());
    console.log("runtime:", runtimeVersion.specName.toString(), runtimeVersion.specVersion.toString());
    console.log("start block:", startHeader.number.toString());
    console.log("run id:", RUN_ID);
    console.log("real:", real.address);
    console.log("delegate:", delegate.address);

    await fundProxyAccounts();
    await addProxyRelationships();

    await expectProxyTypeDenied(
      "NonFungible denies swapHotkeyV2",
      "NonFungible",
      api.tx.subtensorModule.swapHotkeyV2(dummyHotkey.address, replacementHotkey.address, null, false)
    );

    await expectProxyTypeAllowed(
      "SwapHotkey allows swapHotkeyV2",
      "SwapHotkey",
      api.tx.subtensorModule.swapHotkeyV2(dummyHotkey.address, replacementHotkey.address, null, false)
    );

    await expectProxyTypeDenied(
      "NonTransfer denies announceColdkeySwap",
      "NonTransfer",
      api.tx.subtensorModule.announceColdkeySwap(ZERO_HASH)
    );

    await expectProxyTypeDenied(
      "NonFungible denies announceColdkeySwap",
      "NonFungible",
      api.tx.subtensorModule.announceColdkeySwap(ZERO_HASH)
    );

    await expectProxyTypeDenied(
      "NonTransfer denies swapColdkey",
      "NonTransfer",
      api.tx.subtensorModule.swapColdkey(replacementHotkey.address)
    );

    await expectProxyTypeDenied(
      "NonFungible denies swapColdkey",
      "NonFungible",
      api.tx.subtensorModule.swapColdkey(replacementHotkey.address)
    );

    await expectProxyTypeDenied(
      "Owner denies sudoSetSnOwnerHotkey",
      "Owner",
      api.tx.adminUtils.sudoSetSnOwnerHotkey(0, replacementHotkey.address)
    );

    const setWeights = api.tx.subtensorModule.setMechanismWeights(0, 0, [], [], 0);
    const serveAxon = api.tx.subtensorModule.serveAxon(0, 1, 2130706433, 8091, 4, 0, 0, 0);
    const setCommitment = api.tx.commitments.setCommitment(0, { fields: [] });
    const validateCalls = [
      ["set weights", setWeights],
      ["serve axon", serveAxon],
      [
        "serve axon TLS",
        api.tx.subtensorModule.serveAxonTls(0, 1, 2130706433, 8092, 4, 0, 0, 0, "0x"),
      ],
      ["serve prometheus", api.tx.subtensorModule.servePrometheus(0, 1, 2130706433, 9091, 4)],
      [
        "associate EVM key",
        api.tx.subtensorModule.associateEvmKey(
          0,
          `0x${"11".repeat(20)}`,
          1,
          `0x${"22".repeat(65)}`
        ),
      ],
      ["set commitment", setCommitment],
    ];
    for (const [name, call] of validateCalls) {
      await expectProxyTypeAllowed(`Validate allows ${name}`, "Validate", call);
    }
    await expectProxyTypeDenied(
      "Validate denies transfer",
      "Validate",
      balancesTransfer(dummyHotkey.address, 1n)
    );

    // Weights is the weights-only subset of Validate.
    await expectProxyTypeAllowed("Weights allows set weights", "Weights", setWeights);
    for (const [name, call] of [
      ["serve axon", serveAxon],
      ["set commitment", setCommitment],
      ["transfer", balancesTransfer(dummyHotkey.address, 1n)],
    ]) {
      await expectProxyTypeDenied(`Weights denies ${name}`, "Weights", call);
    }

    console.log("proxy filter security regressions: ok");
  } finally {
    await api?.disconnect();
    await logger.flush();
  }
}

main().catch(async (error) => {
  await logger.error(error);
  await logger.flush();
  process.exit(1);
});

async function assertMetadataAvailable() {
  const missing = [
    ["Balances.transfer", api.tx.balances?.transferKeepAlive ?? api.tx.balances?.transferAllowDeath ?? api.tx.balances?.transfer],
    ["Utility.batch", api.tx.utility?.batch],
    ["Proxy.addProxy", api.tx.proxy?.addProxy],
    ["Proxy.proxy", api.tx.proxy?.proxy],
    ["SubtensorModule.swapHotkeyV2", api.tx.subtensorModule?.swapHotkeyV2],
    ["SubtensorModule.announceColdkeySwap", api.tx.subtensorModule?.announceColdkeySwap],
    ["SubtensorModule.swapColdkey", api.tx.subtensorModule?.swapColdkey],
    // sudo_set_subnet_owner_hotkey (call 64) was deprecated for
    // sudo_set_sn_owner_hotkey (call 67); the Owner-proxy denial property
    // is the same.
    ["AdminUtils.sudoSetSnOwnerHotkey", api.tx.adminUtils?.sudoSetSnOwnerHotkey],
    ["SubtensorModule.setMechanismWeights", api.tx.subtensorModule?.setMechanismWeights],
    ["SubtensorModule.serveAxon", api.tx.subtensorModule?.serveAxon],
    ["SubtensorModule.serveAxonTls", api.tx.subtensorModule?.serveAxonTls],
    ["SubtensorModule.servePrometheus", api.tx.subtensorModule?.servePrometheus],
    ["SubtensorModule.associateEvmKey", api.tx.subtensorModule?.associateEvmKey],
    ["Commitments.setCommitment", api.tx.commitments?.setCommitment],
  ].filter(([, value]) => !value);

  assert.equal(
    missing.length,
    0,
    `${missing.map(([name]) => name).join(", ")} unavailable; run against a runtime with these calls in metadata`
  );
}

async function waitForBlockProduction() {
  const observed = [];
  let previous = (await api.rpc.chain.getHeader()).number.toBigInt();
  const deadline = Date.now() + 180_000;

  while (Date.now() < deadline && observed.length < 2) {
    await sleep(BLOCK_PRODUCTION_POLL_MS);
    const current = (await api.rpc.chain.getHeader()).number.toBigInt();
    if (current > previous) {
      observed.push(current);
      previous = current;
      console.log("observed produced block:", current.toString());
    }
  }

  assert.equal(observed.length, 2, `block production did not advance twice; observed ${observed.length} advances`);
}

async function fundProxyAccounts() {
  await signedBatch(
    fundSource,
    [balancesTransfer(real.address, FUND_AMOUNT), balancesTransfer(delegate.address, FUND_AMOUNT)],
    "fund proxy filter test accounts"
  );

  for (const [account, label] of [
    [real, "real"],
    [delegate, "delegate"],
  ] as const) {
    const free = (await api.query.system.account(account.address)).data.free.toBigInt();
    assert.ok(free >= FUND_AMOUNT, `${label} funding failed: free=${free}`);
    console.log(`${label} funded:`, account.address, free.toString());
  }
}

async function addProxyRelationships() {
  const calls = PROXY_TYPES.map((proxyType) => api.tx.proxy.addProxy(delegate.address, proxyType, 0));
  const result = await signedBatch(real, calls, "add proxy filter relationships");
  for (const proxyType of PROXY_TYPES) {
    assertEvent(result.events, "proxy", "ProxyAdded", (event) => event.data[2].toString() === proxyType);
    console.log("proxy added:", `type=${proxyType}`);
  }
}

// Fee-free proxied calls (weights, serving, commitments) are validated in the
// transaction pool: a proxy type that does not admit the call is rejected with
// InvalidRealAccount (custom error 22) before inclusion; an admitted call may
// still be rejected by its own checks (e.g. no stake on the real account).
const INVALID_REAL_ACCOUNT = 22;

async function expectProxyTypeDenied(label, proxyType, call) {
  const result = await proxyCall(proxyType, call, label);
  if (result.poolError !== undefined) {
    assert.equal(
      result.poolError,
      INVALID_REAL_ACCOUNT,
      `${label}: expected pool rejection InvalidRealAccount (22), got custom error ${result.poolError}`
    );
    console.log(`${label}: denied by proxy type at validation`);
    return;
  }
  assert.equal(
    result.error,
    "system.CallFiltered",
    `${label}: expected system.CallFiltered, got ${result.error ?? "Ok"}`
  );
  console.log(`${label}: denied by proxy filter`);
}

async function expectProxyTypeAllowed(label, proxyType, call) {
  const result = await proxyCall(proxyType, call, label);
  if (result.poolError !== undefined) {
    assert.notEqual(result.poolError, INVALID_REAL_ACCOUNT, `${label}: proxy type unexpectedly rejected at validation`);
    console.log(`${label}: passed proxy type check; call rejected by its own validation (custom error ${result.poolError})`);
    return;
  }
  assert.notEqual(result.error, "system.CallFiltered", `${label}: unexpectedly denied by proxy filter`);
  console.log(`${label}: passed proxy filter with inner result ${result.error ?? "Ok"}`);
}

async function proxyCall(proxyType, call, label) {
  let result;
  try {
    result = await submitAndWait(delegate, api.tx.proxy.proxy(real.address, proxyType, call), `proxy ${label}`);
  } catch (error) {
    const match = /Invalid Transaction: Custom error: (\d+)/.exec(String(error?.message ?? error));
    if (!match) throw error;
    return { poolError: Number(match[1]) };
  }
  const event = assertEvent(result.events, "proxy", "ProxyExecuted");
  const dispatchResult = event.event.data.result ?? event.event.data[0];
  if (dispatchResult.isOk) {
    return { error: null };
  }
  return { error: formatDispatchError(dispatchResult.asErr) };
}

async function signedBatch(signer, calls, label) {
  const batched = api.tx.utility.batchAll ? api.tx.utility.batchAll(calls) : api.tx.utility.batch(calls);
  return submitAndWait(signer, batched, label);
}

async function submitAndWait(signer, tx, label) {
  // Pool rejections do not consume a nonce, while included proxy failures do.
  // Query the node each time instead of reusing a lagging account subscription.
  const nonce = await api.rpc.system.accountNextIndex(signer.address);
  return new Promise<any>((resolve, reject) => {
    let unsubscribe;
    let settled = false;

    const finish = (fn, value) => {
      if (settled) return;
      settled = true;
      unsubscribe?.();
      fn(value);
    };

    tx.signAndSend(signer, { nonce }, ({ status, events, dispatchError }) => {
      if (dispatchError) {
        finish(reject, new Error(`${label} failed: ${formatDispatchError(dispatchError)}`));
        return;
      }

      if (status.isInBlock || status.isFinalized) {
        for (const { event } of events) {
          if (event.section === "system" && event.method === "ExtrinsicFailed") {
            const [error] = event.data;
            finish(reject, new Error(`${label} failed: ${formatDispatchError(error)}`));
            return;
          }
        }
      }

      if (status.isInBlock) {
        finish(resolve, { blockHash: status.asInBlock.toString(), events });
      } else if (status.isFinalized) {
        finish(resolve, { blockHash: status.asFinalized.toString(), events });
      }
    })
      .then((unsub) => {
        unsubscribe = unsub;
      })
      .catch((error) => finish(reject, error));
  });
}

function balancesTransfer(dest, amount) {
  if (api.tx.balances.transferKeepAlive) {
    return api.tx.balances.transferKeepAlive(dest, amount);
  }
  if (api.tx.balances.transferAllowDeath) {
    return api.tx.balances.transferAllowDeath(dest, amount);
  }
  return api.tx.balances.transfer(dest, amount);
}

function assertEvent(events, section, method, predicate: (event: any) => boolean = () => true) {
  const event = events.find((record) => {
    return record.event.section === section && record.event.method === method && predicate(record.event);
  });
  assert.ok(event, `${section}.${method} event not found`);
  return event;
}

function formatDispatchError(error) {
  if (!error.isModule) {
    return error.toString();
  }
  const decoded = api.registry.findMetaError(error.asModule);
  return `${decoded.section}.${decoded.name}`;
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}
