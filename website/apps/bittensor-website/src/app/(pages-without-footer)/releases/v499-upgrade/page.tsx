import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V499 Upgrade: Hotkey Disassociation, Runtime Hardening, and Gamma Service Keys',
  description:
    'V499 adds SubtensorModule::disassociate_hotkey, fixes double-weighted multi-mechanism Yuma ' +
    'Emission aggregation, cuts Gamma emission whitelist weight, hardens PQ/hashed pre-admission, ' +
    'delegate policy, limit-order keep-alive, and EVM RPC state overrides, and ships Python SDK ' +
    '11.3.9 / bittensor-core 0.1.16 with Gamma service API keys, PQ verify_message rejection, ' +
    'Ed25519 zeroization, and secret-free key errors.',
  alternates: {canonical: '/releases/v499-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V499 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Hotkey disassociation · Runtime &amp; node hardening · Gamma service API keys · Runtime
            spec 499 · Python SDK 11.3.9
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime and node changes</h2>
          <p>
            V499 raises the runtime spec version from <strong>498</strong> to <strong>499</strong>.
            The transaction version stays at <strong>2</strong>. V499 adds one new runtime call (
            <code>SubtensorModule::disassociate_hotkey</code>, call index <strong>178</strong>), one
            new error (<code>HotkeyStillInUse</code>), and one new event (
            <code>HotkeyDisassociated</code>), with no storage migrations or parameter changes.
          </p>
          <p>
            <strong>
              Release unused hotkeys (<code>disassociate_hotkey</code>):
            </strong>{' '}
            A coldkey can now release a hotkey it owns using{' '}
            <code>SubtensorModule::disassociate_hotkey(hotkey)</code> (the reverse of{' '}
            <code>try_associate_hotkey</code>), allowing any coldkey to associate it afterward. The
            call emits <code>HotkeyDisassociated</code> on success, records{' '}
            <code>HotkeyDisassociatedAt</code> to invalidate any incoming pending child delegation
            scheduled before the release, and fails with <code>HotkeyStillInUse</code> while
            anything still refers to the hotkey (stake, a registration, children, take, a root fund
            or claim, an auto-stake route, swap lineage, voting power, a lease payout, a gamma
            deposit, a service, collateral, or a lock). Because disassociation changes who can
            control a hotkey, it is grouped under <code>OwnerKeyCalls</code> and restricted to the
            direct coldkey or an unrestricted <code>ProxyType::Any</code> proxy.
          </p>
          <p>
            <strong>Multi-mechanism Yuma emission reporting:</strong> On multi-mechanism Yuma
            subnets, subnet-level stored <code>Emission</code> now sums per-mechanism emission
            directly instead of weighting by each mechanism&apos;s budget share a second time,
            matching the Null consensus path. Each mechanism&apos;s epoch already scales a
            UID&apos;s emission by its share of the subnet budget, so the extra weighting previously
            under-reported stored <code>Emission</code> (for example, a 75/25 split stored 62.5% of
            paid emissions and ranked miners on the smaller mechanism too low). Server and validator
            payouts are unchanged; from each subnet&apos;s next epoch after activation, wallets,
            indexers, and SDK consumers may observe higher reported <code>Emission</code> values on
            multi-mechanism subnets, and registration replacement and UID trimming rank UIDs in line
            with paid emissions again.
          </p>
          <p>
            <strong>Gamma emission whitelist optimization:</strong> Adding a subnet to the Gamma
            emission whitelist no longer charges the worst-case removal weight for a single write;
            only removal adds the removal weight. Removing a whitelisted target moves its pending
            Gamma emission share to miners instead of re-allocating every share in each split,
            cutting worst-case removal cost from 22 reads and 21 writes per subnet to 5 reads and 5
            writes.
          </p>
          <p>
            <strong>PQ/hashed admission, delegate policy, and limit-order hardening:</strong>{' '}
            Pre-admission checks filter unfunded, stale, oversized, or unbacked fee-free (
            <code>Pays::No</code>) submissions before expensive pure-Wasm PQ/hashed verification,
            eliminating redundant validation passes and bounding signing-hash encoding.{' '}
            <code>set_mech_weight_delegate</code> is restricted to direct hotkeys or unrestricted{' '}
            <code>ProxyType::Any</code> proxies, enforces <code>HotkeyOwnerPolicyViolation</code> on
            delegate grant, use, and queued hotkey-swap moves, and rejects incompatible{' '}
            <code>MechWeightDelegate</code> entries (including on dissolving subnets and queued
            moves) during PQ/V1 registration. <code>LimitOrders</code> maker TAO debits and direct
            buys now use <code>Preservation::Preserve</code> keep-alive semantics so order execution
            cannot reap maker accounts or wipe <code>ApprovedOrders</code>; fixed buy orders must
            leave the 500 rao existential deposit in free TAO, while 100% linked buy-backs cap
            automatically to the maker&apos;s keep-alive balance.
          </p>
          <p>
            <strong>Frontier EVM RPC state overrides:</strong> The node implements{' '}
            <code>SubtensorAccountStorageOverride</code> for <code>eth_call</code> and{' '}
            <code>eth_estimateGas</code> <code>state_overrides</code>, mapping 32-byte{' '}
            <code>AccountId32</code> keys, protected <code>HashedAccounts::EvmAliases</code>, rao
            balance scaling (offset by existential deposit and freeze floor so EVM sees the exact
            requested balance), and <code>NoncePreservingAccountProvider</code> backing-account
            nonces.
          </p>
          <p>
            Once the upgrade activates, refresh runtime metadata and rebuild signing payloads
            prepared under earlier versions. Regenerate and review any pending root parameter
            proposals before approving.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v498-upgrade'>
              V498 release notes
            </Link>{' '}
            for the prior release.
          </p>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>Python SDK 11.3.9 and bittensor-core 0.1.16</h2>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.9</code> (requiring{' '}
            <code>bittensor-core&gt;=0.1.16</code>) and <code>bittensor-core</code> to{' '}
            <code>0.1.16</code> for the paired V499 release train:
          </p>
          <p>
            <strong>Hotkey disassociation intent:</strong> Adds the <code>DisassociateHotkey</code>{' '}
            SDK intent (<code>disassociate_hotkey</code>), updated generated call and error
            bindings, and the <code>HotkeyStillInUse</code> error description.
          </p>
          <p>
            <strong>Gamma service API key management:</strong> Extends the Gamma subnet service spec
            with an optional <code>keys</code> field in <code>services.json</code> naming OpenAPI{' '}
            <code>operationId</code>s for <code>create</code> (and optional <code>list</code> and{' '}
            <code>revoke</code>). Exposes <code>btcli service key</code> (<code>create</code>,{' '}
            <code>list</code>, <code>revoke</code>) and <code>service.key_operations</code> in{' '}
            <code>bittensor.services</code> (failing closed when OpenAPI spec discovery is
            incomplete), and disables local-variable dumps in CLI tracebacks (
            <code>pretty_exceptions_show_locals=False</code>) so secrets and issued API keys are not
            printed on unexpected errors.
          </p>
          <p>
            <strong>Explicit rejection of post-quantum message verification:</strong>{' '}
            <code>wallets.verify_message</code> and <code>btcli wallet verify</code> now reject
            post-quantum schemes (ML-DSA and Falcon) by raising <code>ValueError</code> / exiting
            with status <code>1</code> instead of returning <code>False</code>, matching signing and{' '}
            <code>http_auth.verify</code>. Callers that pin a trusted classical{' '}
            <code>crypto_type</code> still receive <code>False</code> when given a mismatched
            untrusted PQ receiving address.
          </p>
          <p>
            <strong>Zeroize Ed25519 signing keys on drop:</strong> Ed25519 <code>Keypair</code>{' '}
            instances in <code>bittensor-core</code> now store their signing key in{' '}
            <code>Zeroizing&lt;ed25519_zebra::SigningKey&gt;</code> (matching hashed-account keys),
            so dropping a keypair erases its seed, expanded scalar, and nonce prefix. Mnemonic and
            secret-URI construction derive the seed directly with zeroizing buffers rather than
            creating a temporary <code>sp_core::ed25519::Pair</code>.
          </p>
          <p>
            <strong>Strip secret input from key derivation and keyfile errors:</strong> Key
            constructors taking secret input (secret URIs, mnemonics, seeds, private keys, encrypted
            JSON, and keyfile <code>secretSeed</code> hex) drop underlying dependency errors and
            return fixed messages under the same error categories so malformed phrases, passwords,
            or seed characters are never echoed in error strings.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
