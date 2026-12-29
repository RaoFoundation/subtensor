// Checks that the swap page calls the rails' contracts as they are compiled: every function
// and event in the page's ABI (`swap/rails/abi.ts`) must exist in the contract, with the
// same selector. A call to a function that a contract lacks reverts without data, which
// the page can only show as "missing revert data".
//
//   forge build                                   # in contracts/evm
//   node scripts/check-rails-abi.mjs ../../../contracts/evm/out
import fs from 'node:fs';
import path from 'node:path';
import {Interface} from 'ethers';

const out = process.argv[2];
if (!out) throw new Error('usage: node scripts/check-rails-abi.mjs <forge out directory>');
const page = fs.readFileSync(
  new URL('../src/app/(pages-without-footer)/swap/rails/abi.ts', import.meta.url),
  'utf8',
);
const DESTINATION = 'tuple(uint8 kind, uint16 netuid, bytes32 recipient, address beneficiary)';

/** The fragments of `export const NAME = [...]` in the page's ABI. */
function fragments(name) {
  const body = page.match(new RegExp(`export const ${name} = \\[([\\s\\S]*?)\\];`));
  if (!body) throw new Error(`abi.ts has no ${name}`);
  return [...body[1].matchAll(/[`']((?:function|event)[^`']*)[`']/g)].map((m) =>
    m[1].replace('${DESTINATION}', DESTINATION),
  );
}

function compiled(contract) {
  const file = path.join(out, `${contract}.sol`, `${contract}.json`);
  return new Interface(JSON.parse(fs.readFileSync(file, 'utf8')).abi);
}

const checks = [
  ['PORTAL_ABI', 'Portal'],
  ['VAULT_ABI', 'Vault'],
  ['INDEX_TOKEN_ABI', 'AlphaToken'],
  ['TOKEN_ABI', 'CanonicalTao'],
  ['ERC20_ABI', 'MockStable'],
  ['FAUCET_ABI', 'MockStable'],
  ['DRIP_ABI', 'UsdsFaucet'],
];
let failures = 0;
for (const [name, contract] of checks) {
  const real = compiled(contract);
  for (const text of fragments(name)) {
    const fragment = new Interface([text]).fragments[0];
    const signature = fragment.format('sighash');
    const found =
      fragment.type === 'event' ? real.getEvent(signature) : real.getFunction(signature);
    if (!found) {
      failures++;
      console.error(`${name}: ${contract} has no ${fragment.type} ${signature}`);
    }
  }
}
if (failures > 0) process.exit(1);
console.log('The page calls the contracts as they are compiled.');
