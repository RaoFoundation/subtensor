import { keyringPairFromUri } from "./account.ts";
import { waitForTransactionWithRetry } from "./transactions.js";
import type { TypedApi } from "polkadot-api";
import { MultiAddress, type subtensor } from "@polkadot-api/descriptors";

// ── Transaction wrappers (throw on failure) ─────────────────────────────

export async function sudoSwapColdkey(
    api: TypedApi<typeof subtensor>,
    oldAddress: string,
    newAddress: string
): Promise<void> {
    const alice = keyringPairFromUri("//Alice");
    const internalCall = api.tx.SubtensorModule.swap_coldkey({
        destination_coldkey: newAddress,
    });
    const tx = api.tx.Sudo.sudo_as({ who: MultiAddress.Id(oldAddress), call: internalCall.decodedCall });
    await waitForTransactionWithRetry(api, tx, alice, "sudo_swap_coldkey");
}

// ── Storage query helpers ───────────────────────────────────────────────

/** Get the owner coldkey of a hotkey. */
export async function getHotkeyOwner(api: TypedApi<typeof subtensor>, hotkey: string): Promise<string> {
    return await api.query.SubtensorModule.Owner.getValue(hotkey);
}

/** Get the list of hotkeys owned by a coldkey. */
export async function getOwnedHotkeys(api: TypedApi<typeof subtensor>, coldkey: string): Promise<string[]> {
    return await api.query.SubtensorModule.OwnedHotkeys.getValue(coldkey);
}

/** Get the list of hotkeys a coldkey is staking to. */
export async function getStakingHotkeys(api: TypedApi<typeof subtensor>, coldkey: string): Promise<string[]> {
    return await api.query.SubtensorModule.StakingHotkeys.getValue(coldkey);
}

/** Get the owner coldkey of a subnet. */
export async function getSubnetOwner(api: TypedApi<typeof subtensor>, netuid: number): Promise<string> {
    return await api.query.SubtensorModule.SubnetOwner.getValue(netuid);
}
export async function sudoSwapColdkey(
    api: TypedApi<typeof subtensor>,
    oldAddress: string,
    newAddress: string
): Promise<void> {
    const alice = keyringPairFromUri("//Alice");
    const internalCall = api.tx.SubtensorModule.swap_coldkey({
        destination_coldkey: newAddress,
    });
    const tx = api.tx.Sudo.sudo_as({ who: MultiAddress.Id(oldAddress), call: internalCall.decodedCall });
    await waitForTransactionWithRetry(api, tx, alice, "sudo_swap_coldkey");
}

// ── Storage query helpers ───────────────────────────────────────────────

/** Get the owner coldkey of a hotkey. */
export async function getHotkeyOwner(api: TypedApi<typeof subtensor>, hotkey: string): Promise<string> {
    return await api.query.SubtensorModule.Owner.getValue(hotkey);
}

/** Get the list of hotkeys owned by a coldkey. */
export async function getOwnedHotkeys(api: TypedApi<typeof subtensor>, coldkey: string): Promise<string[]> {
    return await api.query.SubtensorModule.OwnedHotkeys.getValue(coldkey);
}

/** Get the list of hotkeys a coldkey is staking to. */
export async function getStakingHotkeys(api: TypedApi<typeof subtensor>, coldkey: string): Promise<string[]> {
    return await api.query.SubtensorModule.StakingHotkeys.getValue(coldkey);
}

/** Get the owner coldkey of a subnet. */
export async function getSubnetOwner(api: TypedApi<typeof subtensor>, netuid: number): Promise<string> {
    return await api.query.SubtensorModule.SubnetOwner.getValue(netuid);
}
