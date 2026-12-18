import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V502 Upgrade: Runtime Hardening',
  description:
    'Runtime spec 502 is a hardening release across transaction validation, staking, swaps, crowdloans, commitments, and EVM and contract metering.',
  alternates: {canonical: '/releases/v502-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V502 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Runtime spec 502 · Runtime Hardening
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>What changes</h2>
          <p>
            V502 raises the runtime <code>spec_version</code> from <strong>501</strong> to{' '}
            <strong>502</strong> while keeping <code>transaction_version</code> at{' '}
            <strong>3</strong>. It adds <code>Crowdloan::CallWeightExceeded</code> and{' '}
            <code>MevShield::LastAnnouncedBlock</code> and includes no storage migrations.
          </p>
          <p>
            Once the upgrade activates, refresh runtime metadata and rebuild signing payloads
            prepared under earlier versions. Regenerate and review any pending root parameter
            proposals before approving.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v501-upgrade'>
              V501 release notes
            </Link>{' '}
            for the prior release.
          </p>
        </section>

        <section className={styles.section} id='hardening'>
          <h2 className={styles.subtitle}>Runtime hardening</h2>
          <p>
            V502 hardens transaction validation, signature checks, staking and lock accounting, swap
            pricing bounds, emission accounting, crowdloan and commitment metering, and EVM
            precompile and chain extension metering.
          </p>
          <p>Behaviour changes for integrators:</p>
          <ul className={styles.list}>
            <li>
              Batched weight calls (<code>batch_set_weights</code>,{' '}
              <code>batch_commit_weights</code>) are validated as a whole in the transaction pool:
              if any item would fail, the batch is rejected.
            </li>
            <li>Empty utility batches pay the base fee.</li>
            <li>
              <code>serve_axon_tls</code> rejects certificates longer than 65 bytes.
            </li>
            <li>Ed25519 keys and signatures with small-order components are rejected.</li>
          </ul>
        </section>

        <section className={styles.section} id='evm-block-context'>
          <h2 className={styles.subtitle}>EVM block context</h2>
          <p>
            EVM execution reuses the block author, number, timestamp, base fee, and chain ID after
            the first lookup. Ethereum opcode gas prices are unchanged.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
