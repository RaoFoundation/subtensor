import { hexToBytes as hexToU8a } from "@bittensor/sdk";
import { beforeAll, describeSuite, expect } from "@moonwall/cli";
import type { KeyringPair } from "@moonwall/util";
import { MultiAddress, subtensor } from "@polkadot-api/descriptors";
import { Binary, type PolkadotClient, type TxCallData, type TypedApi } from "polkadot-api";
import {
    checkRuntime,
    encryptTransaction,
    generateKeyringPair,
    getAccountNonce,
    getBalance,
    getNextKey,
    getSignerFromKeypair,
    getStake,
    keyringPairFromUri,
    tao,
    waitForFinalizedBlocks,
    waitForShieldKeysReady,
    waitForTransactionBestBlock,
    waitForTransactionCompletion,
} from "../../utils";

// A delegate submits `Proxy::proxy(real, MevShield::submit_encrypted(ct))`, where
// `ct` encrypts the delegate's own signed `Proxy::proxy(real, <call>)`. The
// runtime's carrier locator accepts the proxied carrier; the decrypted inner
// transaction is applied in the same block, right after its wrapper.

type Api = TypedApi<typeof subtensor>;

type EventRecord = {
    phase: { type: string; value?: unknown };
    event: { type: string; value: { type: string; value: unknown } };
};

type ProxyResult = { success: boolean; value: unknown };
type FeePaid = { who: string; actual_fee: bigint; tip: bigint };

type Scenario = {
    real: KeyringPair;
    delegate: KeyringPair;
    delegateFunds: "ed" | "funded";
    realPaysFee: boolean;
};

const STAKE_AMOUNT = tao(10);
const DELEGATE_FUNDS = tao(10);
const SHIELD_ERA_PERIOD = 8;

const newScenario = (delegateFunds: Scenario["delegateFunds"], realPaysFee: boolean): Scenario => ({
    real: generateKeyringPair("sr25519"),
    delegate: generateKeyringPair("sr25519"),
    delegateFunds,
    realPaysFee,
});

const eventsAt = (events: EventRecord[], index: number) =>
    events.filter(({ phase }) => phase.type === "ApplyExtrinsic" && phase.value === index).map(({ event }) => event);

const findEvents = (events: EventRecord["event"][], pallet: string, name: string) =>
    events.filter(({ type, value }) => type === pallet && value.type === name).map(({ value }) => value.value);

const proxyResults = (events: EventRecord["event"][]) =>
    findEvents(events, "Proxy", "ProxyExecuted").map((value) => (value as { result: ProxyResult }).result);

const feesPaid = (events: EventRecord["event"][]) =>
    findEvents(events, "TransactionPayment", "TransactionFeePaid") as FeePaid[];

