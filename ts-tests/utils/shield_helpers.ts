import { hexToBytes, sealMevShieldTransaction } from "@bittensor/sdk";
import type { KeyringPair } from "@moonwall/util";
import type { subtensor } from "@polkadot-api/descriptors";
import { type TypedApi, Binary } from "polkadot-api";
import { getSignerFromKeypair } from "./account.ts";

export type ShieldRuntimeMode = "release" | "fast";

const FAST_RUNTIME_THRESHOLD_MS = 6_000;

export const getShieldRuntimeMode = (): ShieldRuntimeMode => {
    const mode = process.env.SHIELD_RUNTIME ?? "release";
    if (mode !== "release" && mode !== "fast") {
        throw new Error(`Unsupported SHIELD_RUNTIME value: ${mode}`);
    }
    return mode;
};

export const getShieldSlotDurationMs = (): number => (getShieldRuntimeMode() === "fast" ? 250 : 12_000);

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
    // Timestamp.MinimumPeriod is SLOT_DURATION / 2 (6000 ms for release, 125 ms
    // for fast-runtime), so reading the runtime constant verifies the active
    // runtime without spending a full finalized block waiting on Timestamp.Now.
    const minimumPeriodMs = Number(await api.constants.Timestamp.MinimumPeriod());
    const slotDurationMs = minimumPeriodMs * 2;

    const expectedMode = getShieldRuntimeMode();
    const detectedMode: ShieldRuntimeMode = slotDurationMs < FAST_RUNTIME_THRESHOLD_MS ? "fast" : "release";
    if (detectedMode !== expectedMode) {
        throw new Error(
            `Expected the ${expectedMode} Shield runtime, but detected ${detectedMode} from a ${slotDurationMs}ms slot duration (MinimumPeriod=${minimumPeriodMs}ms).`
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
