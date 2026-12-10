import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V500 Upgrade — Post-Quantum Key Migration, PQ Consensus, and Immediate Coldkey Swaps',
  description:
    'V500 raises runtime spec to 500 (transaction_version 3), adds pallet-pq-keys for in-place ' +
    'post-quantum migration and pluggable PQ consensus authorities, enables immediate coldkey ' +
    'swaps at call index 200, and pairs with Python SDK 11.3.10 / bittensor-core 0.1.17.',
  alternates: {canonical: '/releases/v500-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V500 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Post-Quantum Key Migration · PQ Consensus Authorities · Immediate Coldkey Swaps ·
            Runtime spec 500 · Python SDK 11.3.10
          </p>
        </section>

        <section className={styles.section} id='pq-migration'>
          <h2 className={styles.subtitle}>
            In-place post-quantum key migration for existing accounts
          </h2>
          <p>
            V500 adds <code>pallet-pq-keys</code> and extends <code>SubtensorSignature</code> so
            existing accounts can transition to post-quantum transaction authorization without
            changing their permanent SS58 or mapped EVM H160 addresses. Supported authorization paths
            cover ML-DSA-65 (fixed and commitment-reveal), SLH-DSA-SHAKE-128s, ML-DSA-44 (including
            Sudo PQ protection via <code>bind_sudo_pq_key</code>), and deterministic P-384 rolling
            commitments with atomic transition support (wire variants 3 through 8).
          </p>
          <p>
            Accounts can bind before an emergency freeze using classical ownership signatures
            (including human-readable EIP-191 <code>personal_sign</code> statements for H160
            commitments). Once Sudo enables the reversible <code>EcFrozen</code> freeze (requiring
            Sudo to hold a PQ binding such as ML-DSA-44, ML-DSA-65, or SLH-DSA-SHAKE-128s),
            existing Sr25519, ordinary Substrate Ed25519, Ledger BIP32-Ed25519, and EVM H160
            accounts can migrate in place on their permanent address to{' '}
            <code>pallet-hashed-accounts</code> V1 rotating Sr25519 or Ed25519 wallets using local
            RISC Zero succinct zero-knowledge proofs verified directly inside the Wasm runtime.
            The unsigned calls are <code>migrate_with_proof</code>,{' '}
            <code>migrate_with_seed_proof</code>, and <code>migrate_h160_with_proof</code>. They pay
            no fee, and the runtime accepts at most four per block, so retry in a later block if
            the cap is reached.
          </p>
          <p>
            Proof-backed migration to a post-quantum commitment (<code>migrate_with_commitment</code>
            , <code>migrate_with_seed_commitment</code>, and{' '}
            <code>migrate_h160_with_commitment</code>) works both before and after a freeze, except
            that P-384 destinations are refused while frozen. Signed{' '}
            <code>bind_with_commitment</code> and <code>bind_with_ec_signature</code> close when the
            freeze starts.
          </p>
        </section>

        <section className={styles.section} id='pq-consensus'>
          <h2 className={styles.subtitle}>
            Pluggable post-quantum consensus authorities and reversible freeze control
          </h2>
          <p>
            Consensus authorities support legacy 32-byte keys alongside post-quantum authority keys
            for <code>slh-dsa-shake-128s</code>, <code>ml-dsa-44</code>, <code>ml-dsa-65</code>, and{' '}
            <code>ml-dsa-87</code>, encoded with standard derived enum SCALE for{' '}
            <code>PqAuthorityId</code> and provisioned via <code>author_generatePqConsensusKeys</code>
            , an unsafe RPC method on the validator node.
          </p>
          <p>
            Post-quantum consensus ships dormant. It starts only when root registers the new
            authorities (<code>AdminUtils.register_pq_authority</code>) and schedules the roster
            change (<code>swap_authorities</code> with <code>schedule_grandpa_change</code>).
            Upgrade every validator that will keep authoring and voting before the first mixed
            handoff, because an older node can fail to follow the chain once a PQ authority
            appears. Authority-change digests follow the same rule as justifications: classical-only
            changes keep the raw 32-byte layout, and any PQ authority switches them to tagged
            encoding.
          </p>
          <p>
            On the first start of the new binary, a node checks recent block headers for a missed
            PQ GRANDPA handoff before it starts networking. Nodes that still hold the old state do
            this as before. Pruned and warp-synced nodes stop the check 100,000 blocks behind the
            finalized tip and log where it stopped, so a first start can take a little longer.
          </p>
          <p>
            Pause confidential submissions two Aura slots before a roster rotation. Each new
            authority must author and announce its ML-KEM key. Verify that every upcoming author
            advertises a current <code>MevShield.NextKey</code> before resuming shielded traffic.
          </p>
          <p>
            Root governance controls a reversible <code>EcFrozen</code> switch that suspends
            classical EC value movement. The chain enforces one precondition: Sudo must already hold
            a PQ binding. Validator, wallet, and governance readiness are operational checks for
            the people running the freeze. Root also has a root-only{' '}
            <code>PqKeys.governance_recover</code> call for binding a replacement ML-DSA-65 or
            SLH-DSA-SHAKE-128s key to lost-seed accounts, Safes / smart contract wallets, and{' '}
            <code>EvmAliases</code> / <code>HashedAccounts</code> owners without an owner proof.
          </p>
        </section>

        <section className={styles.section} id='ec-freeze'>
          <h2 className={styles.subtitle}>What a freeze changes</h2>
          <p>
            While <code>EcFrozen</code> is set, a classical signer can still submit calls that do
            not move, lock, burn, or spend TAO or alpha: weights, subnet and root hyperparameters,
            serving, child keys, takes, identity, deposit-free commitments, and proof-of-work
            registration. Transfers, staking, burns, proxies, coldkey swaps, and other value
            movement need a post-quantum or rotating-wallet signature. Utility batches and proxied
            calls are allowed only when every inner call is.
          </p>
          <p>
            Ethereum transactions follow the same rule. A classical transaction from an unbound
            H160 keeps working as long as it moves no funds. A transaction that carries native
            value or an EIP-7702 delegation is rejected with invalid-transaction code{' '}
            <strong>221</strong>, and code <strong>220</strong> means the H160 already has a PQ
            binding. During a freeze, contract execution started by a classical transaction cannot
            move TAO or alpha at any call depth, runtime calls made through precompiles pass the same
            allowlist, and granting a non-zero stake allowance is refused (revoking still works).
            Calls signed with a bound PQ key (<code>evm_call</code>) keep working.
          </p>
          <p>
            The signature-verification precompiles (<code>ecrecover</code>, BN128, BLS12-381, and
            ed25519/sr25519 verify) only compute, so they stay available to everyone and contracts
            that verify classical signatures keep running. Contract authors who treat a classical
            signature as authority should plan their own post-quantum policy.
          </p>
        </section>

        <section className={styles.section} id='coldkey-swap'>
          <h2 className={styles.subtitle}>Coldkey swaps and recovery</h2>
          <p>
            A new coldkey swap executes immediately at call index <strong>200</strong> (index{' '}
            <strong>71</strong> is reserved for compatibility with older stored calls).{' '}
            <code>announce_coldkey_swap</code> and <code>announce_coldkey_swap_v2</code> no longer
            accept new announcements. The five-day announcement delay and dispute window apply only
            to swaps announced before V500, which can still be executed, disputed, or cleared. A
            holder of the coldkey or its zero-delay Any proxy can move the account’s transferable
            assets and ownership in one call. Review the destination and the controller’s proxy
            grants before swapping.
          </p>
          <p>
            For an account that needs a review period, <code>btcli proxy protect</code> creates a
            pure proxy controlled by a delayed Any grant. Keep zero-delay Any grants out of that
            account’s proxy configuration.
          </p>
          <p>
            New swaps reserve an inclusion fee based on the maximum swap weight. If the swapping
            coldkey paid the fee, the unused part goes to the destination after a successful swap.
            The separate key swap charge is 0.1 TAO.
          </p>
          <p>
            Use <code>btcli wallet swap-check</code> to check an existing announcement or recovery
            lock. For a locked account, governance can fully reset the lock or authorize a direct{' '}
            <code>Sudo.sudo_as</code> swap from the affected coldkey. The source needs the key swap
            cost plus the existential deposit in free TAO. Fund it separately if needed, submit the
            swap as the direct inner call, and check <code>SudoAsDone</code> and{' '}
            <code>ColdkeySwapped</code> for success.
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Scope, versions, and client updates</h2>
          <p>
            V500 raises the runtime <code>spec_version</code> from <strong>499</strong> to{' '}
            <strong>500</strong> and raises <code>transaction_version</code> from <strong>2</strong>{' '}
            to <strong>3</strong>. Once activated, node operators, wallets, explorers, and indexers
            must refresh runtime metadata, rebuild signing payloads prepared under earlier versions,
            regenerate and review any pending root parameter proposals before approving, and update
            decoders for the expanded <code>SubtensorSignature</code> variants, standard enum SCALE{' '}
            <code>PqAuthorityId</code> format, and both GRANDPA justification encodings: within a
            single mixed set ID, justifications containing only classical Ed25519 precommits use
            legacy raw encoding (64-byte signatures and 32-byte IDs), whereas justifications
            containing any PQ precommit use tagged SCALE encoding. External light clients,
            finality-proof verifiers, and indexers must accept both formats.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v499-upgrade'>
              V499 release notes
            </Link>{' '}
            for prior runtime changes.
          </p>
        </section>

        <section className={styles.section} id='registration'>
          <h2 className={styles.subtitle}>Registration and crowdloans</h2>
          <p>
            A crowdloan can no longer store <code>register</code>, <code>burned_register</code>, or{' '}
            <code>register_limit</code> as its finalization call, directly or inside batch, proxy,
            multisig, or sudo wrappers. Creating one fails with{' '}
            <code>FinalizationCallNotAllowed</code>, and neuron registration is also refused while a
            crowdloan finalizes. Submit hotkey registration separately.
          </p>
          <p>
            The paired SDK sends burned registration as <code>register_limit</code> with a price
            ceiling. The default is the current cost plus 5%, and{' '}
            <code>btcli subnets register --max-burn</code> sets an explicit ceiling in TAO. If the
            price rises above it, the chain declines with <code>RegistrationPriceLimitExceeded</code>{' '}
            instead of charging more. Delayed announcements and multisig proposals created earlier
            can still hold an uncapped <code>burned_register</code> or <code>register</code> call.
            Cancel and recreate them with an explicit ceiling.
          </p>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.10 and <code>bittensor-core</code> 0.1.17
          </h2>
          <p>
            The SDK adds post-quantum wallet tooling: <code>btcli wallet migrate</code>,{' '}
            <code>btcli wallet bind-sudo-pq</code>, <code>btcli wallet recover-pq</code>,{' '}
            <code>btcli wallet pq-status</code>, and the <code>btcli evm bind</code>,{' '}
            <code>migrate</code>, and <code>pq-status</code> commands. These check the on-chain
            binding before they sign. Submission failures whose outcome is unknown now say so,
            because the transaction may still land. Check the account or an explorer before
            resubmitting.
          </p>
          <p>
            Raw call previews may show text beginning with <code>0x</code> as hex so multisig
            co-signers can reproduce the original call bytes. Identity views decode text for
            display.
          </p>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.10</code> (requiring{' '}
            <code>bittensor-core&gt;=0.1.17</code>) and <code>bittensor-core</code> to{' '}
            <code>0.1.17</code> for the paired V500 release train.
          </p>
          <p>
            Publish and install the paired SDK after V500 is active on the target network. Use the
            previous SDK for coldkey announcements before activation. On V500, use the paired SDK
            for new swaps and for <code>btcli proxy protect</code>.
          </p>
          <Code
            language='bash'
            code={`# Install SDK 11.3.10 (pulls bittensor-core >= 0.1.17)
uv pip install "bittensor==11.3.10"
btcli --version`}
          />
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