describeSuite({
    id: "05_proxied_carrier",
    title: "MEV Shield — proxied encrypted carrier (Staking proxy)",
    foundationMethods: "zombie",
    testCases: ({ it, context }) => {
        let client: PolkadotClient;
        let api: Api;
        let existentialDeposit: bigint;
        let netuid: number;

        const hotkey = generateKeyringPair("sr25519");

        // One isolated (real, delegate) pair per case: the cases run concurrently.
        const edOnly = newScenario("ed", false);
        const stakeOk = newScenario("funded", false);
        const transferDenied = newScenario("funded", false);
        const realPays = newScenario("ed", true);
        const scenarios = [edOnly, stakeOk, transferDenied, realPays];

        /**
         * Build the shielded pair: the inner `Proxy::proxy(real, innerCall)` signed by the
         * delegate at `nonce + 1`, encrypted into a `submit_encrypted` carrier that the
         * delegate wraps in `Proxy::proxy(real, ...)` and signs at `nonce`.
         */
        const buildProxiedCarrier = async (scenario: Scenario, innerCall: TxCallData) => {
            const { real, delegate } = scenario;
            const nextKey = await getNextKey(api);
            if (nextKey == null) throw new Error("Shield encryption key is unavailable");

            const nonce = await getAccountNonce(api, delegate.address);
            const innerHex = await api.tx.Proxy.proxy({
                real: MultiAddress.Id(real.address),
                force_proxy_type: undefined,
                call: innerCall,
            }).sign(getSignerFromKeypair(delegate), { nonce: nonce + 1 });

            const ciphertext = await encryptTransaction(hexToU8a(innerHex), nextKey);
            const carrier = api.tx.MevShield.submit_encrypted({ ciphertext: Binary.fromBytes(ciphertext) });
            const outer = api.tx.Proxy.proxy({
                real: MultiAddress.Id(real.address),
                force_proxy_type: undefined,
                call: carrier.decodedCall,
            });

            const submit = () =>
                outer.signAndSubmit(getSignerFromKeypair(delegate), {
                    nonce,
                    mortality: { mortal: true, period: SHIELD_ERA_PERIOD },
                });
            return { submit, innerHex, nonce };
        };

        /** Events of the wrapper and of the decrypted inner extrinsic in the wrapper's block. */
        const wrapperAndInnerEvents = async (blockHash: string, wrapperIndex: number, innerHex: string) => {
            const events = (await api.query.System.Events.getValue({ at: blockHash })) as unknown as EventRecord[];
            const body = await client.getBlockBody(blockHash);
            const innerIndex = body.findIndex((xt) => xt.toLowerCase() === innerHex.toLowerCase());
            expect(innerIndex, "decrypted inner extrinsic must be in the wrapper's block").toBeGreaterThanOrEqual(0);
            expect(innerIndex).not.toBe(wrapperIndex);
            return { wrapper: eventsAt(events, wrapperIndex), inner: eventsAt(events, innerIndex) };
        };

        const addStakeCall = () =>
            api.tx.SubtensorModule.add_stake({
                hotkey: hotkey.address,
                netuid,
                amount_staked: STAKE_AMOUNT,
            }).decodedCall;

        beforeAll(async () => {
            client = context.papi("Node");
            api = client.getTypedApi(subtensor);

            await checkRuntime(api);

            existentialDeposit = await api.constants.Balances.ExistentialDeposit();
            const alice = keyringPairFromUri("//Alice");

            // Round 1 (wait for best-block inclusion): Alice funds every test
            // account, sets lock reduction interval / zero network rate limit,
            // and registers the subnet in a single atomic batch.
            const balances: [string, bigint][] = [
                [hotkey.address, tao(1e10)],
                ...scenarios.flatMap(({ real, delegate, delegateFunds }): [string, bigint][] => [
                    [real.address, tao(1e4)],
                    [delegate.address, delegateFunds === "ed" ? existentialDeposit : DELEGATE_FUNDS],
                ]),
            ];
            const sudoSetup = api.tx.Utility.batch_all({
                calls: [
                    ...balances.map(
                        ([who, amount]) =>
                            api.tx.Balances.force_set_balance({ who: MultiAddress.Id(who), new_free: amount })
                                .decodedCall
                    ),
                    api.tx.AdminUtils.sudo_set_lock_reduction_interval({ interval: 1n }).decodedCall,
                    api.tx.AdminUtils.sudo_set_network_rate_limit({ rate_limit: 0n }).decodedCall,
                ],
            });
            const aliceNonce = await getAccountNonce(api, alice.address);
            const round1Tx = api.tx.Utility.batch_all({
                calls: [
                    api.tx.Sudo.sudo({ call: sudoSetup.decodedCall }).decodedCall,
                    api.tx.SubtensorModule.register_network({ hotkey: hotkey.address }).decodedCall,
                ],
            });
            const round1 = await waitForTransactionBestBlock(round1Tx, alice, 3 * 60 * 1000, {
                nonce: aliceNonce,
                at: "best",
            });
            const addedEvents = findEvents(
                round1.events as unknown as EventRecord["event"][],
                "SubtensorModule",
                "NetworkAdded"
            ) as [number, number][];
            if (addedEvents.length > 0) {
                netuid = addedEvents[addedEvents.length - 1][0];
            } else {
                const totalNetworks = await api.query.SubtensorModule.TotalNetworks.getValue({ at: round1.blockHash });
                netuid = totalNetworks - 1;
            }
            const registeredOwner = await api.query.SubtensorModule.SubnetOwner.getValue(netuid, {
                at: round1.blockHash,
            });
            expect(registeredOwner).toBe(alice.address);

            // Round 2 (wait for full GRANDPA finalization): activate the subnet
            // and configure every real's Staking proxy in parallel. Because
            // Round 2 finalizes on top of Round 1, all balances, subnet setup,
            // and proxy grants are finalized before any test case starts.
            await Promise.all([
                waitForTransactionCompletion(api.tx.SubtensorModule.start_call({ netuid }), alice, 3 * 60 * 1000, {
                    nonce: aliceNonce + 1,
                    at: "best",
                }),
                ...scenarios.map(async ({ real, delegate, realPaysFee }) => {
                    const addProxy = api.tx.Proxy.add_proxy({
                        delegate: MultiAddress.Id(delegate.address),
                        proxy_type: { type: "Staking", value: undefined },
                        delay: 0,
                    });
                    const tx = realPaysFee
                        ? api.tx.Utility.batch_all({
                              calls: [
                                  addProxy.decodedCall,
                                  api.tx.Proxy.set_real_pays_fee({
                                      delegate: MultiAddress.Id(delegate.address),
                                      pays_fee: true,
                                  }).decodedCall,
                              ],
                          })
                        : addProxy;
                    await waitForTransactionCompletion(tx, real, 3 * 60 * 1000, { nonce: 0, at: "best" });
                }),
                waitForShieldKeysReady(api),
            ]);
        }, 600_000);

        it({
            id: "T01",
            title: "RealPaysFee=false: a delegate holding only the existential deposit cannot pay for Proxy(MEV(add_stake))",
            test: async () => {
                const { real, delegate } = edOnly;
                const stakeBefore = await getStake(api, hotkey.address, real.address, netuid);
                const realBefore = await getBalance(api, real.address);

                const { submit, nonce } = await buildProxiedCarrier(edOnly, addStakeCall());
                const error = await submit().then(
                    () => undefined,
                    (e: unknown) => e
                );

                // The pool rejects the wrapper: the delegate pays, and paying would
                // take it below the existential deposit.
                expect(error, "wrapper must be rejected").toBeDefined();
                expect(error instanceof Error ? error.message : String(error)).toMatch(/Payment/);

                await waitForFinalizedBlocks(api, 2);
                expect(await getAccountNonce(api, delegate.address)).toBe(nonce);
                expect(await getBalance(api, delegate.address)).toBe(existentialDeposit);
                expect(await getBalance(api, real.address)).toBe(realBefore);
                expect(await getStake(api, hotkey.address, real.address, netuid)).toBe(stakeBefore);
            },
        });

        it({
            id: "T02",
            title: "RealPaysFee=false: a funded delegate's Proxy(MEV(add_stake)) lands with wrapper and inner succeeding",
            test: async () => {
                const { real, delegate } = stakeOk;
                const stakeBefore = await getStake(api, hotkey.address, real.address, netuid);
                const realBefore = await getBalance(api, real.address);
                const delegateBefore = await getBalance(api, delegate.address);

                const { submit, innerHex } = await buildProxiedCarrier(stakeOk, addStakeCall());
                const result = await submit();
                expect(result.ok, "wrapper must succeed").toBe(true);

                const { wrapper, inner } = await wrapperAndInnerEvents(result.block.hash, result.block.index, innerHex);

                // Wrapper: the carrier is dispatched as the real, and the delegate pays.
                expect(proxyResults(wrapper)).toEqual([{ success: true, value: undefined }]);
                expect(findEvents(wrapper, "MevShield", "EncryptedSubmitted")).toMatchObject([{ who: real.address }]);
                const wrapperFees = feesPaid(wrapper);
                expect(wrapperFees.map(({ who }) => who)).toEqual([delegate.address]);

                // Inner: add_stake is dispatched as the real, and the delegate pays.
                expect(findEvents(inner, "System", "ExtrinsicSuccess")).toHaveLength(1);
                expect(proxyResults(inner)).toEqual([{ success: true, value: undefined }]);
                const innerFees = feesPaid(inner);
                expect(innerFees.map(({ who }) => who)).toEqual([delegate.address]);

                expect(await getStake(api, hotkey.address, real.address, netuid)).toBeGreaterThan(stakeBefore);
                expect(await getBalance(api, real.address)).toBe(realBefore - STAKE_AMOUNT);
                expect(await getBalance(api, delegate.address)).toBe(
                    delegateBefore - wrapperFees[0].actual_fee - innerFees[0].actual_fee
                );
            },
        });

        it({
            id: "T03",
            title: "RealPaysFee=false: Proxy(MEV(transfer)) wrapper lands; the inner Proxy executes but its transfer is filtered",
            test: async () => {
                const { real, delegate } = transferDenied;
                const recipient = generateKeyringPair("sr25519");
                const realBefore = await getBalance(api, real.address);

                const transfer = api.tx.Balances.transfer_keep_alive({
                    dest: MultiAddress.Id(recipient.address),
                    value: tao(1),
                }).decodedCall;
                const { submit, innerHex } = await buildProxiedCarrier(transferDenied, transfer);
                const result = await submit();
                expect(result.ok, "wrapper must succeed").toBe(true);

                const { wrapper, inner } = await wrapperAndInnerEvents(result.block.hash, result.block.index, innerHex);

                expect(proxyResults(wrapper)).toEqual([{ success: true, value: undefined }]);
                expect(findEvents(wrapper, "MevShield", "EncryptedSubmitted")).toMatchObject([{ who: real.address }]);
                expect(feesPaid(wrapper).map(({ who }) => who)).toEqual([delegate.address]);

                // The inner Proxy::proxy itself executes: it is applied successfully and
                // charged to the delegate. A Staking proxy may not transfer, so the
                // proxied transfer it dispatches is rejected by the proxy filter.
                expect(findEvents(inner, "System", "ExtrinsicSuccess")).toHaveLength(1);
                expect(findEvents(inner, "System", "ExtrinsicFailed")).toHaveLength(0);
                expect(findEvents(inner, "Balances", "Transfer")).toHaveLength(0);
                const innerResults = proxyResults(inner);
                expect(innerResults).toHaveLength(1);
                expect(innerResults[0]).toMatchObject({
                    success: false,
                    value: { type: "Module", value: { type: "System", value: { type: "CallFiltered" } } },
                });
                expect(feesPaid(inner).map(({ who }) => who)).toEqual([delegate.address]);

                expect(await getBalance(api, recipient.address)).toBe(0n);
                expect(await getBalance(api, real.address)).toBe(realBefore);
            },
        });

        it({
            id: "T04",
            title: "RealPaysFee=true: an existential-deposit-only delegate's Proxy(MEV(add_stake)) succeeds and the real pays",
            test: async () => {
                const { real, delegate } = realPays;
                const stakeBefore = await getStake(api, hotkey.address, real.address, netuid);
                const realBefore = await getBalance(api, real.address);

                const { submit, innerHex, nonce } = await buildProxiedCarrier(realPays, addStakeCall());
                const result = await submit();
                expect(result.ok, "wrapper must succeed").toBe(true);

                const { wrapper, inner } = await wrapperAndInnerEvents(result.block.hash, result.block.index, innerHex);

                expect(proxyResults(wrapper)).toEqual([{ success: true, value: undefined }]);
                expect(findEvents(wrapper, "MevShield", "EncryptedSubmitted")).toMatchObject([{ who: real.address }]);
                expect(findEvents(inner, "System", "ExtrinsicSuccess")).toHaveLength(1);
                expect(proxyResults(inner)).toEqual([{ success: true, value: undefined }]);

                // Both the carrier fee and the inner fee are charged to the real.
                const fees = [...feesPaid(wrapper), ...feesPaid(inner)];
                expect(fees.map(({ who }) => who)).toEqual([real.address, real.address]);
                const totalFee = fees.reduce((sum, { actual_fee }) => sum + actual_fee, 0n);
                expect(totalFee).toBeGreaterThan(0n);

                expect(await getStake(api, hotkey.address, real.address, netuid)).toBeGreaterThan(stakeBefore);
                expect(await getBalance(api, real.address)).toBe(realBefore - STAKE_AMOUNT - totalFee);
                expect(await getBalance(api, delegate.address)).toBe(existentialDeposit);
                expect(await getAccountNonce(api, delegate.address)).toBe(nonce + 2);
            },
        });
    },
});
