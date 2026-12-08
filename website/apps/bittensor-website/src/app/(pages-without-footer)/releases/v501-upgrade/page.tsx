import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V501 Upgrade — Post-Quantum Key Migration and PQ Consensus Authorities',
  description:
    'V501 adds pallet-pq-keys for in-place post-quantum migration of Sr25519, Ed25519, Ledger, ' +
    'and EVM H160 accounts, RISC Zero succinct recovery proofs, rolling P-384 commitments and ' +
    'transitions, reversible EC freeze control, and pluggable PQ consensus authority keys.',
  alternates: {canonical: '/releases/v501-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V501 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Post-Quantum Key Migration · Rolling Commitments &amp; Transitions · PQ Consensus
            Authorities · Runtime spec 501
          </p>
        </section>

        <section className={styles.section} id='pq-migration'>
          <h2 className={styles.subtitle}>
            In-place post-quantum key migration for existing accounts
          </h2>
          <p>
            V501 adds <code>pallet-pq-keys</code> and extends <code>SubtensorSignature</code> so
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
            authorization can be suspended only after validator, wallet, and governance readiness
            checks are satisfied, alongside a root-only <code>PqKeys.governance_recover</code> call
            for binding a replacement ML-DSA-65 or SLH-DSA-SHAKE-128s key to lost-seed accounts,
            Safes / smart contract wallets, and <code>EvmAliases</code> / <code>HashedAccounts</code>{' '}
            owners without an owner proof.
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Scope, versions, and client updates</h2>
          <p>
            V501 raises the runtime <code>spec_version</code> to <strong>501</strong> and keeps{' '}
            <code>transaction_version</code> at <strong>2</strong>. Once activated, node operators,
            wallets, explorers, and indexers should refresh runtime metadata and update decoders for
            the expanded <code>SubtensorSignature</code> variants, standard enum SCALE{' '}
            <code>PqAuthorityId</code> format, and both GRANDPA justification encodings: within a
            single mixed set ID, justifications containing only classical Ed25519 precommits use
            legacy raw encoding (64-byte signatures and 32-byte IDs), whereas justifications
            containing any PQ precommit use tagged SCALE encoding. External light clients,
            finality-proof verifiers, and indexers must accept both formats.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v498-upgrade'>
              V498 release notes
            </Link>{' '}
            for prior runtime changes.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
