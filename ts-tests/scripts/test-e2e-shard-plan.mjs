import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import {
    buildE2EPlan,
    loadShardManifest,
    materializeShardEnvironments,
    validateManifestCoverage,
    validateShardManifest,
} from "./e2e-shard-plan.mjs";

const tsTestsDir = join(dirname(fileURLToPath(import.meta.url)), "..");
const manifest = loadShardManifest(join(tsTestsDir, "e2e-shards.json"));
const suiteOwnership = JSON.parse(readFileSync(join(tsTestsDir, "e2e-suite-ownership.json"), "utf8"));
const all = Object.fromEntries(
    ["evm", "staking", "coldkey_swap", "dev", "subnets", "shield"].map((name) => [name, true])
);
const registeredSelectors = Object.values(suiteOwnership.suites)
    .filter(({ owner }) => owner === "pull_request")
    .map(({ selector }) => selector)
    .sort();
const plannerSelectors = Object.keys(all).sort();
if (JSON.stringify(registeredSelectors) !== JSON.stringify(plannerSelectors)) {
    throw new Error(
        [
            "PR suite ownership and planner selectors do not match.",
            `Registered selectors: ${registeredSelectors.join(", ") || "none"}`,
            `Planner selectors: ${plannerSelectors.join(", ") || "none"}`,
            "Fix: update BOOLEAN_NAMES and buildE2EPlan in ts-tests/scripts/e2e-shard-plan.mjs, then update .github/scripts/classify-typescript-e2e-changes.sh for the same selector.",
            "Verify: node ts-tests/scripts/test-e2e-shard-plan.mjs && .github/scripts/test-classify-typescript-e2e-changes.sh",
        ].join("\n")
    );
}
const plan = buildE2EPlan(manifest, all);
assert.equal(plan.state_count, 13);
assert.equal(plan.shield_count, 1);
assert.deepEqual(
    plan.state_matrix.include.filter(({ test }) => test === "zombienet_coldkey_swap" || test === "zombienet_subnets"),
    [
        { test: "zombienet_coldkey_swap", binary: "fast" },
        { test: "zombienet_subnets", binary: "fast" },
    ]
);
assert.deepEqual(
    plan.build_matrix.include.map(({ variant }) => variant),
    ["release", "fast"]
);

for (const [suite, registration] of Object.entries(suiteOwnership.suites)) {
    if (registration.owner !== "pull_request") continue;
    const selected = Object.fromEntries(Object.keys(all).map((name) => [name, name === registration.selector]));
    const suitePlan = buildE2EPlan(manifest, selected);
    if (suitePlan.build_count !== 1 || suitePlan.state_count + suitePlan.shield_count === 0) {
        throw new Error(
            [
                `PR-owned suite "${suite}" with selector "${registration.selector}" is not fully routed.`,
                `Planner result: builds=${suitePlan.build_count}, state jobs=${suitePlan.state_count}, Shield jobs=${suitePlan.shield_count}.`,
                "Fix: add the selector's binary and execution lane to buildE2EPlan in ts-tests/scripts/e2e-shard-plan.mjs.",
                "Verify: node ts-tests/scripts/test-e2e-shard-plan.mjs",
            ].join("\n")
        );
    }
}

const evmOnly = buildE2EPlan(manifest, {
    ...all,
    staking: false,
    coldkey_swap: false,
    dev: false,
    subnets: false,
    shield: false,
});
assert.equal(evmOnly.state_count, 4);
assert.equal(evmOnly.build_count, 1);
assert.equal(evmOnly.build_matrix.include[0].variant, "fast");

const devOnly = buildE2EPlan(manifest, {
    ...all,
    evm: false,
    staking: false,
    coldkey_swap: false,
    subnets: false,
    shield: false,
});
assert.deepEqual(devOnly.state_matrix.include, [
    { test: "dev_a", binary: "release" },
    { test: "dev_b", binary: "release" },
]);
assert.equal(devOnly.build_count, 1);
assert.equal(devOnly.build_matrix.include[0].variant, "release");

const future = structuredClone(manifest);
future.suites.evm.shards.push({
    name: `zombienet_evm_${String.fromCharCode(97 + future.suites.evm.shards.length)}`,
    files: ["suites/zombienet_evm/future.test.ts"],
});
const futurePlan = buildE2EPlan(validateShardManifest(future), all);
assert.equal(
    futurePlan.state_count,
    plan.state_count + 1,
    "a proposed shard must enter the matrix without changing trusted code"
);

