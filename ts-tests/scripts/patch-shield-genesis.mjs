import { readFileSync, writeFileSync } from "node:fs";
import { createKeyringPairFromUri } from "@bittensor/sdk";

// Pre-fund deterministic MEV Shield suite accounts at localnet genesis so each
// Shield shard starts immediately without spending finalized blocks on setup
// transfers. Keep in step with ts-tests/utils/shield_accounts.ts; any account
// not listed here still falls back to on-chain funding in fundShieldAccounts().
const SHIELD_INITIAL_BALANCE = 100_000_000_000;

const SHIELD_PREFUNDED_URIS = [
    // basic (00.01-basic.test.ts)
    "//Ferdie//Shield//Alice",
    "//Ferdie//Shield//Bob",
    "//Ferdie//Shield//Charlie",
    "//Ferdie//Shield//Dave",
    "//Ferdie//Shield//Eve",
    "//Ferdie//Shield//Ferdie",
    "//Ferdie//Shield//One",
    "//Ferdie//Shield//Two",
    "//Ferdie//Shield//ShieldT04Recipient",
    // scaling (01-scaling.test.ts)
    "//Bob//Shield//Alice",
    "//Bob//Shield//Bob",
    "//Bob//Shield//Charlie",
    "//Bob//Shield//Dave",
    "//Bob//Shield//Eve",
    // edge (02-edge-cases.test.ts)
    "//Charlie//Shield//Alice",
    "//Charlie//Shield//Bob",
    "//Charlie//Shield//Charlie",
    "//Charlie//Shield//Dave",
    // timing (03-timing.test.ts)
    "//Dave//Shield//Alice",
    "//Dave//Shield//Bob",
    "//Dave//Shield//Charlie",
    "//Dave//Shield//Dave",
    "//Dave//Shield//Eve",
    "//Dave//Shield//Ferdie",
    "//Dave//Shield//One",
    "//Dave//Shield//Two",
    // mortality (04-mortality.test.ts)
    "//Eve//Shield//Eve",
    "//Eve//Shield//Ferdie",
];

const specPath = process.argv[2];
if (!specPath) {
    console.error("usage: node scripts/patch-shield-genesis.mjs <plain-chain-spec.json>");
    process.exit(2);
}

const spec = JSON.parse(readFileSync(specPath, "utf8"));
const balances = spec?.genesis?.runtimeGenesis?.patch?.balances?.balances;
if (!Array.isArray(balances)) {
    throw new Error(`Expected genesis.runtimeGenesis.patch.balances.balances array in ${specPath}`);
}

const existing = new Set(balances.map(([address]) => address));
for (const uri of SHIELD_PREFUNDED_URIS) {
    const { address } = createKeyringPairFromUri(uri, "sr25519");
    if (!existing.has(address)) {
        balances.push([address, SHIELD_INITIAL_BALANCE]);
        existing.add(address);
    }
}

writeFileSync(specPath, JSON.stringify(spec));
