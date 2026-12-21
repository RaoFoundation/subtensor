import type { KeyringPair } from "@moonwall/util";
import { MultiAddress, subtensor } from "@polkadot-api/descriptors";
import type { TypedApi } from "polkadot-api";
import { keyringPairFromUri } from "./account.ts";
import { waitForTransactionCompletion } from "./transactions.ts";

// Each file owns a genesis funder and a separate derivation namespace. This
// keeps both setup nonces and test balances independent on the shared network.
// Keep //Alice reserved for sudo setup (e.g. 05-proxied-carrier.test.ts).
const funders = {
    basic: "Ferdie",
    scaling: "Bob",
    edge: "Charlie",
    timing: "Dave",
    mortality: "Eve",
} as const;

type ShieldSuite = keyof typeof funders;

export function shieldAccount(suite: ShieldSuite, name: string): KeyringPair {
    return keyringPairFromUri(`//${funders[suite]}//Shield//${name}`);
}

const SHIELD_INITIAL_BALANCE = 100_000_000_000n;

export async function fundShieldAccounts(
    api: TypedApi<typeof subtensor>,
    suite: ShieldSuite,
    accounts: KeyringPair[]
): Promise<number> {
    const accountInfos = await Promise.all(
        accounts.map((account) => api.query.System.Account.getValue(account.address, { at: "finalized" }))
    );
    const unfunded = accounts.filter((_, index) => accountInfos[index].data.free < SHIELD_INITIAL_BALANCE);
    if (unfunded.length === 0) {
        return 0;
    }

    const { blockHash } = await waitForTransactionCompletion(
        api.tx.Utility.batch_all({
            calls: unfunded.map(
                (account) =>
                    api.tx.Balances.transfer_keep_alive({
                        dest: MultiAddress.Id(account.address),
                        value: SHIELD_INITIAL_BALANCE,
                    }).decodedCall
            ),
        }),
        keyringPairFromUri(`//${funders[suite]}`)
    );
    return Number(await api.query.System.Number.getValue({ at: blockHash }));
}