// An unrebased PR based on an older manifest lacks suites.dev; the planner must
// still accept it and fall back to unsharded dev, while coverage validation
// continues to require suites.dev and unknown suite keys stay rejected.
const legacyManifest = structuredClone(manifest);
delete legacyManifest.suites.dev;
const legacyPlan = buildE2EPlan(validateShardManifest(legacyManifest), all);
assert.deepEqual(
    legacyPlan.state_matrix.include.filter(({ binary }) => binary === "release"),
    [{ test: "dev", binary: "release" }]
);
assert.equal(legacyPlan.state_count, plan.state_count - manifest.suites.dev.shards.length + 1);
assert.throws(
    () => validateManifestCoverage(legacyManifest, tsTestsDir),
    /dev is missing from ts-tests\/e2e-shards\.json/
);

const unknownSuite = structuredClone(manifest);
unknownSuite.suites.other = { shards: [] };
assert.throws(() => validateShardManifest(unknownSuite), /shard manifest suites must include/);

const unsafe = structuredClone(manifest);
unsafe.suites.evm.shards[0].files = ["suites/zombienet_evm/../zombienet_shield/00.00-basic.test.ts"];
assert.throws(() => validateShardManifest(unsafe), /unsafe or duplicate test file/);

const coverageRoot = mkdtempSync(join(tmpdir(), "e2e-shard-coverage-"));
try {
    for (const file of Object.values(manifest.suites).flatMap(({ shards }) => shards.flatMap(({ files }) => files))) {
        const path = join(coverageRoot, file);
        mkdirSync(dirname(path), { recursive: true });
        writeFileSync(path, "");
    }
    validateManifestCoverage(manifest, coverageRoot);
    const nested = join(coverageRoot, "suites/zombienet_evm/nested/future.test.ts");
    mkdirSync(dirname(nested), { recursive: true });
    writeFileSync(nested, "");
    assert.throws(
        () => validateManifestCoverage(manifest, coverageRoot),
        /Unassigned test files: suites\/zombienet_evm\/nested\/future\.test\.ts[\s\S]*Fix: edit ts-tests\/e2e-shards\.json/,
        "nested test files must not bypass shard coverage"
    );
    rmSync(nested);
    const nestedDev = join(coverageRoot, "suites/dev/subtensor/limit-orders/test-future.ts");
    mkdirSync(dirname(nestedDev), { recursive: true });
    writeFileSync(nestedDev, "");
    assert.throws(
        () => validateManifestCoverage(manifest, coverageRoot),
        /Unassigned test files: suites\/dev\/subtensor\/limit-orders\/test-future\.ts[\s\S]*Fix: edit ts-tests\/e2e-shards\.json/,
        "nested dev test files must not bypass shard coverage"
    );
} finally {
    rmSync(coverageRoot, { recursive: true, force: true });
}

const baseConfig = {
    environments: [
        { name: "dev", multiThreads: 6, runScripts: ["generate-types.sh", "build-dev-spec.sh"] },
        { name: "zombienet_evm", vitestArgs: { bail: 1 } },
        { name: "zombienet_staking", vitestArgs: { bail: 1 } },
        { name: "zombienet_shield", vitestArgs: { bail: 1 }, envVars: ["SHIELD_RUNTIME=release"] },
    ],
};
const materialized = materializeShardEnvironments(baseConfig, manifest);
assert.equal(materialized.environments.length, 16);
assert.deepEqual(materialized.environments.find(({ name }) => name === "zombienet_evm_a").include, [
    "suites/zombienet_evm/01-contract-deploy-call.test.ts",
]);
assert.equal(materialized.environments.find(({ name }) => name === "dev_a").multiThreads, 6);
assert.equal(materialized.environments.find(({ name }) => name === "dev_b").multiThreads, 6);
const legacyMaterialized = materializeShardEnvironments(baseConfig, legacyManifest);
assert.equal(
    legacyMaterialized.environments.length,
    materialized.environments.length - manifest.suites.dev.shards.length
);
assert.equal(legacyMaterialized.environments.find(({ name }) => name === "dev_a"), undefined);
assert.equal(materialized.environments.find(({ name }) => name === "zombienet_shield_a").vitestArgs.maxConcurrency, 6);

// Pull requests may run the shards with 2 s blocks. The default, which pushes
// use, and the canonical environment of the audits stay on the 12 s runtime.
const shieldRuntimes = (config) =>
    config.environments.filter(({ name }) => name.startsWith("zombienet_shield")).map(({ envVars }) => envVars);
assert.deepEqual(shieldRuntimes(materialized), [["SHIELD_RUNTIME=release"], ["SHIELD_RUNTIME=release"]]);
assert.deepEqual(shieldRuntimes(materializeShardEnvironments(baseConfig, manifest, "release-2s")), [
    ["SHIELD_RUNTIME=release"],
    ["SHIELD_RUNTIME=release-2s"],
]);
assert.throws(() => materializeShardEnvironments(baseConfig, manifest, "fast"), /Unknown Shield runtime/);

console.log("TypeScript E2E shard plan tests passed");
