/**
 * Polkadot.js (ApiPromise) compatible helpers for dev tests.
 * Uses ApiPromise, not PAPI TypedApi — keep them separate.
 *
 * Manual-seal dev nodes can process `author_submitExtrinsic` before the txpool
 * finishes applying the preceding `engine_createBlock` best-block notification.
 * Signing with `{ era: 0 }` (immortal era, anchored to genesis BlockHash[0])
 * prevents transient `1010: Transaction has an ancient birth block` rejections.
 */
import type { Struct } from "@polkadot/types-codec";
import type { INumber } from "@polkadot/types-codec/types";
import type { ApiPromise } from "@polkadot/api";
import { tao } from "./balance.ts";
import type { KeyringPair } from "@moonwall/util";
import type { SignedOrder } from "./limit-orders.js";

export const DEV_SIGN_OPTIONS = { era: 0 } as const;

export async function devForceSetBalance(
    polkadotJs: ApiPromise,
    context: any,
    address: string,
    amount: bigint = tao(1e10)
): Promise<void> {
    await context.createBlock([
        await polkadotJs.tx.sudo
            .sudo(polkadotJs.tx.balances.forceSetBalance(address, amount))
            .signAsync(context.keyring.alice, DEV_SIGN_OPTIONS),
    ]);
}

export async function devAddStake(
    polkadotJs: ApiPromise,
    context: any,
    coldkey: KeyringPair,
    hotkey: string,
    netuid: number,
    amount: bigint
): Promise<void> {
    await context.createBlock([
        await polkadotJs.tx.subtensorModule.addStake(hotkey, netuid, amount).signAsync(coldkey, DEV_SIGN_OPTIONS),
    ]);
}

export async function devAssociateHotKey(
    polkadotJs: ApiPromise,
    context: any,
    coldkey: KeyringPair,
    hotkey: string
): Promise<void> {
    await context.createBlock([
        await polkadotJs.tx.subtensorModule.tryAssociateHotkey(hotkey).signAsync(coldkey, DEV_SIGN_OPTIONS),
    ]);
}

export async function devGetAlphaStake(
    polkadotJs: ApiPromise,
    hotkey: string,
    coldkey: string,
    netuid: number
): Promise<bigint> {
    const value = await polkadotJs.query.subtensorModule.alphaV2<Struct>(hotkey, coldkey, netuid);

    const mantissa = value.getT<INumber>("mantissa").toBigInt();
    const exponent = value.getT<INumber>("exponent").toBigInt();

    let result: bigint;

    if (exponent >= 0n) {
        result = BigInt(mantissa) * BigInt(10) ** BigInt(exponent);
    } else {
        result = BigInt(mantissa) / BigInt(10) ** BigInt(-exponent);
    }

    return result;
}

export async function devSudoSetLockReductionInterval(
    polkadotJs: ApiPromise,
    context: any,
    alice: KeyringPair,
    interval: number
): Promise<void> {
    await context.createBlock([
        await polkadotJs.tx.adminUtils.sudoSetLockReductionInterval(interval).signAsync(alice, DEV_SIGN_OPTIONS),
    ]);
}

export async function devRegisterSubnet(
    polkadotJs: ApiPromise,
    context: any,
    alice: KeyringPair,
    hotkey: KeyringPair
): Promise<number> {
    await context.createBlock([
        await polkadotJs.tx.subtensorModule.registerNetwork(hotkey.address).signAsync(alice, DEV_SIGN_OPTIONS),
    ]);
    const events = (await polkadotJs.query.system.events()) as any;
    const netuid = (events as any[]).filter((e: any) => e.event.method === "NetworkAdded")[0].event.data[0].toNumber();
    return netuid;
}

export async function devEnableSubtoken(
    polkadotJs: ApiPromise,
    context: any,
    alice: KeyringPair,
    netuid: number
): Promise<void> {
    await context.createBlock([
        await polkadotJs.tx.sudo
            .sudo(polkadotJs.tx.adminUtils.sudoSetSubtokenEnabled(netuid, true))
            .signAsync(alice, DEV_SIGN_OPTIONS),
    ]);
}
export async function devExecuteOrders(
    polkadotJs: ApiPromise,
    context: any,
    alice: KeyringPair,
    orders: SignedOrder[],
    shouldFail = false
): Promise<void> {
    await context.createBlock([
        await polkadotJs.tx.limitOrders.executeOrders(orders, shouldFail).signAsync(alice, DEV_SIGN_OPTIONS),
    ]);
}

export async function devPruneLinkedOutput(
    polkadotJs: ApiPromise,
    context: any,
    caller: KeyringPair,
    orderId: `0x${string}`
): Promise<void> {
    await context.createBlock([
        await polkadotJs.tx.limitOrders.pruneLinkedOutput(orderId).signAsync(caller, DEV_SIGN_OPTIONS),
    ]);
}
