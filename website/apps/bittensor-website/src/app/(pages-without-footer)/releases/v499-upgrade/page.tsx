import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';
import layout from './page.module.css';

export const metadata: Metadata = {
  title: 'The V499 Upgrade — Hotkey Disassociation, Runtime Hardening, and Gamma Service Keys',
  description:
    'V499 adds SubtensorModule::disassociate_hotkey, fixes double-weighted multi-mechanism Yuma ' +
    'Emission aggregation, cuts Gamma emission whitelist weight, hardens PQ/hashed verification, ' +
    'delegate policy, limit-order keep-alive, and EVM RPC state overrides, and ships Python SDK ' +
    '11.3.9 / bittensor-core 0.1.16 with Gamma service API keys, PQ verify_message rejection, ' +
    'Ed25519 zeroization, and secret-free key errors.',
  alternates: {canonical: '/releases/v499-upgrade'},
};

const DocLink = ({href, children}: {href: string; children: React.ReactNode}) => (
  <Link href={href} className={styles.inline_link}>
    {children}
  </Link>
);

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={`${styles.page_container} ${layout.page}`}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V499 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Hotkey disassociation · Runtime &amp; node hardening · Gamma service API keys · Runtime
            spec 499 · Python SDK 11.3.9
          </p>
        </section>

        <section className={styles.section} id='overview'>
          <h2 className={styles.subtitle}>Overview</h2>
          <p>
            V499 raises the runtime <code>spec_version</code> from <strong>498</strong> to{' '}
            <strong>499</strong> with <code>transaction_version</code> staying at <strong>2</strong>{' '}
            and no storage migrations. It introduces{' '}
            <DocLink href='/docs/tx/disassociate-hotkey'>
              <code>SubtensorModule::disassociate_hotkey</code>
            </DocLink>{' '}
            to release unused hotkeys back to an unowned state, corrects multi-mechanism Yuma{' '}
            <code>Emission</code> aggregation so stored emissions match actual payouts, trims Gamma
            emission whitelist removal cost, and lands a broad runtime and node security pass across
            post-quantum/hashed admission, mechanism weight delegation, limit orders, and Frontier
            EVM RPC state overrides.
          </p>
          <p>
            Paired with the runtime upgrade, <strong>Python SDK 11.3.9</strong> (requiring{' '}
            <code>bittensor-core&gt;=0.1.16</code>) ships the <code>DisassociateHotkey</code>{' '}
            intent, Gamma service API key management (<code>btcli service key</code> and{' '}
            <code>service.key_operations</code>), explicit rejection of unsupported post-quantum
            message verification, Ed25519 key zeroization on drop, and secret-free key derivation
            errors.
          </p>
          <div className={layout.table_scroller}>
            <table className={styles.metrics_table}>
              <thead>
                <tr>
                  <th>Area</th>
                  <th>Before V499</th>
                  <th>After V499</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <td>Hotkey ownership release</td>
                  <td>
                    Once associated via <code>try_associate_hotkey</code>, a hotkey could never be
                    released
                  </td>
                  <td>
                    <code>disassociate_hotkey</code> (call index 178) releases unused hotkeys,
                    invalidates stale incoming pending child delegations, and rejects active use
                    with <code>HotkeyStillInUse</code>
                  </td>
                </tr>
                <tr>
                  <td>
                    Multi-mechanism Yuma <code>Emission</code>
                  </td>
                  <td>
                    Subnet-level stored <code>Emission</code> multiplied by each mechanism&apos;s
                    budget share twice
                  </td>
                  <td>
                    Sums per-mechanism emission directly (matching Null consensus); payouts are
                    unchanged while reported <code>Emission</code> and UID ranking match paid
                    amounts
                  </td>
                </tr>
                <tr>
                  <td>Gamma emission whitelist weight</td>
                  <td>
                    Adding charged worst-case removal weight; removing re-allocated every split
                    share (22r / 21w per subnet)
                  </td>
                  <td>
                    Add pays single-write weight; remove moves pending Gamma share to miners (5r /
                    5w per subnet)
                  </td>
                </tr>
                <tr>
                  <td>PQ/hashed admission &amp; delegates</td>
                  <td>
                    Unfunded/stale PQ submissions could reach Wasm verification; delegate checks
                    missed queued moves and dissolving subnets
                  </td>
                  <td>
                    Pre-admission filters invalid/unbacked <code>Pays::No</code> spam early;{' '}
                    <code>set_mech_weight_delegate</code> enforces direct-hotkey /{' '}
                    <code>ProxyType::Any</code> and <code>HotkeyOwnerPolicyViolation</code> across
                    grants, use, and queued hotkey-swap moves
                  </td>
                </tr>
                <tr>
                  <td>Limit-order maker debits</td>
                  <td>
                    Maker debits could drain below existential deposit and reap accounts / wipe{' '}
                    <code>ApprovedOrders</code>
                  </td>
                  <td>
                    Keep-alive (<code>Preservation::Preserve</code>) debits keep the 500 rao ED
                    intact; 100% linked buy-backs trim the &le; ED shortfall only when spendable
                    balance covers the full amount
                  </td>
                </tr>
                <tr>
                  <td>Frontier EVM RPC overrides</td>
                  <td>
                    No Subtensor account storage override for <code>eth_call</code> /{' '}
                    <code>eth_estimateGas</code>
                  </td>
                  <td>
                    <code>SubtensorAccountStorageOverride</code> maps <code>AccountId32</code>,{' '}
                    <code>HashedAccounts::EvmAliases</code>, rao scaling, and backing-account nonces
                  </td>
                </tr>
                <tr>
                  <td>
                    Python SDK 11.3.9 &amp; <code>bittensor-core</code> 0.1.16
                  </td>
                  <td>
                    No service API key CLI/SDK, silent <code>False</code> for PQ{' '}
                    <code>verify_message</code>, raw Ed25519 key buffers
                  </td>
                  <td>
                    Adds <code>btcli service key</code> &amp; <code>DisassociateHotkey</code>,
                    raises <code>ValueError</code> / exit 1 for PQ verify, zeroizes Ed25519 keys,
                    and strips secrets from key/CLI errors
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>

        <section className={styles.section} id='disassociate-hotkey'>
          <h2 className={styles.subtitle}>
            Release unused hotkeys (<code>disassociate_hotkey</code>)
          </h2>
          <p>
            A coldkey can now release a hotkey it owns using{' '}
            <DocLink href='/docs/tx/disassociate-hotkey'>
              <code>SubtensorModule::disassociate_hotkey(hotkey)</code>
            </DocLink>{' '}
            (call index <strong>178</strong>), the reverse of <code>try_associate_hotkey</code>.
            After disassociation, any coldkey can associate that hotkey.
          </p>
          <ul className={`${styles.list} ${layout.bullets}`}>
            <li>
              <strong>Strict unused-hotkey checks:</strong> fails with <code>HotkeyStillInUse</code>{' '}
              while anything still refers to the hotkey — stake, a subnet registration, children or
              parents, childkey take, pending child updates, a root fund or claim, an auto-stake
              route, swap lineage, voting power, a subnet lease payout, a Gamma deposit, a published
              service, collateral, or a lock (including on dissolving subnets).
            </li>
            <li>
              <strong>Pending child delegation protection:</strong> emits{' '}
              <code>HotkeyDisassociated</code> and records <code>HotkeyDisassociatedAt</code> so any
              incoming <code>PendingChildKeys</code> entry scheduled before the release is dropped
              at activation and cannot survive a subsequent child <code>swap_hotkey</code>, while
              parent hotkey swaps carry the <code>SetChildren</code> schedule block forward so valid
              post-release delegations still activate cleanly.
            </li>
            <li>
              <strong>Proxy permissions:</strong> because releasing a hotkey changes who can control
              it, <code>disassociate_hotkey</code> is grouped under <code>OwnerKeyCalls</code> and
              restricted to the direct coldkey or an unrestricted <code>ProxyType::Any</code> proxy.
              See the <DocLink href='/docs/guides/proxies'>proxies guide</DocLink>.
            </li>
          </ul>
          <Code
            language='bash'
            code={`# Preview fee and policy checks, then release an unused hotkey
btcli tx disassociate-hotkey --dry-run
btcli tx disassociate-hotkey -w my_coldkey`}
          />
          <Code
            language='python'
            code={`import bittensor as bt
from bittensor.wallet import Wallet

wallet = Wallet(name="my_coldkey", hotkey="my_hotkey")
sub = bt.Subtensor()
result = sub.execute(bt.DisassociateHotkey(), wallet)
if not result.success:
    print(result.error.code, result.error.remediation)`}
          />
        </section>

        <section className={styles.section} id='yuma-emission'>
          <h2 className={styles.subtitle}>Multi-mechanism Yuma emission reporting</h2>
          <p>
            On multi-mechanism Yuma subnets, subnet-level stored <code>Emission</code> now sums
            per-mechanism emission directly instead of weighting by each mechanism&apos;s budget
            share a second time, matching the Null consensus path. Each mechanism&apos;s epoch
            already scales a UID&apos;s emission by its share of the subnet budget, so the extra
            weighting previously under-reported stored <code>Emission</code> — for example, a 75/25
            split stored 62.5% of paid emissions and ranked miners on the smaller mechanism too low.
          </p>
          <p>
            <strong>Consumer impact:</strong> actual miner and validator payouts are unchanged. From
            each subnet&apos;s next epoch after V499 activates, wallets, indexers, and SDK consumers
            may see higher reported <code>Emission</code> values on multi-mechanism Yuma subnets,
            and registration replacement and UID trimming rank UIDs in line with paid emissions
            again. See the <DocLink href='/docs/guides/mechanisms'>mechanisms guide</DocLink>.
          </p>
        </section>

        <section className={styles.section} id='gamma-whitelist'>
          <h2 className={styles.subtitle}>Gamma emission whitelist optimization</h2>
          <p>
            Adding a subnet to the Gamma emission whitelist no longer charges worst-case removal
            weight for a single storage write; only removal carries removal weight. Removing a
            whitelisted target now routes its pending Gamma emission share to miners instead of
            re-allocating every share in each split, cutting worst-case removal cost from{' '}
            <strong>22 reads and 21 writes</strong> per subnet to{' '}
            <strong>5 reads and 5 writes</strong>. See the{' '}
            <DocLink href='/docs/guides/gamma'>Gamma guide</DocLink>.
          </p>
        </section>

        <section className={styles.section} id='hardening'>
          <h2 className={styles.subtitle}>Runtime and node security hardening</h2>
          <ul className={`${styles.list} ${layout.bullets}`}>
            <li>
              <strong>PQ/hashed verification hardening:</strong> PQ and V1 hashed checks enforce
              class-independent block-length and authorization-weight ceilings before hashing or
              signature verification without evaluating <code>get_dispatch_info()</code>{' '}
              pre-authentication, eliminate redundant stateless validation passes, and stream
              signing-hash encoding. See the{' '}
              <DocLink href='/docs/guides/protected-accounts'>protected accounts guide</DocLink>.
            </li>
            <li>
              <strong>Mechanism weight delegation policy:</strong>{' '}
              <code>set_mech_weight_delegate</code> is restricted to direct hotkeys or unrestricted{' '}
              <code>ProxyType::Any</code> proxies and enforces{' '}
              <code>HotkeyOwnerPolicyViolation</code> on delegate grant, use, and queued hotkey-swap
              moves, so any preexisting classical <code>MechWeightDelegate</code> becomes
              immediately inert once a hotkey registers as PQ/V1.
            </li>
            <li>
              <strong>Limit-order keep-alive and linked buy protection:</strong>{' '}
              <code>LimitOrders</code> maker TAO debits and direct buys use{' '}
              <code>Preservation::Preserve</code> keep-alive semantics so order execution cannot
              reap maker accounts or wipe <code>ApprovedOrders</code>. Fixed buy orders must leave
              the 500 rao existential deposit in free TAO; 100% linked buy-backs automatically trim
              the &le; ED keep-alive shortfall only when the maker&apos;s spendable balance covers
              the full resolved amount, ensuring genuinely underfunded linked buys revert instead of
              partially filling for dust.
            </li>
            <li>
              <strong>Frontier EVM RPC state overrides:</strong> the node implements{' '}
              <code>SubtensorAccountStorageOverride</code> for <code>eth_call</code> and{' '}
              <code>eth_estimateGas</code> <code>state_overrides</code>, mapping 32-byte{' '}
              <code>AccountId32</code> keys, protected <code>HashedAccounts::EvmAliases</code>, rao
              balance scaling (offset by existential deposit and freeze floor so EVM sees the exact
              requested balance), and <code>NoncePreservingAccountProvider</code> backing-account
              nonces.
            </li>
          </ul>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.9 and <code>bittensor-core</code> 0.1.16
          </h2>
          <p>
            Paired with V499, <code>bittensor</code> bumps to <strong>11.3.9</strong> (requiring{' '}
            <code>bittensor-core&gt;=0.1.16</code>) and <code>bittensor-core</code> bumps to{' '}
            <strong>0.1.16</strong>:
          </p>
          <ul className={`${styles.list} ${layout.bullets}`}>
            <li>
              <strong>Gamma service API key management:</strong> extends the Gamma subnet service
              document with an optional <code>keys</code> block naming OpenAPI{' '}
              <code>operationId</code>s for <code>create</code> (and optional <code>list</code> and{' '}
              <code>revoke</code>), exposed via <code>btcli service key</code> and{' '}
              <code>service.key_operations</code> in <code>bittensor.services</code>. Key resolution
              fails closed if OpenAPI spec discovery is incomplete, and the Typer CLI disables local
              variable dumps in tracebacks (<code>pretty_exceptions_show_locals=False</code>) so
              secrets and issued API keys are never printed on unexpected errors. See the{' '}
              <DocLink href='/docs/guides/services'>services guide</DocLink>.
            </li>
            <li>
              <strong>Hotkey disassociation intent:</strong> adds <code>DisassociateHotkey</code> (
              <code>disassociate_hotkey</code>), regenerated call/storage/error bindings, and{' '}
              <code>HotkeyStillInUse</code> error descriptions.
            </li>
            <li>
              <strong>Explicit rejection of post-quantum message verification:</strong>{' '}
              <code>wallets.verify_message</code> and <code>btcli wallet verify</code> now raise{' '}
              <code>ValueError</code> / exit with status <code>1</code> for ML-DSA and Falcon
              schemes instead of returning <code>False</code>, matching signing and{' '}
              <code>http_auth.verify</code>. Callers pinning a trusted classical{' '}
              <code>crypto_type</code> still receive <code>False</code> for mismatched untrusted PQ
              receiving addresses. See the{' '}
              <DocLink href='/docs/guides/wallet-crypto-types'>wallet crypto types guide</DocLink>.
            </li>
            <li>
              <strong>Ed25519 zeroization and secret-free errors:</strong>{' '}
              <code>bittensor-core</code> stores Ed25519 <code>Keypair</code> signing keys in{' '}
              <code>Zeroizing&lt;ed25519_zebra::SigningKey&gt;</code>, wipes transient keyfile and
              PKCS8 secret buffers on drop, derives mnemonic and secret-URI seeds without creating a
              temporary <code>sp_core::ed25519::Pair</code>, and strips secret input (phrases,
              passwords, and malformed <code>secretSeed</code> characters) from key derivation and
              keyfile error messages.
            </li>
          </ul>
          <Code
            language='json'
            code={`// Optional keys block in a subnet service's services.json
"keys": {
  "create": { "operationId": "createApiKey" },
  "list": { "operationId": "listApiKeys" },
  "revoke": { "operationId": "deleteApiKey" }
}`}
          />
          <Code
            language='bash'
            code={`# Install SDK 11.3.9 (pulls bittensor-core >= 0.1.16)
uv pip install "bittensor==11.3.9"
btcli --version

# Discover and use a Gamma service's API key operations
btcli service key --netuid 1
btcli service key create --netuid 1 -H HOTKEY`}
          />
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Scope, versions, and on-chain summary</h2>
          <p>
            V499 raises the runtime <code>spec_version</code> from <strong>498</strong> to{' '}
            <strong>499</strong> and keeps <code>transaction_version</code> at <strong>2</strong>,
            with no storage migrations or parameter changes. Once the upgrade activates, refresh
            runtime metadata and rebuild signing payloads prepared under earlier versions, and
            regenerate and review any pending root parameter proposals before approving. See the{' '}
            <DocLink href='/releases/v498-upgrade'>V498 release notes</DocLink> for the prior
            release.
          </p>
          <div className={layout.table_scroller}>
            <table className={styles.metrics_table}>
              <thead>
                <tr>
                  <th>Surface</th>
                  <th>Changes in V499</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <td>
                    Extrinsics (<code>SubtensorModule</code>)
                  </td>
                  <td>
                    <code>disassociate_hotkey(hotkey)</code> (call index 178)
                  </td>
                </tr>
                <tr>
                  <td>Storage</td>
                  <td>
                    <code>SubtensorModule.HotkeyDisassociatedAt(hotkey)</code>
                  </td>
                </tr>
                <tr>
                  <td>Events</td>
                  <td>
                    <code>HotkeyDisassociated &#123; coldkey, hotkey &#125;</code>
                  </td>
                </tr>
                <tr>
                  <td>Errors</td>
                  <td>
                    <code>HotkeyStillInUse</code>
                  </td>
                </tr>
                <tr>
                  <td>Proxy Filters</td>
                  <td>
                    <code>OwnerKeyCalls</code> adds <code>disassociate_hotkey</code>;{' '}
                    <code>set_mech_weight_delegate</code> restricted to direct hotkey or{' '}
                    <code>ProxyType::Any</code>
                  </td>
                </tr>
                <tr>
                  <td>Node RPC</td>
                  <td>
                    Frontier <code>SubtensorAccountStorageOverride</code> for <code>eth_call</code>{' '}
                    / <code>eth_estimateGas</code> <code>state_overrides</code>
                  </td>
                </tr>
                <tr>
                  <td>Python SDK</td>
                  <td>
                    <code>bittensor==11.3.9</code>, <code>bittensor-core==0.1.16</code>
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
