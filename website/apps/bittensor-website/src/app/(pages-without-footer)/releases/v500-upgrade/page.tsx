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
            .
          </p>
          <p>
            Pause confidential submissions two Aura slots before a roster rotation. Each new
            authority must author and announce its ML-KEM key. Verify that every upcoming author
            advertises a current <code>MevShield.NextKey</code> before resuming shielded traffic.
          </p>
          <p>
            Root governance controls a reversible <code>EcFrozen</code> switch so classical EC
            value movement can be suspended only after validator, wallet, and governance readiness
            checks are satisfied, alongside a root-only <code>PqKeys.governance_recover</code> call
            for binding a replacement ML-DSA-65 or SLH-DSA-SHAKE-128s key to lost-seed accounts,
            Safes / smart contract wallets, and <code>EvmAliases</code> / <code>HashedAccounts</code>{' '}
            owners without an owner proof.
          </p>
        </section>

        <section className={styles.section} id='coldkey-swap'>
          <h2 className={styles.subtitle}>Coldkey swaps and recovery</h2>
          <p>
            A new coldkey swap executes immediately at call index <strong>200</strong> (index{' '}
            <strong>71</strong> is reserved for compatibility with older stored calls). The five-day
            announcement delay and dispute window apply only to swaps announced before V500. A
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
            cost plus the existential deposit in free TAO. Fund it separately if needed, submit
            the swap as the direct inner call, and check <code>SudoAsDone</code> and{' '}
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

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.10 and <code>bittensor-core</code> 0.1.17
          </h2>
          <p>
            Raw call previews may show text beginning with <code>0x</code> as hex so multisig
            co-signers can reproduce the original call bytes. Identity views decode text for display.
          </p>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.10</code> (requiring{' '}
            <code>bittensor-core&gt;=0.1.16</code>) and <code>bittensor-core</code> to{' '}
            <code>0.1.17</code> for the paired V500 release train.
          </p>
          <p>
            Publish and install the paired SDK after V500 is active on the target network. Use the
            previous SDK for coldkey announcements before activation. On V500, use the paired SDK
            for new swaps and for <code>btcli proxy protect</code>.
          </p>
          <Code
            language='bash'
            code={`# Install SDK 11.3.10 (pulls bittensor-core >= 0.1.16)
uv pip install "bittensor==11.3.10"
btcli --version`}
          />
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
