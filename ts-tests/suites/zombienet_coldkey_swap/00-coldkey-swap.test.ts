import { expect, beforeAll } from "vitest";
import { describeSuite } from "@moonwall/cli";
import { subtensor } from "@polkadot-api/descriptors";
import type { TypedApi } from "polkadot-api";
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
                const swapCost = await api.query.TransactionFeeParameters.ColdkeySwapCost.getValue();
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
                const swapCost = await api.query.TransactionFeeParameters.ColdkeySwapCost.getValue();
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
    },
});
