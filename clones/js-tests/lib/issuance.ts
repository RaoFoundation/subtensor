import assert from "node:assert/strict";

import type { ApiPromise } from "@polkadot/api";

export async function assertIssuanceMatch(api: ApiPromise, label: string, blockHash?: string) {
  // A moving head can advance between storage RPCs, even in Promise.all.
  // Never "repair" a mismatch by writing an issuance value from an older block.
  // After migrate_tao_removal_accounting:
  // TotalIssuance == Balances + TotalTaoBurned + IssuanceAccountingGap.
  const hash = blockHash ?? (await api.rpc.chain.getFinalizedHead()).toHex();
  const [balancesIssuance, subtensorIssuance, burnedIssuance, gapRaw] = await Promise.all([
    api.query.balances.totalIssuance.at(hash),
    api.query.subtensorModule.totalIssuance.at(hash),
    api.query.subtensorModule.totalTaoBurned.at(hash),
    api.query.subtensorModule.issuanceAccountingGap.at(hash),
  ]);
  const balances = BigInt(balancesIssuance.toString());
  const subtensor = BigInt(subtensorIssuance.toString());
  const burned = BigInt(burnedIssuance.toString());
  const gap = BigInt(gapRaw.toString());
  const expected = balances + burned + gap;
  assert.equal(
    subtensor,
    expected,
    `${label} at ${hash}: SubtensorModule.TotalIssuance ${subtensor} does not match Balances ${balances} + TotalTaoBurned ${burned} + IssuanceAccountingGap ${gap} (= ${expected})`,
  );
  console.log(`${label}: issuance match at ${hash}`, {
    balances: balances.toString(),
    burned: burned.toString(),
    gap: gap.toString(),
  });
}
