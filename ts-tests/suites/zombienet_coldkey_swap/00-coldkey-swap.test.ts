import { expect, beforeAll } from "vitest";
import { describeSuite } from "@moonwall/cli";
import { subtensor } from "@polkadot-api/descriptors";
import { u32 } from "@polkadot-api/substrate-bindings";
import { Keyring } from "@polkadot/keyring";
import { blake2AsU8a } from "@polkadot/util-crypto";
import { Binary, type TypedApi } from "polkadot-api";
import {
    addNewSubnetwork,
    addStake,
    forceSetBalance,
    generateKeyringPair,
    getBalance,
    getHotkeyOwner,
    getOwnedHotkeys,
    getStake,
    getStakingHotkeys,
    getSubnetOwner,
    sendTransaction,
    startCall,
    tao,
} from "../../utils";

describeSuite({
    id: "00_coldkey_swap",
    title: "▶ coldkey swap extrinsic",
    foundationMethods: "zombie",
    testCases: ({ it, context, log }) => {
        let api: TypedApi<typeof subtensor>;

        beforeAll(async () => {
            api = context.papi("Node").getTypedApi(subtensor);
        });

        it({
            id: "T01",
            title: "happy path: swap (verifies full state migration)",
            test: async () => {
                const oldColdkey = generateKeyringPair("sr25519");
                const newColdkey = generateKeyringPair("sr25519");
                const hotkey = generateKeyringPair("sr25519");

                await forceSetBalance(api, oldColdkey.address);
                await forceSetBalance(api, hotkey.address);

                // Create a subnet (oldColdkey becomes subnet owner)
                const netuid = await addNewSubnetwork(api, hotkey, oldColdkey);
                await startCall(api, netuid, oldColdkey);
                log(`Created subnet ${netuid}`);

                // Add stake
                await addStake(api, oldColdkey, hotkey.address, netuid, tao(200));

                // Snapshot state before swap
                const stakeBefore = await getStake(api, hotkey.address, oldColdkey.address, netuid);
                expect(stakeBefore, "should have stake before swap").toBeGreaterThan(0n);
                expect(await getSubnetOwner(api, netuid), "old coldkey should own the subnet").toBe(oldColdkey.address);
                expect(await getHotkeyOwner(api, hotkey.address), "old coldkey should own the hotkey").toBe(
                    oldColdkey.address
                );
                expect(
                    await getOwnedHotkeys(api, oldColdkey.address),
                    "old coldkey should have owned hotkeys"
                ).toContain(hotkey.address);
                expect(
                    await getStakingHotkeys(api, oldColdkey.address),
                    "old coldkey should have staking hotkeys"
                ).toContain(hotkey.address);
                const balanceBefore = await getBalance(api, oldColdkey.address);
                log(`Before swap — stake: ${stakeBefore}, balance: ${balanceBefore}`);

                // Swap
                const swapTx = api.tx.SubtensorModule.swap_coldkey({
                    destination_coldkey: newColdkey.address,
                });
                const swapResult = await sendTransaction(swapTx, oldColdkey);
                expect(swapResult.success, `swap should succeed: ${swapResult.errorMessage ?? "unknown error"}`).toBe(
                    true
                );
                log("Swap executed");

                // Verify stake migrated
                const stakeOldAfter = await getStake(api, hotkey.address, oldColdkey.address, netuid);
                expect(stakeOldAfter, "old coldkey should have no stake").toBe(0n);
                const stakeNewAfter = await getStake(api, hotkey.address, newColdkey.address, netuid);
                expect(stakeNewAfter, "new coldkey should have all the stake").toBeGreaterThanOrEqual(stakeBefore);
                log(`Stake migrated: old=${stakeOldAfter}, new=${stakeNewAfter}`);

                // Verify subnet ownership transferred
                expect(await getSubnetOwner(api, netuid), "new coldkey should own the subnet").toBe(newColdkey.address);
                log("Subnet ownership transferred");

                // Verify hotkey ownership transferred
                expect(await getHotkeyOwner(api, hotkey.address), "new coldkey should own the hotkey").toBe(
                    newColdkey.address
                );
                expect(
                    await getOwnedHotkeys(api, oldColdkey.address),
                    "old coldkey should have no owned hotkeys"
                ).not.toContain(hotkey.address);
                expect(await getOwnedHotkeys(api, newColdkey.address), "new coldkey should own the hotkey").toContain(
                    hotkey.address
                );
                log("Hotkey ownership transferred");

                // Verify staking hotkeys transferred
                expect(
                    await getStakingHotkeys(api, oldColdkey.address),
                    "old coldkey should have no staking hotkeys"
                ).not.toContain(hotkey.address);
                expect(
                    await getStakingHotkeys(api, newColdkey.address),
                    "new coldkey should have staking hotkeys"
                ).toContain(hotkey.address);
                log("Staking hotkeys transferred");

                // Verify balance transferred
                const balanceOldAfter = await getBalance(api, oldColdkey.address);
                expect(balanceOldAfter, "old coldkey balance should be 0").toBe(0n);
                const balanceNewAfter = await getBalance(api, newColdkey.address);
                const swapCost = await api.constants.SubtensorModule.KeySwapCost();
                expect(balanceNewAfter, "new coldkey should have balance").toBeGreaterThan(0n);
                expect(balanceNewAfter, "swap should charge the key swap cost").toBeLessThanOrEqual(
                    balanceBefore - swapCost
                );
                log(`Balance: old=${balanceOldAfter}, new=${balanceNewAfter}`);
            },
        });

        it({
            id: "T02",
            title: "swap fails: balance pays the fee but not the swap cost",
            test: async () => {
                const poorKey = generateKeyringPair("sr25519");

                const swapTx = api.tx.SubtensorModule.swap_coldkey({
                    destination_coldkey: generateKeyringPair("sr25519").address,
                });
                const fee = (await swapTx.getPaymentInfo(poorKey.address)).partial_fee;
                const swapCost = await api.constants.SubtensorModule.KeySwapCost();
                await forceSetBalance(api, poorKey.address, fee + swapCost / 2n);
                const result = await sendTransaction(swapTx, poorKey);
                expect(result.success, "swap should fail").toBe(false);
                expect(result.errorMessage, "should fail with NotEnoughBalanceToPaySwapColdKey").toContain(
                    "NotEnoughBalanceToPaySwapColdKey"
                );
                log("Swap rejected for insufficient balance");
            },
        });

        it({
            id: "T03",
            title: "swap fails: new coldkey is the signing coldkey",
            test: async () => {
                const coldkey = generateKeyringPair("sr25519");
                await forceSetBalance(api, coldkey.address);

                const swapTx = api.tx.SubtensorModule.swap_coldkey({ destination_coldkey: coldkey.address });
                const result = await sendTransaction(swapTx, coldkey);
                expect(result.success, "swap should fail").toBe(false);
                expect(result.errorMessage, "should fail with NewColdKeyIsSameWithOld").toContain(
                    "NewColdKeyIsSameWithOld"
                );
            },
        });

        it({
            id: "T04",
            title: "dispute without announcement: fails",
            test: async () => {
                const someKey = generateKeyringPair("sr25519");
                await forceSetBalance(api, someKey.address);

                const disputeTx = api.tx.SubtensorModule.dispute_coldkey_swap();
                const result = await sendTransaction(disputeTx, someKey);
                expect(result.success, "dispute should fail (no announcement)").toBe(false);
                log("Dispute without announcement rejected");
            },
        });

        it({
            id: "T05",
            title: "clear announcement without announcement: fails",
            test: async () => {
                const coldkey = generateKeyringPair("sr25519");
                await forceSetBalance(api, coldkey.address);

                const clearTx = api.tx.SubtensorModule.clear_coldkey_swap_announcement();
                const result = await sendTransaction(clearTx, coldkey);
                expect(result.success, "clear should fail (no announcement)").toBe(false);
                log("Clear without announcement rejected");
            },
        });

        it({
            id: "T06",
            title: "announcements from before V500 can be executed, disputed, cleared, and reset",
            test: async () => {
                const sudo = new Keyring({ type: "sr25519" }).addFromUri("//Alice");
                const executor = generateKeyringPair("sr25519");
                const disputant = generateKeyringPair("sr25519");
                const clearer = generateKeyringPair("sr25519");
                const destination = generateKeyringPair("sr25519");
                const announcements = api.query.SubtensorModule.ColdkeySwapAnnouncements;
                const disputes = api.query.SubtensorModule.ColdkeySwapDisputes;
                const clearDelay = await api.query.SubtensorModule.ColdkeySwapReannouncementDelay.getValue();
                const delayCall = (duration: number) =>
                    api.tx.AdminUtils.sudo_set_coldkey_swap_reannouncement_delay({ duration }).decodedCall;
                const keys = [executor, disputant, clearer];
                for (const key of keys) {
                    await forceSetBalance(api, key.address);
                }
                // Seed the legacy SCALE values as though they survived the runtime upgrade.
                const value = Binary.fromBytes(
                    Uint8Array.from([...u32.enc(0), ...blake2AsU8a(destination.publicKey, 256)])
                );
                const items = await Promise.all(
                    keys.map(
                        async (key): Promise<[Binary, Binary]> => [
                            Binary.fromHex(await announcements.getKey(key.address)),
                            value,
                        ]
                    )
                );
                const rootCall = async (call: Parameters<typeof api.tx.Sudo.sudo>[0]["call"]) => {
                    const result = await sendTransaction(api.tx.Sudo.sudo({ call }), sudo);
                    expect(result.success).toBe(true);
                    expect(api.event.Sudo.Sudid.filter(result.events)[0]?.sudo_result.success).toBe(true);
                };
                const invalid = (code: number) => ({ type: "Invalid", value: { type: "Custom", value: code } });
                await rootCall(api.tx.System.set_storage({ items }).decodedCall);
                try {
                    await rootCall(delayCall(0));
                    const blocked = await sendTransaction(
                        api.tx.SubtensorModule.swap_coldkey({ destination_coldkey: destination.address }),
                        executor
                    );
                    expect(JSON.parse(blocked.errorMessage ?? "null")).toEqual(invalid(0));
                    expect(
                        (
                            await sendTransaction(
                                api.tx.SubtensorModule.swap_coldkey_announced({ new_coldkey: destination.address }),
                                executor
                            )
                        ).success
                    ).toBe(true);
                    expect(await getBalance(api, destination.address)).toBeGreaterThan(0n);
                    expect(await announcements.getValue(executor.address)).toBeUndefined();

                    expect(
                        (await sendTransaction(api.tx.SubtensorModule.dispute_coldkey_swap(), disputant)).success
                    ).toBe(true);
                    expect(await disputes.getValue(disputant.address)).toBeGreaterThan(0);
                    const clearDisputed = await sendTransaction(
                        api.tx.SubtensorModule.clear_coldkey_swap_announcement(),
                        disputant
                    );
                    expect(JSON.parse(clearDisputed.errorMessage ?? "null")).toEqual(invalid(21));
                    await rootCall(
                        api.tx.SubtensorModule.reset_coldkey_swap_keep_locked({
                            coldkey: disputant.address,
                        }).decodedCall
                    );
                    expect(await announcements.getValue(disputant.address)).toBeUndefined();
                    expect(await disputes.getValue(disputant.address)).toBe(0);
                    const remark = api.tx.System.remark({ remark: Binary.fromHex("0x") });
                    const locked = await sendTransaction(remark, disputant);
                    expect(JSON.parse(locked.errorMessage ?? "null")).toEqual(invalid(0));
                    await rootCall(
                        api.tx.SubtensorModule.reset_coldkey_swap({ coldkey: disputant.address }).decodedCall
                    );
                    expect(await disputes.getValue(disputant.address)).toBeUndefined();
                    expect((await sendTransaction(remark, disputant)).success).toBe(true);

                    expect(
                        (await sendTransaction(api.tx.SubtensorModule.clear_coldkey_swap_announcement(), clearer))
                            .success
                    ).toBe(true);
                    expect(await announcements.getValue(clearer.address)).toBeUndefined();
                } finally {
                    await rootCall(delayCall(clearDelay));
                }
            },
        });
    },
});
