import { hexToBytes, sealMevShieldTransaction } from "@bittensor/sdk";
import type { KeyringPair } from "@moonwall/util";
import type { subtensor } from "@polkadot-api/descriptors";
import { sleep } from "@zombienet/utils";
import { type TypedApi, Binary } from "polkadot-api";
import { getSignerFromKeypair } from "./account.ts";

// `release-2s` is the production runtime built with `two-second-blocks`: only the
// slot is shorter. A 250 ms slot is not an option, because it outruns the key
// rotation and can finalize a wrapper without unshielding its inner call.
const SLOT_DURATION_MS = { release: 12_000, "release-2s": 2_000 } as const;

export type ShieldRuntimeMode = keyof typeof SLOT_DURATION_MS;

export const getShieldRuntimeMode = (): ShieldRuntimeMode => {
    const mode = process.env.SHIELD_RUNTIME ?? "release";
    if (mode !== "release" && mode !== "release-2s") {
        throw new Error(`Unsupported SHIELD_RUNTIME value: ${mode}`);
    }
    return mode;
};

export const getShieldSlotDurationMs = (): number => SLOT_DURATION_MS[getShieldRuntimeMode()];

/**
 * Waits for a new best block, then until `fraction` of that block's slot has
 * passed. Blocks are authored at the wall-clock slot boundaries, so a fraction
 * close to 1 is just before the next block. The finalized head cannot serve as
 * the reference: it moves more than a second after a block, which is late in a
 * two-second slot.
 */
export const waitForSlotPosition = async (api: TypedApi<typeof subtensor>, fraction: number): Promise<void> => {
    const slotMs = getShieldSlotDurationMs();
    const startBlock = await api.query.System.Number.getValue({ at: "best" });
    const deadline = Date.now() + 10 * slotMs;
    while ((await api.query.System.Number.getValue({ at: "best" })) <= startBlock) {
        if (Date.now() > deadline) {
            throw new Error(`Timed out waiting for a best block after #${startBlock}`);
        }
        await sleep(20);
    }
    const slotStart = Math.floor(Date.now() / slotMs) * slotMs;
    await sleep(Math.max(0, slotStart + fraction * slotMs - Date.now()));
};

const keyToBytes = (key: unknown): Uint8Array => {
    if (key instanceof Uint8Array) {
        return key;
    }
    if (typeof key === "object" && key !== null && "asBytes" in key) {
        return (key as Binary).asBytes();
    }
    if (typeof key === "string") {
        return hexToBytes(key, "MEV shield key");
    }
    throw new Error(`Unexpected MEV shield key type: ${typeof key}`);
};

export const getNextKey = async (api: TypedApi<typeof subtensor>): Promise<Uint8Array | undefined> => {
    // Query at "best" (not default "finalized") because keys rotate every block
    // and finalized lags ~2 blocks behind best with GRANDPA. Using finalized
    // would return a stale key whose hash won't match CurrentKey/NextKey at
    // block-building time, causing InvalidShieldedTxPubKeyHash rejection.
    const key = await api.query.MevShield.NextKey.getValue({ at: "best" });
    if (!key) return undefined;
    return keyToBytes(key);
};

export const checkRuntime = async (api: TypedApi<typeof subtensor>) => {
    // Timestamp.MinimumPeriod is SLOT_DURATION / 2, so reading the runtime
    // constant verifies the active runtime without spending a full finalized
    // block waiting on Timestamp.Now.
    const minimumPeriodMs = Number(await api.constants.Timestamp.MinimumPeriod());
    const slotDurationMs = minimumPeriodMs * 2;

    const expectedMode = getShieldRuntimeMode();
    const expectedSlotDurationMs = getShieldSlotDurationMs();
    if (slotDurationMs !== expectedSlotDurationMs) {
        throw new Error(
            `Expected the ${expectedMode} Shield runtime with ${expectedSlotDurationMs}ms slots, but detected a ${slotDurationMs}ms slot duration (MinimumPeriod=${minimumPeriodMs}ms).`
        );
    }
};

export const getCurrentKey = async (api: TypedApi<typeof subtensor>): Promise<Uint8Array | undefined> => {
    const key = await api.query.MevShield.CurrentKey.getValue({ at: "best" });
    if (!key) return undefined;
    return keyToBytes(key);
};

export const waitForShieldKeysReady = async (
    api: TypedApi<typeof subtensor>,
    { requireCurrentKey = true, timeoutMs = 120_000 }: { requireCurrentKey?: boolean; timeoutMs?: number } = {}
): Promise<void> => {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        const [nextKey, currentKey] = await Promise.all([
            getNextKey(api),
            requireCurrentKey ? getCurrentKey(api) : Promise.resolve(undefined),
        ]);
        if (nextKey !== undefined && (!requireCurrentKey || currentKey !== undefined)) {
            return;
        }
        await new Promise((resolve) => setTimeout(resolve, 500));
    }
    throw new Error("Timed out waiting for MEV Shield keys to populate");
};

export const encryptTransaction = async (plaintext: Uint8Array, publicKey: Uint8Array): Promise<Uint8Array> => {
    return sealMevShieldTransaction(publicKey, plaintext);
};

export const submitEncrypted = async (
    api: TypedApi<typeof subtensor>,
    signer: KeyringPair,
    innerTxBytes: Uint8Array,
    publicKey: Uint8Array,
    nonce?: number
) => {
    const ciphertext = await encryptTransaction(innerTxBytes, publicKey);
    return submitEncryptedRaw(api, signer, ciphertext, nonce);
};

export const submitEncryptedRaw = async (
    api: TypedApi<typeof subtensor>,
    signer: KeyringPair,
    ciphertext: Uint8Array,
    nonce?: number
) => {
    const tx = api.tx.MevShield.submit_encrypted({
        ciphertext: Binary.fromBytes(ciphertext),
    });
    return tx.signAndSubmit(getSignerFromKeypair(signer), {
        ...(nonce !== undefined ? { nonce } : {}),
        mortality: { mortal: true, period: 8 },
    });
};
