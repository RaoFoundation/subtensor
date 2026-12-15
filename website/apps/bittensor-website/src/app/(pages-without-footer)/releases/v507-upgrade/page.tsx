import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V507 Upgrade',
  description:
    'Runtime version 507, signing guidance and the paired Python SDK 11.3.13 / bittensor-core 0.1.20.',
  alternates: {canonical: '/releases/v507-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V507 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V507 raises <code>spec_version</code> from <strong>506</strong> to <strong>507</strong>.
            The <code>transaction_version</code> stays at <strong>3</strong>. This upgrade adds no
            runtime calls or storage migrations.
          </p>
          <p>
            After activation, refresh runtime metadata. If you prepared a transaction for an earlier
            spec version, rebuild the signing payload and sign it again before submitting it.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v506-upgrade'>
              V506 release notes
            </Link>{' '}
            for the prior release.
          </p>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.13 and <code>bittensor-core</code> 0.1.20
          </h2>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.13</code> (requiring{' '}
            <code>bittensor-core&gt;=0.1.17</code>) and <code>bittensor-core</code> to{' '}
            <code>0.1.20</code> for the paired V507 release train, carrying forward the V506 SDK and
            native core surface.
          </p>
          <Code
            language='bash'
            code={`# Install SDK 11.3.13 (pulls bittensor-core >= 0.1.17)
uv pip install "bittensor==11.3.13"
btcli --version`}
          />
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
