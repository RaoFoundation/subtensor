import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V503 Upgrade: Runtime and Python SDK',
  description: 'Runtime spec 503 and paired Python SDK 11.3.12 / bittensor-core 0.1.19.',
  alternates: {canonical: '/releases/v503-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V503 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Runtime spec 503 · Python SDK 11.3.12
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>What changes</h2>
          <p>
            V503 raises the runtime <code>spec_version</code> from <strong>502</strong> to{' '}
            <strong>503</strong>. The <code>transaction_version</code> stays at <strong>3</strong>.
            V503 adds the Lending pallet for shorts, longs and buying longs on subnet alpha, each
            switched off until root turns it on. See the{' '}
            <Link className={styles.inline_link} href='/releases/v503-upgrade/lending'>
              Lending guide
            </Link>{' '}
            for calls, settings and risks. V503 also lets a proxy delegate submit a shielded
            transaction for its real account, and lets a delegate that has never held TAO transact
            when its real account pays the fee.
          </p>
          <p>
            Once the upgrade activates, refresh runtime metadata and rebuild signing payloads
            prepared under earlier versions. Regenerate and review any pending root parameter
            proposals before approving.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v502-upgrade'>
              V502 release notes
            </Link>{' '}
            for the prior release.
          </p>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.12 and <code>bittensor-core</code> 0.1.19
          </h2>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.12</code> (requiring{' '}
            <code>bittensor-core&gt;=0.1.17</code>) and <code>bittensor-core</code> to{' '}
            <code>0.1.19</code> for the paired V503 release train, carrying forward the V501 SDK and
            native core surface.
          </p>
          <Code
            language='bash'
            code={`# Install SDK 11.3.12 (pulls bittensor-core >= 0.1.17)
uv pip install "bittensor==11.3.12"
btcli --version`}
          />
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
