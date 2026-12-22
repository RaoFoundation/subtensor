import { expect, beforeAll } from "vitest";
import { describeSuite } from "@moonwall/cli";
import { subtensor } from "@polkadot-api/descriptors";
import type { TypedApi } from "polkadot-api";
import {
    addNewSubnetwork,
    addStake,
    burnedRegister,
    forceSetBalance,
    generateKeyringPair,
    getBalance,
    getHotkeyOwner,
    getOwnedHotkeys,
    getStake,
    getStakingHotkeys,
    getSubnetOwner,
    startCall,
    sudoSwapColdkey,
    tao,
} from "../../utils";

describeSuite({
    id: "01_coldkey_swap_sudo",
    title: "▶ coldkey swap sudo operations",
    foundationMethods: "zombie",
    testCases: ({ it, context, log }) => {
        let api: TypedApi<typeof subtensor>;

        beforeAll(async () => {
            api = context.papi("Node").getTypedApi(subtensor);
        });

        it({
            id: "T01",
            title: "swap as root through sudo_as: transfers stake and ownership across multiple subnets",
            test: async () => {
                const oldColdkey = generateKeyringPair("sr25519");
                const newColdkey = generateKeyringPair("sr25519");
                const hotkey1 = generateKeyringPair("sr25519");
                const hotkey2 = generateKeyringPair("sr25519");

                await forceSetBalance(api, oldColdkey.address);
                await forceSetBalance(api, hotkey1.address);
                await forceSetBalance(api, hotkey2.address);

                // Create two subnets
                const netuid1 = await addNewSubnetwork(api, hotkey1, oldColdkey);
                await startCall(api, netuid1, oldColdkey);
                const netuid2 = await addNewSubnetwork(api, hotkey2, oldColdkey);
                await startCall(api, netuid2, oldColdkey);
                log(`Created subnets ${netuid1} and ${netuid2}`);

                // Register hotkey1 on subnet2 and stake on both
                await burnedRegister(api, netuid2, hotkey1.address, oldColdkey);
                await addStake(api, oldColdkey, hotkey1.address, netuid1, tao(100));
                await addStake(api, oldColdkey, hotkey1.address, netuid2, tao(50));

                const stake1Before = await getStake(api, hotkey1.address, oldColdkey.address, netuid1);
                const stake2Before = await getStake(api, hotkey1.address, oldColdkey.address, netuid2);
                expect(stake1Before, "should have stake on subnet1").toBeGreaterThan(0n);
                expect(stake2Before, "should have stake on subnet2").toBeGreaterThan(0n);
                const balanceBefore = await getBalance(api, oldColdkey.address);
                log(`Before — subnet1 stake: ${stake1Before}, subnet2 stake: ${stake2Before}`);

                // Sudo swap
                await sudoSwapColdkey(api, oldColdkey.address, newColdkey.address);
                log("Sudo swap executed");

                // Verify both subnets' stake migrated
                expect(
                    await getStake(api, hotkey1.address, oldColdkey.address, netuid1),
                    "old coldkey stake on subnet1 should be 0"
                ).toBe(0n);
                expect(
                    await getStake(api, hotkey1.address, newColdkey.address, netuid1),
                    "new coldkey should have stake on subnet1"
                ).toBeGreaterThan(0n);
                expect(
                    await getStake(api, hotkey1.address, oldColdkey.address, netuid2),
                    "old coldkey stake on subnet2 should be 0"
                ).toBe(0n);
                expect(
                    await getStake(api, hotkey1.address, newColdkey.address, netuid2),
                    "new coldkey should have stake on subnet2"
                ).toBeGreaterThan(0n);
                log("Stake migrated on both subnets");

                // Verify subnet ownership transferred
                expect(await getSubnetOwner(api, netuid1), "new coldkey should own subnet1").toBe(newColdkey.address);
                expect(await getSubnetOwner(api, netuid2), "new coldkey should own subnet2").toBe(newColdkey.address);

                // Verify hotkey ownership transferred
                expect(await getHotkeyOwner(api, hotkey1.address), "hotkey1 owner").toBe(newColdkey.address);
                expect(await getHotkeyOwner(api, hotkey2.address), "hotkey2 owner").toBe(newColdkey.address);

                // Verify old coldkey is fully empty
                expect(
                    (await getOwnedHotkeys(api, oldColdkey.address)).length,
                    "old coldkey should own no hotkeys"
                ).toBe(0);
                expect(
                    (await getStakingHotkeys(api, oldColdkey.address)).length,
                    "old coldkey should have no staking hotkeys"
                ).toBe(0);
                expect(await getBalance(api, oldColdkey.address), "old coldkey balance should be 0").toBe(0n);
                const swapCost = await api.query.TransactionFeeParameters.ColdkeySwapCost.getValue();
                expect(
                    await getBalance(api, newColdkey.address),
                    "new coldkey should hold the balance less the key swap cost"
                ).toBe(balanceBefore - swapCost);

                log("All state migrated across both subnets");
            },
        });
    },
});
